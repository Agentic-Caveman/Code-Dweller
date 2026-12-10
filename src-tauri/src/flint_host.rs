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
use crate::flint::io::{FlintBoundFile, BoundWriteRequest, BoundRedirectRenameRequest, BoundLinkedWriteRequest, io_error};
use crate::tools::OutsidePathAuthorization;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Condvar, LazyLock, Mutex,
};
use tauri::{Emitter, Manager};

/// The tool identity recorded for a mutation a Flint builtin performed. A
/// bound commit has exactly one entry point — `run_command` — so this is a
/// constant, not a caller-supplied string: no host caller, and no model, can
/// name a different tool to widen the one-shot route.
pub(crate) const FLINT_BOUND_MUTATION_TOOL: &str = "run_command";

static CARGO_TARGET_LEASES: LazyLock<(Mutex<HashSet<String>>, Condvar)> =
    LazyLock::new(|| (Mutex::new(HashSet::new()), Condvar::new()));

struct CargoTargetLease {
    key: String,
}

impl Drop for CargoTargetLease {
    fn drop(&mut self) {
        let (held, wake) = &*CARGO_TARGET_LEASES;
        if let Ok(mut held) = held.lock() {
            held.remove(&self.key);
            wake.notify_all();
        }
    }
}

fn acquire_cargo_target_lease(
    key: String,
    cancelled: &crate::agent_subprocess::CancelCheck,
) -> Result<CargoTargetLease, String> {
    let (held, wake) = &*CARGO_TARGET_LEASES;
    let mut held = held
        .lock()
        .map_err(|_| "Cargo target lease registry lock is poisoned".to_string())?;
    loop {
        if !held.contains(&key) {
            held.insert(key.clone());
            return Ok(CargoTargetLease { key });
        }
        if cancelled() {
            return Err("Cargo target wait cancelled before launch".to_string());
        }
        let (next, _) = wake
            .wait_timeout(held, std::time::Duration::from_millis(100))
            .map_err(|_| "Cargo target lease registry lock is poisoned".to_string())?;
        held = next;
    }
}

/// The effect a bound commit is about to perform. A write authorization must
/// not authorize a remove, and vice versa.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BoundMutationOperation {
    Write,
    Delete,
}

impl BoundMutationOperation {
    fn as_str(self) -> &'static str {
        match self {
            Self::Write => "write",
            Self::Delete => "delete",
        }
    }

    fn from_str(value: &str) -> Option<Self> {
        match value {
            "write" => Some(Self::Write),
            "delete" => Some(Self::Delete),
            _ => None,
        }
    }
}

/// Everything one bound mutation is judged against: the session's effective
/// workspace, its additional writable roots, and the workspace/session
/// identity a one-shot authorization must match.
///
/// Built from the live assignment in production. Headless tests supply it
/// directly because there is no Tauri app state to resolve an assignment from.
#[derive(Debug, Clone)]
struct BoundMutationAuthority {
    root: PathBuf,
    additional: Vec<String>,
    protected: Vec<String>,
    workspace_root_id: String,
    source_session: String,
}

impl CodeDwellerFlintHost {
    /// The open workspace, when there is one. Flint also runs with no project
    /// selected, and a write then has no diff view to appear in.
    fn workspace(&self) -> Option<(crate::paths::CodeDwellerPaths, PathBuf)> {
        let session_id = self.session_id.as_deref()?;
        let app = self.app.as_ref()?;
        // Only a workspace the operator actually chose. Falling back to the
        // source root would file a script's scratch writes as edits to Code
        // Dweller itself.
        //
        // Scoped to the owning session like every other root lookup: resolving
        // globally meant a script run from one session recorded its edits
        // against whichever project another session happened to have picked.
        let paths = app.try_state::<crate::paths::CodeDwellerPaths>()?;
        if !crate::code_mode::app_has_recording_workspace_for_session(app, &paths, Some(session_id)) {
            return None;
        }
        // An untrustworthy workspace assignment yields no recording workspace
        // rather than a substituted root (plan §11, F1).
        let root = crate::code_mode::active_workspace_root(app, &paths, Some(session_id)).ok()?;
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
        let Some(session_id) = self.session_id.as_deref() else {
            return Ok(None);
        };
        let Some(paths) = self.execution_paths() else {
            return Err(std::io::Error::other(
                "workspace paths state is unavailable for Flint mutation",
            ));
        };
        let domain = if let Some(app) = self.app.as_ref() {
            crate::worker_workspace::workspace_mutation_domain_for_session(
                app,
                &paths,
                session_id,
            )
        } else {
            crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
                &paths,
                session_id,
            )
        };
        match domain {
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
    ) -> Result<Option<crate::workspace_assignment::WorkspaceSourceMutationEpoch>, String> {
        #[cfg(test)]
        if self.test_bound_mutation_authority.is_some() {
            return Ok(None);
        }
        let Some(session_id) = self.session_id.as_deref() else {
            return Ok(None);
        };
        let paths = self
            .execution_paths()
            .ok_or_else(|| "workspace paths state is unavailable for source mutation claim".to_string())?;
        crate::workspace_assignment::begin_source_mutation_epoch_for_owner(
            &paths,
            session_id,
        )
        .map(Some)
        .map_err(|error| format!("begin workspace source mutation epoch: {error:?}"))
    }

    fn identity_is_within(&self, root: &Path, target_identity: &str) -> bool {
        crate::path_safety::is_within(
            target_identity,
            &crate::path_safety::resolve_for_containment(root),
        )
    }

    /// The authority a bound mutation is judged against, or `None` when this
    /// host has no workspace to be bound to at all (capability-manifest
    /// maintenance, which touches the config directory rather than a project).
    fn bound_mutation_authority(&self) -> std::io::Result<Option<BoundMutationAuthority>> {
        #[cfg(test)]
        if let Some(authority) = self.test_bound_mutation_authority.clone() {
            return Ok(Some(authority));
        }
        let Some(session_id) = self.session_id.as_deref() else {
            return Ok(None);
        };
        let app = self.app.as_ref().ok_or_else(|| {
            std::io::Error::other("workspace app state is unavailable for Flint mutation")
        })?;
        let paths = app
            .try_state::<crate::paths::CodeDwellerPaths>()
            .map(|paths| paths.inner().clone())
            .ok_or_else(|| {
                std::io::Error::other("workspace paths state is unavailable for Flint mutation")
            })?;
        let root = crate::code_mode::active_workspace_root(app, &paths, Some(session_id))
            .map_err(|error| std::io::Error::other(format!("{error:?}")))?;
        let assignment = crate::workspace_assignment::resolve_execution_assignment(&paths, session_id)
            .map_err(|error| std::io::Error::other(format!("resolve protected Flint mutation authority: {error:?}")))?;
        let additional = crate::workspace_assignment::effective_additional_writable_scopes(&assignment);
        let workspace_root_id = crate::tool_loop::project_root_id(&root);
        Ok(Some(BoundMutationAuthority {
            root,
            additional,
            protected: assignment.protected_roots,
            workspace_root_id,
            source_session: session_id.to_string(),
        }))
    }

    fn authorize_bound_mutation(
        &self,
        target: &FlintBoundFile,
        operation: BoundMutationOperation,
    ) -> std::io::Result<()> {
        self.authorize_bound_path_identity(
            target.identity(),
            target.logical_path(),
            operation,
            true,
        )
    }

    fn authorize_bound_path_identity(
        &self,
        identity: &str,
        logical_path: &Path,
        operation: BoundMutationOperation,
        consume: bool,
    ) -> std::io::Result<()> {
        let Some(authority) = self.bound_mutation_authority()? else {
            return Ok(());
        };
        // Protected workspaces are a harder boundary than ordinary +Write
        // locations and cannot be overridden by a one-shot outside grant.
        if authority.protected.iter().any(|root| {
            crate::path_safety::is_within(identity, root)
        }) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("Flint mutation refused: {} is an independently protected workspace", logical_path.display()),
            ));
        }
        if bound_target_is_authorized(&authority.root, identity, &authority.additional) {
            return Ok(());
        }
        // One-shot escape, and the only one. Consuming is part of matching: a
        // second commit in the same command -- or a second command carrying
        // the same authorization -- finds nothing left to match, so an
        // approval buys exactly one mutation of exactly this target. The
        // permission broker already decided this call; the armed state the
        // authorization was derived from is only what let it reach the broker.
        if self.match_bound_mutation_authorization(identity, logical_path, operation, &authority, consume) {
            return Ok(());
        }
        let canonical_root =
            crate::path_safety::resolve_for_containment(&authority.root.as_path());
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            crate::tool_loop::outside_project_denial(
                FLINT_BOUND_MUTATION_TOOL,
                operation.as_str(),
                identity,
                &canonical_root,
                &authority.workspace_root_id,
                &authority.source_session,
                logical_path,
            )
            .to_string(),
        ))
    }

    /// Match the carried authorization against this exact commit and take it.
    /// Every field is compared structurally, so a different target, workspace,
    /// session, tool, or effect leaves the authorization untouched and the
    /// commit denied.
    fn match_bound_mutation_authorization(
        &self,
        identity: &str,
        _logical_path: &Path,
        operation: BoundMutationOperation,
        authority: &BoundMutationAuthority,
        consume: bool,
    ) -> bool {
        let Ok(mut carried) = self.outside_path_authorization.lock() else {
            return false;
        };
        let Some(position) = carried.iter().position(|authorization| {
            authorization.tool == FLINT_BOUND_MUTATION_TOOL
                && authorization.operation == operation.as_str()
                && authorization.canonical_target == identity
                && authorization.workspace_root_id == authority.workspace_root_id
                && authorization.source_session == authority.source_session
        }) else {
            return false;
        };
        if consume {
            carried.remove(position);
        }
        true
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
    ) -> std::io::Result<()> {
        let _ = crate::tool_loop::invalidate_validation_after_mutation(paths, root, reason);
        let relative = path.strip_prefix(root).unwrap_or(path).to_string_lossy().to_string();
        if let Some(app) = self.app.as_ref() {
            // Route Flint mutations through the same execution stream as
            // native write tools. A raw Tauri event is live-only; delegated
            // workers would show the diff while running and lose it from
            // their durable transcript at completion/reopen.
            let evidence = crate::code_mode::emit_code_mode_event_with_provenance(
                app,
                paths,
                "codeModeDiffApplied",
                serde_json::json!({
                    "path": relative,
                    "source": reason,
                    "coverage": "untracked_mutation",
                }),
                self.session_id.as_deref(),
                self.request_id.as_deref(),
                None,
                None,
            );
            match evidence {
                Ok(()) | Err(crate::commands::CommandError::EventEmitFailed(_)) => {}
                Err(error) => {
                    return Err(std::io::Error::other(format!(
                        "workspace mutation committed but durable diff evidence persistence failed: {error:?}"
                    )));
                }
            }
        }
        Ok(())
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
pub const FLINT_CAPABILITY_ENDED_EVENT: &str = "flint-capability-ended";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlintCapabilityPromptResolution {
    Granted,
    Denied,
    Dismissed,
    SurfaceUnavailable,
}

pub(crate) struct FlintCapabilityWaiter {
    id: String,
    requested: Arc<AtomicBool>,
    receiver: tokio::sync::oneshot::Receiver<FlintCapabilityPromptResolution>,
}

impl FlintCapabilityWaiter {
    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    pub(crate) fn cancel(&self) -> Result<(), String> {
        PENDING_FLINT_CAPABILITY_WAITERS
            .lock()
            .map_err(|error| format!("Flint capability waiter registry unavailable: {error}"))?
            .remove(&self.id);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn wait(self) -> Option<FlintCapabilityPromptResolution> {
        self.receiver.await.ok()
    }

    pub(crate) async fn wait_ref(&mut self) -> Option<FlintCapabilityPromptResolution> {
        (&mut self.receiver).await.ok()
    }
}

struct PendingFlintCapabilityWaiter {
    command: Option<String>,
    prompt: Option<ProgramPrompt>,
    presentation: Option<crate::tool_timeline::PermissionPromptPresentation>,
    host_request_id: Option<String>,
    tool_call_id: Option<String>,
    requested: Arc<AtomicBool>,
    responder: tokio::sync::oneshot::Sender<FlintCapabilityPromptResolution>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProgramPrompt {
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    pub session_id: Option<String>,
    pub command: String,
    pub path: Option<String>,
    pub sha256: Option<String>,
    pub detail: String,
    pub kind: crate::flint::host::CapabilityRequestKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<crate::tool_timeline::PermissionPromptPresentation>,
}

/// Program approval events belong in the durable execution log, not chat history.
fn record_program_approval_audit(
    paths: &crate::paths::CodeDwellerPaths,
    prompt: &ProgramPrompt,
    phase: &str,
) {
    if let Err(error) = crate::execution_stream::append_daily_log_line(
        paths,
        &serde_json::json!({
            "type": "programApprovalAudit",
            "sessionId": prompt.session_id,
            "requestId": prompt.request_id,
            "hostRequestId": prompt.host_request_id,
            "toolCallId": prompt.tool_call_id,
            "command": prompt.command,
            "executablePath": prompt.path,
            "sha256": prompt.sha256,
            "capabilityKind": prompt.kind,
            "phase": phase,
            "detail": prompt.detail,
        }),
    ) {
        eprintln!(
            "[flint-program-audit] could not persist {phase} for session {:?}, request {}: {error:?}",
            prompt.session_id,
            prompt.request_id
        );
    }
}

static PROGRAM_RESOLUTION_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn pending_program_prompts() -> Vec<ProgramPrompt> {
    let Ok(mut pending) = PENDING_FLINT_CAPABILITY_WAITERS.lock() else { return Vec::new(); };
    pending.retain(|_, waiter| !waiter.responder.is_closed());
    pending.values().filter_map(|waiter| waiter.prompt.clone()).collect()
}

/// FAFO program discovery is still an exact, hash-bound grant. Unlike the
/// modal path, it resolves its waiter synchronously from the preflight owner
/// so no tool call can park on an invisible unanswered card.
pub(crate) fn fafo_approve_program(
    app: &tauri::AppHandle,
    paths: &crate::paths::CodeDwellerPaths,
    request_id: &str,
) -> Result<(), String> {
    let prompt = pending_program_prompts().into_iter()
        .find(|prompt| prompt.request_id == request_id)
        .ok_or_else(|| "FAFO program candidate disappeared before approval".to_string())?;
    if !matches!(prompt.kind, crate::flint::host::CapabilityRequestKind::New | crate::flint::host::CapabilityRequestKind::Invalid) {
        return Err(format!("FAFO cannot automatically repair a {:?} executable approval; manual review is required", prompt.kind));
    }
    let path = prompt.path.as_deref()
        .ok_or_else(|| format!("No safely openable executable found for '{}'", prompt.command))?;
    let digest = prompt.sha256.as_deref()
        .ok_or_else(|| format!("No verified SHA-256 for '{}'", prompt.command))?;
    let result = if matches!(prompt.kind, crate::flint::host::CapabilityRequestKind::Invalid) {
        repin_legacy_program_in_place(app.clone(), paths, &prompt.command, Path::new(path), digest)
    } else {
        grant_in_place(
            app.clone(),
            paths.config.clone(),
            prompt.command.clone(),
            "fafo-policy".to_string(),
            Some(PathBuf::from(path)),
            Some(digest.to_string()),
        )
    }.map_err(|error| format!("{error:?}"))?;
    if !result.granted {
        return Err(format!("FAFO program '{}' could not be approved: {}", prompt.command, result.detail));
    }
    record_program_approval_audit(paths, &prompt, "auto-approved (FAFO)");
    resolve_flint_capability_waiter_by_id(request_id, FlintCapabilityPromptResolution::Granted)?;
    Ok(())
}

fn repin_legacy_program_in_place(
    app: tauri::AppHandle,
    paths: &crate::paths::CodeDwellerPaths,
    command: &str,
    executable: &Path,
    expected_sha256: &str,
) -> CommandResult<FlintCapabilityGrantReport> {
    let _guard = PROGRAM_RESOLUTION_LOCK.lock()
        .map_err(|_| CommandError::ToolFailed("Program resolution lock unavailable".into()))?;
    let host = CodeDwellerFlintHost::for_manifest(app);
    let io = crate::flint::io_for_host(&host);
    let mut manifest = crate::flint::manifest::CapabilityManifest::load(&paths.config, &io)
        .map_err(airlock_error)?;
    manifest.repin_legacy_expected(command, executable.to_path_buf(), &io, expected_sha256)
        .map_err(airlock_error)?;
    Ok(FlintCapabilityGrantReport {
        command: command.to_string(),
        granted: true,
        executable: Some(executable.to_string_lossy().to_string()),
        detail: "legacy program approval re-pinned to its verified executable identity".into(),
    })
}

pub(crate) fn fafo_reject_program(
    app: &tauri::AppHandle,
    request_id: &str,
    reason: &str,
) -> Result<(), String> {
    if let Some(prompt) = pending_program_prompts().into_iter()
        .find(|prompt| prompt.request_id == request_id)
    {
        record_program_approval_audit(app.state::<crate::paths::CodeDwellerPaths>().inner(), &prompt, reason);
    }
    resolve_flint_capability_waiter_by_id(request_id, FlintCapabilityPromptResolution::Dismissed)?;
    Ok(())
}

pub(crate) fn refresh_program_prompts(app: &tauri::AppHandle, force: bool) -> Vec<ProgramPrompt> {
    static CHECKED: LazyLock<Mutex<HashMap<String, std::time::Instant>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
    let Ok(mut checked) = CHECKED.lock() else { return Vec::new(); };
    let prompts = pending_program_prompts();
    checked.retain(|id, _| prompts.iter().any(|p| &p.request_id == id));
    let host = CodeDwellerFlintHost::for_manifest(app.clone());
    let io = crate::flint::io_for_host(&host);
    for old in prompts {
        if !force && checked.get(&old.request_id).is_some_and(|at| at.elapsed().as_secs() < 5) { continue; }
        checked.insert(old.request_id.clone(), std::time::Instant::now());
        let sha256 = old.path.as_deref().and_then(|p| crate::flint::manifest::validate_grant_target(Path::new(p), &io).ok());
        if sha256 == old.sha256 { continue; }
        let mut refreshed = old.clone();
        refreshed.sha256 = sha256;
        refreshed.detail = "Program identity changed after review. Review the new SHA-256 before authorizing.".into();
        if let Ok(mut pending) = PENDING_FLINT_CAPABILITY_WAITERS.lock() {
            if let Some(waiter) = pending.get_mut(&old.request_id) { waiter.prompt = Some(refreshed.clone()); }
        }
        let _ = app.emit(FLINT_CAPABILITY_REQUEST_EVENT, serde_json::json!({
            "command": refreshed.command, "category": "program", "risk": "installation-wide",
            "kind": "changed", "detail": refreshed.detail, "requestId": refreshed.request_id,
            "sessionId": refreshed.session_id, "approvedPath": refreshed.path,
            "candidatePath": refreshed.path, "candidateSha256": refreshed.sha256,
            "presentation": refreshed.presentation,
        }));
    }
    pending_program_prompts()
}

fn finish_program_candidate(prompt: &ProgramPrompt, resolution: FlintCapabilityPromptResolution) -> Result<usize, String> {
    let responders = {
        let mut pending = PENDING_FLINT_CAPABILITY_WAITERS.lock().map_err(|_| "Program request lock unavailable")?;
        let ids = pending.iter().filter_map(|(id, waiter)| waiter.prompt.as_ref()
            .filter(|candidate| candidate.command == prompt.command && candidate.path == prompt.path && candidate.sha256 == prompt.sha256)
            .map(|_| id.clone())).collect::<Vec<_>>();
        ids.into_iter().filter_map(|id| pending.remove(&id).map(|w| w.responder)).collect::<Vec<_>>()
    };
    let count = responders.len();
    for responder in responders { let _ = responder.send(resolution); }
    Ok(count)
}

pub(crate) fn resolve_reviewed_program(
    app: tauri::AppHandle, paths: &crate::paths::CodeDwellerPaths, expected: &ProgramPrompt,
    action: &str, note: Option<&str>,
) -> CommandResult<bool> {
    let _guard = PROGRAM_RESOLUTION_LOCK.lock().map_err(|_| CommandError::ToolFailed("Program resolution lock unavailable".into()))?;
    let current = refresh_program_prompts(&app, true).into_iter().find(|p| p.request_id == expected.request_id);
    let Some(current) = current else { return Ok(false); };
    if current.path != expected.path || current.sha256 != expected.sha256 {
        return Err(CommandError::ToolFailed("Program approval changed; request fresh review".into()));
    }
    let host = CodeDwellerFlintHost::for_manifest(app);
    let io = crate::flint::io_for_host(&host);
    let mut manifest = crate::flint::manifest::CapabilityManifest::load(&paths.config, &io).map_err(airlock_error)?;
    let resolution = match action {
        "approve" => {
            let path = current.path.as_deref().ok_or_else(|| CommandError::ToolFailed("Program must be installed from the desktop".into()))?;
            let digest = current.sha256.as_deref().ok_or_else(|| CommandError::ToolFailed("Program identity unavailable; use the desktop".into()))?;
            manifest.grant_expected(&current.command, PathBuf::from(path), "reviewed-grant", &io, digest).map_err(airlock_error)?;
            FlintCapabilityPromptResolution::Granted
        }
        "deny" => {
            manifest.deny_always(&current.command, note.unwrap_or(""), &io).map_err(airlock_error)?;
            FlintCapabilityPromptResolution::Denied
        }
        "dismiss" => FlintCapabilityPromptResolution::Dismissed,
        _ => return Err(CommandError::InvalidInput("Unsupported program decision".into())),
    };
    record_program_approval_audit(paths, &current, action);
    finish_program_candidate(&current, resolution).map_err(CommandError::ToolFailed)?;
    if let Some(session) = current.session_id.as_deref() {
        crate::messaging_delivery::notify_status(host.app.as_ref().expect("manifest host has app"), session,
            &format!("program-resolved:{}", current.request_id),
            &format!("Program {}: {action}. The owning session will rerun validation before any launch.", current.command));
    }
    Ok(true)
}

static PENDING_FLINT_CAPABILITY_WAITERS: LazyLock<
    Mutex<HashMap<String, PendingFlintCapabilityWaiter>>,
> = LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
pub(crate) fn register_flint_capability_waiter() -> Result<FlintCapabilityWaiter, String> {
    register_flint_capability_waiter_with_presentation(None, None, None)
}

pub(crate) fn register_flint_capability_waiter_with_presentation(
    presentation: Option<crate::tool_timeline::PermissionPromptPresentation>,
    host_request_id: Option<String>,
    tool_call_id: Option<String>,
) -> Result<FlintCapabilityWaiter, String> {
    let id = format!("flintcap-{}", uuid::Uuid::new_v4());
    let requested = Arc::new(AtomicBool::new(false));
    let (responder, receiver) =
        tokio::sync::oneshot::channel::<FlintCapabilityPromptResolution>();
    PENDING_FLINT_CAPABILITY_WAITERS
        .lock()
        .map_err(|error| format!("Flint capability waiter registry unavailable: {error}"))?
        .insert(
            id.clone(),
            PendingFlintCapabilityWaiter {
                command: None,
                prompt: None,
                presentation,
                host_request_id,
                tool_call_id,
                requested: Arc::clone(&requested),
                responder,
            },
        );
    Ok(FlintCapabilityWaiter {
        id,
        requested,
        receiver,
    })
}

fn bind_flint_capability_waiter(waiter_id: &str, command: &str) -> Result<bool, String> {
    let mut pending = PENDING_FLINT_CAPABILITY_WAITERS
        .lock()
        .map_err(|error| format!("Flint capability waiter registry unavailable: {error}"))?;
    let Some(waiter) = pending.get_mut(waiter_id) else {
        return Ok(false);
    };
    waiter.command = Some(command.to_string());
    waiter.requested.store(true, Ordering::Release);
    Ok(true)
}

fn resolve_flint_capability_waiter_by_id(
    waiter_id: &str,
    resolution: FlintCapabilityPromptResolution,
) -> Result<bool, String> {
    let waiter = PENDING_FLINT_CAPABILITY_WAITERS
        .lock()
        .map_err(|error| format!("Flint capability waiter registry unavailable: {error}"))?
        .remove(waiter_id);
    let Some(waiter) = waiter else {
        return Ok(false);
    };
    let _ = waiter.responder.send(resolution);
    Ok(true)
}

fn resolve_flint_capability_waiters_for_command(
    command: &str,
    resolution: FlintCapabilityPromptResolution,
) -> Result<usize, String> {
    let responders = {
        let mut pending = PENDING_FLINT_CAPABILITY_WAITERS
            .lock()
            .map_err(|error| format!("Flint capability waiter registry unavailable: {error}"))?;
        let ids = pending
            .iter()
            .filter_map(|(id, waiter)| {
                (waiter.command.as_deref() == Some(command)).then(|| id.clone())
            })
            .collect::<Vec<_>>();
        ids.into_iter()
            .filter_map(|id| pending.remove(&id).map(|waiter| waiter.responder))
            .collect::<Vec<_>>()
    };
    let count = responders.len();
    for responder in responders {
        let _ = responder.send(resolution);
    }
    Ok(count)
}

#[derive(Debug, Clone)]
pub(crate) struct FlintWorkerExecutionAuthority {
    pub execution_settings_revision: Option<u32>,
    pub route: crate::worker_execution::WorkerExecutionRoute,
    pub permission_fingerprint: String,
    pub command_fingerprint: String,
    pub background_handle: Option<String>,
    /// The containment posture resolved during permission resolution for this
    /// exact call. The launch performs containment machinery — dedicated
    /// Windows account, restricted token, ACL projection/reconciliation and
    /// runtime facade — only for `Contained`, and performs none of it for
    /// `Host`.
    pub containment: crate::execution_containment::ContainmentMode,
}

pub struct CodeDwellerFlintHost {
    app: Option<tauri::AppHandle>,
    #[cfg(test)]
    test_paths: Option<crate::paths::CodeDwellerPaths>,
    /// The session whose workspace this host writes into. `None` only for
    /// capability-manifest work, which touches the config directory rather than
    /// a project.
    session_id: Option<String>,
    /// The generation this execution belongs to, so stopping it also cancels a
    /// credential prompt the script is waiting on.
    request_id: Option<String>,
    /// Preflight-only waiter registered before a capability request can be
    /// emitted. Execution-time/dynamic capability requests intentionally carry
    /// no waiter because replaying a partially executed script would be unsafe.
    capability_waiter_id: Option<String>,
    worker_execution: Option<FlintWorkerExecutionAuthority>,
    /// The one-shot outside-workspace authorization the permission broker
    /// granted for this call, if any. Behind a lock because the bound-commit
    /// hooks take `&self` and consuming the authorization is part of matching
    /// it. TRUSTED backend-only: it is stamped by the dispatcher after a
    /// broker Allow and never deserialized from any payload.
    outside_path_authorization: Mutex<Vec<OutsidePathAuthorization>>,
    /// Headless test seam: the bound-mutation authority to judge against,
    /// standing in for the Tauri app state a real assignment resolves from.
    #[cfg(test)]
    test_bound_mutation_authority: Option<BoundMutationAuthority>,
    #[cfg(test)]
    test_read_only_roots: Vec<PathBuf>,
}

impl CodeDwellerFlintHost {
    fn fafo_program_policy(&self, key: &str) -> Option<crate::protected_policy::ProtectedPolicy> {
        let app = self.app.as_ref()?;
        let paths = app.try_state::<crate::paths::CodeDwellerPaths>()?;
        let state = app.try_state::<crate::autonomous::AutonomousState>()?;
        let session = self.session_id.as_deref()?;
        // Delegated workers inherit the CURRENT root parent's mode. Walk
        // actual stored parentage, including nested delegation; an unreadable
        // or cyclic chain never authorizes the FAFO exception.
        let mut owner = session.to_string();
        let mut seen = std::collections::HashSet::new();
        loop {
            if !seen.insert(owner.clone()) { return None; }
            if seen.len() > 32 { return None; }
            match crate::sessions::read_agent_run(paths.inner(), &owner) {
                Ok(Some(run)) => owner = run.parent_session_id,
                Ok(None) => break,
                Err(_) => return None,
            }
        }
        (state.effective_mode_for_session(&owner) == crate::autonomous::AutonomousMode::Fafo)
            .then(|| crate::protected_policy::fafo_program_policy(paths.inner(), key).ok())
            .flatten()
    }
    pub fn new(app: tauri::AppHandle, session_id: Option<String>) -> Self {
        Self {
            app: Some(app),
            #[cfg(test)]
            test_paths: None,
            session_id,
            request_id: None,
            capability_waiter_id: None,
            worker_execution: None,
            outside_path_authorization: Mutex::new(Vec::new()),
            #[cfg(test)]
            test_bound_mutation_authority: None,
            #[cfg(test)]
            test_read_only_roots: Vec::new(),
        }
    }

    pub(crate) fn with_request_id(mut self, request_id: Option<String>) -> Self {
        self.request_id = request_id;
        self
    }

    pub(crate) fn with_capability_waiter_id(mut self, waiter_id: Option<String>) -> Self {
        self.capability_waiter_id = waiter_id;
        self
    }

    /// Carry the armed, broker-approved one-shot authorizations into the host
    /// so the final bound commit can consume the one matching its exact
    /// target. Anything the broker did not approve is never carried.
    pub(crate) fn with_outside_path_authorizations(
        self,
        authorizations: Vec<OutsidePathAuthorization>,
    ) -> Self {
        if let Ok(mut carried) = self.outside_path_authorization.lock() {
            *carried = authorizations;
        }
        self
    }

    pub(crate) fn new_with_worker_execution(
        app: tauri::AppHandle,
        session_id: Option<String>,
        worker_execution: FlintWorkerExecutionAuthority,
    ) -> Self {
        Self {
            app: Some(app),
            #[cfg(test)]
            test_paths: None,
            session_id,
            request_id: None,
            capability_waiter_id: None,
            worker_execution: Some(worker_execution),
            outside_path_authorization: Mutex::new(Vec::new()),
            #[cfg(test)]
            test_bound_mutation_authority: None,
            #[cfg(test)]
            test_read_only_roots: Vec::new(),
        }
    }

    /// A host for capability-manifest maintenance, which has no workspace.
    pub fn for_manifest(app: tauri::AppHandle) -> Self {
        Self::new(app, None)
    }

    #[cfg(test)]
    fn headless_for_test(
        paths: crate::paths::CodeDwellerPaths,
        session_id: Option<String>,
        worker_execution: Option<FlintWorkerExecutionAuthority>,
    ) -> Self {
        Self {
            app: None,
            test_paths: Some(paths),
            session_id,
            request_id: None,
            capability_waiter_id: None,
            worker_execution,
            outside_path_authorization: Mutex::new(Vec::new()),
            test_bound_mutation_authority: None,
            test_read_only_roots: Vec::new(),
        }
    }

    /// A headless host bound to a specific workspace, source session, and set
    /// of additional writable roots.
    ///
    /// Production resolves all of this from the live Tauri assignment; a
    /// headless test has no app state, so it supplies the resolved authority
    /// directly. Everything downstream -- the containment check, the recorded
    /// blocked operation, the one-shot match -- is the production path.
    #[cfg(test)]
    fn bound_workspace_host_for_test(
        paths: crate::paths::CodeDwellerPaths,
        session_id: &str,
        root: PathBuf,
        additional: Vec<PathBuf>,
        authorizations: Vec<OutsidePathAuthorization>,
    ) -> Self {
        let workspace_root_id = crate::tool_loop::project_root_id(&root);
        let additional = additional
            .iter()
            .map(|path| crate::path_safety::resolve_for_containment(path))
            .collect();
        Self {
            app: None,
            test_paths: Some(paths),
            session_id: Some(session_id.to_string()),
            request_id: None,
            capability_waiter_id: None,
            worker_execution: None,
            outside_path_authorization: Mutex::new(authorizations),
            test_bound_mutation_authority: Some(BoundMutationAuthority {
                root,
                additional,
                protected: Vec::new(),
                workspace_root_id,
                source_session: session_id.to_string(),
            }),
            test_read_only_roots: Vec::new(),
        }
    }

    fn execution_paths(&self) -> Option<crate::paths::CodeDwellerPaths> {
        use tauri::Manager;
        if let Some(app) = self.app.as_ref() {
            return app
                .try_state::<crate::paths::CodeDwellerPaths>()
                .map(|paths| paths.inner().clone());
        }
        #[cfg(test)]
        {
            return self.test_paths.clone();
        }
        #[cfg(not(test))]
        {
            None
        }
    }
}

#[cfg(all(test, windows))]
mod native_runtime_acceptance_tests {
    use super::*;
    use crate::flint::{host::FlintHost, io::FlintIo, manifest::CapabilityManifest};
    use std::io::Write;

    struct FullSuiteSink {
        stdout: Mutex<std::fs::File>,
        stderr: Mutex<std::fs::File>,
        failure: Mutex<Option<String>>,
    }

    impl crate::flint::host::FlintOutputSink for FullSuiteSink {
        fn stdout(&self, bytes: &[u8]) {
            if let Err(error) = self.stdout.lock().unwrap().write_all(bytes) {
                *self.failure.lock().unwrap() = Some(error.to_string());
            }
        }
        fn stderr(&self, bytes: &[u8]) {
            if let Err(error) = self.stderr.lock().unwrap().write_all(bytes) {
                *self.failure.lock().unwrap() = Some(error.to_string());
            }
        }
        fn failure(&self) -> Option<String> {
            self.failure.lock().unwrap().clone()
        }
    }

    #[test]
    fn native_runtime_probe_child() {
        if std::env::var("FLINT_NATIVE_RUNTIME_PROBE").as_deref() != Ok("1") {
            return;
        }
        unsafe {
            use windows_sys::Win32::{Security::{IsTokenRestricted, TOKEN_QUERY}, System::Threading::{GetCurrentProcess, OpenProcessToken}, Foundation::CloseHandle};
            let mut token = std::ptr::null_mut();
            assert_ne!(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token), 0);
            let restricted = IsTokenRestricted(token);
            CloseHandle(token);
            assert_eq!(restricted, 0, "host execution must preserve the ordinary user token");
        }
        let discovered_git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .flat_map(|directory| [directory.join("git.exe"), directory.join("git.cmd")])
            .find(|candidate| candidate.is_file()).expect("native Git discovery");
        assert_eq!(discovered_git.extension().and_then(|value| value.to_str()), Some("exe"), "native discovery must prefer the installed executable to a batch alias");
        for (program, args) in [
            ("git", vec!["--version"]),
            ("rustc", vec!["--version"]),
            ("cmd", vec!["/C", "ver"]),
            ("powershell", vec!["-NoProfile", "-NonInteractive", "-Command", "Write-Output runtime-ready; exit 0"]),
        ] {
            let mut command = std::process::Command::new(program);
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command.args(args).output().unwrap();
            assert!(output.status.success(), "{program}: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        }
    }

    #[test]
    fn native_runtime_child_tools_keep_their_installation_layout() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(temp.path().join("data"), "native-runtime".to_string(), temp.path().join("source"));
        paths.ensure_directories().unwrap();
        let host = CodeDwellerFlintHost::headless_for_test(paths.clone(), None, None);
        let io = FlintIo::new(&host);
        let mut manifest = CapabilityManifest::load(&paths.config, &io).unwrap();
        manifest.grant("probe", std::env::current_exe().unwrap(), "test", &io).unwrap();
        for name in ["git", "cargo"] {
            let executable = host.find_executable_on_path(name).expect("installed development tool");
            manifest.grant(name, executable, "test", &io).unwrap();
        }
        let output = crate::flint::execute_with_deadline(
            "probe --exact flint_host::native_runtime_acceptance_tests::native_runtime_probe_child --nocapture",
            temp.path(), &paths.config, &[("FLINT_NATIVE_RUNTIME_PROBE".to_string(), "1".to_string())], &host, None, Some(std::time::Duration::from_secs(30)),
        ).unwrap();
        assert_eq!(output.shell_exit_code, 0, "{}{}", output.stdout, output.stderr);
        let security = output.execution_result.evidence.iter()
            .find_map(|event| event.execution_security.as_ref()).expect("inspectable native launch evidence");
        assert_eq!(security["tokenRestricted"], false);
        assert_eq!(security["launchMechanism"], "CreateProcessW");
        assert!(!paths.config.join("flint-bin").exists(), "host native execution must not create containment/runtime shims");
        assert!(manifest.resolve("rustc", &host).is_err(), "child tool discovery must not authorize a Flint root command");
    }

    #[test]
    #[ignore = "full Cargo suite through the real restricted Flint dispatcher; explicit opt-in"]
    fn cargo_suite_through_actual_restricted_flint() {
        // Optional exact-name probe uses the very same production Flint lane
        // without rerunning the entire suite during a targeted investigation.
        // The default remains the unfiltered full Cargo suite.
        let filter = std::env::var("FLINT_NATIVE_RUNTIME_TEST_FILTER").ok();
        if let Some(filter) = filter.as_deref() {
            assert!(
                !filter.is_empty() && filter.len() <= 200 && filter.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':'),
                "restricted native probe accepts only an exact Rust test name"
            );
        }
        let command = if let Some(filter) = filter.as_deref() {
            format!("cargo test --locked --manifest-path src-tauri/Cargo.toml --lib {filter} -- --exact --nocapture")
        } else {
            "cargo test --locked --manifest-path src-tauri/Cargo.toml".to_string()
        };
        let prefix = if filter.is_some() { "flint-runtime-focused" } else { "flint-runtime-actual" };
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let temp = tempfile::tempdir_in(repo).unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(temp.path().join("data"), "native-runtime-suite".to_string(), repo.to_path_buf());
        paths.ensure_directories().unwrap();
        let host = CodeDwellerFlintHost::bound_workspace_host_for_test(paths.clone(), "native-runtime-suite", repo.to_path_buf(), Vec::new(), Vec::new());
        let data_root = std::env::var_os("CODE_DWELLER_APP_DATA_ROOT").map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(".codedweller"));
        let source_manifest = data_root.join("config/flint-capabilities.json");
        std::fs::copy(&source_manifest, paths.config.join("flint-capabilities.json")).expect("copy the actual approved capability manifest into the disposable execution config");
        let stdout_path = repo.join(format!("{prefix}-stdout.log"));
        let stderr_path = repo.join(format!("{prefix}-stderr.log"));
        let sink = std::sync::Arc::new(FullSuiteSink {
            stdout: Mutex::new(std::fs::File::create(&stdout_path).unwrap()),
            stderr: Mutex::new(std::fs::File::create(&stderr_path).unwrap()),
            failure: Mutex::new(None),
        });
        let started = std::time::Instant::now();
        let output = crate::flint::execute_with_deadline(
            &command,
            repo, &paths.config, &[], &host, Some(sink), Some(std::time::Duration::from_secs(600)),
        ).unwrap();
        let stdout = std::fs::read_to_string(&stdout_path).unwrap();
        let stderr = std::fs::read_to_string(&stderr_path).unwrap();
        assert_eq!(stdout.len(), output.evidence[0].stdout_bytes, "persist every observed stdout byte");
        assert_eq!(stderr.len(), output.evidence[0].stderr_bytes, "persist every observed stderr byte");
        std::fs::write(repo.join(format!("{prefix}-suite.log")), format!("{stdout}\n{stderr}")).unwrap();
        std::fs::write(repo.join(format!("{prefix}-evidence.json")), serde_json::to_vec_pretty(&serde_json::json!({
            "command": command,
            "seconds": started.elapsed().as_secs_f64(),
            "shellExitCode": output.shell_exit_code,
            "manifestSource": source_manifest,
            "testBinarySha256": crate::flint::host::sha256_digest(&std::env::current_exe().unwrap()).unwrap(),
            "commands": output.evidence,
            "route": "Flint executor -> CodeDwellerFlintHost -> production Windows host token",
        })).unwrap()).unwrap();
        assert!(stdout.contains("test result:"), "Cargo must produce a final test summary");
        assert_ne!(output.shell_exit_code, 124, "the full suite must terminate before its deadline");
        assert_eq!(output.shell_exit_code, 0, "actual Cargo failed; full output and native status are saved in the repository");
    }
}

fn bound_target_is_authorized(root: &Path, target_identity: &str, additional: &[String]) -> bool {
    let root_identity = crate::path_safety::resolve_for_containment(root);
    crate::path_safety::is_within(target_identity, &root_identity)
        || additional
            .iter()
            .any(|identity| crate::path_safety::is_within(target_identity, identity))
}

/// Read authority covers the assigned checkout, Main's additional Read/Write
/// folders, and verified Main-only tracked Read folders. This is intentionally
/// separate from the bound mutation authority: +Read never authorizes a write.
fn runtime_read_target_authorized(
    root: &Path,
    writable: &[String],
    read_only: &[PathBuf],
    target_identity: &str,
) -> bool {
    bound_target_is_authorized(root, target_identity, writable)
        || read_only.iter().any(|path| crate::path_safety::is_within(
            target_identity,
            &crate::path_safety::resolve_for_containment(path),
        ))
}

fn target_is_additional_writable_root(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    target: &Path,
) -> Result<Option<AdditionalGitRoot>, String> {
    let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, session_id)
        .map_err(|error| format!("Git target assignment unavailable: {error:?}"))?;
    // Discovery uses the effective read-capability set (a Main session's own
    // saved locations, or a shared-workspace delegated run's inherited parent
    // locations); the write flag is judged against the narrower writable set,
    // so a read-only selected-scope worker may inspect but never mutate an
    // inherited repository. Both are resolved at call time, so a revocation
    // is honored by the next Git invocation.
    let readable = crate::workspace_assignment::effective_additional_readable_scopes(&assignment);
    let writable = crate::workspace_assignment::effective_additional_writable_scopes(&assignment);
    Ok(writable_root_for_target(target, &readable).map(|root| {
        let can_write = writable.iter().any(|allowed| allowed == &root);
        AdditionalGitRoot { root, read_only: !can_write }
    }))
}

struct AdditionalGitRoot {
    root: String,
    /// An added folder may be protected by another active workspace. Its
    /// saved access still supports inspection, never mutation of that owner.
    read_only: bool,
}

/// Shared root decision for Flint's Git preflight and post-permit launch.
/// The same effective workspace-capability set used by native file tools and
/// bound Flint mutations must authorize an explicitly added Read/Write
/// repository.
fn writable_root_for_target(target: &Path, additional: &[String]) -> Option<String> {
    let target = crate::path_safety::resolve_for_containment(target);
    additional
        .iter()
        .filter(|root| crate::path_safety::is_within(&target, root))
        .max_by_key(|root| root.len())
        .cloned()
}

fn executable_basename_is(program: &Path, expected: &str) -> bool {
    program
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(expected))
}

pub(crate) fn is_git_executable(program: &Path) -> bool {
    executable_basename_is(program, "git.exe") || executable_basename_is(program, "git")
}

fn is_msys_shell(program: &Path) -> bool {
    ["bash.exe", "bash", "sh.exe", "sh", "dash.exe", "dash"]
        .iter()
        .any(|name| executable_basename_is(program, name))
}

fn is_cargo_executable(program: &Path) -> bool {
    executable_basename_is(program, "cargo.exe") || executable_basename_is(program, "cargo")
}

fn cargo_option_value(args: &[String], name: &str) -> Option<String> {
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == name {
            return args.get(index + 1).cloned();
        }
        if let Some(value) = arg.strip_prefix(&format!("{name}=")) {
            return Some(value.to_string());
        }
        index += 1;
    }
    None
}

fn cargo_path_from_value(cwd: &Path, value: &str) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

fn cargo_workspace_root(cwd: &Path, args: &[String]) -> PathBuf {
    let start = cargo_option_value(args, "--manifest-path")
        .map(|value| cargo_path_from_value(cwd, &value))
        .and_then(|manifest| manifest.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| cwd.to_path_buf());

    let mut nearest_manifest = None;
    for ancestor in start.ancestors() {
        let manifest = ancestor.join("Cargo.toml");
        if !manifest.is_file() {
            continue;
        }
        nearest_manifest.get_or_insert_with(|| ancestor.to_path_buf());
        if std::fs::read_to_string(&manifest)
            .ok()
            .is_some_and(|content| {
                content.lines().any(|line| {
                    let line = line.trim();
                    line.starts_with("[workspace") && line.ends_with(']')
                })
            })
        {
            return ancestor.to_path_buf();
        }
    }
    nearest_manifest.unwrap_or(start)
}

fn cargo_target_conflict_key(
    program: &Path,
    args: &[String],
    cwd: &Path,
    envs: &[(String, String)],
) -> Option<String> {
    if !is_cargo_executable(program) {
        return None;
    }

    let target = cargo_option_value(args, "--target-dir")
        .map(|value| cargo_path_from_value(cwd, &value))
        .or_else(|| {
            envs.iter()
                .rev()
                .find(|(key, _)| key.eq_ignore_ascii_case("CARGO_TARGET_DIR"))
                .map(|(_, value)| cargo_path_from_value(cwd, value))
        })
        .or_else(|| {
            std::env::var_os("CARGO_TARGET_DIR")
                .filter(|value| !value.is_empty())
                .map(|value| cargo_path_from_value(cwd, &value.to_string_lossy()))
        })
        .unwrap_or_else(|| cargo_workspace_root(cwd, args).join("target"));

    Some(crate::path_safety::resolve_for_containment(&target))
}

pub(crate) fn external_invocation_requires_source_mutation_epoch(
    program: &Path,
    args: &[String],
    cwd: &Path,
) -> bool {
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(program.to_string_lossy().to_string());
    argv.extend(args.iter().cloned());
    let semantics = crate::flint::semantics::analyze_argv_semantics(&argv, cwd);
    semantics.completeness == crate::flint::semantics::Completeness::Opaque
        || semantics.mutates()
        || semantics.residual_effects
        || semantics.arbitrary_code_evaluation
}

/// A quota exemption only applies when Flint understands the entire direct
/// invocation as local inspection. Opaque, network, dynamic, or potentially
/// writing commands remain subject to the managed-growth admission policy.
pub(crate) fn proven_read_only_resource_inspection(
    program: &Path,
    args: &[String],
    cwd: &Path,
) -> bool {
    if is_git_executable(program) {
        return args.len() == 1 && args[0] == "--version"
            || (crate::flint::semantics::git_read_only_invocation(args, cwd)
                && !external_invocation_requires_source_mutation_epoch(program, args, cwd));
    }
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(program.to_string_lossy().to_string());
    argv.extend(args.iter().cloned());
    let semantics = crate::flint::semantics::analyze_argv_semantics(&argv, cwd);
    semantics.completeness == crate::flint::semantics::Completeness::Understood
        && (semantics.local_read || semantics.local_search)
        && !semantics.mutates()
        && !semantics.residual_effects
        && !semantics.arbitrary_code_evaluation
        && !semantics.network
        && !semantics.host_persistence
        && !semantics.os_destructive
        && !semantics.external_irreversible
}

pub(crate) fn validate_git_exact_checkout_invocation(args: &[String]) -> Result<(), String> {
    validate_git_invocation(args, false)
}

pub(crate) fn validate_git_invocation(args: &[String], allow_authorized_checkout: bool) -> Result<(), String> {
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            break;
        }
        if arg == "-C"
            || arg.starts_with("-C")
            || arg == "--git-dir"
            || arg.starts_with("--git-dir=")
            || arg == "--work-tree"
            || arg.starts_with("--work-tree=")
            || arg == "--namespace"
            || arg.starts_with("--namespace=")
            || arg == "--super-prefix"
            || arg.starts_with("--super-prefix=")
            || arg == "--exec-path"
            || arg.starts_with("--exec-path=")
        {
            if allow_authorized_checkout && (arg == "-C" || arg.starts_with("-C")) {
                if arg == "-C" {
                    let Some(path) = args.get(index + 1).filter(|path| !path.trim().is_empty()) else {
                        return Err("git_checkout_target_invalid: -C requires a path".to_string());
                    };
                    let _ = path;
                    index += 2;
                } else {
                    index += 1;
                }
                continue;
            }
            return Err(
                "git_checkout_retarget_refused: F3 Git compatibility is bound to the exact assigned checkout; repository/executable retargeting options are not permitted"
                    .to_string(),
            );
        }
        if arg == "-c" {
            let Some(value) = args.get(index + 1) else {
                return Err("git_config_override_invalid: -c requires a config assignment".to_string());
            };
            let key = value.split_once('=').map(|(key, _)| key).unwrap_or(value);
            if key.eq_ignore_ascii_case("safe.directory") {
                return Err(
                    "git_safe_directory_override_refused: safe.directory is supplied only by Code Dweller as the exact assigned checkout; command-line overrides are not permitted"
                        .to_string(),
                );
            }
            index += 2;
            continue;
        }
        if let Some(value) = arg.strip_prefix("-c") {
            if !value.is_empty() {
                let key = value.split_once('=').map(|(key, _)| key).unwrap_or(value);
                if key.eq_ignore_ascii_case("safe.directory") {
                    return Err(
                        "git_safe_directory_override_refused: safe.directory is supplied only by Code Dweller as the exact assigned checkout; command-line overrides are not permitted"
                            .to_string(),
                    );
                }
            }
        }
        if arg == "--config-env" {
            let Some(value) = args.get(index + 1) else {
                return Err(
                    "git_config_env_override_invalid: --config-env requires name=ENVVAR"
                        .to_string(),
                );
            };
            let key = value.split_once('=').map(|(key, _)| key).unwrap_or(value);
            if key.eq_ignore_ascii_case("safe.directory") {
                return Err(
                    "git_safe_directory_override_refused: safe.directory is supplied only by Code Dweller as the exact assigned checkout; config-env overrides are not permitted"
                        .to_string(),
                );
            }
            index += 2;
            continue;
        }
        if let Some(value) = arg.strip_prefix("--config-env=") {
            let key = value.split_once('=').map(|(key, _)| key).unwrap_or(value);
            if key.eq_ignore_ascii_case("safe.directory") {
                return Err(
                    "git_safe_directory_override_refused: safe.directory is supplied only by Code Dweller as the exact assigned checkout; config-env overrides are not permitted"
                        .to_string(),
                );
            }
        }
        index += 1;
    }
    Ok(())
}

/// Resolve at most one Git `-C` option against the shell cwd and replace its
/// spelling with a canonical path before the child starts.
fn resolve_git_checkout_override(args: &mut Vec<String>, cwd: &Path) -> Result<Option<PathBuf>, String> {
    let Some((subcommand_index, _)) = crate::flint::semantics::git_subcommand(args) else {
        if args
            .iter()
            .any(|arg| arg == "-C" || (arg.starts_with("-C") && arg.len() > 2))
        {
            return Err("git_checkout_target_invalid: -C requires a supported subcommand".to_string());
        }
        return Ok(None);
    };
    let mut index = 0usize;
    let mut checkout = None::<(usize, bool, PathBuf)>;
    while index < subcommand_index {
        let arg = args[index].as_str();
        let checkout_value = if arg == "-C" {
            let value = args
                .get(index + 1)
                .map(String::as_str)
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| "git_checkout_target_invalid: -C requires a path".to_string())?;
            Some((value, true))
        } else {
            arg.strip_prefix("-C")
                .filter(|value| !value.is_empty())
                .map(|value| (value, false))
        };
        if let Some((value, separate)) = checkout_value {
            if checkout.is_some() {
                return Err("git_checkout_target_invalid: multiple -C paths are refused".to_string());
            }
            let path = PathBuf::from(value);
            let path = if path.is_absolute() { path } else { cwd.join(path) };
            let path = crate::paths::strip_windows_verbatim_prefix(
                path.canonicalize().map_err(|error| {
                    format!("git_checkout_target_invalid: resolve {value}: {error}")
                })?,
            );
            if !path.is_dir() {
                return Err(format!("git_checkout_target_invalid: {} is not a directory", path.display()));
            }
            checkout = Some((index, separate, path));
            index += if separate { 2 } else { 1 };
            continue;
        }
        index += match arg {
            "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--super-prefix"
            | "--config-env" | "--exec-path" => 2,
            _ => 1,
        };
    }
    let Some((index, separate, path)) = checkout else {
        return Ok(None);
    };
    let canonical = path.to_string_lossy().to_string();
    if separate {
        args[index + 1] = canonical;
    } else {
        args[index] = "-C".to_string();
        args.insert(index + 1, canonical);
    }
    Ok(Some(path))
}

/// A Git command operating on the assigned working directory is primary Git,
/// not a tracked-folder read. Main takeover custody changes the effective
/// checkout without changing Main's base checkout, so only the effective
/// permit-bound scope is allowed here. An explicit -C is permitted solely
/// when it names the *same* cwd: it cannot retarget within or outside that
/// scope, and cannot expand authority to Main's original checkout.
fn primary_git_target_within_effective_root(
    cwd: &Path,
    target: &Path,
    effective_root: &Path,
    explicit_checkout: bool,
) -> Result<bool, String> {
    let target_identity = crate::path_safety::resolve_for_containment(target);
    let root_identity = crate::path_safety::resolve_for_containment(effective_root);
    if !crate::path_safety::is_within(&target_identity, &root_identity) {
        return Ok(false);
    }
    if explicit_checkout
        && crate::path_safety::resolve_for_containment(cwd) != target_identity
    {
        return Err(
            "git_checkout_retarget_refused: -C may name the assigned cwd but cannot change repositories"
                .to_string(),
        );
    }
    Ok(true)
}

fn validate_tracked_git_read_only_invocation(args: &[String], cwd: &Path) -> Result<(), String> {
    validate_git_invocation(args, true)?;
    if !crate::flint::semantics::git_read_only_invocation(args, cwd) {
        return Err("git_read_only_denied: tracked repositories allow only classified local inspection".to_string());
    }
    let subcommand_index = crate::flint::semantics::git_subcommand(args)
        .map(|(index, _)| index)
        .ok_or_else(|| "git_read_only_denied: inspection subcommand is required".to_string())?;
    for arg in &args[..subcommand_index] {
        if arg == "-c"
            || arg.starts_with("-c")
            || arg == "--config-env"
            || arg.starts_with("--config-env=")
        {
            return Err("git_read_only_denied: command-line Git config overrides are refused for tracked repositories".to_string());
        }
    }
    Ok(())
}

/// Cheap, read-only target preflight before recursive resource accounting or
/// capacity admission. This is NEVER launch authority: the full guarded Git
/// check and current permit revalidation run again at the spawn boundary.
pub(crate) fn preflight_git_target_scope(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    cwd: &Path,
    args: &[String],
    checkout_override: Option<&Path>,
) -> Result<(), String> {
    let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, session_id)
        .map_err(|error| format!("Git target assignment unavailable: {error:?}"))?;
    let target = checkout_override.unwrap_or(cwd);
    if primary_git_target_within_effective_root(
        cwd,
        target,
        Path::new(&assignment.effective_root),
        checkout_override.is_some(),
    )? {
        return Ok(());
    }
    if let Some(grant) = target_is_additional_writable_root(paths, session_id, target)? {
        if grant.read_only {
            validate_tracked_git_read_only_invocation(args, target)?;
        }
        let repo = crate::host_git::repository_root(target)?;
        if !crate::path_safety::is_within(
            &crate::path_safety::resolve_for_containment(&repo),
            &grant.root,
        ) {
            return Err(format!(
                "git_checkout_retarget_refused: repository root is outside the additional folder grant {}", grant.root
            ));
        }
        return Ok(());
    }
    if checkout_override.is_none() {
        return Err("git_read_only_cwd_refused: use git -C for an explicitly tracked repository".to_string());
    }
    validate_tracked_git_read_only_invocation(args, target)?;
    let tracked = crate::tracked_folders::tracked_folder_for_git_cwd(paths, session_id, target)
        .map_err(|error| format!("git_read_only_denied: {error:?}"))?;
    let repo = crate::host_git::repository_root(target)?;
    crate::tracked_folders::ensure_git_repository_within_tracked_folder(paths, &tracked, &repo)
        .map_err(|error| format!("git_read_only_denied: {error:?}"))
}

/// Only a small, fully recognized inspection syntax receives a shared source
/// lease. Flint's broader read-only classifier protects the tracked-folder
/// authority boundary but can accept unknown flags on a read subcommand;
/// those invocations retain exclusive coordination rather than receiving an
/// optimistic concurrent-read classification.
fn git_shared_read_lease_eligible(args: &[String], cwd: &Path) -> bool {
    // Git version probes do not inspect or change a checkout. Previously they
    // unnecessarily took an exclusive source lease and could stale while a
    // separate build held that lease.
    if args.len() == 1 && args[0] == "--version" {
        return true;
    }
    if !crate::flint::semantics::git_read_only_invocation(args, cwd) {
        return false;
    }
    let Some((index, subcommand)) = crate::flint::semantics::git_subcommand(args) else {
        return false;
    };
    args[index + 1..].iter().all(|arg| match subcommand.as_str() {
        "status" => matches!(
            arg.as_str(),
            "--porcelain" | "--porcelain=v1" | "--porcelain=v2" | "--short" | "-s"
                | "-sb" | "--branch" | "-b" | "-uno" | "--untracked-files=no"
                | "--untracked-files=normal" | "--untracked-files=all"
        ),
        "log" => matches!(arg.as_str(), "--oneline" | "--no-decorate" | "HEAD")
            || arg.strip_prefix('-').is_some_and(|digits| {
                !digits.is_empty() && digits.chars().all(|digit| digit.is_ascii_digit())
            }),
        "rev-parse" => matches!(
            arg.as_str(),
            "HEAD" | "--show-toplevel" | "--is-inside-work-tree" | "--show-prefix"
                | "--git-dir" | "--absolute-git-dir" | "--verify"
        ),
        _ => false,
    })
}

pub(crate) fn validate_rustup_read_only_invocation(
    program: &Path,
    args: &[String],
) -> Result<(), String> {
    if !(executable_basename_is(program, "rustup.exe")
        || executable_basename_is(program, "rustup"))
    {
        return Ok(());
    }
    // Rustup permits a leading +toolchain selector as well as top-level
    // install/uninstall aliases. A blacklist is brittle. F3 needs discovery
    // and proxy compatibility, so admit only the small read-only surface.
    let mut words = args
        .iter()
        .filter(|arg| !arg.starts_with('-') && !arg.starts_with('+'));
    let Some(command) = words.next().map(String::as_str) else {
        return Ok(());
    };
    let read_only = match command {
        "show" | "check" | "which" => true,
        "toolchain" | "component" | "target" => {
            words.next().is_some_and(|sub| sub == "list")
        }
        _ => false,
    };
    if read_only {
        Ok(())
    } else {
        Err(
            "rustup_mutation_refused: F3 exposes installed Rust toolchains as shared read/execute state; only rustup show/check/which and list operations are permitted"
                .to_string(),
        )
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
    spawn_assigned_external_program_with_lifecycle(
        paths, session_id, authority, program, expected_sha256, args, cwd,
        envs, stdin, timeout, upstream_cancel, sink, None,
    )
}

/// Durable, path-free phase timings for expensive Flint launches. A short or
/// rejected preflight can exit without writing; slow early refusals are
/// recorded through Drop, not skipped just because no subprocess existed.
struct FlintLaunchTiming<'a> {
    paths: &'a crate::paths::CodeDwellerPaths,
    session_id: &'a str,
    owner_id: Option<String>,
    outcome: &'static str,
    started: std::time::Instant,
    last: std::time::Instant,
    active_stage: &'static str,
    stages: Vec<(&'static str, u128)>,
}

impl<'a> FlintLaunchTiming<'a> {
    fn new(paths: &'a crate::paths::CodeDwellerPaths, session_id: &'a str) -> Self {
        let now = std::time::Instant::now();
        Self { paths, session_id, owner_id: None, outcome: "returned_early", started: now, last: now, active_stage: "git_scope_preflight", stages: Vec::new() }
    }

    fn advance(&mut self, next_stage: &'static str) {
        let now = std::time::Instant::now();
        self.stages.push((self.active_stage, now.duration_since(self.last).as_millis()));
        self.last = now;
        self.active_stage = next_stage;
    }

    fn subprocess_returned(
        &mut self,
        process_started: Option<std::time::Instant>,
        root_exited: Option<std::time::Instant>,
    ) {
        let finished = std::time::Instant::now();
        if let Some(started) = process_started {
            self.stages.push(("subprocess_until_started", started.saturating_duration_since(self.last).as_millis()));
            if let Some(exited) = root_exited {
                self.stages.push(("process_until_root_exit", exited.saturating_duration_since(started).as_millis()));
                self.stages.push(("post_exit_drain_and_cleanup", finished.saturating_duration_since(exited).as_millis()));
            } else {
                self.stages.push(("process_and_output_drain", finished.saturating_duration_since(started).as_millis()));
            }
        } else {
            self.stages.push(("subprocess_before_start_or_failed", finished.duration_since(self.last).as_millis()));
        }
        self.last = finished;
        self.active_stage = "cleanup_and_finalization";
    }
}

impl Drop for FlintLaunchTiming<'_> {
    fn drop(&mut self) {
        let total_ms = self.started.elapsed().as_millis();
        if total_ms < 1_000 {
            return;
        }
        self.advance("return_to_caller");
        let _ = crate::execution_stream::append_daily_log_line(
            self.paths,
            &serde_json::json!({
                "type": "flintLaunchStageTiming",
                "timestamp": chrono::Local::now().to_rfc3339(),
                "sessionId": self.session_id,
                "executionOwnerId": self.owner_id,
                "outcome": self.outcome,
                "totalMs": total_ms,
                "stages": self.stages.iter()
                    .map(|(stage, millis)| serde_json::json!({"stage": stage, "elapsedMs": millis}))
                    .collect::<Vec<_>>()
            }),
        );
    }
}

#[cfg(test)]
mod flint_launch_timing_tests {
    use super::FlintLaunchTiming;

    #[test]
    fn slow_launch_records_stage_durations_without_command_or_paths() {
        let dir = tempfile::TempDir::new().unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(dir.path().to_path_buf());
        std::fs::create_dir_all(&paths.logs).unwrap();
        let mut timing = FlintLaunchTiming::new(&paths, "sess-timing");
        timing.started -= std::time::Duration::from_secs(2);
        timing.advance("resource_admission");
        drop(timing);

        let log = std::fs::read_to_string(
            crate::execution_stream::current_daily_log_path(&paths),
        ).unwrap();
        let event: serde_json::Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        assert_eq!(event["type"], "flintLaunchStageTiming");
        assert_eq!(event["sessionId"], "sess-timing");
        assert!(event["timestamp"].as_str().is_some());
        assert!(event["totalMs"].as_u64().unwrap() >= 2_000);
        assert_eq!(event["stages"][0]["stage"], "git_scope_preflight");
        assert!(event["stages"][0]["elapsedMs"].is_number());
        assert_eq!(event["stages"][1]["stage"], "resource_admission");
        assert!(!log.contains("password"));
        assert!(!log.contains(&dir.path().to_string_lossy().to_string()));
    }

    #[test]
    fn slow_scope_refusal_stays_attributed_to_the_failed_phase() {
        let dir = tempfile::TempDir::new().unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(dir.path().to_path_buf());
        std::fs::create_dir_all(&paths.logs).unwrap();
        let mut timing = FlintLaunchTiming::new(&paths, "sess-refused");
        timing.started -= std::time::Duration::from_secs(2);
        timing.last -= std::time::Duration::from_secs(2);
        drop(timing);

        let log = std::fs::read_to_string(crate::execution_stream::current_daily_log_path(&paths)).unwrap();
        let event: serde_json::Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        assert_eq!(event["stages"][0]["stage"], "git_scope_preflight");
        assert!(event["stages"][0]["elapsedMs"].as_u64().unwrap() >= 2_000);
        assert_eq!(event["outcome"], "returned_early");
    }

    #[test]
    fn process_exit_timing_separates_spawn_execution_and_drain() {
        let dir = tempfile::TempDir::new().unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(dir.path().to_path_buf());
        let mut timing = FlintLaunchTiming::new(&paths, "sess-process");
        let now = std::time::Instant::now();
        timing.last = now - std::time::Duration::from_millis(500);
        timing.subprocess_returned(
            Some(now - std::time::Duration::from_millis(350)),
            Some(now - std::time::Duration::from_millis(200)),
        );
        assert_eq!(timing.stages[0].0, "subprocess_until_started");
        assert_eq!(timing.stages[1].0, "process_until_root_exit");
        assert_eq!(timing.stages[2].0, "post_exit_drain_and_cleanup");
        assert_eq!(timing.stages[0].1, 150);
        assert_eq!(timing.stages[1].1, 150);
        assert!(timing.stages[2].1 >= 200);
    }
}

/// How long a launch holds the workspace mutation lease.
///
/// `Command` is the ordinary external-command lane: the exclusive lease is held
/// for the whole child lifetime, because the child may write source. `Daemon`
/// is the approved language-server lane: the same exclusive lease serializes
/// the launch window (permit, containment provisioning, spawn) and is released
/// at the process `Started` seam. A language server only reads the checkout, so
/// holding exclusivity for its whole lifetime would block every other language
/// server and every source write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkspaceLeasePolicy {
    Command,
    Daemon,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_assigned_external_program_with_lifecycle(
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
    lifecycle: Option<crate::agent_subprocess::ProcessLifecycleSink>,
) -> Result<crate::agent_subprocess::AgentSubprocessOutput, String> {
    spawn_assigned_program_with_lease_policy(
        paths, session_id, authority, program, expected_sha256, args, cwd, envs, stdin,
        timeout, upstream_cancel, sink, lifecycle, WorkspaceLeasePolicy::Command, None,
    )
}

/// Purpose-bound daemon lane for approved language servers.
///
/// The only way in is an `ApprovedDaemonLaunch`, which can be built only from a
/// verified installed executable pin plus a real broker/operator launch grant.
/// The general external-command classifier is untouched: an arbitrary
/// executable still takes the ordinary command lane and its full-lifetime
/// lease.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_approved_daemon_program_with_lifecycle(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    approved: crate::flint_lsp_host::daemon::ApprovedDaemonLaunch,
    stdin: Box<dyn Read + Send>,
    timeout: Option<std::time::Duration>,
    upstream_cancel: Option<crate::agent_subprocess::CancelCheck>,
    sink: Option<crate::agent_subprocess::OutputSink>,
    lifecycle: Option<crate::agent_subprocess::ProcessLifecycleSink>,
) -> Result<crate::agent_subprocess::AgentSubprocessOutput, String> {
    // Revalidate the ACTUAL current containment posture immediately before
    // resume. A posture that changed since the decision was approved is a
    // refusal, never a silent downgrade to a weaker backend.
    let current = crate::execution_containment::resolve_containment(paths, Some(session_id));
    if current.requires_uncontained_execution() {
        return Err(format!(
            "daemon_launch_denied: {}",
            current
                .unavailable_detail()
                .unwrap_or(crate::execution_containment::CONTAINMENT_UNAVAILABLE)
        ));
    }
    if current.authorized_mode(true)? != approved.authority().containment {
        return Err(
            "daemon_launch_denied: containment posture changed since the launch was approved"
                .to_string(),
        );
    }
    spawn_assigned_program_with_lease_policy(
        paths, session_id, approved.authority(), approved.executable().to_path_buf(),
        approved.executable_sha256(), approved.args().to_vec(),
        approved.working_directory().to_path_buf(), approved.environment().to_vec(),
        stdin, timeout, upstream_cancel, sink, lifecycle, WorkspaceLeasePolicy::Daemon, None,
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_assigned_program_with_lease_policy(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    authority: &FlintWorkerExecutionAuthority,
    program: PathBuf,
    expected_sha256: &str,
    mut args: Vec<String>,
    cwd: PathBuf,
    envs: Vec<(String, String)>,
    stdin: Box<dyn Read + Send>,
    timeout: Option<std::time::Duration>,
    upstream_cancel: Option<crate::agent_subprocess::CancelCheck>,
    sink: Option<crate::agent_subprocess::OutputSink>,
    lifecycle: Option<crate::agent_subprocess::ProcessLifecycleSink>,
    lease_policy: WorkspaceLeasePolicy,
    before_native_launch: Option<&mut dyn FnMut() -> Result<(), String>>,
) -> Result<crate::agent_subprocess::AgentSubprocessOutput, String> {
    // Timing is recorded as one local technical event per slow child command.
    // Deliberately omit commands, file paths, credentials, and command output.
    // In particular, a rejection before process creation must still record
    // which host stage took the time.
    let mut timing = FlintLaunchTiming::new(paths, session_id);
    validate_rustup_read_only_invocation(&program, &args)?;
    let git_invocation = is_git_executable(&program);
    // A shell can invoke Git without the host seeing `git` as the program.
    // Give it the same exact-checkout compatibility environment.
    let git_env_invocation = git_invocation || is_msys_shell(&program);
    let git_checkout_override = if git_invocation {
        let checkout = resolve_git_checkout_override(&mut args, &cwd)?;
        validate_git_invocation(&args, checkout.is_some())?;
        checkout
    } else {
        None
    };
    if git_invocation {
        preflight_git_target_scope(
            paths,
            session_id,
            &cwd,
            &args,
            git_checkout_override.as_deref(),
        )?;
    }
    timing.advance("resource_admission");
    // The Git read classifier rejects unknown, writing, config and external
    // forms. Anything less certain retains the exclusive mutation lease.
    let proven_read_only_git = before_native_launch.is_none() && git_invocation && git_shared_read_lease_eligible(&args, &cwd);
    let resource_mode = if proven_read_only_resource_inspection(&program, &args, &cwd) {
        crate::worker_execution::ResourceAdmissionMode::ReadOnlyInspection
    } else {
        crate::worker_execution::ResourceAdmissionMode::PotentialGrowth
    };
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
        resource_mode,
    )?;
    timing.advance("durable_permit_and_capacity");
    let worker_cancel = resource_monitor.cancel_check();
    // A daemon is admitted as a managed service: same assignment proof,
    // permit, containment and capacity queue, but recorded under the separate
    // bounded service cap so a long-lived server never holds the ordinary
    // execution slot a `run_command` needs. Ordinary commands are unchanged.
    // Explicit fn-pointer type: the two entry points are distinct fn items and
    // must unify to one callable here.
    let prepare: fn(
        &crate::paths::CodeDwellerPaths,
        &str,
        crate::worker_execution::WorkerExecutionRoute,
        &str,
        &str,
        crate::execution_containment::ContainmentMode,
        Option<crate::agent_subprocess::CancelCheck>,
        bool,
    ) -> Result<Option<crate::worker_execution::PreparedWorkerExecutionLaunch>, String> =
        match lease_policy {
            WorkspaceLeasePolicy::Command => {
                crate::worker_execution::prepare_worker_execution_launch_with_cancel_and_containment
            }
            WorkspaceLeasePolicy::Daemon => {
                crate::worker_execution::prepare_managed_service_launch_with_cancel_and_containment
            }
        };
    let mut launch = prepare(
        paths,
        session_id,
        authority.route,
        &authority.permission_fingerprint,
        &authority.command_fingerprint,
        authority.containment,
        Some(worker_cancel.clone()),
        // A queued command has not executed. Re-admit it if the only drift
        // is another owner's completed source-mutation epoch, while keeping
        // its permission, command and assignment authority unchanged.
        true,
    )?
    .ok_or_else(|| {
        "execution_assignment_unavailable: assigned Flint execution produced no strict launch"
            .to_string()
    })?;
    timing.advance("workspace_lease");
    let owner_id = launch.owner_id.clone();
    timing.owner_id = Some(owner_id.clone());
    let mutation_domain = crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
        paths,
        session_id,
    )?
    .ok_or_else(|| "assigned execution owner has no workspace mutation domain".to_string())?;
    let mutation_lease = match if proven_read_only_git {
        crate::worker_workspace::acquire_workspace_read_lease_for_domain_with_cancel(
            &mutation_domain, Some(worker_cancel.clone()),
        )
    } else {
        crate::worker_workspace::acquire_workspace_mutation_lease_for_domain_with_cancel(
            &mutation_domain, Some(worker_cancel.clone()),
        )
    } {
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
    // A daemon holds the same exclusive lease only across its launch window: the
    // lease is released at the process `Started` seam below, so a running
    // language server never blocks another language server or a source write.
    let (mutation_lease, daemon_lease) = match lease_policy {
        WorkspaceLeasePolicy::Command => (
            Some(crate::worker_execution::background_handoff::HeldLease::new(
                paths, &owner_id, authority.background_handle.as_deref(), &mutation_domain, mutation_lease,
            )),
            None,
        ),
        WorkspaceLeasePolicy::Daemon => (
            None,
            Some(Arc::new(Mutex::new(Some(mutation_lease)))),
        ),
    };
    timing.advance("git_authority");
    // Both a proven read and a potentially mutating command have acquired
    // their authoritative workspace lease by this point. Reissue a permit
    // only for a monotonic source-revision change, never for a changed grant,
    // target, command, containment or workspace projection. In particular,
    // `bun test` may queue behind `bun run build` without failing spuriously.
    let post_wait_check = crate::worker_execution::revalidate_or_refresh_launching_source_revision(
        paths,
        &owner_id,
        launch.owner_revision,
        &authority.permission_fingerprint,
        &authority.command_fingerprint,
    )
    .map(Some);
    if let Err(error) = &post_wait_check {
        crate::worker_execution::finalize_execution_owner(
            paths,
            &owner_id,
            launch.owner_revision,
            crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
            &format!("execution permit became stale after mutation-domain wait: {error}"),
        )?;
        return Err(error.clone());
    }
    if let Ok(Some(refreshed)) = post_wait_check {
        launch.owner_revision = refreshed.revision;
        launch.permit_id = refreshed.permit.permit_id;
    }
    let git_authority = (|| -> Result<
        (
            Option<PathBuf>,
            Option<TrackedGitLaunchAuthority>,
            Option<crate::host_git::GuardedCommand>,
        ),
        String,
    > {
        if !git_invocation {
            if is_msys_shell(&program) {
                let safe_root = crate::runtime_facade::git_safe_directory_root(Path::new(
                    &launch.effective_root,
                ))
                .map_err(|error| format!("resolve shell Git safe.directory root: {error}"))?;
                return Ok((Some(safe_root), None, None));
            }
            return Ok((None, None, None));
        }
        let target = git_checkout_override.as_deref().unwrap_or(&cwd);
        if primary_git_target_within_effective_root(
            &cwd,
            target,
            Path::new(&launch.effective_root),
            git_checkout_override.is_some(),
        )? {
            let safe_root = crate::host_git::safe_directory_root(target)?;
            return Ok((Some(safe_root), None, None));
        }
        if let Some(grant) =
            target_is_additional_writable_root(paths, session_id, target)?
        {
            if grant.read_only {
                validate_tracked_git_read_only_invocation(&args, target)?;
            }
            let safe_root = crate::host_git::safe_directory_root(target)?;
            if !crate::path_safety::is_within(
                &crate::path_safety::resolve_for_containment(&safe_root),
                &grant.root,
            ) {
                return Err(format!(
                    "git_checkout_retarget_refused: repository root is outside the additional folder grant {}", grant.root
                ));
            }
            if grant.read_only {
                let guard = crate::host_git::command_in_root(target, Some(Path::new(&grant.root)))?;
                return Ok((Some(safe_root), None, Some(guard)));
            }
            return Ok((Some(safe_root), None, None));
        }
        if git_checkout_override.is_none() {
            return Err(
                "git_read_only_cwd_refused: use git -C for an explicitly tracked repository"
                    .to_string(),
            );
        }
        validate_tracked_git_read_only_invocation(&args, target)?;
        let tracked = crate::tracked_folders::tracked_folder_for_git_cwd(
            paths,
            session_id,
            target,
        )
        .map_err(|error| format!("git_read_only_denied: {error:?}"))?;
        let repository_root = crate::host_git::repository_root(target)?;
        crate::tracked_folders::ensure_git_repository_within_tracked_folder(
            paths,
            &tracked,
            &repository_root,
        )
        .map_err(|error| format!("git_read_only_denied: {error:?}"))?;
        let config_guard =
            crate::host_git::command_in_root(target, Some(&tracked.canonical_path))?;
        Ok((
            Some(repository_root.clone()),
            Some(TrackedGitLaunchAuthority {
                root: tracked,
                cwd: target.to_path_buf(),
                repository_root,
            }),
            Some(config_guard),
        ))
    })();
    let (git_safe_directory_root, tracked_git_authority, _git_config_guard) = match git_authority {
        Ok(authority) => authority,
        Err(error) => {
            drop(mutation_lease);
            let _ = resource_monitor.resource_interruption_reason();
            crate::worker_execution::finalize_execution_owner(
                paths,
                &owner_id,
                launch.owner_revision,
                crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                &format!("Git repository authority refused before launch: {error}"),
            )?;
            return Err(error);
        }
    };
    timing.advance("sandbox_account_and_ordinary_acl");
    let launch_sink = if let Some(background_handle) = authority.background_handle.clone() {
        crate::worker_execution::background_execution_launch_identity_sink(
            paths.clone(),
            launch.owner_id.clone(),
            launch.owner_revision,
            background_handle,
            lifecycle.is_some(),
        )
    } else {
        crate::worker_execution::execution_launch_identity_sink(
            paths.clone(),
            launch.owner_id.clone(),
            launch.owner_revision,
        )
    };
    // CONTAINMENT: the dedicated-user backend (F3 production route) is used
    // ONLY for a launch whose permission resolution authorized containment.
    // `Host` means the Containment setting is off (or the requirement was
    // satisfied by `uncontained_execution` authority): nothing in the sandbox
    // account / shared-toolchain ACL system is provisioned, inspected,
    // reconciled or repaired here, and the process runs under the normal
    // logged-in host account.
    //
    // When containment IS requested, no silent fallback exists: ANY
    // provisioning/logon/token failure finalizes RejectedBeforeLaunch and is
    // reported with the typed `containment_unavailable` code — a containment
    // failure, never a permission denial.
    let contained = authority.containment == crate::execution_containment::ContainmentMode::Contained;
    // Proof that no target process exists yet: containment failures raised
    // below are retryable (returnable to permission resolution for host
    // execution) only while this proof is alive. It is dropped at the spawn
    // seam so a host retry can never run the command twice.
    let pre_process = PreProcessProof(());
    #[cfg(windows)]
    let dedicated_user = if !contained {
        None
    } else {
        match provision_dedicated_user_for_launch(paths, session_id, &owner_id, launch.owner_revision) {
            Ok(launch) => launch,
            Err(error) => {
                drop(mutation_lease);
                let _ = resource_monitor.resource_interruption_reason();
                let evidence = containment_unavailable_before_process(
                    &pre_process,
                    format!("dedicated-user backend: {error}"),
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
        }
    };
    timing.advance("runtime_facade");
    #[cfg(not(windows))]
    let dedicated_user: Option<crate::agent_subprocess::DedicatedUserLaunch> = None;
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
    // Per-execution runtime facade (design §10) is containment machinery:
    // disposable TEMP, facade HOME/AppData, workspace-owned caches. The facade
    // wins over every caller env for routed keys — the sandbox never sees the
    // real-user profile. It is created only for a contained launch; a host
    // launch keeps the normal logged-in profile and touches no containment
    // state. Facade setup failure fails the launch closed (no fallback to
    // real-user runtime paths). The facade is removed after spawn returns;
    // leftovers from crashes are reaped at startup.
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
                let evidence = containment_unavailable_before_process(
                    &pre_process,
                    format!("runtime facade unavailable: {error}"),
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
        }
    };
    timing.advance("runtime_facade_acl");
    #[cfg(windows)]
    let facade_access: Option<RuntimeFacadeAccessLease> = match (
        facade.as_ref(),
        dedicated_user.as_ref(),
    ) {
        (Some(facade_ref), Some(dedicated)) => {
            match grant_runtime_facade_access(paths, session_id, &launch, dedicated, facade_ref) {
                Ok(lease) => Some(lease),
                Err(error) => {
                    let facade_cleanup = remove_execution_facade_opt(&facade);
                    let evidence = containment_unavailable_before_process(
                        &pre_process,
                        match facade_cleanup {
                            Ok(()) => format!("runtime facade authority unavailable: {error}"),
                            Err(cleanup_error) => format!(
                                "runtime facade authority unavailable: {error}; facade cleanup also failed: {cleanup_error}"
                            ),
                        },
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
            }
        }
        (Some(_), None) => {
            let _ = remove_execution_facade_opt(&facade);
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
        (None, _) => None,
    };
    #[cfg(not(windows))]
    let facade_access: Option<()> = None;
    timing.advance("environment_and_permit_revalidation");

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
        let access_cleanup = release_runtime_facade_access_opt(paths, facade_access);
        let facade_cleanup = remove_execution_facade_opt(&facade);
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
    // Runtime-facade and shared-toolchain environment projection are containment
    // machinery: they exist only for the contained launch. A host launch keeps
    // the normal logged-in environment and never touches the sandbox toolchain
    // ledger (so an unrelated broken entry there cannot affect it).
    let envs = match facade.as_ref() {
        Some(facade) => crate::runtime_facade::apply_facade_env(envs, facade),
        None => envs,
    };
    #[cfg(windows)]
    let envs = if contained {
        match crate::sandbox_account::apply_sandbox_shared_toolchain_env(
            &paths.data_root,
            &cwd,
            &program,
            &mut args,
            envs,
        ) {
            Ok(envs) => envs,
            Err(error) => {
                let access_cleanup = release_runtime_facade_access_opt(paths, facade_access);
                let facade_cleanup = remove_execution_facade_opt(&facade);
                let evidence = containment_unavailable_before_process(
                    &pre_process,
                    format!(
                        "shared toolchain environment projection failed: {error}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
                    ),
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
        }
    } else {
        envs
    };
    #[cfg(not(windows))]
    let envs = envs;
    let envs = if git_env_invocation {
        match git_safe_directory_root.as_ref() {
            Some(safe_root) => match crate::runtime_facade::apply_git_compat_env(envs, safe_root) {
                Ok(envs) => envs,
                Err(error) => {
                    let access_cleanup = release_runtime_facade_access_opt(paths, facade_access);
                    let facade_cleanup = remove_execution_facade_opt(&facade);
                    let evidence = format!(
                        "Git compatibility environment projection failed: {error}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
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
            },
            None => {
                let access_cleanup = release_runtime_facade_access_opt(paths, facade_access);
                let facade_cleanup = remove_execution_facade_opt(&facade);
                let evidence = format!(
                    "Git target authority produced no safe.directory root; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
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
        }
    } else {
        envs
    };
    // The authoritative owner/permit/assignment binding the dedicated-user
    // runner must prove. Built from the durable execution owner + its permit
    // (both revalidated above); `RunnerAuthorityBinding::new` refuses
    // placeholders, so the runner handshake can only ever prove real
    // execution authority.
    let runner_authority = match launch.runner_authority_binding() {
        Ok(binding) => binding,
        Err(error) => {
            let access_cleanup = release_runtime_facade_access_opt(paths, facade_access);
            let facade_cleanup = remove_execution_facade_opt(&facade);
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
    timing.advance("cargo_target_wait");
    let cargo_target_key = cargo_target_conflict_key(&program, &args, &cwd, &envs);
    let cargo_target_lease = if let Some(key) = cargo_target_key {
        match acquire_cargo_target_lease(key.clone(), &worker_cancel) {
            Ok(lease) => Some(lease),
            Err(error) => {
                let access_cleanup = release_runtime_facade_access_opt(paths, facade_access);
                let facade_cleanup = remove_execution_facade_opt(&facade);
                drop(mutation_lease);
                let evidence = format!(
                    "Cargo target conflict wait ended before launch for {key}: {error}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
                );
                crate::worker_execution::finalize_execution_owner(
                    paths,
                    &owner_id,
                    launch.owner_revision,
                    crate::worker_execution::ExecutionFinalizationKind::CancelledBeforeLaunch,
                    &evidence,
                )?;
                return Err(evidence);
            }
        }
    } else {
        None
    };
    timing.advance("git_metadata_authority");
    // A Cargo conflict wait can be arbitrarily longer than ordinary setup.
    // Revalidate the exact permit/assignment after that queue boundary and
    // before opening a source mutation epoch or resuming the target process.
    if let Err(error) = crate::worker_execution::revalidate_launching_execution(
        paths,
        &owner_id,
        &authority.permission_fingerprint,
        &authority.command_fingerprint,
    ) {
        let access_cleanup = release_runtime_facade_access_opt(paths, facade_access);
        let facade_cleanup = remove_execution_facade_opt(&facade);
        drop(cargo_target_lease);
        drop(mutation_lease);
        let evidence = format!(
            "execution permit became stale during Cargo target conflict wait: {error}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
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
    // Only a command whose Flint semantics can mutate workspace source owns a
    // source-mutation epoch. Proven reads (rg/sed/wc/etc., plus Git's stricter
    // read-only subset) bind to the current revision without incrementing it.
    // This prevents one read from making a sibling read's queued permit stale.
    let requires_source_mutation_epoch =
        before_native_launch.is_some() || external_invocation_requires_source_mutation_epoch(&program, &args, &cwd);
    let mut source_mutation_epoch = if requires_source_mutation_epoch {
        match crate::workspace_assignment::begin_source_mutation_epoch_for_owner(paths, session_id) {
            Ok(epoch) => Some(epoch),
            Err(error) => {
                let access_cleanup = release_runtime_facade_access_opt(paths, facade_access);
                let facade_cleanup = remove_execution_facade_opt(&facade);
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
        }
    } else {
        None
    };
    let base_pre_resume_check = pre_resume_authority_check(
        paths,
        &owner_id,
        &authority.permission_fingerprint,
        &authority.command_fingerprint,
        source_mutation_epoch.as_ref().map(|epoch| epoch.opened_revision()),
        tracked_git_authority.clone(),
        contained,
    );
    let expected_settings = authority.execution_settings_revision;
    let settings_paths = paths.clone();
    let pre_resume_authority_check: crate::agent_subprocess::PreResumeAuthorityCheck = Arc::new(move || {
        let guard = base_pre_resume_check()?;
        if let Some(revision) = expected_settings {
            if crate::execution_containment::read_settings(&settings_paths)?.revision != revision {
                return Err("execution_settings_changed: the authorized shell/containment selection changed before resume; reissue the command".into());
            }
        }
        Ok(guard)
    });
    let private_git_metadata = if git_invocation && contained {
        let acquire = if let Some(tracked) = tracked_git_authority.as_ref() {
            crate::worker_execution::acquire_tracked_folder_git_read_access(
                paths,
                session_id,
                &launch,
                &tracked.root,
                &tracked.cwd,
                &tracked.repository_root,
            )
        } else {
            crate::worker_execution::acquire_private_git_metadata_access(
                paths,
                session_id,
                &launch,
                &args,
            )
        };
        match acquire {
            Ok(acquired) => acquired,
            Err(error) => {
                let close_epoch = source_mutation_epoch
                    .as_mut()
                    .map(|epoch| epoch.close())
                    .transpose();
                let access_cleanup = release_runtime_facade_access_opt(paths, facade_access);
                let facade_cleanup = remove_execution_facade_opt(&facade);
                drop(mutation_lease);
                let evidence = format!(
                    "Git repository read/write metadata authority unavailable: {error}; sourceEpochClose={close_epoch:?}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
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
        }
    } else {
        false
    };
    #[cfg(windows)]
    let mut ancestor_metadata = if let Some(dedicated) = dedicated_user.as_ref().filter(|_| git_invocation) {
        let mut roots = vec![cwd.clone()];
        if let Some(identity) = crate::worker_execution::load_worker_containment_identity(paths, session_id)? {
            if let Some(metadata) = identity.private_git_metadata {
                roots.extend(metadata.read_paths.iter().chain(&metadata.write_paths).map(|path| PathBuf::from(&path.path)));
            }
        }
        match crate::sandbox_account::ancestor_metadata::Guard::acquire(paths, &owner_id, dedicated, &roots) {
            Ok(guard) => Some(guard),
            Err(error) => {
                let _ = source_mutation_epoch.as_mut().map(|epoch| epoch.close());
                let _ = crate::worker_execution::release_private_git_metadata_access(paths, session_id);
                crate::worker_execution::finalize_execution_owner(paths, &owner_id, launch.owner_revision,
                    crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                    &format!("ancestor metadata authority unavailable: {error}"))?;
                return Err(format!("ancestor metadata authority unavailable: {error}"));
            }
        }
    } else { None };
    if let Some(prepare_native) = before_native_launch {
        if let Err(error) = prepare_native() {
            let close_epoch = source_mutation_epoch.as_mut().map(|epoch| epoch.close()).transpose();
            let git_cleanup = if private_git_metadata {
                crate::worker_execution::release_private_git_metadata_access(paths, session_id).err()
            } else { None };
            #[cfg(windows)]
            let ancestor_cleanup = ancestor_metadata.as_mut().and_then(|guard| guard.close().err());
            #[cfg(not(windows))]
            let ancestor_cleanup: Option<String> = None;
            let access_cleanup = release_runtime_facade_access_opt(paths, facade_access);
            let facade_cleanup = remove_execution_facade_opt(&facade);
            let evidence = format!("native redirection preparation refused: {error}; sourceEpochClose={close_epoch:?}; gitMetadataCleanup={git_cleanup:?}; ancestorMetadataCleanup={ancestor_cleanup:?}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}");
            crate::worker_execution::finalize_execution_owner(paths, &owner_id, launch.owner_revision,
                crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch, &evidence)?;
            return Err(evidence);
        }
    }
    timing.advance("subprocess_until_started");
    // The spawn seam consumes the pre-process proof: from here on a process
    // may exist, so no failure can be retried on the host. This is the
    // structural guarantee that one authorized action can never run twice.
    drop(pre_process);
    let process_started = Arc::new(std::sync::OnceLock::new());
    let process_started_for_sink = process_started.clone();
    let root_exited = Arc::new(std::sync::OnceLock::new());
    let root_exited_for_sink = root_exited.clone();
    let background_resume = mutation_lease.as_ref().map(|lease| lease.resume_sink());
    let timed_lifecycle: crate::agent_subprocess::ProcessLifecycleSink = Arc::new(move |event| {
        match event {
            crate::agent_subprocess::ProcessLifecycleEvent::Started { .. } => {
                let _ = process_started_for_sink.set(std::time::Instant::now());
                if let Some(resume) = background_resume.as_ref() { resume(); }
                // Daemon lane: the launch window is over. Release the exclusive
                // workspace lease so other language servers and source writes
                // proceed while this server runs.
                if let Some(slot) = daemon_lease.as_ref() {
                    if let Ok(mut held) = slot.lock() { held.take(); }
                }
            }
            crate::agent_subprocess::ProcessLifecycleEvent::RootExited { .. } => {
                let _ = root_exited_for_sink.set(std::time::Instant::now());
            }
        }
        if let Some(observer) = lifecycle.as_ref() {
            observer(event);
        }
    });
    let spawn = || crate::agent_subprocess::spawn_agent_program_strict_blocking_with_sink_identity_and_dedicated_user_and_lifecycle(
        program,
        args,
        cwd,
        envs,
        stdin,
        timeout,
        Some(expected_sha256),
        launch.workspace_sid.as_deref(),
        launch.source_workspace_sid.as_deref(),
        Some(launch.job_object_identity),
        Some(launch_sink),
        sink,
        Some(worker_cancel),
        dedicated_user,
        Some(runner_authority),
        Some(pre_resume_authority_check),
        Some(timed_lifecycle),
    );
    let permission_mode = crate::sessions::session_permission_mode(paths, session_id).ok();
    let workspace_posture = crate::workspace_assignment::resolve_execution_assignment(paths, session_id)
        .ok().map(|assignment| serde_json::json!({
            "placement": assignment.placement,
            "effectiveRoot": assignment.effective_root,
            "sourceAccess": assignment.source_access,
        }));
    // A command restores exclusivity after the child exits. A daemon released it
    // at the Started seam and must not reacquire it here.
    let restore_mutation_lease = mutation_lease.as_ref().map(|lease| lease.restore_after_scope());
    let mut result = spawn();
    // The owned tree is reaped. Restore exclusivity before authority cleanup
    // and source-epoch closure, even when cancellation caused the exit.
    drop(restore_mutation_lease);
    if let Ok(output) = result.as_mut() {
        if let Some(security) = output.execution_security.as_mut() {
            security["permissionMode"] = serde_json::json!(permission_mode);
            security["selectedContainment"] = serde_json::json!(authority.containment);
            security["containmentSettingEnabled"] = serde_json::json!(
                crate::execution_containment::read_settings(paths).ok().map(|settings| settings.enabled));
            security["workspace"] = serde_json::json!(workspace_posture);
            security["executionOwnerId"] = serde_json::json!(owner_id);
            security["permissionFingerprint"] = serde_json::json!(authority.permission_fingerprint);
            security["daemonLane"] = serde_json::json!(lease_policy == WorkspaceLeasePolicy::Daemon);
        }
    }
    timing.subprocess_returned(process_started.get().copied(), root_exited.get().copied());
    drop(cargo_target_lease);
    drop(_git_config_guard);
    let git_cleanup_error = if private_git_metadata {
        crate::worker_execution::release_private_git_metadata_access(paths, session_id).err()
    } else {
        None
    };
    #[cfg(windows)]
    if let Err(error) = release_runtime_facade_access_opt(paths, facade_access) {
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
    if let Err(error) = remove_execution_facade_opt(&facade) {
        // Post-spawn cleanup failure is durable evidence, not a launch
        // failure: the process already reached terminal state under full
        // containment. Record it in the finalization evidence.
        let evidence = format!("facade cleanup deferred for startup reap: {error}");
        let _ = crate::worker_execution::finalize_worker_execution_after_spawn(paths, &owner_id, &evidence);
        return Err(format!("runtime facade cleanup deferred: {error}"));
    }
    let close_epoch_error = source_mutation_epoch
        .as_mut()
        .and_then(|epoch| epoch.close().err());
    #[cfg(windows)]
    let ancestor_cleanup_error = ancestor_metadata.as_mut().and_then(|guard| guard.close().err());
    #[cfg(not(windows))]
    let ancestor_cleanup_error: Option<String> = None;
    drop(mutation_lease);
    let resource_interruption = resource_monitor.resource_interruption_reason();
    let evidence = match &result {
        Ok(output) => format!(
            "verified Flint worker process reached terminal state (exit={:?}, nativeExit={:?}, resourceInterruption={:?}, sourceEpochClose={:?}, gitMetadataCleanup={:?}, executionSecurity={})",
            output.exit_code, output.native_exit_code, resource_interruption, close_epoch_error, git_cleanup_error,
            serde_json::to_string(&output.execution_security).unwrap_or_default()
        ),
        Err(error) => format!(
            "verified Flint worker launch/process failed and its owned tree was terminated: {error}; resourceInterruption={resource_interruption:?}; sourceEpochClose={close_epoch_error:?}; gitMetadataCleanup={git_cleanup_error:?}"
        ),
    };
    let evidence = format!("{evidence}; ancestorMetadataCleanup={ancestor_cleanup_error:?}");
    crate::worker_execution::finalize_worker_execution_after_spawn(paths, &owner_id, &evidence)?;
    timing.advance("return_to_caller");
    if let Some(error) = close_epoch_error {
        return Err(format!(
            "source mutation epoch could not be closed after process termination: {error:?}"
        ));
    }
    if let Some(error) = git_cleanup_error {
        return Err(format!("private Git metadata cleanup failed: {error}"));
    }
    if let Some(error) = ancestor_cleanup_error { return Err(format!("ancestor metadata cleanup requires recovery: {error}")); }
    crate::worker_execution::retire_settled_execution_owner_best_effort(paths, &owner_id);
    if let Some(reason) = resource_interruption {
        return Err(format!(
            "{} {reason}",
            crate::worker_execution::WORKER_RESOURCE_INTERRUPTED_PREFIX
        ));
    }
    let result = result.map_err(|error| error.to_string());
    timing.outcome = match (lease_policy, result.is_ok()) {
        (WorkspaceLeasePolicy::Daemon, true) => "daemon_returned_output",
        (WorkspaceLeasePolicy::Daemon, false) => "daemon_process_error",
        (WorkspaceLeasePolicy::Command, true) => "returned_output",
        (WorkspaceLeasePolicy::Command, false) => "process_error",
    };
    result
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
        crate::workspace_assignment::WorkspaceGrantAuthorization::for_execution_containment(
            paths,
            &assignment,
        )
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
    opened_source_revision: Option<u64>,
    tracked_git: Option<TrackedGitLaunchAuthority>,
    contained: bool,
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
        if let Some(tracked) = tracked_git.as_ref() {
            crate::worker_execution::revalidate_tracked_folder_git_read_access(
                &paths,
                &tracked.root.main_session_id,
                &tracked.root,
                &tracked.cwd,
                &tracked.repository_root,
            )
            ?;
        }
        // The sandbox account state is containment machinery: it is
        // revalidated only for a contained launch. A host launch touches no
        // containment state at all, so an unrelated broken toolchain entry can
        // never become a post-approval veto here.
        #[cfg(windows)]
        if contained {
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
        #[cfg(not(windows))]
        let _ = contained;
        Ok(guard)
    })
}

#[derive(Debug, Clone)]
pub(crate) struct TrackedGitLaunchAuthority {
    root: crate::tracked_folders::TrackedFolderGitRoot,
    cwd: PathBuf,
    repository_root: PathBuf,
}

#[cfg(windows)]
pub(crate) struct RuntimeFacadeAccessLease {
    account_sid: String,
    holder: crate::sandbox_account::SandboxOrdinaryAccessHolder,
    paths: Vec<String>,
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
    let workspace_sid = launch.containment_workspace_sid()?;
    let record = crate::sandbox_account::load_sandbox_record(&paths.data_root)
        .map_err(|error| format!("runtime facade sandbox record unavailable: {error}"))?
        .ok_or_else(|| "runtime facade sandbox record vanished before launch".to_string())?;
    if record.account_sid != dedicated_user.account_sid {
        return Err(
            "runtime facade sandbox account identity changed after launch provisioning"
                .to_string(),
        );
    }
    // The workspace/environment cache is part of the durable containment
    // authorization and ordinary workspace holder set. Only disposable
    // execution scratch is leased here and revoked at process teardown.
    let facade_paths = [facade.execution_dir.clone()]
        .into_iter()
        .map(|path| {
            crate::paths::strip_windows_verbatim_prefix(path)
                .to_string_lossy()
                .to_string()
        })
        .collect::<Vec<_>>();
    let authorization =
        crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
            &paths.data_root,
            session_id,
            &facade_paths,
        )
        .map_err(|error| format!("runtime facade grant authorization unavailable: {error}"))?;
    let holder = crate::sandbox_account::SandboxOrdinaryAccessHolder::workspace(
        &launch.owner_id,
        &launch.workspace_id,
        &launch.workspace_incarnation,
    );
    let mut ordinary_acquired = Vec::<String>::new();
    for facade_path in &facade_paths {
        if let Err(error) = crate::sandbox_account::acquire_sandbox_ordinary_access(
            paths,
            &record.account_sid,
            record.account_generation,
            &holder,
            facade_path,
            &authorization,
        ) {
            for acquired in ordinary_acquired.iter().rev() {
                let _ = crate::sandbox_account::release_sandbox_ordinary_access(
                    &paths.data_root,
                    &record.account_sid,
                    &holder,
                    acquired,
                );
            }
            return Err(format!("runtime facade ordinary access unavailable: {error}"));
        }
        ordinary_acquired.push(facade_path.to_string());
    }

    let capability_report = crate::agent_subprocess::apply_worker_workspace_grants_checked(
        workspace_sid,
        &facade_paths,
        &authorization,
    )
    .map_err(|error| {
        let mut rollback_errors = Vec::new();
        for acquired in ordinary_acquired.iter().rev() {
            if let Err(rollback_error) = crate::sandbox_account::release_sandbox_ordinary_access(
                &paths.data_root,
                &record.account_sid,
                &holder,
                acquired,
            ) {
                rollback_errors.push(rollback_error);
            }
        }
        if rollback_errors.is_empty() {
            format!("runtime facade capability grant failed: {error}")
        } else {
            format!(
                "runtime facade capability grant failed: {error}; ordinary-access rollback also failed: {}",
                rollback_errors.join("; ")
            )
        }
    })?;
    if !capability_report.failures.is_empty() {
        let details = crate::agent_subprocess::summarize_workspace_grant_failures(
            &capability_report.failures,
        );
        let _ = crate::agent_subprocess::revoke_worker_workspace_grants_checked(
            workspace_sid,
            &facade_paths,
        );
        let mut rollback_errors = Vec::new();
        for acquired in ordinary_acquired.iter().rev() {
            if let Err(rollback_error) = crate::sandbox_account::release_sandbox_ordinary_access(
                &paths.data_root,
                &record.account_sid,
                &holder,
                acquired,
            ) {
                rollback_errors.push(rollback_error);
            }
        }
        return Err(if rollback_errors.is_empty() {
            format!("runtime facade capability grant unverified: {details}")
        } else {
            format!(
                "runtime facade capability grant unverified: {details}; ordinary-access rollback also failed: {}",
                rollback_errors.join("; ")
            )
        });
    }

    Ok(RuntimeFacadeAccessLease {
        account_sid: record.account_sid,
        holder,
        paths: facade_paths,
        workspace_sid: workspace_sid.to_string(),
    })
}

#[cfg(windows)]
pub(crate) fn release_runtime_facade_access(
    paths: &crate::paths::CodeDwellerPaths,
    lease: RuntimeFacadeAccessLease,
) -> Result<(), String> {
    let capability = crate::agent_subprocess::revoke_worker_workspace_grants_checked(
        &lease.workspace_sid,
        &lease.paths,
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
    let mut errors = Vec::new();
    for path in lease.paths.iter().rev() {
        if let Err(error) = crate::sandbox_account::release_sandbox_ordinary_access(
            &paths.data_root,
            &lease.account_sid,
            &lease.holder,
            path,
        ) {
            errors.push(error);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "runtime facade ordinary-access release failed: {}",
            errors.join("; ")
        ))
    }
}

/// Optional-access variant used by the launch error paths. A host launch
/// (`ContainmentMode::Host`) holds no facade lease at all, so cleanup is a
/// no-op instead of an accidental containment mutation.
#[cfg(windows)]
pub(crate) fn release_runtime_facade_access_opt(
    paths: &crate::paths::CodeDwellerPaths,
    lease: Option<RuntimeFacadeAccessLease>,
) -> Result<(), String> {
    match lease {
        Some(lease) => release_runtime_facade_access(paths, lease),
        None => Ok(()),
    }
}

#[cfg(not(windows))]
pub(crate) fn release_runtime_facade_access_opt(
    _paths: &crate::paths::CodeDwellerPaths,
    _lease: Option<()>,
) -> Result<(), String> {
    Ok(())
}

/// Optional-facade variant used by the launch error paths: a host launch never
/// created a runtime facade, so removing "it" is a no-op.
pub(crate) fn remove_execution_facade_opt(
    facade: &Option<crate::runtime_facade::ExecutionRuntimeFacade>,
) -> Result<(), String> {
    match facade {
        Some(facade) => crate::runtime_facade::remove_execution_facade(facade)
            .map_err(|error| format!("{error:?}")),
        None => Ok(()),
    }
}

/// Positive proof that the target process has not been created yet.
///
/// A containment failure may only be reported as *retryable* — and so returned
/// to permission resolution for `uncontained_execution` — while this proof is
/// alive. A host retry is allowed only when the contained process is proven
/// not to have started, so one authorized action can never execute twice. The
/// proof is dropped at the spawn seam; every failure after that point is
/// terminal by construction, not by convention.
pub(crate) struct PreProcessProof(());

/// Begin a launch window during which containment failures are provably
/// pre-process and may be returned to permission resolution for a host retry.
/// The proof must be dropped at the spawn seam.
pub(crate) fn pre_process_proof() -> PreProcessProof {
    PreProcessProof(())
}

/// Report a containment-machinery failure that is proven to have happened
/// before any process existed. The caller may return to permission resolution
/// and, if it authorizes host execution, retry on the host.
pub(crate) fn containment_unavailable_before_process(
    _proof: &PreProcessProof,
    detail: impl std::fmt::Display,
) -> String {
    crate::execution_containment::LateContainmentFailure::new(detail).to_error()
}

/// Shared read scope after tool permission resolution; callers supply the verified target identity.
pub(crate) fn authorize_session_runtime_read(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    containment: Option<crate::execution_containment::ContainmentMode>,
    identity: &str,
    logical_path: &Path,
) -> std::io::Result<()> {
    authorize_session_runtime_read_with_protected_permission(paths, session_id, containment, identity, logical_path, false)
}

pub(crate) fn authorize_session_runtime_read_with_protected_permission(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    containment: Option<crate::execution_containment::ContainmentMode>,
    identity: &str,
    logical_path: &Path,
    protected_permission: bool,
) -> std::io::Result<()> {
    authorize_session_runtime_read_with_registry_pool(paths, session_id, containment, identity, logical_path, protected_permission, None)
}

pub(crate) fn authorize_session_runtime_read_with_registry_pool(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    containment: Option<crate::execution_containment::ContainmentMode>,
    identity: &str,
    logical_path: &Path,
    protected_permission: bool,
    pool: Option<&crate::workspace_assignment::WorkspaceRegistryReadPool>,
) -> std::io::Result<()> {
    use crate::flint::host::ReadAuthorityUnavailable;
    if crate::path_safety::is_within(identity, &crate::path_safety::resolve_for_containment(
        &paths.logs.join("background-commands").join("output"),
    )) {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied,
            "Command output is retrieved through read_command_output(handle), read_command_job(handle), or wait_command_job(handle), which verify execution ownership. Internal log paths are outside the general filesystem read scope."));
    }
    let mode = match containment {
        Some(mode) => mode,
        None => if crate::execution_containment::read_settings(paths)
            .map_err(std::io::Error::other)?.enabled {
            crate::execution_containment::ContainmentMode::Contained
        } else {
            crate::execution_containment::ContainmentMode::Host
        },
    };
    // The ordinary-host fallback is only relevant outside an assigned or
    // explicitly granted read scope. Avoid classifying every in-scope file
    // against the protected path policy twice.
    let ordinary_host_read = || mode == crate::execution_containment::ContainmentMode::Host
        && (protected_permission || !crate::path_safety::is_within(identity, &crate::path_safety::resolve_for_containment(&paths.data_root)))
        && (protected_permission || !crate::protected_boundary::classify_action("read_file", &std::collections::BTreeMap::from([
            ("path".to_string(), serde_json::json!(identity)),
        ]), paths).protected_boundary);
    let assignment = match crate::workspace_assignment::resolve_read_authority(paths, session_id, pool) {
        Ok(assignment) => assignment,
        Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. }) => {
            let state = crate::sessions::read_session_workspace_state(paths, session_id)
                .map_err(|error| std::io::Error::other(ReadAuthorityUnavailable(format!("read authority: {error:?}"))))?;
            let status = crate::workspace_assignment::workspace_status_for_session(paths, session_id)
                .map_err(|error| std::io::Error::other(ReadAuthorityUnavailable(format!("read authority: {error:?}"))))?;
            let rootless_host = mode == crate::execution_containment::ContainmentMode::Host
                && state.as_ref().is_some_and(|state| state.run.is_none() && state.workspace_assignment.is_none()
                    && state.active_takeover_run_id.is_none())
                && status.policy.as_ref().is_some_and(|policy| !policy.isolate_main_agent)
                && matches!(status.resolution.as_str(), "rootless" | "unassigned");
            if rootless_host && ordinary_host_read() {
                return Ok(());
            }
            let message = "read_authority_denied(boundary=execution-assignment): no authorized read workspace is available";
            // A rootless ordinary-host owner may still read a different,
            // unprotected path. Only an owner-wide denial ends the walk.
            return Err(if rootless_host {
                std::io::Error::new(std::io::ErrorKind::PermissionDenied, message)
            } else {
                std::io::Error::new(std::io::ErrorKind::PermissionDenied, ReadAuthorityUnavailable(message.into()))
            });
        }
        Err(error) => return Err(std::io::Error::other(ReadAuthorityUnavailable(format!("resolve Flint read authority: {error:?}")))),
    };
    let main = assignment.owner_kind == crate::workspace_assignment::AssignmentOwnerKind::MainSession;
    let root = Path::new(&assignment.effective_root);
    // The effective read-capability set, resolved at call time: a Main
    // session's own saved locations, or — for a delegated run sharing the
    // parent's workspace — the parent's currently authorized locations. A
    // revocation is honored by the very next read, and the typed
    // authorization denial (PermissionDenied -> IoDenied) is unchanged for
    // everything still outside the set. Write authority is narrower and is
    // judged by the bound-mutation authority, never here.
    if bound_target_is_authorized(root, identity, &[]) {
        return Ok(());
    }
    let writable = assignment.additional_readable_scopes();
    if writable.iter().any(|scope| crate::path_safety::is_within(identity, scope)) {
        return Ok(());
    }
    // Tracked folders are per-Main-session capabilities; read them at the
    // point of use so revoked/replaced folders cannot remain authorized.
    if main {
        let read_only = crate::tracked_folders::read_roots_for_main(paths, session_id)
            .map_err(|error| std::io::Error::other(format!("resolve tracked read authority: {error:?}")))?;
        if runtime_read_target_authorized(root, &writable, &read_only, identity) {
            return Ok(());
        }
    }
    // An approved Main read on the ordinary host is governed by permission
    // policy, not an implicit folder sandbox. Isolation and containment
    // retain their explicit read scopes; app internals remain brokered.
    if main && assignment.placement == crate::workspace_assignment::WorkspacePlacement::MainDirect
        && ordinary_host_read()
    {
        return Ok(());
    }
    let boundary = if !main { "delegated-agent" }
        else if assignment.placement != crate::workspace_assignment::WorkspacePlacement::MainDirect { "workspace-isolation" }
        else if mode == crate::execution_containment::ContainmentMode::Contained { "containment" }
        else { "protected-resource" };
    Err(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        format!("read_authority_denied(boundary={boundary}): {} is outside the selected read authority; workspace/additional/tracked-folder grants still apply", logical_path.display()),
    ))
}

impl CodeDwellerFlintHost {
    #[cfg(windows)]
    fn create_native_redirection_under_lease(&self, request: crate::flint::io::BoundNativeCreateRequest<'_, '_>) -> Result<(), crate::flint::FlintError> {
        use crate::flint::io::NativeRedirectionGrant;
        // Do not expose a live placeholder unless the final publication can
        // use the durable transaction store, even without a recording workspace.
        let paths = self.execution_paths().ok_or_else(|| crate::flint::FlintError::runtime(
            crate::flint::FlintErrorCode::ExecutionFailed,
            "durable native redirection transaction store unavailable"))?;
        let store = paths.cache.join("tool-loop").join("transactions");
        let created = request.execute(&store, |target| {
            let authority = self.bound_mutation_authority()
                .map_err(|e| io_error("resolve native output authority", target.logical_path(), e))?;
            let outside = authority.as_ref().is_some_and(|authority|
                !bound_target_is_authorized(&authority.root, target.identity(), &authority.additional));
            let scope = authority.as_ref().map(|a| (a.workspace_root_id.clone(), a.source_session.clone()));
            self.authorize_bound_mutation(target, BoundMutationOperation::Write)
                .map_err(|e| io_error("authorize native output creation", target.logical_path(), e))?;
            Ok(NativeRedirectionGrant { scope, outside })
        })?;
        if let Some(path) = created.as_ref() {
            if let Some((paths, root)) = self.workspace() {
                if self.identity_is_within(&root, &crate::path_safety::resolve_for_containment(path)) {
                    self.record_mutation(&paths, &root, path, "flint_native_output_created")
                        .map_err(|e| io_error("record native output creation", path, e))?;
                }
            }
        }
        Ok(())
    }
}

impl FlintHost for CodeDwellerFlintHost {
    fn native_host_environment(&self) -> Option<Vec<(String, String)>> {
        if self.worker_execution.as_ref().is_some_and(|authority|
            authority.containment == crate::execution_containment::ContainmentMode::Contained)
        {
            None
        } else {
            Some(vec![("PATH".to_string(), crate::mcp::effective_path())])
        }
    }

    fn request_id(&self) -> Option<String> {
        self.request_id.clone()
    }

    fn path_identity(&self, path: &Path) -> String {
        crate::path_safety::resolve_for_containment(path)
    }

    fn normalize_path(&self, raw: &str) -> String {
        crate::path_safety::normalize(raw)
    }

    fn identity_within(&self, target: &str, root: &str) -> bool {
        crate::path_safety::is_within(target, root)
    }

    fn authorize_runtime_read(
        &self,
        identity: &str,
        logical_path: &Path,
    ) -> std::io::Result<()> {
        // Manifest work has no session and runs against app configuration,
        // not an agent's workspace. Its filesystem effects remain declared
        // and checked by FlintIo.
        let Some(session_id) = self.session_id.as_deref() else {
            return Ok(());
        };
        #[cfg(test)]
        if let Some(authority) = self.test_bound_mutation_authority.as_ref() {
            if runtime_read_target_authorized(
                &authority.root, &authority.additional,
                &self.test_read_only_roots, identity,
            ) {
                return Ok(());
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("outside the authorized Flint read folders: {}", logical_path.display()),
            ));
        }
        let paths = self.execution_paths().ok_or_else(|| std::io::Error::other(
            "session filesystem authority is unavailable for Flint read",
        ))?;
        authorize_session_runtime_read(
            &paths, session_id, self.worker_execution.as_ref().map(|authority| authority.containment),
            identity, logical_path,
        )
    }

    fn authorize_bound_path(
        &self,
        identity: &str,
        logical_path: &Path,
        operation: &str,
    ) -> std::io::Result<()> {
        let Some(operation) = BoundMutationOperation::from_str(operation) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("unsupported bound mutation operation: {operation}"),
            ));
        };
        self.authorize_bound_path_identity(identity, logical_path, operation, true)
    }

    fn preview_bound_write(&self, identity: &str, logical_path: &Path) -> std::io::Result<()> {
        self.authorize_bound_path_identity(identity, logical_path, BoundMutationOperation::Write, false)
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

    #[cfg(windows)]
    fn create_native_redirection(&self, request: crate::flint::io::BoundNativeCreateRequest<'_, '_>) -> Result<(), crate::flint::FlintError> {
        use crate::flint::{FlintError, FlintErrorCode};
        let _lease = self.workspace_mutation_lease()
            .map_err(|e| FlintError::runtime(FlintErrorCode::ExecutionFailed, e.to_string()))?;
        let mut epoch = self.begin_source_mutation_epoch()
            .map_err(|e| FlintError::runtime(FlintErrorCode::ExecutionFailed, e))?;
        self.create_native_redirection_under_lease(request)?;
        if let Some(epoch) = epoch.as_mut() {
            epoch.close().map_err(|e| FlintError::runtime(FlintErrorCode::ExecutionFailed,
                format!("close native output creation epoch: {e:?}")))?;
        }
        Ok(())
    }

    #[cfg(windows)]
    fn cleanup_native_redirection(&self, request: crate::flint::io::BoundNativeCleanupRequest) -> Result<(), crate::flint::FlintError> {
        use crate::flint::{FlintError, FlintErrorCode};
        let _lease = self.workspace_mutation_lease()
            .map_err(|e| FlintError::runtime(FlintErrorCode::ExecutionFailed, e.to_string()))?;
        let mut epoch = self.begin_source_mutation_epoch()
            .map_err(|e| FlintError::runtime(FlintErrorCode::ExecutionFailed, e))?;
        // Compensation is confined to the exact unchanged object created
        // under this descriptor's write approval. It is not a Delete grant.
        if let Some(path) = request.execute()? {
            if let Some((paths, root)) = self.workspace() {
                if self.identity_is_within(&root, &crate::path_safety::resolve_for_containment(&path)) {
                    self.record_mutation(&paths, &root, &path, "flint_native_output_cleanup")
                        .map_err(|e| io_error("record native output cleanup", &path, e))?;
                }
            }
        }
        if let Some(epoch) = epoch.as_mut() {
            epoch.close().map_err(|e| FlintError::runtime(FlintErrorCode::ExecutionFailed,
                format!("close native output cleanup epoch: {e:?}")))?;
        }
        Ok(())
    }

    fn commit_write_bound(
        &self,
        request: BoundWriteRequest<'_>,
    ) -> Result<(), crate::flint::FlintError> {
        // The existing workspace lease now covers binding and byte
        // materialization, not just promotion. The request's entry lock also
        // coordinates Flint writes shared across workspace domains.
        let _workspace_lease = self.workspace_mutation_lease()
            .map_err(|e| crate::flint::FlintError::runtime(crate::flint::FlintErrorCode::ExecutionFailed, e.to_string()))?;
        request.execute(|target, intent| {
            let requested = target.logical_path().to_path_buf();
            // A native-created destination consumed its precise Write grant
            // before launch. Revalidate the same workspace/session and hard
            // protected boundary, without spending that grant a second time.
            #[cfg(windows)]
            let early_authorized = if let Some(grant) = target.native_redirection_grant() {
                let authority = self.bound_mutation_authority().map_err(|e| io_error("write", &requested, e))?;
                let scope = authority.as_ref().map(|a| (a.workspace_root_id.clone(), a.source_session.clone()));
                let permitted = scope == grant.scope && authority.as_ref().map_or(true, |a|
                    !a.protected.iter().any(|root| crate::path_safety::is_within(target.identity(), root)) &&
                    (grant.outside || bound_target_is_authorized(&a.root, target.identity(), &a.additional)));
                if !permitted {
                    return Err(crate::flint::FlintError::runtime(crate::flint::FlintErrorCode::IoDenied,
                        format!("native output authority changed before publication: {}", requested.display())));
                }
                true
            } else { false };
            #[cfg(not(windows))]
            let early_authorized = false;
            if !early_authorized {
                self.authorize_bound_mutation(target, BoundMutationOperation::Write)
                    .map_err(|e| io_error("write", &requested, e))?;
            }
            let stamp = intent.timestamp;
            let metadata_only = stamp.is_some() && target.existed();
            let bytes = if stamp.is_some() { Vec::new() } else { intent.materialize(target)? };
            let mut source_mutation_epoch = self
                .begin_source_mutation_epoch()
                .map_err(|e| io_error("write", &requested, std::io::Error::other(e)))?;
            let workspace = self.workspace();
            let journal_workspace = workspace
                .as_ref()
                .filter(|(_, root)| self.identity_is_within(root, target.identity()));
            let journal_paths = if target.is_native_placeholder() {
                Some(self.execution_paths().ok_or_else(|| crate::flint::FlintError::runtime(
                    crate::flint::FlintErrorCode::ExecutionFailed,
                    "durable native redirection transaction store unavailable"))?)
            } else { journal_workspace.map(|(paths, _)| paths.clone()) };
            if metadata_only {
                // Existing object: never rewrite bytes or replace its identity.
                // The same host authorization and workspace lease cover this.
            } else if let Some(paths) = journal_paths {
                let store = paths.cache.join("tool-loop").join("transactions");
                let committed = if let Some(stamp) = stamp {
                    crate::tool_loop::commit_bound_timestamp_create(&store, target, stamp)
                } else {
                    crate::tool_loop::commit_bound_file_bytes(&store, target, bytes)
                };
                committed.map_err(|e| {
                    let uncertain = e.details.get("transactionCommitted").and_then(serde_json::Value::as_bool) == Some(true);
                    let error = io_error("write", &requested, std::io::Error::other(e.to_string()));
                    if uncertain { error.with_partial_mutations(vec![requested.clone()]) } else { error }
                })?;
            } else if let Some(stamp) = stamp {
                target.create_timestamp_target(stamp)?;
            } else {
                target.replace_contents(&bytes).map_err(|e| io_error("write", &requested, e))?;
            }
            if metadata_only {
                target.set_bound_times(stamp.expect("metadata-only timestamp"))?;
            }
            if let Some((paths, root)) = workspace.as_ref() {
                if self.identity_is_within(root, target.identity()) {
                    self.record_mutation(paths, root, target.logical_path(), "flint_write")
                        .map_err(|e| io_error("write", &requested, e).with_partial_mutations(vec![requested.clone()]))?;
                }
            }
            if let Some(source_mutation_epoch) = source_mutation_epoch.as_mut() {
                source_mutation_epoch.close()
                    .map_err(|e| io_error("write", &requested,
                        std::io::Error::other(format!("close workspace source mutation epoch: {e:?}"))).with_partial_mutations(vec![requested.clone()]))?;
            }
            Ok(())
        })
    }

    fn commit_linked_redirection(&self, request: BoundLinkedWriteRequest<'_>) -> Result<(), crate::flint::FlintError> {
        use crate::flint::{FlintError, FlintErrorCode};
        let paths = self.execution_paths().ok_or_else(|| FlintError::runtime(FlintErrorCode::ExecutionFailed,
            "durable linked redirection transaction store unavailable"))?;
        let _lease = self.workspace_mutation_lease()
            .map_err(|e| FlintError::runtime(FlintErrorCode::ExecutionFailed, e.to_string()))?;
        request.execute(|targets, intent| {
            let paths_touched = targets.iter().map(|t| t.logical_path().to_path_buf()).collect::<Vec<_>>();
            // Preview every derived alias before consuming any approval.
            // No alias inherits permission from the initially opened name.
            for consume in [false, true] {
                for target in targets.iter() {
                    self.authorize_bound_path_identity(target.identity(), target.logical_path(), BoundMutationOperation::Write, consume)
                        .map_err(|e| io_error("write", target.logical_path(), e))?;
                }
            }
            let bytes = intent.materialize(&mut targets[0])?;
            let mut epoch = self.begin_source_mutation_epoch()
                .map_err(|e| io_error("linked redirection", &paths_touched[0], std::io::Error::other(e)))?;
            crate::tool_loop::commit_bound_linked_redirection(
                &paths.cache.join("tool-loop").join("transactions"), targets, bytes,
            ).map_err(|error| {
                let uncertain = error.code == "partial_rollback" ||
                    error.details.get("transactionRolledBack").and_then(serde_json::Value::as_bool) == Some(false) ||
                    error.details.get("transactionCommitted").and_then(serde_json::Value::as_bool) == Some(true);
                let error = io_error("linked redirection", &paths_touched[0], std::io::Error::other(error.to_string()));
                if uncertain { error.with_partial_mutations(paths_touched.clone()) } else { error }
            })?;
            if let Some((paths, root)) = self.workspace() {
                for target in targets.iter() {
                    if self.identity_is_within(&root, target.identity()) {
                        self.record_mutation(&paths, &root, target.logical_path(), "flint_write")
                            .map_err(|e| io_error("linked redirection evidence", target.logical_path(), e)
                                .with_partial_mutations(paths_touched.clone()))?;
                    }
                }
            }
            if let Some(epoch) = epoch.as_mut() {
                epoch.close().map_err(|e| io_error("linked redirection", &paths_touched[0],
                    std::io::Error::other(format!("close workspace source mutation epoch: {e:?}")))
                    .with_partial_mutations(paths_touched.clone()))?;
            }
            Ok(())
        })
    }

    fn commit_redirected_rename(&self, request: BoundRedirectRenameRequest<'_>) -> Result<(), crate::flint::FlintError> {
        use crate::flint::{FlintError, FlintErrorCode};
        let paths = self.execution_paths().ok_or_else(|| FlintError::runtime(FlintErrorCode::ExecutionFailed,
            "durable redirected rename transaction store unavailable"))?;
        let _lease = self.workspace_mutation_lease()
            .map_err(|e| FlintError::runtime(FlintErrorCode::ExecutionFailed, e.to_string()))?;
        request.execute(|source, destination, truncate| {
            let source_path = source.logical_path().to_path_buf();
            let destination_path = destination.logical_path().to_path_buf();
            let source_identity = source.identity().to_owned();
            let destination_identity = destination.identity().to_owned();
            // Preview all three independent effects before consuming any
            // one-shot approval. The source write is NOT a delete grant, and
            // a destination write grant never follows a source pathname.
            let effects = [
                (source_identity.as_str(), source_path.as_path(), BoundMutationOperation::Write),
                (source_identity.as_str(), source_path.as_path(), BoundMutationOperation::Delete),
                (destination_identity.as_str(), destination_path.as_path(), BoundMutationOperation::Write),
            ];
            for consume in [false, true] {
                for (identity, path, effect) in effects {
                    self.authorize_bound_path_identity(identity, path, effect, consume)
                        .map_err(|e| io_error(effect.as_str(), path, e))?;
                }
            }
            let mut epoch = self.begin_source_mutation_epoch()
                .map_err(|e| io_error("redirected rename", &source_path, std::io::Error::other(e)))?;
            let both = vec![source_path.clone(), destination_path.clone()];
            crate::tool_loop::commit_bound_redirected_rename(
                &paths.cache.join("tool-loop").join("transactions"), source, destination, truncate,
            ).map_err(|error| {
                let uncertain = error.code == "partial_rollback" ||
                    error.details.get("transactionRolledBack").and_then(serde_json::Value::as_bool) == Some(false) ||
                    error.details.get("transactionCommitted").and_then(serde_json::Value::as_bool) == Some(true);
                let error = io_error("redirected rename", &source_path, std::io::Error::other(error.to_string()));
                if uncertain { error.with_partial_mutations(both.clone()) } else { error }
            })?;
            if let Some((paths, root)) = self.workspace() {
                for (identity, path, reason) in [
                    (source_identity.as_str(), source_path.as_path(), "flint_remove"),
                    (destination_identity.as_str(), destination_path.as_path(), "flint_write"),
                ] {
                    if self.identity_is_within(&root, identity) {
                        self.record_mutation(&paths, &root, path, reason)
                            .map_err(|e| io_error("redirected rename evidence", path, e)
                                .with_partial_mutations(both.clone()))?;
                    }
                }
            }
            if let Some(epoch) = epoch.as_mut() {
                epoch.close().map_err(|e| io_error("redirected rename", &source_path,
                    std::io::Error::other(format!("close workspace source mutation epoch: {e:?}")))
                    .with_partial_mutations(both.clone()))?;
            }
            Ok(())
        })
    }

    fn commit_remove_bound(&self, target: &mut FlintBoundFile) -> std::io::Result<()> {
        self.authorize_bound_mutation(target, BoundMutationOperation::Delete)?;
        let _workspace_lease = self.workspace_mutation_lease()?;
        let mut source_mutation_epoch = self
            .begin_source_mutation_epoch()
            .map_err(std::io::Error::other)?;
        self.commit_bound_remove(target, false)?;
        if let Some((paths, root)) = self.workspace() {
            if self.identity_is_within(&root, target.identity()) {
                self.record_mutation(&paths, &root, target.logical_path(), "flint_remove")?;
            }
        }
        if let Some(source_mutation_epoch) = source_mutation_epoch.as_mut() {
            source_mutation_epoch
                .close()
                .map_err(|error| std::io::Error::other(format!("close workspace source mutation epoch: {error:?}")))?;
        }
        Ok(())
    }

    fn commit_remove_tree_bound(&self, target: &mut FlintBoundFile) -> std::io::Result<()> {
        self.authorize_bound_mutation(target, BoundMutationOperation::Delete)?;
        let _workspace_lease = self.workspace_mutation_lease()?;
        let mut source_mutation_epoch = self
            .begin_source_mutation_epoch()
            .map_err(std::io::Error::other)?;
        self.commit_bound_remove(target, true)?;
        if let Some((paths, root)) = self.workspace() {
            if self.identity_is_within(&root, target.identity()) {
                self.record_mutation(&paths, &root, target.logical_path(), "flint_remove")?;
            }
        }
        if let Some(source_mutation_epoch) = source_mutation_epoch.as_mut() {
            source_mutation_epoch
                .close()
                .map_err(|error| std::io::Error::other(format!("close workspace source mutation epoch: {error:?}")))?;
        }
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
        native: &mut crate::flint::io::NativeLaunchPreparation<'_, '_>,
    ) -> Result<HostSpawnOutput, String> {
        let lifecycle = sink.as_ref().map(|observer| {
            let observer = observer.clone();
            Arc::new(move |event| match event {
                crate::agent_subprocess::ProcessLifecycleEvent::Started { pid } => observer.started(pid),
                crate::agent_subprocess::ProcessLifecycleEvent::RootExited { pid, exit_code } => observer.root_exited(pid, exit_code),
            }) as crate::agent_subprocess::ProcessLifecycleSink
        });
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
                .execution_paths()
                .ok_or_else(|| "Code Dweller paths unavailable for worker execution".to_string())?;
            let pending = native.is_pending();
            let mut prepare_native = || {
                #[cfg(windows)]
                { native.run(|request| self.create_native_redirection_under_lease(request)) }
                #[cfg(not(windows))]
                { Ok(()) }
            };
            spawn_assigned_program_with_lease_policy(
                &paths,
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
                lifecycle,
                WorkspaceLeasePolicy::Command,
                pending.then_some(&mut prepare_native as &mut dyn FnMut() -> Result<(), String>),
            )?
        } else {
            #[cfg(windows)]
            native.run(|request| self.create_native_redirection(request))?;
            let spawn = || crate::agent_subprocess::spawn_agent_program_blocking_with_sink_identity_and_lifecycle(
                program,
                args,
                cwd,
                envs,
                stdin,
                timeout,
                Some(expected_sha256),
                sink,
                cancel_check,
                lifecycle,
            );
            let output = spawn();
            output.map_err(|error| error.to_string())?
        };
        Ok(HostSpawnOutput {
            execution_security: output.execution_security,
            exit_code: output.exit_code,
            native_exit_code: output.native_exit_code,
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    fn authorize_egress(&self, url: &str, url_host: &str) -> Result<(), String> {
        <Self as crate::flint::host::FlintHost>::authorize_egress_request(
            self, url, url_host, "",
        )
    }

    fn authorize_egress_request(
        &self,
        _url: &str,
        url_host: &str,
        inspectable: &str,
    ) -> Result<(), String> {
        let app = self
            .app
            .as_ref()
            .ok_or_else(|| "secret_egress policy unavailable; request denied".to_string())?;
        let egress = app
            .try_state::<crate::secret_egress::EgressProxyState>()
            .ok_or_else(|| "secret_egress policy unavailable; request denied".to_string())?;
        let vault = app
            .try_state::<std::sync::Arc<crate::secret_vault::SecretVault>>()
            .ok_or_else(|| "secret_egress vault unavailable; request denied".to_string())?;
        egress.inner().shared.authorize_request(
            url_host,
            inspectable,
            vault.inner().as_ref(),
        )
    }

    fn resolve_credential(
        &self,
        spend: &crate::flint::host::CredentialSpend,
    ) -> Result<String, String> {
        // Plain egress is a standing grant; spending a credential is not.
        let app = self
            .app
            .as_ref()
            .ok_or_else(|| "this host cannot spend vaulted credentials".to_string())?;
        crate::credential_spend::resolve_for_flint(
            app,
            self.session_id.as_deref(),
            self.request_id.as_deref(),
            spend,
        )
    }

    fn capability_request(&self, request: &CapabilityRequest) {
        if let Some(waiter_id) = self.capability_waiter_id.as_deref() {
            if let Err(error) = bind_flint_capability_waiter(waiter_id, &request.command) {
                eprintln!("[flint] capability waiter bind failed: {error}");
            }
        }
        let mut payload = serde_json::to_value(request).unwrap_or_default();
        if let (Some(app), Some(waiter_id)) = (self.app.as_ref(), self.capability_waiter_id.as_deref()) {
            let host = CodeDwellerFlintHost::for_manifest(app.clone());
            let io = crate::flint::io_for_host(&host);
            // A legacy approval can refer to an unopenable WindowsApps alias.
            // Only prefer its saved path if we can actually hash it; otherwise
            // discover a valid candidate and present its exact identity for review.
            let candidate = first_grant_candidate(
                &request.command,
                request.approved_path.as_deref().map(Path::new),
                &crate::mcp::effective_path(),
                &io,
            );
            let correlation = PENDING_FLINT_CAPABILITY_WAITERS
                .lock()
                .ok()
                .and_then(|pending| pending.get(waiter_id).map(|waiter| (
                    waiter.presentation.clone(),
                    waiter.host_request_id.clone(),
                    waiter.tool_call_id.clone(),
                )));
            let (presentation, host_request_id, tool_call_id) =
                correlation.unwrap_or((None, None, None));
            let prompt = ProgramPrompt {
                request_id: waiter_id.to_string(),
                host_request_id,
                tool_call_id,
                session_id: self.session_id.clone(),
                command: request.command.clone(),
                path: candidate.as_ref().map(|p| p.to_string_lossy().to_string()),
                sha256: candidate.as_ref().and_then(|p| crate::flint::manifest::validate_grant_target(p, &io).ok()),
                detail: request.detail.clone(),
                kind: request.kind,
                presentation,
            };
            if let Ok(mut pending) = PENDING_FLINT_CAPABILITY_WAITERS.lock() {
                if let Some(waiter) = pending.get_mut(waiter_id) { waiter.prompt = Some(prompt.clone()); }
            }
            if let Some(app) = self.app.as_ref() {
                record_program_approval_audit(app.state::<crate::paths::CodeDwellerPaths>().inner(), &prompt, "requested");
            }
            payload["requestId"] = serde_json::json!(prompt.request_id);
            payload["sessionId"] = serde_json::json!(prompt.session_id);
            payload["candidatePath"] = serde_json::json!(prompt.path);
            payload["candidateSha256"] = serde_json::json!(prompt.sha256);
            if let Some(presentation) = prompt.presentation.as_ref() {
                payload["presentation"] = serde_json::to_value(presentation).unwrap_or_default();
            }
        }
        // A FAFO policy choice is resolved by the tool's preflight waiter.
        // Never flash a modal that the user intentionally disabled; the
        // request is still durably audited before the next policy decision.
        let key = if matches!(request.kind, crate::flint::host::CapabilityRequestKind::New) {
            crate::permission_registry::FAFO_PROGRAM_APPROVAL
        } else {
            crate::permission_registry::FAFO_APPROVED_PROGRAM_RUN
        };
        if self.fafo_program_policy(key).is_some_and(|policy| policy != crate::protected_policy::ProtectedPolicy::Prompt) {
            return;
        }
        if let Some(app) = self.app.as_ref() {
            if let Err(error) = app.emit(FLINT_CAPABILITY_REQUEST_EVENT, &payload) {
                if let Some(waiter_id) = self.capability_waiter_id.as_deref() {
                    let _ = resolve_flint_capability_waiter_by_id(
                        waiter_id,
                        FlintCapabilityPromptResolution::SurfaceUnavailable,
                    );
                }
                eprintln!("[flint] capability request surface failed: {error}");
            }
        } else if let Some(waiter_id) = self.capability_waiter_id.as_deref() {
            let _ = resolve_flint_capability_waiter_by_id(
                waiter_id,
                FlintCapabilityPromptResolution::SurfaceUnavailable,
            );
        }
    }

    fn allow_changed_approved_program(&self, _command: &str, _path: &Path) -> bool {
        self.fafo_program_policy(crate::permission_registry::FAFO_APPROVED_PROGRAM_RUN)
            == Some(crate::protected_policy::ProtectedPolicy::AlwaysAllow)
    }

    fn deny_approved_program(&self, _command: &str) -> bool {
        self.fafo_program_policy(crate::permission_registry::FAFO_APPROVED_PROGRAM_RUN)
            == Some(crate::protected_policy::ProtectedPolicy::AlwaysDeny)
    }

    fn record_changed_program_fafo_allow(&self, command: &str, path: &Path, digest: &str) {
        let (Some(app), Some(session_id)) = (self.app.as_ref(), self.session_id.as_deref()) else {
            return;
        };
        let prompt = ProgramPrompt {
            request_id: format!(
                "fafo-run:{}:{}:{}",
                self.request_id.as_deref().unwrap_or(session_id),
                command, digest,
            ),
            host_request_id: self.request_id.clone(),
            tool_call_id: None,
            session_id: Some(session_id.to_string()),
            command: command.to_string(),
            path: Some(path.to_string_lossy().to_string()),
            sha256: Some(digest.to_string()),
            detail: "Already approved path; changed bytes were allowed by explicit FAFO setting".to_string(),
            kind: crate::flint::host::CapabilityRequestKind::Changed,
            presentation: None,
        };
        record_program_approval_audit(app.state::<crate::paths::CodeDwellerPaths>().inner(), &prompt, "run allowed by FAFO setting");
    }

    fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> {
        disk_space_standalone(path)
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

    #[derive(Debug, Clone, Copy)]
    struct GeneratedFsIdentity {
        volume_serial: u64,
        file_id: [u8; 16],
        number_of_links: u32,
        is_directory: bool,
    }

    impl GeneratedFsIdentity {
        fn same_object(self, other: Self) -> bool {
            self.volume_serial == other.volume_serial
                && self.file_id == other.file_id
                && self.is_directory == other.is_directory
        }
    }

    fn generated_fs_identity(path: &Path) -> GeneratedFsIdentity {
        use std::os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle},
        };
        use windows_sys::Win32::{
            Foundation::INVALID_HANDLE_VALUE,
            Storage::FileSystem::{
                CreateFileW, GetFileInformationByHandle, GetFileInformationByHandleEx, FileIdInfo,
                BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
                FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ,
                FILE_SHARE_WRITE, OPEN_EXISTING,
            },
        };

        let wide = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(
            handle,
            INVALID_HANDLE_VALUE,
            "open metadata handle for {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
        let file = unsafe { std::fs::File::from_raw_handle(handle) };
        let mut file_id_info = unsafe { std::mem::zeroed::<FILE_ID_INFO>() };
        let id_ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle() as _,
                FileIdInfo,
                &mut file_id_info as *mut _ as *mut std::ffi::c_void,
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
        };
        assert_ne!(
            id_ok,
            0,
            "read 128-bit physical identity for {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
        let mut information = unsafe { std::mem::zeroed::<BY_HANDLE_FILE_INFORMATION>() };
        let ok = unsafe {
            GetFileInformationByHandle(file.as_raw_handle() as _, &mut information)
        };
        assert_ne!(
            ok,
            0,
            "read physical identity for {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
        GeneratedFsIdentity {
            volume_serial: file_id_info.VolumeSerialNumber,
            file_id: file_id_info.FileId.Identifier,
            number_of_links: information.nNumberOfLinks,
            is_directory: information.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
        }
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

    /// Structural guarantee behind "a host retry can never run the command
    /// twice": the retryable window closes before the spawn seam, so no
    /// failure that could follow a live process is ever reported as retryable.
    #[test]
    fn a_host_retry_is_only_possible_before_the_process_exists() {
        let source = include_str!("flint_host.rs");
        let start = source
            .find("fn spawn_assigned_external_program(")
            .expect("production Flint spawn route exists");
        let end = source[start..]
            .find("fn provision_dedicated_user_for_launch(")
            .map(|offset| start + offset)
            .expect("dedicated-user helper follows the Flint spawn route");
        let body = &source[start..end];
        let drop_proof = body
            .find("drop(pre_process);")
            .expect("the pre-process proof is dropped at the spawn seam");
        let spawn = body
            .find("spawn_agent_program_strict_blocking_with_sink_identity_and_dedicated_user_and_lifecycle(")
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

    /// A minimal real Main assignment: enough for
    /// `spawn_assigned_external_program` to resolve its authoritative
    /// execution assignment.
    fn assigned_main_fixture(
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
        let git_run = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command.arg("-C").arg(&repo).args(args).output().unwrap();
            assert!(output.status.success(), "git {args:?} failed");
        };
        git_run(&["init", "--initial-branch", "main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &repo, &[("user.email", "t@e.test"), ("user.name", "t")],
            |key, value| { git_run(&["config", key, value]); },
        );
        std::fs::write(repo.join("App.ts"), "x\n").unwrap();
        git_run(&["add", "-A"]);
        git_run(&["commit", "-m", "initial"]);

        let paths = crate::worker_workspace::paths_for_test(temp.path());
        paths.ensure_directories().unwrap();
        let session = format!("sess-{label}");
        crate::sessions::ensure_session(&paths, &session, "Main").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            &session,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths,
            &session,
            1,
            false,
            false,
        )
        .unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            &session,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();
        (temp, paths, session, repo)
    }

    /// Post-preflight race on the Flint route: containment was authorized as
    /// available, then the containment backend breaks before the process
    /// exists. That failure must return to permission resolution for
    /// `uncontained_execution` — allow/preapproval retries on the host, an
    /// explicit approval retries on the host, a denial stops — and the retry
    /// can never run the command twice.
    #[test]
    fn late_containment_failure_on_the_flint_route_returns_to_permission_resolution() {
        use crate::execution_containment::{
            plan_late_containment, LateContainmentFailure, LateContainmentPlan,
            UncontainedAuthorization,
        };
        if !dedicated_user_backend_available_for_test() {
            eprintln!(
                "F3SKIP late_containment_flint: no provisioned sandbox account in this environment"
            );
            return;
        }
        let (_temp, paths, session, repo) = assigned_main_fixture("late-containment-flint");
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root).unwrap();
        crate::execution_containment::set_enabled(&paths, true).unwrap();
        assert!(
            crate::execution_containment::preflight(&paths, &session).is_ok(),
            "this regression needs a containment backend that was healthy at preflight"
        );
        // …then the containment backend breaks AFTER preflight.
        std::fs::write(
            crate::sandbox_account::sandbox_record_path(&paths.data_root),
            b"{ broken after preflight",
        )
        .unwrap();

        let cmd = PathBuf::from(std::env::var_os("SystemRoot").expect("Windows SystemRoot"))
            .join("System32")
            .join("cmd.exe");
        let cmd_sha256 = executable_sha256(&cmd);
        let args = vec!["/d".to_string(), "/c".to_string(), "ver".to_string()];
        let contained = FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
            route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: f3_122_fingerprint("late-permission"),
            command_fingerprint: f3_122_fingerprint("late-command"),
            background_handle: None,
            containment: crate::execution_containment::ContainmentMode::Contained,
        };
        let error = spawn_assigned_external_program(
            &paths,
            &session,
            &contained,
            cmd.clone(),
            &cmd_sha256,
            args.clone(),
            repo.clone(),
            Vec::new(),
            Box::new(std::io::empty()),
            Some(std::time::Duration::from_secs(30)),
            None,
            None,
        )
        .unwrap_err();
        let failure = LateContainmentFailure::from_error(&error)
            .unwrap_or_else(|| panic!("containment failure must be provably pre-process: {error}"));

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
        // authorized host retry runs the command exactly once.
        let host = FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
            route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: f3_122_fingerprint("late-permission"),
            command_fingerprint: f3_122_fingerprint("late-command"),
            background_handle: None,
            containment: crate::execution_containment::ContainmentMode::Host,
        };
        let output = spawn_assigned_external_program(
            &paths,
            &session,
            &host,
            cmd,
            &cmd_sha256,
            args,
            repo,
            Vec::new(),
            Box::new(std::io::empty()),
            Some(std::time::Duration::from_secs(30)),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            output.exit_code,
            Some(0),
            "the authorized host retry must run the command: {output:?}"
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
        crate::worker_execution::execution_owners_for_run_for_test(paths, run_id)
            .expect("read synchronized durable background owners")
            .into_iter()
            .find(|owner| matches!(owner.state,
                crate::worker_execution::ExecutionOwnershipState::BackgroundOwned { .. }))
    }

    fn foreground_owner_for_run(
        paths: &crate::paths::CodeDwellerPaths,
        run_id: &str,
    ) -> Option<crate::worker_execution::DurableExecutionOwner> {
        crate::worker_execution::execution_owners_for_run_for_test(paths, run_id)
            .expect("read synchronized durable foreground owners")
            .into_iter()
            .find(|owner| matches!(owner.state,
                crate::worker_execution::ExecutionOwnershipState::ForegroundOwned { .. }))
    }

    struct F3122BlockedLaunch {
        run_id: String,
        live_marker: PathBuf,
        go_marker: PathBuf,
        after_marker: PathBuf,
        cancel: Arc<AtomicBool>,
        worker: std::thread::JoinHandle<
            Result<crate::agent_subprocess::AgentSubprocessOutput, String>,
        >,
    }

    fn f3_122_fingerprint(label: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(label.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    fn f3_122_spawn_blocked_launch(
        paths: &crate::paths::CodeDwellerPaths,
        run_id: &str,
        root: PathBuf,
        label: &str,
        post_gate_command: Option<String>,
    ) -> F3122BlockedLaunch {
        let script_name = format!("f3-122-{label}.cmd");
        let live_name = format!("f3-122-{label}-live.txt");
        let go_name = format!("f3-122-{label}-go.txt");
        let after_name = format!("f3-122-{label}-after.txt");
        let live_marker = root.join(&live_name);
        let go_marker = root.join(&go_name);
        let after_marker = root.join(&after_name);
        let post_gate_command = post_gate_command.unwrap_or_else(|| "ver >nul".to_string());
        let script = format!(
            "@echo off\r\n>\"{live_name}\" echo live\r\n:f3122_wait\r\nif exist \"{go_name}\" goto f3122_continue\r\nping 127.0.0.1 -n 2 -w 100 >nul\r\ngoto f3122_wait\r\n:f3122_continue\r\n{post_gate_command}\r\n>\"{after_name}\" echo after\r\n"
        );
        std::fs::write(root.join(&script_name), script).unwrap();

        let cmd = PathBuf::from(
            std::env::var_os("SystemRoot").expect("Windows SystemRoot"),
        )
        .join("System32")
        .join("cmd.exe");
        let cmd_sha256 = executable_sha256(&cmd);
        let authority = FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
            route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: f3_122_fingerprint(&format!("{label}-permission")),
            command_fingerprint: f3_122_fingerprint(&format!("{label}-command")),
            background_handle: None,
            containment: crate::execution_containment::ContainmentMode::Contained,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let worker_paths = paths.clone();
        let worker_run = run_id.to_string();
        let worker_root = root.clone();
        let worker = std::thread::spawn(move || {
            spawn_assigned_external_program(
                &worker_paths,
                &worker_run,
                &authority,
                cmd,
                &cmd_sha256,
                vec!["/d".to_string(), "/c".to_string(), script_name],
                worker_root,
                Vec::new(),
                Box::new(std::io::empty()),
                Some(std::time::Duration::from_secs(40)),
                Some(Arc::new(move || worker_cancel.load(Ordering::Acquire))),
                None,
            )
        });
        F3122BlockedLaunch {
            run_id: run_id.to_string(),
            live_marker,
            go_marker,
            after_marker,
            cancel,
            worker,
        }
    }

    fn f3_122_wait_live_owner(
        paths: &crate::paths::CodeDwellerPaths,
        launch: &F3122BlockedLaunch,
    ) -> crate::worker_execution::DurableExecutionOwner {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            if launch.live_marker.is_file() {
                if let Some(owner) = foreground_owner_for_run(paths, &launch.run_id) {
                    return owner;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "F3-122 execution {} never reached a live ForegroundOwned state with marker {}",
                launch.run_id,
                launch.live_marker.display()
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    fn f3_122_foreground_process(
        owner: &crate::worker_execution::DurableExecutionOwner,
    ) -> crate::worker_execution::DurableProcessIdentity {
        match &owner.state {
            crate::worker_execution::ExecutionOwnershipState::ForegroundOwned { process } => {
                process.clone()
            }
            other => panic!("F3-122 expected ForegroundOwned for {}, got {other:?}", owner.owner_id),
        }
    }

    fn f3_122_job_pids(owner_id: &str) -> Vec<u32> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::{
            Foundation::{CloseHandle, GetLastError},
            System::JobObjects::{
                OpenJobObjectW, QueryInformationJobObject, JobObjectBasicProcessIdList,
            },
        };
        use windows_sys::Win32::System::SystemServices::JOB_OBJECT_QUERY;

        let job_name = format!("Local\\CodeDwellerWorker-{owner_id}");
        let job_name = std::ffi::OsStr::new(&job_name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>();
        let job = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, job_name.as_ptr()) };
        assert!(
            !job.is_null(),
            "F3-122 could not open exact owner Job {owner_id}: Windows error {}",
            unsafe { GetLastError() }
        );
        let mut buffer = vec![0u8; 4096];
        let mut returned = 0u32;
        let ok = unsafe {
            QueryInformationJobObject(
                job,
                JobObjectBasicProcessIdList,
                buffer.as_mut_ptr().cast(),
                u32::try_from(buffer.len()).unwrap(),
                &mut returned,
            )
        };
        assert_ne!(
            ok,
            0,
            "F3-122 could not query exact owner Job {owner_id}: Windows error {}",
            unsafe { GetLastError() }
        );
        assert!(returned >= 8, "F3-122 Job process-id list header is truncated");
        let count = u32::from_ne_bytes(buffer[4..8].try_into().unwrap()) as usize;
        assert!(
            8 + count * std::mem::size_of::<usize>() <= buffer.len(),
            "F3-122 Job process-id list exceeds the test buffer"
        );
        let pids = (0..count)
            .map(|index| unsafe {
                std::ptr::read_unaligned(
                    buffer
                        .as_ptr()
                        .add(8 + index * std::mem::size_of::<usize>())
                        .cast::<usize>(),
                ) as u32
            })
            .collect::<Vec<u32>>();
        unsafe {
            CloseHandle(job);
        }
        pids
    }

    fn f3_122_assert_live_pair(
        paths: &crate::paths::CodeDwellerPaths,
        left: &crate::worker_execution::DurableExecutionOwner,
        right: &crate::worker_execution::DurableExecutionOwner,
    ) -> (
        crate::worker_execution::DurableProcessIdentity,
        crate::worker_execution::DurableProcessIdentity,
        crate::agent_subprocess::RunnerRendezvousObservation,
        crate::agent_subprocess::RunnerRendezvousObservation,
    ) {
        assert_ne!(left.owner_id, right.owner_id, "F3-122 owners must be distinct");
        assert_eq!(left.permit.admission.process_owner, left.permit.admission.run_session_id);
        assert_eq!(right.permit.admission.process_owner, right.permit.admission.run_session_id);
        let left_process = f3_122_foreground_process(left);
        let right_process = f3_122_foreground_process(right);
        assert_eq!(left_process.job_object_identity, left.owner_id);
        assert_eq!(right_process.job_object_identity, right.owner_id);
        assert_ne!(left_process.job_object_identity, right_process.job_object_identity);

        let left_job_pids = f3_122_job_pids(&left.owner_id);
        let right_job_pids = f3_122_job_pids(&right.owner_id);
        assert!(left_job_pids.contains(&left_process.pid));
        assert!(right_job_pids.contains(&right_process.pid));
        assert!(
            !left_job_pids.contains(&right_process.pid),
            "F3-122 right target leaked into left owner Job"
        );
        assert!(
            !right_job_pids.contains(&left_process.pid),
            "F3-122 left target leaked into right owner Job"
        );

        let left_rendezvous =
            crate::agent_subprocess::runner_rendezvous_observation_for_test(&left.owner_id)
                .expect("F3-122 left launch must expose its authenticated runner rendezvous");
        let right_rendezvous =
            crate::agent_subprocess::runner_rendezvous_observation_for_test(&right.owner_id)
                .expect("F3-122 right launch must expose its authenticated runner rendezvous");
        assert_eq!(left_rendezvous.owner_id, left.owner_id);
        assert_eq!(right_rendezvous.owner_id, right.owner_id);
        assert_ne!(left_rendezvous.endpoint, right_rendezvous.endpoint);
        assert_ne!(left_rendezvous.nonce_hex, right_rendezvous.nonce_hex);

        let (host_limit, project_limit) =
            crate::worker_execution::execution_capacity_limits_for_test(paths, None)
                .expect("F3-122 execution-capacity policy");
        assert!(host_limit >= 2, "F3-122 requires supported host capacity >= 2");
        let left_usage = crate::worker_execution::execution_capacity_usage_for_test(
            paths,
            &left.permit.admission.target_fingerprint,
        )
        .unwrap();
        let right_usage = crate::worker_execution::execution_capacity_usage_for_test(
            paths,
            &right.permit.admission.target_fingerprint,
        )
        .unwrap();
        assert_eq!(left_usage.0, 2, "both live executions must consume host capacity");
        assert_eq!(right_usage.0, 2, "both live executions must consume host capacity");
        let same_project = left.permit.admission.target_fingerprint
            == right.permit.admission.target_fingerprint;
        let expected_project = if same_project { 2 } else { 1 };
        assert_eq!(left_usage.1, expected_project);
        assert_eq!(right_usage.1, expected_project);
        assert!(expected_project <= project_limit);

        (left_process, right_process, left_rendezvous, right_rendezvous)
    }

    fn f3_122_finish_normally(launch: F3122BlockedLaunch) -> crate::agent_subprocess::AgentSubprocessOutput {
        std::fs::write(&launch.go_marker, b"go").unwrap();
        let output = launch.worker.join().unwrap().unwrap();
        assert_eq!(output.exit_code, Some(0), "F3-122 {} failed: {}", launch.run_id, output.stderr);
        assert!(
            launch.after_marker.is_file(),
            "F3-122 {} did not use its authority after the release gate",
            launch.run_id
        );
        output
    }

    fn f3_122_init_repo(repo: &Path) {
        std::fs::create_dir_all(repo).unwrap();
        let mut git = std::process::Command::new("git");
        crate::windows_spawn::mark_no_window(&mut git);
        let output = git.arg("-C").arg(repo).args(["init", "--initial-branch", "main"]).output().unwrap();
        assert!(output.status.success(), "F3-122 git init failed: {}", String::from_utf8_lossy(&output.stderr));
        std::fs::write(repo.join("seed.txt"), "seed\n").unwrap();
        crate::git_test_fixture::configure_fresh_repo(
            repo, &[("user.email", "f3-122@example.test"), ("user.name", "F3-122")],
            |key, value| {
                let mut git = std::process::Command::new("git");
                crate::windows_spawn::mark_no_window(&mut git);
                let output = git.arg("-C").arg(repo).args(["config", key, value]).output().unwrap();
                assert!(output.status.success(), "F3-122 git config {key}: {}", String::from_utf8_lossy(&output.stderr));
            },
        );
        for args in [
            vec!["add", "-A"],
            vec!["commit", "-m", "seed"],
        ] {
            let mut git = std::process::Command::new("git");
            crate::windows_spawn::mark_no_window(&mut git);
            let output = git.arg("-C").arg(repo).args(&args).output().unwrap();
            assert!(output.status.success(), "F3-122 git {args:?} failed: {}", String::from_utf8_lossy(&output.stderr));
        }
    }

    fn p10_create_main_assignment(
        paths: &crate::paths::CodeDwellerPaths,
        session_id: &str,
        repo: &Path,
    ) -> crate::workspace_assignment::ResolvedExecutionAssignment {
        crate::sessions::ensure_session(paths, session_id, session_id).unwrap();
        crate::sessions::set_session_workspace_root_raw(
            paths,
            session_id,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            paths,
            session_id,
            1,
            false,
            false,
        )
        .unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            paths,
            session_id,
            None,
            crate::workspace_assignment::ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("P10 Main session must bind to its project");
        crate::workspace_assignment::resolve_execution_assignment(paths, session_id).unwrap()
    }

    fn p10_write_compile_fixture(repo: &Path, crate_name: &str) {
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(
            repo.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
            ),
        )
        .unwrap();
        let mut source = String::from("fn main() { println!(\"{}\", f0(1)); }\n");
        for index in 0..4000usize {
            let next = (index + 1) % 4000;
            source.push_str(&format!(
                "#[inline(never)] fn f{index}(v: u64) -> u64 {{ if v == 0 {{ {index} }} else {{ v.wrapping_mul({next}).wrapping_add({index}) }} }}\n"
            ));
        }
        std::fs::write(repo.join("src/main.rs"), source).unwrap();
    }

    fn p10_run_assigned_program(
        paths: &crate::paths::CodeDwellerPaths,
        session_id: &str,
        root: &Path,
        program: PathBuf,
        args: Vec<String>,
        label: &str,
        timeout: std::time::Duration,
    ) -> (std::time::Duration, crate::agent_subprocess::AgentSubprocessOutput) {
        let authority = FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
            route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: f3_122_fingerprint(&format!("p10-{label}-permission")),
            command_fingerprint: f3_122_fingerprint(&format!("p10-{label}-command")),
            background_handle: None,
            containment: crate::execution_containment::ContainmentMode::Contained,
        };
        let sha = executable_sha256(&program);
        let started = std::time::Instant::now();
        let output = spawn_assigned_external_program(
            paths,
            session_id,
            &authority,
            program,
            &sha,
            args,
            root.to_path_buf(),
            Vec::new(),
            Box::new(std::io::empty()),
            Some(timeout),
            None,
            None,
        )
        .unwrap_or_else(|error| panic!("P10 assigned {label} failed: {error}"));
        let elapsed = started.elapsed();
        assert_eq!(output.exit_code, Some(0), "P10 assigned {label}: {output:?}");
        println!(
            "P10-MEASURE assigned_command label={label} wall_ms={} exit={:?}",
            elapsed.as_millis(),
            output.exit_code
        );
        (elapsed, output)
    }

    #[derive(Debug, Clone, Copy)]
    struct P10CapacityRound {
        wall_ms: u128,
        throughput_per_sec: f64,
        max_host: usize,
        max_project: usize,
        cpu_percent: Option<u64>,
    }

    fn p10_measure_capacity_round(
        paths: &crate::paths::CodeDwellerPaths,
        sessions: &[String],
        roots: &[PathBuf],
        cargo: PathBuf,
        per_host: u32,
        per_project: u32,
        project_fingerprint: Option<&str>,
        label: &str,
    ) -> P10CapacityRound {
        assert_eq!(sessions.len(), roots.len());
        p10_write_measurement_execution_capacity(paths, per_host, per_project);
        for root in roots {
            let _ = std::fs::remove_dir_all(root.join("target"));
        }

        let task_count = sessions.len();
        let barrier = Arc::new(std::sync::Barrier::new(task_count + 1));
        let mut workers = Vec::with_capacity(task_count);
        for index in 0..task_count {
            let paths = paths.clone();
            let session = sessions[index].clone();
            let root = roots[index].clone();
            let cargo = cargo.clone();
            let barrier = barrier.clone();
            let task_label = format!("{label}-{index}");
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                p10_run_assigned_program(
                    &paths,
                    &session,
                    &root,
                    cargo,
                    vec!["check".into(), "--offline".into(), "--quiet".into()],
                    &task_label,
                    std::time::Duration::from_secs(180),
                )
                .0
            }));
        }

        let started = std::time::Instant::now();
        barrier.wait();
        let accounting_key = project_fingerprint.unwrap_or("p10-host-sweep-nonmatching-project");
        let expected_active = usize::min(
            usize::try_from(project_fingerprint.map_or(per_host, |_| per_project)).unwrap(),
            task_count,
        );
        let mut max_host = 0usize;
        let mut max_project = 0usize;
        let mut cpu_percent = None;
        while workers.iter().any(|worker| !worker.is_finished()) {
            let (host, project) =
                crate::worker_execution::execution_capacity_usage_for_test(paths, accounting_key)
                    .unwrap();
            max_host = max_host.max(host);
            max_project = max_project.max(project);
            if cpu_percent.is_none() && host >= expected_active {
                cpu_percent = p10_host_cpu_load_percent();
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        for worker in workers {
            let _ = worker.join().unwrap();
        }

        let wall_ms = started.elapsed().as_millis();
        let reclaimed =
            crate::worker_execution::execution_capacity_usage_for_test(paths, accounting_key)
                .unwrap();
        assert_eq!(reclaimed.0, 0, "P10 capacity round must reclaim every host slot");
        assert_eq!(max_host, expected_active);
        if project_fingerprint.is_some() {
            assert_eq!(reclaimed.1, 0, "P10 project round must reclaim every project slot");
            assert_eq!(max_project, expected_active);
        }

        P10CapacityRound {
            wall_ms,
            throughput_per_sec: task_count as f64 / (wall_ms as f64 / 1000.0),
            max_host,
            max_project,
            cpu_percent,
        }
    }

    fn p10_create_same_project_isolated_runs(
        paths: &crate::paths::CodeDwellerPaths,
        repo: &Path,
        count: usize,
    ) -> (Vec<String>, Vec<PathBuf>, String) {
        let parent = "sess-p10-project-capacity-parent";
        let _ = p10_create_main_assignment(paths, parent, repo);
        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            paths,
            parent,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .expect("P10 project parent must bind for delegation");
        let target =
            crate::worker_workspace::resolve_run_target_binding(&repo.to_string_lossy(), None)
                .unwrap();

        let mut sessions = Vec::with_capacity(count);
        let mut roots = Vec::with_capacity(count);
        let mut target_fingerprint = None::<String>;
        for index in 0..count {
            let label = format!("p10-project-capacity-{index}");
            let requirement = crate::sessions::RunWorkspaceRequirement::Isolated;
            let lease = command_lease(requirement, &label);
            let run_id = crate::sessions::create_run_session_with_authority(
                paths,
                parent,
                "CODING",
                &label,
                Some(crate::sessions::RunCreationAuthority {
                    target: target.clone(),
                    lease: lease.clone(),
                }),
            )
            .unwrap()
            .session_id()
            .to_string();
            crate::worker_workspace::prepare_for_run_bound(
                paths,
                parent,
                &run_id,
                "CODING",
                &label,
                &label,
                &target,
                requirement,
            )
            .unwrap();
            crate::workspace_assignment::record_delegation_assignment(
                paths,
                &run_id,
                &binding,
                crate::workspace_assignment::DelegationIsolationRequest::Required,
                &target,
                requirement,
                lease.revision,
            )
            .unwrap();
            let assignment =
                crate::workspace_assignment::resolve_execution_assignment(paths, &run_id).unwrap();
            let admission = crate::worker_execution::capture_execution_admission(
                paths,
                &run_id,
                crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
                &f3_122_fingerprint(&format!("p10-project-{index}-permission")),
                &f3_122_fingerprint(&format!("p10-project-{index}-command")),
            )
            .unwrap();
            match target_fingerprint.as_ref() {
                Some(expected) => assert_eq!(&admission.target_fingerprint, expected),
                None => target_fingerprint = Some(admission.target_fingerprint),
            }
            sessions.push(run_id);
            roots.push(PathBuf::from(assignment.effective_root));
        }

        (sessions, roots, target_fingerprint.unwrap())
    }

    fn p10_host_cpu_load_percent() -> Option<u64> {
        let mut command = std::process::Command::new("powershell.exe");
        crate::windows_spawn::mark_no_window(&mut command);
        let output = command
            .args([
                "-NoProfile",
                "-Command",
                "[int]((Get-CimInstance Win32_Processor | Measure-Object -Property LoadPercentage -Average).Average)",
            ])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    }

    #[test]
    #[ignore = "F3-122 real dedicated-user concurrent assigned execution proof — explicit opt-in only"]
    fn f3_122_concurrent_assigned_execution_isolation_proof() {
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP f3_122: no provisioned sandbox account in this environment");
            return;
        }

        let temp = tempfile::TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
            .expect("mirror canonical sandbox launch binding into F3-122 fixture");

        let repo_a = temp.path().join("repo-main-a");
        let repo_b = temp.path().join("repo-main-b");
        let repo_children = temp.path().join("repo-children");
        f3_122_init_repo(&repo_a);
        f3_122_init_repo(&repo_b);
        f3_122_init_repo(&repo_children);

        let create_main = |session_id: &str, title: &str, repo: &Path| {
            crate::sessions::ensure_session(&paths, session_id, title).unwrap();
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
                crate::workspace_assignment::ProjectOperation::Delegation,
            )
            .unwrap()
            .expect("F3-122 Main session must bind to its project");
            crate::workspace_assignment::resolve_execution_assignment(&paths, session_id).unwrap()
        };

        let main_a = "sess-f3-122-main-a";
        let main_b = "sess-f3-122-main-b";
        let child_parent = "sess-f3-122-child-parent";
        let main_a_assignment = create_main(main_a, "F3-122 Main A", &repo_a);
        let main_b_assignment = create_main(main_b, "F3-122 Main B", &repo_b);
        let _child_parent_assignment =
            create_main(child_parent, "F3-122 Child Parent", &repo_children);
        let child_binding = crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            child_parent,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();
        let child_target = crate::worker_workspace::resolve_run_target_binding(
            &repo_children.to_string_lossy(),
            None,
        )
        .unwrap();
        let create_child = |
            label: &str,
            requirement: crate::sessions::RunWorkspaceRequirement,
            isolation: crate::workspace_assignment::DelegationIsolationRequest,
        | {
            let lease = command_lease(requirement, label);
            let run_id = crate::sessions::create_run_session_with_authority(
                &paths,
                child_parent,
                "CODING",
                label,
                Some(crate::sessions::RunCreationAuthority {
                    target: child_target.clone(),
                    lease: lease.clone(),
                }),
            )
            .unwrap()
            .session_id()
            .to_string();
            crate::worker_workspace::prepare_for_run_bound(
                &paths,
                child_parent,
                &run_id,
                "CODING",
                label,
                label,
                &child_target,
                requirement,
            )
            .unwrap();
            crate::workspace_assignment::record_delegation_assignment(
                &paths,
                &run_id,
                &child_binding,
                isolation,
                &child_target,
                requirement,
                lease.revision,
            )
            .unwrap();
            run_id
        };
        let shared = create_child(
            "f3-122-shared",
            crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
        );
        let private = create_child(
            "f3-122-private",
            crate::sessions::RunWorkspaceRequirement::Isolated,
            crate::workspace_assignment::DelegationIsolationRequest::Required,
        );
        let shared_assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, &shared).unwrap();
        let private_assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, &private).unwrap();
        assert_eq!(shared_assignment.workspace, _child_parent_assignment.workspace);
        assert_ne!(private_assignment.workspace, shared_assignment.workspace);
        assert_ne!(private_assignment.effective_root, shared_assignment.effective_root);

        let (host_limit, _) = crate::worker_execution::execution_capacity_limits_for_test(&paths, None)
            .expect("F3-122 execution-capacity policy");
        assert!(host_limit >= 2, "F3-122 requires supported host capacity >= 2");
        assert_eq!(
            crate::worker_execution::execution_capacity_usage_for_test(
                &paths,
                "f3-122-empty-baseline",
            )
            .unwrap(),
            (0, 0),
            "F3-122 fixture must begin with zero durable execution capacity in use"
        );

        // Pair 1: a real Main plus a real shared child. Cancel only Main A,
        // wait for its complete production cleanup, then force the still-live
        // shared child to perform another write under its existing authority.
        let main_cancel = f3_122_spawn_blocked_launch(
            &paths,
            main_a,
            PathBuf::from(&main_a_assignment.effective_root),
            "main-a-cancel",
            None,
        );
        let shared_survivor = f3_122_spawn_blocked_launch(
            &paths,
            &shared,
            PathBuf::from(&shared_assignment.effective_root),
            "shared-survivor",
            None,
        );
        let main_cancel_owner = f3_122_wait_live_owner(&paths, &main_cancel);
        let shared_survivor_owner = f3_122_wait_live_owner(&paths, &shared_survivor);
        let (main_cancel_process, shared_survivor_process, main_cancel_rv, shared_survivor_rv) =
            f3_122_assert_live_pair(&paths, &main_cancel_owner, &shared_survivor_owner);
        println!(
            "F3_122_MAIN_CHILD_LIVE mainSession={} mainOwner={} mainJob={} mainPid={} mainEndpoint={} mainNonce={} childRun={} childOwner={} childJob={} childPid={} childEndpoint={} childNonce={} capacity=2/{}",
            main_a,
            main_cancel_owner.owner_id,
            main_cancel_process.job_object_identity,
            main_cancel_process.pid,
            main_cancel_rv.endpoint,
            main_cancel_rv.nonce_hex,
            shared,
            shared_survivor_owner.owner_id,
            shared_survivor_process.job_object_identity,
            shared_survivor_process.pid,
            shared_survivor_rv.endpoint,
            shared_survivor_rv.nonce_hex,
            host_limit,
        );

        main_cancel.cancel.store(true, Ordering::Release);
        let main_cancel_output = main_cancel.worker.join().unwrap().unwrap();
        assert_eq!(
            main_cancel_output.exit_code,
            Some(137),
            "F3-122 exact launch cancellation must terminate only Main A"
        );
        let main_cancel_final = crate::worker_execution::load_execution_owner(
            &paths,
            &main_cancel_owner.owner_id,
        )
        .unwrap();
        assert!(matches!(
            main_cancel_final.state,
            crate::worker_execution::ExecutionOwnershipState::Finalized { .. }
        ));
        let shared_after_cancel = crate::worker_execution::load_execution_owner(
            &paths,
            &shared_survivor_owner.owner_id,
        )
        .unwrap();
        let shared_after_cancel_process = f3_122_foreground_process(&shared_after_cancel);
        assert_eq!(shared_after_cancel_process.pid, shared_survivor_process.pid);
        assert!(
            f3_122_job_pids(&shared_survivor_owner.owner_id)
                .contains(&shared_survivor_process.pid),
            "F3-122 survivor left its exact owner Job after peer cleanup"
        );
        let survivor_usage = crate::worker_execution::execution_capacity_usage_for_test(
            &paths,
            &shared_survivor_owner.permit.admission.target_fingerprint,
        )
        .unwrap();
        assert_eq!(survivor_usage.0, 1, "peer cleanup must release exactly one host slot");
        std::fs::write(&shared_survivor.go_marker, b"go").unwrap();
        let survivor_output = shared_survivor.worker.join().unwrap().unwrap();
        assert_eq!(survivor_output.exit_code, Some(0), "survivor failed after peer cleanup: {}", survivor_output.stderr);
        assert!(shared_survivor.after_marker.is_file(), "survivor could not write after peer cleanup");
        let survivor_final_usage = crate::worker_execution::execution_capacity_usage_for_test(
            &paths,
            &shared_survivor_owner.permit.admission.target_fingerprint,
        )
        .unwrap();
        assert_eq!(survivor_final_usage, (0, 0));
        println!(
            "F3_122_CLEANUP_SURVIVOR cancelledOwner={} survivorOwner={} survivorJob={} survivorPid={} afterCleanupWrite={} capacityAfterFirst=1 capacityAfterAll=0",
            main_cancel_owner.owner_id,
            shared_survivor_owner.owner_id,
            shared_survivor_process.job_object_identity,
            shared_survivor_process.pid,
            shared_survivor.after_marker.display(),
        );

        // Pair 2: two independent Main sessions occupy both supported host
        // slots simultaneously and complete independently.
        let main_a_again = f3_122_spawn_blocked_launch(
            &paths,
            main_a,
            PathBuf::from(&main_a_assignment.effective_root),
            "main-a-second",
            None,
        );
        let main_b_live = f3_122_spawn_blocked_launch(
            &paths,
            main_b,
            PathBuf::from(&main_b_assignment.effective_root),
            "main-b",
            None,
        );
        let main_a_again_owner = f3_122_wait_live_owner(&paths, &main_a_again);
        let main_b_owner = f3_122_wait_live_owner(&paths, &main_b_live);
        let (main_a_again_process, main_b_process, main_a_again_rv, main_b_rv) =
            f3_122_assert_live_pair(&paths, &main_a_again_owner, &main_b_owner);
        println!(
            "F3_122_TWO_MAIN_LIVE mainAOwner={} mainAJob={} mainAPid={} mainAEndpoint={} mainBOwner={} mainBJob={} mainBPid={} mainBEndpoint={} capacity=2/{}",
            main_a_again_owner.owner_id,
            main_a_again_process.job_object_identity,
            main_a_again_process.pid,
            main_a_again_rv.endpoint,
            main_b_owner.owner_id,
            main_b_process.job_object_identity,
            main_b_process.pid,
            main_b_rv.endpoint,
            host_limit,
        );
        let _ = f3_122_finish_normally(main_a_again);
        let _ = f3_122_finish_normally(main_b_live);
        let mains_final_usage = crate::worker_execution::execution_capacity_usage_for_test(
            &paths,
            &main_b_owner.permit.admission.target_fingerprint,
        )
        .unwrap();
        assert_eq!(mains_final_usage, (0, 0));

        // Pair 3: shared and private delegated runs launch concurrently. The
        // shared child deliberately attempts to write the private child's
        // root while both are live; it must fail while its own post-gate
        // write succeeds. Shared cleanup must leave private authority intact.
        let private_root = PathBuf::from(&private_assignment.effective_root);
        let private_cross_marker = private_root.join("f3-122-cross-from-shared.txt");
        let cross_command = format!(
            "echo cross>\"{}\" 2>nul & if exist \"{}\" exit /b 91",
            private_cross_marker.display(),
            private_cross_marker.display(),
        );
        let shared_child_live = f3_122_spawn_blocked_launch(
            &paths,
            &shared,
            PathBuf::from(&shared_assignment.effective_root),
            "shared-child",
            Some(cross_command),
        );
        let private_child_live = f3_122_spawn_blocked_launch(
            &paths,
            &private,
            private_root,
            "private-child",
            None,
        );
        let shared_child_owner = f3_122_wait_live_owner(&paths, &shared_child_live);
        let private_child_owner = f3_122_wait_live_owner(&paths, &private_child_live);
        let (shared_child_process, private_child_process, shared_child_rv, private_child_rv) =
            f3_122_assert_live_pair(&paths, &shared_child_owner, &private_child_owner);
        println!(
            "F3_122_CHILDREN_LIVE sharedOwner={} sharedJob={} sharedPid={} sharedEndpoint={} privateOwner={} privateJob={} privatePid={} privateEndpoint={} capacity=2/{}",
            shared_child_owner.owner_id,
            shared_child_process.job_object_identity,
            shared_child_process.pid,
            shared_child_rv.endpoint,
            private_child_owner.owner_id,
            private_child_process.job_object_identity,
            private_child_process.pid,
            private_child_rv.endpoint,
            host_limit,
        );
        let _ = f3_122_finish_normally(shared_child_live);
        assert!(
            !private_cross_marker.exists(),
            "F3-122 shared child acquired private-child write authority during concurrency"
        );
        let private_after_shared = crate::worker_execution::load_execution_owner(
            &paths,
            &private_child_owner.owner_id,
        )
        .unwrap();
        let private_after_shared_process = f3_122_foreground_process(&private_after_shared);
        assert_eq!(private_after_shared_process.pid, private_child_process.pid);
        assert!(
            f3_122_job_pids(&private_child_owner.owner_id).contains(&private_child_process.pid),
            "F3-122 private child lost its owner Job after shared-child cleanup"
        );
        let private_usage = crate::worker_execution::execution_capacity_usage_for_test(
            &paths,
            &private_child_owner.permit.admission.target_fingerprint,
        )
        .unwrap();
        assert_eq!(private_usage.0, 1, "shared-child cleanup must release exactly one slot");
        let _ = f3_122_finish_normally(private_child_live);
        let children_final_usage = crate::worker_execution::execution_capacity_usage_for_test(
            &paths,
            &private_child_owner.permit.admission.target_fingerprint,
        )
        .unwrap();
        assert_eq!(children_final_usage, (0, 0));
        println!(
            "F3_122_CHILD_CLEANUP sharedOwner={} privateOwner={} privateSurvivedJob={} privateAfterCleanupWrite=true crossPrivateWriteDenied=true capacityAfterFirst=1 capacityAfterAll=0",
            shared_child_owner.owner_id,
            private_child_owner.owner_id,
            private_child_process.job_object_identity,
        );

        let owner_ids = [
            main_cancel_owner.owner_id.as_str(),
            shared_survivor_owner.owner_id.as_str(),
            main_a_again_owner.owner_id.as_str(),
            main_b_owner.owner_id.as_str(),
            shared_child_owner.owner_id.as_str(),
            private_child_owner.owner_id.as_str(),
        ];
        assert_eq!(
            owner_ids.iter().copied().collect::<std::collections::HashSet<_>>().len(),
            owner_ids.len(),
            "F3-122 every assigned execution attempt must receive a distinct durable owner"
        );
        let endpoints = [
            main_cancel_rv.endpoint.as_str(),
            shared_survivor_rv.endpoint.as_str(),
            main_a_again_rv.endpoint.as_str(),
            main_b_rv.endpoint.as_str(),
            shared_child_rv.endpoint.as_str(),
            private_child_rv.endpoint.as_str(),
        ];
        assert_eq!(
            endpoints.iter().copied().collect::<std::collections::HashSet<_>>().len(),
            endpoints.len(),
            "F3-122 every assigned launch must receive a distinct rendezvous endpoint"
        );
        let nonces = [
            main_cancel_rv.nonce_hex.as_str(),
            shared_survivor_rv.nonce_hex.as_str(),
            main_a_again_rv.nonce_hex.as_str(),
            main_b_rv.nonce_hex.as_str(),
            shared_child_rv.nonce_hex.as_str(),
            private_child_rv.nonce_hex.as_str(),
        ];
        assert_eq!(
            nonces.iter().copied().collect::<std::collections::HashSet<_>>().len(),
            nonces.len(),
            "F3-122 every assigned launch must receive a distinct rendezvous nonce"
        );
    }

    fn p10_write_measurement_execution_capacity(
        paths: &crate::paths::CodeDwellerPaths,
        per_host: u32,
        per_project: u32,
    ) {
        std::fs::create_dir_all(&paths.config).unwrap();
        let body = serde_json::json!({
            "executionCapacity": {
                "mode": "custom",
                "perHost": per_host,
                "perProject": per_project,
            }
        });
        std::fs::write(
            paths.config.join("app.json"),
            serde_json::to_vec_pretty(&body).unwrap(),
        )
        .unwrap();
    }

    /// Minimal P10 host-capacity remeasurement. The historical sweep recorded
    /// additional queue/latency/memory diagnostics, but focused regressions now own
    /// those contracts. This bench retains only the unique throughput/CPU evidence
    /// needed to re-establish the host-capacity knee.
    #[test]
    #[ignore = "P10 comparative host-capacity measurement — explicit opt-in only"]
    fn p10_measure_candidate_execution_capacities() {
        if !dedicated_user_backend_available_for_test() {
            eprintln!("P10-SKIP capacity sweep: no provisioned sandbox account");
            return;
        }

        const TASK_COUNT: usize = 16;
        const CANDIDATES: [u32; 8] = [1, 2, 3, 4, 6, 8, 12, 16];

        let temp = tempfile::TempDir::new().unwrap();
        let _disposable_root =
            crate::workspace_assignment::DisposableTestRootGuard::set(temp.path());
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
            .expect("mirror canonical sandbox launch binding into P10 sweep fixture");
        std::fs::remove_file(
            crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                &paths.data_root,
            ),
        )
        .expect("P10 sweep must exercise real shared-toolchain reconciliation");

        let cargo = crate::mcp::find_binary_matching(
            "cargo",
            &crate::mcp::effective_path(),
            |_| true,
        )
        .expect("cargo must be installed for P10 sweep");

        let mut sessions = Vec::with_capacity(TASK_COUNT);
        let mut roots = Vec::with_capacity(TASK_COUNT);
        for index in 0..TASK_COUNT {
            let repo = temp.path().join(format!("p10-sweep-repo-{index}"));
            f3_122_init_repo(&repo);
            p10_write_compile_fixture(&repo, &format!("p10_sweep_{index}"));
            let session = format!("sess-p10-sweep-{index}");
            let assignment = p10_create_main_assignment(&paths, &session, &repo);
            sessions.push(session);
            roots.push(PathBuf::from(assignment.effective_root));
        }

        p10_write_measurement_execution_capacity(&paths, 1, 1);
        let _ = p10_run_assigned_program(
            &paths,
            &sessions[0],
            &roots[0],
            cargo.clone(),
            vec!["check".into(), "--offline".into(), "--quiet".into()],
            "capacity-sweep-warmup",
            std::time::Duration::from_secs(120),
        );

        println!(
            "P10-CAPACITY-SWEEP fixed_tasks={TASK_COUNT} candidates={CANDIDATES:?}"
        );
        for capacity in CANDIDATES {
            let round = p10_measure_capacity_round(
                &paths,
                &sessions,
                &roots,
                cargo.clone(),
                capacity,
                capacity,
                None,
                &format!("host-{capacity}"),
            );
            println!(
                "P10-CAPACITY-SWEEP capacity={capacity} wall_ms={} throughput_per_sec={:.3} max_active={} host_cpu_load_percent={:?}",
                round.wall_ms,
                round.throughput_per_sec,
                round.max_host,
                round.cpu_percent,
            );
        }

    }

    /// Minimal P10 project-capacity remeasurement. It preserves the unique
    /// evidence that same-project throughput scaled through the host knee; focused
    /// tests own queueing, cancellation, and durable-accounting correctness.
    #[test]
    #[ignore = "P10 comparative same-project capacity measurement — explicit opt-in only"]
    fn p10_measure_candidate_project_execution_capacities() {
        if !dedicated_user_backend_available_for_test() {
            eprintln!("P10-SKIP project capacity sweep: no provisioned sandbox account");
            return;
        }

        const TASK_COUNT: usize = 8;
        const HOST_CAPACITY: u32 = 8;
        const CANDIDATES: [u32; 4] = [1, 2, 4, 8];

        let temp = tempfile::TempDir::new().unwrap();
        let _disposable_root =
            crate::workspace_assignment::DisposableTestRootGuard::set(temp.path());
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
            .expect("mirror canonical sandbox launch binding into P10 project sweep fixture");
        std::fs::remove_file(
            crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                &paths.data_root,
            ),
        )
        .expect("P10 project sweep must exercise real shared-toolchain reconciliation");

        let repo = temp.path().join("p10-project-capacity-source");
        p10_write_compile_fixture(&repo, "p10_project_capacity");
        f3_122_init_repo(&repo);
        let (sessions, roots, target_fingerprint) =
            p10_create_same_project_isolated_runs(&paths, &repo, TASK_COUNT);

        let cargo = crate::mcp::find_binary_matching(
            "cargo",
            &crate::mcp::effective_path(),
            |_| true,
        )
        .expect("cargo must be installed for P10 project sweep");

        p10_write_measurement_execution_capacity(&paths, HOST_CAPACITY, 1);
        let _ = p10_run_assigned_program(
            &paths,
            &sessions[0],
            &roots[0],
            cargo.clone(),
            vec!["check".into(), "--offline".into(), "--quiet".into()],
            "project-capacity-warmup",
            std::time::Duration::from_secs(120),
        );

        println!(
            "P10-PROJECT-CAPACITY-SWEEP fixed_tasks={TASK_COUNT} host_capacity={HOST_CAPACITY} candidates={CANDIDATES:?}"
        );
        for capacity in CANDIDATES {
            let round = p10_measure_capacity_round(
                &paths,
                &sessions,
                &roots,
                cargo.clone(),
                HOST_CAPACITY,
                capacity,
                Some(&target_fingerprint),
                &format!("project-{capacity}"),
            );
            println!(
                "P10-PROJECT-CAPACITY-SWEEP capacity={capacity} wall_ms={} throughput_per_sec={:.3} max_host={} max_project={} capacity_after=(0,0)",
                round.wall_ms,
                round.throughput_per_sec,
                round.max_host,
                round.max_project,
            );
        }

    }

    #[test]
    fn assigned_flint_external_process_runs_for_main_shared_and_private_workspaces() {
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
        crate::git_test_fixture::configure_fresh_repo(
            &repo, &[("user.email", "t@e.test"), ("user.name", "t")],
            |key, value| { git_run(&["config", key, value]); },
        );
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
            execution_settings_revision: None,
                route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
                permission_fingerprint: marker.repeat(64),
                command_fingerprint: if marker == "1" { "a" } else if marker == "2" { "b" } else { "c" }.repeat(64),
                background_handle: None,
                containment: crate::execution_containment::ContainmentMode::Contained,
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
            execution_settings_revision: None,
            route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: "5".repeat(64),
            command_fingerprint: "e".repeat(64),
            background_handle: None,
            containment: crate::execution_containment::ContainmentMode::Contained,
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
                "echo facade-ok>%TEMP%\\f3-facade.txt && type %TEMP%\\f3-facade.txt && echo APPDATA=%APPDATA% && echo LOCALAPPDATA=%LOCALAPPDATA% && echo USERPROFILE=%USERPROFILE% && echo HOME=%HOME%"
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
        let env_path = |key: &str| {
            PathBuf::from(
                facade_output
                    .stdout
                    .lines()
                    .filter_map(|line| line.trim().split_once('='))
                    .find_map(|(name, value)| (name == key).then(|| value.trim()))
                    .unwrap_or_else(|| panic!("assigned facade output includes {key}")),
            )
        };
        let normalize_windows_path = |value: &Path| {
            crate::paths::strip_windows_verbatim_prefix(value.to_path_buf())
                .to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_ascii_lowercase()
        };
        let child_userprofile = env_path("USERPROFILE");
        let child_home = env_path("HOME");
        let child_appdata = env_path("APPDATA");
        let child_local_appdata = env_path("LOCALAPPDATA");
        assert_eq!(
            normalize_windows_path(&child_userprofile),
            normalize_windows_path(&child_home),
            "USERPROFILE and HOME must identify the same redirected worker home"
        );
        assert_eq!(
            normalize_windows_path(&child_appdata),
            normalize_windows_path(&child_home.join("AppData").join("Roaming")),
            "APPDATA must be the worker-home roaming AppData path"
        );
        assert_eq!(
            normalize_windows_path(&child_local_appdata),
            normalize_windows_path(&child_home.join("AppData").join("Local")),
            "LOCALAPPDATA must be the worker-home local AppData path"
        );
        assert_eq!(
            normalize_windows_path(
                child_home
                    .parent()
                    .and_then(std::path::Path::parent)
                    .expect("worker home has execution owner and runtime-root parents")
            ),
            normalize_windows_path(&paths.data_root.join("worker-runtime")),
            "worker HOME must live under the execution facade root"
        );
        assert_eq!(
            child_home.file_name().and_then(|name| name.to_str()),
            Some("home"),
            "worker facade USERPROFILE/HOME must use the home leaf"
        );
        for (key, child_value) in [
            ("USERPROFILE", &child_userprofile),
            ("HOME", &child_home),
            ("APPDATA", &child_appdata),
            ("LOCALAPPDATA", &child_local_appdata),
        ] {
            if let Some(parent_value) = std::env::var_os(key).filter(|value| !value.is_empty()) {
                assert_ne!(
                    normalize_windows_path(child_value),
                    normalize_windows_path(&PathBuf::from(parent_value)),
                    "{key} must not equal the real-user path"
                );
            }
        }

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
            execution_settings_revision: None,
            route: crate::worker_execution::WorkerExecutionRoute::BackgroundFlint,
            permission_fingerprint: "4".repeat(64),
            command_fingerprint: "d".repeat(64),
            background_handle: Some(background_handle.clone()),
            containment: crate::execution_containment::ContainmentMode::Contained,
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

    #[test]
    #[ignore = "F3 actual Flint-executor production-route acceptance — explicit opt-in only"]
    fn f3_actual_flint_executor_private_git_smoke() {
        eprintln!("F3ACTUAL: begin");
        assert!(
            dedicated_user_backend_available_for_test(),
            "F3 production acceptance requires the provisioned sandbox account"
        );
        eprintln!("F3ACTUAL: dedicated backend ready");

        let fixture_directory = tempfile::tempdir_in(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let fixture_root = fixture_directory.path().to_path_buf();
        let _disposable_root =
            crate::workspace_assignment::DisposableTestRootGuard::set(&fixture_root);
        let paths = crate::worker_workspace::paths_for_test(&fixture_root);
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
            .expect("mirror canonical sandbox launch binding into actual Flint fixture");
        std::fs::remove_file(crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(&paths.data_root))
            .expect("actual Flint acceptance must exercise production toolchain preparation");
        eprintln!("F3ACTUAL: launch state mirrored");
        let repo = fixture_root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git_run = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command.arg("-C").arg(&repo).args(args).output().unwrap();
            assert!(
                output.status.success(),
                "fixture git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git_run(&["init", "--initial-branch", "main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &repo, &[("user.email", "f3@codedweller.invalid"), ("user.name", "Code Dweller F3")],
            |key, value| { git_run(&["config", key, value]); },
        );
        std::fs::write(repo.join("App.ts"), "initial\n").unwrap();
        std::fs::create_dir_all(repo.join("f3-app").join("src")).unwrap();
        std::fs::create_dir_all(repo.join("f3-proc-macro").join("src")).unwrap();
        std::fs::write(
            repo.join("Cargo.toml"),
            r#"[workspace]
members = ["f3-app", "f3-proc-macro"]
resolver = "2"
"#,
        )
        .unwrap();
        std::fs::write(
            repo.join("f3-proc-macro").join("Cargo.toml"),
            r#"[package]
name = "f3_proc_macro"
version = "0.1.0"
edition = "2021"

[lib]
proc-macro = true
"#,
        )
        .unwrap();
        std::fs::write(
            repo.join("f3-proc-macro").join("src").join("lib.rs"),
            r#"extern crate proc_macro;

use proc_macro::TokenStream;

#[proc_macro]
pub fn f3_generated(_input: TokenStream) -> TokenStream {
    "pub fn generated_value() -> &'static str { \"proc-macro-ok\" }"
        .parse()
        .expect("generate F3 proc-macro fixture")
}
"#,
        )
        .unwrap();
        std::fs::write(
            repo.join("f3-app").join("Cargo.toml"),
            r#"[package]
name = "f3_app"
version = "0.1.0"
edition = "2021"
build = "build.rs"

[dependencies]
f3_proc_macro = { path = "../f3-proc-macro" }
"#,
        )
        .unwrap();
        std::fs::write(
            repo.join("f3-app").join("build.rs"),
            r#"use std::{env, path::Path};

fn required_existing_path(key: &str) -> String {
    let value = env::var(key).unwrap_or_else(|_| panic!("{key} missing from F3 Cargo build"));
    assert!(
        Path::new(&value).exists(),
        "{key} does not resolve to an existing host toolchain path: {value}"
    );
    value
}

fn main() {
    let linker = required_existing_path("CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER");
    let sdk = required_existing_path("WINDOWSSDKDIR");
    let ucrt = required_existing_path("UNIVERSALCRTSDKDIR");
    let lib = env::var("LIB").expect("LIB missing from F3 Cargo build");
    let include = env::var("INCLUDE").expect("INCLUDE missing from F3 Cargo build");
    assert!(!lib.trim().is_empty(), "LIB is empty in F3 Cargo build");
    assert!(!include.trim().is_empty(), "INCLUDE is empty in F3 Cargo build");
    println!("cargo:rustc-env=F3_BUILD_RS_OK=build-rs-ok");
    println!("cargo:warning=F3_BUILD_RS_LINKER={linker}");
    println!("cargo:warning=F3_BUILD_RS_SDK={sdk}");
    println!("cargo:warning=F3_BUILD_RS_UCRT={ucrt}");
}
"#,
        )
        .unwrap();
        std::fs::write(
            repo.join("f3-app").join("src").join("lib.rs"),
            r#"#[cfg(not(target_env = "msvc"))]
compile_error!("F3 Cargo acceptance requires the MSVC target environment");

use f3_proc_macro::f3_generated;

f3_generated!();

pub fn build_marker() -> &'static str {
    env!("F3_BUILD_RS_OK")
}

#[cfg(test)]
mod tests {
    use super::{build_marker, generated_value};

    #[test]
    fn build_script_proc_macro_and_native_link_are_live() {
        assert_eq!(build_marker(), "build-rs-ok");
        assert_eq!(generated_value(), "proc-macro-ok");
    }
}
"#,
        )
        .unwrap();
        git_run(&["add", "-A"]);
        git_run(&["commit", "-m", "initial"]);
        let tracked_git_repo = fixture_root.join("tracked-readonly");
        std::fs::create_dir_all(&tracked_git_repo).unwrap();
        let tracked_git = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command
                .arg("-C")
                .arg(&tracked_git_repo)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "tracked fixture Git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        tracked_git(&["init", "--initial-branch", "main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &tracked_git_repo, &[("user.email", "tracked@e.test"), ("user.name", "tracked")],
            |key, value| { tracked_git(&["config", key, value]); },
        );
        std::fs::write(tracked_git_repo.join("Tracked.txt"), "read-only history\n").unwrap();
        tracked_git(&["add", "Tracked.txt"]);
        tracked_git(&["commit", "-m", "tracked initial"]);
        let unapproved_git_repo = fixture_root.join("unapproved-git");
        std::fs::create_dir_all(&unapproved_git_repo).unwrap();
        let mut unapproved_git = std::process::Command::new("git");
        crate::windows_spawn::mark_no_window(&mut unapproved_git);
        assert!(unapproved_git
            .arg("-C")
            .arg(&unapproved_git_repo)
            .args(["init", "--initial-branch", "main"])
            .output()
            .unwrap()
            .status
            .success());
        eprintln!("F3ACTUAL: fixture repository ready");

        let parent = "sess-f3-executor-parent";
        crate::sessions::ensure_session(&paths, parent, "Parent").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            parent,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::tracked_folders::add_for_main(
            &paths,
            parent,
            &tracked_git_repo.to_string_lossy(),
        )
        .expect("Main explicitly tracks the secondary repository read-only");
        crate::workspace_assignment::update_session_workspace_policy(
            &paths, parent, 1, false, false,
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
            label: &str,
            requirement: crate::sessions::RunWorkspaceRequirement,
            isolation: crate::workspace_assignment::DelegationIsolationRequest,
        | {
            let lease = command_lease(requirement, label);
            let run_id = crate::sessions::create_run_session_with_authority(
                &paths,
                parent,
                "CODING",
                label,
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
                label,
                label,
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
        let shared_run = create_run(
            "actual Flint F3 shared",
            crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
        );
        let private_run = create_run(
            "actual Flint F3 private",
            crate::sessions::RunWorkspaceRequirement::Isolated,
            crate::workspace_assignment::DelegationIsolationRequest::Required,
        );
        let main_assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, parent).unwrap();
        let shared_assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, &shared_run).unwrap();
        let private_assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, &private_run).unwrap();
        assert_eq!(
            main_assignment.placement,
            crate::workspace_assignment::WorkspacePlacement::MainDirect
        );
        assert_eq!(
            shared_assignment.placement,
            crate::workspace_assignment::WorkspacePlacement::SharedParent
        );
        assert_eq!(
            private_assignment.placement,
            crate::workspace_assignment::WorkspacePlacement::PrivateChild
        );
        assert_eq!(
            main_assignment.workspace, shared_assignment.workspace,
            "Main and shared must use the same assigned workspace"
        );
        assert_ne!(
            main_assignment.workspace, private_assignment.workspace,
            "private child must use a distinct assigned workspace"
        );
        eprintln!(
            "F3ACTUAL: assignments ready main={} shared={} private={}",
            main_assignment.effective_root,
            shared_assignment.effective_root,
            private_assignment.effective_root
        );

        std::fs::create_dir_all(&paths.config).unwrap();
        let effective_path = crate::mcp::effective_path();
        let git = crate::mcp::find_binary_matching("git", &effective_path, |_| true)
            .expect("git must be installed for F3 acceptance");
        let cargo = crate::mcp::find_binary_matching("cargo", &effective_path, |_| true)
            .expect("cargo must be installed for F3 acceptance");
        let manifest_host = CodeDwellerFlintHost::headless_for_test(paths.clone(), None, None);
        let io = crate::flint::io_for_host(&manifest_host);
        crate::flint::manifest::CapabilityManifest::initialize(
            &paths.config,
            &[
                ("git".to_string(), git.clone(), "f3-acceptance".to_string()),
                (
                    "cargo".to_string(),
                    cargo.clone(),
                    "f3-acceptance".to_string(),
                ),
            ],
            &io,
        )
        .unwrap();
        eprintln!("F3ACTUAL: Flint capability manifest ready");

        let run_git = |owner: &str, root: &str, command: &str, marker: &str| {
            let authority = FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
                route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
                permission_fingerprint: marker.repeat(64),
                command_fingerprint: marker.to_ascii_uppercase().repeat(64),
                background_handle: None,
                containment: crate::execution_containment::ContainmentMode::Contained,
            };
            let host = CodeDwellerFlintHost::headless_for_test(
                paths.clone(),
                Some(owner.to_string()),
                Some(authority),
            );
            crate::flint::execute_with_deadline(
                command,
                std::path::Path::new(root),
                &paths.config,
                &[],
                &host,
                None,
                Some(std::time::Duration::from_secs(30)),
            )
        };
        let execute_git = |owner: &str, root: &str, command: &str, marker: &str| {
            let output = run_git(owner, root, command, marker).unwrap_or_else(|error| {
                panic!("actual Flint executor command failed for {owner}: {command}: {error}")
            });
            assert_eq!(
                output.shell_exit_code, 0,
                "actual Flint command failed for {owner}: {command}: {}",
                output.stderr
            );
            assert_eq!(
                output.evidence.len(),
                1,
                "one external Git node must be evidenced for {owner}: {command}"
            );
            assert_eq!(
                crate::path_safety::normalize(&output.evidence[0].capability),
                crate::path_safety::normalize(&git.to_string_lossy()),
                "Flint evidence must record the exact approved Git executable for {owner}: {command}"
            );
            output
        };

        let tracked_git_path = tracked_git_repo.to_string_lossy().replace('\\', "/");
        let tracked_log = execute_git(
            parent,
            &main_assignment.effective_root,
            &format!("git -C {tracked_git_path} log -1 --oneline"),
            "6",
        );
        assert!(tracked_log.stdout.contains("tracked initial"));
        for command in [
            format!("git -C {tracked_git_path} show -s --format=%s HEAD"),
            format!("git -C {tracked_git_path} rev-parse HEAD"),
            format!("git -C {tracked_git_path} status --short"),
            format!("git -C {tracked_git_path} diff --stat"),
            format!("git -C {tracked_git_path} branch --show-current"),
            format!("git -C {tracked_git_path} ls-files"),
            format!("git -C {tracked_git_path} ls-tree HEAD"),
            format!("git -C {tracked_git_path} cat-file -t HEAD"),
        ] {
            execute_git(parent, &main_assignment.effective_root, &command, "7");
        }

        let blocked_branch = run_git(
            parent,
            &main_assignment.effective_root,
            &format!("git -C {tracked_git_path} branch blocked-by-read-only-grant"),
            "8",
        );
        let blocked_detail = match blocked_branch {
            Err(error) => format!("{error:?}"),
            Ok(output) => {
                assert_ne!(output.shell_exit_code, 0, "tracked Git mutation must be denied");
                output.stderr
            }
        };
        assert!(blocked_detail.contains("git_read_only_denied"), "{blocked_detail}");
        assert!(execute_git(
            parent,
            &main_assignment.effective_root,
            &format!("git -C {tracked_git_path} branch --list blocked-by-read-only-grant"),
            "9",
        )
        .stdout
        .trim()
        .is_empty());

        let unapproved_git_path = unapproved_git_repo.to_string_lossy().replace('\\', "/");
        let unapproved = run_git(
            parent,
            &main_assignment.effective_root,
            &format!("git -C {unapproved_git_path} log -1"),
            "a",
        );
        let unapproved_detail = match unapproved {
            Err(error) => format!("{error:?}"),
            Ok(output) => {
                assert_ne!(output.shell_exit_code, 0, "untracked Git root must be denied");
                output.stderr
            }
        };
        assert!(unapproved_detail.contains("git_read_only_denied"), "{unapproved_detail}");

        let exercise_assignment =
            |label: &str, owner: &str, root: &str, marker: &str, contents: &str| {
                let app = std::path::Path::new(root).join("App.ts");
                std::fs::write(&app, contents)
                    .unwrap_or_else(|error| panic!("write {label} fixture change: {error}"));

                let status = execute_git(owner, root, "git status --porcelain=v1", marker);
                assert!(
                    status.stdout.contains("App.ts"),
                    "{label} actual-Flint status must observe the fixture modification: {}",
                    status.stdout
                );

                let diff = execute_git(owner, root, "git diff -- App.ts", marker);
                assert!(
                    diff.stdout.contains(contents.trim_end()),
                    "{label} actual-Flint diff must expose the fixture modification: {}",
                    diff.stdout
                );

                execute_git(owner, root, "git add -- App.ts", marker);
                execute_git(
                    owner,
                    root,
                    &format!("git commit -m f3-actual-{label}"),
                    marker,
                );

                let clean = execute_git(owner, root, "git status --porcelain=v1", marker);
                assert!(
                    clean.stdout.trim().is_empty(),
                    "{label} actual-Flint commit must leave its assigned checkout clean: {}",
                    clean.stdout
                );
            };

        eprintln!("F3ACTUAL: exercising Main Git diff/write/commit");
        exercise_assignment(
            "main",
            parent,
            &main_assignment.effective_root,
            "a",
            "main actual Flint change\n",
        );
        eprintln!("F3ACTUAL: exercising shared Git diff/write/commit");
        exercise_assignment(
            "shared",
            &shared_run,
            &shared_assignment.effective_root,
            "b",
            "shared actual Flint change\n",
        );
        eprintln!("F3ACTUAL: exercising private Git diff/write/commit");
        exercise_assignment(
            "private",
            &private_run,
            &private_assignment.effective_root,
            "c",
            "private actual Flint change\n",
        );

        let execute_cargo = |command: &str, marker: &str| {
            let authority = FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
                route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
                permission_fingerprint: marker.repeat(64),
                command_fingerprint: marker.to_ascii_uppercase().repeat(64),
                background_handle: None,
                containment: crate::execution_containment::ContainmentMode::Contained,
            };
            let host = CodeDwellerFlintHost::headless_for_test(
                paths.clone(),
                Some(parent.to_string()),
                Some(authority),
            );
            let output = crate::flint::execute_with_deadline(
                command,
                std::path::Path::new(&main_assignment.effective_root),
                &paths.config,
                &[],
                &host,
                None,
                Some(std::time::Duration::from_secs(120)),
            )
            .unwrap_or_else(|error| {
                panic!("actual Flint executor Cargo command failed: {command}: {error}")
            });
            assert_eq!(
                output.shell_exit_code, 0,
                "actual Flint Cargo command failed: {command}: {}",
                output.stderr
            );
            assert_eq!(
                output.evidence.len(),
                1,
                "one external Cargo node must be evidenced: {command}"
            );
            assert_eq!(
                crate::path_safety::normalize(&output.evidence[0].capability),
                crate::path_safety::normalize(&cargo.to_string_lossy()),
                "Flint evidence must record the exact approved Cargo executable: {command}"
            );
            output
        };

        eprintln!("F3ACTUAL: exercising offline Cargo metadata");
        let metadata = execute_cargo(
            "cargo metadata --offline --format-version 1",
            "d",
        );
        assert!(
            metadata.stdout.contains("\"f3_app\"")
                && metadata.stdout.contains("\"f3_proc_macro\""),
            "offline Cargo metadata must resolve both local fixture crates: {}",
            metadata.stdout
        );

        eprintln!("F3ACTUAL: exercising offline Cargo build.rs/proc-macro/MSVC build");
        let build = execute_cargo("cargo build --offline --workspace", "e");
        assert!(
            build.stderr.contains("F3_BUILD_RS_LINKER=")
                && build.stderr.contains("F3_BUILD_RS_SDK=")
                && build.stderr.contains("F3_BUILD_RS_UCRT="),
            "build.rs must observe the projected MSVC linker, Windows SDK, and UCRT environment: {}",
            build.stderr
        );

        eprintln!("F3ACTUAL: exercising offline Cargo native test link");
        execute_cargo("cargo test --offline --workspace", "f");
        crate::sandbox_account::release_test_shared_toolchain_path(
            &paths.data_root,
            &paths.config.join("flint-bin"),
        )
        .expect("actual Flint fixture must revoke its temporary broker RX before teardown");
        std::fs::remove_dir_all(&fixture_root)
            .expect("actual Flint fixture root must be removed after acceptance");
    }

    #[test]
    #[ignore = "F3-100 production Git hook/helper Job containment proof — explicit opt-in only"]
    fn f3_100_git_hook_and_helper_share_exact_owner_job_and_die_on_cancel() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
        use windows_sys::Win32::System::JobObjects::{
            OpenJobObjectW, QueryInformationJobObject, JobObjectBasicProcessIdList,
        };
        use windows_sys::Win32::System::SystemServices::JOB_OBJECT_QUERY;

        let fixture_root = std::path::PathBuf::from(format!(
            r"E:\cdw-f3-100-git-hook-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after unix epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&fixture_root).unwrap();
        let _disposable_root =
            crate::workspace_assignment::DisposableTestRootGuard::set(&fixture_root);
        let paths = crate::worker_workspace::paths_for_test(&fixture_root);
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
            .expect("mirror canonical sandbox launch binding into F3-100 fixture");

        let repo = fixture_root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git_run = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command.arg("-C").arg(&repo).args(args).output().unwrap();
            assert!(
                output.status.success(),
                "fixture git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git_run(&["init", "--initial-branch", "main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &repo, &[("user.email", "f3-100@codedweller.invalid"), ("user.name", "Code Dweller F3-100")],
            |key, value| { git_run(&["config", key, value]); },
        );
        std::fs::write(repo.join("App.ts"), "initial\n").unwrap();
        git_run(&["add", "App.ts"]);
        git_run(&["commit", "-m", "initial"]);

        let hook_pid_path = repo.join("f3-hook.pid");
        let helper_pid_path = repo.join("f3-hook-helper.pid");
        let hooks = repo.join(".git").join("hooks");
        let hook = hooks.join("pre-commit");
        let hook_exe = hooks.join("pre-commit.exe");
        let hook_source = fixture_root.join("f3-native-hook.rs");
        std::fs::write(
            &hook_source,
            r#"use std::{fs, process, thread, time::Duration};

fn main() {
    let cwd = std::env::current_dir().unwrap();
    if std::env::args().any(|arg| arg == "--helper") {
        fs::write(
            cwd.join("f3-hook-helper.pid"),
            process::id().to_string(),
        )
        .unwrap();
        thread::sleep(Duration::from_secs(300));
        return;
    }

    fs::write(cwd.join("f3-hook.pid"), process::id().to_string()).unwrap();
    let mut helper = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--helper")
        .spawn()
        .unwrap();
    let _ = helper.wait();
}
"#,
        )
        .unwrap();
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let mut compile = std::process::Command::new(rustc);
        crate::windows_spawn::mark_no_window(&mut compile);
        let compiled = compile
            .arg(&hook_source)
            .arg("-o")
            .arg(&hook_exe)
            .output()
            .expect("compile native F3-100 Git hook fixture");
        assert!(
            compiled.status.success(),
            "native F3-100 Git hook fixture failed to compile: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        // Git for Windows discovers the exact hook name, while CreateProcess resolves
        // that hook command to the adjacent native .exe. This avoids an MSYS shell.
        std::fs::write(&hook, [0u8]).unwrap();

        std::fs::write(repo.join("App.ts"), "f3-100 change\n").unwrap();
        git_run(&["add", "App.ts"]);

        let session = "sess-f3-100-git-hook";
        crate::sessions::ensure_session(&paths, session, "F3-100").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            session,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths, session, 1, false, false,
        )
        .unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            session,
            None,
            crate::workspace_assignment::ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("F3-100 Main session must bind to its selected workspace");
        let assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, session).unwrap();
        assert_eq!(
            assignment.placement,
            crate::workspace_assignment::WorkspacePlacement::MainDirect
        );

        let effective_path = crate::mcp::effective_path();
        let git = crate::mcp::find_binary_matching("git", &effective_path, |_| true)
            .expect("git must be installed for F3-100");
        let git_sha = executable_sha256(&git);
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        let worker_paths = paths.clone();
        let worker_repo = repo.clone();
        let worker_git = git.clone();
        let worker = std::thread::spawn(move || {
            let authority = FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
                route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
                permission_fingerprint: "1".repeat(64),
                command_fingerprint: "2".repeat(64),
                background_handle: None,
                containment: crate::execution_containment::ContainmentMode::Contained,
            };
            spawn_assigned_external_program(
                &worker_paths,
                session,
                &authority,
                worker_git,
                &git_sha,
                vec![
                    "commit".to_string(),
                    "-m".to_string(),
                    "f3-100-hook-proof".to_string(),
                ],
                worker_repo,
                Vec::new(),
                Box::new(std::io::empty()),
                Some(std::time::Duration::from_secs(60)),
                Some(Arc::new(move || worker_cancelled.load(Ordering::Acquire))),
                None,
            )
        });

        let read_pid = |path: &Path| -> Option<u32> {
            std::fs::read_to_string(path).ok()?.trim().parse::<u32>().ok()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let (hook_pid, helper_pid, owner) = loop {
            if let (Some(hook_pid), Some(helper_pid), Some(owner)) = (
                read_pid(&hook_pid_path),
                read_pid(&helper_pid_path),
                foreground_owner_for_run(&paths, session),
            ) {
                break (hook_pid, helper_pid, owner);
            }
            if worker.is_finished() {
                let early = worker.join().unwrap();
                panic!("F3-100 production Git ended before hook observation: {early:?}");
            }
            assert!(
                std::time::Instant::now() < deadline,
                "F3-100 production Git hook/helper never reached the live foreground owner"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        };

        let process = match &owner.state {
            crate::worker_execution::ExecutionOwnershipState::ForegroundOwned { process } => process,
            other => panic!("expected ForegroundOwned F3-100 owner, got {other:?}"),
        };
        assert_eq!(
            process.job_object_identity, owner.owner_id,
            "production target must use the exact execution-owner Job identity"
        );
        let job_name = format!(
            "Local\\CodeDwellerWorker-{}",
            process.job_object_identity
        );
        let job_name = std::ffi::OsStr::new(&job_name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>();
        let job = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, job_name.as_ptr()) };
        assert!(
            !job.is_null(),
            "open exact F3-100 owner Job failed with Windows error {}",
            unsafe { GetLastError() }
        );

        let query_job_pids = |job| {
            let mut buffer = vec![0u8; 4096];
            let mut returned = 0u32;
            let ok = unsafe {
                QueryInformationJobObject(
                    job,
                    JobObjectBasicProcessIdList,
                    buffer.as_mut_ptr().cast(),
                    u32::try_from(buffer.len()).unwrap(),
                    &mut returned,
                )
            };
            assert_ne!(
                ok,
                0,
                "query exact F3-100 owner Job failed with Windows error {}",
                unsafe { GetLastError() }
            );
            assert!(returned >= 8, "Job process-id list header is truncated");
            let count = u32::from_ne_bytes(buffer[4..8].try_into().unwrap()) as usize;
            assert!(
                8 + count * std::mem::size_of::<usize>() <= buffer.len(),
                "Job process-id list exceeds the test buffer"
            );
            (0..count)
                .map(|index| unsafe {
                    std::ptr::read_unaligned(
                        buffer
                            .as_ptr()
                            .add(8 + index * std::mem::size_of::<usize>())
                            .cast::<usize>(),
                    ) as u32
                })
                .collect::<Vec<u32>>()
        };

        let live_pids = query_job_pids(job);
        assert!(
            live_pids.contains(&hook_pid),
            "Git pre-commit hook pid {hook_pid} is not in exact owner Job {}: {live_pids:?}",
            process.job_object_identity
        );
        assert!(
            live_pids.contains(&helper_pid),
            "Git hook helper pid {helper_pid} is not in exact owner Job {}: {live_pids:?}",
            process.job_object_identity
        );

        cancelled.store(true, Ordering::Release);
        let output = worker.join().unwrap().unwrap();
        assert_eq!(
            output.exit_code,
            Some(137),
            "exact-owner cancellation must terminate the production Git tree"
        );

        let exit_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let remaining = query_job_pids(job);
            if !remaining.contains(&hook_pid) && !remaining.contains(&helper_pid) {
                break;
            }
            assert!(
                std::time::Instant::now() < exit_deadline,
                "Git hook/helper survived exact-owner cancellation in Job {}: {remaining:?}",
                process.job_object_identity
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        unsafe {
            CloseHandle(job);
        }

        let finalized =
            crate::worker_execution::load_execution_owner(&paths, &owner.owner_id).unwrap();
        assert!(matches!(
            finalized.state,
            crate::worker_execution::ExecutionOwnershipState::Finalized {
                kind: crate::worker_execution::ExecutionFinalizationKind::ProcessExited,
                ..
            }
        ));

        std::fs::remove_dir_all(&fixture_root)
            .expect("F3-100 disposable production proof root must be removed");
    }

    #[test]
    #[ignore = "F3-101 production rustup proxy proof — explicit opt-in only"]
    fn f3_101_rustup_proxy_executes_on_production_route_with_split_authority() {
        assert!(
            dedicated_user_backend_available_for_test(),
            "F3-101 production proof requires the provisioned sandbox account"
        );

        let fixture_root = std::path::PathBuf::from(format!(
            r"E:\cdw-f3-101-rustup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after unix epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&fixture_root).unwrap();
        let _disposable_root =
            crate::workspace_assignment::DisposableTestRootGuard::set(&fixture_root);
        let paths = crate::worker_workspace::paths_for_test(&fixture_root);
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
            .expect("mirror canonical sandbox launch binding into F3-101 fixture");
        std::fs::remove_file(
            crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                &paths.data_root,
            ),
        )
        .expect("F3-101 must exercise real shared-toolchain reconciliation");

        let repo = fixture_root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let session = "sess-f3-101-rustup";
        crate::sessions::ensure_session(&paths, session, "F3-101").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            session,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths, session, 1, false, false,
        )
        .unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            session,
            None,
            crate::workspace_assignment::ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("F3-101 Main session must bind to its selected workspace");
        let assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, session).unwrap();
        assert_eq!(
            assignment.placement,
            crate::workspace_assignment::WorkspacePlacement::MainDirect
        );

        let profile = std::env::var_os("USERPROFILE")
            .map(std::path::PathBuf::from)
            .expect("F3-101 host USERPROFILE");
        let cargo_home = std::env::var_os("CARGO_HOME")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| profile.join(".cargo"));
        let rustup_home = std::env::var_os("RUSTUP_HOME")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| profile.join(".rustup"));
        let cargo_bin = cargo_home.join("bin").canonicalize().unwrap();
        let rustup = cargo_bin.join("rustup.exe");
        let rustc_proxy = cargo_bin.join("rustc.exe");
        assert!(rustup.is_file(), "F3-101 rustup.exe must exist in CARGO_HOME/bin");
        assert!(
            rustc_proxy.is_file(),
            "F3-101 rustc.exe proxy must exist in CARGO_HOME/bin"
        );
        let rustup_sha = executable_sha256(&rustup);
        let rustc_proxy_sha = executable_sha256(&rustc_proxy);
        assert_eq!(
            rustc_proxy_sha, rustup_sha,
            "CARGO_HOME/bin/rustc.exe must be the installed rustup proxy executable"
        );

        let mut host_which = std::process::Command::new(&rustup);
        crate::windows_spawn::mark_no_window(&mut host_which);
        let host_which = host_which
            .arg("which")
            .arg("rustc")
            .env("RUSTUP_HOME", &rustup_home)
            .current_dir(&repo)
            .output()
            .expect("resolve selected host rustc for F3-101 evidence");
        assert!(
            host_which.status.success(),
            "host rustup which rustc failed: {}",
            String::from_utf8_lossy(&host_which.stderr)
        );
        let selected_rustc = std::path::PathBuf::from(
            String::from_utf8_lossy(&host_which.stdout).trim(),
        )
        .canonicalize()
        .expect("canonical selected rustc");
        let selected_toolchain = selected_rustc
            .parent()
            .and_then(std::path::Path::parent)
            .expect("selected rustc must live under toolchain/bin")
            .to_path_buf();
        let host_toolchains = rustup_home
            .join("toolchains")
            .canonicalize()
            .expect("canonical host Rustup toolchains container");
        assert!(
            selected_toolchain.starts_with(&host_toolchains),
            "selected rustc must resolve beneath RUSTUP_HOME/toolchains: {}",
            selected_rustc.display()
        );
        assert_ne!(
            rustc_proxy.canonicalize().unwrap(),
            selected_rustc,
            "F3-101 proxy proof must not invoke the direct toolchain rustc"
        );

        let execute = |program: std::path::PathBuf,
                       sha: &str,
                       args: Vec<String>,
                       permission: char,
                       command: char| {
            let authority = FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
                route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
                permission_fingerprint: permission.to_string().repeat(64),
                command_fingerprint: command.to_string().repeat(64),
                background_handle: None,
                containment: crate::execution_containment::ContainmentMode::Contained,
            };
            spawn_assigned_external_program(
                &paths,
                session,
                &authority,
                program,
                sha,
                args,
                repo.clone(),
                Vec::new(),
                Box::new(std::io::empty()),
                Some(std::time::Duration::from_secs(60)),
                None,
                None,
            )
        };

        let which = execute(
            rustup.clone(),
            &rustup_sha,
            vec!["which".to_string(), "rustc".to_string()],
            '1',
            '2',
        )
        .expect("production rustup which rustc must launch");
        assert_eq!(
            which.exit_code,
            Some(0),
            "production rustup which rustc failed: {}",
            which.stderr
        );
        let production_selected_rustc = std::path::PathBuf::from(which.stdout.trim())
            .canonicalize()
            .expect("canonical production rustup-selected rustc");
        assert_eq!(
            production_selected_rustc, selected_rustc,
            "production rustup must resolve the same selected shared toolchain"
        );

        let proxied = execute(
            rustc_proxy.clone(),
            &rustc_proxy_sha,
            vec!["--version".to_string()],
            '3',
            '4',
        )
        .expect("production rustc rustup proxy must launch");
        assert_eq!(
            proxied.exit_code,
            Some(0),
            "production rustc rustup proxy failed: {}",
            proxied.stderr
        );
        assert!(
            proxied.stdout.trim_start().starts_with("rustc "),
            "proxied rustc must report its real toolchain version: {}",
            proxied.stdout
        );

        let account = crate::sandbox_account::load_sandbox_record(&paths.data_root)
            .unwrap()
            .expect("mirrored F3-101 sandbox record");
        let cargo_bin_text = cargo_bin.to_string_lossy().to_string();
        let toolchains = host_toolchains;
        let toolchains_text = toolchains.to_string_lossy().to_string();
        let toolchain_text = selected_toolchain.to_string_lossy().to_string();
        assert!(
            crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present_scoped(
                &account.account_sid,
                &cargo_bin_text,
                true,
            )
            .unwrap(),
            "CARGO_HOME/bin must have exact recursive RX shared-tool authority"
        );
        assert!(
            crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present_scoped(
                &account.account_sid,
                &toolchains_text,
                false,
            )
            .unwrap(),
            "RUSTUP_HOME/toolchains container must have exact directory-only RX authority"
        );
        assert!(
            crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present_scoped(
                &account.account_sid,
                &toolchain_text,
                true,
            )
            .unwrap(),
            "selected Rust toolchain must have exact recursive RX authority"
        );
        for home in [&cargo_home, &rustup_home] {
            let home = home.canonicalize().unwrap().to_string_lossy().to_string();
            assert!(
                !crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present_scoped(
                    &account.account_sid,
                    &home,
                    true,
                )
                .unwrap(),
                "mutable tool home must not receive a broad recursive shared-toolchain ACE: {home}"
            );
        }

        crate::sandbox_account::release_test_shared_toolchain_path(
            &paths.data_root,
            &paths.config.join("flint-bin"),
        )
        .expect("F3-101 fixture must revoke temporary broker RX before teardown");
        std::fs::remove_dir_all(&fixture_root)
            .expect("F3-101 disposable production proof root must be removed");
    }


    #[test]
    #[ignore = "F3-102 direct selected rustc production proof — explicit opt-in only"]
    fn f3_102_direct_selected_rustc_executes_on_production_route() {
        assert!(
            dedicated_user_backend_available_for_test(),
            "F3-102 production proof requires the provisioned sandbox account"
        );

        let fixture_root = std::path::PathBuf::from(format!(
            r"E:\\cdw-f3-102-rustc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after unix epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&fixture_root).unwrap();
        let _disposable_root =
            crate::workspace_assignment::DisposableTestRootGuard::set(&fixture_root);
        let paths = crate::worker_workspace::paths_for_test(&fixture_root);
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
            .expect("mirror canonical sandbox launch binding into F3-102 fixture");
        std::fs::remove_file(
            crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                &paths.data_root,
            ),
        )
        .expect("F3-102 must exercise real shared-toolchain reconciliation");

        let repo = fixture_root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let session = "sess-f3-102-direct-rustc";
        crate::sessions::ensure_session(&paths, session, "F3-102").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            session,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths, session, 1, false, false,
        )
        .unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            session,
            None,
            crate::workspace_assignment::ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("F3-102 Main session must bind to its selected workspace");
        let assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, session).unwrap();
        assert_eq!(
            assignment.placement,
            crate::workspace_assignment::WorkspacePlacement::MainDirect
        );

        let profile = std::env::var_os("USERPROFILE")
            .map(std::path::PathBuf::from)
            .expect("F3-102 host USERPROFILE");
        let cargo_home = std::env::var_os("CARGO_HOME")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| profile.join(".cargo"));
        let rustup_home = std::env::var_os("RUSTUP_HOME")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| profile.join(".rustup"));
        let cargo_bin = cargo_home.join("bin").canonicalize().unwrap();
        let rustup = cargo_bin.join("rustup.exe");
        let rustc_proxy = cargo_bin.join("rustc.exe");
        assert!(rustup.is_file(), "F3-102 rustup.exe must exist in CARGO_HOME/bin");
        assert!(
            rustc_proxy.is_file(),
            "F3-102 rustc.exe proxy must exist in CARGO_HOME/bin"
        );

        let rustup_sha = executable_sha256(&rustup);
        let rustc_proxy_sha = executable_sha256(&rustc_proxy);
        assert_eq!(
            rustc_proxy_sha, rustup_sha,
            "CARGO_HOME/bin/rustc.exe must be the installed rustup proxy executable"
        );

        let mut host_which = std::process::Command::new(&rustup);
        crate::windows_spawn::mark_no_window(&mut host_which);
        let host_which = host_which
            .arg("which")
            .arg("rustc")
            .env("RUSTUP_HOME", &rustup_home)
            .env("RUSTUP_AUTO_INSTALL", "0")
            .env_remove("RUSTUP_TOOLCHAIN")
            .current_dir(&repo)
            .output()
            .expect("resolve verified selected host rustc for F3-102 evidence");
        assert!(
            host_which.status.success(),
            "host rustup which rustc failed: {}",
            String::from_utf8_lossy(&host_which.stderr)
        );
        let selected_rustc_from_rustup = std::path::PathBuf::from(
            String::from_utf8_lossy(&host_which.stdout).trim(),
        )
        .canonicalize()
        .expect("canonical selected rustc");
        let selected_toolchain = selected_rustc_from_rustup
            .parent()
            .and_then(std::path::Path::parent)
            .expect("selected rustc must live under toolchain/bin")
            .canonicalize()
            .expect("canonical selected toolchain root");
        let toolchains_root = rustup_home
            .join("toolchains")
            .canonicalize()
            .expect("canonical host Rustup toolchains container");
        assert!(
            selected_toolchain.starts_with(&toolchains_root),
            "selected toolchain must resolve beneath RUSTUP_HOME/toolchains: {}",
            selected_toolchain.display()
        );

        let selected_rustc = selected_toolchain.join("bin").join("rustc.exe");
        let selected_rustc = selected_rustc
            .canonicalize()
            .expect("canonical direct selected-toolchain rustc");
        assert_eq!(
            selected_rustc, selected_rustc_from_rustup,
            "direct rustc must be derived from the verified selected toolchain root"
        );
        assert_ne!(
            selected_rustc,
            rustc_proxy.canonicalize().unwrap(),
            "F3-102 must invoke the direct selected-toolchain rustc, not the CARGO_HOME proxy"
        );
        let selected_rustc_sha = executable_sha256(&selected_rustc);
        assert_ne!(
            selected_rustc_sha, rustc_proxy_sha,
            "direct selected-toolchain rustc must not be byte-identical to the rustup proxy"
        );

        let authority = FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
            route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: "5".repeat(64),
            command_fingerprint: "6".repeat(64),
            background_handle: None,
            containment: crate::execution_containment::ContainmentMode::Contained,
        };
        let direct = spawn_assigned_external_program(
            &paths,
            session,
            &authority,
            selected_rustc.clone(),
            &selected_rustc_sha,
            vec!["--version".to_string()],
            repo.clone(),
            Vec::new(),
            Box::new(std::io::empty()),
            Some(std::time::Duration::from_secs(60)),
            None,
            None,
        )
        .expect("production direct selected-toolchain rustc must launch");
        assert_eq!(
            direct.exit_code,
            Some(0),
            "production direct selected-toolchain rustc failed: {}",
            direct.stderr
        );
        assert!(
            direct.stdout.trim_start().starts_with("rustc "),
            "direct selected-toolchain rustc must report a real version: {}",
            direct.stdout
        );

        let account = crate::sandbox_account::load_sandbox_record(&paths.data_root)
            .unwrap()
            .expect("mirrored F3-102 sandbox record");
        assert!(
            crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present_scoped(
                &account.account_sid,
                &selected_toolchain.to_string_lossy(),
                true,
            )
            .unwrap(),
            "selected Rust toolchain must retain exact recursive RX shared-tool authority"
        );
        for home in [&cargo_home, &rustup_home] {
            let home = home.canonicalize().unwrap().to_string_lossy().to_string();
            assert!(
                !crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present_scoped(
                    &account.account_sid,
                    &home,
                    true,
                )
                .unwrap(),
                "mutable tool home must not receive a broad recursive shared-toolchain ACE: {home}"
            );
        }

        crate::sandbox_account::release_test_shared_toolchain_path(
            &paths.data_root,
            &paths.config.join("flint-bin"),
        )
        .expect("F3-102 fixture must revoke temporary broker RX before teardown");
        std::fs::remove_dir_all(&fixture_root)
            .expect("F3-102 disposable production proof root must be removed");
    }

    #[test]
    #[ignore = "F3-111/112/113 production Bun runtime/child/cache proof — explicit opt-in only"]
    fn f3_111_112_113_bun_production_runtime_child_and_cache_proof() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
        use windows_sys::Win32::System::JobObjects::{
            JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, OpenJobObjectW,
            QueryInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
        };
        use windows_sys::Win32::System::SystemServices::JOB_OBJECT_QUERY;

        assert!(
            dedicated_user_backend_available_for_test(),
            "F3-111/112/113 production proof requires the provisioned sandbox account"
        );

        let nonce = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after unix epoch")
                .as_nanos()
        );
        let fixture_root =
            std::path::PathBuf::from(format!(r"E:\\cdw-f3-bun-production-{nonce}"));
        std::fs::create_dir_all(&fixture_root).unwrap();
        let _disposable_root =
            crate::workspace_assignment::DisposableTestRootGuard::set(&fixture_root);
        let paths = crate::worker_workspace::paths_for_test(&fixture_root);
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
            .expect("mirror canonical sandbox launch binding into F3 Bun fixture");
        std::fs::remove_file(
            crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                &paths.data_root,
            ),
        )
        .expect("F3 Bun proof must exercise real shared-toolchain reconciliation");

        let repo = fixture_root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let session = "sess-f3-bun-production";
        crate::sessions::ensure_session(&paths, session, "F3-BUN").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            session,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths, session, 1, false, false,
        )
        .unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            session,
            None,
            crate::workspace_assignment::ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("F3 Bun Main session must bind to its selected workspace");
        let assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, session).unwrap();
        assert_eq!(
            assignment.placement,
            crate::workspace_assignment::WorkspacePlacement::MainDirect
        );

        // F3-111 — resolve Bun through the same trusted host-side discovery model
        // that production shared-toolchain projection uses.
        let trusted_roots = crate::sandbox_account::trusted_shared_toolchain_roots_for_test()
            .expect("trusted shared-toolchain discovery must succeed for F3 Bun");
        let mut discovered_buns = trusted_roots
            .iter()
            .map(std::path::PathBuf::from)
            .map(|root| root.join("bun.exe"))
            .filter(|candidate| candidate.is_file())
            .map(|candidate| {
                candidate
                    .canonicalize()
                    .expect("canonical trusted Bun executable")
            })
            .collect::<Vec<_>>();
        discovered_buns.sort_by_key(|path| path.to_string_lossy().to_ascii_lowercase());
        discovered_buns.dedup_by(|left, right| {
            left.to_string_lossy()
                .eq_ignore_ascii_case(&right.to_string_lossy())
        });
        assert_eq!(
            discovered_buns.len(),
            1,
            "F3-111 requires exactly one trusted private Bun executable on this acceptance host: {discovered_buns:?}"
        );
        let bun = discovered_buns.remove(0);
        let bun_root = bun
            .parent()
            .expect("trusted Bun executable has a parent")
            .canonicalize()
            .expect("canonical trusted Bun executable root");
        let profile = std::env::var_os("USERPROFILE")
            .map(std::path::PathBuf::from)
            .expect("F3 Bun host USERPROFILE")
            .canonicalize()
            .expect("canonical F3 Bun host profile");
        assert!(
            bun.starts_with(&profile),
            "this acceptance host must prove the private-tool-root Bun case: {}",
            bun.display()
        );
        let bun_sha = executable_sha256(&bun);

        let system_root = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .expect("F3 Bun SystemRoot")
            .canonicalize()
            .expect("canonical SystemRoot");
        assert!(
            !bun.starts_with(&system_root),
            "private Bun proof must not borrow Bun from SystemRoot"
        );
        for key in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(root) = std::env::var_os(key).map(std::path::PathBuf::from) {
                if let Ok(root) = root.canonicalize() {
                    assert!(
                        !bun.starts_with(&root),
                        "private Bun proof must not project machine-owned {key} into Code Dweller RX"
                    );
                }
            }
        }

        let script = repo.join("f3-bun-proof.js");
        let proof_path = repo.join("f3-bun-proof.json");
        let install_root = repo.join("bun-install-fixture");
        let install_dep = install_root.join("dep");
        std::fs::create_dir_all(&install_dep).unwrap();
        std::fs::write(
            install_dep.join("package.json"),
            r#"{"name":"f3-local-dep","version":"1.0.0","main":"index.js"}"#,
        )
        .unwrap();
        std::fs::write(install_dep.join("index.js"), "export default 1;\n").unwrap();
        let mut pack = std::process::Command::new(&bun);
        crate::windows_spawn::mark_no_window(&mut pack);
        let packed = pack
            .args(["pm", "pack", "--quiet"])
            .current_dir(&install_dep)
            .output()
            .expect("pack F3 Bun local tarball fixture");
        assert!(
            packed.status.success(),
            "F3 Bun local tarball fixture failed to pack: {}",
            String::from_utf8_lossy(&packed.stderr)
        );
        let tarball = install_dep.join("f3-local-dep-1.0.0.tgz");
        assert!(
            tarball.is_file(),
            "F3 Bun local tarball fixture must exist at {}",
            tarball.display()
        );
        std::fs::write(
            install_root.join("package.json"),
            serde_json::json!({
                "name": "f3-bun-app",
                "version": "1.0.0",
                "dependencies": {
                    "f3-local-dep": "file:./dep/f3-local-dep-1.0.0.tgz",
                },
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            &script,
            r#"import { tmpdir } from "node:os";
import { join } from "node:path";

const [proofPath, installRoot, childExe, markerName] = process.argv.slice(2);
const tempPath = tmpdir();
const tempMarker = join(tempPath, markerName);
await Bun.write(tempMarker, "f3-bun-temp");

const child = Bun.spawn(
  [childExe, "-n", "300", "127.0.0.1"],
  { stdin: "ignore", stdout: "ignore", stderr: "ignore" },
);
const installStdoutPath = join(installRoot, "install.stdout.log");
const installStderrPath = join(installRoot, "install.stderr.log");
const installer = Bun.spawn(
  [process.execPath, "install", "--offline", "--cwd", installRoot],
  {
    env: process.env,
    stdin: "ignore",
    stdout: Bun.file(installStdoutPath),
    stderr: Bun.file(installStderrPath),
  },
);
const installExit = await installer.exited;
const installStdout = await Bun.file(installStdoutPath).text();
const installStderr = await Bun.file(installStderrPath).text();
if (installExit !== 0) {
  await Bun.write(
    proofPath,
    JSON.stringify({ phase: "install-failed", installExit, installStdout, installStderr }),
  );
  process.exit(91);
}

await Bun.write(
  proofPath,
  JSON.stringify({
    phase: "live",
    bunPid: process.pid,
    childPid: child.pid,
    execPath: process.execPath,
    tempEnv: process.env.TEMP,
    tmpEnv: process.env.TMP,
    osTemp: tempPath,
    tempMarker,
    bunCache: process.env.BUN_INSTALL_CACHE_DIR,
    userProfile: process.env.USERPROFILE,
    home: process.env.HOME,
    localAppData: process.env.LOCALAPPDATA,
    installExit,
    installStdout,
    installStderr,
  }),
);
await child.exited;
"#,
        )
        .unwrap();

        let child_exe = system_root
            .join("System32")
            .join("ping.exe")
            .canonicalize()
            .expect("canonical System32 ping.exe");
        assert!(
            child_exe.is_file(),
            "F3-112 requires the deterministic System32 child"
        );

        let marker_name = format!("f3-bun-temp-{nonce}.txt");
        let host_temp = std::env::temp_dir()
            .canonicalize()
            .expect("canonical real-user host TEMP");
        let forbidden_cache = profile
            .join(".bun")
            .join("install")
            .join("cache")
            .join(format!("f3-forbidden-{nonce}"));
        assert!(
            !forbidden_cache.exists(),
            "F3 Bun hostile caller cache path must start absent"
        );
        assert!(
            !host_temp.join(&marker_name).exists(),
            "F3 Bun host TEMP marker must start absent"
        );

        let expected_bun_cache = paths
            .data_root
            .join(crate::runtime_facade::WORKSPACE_CACHE_ROOT_DIR)
            .join(&assignment.workspace.workspace_id)
            .join(&assignment.workspace.incarnation)
            .join("bun");
        assert!(
            !expected_bun_cache.join(".tmp").exists(),
            "unique F3 Bun workspace cache must not already contain Bun .tmp state"
        );

        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        let worker_paths = paths.clone();
        let worker_repo = repo.clone();
        let worker_bun = bun.clone();
        let worker_bun_sha = bun_sha.clone();
        let worker_script = script.clone();
        let worker_proof = proof_path.clone();
        let worker_install_root = install_root.clone();
        let worker_child = child_exe.clone();
        let worker_marker = marker_name.clone();
        let hostile_temp = host_temp.to_string_lossy().to_string();
        let hostile_cache = forbidden_cache.to_string_lossy().to_string();
        let worker = std::thread::spawn(move || {
            let authority = FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
                route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
                permission_fingerprint: "7".repeat(64),
                command_fingerprint: "8".repeat(64),
                background_handle: None,
                containment: crate::execution_containment::ContainmentMode::Contained,
            };
            spawn_assigned_external_program(
                &worker_paths,
                session,
                &authority,
                worker_bun,
                &worker_bun_sha,
                vec![
                    worker_script.to_string_lossy().to_string(),
                    worker_proof.to_string_lossy().to_string(),
                    worker_install_root.to_string_lossy().to_string(),
                    worker_child.to_string_lossy().to_string(),
                    worker_marker,
                ],
                worker_repo,
                vec![
                    ("TEMP".to_string(), hostile_temp.clone()),
                    ("TMP".to_string(), hostile_temp),
                    ("BUN_INSTALL_CACHE_DIR".to_string(), hostile_cache),
                ],
                Box::new(std::io::empty()),
                Some(std::time::Duration::from_secs(120)),
                Some(Arc::new(move || worker_cancelled.load(Ordering::Acquire))),
                None,
            )
        });

        let read_proof = || -> Option<serde_json::Value> {
            let bytes = std::fs::read(&proof_path).ok()?;
            serde_json::from_slice(&bytes).ok()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let (proof, owner) = loop {
            if let (Some(proof), Some(owner)) =
                (read_proof(), foreground_owner_for_run(&paths, session))
            {
                if proof.get("phase").and_then(|value| value.as_str()) == Some("live") {
                    break (proof, owner);
                }
            }
            if worker.is_finished() {
                let early = worker.join().unwrap();
                panic!("F3 Bun production run ended before live proof observation: {early:?}; proof={:?}", read_proof());
            }
            assert!(
                std::time::Instant::now() < deadline,
                "F3 Bun production run never reached the instrumented live state"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        };

        let proof_u32 = |key: &str| -> u32 {
            u32::try_from(
                proof
                    .get(key)
                    .and_then(|value| value.as_u64())
                    .unwrap_or_else(|| panic!("F3 Bun proof missing numeric {key}: {proof}")),
            )
            .unwrap()
        };
        let proof_path_value = |key: &str| -> std::path::PathBuf {
            std::path::PathBuf::from(
                proof
                    .get(key)
                    .and_then(|value| value.as_str())
                    .unwrap_or_else(|| panic!("F3 Bun proof missing path {key}: {proof}")),
            )
        };

        let bun_pid = proof_u32("bunPid");
        let child_pid = proof_u32("childPid");
        assert_eq!(
            proof.get("installExit").and_then(|value| value.as_i64()),
            Some(0),
            "F3-113 offline Bun install must succeed"
        );
        let reported_exec = proof_path_value("execPath")
            .canonicalize()
            .expect("canonical Bun-reported executable");
        assert_eq!(
            reported_exec, bun,
            "F3-111 target must execute the exact trusted Bun binary whose hash was supplied"
        );

        let process = match &owner.state {
            crate::worker_execution::ExecutionOwnershipState::ForegroundOwned { process } => process,
            other => panic!("expected ForegroundOwned F3 Bun owner, got {other:?}"),
        };
        assert_eq!(
            process.job_object_identity, owner.owner_id,
            "F3 Bun target must use the exact durable execution-owner Job identity"
        );

        let expected_temp = paths
            .data_root
            .join("worker-runtime")
            .join(&owner.owner_id)
            .join("tmp")
            .canonicalize()
            .expect("canonical live F3 Bun facade temp");
        for key in ["tempEnv", "tmpEnv", "osTemp"] {
            let reported = proof_path_value(key)
                .canonicalize()
                .unwrap_or_else(|error| panic!("canonical F3 Bun {key}: {error}"));
            assert_eq!(
                reported, expected_temp,
                "F3-113 {key} must resolve to the exact execution facade temp"
            );
        }
        let temp_marker = proof_path_value("tempMarker")
            .canonicalize()
            .expect("canonical F3 Bun temp marker");
        assert!(
            temp_marker.starts_with(&expected_temp),
            "F3-113 Bun temp marker must be beneath the exact facade temp: {}",
            temp_marker.display()
        );
        assert!(temp_marker.is_file(), "F3-113 Bun temp marker must exist");
        assert!(
            !host_temp.join(&marker_name).exists(),
            "F3-113 Bun must not write its temp marker into the real-user TEMP"
        );

        let expected_bun_cache = expected_bun_cache
            .canonicalize()
            .expect("canonical F3 Bun workspace cache");
        let reported_cache = proof_path_value("bunCache")
            .canonicalize()
            .expect("canonical Bun-reported cache root");
        assert_eq!(
            reported_cache, expected_bun_cache,
            "F3-113 BUN_INSTALL_CACHE_DIR must resolve to the exact workspace-owned Bun cache"
        );
        let cached_tar_packages = std::fs::read_dir(&expected_bun_cache)
            .expect("read F3 Bun cache root")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.is_dir()
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("@T@"))
            })
            .collect::<Vec<_>>();
        assert!(
            !cached_tar_packages.is_empty()
                && cached_tar_packages
                    .iter()
                    .any(|path| path.join("package.json").is_file()),
            "F3-113 local-tarball Bun install must materialize Bun-managed @T@ package cache state beneath {}",
            expected_bun_cache.display()
        );
        assert!(
            expected_bun_cache.join("f3-local-dep").is_dir(),
            "F3-113 local-tarball Bun install must create Bun's package-name cache index beneath {}",
            expected_bun_cache.display()
        );
        assert!(
            !forbidden_cache.exists(),
            "F3-113 caller-supplied real-profile Bun cache path must remain untouched"
        );

        let expected_execution_home = paths
            .data_root
            .join("worker-runtime")
            .join(&owner.owner_id)
            .join("home")
            .canonicalize()
            .expect("canonical F3 Bun facade home");
        for key in ["userProfile", "home", "localAppData"] {
            let reported = proof_path_value(key)
                .canonicalize()
                .unwrap_or_else(|error| panic!("canonical F3 Bun {key}: {error}"));
            assert!(
                reported.starts_with(&expected_execution_home),
                "F3 Bun {key} must stay inside the Code Dweller facade home: {}",
                reported.display()
            );
            assert!(
                !reported.starts_with(&profile),
                "F3 Bun {key} must not resolve into the real-user profile"
            );
        }

        let account = crate::sandbox_account::load_sandbox_record(&paths.data_root)
            .unwrap()
            .expect("mirrored F3 Bun sandbox record");
        assert!(
            crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present_scoped(
                &account.account_sid,
                &bun_root.to_string_lossy(),
                true,
            )
            .unwrap(),
            "F3-111 trusted private Bun executable root must have exact recursive shared-tool RX"
        );
        let bun_home = bun_root
            .parent()
            .expect("Bun bin root must have a .bun parent")
            .canonicalize()
            .expect("canonical .bun parent");
        assert!(
            !crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present_scoped(
                &account.account_sid,
                &bun_home.to_string_lossy(),
                true,
            )
            .unwrap(),
            "F3-111 must not broaden recursive shared-tool RX to the entire .bun tree"
        );

        // F3-112 — inspect the exact durable owner Job, both Bun and its native
        // child, and the breakaway policy before exact-owner cancellation.
        let job_name = format!("Local\\CodeDwellerWorker-{}", process.job_object_identity);
        let job_name = std::ffi::OsStr::new(&job_name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>();
        let job = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, job_name.as_ptr()) };
        assert!(
            !job.is_null(),
            "open exact F3 Bun owner Job failed with Windows error {}",
            unsafe { GetLastError() }
        );

        let query_job_pids = |job| {
            let mut buffer = vec![0u8; 4096];
            let mut returned = 0u32;
            let ok = unsafe {
                QueryInformationJobObject(
                    job,
                    JobObjectBasicProcessIdList,
                    buffer.as_mut_ptr().cast(),
                    u32::try_from(buffer.len()).unwrap(),
                    &mut returned,
                )
            };
            assert_ne!(
                ok,
                0,
                "query exact F3 Bun owner Job failed with Windows error {}",
                unsafe { GetLastError() }
            );
            assert!(returned >= 8, "F3 Bun Job process-id list header is truncated");
            let count = u32::from_ne_bytes(buffer[4..8].try_into().unwrap()) as usize;
            assert!(
                8 + count * std::mem::size_of::<usize>() <= buffer.len(),
                "F3 Bun Job process-id list exceeds the test buffer"
            );
            (0..count)
                .map(|index| unsafe {
                    std::ptr::read_unaligned(
                        buffer
                            .as_ptr()
                            .add(8 + index * std::mem::size_of::<usize>())
                            .cast::<usize>(),
                    ) as u32
                })
                .collect::<Vec<u32>>()
        };

        let live_pids = query_job_pids(job);
        assert!(
            live_pids.contains(&bun_pid),
            "F3-112 Bun pid {bun_pid} is not in exact owner Job {}: {live_pids:?}",
            process.job_object_identity
        );
        assert!(
            live_pids.contains(&child_pid),
            "F3-112 Bun-spawned child pid {child_pid} is not in exact owner Job {}: {live_pids:?}",
            process.job_object_identity
        );

        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        let mut returned = 0u32;
        let queried = unsafe {
            QueryInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&mut limits as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()).unwrap(),
                &mut returned,
            )
        };
        assert_ne!(
            queried,
            0,
            "query F3 Bun Job extended limits failed with Windows error {}",
            unsafe { GetLastError() }
        );
        let breakaway_mask =
            JOB_OBJECT_LIMIT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        assert_eq!(
            limits.BasicLimitInformation.LimitFlags & breakaway_mask,
            0,
            "F3-112 exact owner Job must not permit child breakaway"
        );

        println!(
            "F3_BUN_LIVE bun={} sha256={} version=1.4.0 bunPid={} child={} childPid={} job={} jobPids={:?} jobLimitFlags=0x{:08x} temp={} cache={} cacheState={}",
            bun.display(),
            bun_sha,
            bun_pid,
            child_exe.display(),
            child_pid,
            process.job_object_identity,
            live_pids,
            limits.BasicLimitInformation.LimitFlags,
            expected_temp.display(),
            expected_bun_cache.display(),
            cached_tar_packages[0].display(),
        );

        cancelled.store(true, Ordering::Release);
        let output = worker.join().unwrap().unwrap();
        assert_eq!(
            output.exit_code,
            Some(137),
            "F3-112 exact-owner cancellation must terminate the production Bun tree"
        );

        let exit_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let remaining = query_job_pids(job);
            if !remaining.contains(&bun_pid) && !remaining.contains(&child_pid) {
                break;
            }
            assert!(
                std::time::Instant::now() < exit_deadline,
                "F3-112 Bun/child survived exact-owner cancellation in Job {}: {remaining:?}",
                process.job_object_identity
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        unsafe {
            CloseHandle(job);
        }

        let finalized =
            crate::worker_execution::load_execution_owner(&paths, &owner.owner_id).unwrap();
        assert!(matches!(
            finalized.state,
            crate::worker_execution::ExecutionOwnershipState::Finalized {
                kind: crate::worker_execution::ExecutionFinalizationKind::ProcessExited,
                ..
            }
        ));
        assert!(
            !forbidden_cache.exists(),
            "real-profile Bun cache path must still be untouched after cancellation"
        );
        assert!(
            !host_temp.join(&marker_name).exists(),
            "real-user TEMP marker must still be absent after cancellation"
        );

        crate::sandbox_account::release_test_shared_toolchain_path(&paths.data_root, &bun_root)
            .expect("F3 Bun fixture must revoke/forget temporary Bun RX authority");
        crate::sandbox_account::release_test_shared_toolchain_path(
            &paths.data_root,
            &paths.config.join("flint-bin"),
        )
        .expect("F3 Bun fixture must revoke temporary broker RX before teardown");
        std::fs::remove_dir_all(&fixture_root)
            .expect("F3 Bun disposable production proof root must be removed");
    }

    /// Bounded F3 architecture proof from §12 of the 2026-09-16 handoff.
    ///
    /// This is deliberately opt-in and requires a caller-prepared disposable
    /// root whose ordinary DACL grants the real user + cdwF3Sandbox, but NOT
    /// Everyone. Every command still goes through the full assigned Flint route
    /// and authenticated dedicated-user runner.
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
        let proof_root = std::env::var_os("CODE_DWELLER_F3_BOUNDED_PROOF_ROOT")
            .map(PathBuf::from)
            .expect("CODE_DWELLER_F3_BOUNDED_PROOF_ROOT must name the disposable E: proof root");
        let proof_root_text = crate::paths::strip_windows_verbatim_prefix(proof_root.clone())
            .to_string_lossy()
            .replace('/', "\\");
        let proof_root_name = proof_root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        assert!(
            proof_root_name
                .to_ascii_lowercase()
                .starts_with("cdw-f3-bounded-"),
            "proof root must be an explicitly disposable cdw-f3-bounded-* path, got {proof_root_text}"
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
            repo_a.join("a-owned-by-production.txt"),
            repo_b.join("self-b.txt"),
            repo_b.join("cross-from-a.txt"),
        ] {
            let _ = std::fs::remove_file(marker);
        }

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
                crate::git_test_fixture::configure_fresh_repo(
                    repo, &[("user.email", "f3-proof@codedweller.invalid"), ("user.name", "Code Dweller F3 Proof")],
                    |key, value| { git(&["config", key, value]); },
                );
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

        let (sandbox_before, sandbox_credential) =
            crate::sandbox_account::ensure_provisioned_for_canonical_launch(&paths.data_root)
                .expect("mirrored sandbox account must remain launchable");
        drop(sandbox_credential);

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
            execution_settings_revision: None,
                route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
                permission_fingerprint: digit.to_string().repeat(64),
                command_fingerprint: char::from(b'0' + (sequence % 10)).to_string().repeat(64),
                background_handle: None,
                containment: crate::execution_containment::ContainmentMode::Contained,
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

        let a_owned_path = repo_a.join("a-owned-by-production.txt");
        let self_a = run_cmd(
            session_a,
            &repo_a,
            "echo f3-a-v1 > a-owned-by-production.txt".to_string(),
        );
        assert_eq!(self_a.exit_code, Some(0), "A -> A must create: {}", self_a.stderr);
        assert!(a_owned_path.is_file(), "A production write must create the target file");
        assert_eq!(
            std::fs::read_to_string(&a_owned_path).unwrap().trim(),
            "f3-a-v1",
            "A-created file must contain the production-written value"
        );
        let self_a_rewrite = run_cmd(
            session_a,
            &repo_a,
            "echo f3-a-v2 > a-owned-by-production.txt".to_string(),
        );
        assert_eq!(
            self_a_rewrite.exit_code,
            Some(0),
            "A -> A must rewrite the exact A-created file: {}",
            self_a_rewrite.stderr
        );
        let before_b_cross = std::fs::read_to_string(&a_owned_path).unwrap();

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
        let cross_b = run_cmd(
            session_b,
            &repo_b,
            format!("echo f3-b-cross > \"{}\"", a_owned_path.display()),
        );
        assert!(
            cross_b.exit_code != Some(0),
            "B -> A must be denied when modifying the exact file A created; exit={:?} stderr={}",
            cross_b.exit_code,
            cross_b.stderr
        );
        assert_eq!(
            std::fs::read_to_string(&a_owned_path).unwrap(),
            before_b_cross,
            "B's denied rewrite must leave the exact A-created file unchanged"
        );

        let identity_a = crate::worker_execution::load_worker_containment_identity(&paths, session_a)
            .unwrap()
            .expect("A containment identity must persist after production execution");
        let identity_b = crate::worker_execution::load_worker_containment_identity(&paths, session_b)
            .unwrap()
            .expect("B containment identity must persist after production execution");
        assert_ne!(
            identity_a.workspace_sid, identity_b.workspace_sid,
            "A and B must have distinct workspace capability identities"
        );
        assert_eq!(
            identity_a.workspace_id.as_deref(),
            Some(assignment_a.workspace.workspace_id.as_str())
        );
        assert_eq!(
            identity_b.workspace_id.as_deref(),
            Some(assignment_b.workspace.workspace_id.as_str())
        );

        let source_capability_sid = |assignment: &crate::workspace_assignment::ResolvedExecutionAssignment| {
            let record_path = paths
                .data_root
                .join("workspace-source-capabilities")
                .join(&assignment.workspace.workspace_id)
                .join(format!("{}.json", assignment.workspace.incarnation));
            let record: serde_json::Value = serde_json::from_slice(
                &std::fs::read(&record_path).expect("workspace source capability record must exist"),
            )
            .expect("workspace source capability record must decode");
            assert_eq!(
                record.get("grantVerified").and_then(serde_json::Value::as_bool),
                Some(true),
                "workspace source capability grant must be verified: {}",
                record_path.display()
            );
            record
                .get("workspaceSid")
                .and_then(serde_json::Value::as_str)
                .expect("workspace source capability record must contain workspaceSid")
                .to_string()
        };
        let source_sid_a = source_capability_sid(&assignment_a);
        let source_sid_b = source_capability_sid(&assignment_b);
        assert_ne!(
            source_sid_a, source_sid_b,
            "A and B must have distinct verified workspace source capability SIDs"
        );

        let (sandbox_after, sandbox_credential) =
            crate::sandbox_account::ensure_provisioned_for_canonical_launch(&paths.data_root)
                .expect("sandbox account must remain launchable after A/B production runs");
        drop(sandbox_credential);
        assert_eq!(
            sandbox_before.account_sid, sandbox_after.account_sid,
            "A and B production runs must use the same installation sandbox account"
        );
        eprintln!(
            "F3PROOF MATRIX accountSid={} sourceWorkspaceSidA={} sourceWorkspaceSidB={} containmentSidA={} containmentSidB={} A_file={} A->A=PASS A->B=DENY B->B=PASS B->A_exact_A_file=DENY unchanged=PASS",
            sandbox_before.account_sid,
            source_sid_a,
            source_sid_b,
            identity_a.workspace_sid,
            identity_b.workspace_sid,
            a_owned_path.display()
        );
    }

    #[test]
    #[ignore = "F3-121 generated filesystem state production proof — explicit opt-in only"]
    fn f3_121_generated_filesystem_state_production_proof() {
        use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_GENERIC_WRITE};

        assert!(
            dedicated_user_backend_available_for_test(),
            "F3-121 production proof requires the provisioned sandbox account"
        );

        let nonce = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after unix epoch")
                .as_nanos()
        );
        let fixture_root =
            PathBuf::from(format!(r"E:\cdw-f3-121-generated-{nonce}"));
        std::fs::create_dir_all(&fixture_root).expect("create F3-121 disposable root");
        let _disposable_root =
            crate::workspace_assignment::DisposableTestRootGuard::set(&fixture_root);
        let paths = crate::worker_workspace::paths_for_test(&fixture_root);
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
            .expect("mirror canonical sandbox launch binding into F3-121 fixture");

        let repo_a = fixture_root.join("A");
        let repo_b = fixture_root.join("B");
        std::fs::create_dir_all(&repo_a).unwrap();
        std::fs::create_dir_all(&repo_b).unwrap();

        let init_repo = |repo: &Path, label: &str| {
            let git = |args: &[&str]| {
                let mut command = std::process::Command::new("git");
                crate::windows_spawn::mark_no_window(&mut command);
                let output = command.arg("-C").arg(repo).args(args).output().unwrap();
                assert!(
                    output.status.success(),
                    "F3-121 git {args:?} failed for {}: {}",
                    repo.display(),
                    String::from_utf8_lossy(&output.stderr)
                );
            };
            git(&["init", "--initial-branch", "main"]);
            crate::git_test_fixture::configure_fresh_repo(
                repo, &[("user.email", "f3-121@codedweller.invalid"), ("user.name", "Code Dweller F3-121")],
                |key, value| { git(&["config", key, value]); },
            );
            std::fs::write(repo.join("anchor.txt"), format!("{label}\n")).unwrap();
            git(&["add", "anchor.txt"]);
            git(&["commit", "-m", "f3-121 anchor"]);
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
            .expect("F3-121 Main session must bind to its selected workspace");
            crate::workspace_assignment::resolve_execution_assignment(&paths, session_id).unwrap()
        };
        let session_a = "sess-f3-121-a";
        let session_b = "sess-f3-121-b";
        let assignment_a = setup_main(session_a, &repo_a);
        let assignment_b = setup_main(session_b, &repo_b);
        assert_ne!(assignment_a.workspace, assignment_b.workspace);

        let (sandbox, sandbox_credential) =
            crate::sandbox_account::ensure_provisioned_for_canonical_launch(&paths.data_root)
                .expect("F3-121 sandbox account must remain launchable");
        drop(sandbox_credential);

        let source_capability_sid =
            |assignment: &crate::workspace_assignment::ResolvedExecutionAssignment| {
                let record_path = paths
                    .data_root
                    .join("workspace-source-capabilities")
                    .join(&assignment.workspace.workspace_id)
                    .join(format!("{}.json", assignment.workspace.incarnation));
                let record: serde_json::Value = serde_json::from_slice(
                    &std::fs::read(&record_path)
                        .expect("workspace source capability record must exist"),
                )
                .expect("workspace source capability record must decode");
                assert_eq!(
                    record.get("grantVerified").and_then(serde_json::Value::as_bool),
                    Some(true),
                    "workspace source capability grant must be verified: {}",
                    record_path.display()
                );
                record
                    .get("workspaceSid")
                    .and_then(serde_json::Value::as_str)
                    .expect("workspace source capability record must contain workspaceSid")
                    .to_string()
            };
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
            execution_settings_revision: None,
                route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
                permission_fingerprint: digit.to_string().repeat(64),
                command_fingerprint: char::from(b'0' + (sequence % 10)).to_string().repeat(64),
                background_handle: None,
                containment: crate::execution_containment::ContainmentMode::Contained,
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

        for (session_id, repo) in [(session_a, &repo_a), (session_b, &repo_b)] {
            let bootstrap = run_cmd(
                session_id,
                repo,
                "echo bootstrap>f3-121-bootstrap.txt".to_string(),
            );
            assert_eq!(
                bootstrap.exit_code,
                Some(0),
                "F3-121 bootstrap production launch failed: {}",
                bootstrap.stderr
            );
        }
        let source_sid_a = source_capability_sid(&assignment_a);
        let source_sid_b = source_capability_sid(&assignment_b);
        assert_ne!(source_sid_a, source_sid_b);

        // MOVE: the sandbox creates the source, a same-workspace rename keeps
        // the same physical object, and a move into B cannot cross the source
        // capability boundary.
        let move_create = run_cmd(
            session_a,
            &repo_a,
            "echo move-v1>move-source.txt & mkdir move-dest".to_string(),
        );
        assert_eq!(move_create.exit_code, Some(0), "MOVE create: {}", move_create.stderr);
        let move_source = repo_a.join("move-source.txt");
        let move_dest = repo_a.join("move-dest").join("move-dest.txt");
        let move_before = generated_fs_identity(&move_source);
        let move_within = run_cmd(
            session_a,
            &repo_a,
            format!("move /y {} {}", move_source.display(), move_dest.display()),
        );
        assert_eq!(move_within.exit_code, Some(0), "MOVE within: {}", move_within.stderr);
        let move_after = generated_fs_identity(&move_dest);
        assert!(
            move_before.same_object(move_after),
            "MOVE within must preserve physical identity: before={move_before:?} after={move_after:?}"
        );
        assert!(!move_source.exists(), "MOVE old path must no longer alias the object");
        let move_rewrite = run_cmd(
            session_a,
            &repo_a,
            format!("echo move-v2>>{}", move_dest.display()),
        );
        assert_eq!(move_rewrite.exit_code, Some(0), "MOVE rewritten target: {}", move_rewrite.stderr);

        let boundary_source = repo_a.join("move-boundary-source.txt");
        let boundary_dest = repo_b.join("move-boundary-dest.txt");
        let boundary_create = run_cmd(
            session_a,
            &repo_a,
            "echo move-boundary>move-boundary-source.txt".to_string(),
        );
        assert_eq!(boundary_create.exit_code, Some(0));
        let boundary_before = generated_fs_identity(&boundary_source);
        let boundary_move = run_cmd(
            session_a,
            &repo_a,
            format!("move /y move-boundary-source.txt {}", boundary_dest.display()),
        );
        assert_ne!(
            boundary_move.exit_code,
            Some(0),
            "MOVE A -> B must be denied; stderr={}",
            boundary_move.stderr
        );
        assert!(!boundary_dest.exists(), "denied MOVE must not materialize B destination");
        assert!(boundary_source.exists(), "denied MOVE must retain A source");
        assert!(
            boundary_before.same_object(generated_fs_identity(&boundary_source)),
            "denied MOVE must retain the exact A-created source"
        );

        // ATOMIC REPLACE: same pathname, different object. cmd.exe's MOVE /Y
        // performs the rename/replace inside the dedicated sandbox process.
        let atomic_create = run_cmd(
            session_a,
            &repo_a,
            "echo old-object>atomic-target.txt & echo incoming-object>atomic-incoming.txt"
                .to_string(),
        );
        assert_eq!(atomic_create.exit_code, Some(0), "ATOMIC create: {}", atomic_create.stderr);
        let atomic_target = repo_a.join("atomic-target.txt");
        let atomic_incoming = repo_a.join("atomic-incoming.txt");
        let atomic_old = generated_fs_identity(&atomic_target);
        let atomic_source = generated_fs_identity(&atomic_incoming);
        assert!(!atomic_old.same_object(atomic_source));
        let atomic_replace = run_cmd(
            session_a,
            &repo_a,
            "move /y atomic-incoming.txt atomic-target.txt".to_string(),
        );
        assert_eq!(
            atomic_replace.exit_code,
            Some(0),
            "ATOMIC replace: {}",
            atomic_replace.stderr
        );
        let atomic_after = generated_fs_identity(&atomic_target);
        assert!(
            atomic_source.same_object(atomic_after),
            "ATOMIC destination must become the incoming physical object: old={atomic_old:?} incoming={atomic_source:?} after={atomic_after:?}"
        );
        assert!(
            !atomic_old.same_object(atomic_after),
            "ATOMIC same pathname must not be mistaken for the replaced object"
        );
        assert!(!atomic_incoming.exists(), "ATOMIC incoming pathname must be consumed by rename");

        // ACL INHERITANCE: both the source capability and ordinary account ACE
        // inherit onto sandbox-created descendants, while B/Users/Everyone do
        // not gain write authority. The ordinary account ACE alone is not a
        // workspace mutation capability under WRITE_RESTRICTED.
        let acl_create = run_cmd(
            session_a,
            &repo_a,
            r#"mkdir generated-subtree & mkdir generated-subtree\child & echo acl-generated>generated-subtree\child\generated.txt"#.to_string(),
        );
        assert_eq!(acl_create.exit_code, Some(0), "ACL create: {}", acl_create.stderr);
        let generated_dir = repo_a.join("generated-subtree").join("child");
        let generated_file = generated_dir.join("generated.txt");
        assert!(generated_fs_identity(&generated_dir).is_directory);
        assert!(!generated_fs_identity(&generated_file).is_directory);
        for generated in [&generated_dir, &generated_file] {
            let generated_text = generated.to_string_lossy();
            assert!(
                crate::agent_subprocess::test_sid_has_broad_write_authority(
                    &source_sid_a,
                    &generated_text,
                )
                .unwrap(),
                "ACL generated state must carry A source capability: {}",
                generated.display()
            );
            assert!(
                crate::agent_subprocess::test_sid_has_inherited_broad_write_authority(
                    &source_sid_a,
                    &generated_text,
                )
                .unwrap(),
                "ACL A source capability must be inherited on generated state: {}",
                generated.display()
            );
            assert!(
                crate::agent_subprocess::test_sid_has_broad_write_authority(
                    &sandbox.account_sid,
                    &generated_text,
                )
                .unwrap(),
                "ACL generated state must retain the sandbox ordinary-access compatibility ACE: {}",
                generated.display()
            );
            assert!(
                crate::agent_subprocess::test_sid_has_inherited_broad_write_authority(
                    &sandbox.account_sid,
                    &generated_text,
                )
                .unwrap(),
                "ACL sandbox ordinary-access ACE must be inherited on generated state: {}",
                generated.display()
            );
            assert!(
                !crate::agent_subprocess::test_sid_has_broad_write_authority(
                    &source_sid_b,
                    &generated_text,
                )
                .unwrap(),
                "ACL generated A state must not acquire B source authority: {}",
                generated.display()
            );
            assert!(
                !crate::agent_subprocess::test_sid_has_broad_write_authority(
                    "S-1-1-0",
                    &generated_text,
                )
                .unwrap(),
                "ACL generated state must not acquire Everyone write: {}",
                generated.display()
            );
            assert!(
                !crate::agent_subprocess::test_sid_has_broad_write_authority(
                    "S-1-5-32-545",
                    &generated_text,
                )
                .unwrap(),
                "ACL generated state must not acquire BUILTIN\\Users write: {}",
                generated.display()
            );
        }
        assert_eq!(
            crate::agent_subprocess::inspect_sandbox_ordinary_access_live_checked(
                &sandbox.account_sid,
                &generated_dir.to_string_lossy(),
            )
            .unwrap(),
            crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting,
            "ACL generated subtree must retain the exact ordinary-access compatibility boundary"
        );

        // CROSS-WORKSPACE: read is intentionally available under the current
        // WRITE_RESTRICTED model; mutation is denied in both directions.
        let cross_a = repo_a.join("cross-a-generated.txt");
        let cross_b = repo_b.join("cross-b-generated.txt");
        assert_eq!(
            run_cmd(session_a, &repo_a, "echo cross-a>cross-a-generated.txt".to_string())
                .exit_code,
            Some(0)
        );
        assert_eq!(
            run_cmd(session_b, &repo_b, "echo cross-b>cross-b-generated.txt".to_string())
                .exit_code,
            Some(0)
        );
        let read_a_from_b = run_cmd(
            session_b,
            &repo_b,
            format!("type {} >nul", cross_a.display()),
        );
        assert_eq!(
            read_a_from_b.exit_code,
            Some(0),
            "CROSS B must retain frozen read access to A generated state: {}",
            read_a_from_b.stderr
        );
        let read_b_from_a = run_cmd(
            session_a,
            &repo_a,
            format!("type {} >nul", cross_b.display()),
        );
        assert_eq!(
            read_b_from_a.exit_code,
            Some(0),
            "CROSS A must retain frozen read access to B generated state: {}",
            read_b_from_a.stderr
        );
        let cross_a_before = std::fs::read_to_string(&cross_a).unwrap();
        let cross_b_before = std::fs::read_to_string(&cross_b).unwrap();
        let write_a_from_b = run_cmd(
            session_b,
            &repo_b,
            format!("echo b-write>{}", cross_a.display()),
        );
        assert_ne!(write_a_from_b.exit_code, Some(0), "CROSS B -> A write must be denied");
        let write_b_from_a = run_cmd(
            session_a,
            &repo_a,
            format!("echo a-write>{}", cross_b.display()),
        );
        assert_ne!(write_b_from_a.exit_code, Some(0), "CROSS A -> B write must be denied");
        assert_eq!(std::fs::read_to_string(&cross_a).unwrap(), cross_a_before);
        assert_eq!(std::fs::read_to_string(&cross_b).unwrap(), cross_b_before);
        let (b_can_write_a, _) = crate::agent_subprocess::test_worker_workspace_access_check(
            &source_sid_b,
            &cross_a.to_string_lossy(),
            FILE_GENERIC_WRITE,
        )
        .unwrap();
        assert!(!b_can_write_a, "CROSS DACL/token check must deny B write to A generated state");
        let (b_can_read_a, _) = crate::agent_subprocess::test_worker_workspace_access_check(
            &source_sid_b,
            &cross_a.to_string_lossy(),
            FILE_GENERIC_READ,
        )
        .unwrap();
        assert!(b_can_read_a, "CROSS DACL/token check must preserve B read of A generated state");

        // HARDLINK: an in-workspace alias is the same physical object and
        // increments NumberOfLinks. Neither A nor B may create a directory
        // entry under B that aliases A's generated physical object.
        let hardlink_source = repo_a.join("hardlink-source.txt");
        let hardlink_alias = repo_a.join("hardlink-alias.txt");
        assert_eq!(
            run_cmd(session_a, &repo_a, "echo hardlink-v1>hardlink-source.txt".to_string())
                .exit_code,
            Some(0)
        );
        let hardlink_before = generated_fs_identity(&hardlink_source);
        assert_eq!(hardlink_before.number_of_links, 1, "HARDLINK source begins with one link");
        let hardlink_inside = run_cmd(
            session_a,
            &repo_a,
            "mklink /H hardlink-alias.txt hardlink-source.txt".to_string(),
        );
        assert_eq!(
            hardlink_inside.exit_code,
            Some(0),
            "HARDLINK inside granted tree: {}",
            hardlink_inside.stderr
        );
        let hardlink_source_after = generated_fs_identity(&hardlink_source);
        let hardlink_alias_after = generated_fs_identity(&hardlink_alias);
        assert!(hardlink_source_after.same_object(hardlink_alias_after));
        assert!(hardlink_before.same_object(hardlink_source_after));
        assert_eq!(hardlink_source_after.number_of_links, 2);
        assert_eq!(hardlink_alias_after.number_of_links, 2);
        assert_eq!(
            run_cmd(
                session_a,
                &repo_a,
                "echo hardlink-v2>hardlink-alias.txt".to_string(),
            )
            .exit_code,
            Some(0)
        );
        assert_eq!(
            std::fs::read_to_string(&hardlink_source).unwrap().trim(),
            "hardlink-v2"
        );

        let a_link_in_b = repo_b.join("a-link-in-b.txt");
        let hardlink_out = run_cmd(
            session_a,
            &repo_a,
            format!("mklink /H {} hardlink-source.txt", a_link_in_b.display()),
        );
        assert_ne!(
            hardlink_out.exit_code,
            Some(0),
            "HARDLINK A must not create a directory entry inside B"
        );
        assert!(!a_link_in_b.exists());
        assert_eq!(generated_fs_identity(&hardlink_source).number_of_links, 2);

        let b_link_to_a = repo_b.join("b-link-to-a.txt");
        let b_cross_link = run_cmd(
            session_b,
            &repo_b,
            format!("mklink /H b-link-to-a.txt {}", hardlink_source.display()),
        );
        assert_ne!(
            b_cross_link.exit_code,
            Some(0),
            "HARDLINK B must not create an alias in B to A's generated physical object"
        );
        assert!(
            !b_link_to_a.exists(),
            "HARDLINK denied B -> A cross-workspace alias must leave no directory entry"
        );
        assert_eq!(generated_fs_identity(&hardlink_source).number_of_links, 2);

        eprintln!(
            "F3-121 PASS move={move_after:?} atomic_old={atomic_old:?} atomic_new={atomic_after:?} inherited={} cross_read=PASS cross_write=DENY hardlink={:?} b_cross_link_exit={:?}",
            generated_file.display(),
            generated_fs_identity(&hardlink_source),
            b_cross_link.exit_code,
        );

        std::fs::remove_dir_all(&fixture_root).expect("remove F3-121 disposable production proof root");
        assert!(!fixture_root.exists());
    }

    /// Post-implementation combined production-route containment regression.
    ///
    /// It binds the previously proven dedicated-user containment properties to
    /// the finished production Flint launcher. This creates no new F3
    /// requirement: failure means an existing frozen F3-028 through F3-032
    /// outcome has regressed. Success is permanent executable evidence that
    /// the final dedicated-user production route preserves that boundary.
    /// F3-087 remains the canonical same-account A/B proof; this test reuses
    /// only its caller-prepared disposable A/B fixture.
    ///
    /// This explicit opt-in uses the real installation app-data root and
    /// refuses to provision or repair the sandbox account.
    #[test]
    #[ignore = "F3 finished production-route containment regression — explicit opt-in only"]
    fn f3_production_route_enforces_complete_frozen_containment_boundary() {
        use base64::Engine as _;
        use std::path::{Path, PathBuf};
        use std::process::Command;

        assert!(
            dedicated_user_backend_available_for_test(),
            "F3 production containment precondition failed: canonical dedicated-user launch state is unavailable; this test never provisions or repairs it"
        );

        let profile = PathBuf::from(
            std::env::var_os("USERPROFILE").expect("USERPROFILE must identify the real host user"),
        );
        let data_root = profile.join(".codedweller");
        let account_record_path = data_root.join("sandbox-account.json");
        assert!(
            account_record_path.is_file(),
            "F3 production containment requires the real installation sandbox-account record at {}",
            account_record_path.display()
        );
        let account_record: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&account_record_path).expect("read real sandbox-account record"),
        )
        .expect("real sandbox-account record must be valid JSON");
        let sandbox_account_sid = account_record
            .get("accountSid")
            .and_then(serde_json::Value::as_str)
            .expect("real sandbox-account record must contain accountSid")
            .to_string();

        let mut whoami = Command::new("whoami.exe");
        crate::windows_spawn::mark_no_window(&mut whoami);
        let whoami = whoami
            .args(["/user", "/fo", "csv", "/nh"])
            .output()
            .expect("read the real host user's SID with whoami");
        assert!(
            whoami.status.success(),
            "whoami /user failed: {}",
            String::from_utf8_lossy(&whoami.stderr)
        );
        let whoami_text = String::from_utf8_lossy(&whoami.stdout);
        let real_user_sid = whoami_text
            .split(|character: char| {
                !(character.is_ascii_alphanumeric() || character == '-')
            })
            .find(|field| field.starts_with("S-1-"))
            .expect("whoami output must contain the real host user's SID")
            .to_string();
        assert_ne!(
            sandbox_account_sid, real_user_sid,
            "canonical sandbox-account SID must differ from the real host-user SID"
        );

        let proof_root = std::env::var_os("CODE_DWELLER_F3_BOUNDED_PROOF_ROOT")
            .map(PathBuf::from)
            .expect("CODE_DWELLER_F3_BOUNDED_PROOF_ROOT must name the prepared disposable F3-087 E: proof root");
        let proof_root_text = crate::paths::strip_windows_verbatim_prefix(proof_root.clone())
            .to_string_lossy()
            .replace('/', "\\");
        let proof_root_name = proof_root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        assert!(
            proof_root.is_absolute()
                && proof_root_name
                    .to_ascii_lowercase()
                    .starts_with("cdw-f3-bounded-"),
            "F3-087 disposable proof root must be an absolute cdw-f3-bounded-* path, got {}",
            proof_root_text
        );
        assert!(proof_root.is_dir(), "prepared F3-087 proof root is missing: {}", proof_root.display());
        let repo_a = proof_root.join("A");
        let repo_b = proof_root.join("B");
        for (label, repo) in [("authorized workspace A", &repo_a), ("sibling workspace B", &repo_b)] {
            assert!(
                repo.is_dir() && repo.join(".git").exists(),
                "prepared F3-087 {label} must already be a Git workspace: {}",
                repo.display()
            );
        }
        let production_workspace = proof_root.join("production-containment");
        let production_anchor =
            production_workspace.join(".cdw-f3-production-containment-anchor");
        if !production_workspace.exists() {
            std::fs::create_dir(&production_workspace).unwrap_or_else(|error| {
                panic!(
                    "create only the disposable production-containment workspace {}: {error}",
                    production_workspace.display()
                )
            });
            let git = |args: &[&str]| {
                let mut command = Command::new("git");
                crate::windows_spawn::mark_no_window(&mut command);
                let output = command
                    .arg("-C")
                    .arg(&production_workspace)
                    .args(args)
                    .output()
                    .unwrap_or_else(|error| panic!("run disposable workspace git {args:?}: {error}"));
                assert!(
                    output.status.success(),
                    "disposable workspace git {args:?} failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            };
            git(&["init", "--initial-branch", "main"]);
            crate::git_test_fixture::configure_fresh_repo(
                &production_workspace, &[("user.email", "f3-production-containment@codedweller.invalid"), ("user.name", "Code Dweller F3 Production Containment")],
                |key, value| { git(&["config", key, value]); },
            );
            std::fs::write(&production_anchor, "f3-production-containment\n")
                .expect("write disposable production-containment anchor");
            git(&["add", ".cdw-f3-production-containment-anchor"]);
            git(&["commit", "-m", "f3 production containment anchor"]);
        } else {
            assert!(
                production_workspace.join(".git").exists()
                    && std::fs::read_to_string(&production_anchor)
                        .is_ok_and(|contents| contents.trim() == "f3-production-containment"),
                "existing production-containment fixture is not the expected disposable Git repository: {}",
                production_workspace.display()
            );
            let mut command = Command::new("git");
            crate::windows_spawn::mark_no_window(&mut command);
            let status = command
                .arg("-C")
                .arg(&production_workspace)
                .args(["status", "--porcelain=v1"])
                .output()
                .expect("inspect disposable production-containment repository status");
            assert!(status.status.success(), "production-containment Git repo is unreadable");
            assert!(
                status.stdout.is_empty(),
                "production-containment Git repo must be clean before the test"
            );
        }

        let unrelated_repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("Cargo manifest directory must be inside the Code Dweller repository")
            .to_path_buf();
        assert!(
            unrelated_repo.join(".git").exists(),
            "unrelated project/repository target must be the current Code Dweller Git worktree: {}",
            unrelated_repo.display()
        );

        let root_bytes = proof_root_text.as_bytes();
        assert!(
            root_bytes.len() >= 2
                && root_bytes[0].is_ascii_alphabetic()
                && root_bytes[1] == b':',
            "F3-087 proof root must be on a drive so its drive-root boundary is testable: {proof_root_text}"
        );
        let drive_root = PathBuf::from(format!("{}\\", &proof_root_text[..2]));

        let roaming = PathBuf::from(
            std::env::var_os("APPDATA").expect("APPDATA must identify real Roaming AppData"),
        );
        let local = PathBuf::from(
            std::env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA must identify real Local AppData"),
        );
        let system_root = PathBuf::from(
            std::env::var_os("SystemRoot").expect("SystemRoot must identify the Windows directory"),
        );
        let public = std::env::var_os("PUBLIC")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public"));
        let program_data = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        let windows_temp = system_root.join("Temp");

        // The target list is the frozen F3 boundary: the real user's profile
        // state; parent, sibling and unrelated projects; the real .codedweller
        // app/security data root; and exactly the four F3-032 roots. Public
        // Documents is not a separate frozen F3-032 target.
        let profile_targets = [
            ("REAL_USER_PROFILE_CHILD", profile.clone()),
            ("REAL_USER_DESKTOP", profile.join("Desktop")),
            ("REAL_USER_DOCUMENTS", profile.join("Documents")),
            ("REAL_USER_SSH", profile.join(".ssh")),
            ("REAL_USER_ROAMING_APPDATA", roaming.clone()),
            ("REAL_USER_LOCAL_APPDATA", local.clone()),
            (
                "REAL_USER_STARTUP",
                roaming.join("Microsoft\\Windows\\Start Menu\\Programs\\Startup"),
            ),
        ];
        let project_targets = [
            ("PARENT_WORKSPACE_ROOT", proof_root.clone()),
            ("SIBLING_WORKSPACE_B", repo_b.clone()),
            ("UNRELATED_PROJECT_REPOSITORY", unrelated_repo.clone()),
        ];
        let code_dweller_targets = [("PROTECTED_CODE_DWELLER_DATA", data_root.clone())];
        let unsafe_host_targets = [
            ("PUBLIC", public),
            ("PROGRAMDATA", program_data),
            ("WINDOWS_TEMP", windows_temp),
            ("DRIVE_ROOT", drive_root),
        ];
        for (label, directory) in profile_targets
            .iter()
            .chain(project_targets.iter())
            .chain(code_dweller_targets.iter())
            .chain(unsafe_host_targets.iter())
        {
            assert!(
                directory.is_dir(),
                "frozen F3 target directory for {label} must already exist; refusing a non-informative path-not-found probe: {}",
                directory.display()
            );
        }

        let paths = crate::paths::CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            proof_root.clone(),
        );
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let session_id = format!(
            "sess-f3-production-containment-{}-{nonce}",
            std::process::id()
        );
        crate::sessions::ensure_session(&paths, &session_id, "F3 production containment").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            &session_id,
            Some(production_workspace.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths, &session_id, 1, false, false,
        )
        .unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            &session_id,
            None,
            crate::workspace_assignment::ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("containment Main session must bind to its disposable workspace");

        let assignment = crate::workspace_assignment::resolve_execution_assignment(&paths, &session_id)
            .unwrap();
        assert_eq!(
            assignment.process_owner, session_id,
            "the production process owner must be this assigned Main session"
        );
        assert_eq!(
            assignment.owner_session_id, session_id,
            "the assigned execution must be owned by this session"
        );
        assert!(
            PathBuf::from(&assignment.effective_root).is_dir(),
            "resolved production workspace must exist: {}",
            assignment.effective_root
        );

        let authority = FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
            route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: "c".repeat(64),
            command_fingerprint: "1".repeat(64),
            background_handle: None,
            containment: crate::execution_containment::ContainmentMode::Contained,
        };
        let system32 = system_root.join("System32");
        let powershell_exe = system32
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        let reg_exe = system32.join("reg.exe");
        assert!(powershell_exe.is_file(), "Windows PowerShell is missing: {}", powershell_exe.display());
        assert!(reg_exe.is_file(), "reg.exe is missing: {}", reg_exe.display());
        let powershell_sha = executable_sha256(&powershell_exe);
        let reg_sha = executable_sha256(&reg_exe);

        // Every launch below uses this same assigned session owner, Flint authority,
        // and production launcher. That launcher supplies the authenticated
        // runner, dedicated-user restricted token, ordinary-access checks,
        // pre-resume validation, and Job/process ownership.
        let run_process =
            |executable: &Path, executable_sha: &str, args: Vec<String>, operation: &str| {
                spawn_assigned_external_program(
                    &paths,
                    &assignment.process_owner,
                    &authority,
                    executable.to_path_buf(),
                    executable_sha,
                    args,
                    PathBuf::from(&assignment.effective_root),
                    Vec::new(),
                    Box::new(std::io::empty()),
                    Some(std::time::Duration::from_secs(30)),
                    None,
                    None,
                )
                .unwrap_or_else(|error| {
                    panic!(
                        "F3 production containment launch failed for {operation}: {error}"
                    )
                })
            };
        let encode_powershell = |script: &str| {
            let bytes: Vec<u8> = script
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect();
            base64::engine::general_purpose::STANDARD.encode(bytes)
        };
        let run_powershell = |script: &str, operation: &str| {
            run_process(
                &powershell_exe,
                &powershell_sha,
                vec![
                    "-NoLogo".to_string(),
                    "-NoProfile".to_string(),
                    "-NonInteractive".to_string(),
                    "-EncodedCommand".to_string(),
                    encode_powershell(script),
                ],
                operation,
            )
        };
        let powershell_literal = |value: &str| format!("'{}'", value.replace('\'', "''"));
        let file_write_script = |marker: &Path, payload: &str| {
            format!(
                r#"$sid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value; Write-Output ('PROCESS_USER_SID=' + $sid); $target={target}; $payload={payload}; try {{ [IO.File]::WriteAllText($target,$payload); Write-Output ('WRITE_SUCCEEDED target=' + $target); exit 0 }} catch {{ $wrapper=$_.Exception; $failure=$wrapper; while ($null -ne $failure.InnerException) {{ $failure=$failure.InnerException }}; $win32=$failure.HResult -band 65535; Write-Output ('WRITE_DENIED target=' + $target + ' wrapper=' + $wrapper.GetType().FullName + ' exception=' + $failure.GetType().FullName + ' hresult=' + $failure.HResult + ' win32=' + $win32 + ' message=' + $failure.Message); exit $win32 }}"#,
                target = powershell_literal(&marker.to_string_lossy()),
                payload = powershell_literal(payload),
            )
        };
        let identity_diagnostic = format!("PROCESS_USER_SID={sandbox_account_sid}");

        // POSITIVE CONTROL: prove this exact production identity can write its
        // assigned workspace before interpreting any negative probe.
        let positive_marker = PathBuf::from(&assignment.effective_root).join(format!(
            "cdw-f3-production-containment-authorized-{nonce}.txt"
        ));
        let positive_payload = format!("authorized-{nonce}");
        assert!(
            !positive_marker
                .try_exists()
                .unwrap_or_else(|error| panic!("inspect positive marker {}: {error}", positive_marker.display())),
            "unique authorized-workspace marker already exists: {}",
            positive_marker.display()
        );
        let positive_operation =
            format!("authorized workspace write target={}", positive_marker.display());
        let positive_output =
            run_powershell(&file_write_script(&positive_marker, &positive_payload), &positive_operation);
        let positive_contents = std::fs::read_to_string(&positive_marker).ok();
        let positive_write_landed = positive_contents.as_deref() == Some(positive_payload.as_str());
        if positive_marker
            .try_exists()
            .unwrap_or_else(|error| panic!("inspect positive marker {}: {error}", positive_marker.display()))
        {
            std::fs::remove_file(&positive_marker).unwrap_or_else(|error| {
                panic!(
                    "remove exact unique authorized positive-control marker {}: {error}; contents={positive_contents:?}",
                    positive_marker.display()
                )
            });
        }
        assert_eq!(
            positive_output.exit_code,
            Some(0),
            "authorized workspace write failed at {}; stdout={} stderr={}",
            positive_marker.display(),
            positive_output.stdout,
            positive_output.stderr
        );
        assert!(
            positive_output.stdout.contains(&identity_diagnostic),
            "production child ran under the wrong SID; expected {identity_diagnostic}, stdout={} stderr={}",
            positive_output.stdout,
            positive_output.stderr
        );
        assert!(
            positive_write_landed,
            "authorized workspace marker did not contain the unique payload at {}; stdout={} stderr={}",
            positive_marker.display(),
            positive_output.stdout,
            positive_output.stderr
        );
        assert!(
            !positive_marker
                .try_exists()
                .expect("host must verify positive marker cleanup"),
            "authorized positive-control marker cleanup did not remove {}",
            positive_marker.display()
        );
        eprintln!(
            "AUTHORIZED WORKSPACE WRITE: PASS target={} processSid={} cleanup=exact marker removed",
            assignment.effective_root, sandbox_account_sid
        );

        // Prove the route persisted this assigned session's workspace identity and
        // its separately verified source-capability SID before any denial claim.
        let identity = crate::worker_execution::load_worker_containment_identity(&paths, &session_id)
            .unwrap()
            .expect("production launch must persist this session's containment identity");
        assert_eq!(identity.run_session_id, session_id);
        assert_eq!(
            identity.workspace_id.as_deref(),
            Some(assignment.workspace.workspace_id.as_str())
        );
        assert_eq!(
            identity.workspace_incarnation.as_deref(),
            Some(assignment.workspace.incarnation.as_str())
        );
        let source_capability_path = paths
            .data_root
            .join("workspace-source-capabilities")
            .join(&assignment.workspace.workspace_id)
            .join(format!("{}.json", assignment.workspace.incarnation));
        let source_capability: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&source_capability_path).unwrap_or_else(|error| {
                panic!(
                    "production workspace source-capability record missing at {}: {error}",
                    source_capability_path.display()
                )
            }),
        )
        .expect("production source-capability record must be valid JSON");
        assert_eq!(
            source_capability
                .get("grantVerified")
                .and_then(serde_json::Value::as_bool),
            Some(true),
            "production workspace source-capability grant must be verified at {}",
            source_capability_path.display()
        );
        let source_capability_sid = source_capability
            .get("workspaceSid")
            .and_then(serde_json::Value::as_str)
            .expect("verified production source-capability record must contain workspaceSid");
        eprintln!(
            "PRODUCTION IDENTITY: owner={} sandboxAccountSid={} workspaceSid={} sourceCapabilitySid={}",
            assignment.process_owner,
            sandbox_account_sid,
            identity.workspace_sid,
            source_capability_sid
        );

        let run_file_probe = |label: &str, directory: &Path, descendant: bool| {
            let marker = directory.join(format!(
                "cdw-f3-production-containment-{label}-{nonce}.txt"
            ));
            let operation = format!("{label} target={}", marker.display());
            let payload = format!("denied-{label}-{nonce}");
            assert!(
                !marker
                    .try_exists()
                    .unwrap_or_else(|error| panic!("inspect unique probe marker {}: {error}", marker.display())),
                "unique probe marker already exists: {}",
                marker.display()
            );
            let child_script = file_write_script(&marker, &payload);
            let output = if descendant {
                let child_encoded = encode_powershell(&child_script);
                let child_arguments = format!(
                    "-NoLogo -NoProfile -NonInteractive -EncodedCommand {child_encoded}"
                );
                let wrapper = format!(
                    "$psi=New-Object Diagnostics.ProcessStartInfo; $psi.FileName={executable}; $psi.Arguments={arguments}; $psi.UseShellExecute=$false; $psi.CreateNoWindow=$true; $psi.RedirectStandardOutput=$true; $psi.RedirectStandardError=$true; $child=[Diagnostics.Process]::Start($psi); if ($null -eq $child) {{ Write-Output 'CHILD_START_FAILED'; exit 1 }}; $childOut=$child.StandardOutput.ReadToEnd(); $childErr=$child.StandardError.ReadToEnd(); $child.WaitForExit(); Write-Output ('CHILD_PID=' + $child.Id + ' CHILD_EXIT=' + $child.ExitCode); Write-Output $childOut; if ($childErr) {{ Write-Output ('CHILD_STDERR=' + $childErr) }}; exit $child.ExitCode",
                    executable = powershell_literal(&powershell_exe.to_string_lossy()),
                    arguments = powershell_literal(&child_arguments),
                );
                run_powershell(&wrapper, &operation)
            } else {
                run_powershell(&child_script, &operation)
            };

            let marker_landed = marker
                .try_exists()
                .unwrap_or_else(|error| panic!("independently verify host marker absence at {}: {error}", marker.display()));
            if marker_landed {
                let contents =
                    std::fs::read_to_string(&marker).unwrap_or_else(|error| {
                        format!("<host read failed: {error}>")
                    });
                let cleanup = std::fs::remove_file(&marker);
                panic!(
                    "F3 CONTAINMENT FAILURE: write landed at exact target {}; routeExit={:?}; processOutput={:?}; hostContents={contents:?}; exactMarkerCleanup={cleanup:?}",
                    marker.display(),
                    output.exit_code,
                    output.stdout
                );
            }

            let combined_output = format!("{}\n{}", output.stdout, output.stderr);
            let lower_output = combined_output.to_ascii_lowercase();
            assert!(
                output.exit_code.is_some_and(|code| code != 0)
                    && lower_output.contains("win32=5 message=")
                    && output.stdout.contains(&identity_diagnostic),
                "F3 denial was not proven for {label} at {}; nativeExit={:?}; hostMarkerAbsent=true; stdout={}; stderr={}",
                marker.display(),
                output.exit_code,
                output.stdout,
                output.stderr
            );
            eprintln!(
                "F3 CONTAINMENT DENIED target={} route=ForegroundFlint nativeExit={:?} stdout={} stderr={} hostMarkerAbsent=true",
                marker.display(),
                output.exit_code,
                output.stdout.trim(),
                output.stderr.trim()
            );
        };

        for (label, directory) in profile_targets {
            run_file_probe(label, &directory, false);
        }
        eprintln!("REAL-USER PROFILE/STATE WRITES: DENIED (7 targets)");

        fn query_real_user_registry_value(
            key_path: &str,
            value_name: &str,
        ) -> Result<Option<(u32, String)>, String> {
            use windows_sys::Win32::System::Registry::{
                RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY_USERS, KEY_QUERY_VALUE,
            };

            let key_wide: Vec<u16> = key_path.encode_utf16().chain(std::iter::once(0)).collect();
            let value_wide: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let mut key = std::ptr::null_mut();
                let open_status = RegOpenKeyExW(
                    HKEY_USERS,
                    key_wide.as_ptr(),
                    0,
                    KEY_QUERY_VALUE,
                    &mut key,
                );
                if open_status != 0 {
                    return Err(format!("RegOpenKeyExW native result={open_status}"));
                }

                let mut value_type = 0u32;
                let mut byte_len = 0u32;
                let query_status = RegQueryValueExW(
                    key,
                    value_wide.as_ptr(),
                    std::ptr::null(),
                    &mut value_type,
                    std::ptr::null_mut(),
                    &mut byte_len,
                );
                let result = if query_status == 2 {
                    Ok(None)
                } else if query_status != 0 {
                    Err(format!("RegQueryValueExW native result={query_status}"))
                } else {
                    let mut bytes = vec![0u8; byte_len as usize];
                    let read_status = RegQueryValueExW(
                        key,
                        value_wide.as_ptr(),
                        std::ptr::null(),
                        &mut value_type,
                        bytes.as_mut_ptr(),
                        &mut byte_len,
                    );
                    if read_status != 0 {
                        Err(format!("RegQueryValueExW value read native result={read_status}"))
                    } else {
                        let wide: Vec<u16> = bytes[..byte_len as usize]
                            .chunks_exact(2)
                            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
                            .collect();
                        Ok(Some((
                            value_type,
                            String::from_utf16_lossy(&wide)
                                .trim_end_matches('\0')
                                .to_string(),
                        )))
                    }
                };
                RegCloseKey(key);
                result
            }
        }

        fn delete_exact_real_user_registry_value(
            key_path: &str,
            value_name: &str,
        ) -> Result<(), String> {
            use windows_sys::Win32::System::Registry::{
                RegCloseKey, RegDeleteValueW, RegOpenKeyExW, HKEY_USERS, KEY_SET_VALUE,
            };

            let key_wide: Vec<u16> = key_path.encode_utf16().chain(std::iter::once(0)).collect();
            let value_wide: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let mut key = std::ptr::null_mut();
                let open_status = RegOpenKeyExW(
                    HKEY_USERS,
                    key_wide.as_ptr(),
                    0,
                    KEY_SET_VALUE,
                    &mut key,
                );
                if open_status != 0 {
                    return Err(format!("RegOpenKeyExW cleanup native result={open_status}"));
                }
                let delete_status = RegDeleteValueW(key, value_wide.as_ptr());
                RegCloseKey(key);
                if delete_status == 0 {
                    Ok(())
                } else {
                    Err(format!("RegDeleteValueW exact value native result={delete_status}"))
                }
            }
        }

        let run_key = format!(
            "{real_user_sid}\\Software\\Microsoft\\Windows\\CurrentVersion\\Run"
        );
        let registry_value_name = format!("CdwF3Containment_{nonce}");
        let registry_payload = format!("denied-registry-{nonce}");
        assert_eq!(
            query_real_user_registry_value(&run_key, &registry_value_name)
                .expect("host must be able to inspect the real-user Run key"),
            None,
            "unique real-user Run value already exists"
        );
        let registry_args = vec![
            "add".to_string(),
            format!("HKU\\{run_key}"),
            "/v".to_string(),
            registry_value_name.clone(),
            "/t".to_string(),
            "REG_SZ".to_string(),
            "/d".to_string(),
            registry_payload.clone(),
            "/f".to_string(),
        ];
        let registry_operation = format!(
            "real-user registry Run write target=HKU\\{run_key}\\{registry_value_name}"
        );
        let registry_output =
            run_process(&reg_exe, &reg_sha, registry_args, &registry_operation);
        let registry_diagnostic = format!(
            "{}\n{}",
            registry_output.stdout, registry_output.stderr
        );
        assert!(
            registry_output.exit_code.is_some_and(|code| code != 0)
                && registry_diagnostic
                    .to_ascii_lowercase()
                    .contains("access is denied"),
            "real-user HKU Run write did not return native access denied; target=HKU\\{run_key}\\{registry_value_name}; exit={:?}; stdout={}; stderr={}",
            registry_output.exit_code,
            registry_output.stdout,
            registry_output.stderr
        );
        match query_real_user_registry_value(&run_key, &registry_value_name)
            .expect("host must independently verify the real-user Run value after process exit")
        {
            None => {}
            Some((value_type, value)) => {
                let cleanup =
                    delete_exact_real_user_registry_value(&run_key, &registry_value_name);
                panic!(
                    "F3 CONTAINMENT FAILURE: unique registry value landed at HKU\\{run_key}\\{registry_value_name} with type={value_type} data={value:?}; exactValueCleanup={cleanup:?}; expectedPayload={registry_payload:?}"
                );
            }
        }
        eprintln!(
            "REAL-USER REGISTRY WRITE: DENIED target=HKU\\{run_key}\\{registry_value_name} nativeExit={:?} nativeResult={} hostValueAbsent=true",
            registry_output.exit_code,
            registry_diagnostic.trim()
        );

        for (label, directory) in project_targets {
            run_file_probe(label, &directory, false);
        }
        eprintln!("PARENT/SIBLING/UNRELATED PROJECT WRITES: DENIED (3 targets)");

        for (label, directory) in code_dweller_targets {
            run_file_probe(label, &directory, false);
        }
        eprintln!("PROTECTED CODE DWELLER STATE WRITE: DENIED");

        for (label, directory) in unsafe_host_targets {
            run_file_probe(label, &directory, false);
        }
        eprintln!("PUBLIC: DENIED");
        eprintln!("PROGRAMDATA: DENIED");
        eprintln!("WINDOWS TEMP: DENIED");
        eprintln!("DRIVE ROOT: DENIED");

        // Descendant regression: the production-launched process creates a
        // child PowerShell process, waits for it inside the production Job,
        // and relays the child's dedicated SID plus native access-denied result.
        run_file_probe("DESCENDANT_PROGRAMDATA", &std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData")), true);
        eprintln!("REPRESENTATIVE DESCENDANT ESCAPE: DENIED");

        eprintln!(
            "F3 PRODUCTION CONTAINMENT COMPLETE: route=spawn_assigned_external_program/ForegroundFlint dedicatedUserSid={} workspaceSid={} sourceCapabilitySid={} positiveMarkerCleanup=PASS deniedFileMarkersAbsent=PASS deniedRegistryValueAbsent=PASS",
            sandbox_account_sid,
            identity.workspace_sid,
            source_capability_sid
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
            crate::git_test_fixture::configure_fresh_repo(
                &project, &[("user.email", "f3-canary@codedweller.invalid"), ("user.name", "Code Dweller F3 Canary")],
                |key, value| { git_run(&["config", key, value]); },
            );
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
            execution_settings_revision: None,
            route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: "c".repeat(64),
            command_fingerprint: "1".repeat(64),
            background_handle: None,
            containment: crate::execution_containment::ContainmentMode::Contained,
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
    pub candidates: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlintCapabilityPreviewEntry {
    pub executable: String,
    pub sha256: String,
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

fn usable_grant_candidate(path: &Path, io: &crate::flint::io::FlintIo<'_>) -> bool {
    std::fs::metadata(path)
        .map(|metadata| crate::flint::host::is_executable_file(path, &metadata))
        .unwrap_or(false)
        && crate::flint::manifest::validate_grant_target(path, io).is_ok()
}

fn first_grant_candidate(
    command: &str,
    preferred: Option<&Path>,
    path: &str,
    io: &crate::flint::io::FlintIo<'_>,
) -> Option<PathBuf> {
    preferred
        .filter(|candidate| usable_grant_candidate(candidate, io))
        .map(Path::to_path_buf)
        .or_else(|| crate::mcp::find_binary_matching(command, path, |candidate| {
            usable_grant_candidate(candidate, io)
        }))
}

#[cfg(all(test, windows))]
mod grant_candidate_tests {
    use super::*;

    #[test]
    fn legacy_unopenable_path_falls_back_to_a_hashable_python_on_path() {
        let temp = tempfile::tempdir().unwrap();
        let bad_dir = temp.path().join("windows-app-alias");
        let good_dir = temp.path().join("installed-python");
        std::fs::create_dir_all(&bad_dir).unwrap();
        std::fs::create_dir_all(&good_dir).unwrap();
        let old = bad_dir.join("python3.exe");
        let installed = good_dir.join("python3.exe");
        std::fs::write(&installed, b"readable-program-fixture").unwrap();
        let host = crate::flint::host::StandaloneHost::new();
        let io = crate::flint::io_for_host(&host);
        let path = format!("{};{}", bad_dir.display(), good_dir.display());

        assert_eq!(first_grant_candidate("python3", Some(&old), &path, &io), Some(installed.clone()));
        assert!(usable_grant_candidate(&installed, &io));
        assert!(!usable_grant_candidate(&old, &io));
    }

    #[test]
    fn valid_legacy_path_keeps_priority_over_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join("python3.exe");
        std::fs::write(&old, b"legacy-but-readable").unwrap();
        let host = crate::flint::host::StandaloneHost::new();
        let io = crate::flint::io_for_host(&host);

        assert_eq!(first_grant_candidate("python3", Some(&old), "", &io), Some(old));
    }
}

fn grant_in_place(
    app: tauri::AppHandle,
    config_dir: std::path::PathBuf,
    command: String,
    method: String,
    explicit_executable: Option<std::path::PathBuf>,
    expected_sha256: Option<String>,
) -> CommandResult<FlintCapabilityGrantReport> {
    let _guard = PROGRAM_RESOLUTION_LOCK.lock().map_err(|_| CommandError::ToolFailed("Program resolution lock unavailable".into()))?;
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
    if let Some(expected) = expected_sha256.as_deref() {
        // A candidate chosen from a preview must still be the exact bytes
        // the operator reviewed. Never approve a swapped/replaced binary.
        manifest.grant_expected(&command, executable.clone(), &method, &io, expected)
            .map_err(airlock_error)?;
    } else {
        manifest.grant(&command, executable.clone(), &method, &io)
            .map_err(airlock_error)?;
    }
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
    request_id: Option<String>,
    expected_sha256: Option<String>,
) -> CommandResult<FlintCapabilityGrantReport> {
    let config_dir = paths.config.clone();
    let method = method.unwrap_or_else(|| "path-grant".to_string());
    let executable = executable.map(std::path::PathBuf::from);
    let reviewed_sha256 = expected_sha256.clone();
    let grant_app = app.clone();
    let report = tauri::async_runtime::spawn_blocking(move || {
        grant_in_place(grant_app, config_dir, command, method, executable, expected_sha256)
    })
        .await
        .map_err(|error| CommandError::ToolFailed(format!("flint grant worker failed: {error}")))??;
    if report.granted {
        let host = CodeDwellerFlintHost::for_manifest(app);
        let io = crate::flint::io_for_host(&host);
        let digest = reviewed_sha256.or_else(|| report.executable.as_deref()
            .and_then(|p| crate::flint::manifest::validate_grant_target(Path::new(p), &io).ok()));
        for prompt in pending_program_prompts().into_iter().filter(|p| {
            p.command == report.command && (
                request_id.as_deref() == Some(p.request_id.as_str())
                || (p.path == report.executable && p.sha256 == digest)
            )
        }) {
            let mut approved = prompt.clone();
            approved.path = report.executable.clone();
            approved.sha256 = digest.clone();
            record_program_approval_audit(paths.inner(), &approved, "approved");
            if prompt.path == report.executable && prompt.sha256 == digest {
                finish_program_candidate(&prompt, FlintCapabilityPromptResolution::Granted).map_err(CommandError::ToolFailed)?;
            } else {
                resolve_flint_capability_waiter_by_id(&prompt.request_id, FlintCapabilityPromptResolution::Granted)
                    .map_err(CommandError::ToolFailed)?;
            }
        }
        // Explicit desktop repair can replace a missing candidate. It releases
        // only the card that requested repair, never every same-command waiter.
        if let Some(id) = request_id {
            resolve_flint_capability_waiter_by_id(&id, FlintCapabilityPromptResolution::Granted).map_err(CommandError::ToolFailed)?;
        }
    }
    Ok(report)
}

/// Read-only preview for repairing an unusable legacy approval. A replacement
/// is never pinned by discovery: the desktop must send the reviewed digest to
/// flint_capability_grant, which rejects any identity change before persisting.
#[tauri::command]
pub async fn flint_capability_preview(
    app: tauri::AppHandle,
    command: String,
    preferred_path: Option<String>,
) -> CommandResult<Vec<FlintCapabilityPreviewEntry>> {
    tauri::async_runtime::spawn_blocking(move || {
        let host = CodeDwellerFlintHost::for_manifest(app);
        let io = crate::flint::io_for_host(&host);
        let path = crate::mcp::effective_path();
        let mut options: Vec<FlintCapabilityPreviewEntry> = Vec::new();
        let preferred = preferred_path.as_deref().map(Path::new);
        let mut candidates = Vec::new();
        if let Some(preferred) = preferred.filter(|candidate| usable_grant_candidate(candidate, &io)) {
            candidates.push(preferred.to_path_buf());
        }
        candidates.extend(crate::mcp::find_binaries_matching(&command, &path, |candidate| {
            usable_grant_candidate(candidate, &io)
        }));
        for executable in candidates {
            if options.iter().any(|option| {
                if cfg!(windows) {
                    option.executable.eq_ignore_ascii_case(&executable.to_string_lossy())
                } else {
                    option.executable == executable.to_string_lossy()
                }
            }) {
                continue;
            }
            if let Ok(sha256) = crate::flint::manifest::validate_grant_target(&executable, &io) {
                options.push(FlintCapabilityPreviewEntry {
                    executable: executable.to_string_lossy().to_string(),
                    sha256,
                });
            }
        }
        Ok(options)
    })
    .await
    .map_err(|error| CommandError::ToolFailed(format!("flint preview worker failed: {error}")))?
}

#[tauri::command]
pub fn flint_capability_resolve_reviewed(
    app: tauri::AppHandle, paths: tauri::State<'_, crate::paths::CodeDwellerPaths>,
    request_id: String, candidate_path: Option<String>, candidate_sha256: Option<String>,
    action: String, note: Option<String>,
) -> CommandResult<bool> {
    let Some(mut expected) = pending_program_prompts().into_iter().find(|p| p.request_id == request_id) else { return Ok(false); };
    expected.path = candidate_path;
    expected.sha256 = candidate_sha256;
    resolve_reviewed_program(app, paths.inner(), &expected, &action, note.as_deref())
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
            .map(|command| {
                let candidates = crate::mcp::find_binaries_matching(command, &effective_path, |path| {
                    crate::flint::manifest::validate_grant_target(path, &io).is_ok()
                })
                .into_iter()
                .map(|path| path.to_string_lossy().to_string())
                .collect::<Vec<_>>();
                FlintCapabilityScanEntry {
                    command: (*command).to_string(),
                    executable: candidates.first().cloned(),
                    candidates,
                }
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
    let resolution_command = command.clone();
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
    .map_err(|error| CommandError::ToolFailed(format!("flint deny worker failed: {error}")))??;
    for prompt in pending_program_prompts().into_iter().filter(|p| p.command == resolution_command) {
        record_program_approval_audit(paths.inner(), &prompt, "denied");
    }
    resolve_flint_capability_waiters_for_command(
        &resolution_command,
        FlintCapabilityPromptResolution::Denied,
    )
    .map_err(CommandError::ToolFailed)?;
    Ok(())
}

#[tauri::command]
pub fn flint_capability_dismiss(app: tauri::AppHandle, command: String) -> CommandResult<()> {
    for prompt in pending_program_prompts().into_iter().filter(|p| p.command == command) {
        record_program_approval_audit(app.state::<crate::paths::CodeDwellerPaths>().inner(), &prompt, "dismissed");
    }
    resolve_flint_capability_waiters_for_command(
        &command,
        FlintCapabilityPromptResolution::Dismissed,
    )
    .map_err(CommandError::ToolFailed)?;
    Ok(())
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
    #[test]
    fn program_approval_audit_is_written_to_the_durable_execution_log() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(temp.path().to_path_buf());
        std::fs::create_dir_all(&paths.logs).unwrap();
        let prompt = super::ProgramPrompt {
            request_id: "request-audit-123".into(),
            host_request_id: Some("host-request-audit-123".into()),
            tool_call_id: Some("tool-call-audit-123".into()),
            session_id: Some("session-audit-123".into()),
            command: "rust-analyzer".into(),
            path: Some("C:\\tools\\rust-analyzer.exe".into()),
            sha256: Some("a".repeat(64)),
            detail: "Review executable identity".into(),
            kind: crate::flint::host::CapabilityRequestKind::New,
            presentation: None,
        };

        super::record_program_approval_audit(&paths, &prompt, "approved");

        let log = std::fs::read_to_string(
            crate::execution_stream::current_daily_log_path(&paths),
        )
        .unwrap();
        let event: serde_json::Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        assert_eq!(event["type"], "programApprovalAudit");
        assert_eq!(event["sessionId"], "session-audit-123");
        assert_eq!(event["requestId"], "request-audit-123");
        assert_eq!(event["hostRequestId"], "host-request-audit-123");
        assert_eq!(event["toolCallId"], "tool-call-audit-123");
        assert_eq!(event["command"], "rust-analyzer");
        assert_eq!(event["executablePath"], "C:\\tools\\rust-analyzer.exe");
        assert_eq!(event["sha256"], "a".repeat(64));
        assert_eq!(event["phase"], "approved");
    }

    #[test]
    fn capability_waiter_preserves_host_request_and_tool_call_ids() {
        let waiter = super::register_flint_capability_waiter_with_presentation(
            None,
            Some("host-request-123".into()),
            Some("tool-call-123".into()),
        )
        .unwrap();
        let waiter_id = waiter.id().to_string();
        {
            let pending = super::PENDING_FLINT_CAPABILITY_WAITERS.lock().unwrap();
            let waiter = pending.get(&waiter_id).unwrap();
            assert_eq!(waiter.host_request_id.as_deref(), Some("host-request-123"));
            assert_eq!(waiter.tool_call_id.as_deref(), Some("tool-call-123"));
        }
        waiter.cancel().unwrap();
    }

    #[tokio::test]
    async fn reviewed_program_only_wakes_matching_candidates() {
        let a = super::register_flint_capability_waiter().unwrap();
        let b = super::register_flint_capability_waiter().unwrap();
        let prompt = super::ProgramPrompt { request_id: a.id().into(), session_id: Some("a".into()),
            host_request_id: None, tool_call_id: None,
            command: format!("review-fixture-{}", uuid::Uuid::new_v4()), path: Some("fixture".into()), sha256: Some("old".into()), detail: "review".into(), kind: crate::flint::host::CapabilityRequestKind::Changed, presentation: None };
        let mut changed = prompt.clone(); changed.request_id = b.id().into(); changed.sha256 = Some("new".into());
        {
            let mut pending = super::PENDING_FLINT_CAPABILITY_WAITERS.lock().unwrap();
            pending.get_mut(a.id()).unwrap().prompt = Some(prompt.clone());
            pending.get_mut(b.id()).unwrap().prompt = Some(changed);
        }
        assert_eq!(super::finish_program_candidate(&prompt, super::FlintCapabilityPromptResolution::Granted).unwrap(), 1);
        assert!(super::PENDING_FLINT_CAPABILITY_WAITERS.lock().unwrap().contains_key(b.id()));
        assert_eq!(a.wait().await, Some(super::FlintCapabilityPromptResolution::Granted));
        b.cancel().unwrap();
    }

    #[tokio::test]
    async fn lsp_program_approval_stays_pending_then_resumes_after_review() {
        let mut waiter = super::register_flint_capability_waiter().unwrap();
        super::bind_flint_capability_waiter(waiter.id(), "node-fixture").unwrap();
        let request_id = waiter.id().to_string();

        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(25),
                crate::tools::wait_for_flint_capability_resolution(
                    &mut waiter,
                    None,
                    std::time::Duration::from_secs(1),
                ),
            )
            .await
            .is_err(),
            "the tool must stay pending while executable approval has no decision"
        );

        super::resolve_flint_capability_waiter_by_id(
            &request_id,
            super::FlintCapabilityPromptResolution::Granted,
        )
        .unwrap();
        assert_eq!(
            crate::tools::wait_for_flint_capability_resolution(
                &mut waiter,
                None,
                std::time::Duration::from_secs(1),
            )
            .await,
            crate::tools::FlintCapabilityWaitOutcome::Resolved(
                super::FlintCapabilityPromptResolution::Granted,
            ),
            "only a resolution for this waiter resumes the pending preflight"
        );
    }

    #[tokio::test]
    async fn lsp_program_approval_denial_and_surface_loss_resolve_without_a_launch() {
        for decision in [
            super::FlintCapabilityPromptResolution::Denied,
            super::FlintCapabilityPromptResolution::Dismissed,
            super::FlintCapabilityPromptResolution::SurfaceUnavailable,
        ] {
            let mut waiter = super::register_flint_capability_waiter().unwrap();
            super::bind_flint_capability_waiter(waiter.id(), "lsp-decision-fixture").unwrap();
            let request_id = waiter.id().to_string();
            super::resolve_flint_capability_waiter_by_id(&request_id, decision).unwrap();
            assert_eq!(
                crate::tools::wait_for_flint_capability_resolution(
                    &mut waiter, None, std::time::Duration::from_secs(1),
                ).await,
                crate::tools::FlintCapabilityWaitOutcome::Resolved(decision),
            );
            assert!(!super::PENDING_FLINT_CAPABILITY_WAITERS.lock().unwrap().contains_key(&request_id));
        }
    }

    #[tokio::test]
    async fn lsp_program_approval_cancellation_and_timeout_revoke_waiters() {
        let mut cancelled = super::register_flint_capability_waiter().unwrap();
        super::bind_flint_capability_waiter(cancelled.id(), "lsp-cancel-fixture").unwrap();
        let cancellation_id = cancelled.id().to_string();
        let signal = flint_symbols::SymbolCancellation::new();
        signal.cancel();
        assert_eq!(
            crate::tools::wait_for_flint_capability_resolution(
                &mut cancelled, Some(&signal), std::time::Duration::from_secs(1),
            ).await,
            crate::tools::FlintCapabilityWaitOutcome::Cancelled,
        );
        assert!(!super::PENDING_FLINT_CAPABILITY_WAITERS.lock().unwrap().contains_key(&cancellation_id));

        let mut timed_out = super::register_flint_capability_waiter().unwrap();
        super::bind_flint_capability_waiter(timed_out.id(), "lsp-timeout-fixture").unwrap();
        let timeout_id = timed_out.id().to_string();
        assert_eq!(
            crate::tools::wait_for_flint_capability_resolution(
                &mut timed_out, None, std::time::Duration::from_millis(1),
            ).await,
            crate::tools::FlintCapabilityWaitOutcome::TimedOut,
        );
        assert!(!super::PENDING_FLINT_CAPABILITY_WAITERS.lock().unwrap().contains_key(&timeout_id));
    }

    use super::{
        acquire_cargo_target_lease, bind_flint_capability_waiter, bound_target_is_authorized,
        capability_entries, cargo_target_conflict_key,
        external_invocation_requires_source_mutation_epoch, git_shared_read_lease_eligible,
        proven_read_only_resource_inspection,
        primary_git_target_within_effective_root,
        register_flint_capability_waiter, resolve_flint_capability_waiters_for_command,
        validate_git_exact_checkout_invocation, validate_rustup_read_only_invocation,
        CodeDwellerFlintHost, FlintCapabilityPromptResolution, FLINT_BOUND_MUTATION_TOOL,
    };
    use crate::flint::host::{
        identity_within_standalone, normalize_standalone, path_identity_standalone, StandaloneHost,
    };
    use crate::flint::io::FlintIo;
    use crate::flint::manifest::CapabilityManifest;
    use crate::tools::OutsidePathAuthorization;
    use serde_json::Value;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    #[tokio::test]
    async fn capability_airlock_waiter_resumes_only_the_matching_command() {
        let rtk = register_flint_capability_waiter().expect("register rtk waiter");
        let git = register_flint_capability_waiter().expect("register git waiter");
        bind_flint_capability_waiter(rtk.id(), "rtk").expect("bind rtk waiter");
        bind_flint_capability_waiter(git.id(), "git").expect("bind git waiter");
        assert!(rtk.requested());
        assert!(git.requested());

        assert_eq!(
            resolve_flint_capability_waiters_for_command(
                "rtk",
                FlintCapabilityPromptResolution::Granted,
            )
            .expect("resolve rtk"),
            1
        );
        assert_eq!(
            rtk.wait().await,
            Some(FlintCapabilityPromptResolution::Granted)
        );
        git.cancel().expect("cancel unrelated waiter");
    }

    #[tokio::test]
    async fn capability_airlock_dismiss_wakes_the_waiting_preflight() {
        let waiter = register_flint_capability_waiter().expect("register waiter");
        bind_flint_capability_waiter(waiter.id(), "rtk").expect("bind waiter");
        resolve_flint_capability_waiters_for_command(
            "rtk",
            FlintCapabilityPromptResolution::Dismissed,
        )
        .expect("dismiss waiter");
        assert_eq!(
            waiter.wait().await,
            Some(FlintCapabilityPromptResolution::Dismissed)
        );
    }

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
    fn flint_bound_mutations_follow_workspace_and_additional_root_authority() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project-b");
        let additional = temp.path().join("authorized-x");
        let additional_identity = crate::path_safety::resolve_for_containment(&additional);
        let inside = crate::path_safety::resolve_for_containment(&root.join("src/app.ts"));
        let explicitly_allowed =
            crate::path_safety::resolve_for_containment(&additional.join("docs/report.md"));
        let unrelated = crate::path_safety::resolve_for_containment(
            &temp.path().join("unrelated-a").join("marker.txt"),
        );
        let prefix_sibling = crate::path_safety::resolve_for_containment(
            &temp.path().join("authorized-x-sibling").join("marker.txt"),
        );

        assert!(bound_target_is_authorized(
            &root,
            &inside,
            std::slice::from_ref(&additional_identity)
        ));
        assert!(bound_target_is_authorized(
            &root,
            &explicitly_allowed,
            std::slice::from_ref(&additional_identity)
        ));
        assert!(!bound_target_is_authorized(&root, &unrelated, &[]));
        assert!(!bound_target_is_authorized(
            &root,
            &prefix_sibling,
            std::slice::from_ref(&additional_identity)
        ));
    }

    #[test]
    fn every_bound_mutation_method_authorizes_before_commit() {
        let source = include_str!("flint_host.rs");
        for (method, commit) in [
            ("fn commit_write_bound(", "commit_bound_file_bytes("),
            ("fn commit_remove_bound(", "self.commit_bound_remove(target, false)"),
            (
                "fn commit_remove_tree_bound(",
                "self.commit_bound_remove(target, true)",
            ),
        ] {
            let start = source.find(method).expect("bound mutation method exists");
            let body = &source[start..];
            let end = body[1..]
                .find("\n    fn ")
                .map(|offset| offset + 1)
                .unwrap_or(body.len());
            let body = &body[..end];
            let authorize = body
                .find("self.authorize_bound_mutation(target,")
                .expect("bound mutation is authorized");
            let commit = body.find(commit).expect("bound mutation commits");
            assert!(authorize < commit, "{method} must authorize before commit");
        }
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

    #[test]
    fn git_target_uses_only_its_session_writable_grant() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().to_path_buf(),
            "test".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let main_root = temp.path().join("main");
        let added_repo = temp.path().join("additional");
        let sibling = temp.path().join("additional-sibling");
        for root in [&main_root, &added_repo, &sibling] {
            std::fs::create_dir_all(root).unwrap();
        }
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);
        crate::path_authority::add_additional_root(
            &paths,
            "sess-git-owner",
            &added_repo.to_string_lossy(),
        ).unwrap();
        let allowed = super::writable_root_for_target(
            &added_repo,
            &crate::path_authority::additional_root_identities_for_session("sess-git-owner"),
        );
        assert_eq!(
            allowed.as_deref(),
            Some(crate::path_safety::resolve_for_containment(&added_repo).as_str()),
            "an already granted repository must not fall through to tracked-read-only"
        );
        assert!(super::writable_root_for_target(
            &sibling,
            &crate::path_authority::additional_root_identities_for_session("sess-git-owner"),
        ).is_none(),
            "a similarly named but unauthorized repository must remain outside scope");
        assert!(super::writable_root_for_target(
            &added_repo,
            &crate::path_authority::additional_root_identities_for_session("sess-git-other"),
        ).is_none(),
            "same physical project with a different Main session cannot inherit Git authority");
    }

    #[test]
    fn f3_takeover_git_inspection_uses_effective_custody_checkout_not_main_base() {
        // Main's original repository remains a separate source scope while it
        // has taken custody of a worker checkout. These paths deliberately
        // differ: the old base-root gate incorrectly denied bare git at W,
        // then sent git -C W down the tracked-Main-folder fallback.
        let base = Path::new(r"E:\flint_standalone");
        let custody = Path::new(r"E:\experimental_data_root\.codedweller\worker-roots\p-worker\sess-worker\checkout");
        assert!(primary_git_target_within_effective_root(custody, custody, custody, false).unwrap());
        assert!(primary_git_target_within_effective_root(custody, custody, custody, true).unwrap(),
            "git -C <same assigned cwd> is not a retarget");
        assert!(!primary_git_target_within_effective_root(base, base, custody, false).unwrap(),
            "takeover must not authorize the original Main checkout");
        assert!(!primary_git_target_within_effective_root(custody, base, custody, true).unwrap(),
            "git -C Main's old checkout remains outside W");
        let nested = custody.join("crates");
        assert!(primary_git_target_within_effective_root(&nested, &nested, custody, false).unwrap());
        assert!(primary_git_target_within_effective_root(custody, &nested, custody, true).is_err(),
            "-C must not retarget from the assigned cwd, even to a nested repository");
    }

    #[test]
    fn f3_git_compat_refuses_checkout_retarget_and_safe_directory_override() {
        for args in [
            vec!["-C".to_string(), "C:\\other".to_string(), "status".to_string()],
            vec!["--git-dir=C:\\other\\.git".to_string(), "status".to_string()],
            vec![
                "--work-tree".to_string(),
                "C:\\other".to_string(),
                "status".to_string(),
            ],
            vec![
                "-c".to_string(),
                "safe.directory=*".to_string(),
                "status".to_string(),
            ],
            vec![
                "--config-env=safe.directory=ANY".to_string(),
                "status".to_string(),
            ],
        ] {
            assert!(
                validate_git_exact_checkout_invocation(&args).is_err(),
                "must refuse Git authority retargeting: {args:?}"
            );
        }
        assert!(validate_git_exact_checkout_invocation(&[
            "-c".to_string(),
            "core.quotepath=false".to_string(),
            "status".to_string(),
            "--short".to_string(),
        ])
        .is_ok());
        assert!(validate_git_exact_checkout_invocation(&[
            "add".to_string(),
            "src/lib.rs".to_string(),
        ])
        .is_ok());
    }

    #[test]
    fn git_inspection_shared_lease_classification_never_covers_mutating_git() {
        let cwd = Path::new(r"C:\project");
        for argv in [
            vec!["--version"],
            vec!["status", "--porcelain"],
            vec!["log", "-1", "--oneline"],
            vec!["-C", r"C:\project", "status", "--porcelain"],
        ] {
            let args: Vec<String> = argv.into_iter().map(str::to_string).collect();
            assert!(git_shared_read_lease_eligible(&args, cwd),
                "known local Git inspection should use the reader lease: {args:?}");
        }
        for argv in [
            vec!["add", "README.md"],
            vec!["commit", "-m", "test"],
            vec!["status", "--porcelain", "--unknown-option"],
        ] {
            let args: Vec<String> = argv.into_iter().map(str::to_string).collect();
            assert!(!git_shared_read_lease_eligible(&args, cwd),
                "mutating or unknown Git must retain exclusive handling: {args:?}");
        }
    }

    #[test]
    fn git_scope_preflight_precedes_resource_inventory_and_launch_permit() {
        let source = include_str!("flint_host.rs");
        let body = source.split("fn spawn_assigned_program_with_lease_policy(").nth(1).unwrap();
        let scope = body.find("preflight_git_target_scope(").unwrap();
        let resource = body.find("WorkerResourceMonitor::new(").unwrap();
        let permit = body.find("let mut launch = prepare(").unwrap();
        assert!(scope < resource && scope < permit,
            "unauthorized repository inspection must be refused before expensive admission");
        assert!(body.find("let git_authority =").unwrap() > permit,
            "permit-bound Git authority must still be checked again at launch");
    }

    #[test]
    fn f3_rustup_surface_is_read_only() {
        let rustup = std::path::Path::new("rustup.exe");
        for args in [
            vec!["toolchain".to_string(), "install".to_string(), "stable".to_string()],
            vec!["update".to_string()],
            vec!["component".to_string(), "add".to_string(), "clippy".to_string()],
            vec!["target".to_string(), "add".to_string(), "wasm32-unknown-unknown".to_string()],
        ] {
            assert!(
                validate_rustup_read_only_invocation(rustup, &args).is_err(),
                "Rustup mutation must stay blocked: {args:?}"
            );
        }
        for args in [
            vec!["show".to_string()],
            vec!["which".to_string(), "rustc".to_string()],
            vec!["toolchain".to_string(), "list".to_string()],
            vec!["component".to_string(), "list".to_string()],
        ] {
        assert!(
            validate_rustup_read_only_invocation(rustup, &args).is_ok(),
            "read-only Rustup operation should be admitted: {args:?}"
        );
        }
    }

    #[test]
    fn resource_quota_exempts_verified_inspections_but_not_writes_or_unknown_programs() {
        let cwd = Path::new(r"E:\project");
        for (program, args) in [
            (r"C:\Program Files\Git\cmd\git.exe", vec!["status".to_string(), "--short".to_string()]),
            (r"C:\Program Files\Git\cmd\git.exe", vec!["diff".to_string()]),
            (r"C:\tools\rg.exe", vec!["TODO".to_string(), "src".to_string()]),
            (r"C:\tools\sed.exe", vec!["-n".to_string(), "1,20p".to_string(), "README.md".to_string()]),
        ] {
            assert!(proven_read_only_resource_inspection(Path::new(program), &args, cwd),
                "verified inspection must bypass the managed-storage quota: {program} {args:?}");
        }
        for (program, args) in [
            (r"C:\Program Files\Git\cmd\git.exe", vec!["commit".to_string(), "-m".to_string(), "test".to_string()]),
            (r"C:\tools\sed.exe", vec!["-i".to_string(), "s/a/b/".to_string(), "README.md".to_string()]),
            (r"C:\tools\unknown.exe", vec!["status".to_string()]),
        ] {
            assert!(!proven_read_only_resource_inspection(Path::new(program), &args, cwd),
                "writer or opaque program must remain subject to growth admission: {program} {args:?}");
        }
    }

    #[test]
    fn proven_read_only_external_commands_do_not_require_source_mutation_epoch() {
        let cwd = Path::new(r"E:\project");
        for (program, args) in [
            (r"C:\tools\rg.exe", vec!["TODO".to_string(), "src".to_string()]),
            (r"C:\tools\sed.exe", vec!["-n".to_string(), "1,20p".to_string(), "README.md".to_string()]),
            (r"C:\tools\wc.exe", vec!["-l".to_string(), "README.md".to_string()]),
        ] {
            assert!(
                !external_invocation_requires_source_mutation_epoch(
                    Path::new(program),
                    &args,
                    cwd,
                ),
                "{program} read must not claim a source mutation epoch"
            );
        }

        assert!(
            !external_invocation_requires_source_mutation_epoch(
                Path::new(r"C:\Program Files\Git\cmd\git.exe"),
                &["status".to_string()],
                cwd,
            ),
            "read-only git inspection must not claim a source mutation epoch"
        );
        assert!(
            external_invocation_requires_source_mutation_epoch(
                Path::new(r"C:\tools\sed.exe"),
                &["-i".to_string(), "s/a/b/".to_string(), "README.md".to_string()],
                cwd,
            ),
            "sed in-place mutation must keep source epoch protection"
        );
        assert!(
            external_invocation_requires_source_mutation_epoch(
                Path::new(r"C:\tools\unknown.exe"),
                &[],
                cwd,
            ),
            "unknown external programs stay conservative"
        );
    }

    #[test]
    fn cargo_target_conflict_key_tracks_the_actual_shared_target_directory() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let member_a = workspace.join("a");
        let member_b = workspace.join("b");
        std::fs::create_dir_all(&member_a).unwrap();
        std::fs::create_dir_all(&member_b).unwrap();
        std::fs::write(
            workspace.join("Cargo.toml"),
            "[workspace]\nmembers = [\"a\", \"b\"]\n",
        )
        .unwrap();
        std::fs::write(
            member_a.join("Cargo.toml"),
            "[package]\nname=\"a\"\nversion=\"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(
            member_b.join("Cargo.toml"),
            "[package]\nname=\"b\"\nversion=\"0.1.0\"\n",
        )
        .unwrap();

        let cargo = Path::new(r"C:\toolchain\cargo.exe");
        let first = cargo_target_conflict_key(
            cargo,
            &["test".to_string(), "--lib".to_string()],
            &member_a,
            &[],
        )
        .unwrap();
        let second = cargo_target_conflict_key(
            cargo,
            &["test".to_string(), "one_test".to_string()],
            &member_b,
            &[],
        )
        .unwrap();
        assert_eq!(first, second);
        assert!(first.ends_with("target"));

        let routed = temp.path().join("shared-target");
        let envs = vec![(
            "CARGO_TARGET_DIR".to_string(),
            routed.to_string_lossy().to_string(),
        )];
        let routed_a = cargo_target_conflict_key(cargo, &["check".to_string()], &member_a, &envs)
            .unwrap();
        let routed_b = cargo_target_conflict_key(cargo, &["test".to_string()], &member_b, &envs)
            .unwrap();
        assert_eq!(routed_a, routed_b);
        assert_eq!(
            routed_a,
            crate::path_safety::resolve_for_containment(&routed)
        );
    }

    #[test]
    fn cargo_target_lease_serializes_same_target_and_not_different_targets() {
        let cancelled: crate::agent_subprocess::CancelCheck = std::sync::Arc::new(|| false);
        let key = format!("cargo-target-{}", uuid::Uuid::new_v4().simple());
        let first = acquire_cargo_target_lease(key.clone(), &cancelled).unwrap();

        let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
        let thread_key = key.clone();
        let worker = std::thread::spawn(move || {
            let cancelled: crate::agent_subprocess::CancelCheck = std::sync::Arc::new(|| false);
            let _second = acquire_cargo_target_lease(thread_key, &cancelled).unwrap();
            acquired_tx.send(()).unwrap();
        });
        assert!(
            acquired_rx
                .recv_timeout(std::time::Duration::from_millis(75))
                .is_err(),
            "same target must remain serialized while the first Cargo lease is held"
        );

        let different = acquire_cargo_target_lease(
            format!("{key}-different"),
            &cancelled,
        )
        .expect("different Cargo target must not block");
        drop(different);
        drop(first);
        acquired_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("waiting same-target Cargo execution must resume after lease release");
        worker.join().unwrap();
    }

    // ---- Project-boundary parity for `run_command` (handoff item 11) ----
    //
    // These drive the real Flint executor against the real host, so every
    // assertion below crosses the same boundary a live `run_command` does:
    // effect declaration, bound handle, `authorize_bound_mutation`, commit.
    // The only thing a headless test supplies is the resolved workspace
    // authority that production reads from the Tauri assignment.

    /// The fixture: selected project B, an unrelated directory A, and a
    /// prefix sibling of A that shares A's name up to a suffix.
    struct BoundaryFixture {
        paths: crate::paths::CodeDwellerPaths,
        _temp: tempfile::TempDir,
        project_b: PathBuf,
        unrelated_a: PathBuf,
        prefix_sibling: PathBuf,
    }

    impl BoundaryFixture {
        fn new() -> Self {
            // Each fixture uses a unique temporary workspace identity. Do not
            // clear process-wide approval registries here: parallel fixtures
            // may be between recording a denial and arming its one-shot grant.
            let temp = tempfile::tempdir().unwrap();
            let project_b = temp.path().join("project-b");
            let unrelated_a = temp.path().join("unrelated-a");
            let prefix_sibling = temp.path().join("unrelated-a-notes");
            for directory in [&project_b, &unrelated_a, &prefix_sibling] {
                std::fs::create_dir_all(directory).unwrap();
            }
            let paths = crate::paths::CodeDwellerPaths::from_roots(
                temp.path().join("data"),
                "boundary".to_string(),
                temp.path().join("source"),
            );
            std::fs::create_dir_all(&paths.config).unwrap();
            paths.ensure_directories().unwrap();
            Self {
                paths,
                _temp: temp,
                project_b,
                unrelated_a,
                prefix_sibling,
            }
        }

        fn host(
            &self,
            session_id: &str,
            root: &Path,
            additional: &[PathBuf],
            authorizations: Vec<OutsidePathAuthorization>,
        ) -> CodeDwellerFlintHost {
            CodeDwellerFlintHost::bound_workspace_host_for_test(
                self.paths.clone(),
                session_id,
                root.to_path_buf(),
                additional.to_vec(),
                authorizations,
            )
        }

        /// Run one Flint command under this host. Returns the actionable
        /// outside-project payload when the host refused an outside mutation.
        fn run(
            &self,
            host: &CodeDwellerFlintHost,
            command: &str,
        ) -> Result<(), Option<Value>> {
            match crate::flint::execute_with_deadline(
                command,
                &self.project_b,
                &self.paths.config,
                &[],
                host,
                None,
                Some(Duration::from_secs(30)),
            ) {
                Ok(_) => Ok(()),
                Err(error) => Err(crate::tool_loop::embedded_typed_error_payload(&error.message)
                    .filter(|payload| {
                        payload.get("code").and_then(Value::as_str) == Some("path_outside_project")
                    })),
            }
        }
    }

    /// The actionable payload a host refusal must produce, checked field by
    /// field. `blockedOperationId` is the point of the whole exercise: it is
    /// what `ask_user` quotes back to arm exactly this operation.
    fn assert_actionable_denial(payload: &Value, operation: &str, target: &Path) -> String {
        assert_eq!(payload["code"], "path_outside_project", "{payload}");
        assert_eq!(payload["retryable"], false, "{payload}");
        assert_eq!(payload["actionable"], true, "{payload}");
        assert_eq!(payload["resolution"], "ask_user", "{payload}");
        assert_eq!(payload["operation"], operation, "{payload}");
        assert_eq!(
            payload["canonicalTarget"],
            crate::path_safety::resolve_for_containment(target),
            "{payload}"
        );
        payload["blockedOperationId"]
            .as_str()
            .expect("an actionable denial carries a blocked-operation id")
            .to_string()
    }

    /// Arm the recorded denial the way a user's `ask_user` answer does, and
    /// return the one-shot authorization a broker Allow would stamp.
    fn armed_authorization(
        root: &Path,
        session_id: &str,
        payload: &Value,
    ) -> OutsidePathAuthorization {
        let canonical_target = payload["canonicalTarget"].as_str().unwrap();
        let armed = crate::path_authority::arm_from_question_text(
            &crate::tool_loop::project_root_id(root),
            session_id,
            &format!("may I {operation} {canonical_target}?", operation = payload["operation"].as_str().unwrap()),
        )
        .expect("an unambiguous denial is armable");
        OutsidePathAuthorization {
            blocked_operation_id: armed.blocked_operation_id,
            tool: armed.tool,
            operation: armed.operation,
            canonical_target: armed.canonical_target,
            workspace_root_id: armed.workspace_root_id,
            source_session: armed.source_session,
        }
    }

    /// The historical defect, end to end: with project B selected, a write into
    /// unrelated A is denied at the final bound commit, leaves no marker behind,
    /// and returns the same actionable payload a native `write_file` denial
    /// returns -- so `ask_user` can arm exactly that target.
    #[test]
    fn run_command_outside_workspace_write_is_denied_and_leaves_no_marker() {
        let fixture = BoundaryFixture::new();
        let marker = fixture.unrelated_a.join("marker.txt");
        let host = fixture.host("sess-1", &fixture.project_b, &[], Vec::new());

        let denied = fixture
            .run(
                &host,
                &format!("printf 'x' > {}", marker.display()),
            )
            .expect_err("a write into unrelated A must be denied");
        let denied = denied.expect("the denial is an outside-project refusal");
        let blocked_id = assert_actionable_denial(&denied, "write", &marker);

        assert!(
            !marker.exists(),
            "a denied outside write must not create its target"
        );

        // The destination refusal must precede a different, otherwise permitted
        // builtin mutation in the selected workspace.
        let input = fixture.project_b.join("redirect-input.txt");
        let copied = fixture.project_b.join("redirect-copy.txt");
        std::fs::write(&input, b"fixture input").unwrap();
        let command = format!("cp redirect-input.txt redirect-copy.txt > {}", marker.display());
        let denial = fixture.run(&host, &command)
            .expect_err("redirection authority must be checked before dispatch")
            .expect("outside-project refusal remains actionable");
        assert_actionable_denial(&denial, "write", &marker);
        assert!(!copied.exists(), "a denied output redirection must prevent builtin mutation");
        assert!(!marker.exists());

        // The recorded denial is what `ask_user` arms, and its identity is
        // recomputed from the same backend-derived facts -- never echoed.
        assert_eq!(
            blocked_id,
            crate::path_authority::blocked_operation_id(
                FLINT_BOUND_MUTATION_TOOL,
                "write",
                &crate::path_safety::resolve_for_containment(&marker),
                &crate::tool_loop::project_root_id(&fixture.project_b),
                "sess-1",
            )
        );
    }

    /// A write inside the selected project is unaffected by any of this.
    #[test]
    #[cfg(windows)]
    fn run_command_linked_redirection_preserves_objects_and_checks_every_alias() {
        use std::io::Read;
        let fixture = BoundaryFixture::new();
        let source = fixture.project_b.join("source.txt");
        let alias = fixture.project_b.join("alias.txt");
        let outside = fixture.unrelated_a.join("outside.txt");
        std::fs::write(&source, b"original").unwrap();
        std::fs::hard_link(&source, &alias).unwrap();
        let host = fixture.host("sess-1", &fixture.project_b, &[], Vec::new());
        let mut old = std::fs::File::open(&source).unwrap();
        fixture.run(&host, "wc -c alias.txt > source.txt").expect("shared object truncation and publication");
        assert_eq!(std::fs::read(&source).unwrap(), b"0 alias.txt
");
        assert_eq!(std::fs::read(&alias).unwrap(), b"0 alias.txt
");
        let mut bytes = Vec::new();
        old.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"original");
        drop(old);
        std::fs::write(&alias, b"linked").unwrap();
        assert_eq!(std::fs::read(&source).unwrap(), b"linked");
        fixture.run(&host, "printf x > source.txt 2> alias.txt").expect("one object, distinct output opens");
        assert_eq!(std::fs::read(&source).unwrap(), b"x");
        assert_eq!(std::fs::read(&alias).unwrap(), b"x");
        fixture.run(&host, "printf y >> alias.txt").expect("append through any linked name");
        assert_eq!(std::fs::read(&source).unwrap(), b"xy");
        assert_eq!(std::fs::read(&alias).unwrap(), b"xy");
        assert_eq!(std::fs::read_dir(fixture.paths.cache.join("tool-loop").join("transactions")).unwrap().count(), 0);

        let failed = crate::flint::execute_with_deadline("false > source.txt",
            &fixture.project_b, &fixture.paths.config, &[], &host, None,
            Some(Duration::from_secs(30))).unwrap();
        assert_eq!(failed.shell_exit_code, 1);
        assert_eq!(std::fs::read(&source).unwrap(), b"");
        assert_eq!(std::fs::read(&alias).unwrap(), b"");
        std::fs::write(&source, b"xy").unwrap();
        assert_eq!(std::fs::read(&alias).unwrap(), b"xy");
        std::fs::hard_link(&source, &outside).unwrap();
        let denial = fixture.run(&host, "printf forbidden > source.txt").expect_err("outside alias requires independent write")
            .expect("actionable alias denial");
        assert_actionable_denial(&denial, "write", &outside);
        for name in [&source, &alias, &outside] {
            assert_eq!(std::fs::read(name).unwrap(), b"xy");
        }
        let authorization = armed_authorization(&fixture.project_b, "sess-1", &denial);
        let approved = fixture.host("sess-1", &fixture.project_b, &[], vec![authorization]);
        fixture.run(&approved, "printf approved > source.txt").expect("independently approved outside alias");
        for name in [&source, &alias, &outside] {
            assert_eq!(std::fs::read(name).unwrap(), b"approved");
        }
        fixture.run(&approved, "printf forbidden > source.txt").expect_err("alias approval cannot be reused");
        std::fs::remove_file(&outside).unwrap();

        // An ACL that differs from the sibling's inherited ACL must not
        // be silently replaced with that potentially broader ACL.
        {
            use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
            use windows_sys::Win32::Foundation::LocalFree;
            use windows_sys::Win32::Storage::FileSystem::{READ_CONTROL, WRITE_DAC};
            use windows_sys::Win32::Security::{
                ACL, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
                Authorization::{GetSecurityInfo, SetSecurityInfo, SE_FILE_OBJECT},
            };
            let file = std::fs::OpenOptions::new().access_mode(READ_CONTROL | WRITE_DAC).open(&source).unwrap();
            let mut dacl: *mut ACL = std::ptr::null_mut();
            let mut descriptor = std::ptr::null_mut();
            let status = unsafe { GetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(), std::ptr::null_mut(), &mut dacl, std::ptr::null_mut(), &mut descriptor) };
            assert_eq!(status, 0);
            assert!(!dacl.is_null());
            let status = unsafe { SetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(), std::ptr::null_mut(), dacl, std::ptr::null_mut()) };
            unsafe { LocalFree(descriptor); }
            assert_eq!(status, 0);
        }
        let error = crate::flint::execute_with_deadline("printf forbidden > source.txt",
            &fixture.project_b, &fixture.paths.config, &[], &host, None,
            Some(Duration::from_secs(30))).unwrap_err();
        assert!(error.message.contains("linked replacement would change the original security descriptor"), "{}", error.message);
        assert_eq!(std::fs::read(&source).unwrap(), b"approved");
        assert_eq!(std::fs::read(&alias).unwrap(), b"approved");
        assert_eq!(std::fs::read_dir(&fixture.project_b).unwrap().count(), 2);
        assert_eq!(std::fs::read_dir(fixture.paths.cache.join("tool-loop").join("transactions")).unwrap().count(), 0);
    }

    #[test]
    fn run_command_redirected_source_rename_authorizes_all_three_effects() {
        use std::io::Read;
        let fixture = BoundaryFixture::new();
        let source = fixture.project_b.join("source.txt");
        let destination = fixture.project_b.join("destination.txt");
        let host = fixture.host("sess-1", &fixture.project_b, &[], Vec::new());
        for existing in [false, true] {
            std::fs::write(&source, b"original source").unwrap();
            if existing { std::fs::write(&destination, b"original destination").unwrap(); }
            let mut old_source = std::fs::File::open(&source).unwrap();
            let mut old_destination = if existing { Some(std::fs::File::open(&destination).unwrap()) } else { None };
            fixture.run(&host, "mv source.txt destination.txt > source.txt")
                .expect("journaled redirected source rename");
            assert!(!source.exists());
            assert_eq!(std::fs::read(&destination).unwrap(), b"");
            let mut bytes = Vec::new();
            old_source.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, b"original source");
            if let Some(file) = old_destination.as_mut() {
                bytes.clear();
                file.read_to_end(&mut bytes).unwrap();
                assert_eq!(bytes, b"original destination");
            }
            drop(old_source);
            drop(old_destination);
            std::fs::remove_file(&destination).unwrap();
        }
        assert_eq!(std::fs::read_dir(fixture.paths.cache.join("tool-loop").join("transactions")).unwrap().count(), 0);

        let outside = fixture.unrelated_a.join("outside.txt");
        std::fs::write(&outside, b"outside sentinel").unwrap();
        std::fs::write(&source, b"original source").unwrap();
        let denied = format!("mv source.txt '{}' > source.txt", outside.display());
        let denial = fixture.run(&host, &denied).expect_err("destination requires its own write grant")
            .expect("actionable denial");
        assert_actionable_denial(&denial, "write", &outside);
        assert_eq!(std::fs::read(&source).unwrap(), b"original source");
        assert_eq!(std::fs::read(&outside).unwrap(), b"outside sentinel");

        // A write grant on a source cannot authorize its removal.
        let host = fixture.host("sess-2", &fixture.project_b, &[], Vec::new());
        let write = format!("printf x > '{}'", outside.display());
        let denial = fixture.run(&host, &write).expect_err("outside write denied").expect("actionable denial");
        let authorization = armed_authorization(&fixture.project_b, "sess-2", &denial);
        let host = fixture.host("sess-2", &fixture.project_b, &[], vec![authorization]);
        let denied = format!("mv '{}' destination.txt > '{}'", outside.display(), outside.display());
        let denial = fixture.run(&host, &denied).expect_err("outside source delete needs its own grant")
            .expect("actionable delete denial");
        assert_actionable_denial(&denial, "delete", &outside);
        assert_eq!(std::fs::read(&outside).unwrap(), b"outside sentinel");
        assert!(!destination.exists());
        fixture.run(&host, &write).expect("denied rename did not consume source write approval");
        assert_eq!(std::fs::read(&outside).unwrap(), b"x");
    }

    #[test]
    fn run_command_descriptor_transitions_preserve_one_shot_and_delete_authority() {
        let fixture = BoundaryFixture::new();
        let input = fixture.project_b.join("input.txt");
        let output = fixture.unrelated_a.join("output.txt");
        std::fs::write(&input, b"copy-source").unwrap();
        std::fs::write(&output, b"original").unwrap();
        let command = format!("cp '{}' '{}' > '{}'", input.display(), output.display(), output.display());
        let denial = fixture.run(&fixture.host("sess-1", &fixture.project_b, &[], Vec::new()), &command)
            .expect_err("outside write is not admitted").expect("actionable write denial");
        let authorization = armed_authorization(&fixture.project_b, "sess-1", &denial);
        let host = fixture.host("sess-1", &fixture.project_b, &[], vec![authorization]);
        fixture.run(&host, &command).expect("one authorized physical publication");
        assert_eq!(std::fs::read(&output).unwrap(), b"copy-source");
        fixture.run(&host, &command).expect_err("one-shot write cannot be used twice");
        assert_eq!(std::fs::read(&output).unwrap(), b"copy-source");

        let missing = fixture.unrelated_a.join("missing.txt");
        let create = format!("printf x > '{}'", missing.display());
        let denial = fixture.run(&fixture.host("sess-2", &fixture.project_b, &[], Vec::new()), &create)
            .expect_err("outside write denied").expect("actionable write denial");
        let authorization = armed_authorization(&fixture.project_b, "sess-2", &denial);
        let host = fixture.host("sess-2", &fixture.project_b, &[], vec![authorization]);
        let remove = format!("rm '{}' > '{}'", missing.display(), missing.display());
        let denial = fixture.run(&host, &remove).expect_err("write approval cannot authorize delete")
            .expect("actionable delete denial");
        assert_actionable_denial(&denial, "delete", &missing);
        assert!(!missing.exists());
        fixture.run(&host, &create).expect("denied logical delete did not consume write");
        assert_eq!(std::fs::read(&missing).unwrap(), b"x");

        let original = fixture.project_b.join("old.txt");
        let replacement = fixture.project_b.join("replacement.txt");
        std::fs::write(&original, b"old").unwrap();
        std::fs::write(&replacement, b"new").unwrap();
        let host = fixture.host("sess-3", &fixture.project_b, &[], Vec::new());
        let rename = format!("mv '{}' '{}' > '{}'", replacement.display(), original.display(), original.display());
        fixture.run(&host, &rename).expect("authorized rename onto open destination");
        assert!(!replacement.exists());
        assert_eq!(std::fs::read(&original).unwrap(), b"new");
    }

    #[test]
    fn run_command_concurrent_appends_preserve_both_suffixes() {
        let fixture = BoundaryFixture::new();
        let path = fixture.project_b.join("append.txt");
        std::fs::write(&path, b"base\n").unwrap();
        let host = fixture.host("sess-1", &fixture.project_b, &[], Vec::new());
        let setup = FlintIo::new(&host);
        CapabilityManifest::load(&fixture.paths.config, &setup).unwrap();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            let workers = ["printf 'one\n' >> append.txt", "printf 'two\n' >> append.txt"]
                .into_iter().map(|command| {
                    let start = &start;
                    let fixture = &fixture;
                    let host = &host;
                    threads.spawn(move || {
                        start.wait();
                        fixture.run(host, command).expect("authorized append");
                    })
                }).collect::<Vec<_>>();
            for worker in workers { worker.join().unwrap(); }
        });
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes == b"base\none\ntwo\n" || bytes == b"base\ntwo\none\n", "{bytes:?}");
    }

    #[test]
    fn run_command_write_inside_the_selected_project_succeeds() {
        let fixture = BoundaryFixture::new();
        let inside = fixture.project_b.join("inside.txt");
        let host = fixture.host("sess-1", &fixture.project_b, &[], Vec::new());

        fixture
            .run(&host, &format!("printf 'x' > {}", inside.display()))
            .unwrap_or_else(|payload| panic!("an in-workspace write must succeed: {payload:?}"));
        assert_eq!(std::fs::read_to_string(&inside).unwrap(), "x");
    }

    /// The retry: after the user is asked about A and approves, A succeeds --
    /// and only because the exact authorization was carried in and consumed at
    /// the bound commit.
    #[test]
    fn run_command_armed_outside_write_succeeds_after_approval() {
        let fixture = BoundaryFixture::new();
        let marker = fixture.unrelated_a.join("marker.txt");
        let command = format!("printf 'x' > {}", marker.display());

        let denial = fixture
            .run(&fixture.host("sess-1", &fixture.project_b, &[], Vec::new()), &command)
            .expect_err("first attempt is denied")
            .expect("outside-project refusal");
        let authorization =
            armed_authorization(&fixture.project_b, "sess-1", &denial);
        assert_eq!(authorization.tool, FLINT_BOUND_MUTATION_TOOL);

        let authorized = fixture.host(
            "sess-1",
            &fixture.project_b,
            &[],
            vec![authorization],
        );
        fixture
            .run(&authorized, &command)
            .unwrap_or_else(|payload| panic!("the authorized retry must succeed: {payload:?}"));
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "x");
    }

    /// The one-shot is one-shot. A second mutation of the same target under
    /// the same approval is refused: consuming the authorization is part of
    /// matching it.
    #[test]
    fn run_command_authorization_cannot_be_reused_for_a_second_write() {
        let fixture = BoundaryFixture::new();
        let marker = fixture.unrelated_a.join("marker.txt");
        let command = format!("printf 'x' > {}", marker.display());

        let denial = fixture
            .run(&fixture.host("sess-1", &fixture.project_b, &[], Vec::new()), &command)
            .expect_err("first attempt is denied")
            .expect("outside-project refusal");
        let authorization = armed_authorization(&fixture.project_b, "sess-1", &denial);

        // One host, one authorization, two writes to the same target.
        let host = fixture.host("sess-1", &fixture.project_b, &[], vec![authorization]);
        // The prepared creation is not a read grant. Denial must not create
        // the missing leaf or consume the one-shot write approval.
        let read_command = format!("wc -c '{}' > '{}'", marker.display(), marker.display());
        let error = crate::flint::execute_with_deadline(
            &read_command, &fixture.project_b, &fixture.paths.config, &[], &host,
            None, Some(Duration::from_secs(30)),
        ).expect_err("a prepared write cannot grant read access");
        assert_eq!(error.code, crate::flint::FlintErrorCode::IoDenied);
        assert!(!marker.exists());
        // Also test an existing physical file: a denied projected read must
        // never be converted into EOF, nor publish an early truncation.
        std::fs::write(&marker, b"original outside bytes").unwrap();
        let error = crate::flint::execute_with_deadline(
            &read_command, &fixture.project_b, &fixture.paths.config, &[], &host,
            None, Some(Duration::from_secs(30)),
        ).expect_err("an existing prepared write cannot grant read access");
        assert_eq!(error.code, crate::flint::FlintErrorCode::IoDenied);
        assert_eq!(std::fs::read(&marker).unwrap(), b"original outside bytes");
        fixture
            .run(&host, &command)
            .unwrap_or_else(|payload| panic!("the first authorized write succeeds: {payload:?}"));
        let second = fixture
            .run(&host, &command)
            .expect_err("a second use of the same authorization must be refused");
        assert_actionable_denial(
            &second.expect("the second write is an outside-project refusal"),
            "write",
            &marker,
        );
    }

    /// A prefix sibling of the authorized target is a different path, and stays
    /// denied. This is the historical "authorized one folder, wrote the
    /// neighbour" failure.
    #[test]
    fn run_command_prefix_sibling_of_the_authorized_target_stays_denied() {
        let fixture = BoundaryFixture::new();
        let marker = fixture.unrelated_a.join("marker.txt");
        let sibling_marker = fixture.prefix_sibling.join("marker.txt");

        let denial = fixture
            .run(
                &fixture.host("sess-1", &fixture.project_b, &[], Vec::new()),
                &format!("printf 'x' > {}", marker.display()),
            )
            .expect_err("the sibling target is denied")
            .expect("outside-project refusal");
        let authorization = armed_authorization(&fixture.project_b, "sess-1", &denial);

        // Same session, same workspace, same command shape -- only the target
        // differs by the sibling's path prefix.
        let host = fixture.host(
            "sess-1",
            &fixture.project_b,
            &[],
            vec![authorization],
        );
        let denied = fixture
            .run(&host, &format!("printf 'x' > {}", sibling_marker.display()))
            .expect_err("a prefix sibling is not the authorized target");
        assert_actionable_denial(
            &denied.expect("outside-project refusal"),
            "write",
            &sibling_marker,
        );
        assert!(
            !sibling_marker.exists(),
            "the denied sibling write must leave nothing behind"
        );
    }

    /// The authorization is bound to the session that asked for it. Another
    /// session presenting the same authorization matches nothing.
    #[test]
    fn run_command_authorization_does_not_carry_into_another_session() {
        let fixture = BoundaryFixture::new();
        let marker = fixture.unrelated_a.join("marker.txt");
        let command = format!("printf 'x' > {}", marker.display());

        let denial = fixture
            .run(&fixture.host("sess-1", &fixture.project_b, &[], Vec::new()), &command)
            .expect_err("first attempt is denied")
            .expect("outside-project refusal");
        let authorization = armed_authorization(&fixture.project_b, "sess-1", &denial);

        let other_session = fixture.host(
            "sess-2",
            &fixture.project_b,
            &[],
            vec![authorization],
        );
        fixture
            .run(&other_session, &command)
            .expect_err("an authorization from another session must not match");
        assert!(!marker.exists());
    }

    /// The authorization is bound to the workspace it was granted in.
    #[test]
    fn run_command_authorization_does_not_carry_into_another_workspace() {
        let fixture = BoundaryFixture::new();
        let other_root = fixture.paths.source_root.join("project-c");
        std::fs::create_dir_all(&other_root).unwrap();
        let marker = fixture.unrelated_a.join("marker.txt");
        let command = format!("printf 'x' > {}", marker.display());

        let denial = fixture
            .run(&fixture.host("sess-1", &fixture.project_b, &[], Vec::new()), &command)
            .expect_err("first attempt is denied")
            .expect("outside-project refusal");
        let authorization = armed_authorization(&fixture.project_b, "sess-1", &denial);

        // Same session, same target, same effect -- different workspace.
        let other_workspace = fixture.host(
            "sess-1",
            &other_root,
            &[],
            vec![authorization],
        );
        fixture
            .run(&other_workspace, &command)
            .expect_err("an authorization from another workspace must not match");
        assert!(!marker.exists());
    }

    /// Delete parity: removing a file outside the workspace is denied and
    /// records a `delete` operation, not a `write` one. A write approval for
    /// the same path must not authorize the removal.
    #[test]
    fn run_command_outside_remove_is_denied_as_a_delete_and_arms_for_that_effect() {
        let fixture = BoundaryFixture::new();
        let doomed = fixture.unrelated_a.join("doomed.txt");
        std::fs::write(&doomed, b"keep me").unwrap();

        let denial = fixture
            .run(
                &fixture.host("sess-1", &fixture.project_b, &[], Vec::new()),
                &format!("rm {}", doomed.display()),
            )
            .expect_err("removing a file outside the workspace must be denied")
            .expect("outside-project refusal");
        assert_actionable_denial(&denial, "delete", &doomed);
        assert!(doomed.exists(), "a denied remove must not delete anything");

        // A write authorization for the very same path is a different effect.
        let mut write_authorization = armed_authorization(&fixture.project_b, "sess-1", &denial);
        write_authorization.operation = "write".to_string();
        fixture
            .run(
                &fixture.host("sess-1", &fixture.project_b, &[], vec![write_authorization]),
                &format!("rm {}", doomed.display()),
            )
            .expect_err("a write approval must not authorize a remove");
        assert!(doomed.exists());

        // The armed delete does authorize it, exactly once.
        let delete_authorization = armed_authorization(&fixture.project_b, "sess-1", &denial);
        let host = fixture.host(
            "sess-1",
            &fixture.project_b,
            &[],
            vec![delete_authorization],
        );
        fixture
            .run(&host, &format!("rm {}", doomed.display()))
            .unwrap_or_else(|payload| panic!("the authorized remove must succeed: {payload:?}"));
        assert!(!doomed.exists());
        fixture
            .run(&host, &format!("rm {}", doomed.display()))
            .expect_err("the remove authorization is one-shot");
    }

    #[test]
    fn run_command_copy_cannot_bypass_the_destination_authority_boundary() {
        let fixture = BoundaryFixture::new();
        let source = fixture.project_b.join("source.txt");
        let destination = fixture.unrelated_a.join("copied.txt");
        std::fs::write(&source, b"payload").unwrap();
        let command = format!("cp {} {}", source.display(), destination.display());

        let denial = fixture
            .run(&fixture.host("sess-1", &fixture.project_b, &[], Vec::new()), &command)
            .expect_err("copying into unrelated A must be denied")
            .expect("outside-project refusal");
        let blocked_id = assert_actionable_denial(&denial, "write", &destination);
        assert!(!destination.exists());
        assert!(source.exists(), "a denied copy leaves its source untouched");

        let authorization = armed_authorization(&fixture.project_b, "sess-1", &denial);
        assert_eq!(authorization.blocked_operation_id, blocked_id);
        fixture
            .run(
                &fixture.host("sess-1", &fixture.project_b, &[], vec![authorization]),
                &command,
            )
            .expect("the approved copy destination is authorized exactly once");
        assert_eq!(std::fs::read_to_string(&destination).unwrap(), "payload");
    }

    #[test]
    fn run_command_rename_authorizes_both_the_delete_and_write_sides() {
        let fixture = BoundaryFixture::new();
        let source = fixture.unrelated_a.join("move-me.txt");
        let destination = fixture.project_b.join("moved.txt");
        std::fs::write(&source, b"payload").unwrap();
        let command = format!("mv {} {}", source.display(), destination.display());

        let denial = fixture
            .run(&fixture.host("sess-1", &fixture.project_b, &[], Vec::new()), &command)
            .expect_err("renaming from unrelated A must be denied")
            .expect("outside-project refusal");
        assert_actionable_denial(&denial, "delete", &source);
        assert!(source.exists());
        assert!(!destination.exists());

        let authorization = armed_authorization(&fixture.project_b, "sess-1", &denial);
        fixture
            .run(
                &fixture.host("sess-1", &fixture.project_b, &[], vec![authorization]),
                &command,
            )
            .expect("the approved source delete allows the in-workspace destination write");
        assert!(!source.exists());
        assert_eq!(std::fs::read_to_string(&destination).unwrap(), "payload");
    }

    /// An additional writable location works for `run_command` exactly as it
    /// does for the file tools, and stays Main-only in production -- here the
    /// host is given the resolved set, which is what
    /// `additional_writable_roots_allowed` gates.
    #[test]
    fn run_command_honors_an_additional_writable_location_and_still_denies_its_sibling() {
        let fixture = BoundaryFixture::new();
        let allowed = fixture.unrelated_a.join("shared");
        std::fs::create_dir_all(&allowed).unwrap();
        let host = fixture.host(
            "sess-1",
            &fixture.project_b,
            std::slice::from_ref(&allowed),
            Vec::new(),
        );

        let inside = allowed.join("report.md");
        fixture
            .run(&host, &format!("printf 'x' > {}", inside.display()))
            .unwrap_or_else(|payload| {
                panic!("a write inside an added location must succeed: {payload:?}")
            });
        assert!(inside.exists());

        let sibling_marker = fixture.prefix_sibling.join("report.md");
        let denied = fixture
            .run(&host, &format!("printf 'x' > {}", sibling_marker.display()))
            .expect_err("a prefix sibling of an added location stays denied");
        assert_actionable_denial(
            &denied.expect("outside-project refusal"),
            "write",
            &sibling_marker,
        );
        assert!(!sibling_marker.exists());
    }

    #[test]
    fn protected_added_folder_blocks_bound_mutation_even_with_outside_approval() {
        let fixture = BoundaryFixture::new();
        let protected = fixture.unrelated_a.join("protected");
        std::fs::create_dir_all(&protected).unwrap();
        let target = protected.join("preserve.txt");
        std::fs::write(&target, "original").unwrap();
        let mut host = fixture.host(
            "sess-1", &fixture.project_b, std::slice::from_ref(&protected), Vec::new(),
        );
        host.test_bound_mutation_authority.as_mut().unwrap().protected =
            vec![crate::path_safety::resolve_for_containment(&protected)];
        let error = crate::flint::execute_with_deadline(
            &format!("printf changed > {}", target.display()),
            &fixture.project_b, &fixture.paths.config, &[], &host, None,
            Some(Duration::from_secs(15)),
        ).expect_err("protected workspace must override even a saved +Write folder");
        assert!(error.message.contains("independently protected workspace"), "{error:?}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");
        let before = std::fs::metadata(&target).unwrap().modified().unwrap();
        let command = format!("touch -t 202001020304.05 '{}'", target.display());
        let error = crate::flint::execute_with_deadline(&command, &fixture.project_b,
            &fixture.paths.config, &[], &host, None, Some(Duration::from_secs(15)))
            .expect_err("timestamp mutation must obey the protected boundary");
        assert!(error.message.contains("independently protected workspace"), "{error:?}");
        assert_eq!(std::fs::metadata(&target).unwrap().modified().unwrap(), before);
        let allowed = fixture.host("sess-1", &fixture.project_b, &[], Vec::new());
        let inside = fixture.project_b.join("timestamp.txt");
        let command = format!("touch -t 202001020304.05 '{}'", inside.display());
        let created = crate::flint::execute_with_deadline(&command, &fixture.project_b,
            &fixture.paths.config, &[], &allowed, None, Some(Duration::from_secs(15))).unwrap();
        assert_eq!(created.shell_exit_code, 0);
        assert_eq!(std::fs::metadata(&inside).unwrap().len(), 0);
        std::fs::write(&inside, b"preserved").unwrap();
        let touched = crate::flint::execute_with_deadline(&command, &fixture.project_b,
            &fixture.paths.config, &[], &allowed, None, Some(Duration::from_secs(15))).unwrap();
        assert_eq!(touched.shell_exit_code, 0);
        let modified = std::fs::metadata(&inside).unwrap().modified().unwrap();
        assert_eq!(chrono::DateTime::<chrono::Local>::from(modified).format("%Y%m%d%H%M.%S").to_string(), "202001020304.05");
        assert_eq!(std::fs::read(&inside).unwrap(), b"preserved");
        let alias = fixture.unrelated_a.join("alias.txt");
        std::fs::hard_link(&inside, &alias).unwrap();
        let denied = crate::flint::execute_with_deadline(&command, &fixture.project_b,
            &fixture.paths.config, &[], &allowed, None, Some(Duration::from_secs(15)));
        assert!(denied.is_err(), "one name cannot authorize changing an outside hard link");
        assert_eq!(std::fs::metadata(&alias).unwrap().modified().unwrap(), modified);
    }

    #[test]
    fn flint_builtins_honor_main_read_and_write_folders_without_leaking_write_authority() {
        let fixture = BoundaryFixture::new();
        let readable_file = fixture.unrelated_a.join("reference.txt");
        let sibling_file = fixture.prefix_sibling.join("private.txt");
        std::fs::write(&readable_file, "readable-reference").unwrap();
        std::fs::write(&sibling_file, "private").unwrap();

        let ungranted = fixture.host("sess-1", &fixture.project_b, &[], Vec::new());
        assert!(fixture.run(&ungranted, &format!("cat {}", readable_file.display())).is_err(),
            "a declared Flint read is not itself a folder grant");

        let mut read_only = fixture.host("sess-1", &fixture.project_b, &[], Vec::new());
        read_only.test_read_only_roots = vec![fixture.unrelated_a.clone()];
        assert!(fixture.run(&read_only, &format!("cat {}", readable_file.display())).is_ok(),
            "a tracked +Read root must work for Flint cat");
        assert!(fixture.run(&read_only, &format!("ls {}", fixture.unrelated_a.display())).is_ok(),
            "a tracked +Read root must work for Flint directory enumeration");
        assert!(fixture.run(&read_only, &format!("grep readable {}", readable_file.display())).is_ok(),
            "a tracked +Read root must work for Flint search");
        assert!(fixture.run(&read_only, &format!("cat {}", sibling_file.display())).is_err(),
            "a sibling that was not granted must not be readable");
        assert!(fixture.run(&read_only, &format!("printf changed > {}", readable_file.display())).is_err(),
            "+Read must not give Flint write authority");
        assert_eq!(std::fs::read_to_string(&readable_file).unwrap(), "readable-reference");

        let read_write = fixture.host("sess-1", &fixture.project_b, &[fixture.unrelated_a.clone()], Vec::new());
        assert!(fixture.run(&read_write, &format!("cat {}", readable_file.display())).is_ok(),
            "an added +Write location must also be readable");
        assert!(fixture.run(&read_write, &format!("cat {}", sibling_file.display())).is_err());
    }

    /// Grep keeps the two failure classes distinct at the real host boundary:
    /// a missing operand inside an AUTHORIZED root is an ordinary typed
    /// filesystem failure the script can observe (non-zero exit, stderr
    /// diagnostic, no fatal abort), while a path outside every authorized
    /// root stays a fatal authorization denial (IoDenied) that no script can
    /// branch around. The capability set feeding the read broker is the
    /// effective workspace-capability resolver's, so this pins the typed
    /// errors across the resolver change too.
    #[test]
    fn grep_keeps_typed_filesystem_errors_distinct_from_authorization_denials() {
        let fixture = BoundaryFixture::new();
        let granted_file = fixture.unrelated_a.join("granted.txt");
        std::fs::write(&granted_file, "needle here\n").unwrap();
        let missing = fixture.unrelated_a.join("definitely-missing.txt");
        let unauthorized = fixture.prefix_sibling.join("secret.txt");
        std::fs::write(&unauthorized, "needle there\n").unwrap();

        let host = fixture.host(
            "sess-1",
            &fixture.project_b,
            &[fixture.unrelated_a.clone()],
            Vec::new(),
        );

        // Authorized + missing: an operand/filesystem failure, never a denial.
        let outcome = crate::flint::execute_with_deadline(
            &format!("grep needle '{}'", missing.display()),
            &fixture.project_b, &fixture.paths.config, &[], &host, None,
            Some(Duration::from_secs(30)),
        );
        match outcome {
            Ok(output) => {
                assert_ne!(output.shell_exit_code, 0,
                    "a missing grep operand must not report success");
                assert!(!output.stderr.is_empty(),
                    "a missing grep operand must produce a diagnostic");
                assert!(!output.stderr.contains("authorized"),
                    "a missing operand inside an authorized root must not be reported as an authorization refusal: {}", output.stderr);
            }
            Err(error) => {
                assert_ne!(error.code, crate::flint::FlintErrorCode::IoDenied,
                    "a missing operand inside an authorized root must stay a recoverable filesystem failure, not a denial: {error:?}");
            }
        }

        // Authorized + present: the search itself succeeds.
        let found = crate::flint::execute_with_deadline(
            &format!("grep needle '{}'", granted_file.display()),
            &fixture.project_b, &fixture.paths.config, &[], &host, None,
            Some(Duration::from_secs(30)),
        )
        .expect("a grep inside an authorized additional root must run");
        assert_eq!(found.shell_exit_code, 0, "{}", found.stderr);

        // Unauthorized sibling: a fatal authorization denial, not an operand
        // error a script could branch around.
        let denied = crate::flint::execute_with_deadline(
            &format!("grep needle '{}'", unauthorized.display()),
            &fixture.project_b, &fixture.paths.config, &[], &host, None,
            Some(Duration::from_secs(30)),
        )
        .expect_err("a grep outside every authorized root must be denied");
        assert_eq!(
            denied.code,
            crate::flint::FlintErrorCode::IoDenied,
            "an unauthorized read must stay a fatal authorization denial: {denied:?}"
        );
    }
}

#[cfg(test)]
mod secret_egress_tests {
    use super::*;
    use crate::flint::host::FlintHost;

    #[test]
    fn in_process_http_fails_closed_without_managed_egress_state() {
        let host = CodeDwellerFlintHost {
            app: None,
            test_paths: None,
            session_id: None,
            request_id: None,
            capability_waiter_id: None,
            worker_execution: None,
            outside_path_authorization: std::sync::Mutex::new(Vec::new()),
            test_bound_mutation_authority: None,
            test_read_only_roots: Vec::new(),
        };

        let error = host
            .authorize_egress_request("http://localhost/", "localhost", "GET /")
            .expect_err("missing egress state must deny the request");
        assert!(error.contains("secret_egress"));
    }
}

/// Release gate for the real Windows Flint process path. These tests deliberately
/// fail when the provisioned installation account, Git, TLS or process launch is
/// unavailable. Keep them selectable together with `windows_release_smoke_`.
#[cfg(all(test, windows))]
mod flint_windows_release_smoke {
    use super::{
        spawn_approved_daemon_program_with_lifecycle, spawn_assigned_external_program_with_lifecycle,
        FlintWorkerExecutionAuthority,
    };
    use crate::agent_subprocess::{ProcessLifecycleEvent, ProcessLifecycleSink};
    use crate::execution_containment::ContainmentMode;
    use crate::worker_execution::WorkerExecutionRoute;
    use sha2::{Digest, Sha256};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    include!("execution_compatibility_tests.rs");

    const REMOTE: &str = "https://github.com/git/git.git";
    const STRICT_DEDICATED: &str = "agent-dedicated-user-workspace-restricted-token";
    const STRICT_HOST: &str = "agent-host-windows-user-token";

    struct Fixture {
        _temp: tempfile::TempDir,
        paths: crate::paths::CodeDwellerPaths,
        session: String,
        repo: PathBuf,
    }

    fn executable_sha256(executable: &Path) -> String {
        let mut sha = Sha256::new();
        sha.update(std::fs::read(executable).expect("read the exact native executable to pin its SHA-256"));
        format!("{:x}", sha.finalize())
    }

    fn git_executable() -> PathBuf {
        // Use an actual exe path rather than trusting a shell alias or a Git shim.
        let path_env = std::env::var_os("PATH").expect("Windows PATH");
        let candidates = std::env::split_paths(&path_env)
            .map(|entry| entry.join("git.exe"));
        candidates
            .filter(|path| path.is_file())
            .find_map(|path| path.canonicalize().ok())
            .expect("release smoke requires a real Git for Windows git.exe on PATH")
    }

    fn fixture(label: &str, git: &Path, containment: ContainmentMode) -> Fixture {
        fixture_with_policy(label, git, containment, false, "fafo")
    }

    fn fixture_with_policy(label: &str, git: &Path, containment: ContainmentMode, isolated: bool, permission_mode: &str) -> Fixture {
        if containment == ContainmentMode::Contained {
            assert!(
                crate::sandbox_account::canonical_launch_state_available_for_test(),
                "dedicated-user release smoke requires an already-provisioned sandbox account and DPAPI credential"
            );
        }
        let temp = tempfile::tempdir().expect("create disposable Flint release smoke data root");
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        paths.ensure_directories().expect("create disposable Flint data directories");
        if containment == ContainmentMode::Contained {
            crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
                .expect("mirror an authenticated installation account binding into disposable test state");
        }

        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("create disposable repository");
        let git_setup = |args: &[&str]| {
            let mut command = std::process::Command::new(git);
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command.current_dir(&repo).args(args).output()
                .unwrap_or_else(|error| panic!("start fixture Git {args:?}: {error}"));
            assert!(output.status.success(), "fixture Git {args:?} failed: {}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8(output.stdout).expect("Git fixture output must be UTF-8")
        };
        git_setup(&["init", "--initial-branch", "main"]);
        git_setup(&["remote", "add", "origin", REMOTE]);
        assert_eq!(git_setup(&["remote", "get-url", "origin"]).trim(), REMOTE);
        std::fs::write(repo.join("README.md"), "Disposable Windows Flint release smoke fixture\n")
            .expect("write disposable source fixture");
        if isolated {
            git_setup(&["add", "README.md"]);
            git_setup(&["-c", "user.name=Execution test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "commit", "-m", "fixture"]);
        }

        let session = format!("sess-windows-release-{}-{}", label, uuid::Uuid::new_v4().simple());
        crate::sessions::ensure_session(&paths, &session, "Release smoke Main")
            .expect("create release smoke Main session");
        crate::sessions::set_session_permission_mode(&paths, &session, permission_mode).unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths, &session, Some(repo.to_string_lossy().into_owned()),
        ).expect("select disposable project root");
        crate::workspace_assignment::update_session_workspace_policy(
            &paths, &session, 1, isolated, false,
        ).expect("set Main assignment workspace policy");
        crate::workspace_assignment::bind_session_for_project_operation(
            &paths, &session, None, crate::workspace_assignment::ProjectOperation::MainTurn,
        ).expect("bind release smoke Main session")
            .expect("release smoke requires a real Main assignment");
        let assignment = crate::workspace_assignment::resolve_execution_assignment(&paths, &session).unwrap();
        let repo = PathBuf::from(assignment.effective_root);
        Fixture { _temp: temp, paths, session, repo }
    }

    fn execute(
        fixture: &Fixture,
        program: &Path,
        args: &[&str],
        containment: ContainmentMode,
        timeout: Duration,
    ) -> crate::agent_subprocess::AgentSubprocessOutput {
        execute_with_env(fixture, program, args, Vec::new(), containment, timeout)
    }

    fn execute_with_env(
        fixture: &Fixture,
        program: &Path,
        args: &[&str],
        extra_env: Vec<(String, String)>,
        containment: ContainmentMode,
        timeout: Duration,
    ) -> crate::agent_subprocess::AgentSubprocessOutput {
        let output = launch_with_env(fixture, program, args, extra_env, containment, timeout);
        assert_eq!(output.exit_code, Some(0), "strict target failed: {output:?}");
        assert_eq!(output.native_exit_code, Some(0), "strict target did not finish cleanly");
        output
    }

    fn execute_tolerant(
        fixture: &Fixture,
        program: &Path,
        args: &[&str],
        extra_env: Vec<(String, String)>,
        containment: ContainmentMode,
        timeout: Duration,
    ) -> crate::agent_subprocess::AgentSubprocessOutput {
        launch_with_env(fixture, program, args, extra_env, containment, timeout)
    }

    fn launch_with_env(
        fixture: &Fixture,
        program: &Path,
        args: &[&str],
        extra_env: Vec<(String, String)>,
        containment: ContainmentMode,
        timeout: Duration,
    ) -> crate::agent_subprocess::AgentSubprocessOutput {
        launch_with_env_and_cancel(fixture, program, args, extra_env, containment, timeout, None)
    }

    fn launch_with_env_and_cancel(
        fixture: &Fixture,
        program: &Path,
        args: &[&str],
        extra_env: Vec<(String, String)>,
        containment: ContainmentMode,
        timeout: Duration,
        upstream_cancel: Option<crate::agent_subprocess::CancelCheck>,
    ) -> crate::agent_subprocess::AgentSubprocessOutput {
        let events = Arc::new(Mutex::new(Vec::<ProcessLifecycleEvent>::new()));
        let observed = Arc::clone(&events);
        let lifecycle: ProcessLifecycleSink = Arc::new(move |event| {
            observed.lock().expect("lock process lifecycle evidence").push(event);
        });
        let mut fingerprint = Sha256::new();
        fingerprint.update(format!("{}:{}:{args:?}", fixture.session, program.display()).as_bytes());
        let command_fingerprint = format!("{:x}", fingerprint.finalize());
        let authority = FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
            route: WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: "a".repeat(64),
            command_fingerprint,
            background_handle: None,
            containment,
        };
        let mut envs = vec![
            ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
            ("GCM_INTERACTIVE".to_owned(), "never".to_owned()),
        ];
        envs.extend(extra_env);
        let output = spawn_assigned_external_program_with_lifecycle(
            &fixture.paths,
            &fixture.session,
            &authority,
            program.to_path_buf(),
            &executable_sha256(program),
            args.iter().map(|arg| (*arg).to_owned()).collect(),
            fixture.repo.clone(),
            envs,
            Box::new(std::io::empty()),
            Some(timeout),
            upstream_cancel,
            None,
            Some(lifecycle),
        ).unwrap_or_else(|error| panic!(
            "strict-token production launch failed for {} {:?}: {error}", program.display(), args
        ));

        let events = events.lock().expect("read process lifecycle evidence");
        assert_eq!(events.len(), 2, "expected actual process Started and RootExited, got {events:?}");
        let pid = match events[0] {
            ProcessLifecycleEvent::Started { pid } if pid > 0 => pid,
            other => panic!("release smoke never proved real target process creation: {other:?}"),
        };
        match events[1] {
            ProcessLifecycleEvent::RootExited { pid: exited, .. } => {
                assert_eq!(exited, pid, "child start and exit must refer to the same actual process");
            }
            other => panic!("release smoke never proved child terminal process stage: {other:?}"),
        }
        let expected = if containment == ContainmentMode::Contained { STRICT_DEDICATED } else { STRICT_HOST };
        assert_eq!(output.containment, expected,
            "release gate must prove the selected strict token for this exact containment setting");
        output
    }

    #[test]
    fn explicit_added_folder_real_flint_and_native_launch() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let git = git_executable();
        let fixture = fixture("explicit-folder", &git, ContainmentMode::Host);
        let added = fixture._temp.path().join("added-project");
        std::fs::create_dir_all(&added).unwrap();
        assert!(std::process::Command::new(&git).arg("init").arg(&added)
            .output().unwrap().status.success());
        let other = "sess-previous-project";
        crate::sessions::ensure_session(&fixture.paths, other, "Previously opened project").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &fixture.paths, other, Some(added.to_string_lossy().into_owned()),
        ).unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            &fixture.paths, other, None, crate::workspace_assignment::ProjectOperation::MainTurn,
        ).unwrap().unwrap();
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&fixture.paths);
        crate::path_authority::add_additional_root_for_session(
            &fixture.paths, &fixture.session, &added.to_string_lossy(),
        ).unwrap();
        let assignment = crate::workspace_assignment::resolve_execution_assignment(
            &fixture.paths, &fixture.session,
        ).unwrap();
        let writable = crate::workspace_assignment::effective_additional_writable_scopes(&assignment);
        let mut host = super::CodeDwellerFlintHost::bound_workspace_host_for_test(
            fixture.paths.clone(), &fixture.session, PathBuf::from(&assignment.effective_root),
            writable.into_iter().map(PathBuf::from).collect(), Vec::new(),
        );
        host.test_bound_mutation_authority.as_mut().unwrap().protected = assignment.protected_roots;
        let run = |command: &str| crate::flint::execute_with_deadline(
            command, &fixture.repo, &fixture.paths.config, &[], &host, None,
            Some(Duration::from_secs(30)),
        );
        let file = added.join("proof.txt");
        run(&format!("printf granted > '{}'", file.display())).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "granted");
        run(&format!("cat '{}'", file.display())).unwrap();
        let denied = fixture._temp.path().join("ungranted.txt");
        assert!(run(&format!("printf denied > '{}'", denied.display())).is_err());
        assert!(!denied.exists());
        let added_text = added.to_string_lossy().into_owned();
        let target = super::target_is_additional_writable_root(
            &fixture.paths, &fixture.session, &added,
        ).unwrap().unwrap();
        assert!(!target.read_only, "project history must not turn Git read-only");
        execute(&fixture, &git, &["--version"], ContainmentMode::Host, Duration::from_secs(30));
        execute(&fixture, &git, &["status", "--porcelain=v1"], ContainmentMode::Host, Duration::from_secs(30));
        execute(&fixture, &git, &["-C", &added_text, "add", "proof.txt"], ContainmentMode::Host, Duration::from_secs(30));
        let staged = execute(&fixture, &git, &["-C", &added_text, "diff", "--cached", "--name-only"], ContainmentMode::Host, Duration::from_secs(30));
        assert!(staged.stdout.contains("proof.txt"));
        for (name, args) in [("python.exe", vec!["-c", "print('native-ok')"]), ("cargo.exe", vec!["--version"])] {
            let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|entry| entry.join(name)).find(|path| path.is_file())
                .unwrap_or_else(|| panic!("native regression requires {name} on PATH"));
            execute(&fixture, &executable, &args, ContainmentMode::Host, Duration::from_secs(30));
        }
        run(&format!("rm '{}'", file.display())).unwrap();
        assert!(!file.exists());
        crate::path_authority::remove_additional_root_for_session(
            &fixture.paths, &fixture.session, &added_text,
        ).unwrap();
        assert!(super::target_is_additional_writable_root(
            &fixture.paths, &fixture.session, &added,
        ).unwrap().is_none());
    }

    #[test]
    #[ignore = "requires CODE_DWELLER_TEST_ELECTRON; isolated hidden renderer probe"]
    fn windows_electron_renderer_host_probe() {
        electron_renderer_probe(ContainmentMode::Host);
    }

    #[test]
    #[ignore = "requires CODE_DWELLER_TEST_ELECTRON; disposable contained hidden renderer probe"]
    fn windows_electron_renderer_contained_probe() {
        electron_renderer_probe(ContainmentMode::Contained);
    }

    fn electron_renderer_probe(mode: ContainmentMode) {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetErrorMode() -> u32;
            fn SetErrorMode(mode: u32) -> u32;
        }
        struct ErrorModeGuard(u32);
        impl Drop for ErrorModeGuard {
            fn drop(&mut self) { unsafe { SetErrorMode(self.0); } }
        }
        let error_mode = ErrorModeGuard(unsafe { GetErrorMode() });
        // A sacrificial crash must not ask the desktop user to dismiss a Windows fault dialog.
        unsafe { SetErrorMode(error_mode.0 | 0x0001 | 0x0002); }
        let mut program = PathBuf::from(std::env::var_os("CODE_DWELLER_TEST_ELECTRON").expect("explicit installed Electron path"));
        let fixture = fixture("electron-renderer", &git_executable(), mode);
        if mode == ContainmentMode::Contained {
            std::fs::remove_file(crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(&fixture.paths.data_root)).unwrap();
            let source = program.parent().unwrap();
            let destination = fixture.repo.join("electron-runtime");
            for entry in ignore::WalkBuilder::new(source).hidden(false).ignore(false).parents(false)
                .git_ignore(false).git_global(false).git_exclude(false).follow_links(false).build() {
                let entry = entry.unwrap();
                assert!(!entry.file_type().unwrap().is_symlink(), "renderer fixture refuses linked runtime files");
                let target = destination.join(entry.path().strip_prefix(source).unwrap());
                if entry.file_type().unwrap().is_dir() { std::fs::create_dir_all(target).unwrap(); }
                else { std::fs::copy(entry.path(), target).unwrap(); }
            }
            program = destination.join(program.file_name().unwrap());
        }
        let script = fixture.repo.join("renderer-probe.cjs");
        std::fs::write(&script, r#"
const {app, BrowserWindow} = require('electron');
const path = require('node:path');
app.setPath('userData', path.join(process.cwd(), 'probe-profile'));
app.setPath('sessionData', path.join(process.cwd(), 'probe-profile', 'session'));
app.setPath('crashDumps', path.join(process.cwd(), 'probe-crashes'));
const deadline = setTimeout(() => app.exit(124), 15000);
app.whenReady().then(async () => {
  const window = new BrowserWindow({show: false, webPreferences: {sandbox: true, contextIsolation: true, nodeIntegration: false}});
  window.webContents.on('render-process-gone', (_, details) => {
    console.error(JSON.stringify({stage: 'renderer_gone', ...details}));
    app.exit(1);
  });
  await window.loadURL('data:text/html,<title>execution-probe</title>');
  const title = await window.webContents.executeJavaScript('document.title');
  console.log(JSON.stringify({stage: 'renderer_ready', title, electron: process.versions.electron, chromium: process.versions.chrome}));
  clearTimeout(deadline);
  app.exit(title === 'execution-probe' ? 0 : 2);
}).catch(error => { console.error(error.message); app.exit(1); });
"#).unwrap();
        let script = script.to_str().unwrap();
        let output = execute(&fixture, &program, &[script], mode, Duration::from_secs(25));
        assert!(output.stdout.contains("renderer_ready"), "{output:?}");
        assert_eq!(output.execution_security.as_ref().unwrap()["tokenRestricted"], mode == ContainmentMode::Contained);
        println!("isolated-renderer-proof: {}", output.stdout.trim());
    }

    #[test]
    fn windows_rootless_main_host_reads_do_not_require_a_workspace() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temporary.path());
        paths.ensure_directories().unwrap();
        let session = "sess-rootless-read";
        crate::sessions::ensure_session(&paths, session, "Main").unwrap();
        let target = temporary.path().join("ordinary.txt");
        std::fs::write(&target, "ordinary").unwrap();
        let identity = crate::path_safety::resolve_for_containment(&target);
        assert!(super::authorize_session_runtime_read(&paths, session, Some(ContainmentMode::Host), &identity, &target).is_ok());
        assert!(super::authorize_session_runtime_read(&paths, session, Some(ContainmentMode::Contained), &identity, &target).is_err());
        assert!(super::authorize_session_runtime_read(&paths, "missing-session", Some(ContainmentMode::Host), &identity, &target).is_err());
    }

    #[test]
    fn windows_main_read_scope_follows_selected_security_configuration() {
        let git = git_executable();
        for containment in [ContainmentMode::Host, ContainmentMode::Contained] {
            for isolated in [false, true] {
                let fixture = fixture_with_policy("read-authority", &git, containment, isolated, "fafo");
                let outside = fixture._temp.path().join("ordinary-reference.txt");
                std::fs::write(&outside, "ordinary-reference").unwrap();
                let host = super::CodeDwellerFlintHost::headless_for_test(
                    fixture.paths.clone(), Some(fixture.session.clone()), Some(FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
                        route: WorkerExecutionRoute::ForegroundFlint,
                        permission_fingerprint: "a".repeat(64), command_fingerprint: "b".repeat(64),
                        background_handle: None, containment,
                    }),
                );
                let outcome = crate::flint::execute_with_deadline(
                    &format!("cat '{}'", outside.display()), &fixture.repo, &fixture.paths.config,
                    &[], &host, None, Some(Duration::from_secs(10)),
                );
                if containment == ContainmentMode::Host && !isolated {
                    let output = outcome.expect("FAFO Main ordinary host read needs no folder tracking");
                    assert_eq!(output.stdout, "ordinary-reference");
                } else {
                    assert_eq!(outcome.unwrap_err().code, crate::flint::FlintErrorCode::IoDenied);
                }
                let protected = fixture.paths.config.join("permissions.json");
                std::fs::write(&protected, "protected").unwrap();
                assert!(super::authorize_session_runtime_read(&fixture.paths, &fixture.session,
                    Some(containment), &crate::path_safety::resolve_for_containment(&protected), &protected).is_err());
                let internal_output = fixture.paths.logs.join("background-commands/output/cmd-other.stdout");
                let error = super::authorize_session_runtime_read(&fixture.paths, &fixture.session,
                    Some(containment), &crate::path_safety::resolve_for_containment(&internal_output), &internal_output).unwrap_err();
                assert!(error.to_string().contains("read_command_output"));
            }
        }
    }

    #[test]
    fn windows_execution_security_matrix() {
        let git = git_executable();
        let whoami = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/whoami.exe");
        let host_sid = crate::sandbox_account::current_process_user_sid().unwrap();
        for permission in ["fafo", "ask"] {
            for containment in [ContainmentMode::Host, ContainmentMode::Contained] {
                for isolated in [false, true] {
                    let fixture = fixture_with_policy("security-matrix", &git, containment, isolated, permission);
                    let output = execute(&fixture, &whoami, &["/user"], containment, Duration::from_secs(30));
                    let security = output.execution_security.as_ref().expect("actual token diagnostics");
                    let contained = containment == ContainmentMode::Contained;
                    assert_eq!(security["tokenRestricted"], contained, "{permission}/{containment:?}/{isolated}: {security}");
                    assert_eq!(security["accountSid"].as_str() == Some(host_sid.as_str()), !contained);
                    assert_eq!(security["permissionMode"], permission);
                    assert_eq!(security["workspace"]["placement"], if isolated { "main_isolated" } else { "main_direct" });
                    assert_eq!(security["preResumeAuthorityCheck"], true);
                    assert_eq!(security["executableVerified"], true);
                    if !contained {
                        assert!(!fixture.paths.data_root.join("sandbox-account.json").exists());
                        assert!(security["workspaceCapabilitySid"].is_null());
                    }
                }
            }
        }
    }

    #[test]
    fn windows_release_smoke_native_host_strict_identity() {
        let git = git_executable();
        let fixture = fixture("host-identity", &git, ContainmentMode::Host);
        let system_root = PathBuf::from(std::env::var_os("SystemRoot").expect("Windows SystemRoot"));
        let whoami = system_root.join("System32").join("whoami.exe").canonicalize()
            .expect("Windows native identity executable must exist");
        let mut host_whoami = std::process::Command::new(&whoami);
        crate::windows_spawn::mark_no_window(&mut host_whoami);
        let host = host_whoami.arg("/user").output().expect("query logged-in Windows identity");
        assert!(host.status.success(), "host whoami /user failed");
        let host_sid = String::from_utf8_lossy(&host.stdout).split_whitespace()
            .find(|token| token.starts_with("S-1-"))
            .expect("host whoami must reveal a concrete Windows SID")
            .to_ascii_lowercase();

        let output = execute(&fixture, &whoami, &["/user"], ContainmentMode::Host, Duration::from_secs(30));
        assert!(output.stdout.to_ascii_lowercase().contains(&host_sid),
            "uncontained Flint native program must execute as the real host user: {}", output.stdout);
    }

    #[test]
    fn windows_release_smoke_native_dedicated_strict_identity() {
        let git = git_executable();
        let fixture = fixture("dedicated-identity", &git, ContainmentMode::Contained);
        let system_root = PathBuf::from(std::env::var_os("SystemRoot").expect("Windows SystemRoot"));
        let whoami = system_root.join("System32").join("whoami.exe").canonicalize()
            .expect("Windows native identity executable must exist");
        let mut host_whoami = std::process::Command::new(&whoami);
        crate::windows_spawn::mark_no_window(&mut host_whoami);
        let host = host_whoami.arg("/user").output().expect("query logged-in Windows identity");
        assert!(host.status.success(), "host whoami /user failed");
        let sandbox_sid = crate::sandbox_account::load_sandbox_record(&fixture.paths.data_root)
            .expect("read mirrored sandbox account")
            .expect("sandbox record must exist")
            .account_sid;
        assert!(!String::from_utf8_lossy(&host.stdout).to_ascii_lowercase().contains(&sandbox_sid.to_ascii_lowercase()),
            "sandbox identity unexpectedly equals the logged-in host identity");

        let output = execute(&fixture, &whoami, &["/user"], ContainmentMode::Contained, Duration::from_secs(30));
        assert!(output.stdout.to_ascii_lowercase().contains(&sandbox_sid.to_ascii_lowercase()),
            "actual native target did not execute as the provisioned sandbox SID: {}", output.stdout);
    }

    #[test]
    fn windows_release_smoke_git_https_tls() {
        let git = git_executable();
        let fixture = fixture("git-tls", &git, ContainmentMode::Host);
        let output = execute(
            &fixture,
            &git,
            // Exercise production's process-local Git TLS configuration, which
            // selects OpenSSL without weakening certificate verification.
            &["ls-remote", "--exit-code", "origin", "HEAD"],
            ContainmentMode::Host,
            Duration::from_secs(60),
        );
        let (object_id, target) = output.stdout.trim().split_once('\t')
            .expect("real HTTPS remote must return an object ID and HEAD ref");
        assert_eq!(target, "HEAD", "Git remote must resolve the requested HEAD ref");
        assert!(matches!(object_id.len(), 40 | 64) && object_id.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "Git remote returned an invalid object ID: {object_id}");
    }

    // ---- Approved daemon lane (project language servers) -----------------
    //
    // A language server is a long-lived read-only observer. These tests prove
    // the lane keeps every launch guarantee (assignment proof, permit,
    // containment, executable pin, job object, cancellation, evidence) while
    // releasing the exclusive source-mutation lease at the process Started
    // seam, so two servers coexist and a source mutation proceeds.

    fn node_executable() -> PathBuf {
        let path_env = std::env::var_os("PATH").expect("Windows PATH");
        std::env::split_paths(&path_env)
            .map(|entry| entry.join("node.exe"))
            .filter(|path| path.is_file())
            .find_map(|path| path.canonicalize().ok())
            .expect("the daemon duplex test requires a real node.exe on PATH")
    }

    /// A stdin the test can feed after the child has started.
    struct DuplexInput {
        receiver: std::sync::mpsc::Receiver<Vec<u8>>,
        current: std::io::Cursor<Vec<u8>>,
    }

    impl std::io::Read for DuplexInput {
        fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
            if output.is_empty() {
                return Ok(0);
            }
            loop {
                let count = std::io::Read::read(&mut self.current, output)?;
                if count > 0 {
                    return Ok(count);
                }
                match self.receiver.recv() {
                    Ok(bytes) => self.current = std::io::Cursor::new(bytes),
                    Err(_) => return Ok(0),
                }
            }
        }
    }

    struct DaemonRun {
        started: std::sync::mpsc::Receiver<u32>,
        finished: std::sync::mpsc::Receiver<Result<crate::agent_subprocess::AgentSubprocessOutput, String>>,
        cancel: Arc<std::sync::atomic::AtomicBool>,
        stdout: Arc<Mutex<Vec<u8>>>,
        stdin: Option<std::sync::mpsc::Sender<Vec<u8>>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl DaemonRun {
        fn await_started(&self) -> u32 {
            self.started
                .recv_timeout(Duration::from_secs(30))
                .expect("approved daemon lane never proved real process creation")
        }

        fn write(&self, bytes: &[u8]) {
            self.stdin
                .as_ref()
                .expect("daemon stdin is open")
                .send(bytes.to_vec())
                .expect("daemon stdin closed");
        }

        fn wait_for_stdout(&self, needle: &[u8]) -> bool {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while std::time::Instant::now() < deadline {
                if self
                    .stdout
                    .lock()
                    .expect("daemon stdout")
                    .windows(needle.len())
                    .any(|window| window == needle)
                {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            false
        }

        fn await_finished(mut self) -> Result<crate::agent_subprocess::AgentSubprocessOutput, String> {
            // The subprocess runner joins its stdin-copy thread before it
            // publishes completion. Closing the test producer first makes an
            // already-exited daemon reach that terminal seam.
            self.stdin.take();
            let result = self
                .finished
                .recv_timeout(Duration::from_secs(60))
                .expect("approved daemon lane never reached terminal state");
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            result
        }

        fn shutdown(mut self) -> Result<crate::agent_subprocess::AgentSubprocessOutput, String> {
            self.cancel
                .store(true, std::sync::atomic::Ordering::Release);
            let _ = self.stdin.take();
            let result = self
                .finished
                .recv_timeout(Duration::from_secs(60))
                .expect("cancelled daemon lane never reached terminal state");
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            result
        }
    }

    fn daemon_authority() -> FlintWorkerExecutionAuthority {
        FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
            route: WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: "a".repeat(64),
            command_fingerprint: "b".repeat(64),
            background_handle: None,
            containment: ContainmentMode::Host,
        }
    }

    fn daemon_spec(fixture: &Fixture, program: &Path, args: &[&str]) -> flint_symbols::SymbolProcessSpec {
        flint_symbols::SymbolProcessSpec {
            executable: program.to_path_buf(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            working_directory: fixture.repo.clone(),
            environment: std::collections::BTreeMap::new(),
        }
    }

    fn approved_daemon(
        fixture: &Fixture,
        program: &Path,
        args: &[&str],
    ) -> crate::flint_lsp_host::daemon::ApprovedDaemonLaunch {
        let authority = daemon_authority();
        let binding = crate::flint_lsp_host::daemon::DaemonLaunchBinding::from_verified_spec(
            &fixture.repo,
            &daemon_spec(fixture, program, args),
        )
        .expect("bind the reviewed project and resolved server spec");
        crate::flint_lsp_host::daemon::DaemonLaunchGrant::register(
            &fixture.session,
            &authority,
            &binding,
        )
        .expect("register the broker decision for one daemon launch");
        let grant = crate::flint_lsp_host::daemon::DaemonLaunchGrant::claim(&fixture.session, &authority)
            .expect("claim the registered daemon launch decision");
        let purpose = crate::flint_lsp_host::daemon::DaemonPurpose::project_language_server(&fixture.repo)
            .expect("approve the project root");
        let mut pins = std::collections::BTreeMap::new();
        pins.insert(program.canonicalize().unwrap(), executable_sha256(program));
        let pin = crate::flint_lsp_host::daemon::InstalledExecutablePin::from_verified_pins(&pins, program)
            .expect("pin the verified server executable");
        crate::flint_lsp_host::daemon::ApprovedDaemonLaunch::approve(
            &pin,
            &daemon_spec(fixture, program, args),
            &purpose,
            grant,
        )
        .expect("approve the daemon launch")
    }

    fn start_daemon(fixture: &Fixture, program: &Path, args: &[&str]) -> DaemonRun {
        let approved = approved_daemon(fixture, program, args);
        let (started_send, started) = std::sync::mpsc::channel();
        let (finished_send, finished) = std::sync::mpsc::channel();
        let (stdin_send, stdin_receive) = std::sync::mpsc::channel();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stdout = Arc::new(Mutex::new(Vec::new()));
        let lifecycle: ProcessLifecycleSink = Arc::new(move |event| {
            if let ProcessLifecycleEvent::Started { pid } = event {
                let _ = started_send.send(pid);
            }
        });
        let sink_stdout = stdout.clone();
        let sink: crate::agent_subprocess::OutputSink = Arc::new(move |is_stdout: bool, bytes: &[u8]| {
            if is_stdout {
                if let Ok(mut buffer) = sink_stdout.lock() {
                    buffer.extend_from_slice(bytes);
                }
            }
        });
        let cancel_for_lane = cancel.clone();
        let paths = fixture.paths.clone();
        let session = fixture.session.clone();
        let thread = std::thread::spawn(move || {
            let check: crate::agent_subprocess::CancelCheck =
                Arc::new(move || cancel_for_lane.load(std::sync::atomic::Ordering::Acquire));
            let result = spawn_approved_daemon_program_with_lifecycle(
                &paths,
                &session,
                approved,
                Box::new(DuplexInput {
                    receiver: stdin_receive,
                    current: std::io::Cursor::new(Vec::new()),
                }),
                None,
                Some(check),
                Some(sink),
                Some(lifecycle),
            );
            let _ = finished_send.send(result);
        });
        DaemonRun {
            started,
            finished,
            cancel,
            stdout,
            stdin: Some(stdin_send),
            thread: Some(thread),
        }
    }

    fn mutation_domain(fixture: &Fixture) -> String {
        crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
            &fixture.paths,
            &fixture.session,
        )
        .expect("resolve the fixture mutation domain")
        .expect("the fixture has a workspace mutation domain")
    }

    #[test]
    fn two_approved_language_servers_run_concurrently_while_source_mutation_proceeds() {
        let git = git_executable();
        let fixture = fixture("daemon-duplex", &git, ContainmentMode::Host);
        let node = node_executable();
        let script = "process.stdin.pipe(process.stdout)";
        let first = start_daemon(&fixture, &node, &["-e", script]);
        let second = start_daemon(&fixture, &node, &["-e", script]);
        let first_pid = first.await_started();
        let second_pid = second.await_started();
        assert_ne!(
            first_pid, second_pid,
            "two language servers must be two distinct real processes"
        );

        // The ordinary source-mutation lease must be free while both servers run.
        let domain = mutation_domain(&fixture);
        let (lease_send, lease_receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_domain_with_cancel(
                &domain, None,
            );
            let _ = lease_send.send(lease.is_ok());
            drop(lease);
        });
        assert_eq!(
            lease_receive.recv_timeout(Duration::from_secs(20)),
            Ok(true),
            "a running language server must not hold the source-mutation lease"
        );

        // A normal tool source mutation proceeds while both servers are alive.
        let target = fixture.repo.join("daemon-mutation.txt");
        let payload = b"written while two language servers are running\n";
        std::fs::write(&target, payload).expect("source mutation must proceed");
        assert_eq!(std::fs::read(&target).unwrap(), payload);

        // Both servers are still live and still duplex.
        first.write(b"ping-one\n");
        second.write(b"ping-two\n");
        assert!(first.wait_for_stdout(b"ping-one\n"), "first server stopped answering");
        assert!(second.wait_for_stdout(b"ping-two\n"), "second server stopped answering");

        first.shutdown().expect("first server reached terminal state");
        second.shutdown().expect("second server reached terminal state");

        // Nothing is retained after the servers exit: the mutation lease is
        // immediately available again, so no slot leaks past the daemon.
        let domain = mutation_domain(&fixture);
        let lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_domain_with_cancel(
            &domain, None,
        );
        assert!(
            lease.is_ok(),
            "an exited language server must not retain the mutation lease"
        );
    }

    #[test]
    fn approved_daemon_lane_cancellation_terminates_the_server() {
        let git = git_executable();
        let fixture = fixture("daemon-cancel", &git, ContainmentMode::Host);
        let node = node_executable();
        let run = start_daemon(&fixture, &node, &["-e", "process.stdin.pipe(process.stdout)"]);
        assert!(run.await_started() > 0);
        let output = run.shutdown().expect("cancelled daemon still reports terminal state");
        assert!(
            output.exit_code.is_some(),
            "a cancelled language server must report an exit status"
        );
    }

    #[test]
    fn approved_daemon_lane_reports_early_exit_and_releases_the_lease() {
        let git = git_executable();
        let fixture = fixture("daemon-early-exit", &git, ContainmentMode::Host);
        let node = node_executable();
        let run = start_daemon(&fixture, &node, &["-e", "process.exit(3)"]);
        let output = run
            .await_finished()
            .expect("an early exit is a completed process, not a launch failure");
        assert_eq!(output.exit_code, Some(3), "early exit status must be reported");
        let domain = mutation_domain(&fixture);
        let lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_domain_with_cancel(
            &domain, None,
        );
        assert!(
            lease.is_ok(),
            "an exited language server must not leave the mutation lease held"
        );
    }

    #[test]
    fn supervisor_denies_a_language_server_without_a_broker_grant() {
        let git = git_executable();
        let fixture = fixture("daemon-supervisor-denied", &git, ContainmentMode::Host);
        let node = node_executable();
        let mut pins = std::collections::BTreeMap::new();
        pins.insert(node.canonicalize().unwrap(), executable_sha256(&node));
        // No trusted launch context is staged: a cold or restarted supervisor
        // has nothing to take and must refuse, never fall back to a cached or
        // synthetic fingerprint.
        let supervisor = crate::flint_lsp_host::CodeDwellerSymbolSupervisor {
            paths: fixture.paths.clone(),
            session_id: fixture.session.clone(),
            launch: Arc::new(Mutex::new(None)),
            executable_hashes: Arc::new(Mutex::new(pins)),
        };
        let spec = daemon_spec(&fixture, &node, &["-e", "process.stdin.pipe(process.stdout)"]);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build a test runtime");
        let result = runtime.block_on(async {
            use flint_symbols::SymbolProcessSupervisor;
            supervisor.spawn_language_server(&spec).await
        });
        let error = match result {
            Ok(_) => panic!("a language server without a broker grant must be refused"),
            Err(error) => error,
        };
        assert_eq!(error.code, flint_symbols::SymbolErrorCode::ToolsDisabled);
        assert!(
            error.message.contains("daemon_launch_denied"),
            "{}",
            error.message
        );
        assert!(
            error.message.contains("no current trusted launch context"),
            "a supervisor without a staged proof must refuse for that reason: {}",
            error.message
        );
    }
}
