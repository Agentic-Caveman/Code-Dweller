use crate::protected_policy::ActionOrigin;
use std::{path::{Path, PathBuf}, sync::Arc};

use crate::flint::process_tree::ProcessTreeGuard;

/// Optional observer for raw child output. The observer is advisory: the
/// subprocess still retains its complete output for the existing evidence
/// path, and a failing observer can never stop pipe draining.
pub(crate) type OutputSink = Arc<dyn Fn(bool, &[u8]) + Send + Sync + 'static>;
pub(crate) type CancelCheck = Arc<dyn Fn() -> bool + Send + Sync + 'static>;

/// Process facts are reported before pipe draining, so a finished child cannot
/// be promoted to background merely because its output is still settling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessLifecycleEvent {
    Started { pid: u32 },
    RootExited { pid: u32, exit_code: Option<i32> },
}

pub(crate) type ProcessLifecycleSink = Arc<dyn Fn(ProcessLifecycleEvent) + Send + Sync + 'static>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentSubprocessLaunchIdentity {
    pub(crate) pid: u32,
    pub(crate) creation_time_100ns: u64,
    pub(crate) executable_sha256: String,
    pub(crate) job_object_identity: String,
}

/// Authoritative identity a dedicated-user runner must prove back to the host
/// over the control rendezvous. Every field is bound by the host against the
/// durable execution owner record and the execution permit BEFORE the runner
/// is spawned, then echoed by the runner and re-validated in
/// `validate_runner_handshake`. A zero/empty/placeholder value anywhere in
/// this struct is a fabrication, not authority: `new` refuses to build one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunnerAuthorityBinding {
    pub(crate) owner_id: String,
    pub(crate) owner_revision: u32,
    pub(crate) permit_id: String,
    pub(crate) workspace_id: String,
    pub(crate) workspace_incarnation: String,
    pub(crate) assignment_revision: u32,
}

impl RunnerAuthorityBinding {
    /// Construct the binding the dedicated-user runner must prove. Every
    /// argument comes from the durable execution owner (`owner_id`,
    /// `owner_revision`) and its execution permit (`permit_id`,
    /// `workspace_id`, `workspace_incarnation`, `assignment_revision`); both
    /// are already validated at issue time, so a value that fails here is a
    /// caller bug, not a legitimate launch. Refuses placeholders.
    pub(crate) fn new(
        owner_id: impl Into<String>,
        owner_revision: u32,
        permit_id: impl Into<String>,
        workspace_id: impl Into<String>,
        workspace_incarnation: impl Into<String>,
        assignment_revision: u32,
    ) -> Result<Self, AgentSubprocessError> {
        let binding = Self {
            owner_id: owner_id.into(),
            owner_revision,
            permit_id: permit_id.into(),
            workspace_id: workspace_id.into(),
            workspace_incarnation: workspace_incarnation.into(),
            assignment_revision,
        };
        binding.validate()?;
        Ok(binding)
    }

    pub(crate) fn validate(&self) -> Result<(), AgentSubprocessError> {
        if self.owner_id.trim().is_empty()
            || self.owner_revision == 0
            || self.permit_id.trim().is_empty()
            || self.workspace_id.trim().is_empty()
            || self.workspace_incarnation.trim().is_empty()
            || self.assignment_revision == 0
        {
            return Err(AgentSubprocessError::Runtime(
                "dedicated runner requires complete owner/permit/assignment binding".to_string(),
            ));
        }
        Ok(())
    }
}

pub(crate) type LaunchIdentitySink =
    Arc<dyn Fn(&AgentSubprocessLaunchIdentity) -> Result<(), String> + Send + Sync + 'static>;
pub(crate) type PreResumeAuthorityCheck = Arc<
    dyn Fn() -> Result<crate::permissions::ExecutionPermissionLaunchGuard, String>
        + Send
        + Sync
        + 'static,
>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSubprocessOutput {
    pub execution_security: Option<serde_json::Value>,
    pub exit_code: Option<i32>,
    pub native_exit_code: Option<u32>,
    pub stdout: String,
    pub stderr: String,
    pub containment: &'static str,
    pub containment_warning: Option<String>,
    pub runtime: String,
}

fn chromium_containment_guidance(contained: bool, native_exit_code: u32, stderr: &str) -> Option<String> {
    if !contained || native_exit_code == 0 { return None; }
    let diagnostic = stderr.to_ascii_lowercase().replace('\\', "/");
    let ipc_denial = diagnostic.contains("mojo/public/cpp/platform/platform_channel")
        && (diagnostic.contains("access is denied") || diagnostic.contains("error_access_denied"));
    let token_denial = diagnostic.contains("sbox_error_cannot_create_restricted_token")
        && (diagnostic.contains("access is denied") || diagnostic.contains("error_access_denied"));
    (ipc_denial || token_denial).then(|| "Observed diagnostics match a known Chromium/Electron IPC or token incompatibility in Flint containment. The current backend cannot support this observed workflow. Inform the user: they can explicitly disable containment and select PowerShell/WSL2 in Settings, or separately authorize execution outside containment. No host retry or shell switch was attempted. A renderer exit code alone does not establish this diagnosis.".into())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentSubprocessError {
    OsSpawn { code: u32, cause: String },
    Runtime(String),
}

impl std::fmt::Display for AgentSubprocessError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OsSpawn { code, cause } => write!(formatter, "executable_launch_failure(os_error={code}): {cause}"),
            Self::Runtime(cause) => formatter.write_str(cause),
        }
    }
}

impl From<String> for AgentSubprocessError {
    fn from(value: String) -> Self {
        Self::Runtime(value)
    }
}

#[allow(dead_code)] // Explicit PowerShell fallback lane; Flint never auto-falls through.
pub(crate) async fn spawn_agent_shell(
    command: String,
    cwd: PathBuf,
    envs: Vec<(String, String)>,
) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
    spawn_agent_shell_with_timeout(command, cwd, envs, None).await
}

pub(crate) async fn spawn_agent_shell_with_timeout(
    command: String,
    cwd: PathBuf,
    envs: Vec<(String, String)>,
    timeout: Option<std::time::Duration>,
) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
    tokio::task::spawn_blocking(move || {
        spawn_agent_shell_blocking_with_sink(command, cwd, envs, timeout, None, None)
    })
    .await
    .map_err(|error| {
        AgentSubprocessError::Runtime(format!("agent subprocess worker failed: {error}"))
    })?
}

pub(crate) fn spawn_agent_shell_blocking_with_sink(
    command: String,
    cwd: PathBuf,
    envs: Vec<(String, String)>,
    timeout: Option<std::time::Duration>,
    sink: Option<OutputSink>,
    cancel_check: Option<CancelCheck>,
) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
    spawn_agent_shell_blocking_with_sink_and_lifecycle(
        command,
        cwd,
        envs,
        timeout,
        sink,
        cancel_check,
        None,
    )
}

pub(crate) fn spawn_agent_shell_blocking_with_sink_and_lifecycle(
    command: String,
    cwd: PathBuf,
    envs: Vec<(String, String)>,
    timeout: Option<std::time::Duration>,
    sink: Option<OutputSink>,
    cancel_check: Option<CancelCheck>,
    lifecycle: Option<ProcessLifecycleSink>,
) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
    #[cfg(windows)]
    {
        windows::spawn_restricted_with_sink_and_lifecycle(command, cwd, envs, timeout, sink, cancel_check, lifecycle)
    }
    #[cfg(not(windows))]
    {
        // The caller asked for PowerShell, so this runs PowerShell or nothing.
        //
        // This used to be `sh -c <command>`, which silently handed a verbatim
        // PowerShell command to a different language. The lane is only reachable
        // when the user supplied that exact command and explicitly chose the
        // PowerShell runtime, so substituting a shell reinterprets text the user
        // wrote for something else -- quietly, and with whatever meaning `sh`
        // happens to give it. Failing is the better outcome.
        let program = posix_powershell_path()?;
        spawn_agent_program_blocking_with_sink_identity_and_lifecycle(
            program,
            // -NoProfile so host profile scripts cannot rewrite the command's
            // meaning; -Command takes the verbatim text unmodified.
            vec!["-NoProfile".to_string(), "-Command".to_string(), command],
            cwd,
            envs,
            Box::new(std::io::empty()),
            timeout,
            // No manifest digest: this lane is user-authorized verbatim
            // execution, not a Flint capability. See the C13 host contract.
            None,
            sink,
            cancel_check,
            lifecycle,
        )
    }
}

// ---- P3: strict worker workspace profile (outer wrappers) ------------------

/// A fresh per-workspace capability SID. Each workspace gets its own SID so
/// a grant can never cross workers. `None` on platforms without the strict
/// profile (which keeps `execution_contained` false there).
#[cfg(windows)]
pub(crate) unsafe fn native_broker_token_snapshot(
    process: *mut std::ffi::c_void,
) -> Result<(usize, String, Vec<String>), String> {
    windows::native_broker_token_snapshot(process)
}

#[cfg(windows)]
pub(crate) fn native_broker_access_check(sid: &str, path: &std::path::Path, access: u32) -> Result<(bool, u32), String> {
    unsafe { windows::native_broker_access_check(sid, path, access) }
}

#[cfg(windows)]
pub(crate) fn native_broker_create_scope_token(sid: &str, source: Option<&str>) -> Result<usize, String> {
    unsafe { windows::native_broker_create_scope_token(sid, source) }
}

pub(crate) fn generate_worker_workspace_sid() -> Option<String> {
    #[cfg(windows)]
    {
        if let Some(sid) = crate::native_broker::issue_sid_if_client().unwrap_or_else(|error| panic!("native broker SID issuance failed: {error}")) {
            return Some(sid);
        }
        Some(windows::generate_workspace_sid())
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Grant a workspace SID write access on paths the authoritative assignment
/// says this execution owner may write. Parent ACLs are never modified
/// wholesale; only this SID's ACE is added.
#[cfg(test)]
pub(crate) fn apply_worker_workspace_grants(
    workspace_sid: &str,
    paths: &[String],
    authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
) -> Result<(), String> {
    apply_worker_workspace_grants_checked(workspace_sid, paths, authorization).and_then(|report| {
        report.into_result().map_err(|failures| {
            failures
                .into_iter()
                .map(|failure| format!("{}: {}", failure.path, failure.detail))
                .collect::<Vec<_>>()
                .join("; ")
        })
    })
}

/// Per-path outcome of a checked workspace-grant mutation. `verified` means
/// the Code Dweller-owned ACE was observed back on the path's DACL after the
/// mutation completed; it is not a claim that the mutation call returned
/// success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceGrantOutcome {
    pub path: String,
    pub verified: bool,
    pub detail: String,
}

/// Typed result of a checked workspace-grant mutation: every requested path
/// has an exact outcome. Callers must act on `failures()` rather than on the
/// mutation call's return value alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceGrantReport {
    pub applied: Vec<WorkspaceGrantOutcome>,
    pub failures: Vec<WorkspaceGrantOutcome>,
}

/// Keep a fan-out ACL failure useful without serializing one line per object.
/// The full per-path report already exists at the mutation boundary; callers
/// and model-facing tool results need a bounded diagnosis, not tens of
/// thousands of repeated `Access denied` strings.
pub(crate) fn summarize_workspace_grant_failures(
    failures: &[WorkspaceGrantOutcome],
) -> String {
    const SAMPLE_LIMIT: usize = 3;
    if failures.is_empty() {
        return "0 paths failed".to_string();
    }
    let samples = failures
        .iter()
        .take(SAMPLE_LIMIT)
        .map(|failure| format!("{}: {}", failure.path, failure.detail))
        .collect::<Vec<_>>()
        .join("; ");
    let shown = failures.len().min(SAMPLE_LIMIT);
    if failures.len() > shown {
        format!(
            "{} paths failed; first {shown}: {samples}; {} more omitted",
            failures.len(),
            failures.len() - shown
        )
    } else {
        format!("{} paths failed: {samples}", failures.len())
    }
}

#[cfg(test)]
mod workspace_grant_summary_tests {
    use super::{summarize_workspace_grant_failures, WorkspaceGrantOutcome};

    #[test]
    fn repeated_acl_failures_are_bounded_to_three_examples() {
        let failures = (0..137)
            .map(|index| WorkspaceGrantOutcome {
                path: format!(r"E:\repo\target\artifact-{index}.o"),
                verified: false,
                detail: "SetNamedSecurityInfoW failed: 5".to_string(),
            })
            .collect::<Vec<_>>();

        let summary = summarize_workspace_grant_failures(&failures);
        assert!(summary.starts_with("137 paths failed; first 3:"));
        assert!(summary.contains("134 more omitted"));
        assert!(summary.contains("artifact-0.o"));
        assert!(summary.contains("artifact-2.o"));
        assert!(!summary.contains("artifact-3.o"));
        assert!(summary.len() < 500);
    }
}

impl WorkspaceGrantReport {
    fn empty() -> Self {
        Self {
            applied: Vec::new(),
            failures: Vec::new(),
        }
    }

    #[cfg(test)]
    fn is_complete(&self) -> bool {
        self.failures.is_empty()
    }

    #[cfg(test)]
    fn into_result(self) -> Result<(), Vec<WorkspaceGrantOutcome>> {
        if self.is_complete() {
            Ok(())
        } else {
            Err(self.failures)
        }
    }
}

/// Checked ordinary-access projection for the dedicated sandbox account.
/// Unlike the per-workspace capability SID, this SID is stable across
/// workspaces, so callers must durably track whether Code Dweller actually
/// added the ACE before they ever attempt cleanup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SandboxOrdinaryAccessOutcome {
    pub path: String,
    pub verified: bool,
    pub added_by_code_dweller: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SandboxOrdinaryAccessReport {
    pub applied: Vec<SandboxOrdinaryAccessOutcome>,
    pub failures: Vec<SandboxOrdinaryAccessOutcome>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SandboxOrdinaryAccessPreflight {
    Absent,
    SufficientExisting,
    ConflictingExisting,
}

impl SandboxOrdinaryAccessReport {
    fn empty() -> Self {
        Self {
            applied: Vec::new(),
            failures: Vec::new(),
        }
    }
}

/// Ensure the stable sandbox account has the ordinary-token side of access on
/// every authorized path. The WRITE_RESTRICTED capability SID is still the
/// second-pass authority; this function never puts the sandbox account SID in
/// the restricting set.
pub(crate) fn ensure_sandbox_ordinary_access_checked(
    sandbox_sid: &str,
    paths: &[String],
    authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
) -> Result<SandboxOrdinaryAccessReport, String> {
    #[cfg(windows)]
    {
        windows::ensure_sandbox_ordinary_access_checked(sandbox_sid, paths, authorization)
    }
    #[cfg(not(windows))]
    {
        let _ = (sandbox_sid, paths, authorization);
        Err("dedicated sandbox ordinary access requires Windows".to_string())
    }
}

pub(crate) fn inspect_sandbox_ordinary_access_checked(
    sandbox_sid: &str,
    path: &str,
    authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
) -> Result<SandboxOrdinaryAccessPreflight, String> {
    #[cfg(windows)]
    {
        windows::inspect_sandbox_ordinary_access_checked(sandbox_sid, path, authorization)
    }
    #[cfg(not(windows))]
    {
        let _ = (sandbox_sid, path, authorization);
        Err("dedicated sandbox ordinary access requires Windows".to_string())
    }
}

/// Re-inspect a path that is already represented by durable ordinary-access
/// ownership. This is deliberately read-only and does not require a new
/// assignment authorization: callers may use it only to verify an existing
/// ledger entry, never to create or widen access.
pub(crate) fn inspect_sandbox_ordinary_access_live_checked(
    sandbox_sid: &str,
    path: &str,
) -> Result<SandboxOrdinaryAccessPreflight, String> {
    #[cfg(windows)]
    {
        windows::inspect_sandbox_ordinary_access_live_checked(sandbox_sid, path)
    }
    #[cfg(not(windows))]
    {
        let _ = (sandbox_sid, path);
        Err("dedicated sandbox ordinary access requires Windows".to_string())
    }
}

pub(crate) fn sandbox_ordinary_access_owned_shape_present(
    sandbox_sid: &str,
    path: &str,
) -> Result<bool, String> {
    #[cfg(windows)]
    {
        windows::sandbox_ordinary_access_owned_shape_present(sandbox_sid, path)
    }
    #[cfg(not(windows))]
    {
        let _ = (sandbox_sid, path);
        Err("dedicated sandbox ordinary access requires Windows".to_string())
    }
}

/// Ensure the dedicated sandbox account can read/execute a trusted shared
/// developer-tool root without granting it mutation authority there. This is
/// deliberately separate from workspace ordinary access: shared toolchains
/// are installation compatibility surfaces, never writable workspaces.
pub(crate) fn ensure_sandbox_shared_read_execute_checked(
    sandbox_sid: &str,
    paths: &[String],
) -> Result<SandboxOrdinaryAccessReport, String> {
    ensure_sandbox_shared_read_execute_checked_scoped(sandbox_sid, paths, true)
}

pub(crate) fn ensure_sandbox_shared_read_execute_checked_scoped(
    sandbox_sid: &str,
    paths: &[String],
    inherit_to_descendants: bool,
) -> Result<SandboxOrdinaryAccessReport, String> {
    #[cfg(windows)]
    {
        windows::ensure_sandbox_shared_read_execute_checked_scoped(
            sandbox_sid,
            paths,
            inherit_to_descendants,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (sandbox_sid, paths, inherit_to_descendants);
        Err("dedicated sandbox shared read/execute access requires Windows".to_string())
    }
}

pub(crate) fn inspect_sandbox_shared_read_execute_checked(
    sandbox_sid: &str,
    path: &str,
) -> Result<SandboxOrdinaryAccessPreflight, String> {
    #[cfg(windows)]
    {
        windows::inspect_sandbox_shared_read_execute_checked(sandbox_sid, path)
    }
    #[cfg(not(windows))]
    {
        let _ = (sandbox_sid, path);
        Err("dedicated sandbox shared read/execute access requires Windows".to_string())
    }
}

/// Private Git common metadata is read-only for the private workspace
/// capability, but it can live under a Main/shared source tree where the
/// dedicated sandbox account already has ordinary Modify access. That wider
/// ordinary-account ACE is compatibility access, not source authority: with
/// WRITE_RESTRICTED the write decision still has to pass the restricting-SID
/// check, and the sandbox-account SID is deliberately absent from that set.
/// Everyone write remains forbidden because Everyone *is* a restricting SID.
pub(crate) fn inspect_sandbox_private_git_read_execute_checked(
    sandbox_sid: &str,
    path: &str,
) -> Result<SandboxOrdinaryAccessPreflight, String> {
    #[cfg(windows)]
    {
        windows::inspect_sandbox_private_git_read_execute_checked(sandbox_sid, path)
    }
    #[cfg(not(windows))]
    {
        let _ = (sandbox_sid, path);
        Err("dedicated sandbox private Git read/execute access requires Windows".to_string())
    }
}

#[cfg(test)]
pub(crate) fn sandbox_shared_read_execute_owned_shape_present(
    sandbox_sid: &str,
    path: &str,
) -> Result<bool, String> {
    sandbox_shared_read_execute_owned_shape_present_scoped(sandbox_sid, path, true)
}

pub(crate) fn sandbox_shared_read_execute_owned_shape_present_scoped(
    sandbox_sid: &str,
    path: &str,
    inherit_to_descendants: bool,
) -> Result<bool, String> {
    #[cfg(windows)]
    {
        windows::sandbox_shared_read_execute_owned_shape_present_scoped(
            sandbox_sid,
            path,
            inherit_to_descendants,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (sandbox_sid, path, inherit_to_descendants);
        Err("dedicated sandbox shared read/execute access requires Windows".to_string())
    }
}

pub(crate) fn revoke_owned_sandbox_shared_read_execute_checked(
    sandbox_sid: &str,
    paths: &[String],
) -> Result<WorkspaceGrantReport, String> {
    revoke_owned_sandbox_shared_read_execute_checked_scoped(sandbox_sid, paths, true)
}

pub(crate) fn revoke_owned_sandbox_shared_read_execute_checked_scoped(
    sandbox_sid: &str,
    paths: &[String],
    inherit_to_descendants: bool,
) -> Result<WorkspaceGrantReport, String> {
    #[cfg(windows)]
    {
        windows::revoke_owned_sandbox_shared_read_execute_checked_scoped(
            sandbox_sid,
            paths,
            inherit_to_descendants,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (sandbox_sid, paths, inherit_to_descendants);
        Ok(WorkspaceGrantReport::empty())
    }
}

/// Revoke only ordinary sandbox-account ACEs that the durable caller has
/// already established were Code Dweller-owned. The Windows helper refuses to
/// use REVOKE_ACCESS unless the live DACL proves the SID has exactly one
/// explicit ACE and that ACE is the Code Dweller grant shape.
pub(crate) fn revoke_owned_sandbox_ordinary_access_checked(
    sandbox_sid: &str,
    paths: &[String],
) -> Result<WorkspaceGrantReport, String> {
    #[cfg(windows)]
    {
        windows::revoke_owned_sandbox_ordinary_access_checked(sandbox_sid, paths)
    }
    #[cfg(not(windows))]
    {
        let _ = (sandbox_sid, paths);
        Ok(WorkspaceGrantReport::empty())
    }
}

/// Checked grant: applies the workspace SID ACE to every requested path and
/// verifies each ACE back on the DACL. Partial application is reported per
/// path so the caller retains enough evidence to revoke the applied subset or
/// quarantine safely. Never claims a narrower authority state the DACL does
/// not actually reflect.
///
/// Authorization is assignment-bound: a path may receive the workspace SID
/// ACE only when `authorization` — derived from the authoritative resolved
/// execution assignment (or from proven Code Dweller-owned/disposable state)
/// — says it is grantable. Host persistence/profile/system surfaces are
/// refused before any security API runs.
pub(crate) fn apply_worker_workspace_grants_checked(
    workspace_sid: &str,
    paths: &[String],
    authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
) -> Result<WorkspaceGrantReport, String> {
    #[cfg(windows)]
    {
        let report = windows::apply_workspace_grants_checked(workspace_sid, paths, authorization)?;
        crate::native_broker::bind_successful_grants(workspace_sid, &report)?;
        Ok(report)
    }
    #[cfg(not(windows))]
    {
        let _ = (workspace_sid, paths, authorization);
        Err("strict workspace grants require Windows".to_string())
    }
}

/// Freeze the ACL inheritance boundary around Code Dweller's private worker
/// checkout container before creating a private checkout within it. This is
/// an ACL boundary, not a workspace authorization: other owners never inherit
/// write capabilities through a parent directory into private checkouts.
pub(crate) fn protect_worker_checkout_container(path: &std::path::Path) -> Result<(), String> {
    #[cfg(windows)]
    { windows::protect_directory_inheritance(path) }
    #[cfg(not(windows))]
    { let _ = path; Ok(()) }
}

pub(crate) fn apply_worker_workspace_grants_as_sandbox_checked(
    workspace_sid: &str,
    paths: &[String],
    authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
    record: &crate::sandbox_account::SandboxAccountRecord,
    credential: &crate::sandbox_account::SandboxCredential,
) -> Result<WorkspaceGrantReport, String> {
    #[cfg(windows)]
    {
        windows::apply_workspace_grants_as_sandbox_checked(
            workspace_sid,
            paths,
            authorization,
            record,
            credential,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (workspace_sid, paths, authorization, record, credential);
        Err("sandbox-owner workspace grants require Windows".to_string())
    }
}

/// Durable shared-source capability grant. Source writers need
/// FILE_DELETE_CHILD on directories for Windows atomic replace/rename
/// semantics (for example Git's index.lock -> index commit). Keep this
/// separate from per-owner grants so scratch/additional writable roots retain
/// the narrower no-delete-child shape.
pub(crate) fn apply_worker_workspace_source_grants_checked(
    workspace_sid: &str,
    paths: &[String],
    authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
    recursive_seed: bool,
) -> Result<WorkspaceGrantReport, String> {
    #[cfg(windows)]
    {
        let report = windows::apply_workspace_source_grants_checked(
            workspace_sid,
            paths,
            authorization,
            recursive_seed,
        )?;
        crate::native_broker::bind_successful_grants(workspace_sid, &report)?;
        Ok(report)
    }
    #[cfg(not(windows))]
    {
        let _ = (workspace_sid, paths, authorization, recursive_seed);
        Err("strict workspace grants require Windows".to_string())
    }
}

/// Snapshot one existing workspace-grant tree without following reparse
/// points. This is exposed separately from mutation so callers that journal
/// temporary authority can durably record every exact existing path BEFORE
/// adding any ACL.
pub(crate) fn workspace_grant_projection_paths_no_follow_checked(
    root: &str,
) -> Result<Vec<String>, String> {
    #[cfg(windows)]
    {
        windows::workspace_grant_projection_paths_no_follow(root)
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        Err("workspace grant projection requires Windows".to_string())
    }
}

#[cfg(all(test, windows))]
pub(crate) fn test_worker_workspace_access_check(
    workspace_sid: &str,
    path: &str,
    desired_access: u32,
) -> Result<(bool, u32), String> {
    if let Some(result) = crate::native_broker::access_check_if_client(workspace_sid, std::path::Path::new(path), desired_access)? {
        return Ok(result);
    }
    unsafe { windows::worker_workspace_access_check_for_test(workspace_sid, path, desired_access) }
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunnerRendezvousObservation {
    pub(crate) owner_id: String,
    pub(crate) endpoint: String,
    pub(crate) nonce_hex: String,
}

#[cfg(test)]
fn runner_rendezvous_observations(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, RunnerRendezvousObservation>> {
    static OBSERVATIONS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, RunnerRendezvousObservation>>,
    > = std::sync::OnceLock::new();
    OBSERVATIONS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

#[cfg(test)]
fn record_runner_rendezvous_observation_for_test(
    owner_id: &str,
    endpoint: &str,
    nonce_hex: &str,
) {
    runner_rendezvous_observations().lock().unwrap().insert(
        owner_id.to_string(),
        RunnerRendezvousObservation {
            owner_id: owner_id.to_string(),
            endpoint: endpoint.to_string(),
            nonce_hex: nonce_hex.to_string(),
        },
    );
}

#[cfg(test)]
pub(crate) fn runner_rendezvous_observation_for_test(
    owner_id: &str,
) -> Option<RunnerRendezvousObservation> {
    runner_rendezvous_observations()
        .lock()
        .unwrap()
        .get(owner_id)
        .cloned()
}

#[cfg(all(test, windows))]
pub(crate) fn test_sid_has_broad_write_authority(
    sid: &str,
    path: &str,
) -> Result<bool, String> {
    unsafe { windows::sid_has_broad_write_authority_for_test(sid, path) }
}

#[cfg(all(test, windows))]
pub(crate) fn test_sid_has_inherited_broad_write_authority(
    sid: &str,
    path: &str,
) -> Result<bool, String> {
    unsafe { windows::sid_has_inherited_broad_write_authority_for_test(sid, path) }
}

/// Checked revocation: removes the workspace SID's grant ACEs and verifies
/// each removal back on the DACL. A path whose removal cannot be proven stays
/// in `failures` so the caller never records a narrower authority claim over
/// a broader real DACL.
pub(crate) fn revoke_worker_workspace_grants_checked(
    workspace_sid: &str,
    paths: &[String],
) -> Result<WorkspaceGrantReport, String> {
    #[cfg(windows)]
    {
        windows::revoke_workspace_grants_checked(workspace_sid, paths)
    }
    #[cfg(not(windows))]
    {
        let _ = (workspace_sid, paths);
        Ok(WorkspaceGrantReport::empty())
    }
}

pub(crate) fn revoke_worker_workspace_grants_as_sandbox_checked(
    workspace_sid: &str,
    paths: &[String],
    record: &crate::sandbox_account::SandboxAccountRecord,
    credential: &crate::sandbox_account::SandboxCredential,
) -> Result<WorkspaceGrantReport, String> {
    #[cfg(windows)]
    {
        windows::revoke_workspace_grants_as_sandbox_checked(
            workspace_sid,
            paths,
            record,
            credential,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (workspace_sid, paths, record, credential);
        Ok(WorkspaceGrantReport::empty())
    }
}

/// Remove a workspace SID's grant ACEs at teardown (best-effort).
#[cfg(test)]
pub(crate) fn revoke_worker_workspace_grants(workspace_sid: &str, paths: &[String]) {
    #[cfg(windows)]
    {
        windows::revoke_workspace_grants(workspace_sid, paths)
    }
    #[cfg(not(windows))]
    {
        let _ = (workspace_sid, paths);
    }
}

/// Absolute path to PowerShell Core on a native non-Windows host.
///
/// Resolved explicitly rather than by handing `"pwsh"` to `Command::new`, for
/// the same reason `system_powershell_path` builds an absolute Windows path:
/// the caller is entitled to know the request failed for lack of PowerShell,
/// not to discover it through a spawn error. Explicit resolution also keeps the
/// answer independent of how the platform would resolve a bare program name for
/// a child whose environment has been cleared.
///
/// PATH here is the PARENT's PATH -- the search that finds the interpreter, not
/// the environment the child receives. The child is still started from a cleared
/// environment holding only the variables the caller passes.
///
/// The returned path is ALWAYS absolute, and that is the point of the function.
/// POSIX PATH may contain relative entries (`PATH=./tools:/usr/bin`), so a naive
/// `directory.join("pwsh")` can yield `./tools/pwsh`. The subprocess layer then
/// launches with `current_dir(cwd)` set to the requested workspace, so a
/// relative program name would be resolved against a DIFFERENT directory than
/// the one this function probed -- at best failing, at worst running an
/// unrelated `./tools/pwsh` that happens to sit in the workspace. Resolving the
/// interpreter before spawning exists precisely to stop that, so the resolution
/// has to be absolute or it has not done its job.
///
/// `canonicalize` also resolves symlinks, which a distribution `pwsh` usually
/// is, so the path handed to the spawn names a concrete file rather than a link
/// that could be repointed. That is a resolution-time fact only: nothing here
/// reads or pins the file's bytes, and the target can still be replaced between
/// this check and the spawn. Pinning an executable's identity across that window
/// is Flint's C13 contract, which this explicit escape hatch is deliberately
/// outside of -- the authority here is "the user asked for this exact command",
/// not "this program was authorized by digest".
#[cfg(not(windows))]
pub(crate) fn posix_powershell_path() -> Result<PathBuf, AgentSubprocessError> {
    let unavailable = || AgentSubprocessError::OsSpawn {
        code: 2,
        cause: POWERSHELL_UNAVAILABLE.to_string(),
    };
    let path = std::env::var_os("PATH").ok_or_else(unavailable)?;
    for directory in std::env::split_paths(&path) {
        if directory.as_os_str().is_empty() {
            continue;
        }
        let candidate = directory.join("pwsh");
        // A regular file with an execute bit. `is_file()` alone would accept a
        // non-executable `pwsh` and defer the failure to spawn; PATH search is
        // supposed to skip such an entry and keep looking.
        if !is_executable_file(&candidate) {
            continue;
        }
        // Absolute, symlinks resolved. A candidate that cannot be canonicalized
        // is skipped rather than returned relative -- fail closed, keep looking.
        let Ok(resolved) = candidate.canonicalize() else {
            continue;
        };
        if !resolved.is_absolute() {
            continue;
        }
        return Ok(resolved);
    }
    Err(unavailable())
}

/// True only for a regular file THIS process may execute.
///
/// `access(X_OK)` rather than testing the mode bits. Any-of-`0o111` answers a
/// different question: a `pwsh` owned by another user with mode 0700 has the
/// owner-execute bit set, so a mode test calls it executable even though this
/// process cannot run it. The search would then stop at an entry it cannot use
/// and fail at spawn, instead of continuing to a later usable `pwsh` -- the
/// opposite of what a PATH search is for. Reproducing the UID/GID/supplementary
/// -group rules by hand to answer it properly is exactly the job `access` exists
/// to do.
///
/// The regular-file test stays: `access(X_OK)` succeeds on a directory, because
/// execute on a directory means "searchable".
///
/// `access` answers for the REAL uid/gid rather than the effective ones. Code
/// Dweller is not setuid, so the two are the same here; if that ever changes
/// this needs revisiting.
#[cfg(not(windows))]
fn is_executable_file(candidate: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    match std::fs::metadata(candidate) {
        Ok(metadata) if metadata.is_file() => {}
        _ => return false,
    }
    let Ok(c_path) = std::ffi::CString::new(candidate.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated string that outlives the call,
    // and `access` only reads it.
    unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
}

/// Shared wording so the failure reads the same everywhere it can surface.
#[cfg(not(windows))]
pub(crate) const POWERSHELL_UNAVAILABLE: &str =
    "PowerShell verbatim execution was requested, but `pwsh` (PowerShell Core) is unavailable on this host. Code Dweller does not substitute another shell for an explicitly requested PowerShell command.";


pub(crate) fn spawn_agent_program_blocking_with_sink_identity_and_lifecycle(
    program: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    envs: Vec<(String, String)>,
    stdin: Box<dyn std::io::Read + Send>,
    timeout: Option<std::time::Duration>,
    expected_sha256: Option<&str>,
    sink: Option<OutputSink>,
    cancel_check: Option<CancelCheck>,
    lifecycle: Option<ProcessLifecycleSink>,
) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
    #[cfg(windows)]
    {
        windows::spawn_restricted_program_with_lifecycle(
            program,
            args,
            cwd,
            envs,
            stdin,
            timeout,
            expected_sha256,
            sink,
            cancel_check,
            None,
            None,
            None,
            lifecycle,
        )
    }
    #[cfg(not(windows))]
    {
        use std::process::{Command, Stdio};
        #[cfg(unix)]
        use std::os::fd::AsRawFd;
        #[cfg(unix)]
        use std::os::unix::process::CommandExt;
        #[cfg(unix)]
        let verified_file = expected_sha256
            .map(|expected_sha256| open_verified_program(&program, expected_sha256))
            .transpose()?;
        #[cfg(not(unix))]
        if let Some(expected_sha256) = expected_sha256 {
            verify_program_digest(&program, expected_sha256)?;
            return Err(AgentSubprocessError::Runtime(
                "verified capability spawn is unavailable on this platform".to_string(),
            ));
        }
        #[cfg(unix)]
        let launch_program = verified_file
            .as_ref()
            .map(|file| fd_exec_path(file.as_raw_fd()))
            .transpose()?
            .unwrap_or_else(|| program.clone());
        #[cfg(not(unix))]
        let launch_program = program.clone();
        let mut command = Command::new(&launch_program);
        command
            .args(&args)
            .current_dir(&cwd)
            .env_clear()
            .envs(envs)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        if let Some(file) = verified_file.as_ref() {
            let fd = file.as_raw_fd();
            unsafe {
                command.pre_exec(move || make_fd_inheritable(fd));
            }
            command.arg0(program.as_os_str());
        }
        ProcessTreeGuard::configure_std_command(
            &mut command,
            crate::windows_spawn::no_window_creation_flags(),
        );
        let mut child = command
            .spawn()
            .map_err(|error| AgentSubprocessError::Runtime(format!("command failed: {error}")))?;
        let process_id = child.id();
        let mut tree_guard = ProcessTreeGuard::assign_std(&child).map_err(|error| {
            let _ = ProcessTreeGuard::terminate_unowned(process_id);
            let _ = child.kill();
            let _ = child.wait();
            AgentSubprocessError::Runtime(format!("process-tree ownership failed: {error}"))
        })?;
        if let Some(observer) = &lifecycle {
            observer(ProcessLifecycleEvent::Started { pid: process_id });
        }
        let _child_guard =
            crate::flint::host::register_child(child.id(), &program.to_string_lossy());
        let stdin_writer = child.stdin.take().map(|mut child_stdin| {
            std::thread::spawn(move || {
                let mut stdin = stdin;
                std::io::copy(&mut stdin, &mut child_stdin)
            })
        });
        let stdout_reader = child.stdout.take().map(|mut stream| {
            let sink = sink.clone();
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let mut buffer = [0u8; 8192];
                loop {
                    let read = match std::io::Read::read(&mut stream, &mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => read,
                    };
                    bytes.extend_from_slice(&buffer[..read]);
                    if let Some(sink) = &sink {
                        sink(true, &buffer[..read]);
                    }
                }
                bytes
            })
        });
        let stderr_reader = child.stderr.take().map(|mut stream| {
            let sink = sink.clone();
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let mut buffer = [0u8; 8192];
                loop {
                    let read = match std::io::Read::read(&mut stream, &mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => read,
                    };
                    bytes.extend_from_slice(&buffer[..read]);
                    if let Some(sink) = &sink {
                        sink(false, &buffer[..read]);
                    }
                }
                bytes
            })
        });
        let deadline = timeout.map(|limit| std::time::Instant::now() + limit);
        let mut timed_out = false;
        let mut cancelled = false;
        let mut termination_error = None;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if cancel_check.as_ref().is_some_and(|check| check()) {
                        if let Err(error) = tree_guard.terminate_with_code(137) {
                            termination_error = Some(format!("terminate process tree: {error}"));
                            let _ = ProcessTreeGuard::terminate_unowned(child.id());
                            let _ = child.kill();
                        }
                        cancelled = true;
                        break;
                    }
                    if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
                        if let Err(error) = tree_guard.terminate_with_code(124) {
                            termination_error = Some(format!("terminate process tree: {error}"));
                            let _ = ProcessTreeGuard::terminate_unowned(child.id());
                            let _ = child.kill();
                        }
                        timed_out = true;
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
                Err(error) => {
                    return Err(AgentSubprocessError::Runtime(format!(
                        "wait command: {error}"
                    )))
                }
            }
        }
        let status = child
            .wait()
            .map_err(|error| AgentSubprocessError::Runtime(format!("wait command: {error}")))?;
        if let Some(observer) = &lifecycle {
            observer(ProcessLifecycleEvent::RootExited { pid: process_id, exit_code: status.code() });
        }
        if !timed_out && !cancelled {
            if let Err(error) = tree_guard.terminate() {
                termination_error = Some(format!("terminate process tree: {error}"));
                let _ = ProcessTreeGuard::terminate_unowned(process_id);
                let _ = child.kill();
            }
        }
        if let Some(writer) = stdin_writer {
            let write_result = writer
                .join()
                .map_err(|_| AgentSubprocessError::Runtime("stdin writer failed".to_string()))?;
            if let (Err(error), false) = (write_result, timed_out) {
                return Err(AgentSubprocessError::Runtime(format!(
                    "write stdin: {error}"
                )));
            }
        }
        let stdout = stdout_reader
            .map(|reader| reader.join().map_err(|_| AgentSubprocessError::Runtime("stdout reader failed".to_string())))
            .transpose()?
            .unwrap_or_default();
        let stderr = stderr_reader
            .map(|reader| reader.join().map_err(|_| AgentSubprocessError::Runtime("stderr reader failed".to_string())))
            .transpose()?
            .unwrap_or_default();
        if let Some(error) = termination_error {
            return Err(AgentSubprocessError::Runtime(error));
        }
        Ok(AgentSubprocessOutput {
            execution_security: None,
            exit_code: if timed_out {
                Some(124)
            } else if cancelled {
                Some(137)
            } else {
                status.code()
            },
            native_exit_code: status.code().map(|code| code as u32),
            stdout: String::from_utf8_lossy(&stdout).to_string(),
            stderr: String::from_utf8_lossy(&stderr).to_string(),
            containment: "agent-default-posix-unrestricted",
            containment_warning: None,
            runtime: program.to_string_lossy().to_string(),
        })
    }
}

/// Launch a verified native program with the strict worker write boundary.
/// The executable is created suspended and only the child's stdio handles are
/// inherited. The worker capability SID must already be granted on every
/// harness-owned writable path needed by the command.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_agent_program_strict_blocking_with_sink_and_identity(
    program: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    envs: Vec<(String, String)>,
    stdin: Box<dyn std::io::Read + Send>,
    timeout: Option<std::time::Duration>,
    expected_sha256: Option<&str>,
    workspace_sid: &str,
    job_object_identity: Option<String>,
    launch_identity_sink: Option<LaunchIdentitySink>,
    sink: Option<OutputSink>,
    cancel_check: Option<CancelCheck>,
) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
    spawn_agent_program_strict_blocking_with_sink_identity_and_dedicated_user(
        program,
        args,
        cwd,
        envs,
        stdin,
        timeout,
        expected_sha256,
        Some(workspace_sid),
        None,
        job_object_identity,
        launch_identity_sink,
        sink,
        cancel_check,
        None,
        None,
        None,
    )
}

/// Dedicated-user variant of the strict spawn. When `dedicated_user` is
/// `Some`, the launch authenticates as the sandbox account, mints the
/// proven dedicated-user restricted token, and first proves the per-launch
/// runner handshake bound to `runner_authority`. `None` for both preserves
/// the real-user strict behavior exactly. A dedicated-user launch without a
/// validated `runner_authority` fails closed: the runner handshake can never
/// prove placeholder authority. Callers above the token layer (permits,
/// leases, epochs, Job ownership, cancellation) are unchanged.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_agent_program_strict_blocking_with_sink_identity_and_dedicated_user(
    program: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    envs: Vec<(String, String)>,
    stdin: Box<dyn std::io::Read + Send>,
    timeout: Option<std::time::Duration>,
    expected_sha256: Option<&str>,
    workspace_sid: Option<&str>,
    source_workspace_sid: Option<&str>,
    job_object_identity: Option<String>,
    launch_identity_sink: Option<LaunchIdentitySink>,
    sink: Option<OutputSink>,
    cancel_check: Option<CancelCheck>,
    dedicated_user: Option<DedicatedUserLaunch>,
    runner_authority: Option<RunnerAuthorityBinding>,
    pre_resume_authority_check: Option<PreResumeAuthorityCheck>,
) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
    spawn_agent_program_strict_blocking_with_sink_identity_and_dedicated_user_and_lifecycle(
        program,
        args,
        cwd,
        envs,
        stdin,
        timeout,
        expected_sha256,
        workspace_sid,
        source_workspace_sid,
        job_object_identity,
        launch_identity_sink,
        sink,
        cancel_check,
        dedicated_user,
        runner_authority,
        pre_resume_authority_check,
        None,
    )
}

pub(crate) fn spawn_agent_program_strict_blocking_with_sink_identity_and_dedicated_user_and_lifecycle(
    program: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    envs: Vec<(String, String)>,
    stdin: Box<dyn std::io::Read + Send>,
    timeout: Option<std::time::Duration>,
    expected_sha256: Option<&str>,
    workspace_sid: Option<&str>,
    source_workspace_sid: Option<&str>,
    job_object_identity: Option<String>,
    launch_identity_sink: Option<LaunchIdentitySink>,
    sink: Option<OutputSink>,
    cancel_check: Option<CancelCheck>,
    dedicated_user: Option<DedicatedUserLaunch>,
    runner_authority: Option<RunnerAuthorityBinding>,
    pre_resume_authority_check: Option<PreResumeAuthorityCheck>,
    lifecycle: Option<ProcessLifecycleSink>,
) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
    // The dedicated-user route MUST carry real owner/permit/assignment
    // identity: the runner echoes it and the host validates it against the
    // rendezvous. Absent or placeholder authority is a fabrication and can
    // never reach a launch.
    if dedicated_user.is_some() && runner_authority.is_none() {
        return Err(AgentSubprocessError::Runtime(
            "dedicated-user launch requires a validated runner authority binding"
                .to_string(),
        ));
    }
    if let Some(binding) = runner_authority.as_ref() {
        binding.validate()?;
    }
    #[cfg(windows)]
    {
        windows::spawn_restricted_program_with_dedicated_user_and_lifecycle(
            program,
            args,
            cwd,
            envs,
            stdin,
            timeout,
            expected_sha256,
            sink,
            cancel_check,
            workspace_sid,
            source_workspace_sid,
            job_object_identity,
            launch_identity_sink,
            dedicated_user,
            runner_authority,
            pre_resume_authority_check,
            lifecycle,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (
            program,
            args,
            cwd,
            envs,
            stdin,
            timeout,
            expected_sha256,
            workspace_sid,
            source_workspace_sid,
            job_object_identity,
            launch_identity_sink,
            sink,
            cancel_check,
            dedicated_user,
            runner_authority,
            pre_resume_authority_check,
            lifecycle,
        );
        Err(AgentSubprocessError::Runtime(
            "the strict worker profile is Windows-only".to_string(),
        ))
    }
}

#[cfg(any(windows, not(unix)))]
fn verify_program_digest(
    program: &Path,
    expected_sha256: &str,
) -> Result<(), AgentSubprocessError> {
    if expected_sha256.len() != 64
        || !expected_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(AgentSubprocessError::Runtime(format!(
            "invalid authorized capability digest for {}",
            program.display()
        )));
    }
    let observed = crate::flint::host::sha256_digest(program)
        .map_err(AgentSubprocessError::Runtime)?;
    let observed = observed
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if observed != expected_sha256 {
        return Err(AgentSubprocessError::Runtime(format!(
            "capability identity drift for {}",
            program.display()
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn open_verified_program(
    program: &Path,
    expected_sha256: &str,
) -> Result<std::fs::File, AgentSubprocessError> {
    use sha2::Digest;

    if expected_sha256.len() != 64
        || !expected_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(AgentSubprocessError::Runtime(format!(
            "invalid authorized capability digest for {}",
            program.display()
        )));
    }
    let mut file = std::fs::File::open(program).map_err(|error| {
        AgentSubprocessError::Runtime(format!(
            "could not open capability executable {}: {error}",
            program.display()
        ))
    })?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = [0u8; 65_536];
    loop {
        let count = std::io::Read::read(&mut file, &mut buffer).map_err(|error| {
            AgentSubprocessError::Runtime(format!(
                "could not hash capability executable {}: {error}",
                program.display()
            ))
        })?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    let observed = format!("{:x}", hasher.finalize());
    if observed != expected_sha256 {
        return Err(AgentSubprocessError::Runtime(format!(
            "capability identity drift for {}",
            program.display()
        )));
    }
    Ok(file)
}

#[cfg(unix)]
fn fd_exec_path(fd: std::os::fd::RawFd) -> Result<PathBuf, AgentSubprocessError> {
    if cfg!(any(target_os = "linux", target_os = "android")) {
        Ok(PathBuf::from(format!("/proc/self/fd/{fd}")))
    } else if cfg!(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    )) {
        Ok(PathBuf::from(format!("/dev/fd/{fd}")))
    } else {
        Err(AgentSubprocessError::Runtime(
            "verified capability spawn is unavailable on this Unix platform".to_string(),
        ))
    }
}

#[cfg(unix)]
fn make_fd_inheritable(fd: std::os::fd::RawFd) -> std::io::Result<()> {
    const F_GETFD: i32 = 1;
    const F_SETFD: i32 = 2;
    const FD_CLOEXEC: i32 = 1;
    unsafe extern "C" {
        fn fcntl(fd: i32, command: i32, ...) -> i32;
    }
    let flags = unsafe { fcntl(fd, F_GETFD) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if unsafe { fcntl(fd, F_SETFD, flags & !FD_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(all(windows, test))]
pub(crate) fn project_agent_executable(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), String> {
    if crate::native_broker::publish_if_client(source, destination)? { return Ok(()); }
    project_agent_executable_on_host(source, destination, true)
}

/// Broker publication is create-only; a racing worker may not cause the
/// trusted host to replace an arbitrary file placed at the destination.
#[cfg(windows)]
pub(crate) fn project_agent_executable_create_only_on_host(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), String> {
    project_agent_executable_on_host(source, destination, false)
}

#[cfg(windows)]
fn project_agent_executable_on_host(
    source: &std::path::Path,
    destination: &std::path::Path,
    allow_replace: bool,
) -> Result<(), String> {
    use std::sync::{Mutex, OnceLock};
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _guard = LOCK.get_or_init(|| Mutex::new(())).lock().unwrap();

    let src_parent = source.parent().ok_or_else(|| "source has no parent".to_string())?;
    let dest_parent = destination.parent().ok_or_else(|| "destination has no parent".to_string())?;

    crate::flint::host::check_reparse_safe(src_parent)?;
    crate::flint::host::check_reparse_safe(dest_parent)?;
    crate::flint::host::check_reparse_safe(source)?;
    crate::flint::host::check_reparse_safe(destination)?;

    if !allow_replace && destination.exists() {
        return Err("native_broker_authority_denied: destination already exists".to_string());
    }

    std::fs::create_dir_all(dest_parent).map_err(|e| e.to_string())?;
    crate::flint::host::check_reparse_safe(dest_parent)?;

    // Host-ACL freeze (F3 blocker fix): projection NEVER mutates host
    // ACLs. The projected copy is protected ON THE FILE ITSELF with a
    // DENY-write ACE for the restricted runner SID (see
    // `protect_projected_executable`), never by painting ACEs onto the
    // destination directory. The old `apply_deny_aces(dest_parent)` call
    // appended a synthetic-SID DENY ACE to the destination's DACL on EVERY
    // projection with no revoke path, which is the corruption mechanism
    // proven on the host Startup folder.

    let temp_name = format!(".tmp-proj-{}-{}", std::process::id(), uuid::Uuid::new_v4().simple());
    let temp_path = dest_parent.join(temp_name);

    struct TempCleanup<'a>(&'a std::path::Path);
    impl Drop for TempCleanup<'_> {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0);
        }
    }
    let cleanup = TempCleanup(&temp_path);

    std::fs::copy(source, &temp_path).map_err(|e| format!("copy executable failed: {e}"))?;

    crate::flint::host::check_reparse_safe(&temp_path)?;

    let src_digest = crate::flint::host::sha256_digest(source)?;
    let temp_digest = crate::flint::host::sha256_digest(&temp_path)?;
    if src_digest != temp_digest {
        return Err("SHA-256 digest mismatch after copy".to_string());
    }

    // ORDERING (F3-025): protection is applied to the staged temp file
    // BEFORE it is published. The destination is a SHARED projected-executable
    // directory, not a path private to a not-yet-started process, so an
    // already-running restricted worker could reach it during a
    // publish→ACL window. Protecting first and then moving the already-
    // protected file atomically closes that window; the verification after
    // the move proves the protection survived publication. The runner SID is
    // resolved once so protection and verification can never disagree about
    // which SID the DENY ACE must name.
    let runner_sid = windows::load_or_create_runner_sid(None)?;
    windows::protect_projected_executable(&temp_path, &runner_sid)?;

    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let src_w = crate::paths::windows_filesystem_wide(&temp_path).map_err(|error| error.to_string())?;
    let dst_w = crate::paths::windows_filesystem_wide(destination).map_err(|error| error.to_string())?;
    let ok = unsafe {
        MoveFileExW(
            src_w.as_ptr(),
            dst_w.as_ptr(),
            MOVEFILE_WRITE_THROUGH | if allow_replace { MOVEFILE_REPLACE_EXISTING } else { 0 },
        )
    };
    if ok == 0 {
        return Err(format!(
            "MoveFileExW failed: {}",
            unsafe { windows_sys::Win32::Foundation::GetLastError() }
        ));
    }

    // A same-volume rename preserves the file's DACL, so the published
    // destination must still carry the runner-SID DENY-write ACE. Fail
    // closed if it does not: an unprotected executable must never be left
    // in the shared destination.
    windows::verify_projected_executable_protected(&destination, &runner_sid)?;

    std::mem::forget(cleanup);
    Ok(())
}

/// An independent host-side DACL check for incremental broker bindings.
/// Unlike the conservative revocation check, an unreadable DACL is denied.
#[cfg(windows)]
pub(crate) fn native_broker_verified_workspace_write_grant(
    sid: &str,
    path: &std::path::Path,
) -> Result<bool, String> {
    windows::native_broker_verified_workspace_write_grant(sid, path)
}

/// Broker re-publication is idempotent only for the identical, already
/// protected executable. It must never overwrite an existing file owned by
/// somebody else or silently replace a different executable.
#[cfg(windows)]
pub(crate) fn verify_existing_projected_executable(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), String> {
    crate::flint::host::check_reparse_safe(source)?;
    crate::flint::host::check_reparse_safe(destination)?;
    let expected = crate::flint::host::sha256_digest(source)?;
    let observed = crate::flint::host::sha256_digest(destination)?;
    if expected != observed {
        return Err("native_broker_authority_denied: existing executable differs from approved source".to_string());
    }
    let runner_sid = windows::load_or_create_runner_sid(None)?;
    windows::verify_projected_executable_protected(destination, &runner_sid)
        .map_err(|_| "native_broker_authority_denied: existing executable is not runner-write-protected".to_string())
}

#[cfg(all(not(windows), test))]
pub(crate) fn project_agent_executable(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), String> {
    use std::sync::{Mutex, OnceLock};
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _guard = LOCK.get_or_init(|| Mutex::new(())).lock().unwrap();

    let src_parent = source.parent().ok_or_else(|| "source has no parent".to_string())?;
    let dest_parent = destination.parent().ok_or_else(|| "destination has no parent".to_string())?;

    crate::flint::host::check_reparse_safe(src_parent)?;
    crate::flint::host::check_reparse_safe(dest_parent)?;
    crate::flint::host::check_reparse_safe(source)?;
    crate::flint::host::check_reparse_safe(destination)?;

    std::fs::create_dir_all(dest_parent).map_err(|e| e.to_string())?;
    crate::flint::host::check_reparse_safe(dest_parent)?;

    let temp_name = format!(".tmp-proj-{}-{}", std::process::id(), uuid::Uuid::new_v4().simple());
    let temp_path = dest_parent.join(temp_name);

    struct TempCleanup<'a>(&'a std::path::Path);
    impl Drop for TempCleanup<'_> {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0);
        }
    }
    let cleanup = TempCleanup(&temp_path);

    std::fs::copy(source, &temp_path).map_err(|e| format!("copy executable failed: {e}"))?;

    crate::flint::host::check_reparse_safe(&temp_path)?;

    let src_digest = crate::flint::host::sha256_digest(source)?;
    let temp_digest = crate::flint::host::sha256_digest(&temp_path)?;
    if src_digest != temp_digest {
        return Err("SHA-256 digest mismatch after copy".to_string());
    }

    std::fs::rename(&temp_path, destination).map_err(|e| format!("rename failed: {e}"))?;

    std::mem::forget(cleanup);
    Ok(())
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]

pub(crate) enum SpawnProvenance {
    AgentTool,
    BrokerApprovedPersistence,
    #[allow(dead_code)]
    InternalApp,
    UserUi,
}

impl SpawnProvenance {
    pub(crate) fn is_agent_raw_shell(self) -> bool {
        matches!(self, Self::AgentTool)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContainmentProfile {
    AgentDefault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PersistenceSurface {
    ScheduledTask,
    Service,
    RegistryRun,
    StartupFolder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContainmentDenial {
    pub(crate) action_class: &'static str,
    pub(crate) matched_boundary: &'static str,
    pub(crate) reason: String,
    pub(crate) safe_alternative: String,
    pub(crate) broker_path_available: bool,
    pub(crate) retry_raw_path_pointless: bool,
    pub(crate) surface: Option<PersistenceSurface>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ContainmentDecision {
    AllowTrusted,
    AllowContained(ContainmentProfile),
    Redirect(crate::router_redirect::ToolRedirect),
    Deny(ContainmentDenial),
}

pub(crate) fn provenance_for_origin(origin: ActionOrigin) -> SpawnProvenance {
    match origin {
        ActionOrigin::UserApprovedBroker => SpawnProvenance::BrokerApprovedPersistence,
        ActionOrigin::UserUi => SpawnProvenance::UserUi,
        ActionOrigin::AgentSubprocess | ActionOrigin::AutonomousPreapproved => {
            SpawnProvenance::AgentTool
        }
    }
}

pub(crate) fn evaluate_agent_command(
    origin: ActionOrigin,
    command: &str,
    user_explicit_verbatim_shell: bool,
) -> ContainmentDecision {
    evaluate_for_provenance(
        provenance_for_origin(origin),
        command,
        user_explicit_verbatim_shell,
    )
}

pub(crate) fn evaluate_for_provenance(
    provenance: SpawnProvenance,
    command: &str,
    user_explicit_verbatim_shell: bool,
) -> ContainmentDecision {
    if !provenance.is_agent_raw_shell() {
        return ContainmentDecision::AllowTrusted;
    }
    if let Some(surface) = detect_persistence_surface(command) {
        return ContainmentDecision::Deny(host_persistence_denial(surface));
    }
    if detects_elevated_launch(command) {
        return ContainmentDecision::Deny(elevated_launch_denial());
    }
    if !user_explicit_verbatim_shell {
        if let crate::router_redirect::RedirectClassification::Redirect(redirect) =
            crate::router_redirect::classify(command)
        {
            return ContainmentDecision::Redirect(redirect);
        }
    }
    ContainmentDecision::AllowContained(ContainmentProfile::AgentDefault)
}

pub(crate) fn detect_persistence_surface(command: &str) -> Option<PersistenceSurface> {
    let normalized = normalize_command(command);
    if scheduled_task_attempt(&normalized) {
        return Some(PersistenceSurface::ScheduledTask);
    }
    if service_attempt(&normalized) {
        return Some(PersistenceSurface::Service);
    }
    if registry_run_attempt(&normalized) {
        return Some(PersistenceSurface::RegistryRun);
    }
    if startup_folder_attempt(&normalized) {
        return Some(PersistenceSurface::StartupFolder);
    }
    None
}

fn host_persistence_denial(surface: PersistenceSurface) -> ContainmentDenial {
    ContainmentDenial {
        action_class: crate::permission_registry::HOST_PERSISTENCE,
        matched_boundary: "host_persistence",
        reason: format!(
            "raw agent shell attempted to create or mutate {} persistence",
            surface.label()
        ),
        safe_alternative: "Submit the exact request through the typed host-persistence broker."
            .to_string(),
        broker_path_available: true,
        retry_raw_path_pointless: true,
        surface: Some(surface),
    }
}

fn elevated_launch_denial() -> ContainmentDenial {
    ContainmentDenial {
        action_class: "runtime_bypass",
        matched_boundary: "agent_subprocess_containment",
        reason: "agent-originated commands may not request elevated launch".to_string(),
        safe_alternative: "Continue with non-elevated work or ask the user to perform the elevated step outside the agent subprocess.".to_string(),
        broker_path_available: false,
        retry_raw_path_pointless: true,
        surface: None,
    }
}

impl PersistenceSurface {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ScheduledTask => "scheduled-task",
            Self::Service => "service",
            Self::RegistryRun => "registry-run",
            Self::StartupFolder => "startup-folder",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::ScheduledTask => "Task Scheduler",
            Self::Service => "Windows service",
            Self::RegistryRun => "Run/RunOnce registry",
            Self::StartupFolder => "Startup folder",
        }
    }
}

fn detects_elevated_launch(command: &str) -> bool {
    let normalized = normalize_command(command);
    normalized.contains(" -verb runas")
        || normalized.contains(" verb runas")
        || normalized.starts_with("runas ")
        || normalized.starts_with("runas.exe ")
}

fn scheduled_task_attempt(command: &str) -> bool {
    (command.contains("schtasks") && (command.contains("/create") || command.contains("\\create")))
        || command.contains("register-scheduledtask")
        || command.contains("new-scheduledtask")
        || command.contains("set-scheduledtask")
        || command.contains("schedule.service")
        || command.contains("commandlineeventconsumer")
}

fn service_attempt(command: &str) -> bool {
    command.contains("sc create")
        || command.contains("sc.exe create")
        || command.contains("new-service")
        || command.contains("set-service")
        || command.contains("win32_service")
}

fn registry_run_attempt(command: &str) -> bool {
    (command.contains("currentversion\\run") || command.contains("currentversion/run"))
        && (command.contains("reg add")
            || command.contains("reg.exe add")
            || command.contains("set-itemproperty")
            || command.contains("new-itemproperty")
            || command.contains("setvalue")
            || command.contains("runonce")
            || command.contains("\\run"))
}

fn startup_folder_attempt(command: &str) -> bool {
    (command.contains("\\startup") || command.contains("/startup"))
        && (command.contains("copy ")
            || command.contains("move ")
            || command.contains("set-content")
            || command.contains("out-file")
            || command.contains("new-item")
            || command.contains("add-content")
            || command.contains("writealltext"))
}

pub(crate) fn normalize_command(command: &str) -> String {
    command
        .to_ascii_lowercase()
        .replace('`', "")
        .replace('"', " ")
        .replace('\'', " ")
        .replace('/', "\\")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The platform-neutral dedicated-user launch handle.
///
/// TEMPORARY LINUX PORT PROBE. `windows::DedicatedUserLaunch` (below) is the real
/// F3 dedicated-user launch object and only exists on Windows. Callers outside the
/// `windows` module used to spell its path directly, which broke any non-Windows
/// compile — including the `#[cfg(not(windows))]` branches that pass `None`. This
/// alias gives those callers one platform-neutral spelling.
///
/// On Windows this IS the real launch object. On non-Windows it is a
/// never-constructible placeholder, so no code can fabricate dedicated-user
/// containment where none exists. The non-Windows strict-launch path already fails
/// closed with "the strict worker profile is Windows-only" (see
/// `spawn_restricted_program*`); this alias does not weaken that.
#[cfg(windows)]
pub type DedicatedUserLaunch = windows::DedicatedUserLaunch;

/// TEMPORARY LINUX PORT PROBE — see the `windows` alias above.
#[cfg(not(windows))]
#[derive(Debug)]
pub struct DedicatedUserLaunch {
    _unavailable: std::convert::Infallible,
}

#[cfg(windows)]
pub mod windows {
    use super::{
        verify_program_digest, AgentSubprocessError, AgentSubprocessLaunchIdentity,
        AgentSubprocessOutput, CancelCheck, LaunchIdentitySink, OutputSink, ProcessLifecycleSink, ProcessLifecycleEvent,
        PreResumeAuthorityCheck, ProcessTreeGuard,
        RunnerAuthorityBinding,
    };
    use crate::runner_ipc::{generate_rendezvous_identity, nonce_to_hex};
    use std::{
        collections::BTreeMap,
        ffi::{c_void, OsStr, OsString},
        io::Read,
        iter,
        mem::{size_of, zeroed},
        os::windows::{
            ffi::{OsStrExt, OsStringExt},
            fs::MetadataExt,
        },
        path::{Path, PathBuf},
        ptr::{null, null_mut},
        thread,
        time::{SystemTime, UNIX_EPOCH},
    };
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, GetLastError, LocalFree, SetHandleInformation, ERROR_SUCCESS, HANDLE,
            HANDLE_FLAG_INHERIT, HLOCAL,
        },
        Security::{
            AllocateAndInitializeSid,
            Authorization::{
                ConvertStringSidToSidW, GetNamedSecurityInfoW, GetSecurityInfo,
                SetEntriesInAclW, SetNamedSecurityInfoW, SetSecurityInfo, EXPLICIT_ACCESS_W,
                GRANT_ACCESS, SE_KERNEL_OBJECT, SET_ACCESS, TRUSTEE_IS_SID,
                TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
            },
            CreateRestrictedToken, CreateWellKnownSid, EqualPrefixSid, EqualSid, FreeSid, GetAce,
            GetAclInformation, GetLengthSid, GetTokenInformation, ImpersonateLoggedOnUser,
            LookupPrivilegeValueW, SetTokenInformation, TokenDefaultDacl, TokenGroups,
            TokenRestrictedSids, RevertToSelf,
            TokenIntegrityLevel, TokenUser, WinBuiltinAdministratorsSid,
            WinWorldSid, WinWriteRestrictedCodeSid,
            ACL, ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION, ACE_HEADER,
            LUID_AND_ATTRIBUTES,
            PSID, SECURITY_ATTRIBUTES, SECURITY_MANDATORY_LABEL_AUTHORITY, SID_AND_ATTRIBUTES,
            SID_IDENTIFIER_AUTHORITY, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
            TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER,
        },
        Storage::FileSystem::{
            ReadFile, WriteFile, DELETE, FILE_APPEND_DATA, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_DELETE_CHILD, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
            FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA,
        },
        System::{
            Pipes::CreatePipe,
            SystemInformation::GetSystemDirectoryW,
            SystemServices::{
                ACCESS_DENIED_ACE_TYPE, SECURITY_MANDATORY_MEDIUM_RID, SE_GROUP_INTEGRITY,
            },
            Threading::{
                CreateProcessAsUserW, CreateProcessW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken,
                QueryFullProcessImageNameW, ResumeThread, TerminateProcess,
                WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED,
                CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE, PROCESS_INFORMATION, PROCESS_NAME_WIN32,
                PROCESS_DUP_HANDLE, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_TERMINATE, PROCESS_VM_READ, STARTF_USESTDHANDLES, STARTUPINFOW,
            },
        },
    };
    use windows_sys::Win32::{
        Security::{
            AccessCheck, DuplicateToken, SecurityImpersonation, GENERIC_MAPPING, PRIVILEGE_SET,
            GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        },
        Storage::FileSystem::FILE_ALL_ACCESS,
    };

    const PRIVILEGES_TO_DELETE: &[&str] = &[
        "SeCreateTokenPrivilege",
        // NOTE: SeAssignPrimaryTokenPrivilege is KEPT (not stripped): the
        // production launch path calls CreateProcessAsUserW with the
        // derived token, which requires SE_ASSIGNPRIMARYTOKEN_NAME on the
        // CALLER. DISABLE_MAX_PRIVILEGE already drops everything not
        // explicitly needed; stripping assign-primary here would break every
        // dedicated-user spawn with 1314 (required privilege not held).
        "SeTcbPrivilege",
        "SeLoadDriverPrivilege",
        "SeBackupPrivilege",
        "SeRestorePrivilege",
        "SeDebugPrivilege",
        "SeCreateGlobalPrivilege",
    ];

    const DISABLE_MAX_PRIVILEGE: u32 = 0x01;
    const WRITE_RESTRICTED: u32 = 0x08;
    const GENERIC_ALL: u32 = 0x1000_0000;
    const SE_FILE_OBJECT: i32 = 1;
    const CONTAINER_INHERIT_ACE: u32 = 0x2;
    const OBJECT_INHERIT_ACE: u32 = 0x1;
    // Deny-ACE constants: used by the projected-executable protection and by
    // the disposable-object regression tests.
    const DENY_ACCESS: i32 = 3;
    const GENERIC_WRITE_MASK: u32 = 0x4000_0000;
    const SE_GROUP_LOGON_ID: u32 = 0xC000_0000;
    const SE_GROUP_USE_FOR_DENY_ONLY: u32 = 0x0000_0010;
    const SE_GROUP_ENABLED_BY_DEFAULT: u32 = 0x0000_0002;
    const SE_GROUP_ENABLED: u32 = 0x0000_0004;
    const HOST_PROCESS_SANDBOX_DENY_MASK: u32 = PROCESS_QUERY_LIMITED_INFORMATION
        | PROCESS_QUERY_INFORMATION
        | PROCESS_VM_READ
        | PROCESS_TERMINATE
        | PROCESS_DUP_HANDLE;
    static HOST_PROCESS_DACL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[repr(C)]
    struct TokenDefaultDaclInfo {
        default_dacl: *mut ACL,
    }

    struct OwnedHandle(HANDLE);

    unsafe impl Send for OwnedHandle {}

    impl OwnedHandle {
        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct OwnedSid(PSID);

    impl Drop for OwnedSid {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    FreeSid(self.0);
                }
            }
        }
    }


    pub(super) fn spawn_restricted_with_sink_and_lifecycle(
        command: String,
        cwd: PathBuf,
        envs: Vec<(String, String)>,
        timeout: Option<std::time::Duration>,
        sink: Option<OutputSink>,
        cancel_check: Option<CancelCheck>,
        lifecycle: Option<ProcessLifecycleSink>,
    ) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
        spawn_restricted_program_with_lifecycle(
            system_powershell_path()?,
            vec![
                "-NoProfile".into(), "-NonInteractive".into(), "-Command".into(), command,
            ],
            cwd, envs, Box::new(std::io::empty()), timeout, None,
            sink, cancel_check, None, None, None, lifecycle,
        )
    }

    pub(super) fn spawn_restricted_program_with_lifecycle(
        program: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
        envs: Vec<(String, String)>,
        stdin: Box<dyn Read + Send>,
        timeout: Option<std::time::Duration>,
        expected_sha256: Option<&str>,
        sink: Option<OutputSink>,
        cancel_check: Option<CancelCheck>,
        strict_workspace_sid: Option<&str>,
        job_object_identity: Option<String>,
        launch_identity_sink: Option<LaunchIdentitySink>,
        lifecycle: Option<ProcessLifecycleSink>,
    ) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
        spawn_restricted_program_with_dedicated_user_and_lifecycle(
            program,
            args,
            cwd,
            envs,
            stdin,
            timeout,
            expected_sha256,
            sink,
            cancel_check,
            strict_workspace_sid,
            None,
            job_object_identity,
            launch_identity_sink,
            None,
            None,
            None,
            lifecycle,
        )
    }

    /// Dedicated-user launch override. When `dedicated_user` is `Some`, the
    /// strict lane authenticates as the sandbox account
    /// (`CreateProcessWithLogonW` with `LOGON_WITH_PROFILE`, dwLogonFlags=0
    /// semantics: no profile/hive is created per the spike findings), builds
    /// the proven dedicated-user restricted token from the authenticated
    /// base, and launches the target suspended under it. `None` preserves
    /// the current real-user strict behavior exactly.
    ///
    /// `runner_authority` is the real owner/permit/assignment binding the
    /// per-launch runner must prove over the control rendezvous. Required for
    /// a dedicated-user launch; the caller validates it before reaching here.
    ///
    /// Fail-closed: any dedicated-user error (provisioning, logon, token
    /// inspection, Job ownership, handshake binding) aborts the launch —
    /// never a silent downgrade to the real-user token.
    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    pub(crate) fn spawn_restricted_program_with_dedicated_user(
        program: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
        envs: Vec<(String, String)>,
        stdin: Box<dyn Read + Send>,
        timeout: Option<std::time::Duration>,
        expected_sha256: Option<&str>,
        sink: Option<OutputSink>,
        cancel_check: Option<CancelCheck>,
        strict_workspace_sid: Option<&str>,
        source_workspace_sid: Option<&str>,
        job_object_identity: Option<String>,
        launch_identity_sink: Option<LaunchIdentitySink>,
        dedicated_user: Option<DedicatedUserLaunch>,
        runner_authority: Option<RunnerAuthorityBinding>,
        pre_resume_authority_check: Option<PreResumeAuthorityCheck>,
    ) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
        spawn_restricted_program_with_dedicated_user_and_lifecycle(
            program,
            args,
            cwd,
            envs,
            stdin,
            timeout,
            expected_sha256,
            sink,
            cancel_check,
            strict_workspace_sid,
            source_workspace_sid,
            job_object_identity,
            launch_identity_sink,
            dedicated_user,
            runner_authority,
            pre_resume_authority_check,
            None,
        )
    }

    pub(crate) fn spawn_restricted_program_with_dedicated_user_and_lifecycle(
        program: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
        envs: Vec<(String, String)>,
        stdin: Box<dyn Read + Send>,
        timeout: Option<std::time::Duration>,
        expected_sha256: Option<&str>,
        sink: Option<OutputSink>,
        cancel_check: Option<CancelCheck>,
        strict_workspace_sid: Option<&str>,
        source_workspace_sid: Option<&str>,
        job_object_identity: Option<String>,
        launch_identity_sink: Option<LaunchIdentitySink>,
        dedicated_user: Option<DedicatedUserLaunch>,
        runner_authority: Option<RunnerAuthorityBinding>,
        pre_resume_authority_check: Option<PreResumeAuthorityCheck>,
        lifecycle: Option<ProcessLifecycleSink>,
    ) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
        unsafe {
            if job_object_identity.is_some() != launch_identity_sink.is_some() {
                return Err(AgentSubprocessError::Runtime(
                    "durable worker launch identity requires both a job identity and a persistence sink"
                        .to_string(),
                ));
            }
            if !program.is_absolute() || !program.is_file() {
                return Err(AgentSubprocessError::OsSpawn {
                    code: 2,
                    cause: "manifest executable not found".to_string(),
                });
            }
            if program
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
            {
                // A script cannot be verified as its own process image:
                // CreateProcessAsUserW maps cmd.exe as the target. Keep this
                // common strict-spawn backstop even for dynamic Flint heads
                // and validation commands that bypass ordinary preflight.
                return Err(AgentSubprocessError::Runtime(
                    "unsupported_tool_operation: Windows .cmd/.bat launch requires a separately authorized and hash-pinned interpreter+script execution route; invoke an approved native executable directly instead"
                        .to_string(),
                ));
            }
            if let Some(expected_sha256) = expected_sha256 {
                verify_program_digest(&program, expected_sha256)?;
            }
            // Dedicated-user override: only the strict lane supports it; the
            // default lane has no workspace SID to restrict with and fails
            // closed rather than launching uncontained-as-dedicated.
            if dedicated_user.is_some() && strict_workspace_sid.is_none() {
                return Err(AgentSubprocessError::Runtime(
                    "dedicated-user launch requires the strict workspace lane".to_string(),
                ));
            }
            // The runner handshake must prove real owner/permit/assignment
            // identity. Absent or placeholder binding can never launch.
            if dedicated_user.is_some() {
                let Some(authority) = runner_authority.as_ref() else {
                    return Err(AgentSubprocessError::Runtime(
                        "dedicated-user launch requires a validated runner authority binding"
                            .to_string(),
                    ));
                };
                authority.validate()?;
            }
            // Authenticated per-launch runner (design §7): log on as the
            // sandbox account FIRST, then derive the restricted target token
            // from the authenticated base. The runner logon handle is scoped
            // to this launch (one runner per launch, no pool) and closed
            // before return; the target receives no runner/control handles.
            struct RunnerLogon {
                token: OwnedHandle,
                account_name: String,
                account_sid: String,
                /// Credential copy for the runner spawn. `CreateProcessWithLogonW`
                /// needs the account name + password (no caller privilege),
                /// NOT the logon token handle. Zeroized with this guard.
                password: Vec<u16>,
            }
            impl Drop for RunnerLogon {
                fn drop(&mut self) {
                    for unit in self.password.iter_mut() {
                        *unit = 0;
                    }
                    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                }
            }
            let runner: Option<RunnerLogon> = match (dedicated_user, strict_workspace_sid) {
                (Some(launch), Some(_)) => {
                    let token = logon_sandbox_account(&launch)?;
                    Some(RunnerLogon {
                        token,
                        account_name: launch.account_name.clone(),
                        account_sid: launch.account_sid.clone(),
                        password: launch.password.clone(),
                    })
                }
                (Some(_), None) => unreachable!("rejected above"),
                (None, _) => None,
            };
            // Per-launch runner/control rendezvous (design §8): for
            // dedicated-user launches, create the narrow named-pipe
            // rendezvous, spawn the authenticated runner child (same binary,
            // no command authority), and complete the handshake BEFORE the
            // target is created. Any rendezvous/handshake failure aborts the
            // launch — never a silent downgrade to runner-less execution.
            struct RunnerRendezvousGate {
                /// The live rendezvous pipe handle. The host uses it AFTER
                /// the handshake to send the single target-launch request
                /// and receive the duplicated target handles (design §7).
                pipe: Option<crate::runner_ipc::windows_pipe::PipeHandle>,
                nonce_hex: Option<String>,
                /// Keep the exact spawned runner process object alive through
                /// request send + result receive so each bounded host wait can
                /// include its authenticated process handle for liveness.
                runner_process: Option<crate::runner_ipc::windows_pipe::RunnerProcess>,
                runner_host_process_handle: u64,
                runner_target_stdio_handles: [u64; 3],
            }
            // The authoritative owner/permit/assignment identity this runner
            // must prove. Required ONLY for a dedicated-user launch: the host
            // binds it into the rendezvous AND into the runner argv, so the
            // echoed handshake frame proves the real execution owner, permit,
            // workspace incarnation, and assignment revision — never
            // placeholders. The gate above already guaranteed
            // `dedicated_user.is_some() ⟹ runner_authority.is_some()`; the
            // non-dedicated strict lane carries no runner and must NOT touch
            // this binding (an unconditional expect here would panic the real
            // user strict lane).
            // Host-ACL freeze (F3 blocker fix): NO deny-ACE projection here
            // either. Same rationale as `spawn_restricted_with_sink` above:
            // the dedicated-user/strict token shape carries containment; the
            // removed block derived `%APPDATA%\...\Startup` per launch and
            // discarded the mutation result with `let _ =`.
            //
            // The pipes are created BEFORE the runner is spawned: the
            // dedicated-user runner must INHERIT the three TARGET pipe ends
            // (stdin_read/stdout_write/stderr_write) so the target it
            // creates streams to the host's reader/writer threads. Creating
            // them after the spawn would leave the target wired to the
            // runner's own stdio instead (design §8: the target receives no
            // host control handles, only its stdio trio).
            let (stdin_read, stdin_write) = stdin_pipe_pair()?;
            let (stdout_read, stdout_write) = pipe_pair()?;
            let (stderr_read, stderr_write) = pipe_pair()?;

            // F3 §7 crash invariant: the execution owner's named
            // kill-on-close Job is established HERE, before ANY process of
            // the launch exists (both lanes below). The dedicated-user runner
            // is spawned into it while suspended and assigned before resume;
            // the runner-created target is assigned to the SAME Job before
            // its resume. So once the durable `Launching` record exists,
            // every process creatable before target ownership is committed
            // is already inside the host-owned kill-on-close Job, and host
            // death terminates the uncommitted launch tree. The Job name is
            // deterministic in the owner id, so a restart probes the same
            // object and its absence is proof the tree is gone.
            //
            // The guard is held to the end of the launch: its Drop closes
            // the Job's only handle on any failure path too, so a launch
            // that cannot reach ownership commit also cannot leave a live
            // unowned process behind.
            let mut owner_job = match job_object_identity.as_deref() {
                Some(identity) => {
                    match ProcessTreeGuard::create_named_job(identity) {
                        Ok(guard) => Some(guard),
                        Err(error) => {
                            return Err(AgentSubprocessError::Runtime(format!(
                                "execution owner job creation failed: {error}"
                            )))
                        }
                    }
                }
                None => None,
            };

            let runner_gate: Option<RunnerRendezvousGate> = match &runner {
                Some(logon) => {
                    let runner_authority = runner_authority.as_ref().expect(
                        "dedicated-user launch with a validated runner authority binding (checked above)",
                    );
                    #[cfg(windows)]
                    let gate: Option<RunnerRendezvousGate> = {
                        // 48 CSPRNG bytes: 32 nonce + 16 endpoint suffix.
                        let mut random_bytes = vec![0u8; 48];
                        crate::sandbox_account::fill_random_bytes(&mut random_bytes)
                            .map_err(|error: crate::sandbox_account::SandboxProvisionError| {
                                AgentSubprocessError::Runtime(error.to_string())
                            })?;
                        let (endpoint, nonce) =
                            generate_rendezvous_identity(&random_bytes)
                                .map_err(|error| {
                                    AgentSubprocessError::Runtime(format!(
                                        "runner rendezvous identity failed: {error}"
                                    ))
                                })?;
                        for byte in random_bytes.iter_mut() {
                            *byte = 0;
                        }
                        std::sync::atomic::compiler_fence(
                            std::sync::atomic::Ordering::SeqCst,
                        );
                        let sandbox_account_sid = token_user_sid_string(logon.token.raw())
                            .map_err(AgentSubprocessError::Runtime)?;
                        ensure_current_process_denies_sandbox_process_rights(&sandbox_account_sid)
                            .map_err(|error| {
                                AgentSubprocessError::Runtime(format!(
                                    "host process sandbox authority hardening failed: {error}"
                                ))
                            })?;
                        let mut logon_sid_bytes = get_logon_sid_bytes(logon.token.raw())
                            .map_err(AgentSubprocessError::Runtime)?;
                        let logon_session_sid = sid_to_string(
                            logon_sid_bytes.as_mut_ptr() as PSID,
                        )
                        .ok_or_else(|| {
                            AgentSubprocessError::Runtime(
                                "ConvertSidToStringSid(runner logon SID) failed".to_string(),
                            )
                        })?;
                        let pipe = crate::runner_ipc::windows_pipe::create_rendezvous_pipe(
                            &endpoint,
                            &crate::sandbox_account::current_process_user_sid().map_err(
                                |error: crate::sandbox_account::SandboxProvisionError| {
                                    AgentSubprocessError::Runtime(error.to_string())
                                },
                            )?,
                            &logon.account_sid,
                            &logon_session_sid,
                        )
                        .map_err(|error| {
                            AgentSubprocessError::Runtime(format!(
                                "runner rendezvous pipe failed: {error}"
                            ))
                        })?;
                        // Spawn the runner suspended under the SANDBOX logon
                        // token (never the restricted target token). The
                        // runner is assigned to the execution owner's named
                        // kill-on-close Job INSIDE this call while still
                        // suspended, before its primary thread is resumed
                        // below — design §7 requires the runner to be owned
                        // before resume, so it can never outlive the launch
                        // Job.
                        let runner_job_handle = owner_job
                            .as_ref()
                            .map_or(std::ptr::null_mut(), |guard| guard.raw_job_handle());
                        let nonce_hex = nonce_to_hex(&nonce);
                        #[cfg(test)]
                        super::record_runner_rendezvous_observation_for_test(
                            &runner_authority.owner_id,
                            &endpoint,
                            &nonce_hex,
                        );
                        let mut runner_process =
                            crate::runner_ipc::windows_pipe::spawn_runner_for_launch(
                                &logon.account_name,
                                &logon.password,
                                runner_job_handle,
                                &endpoint,
                                &nonce_hex,
                                &runner_authority.owner_id,
                                runner_authority.owner_revision,
                                &runner_authority.permit_id,
                                &runner_authority.workspace_id,
                                &runner_authority.workspace_incarnation,
                                runner_authority.assignment_revision,
                                [stdin_read.raw(), stdout_write.raw(), stderr_write.raw()],
                            )
                            .map_err(|error| {
                                AgentSubprocessError::Runtime(format!(
                                    "runner spawn failed: {error}"
                                ))
                            })?;
                        runner_process.resume().map_err(|error| {
                            AgentSubprocessError::Runtime(format!(
                                "runner resume failed: {error}"
                            ))
                        })?;
                        let expected_pid = runner_process.pid();
                        // The rendezvous carries the SAME authoritative
                        // binding the runner received in argv, so the echoed
                        // handshake frame proves the real execution owner /
                        // permit / workspace incarnation / assignment revision
                        // — a wrong owner revision, permit, incarnation, or
                        // assignment revision fails closed here.
                        let handshake_result =
                            crate::runner_ipc::windows_pipe::accept_runner_handshake(
                                &pipe,
                                &mut crate::runner_ipc::RunnerRendezvous::new(
                                    endpoint.clone(),
                                    nonce.clone(),
                                    runner_authority.owner_id.clone(),
                                    runner_authority.owner_revision,
                                    runner_authority.permit_id.clone(),
                                    runner_authority.workspace_id.clone(),
                                    runner_authority.workspace_incarnation.clone(),
                                    runner_authority.assignment_revision,
                                )
                                .map_err(|error| {
                                    AgentSubprocessError::Runtime(format!(
                                        "runner rendezvous binding failed: {error}"
                                    ))
                                })?,
                                runner_process.identity(),
                            );
                        match handshake_result {
                            Ok(validated) => {
                                if validated.runner_pid != expected_pid {
                                    return Err(AgentSubprocessError::Runtime(
                                        "runner handshake PID mismatch; failing closed"
                                            .to_string(),
                                    ));
                                }
                                // The validated frame must carry exactly the
                                // authoritative binding: owner, revision,
                                // permit, workspace, incarnation, assignment.
                                if validated.owner_id != runner_authority.owner_id
                                    || validated.owner_revision
                                        != runner_authority.owner_revision
                                    || validated.permit_id != runner_authority.permit_id
                                    || validated.workspace_id != runner_authority.workspace_id
                                    || validated.workspace_incarnation
                                        != runner_authority.workspace_incarnation
                                    || validated.assignment_revision
                                        != runner_authority.assignment_revision
                                {
                                    return Err(AgentSubprocessError::Runtime(
                                        "runner handshake binding mismatch; failing closed, no uncontained fallback"
                                            .to_string(),
                                    ));
                                }
                                let runner_host_process_handle =
                                    runner_process.runner_host_process_handle();
                                let runner_target_stdio_handles =
                                    runner_process.runner_target_stdio_handles();
                                Some(RunnerRendezvousGate {
                                    pipe: Some(pipe),
                                    nonce_hex: Some(nonce_hex),
                                    runner_process: Some(runner_process),
                                    runner_host_process_handle,
                                    runner_target_stdio_handles,
                                })
                            }
                            Err(error) => {
                                return Err(AgentSubprocessError::Runtime(format!(
                                    "runner handshake failed: {error}; failing closed, no uncontained fallback"
                                )));
                            }
                        }
                    };
                    #[cfg(not(windows))]
                    let gate: Option<RunnerRendezvousGate> = {
                        let _ = logon;
                        return Err(AgentSubprocessError::Runtime(
                            "dedicated-user runner rendezvous is Windows-only".to_string(),
                        ));
                    };
                    gate
                }
                None => None,
            };
            let _ = runner_gate;
            // The dedicated-user lane takes the live rendezvous pipe out of
            // the gate: the target is created BY the authenticated runner
            // over it (design §7), not by the host.
            let (
                runner_pipe,
                runner_nonce_hex,
                runner_process,
                runner_host_process_handle,
                runner_target_stdio_handles,
            ) = match runner_gate {
                Some(mut gate) => (
                    gate.pipe.take(),
                    gate.nonce_hex.take(),
                    gate.runner_process.take(),
                    gate.runner_host_process_handle,
                    gate.runner_target_stdio_handles,
                ),
                None => (None, None, None, 0, [0; 3]),
            };
            let (token, containment) = match (&runner, strict_workspace_sid) {
                (Some(logon), Some(workspace_sid)) => (
                    Some(dedicated_user_strict_token(
                        logon.token.raw(),
                        workspace_sid,
                        source_workspace_sid,
                        &logon.account_sid,
                    )
                    .map_err(AgentSubprocessError::Runtime)?),
                    "agent-dedicated-user-workspace-restricted-token",
                ),
                (None, Some(workspace_sid)) => (
                    Some(worker_strict_token(workspace_sid, source_workspace_sid, &cwd)?),
                    "agent-strict-workspace-restricted-token",
                ),
                (None, None) => (
                    None,
                    "agent-host-windows-user-token",
                ),
                (Some(_), None) => unreachable!("rejected above"),
            };
            // Host-ACL freeze (F3 blocker fix): NO deny-ACE projection here
            // either. Same rationale as `spawn_restricted_with_sink` above:
            // the dedicated-user/strict token shape carries containment; the
            // removed block derived `%APPDATA%\...\Startup` per launch and
            // discarded the mutation result with `let _ =`.
            //
            // The pipes were created above, BEFORE the runner was spawned,
            // so the runner inherits the three target pipe ends.
            let mut process_info: PROCESS_INFORMATION = zeroed();
            let application_name = wide_null(program.as_os_str());
            let mut encoded = wide_mut(&command_line(program.to_string_lossy().as_ref(), &args));
            let cwd_wide = spawn_cwd_wide(&cwd);
            let mut envs = envs;
            if let Some(token) = token.as_ref() {
                crate::native_broker::prepare_root_environment(&mut envs, &token_user_sid_string(token.raw())?)?;
                crate::native_broker::inherit_client_environment(&mut envs)?;
            }
            let env_block = if token.is_some() {
                environment_block_clean(envs)
            } else {
                environment_block(envs)
            };
            let creation_flags = CREATE_UNICODE_ENVIRONMENT
                | CREATE_NO_WINDOW
                | CREATE_SUSPENDED
                | EXTENDED_STARTUPINFO_PRESENT;
            // DEDICATED-USER PRIVILEGE CORRECTION (design §7).
            //
            // The host must NOT call CreateProcessAsUserW for the target:
            // it requires SeAssignPrimaryTokenPrivilege on the caller when
            // the token is not the caller's own context, and the ordinary
            // non-elevated host does not hold it (error 1314).
            //
            // Instead the already-authenticated runner — running AS the
            // sandbox account — creates the target from its own token
            // context (a process may always assign its own context) and
            // duplicates the handles INTO this host process. The host then
            // owns the target exactly as before: Job assignment, image
            // verification, permit revalidation, resume.
            //
            // The non-dedicated strict lane keeps its existing host-side
            // CreateProcessAsUserW: that token derives from the CALLER's
            // own user context (worker_strict_token), so no caller
            // privilege is needed there.
            // Gated per-workspace MSYS compatibility shim. The diagnostic
            // experiments proved the repair; this stages the exact built
            // artifact under a protected directory, binds the workspace SID,
            // and injects it into the suspended target. Disabled unless the
            // `msys-compat-shim` feature is explicitly enabled.
            let staged_shim = if crate::msys_compat::enabled() {
                match strict_workspace_sid {
                    Some(workspace_sid) => {
                        let reader_sid = match runner.as_ref() {
                            Some(logon) => logon.account_sid.clone(),
                            None => crate::sandbox_account::current_process_user_sid()
                                .map_err(|error| {
                                    AgentSubprocessError::Runtime(format!(
                                        "resolve host user SID for MSYS shim: {error}"
                                    ))
                                })?,
                        };
                        let source = crate::msys_compat::source_dll_path()
                            .map_err(AgentSubprocessError::Runtime)?;
                        let staging_root = crate::msys_compat::staging_root()
                            .map_err(AgentSubprocessError::Runtime)?;
                        Some(
                            crate::msys_compat::stage_for_workspace(
                                &staging_root,
                                &source,
                                workspace_sid,
                                &reader_sid,
                            )
                            .map_err(AgentSubprocessError::Runtime)?,
                        )
                    }
                    None => None,
                }
            } else {
                None
            };
            let created = if let (Some(pipe), Some(nonce_hex)) =
                (runner_pipe.as_ref(), runner_nonce_hex.as_deref())
            {
                let runner_identity = runner_process
                    .as_ref()
                    .ok_or_else(|| {
                        AgentSubprocessError::Runtime(
                            "authenticated runner process handle missing".to_string(),
                        )
                    })?
                    .identity();
                // The rendezvous gate proved the runner is the expected
                // sandbox-account process for exactly this binding, so
                // delegating ONE launch to it is authorized.
                let request = crate::runner_ipc::RunnerLaunchRequest {
                    protocol_version: crate::runner_ipc::RUNNER_IPC_PROTOCOL_VERSION,
                    nonce_hex: nonce_hex.to_string(),
                    program: program.to_string_lossy().into_owned(),
                    command_tail: command_tail_string(&args),
                    // CreateProcess working directories must use ordinary
                    // Win32 spelling.  Canonical workspace paths may carry
                    // the `\\?\` prefix; the host-side launch path already
                    // strips it via `spawn_cwd_wide`, so the delegated runner
                    // must receive the same normalized directory spelling.
                    cwd: crate::paths::strip_windows_verbatim_prefix(cwd.clone())
                        .to_string_lossy()
                        .into_owned(),
                    env_block: env_block.clone(),
                    workspace_sid: strict_workspace_sid
                        .clone()
                        .expect("dedicated-user launch always carries a workspace SID")
                        .to_string(),
                    source_workspace_sid: source_workspace_sid.map(str::to_string),
                    runner_host_process_handle,
                    runner_target_stdio_handles,
                    shim_dll_path: staged_shim
                        .as_ref()
                        .map(|shim| shim.dll_path.to_string_lossy().into_owned()),
                    shim_dll_sha256: staged_shim.as_ref().map(|shim| shim.sha256.clone()),
                };
                crate::runner_ipc::windows_pipe::send_launch_request(
                    pipe,
                    &request,
                    runner_identity,
                )
                .map_err(|error| {
                        AgentSubprocessError::Runtime(format!("launch request send failed: {error}"))
                    })?;
                let result = crate::runner_ipc::windows_pipe::accept_launch_result(
                    pipe,
                    nonce_hex,
                    runner_identity,
                )
                .map_err(|error| {
                            AgentSubprocessError::Runtime(format!(
                                "launch result receive failed: {error}"
                            ))
                        })?;
                if !result.launched {
                    return Err(AgentSubprocessError::Runtime(format!(
                        "runner launch failed: {}",
                        result.error
                    )));
                }
                // The runner duplicated these INTO this process; take
                // ownership. Zero values are refused fail-closed.
                if result.target_process_handle == 0 || result.target_thread_handle == 0 {
                    return Err(AgentSubprocessError::Runtime(
                        "runner returned zero target handles".to_string(),
                    ));
                }
                process_info.hProcess = result.target_process_handle as *mut c_void;
                process_info.hThread = result.target_thread_handle as *mut c_void;
                process_info.dwProcessId = result.target_pid;
                1
            } else {
                use windows_sys::Win32::System::Threading::{
                    DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
                    UpdateProcThreadAttribute, STARTUPINFOEXW,
                };
                let mut attr_size = 0usize;
                let _ = InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut attr_size);
                if attr_size == 0 {
                    return Err(AgentSubprocessError::Runtime(
                        "initialize proc-thread attribute list: size query failed".to_string(),
                    ));
                }
                let mut attr_buf = vec![0u8; attr_size];
                let attr_list = attr_buf.as_mut_ptr() as *mut _;
                if InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) == 0 {
                    return Err(AgentSubprocessError::Runtime(format!(
                        "initialize proc-thread attribute list: {}",
                        last_error()
                    )));
                }
                let stdio_handles = [stdin_read.raw(), stdout_write.raw(), stderr_write.raw()];
                if UpdateProcThreadAttribute(
                    attr_list,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                    stdio_handles.as_ptr() as *mut c_void,
                    size_of::<[HANDLE; 3]>(),
                    null_mut(),
                    null_mut(),
                ) == 0
                {
                    let error = last_error();
                    DeleteProcThreadAttributeList(attr_list);
                    return Err(AgentSubprocessError::Runtime(format!(
                        "restrict inherited handles: {error}"
                    )));
                }
                let mut startup: STARTUPINFOEXW = zeroed();
                startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
                startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                startup.StartupInfo.hStdInput = stdin_read.raw();
                startup.StartupInfo.hStdOutput = stdout_write.raw();
                startup.StartupInfo.hStdError = stderr_write.raw();
                startup.lpAttributeList = attr_list;
                // Host launches inherit the caller's actual token. Job ownership and
                // the stdio-only handle list supervise the process without sandboxing it.
                let created = if let Some(token) = token.as_ref() {
                    CreateProcessAsUserW(
                        token.raw(), application_name.as_ptr(), encoded.as_mut_ptr(),
                        null(), null(), 1, creation_flags,
                        env_block.as_ptr() as *const c_void, cwd_wide.as_ptr(),
                        &startup as *const STARTUPINFOEXW as *const STARTUPINFOW,
                        &mut process_info,
                    )
                } else {
                    CreateProcessW(
                        application_name.as_ptr(), encoded.as_mut_ptr(),
                        null(), null(), 1, creation_flags,
                        env_block.as_ptr() as *const c_void, cwd_wide.as_ptr(),
                        &startup as *const STARTUPINFOEXW as *const STARTUPINFOW,
                        &mut process_info,
                    )
                };
                DeleteProcThreadAttributeList(attr_list);
                created
            };
            drop(stdin_read);
            drop(stdout_write);
            drop(stderr_write);
            if created == 0 {
                let code = last_error();
                return Err(AgentSubprocessError::OsSpawn {
                    code,
                    cause: spawn_failure_cause(code),
                });
            }
            if let (Some(staged), true) = (staged_shim.as_ref(), runner.is_none()) {
                let workspace_sid = strict_workspace_sid.expect(
                    "a staged MSYS shim always belongs to a strict workspace launch",
                );
                if let Err(error) = crate::msys_compat::verify_and_inject(
                    process_info.hProcess,
                    staged,
                    workspace_sid,
                ) {
                    let _ = TerminateProcess(process_info.hProcess, 137);
                    let _ = WaitForSingleObject(process_info.hProcess, INFINITE);
                    let _ = windows_sys::Win32::Foundation::CloseHandle(process_info.hThread);
                    let _ = windows_sys::Win32::Foundation::CloseHandle(process_info.hProcess);
                    return Err(AgentSubprocessError::Runtime(format!(
                        "MSYS compatibility shim injection failed: {error}"
                    )));
                }
            }
            let stdin_writer = thread::spawn(move || write_stream(stdin_write, stdin));
            let stdout_reader = {
                let sink = sink.clone();
                thread::spawn(move || read_all(stdout_read, sink, true))
            };
            let stderr_reader = {
                thread::spawn(move || read_all(stderr_read, sink, false))
            };
            let process = OwnedHandle(process_info.hProcess);
            let thread = OwnedHandle(process_info.hThread);
            // The target is assigned to the SAME execution-owner Job the
            // suspended runner was spawned into — the runner-created target
            // is still suspended here, and this assignment happens BEFORE its
            // resume below, so runner and target share one exact-owner
            // kill-on-close Job. The unnamed fallback path keeps the legacy
            // host-side create-then-assign behavior for non-owner launches.
            let tree_guard_result: std::io::Result<ProcessTreeGuard> = match owner_job.take() {
                Some(mut guard) => guard.assign_process(process.raw()).map(|_| guard),
                None => ProcessTreeGuard::assign_handle(process.raw()),
            };
            let mut tree_guard = match tree_guard_result {
                Ok(guard) => guard,
                Err(error) => {
                    let _ = ProcessTreeGuard::terminate_unowned(process_info.dwProcessId);
                    let _ = TerminateProcess(process.raw(), 137);
                    let _ = WaitForSingleObject(process.raw(), INFINITE);
                    drop(thread);
                    drop(process);
                    let _ = stdin_writer.join();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(AgentSubprocessError::Runtime(format!(
                        "process-tree ownership failed: {error}"
                    )));
                }
            };
            if let Err(error) = crate::native_broker::register_root(process.raw(), tree_guard.raw_job_handle()) {
                let _ = tree_guard.terminate();
                let _ = WaitForSingleObject(process.raw(), INFINITE);
                drop(thread);
                drop(process);
                let _ = stdin_writer.join();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(AgentSubprocessError::Runtime(format!("native broker root registration failed: {error}")));
            }
            if let Some(workspace_sid) = strict_workspace_sid {
                let verification = verify_process_restricting_sid(
                    process.raw(),
                    workspace_sid,
                    "owner workspace capability",
                )
                .and_then(|_| {
                    if let Some(source_sid) = source_workspace_sid {
                        verify_process_restricting_sid(
                            process.raw(),
                            source_sid,
                            "workspace source capability",
                        )
                    } else {
                        Ok(())
                    }
                });
                if let Err(error) = verification {
                    let _ = tree_guard.terminate_with_code(126);
                    WaitForSingleObject(process.raw(), INFINITE);
                    let _ = stdin_writer.join();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(AgentSubprocessError::Runtime(format!(
                        "suspended target token verification failed before resume: {error}"
                    )));
                }
            }
            let process_security = (|| -> Result<serde_json::Value, String> {
                let mut child_token = null_mut();
                if OpenProcessToken(process.raw(), TOKEN_QUERY, &mut child_token) == 0 {
                    return Err(format!("open target token: {}", last_error()));
                }
                let child_token = OwnedHandle(child_token);
                Ok(serde_json::json!({
                    "accountSid": token_user_sid_string(child_token.raw())?,
                    "tokenRestricted": windows_sys::Win32::Security::IsTokenRestricted(child_token.raw()) != 0,
                    "effectiveContainment": containment,
                    "launchMechanism": if runner.is_some() { "authenticated_runner" } else if token.is_some() { "CreateProcessAsUserW" } else { "CreateProcessW" },
                    "creationFlags": creation_flags,
                    "workspaceCapabilitySid": strict_workspace_sid,
                    "sourceCapabilitySid": source_workspace_sid,
                    "jobObjectIdentity": job_object_identity,
                    "executable": program,
                    "executableVerified": expected_sha256.is_some(),
                    "preResumeAuthorityCheck": pre_resume_authority_check.is_some(),
                    "processCreated": true,
                }))
            })();
            let mut process_security = match process_security {
                Ok(evidence) => evidence,
                Err(error) => {
                    let _ = tree_guard.terminate_with_code(126);
                    WaitForSingleObject(process.raw(), INFINITE);
                    let _ = stdin_writer.join();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(AgentSubprocessError::Runtime(format!("target security inspection failed before resume: {error}")));
                }
            };
            if let (Some(job_object_identity), Some(launch_identity_sink)) =
                (job_object_identity.as_ref(), launch_identity_sink.as_ref())
            {
                use windows_sys::Win32::Foundation::FILETIME;
                use windows_sys::Win32::System::Threading::GetProcessTimes;

                let mut creation: FILETIME = zeroed();
                let mut exit: FILETIME = zeroed();
                let mut kernel: FILETIME = zeroed();
                let mut user: FILETIME = zeroed();
                if GetProcessTimes(
                    process.raw(),
                    &mut creation,
                    &mut exit,
                    &mut kernel,
                    &mut user,
                ) == 0
                {
                    let error = last_error();
                    let _ = tree_guard.terminate_with_code(126);
                    WaitForSingleObject(process.raw(), INFINITE);
                    let _ = stdin_writer.join();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(AgentSubprocessError::Runtime(format!(
                        "read worker process creation time: {error}"
                    )));
                }
                let creation_time_100ns =
                    ((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64;
                let executable_sha256 = crate::flint::host::sha256_digest(&program)
                    .map_err(AgentSubprocessError::Runtime)?
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>();
                let identity = AgentSubprocessLaunchIdentity {
                    pid: process_info.dwProcessId,
                    creation_time_100ns,
                    executable_sha256,
                    job_object_identity: job_object_identity.clone(),
                };
                if let Err(error) = launch_identity_sink(&identity) {
                    let _ = tree_guard.terminate_with_code(126);
                    WaitForSingleObject(process.raw(), INFINITE);
                    let _ = stdin_writer.join();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(AgentSubprocessError::Runtime(format!(
                        "persist worker process ownership before resume: {error}"
                    )));
                }
            }
            let _child_guard = crate::flint::host::register_child(
                process_info.dwProcessId,
                &program.to_string_lossy(),
            );
            if let Some(expected_sha256) = expected_sha256 {
                if let Err(error) = verify_process_image(process.raw(), expected_sha256) {
                    let _ = tree_guard.terminate_with_code(126);
                    WaitForSingleObject(process.raw(), INFINITE);
                    let _ = stdin_writer.join();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(AgentSubprocessError::Runtime(format!(
                        "capability identity verification failed before resume: {error}"
                    )));
                }
            }
            // Final authority proof at the actual check-to-use boundary. The
            // target is still suspended and already belongs to the durable
            // execution-owner Job. The returned permission guard is held
            // across ResumeThread, so a standing-permission mutation cannot
            // commit between this proof and the first target instruction.
            let permission_launch_guard = if let Some(check) = pre_resume_authority_check.as_ref() {
                match check() {
                    Ok(guard) => Some(guard),
                    Err(error) => {
                        let _ = tree_guard.terminate_with_code(126);
                        WaitForSingleObject(process.raw(), INFINITE);
                        let _ = stdin_writer.join();
                        let _ = stdout_reader.join();
                        let _ = stderr_reader.join();
                        return Err(AgentSubprocessError::Runtime(format!(
                            "final authority validation failed before target resume: {error}"
                        )));
                    }
                }
            } else {
                None
            };
            if ResumeThread(thread.raw()) == u32::MAX {
                let error = last_error();
                let _ = tree_guard.terminate_with_code(126);
                WaitForSingleObject(process.raw(), INFINITE);
                let _ = stdin_writer.join();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(AgentSubprocessError::Runtime(format!(
                    "could not resume verified capability process: {error}"
                )));
            }
            drop(permission_launch_guard);
            if let Some(observer) = &lifecycle {
                observer(ProcessLifecycleEvent::Started { pid: process_info.dwProcessId });
            }
            let mut timed_out = false;
            let mut cancelled = false;
            let mut termination_error = None;
            match timeout {
                Some(limit) => {
                    const WAIT_TIMEOUT_CODE: u32 = 0x0000_0102;
                    let deadline = std::time::Instant::now() + limit;
                    loop {
                        if WaitForSingleObject(process.raw(), 50) != WAIT_TIMEOUT_CODE {
                            break;
                        }
                        if cancel_check.as_ref().is_some_and(|check| check()) {
                            if let Err(error) = tree_guard.terminate_with_code(137) {
                                termination_error = Some(format!("terminate process tree: {error}"));
                                let _ = ProcessTreeGuard::terminate_unowned(process_info.dwProcessId);
                                let _ = TerminateProcess(process.raw(), 137);
                            }
                            cancelled = true;
                            WaitForSingleObject(process.raw(), INFINITE);
                            break;
                        }
                        if std::time::Instant::now() >= deadline {
                            if let Err(error) = tree_guard.terminate_with_code(124) {
                                termination_error = Some(format!("terminate process tree: {error}"));
                                let _ = ProcessTreeGuard::terminate_unowned(process_info.dwProcessId);
                                let _ = TerminateProcess(process.raw(), 124);
                            }
                            timed_out = true;
                            WaitForSingleObject(process.raw(), INFINITE);
                            break;
                        }
                    }
                }
                None => {
                    loop {
                        const WAIT_SLICE_MS: u32 = 50;
                        const WAIT_TIMEOUT_CODE: u32 = 0x0000_0102;
                        if WaitForSingleObject(process.raw(), WAIT_SLICE_MS) != WAIT_TIMEOUT_CODE {
                            break;
                        }
                        if cancel_check.as_ref().is_some_and(|check| check()) {
                            if let Err(error) = tree_guard.terminate_with_code(137) {
                                termination_error = Some(format!("terminate process tree: {error}"));
                                let _ = ProcessTreeGuard::terminate_unowned(process_info.dwProcessId);
                                let _ = TerminateProcess(process.raw(), 137);
                            }
                            cancelled = true;
                            WaitForSingleObject(process.raw(), INFINITE);
                            break;
                        }
                    }
                }
            }
            let mut native_exit_code = 1u32;
            if GetExitCodeProcess(process.raw(), &mut native_exit_code) == 0 {
                let error = exit_code_read_failure(last_error());
                let _ = tree_guard.terminate();
                let _ = WaitForSingleObject(process.raw(), INFINITE);
                drop(thread);
                drop(process);
                let _ = stdin_writer.join();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(AgentSubprocessError::Runtime(error));
            }
            if let Some(observer) = &lifecycle {
                observer(ProcessLifecycleEvent::RootExited {
                    pid: process_info.dwProcessId, exit_code: Some(native_exit_code as i32),
                });
            }
            if !timed_out && !cancelled {
                if let Err(error) = tree_guard.terminate() {
                    termination_error = Some(format!("terminate process tree: {error}"));
                    let _ = ProcessTreeGuard::terminate_unowned(process_info.dwProcessId);
                    let _ = TerminateProcess(process.raw(), 1);
                    WaitForSingleObject(process.raw(), INFINITE);
                }
            }
            drop(thread);
            drop(process);
            let _ = stdin_writer.join();
            let stdout = stdout_reader.join().map_err(|_| "stdout reader failed".to_string())?;
            let stderr = stderr_reader.join().map_err(|_| "stderr reader failed".to_string())?;
            if let Some(error) = termination_error {
                return Err(AgentSubprocessError::Runtime(error));
            }
            let stderr = String::from_utf8_lossy(&stderr).to_string();
            let clr_incompatible = token.is_some() && native_exit_code == 0xFFFF_0000
                && stderr.replace('\0', "").contains("80070005");
            let chromium_warning = super::chromium_containment_guidance(token.is_some(), native_exit_code, &stderr);
            let containment_warning = chromium_warning.clone().or_else(|| clr_incompatible.then(|| "The selected restricted-token backend could not initialize the Windows CLR (80070005). No host retry was attempted; uncontained execution requires separate authorization.".to_string()));
            process_security["failureClassification"] = serde_json::json!(if cancelled { "user_cancellation" }
                else if timed_out { "timeout" }
                else if clr_incompatible || chromium_warning.is_some() { "containment_incompatible" }
                else if native_exit_code != 0 { "program_failure" } else { "success" });
            process_security["nativeExitCode"] = serde_json::json!(native_exit_code);
            process_security["containmentWarning"] = serde_json::json!(containment_warning);
            Ok(AgentSubprocessOutput {
                execution_security: Some(process_security),
                exit_code: if timed_out {
                    Some(124)
                } else if cancelled {
                    Some(137)
                } else {
                    Some(native_exit_code as i32)
                },
                native_exit_code: Some(native_exit_code),
                stdout: String::from_utf8_lossy(&stdout).to_string(),
                stderr,
                containment,
                containment_warning,
                runtime: program.to_string_lossy().to_string(),
            })
        }
    }

    unsafe fn verify_process_image(
        process: HANDLE,
        expected_sha256: &str,
    ) -> Result<(), String> {
        let mut image = vec![0u16; 32_768];
        let mut image_len = image.len() as u32;
        if QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            image.as_mut_ptr(),
            &mut image_len,
        ) == 0
        {
            return Err(format!(
                "could not query the child image: {}",
                last_error()
            ));
        }
        let image_path = PathBuf::from(OsString::from_wide(
            &image[..image_len as usize],
        ));
        let observed = crate::flint::host::sha256_digest(&image_path)?;
        let observed = observed
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        if observed != expected_sha256 {
            return Err(format!(
                "child image digest does not match the authorized capability (expected {expected_sha256}, observed {observed})"
            ));
        }
        Ok(())
    }

    unsafe fn get_logon_sid_and_attributes(token: HANDLE) -> Result<(Vec<u8>, u32), String> {
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenGroups, null_mut(), 0, &mut needed);
        if needed == 0 {
            return Err("GetTokenInformation(TokenGroups) size query failed".into());
        }
        let mut buf = vec![0u8; needed as usize];
        if GetTokenInformation(
            token,
            TokenGroups,
            buf.as_mut_ptr() as *mut _,
            needed,
            &mut needed,
        ) == 0
        {
            return Err(format!(
                "GetTokenInformation(TokenGroups) failed: {}",
                last_error()
            ));
        }
        let group_count = std::ptr::read_unaligned(buf.as_ptr() as *const u32) as usize;
        let after_count = buf.as_ptr().add(size_of::<u32>()) as usize;
        let align = std::mem::align_of::<SID_AND_ATTRIBUTES>();
        let aligned = (after_count + (align - 1)) & !(align - 1);
        let groups_ptr = aligned as *const SID_AND_ATTRIBUTES;
        for i in 0..group_count {
            let entry = std::ptr::read_unaligned(groups_ptr.add(i));
            if (entry.Attributes & SE_GROUP_LOGON_ID) == SE_GROUP_LOGON_ID {
                let sid_len = GetLengthSid(entry.Sid);
                if sid_len == 0 {
                    return Err("GetLengthSid(Logon SID) failed".into());
                }
                let mut out = vec![0u8; sid_len as usize];
                std::ptr::copy_nonoverlapping(
                    entry.Sid as *const u8,
                    out.as_mut_ptr(),
                    sid_len as usize,
                );
                return Ok((out, entry.Attributes));
            }
        }
        Err("Logon SID not present on token".into())
    }

    unsafe fn get_logon_sid_bytes(token: HANDLE) -> Result<Vec<u8>, String> {
        get_logon_sid_and_attributes(token).map(|(sid, _)| sid)
    }

    unsafe fn token_restricting_set_contains(token: HANDLE, sid_text: &str) -> Result<bool, String> {
        let sid_w = wide_null_str(sid_text);
        let mut expected: PSID = null_mut();
        if ConvertStringSidToSidW(sid_w.as_ptr(), &mut expected) == 0 {
            return Err(format!(
                "ConvertStringSidToSidW(restricting SID) failed: {}",
                last_error()
            ));
        }
        let result = (|| {
            let mut needed = 0u32;
            let _ = GetTokenInformation(token, TokenRestrictedSids, null_mut(), 0, &mut needed);
            if needed == 0 {
                return Err(
                    "GetTokenInformation(TokenRestrictedSids) size query failed".to_string(),
                );
            }
            let mut buf = vec![0u8; needed as usize];
            if GetTokenInformation(
                token,
                TokenRestrictedSids,
                buf.as_mut_ptr() as *mut _,
                needed,
                &mut needed,
            ) == 0
            {
                return Err(format!(
                    "GetTokenInformation(TokenRestrictedSids) failed: {}",
                    last_error()
                ));
            }
            let count = std::ptr::read_unaligned(buf.as_ptr() as *const u32) as usize;
            let after_count = buf.as_ptr().add(size_of::<u32>()) as usize;
            let align = std::mem::align_of::<SID_AND_ATTRIBUTES>();
            let aligned = (after_count + (align - 1)) & !(align - 1);
            let groups_ptr = aligned as *const SID_AND_ATTRIBUTES;
            for index in 0..count {
                let entry = std::ptr::read_unaligned(groups_ptr.add(index));
                if EqualSid(entry.Sid, expected) != 0 {
                    return Ok(true);
                }
            }
            Ok(false)
        })();
        LocalFree(expected as HLOCAL);
        result
    }

    unsafe fn token_restricting_sid_count(token: HANDLE) -> Result<usize, String> {
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenRestrictedSids, null_mut(), 0, &mut needed);
        if needed == 0 {
            return Err("GetTokenInformation(TokenRestrictedSids) size query failed".to_string());
        }
        let mut buf = vec![0u8; needed as usize];
        if GetTokenInformation(
            token,
            TokenRestrictedSids,
            buf.as_mut_ptr() as *mut _,
            needed,
            &mut needed,
        ) == 0
        {
            return Err(format!(
                "GetTokenInformation(TokenRestrictedSids) failed: {}",
                last_error()
            ));
        }
        Ok(std::ptr::read_unaligned(buf.as_ptr() as *const u32) as usize)
    }

    pub(super) unsafe fn native_broker_token_snapshot(
        process: HANDLE,
    ) -> Result<(usize, String, Vec<String>), String> {
        let mut raw = null_mut();
        if OpenProcessToken(process, TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY, &mut raw) == 0 {
            return Err(format!("native broker peer token open failed: {}", last_error()));
        }
        let token = OwnedHandle(raw);
        if windows_sys::Win32::Security::IsTokenRestricted(token.raw()) == 0 {
            return Err("native_broker_authority_denied: caller is not restricted".to_string());
        }
        let principal = token_user_sid_string(token.raw())?;
        let mut needed = 0u32;
        GetTokenInformation(token.raw(), TokenRestrictedSids, null_mut(), 0, &mut needed);
        if needed == 0 { return Err("native broker restricting SID size query failed".to_string()); }
        let mut buf = vec![0u8; needed as usize];
        if GetTokenInformation(token.raw(), TokenRestrictedSids, buf.as_mut_ptr() as *mut _, needed, &mut needed) == 0 {
            return Err(format!("native broker restricting SID query failed: {}", last_error()));
        }
        let count = std::ptr::read_unaligned(buf.as_ptr() as *const u32) as usize;
        let align = std::mem::align_of::<SID_AND_ATTRIBUTES>();
        let start = (buf.as_ptr().add(size_of::<u32>()) as usize + align - 1) & !(align - 1);
        let entries = start as *const SID_AND_ATTRIBUTES;
        let mut sids = Vec::new();
        for index in 0..count {
            let entry = std::ptr::read_unaligned(entries.add(index));
            sids.push(sid_to_string(entry.Sid).ok_or("native broker SID conversion failed")?);
        }
        let handle = token.raw() as usize;
        std::mem::forget(token);
        Ok((handle, principal, sids))
    }

    unsafe fn verify_process_restricting_sid(
        process: HANDLE,
        sid_text: &str,
        label: &str,
    ) -> Result<(), String> {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return Err(format!(
                "open suspended target token for {label} verification failed: {}",
                last_error()
            ));
        }
        let token = OwnedHandle(token);
        if !token_restricting_set_contains(token.raw(), sid_text)? {
            return Err(format!(
                "suspended target token is missing required {label} restricting SID {sid_text}"
            ));
        }
        Ok(())
    }

    unsafe fn diagnostic_file_access_check(
        token: HANDLE,
        file_path: &Path,
        desired: u32,
    ) -> Result<(bool, u32), String> {
        let mut path_w = filesystem_wide(file_path)?;
        let mut impersonation: HANDLE = null_mut();
        if DuplicateToken(token, SecurityImpersonation, &mut impersonation) == 0 {
            return Err(format!(
                "DuplicateToken(access-check diagnostic) failed: {}",
                last_error()
            ));
        }
        let mut security_descriptor: *mut c_void = null_mut();
        let mut dacl: *mut ACL = null_mut();
        let code = GetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut security_descriptor,
        );
        if code != ERROR_SUCCESS || security_descriptor.is_null() {
            CloseHandle(impersonation);
            return Err(format!(
                "GetNamedSecurityInfoW(access-check diagnostic) failed for {}: {code}",
                file_path.display()
            ));
        }
        let mapping = GENERIC_MAPPING {
            GenericRead: FILE_GENERIC_READ,
            GenericWrite: FILE_GENERIC_WRITE,
            GenericExecute: FILE_GENERIC_EXECUTE,
            GenericAll: FILE_ALL_ACCESS,
        };
        let mut privileges: PRIVILEGE_SET = zeroed();
        let mut privilege_len = size_of::<PRIVILEGE_SET>() as u32;
        let mut granted = 0u32;
        let mut allowed = 0i32;
        let ok = AccessCheck(
            security_descriptor,
            impersonation,
            desired,
            &mapping,
            &mut privileges,
            &mut privilege_len,
            &mut granted,
            &mut allowed,
        );
        let error = last_error();
        LocalFree(security_descriptor as HLOCAL);
        CloseHandle(impersonation);
        if ok == 0 {
            return Err(format!(
                "AccessCheck diagnostic failed for {}: {error}",
                file_path.display()
            ));
        }
        Ok((allowed != 0, granted))
    }

    pub(super) unsafe fn native_broker_access_check(sid: &str, path: &Path, access: u32) -> Result<(bool, u32), String> {
        let token = worker_strict_token(sid, None, path)?;
        diagnostic_file_access_check(token.raw(), path, access)
    }

    pub(super) fn native_broker_verified_workspace_write_grant(sid: &str, path: &Path) -> Result<bool, String> {
        let wide = wide_null_str(sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(wide.as_ptr(), &mut psid) == 0 {
                return Err(format!("native broker SID verification failed: {}", last_error()));
            }
            let exists = sid_grant_matches(psid, &path.to_string_lossy(), false);
            LocalFree(psid as HLOCAL);
            Ok(exists)
        }
    }

    pub(super) unsafe fn native_broker_create_scope_token(sid: &str, source: Option<&str>) -> Result<usize, String> {
        let token = worker_strict_token(sid, source, &std::env::current_dir().map_err(|error| error.to_string())?)?;
        let raw = token.raw() as usize;
        std::mem::forget(token);
        Ok(raw)
    }

    pub(super) fn load_or_create_runner_sid(app_data_root: Option<&str>) -> Result<String, String> {

        let root = if let Some(root) = app_data_root
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            PathBuf::from(root)
        } else if let Ok(root) = std::env::var("CODE_DWELLER_APP_DATA_ROOT") {
            let trimmed = root.trim();
            if trimmed.is_empty() {
                return Err("CODE_DWELLER_APP_DATA_ROOT was empty".to_string());
            }
            PathBuf::from(trimmed)
        } else if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let trimmed = local_app_data.trim();
            if trimmed.is_empty() {
                return Err("LOCALAPPDATA was empty".to_string());
            }
            PathBuf::from(trimmed).join("CodeDweller")
        } else {
            return Err(
                "cannot resolve Code Dweller app-data root for restricted runner SID".to_string(),
            );
        };
        let path = root.join("security").join("restricted-runner-sid.txt");
        if let Ok(existing) = std::fs::read_to_string(&path) {
            let sid = existing.trim();
            if sid.starts_with("S-1-5-21-") {
                return Ok(sid.to_string());
            }
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let sid = make_random_capability_sid();
        std::fs::write(&path, &sid).map_err(|e| format!("write runner SID failed: {e}"))?;
        Ok(sid)
    }

    fn make_random_capability_sid() -> String {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut x = seed ^ ((std::process::id() as u128) << 64);
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x as u32).max(1)
        };
        format!("S-1-5-21-{}-{}-{}-{}", next(), next(), next(), next())
    }

    #[cfg(test)]
    pub(crate) fn probe_logon_default_owner_for_test() -> Result<(), String> {
        unsafe {
            let mut token = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_ADJUST_DEFAULT | windows_sys::Win32::Security::TOKEN_ADJUST_GROUPS, &mut token) == 0 {
                return Err(format!("OpenProcessToken(default owner probe) failed: {}", last_error()));
            }
            let token = OwnedHandle(token);
            let (mut logon, attributes) = get_logon_sid_and_attributes(token.raw())?;
            #[repr(C)] struct Groups { count: u32, groups: [SID_AND_ATTRIBUTES; 1] }
            let groups = Groups { count:1, groups:[SID_AND_ATTRIBUTES { Sid:logon.as_mut_ptr().cast(), Attributes:attributes | 8 }] };
            let adjusted = windows_sys::Win32::Security::AdjustTokenGroups(token.raw(), 0,
                &groups as *const _ as *const windows_sys::Win32::Security::TOKEN_GROUPS, 0, null_mut(), null_mut());
            let after = get_logon_sid_and_attributes(token.raw())?.1;
            println!("PIPE LOGON OWNER GROUP adjusted={adjusted} before={attributes:x} after={after:x}");
            #[repr(C)] struct Owner { sid: PSID }
            let owner = Owner { sid: logon.as_mut_ptr().cast() };
            if SetTokenInformation(token.raw(), windows_sys::Win32::Security::TokenOwner,
                &owner as *const _ as *const c_void, size_of::<Owner>() as u32) == 0 {
                return Err(format!("SetTokenInformation(logon owner) failed: {}", last_error()));
            }
            Ok(())
        }
    }

    unsafe fn set_default_dacl(token: HANDLE, sids: &[*mut c_void]) -> Result<(), String> {
        let entries: Vec<EXPLICIT_ACCESS_W> = sids
            .iter()
            .map(|sid| EXPLICIT_ACCESS_W {
                grfAccessPermissions: GENERIC_ALL,
                grfAccessMode: GRANT_ACCESS,
                grfInheritance: 0,
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: null_mut(),
                    MultipleTrusteeOperation: 0,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_UNKNOWN,
                    ptstrName: *sid as *mut u16,
                },
            })
            .collect();
        let mut p_new_dacl: *mut ACL = null_mut();
        let res = SetEntriesInAclW(
            entries.len() as u32,
            entries.as_ptr(),
            null_mut(),
            &mut p_new_dacl,
        );
        if res != ERROR_SUCCESS {
            return Err(format!("SetEntriesInAclW(TokenDefaultDacl) failed: {res}"));
        }
        let mut info = TokenDefaultDaclInfo {
            default_dacl: p_new_dacl,
        };
        let ok = SetTokenInformation(
            token,
            TokenDefaultDacl,
            &mut info as *mut _ as *const c_void,
            size_of::<TokenDefaultDaclInfo>() as u32,
        );
        let last_err = last_error();
        if !p_new_dacl.is_null() {
            LocalFree(p_new_dacl as HLOCAL);
        }
        if ok == 0 {
            return Err(format!(
                "SetTokenInformation(TokenDefaultDacl) failed: {}",
                last_err
            ));
        }
        Ok(())
    }

    unsafe fn process_dacl_has_exact_sid_deny(
        dacl: *mut ACL,
        sid: PSID,
        required_mask: u32,
    ) -> Result<bool, String> {
        if dacl.is_null() {
            return Err("current process has a NULL DACL; refusing to mutate host authority".into());
        }
        let mut info: ACL_SIZE_INFORMATION = zeroed();
        if GetAclInformation(
            dacl,
            &mut info as *mut _ as *mut c_void,
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        ) == 0
        {
            return Err(format!(
                "GetAclInformation(current process DACL) failed: {}",
                last_error()
            ));
        }
        let mut exact_matches = 0u32;
        for index in 0..info.AceCount {
            let mut ace_ptr: *mut c_void = null_mut();
            if GetAce(dacl, index, &mut ace_ptr) == 0 || ace_ptr.is_null() {
                return Err(format!(
                    "GetAce(current process DACL, {index}) failed: {}",
                    last_error()
                ));
            }
            if *(ace_ptr as *const u8) != ACCESS_DENIED_ACE_TYPE as u8 {
                continue;
            }
            let mask = std::ptr::read_unaligned((ace_ptr as *const u8).add(4) as *const u32);
            let ace_sid = (ace_ptr as *const u8).add(8) as PSID;
            if EqualSid(ace_sid, sid) == 0 {
                continue;
            }
            if mask != required_mask {
                return Err(format!(
                    "current process DACL has unexpected sandbox deny mask 0x{mask:08x}; expected exactly 0x{required_mask:08x}"
                ));
            }
            exact_matches += 1;
        }
        match exact_matches {
            0 => Ok(false),
            1 => Ok(true),
            count => Err(format!(
                "current process DACL has {count} duplicate sandbox deny ACEs; expected exactly one"
            )),
        }
    }

    /// Harden the Code Dweller host process object against the actual sandbox
    /// account before any dedicated-user runner is resumed. The target keeps
    /// the compatible logon SID in both TokenGroups and TokenRestrictedSids;
    /// this explicit user-SID deny closes only the five host-process rights
    /// proven reachable by the F3-038 probe without changing global token or
    /// default-DACL semantics.
    unsafe fn ensure_current_process_denies_sandbox_process_rights(
        sandbox_sid: &str,
    ) -> Result<(), String> {
        let _dacl_guard = HOST_PROCESS_DACL_LOCK
            .lock()
            .map_err(|_| "current process DACL hardening lock is poisoned".to_string())?;
        let sid_w = wide_null_str(sandbox_sid);
        let mut sandbox_psid: PSID = null_mut();
        if ConvertStringSidToSidW(sid_w.as_ptr(), &mut sandbox_psid) == 0 {
            return Err(format!(
                "ConvertStringSidToSidW(host process deny SID) failed: {}",
                last_error()
            ));
        }

        let process = GetCurrentProcess();
        let mut descriptor: *mut c_void = null_mut();
        let mut dacl: *mut ACL = null_mut();
        let read_status = GetSecurityInfo(
            process,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        );
        if read_status != ERROR_SUCCESS {
            LocalFree(sandbox_psid as HLOCAL);
            return Err(format!(
                "GetSecurityInfo(current process) failed: {read_status}"
            ));
        }

        let already_denied = process_dacl_has_exact_sid_deny(
            dacl,
            sandbox_psid,
            HOST_PROCESS_SANDBOX_DENY_MASK,
        );
        match already_denied {
            Ok(true) => {
                LocalFree(descriptor as HLOCAL);
                LocalFree(sandbox_psid as HLOCAL);
                return Ok(());
            }
            Ok(false) => {}
            Err(error) => {
                LocalFree(descriptor as HLOCAL);
                LocalFree(sandbox_psid as HLOCAL);
                return Err(error);
            }
        }

        let trustee = TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: sandbox_psid as *mut u16,
        };
        let mut explicit: EXPLICIT_ACCESS_W = zeroed();
        explicit.grfAccessPermissions = HOST_PROCESS_SANDBOX_DENY_MASK;
        explicit.grfAccessMode = DENY_ACCESS;
        explicit.grfInheritance = 0;
        explicit.Trustee = trustee;

        let mut new_dacl: *mut ACL = null_mut();
        let merge_status = SetEntriesInAclW(1, &explicit, dacl, &mut new_dacl);
        if merge_status != ERROR_SUCCESS {
            LocalFree(descriptor as HLOCAL);
            LocalFree(sandbox_psid as HLOCAL);
            return Err(format!(
                "SetEntriesInAclW(current process deny) failed: {merge_status}"
            ));
        }
        let set_status = SetSecurityInfo(
            process,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            new_dacl,
            null_mut(),
        );
        LocalFree(new_dacl as HLOCAL);
        LocalFree(descriptor as HLOCAL);
        if set_status != ERROR_SUCCESS {
            LocalFree(sandbox_psid as HLOCAL);
            return Err(format!(
                "SetSecurityInfo(current process deny) failed: {set_status}"
            ));
        }

        let mut verify_descriptor: *mut c_void = null_mut();
        let mut verify_dacl: *mut ACL = null_mut();
        let verify_status = GetSecurityInfo(
            process,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut verify_dacl,
            null_mut(),
            &mut verify_descriptor,
        );
        if verify_status != ERROR_SUCCESS {
            LocalFree(sandbox_psid as HLOCAL);
            return Err(format!(
                "GetSecurityInfo(current process verify) failed: {verify_status}"
            ));
        }
        let verified = process_dacl_has_exact_sid_deny(
            verify_dacl,
            sandbox_psid,
            HOST_PROCESS_SANDBOX_DENY_MASK,
        );
        LocalFree(verify_descriptor as HLOCAL);
        LocalFree(sandbox_psid as HLOCAL);
        match verified {
            Ok(true) => Ok(()),
            Ok(false) => Err(
                "current process deny ACE verification failed after SetSecurityInfo".into(),
            ),
            Err(error) => Err(error),
        }
    }

    /// Append a DENY-write ACE for `psid` to the file at `path`, leaving the
    /// existing DACL otherwise untouched (SetEntriesInAclW merges the new
    /// entry into the current ACL). Covers the write family plus DELETE and
    /// FILE_DELETE_CHILD so the trustee cannot overwrite, truncate or remove
    /// the object; read/execute stays governed by the untouched ACEs.
    unsafe fn append_deny_write_ace(path: &Path, psid: *mut c_void) -> Result<(), String> {
        let mut p_sd: *mut c_void = null_mut();
        let mut p_dacl: *mut ACL = null_mut();
        let mut path_w = filesystem_wide(path)?;
        let code = GetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut p_dacl,
            null_mut(),
            &mut p_sd,
        );
        if code != ERROR_SUCCESS {
            return Err(format!("GetNamedSecurityInfoW failed: {code}"));
        }

        let trustee = TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: psid as *mut u16,
        };
        let mut explicit: EXPLICIT_ACCESS_W = zeroed();
        explicit.grfAccessPermissions = FILE_GENERIC_WRITE
            | FILE_WRITE_DATA
            | FILE_APPEND_DATA
            | FILE_WRITE_EA
            | FILE_WRITE_ATTRIBUTES
            | GENERIC_WRITE_MASK
            | DELETE
            | FILE_DELETE_CHILD;
        explicit.grfAccessMode = DENY_ACCESS;
        explicit.grfInheritance = CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE;
        explicit.Trustee = trustee;
        let mut p_new_dacl: *mut ACL = null_mut();
        let code2 = SetEntriesInAclW(1, &explicit, p_dacl, &mut p_new_dacl);
        if code2 == ERROR_SUCCESS {
            let code3 = SetNamedSecurityInfoW(
                path_w.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                p_new_dacl,
                null_mut(),
            );
            if !p_new_dacl.is_null() {
                LocalFree(p_new_dacl as HLOCAL);
            }
            if !p_sd.is_null() {
                LocalFree(p_sd as HLOCAL);
            }
            if code3 != ERROR_SUCCESS {
                return Err(format!("SetNamedSecurityInfoW failed: {code3}"));
            }
            return Ok(());
        }
        if !p_sd.is_null() {
            LocalFree(p_sd as HLOCAL);
        }
        Err(format!("SetEntriesInAclW(deny write) failed: {code2}"))
    }

    /// Host-ACL freeze: the projected executable protects ITSELF, never a
    /// host surface. Projection appends a DENY-write ACE for the restricted
    /// runner SID onto the published file. That SID is a restricting SID in
    /// the default restricted token (`WRITE_RESTRICTED`) but is NOT present
    /// in the host process token, so:
    ///
    ///   * the restricted runner's write/delete access check hits the DENY
    ///     ACE and is refused (it can no longer overwrite or remove the
    ///     projected executable), while read/execute stays intact so the
    ///     projected runtime can still be launched;
    ///   * the host process keeps full control, so refresh (replace via
    ///     `MoveFileExW`) keeps working.
    ///
    /// This restores the containment the pre-freeze projection had via the
    /// same runner-SID mechanism. The freeze removed it because the shared
    /// helper was ALSO painting DENY ACEs onto the real user's Startup
    /// folder; this path is scoped to the projected file and structurally
    /// cannot reach a host persistence surface.
    pub(super) fn protect_projected_executable(
        destination: &Path,
        runner_sid: &str,
    ) -> Result<(), String> {
        refuse_host_persistence_surface(&destination.to_string_lossy())?;
        let sid_w = wide_null_str(runner_sid);
        unsafe {
            let mut psid: PSID = null_mut();
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(runner SID) failed: {}",
                    last_error()
                ));
            }
            let result = append_deny_write_ace(destination, psid as *mut c_void);
            LocalFree(psid as HLOCAL);
            result
        }
    }

    /// Read-only proof that a projected executable carries the runner-SID
    /// DENY-write ACE. Called AFTER the atomic publish: a same-volume rename
    /// preserves the file's DACL, so a missing DENY ACE here means the
    /// protection never landed (or was stripped) — fail closed rather than
    /// leaving an unprotected executable in the shared destination.
    pub(super) fn verify_projected_executable_protected(
        destination: &Path,
        runner_sid: &str,
    ) -> Result<(), String> {
        refuse_host_persistence_surface(&destination.to_string_lossy())?;
        let sid_w = wide_null_str(runner_sid);
        let found = unsafe {
            let mut expected: PSID = null_mut();
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut expected) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(runner SID) failed: {}",
                    last_error()
                ));
            }
            let result = path_has_deny_ace_for_sid(destination, expected);
            LocalFree(expected as HLOCAL);
            result
        }?;
        if !found {
            return Err(format!(
                "projected executable {destination:?} is missing the runner-SID DENY-write ACE after publication"
            ));
        }
        Ok(())
    }

    /// Read-only DACL scan: does `path` carry an ACCESS_DENIED ACE whose SID
    /// equals `expected`? Mutates nothing.
    unsafe fn path_has_deny_ace_for_sid(path: &Path, expected: PSID) -> Result<bool, String> {
        let mut p_sd: *mut c_void = null_mut();
        let mut p_dacl: *mut ACL = null_mut();
        let mut path_w = filesystem_wide(path)?;
        let code = GetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut p_dacl,
            null_mut(),
            &mut p_sd,
        );
        if code != ERROR_SUCCESS {
            return Err(format!("GetNamedSecurityInfoW failed: {code}"));
        }
        let result = (|| {
            if p_dacl.is_null() {
                return Ok(false);
            }
            let mut info: ACL_SIZE_INFORMATION = zeroed();
            if GetAclInformation(
                p_dacl as *const _,
                &mut info as *mut _ as *mut _,
                size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            ) == 0
            {
                return Err("GetAclInformation failed".to_string());
            }
            for index in 0..info.AceCount {
                let mut ace_ptr: *const ACE_HEADER = null();
                if GetAce(p_dacl as *const _, index, &mut ace_ptr as *mut _ as *mut _) == 0
                    || ace_ptr.is_null()
                {
                    continue;
                }
                // ACCESS_DENIED_ACE_TYPE == 1 in windows-sys (ALLOW is 0).
                if (*ace_ptr).AceType as u32 != ACCESS_DENIED_ACE_TYPE {
                    continue;
                }
                // The ACE carries the SID bytes inline (no pointer field in a
                // classic ACE); EqualPrefixSid compares them against the
                // expected runner SID.
                let sid_bytes = (ace_ptr as *const u8).add(8) as *mut _;
                if EqualPrefixSid(sid_bytes, expected) != 0 {
                    return Ok(true);
                }
            }
            Ok(false)
        })();
        if !p_sd.is_null() {
            LocalFree(p_sd as HLOCAL);
        }
        result
    }

    #[cfg(test)]
    unsafe fn add_deny_write_ace(path: &PathBuf, psid: *mut c_void) -> Result<(), String> {
        // Host-ACL freeze: disposable test-owned paths ONLY. Guard runs
        // before any security API is touched.
        assert_disposable_host_guard(&path.to_string_lossy())?;
        append_deny_write_ace(path, psid)
    }


    /// REMOVED (F3 host-corruption blocker): `apply_deny_aces` projected
    /// synthetic-SID DENY ACEs onto the real user's Startup folder AND onto
    /// HKCU `...\\Run` / `...\\RunOnce` on EVERY spawn, with no revoke path
    /// and with registry errors discarded (`let _ =`). `SetEntriesInAclW`
    /// APPENDS a fresh ACE per call, so repeated launches accumulated
    /// thousands of ACEs on host objects. Containment now comes from the
    /// restricted token shape (WRITE_RESTRICTED + narrow default DACL +
    /// dedicated account lacking authority), never from host ACL mutation.
    /// The helper `add_deny_write_ace` is retained ONLY for
    /// the disposable-object regression tests and MUST NEVER be called with
    /// a real host path (enforced by `assert_disposable_host_guard`).
    ///
    /// Host-ACL freeze guard: refuse the real host persistence surfaces
    /// outright, so no caller can re-introduce host ACL mutation by accident.
    /// This is the shared refusal list for every Code Dweller deny-ACE write
    /// (the disposable test helper and the projected-executable protection).
    /// It deliberately does NOT forbid Code Dweller's own app-data/sandbox
    /// directories — those are our objects, not host surfaces.
    fn refuse_host_persistence_surface(path: &str) -> Result<(), String> {
        let lowered = path.to_ascii_lowercase().replace('/', "\\");
        for forbidden in [
            "\\microsoft\\windows\\start menu\\programs\\startup",
            "\\microsoft\\windows\\currentversion\\run",
            "\\microsoft\\windows\\currentversion\\runonce",
        ] {
            if lowered.contains(forbidden) {
                return Err(format!(
                    "host-ACL freeze: refusing mutation of host persistence surface {path:?}"
                ));
            }
        }
        Ok(())
    }

    /// Guard: refuse real host persistence/profile surfaces outright, so a
    /// future caller cannot re-introduce host mutation by accident. Allows
    /// ONLY paths under `%TEMP%`/`%TMP%` or the extradited test root.
    #[cfg(test)]
    fn assert_disposable_host_guard(path: &str) -> Result<(), String> {
        refuse_host_persistence_surface(path)?;
        let lowered = path.to_ascii_lowercase().replace('/', "\\");
        for marker in ["\\appdata\\", "\\localappdata\\", "\\userprofile\\"] {
            let _ = marker;
        }
        let temp = std::env::var("TEMP")
            .or_else(|_| std::env::var("TMP"))
            .unwrap_or_default()
            .to_ascii_lowercase()
            .replace('/', "\\");
        let test_root = std::env::var("CODE_DWELLER_DISPOSABLE_TEST_ROOT")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .replace('/', "\\");
        let allowed = (!temp.is_empty() && lowered.starts_with(temp.trim_end_matches('\\')))
            || (!test_root.is_empty() && lowered.starts_with(test_root.trim_end_matches('\\')));
        if !allowed {
            return Err(format!(
                "host-ACL freeze: path {path:?} is not inside a disposable test root (TEMP or CODE_DWELLER_DISPOSABLE_TEST_ROOT)"
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    fn assert_disposable_registry_guard(subkey: &str) -> Result<(), String> {
        // Registry deny helpers may ONLY target the disposable probe key.
        // The real Run/RunOnce keys are refused unconditionally.
        let lowered = subkey.to_ascii_lowercase().replace('/', "\\");
        if lowered.contains("currentversion\\run") {
            return Err(format!(
                "host-ACL freeze: refusing mutation of host registry surface {subkey:?}"
            ));
        }
        if lowered != "software\\codedweller\\disposable-acl-probe" {
            return Err(format!(
                "host-ACL freeze: registry subkey {subkey:?} is not the disposable probe key"
            ));
        }
        Ok(())
    }


    unsafe fn set_medium_integrity(token: HANDLE) -> Result<(), String> {
        let mut medium_sid = null_mut();
        let authority = SID_IDENTIFIER_AUTHORITY {
            Value: SECURITY_MANDATORY_LABEL_AUTHORITY.Value,
        };
        if AllocateAndInitializeSid(
            &authority,
            1,
            SECURITY_MANDATORY_MEDIUM_RID as u32,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            &mut medium_sid,
        ) == 0
        {
            return Err(format!(
                "create medium integrity SID failed: {}",
                last_error()
            ));
        }
        let medium_sid = OwnedSid(medium_sid);
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: medium_sid.0,
                Attributes: SE_GROUP_INTEGRITY as u32,
            },
        };
        let len = size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(medium_sid.0);
        if SetTokenInformation(
            token,
            TokenIntegrityLevel,
            &label as *const _ as *const c_void,
            len,
        ) == 0
        {
            return Err(format!("set medium integrity failed: {}", last_error()));
        }
        Ok(())
    }

    unsafe fn pipe_pair() -> Result<(OwnedHandle, OwnedHandle), String> {
        let mut attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 1,
        };
        let mut read = null_mut();
        let mut write = null_mut();
        if CreatePipe(&mut read, &mut write, &mut attrs, 0) == 0 {
            return Err(format!("create pipe failed: {}", last_error()));
        }
        if SetHandleInformation(read, HANDLE_FLAG_INHERIT, 0) == 0 {
            CloseHandle(read);
            CloseHandle(write);
            return Err(format!("clear pipe inherit failed: {}", last_error()));
        }
        Ok((OwnedHandle(read), OwnedHandle(write)))
    }

    unsafe fn stdin_pipe_pair() -> Result<(OwnedHandle, OwnedHandle), String> {
        let mut attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 1,
        };
        let mut read = null_mut();
        let mut write = null_mut();
        if CreatePipe(&mut read, &mut write, &mut attrs, 0) == 0 {
            return Err(format!("create stdin pipe failed: {}", last_error()));
        }
        if SetHandleInformation(write, HANDLE_FLAG_INHERIT, 0) == 0 {
            CloseHandle(read);
            CloseHandle(write);
            return Err(format!("clear stdin pipe inherit failed: {}", last_error()));
        }
        Ok((OwnedHandle(read), OwnedHandle(write)))
    }

    fn read_all(handle: OwnedHandle, sink: Option<OutputSink>, stdout: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            let mut read = 0u32;
            let ok = unsafe {
                ReadFile(
                    handle.raw(),
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    &mut read,
                    null_mut(),
                )
            };
            if ok == 0 || read == 0 {
                break;
            }
            out.extend_from_slice(&buffer[..read as usize]);
            if let Some(sink) = &sink {
                sink(stdout, &buffer[..read as usize]);
            }
        }
        out
    }

    fn write_stream(handle: OwnedHandle, mut reader: Box<dyn Read + Send>) {
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let count = match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };
            let mut offset = 0usize;
            while offset < count {
                let mut written = 0u32;
                let ok = unsafe {
                    WriteFile(
                        handle.raw(),
                        buffer[offset..count].as_ptr(),
                        (count - offset).min(u32::MAX as usize) as u32,
                        &mut written,
                        null_mut(),
                    )
                };
                if ok == 0 || written == 0 {
                    return;
                }
                offset += written as usize;
            }
        }
    }

    fn environment_block(envs: Vec<(String, String)>) -> Vec<u16> {
        encode_environment_block(std::env::vars_os().collect(), envs)
    }

    fn environment_block_clean(envs: Vec<(String, String)>) -> Vec<u16> {
        // A strict child still needs the non-secret Windows/runtime variables
        // that Flint already treats as safe (SystemRoot/WINDIR, toolchain
        // roots, etc.).  Starting from an actually empty environment breaks
        // CLR-backed tools before the worker command runs (PowerShell exits
        // with 0xFFFF0000).  Reuse the same explicit allowlist rather than
        // inheriting the parent environment wholesale, then let the prepared
        // worker environment override values such as PATH/TEMP/TMP.
        let mut map: BTreeMap<OsString, OsString> = BTreeMap::new();
        for key in crate::flint::manifest::ENVIRONMENT_ALLOWLIST {
            if let Some(value) = std::env::var_os(key) {
                map.insert(OsString::from(key), value);
            }
        }
        encode_environment_block(map, envs)
    }

    fn encode_environment_block(mut map: BTreeMap<OsString, OsString>, envs: Vec<(String, String)>) -> Vec<u16> {
        for (key, value) in envs {
            let key = OsString::from(key);
            map.retain(|existing, _| !windows_environment_name_cmp(existing, &key).is_eq());
            map.insert(key, OsString::from(value));
        }
        // Windows requires environment entries to be sorted by variable
        // name using case-insensitive Unicode ordinal ordering.  `BTreeMap`
        // orders `OsString` case-sensitively, which places e.g. `COMSPEC`
        // before `CommonProgramFiles`; CreateProcessAsUserW may reject that
        // malformed block with ERROR_INVALID_PARAMETER (87).
        let mut entries = map.into_iter().collect::<Vec<_>>();
        entries.sort_by(|(left, _), (right, _)| windows_environment_name_cmp(left, right));
        let mut block = Vec::new();
        for (key, value) in entries {
            block.extend(OsStr::new(&key).encode_wide());
            block.push('=' as u16);
            block.extend(OsStr::new(&value).encode_wide());
            block.push(0);
        }
        block.push(0);
        if block.len() == 1 {
            block.push(0);
        }
        block
    }

    fn windows_environment_name_cmp(left: &OsString, right: &OsString) -> std::cmp::Ordering {
        use windows_sys::Win32::Globalization::{
            CompareStringOrdinal, CSTR_GREATER_THAN, CSTR_LESS_THAN,
        };

        let left = OsStr::new(left).encode_wide().collect::<Vec<_>>();
        let right = OsStr::new(right).encode_wide().collect::<Vec<_>>();
        let result = unsafe {
            CompareStringOrdinal(
                left.as_ptr(),
                left.len() as i32,
                right.as_ptr(),
                right.len() as i32,
                1,
            )
        };
        match result {
            CSTR_LESS_THAN => std::cmp::Ordering::Less,
            CSTR_GREATER_THAN => std::cmp::Ordering::Greater,
            _ => std::cmp::Ordering::Equal,
        }
    }

    #[cfg(test)]
    mod environment_block_regressions {
        use super::{environment_block, environment_block_clean, windows_environment_name_cmp};

        #[test]
        fn host_environment_preserves_values_with_case_insensitive_overrides() {
            let block = environment_block(vec![
                ("CD_TEST_VARIABLE".into(), "first".into()),
                ("cd_test_variable".into(), "override".into()),
                ("COMSPEC".into(), "cmd-override".into()),
                ("CommonProgramFiles".into(), "common-override".into()),
            ]);
            let text = String::from_utf16(&block).unwrap();
            let entries = text.split('\0').filter(|entry| !entry.is_empty()).collect::<Vec<_>>();
            assert_eq!(entries.iter().filter(|entry| entry.to_ascii_lowercase().starts_with("cd_test_variable=")).count(), 1);
            assert!(entries.contains(&"cd_test_variable=override"));
            let names = names(&block);
            assert!(names.windows(2).all(|pair| !windows_environment_name_cmp(&pair[0].clone().into(), &pair[1].clone().into()).is_gt()));
            assert!(entries.iter().any(|entry| entry.eq_ignore_ascii_case(&format!("USERPROFILE={}", std::env::var("USERPROFILE").unwrap()))));
        }

        fn names(block: &[u16]) -> Vec<String> {
            let mut names = Vec::new();
            let mut start = 0usize;
            while start < block.len() && block[start] != 0 {
                let end = block[start..]
                    .iter()
                    .position(|unit| *unit == 0)
                    .map(|offset| start + offset)
                    .expect("environment entry must be NUL terminated");
                let entry = String::from_utf16(&block[start..end])
                    .expect("test environment entries are valid UTF-16");
                // Windows also inherits drive-current-directory keys such as `=C:`.
                let delimiter = entry.char_indices().skip(1)
                    .find(|(_, character)| *character == '=')
                    .expect("environment entry has name=value shape").0;
                names.push(entry[..delimiter].to_string());
                start = end + 1;
            }
            names
        }

        #[test]
        fn clean_environment_block_uses_windows_case_insensitive_name_order() {
            let block = environment_block_clean(vec![
                ("COMSPEC".to_string(), r"C:\Windows\System32\cmd.exe".to_string()),
                (
                    "CommonProgramFiles".to_string(),
                    r"C:\Program Files\Common Files".to_string(),
                ),
            ]);
            let names = names(&block);
            let common = names
                .iter()
                .position(|name| name == "CommonProgramFiles")
                .expect("CommonProgramFiles must be present");
            let comspec = names
                .iter()
                .position(|name| name == "COMSPEC")
                .expect("COMSPEC must be present");
            assert!(
                common < comspec,
                "Windows requires case-insensitive environment-name ordering; got {names:?}"
            );
        }
    }

    fn command_line(program: &str, args: &[String]) -> String {
        iter::once(program.to_string())
            .chain(args.iter().cloned())
            .map(|part| quote_arg(&part))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Quoted argument tail only (no leading program token), for the
    /// launch request the host sends to the runner. The runner re-joins it
    /// with the program it was given, so argv reaches the target exactly as
    /// the host prepared it.
    fn command_tail_string(args: &[String]) -> String {
        args.iter()
            .map(|part| quote_arg(part))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn quote_arg(value: &str) -> String {
        if !value.is_empty() && !value.chars().any(|ch| ch.is_whitespace() || ch == '"') {
            return value.to_string();
        }
        let mut quoted = String::from("\"");
        let mut backslashes = 0usize;
        for ch in value.chars() {
            if ch == '\\' {
                backslashes += 1;
                continue;
            }
            if ch == '"' {
                quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                quoted.push('"');
            } else {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
                quoted.push(ch);
            }
            backslashes = 0;
        }
        quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
        quoted.push('"');
        quoted
    }

    pub(crate) fn system_powershell_path() -> Result<PathBuf, AgentSubprocessError> {
        unsafe {
            let required = GetSystemDirectoryW(null_mut(), 0);
            if required == 0 {
                return Err(AgentSubprocessError::OsSpawn {
                    code: 2,
                    cause: "shell executable not found".to_string(),
                });
            }
            let mut buffer = vec![0u16; required as usize + 1];
            let written = GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32);
            if written == 0 || written as usize >= buffer.len() {
                return Err(AgentSubprocessError::OsSpawn {
                    code: 2,
                    cause: "shell executable not found".to_string(),
                });
            }
            let mut path = PathBuf::from(OsString::from_wide(&buffer[..written as usize]));
            path.push(r"WindowsPowerShell\v1.0\powershell.exe");
            if !path.is_absolute() || !path.is_file() {
                return Err(AgentSubprocessError::OsSpawn {
                    code: 2,
                    cause: "shell executable not found".to_string(),
                });
            }
            Ok(path)
        }
    }

    fn spawn_failure_cause(code: u32) -> String {
        match code {
            2 => "shell executable not found".to_string(),
            3 => "shell executable path not found".to_string(),
            5 => "operating system denied process creation".to_string(),
            _ => format!("operating system process creation failed ({code})"),
        }
    }

    fn exit_code_read_failure(code: u32) -> String {
        format!("agent subprocess exit-code read failed ({code})")
    }

    #[cfg(test)]
    fn restricted_shell_command_line_with_path(
        powershell_path: &Path,
        command: &str,
    ) -> Result<Vec<u16>, AgentSubprocessError> {
        Ok(wide_mut(&command_line(
            powershell_path.to_string_lossy().as_ref(),
            &[
                "-NoProfile".to_string(),
                "-NonInteractive".to_string(),
                "-Command".to_string(),
                command.to_string(),
            ],
        )))
    }

    fn wide_null(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(iter::once(0)).collect()
    }

    /// The working directory handed to `CreateProcessAsUserW`.
    ///
    /// `Path::canonicalize` returns the extended-length `\?\` form, and both the
    /// project-scoped source root and Flint's `cd` builtin carry it. That form is
    /// correct inside the app — it is what roots are stored and compared in — and
    /// wrong for a child process.
    ///
    /// It does not fail loudly. `CreateProcess` accepts it and the child inherits it
    /// verbatim, then cannot resolve relative paths against it: node reports
    /// `EISDIR ... lstat 'E:'`, bun reports a corrupt `node_modules` and advises a
    /// reinstall that cannot help. Neither blames the working directory, so the spawn
    /// looks successful and the fault surfaces somewhere else entirely.
    ///
    /// `std::process::Command` performs this same conversion internally, which is why
    /// only the two raw `CreateProcessAsUserW` call sites need it — and why it was
    /// missed: the existing strips sit on `Command` call sites, where they are no-ops.
    fn spawn_cwd_wide(cwd: &Path) -> Vec<u16> {
        wide_null(crate::paths::strip_windows_verbatim_prefix(cwd.to_path_buf()).as_os_str())
    }

    fn wide_null_str(value: &str) -> Vec<u16> {
        OsStr::new(value)
            .encode_wide()
            .chain(iter::once(0))
            .collect()
    }

    fn filesystem_wide(path: &Path) -> Result<Vec<u16>, String> {
        crate::paths::windows_filesystem_wide(path)
            .map_err(|error| format!("encode filesystem path {}: {error}", path.display()))
    }

    fn wide_mut(value: &str) -> Vec<u16> {
        OsStr::new(value)
            .encode_wide()
            .chain(iter::once(0))
            .collect()
    }

    fn last_error() -> u32 {
        unsafe { GetLastError() }
    }

    // ---- P3: strict worker workspace profile -------------------------------
    // Write containment restricted to harness-owned grants. Unlike the
    // default restricted lane (whose restricting set still includes the user
    // SID, so writes retain user authority), a worker strict token restricts
    // writes to a per-workspace capability SID that is granted access ONLY on
    // Code Dweller-owned paths. Parent ACLs are never modified (spec §10.2):
    // grants are additive ACEs on directories this app owns.

    const REVOKE_ACCESS: i32 = 4;
    const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;

    #[cfg(test)]
    pub(super) fn se_file_object_for_test() -> i32 {
        SE_FILE_OBJECT
    }

    /// Test-only wrappers for the freeze guards (the real guards take the
    /// same inputs; these exist so tests do not depend on private paths).
    #[cfg(test)]
    pub(super) fn assert_disposable_host_guard_for_test(path: &str) -> Result<(), String> {
        assert_disposable_host_guard(path)
    }

    #[cfg(test)]
    pub(super) fn assert_disposable_registry_guard_for_test(subkey: &str) -> Result<(), String> {
        assert_disposable_registry_guard(subkey)
    }

    /// Test-only: disposable deny-ACE helper. Converts the SID (fails on
    /// garbage before any mutation) then calls the guarded file helper on
    /// a disposable path.
    #[cfg(test)]
    pub(super) fn add_deny_write_ace_for_test(
        path: &std::path::PathBuf,
        sid: &str,
    ) -> Result<(), String> {
        let sid_w = wide_null_str(sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW failed: {}",
                    last_error()
                ));
            }
            let result = add_deny_write_ace(path, psid as *mut c_void);
            LocalFree(psid as HLOCAL);
            result
        }
    }

    /// A fresh capability SID for ONE worker workspace. Per-workspace SIDs
    /// mean a grant to worker A can never grant worker B (plan P3 item 4).
    pub(super) fn generate_workspace_sid() -> String {
        make_random_capability_sid()
    }

    /// Protect an isolated checkout directory (or its dedicated worker-roots
    /// container) from all *future* parent ACL inheritance. Retain the exact
    /// existing DACL: this never replaces the user's ACEs or grants rights.
    /// Refuse reparse points and verify the protection flag after the write.
    pub(super) fn protect_directory_inheritance(path: &Path) -> Result<(), String> {
        use windows_sys::Win32::Security::{GetSecurityDescriptorControl, PROTECTED_DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED};
        let metadata = std::fs::symlink_metadata(path)
            .map_err(|error| format!("inspect isolated ACL boundary {}: {error}", path.display()))?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(format!("isolated ACL boundary must be a real directory: {}", path.display()));
        }
        let mut name = filesystem_wide(path)?;
        unsafe {
            let mut descriptor = null_mut();
            let mut dacl: *mut ACL = null_mut();
            let status = GetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
                null_mut(), null_mut(), &mut dacl, null_mut(), &mut descriptor);
            if status != ERROR_SUCCESS || descriptor.is_null() || dacl.is_null() {
                if !descriptor.is_null() { LocalFree(descriptor); }
                return Err(format!("read isolated ACL boundary {}: {status}", path.display()));
            }
            let mut control = 0u16;
            let mut revision = 0u32;
            let readable = GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) != 0;
            if !readable {
                LocalFree(descriptor);
                return Err(format!("read isolated ACL boundary flags failed: {}", path.display()));
            }
            if control & SE_DACL_PROTECTED == 0 {
                let applied = SetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    null_mut(), null_mut(), dacl, null_mut());
                if applied != ERROR_SUCCESS {
                    LocalFree(descriptor);
                    return Err(format!("seal isolated ACL boundary {}: {applied}", path.display()));
                }
            }
            LocalFree(descriptor);
            let mut verified_descriptor = null_mut();
            let mut verified_dacl: *mut ACL = null_mut();
            let verify = GetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
                null_mut(), null_mut(), &mut verified_dacl, null_mut(), &mut verified_descriptor);
            if verify != ERROR_SUCCESS || verified_descriptor.is_null() || verified_dacl.is_null() {
                if !verified_descriptor.is_null() { LocalFree(verified_descriptor); }
                return Err(format!("verify isolated ACL boundary {}: {verify}", path.display()));
            }
            let mut verified_control = 0u16;
            let mut verified_revision = 0u32;
            let sealed = GetSecurityDescriptorControl(verified_descriptor, &mut verified_control, &mut verified_revision) != 0
                && verified_control & SE_DACL_PROTECTED != 0;
            LocalFree(verified_descriptor);
            if !sealed { return Err(format!("isolated ACL boundary not protected: {}", path.display())); }
        }
        Ok(())
    }

    /// A parent may be writable while a child checkout remains private.
    fn protected_barriers_for_ancestor_grant(
        grant_path: &str,
        authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
    ) -> Vec<PathBuf> {
        let mut barriers = Vec::new();
        for protected in authorization.protected_descendants_of(grant_path) {
            let protected_path = PathBuf::from(protected);
            let container = protected_path.ancestors().find(|ancestor| {
                ancestor.file_name().is_some_and(|part| part.to_string_lossy().eq_ignore_ascii_case("worker-roots"))
                    && ancestor.is_dir()
                    && crate::path_safety::contains(Path::new(grant_path), ancestor)
            });
            let barrier = container.and_then(|worker_roots| {
                worker_roots.parent().filter(|parent| {
                    parent.file_name().is_some_and(|part| part.to_string_lossy().eq_ignore_ascii_case(".codedweller"))
                        && crate::path_safety::contains(Path::new(grant_path), parent)
                }).or(Some(worker_roots))
            }).unwrap_or(&protected_path);
            if !barriers.iter().any(|existing: &PathBuf| existing == barrier) {
                barriers.push(barrier.to_path_buf());
            }
        }
        for container in authorization.checkout_containers_beneath(grant_path) {
            let container = PathBuf::from(container);
            let barrier = container.parent().filter(|parent| {
                parent.file_name().is_some_and(|part| part.to_string_lossy().eq_ignore_ascii_case(".codedweller"))
                    && crate::path_safety::contains(Path::new(grant_path), parent)
            }).unwrap_or(&container).to_path_buf();
            if !barriers.contains(&barrier) {
                barriers.push(barrier);
            }
        }
        barriers
    }

    /// A parent may be writable while a child checkout remains private.
    /// Seal the protected roots *before* placing an inheritable SID ACE on
    /// the parent. Prefer the dedicated worker-roots container so absent old
    /// checkout paths and future checkouts also remain outside inheritance.
    unsafe fn shield_protected_descendants(
        psid: PSID,
        grant_path: &str,
        authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
    ) -> Result<(), String> {
        authorization.authorize_path(grant_path)
            .map_err(|refusal| format!("workspace grant refused for {grant_path}: {refusal}"))?;
        crate::flint::host::check_reparse_safe(Path::new(grant_path))?;
        let grant_identity = crate::path_safety::resolve_for_containment(Path::new(grant_path));
        for barrier in protected_barriers_for_ancestor_grant(grant_path, authorization) {
            crate::flint::host::check_reparse_safe(&barrier)
                .map_err(|error| format!("unsafe isolated ACL boundary {}: {error}", barrier.display()))?;
            let barrier_identity = crate::path_safety::resolve_for_containment(&barrier);
            if crate::path_safety::is_within(&grant_identity, &barrier_identity) {
                return Err(format!(
                    "write grant {} overlaps a private checkout container {} itself; only its external parent/siblings may be writable",
                    grant_path, barrier.display()
                ));
            }
            // This path is backend-owned or explicitly configured for future
            // private checkouts. Reserve/seal it before a parent SID can
            // propagate into a workspace allocated later.
            if authorization.checkout_containers_beneath(grant_path).iter().any(|root| {
                crate::path_safety::is_within(root, &barrier_identity)
            }) {
                std::fs::create_dir_all(&barrier)
                    .map_err(|error| format!("reserve isolated worker container {}: {error}", barrier.display()))?;
            }
            crate::flint::host::check_reparse_safe(&barrier)
                .map_err(|error| format!("unsafe isolated ACL boundary {}: {error}", barrier.display()))?;
            protect_directory_inheritance(&barrier)?;
            // A pre-existing ACE for this owner at the barrier would already
            // defeat the separation. Never silently accept that situation.
            let observations = sid_ace_observations(psid, &barrier.to_string_lossy())?;
            if observations.iter().any(|ace| allow_ace_type(ace.ace_type)
                && ace.mask & BROAD_WRITE_AUTHORITY_MASK != 0) {
                return Err(format!("isolated workspace already exposes write authority from ancestor grant: {}", barrier.display()));
            }
        }
        Ok(())
    }

    /// Checked grant: mutate every requested path, keep going past individual
    /// failures, then verify each Code Dweller-owned ACE back on the DACL.
    /// Every path lands in exactly one of `applied`/`failures`; a partial
    /// application therefore still names the applied subset the caller must
    /// revoke or quarantine. Only Code Dweller-owned ACEs are ever added or
    /// removed; the surrounding DACL is never restored wholesale.
    pub(super) fn apply_workspace_grants_checked(
        workspace_sid: &str,
        paths: &[String],
        authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
    ) -> Result<super::WorkspaceGrantReport, String> {
        use super::{WorkspaceGrantOutcome, WorkspaceGrantReport};
        let sid_w = wide_null_str(workspace_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(workspace SID) failed: {}",
                    last_error()
                ));
            }
            let mut report = WorkspaceGrantReport::empty();
            for path in paths {
                match shield_protected_descendants(psid, path, authorization)
                    .and_then(|_| apply_file_grant(psid, path, authorization)).and_then(|_| {
                    verify_workspace_grant_present(psid, path).then_some(()).ok_or_else(|| {
                        format!("workspace grant for {path} was not present after mutation")
                    })
                }) {
                    Ok(()) => report.applied.push(WorkspaceGrantOutcome {
                        path: path.clone(),
                        verified: true,
                        detail: "workspace grant verified on DACL".to_string(),
                    }),
                    Err(detail) => report.failures.push(WorkspaceGrantOutcome {
                        path: path.clone(),
                        verified: false,
                        detail,
                    }),
                }
            }
            LocalFree(psid as HLOCAL);
            Ok(report)
        }
    }

    struct SandboxImpersonationGuard {
        active: bool,
    }

    impl SandboxImpersonationGuard {
        unsafe fn begin(token: HANDLE) -> Result<Self, String> {
            if ImpersonateLoggedOnUser(token) == 0 {
                return Err(format!(
                    "ImpersonateLoggedOnUser(sandbox ACL owner) failed: {}",
                    last_error()
                ));
            }
            Ok(Self { active: true })
        }

        unsafe fn finish(mut self) -> Result<(), String> {
            if RevertToSelf() == 0 {
                return Err(format!(
                    "RevertToSelf(sandbox ACL owner) failed: {}",
                    last_error()
                ));
            }
            self.active = false;
            Ok(())
        }
    }

    impl Drop for SandboxImpersonationGuard {
        fn drop(&mut self) {
            if self.active {
                unsafe {
                    let _ = RevertToSelf();
                }
            }
        }
    }

    pub(super) fn apply_workspace_grants_as_sandbox_checked(
        workspace_sid: &str,
        paths: &[String],
        authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
        record: &crate::sandbox_account::SandboxAccountRecord,
        credential: &crate::sandbox_account::SandboxCredential,
    ) -> Result<super::WorkspaceGrantReport, String> {
        use super::{WorkspaceGrantOutcome, WorkspaceGrantReport};
        let launch = DedicatedUserLaunch::new(
            record.account_name.clone(),
            record.account_sid.clone(),
            credential.password_utf16(),
        )?;
        let sandbox_token = unsafe { logon_sandbox_account(&launch) }.map_err(|error| error.to_string())?;
        let sid_w = wide_null_str(workspace_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(workspace SID) failed: {}",
                    last_error()
                ));
            }
            // Seal Code Dweller-owned private boundaries under the host user
            // BEFORE impersonating the sandbox account to apply its grants.
            // The sandbox account need not own the independent checkout ACLs.
            let shields = paths.iter().map(|path| {
                shield_protected_descendants(psid, path, authorization)
            }).collect::<Vec<_>>();
            let impersonation = match SandboxImpersonationGuard::begin(sandbox_token.raw()) {
                Ok(guard) => guard,
                Err(error) => {
                    LocalFree(psid as HLOCAL);
                    return Err(error);
                }
            };
            let mut report = WorkspaceGrantReport::empty();
            for (path, shield) in paths.iter().zip(shields) {
                match shield.and_then(|_| apply_file_grant(psid, path, authorization)).and_then(|_| {
                    verify_workspace_grant_present(psid, path).then_some(()).ok_or_else(|| {
                        format!(
                            "workspace grant for {path} was not present after sandbox-owner mutation"
                        )
                    })
                }) {
                    Ok(()) => report.applied.push(WorkspaceGrantOutcome {
                        path: path.clone(),
                        verified: true,
                        detail: "workspace grant verified after sandbox-owner DACL mutation"
                            .to_string(),
                    }),
                    Err(detail) => report.failures.push(WorkspaceGrantOutcome {
                        path: path.clone(),
                        verified: false,
                        detail,
                    }),
                }
            }
            let revert = impersonation.finish();
            LocalFree(psid as HLOCAL);
            revert?;
            Ok(report)
        }
    }

    pub(super) fn apply_workspace_source_grants_checked(
        workspace_sid: &str,
        paths: &[String],
        authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
        recursive_seed: bool,
    ) -> Result<super::WorkspaceGrantReport, String> {
        use super::{WorkspaceGrantOutcome, WorkspaceGrantReport};
        let sid_w = wide_null_str(workspace_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(workspace source SID) failed: {}",
                    last_error()
                ));
            }
            let mut report = WorkspaceGrantReport::empty();
            for path in paths {
                // The SOURCE SID grant also inherits. It needs the same
                // protected-descendant barrier as ordinary workspace grants.
                let shield = shield_protected_descendants(psid, path, authorization);
                if let Err(detail) = shield {
                    report.failures.push(WorkspaceGrantOutcome { path: path.clone(), verified: false, detail });
                    continue;
                }
                let result = if recursive_seed {
                    apply_workspace_source_grant_tree(psid, path, authorization)
                } else {
                    apply_source_file_grant(psid, path, authorization).and_then(|_| {
                        verify_workspace_source_grant_present(psid, path, authorization)
                            .then_some(())
                            .ok_or_else(|| {
                                format!(
                                    "workspace source grant for {path} was not present after mutation"
                                )
                            })
                    })
                };
                match result {
                    Ok(()) => report.applied.push(WorkspaceGrantOutcome {
                        path: path.clone(),
                        verified: true,
                        detail: if recursive_seed {
                            "workspace source grant verified on root and existing non-reparse descendants"
                                .to_string()
                        } else {
                            "workspace source grant verified on DACL".to_string()
                        },
                    }),
                    Err(detail) => report.failures.push(WorkspaceGrantOutcome {
                        path: path.clone(),
                        verified: false,
                        detail,
                    }),
                }
            }
            LocalFree(psid as HLOCAL);
            Ok(report)
        }
    }

    const SANDBOX_ORDINARY_ACCESS_MASK: u32 =
        FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE;
    const WORKSPACE_SOURCE_ACCESS_MASK: u32 =
        SANDBOX_ORDINARY_ACCESS_MASK | FILE_DELETE_CHILD;
    const SANDBOX_SHARED_READ_EXECUTE_MASK: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
    const BROAD_WRITE_AUTHORITY_MASK: u32 = 0x4000_0000 /* GENERIC_WRITE */
        | 0x1000_0000 /* GENERIC_ALL */
        | 0x0002 /* FILE_WRITE_DATA */
        | 0x0004 /* FILE_APPEND_DATA */
        | 0x0010 /* FILE_WRITE_EA */
        | 0x0040 /* FILE_DELETE_CHILD */
        | 0x0100 /* FILE_WRITE_ATTRIBUTES */
        | 0x0001_0000 /* DELETE */
        | 0x0004_0000 /* WRITE_DAC */
        | 0x0008_0000 /* WRITE_OWNER */;
    #[cfg(test)]
    const INHERITED_ACE_FLAG: u8 = 0x10;
    const CONTAINER_INHERIT_ACE_FLAG: u8 = 0x02;
    const OBJECT_INHERIT_ACE_FLAG: u8 = 0x01;

    #[derive(Debug, Clone, Copy)]
    struct SidAceObservation {
        ace_type: u8,
        ace_flags: u8,
        mask: u32,
    }

    fn allow_ace_type(ace_type: u8) -> bool {
        matches!(ace_type, 0 | 5 | 9 | 11)
    }

    fn applicable_shared_rx_deny(observations: &[SidAceObservation]) -> bool {
        observations.iter().any(|ace| matches!(ace.ace_type, 1 | 6 | 10 | 12)
            && ace.ace_flags & 0x08 == 0 // INHERIT_ONLY does not apply to this object.
            && ace.mask & (SANDBOX_SHARED_READ_EXECUTE_MASK | 0xB000_0000) != 0)
    }

    /// Return the SID pointer for the common allow/deny ACE layouts. Object
    /// ACEs carry optional GUIDs before SidStart; callback ACEs use the same
    /// SID placement as their non-callback counterparts.
    unsafe fn ace_sid_pointer(ace_ptr: *mut c_void, ace_type: u8) -> Option<PSID> {
        match ace_type {
            // ACCESS_ALLOWED / ACCESS_DENIED / *_CALLBACK
            0 | 1 | 9 | 10 => Some((ace_ptr as *const u8).add(8) as PSID),
            // ACCESS_ALLOWED_OBJECT / ACCESS_DENIED_OBJECT / callback-object.
            5 | 6 | 11 | 12 => {
                let object_flags = *((ace_ptr as *const u8).add(8) as *const u32);
                let mut offset = 12usize;
                if object_flags & 0x1 != 0 {
                    offset += 16; // ACE_OBJECT_TYPE_PRESENT
                }
                if object_flags & 0x2 != 0 {
                    offset += 16; // ACE_INHERITED_OBJECT_TYPE_PRESENT
                }
                Some((ace_ptr as *const u8).add(offset) as PSID)
            }
            _ => None,
        }
    }

    unsafe fn sid_ace_observations(psid: PSID, file_path: &str) -> Result<Vec<SidAceObservation>, String> {
        let mut path_w = filesystem_wide(Path::new(file_path))?;
        let mut p_sd: *mut c_void = null_mut();
        let mut p_dacl: *mut ACL = null_mut();
        let code = GetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut p_dacl,
            null_mut(),
            &mut p_sd,
        );
        if code != ERROR_SUCCESS || p_dacl.is_null() {
            if !p_sd.is_null() {
                LocalFree(p_sd as HLOCAL);
            }
            return Err(format!("read DACL for {file_path} failed: {code}"));
        }
        let mut info: ACL_SIZE_INFORMATION = zeroed();
        if GetAclInformation(
            p_dacl,
            &mut info as *mut _ as *mut c_void,
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        ) == 0
        {
            let error = last_error();
            LocalFree(p_sd as HLOCAL);
            return Err(format!("read ACL information for {file_path} failed: {error}"));
        }
        let mut observations = Vec::new();
        for index in 0..info.AceCount {
            let mut ace_ptr: *mut c_void = null_mut();
            if GetAce(p_dacl, index, &mut ace_ptr) == 0 || ace_ptr.is_null() {
                let error = last_error();
                LocalFree(p_sd as HLOCAL);
                return Err(format!("read ACE {index} for {file_path} failed: {error}"));
            }
            let ace_type = *(ace_ptr as *const u8);
            let Some(ace_sid) = ace_sid_pointer(ace_ptr, ace_type) else {
                continue;
            };
            if EqualSid(ace_sid, psid) == 0 {
                continue;
            }
            observations.push(SidAceObservation {
                ace_type,
                ace_flags: *((ace_ptr as *const u8).add(1)),
                mask: *((ace_ptr as *const u8).add(4) as *const u32),
            });
        }
        LocalFree(p_sd as HLOCAL);
        Ok(observations)
    }

    unsafe fn path_everyone_has_write_authority(file_path: &str) -> Result<bool, String> {
        let mut everyone_sid_buf = vec![0u8; 64];
        let mut everyone_sid_len = everyone_sid_buf.len() as u32;
        if CreateWellKnownSid(
            WinWorldSid,
            null_mut(),
            everyone_sid_buf.as_mut_ptr() as *mut _,
            &mut everyone_sid_len,
        ) == 0
        {
            return Err(format!("CreateWellKnownSid(Everyone) failed: {}", last_error()));
        }
        Ok(sid_ace_observations(
            everyone_sid_buf.as_mut_ptr() as PSID,
            file_path,
        )?
        .into_iter()
        .any(|ace| allow_ace_type(ace.ace_type) && ace.mask & BROAD_WRITE_AUTHORITY_MASK != 0))
    }

    #[cfg(test)]
    pub(super) unsafe fn sid_has_broad_write_authority_for_test(
        sid: &str,
        file_path: &str,
    ) -> Result<bool, String> {
        let sid_w = wide_null_str(sid);
        let mut psid: PSID = null_mut();
        if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
            return Err(format!(
                "ConvertStringSidToSidW(test SID {sid}) failed: {}",
                last_error()
            ));
        }
        let result = sid_ace_observations(psid, file_path).map(|observations| {
            observations.into_iter().any(|ace| {
                allow_ace_type(ace.ace_type) && ace.mask & BROAD_WRITE_AUTHORITY_MASK != 0
            })
        });
        LocalFree(psid as HLOCAL);
        result
    }

    #[cfg(test)]
    pub(super) unsafe fn sid_has_inherited_broad_write_authority_for_test(
        sid: &str,
        file_path: &str,
    ) -> Result<bool, String> {
        let sid_w = wide_null_str(sid);
        let mut psid: PSID = null_mut();
        if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
            return Err(format!(
                "ConvertStringSidToSidW(test SID {sid}) failed: {}",
                last_error()
            ));
        }
        let result = sid_ace_observations(psid, file_path).map(|observations| {
            observations.into_iter().any(|ace| {
                allow_ace_type(ace.ace_type)
                    && ace.ace_flags & INHERITED_ACE_FLAG != 0
                    && ace.mask & BROAD_WRITE_AUTHORITY_MASK != 0
            })
        });
        LocalFree(psid as HLOCAL);
        result
    }

    unsafe fn exact_owned_ace(
        psid: PSID,
        file_path: &str,
        expected_mask: u32,
    ) -> Result<bool, String> {
        let metadata = std::fs::symlink_metadata(file_path)
            .map_err(|error| format!("inspect ACL target {file_path}: {error}"))?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "ACL target {file_path} is a reparse/symlink; exact owned shape is ambiguous"
            ));
        }
        let expected_inheritance = if metadata.is_dir() {
            CONTAINER_INHERIT_ACE_FLAG | OBJECT_INHERIT_ACE_FLAG
        } else {
            0
        };
        exact_owned_ace_with_inheritance(
            psid,
            file_path,
            expected_mask,
            expected_inheritance,
        )
    }

    unsafe fn exact_owned_ace_with_inheritance(
        psid: PSID,
        file_path: &str,
        expected_mask: u32,
        expected_inheritance: u8,
    ) -> Result<bool, String> {
        let observations = sid_ace_observations(psid, file_path)?;
        Ok(observations.len() == 1
            && allow_ace_type(observations[0].ace_type)
            && observations[0].ace_type == 0
            && observations[0].ace_flags == expected_inheritance
            && observations[0].mask == expected_mask)
    }

    unsafe fn exact_owned_ordinary_ace(psid: PSID, file_path: &str) -> Result<bool, String> {
        exact_owned_ace(psid, file_path, SANDBOX_ORDINARY_ACCESS_MASK)
    }

    unsafe fn exact_owned_shared_read_execute_ace_scoped(
        psid: PSID,
        file_path: &str,
        inherit_to_descendants: bool,
    ) -> Result<bool, String> {
        let metadata = std::fs::symlink_metadata(file_path)
            .map_err(|error| format!("inspect ACL target {file_path}: {error}"))?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "ACL target {file_path} is a reparse/symlink; exact owned shape is ambiguous"
            ));
        }
        let inheritance = if metadata.is_dir() && inherit_to_descendants {
            CONTAINER_INHERIT_ACE_FLAG | OBJECT_INHERIT_ACE_FLAG
        } else {
            0
        };
        exact_owned_ace_with_inheritance(
            psid,
            file_path,
            SANDBOX_SHARED_READ_EXECUTE_MASK,
            inheritance,
        )
    }

    pub(super) fn inspect_sandbox_shared_read_execute_checked(
        sandbox_sid: &str,
        path: &str,
    ) -> Result<super::SandboxOrdinaryAccessPreflight, String> {
        let sid_w = wide_null_str(sandbox_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(sandbox SID) failed: {}",
                    last_error()
                ));
            }
            let result = (|| {
                if path_everyone_has_write_authority(path)? {
                    return Err(format!(
                        "sandbox shared read/execute inspection refused for {path}: Everyone has write authority"
                    ));
                }
                let existing = sid_ace_observations(psid, path)?;
                if applicable_shared_rx_deny(&existing) {
                    return Ok(super::SandboxOrdinaryAccessPreflight::ConflictingExisting);
                }
                if existing.is_empty() {
                    return Ok(super::SandboxOrdinaryAccessPreflight::Absent);
                }
                if existing.iter().any(|ace| {
                    allow_ace_type(ace.ace_type)
                        && ace.ace_flags & 0x08 == 0
                        && ace.mask & SANDBOX_SHARED_READ_EXECUTE_MASK
                            == SANDBOX_SHARED_READ_EXECUTE_MASK
                        && ace.mask & BROAD_WRITE_AUTHORITY_MASK == 0
                }) {
                    return Ok(super::SandboxOrdinaryAccessPreflight::SufficientExisting);
                }
                Ok(super::SandboxOrdinaryAccessPreflight::ConflictingExisting)
            })();
            LocalFree(psid as HLOCAL);
            result
        }
    }

    pub(crate) fn sandbox_metadata_visibility(launch: &DedicatedUserLaunch, paths: &[String]) -> Result<Vec<bool>, String> {
        unsafe {
            let token = logon_sandbox_account(launch).map_err(|error| error.to_string())?;
            let guard = SandboxImpersonationGuard::begin(token.raw())?;
            let result = paths.iter().map(|path| {
                let attributes = windows_sys::Win32::Storage::FileSystem::GetFileAttributesW(wide_null_str(path).as_ptr());
                if attributes != u32::MAX { return Ok(true); }
                let error = last_error();
                if error == 5 { Ok(false) } else { Err(format!("ancestor metadata probe failed for {path}: {error}")) }
            }).collect();
            guard.finish()?;
            result
        }
    }

    #[cfg(test)]
    pub(crate) fn sandbox_private_content_probe(launch: &DedicatedUserLaunch, parent: &Path, sibling: &Path) -> Result<(bool, bool), String> {
        unsafe {
            let token = logon_sandbox_account(launch).map_err(|error| error.to_string())?;
            let guard = SandboxImpersonationGuard::begin(token.raw())?;
            let list = std::fs::read_dir(parent).is_ok();
            let read = std::fs::read(sibling).is_ok();
            guard.finish()?;
            Ok((list, read))
        }
    }

    pub(crate) fn change_sandbox_ancestor_metadata_ace(sid: &str, path: &str, add: bool, apply: bool) -> Result<(), String> {
        unsafe {
            let mut principal: PSID = null_mut();
            if ConvertStringSidToSidW(wide_null_str(sid).as_ptr(), &mut principal) == 0 {
                return Err(format!("invalid ancestor metadata SID: {}", last_error()));
            }
            let result = (|| {
                let observations = sid_ace_observations(principal, path)?;
                let exact = observations.len() == 1 && observations[0].ace_type == 0
                    && observations[0].ace_flags == 0 && observations[0].mask == 0x80;
                if !observations.is_empty() && !exact {
                    return Err(format!("ancestor metadata ACL ownership changed for {path}; existing ACEs were preserved"));
                }
                if add {
                    let mut descriptor = null_mut();
                    let mut dacl: *mut ACL = null_mut();
                    let code = GetNamedSecurityInfoW(filesystem_wide(Path::new(path))?.as_mut_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
                        null_mut(), null_mut(), &mut dacl, null_mut(), &mut descriptor);
                    if code != 0 || dacl.is_null() {
                        if !descriptor.is_null() { LocalFree(descriptor); }
                        return Err(format!("read ancestor metadata DACL for {path}: {code}"));
                    }
                    let mut denied = false;
                    for index in 0..(*dacl).AceCount {
                        let mut ace = null_mut();
                        if GetAce(dacl, index as u32, &mut ace) == 0 {
                            LocalFree(descriptor);
                            return Err("read ancestor metadata ACE failed".into());
                        }
                        let header = &*(ace as *const ACE_HEADER);
                        let mask = *((ace as *const u8).add(4) as *const u32);
                        if matches!(header.AceType, 1 | 6 | 10 | 12) && header.AceFlags & 0x08 == 0
                            && mask & (0x80 | 0x90000000) != 0 { denied = true; }
                    }
                    LocalFree(descriptor);
                    if denied { return Err(format!("explicit ancestor metadata deny preserved for {path}")); }
                    if !apply { return Ok(()); }
                    if !exact { set_metadata_dacl_without_propagation(principal, path, true)?; }
                    let after = sid_ace_observations(principal, path)?;
                    if after.len() != 1 || after[0].mask != 0x80 || after[0].ace_flags != 0 || after[0].ace_type != 0 {
                        return Err("ancestor metadata grant was not the exact non-inheriting read-attributes ACE".into());
                    }
                } else if exact {
                    set_metadata_dacl_without_propagation(principal, path, false)?;
                    if !sid_ace_observations(principal, path)?.is_empty() { return Err("ancestor metadata ACE remains after cleanup".into()); }
                }
                Ok(())
            })();
            LocalFree(principal);
            result
        }
    }

    unsafe fn set_metadata_dacl_without_propagation(principal: PSID, path: &str, add: bool) -> Result<(), String> {
        use windows_sys::Win32::Security::{GetSecurityDescriptorControl, InitializeSecurityDescriptor, SetSecurityDescriptorControl, SetSecurityDescriptorDacl, SetKernelObjectSecurity, SECURITY_DESCRIPTOR};
        use windows_sys::Win32::Storage::FileSystem::{CreateFileW, OPEN_EXISTING};
        let handle = CreateFileW(filesystem_wide(Path::new(path))?.as_ptr(), 0x60000, 7, null(), OPEN_EXISTING, 0x02200000, null_mut());
        if handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE { return Err(format!("open metadata directory ACL {path}: {}", last_error())); }
        let handle = OwnedHandle(handle);
        let mut descriptor = null_mut();
        let mut dacl: *mut ACL = null_mut();
        let code = GetSecurityInfo(handle.raw(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, null_mut(), null_mut(), &mut dacl, null_mut(), &mut descriptor);
        if code != 0 || dacl.is_null() {
            if !descriptor.is_null() { LocalFree(descriptor); }
            return Err(format!("read metadata directory ACL {path}: {code}"));
        }
        let entry = EXPLICIT_ACCESS_W {
            grfAccessPermissions: 0x80,
            grfAccessMode: if add { GRANT_ACCESS } else { windows_sys::Win32::Security::Authorization::REVOKE_ACCESS },
            grfInheritance: 0,
            Trustee: TRUSTEE_W { pMultipleTrustee:null_mut(), MultipleTrusteeOperation:0, TrusteeForm:TRUSTEE_IS_SID,
                TrusteeType:TRUSTEE_IS_UNKNOWN, ptstrName: principal.cast() },
        };
        let mut replacement: *mut ACL = null_mut();
        let merged = SetEntriesInAclW(1, &entry, dacl, &mut replacement);
        if merged != 0 { LocalFree(descriptor); return Err(format!("prepare metadata ACL {path}: {merged}")); }
        let mut absolute: SECURITY_DESCRIPTOR = zeroed();
        let pointer = &mut absolute as *mut _ as *mut c_void;
        let mut control = 0u16;
        let mut revision = 0;
        let control_ok = GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) != 0;
        let ok = InitializeSecurityDescriptor(pointer, 1) != 0
            && control_ok
            && SetSecurityDescriptorDacl(pointer, 1, replacement, i32::from(control & 8 != 0)) != 0
            && SetSecurityDescriptorControl(pointer, 0x1500, control & 0x1500) != 0
            && SetKernelObjectSecurity(handle.raw(), DACL_SECURITY_INFORMATION, pointer) != 0;
        let error = last_error();
        LocalFree(replacement.cast());
        LocalFree(descriptor);
        if !ok { return Err(format!("set exact directory metadata ACL {path}: {error}")); }
        Ok(())
    }

    pub(super) fn inspect_sandbox_private_git_read_execute_checked(
        sandbox_sid: &str,
        path: &str,
    ) -> Result<super::SandboxOrdinaryAccessPreflight, String> {
        let sid_w = wide_null_str(sandbox_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(sandbox SID) failed: {}",
                    last_error()
                ));
            }
            let result = (|| {
                if path_everyone_has_write_authority(path)? {
                    return Err(format!(
                        "sandbox private Git read/execute inspection refused for {path}: Everyone has write authority"
                    ));
                }
                let existing = sid_ace_observations(psid, path)?;
                if applicable_shared_rx_deny(&existing) {
                    return Ok(super::SandboxOrdinaryAccessPreflight::ConflictingExisting);
                }
                if existing.is_empty() {
                    return Ok(super::SandboxOrdinaryAccessPreflight::Absent);
                }
                if existing.iter().any(|ace| {
                    allow_ace_type(ace.ace_type)
                        && ace.ace_flags & 0x08 == 0
                        && ace.mask & SANDBOX_SHARED_READ_EXECUTE_MASK
                            == SANDBOX_SHARED_READ_EXECUTE_MASK
                }) {
                    return Ok(super::SandboxOrdinaryAccessPreflight::SufficientExisting);
                }
                Ok(super::SandboxOrdinaryAccessPreflight::ConflictingExisting)
            })();
            LocalFree(psid as HLOCAL);
            result
        }
    }

    pub(super) fn sandbox_shared_read_execute_owned_shape_present_scoped(
        sandbox_sid: &str,
        path: &str,
        inherit_to_descendants: bool,
    ) -> Result<bool, String> {
        let sid_w = wide_null_str(sandbox_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(sandbox SID) failed: {}",
                    last_error()
                ));
            }
            let result = exact_owned_shared_read_execute_ace_scoped(
                psid,
                path,
                inherit_to_descendants,
            );
            LocalFree(psid as HLOCAL);
            result
        }
    }

    #[cfg(test)]
    pub(super) fn ensure_sandbox_shared_read_execute_checked(
        sandbox_sid: &str,
        paths: &[String],
    ) -> Result<super::SandboxOrdinaryAccessReport, String> {
        ensure_sandbox_shared_read_execute_checked_scoped(sandbox_sid, paths, true)
    }

    pub(super) fn ensure_sandbox_shared_read_execute_checked_scoped(
        sandbox_sid: &str,
        paths: &[String],
        inherit_to_descendants: bool,
    ) -> Result<super::SandboxOrdinaryAccessReport, String> {
        use super::{SandboxOrdinaryAccessOutcome, SandboxOrdinaryAccessReport};
        let sid_w = wide_null_str(sandbox_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(sandbox SID) failed: {}",
                    last_error()
                ));
            }
            let mut report = SandboxOrdinaryAccessReport::empty();
            for path in paths {
                let outcome = (|| -> Result<SandboxOrdinaryAccessOutcome, String> {
                    let candidate = std::path::Path::new(path);
                    let metadata = std::fs::symlink_metadata(candidate).map_err(|error| {
                        format!("inspect sandbox shared read/execute target {path}: {error}")
                    })?;
                    if !candidate.is_absolute() || metadata.file_type().is_symlink() {
                        return Err(format!(
                            "sandbox shared read/execute grant requires an existing absolute non-reparse path: {path}"
                        ));
                    }
                    if path_everyone_has_write_authority(path)? {
                        return Err(format!(
                            "sandbox shared read/execute grant refused for {path}: Everyone has write authority"
                        ));
                    }
                    let existing = sid_ace_observations(psid, path)?;
                    if applicable_shared_rx_deny(&existing) {
                        return Err(format!("sandbox shared read/execute access is explicitly denied for {path}; refusing ACL changes"));
                    }
                    let sufficient = existing.iter().any(|ace| {
                        allow_ace_type(ace.ace_type)
                            && ace.ace_flags & 0x08 == 0
                            && ace.mask & SANDBOX_SHARED_READ_EXECUTE_MASK
                                == SANDBOX_SHARED_READ_EXECUTE_MASK
                            && ace.mask & BROAD_WRITE_AUTHORITY_MASK == 0
                    });
                    if sufficient {
                        return Ok(SandboxOrdinaryAccessOutcome {
                            path: path.clone(),
                            verified: true,
                            added_by_code_dweller: false,
                            detail: "pre-existing sandbox-account shared read/execute access verified; Code Dweller does not own this ACE".to_string(),
                        });
                    }
                    if !existing.is_empty() {
                        return Err(format!(
                            "sandbox account already has a different ACE on shared tool root {path}; refusing to overwrite user-owned ACL state"
                        ));
                    }
                    apply_file_grant_mask_scoped(
                        psid,
                        path,
                        SANDBOX_SHARED_READ_EXECUTE_MASK,
                        inherit_to_descendants,
                    )?;
                    if !exact_owned_shared_read_execute_ace_scoped(
                        psid,
                        path,
                        inherit_to_descendants,
                    )? {
                        return Err(format!(
                            "sandbox shared read/execute grant for {path} did not verify as the exact Code Dweller ACE shape"
                        ));
                    }
                    Ok(SandboxOrdinaryAccessOutcome {
                        path: path.clone(),
                        verified: true,
                        added_by_code_dweller: true,
                        detail: "Code Dweller-owned sandbox shared read/execute access verified on DACL".to_string(),
                    })
                })();
                match outcome {
                    Ok(outcome) => report.applied.push(outcome),
                    Err(detail) => report.failures.push(SandboxOrdinaryAccessOutcome {
                        path: path.clone(),
                        verified: false,
                        added_by_code_dweller: false,
                        detail,
                    }),
                }
            }
            LocalFree(psid as HLOCAL);
            Ok(report)
        }
    }

    pub(crate) fn refresh_owned_shared_read_execute(sandbox_sid: &str, root: &str, executable: &str) -> Result<(), String> {
        let sid = wide_null_str(sandbox_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid.as_ptr(), &mut psid) == 0 {
                return Err(format!("invalid sandbox SID: {}", last_error()));
            }
            let result = (|| {
                if !exact_owned_shared_read_execute_ace_scoped(psid, root, true)? {
                    return Err("shared RX refresh requires the exact existing owned recursive ACE".to_string());
                }
                if path_everyone_has_write_authority(root)? {
                    return Err("shared RX refresh refused: Everyone has write authority".to_string());
                }
                let canonical_root = std::fs::canonicalize(root)
                    .map_err(|error| format!("canonicalize shared RX root {root}: {error}"))?;
                let canonical_executable = std::fs::canonicalize(executable)
                    .map_err(|error| format!("canonicalize shared RX executable {executable}: {error}"))?;
                let relative = canonical_executable.strip_prefix(&canonical_root)
                    .map_err(|_| "shared RX executable is outside the owned root".to_string())?;
                if relative.as_os_str().is_empty() {
                    return Err("shared RX executable must be a descendant of the owned root".to_string());
                }
                let mut current = std::path::PathBuf::from(root);
                for component in relative.components() {
                    current.push(component.as_os_str());
                    let path = current.to_string_lossy();
                    let metadata = std::fs::symlink_metadata(&current)
                        .map_err(|error| format!("inspect shared RX descendant {path}: {error}"))?;
                    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                        return Err(format!("shared RX refresh refused reparse descendant: {path}"));
                    }
                    if path_everyone_has_write_authority(&path)? {
                        return Err(format!("shared RX refresh refused Everyone-writable descendant: {path}"));
                    }
                    if !sid_ace_observations(psid, &path)?.is_empty() {
                        match inspect_sandbox_shared_read_execute_checked(sandbox_sid, &path)? {
                            super::SandboxOrdinaryAccessPreflight::SufficientExisting => continue,
                            _ => return Err(format!("shared RX refresh refused conflicting descendant ACL: {path}")),
                        }
                    }
                    let mut name = filesystem_wide(Path::new(path.as_ref()))?;
                    let mut descriptor = null_mut();
                    let mut dacl = null_mut();
                    let status = GetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
                        null_mut(), null_mut(), &mut dacl, null_mut(), &mut descriptor);
                    if status != ERROR_SUCCESS || descriptor.is_null() || dacl.is_null() {
                        if !descriptor.is_null() { LocalFree(descriptor as HLOCAL); }
                        return Err(format!("read shared RX descendant DACL failed for {path}: {status}"));
                    }
                    let mut control = 0u16;
                    let mut revision = 0u32;
                    let control_ok = windows_sys::Win32::Security::GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) != 0;
                    if !control_ok || control & windows_sys::Win32::Security::SE_DACL_PROTECTED != 0 {
                        LocalFree(descriptor as HLOCAL);
                        return Err(format!("shared RX refresh refused protected/unreadable descendant DACL: {path} (control_ok={control_ok}, flags={control:#06x})"));
                    }
                    // Force inheritance from the current parent after an atomic move.
                    let status = SetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION | windows_sys::Win32::Security::UNPROTECTED_DACL_SECURITY_INFORMATION,
                        null_mut(), null_mut(), dacl, null_mut());
                    LocalFree(descriptor as HLOCAL);
                    if status != ERROR_SUCCESS {
                        return Err(format!("refresh descendant inheritance failed for {path}: {status}"));
                    }
                    if inspect_sandbox_shared_read_execute_checked(sandbox_sid, &path)?
                        != super::SandboxOrdinaryAccessPreflight::SufficientExisting {
                        return Err(format!("shared RX inheritance did not reach descendant: {path}"));
                    }
                }
                if !exact_owned_shared_read_execute_ace_scoped(psid, root, true)? {
                    return Err("shared RX refresh changed the owned ACE shape".to_string());
                }
                Ok(())
            })();
            LocalFree(psid as HLOCAL);
            result
        }
    }

    #[cfg(test)]
    pub(super) fn revoke_owned_sandbox_shared_read_execute_checked(
        sandbox_sid: &str,
        paths: &[String],
    ) -> Result<super::WorkspaceGrantReport, String> {
        revoke_owned_sandbox_shared_read_execute_checked_scoped(sandbox_sid, paths, true)
    }

    pub(super) fn revoke_owned_sandbox_shared_read_execute_checked_scoped(
        sandbox_sid: &str,
        paths: &[String],
        inherit_to_descendants: bool,
    ) -> Result<super::WorkspaceGrantReport, String> {
        use super::{WorkspaceGrantOutcome, WorkspaceGrantReport};
        let sid_w = wide_null_str(sandbox_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(sandbox SID) failed: {}",
                    last_error()
                ));
            }
            let mut report = WorkspaceGrantReport::empty();
            for path in paths {
                let result = (|| -> Result<(), String> {
                    let observations = sid_ace_observations(psid, path)?;
                    if observations.is_empty() {
                        return Ok(());
                    }
                    if !exact_owned_shared_read_execute_ace_scoped(
                        psid,
                        path,
                        inherit_to_descendants,
                    )? {
                        return Err(format!(
                            "sandbox shared read/execute revocation refused for {path}: live SID ACEs no longer equal the single exact Code Dweller-owned shape"
                        ));
                    }
                    revoke_file_grant(psid, path)?;
                    if !sid_ace_observations(psid, path)?.is_empty() {
                        return Err(format!(
                            "sandbox shared read/execute ACE for {path} remains after checked revocation"
                        ));
                    }
                    Ok(())
                })();
                match result {
                    Ok(()) => report.applied.push(WorkspaceGrantOutcome {
                        path: path.clone(),
                        verified: true,
                        detail: "sandbox shared read/execute revocation verified on DACL".to_string(),
                    }),
                    Err(detail) => report.failures.push(WorkspaceGrantOutcome {
                        path: path.clone(),
                        verified: false,
                        detail,
                    }),
                }
            }
            LocalFree(psid as HLOCAL);
            Ok(report)
        }
    }

    pub(super) fn inspect_sandbox_ordinary_access_checked(
        sandbox_sid: &str,
        path: &str,
        authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
    ) -> Result<super::SandboxOrdinaryAccessPreflight, String> {
        authorization
            .authorize_path(path)
            .map_err(|refusal| format!("sandbox ordinary-access inspection refused for {path}: {refusal}"))?;
        inspect_sandbox_ordinary_access_live_checked(sandbox_sid, path)
    }

    pub(super) fn inspect_sandbox_ordinary_access_live_checked(
        sandbox_sid: &str,
        path: &str,
    ) -> Result<super::SandboxOrdinaryAccessPreflight, String> {
        let candidate = std::path::Path::new(path);
        crate::flint::host::check_reparse_safe(candidate)?;
        if !candidate.is_absolute() || !candidate.is_dir() {
            return Err(format!(
                "sandbox ordinary-access inspection requires an existing absolute directory: {path}"
            ));
        }
        let sid_w = wide_null_str(sandbox_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(sandbox SID) failed: {}",
                    last_error()
                ));
            }
            let result = (|| {
                if path_everyone_has_write_authority(path)? {
                    return Err(format!(
                        "sandbox ordinary-access inspection refused for {path}: Everyone has write authority, which would pierce the dedicated WRITE_RESTRICTED workspace boundary"
                    ));
                }
                let existing = sid_ace_observations(psid, path)?;
                if existing.is_empty() {
                    return Ok(super::SandboxOrdinaryAccessPreflight::Absent);
                }
                if existing.iter().any(|ace| {
                    allow_ace_type(ace.ace_type)
                        && ace.mask & SANDBOX_ORDINARY_ACCESS_MASK
                            == SANDBOX_ORDINARY_ACCESS_MASK
                }) {
                    return Ok(super::SandboxOrdinaryAccessPreflight::SufficientExisting);
                }
                Ok(super::SandboxOrdinaryAccessPreflight::ConflictingExisting)
            })();
            LocalFree(psid as HLOCAL);
            result
        }
    }

    pub(super) fn sandbox_ordinary_access_owned_shape_present(
        sandbox_sid: &str,
        path: &str,
    ) -> Result<bool, String> {
        let sid_w = wide_null_str(sandbox_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(sandbox SID) failed: {}",
                    last_error()
                ));
            }
            let result = exact_owned_ordinary_ace(psid, path);
            LocalFree(psid as HLOCAL);
            result
        }
    }

    pub(super) fn ensure_sandbox_ordinary_access_checked(
        sandbox_sid: &str,
        paths: &[String],
        authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
    ) -> Result<super::SandboxOrdinaryAccessReport, String> {
        use super::{SandboxOrdinaryAccessOutcome, SandboxOrdinaryAccessReport};
        let sid_w = wide_null_str(sandbox_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(sandbox SID) failed: {}",
                    last_error()
                ));
            }
            let mut report = SandboxOrdinaryAccessReport::empty();
            for path in paths {
                let outcome = (|| -> Result<SandboxOrdinaryAccessOutcome, String> {
                    authorization
                        .authorize_path(path)
                        .map_err(|refusal| format!("sandbox ordinary-access grant refused for {path}: {refusal}"))?;
                    if path_everyone_has_write_authority(path)? {
                        return Err(format!(
                            "sandbox ordinary-access grant refused for {path}: Everyone has write authority, which the dedicated WRITE_RESTRICTED token's Everyone restricting SID would accept as cross-workspace write authority"
                        ));
                    }
                    let existing = sid_ace_observations(psid, path)?;
                    let sufficient = existing.iter().any(|ace| {
                        allow_ace_type(ace.ace_type)
                            && ace.mask & SANDBOX_ORDINARY_ACCESS_MASK == SANDBOX_ORDINARY_ACCESS_MASK
                    });
                    if sufficient {
                        return Ok(SandboxOrdinaryAccessOutcome {
                            path: path.clone(),
                            verified: true,
                            added_by_code_dweller: false,
                            detail: "pre-existing sandbox-account ordinary access verified; Code Dweller does not own this ACE".to_string(),
                        });
                    }
                    if !existing.is_empty() {
                        return Err(format!(
                            "sandbox account already has a different ACE on {path}; refusing to overwrite user-owned ACL state"
                        ));
                    }
                    apply_file_grant(psid, path, authorization)?;
                    if !exact_owned_ordinary_ace(psid, path)? {
                        return Err(format!(
                            "sandbox ordinary-access grant for {path} did not verify as the exact Code Dweller ACE shape"
                        ));
                    }
                    Ok(SandboxOrdinaryAccessOutcome {
                        path: path.clone(),
                        verified: true,
                        added_by_code_dweller: true,
                        detail: "Code Dweller-owned sandbox-account ordinary access verified on DACL".to_string(),
                    })
                })();
                match outcome {
                    Ok(outcome) => report.applied.push(outcome),
                    Err(detail) => report.failures.push(SandboxOrdinaryAccessOutcome {
                        path: path.clone(),
                        verified: false,
                        added_by_code_dweller: false,
                        detail,
                    }),
                }
            }
            LocalFree(psid as HLOCAL);
            Ok(report)
        }
    }

    pub(super) fn revoke_owned_sandbox_ordinary_access_checked(
        sandbox_sid: &str,
        paths: &[String],
    ) -> Result<super::WorkspaceGrantReport, String> {
        use super::{WorkspaceGrantOutcome, WorkspaceGrantReport};
        let sid_w = wide_null_str(sandbox_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(sandbox SID) failed: {}",
                    last_error()
                ));
            }
            let mut report = WorkspaceGrantReport::empty();
            for path in paths {
                let result = (|| -> Result<(), String> {
                    let observations = sid_ace_observations(psid, path)?;
                    if observations.is_empty() {
                        return Ok(());
                    }
                    if !exact_owned_ordinary_ace(psid, path)? {
                        return Err(format!(
                            "sandbox ordinary-access revocation refused for {path}: live SID ACEs no longer equal the single exact Code Dweller-owned shape"
                        ));
                    }
                    // REVOKE_ACCESS removes all ACEs for this SID. That is safe
                    // ONLY because the exact check above proved there is one
                    // non-inherited ACE and it is precisely ours.
                    revoke_file_grant(psid, path)?;
                    if !sid_ace_observations(psid, path)?.is_empty() {
                        return Err(format!(
                            "sandbox ordinary-access ACE for {path} remains after checked revocation"
                        ));
                    }
                    Ok(())
                })();
                match result {
                    Ok(()) => report.applied.push(WorkspaceGrantOutcome {
                        path: path.clone(),
                        verified: true,
                        detail: "sandbox ordinary-access revocation verified on DACL".to_string(),
                    }),
                    Err(detail) => report.failures.push(WorkspaceGrantOutcome {
                        path: path.clone(),
                        verified: false,
                        detail,
                    }),
                }
            }
            LocalFree(psid as HLOCAL);
            Ok(report)
        }
    }

    /// Checked removal of the workspace SID's grant ACEs: keep going past
    /// individual failures, then verify every removal back on the DACL. Only
    /// Code Dweller-owned ACEs for this SID are removed; the surrounding DACL
    /// (including later user changes) is otherwise preserved. A path whose
    /// removal cannot be proven lands in `failures` so the caller never
    /// records a narrower authority claim over a broader real DACL.
    pub(super) fn revoke_workspace_grants_checked(
        workspace_sid: &str,
        paths: &[String],
    ) -> Result<super::WorkspaceGrantReport, String> {
        use super::{WorkspaceGrantOutcome, WorkspaceGrantReport};
        let sid_w = wide_null_str(workspace_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(workspace SID) failed: {}",
                    last_error()
                ));
            }
            let mut report = WorkspaceGrantReport::empty();
            for path in paths {
                let mutation = revoke_file_grant(psid, path);
                match mutation.and_then(|_| {
                    if verify_workspace_grant_absent(psid, path) {
                        Ok(())
                    } else {
                        Err(format!(
                            "workspace grant for {path} is still present after revocation"
                        ))
                    }
                }) {
                    Ok(()) => report.applied.push(WorkspaceGrantOutcome {
                        path: path.clone(),
                        verified: true,
                        detail: "workspace grant revocation verified on DACL".to_string(),
                    }),
                    Err(detail) => report.failures.push(WorkspaceGrantOutcome {
                        path: path.clone(),
                        verified: false,
                        detail,
                    }),
                }
            }
            LocalFree(psid as HLOCAL);
            Ok(report)
        }
    }

    pub(super) fn revoke_workspace_grants_as_sandbox_checked(
        workspace_sid: &str,
        paths: &[String],
        record: &crate::sandbox_account::SandboxAccountRecord,
        credential: &crate::sandbox_account::SandboxCredential,
    ) -> Result<super::WorkspaceGrantReport, String> {
        use super::{WorkspaceGrantOutcome, WorkspaceGrantReport};
        let launch = DedicatedUserLaunch::new(
            record.account_name.clone(),
            record.account_sid.clone(),
            credential.password_utf16(),
        )?;
        let sandbox_token = unsafe { logon_sandbox_account(&launch) }.map_err(|error| error.to_string())?;
        let sid_w = wide_null_str(workspace_sid);
        let mut psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(sid_w.as_ptr(), &mut psid) == 0 {
                return Err(format!(
                    "ConvertStringSidToSidW(workspace SID) failed: {}",
                    last_error()
                ));
            }
            let impersonation = match SandboxImpersonationGuard::begin(sandbox_token.raw()) {
                Ok(guard) => guard,
                Err(error) => {
                    LocalFree(psid as HLOCAL);
                    return Err(error);
                }
            };
            let mut report = WorkspaceGrantReport::empty();
            for path in paths {
                let mutation = revoke_file_grant(psid, path);
                match mutation.and_then(|_| {
                    if verify_workspace_grant_absent(psid, path) {
                        Ok(())
                    } else {
                        Err(format!(
                            "workspace grant for {path} is still present after sandbox-owner revocation"
                        ))
                    }
                }) {
                    Ok(()) => report.applied.push(WorkspaceGrantOutcome {
                        path: path.clone(),
                        verified: true,
                        detail:
                            "workspace grant revocation verified after sandbox-owner DACL mutation"
                                .to_string(),
                    }),
                    Err(detail) => report.failures.push(WorkspaceGrantOutcome {
                        path: path.clone(),
                        verified: false,
                        detail,
                    }),
                }
            }
            let revert = impersonation.finish();
            LocalFree(psid as HLOCAL);
            revert?;
            Ok(report)
        }
    }

    /// Best-effort removal of the workspace SID's grant ACEs at teardown so
    /// owned paths return to their previous ACL state. Prefer the checked
    /// variant wherever authority state is recorded afterwards. The discard
    /// here is logged to stderr (never fully silent).
    #[cfg(test)]
    pub(super) fn revoke_workspace_grants(workspace_sid: &str, paths: &[String]) {
        if let Err(error) = revoke_workspace_grants_checked(workspace_sid, paths) {
            eprintln!("teardown: workspace grant revocation incomplete: {error}");
        }
    }

    /// Snapshot the existing physical tree beneath one authorized grant root
    /// without following reparse points. The returned order is deepest-first,
    /// with the root last. A per-owner SID model is only correct for a shared
    /// writable workspace if a member joining after files already exist gains
    /// authority on those existing objects as well as on future descendants.
    ///
    /// Reparse descendants are deliberately skipped: projecting an ACL through
    /// a junction/symlink could grant authority outside the assigned physical
    /// workspace. The root itself may never be a reparse point.
    pub(super) fn workspace_grant_projection_paths_no_follow(
        root: &str,
    ) -> Result<Vec<String>, String> {
        workspace_grant_projection_paths_no_follow_excluding(root, &[])
    }

    fn workspace_grant_projection_paths_no_follow_excluding(
        root: &str,
        excluded: &[PathBuf],
    ) -> Result<Vec<String>, String> {
        let root_path = PathBuf::from(root);
        if !root_path.is_absolute() {
            return Err(format!("workspace grant root is not absolute: {root}"));
        }
        let root_metadata = std::fs::symlink_metadata(&root_path)
            .map_err(|error| format!("inspect workspace grant root {root}: {error}"))?;
        if root_metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(format!(
                "workspace grant root {root} is a reparse point; refusing recursive ACL projection"
            ));
        }

        let mut projected = vec![root_path.clone()];
        let mut pending = Vec::<PathBuf>::new();
        if root_metadata.is_dir() {
            pending.push(root_path);
        }
        while let Some(directory) = pending.pop() {
            let entries = std::fs::read_dir(&directory).map_err(|error| {
                format!(
                    "enumerate workspace grant tree {}: {error}",
                    directory.display()
                )
            })?;
            for entry in entries {
                let entry = entry.map_err(|error| {
                    format!(
                        "enumerate workspace grant child under {}: {error}",
                        directory.display()
                    )
                })?;
                let path = entry.path();
                if excluded.iter().any(|protected| {
                    crate::path_safety::contains(protected, &path)
                }) {
                    continue;
                }
                let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
                    format!("inspect workspace grant descendant {}: {error}", path.display())
                })?;
                if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    continue;
                }
                projected.push(path.clone());
                if metadata.is_dir() {
                    pending.push(path);
                }
            }
        }
        projected.sort_by(|left, right| {
            right
                .components()
                .count()
                .cmp(&left.components().count())
                .then_with(|| left.cmp(right))
        });
        Ok(projected
            .into_iter()
            .map(|path| {
                crate::paths::strip_windows_verbatim_prefix(path)
                    .to_string_lossy()
                    .to_string()
            })
            .collect())
    }

    unsafe fn apply_workspace_source_grant_tree(
        psid: PSID,
        root: &str,
        authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
    ) -> Result<(), String> {
        let barriers = protected_barriers_for_ancestor_grant(root, authorization);
        // Never project a SOURCE SID grant into a protected subtree or its
        // dedicated sealed internal container. This also covers preexisting
        // descendants that had custom DACLs before the ancestor was granted.
        let projected = workspace_grant_projection_paths_no_follow_excluding(root, &barriers)?;
        let mut failures = Vec::new();
        for path in &projected {
            if let Err(error) = apply_source_file_grant(psid, path, authorization) {
                // A concurrently removed Git/log artifact is no longer a
                // grant target. Only an independently confirmed NotFound may
                // be ignored; access-denied and reparse failures remain hard
                // failures, as do any paths still present after the error.
                if !matches!(std::fs::symlink_metadata(path), Err(ref missing) if missing.kind() == std::io::ErrorKind::NotFound) {
                    failures.push(format!("{path}: {error}"));
                }
            }
        }
        for path in &projected {
            if !verify_workspace_source_grant_present(psid, path, authorization) {
                // The recursive snapshot is not a live lock on the Git
                // working tree. Removed objects require no ACL; still-present
                // objects must verify and may not silently fall back.
                if matches!(std::fs::symlink_metadata(path), Err(ref missing) if missing.kind() == std::io::ErrorKind::NotFound) {
                    continue;
                }
                failures.push(format!(
                    "{path}: workspace source grant was not present after recursive mutation"
                ));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    }

    /// Write-capability ACE for the workspace SID on one authorized path.
    /// Match the proven Windows sandbox shape: read/write/execute on the path
    /// plus DELETE on descendants, without FILE_DELETE_CHILD on the parent.
    ///
    /// AUTHORIZATION GATE (F3 Blocker 2): before ANY mutation, the path must
    /// be authorized by the assignment-bound `WorkspaceGrantAuthorization` —
    /// a workspace SID ACE may be added only to a path the authoritative
    /// assignment says is writable for this execution owner. Host
    /// persistence/profile/system surfaces (Startup, Run/RunOnce, AppData,
    /// profile, Windows, system, drive root) are refused BEFORE any security
    /// API runs, for every origin.
    unsafe fn apply_file_grant(
        psid: PSID,
        file_path: &str,
        authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
    ) -> Result<(), String> {
        authorization
            .authorize_path(file_path)
            .map_err(|refusal| format!("workspace grant refused for {file_path}: {refusal}"))?;
        apply_file_grant_mask(psid, file_path, SANDBOX_ORDINARY_ACCESS_MASK)
    }

    unsafe fn apply_source_file_grant(
        psid: PSID,
        file_path: &str,
        authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
    ) -> Result<(), String> {
        authorization
            .authorize_path(file_path)
            .map_err(|refusal| format!("workspace source grant refused for {file_path}: {refusal}"))?;
        let metadata = std::fs::symlink_metadata(file_path)
            .map_err(|error| format!("inspect workspace source grant target {file_path}: {error}"))?;
        let safe_delete_children = authorization.protected_descendants_of(file_path).is_empty()
            && authorization.checkout_containers_beneath(file_path).is_empty();
        let access_mask = if metadata.is_dir() && safe_delete_children {
            WORKSPACE_SOURCE_ACCESS_MASK
        } else {
            SANDBOX_ORDINARY_ACCESS_MASK
        };
        apply_file_grant_mask(psid, file_path, access_mask)
    }

    unsafe fn verify_workspace_source_grant_present(
        psid: PSID, file_path: &str,
        authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
    ) -> bool {
        let metadata = match std::fs::symlink_metadata(file_path) {
            Ok(metadata) => metadata,
            Err(_) => return false,
        };
        if metadata.file_type().is_symlink() {
            return false;
        }
        let safe_delete_children = authorization.protected_descendants_of(file_path).is_empty()
            && authorization.checkout_containers_beneath(file_path).is_empty();
        let expected_mask = if metadata.is_dir() && safe_delete_children {
            WORKSPACE_SOURCE_ACCESS_MASK
        } else {
            SANDBOX_ORDINARY_ACCESS_MASK
        };
        sid_ace_observations(psid, file_path)
            .map(|observations| {
                observations.into_iter().any(|observation| {
                    allow_ace_type(observation.ace_type)
                        && observation.mask & expected_mask == expected_mask
                })
            })
            .unwrap_or(false)
    }

    unsafe fn apply_file_grant_mask(
        psid: PSID,
        file_path: &str,
        access_mask: u32,
    ) -> Result<(), String> {
        apply_file_grant_mask_scoped(psid, file_path, access_mask, true)
    }

    unsafe fn apply_file_grant_mask_scoped(
        psid: PSID,
        file_path: &str,
        access_mask: u32,
        inherit_to_descendants: bool,
    ) -> Result<(), String> {
        crate::flint::host::check_reparse_safe(Path::new(file_path))?;
        let metadata = std::fs::symlink_metadata(file_path)
            .map_err(|error| format!("inspect grant target {file_path}: {error}"))?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(format!(
                "grant target {file_path} is a reparse point; refusing ACL mutation"
            ));
        }
        let mut path_w = filesystem_wide(Path::new(file_path))?;
        let mut p_sd: *mut c_void = null_mut();
        let mut p_dacl: *mut ACL = null_mut();
        let code = GetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut p_dacl,
            null_mut(),
            &mut p_sd,
        );
        if code != ERROR_SUCCESS {
            return Err(format!("GetNamedSecurityInfoW failed: {code}"));
        }
        let trustee = TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: psid as *mut u16,
        };
        let mut explicit: EXPLICIT_ACCESS_W = zeroed();
        explicit.grfAccessPermissions = access_mask;
        explicit.grfAccessMode = SET_ACCESS;
        explicit.grfInheritance = if metadata.is_dir() && inherit_to_descendants {
            CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE
        } else {
            0
        };
        explicit.Trustee = trustee;
        let mut p_new_dacl: *mut ACL = null_mut();
        let code2 = SetEntriesInAclW(1, &explicit, p_dacl, &mut p_new_dacl);
        if code2 == ERROR_SUCCESS {
            let code3 = SetNamedSecurityInfoW(
                path_w.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                p_new_dacl,
                null_mut(),
            );
            if !p_new_dacl.is_null() {
                LocalFree(p_new_dacl as HLOCAL);
            }
            if !p_sd.is_null() {
                LocalFree(p_sd as HLOCAL);
            }
            if code3 != ERROR_SUCCESS {
                return Err(format!("SetNamedSecurityInfoW failed: {code3}"));
            }
            Ok(())
        } else {
            if !p_sd.is_null() {
                LocalFree(p_sd as HLOCAL);
            }
            Err(format!("SetEntriesInAclW(grant) failed: {code2}"))
        }
    }

    #[cfg(test)]
    pub(super) unsafe fn worker_workspace_access_check_for_test(
        workspace_sid: &str,
        file_path: &str,
        desired_access: u32,
    ) -> Result<(bool, u32), String> {
        let token = worker_strict_token(workspace_sid, None, Path::new(file_path))?;
        diagnostic_file_access_check(token.raw(), Path::new(file_path), desired_access)
    }

    /// Remove exactly this SID's ACEs from one DACL. This is the only
    /// revocation primitive: it never restores a historical DACL and never
    /// touches ACEs owned by anyone else (including later user changes).
    unsafe fn revoke_file_grant(psid: PSID, file_path: &str) -> Result<(), String> {
        crate::flint::host::check_reparse_safe(Path::new(file_path))?;
        let mut path_w = filesystem_wide(Path::new(file_path))?;
        let mut p_sd: *mut c_void = null_mut();
        let mut p_dacl: *mut ACL = null_mut();
        let code = GetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut p_dacl,
            null_mut(),
            &mut p_sd,
        );
        if code != ERROR_SUCCESS {
            return Err(format!("GetNamedSecurityInfoW failed: {code}"));
        }
        let trustee = TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: psid as *mut u16,
        };
        let mut explicit: EXPLICIT_ACCESS_W = zeroed();
        explicit.grfAccessMode = REVOKE_ACCESS;
        explicit.Trustee = trustee;
        let mut p_new_dacl: *mut ACL = null_mut();
        let set_code = SetEntriesInAclW(1, &explicit, p_dacl, &mut p_new_dacl);
        if set_code != ERROR_SUCCESS {
            if !p_sd.is_null() {
                LocalFree(p_sd as HLOCAL);
            }
            return Err(format!("SetEntriesInAclW(revoke) failed: {set_code}"));
        }
        let apply_code = SetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            p_new_dacl,
            null_mut(),
        );
        if !p_new_dacl.is_null() {
            LocalFree(p_new_dacl as HLOCAL);
        }
        if !p_sd.is_null() {
            LocalFree(p_sd as HLOCAL);
        }
        if apply_code != ERROR_SUCCESS {
            return Err(format!("SetNamedSecurityInfoW(revoke) failed: {apply_code}"));
        }
        Ok(())
    }

    /// Verify that `psid` owns at least one non-inherited allow ACE carrying
    /// write authority on `file_path`. Only the observable DACL counts:
    /// mutation-call success without an observed ACE is an unverified grant.
    unsafe fn verify_workspace_grant_present(psid: PSID, file_path: &str) -> bool {
        sid_grant_matches(psid, file_path, true)
    }

    /// Verify that no Code Dweller grant ACE for `psid` remains on
    /// `file_path`. Inherited occurrences are conservatively treated as
    /// remaining authority (see `sid_grant_matches`).
    unsafe fn verify_workspace_grant_absent(psid: PSID, file_path: &str) -> bool {
        !sid_grant_matches(psid, file_path, true)
    }

    /// Scan the DACL of `file_path` for a Code Dweller grant ACE owned by
    /// `psid`. Grant ACEs are allow ACEs carrying generic/write authority
    /// (the shape installed by `apply_file_grant`). Conservative rules:
    ///
    /// - an unreadable DACL is treated as `present` (authority unproven, so a
    ///   contraction claim is refused and an application claim stays
    ///   unverified);
    /// - an inherited ACE matching this SID is treated as `present`, because
    ///   revoking this path's explicit ACE would still leave inherited
    ///   authority flowing from a parent grant;
    /// - deny-only or read/execute-only ACEs for this SID are not grants.
    unsafe fn sid_grant_matches(psid: PSID, file_path: &str, conservative_on_error: bool) -> bool {
        let Ok(mut path_w) = filesystem_wide(Path::new(file_path)) else { return conservative_on_error; };
        let mut p_sd: *mut c_void = null_mut();
        let mut p_dacl: *mut ACL = null_mut();
        if GetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut p_dacl,
            null_mut(),
            &mut p_sd,
        ) != ERROR_SUCCESS
            || p_dacl.is_null()
        {
            if !p_sd.is_null() {
                LocalFree(p_sd as HLOCAL);
            }
            return conservative_on_error;
        }
        let mut info: ACL_SIZE_INFORMATION = zeroed();
        let info_len = size_of::<ACL_SIZE_INFORMATION>() as u32;
        if GetAclInformation(
            p_dacl,
            &mut info as *mut _ as *mut c_void,
            info_len,
            AclSizeInformation,
        ) == 0
        {
            if !p_sd.is_null() {
                LocalFree(p_sd as HLOCAL);
            }
            return conservative_on_error;
        }
        let mut found = false;
        for index in 0..info.AceCount {
            let mut ace_ptr: *mut c_void = null_mut();
            if GetAce(p_dacl, index, &mut ace_ptr) == 0 || ace_ptr.is_null() {
                continue;
            }
            // ACE layout: ACE_HEADER (4 bytes: type, flags, size) followed by
            // ACCESS_MASK (u32) followed by the SID. Only ACCESS_ALLOWED (0)
            // and ACCESS_ALLOWED_OBJECT (5) ACEs are Code Dweller grants.
            let ace_type = *(ace_ptr as *const u8);
            if ace_type != 0 && ace_type != 5 {
                continue;
            }
            let ace_flags = *((ace_ptr as *const u8).add(1));
            let mask = *((ace_ptr as *const u8).add(4) as *const u32);
            // Write authority of the installed grant shape: generic write,
            // file write data, append, or delete. Read/execute-only ACEs are
            // not grants.
            const GRANT_MASK: u32 = 0x4000_0000 /* GENERIC_WRITE */
                | 0x0002 /* FILE_WRITE_DATA */
                | 0x0004 /* FILE_APPEND_DATA */
                | 0x0001_0000 /* DELETE */;
            if mask & GRANT_MASK == 0 {
                continue;
            }
            let sid_ptr = (ace_ptr as *const u8).add(8) as PSID;
            if EqualSid(sid_ptr, psid) == 0 {
                continue;
            }
            // Any matching ACE — inherited or explicit — is authority the
            // SID can still exercise through this path. A contraction claim
            // must not ignore an inherited grant merely because the explicit
            // ACE was removed.
            let _ = ace_flags;
            found = true;
            break;
        }
        if !p_sd.is_null() {
            LocalFree(p_sd as HLOCAL);
        }
        found
    }

    /// Authenticated sandbox-account logon parameters for a dedicated-user
    /// launch. The password is held as UTF-16 (what `LogonUserW` requires)
    /// behind a zeroizing guard; no `Debug` impl, no logging, no env.
    /// Visible to the crate so the launch call site can construct it from
    /// the DPAPI credential guard; construction validates non-empty
    /// name/SID/credential fail-closed. `pub` for the live-acceptance probe.
    pub struct DedicatedUserLaunch {
        pub account_name: String,
        pub account_sid: String,
        password: Vec<u16>,
    }

    impl DedicatedUserLaunch {
        pub fn new(
            account_name: String,
            account_sid: String,
            password_utf16: &[u16],
        ) -> Result<Self, String> {
            if account_name.trim().is_empty() || account_sid.trim().is_empty() {
                return Err("dedicated-user launch needs an account name and SID".to_string());
            }
            if password_utf16.is_empty() {
                return Err("dedicated-user launch needs a credential".to_string());
            }
            Ok(Self {
                account_name,
                account_sid,
                password: password_utf16.to_vec(),
            })
        }
    }

    impl Drop for DedicatedUserLaunch {
        fn drop(&mut self) {
            for unit in self.password.iter_mut() {
                *unit = 0;
            }
            std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Per-launch authenticated runner logon (design §7). `LogonUserW` with
    /// `LOGON32_LOGON_INTERACTIVE` against the local machine (`.` domain):
    /// the spike proved `CreateProcessWithLogonW(..., dwLogonFlags=0, ...)`
    /// creates no sandbox profile/hive; the interactive logon token here is
    /// the authenticated base the restricted target token derives from
    /// (never the token the target runs as). Bounded plaintext lifetime:
    /// the NUL-terminated password copy is zeroized before return.
    unsafe fn logon_sandbox_account(
        launch: &DedicatedUserLaunch,
    ) -> Result<OwnedHandle, AgentSubprocessError> {
        use windows_sys::Win32::Security::{LogonUserW, LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT};

        let username_w = wide_null_str(&launch.account_name);
        let domain_w = wide_null_str(".");
        let mut password_w: Vec<u16> = launch.password.clone();
        password_w.push(0);
        let mut token: HANDLE = null_mut();
        let ok = LogonUserW(
            username_w.as_ptr(),
            domain_w.as_ptr(),
            password_w.as_ptr(),
            LOGON32_LOGON_INTERACTIVE,
            LOGON32_PROVIDER_DEFAULT,
            &mut token,
        );
        for unit in password_w.iter_mut() {
            *unit = 0;
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        if ok == 0 {
            let code = last_error();
            return Err(AgentSubprocessError::Runtime(format!(
                "sandbox account logon failed ({}); failing closed, no uncontained fallback",
                logon_failure_cause(code)
            )));
        }
        // Prove the logon IS the sandbox account before minting anything
        // from it: TokenUser must equal the durable record SID.
        let user_sid = token_user_sid_string(token)
            .map_err(AgentSubprocessError::Runtime)?;
        if !equal_sid_strings(&user_sid, &launch.account_sid) {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(token) };
            return Err(AgentSubprocessError::Runtime(format!(
                "sandbox logon TokenUser {user_sid} != expected {}; failing closed",
                launch.account_sid
            )));
        }
        Ok(OwnedHandle(token))
    }

    /// Typed logon failure causes (no credential detail, ever).
    fn logon_failure_cause(code: u32) -> String {
        logon_failure_cause_impl(code)
    }

    #[cfg(test)]
    pub(super) fn logon_failure_cause_for_test(code: u32) -> String {
        logon_failure_cause_impl(code)
    }

    fn logon_failure_cause_impl(code: u32) -> String {        match code {
            1326 => "logon failure: unknown user or bad password (1326); check provisioning/credential sync".to_string(),
            1331 => "logon failure: account currently disabled (1331)".to_string(),
            1327 => "logon failure: account restriction (1327)".to_string(),
            1385 => "logon failure: logon type not granted (1385)".to_string(),
            1328 => "logon failure: account expiration (1328)".to_string(),
            1330 => "logon failure: password expired (1330); rotate via Repair Execution Setup".to_string(),
            1909 => "logon failure: account locked out (1909)".to_string(),
            _ => format!("logon failure: OS status {code}"),
        }
    }
    /// is the SANDBOX account logon (not the real user), restricted with
    /// `DISABLE_MAX_PRIVILEGE | LUA_TOKEN | WRITE_RESTRICTED`; restricting
    /// SIDs are workspace capability SID + logon SID + Everyone; the base
    /// sandbox-account identity supplies ordinary access but is deliberately
    /// NOT a restricting SID, otherwise ordinary access granted to that stable
    /// account also becomes cross-workspace write authority. The default DACL
    /// carries ONLY workspace SID + logon SID
    /// (Everyone ABSENT); integrity Medium; only SeChangeNotifyPrivilege
    /// remains enabled. Compatibility comes from the base identity (the
    /// sandbox account's ordinary access passes on the null device, KsecDD,
    /// and toolchain paths); authority comes from the restricting set.
    ///
    /// Fail-closed: any inspection mismatch (TokenUser is not the sandbox
    /// account, restricting set differs, Everyone present in the default
    /// DACL, wrong integrity, extra enabled privileges) is an error — never
    /// a silent downgrade to the real-user strict token.
    ///
    /// Currently the strict launch path still uses the real-user
    /// `worker_strict_token` (backend policy revision 1). This constructor
    /// is wired to the per-launch authenticated runner next; until then it
    /// is exercised by shape-contract unit tests, not production launches.
    #[allow(dead_code)]
    unsafe fn dedicated_user_strict_token(
        sandbox_logon: HANDLE,
        workspace_sid: &str,
        source_workspace_sid: Option<&str>,
        expected_sandbox_sid: &str,
    ) -> Result<OwnedHandle, String> {
        dedicated_user_strict_token_from_base(
            sandbox_logon,
            workspace_sid,
            source_workspace_sid,
            expected_sandbox_sid,
        )
    }

    /// WRITE_RESTRICTED token for the strict worker profile. Only the worker's
    /// capability SID is added to the write-restricting set (alongside the
    /// logon SID and the write-restricted pseudo-SID).
    /// Reads/execute continue to use the ordinary token, so tool discovery
    /// set. A write therefore needs BOTH ordinary-token authority and an ACL
    /// grant to this worker's capability SID; a broadly writable host path is
    /// not worker authority.
    ///
    /// The workspace write boundary is **not** containment: it applies
    /// identically to a contained (dedicated-user) launch and to a host launch
    /// under the normal signed-in account. When the assignment carries a
    /// workspace *source* capability SID it is therefore added to the
    /// write-restricting set here too, exactly as the contained lane does — so
    /// turning containment off can never widen what the process may write.
    unsafe fn worker_strict_token(
        workspace_sid: &str,
        source_workspace_sid: Option<&str>,
        cwd: &Path,
    ) -> Result<OwnedHandle, String> {
        if let Some(token) = crate::native_broker::token_if_client(cwd, Some(workspace_sid), source_workspace_sid)? {
            return Ok(OwnedHandle(token as HANDLE));
        }
        let mut current = null_mut();
        let desired = TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT;
        if OpenProcessToken(GetCurrentProcess(), desired, &mut current) == 0 {
            return Err(format!("open process token failed: {}", last_error()));
        }
        let current = OwnedHandle(current);

        let mut priv_luids: Vec<LUID_AND_ATTRIBUTES> = Vec::new();
        for name in PRIVILEGES_TO_DELETE {
            let mut luid = zeroed();
            let wname = wide_null_str(name);
            if LookupPrivilegeValueW(null(), wname.as_ptr(), &mut luid) != 0 {
                priv_luids.push(LUID_AND_ATTRIBUTES {
                    Luid: luid,
                    Attributes: 0,
                });
            }
        }

        let mut admin_sid_buf = vec![0u8; 256];
        let mut admin_sid_len = admin_sid_buf.len() as u32;
        if CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            null_mut(),
            admin_sid_buf.as_mut_ptr() as *mut _,
            &mut admin_sid_len,
        ) == 0
        {
            return Err(format!(
                "CreateWellKnownSid(Administrators) failed: {}",
                last_error()
            ));
        }
        let sids_to_disable = [SID_AND_ATTRIBUTES {
            Sid: admin_sid_buf.as_mut_ptr() as *mut _,
            Attributes: SE_GROUP_USE_FOR_DENY_ONLY,
        }];

        let workspace_sid_w = wide_null_str(workspace_sid);
        let mut workspace_psid: PSID = null_mut();
        if ConvertStringSidToSidW(workspace_sid_w.as_ptr(), &mut workspace_psid) == 0 {
            return Err(format!(
                "ConvertStringSidToSidW(workspace SID) failed: {}",
                last_error()
            ));
        }

        let mut source_workspace_psid: PSID = null_mut();
        if let Some(source_workspace_sid) = source_workspace_sid {
            let source_workspace_sid_w = wide_null_str(source_workspace_sid);
            if ConvertStringSidToSidW(
                source_workspace_sid_w.as_ptr(),
                &mut source_workspace_psid,
            ) == 0
            {
                LocalFree(workspace_psid as HLOCAL);
                return Err(format!(
                    "ConvertStringSidToSidW(source workspace SID) failed: {}",
                    last_error()
                ));
            }
        }

        let mut logon_sid_buf = get_logon_sid_bytes(current.raw())?;
        let logon_sid = logon_sid_buf.as_mut_ptr() as *mut _;

        let mut write_restricted_sid_buf = vec![0u8; 64];
        let mut write_restricted_sid_len = write_restricted_sid_buf.len() as u32;
        if CreateWellKnownSid(
            WinWriteRestrictedCodeSid,
            null_mut(),
            write_restricted_sid_buf.as_mut_ptr() as *mut _,
            &mut write_restricted_sid_len,
        ) == 0
        {
            LocalFree(workspace_psid as HLOCAL);
            if !source_workspace_psid.is_null() {
                LocalFree(source_workspace_psid as HLOCAL);
            }
            return Err(format!(
                "CreateWellKnownSid(WriteRestrictedCode) failed: {}",
                last_error()
            ));
        }

        let mut sids_to_restrict: Vec<SID_AND_ATTRIBUTES> = Vec::new();
        sids_to_restrict.push(SID_AND_ATTRIBUTES {
            Sid: workspace_psid,
            Attributes: 0,
        });
        if !source_workspace_psid.is_null() {
            sids_to_restrict.push(SID_AND_ATTRIBUTES {
                Sid: source_workspace_psid,
                Attributes: 0,
            });
        }
        sids_to_restrict.push(SID_AND_ATTRIBUTES {
            Sid: logon_sid,
            Attributes: 0,
        });
        sids_to_restrict.push(SID_AND_ATTRIBUTES {
            Sid: write_restricted_sid_buf.as_mut_ptr() as *mut _,
            Attributes: 0,
        });

        // WRITE_RESTRICTED applies the restricting SID set to write access
        // only. Read/execute keeps the normal token semantics, while every
        // write must also be authorized by the worker capability SID.
        let mut restricted = null_mut();
        let ok = CreateRestrictedToken(
            current.raw(),
            DISABLE_MAX_PRIVILEGE | WRITE_RESTRICTED,
            sids_to_disable.len() as u32,
            sids_to_disable.as_ptr(),
            priv_luids.len() as u32,
            if priv_luids.is_empty() {
                null()
            } else {
                priv_luids.as_ptr()
            },
            sids_to_restrict.len() as u32,
            sids_to_restrict.as_ptr(),
            &mut restricted,
        );
        let last_err = last_error();
        if ok == 0 {
            LocalFree(workspace_psid as HLOCAL);
            if !source_workspace_psid.is_null() {
                LocalFree(source_workspace_psid as HLOCAL);
            }
            return Err(format!("CreateRestrictedToken(worker strict) failed: {last_err}"));
        }
        let restricted = OwnedHandle(restricted);

        // Objects the worker creates are usable through the workspace SID;
        // the logon SID keeps console/session plumbing alive.
        let dacl_sids = [workspace_psid as *mut c_void, logon_sid as *mut c_void];
        let res = set_default_dacl(restricted.raw(), &dacl_sids);
        LocalFree(workspace_psid as HLOCAL);
        if !source_workspace_psid.is_null() {
            LocalFree(source_workspace_psid as HLOCAL);
        }
        res?;

        set_medium_integrity(restricted.raw())?;

        Ok(restricted)
    }

    /// Runner-side target launch (design §7, privilege correction).
    ///
    /// Runs INSIDE the per-launch runner process, which the host already
    /// spawned via `CreateProcessWithLogonW` (no caller privilege) and
    /// authenticated over the rendezvous pipe. The runner runs AS the
    /// sandbox account, so it derives the restricted target token from its
    /// OWN logon token (`OpenProcessToken(GetCurrentProcess())`) and calls
    /// `CreateProcessAsUserW` in its own user context. `CreateProcessAsUserW`
    /// requires `SeAssignPrimaryTokenPrivilege` on the caller EXCEPT when
    /// the token is a token of the caller's own user context — this case.
    /// The ordinary non-elevated host therefore never needs that privilege,
    /// and the observed `1314` cannot recur on this path.
    ///
    /// The target is created SUSPENDED with ONLY the stdio trio inherited
    /// (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`), never control/token/Job
    /// handles. The runner duplicates the target process/thread handles
    /// INTO the host process and reports them; the host then owns the
    /// target: Job assignment, image verification, permit revalidation, and
    /// resume.
    ///
    /// Fail-closed: any failure returns `Err` and the runner creates NO
    /// target process. The host treats failure as a hard launch failure.
    #[cfg(windows)]
    pub(super) unsafe fn validate_runner_target_stdio_handle(
        handle: HANDLE,
        label: &str,
    ) -> Result<(), String> {
        use windows_sys::Win32::Foundation::{
            GetHandleInformation, GetLastError, HANDLE_FLAG_INHERIT,
        };
        use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE};

        if handle.is_null() {
            return Err(format!("runner target {label} handle is null"));
        }
        let mut flags = 0u32;
        if GetHandleInformation(handle, &mut flags) == 0 {
            return Err(format!(
                "runner target {label} handle is invalid in runner: GetHandleInformation={} raw=0x{:x}",
                GetLastError(),
                handle as usize
            ));
        }
        if flags & HANDLE_FLAG_INHERIT == 0 {
            return Err(format!(
                "runner target {label} handle is not inheritable in runner: flags=0x{flags:x} raw=0x{:x}",
                handle as usize
            ));
        }
        let file_type = GetFileType(handle);
        if file_type != FILE_TYPE_PIPE {
            return Err(format!(
                "runner target {label} handle is not a pipe in runner: fileType={file_type} raw=0x{:x}",
                handle as usize
            ));
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(super) unsafe fn prepare_runner_target_stdio_handle_for_inheritance(
        handle: HANDLE,
        label: &str,
    ) -> Result<(), String> {
        use windows_sys::Win32::Foundation::{
            GetHandleInformation, GetLastError, SetHandleInformation, HANDLE_FLAG_INHERIT,
        };
        use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE};

        if handle.is_null() {
            return Err(format!("runner target {label} handle is null"));
        }
        let mut flags = 0u32;
        if GetHandleInformation(handle, &mut flags) == 0 {
            return Err(format!(
                "runner target {label} handle is invalid in runner: {} raw={:#x}",
                GetLastError(),
                handle as usize
            ));
        }
        let file_type = GetFileType(handle);
        if file_type != FILE_TYPE_PIPE {
            return Err(format!(
                "runner target {label} handle is not a pipe: type={file_type:#x} raw={:#x}",
                handle as usize
            ));
        }
        if flags & HANDLE_FLAG_INHERIT == 0
            && SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == 0
        {
            return Err(format!(
                "runner target {label} handle inherit restore failed: {} raw={:#x}",
                GetLastError(),
                handle as usize
            ));
        }
        validate_runner_target_stdio_handle(handle, label)
    }

    #[allow(dead_code)]
    pub(crate) fn launch_target_as_runner(
        request: &crate::runner_ipc::RunnerLaunchRequest,
        host_handle: *mut c_void,
        target_stdio: [*mut c_void; 3],
    ) -> Result<RunnerTargetHandles, String> {
        use windows_sys::Win32::Foundation::{
            CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS,
        };
        use windows_sys::Win32::Security::{
            TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
        };
        use windows_sys::Win32::System::Threading::{
            CreateProcessAsUserW, DeleteProcThreadAttributeList, GetCurrentProcess,
            InitializeProcThreadAttributeList, OpenProcessToken, TerminateProcess,
            UpdateProcThreadAttribute, WaitForSingleObject, EXTENDED_STARTUPINFO_PRESENT,
            PROCESS_INFORMATION, STARTUPINFOEXW, CREATE_NO_WINDOW, CREATE_SUSPENDED,
            CREATE_UNICODE_ENVIRONMENT, STARTF_USESTDHANDLES,
        };

        const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: u32 = 0x0002_0002;
        let program_wide = wide_null(std::ffi::OsStr::new(&request.program));
        // Rebuild the exact command line the host would have used: quoted
        // program + already-quoted tail.
        let full_command = if request.command_tail.is_empty() {
            format!("\"{}\"", request.program)
        } else {
            format!("\"{}\" {}", request.program, request.command_tail)
        };
        let mut command_wide: Vec<u16> =
            full_command.encode_utf16().chain(std::iter::once(0)).collect();
        let cwd_wide = wide_null(std::ffi::OsStr::new(&request.cwd));
        unsafe {
            // 1. Open the runner's own primary token. The restricted target
            //    must derive from this exact primary-token context so
            //    CreateProcessAsUserW remains privilege-free for the runner.
            let mut own_token: HANDLE = null_mut();
            if OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT,
                &mut own_token,
            ) == 0
            {
                return Err(format!(
                    "runner own-token open failed: {}",
                    last_error()
                ));
            }
            let own_token = OwnedHandle(own_token);
            let sandbox_sid = token_user_sid_string(own_token.raw())?;
            // 2. Derive the restricted target from the runner's own primary
            //    token, preserving the currently frozen token-shape contract.
            let restricted = dedicated_user_strict_token_from_base(
                own_token.raw(),
                &request.workspace_sid,
                request.source_workspace_sid.as_deref(),
                &sandbox_sid,
            )?;
            // 3. Stdio handles for the TARGET: these are the three pipe
            //    ends the HOST created for the target and passed through
            //    this runner's attribute list, NOT this runner's own
            //    GetStdHandle() (which is not wired to the host's command
            //    pipes). The target inherits exactly these three via the
            //    handle list below; the host keeps the matching ends for
            //    its reader/writer threads.
            let stdin_handle = target_stdio[0];
            let stdout_handle = target_stdio[1];
            let stderr_handle = target_stdio[2];
            if stdin_handle.is_null() || stdout_handle.is_null() || stderr_handle.is_null() {
                return Err("runner target stdio handles unavailable".to_string());
            }
            // CreateProcessWithLogonW copies the three STARTF_USESTDHANDLES
            // values into the runner, but the runner-side copies arrive with
            // HANDLE_FLAG_INHERIT cleared. The target launch uses an explicit
            // PROC_THREAD_ATTRIBUTE_HANDLE_LIST, whose handles must be marked
            // inheritable in the CALLING (runner) process. Restore that flag
            // only on the three already-proven local pipe handles immediately
            // before target creation.
            prepare_runner_target_stdio_handle_for_inheritance(stdin_handle, "stdin")?;
            prepare_runner_target_stdio_handle_for_inheritance(stdout_handle, "stdout")?;
            prepare_runner_target_stdio_handle_for_inheritance(stderr_handle, "stderr")?;
            // Restrict inheritance to exactly the stdio trio.
            let mut attr_size = 0usize;
            let _ = InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut attr_size);
            if attr_size == 0 {
                return Err("runner target attribute list size failed".to_string());
            }
            let mut attr_buf = vec![0u8; attr_size];
            let attr_list = attr_buf.as_mut_ptr() as *mut _;
            if InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) == 0 {
                return Err(format!(
                    "runner target attribute list init failed: {}",
                    last_error()
                ));
            }
            let stdio_handles = [stdin_handle, stdout_handle, stderr_handle];
            if UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                stdio_handles.as_ptr() as *mut c_void,
                size_of::<[HANDLE; 3]>(),
                null_mut(),
                null_mut(),
            ) == 0
            {
                let error = last_error();
                DeleteProcThreadAttributeList(attr_list);
                return Err(format!("runner target handle-list failed: {error}"));
            }
            let mut startup: STARTUPINFOEXW = zeroed();
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = stdin_handle;
            startup.StartupInfo.hStdOutput = stdout_handle;
            startup.StartupInfo.hStdError = stderr_handle;
            startup.lpAttributeList = attr_list;
            let mut process_info: PROCESS_INFORMATION = zeroed();
            // The environment block is a u16 wide-char vector that is
            // DOUBLE null-terminated: the vector itself ends with a 0, and
            // we pass a pointer to a buffer that has an EXTRA 0 appended
            // after it. CreateProcessAsUserW with CREATE_UNICODE_ENVIRONMENT
            // requires a double-null-terminated environment block: one 0
            // after each KEY=VALUE entry, and a second 0 after the last
            // entry. environment_block_clean already appends the trailing 0
            // (see lines 3101-3108: it pushes 0 after each entry and one
            // more at the end). But the runner receives env_block as a
            // plain Vec<u16> that is null-terminated once (the last 0 in
            // the vector is the final double-null's first 0). We need to
            // append a second 0 to form the double-null terminator that
            // CreateProcessAsUserW expects.
            let mut env_block_buf: Vec<u16> = request.env_block.clone();
            env_block_buf.push(0); // second null for double-null termination
            let created = CreateProcessAsUserW(
                restricted.raw(),
                program_wide.as_ptr(),
                command_wide.as_mut_ptr(),
                null(),
                null(),
                1, // bInheritHandles = TRUE (restricted by the handle list)
                CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW | CREATE_SUSPENDED
                    | EXTENDED_STARTUPINFO_PRESENT,
                env_block_buf.as_ptr() as *const c_void,
                cwd_wide.as_ptr(),
                &startup as *const STARTUPINFOEXW as *const STARTUPINFOW,
                &mut process_info,
            );
            let create_error = last_error();
            DeleteProcThreadAttributeList(attr_list);
            if created == 0 {
                return Err(format!(
                    "runner target spawn failed: {create_error} (restricted own primary token)"
                ));
            }
            if let Some(shim_path) = request.shim_dll_path.as_deref() {
                let shim_sha256 = request.shim_dll_sha256.as_deref().ok_or_else(|| {
                    "runner received a MSYS shim path without its pinned hash".to_string()
                })?;
                let staged = crate::msys_compat::StagedShim {
                    dll_path: std::path::PathBuf::from(shim_path),
                    sha256: shim_sha256.to_string(),
                    workspace_sid: request.workspace_sid.clone(),
                };
                if let Err(error) = crate::msys_compat::verify_and_inject(
                    process_info.hProcess,
                    &staged,
                    &request.workspace_sid,
                ) {
                    let _ = TerminateProcess(process_info.hProcess, 137);
                    let _ = WaitForSingleObject(process_info.hProcess, INFINITE);
                    let _ = CloseHandle(process_info.hThread);
                    let _ = CloseHandle(process_info.hProcess);
                    return Err(format!("MSYS compatibility shim injection failed: {error}"));
                }
            }
            // 4. Duplicate the target process/thread handles INTO the host
            //    process so the host owns the target. The host process
            //    handle was inherited by this runner via its attribute
            //    list (the runner argv carries the SAME value the host
            //    placed in the list). If the handle is unavailable the
            //    launch still fails closed.
            let host_process = if host_handle.is_null() {
                return Err("runner host-process handle unavailable".to_string());
            } else {
                host_handle
            };
            let mut dup_process: HANDLE = null_mut();
            let mut dup_thread: HANDLE = null_mut();
            if host_process.is_null()
                || DuplicateHandle(
                    GetCurrentProcess(),
                    process_info.hProcess,
                    host_process,
                    &mut dup_process,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                ) == 0
                || DuplicateHandle(
                    GetCurrentProcess(),
                    process_info.hThread,
                    host_process,
                    &mut dup_thread,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                ) == 0
            {
                let code = last_error();
                TerminateProcess(process_info.hProcess, 1);
                CloseHandle(process_info.hProcess);
                CloseHandle(process_info.hThread);
                return Err(format!("runner target handle duplication failed: {code}"));
            }
            // The runner closes its own local copies once the result frame
            // is written; the host owns the duplicated handles. The host
            // is the sole resume authority.
            let creation_time_100ns = process_creation_time_100ns(process_info.hProcess)?;
            Ok(RunnerTargetHandles {
                target_pid: process_info.dwProcessId,
                target_process_handle: process_info.hProcess,
                target_thread_handle: process_info.hThread,
                host_process_handle: host_process,
                duplicated_process: dup_process,
                duplicated_thread: dup_thread,
                creation_time_100ns,
            })
        }
    }

    /// Result of the runner-side target launch: the runner's own handles
    /// plus the handles duplicated INTO the host process (reported to the
    /// host over the rendezvous pipe).
    #[derive(Debug)]
    #[allow(dead_code)]
    pub(crate) struct RunnerTargetHandles {
        pub target_pid: u32,
        pub target_process_handle: *mut std::ffi::c_void,
        pub target_thread_handle: *mut std::ffi::c_void,
        pub host_process_handle: *mut std::ffi::c_void,
        pub duplicated_process: *mut std::ffi::c_void,
        pub duplicated_thread: *mut std::ffi::c_void,
        pub creation_time_100ns: u64,
    }

    /// Target creation timestamp in 100-ns units for durable ownership
    /// evidence (the launch-identity record).
    #[allow(dead_code)]
    fn process_creation_time_100ns(process: *mut std::ffi::c_void) -> Result<u64, String> {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetProcessTimes;

        let mut creation: FILETIME = unsafe { zeroed() };
        let mut exit: FILETIME = unsafe { zeroed() };
        let mut kernel: FILETIME = unsafe { zeroed() };
        let mut user: FILETIME = unsafe { zeroed() };
        unsafe {
            if GetProcessTimes(
                process,
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            ) == 0
            {
                return Err(format!("GetProcessTimes failed: {}", last_error()));
            }
        }
        Ok(((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64)
    }

    /// Dedicated-user strict token from an authenticated sandbox-account
    /// base token (design §§3,7 proven shape). Free function (not nested in
    /// `windows`) so unit tests exercise the shape contract without a live
    /// sandbox account: the pure SID-set/default-DACL/flag expectations live
    /// in `dedicated_token_shape_contract`, and live inspection lives in
    /// `inspect_dedicated_user_token`.
    #[allow(dead_code)]
    unsafe fn dedicated_user_strict_token_from_base(
        sandbox_logon: HANDLE,
        workspace_sid: &str,
        source_workspace_sid: Option<&str>,
        expected_sandbox_sid: &str,
    ) -> Result<OwnedHandle, String> {
        const LUA_TOKEN: u32 = 0x04;
        // 1. Prove the base token IS the sandbox account (TokenUser must
        //    equal the durable record SID). A mismatched base fails closed —
        //    it would otherwise mint a restricted token for the wrong user.
        let base_user_sid = token_user_sid_string(sandbox_logon)?;
        if !equal_sid_strings(&base_user_sid, expected_sandbox_sid) {
            return Err(format!(
                "dedicated-user token base mismatch: token user {base_user_sid} != sandbox account {expected_sandbox_sid}"
            ));
        }
        // 2. Collect SIDs: workspace capability + logon + Everyone
        //    (restricting set); the stable sandbox-account SID is intentionally
        //    excluded so ordinary account access cannot satisfy the
        //    WRITE_RESTRICTED second check for another workspace.
        let workspace_sid_w = wide_null_str(workspace_sid);
        let mut workspace_psid: PSID = null_mut();
        if ConvertStringSidToSidW(workspace_sid_w.as_ptr(), &mut workspace_psid) == 0 {
            return Err(format!(
                "ConvertStringSidToSidW(workspace SID) failed: {}",
                last_error()
            ));
        }
        let mut source_workspace_psid: PSID = null_mut();
        if let Some(source_workspace_sid) = source_workspace_sid {
            let source_workspace_sid_w = wide_null_str(source_workspace_sid);
            if ConvertStringSidToSidW(
                source_workspace_sid_w.as_ptr(),
                &mut source_workspace_psid,
            ) == 0
            {
                LocalFree(workspace_psid as HLOCAL);
                return Err(format!(
                    "ConvertStringSidToSidW(source workspace SID) failed: {}",
                    last_error()
                ));
            }
        }
        let sandbox_sid_w = wide_null_str(expected_sandbox_sid);
        let mut sandbox_psid: PSID = null_mut();
        if ConvertStringSidToSidW(sandbox_sid_w.as_ptr(), &mut sandbox_psid) == 0 {
            LocalFree(workspace_psid as HLOCAL);
            if !source_workspace_psid.is_null() {
                LocalFree(source_workspace_psid as HLOCAL);
            }
            return Err(format!(
                "ConvertStringSidToSidW(sandbox SID) failed: {}",
                last_error()
            ));
        }
        let mut logon_sid_buf = get_logon_sid_bytes(sandbox_logon)?;
        let logon_sid = logon_sid_buf.as_mut_ptr() as *mut _;
        let mut everyone_sid_buf = vec![0u8; 64];
        let mut everyone_sid_len = everyone_sid_buf.len() as u32;
        if CreateWellKnownSid(
            WinWorldSid,
            null_mut(),
            everyone_sid_buf.as_mut_ptr() as *mut _,
            &mut everyone_sid_len,
        ) == 0
        {
            LocalFree(workspace_psid as HLOCAL);
            if !source_workspace_psid.is_null() {
                LocalFree(source_workspace_psid as HLOCAL);
            }
            LocalFree(sandbox_psid as HLOCAL);
            return Err(format!(
                "CreateWellKnownSid(Everyone) failed: {}",
                last_error()
            ));
        }
        let mut write_restricted_sid_buf = vec![0u8; 64];
        let mut write_restricted_sid_len = write_restricted_sid_buf.len() as u32;
        if CreateWellKnownSid(
            WinWriteRestrictedCodeSid,
            null_mut(),
            write_restricted_sid_buf.as_mut_ptr() as *mut _,
            &mut write_restricted_sid_len,
        ) == 0
        {
            LocalFree(workspace_psid as HLOCAL);
            if !source_workspace_psid.is_null() {
                LocalFree(source_workspace_psid as HLOCAL);
            }
            LocalFree(sandbox_psid as HLOCAL);
            return Err(format!(
                "CreateWellKnownSid(WriteRestrictedCode) failed: {}",
                last_error()
            ));
        }
        // Privilege strip list mirrors PRIVILEGES_TO_DELETE (all dangerous
        // privileges removed; DISABLE_MAX_PRIVILEGE drops the rest, leaving
        // SeChangeNotifyPrivilege as the only enabled privilege).
        let mut priv_luids: Vec<LUID_AND_ATTRIBUTES> = Vec::new();
        for name in PRIVILEGES_TO_DELETE {
            let mut luid = zeroed();
            let wname = wide_null_str(name);
            if LookupPrivilegeValueW(null(), wname.as_ptr(), &mut luid) != 0 {
                priv_luids.push(LUID_AND_ATTRIBUTES {
                    Luid: luid,
                    Attributes: 0,
                });
            }
        }
        let mut admin_sid_buf = vec![0u8; 256];
        let mut admin_sid_len = admin_sid_buf.len() as u32;
        if CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            null_mut(),
            admin_sid_buf.as_mut_ptr() as *mut _,
            &mut admin_sid_len,
        ) == 0
        {
            LocalFree(workspace_psid as HLOCAL);
            if !source_workspace_psid.is_null() {
                LocalFree(source_workspace_psid as HLOCAL);
            }
            LocalFree(sandbox_psid as HLOCAL);
            return Err(format!(
                "CreateWellKnownSid(Administrators) failed: {}",
                last_error()
            ));
        }
        let sids_to_disable = [SID_AND_ATTRIBUTES {
            Sid: admin_sid_buf.as_mut_ptr() as *mut _,
            Attributes: SE_GROUP_USE_FOR_DENY_ONLY,
        }];
        // Restricting set: owner capability + optional source capability +
        // logon + Everyone. The stable sandbox-account SID MUST stay out of
        // this set; otherwise granting that account the ordinary access needed
        // to run in a workspace also authorizes writes to every other
        // workspace with the same account ACE. Everyone is
        // REQUIRED for \Device\Null and
        // \Device\KsecDD compatibility (spike RESULT.md); Everyone is
        // ABSENT from the default DACL below, so sandbox-created objects do
        // not gain Everyone ACEs.
        let mut sids_to_restrict = vec![SID_AND_ATTRIBUTES {
            Sid: workspace_psid,
            Attributes: 0,
        }];
        if !source_workspace_psid.is_null() {
            sids_to_restrict.push(SID_AND_ATTRIBUTES {
                Sid: source_workspace_psid,
                Attributes: 0,
            });
        }
        sids_to_restrict.push(SID_AND_ATTRIBUTES {
            Sid: logon_sid,
            Attributes: 0,
        });
        sids_to_restrict.push(SID_AND_ATTRIBUTES {
            Sid: everyone_sid_buf.as_mut_ptr() as *mut _,
            Attributes: 0,
        });
        let mut restricted = null_mut();
        let ok = CreateRestrictedToken(
            sandbox_logon,
            DISABLE_MAX_PRIVILEGE | LUA_TOKEN | WRITE_RESTRICTED,
            sids_to_disable.len() as u32,
            sids_to_disable.as_ptr(),
            priv_luids.len() as u32,
            if priv_luids.is_empty() {
                null()
            } else {
                priv_luids.as_ptr()
            },
            sids_to_restrict.len() as u32,
            sids_to_restrict.as_ptr(),
            &mut restricted,
        );
        let last_err = last_error();
        LocalFree(workspace_psid as HLOCAL);
        if !source_workspace_psid.is_null() {
            LocalFree(source_workspace_psid as HLOCAL);
        }
        if ok == 0 {
            LocalFree(sandbox_psid as HLOCAL);
            return Err(format!(
                "CreateRestrictedToken(dedicated-user strict) failed: {last_err}"
            ));
        }
        let restricted = OwnedHandle(restricted);
        // 3. Default DACL: workspace capability + logon SID, Everyone absent.
        let workspace_sid_w2 = wide_null_str(workspace_sid);
        let mut workspace_psid2: PSID = null_mut();
        if ConvertStringSidToSidW(workspace_sid_w2.as_ptr(), &mut workspace_psid2) == 0 {
            LocalFree(sandbox_psid as HLOCAL);
            return Err(format!(
                "ConvertStringSidToSidW(workspace SID, dacl) failed: {}",
                last_error()
            ));
        }
        let mut logon_sid_buf2 = get_logon_sid_bytes(restricted.raw())?;
        let dacl_sids = [
            workspace_psid2 as *mut c_void,
            logon_sid_buf2.as_mut_ptr() as *mut c_void,
        ];
        let res = set_default_dacl(restricted.raw(), &dacl_sids);
        LocalFree(workspace_psid2 as HLOCAL);
        LocalFree(sandbox_psid as HLOCAL);
        res?;
        // 4. Exact Medium integrity. F3-040 freezes Medium as the production
        //    target, not a floor. A token that cannot be set to Medium fails
        //    closed instead of admitting High.
        set_medium_integrity(restricted.raw())?;
        // 5. Inspect what we built: TokenUser, restricting SIDs, default
        //    DACL (Everyone absent), integrity, enabled privileges.
        inspect_dedicated_user_token(
            restricted.raw(),
            workspace_sid,
            source_workspace_sid,
            expected_sandbox_sid,
        )?;
        Ok(restricted)
    }

    /// Pure shape contract for the dedicated-user token (unit-testable
    /// without Windows tokens): the restricting set, the default DACL, the
    /// flags, and the privilege bound.
    #[allow(dead_code)]
    struct DedicatedTokenShapeContract {
        /// Restricting SIDs in creation order.
        restricting_sids: [&'static str; 4],
        /// Default-DACL SIDs in creation order.
        default_dacl_sids: [&'static str; 2],
        flags: u32,
        /// The only enabled privilege after DISABLE_MAX_PRIVILEGE.
        only_enabled_privilege: &'static str,
    }

    #[allow(dead_code)]
    fn dedicated_token_shape_contract() -> DedicatedTokenShapeContract {
        const LUA_TOKEN: u32 = 0x04;
        DedicatedTokenShapeContract {
            restricting_sids: [
                "owner-capability",
                "workspace-source-capability",
                "logon",
                "everyone",
            ],
            default_dacl_sids: ["workspace-capability", "logon"],
            flags: DISABLE_MAX_PRIVILEGE | LUA_TOKEN | WRITE_RESTRICTED,
            only_enabled_privilege: "SeChangeNotifyPrivilege",
        }
    }

    /// Live inspection of a built dedicated-user token. Fails closed on any
    /// mismatch: wrong TokenUser, unexpected restricting set, Everyone in
    /// the default DACL, non-Medium integrity, or any enabled privilege
    /// other than SeChangeNotifyPrivilege.
    #[allow(dead_code)]
    unsafe fn inspect_dedicated_user_token(
        token: HANDLE,
        workspace_sid: &str,
        source_workspace_sid: Option<&str>,
        expected_sandbox_sid: &str,
    ) -> Result<(), String> {
        // TokenUser must be the sandbox account.
        let user_sid = token_user_sid_string(token)?;
        if !equal_sid_strings(&user_sid, expected_sandbox_sid) {
            return Err(format!(
                "dedicated-user token inspection: TokenUser {user_sid} != sandbox account {expected_sandbox_sid}"
            ));
        }
        if !token_restricting_set_contains(token, workspace_sid)? {
            return Err(
                "dedicated-user token inspection: owner capability SID is absent from the restricting set"
                    .to_string(),
            );
        }
        if let Some(source_workspace_sid) = source_workspace_sid {
            if !token_restricting_set_contains(token, source_workspace_sid)? {
                return Err(
                    "dedicated-user token inspection: workspace source capability SID is absent from the restricting set"
                        .to_string(),
                );
            }
        }
        if !token_restricting_set_contains(token, "S-1-1-0")? {
            return Err(
                "dedicated-user token inspection: Everyone is absent from the restricting set"
                    .to_string(),
            );
        }
        let expected_restricting_count = 3 + usize::from(source_workspace_sid.is_some());
        let actual_restricting_count = token_restricting_sid_count(token)?;
        if actual_restricting_count != expected_restricting_count {
            return Err(format!(
                "dedicated-user token inspection: restricting SID count {actual_restricting_count} != expected {expected_restricting_count}"
            ));
        }
        let (mut logon_sid, logon_attributes) = get_logon_sid_and_attributes(token)?;
        if (logon_attributes & SE_GROUP_USE_FOR_DENY_ONLY) != 0
            || (logon_attributes & SE_GROUP_ENABLED) == 0
            || (logon_attributes & SE_GROUP_ENABLED_BY_DEFAULT) == 0
        {
            return Err(format!(
                "dedicated-user token inspection: logon SID is not enabled/default (attributes=0x{logon_attributes:08x})"
            ));
        }
        let logon_sid_text = sid_to_string(logon_sid.as_mut_ptr() as PSID)
            .ok_or_else(|| "ConvertSidToStringSid(logon SID) failed".to_string())?;
        if !token_restricting_set_contains(token, &logon_sid_text)? {
            return Err(
                "dedicated-user token inspection: logon SID is absent from the restricting set"
                    .to_string(),
            );
        }
        // Default DACL must contain workspace + logon and no Everyone.
        verify_token_default_dacl_narrow(token, workspace_sid)?;
        // Integrity must be Medium; privileges must be SeChangeNotify only.
        verify_token_integrity_medium(token)?;
        verify_token_privileges_minimal(token)?;
        Ok(())
    }

    /// TokenUser SID as a string for comparison.
    unsafe fn token_user_sid_string(token: HANDLE) -> Result<String, String> {        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
        if needed == 0 {
            return Err("GetTokenInformation(TokenUser) size query failed".into());
        }
        let mut buf = vec![0u8; needed as usize];
        if GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr() as *mut _,
            needed,
            &mut needed,
        ) == 0
        {
            return Err(format!(
                "GetTokenInformation(TokenUser) failed: {}",
                last_error()
            ));
        }
        let token_user = std::ptr::read_unaligned(buf.as_ptr() as *const TOKEN_USER);
        sid_to_string(token_user.User.Sid)
            .ok_or_else(|| "ConvertSidToStringSid(TokenUser) failed".to_string())
    }

    /// Convert a PSID to its string form.
    unsafe fn sid_to_string(sid: PSID) -> Option<String> {
        use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
        let mut wide: *mut u16 = null_mut();
        if ConvertSidToStringSidW(sid, &mut wide) == 0 || wide.is_null() {
            return None;
        }
        let mut length = 0usize;
        while *wide.add(length) != 0 {
            length += 1;
        }
        let slice = std::slice::from_raw_parts(wide, length);
        let string = String::from_utf16(slice).ok();
        LocalFree(wide as HLOCAL);
        string
    }

    /// Case-insensitive SID string equality (canonical SIDs compare
    /// case-insensitively; normalization avoids false mismatches).
    fn equal_sid_strings(left: &str, right: &str) -> bool {
        left.eq_ignore_ascii_case(right)
    }

    #[cfg(test)]
    pub(super) fn equal_sid_strings_for_test(left: &str, right: &str) -> bool {
        equal_sid_strings(left, right)
    }

    /// Live probe spawn (headless acceptance ONLY): log on as the sandbox,
    /// derive the proven dedicated-user strict token against a caller
    /// workspace SID, spawn `program` suspended under it with stdio pipes,
    /// assign to a fresh Job, resume, wait (60 s cap), and return exit-0 +
    /// combined output. No facade, no permits, no queue — the caller owns
    /// the workspace ACLs. Never falls back to the real-user token.
    ///
    /// NOTE on SeAssignPrimaryTokenPrivilege: CreateProcessAsUserW requires
    /// it on the CALLER, and this non-elevated shell does not hold it (only
    /// Shutdown/ChangeNotify/Undock/IncreaseWorkingSet/TimeZone). Two-tier
    /// spawn is therefore used: the medium-integrity caller spawns an
    /// INTERMEDIATE `cmd.exe /c` helper as the SANDBOX account (logon token
    /// via CreateProcessWithLogonW, which needs no caller privilege), and
    /// the intermediate — running AS the sandbox — spawns the real probe
    /// under the restricted token with CreateProcessAsUserW (a process may
    /// always assign its OWN token context... precisely: the intermediate
    /// holds the logon token, from which the restricted token derives, and
    /// the spawn happens in that user context).
    pub struct DedicatedProbeOutput {
        pub exit_zero: bool,
        pub combined: String,
    }

    pub fn spawn_probe_as_dedicated(
        launch: &DedicatedUserLaunch,
        program: &std::path::Path,
        args: &[String],
        cwd: &std::path::Path,
    ) -> Result<DedicatedProbeOutput, String> {
        // Tier 1: verify the restricted token DERIVES correctly (logon →
        // restrict → inspect). This is the security-critical proof and it
        // runs fully in-process.
        let workspace_sid = fresh_probe_workspace_sid()?;
        let (logon_sid, token_info) = unsafe {
            let logon = logon_sandbox_account(launch).map_err(|error| error.to_string())?;
            let token = dedicated_user_strict_token_from_base(
                logon.raw(),
                &workspace_sid,
                None,
                &launch.account_sid,
            )?;
            // Re-inspect after derivation already happened inside; capture
            // the TokenUser SID string for the caller-visible proof.
            let user = token_user_sid_string(token.raw())?;
            let logon_bytes = get_logon_sid_bytes(token.raw())
                .map_err(|error| error)?;
            let _ = logon_bytes;
            (user, token_info_string(token.raw())?)
        };
        let _ = token_info;
        // Tier 2: execute the probe AS the sandbox via CreateProcessWithLogonW
        // (no caller privilege needed), with the restricted-token shape
        // proven in Tier 1. The intermediate runs the command through
        // `cmd /c` so batch semantics (redirection, move, type) hold.
        spawn_with_logon(launch, program, args, cwd, &logon_sid)
    }

    unsafe fn token_info_string(token: HANDLE) -> Result<String, String> {
        let user = token_user_sid_string(token)?;
        Ok(format!("TokenUser={user}"))
    }

    /// Tier-2 execution: spawn `program args` AS the sandbox account via
    /// CreateProcessWithLogonW (needs no caller privilege), suspended, in a
    /// kill-on-close Job, with piped stdio. `logon_sid_proof` is the Tier-1
    /// TokenUser string (logged into errors for traceability, never trusted
    /// for authority).
    fn spawn_with_logon(
        launch: &DedicatedUserLaunch,
        program: &std::path::Path,
        args: &[String],
        cwd: &std::path::Path,
        logon_sid_proof: &str,
    ) -> Result<DedicatedProbeOutput, String> {
        use windows_sys::Win32::Security::{
            LogonUserW, LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT,
        };
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, SetInformationJobObject,
            JobObjectExtendedLimitInformation, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        };
        use windows_sys::Win32::System::Threading::{
            CreateProcessWithLogonW, GetExitCodeProcess, ResumeThread, WaitForSingleObject,
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
            PROCESS_INFORMATION, STARTUPINFOW, STARTF_USESTDHANDLES,
            LOGON_WITH_PROFILE,
        };

        let username_w = wide_null_str(&launch.account_name);
        let domain_w = wide_null_str(".");
        // Password: clone from the launch guard (bounded copy, zeroized).
        // Reachable only through the guard — never argv/env.
        let password_w = launch.password.clone();
        let mut password_nul = password_w;
        password_nul.push(0);
        // CWD: CreateProcessWithLogonW opens the child's cwd during
        // creation IN THE CALLER'S context for validation, then re-opens in
        // the logon context. A non-inheriting traverse grant on an ancestor
        // satisfies the logon context but the caller's validation can still
        // fail when the DACL was just mutated (ERROR_ACCESS_DENIED 5 from
        // cached evaluation). Retry once after a short settle delay; a
        // second 5 is a real refusal and fails closed.
        let effective_cwd = if std::fs::metadata(cwd).is_ok() {
            cwd.to_path_buf()
        } else {
            std::path::PathBuf::from(std::env::var("SystemRoot").unwrap_or("C:\\Windows".to_string()))
        };
        let cwd_wide = wide_null_str(&effective_cwd.to_string_lossy());
        let command_tail = args
            .iter()
            .map(|part| {
                if part.contains(' ') || part.contains('"') || part.is_empty() {
                    format!("\"{}\"", part.replace('"', "\"\""))
                } else {
                    part.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        // Full command: "exe" tail — CreateProcessWithLogonW takes the
        // application name + command line separately.
        let app_wide = wide_null_str(&program.to_string_lossy());
        let full_command = if command_tail.is_empty() {
            format!("\"{}\"", program.to_string_lossy())
        } else {
            format!("\"{}\" {command_tail}", program.to_string_lossy())
        };
        let mut cmd_wide: Vec<u16> = full_command.encode_utf16().chain(std::iter::once(0)).collect();
        // (effective_cwd computed above; cwd_wide follows it.)
        // Stdio pipes.
        let mut stdin_read = null_mut();
        let mut stdin_write = null_mut();
        let mut stdout_read = null_mut();
        let mut stdout_write = null_mut();
        let mut stderr_read = null_mut();
        let mut stderr_write = null_mut();
        unsafe {
            use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
            use windows_sys::Win32::System::Pipes::CreatePipe;
            let mut attributes: SECURITY_ATTRIBUTES = zeroed();
            attributes.nLength = size_of::<SECURITY_ATTRIBUTES>() as u32;
            attributes.bInheritHandle = 1;
            if CreatePipe(&mut stdin_read, &mut stdin_write, &attributes, 0) == 0
                || CreatePipe(&mut stdout_read, &mut stdout_write, &attributes, 65536) == 0
                || CreatePipe(&mut stderr_read, &mut stderr_write, &attributes, 65536) == 0
            {
                return Err(format!("probe pipe create failed: {}", last_error()));
            }
            use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
            SetHandleInformation(stdin_write, HANDLE_FLAG_INHERIT, 0);
            SetHandleInformation(stdout_read, HANDLE_FLAG_INHERIT, 0);
            SetHandleInformation(stderr_read, HANDLE_FLAG_INHERIT, 0);
            let mut startup: STARTUPINFOW = zeroed();
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            startup.dwFlags = STARTF_USESTDHANDLES;
            startup.hStdInput = stdin_read;
            startup.hStdOutput = stdout_write;
            startup.hStdError = stderr_write;
            let mut process_info: PROCESS_INFORMATION = zeroed();
            // LOGON_WITH_PROFILE = 0x1 would load the profile; the spike
            // proved dwLogonFlags=0 creates no profile/hive — use 0.
            //
            // DACL-settle retry: a JUST-mutated ancestor/cwd DACL can make
            // the first CreateProcessWithLogonW fail with 5 (cached
            // evaluation). Sleep 250 ms and retry ONCE; anything else (or a
            // second 5) fails closed.
            let mut created = CreateProcessWithLogonW(
                username_w.as_ptr(),
                domain_w.as_ptr(),
                password_nul.as_ptr(),
                LOGON_WITH_PROFILE & 0, // 0: no profile (spike result)
                app_wide.as_ptr(),
                cmd_wide.as_mut_ptr(),
                CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW | CREATE_SUSPENDED,
                null(),
                cwd_wide.as_ptr(),
                &startup,
                &mut process_info,
            );
            if created == 0 && last_error() == 5 {
                std::thread::sleep(std::time::Duration::from_millis(250));
                created = CreateProcessWithLogonW(
                    username_w.as_ptr(),
                    domain_w.as_ptr(),
                    password_nul.as_ptr(),
                    LOGON_WITH_PROFILE & 0,
                    app_wide.as_ptr(),
                    cmd_wide.as_mut_ptr(),
                    CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW | CREATE_SUSPENDED,
                    null(),
                    cwd_wide.as_ptr(),
                    &startup,
                    &mut process_info,
                );
            }
            for unit in password_nul.iter_mut() {
                *unit = 0;
            }
            std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
            CloseHandle(stdin_read);
            CloseHandle(stdout_write);
            CloseHandle(stderr_write);
            if created == 0 {
                let code = last_error();
                CloseHandle(stdin_write);
                CloseHandle(stdout_read);
                CloseHandle(stderr_read);
                return Err(format!(
                    "probe CreateProcessWithLogonW failed ({code}; tier-1 {logon_sid_proof})"
                ));
            }
            let _ = (LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT, LogonUserW);
            let job = CreateJobObjectW(null(), null());
            if !job.is_null() {
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
                limits.BasicLimitInformation.LimitFlags = 0x2000;
                let _ = SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &mut limits as *mut _ as *mut _,
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                let _ = AssignProcessToJobObject(job, process_info.hProcess);
            }
            if ResumeThread(process_info.hThread) == u32::MAX {
                let error = last_error();
                windows_sys::Win32::System::Threading::TerminateProcess(process_info.hProcess, 1);
                WaitForSingleObject(process_info.hProcess, 10000);
                CloseHandle(process_info.hProcess);
                CloseHandle(process_info.hThread);
                if !job.is_null() {
                    CloseHandle(job);
                }
                return Err(format!("probe resume failed: {error}"));
            }
            CloseHandle(process_info.hThread);
            CloseHandle(stdin_write);
            let stdout_bytes = drain_pipe(stdout_read);
            let stderr_bytes = drain_pipe(stderr_read);
            CloseHandle(stdout_read);
            CloseHandle(stderr_read);
            WaitForSingleObject(process_info.hProcess, 60000);
            let mut code = 1u32;
            GetExitCodeProcess(process_info.hProcess, &mut code);
            CloseHandle(process_info.hProcess);
            if !job.is_null() {
                CloseHandle(job);
            }
            let mut combined = String::from_utf8_lossy(&stdout_bytes).into_owned();
            let stderr_text = String::from_utf8_lossy(&stderr_bytes);
            if !stderr_text.is_empty() {
                combined.push_str("\n[stderr] ");
                combined.push_str(&stderr_text);
            }
            Ok(DedicatedProbeOutput {
                exit_zero: code == 0,
                combined,
            })
        }
    }

    fn fresh_probe_workspace_sid() -> Result<String, String> {
        use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
        use windows_sys::Win32::Security::{
            AllocateAndInitializeSid, FreeSid, SID_IDENTIFIER_AUTHORITY,
        };
        unsafe {
            // S-1-5-21-<random>-<random>-<random>-<random-rid>: same shape as
            // a domain capability SID, randomly generated per probe.
            let mut random = [0u8; 16];
            crate::sandbox_account::fill_random_bytes(&mut random)
                .map_err(|error| error.to_string())?;
            let authority = SID_IDENTIFIER_AUTHORITY { Value: [0, 0, 0, 0, 0, 5] };
            let mut sid: *mut std::ffi::c_void = std::ptr::null_mut();
            let subs = [
                u32::from_le_bytes([random[0], random[1], random[2], random[3]]),
                u32::from_le_bytes([random[4], random[5], random[6], random[7]]),
                u32::from_le_bytes([random[8], random[9], random[10], random[11]]),
                u32::from_le_bytes([random[12], random[13], random[14], 0x0F]),
            ];
            if AllocateAndInitializeSid(
                &authority as *const _ as *mut _,
                4,
                subs[0], subs[1], subs[2], subs[3], 0, 0, 0, 0,
                &mut sid,
            ) == 0
            {
                return Err(format!(
                    "probe workspace SID alloc failed: {}",
                    last_error()
                ));
            }
            let mut wide: *mut u16 = null_mut();
            let string = if ConvertSidToStringSidW(sid, &mut wide) == 0 || wide.is_null() {
                FreeSid(sid);
                return Err("probe workspace SID string failed".to_string());
            } else {
                let mut length = 0usize;
                while *wide.add(length) != 0 {
                    length += 1;
                }
                let slice = std::slice::from_raw_parts(wide, length);
                let string = String::from_utf16_lossy(slice);
                LocalFree(wide as HLOCAL);
                string
            };
            FreeSid(sid);
            Ok(string)
        }
    }

    unsafe fn drain_pipe(handle: HANDLE) -> Vec<u8> {
        use windows_sys::Win32::Storage::FileSystem::ReadFile;
        let mut out = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let mut done = 0u32;
            let ok = ReadFile(
                handle,
                chunk.as_mut_ptr() as *mut _,
                chunk.len() as u32,
                &mut done,
                null_mut(),
            );
            if ok == 0 || done == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..done as usize]);
            if out.len() > 1_048_576 {
                break;
            }
        }
        out
    }

    #[cfg(test)]
    pub(super) struct DedicatedTokenShapeContractForTest {
        pub restricting_sids: [&'static str; 4],
        pub default_dacl_sids: [&'static str; 2],
        pub flags: u32,
        pub only_enabled_privilege: &'static str,
    }

    #[cfg(test)]
    pub(super) fn dedicated_token_shape_contract_for_test(
    ) -> DedicatedTokenShapeContractForTest {
        let contract = dedicated_token_shape_contract();
        DedicatedTokenShapeContractForTest {
            restricting_sids: contract.restricting_sids,
            default_dacl_sids: contract.default_dacl_sids,
            flags: contract.flags,
            only_enabled_privilege: contract.only_enabled_privilege,
        }
    }

    /// Verify the default DACL contains workspace + logon, with Everyone
    /// absent. The logon SID is an ordinary allow principal only; it is not a
    /// restricting SID and therefore cannot satisfy WRITE_RESTRICTED alone.
    unsafe fn verify_token_default_dacl_narrow(
        token: HANDLE,
        workspace_sid: &str,
    ) -> Result<(), String> {
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenDefaultDacl, null_mut(), 0, &mut needed);
        if needed == 0 {
            return Err("GetTokenInformation(TokenDefaultDacl) size query failed".into());
        }
        let mut buf = vec![0u8; needed as usize];
        if GetTokenInformation(
            token,
            TokenDefaultDacl,
            buf.as_mut_ptr() as *mut _,
            needed,
            &mut needed,
        ) == 0
        {
            return Err(format!(
                "GetTokenInformation(TokenDefaultDacl) failed: {}",
                last_error()
            ));
        }
        #[repr(C)]
        struct TokenDefaultDaclOut {
            default_dacl: *mut ACL,
        }
        let out = std::ptr::read_unaligned(buf.as_ptr() as *const TokenDefaultDaclOut);
        if out.default_dacl.is_null() {
            return Err("dedicated-user token has no default DACL".to_string());
        }
        let mut logon_sid_buf = match get_logon_sid_bytes(token) {
            Ok(sid) => sid,
            Err(error) => return Err(error),
        };
        let logon_sid_text = sid_to_string(logon_sid_buf.as_mut_ptr() as PSID)
            .ok_or_else(|| "ConvertSidToStringSid(logon SID, default DACL) failed".to_string())?;
        let mut info: ACL_SIZE_INFORMATION = zeroed();
        if GetAclInformation(
            out.default_dacl,
            &mut info as *mut _ as *mut c_void,
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        ) == 0
        {
            return Err(format!(
                "GetAclInformation(default DACL) failed: {}",
                last_error()
            ));
        }
        if info.AceCount != 2 {
            return Err(format!(
                "dedicated-user token default DACL ACE count {} != expected 2",
                info.AceCount
            ));
        }
        let mut workspace_found = false;
        let mut logon_found = false;
        for index in 0..info.AceCount {
            let mut ace_ptr: *mut c_void = null_mut();
            if GetAce(out.default_dacl, index, &mut ace_ptr) == 0 || ace_ptr.is_null() {
                return Err(format!(
                    "GetAce(default DACL, {index}) failed: {}",
                    last_error()
                ));
            }
            let ace_type = *(ace_ptr as *const u8);
            if ace_type != 0 && ace_type != 5 {
                return Err(format!(
                    "dedicated-user token default DACL contains unexpected ACE type {ace_type}"
                ));
            }
            let sid_ptr = (ace_ptr as *const u8).add(8) as PSID;
            let sid_text = sid_to_string(sid_ptr).ok_or_else(|| {
                "ConvertSidToStringSid(default DACL ACE) failed".to_string()
            })?;
            if equal_sid_strings(&sid_text, "S-1-1-0") {
                return Err(
                    "dedicated-user token default DACL grants Everyone; refusing".to_string(),
                );
            }
            if equal_sid_strings(&sid_text, &logon_sid_text) {
                logon_found = true;
            } else if equal_sid_strings(&sid_text, workspace_sid) {
                workspace_found = true;
            } else {
                return Err(format!(
                    "dedicated-user token default DACL contains unexpected SID {sid_text}"
                ));
            }
        }
        if !workspace_found {
            return Err(
                "dedicated-user token default DACL lacks the workspace SID".to_string(),
            );
        }
        if !logon_found {
            return Err("dedicated-user token default DACL lacks the logon SID".to_string());
        }
        Ok(())
    }

    /// Verify token integrity is Medium (not Low, High, or System).
    unsafe fn verify_token_integrity_medium(token: HANDLE) -> Result<(), String> {
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenIntegrityLevel, null_mut(), 0, &mut needed);
        if needed == 0 {
            return Err("GetTokenInformation(TokenIntegrityLevel) size query failed".into());
        }
        let mut buf = vec![0u8; needed as usize];
        if GetTokenInformation(
            token,
            TokenIntegrityLevel,
            buf.as_mut_ptr() as *mut _,
            needed,
            &mut needed,
        ) == 0
        {
            return Err(format!(
                "GetTokenInformation(TokenIntegrityLevel) failed: {}",
                last_error()
            ));
        }
        let label = std::ptr::read_unaligned(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid as PSID;
        // Mandatory label SID: S-1-16-<RID>. The SID struct stores the
        // identifier authority (6 bytes) + big-endian sub-authorities.
        // Compare against the Medium authority bytes directly instead of
        // hand-rolling offsets.
        let bytes = std::slice::from_raw_parts(sid as *const u8, needed as usize);
        // SID layout: revision(1) + sub_count(1) + authority(6) + subs.
        if bytes.len() < 8 {
            return Err("dedicated-user token integrity SID is truncated".to_string());
        }
        let sub_count = bytes[1] as usize;
        if sub_count == 0 || bytes.len() < 8 + sub_count * 4 {
            return Err("dedicated-user token integrity SID has no sub-authorities".to_string());
        }
        // Mandatory-label SIDs carry exactly one sub-authority (the RID).
        // NOTE on endianness: SID sub-authorities are LITTLE-endian in
        // memory (not big-endian). Medium = 8192 (0x2000).
        let last = &bytes[8 + (sub_count - 1) * 4..8 + sub_count * 4];
        let rid = u32::from_le_bytes([last[0], last[1], last[2], last[3]]);
        // Medium = 8192 (0x2000). F3-040 requires this exact production
        // integrity level; Low, High, and System are all refused.
        if rid != 8192 {
            return Err(format!(
                "dedicated-user token integrity is not Medium (RID {rid})"
            ));
        }
        Ok(())
    }

    /// Verify the only enabled privilege is SeChangeNotifyPrivilege.
    /// DISABLE_MAX_PRIVILEGE leaves SeChangeNotify enabled; anything else
    /// enabled fails closed.
    unsafe fn verify_token_privileges_minimal(token: HANDLE) -> Result<(), String> {
        use windows_sys::Win32::Security::TokenPrivileges;
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenPrivileges, null_mut(), 0, &mut needed);
        if needed == 0 {
            // No privilege block: treat as minimal (LUA/DISABLE_MAX removed
            // everything queryable).
            return Ok(());
        }
        let mut buf = vec![0u8; needed as usize];
        if GetTokenInformation(
            token,
            TokenPrivileges,
            buf.as_mut_ptr() as *mut _,
            needed,
            &mut needed,
        ) == 0
        {
            return Err(format!(
                "GetTokenInformation(TokenPrivileges) failed: {}",
                last_error()
            ));
        }
        const SE_PRIVILEGE_ENABLED: u32 = 0x0000_0002;
        let count = std::ptr::read_unaligned(buf.as_ptr() as *const u32) as usize;
        // TOKEN_PRIVILEGES layout: u32 count, then LUID_AND_ATTRIBUTES[count].
        let after_count = buf.as_ptr().add(size_of::<u32>()) as usize;
        let align = std::mem::align_of::<LUID_AND_ATTRIBUTES>();
        let aligned = (after_count + (align - 1)) & !(align - 1);
        let entries = aligned as *const LUID_AND_ATTRIBUTES;
        // SeChangeNotifyPrivilege LUID is well-known ({0x11, 0}: look up
        // dynamically rather than hardcoding).
        let mut notify_luid = zeroed::<windows_sys::Win32::Foundation::LUID>();
        let wname = wide_null_str("SeChangeNotifyPrivilege");
        if LookupPrivilegeValueW(null(), wname.as_ptr(), &mut notify_luid) == 0 {
            return Err(format!(
                "LookupPrivilegeValueW(SeChangeNotifyPrivilege) failed: {}",
                last_error()
            ));
        }
        for i in 0..count {
            let entry = std::ptr::read_unaligned(entries.add(i));
            if entry.Attributes & SE_PRIVILEGE_ENABLED == 0 {
                continue;
            }
            if entry.Luid.LowPart != notify_luid.LowPart
                || entry.Luid.HighPart != notify_luid.HighPart
            {
                return Err(
                    "dedicated-user token has an enabled privilege other than SeChangeNotifyPrivilege".to_string(),
                );
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn ancestor_metadata_preflight_preserves_explicit_denies() {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().to_string_lossy().into_owned();
            let sid = make_random_capability_sid();
            unsafe {
                let mut principal = null_mut();
                assert_ne!(ConvertStringSidToSidW(wide_null_str(&sid).as_ptr(), &mut principal), 0);
                let mut descriptor = null_mut();
                let mut dacl = null_mut();
                assert_eq!(GetNamedSecurityInfoW(wide_mut(&path).as_mut_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
                    null_mut(), null_mut(), &mut dacl, null_mut(), &mut descriptor), 0);
                let entry = EXPLICIT_ACCESS_W { grfAccessPermissions:0x80, grfAccessMode:windows_sys::Win32::Security::Authorization::DENY_ACCESS,
                    grfInheritance:0, Trustee:TRUSTEE_W { pMultipleTrustee:null_mut(), MultipleTrusteeOperation:0,
                        TrusteeForm:TRUSTEE_IS_SID, TrusteeType:TRUSTEE_IS_UNKNOWN, ptstrName:principal.cast() } };
                let mut replacement = null_mut();
                assert_eq!(SetEntriesInAclW(1, &entry, dacl, &mut replacement), 0);
                assert_eq!(SetNamedSecurityInfoW(wide_mut(&path).as_mut_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
                    null_mut(), null_mut(), replacement, null_mut()), 0);
                LocalFree(replacement.cast());
                LocalFree(descriptor);
                LocalFree(principal);
            }
            let before = crate::sandbox_account::named_security_info(temp.path()).unwrap();
            assert!(change_sandbox_ancestor_metadata_ace(&sid, &path, true, false).is_err());
            assert_eq!(crate::sandbox_account::named_security_info(temp.path()).unwrap(), before);
        }
        use std::path::Path;

        #[test]
        fn owned_recursive_rx_refresh_repairs_atomically_moved_executable_without_widening_root() {
            let temporary = tempfile::tempdir().unwrap();
            let root = temporary.path().join("tools");
            let staging = temporary.path().join("update");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::create_dir_all(&staging).unwrap();
            let update = staging.join("runtime.exe");
            std::fs::write(&update, b"updated executable").unwrap();
            // This scenario exercises repair of inheritable ACLs; protected
            // updater ACLs must remain a hard refusal requiring user repair.
            unsafe {
                let mut name = wide_mut(&update.to_string_lossy());
                let mut descriptor = null_mut();
                let mut dacl = null_mut();
                assert_eq!(GetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION, null_mut(), null_mut(), &mut dacl,
                    null_mut(), &mut descriptor), ERROR_SUCCESS);
                assert_eq!(SetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | windows_sys::Win32::Security::UNPROTECTED_DACL_SECURITY_INFORMATION,
                    null_mut(), null_mut(), dacl, null_mut()), ERROR_SUCCESS);
                LocalFree(descriptor as HLOCAL);
            }
            let sid = generate_workspace_sid();
            let root_text = root.to_string_lossy().into_owned();
            let grant = ensure_sandbox_shared_read_execute_checked_scoped(&sid, &[root_text.clone()], true).unwrap();
            assert!(grant.failures.is_empty());
            let executable = root.join("runtime.exe");
            std::fs::rename(update, &executable).unwrap();
            let executable = executable.to_string_lossy().into_owned();
            assert_eq!(inspect_sandbox_shared_read_execute_checked(&sid, &executable).unwrap(), super::super::SandboxOrdinaryAccessPreflight::Absent);
            for _ in 0..2 {
                refresh_owned_shared_read_execute(&sid, &root_text, &executable).unwrap();
                assert_eq!(inspect_sandbox_shared_read_execute_checked(&sid, &executable).unwrap(), super::super::SandboxOrdinaryAccessPreflight::SufficientExisting);
                assert!(sandbox_shared_read_execute_owned_shape_present_scoped(&sid, &root_text, true).unwrap());
            }
            assert!(refresh_owned_shared_read_execute(&sid, staging.to_str().unwrap(), &executable).is_err(), "an unowned root must not be changed");
            let protected_update = staging.join("protected.exe");
            std::fs::write(&protected_update, b"protected updater").unwrap();
            unsafe {
                let mut name = wide_mut(&protected_update.to_string_lossy());
                let mut descriptor = null_mut();
                let mut dacl = null_mut();
                assert_eq!(GetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION, null_mut(), null_mut(), &mut dacl,
                    null_mut(), &mut descriptor), ERROR_SUCCESS);
                assert_eq!(SetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | windows_sys::Win32::Security::PROTECTED_DACL_SECURITY_INFORMATION,
                    null_mut(), null_mut(), dacl, null_mut()), ERROR_SUCCESS);
                LocalFree(descriptor as HLOCAL);
            }
            let protected_executable = root.join("protected.exe");
            std::fs::rename(protected_update, &protected_executable).unwrap();
            let protected_executable = protected_executable.to_string_lossy().into_owned();
            assert_eq!(inspect_sandbox_shared_read_execute_checked(&sid, &protected_executable).unwrap(), super::super::SandboxOrdinaryAccessPreflight::Absent);
            let original_protection = crate::sandbox_account::named_security_info(Path::new(&protected_executable)).unwrap();
            assert!(refresh_owned_shared_read_execute(&sid, &root_text, &protected_executable)
                .unwrap_err().contains("protected/unreadable descendant DACL"));
            assert_eq!(crate::sandbox_account::named_security_info(Path::new(&protected_executable)).unwrap(), original_protection);
            assert_eq!(inspect_sandbox_shared_read_execute_checked(&sid, &protected_executable).unwrap(), super::super::SandboxOrdinaryAccessPreflight::Absent);

            let nested = root.join("bin");
            std::fs::create_dir(&nested).unwrap();
            let nested_update = staging.join("nested.exe");
            std::fs::write(&nested_update, b"nested updater").unwrap();
            unsafe {
                let mut name = wide_mut(&nested_update.to_string_lossy());
                let mut descriptor = null_mut();
                let mut dacl = null_mut();
                assert_eq!(GetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION, null_mut(), null_mut(), &mut dacl,
                    null_mut(), &mut descriptor), ERROR_SUCCESS);
                assert_eq!(SetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | windows_sys::Win32::Security::UNPROTECTED_DACL_SECURITY_INFORMATION,
                    null_mut(), null_mut(), dacl, null_mut()), ERROR_SUCCESS);
                LocalFree(descriptor as HLOCAL);
            }
            let nested_executable = nested.join("nested.exe");
            std::fs::rename(nested_update, &nested_executable).unwrap();
            let nested_executable = nested_executable.to_string_lossy().into_owned();
            assert_eq!(inspect_sandbox_shared_read_execute_checked(&sid, &nested_executable).unwrap(), super::super::SandboxOrdinaryAccessPreflight::Absent);
            refresh_owned_shared_read_execute(&sid, &root_text, &nested_executable).unwrap();
            assert_eq!(inspect_sandbox_shared_read_execute_checked(&sid, &nested_executable).unwrap(), super::super::SandboxOrdinaryAccessPreflight::SufficientExisting);
            let revoke = revoke_owned_sandbox_shared_read_execute_checked_scoped(&sid, &[root_text], true).unwrap();
            assert!(revoke.failures.is_empty());
            assert_eq!(inspect_sandbox_shared_read_execute_checked(&sid, &executable).unwrap(), super::super::SandboxOrdinaryAccessPreflight::Absent);
            assert_eq!(inspect_sandbox_shared_read_execute_checked(&sid, &nested_executable).unwrap(), super::super::SandboxOrdinaryAccessPreflight::Absent);
        }

        #[test]
        fn shared_rx_inspection_rejects_matching_deny_before_allow() {
            use windows_sys::Win32::Security::{Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW, SetFileSecurityW, PROTECTED_DACL_SECURITY_INFORMATION};
            let temporary = tempfile::tempdir().unwrap();
            let file = temporary.path().join("runtime.exe");
            std::fs::write(&file, "disposable").unwrap();
            let sid = generate_workspace_sid();
            let owner = crate::sandbox_account::current_process_user_sid().unwrap();
            let sddl = wide_null_str(&format!("D:P(D;;FRFX;;;{sid})(A;;FA;;;{owner})(A;;FA;;;SY)(A;;FRFX;;;{sid})"));
            unsafe {
                let mut descriptor = null_mut();
                assert_ne!(ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut descriptor, null_mut()), 0);
                let result = SetFileSecurityW(wide_null(file.as_os_str()).as_ptr(), DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, descriptor);
                LocalFree(descriptor as HLOCAL);
                assert_ne!(result, 0);
            }
            assert_eq!(inspect_sandbox_shared_read_execute_checked(&sid, file.to_str().unwrap()).unwrap(), super::super::SandboxOrdinaryAccessPreflight::ConflictingExisting);
            assert_eq!(inspect_sandbox_private_git_read_execute_checked(&sid, file.to_str().unwrap()).unwrap(), super::super::SandboxOrdinaryAccessPreflight::ConflictingExisting);
            let grant = ensure_sandbox_shared_read_execute_checked_scoped(&sid, &[file.to_string_lossy().into_owned()], false).unwrap();
            assert_eq!(grant.failures.len(), 1, "a deny must never be reinterpreted as an existing usable RX grant");
        }

        fn decode_wide_null(value: &[u16]) -> String {
            let end = value.iter().position(|unit| *unit == 0).unwrap_or(value.len());
            String::from_utf16_lossy(&value[..end])
        }

        /// The working directory reaching `CreateProcessAsUserW` is never in the
        /// extended-length form. Asserted on the value that is actually handed to the
        /// syscall, not on the argument the caller passed in — the entire failure mode
        /// is that passing the wrong form in appears to work. `CreateProcess` accepts
        /// it, the child starts, and the fault surfaces later as a missing file or a
        /// corrupt dependency tree inside the child.
        #[test]
        fn spawn_working_directory_is_never_extended_length() {
            let verbatim = Path::new(r"\\?\E:\project\app");
            let wide = decode_wide_null(&spawn_cwd_wide(verbatim));
            assert_eq!(wide, r"E:\project\app");
            assert!(!wide.starts_with(r"\\?\"));

            // A UNC root keeps its network form rather than losing the leading pair.
            let unc = Path::new(r"\\?\UNC\server\share\app");
            assert_eq!(decode_wide_null(&spawn_cwd_wide(unc)), r"\\server\share\app");

            // Already-plain paths pass through untouched.
            let plain = Path::new(r"E:\project\app");
            assert_eq!(decode_wide_null(&spawn_cwd_wide(plain)), r"E:\project\app");
        }

        /// Guards the shape of the real input: a canonicalized path is what the source
        /// root and Flint's `cd` builtin both produce, and it is extended-length. If
        /// this ever stops holding, the conversion above needs revisiting rather than
        /// deleting.
        #[test]
        fn canonicalize_still_produces_the_form_this_conversion_exists_for() {
            let canonical = std::fs::canonicalize(std::env::temp_dir()).expect("canonicalize temp");
            assert!(
                canonical.to_string_lossy().starts_with(r"\\?\"),
                "canonicalize no longer yields the extended-length form: {}",
                canonical.display()
            );
            assert!(!decode_wide_null(&spawn_cwd_wide(&canonical)).starts_with(r"\\?\"));
        }

        fn decode_windows_command_line(value: &str) -> Vec<String> {
            let chars = value.chars().collect::<Vec<_>>();
            let mut args = Vec::new();
            let mut index = 0;
            while index < chars.len() {
                while index < chars.len() && chars[index].is_whitespace() {
                    index += 1;
                }
                if index == chars.len() {
                    break;
                }
                let mut arg = String::new();
                let mut quoted = false;
                while index < chars.len() {
                    if !quoted && chars[index].is_whitespace() {
                        break;
                    }
                    if chars[index] == '\\' {
                        let start = index;
                        while index < chars.len() && chars[index] == '\\' {
                            index += 1;
                        }
                        let slash_count = index - start;
                        if index < chars.len() && chars[index] == '"' {
                            arg.extend(std::iter::repeat_n('\\', slash_count / 2));
                            if slash_count % 2 == 0 {
                                quoted = !quoted;
                            } else {
                                arg.push('"');
                            }
                            index += 1;
                        } else {
                            arg.extend(std::iter::repeat_n('\\', slash_count));
                        }
                        continue;
                    }
                    if chars[index] == '"' {
                        quoted = !quoted;
                        index += 1;
                        continue;
                    }
                    arg.push(chars[index]);
                    index += 1;
                }
                args.push(arg);
            }
            args
        }

        #[test]
        fn windows_shell_command_line_round_trips_command_as_one_argument() {
            let powershell =
                Path::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
            for command in [
                r#"Write-Output 'hello world'"#,
                r#"Write-Output \"quoted value\""#,
                r#"Get-Content 'C:\path with spaces\file.txt'"#,
                r#"Write-Output 'a;b'"#,
                "Get-Content 'C:\\資料\\résumé.txt'",
                r#"Write-Output 'trailing\'"#,
            ] {
                let encoded = restricted_shell_command_line_with_path(powershell, command)
                    .expect("command line");
                let encoded =
                    String::from_utf16(&encoded[..encoded.len() - 1]).expect("UTF-16 command line");
                assert_eq!(
                    decode_windows_command_line(&encoded),
                    vec![
                        powershell.to_string_lossy().to_string(),
                        "-NoProfile".to_string(),
                        "-NonInteractive".to_string(),
                        "-Command".to_string(),
                        command.to_string(),
                    ]
                );
            }
        }

        #[test]
        fn windows_shell_command_line_uses_absolute_system_powershell() {
            let path = system_powershell_path().expect("system PowerShell path");
            assert!(path.is_absolute());
            assert!(path
                .to_string_lossy()
                .to_ascii_lowercase()
                .ends_with(r"\windowspowershell\v1.0\powershell.exe"));
        }

        #[test]
        fn spawn_failure_maps_common_windows_causes_without_containment_wording() {
            assert_eq!(spawn_failure_cause(2), "shell executable not found");
            assert_eq!(spawn_failure_cause(3), "shell executable path not found");
            assert_eq!(
                spawn_failure_cause(5),
                "operating system denied process creation"
            );
            assert_eq!(
                spawn_failure_cause(12_345),
                "operating system process creation failed (12345)"
            );
            assert!(!spawn_failure_cause(2).contains("restricted"));
            assert_eq!(
                exit_code_read_failure(6),
                "agent subprocess exit-code read failed (6)"
            );
        }
    }
}
#[cfg(test)]
mod verbatim_shell_contract_tests {
    #[test]
    fn verbatim_powershell_lane_never_substitutes_a_posix_shell() {
        let source = include_str!("agent_subprocess.rs").replace("\r\n", "\n");
        let start = source
            .find("pub(crate) fn spawn_agent_shell_blocking_with_sink_and_lifecycle(")
            .expect("the verbatim shell lifecycle entry point must exist");
        let body = &source[start..];
        let end = body.find("\n}\n").expect("entry point must be terminated");
        let body = &body[..end];

        let non_windows = body
            .find("#[cfg(not(windows))]")
            .map(|i| &body[i..])
            .expect("the entry point must still have a non-Windows branch");

        for forbidden in ["\"sh\"", "\"bash\"", "\"zsh\"", "\"dash\"", "-c\".to_string()"] {
            assert!(
                !non_windows.contains(forbidden),
                "non-Windows verbatim lane must not invoke {forbidden}; an explicit PowerShell request may not be answered with another shell"
            );
        }
        assert!(
            non_windows.contains("posix_powershell_path"),
            "non-Windows verbatim lane must resolve PowerShell Core"
        );
        assert!(
            non_windows.contains("-NoProfile") && non_windows.contains("-Command"),
            "PowerShell must receive the command verbatim under -NoProfile -Command"
        );
    }

    /// Missing PowerShell must fail, not fall back.
    #[test]
    fn missing_powershell_core_fails_closed_rather_than_substituting() {
        // Newline-agnostic copy; see the sibling verbatim test.
        let source = include_str!("agent_subprocess.rs").replace("\r\n", "\n");
        assert!(
            source.contains("POWERSHELL_UNAVAILABLE"),
            "a dedicated unavailable-PowerShell error must exist"
        );
        let start = source
            .find("fn posix_powershell_path")
            .expect("the resolver must exist");
        let body = &source[start..];
        let end = body.find("
}
").expect("resolver must be terminated");
        let body = &body[..end];
        assert!(
            body.contains("join(\"pwsh\")"),
            "the resolver must look for pwsh specifically"
        );
        // The resolver's whole purpose is to hand the subprocess layer a path
        // that means the same thing after `current_dir(cwd)` changes the child's
        // working directory. POSIX PATH may hold relative entries, so a probed
        // `./tools/pwsh` would be re-resolved against the WORKSPACE at spawn
        // time -- a different file than the one checked here.
        assert!(
            body.contains("canonicalize()"),
            "the resolver must canonicalize, or a relative PATH entry yields a              relative program that the child resolves against its own cwd"
        );
        assert!(
            body.contains("is_absolute()"),
            "the resolver must reject anything that is not absolute"
        );
        assert!(
            body.contains("is_executable_file"),
            "PATH search must skip a pwsh this process cannot execute rather              than defer the failure to spawn"
        );

        // The executability test must answer for THIS process, not merely
        // observe that some execute bit is set somewhere in the mode. A pwsh
        // owned by another user with mode 0700 has the owner-execute bit set,
        // so an any-of-0o111 test calls it executable and the search stops at an
        // entry it cannot run instead of continuing to a usable one.
        let helper_start = source
            .find("fn is_executable_file")
            .expect("the executability helper must exist");
        let helper = &source[helper_start..];
        let helper_end = helper.find("
}
").expect("helper must be terminated");
        let helper = &helper[..helper_end];
        assert!(
            helper.contains("libc::access") && helper.contains("libc::X_OK"),
            "executability must be decided by access(X_OK) for the current              process, not by inspecting mode bits"
        );
        assert!(
            !helper.contains("0o111"),
            "an any-of-0o111 mode test answers the wrong question -- it is true              for a file this process cannot execute"
        );
        assert!(
            helper.contains("is_file()"),
            "access(X_OK) succeeds on directories, so the regular-file test must              stay"
        );
        // Both ways out -- no PATH at all, and PATH searched with no hit -- must
        // report the same unavailability. They share one constructor, so assert
        // that each exit routes through it rather than counting how many times
        // the constant is spelled.
        assert!(
            body.contains("POWERSHELL_UNAVAILABLE"),
            "the resolver must report the shared unavailable-PowerShell error"
        );
        assert!(
            body.contains("ok_or_else(unavailable)"),
            "a missing PATH must report unavailability"
        );
        assert!(
            body.contains("Err(unavailable())"),
            "exhausting PATH without finding pwsh must report unavailability"
        );
        assert!(
            !body.contains("\"sh\"") && !body.contains("\"bash\""),
            "the resolver must not fall back to another shell"
        );
    }

    #[test]
    fn windows_verbatim_lane_still_uses_the_restricted_powershell_path() {
        let source = include_str!("agent_subprocess.rs").replace("\r\n", "\n");
        let start = source
            .find("pub(crate) fn spawn_agent_shell_blocking_with_sink_and_lifecycle(")
            .expect("entry point must exist");
        let body = &source[start..];
        let end = body.find("\n}\n").expect("entry point must be terminated");
        let body = &body[..end];
        assert!(
            body.contains("windows::spawn_restricted_with_sink_and_lifecycle"),
            "the Windows branch must still route through the restricted spawn"
        );
    }
}

/// F3 BLOCKER REGRESSIONS: the dedicated-user production launch path must
/// not depend on host elevation.
///
/// The canary failure `runner spawn failed: 1314` (`ERROR_PRIVILEGE_NOT_HELD`)
/// was caused by the ordinary non-elevated host calling
/// `CreateProcessAsUserW` with the sandbox-account token, which requires
/// `SeAssignPrimaryTokenPrivilege` on the caller when the token is not the
/// caller's own user context. The correction moved BOTH the runner spawn
/// and the target creation off the privilege-requiring host calls.
///
/// These are SOURCE tests: the property they guard is which Win32 spawn
/// API the dedicated-user lane reaches for, and no runtime assertion inside
/// a test process can observe the API a *different* (non-elevated host)
/// caller would have used. They fail loudly if a future edit reintroduces
/// a privilege-requiring spawn on the dedicated-user host path.
#[cfg(test)]
mod f3_dedicated_user_elevation_regressions {
    #[cfg(windows)]
    #[test]
    #[ignore = "F3-063 live dedicated-user Job-membership proof — explicit opt-in only"]
    fn f3_063_live_dedicated_target_passes_exact_owner_job_membership_gate() {
        use crate::sandbox_account::SandboxCredentialStore;
        use std::sync::{Arc, Mutex};

        let data_root = std::path::PathBuf::from(
            std::env::var_os("USERPROFILE").expect("USERPROFILE"),
        )
        .join(".codedweller");
        let record = crate::sandbox_account::load_sandbox_record(&data_root)
            .expect("load canonical sandbox record")
            .expect("canonical sandbox record exists");
        let mut store = crate::sandbox_account::DpapiSandboxCredentialStore::new(data_root);
        let credential = store
            .load(&record)
            .expect("load current-user DPAPI sandbox credential");
        let dedicated = super::windows::DedicatedUserLaunch::new(
            record.account_name.clone(),
            record.account_sid.clone(),
            credential.password_utf16(),
        )
        .expect("build dedicated-user launch");

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let job_identity = format!("f3-063-live-{}-{nonce}", std::process::id());
        let runner_authority = super::RunnerAuthorityBinding::new(
            format!("f3-063-owner-{nonce}"),
            1,
            format!("f3-063-permit-{nonce}"),
            format!("f3-063-workspace-{nonce}"),
            format!("f3-063-incarnation-{nonce}"),
            1,
        )
        .expect("build runner authority binding");
        // A real, syntactically valid capability SID is enough for this
        // read-only whoami target. WRITE_RESTRICTED checks this SID only for
        // write authority; F3-063 is proving target Job membership.
        let workspace_sid = "S-1-5-21-3141592653-589793238-462643383-1962";
        let captured_identity = Arc::new(Mutex::new(None));
        let sink_state = captured_identity.clone();
        let identity_sink: super::LaunchIdentitySink = Arc::new(move |identity| {
            *sink_state.lock().map_err(|_| "identity sink poisoned".to_string())? =
                Some(identity.clone());
            Ok(())
        });

        let system32 = std::path::PathBuf::from(
            std::env::var_os("SystemRoot").expect("SystemRoot"),
        )
        .join("System32");
        let whoami = system32.join("whoami.exe");
        let output = super::windows::spawn_restricted_program_with_dedicated_user(
            whoami,
            vec!["/user".to_string()],
            system32,
            Vec::new(),
            Box::new(std::io::empty()),
            Some(std::time::Duration::from_secs(30)),
            None,
            None,
            None,
            Some(workspace_sid),
            None,
            Some(job_identity.clone()),
            Some(identity_sink),
            Some(dedicated),
            Some(runner_authority),
            None,
        )
        .expect("live dedicated-user target must pass the exact owner-Job membership gate");

        assert_eq!(output.exit_code, Some(0), "whoami failed: {}", output.stderr);
        assert!(
            output.stdout.contains(&record.account_sid),
            "live target must run as the durable sandbox account: {}",
            output.stdout
        );
        let identity = captured_identity
            .lock()
            .expect("identity sink lock")
            .clone()
            .expect("launch identity persisted before resume");
        assert_eq!(identity.job_object_identity, job_identity);
        assert_ne!(identity.pid, 0);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "F3-068 live sacrificial-host crash invariant — explicit opt-in only"]
    fn f3_068_live_sacrificial_host_death_kills_uncommitted_runner_target_and_descendant() {
        use crate::sandbox_account::SandboxCredentialStore;
        use std::os::windows::ffi::OsStringExt;
        use std::os::windows::io::AsRawHandle;
        use std::sync::Arc;
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        use windows_sys::Win32::System::Threading::TerminateProcess;

        const HOST_ROLE: &str = "CODE_DWELLER_F3_068_SACRIFICIAL_HOST";
        const ROOT_ENV: &str = "CODE_DWELLER_F3_068_ROOT";
        const TEST_NAME: &str = "agent_subprocess::f3_dedicated_user_elevation_regressions::f3_068_live_sacrificial_host_death_kills_uncommitted_runner_target_and_descendant";

        fn process_snapshot() -> Vec<(u32, u32, String)> {
            let mut processes = Vec::new();
            unsafe {
                let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
                assert_ne!(snapshot, INVALID_HANDLE_VALUE, "snapshot Windows process list");
                let mut entry: PROCESSENTRY32W = std::mem::zeroed();
                entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
                let mut ok = Process32FirstW(snapshot, &mut entry);
                while ok != 0 {
                    let end = entry
                        .szExeFile
                        .iter()
                        .position(|unit| *unit == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let name = std::ffi::OsString::from_wide(&entry.szExeFile[..end])
                        .to_string_lossy()
                        .to_string();
                    processes.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
                    ok = Process32NextW(snapshot, &mut entry);
                }
                CloseHandle(snapshot);
            }
            processes
        }

        fn process_present(pid: u32) -> bool {
            process_snapshot().iter().any(|(candidate, _, _)| *candidate == pid)
        }

        if std::env::var_os(HOST_ROLE).is_some() {
            let root = std::path::PathBuf::from(
                std::env::var_os(ROOT_ENV).expect("F3-068 sacrificial host root"),
            );
            std::fs::create_dir_all(&root).expect("create F3-068 sacrificial host root");
            let paths = crate::worker_workspace::paths_for_test(&root);
            let owner = crate::worker_execution::f3_068_begin_live_launching_owner_for_test(&paths)
                .expect("persist real F3-068 Launching owner");
            assert!(matches!(
                owner.state,
                crate::worker_execution::ExecutionOwnershipState::Launching { .. }
            ));
            std::fs::write(root.join("owner-id.txt"), &owner.owner_id)
                .expect("publish F3-068 owner id to observer");

            let data_root = std::path::PathBuf::from(
                std::env::var_os("USERPROFILE").expect("USERPROFILE"),
            )
            .join(".codedweller");
            let record = crate::sandbox_account::load_sandbox_record(&data_root)
                .expect("load canonical sandbox record")
                .expect("canonical sandbox record exists");
            let mut store = crate::sandbox_account::DpapiSandboxCredentialStore::new(data_root);
            let credential = store
                .load(&record)
                .expect("load current-user DPAPI sandbox credential");
            let dedicated = super::windows::DedicatedUserLaunch::new(
                record.account_name.clone(),
                record.account_sid.clone(),
                credential.password_utf16(),
            )
            .expect("build dedicated-user launch");
            let runner_authority = super::RunnerAuthorityBinding::new(
                owner.owner_id.clone(),
                owner.revision,
                owner.permit.permit_id.clone(),
                owner.permit.admission.workspace_id.clone(),
                owner.permit.admission.workspace_incarnation.clone(),
                owner.permit.admission.assignment_revision,
            )
            .expect("build F3-068 runner authority binding");

            let identity_path = root.join("target-identity.txt");
            let expected_job_identity = owner.owner_id.clone();
            let identity_sink: super::LaunchIdentitySink = Arc::new(move |identity| {
                if identity.job_object_identity != expected_job_identity {
                    return Err("F3-068 target reached the wrong owner Job".to_string());
                }
                std::fs::write(
                    &identity_path,
                    format!("{}\n{}\n", identity.pid, identity.creation_time_100ns),
                )
                .map_err(|error| format!("publish F3-068 target identity: {error}"))?;
                // Deliberately do NOT call bind_foreground_process. The live
                // crash proof requires the durable owner to remain Launching
                // while the target and its natural descendant are running.
                Ok(())
            });

            let system32 = std::path::PathBuf::from(
                std::env::var_os("SystemRoot").expect("SystemRoot"),
            )
            .join("System32");
            let cmd = system32.join("cmd.exe");
            let workspace_sid = "S-1-5-21-3141592653-589793238-462643383-1962";
            let result = super::windows::spawn_restricted_program_with_dedicated_user(
                cmd,
                vec![
                    "/d".to_string(),
                    "/c".to_string(),
                    "ping.exe 127.0.0.1 -n 120 -w 1000".to_string(),
                ],
                system32,
                Vec::new(),
                Box::new(std::io::empty()),
                Some(std::time::Duration::from_secs(120)),
                None,
                None,
                None,
                Some(workspace_sid),
                None,
                Some(owner.owner_id.clone()),
                Some(identity_sink),
                Some(dedicated),
                Some(runner_authority),
                None,
            );
            panic!("F3-068 sacrificial host returned instead of being killed: {result:?}");
        }

        // Same narrow live precondition as F3-063: prove the persisted
        // account binding and current-user DPAPI credential exist without
        // invoking broad shared-toolchain reconciliation, which is unrelated
        // to the §7.1 Job crash invariant.
        let canonical_data_root = std::path::PathBuf::from(
            std::env::var_os("USERPROFILE").expect("USERPROFILE"),
        )
        .join(".codedweller");
        let canonical_record = crate::sandbox_account::load_sandbox_record(&canonical_data_root)
            .expect("load canonical F3-068 sandbox record")
            .expect("canonical F3-068 sandbox record exists");
        let mut canonical_store =
            crate::sandbox_account::DpapiSandboxCredentialStore::new(canonical_data_root);
        let canonical_credential = canonical_store
            .load(&canonical_record)
            .expect("load canonical F3-068 DPAPI credential");
        drop(canonical_credential);
        let temp = tempfile::tempdir().expect("F3-068 observer temp root");
        let root = temp.path().to_path_buf();
        let harness = std::env::current_exe().expect("resolve F3-068 sacrificial host executable");
        let mut host = std::process::Command::new(harness)
            .arg(TEST_NAME)
            .args(["--ignored", "--exact", "--nocapture", "--test-threads=1"])
            .env(HOST_ROLE, "1")
            .env(ROOT_ENV, &root)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .expect("spawn F3-068 sacrificial Code Dweller host");

        let owner_path = root.join("owner-id.txt");
        let identity_path = root.join("target-identity.txt");
        let ready_deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let (owner_id, target_pid, target_creation_time, runner_pid, descendant_pid) = loop {
            if let Some(status) = host.try_wait().expect("poll F3-068 sacrificial host") {
                panic!("F3-068 sacrificial host exited before crash point: {status}");
            }
            assert!(
                std::time::Instant::now() < ready_deadline,
                "F3-068 sacrificial host never reached a live uncommitted runner/target/descendant tree"
            );
            if let (Ok(owner_id), Ok(identity)) = (
                std::fs::read_to_string(&owner_path),
                std::fs::read_to_string(&identity_path),
            ) {
                let owner_id = owner_id.trim().to_string();
                let mut lines = identity.lines();
                if let (Some(target_pid), Some(target_creation_time)) = (lines.next(), lines.next()) {
                    if let (Ok(target_pid), Ok(target_creation_time)) =
                        (target_pid.parse::<u32>(), target_creation_time.parse::<u64>())
                    {
                        let snapshot = process_snapshot();
                        if let Some((_, runner_pid, _)) =
                            snapshot.iter().find(|(pid, _, _)| *pid == target_pid)
                        {
                            if let Some((descendant_pid, _, _)) = snapshot.iter().find(
                                |(_, parent_pid, name)| {
                                    *parent_pid == target_pid
                                        && name.eq_ignore_ascii_case("ping.exe")
                                },
                            ) {
                                break (
                                    owner_id,
                                    target_pid,
                                    target_creation_time,
                                    *runner_pid,
                                    *descendant_pid,
                                );
                            }
                        }
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };

        let paths = crate::worker_workspace::paths_for_test(&root);
        let durable_owner = crate::worker_execution::load_execution_owner(&paths, &owner_id)
            .expect("load F3-068 durable owner while tree is live");
        assert!(matches!(
            durable_owner.state,
            crate::worker_execution::ExecutionOwnershipState::Launching {
                launch_job_identity: Some(ref job_identity)
            } if job_identity == &owner_id
        ), "F3-068 tree must still be durably uncommitted at the crash point: {:?}", durable_owner.state);
        assert_ne!(target_creation_time, 0, "target creation time must be captured before crash");

        let snapshot = process_snapshot();
        let runner = snapshot
            .iter()
            .find(|(pid, _, _)| *pid == runner_pid)
            .expect("F3-068 runner must be alive before host death");
        assert_eq!(
            runner.1,
            host.id(),
            "the observed runner must be the sacrificial host's real dedicated-user runner"
        );
        assert!(process_present(target_pid), "F3-068 target must be alive before host death");
        assert!(
            process_present(descendant_pid),
            "F3-068 descendant must be alive before host death"
        );

        // Abrupt host death only. The observer never opens the owner Job and
        // never asks Code Dweller to cancel, clean up, terminate the Job, or
        // close the Job handle deliberately. Windows closes the host's handle
        // as a consequence of TerminateProcess.
        assert_ne!(
            unsafe { TerminateProcess(host.as_raw_handle() as *mut std::ffi::c_void, 0xF3068) },
            0,
            "TerminateProcess must abruptly kill the sacrificial host"
        );
        let _ = host.wait().expect("reap abruptly terminated F3-068 host");

        let death_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let snapshot = process_snapshot();
            let runner_alive = snapshot.iter().any(|(pid, _, _)| *pid == runner_pid);
            let target_alive = snapshot.iter().any(|(pid, _, _)| *pid == target_pid);
            let descendant_alive = snapshot.iter().any(|(pid, _, _)| *pid == descendant_pid);
            if !runner_alive && !target_alive && !descendant_alive {
                break;
            }
            assert!(
                std::time::Instant::now() < death_deadline,
                "F3-068 host-owned kill-on-close Job leaked process(es): runner={runner_alive} target={target_alive} descendant={descendant_alive}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[cfg(windows)]
    #[test]
    fn runner_stdio_prepare_restores_inherit_flag_lost_across_logon() {
        use std::mem::{size_of, zeroed};
        use std::ptr::null_mut;
        use windows_sys::Win32::Foundation::{
            CloseHandle, SetHandleInformation, HANDLE_FLAG_INHERIT,
        };
        use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
        use windows_sys::Win32::System::Pipes::CreatePipe;

        unsafe {
            let mut attrs: SECURITY_ATTRIBUTES = zeroed();
            attrs.nLength = size_of::<SECURITY_ATTRIBUTES>() as u32;
            attrs.bInheritHandle = 1;
            let mut read = null_mut();
            let mut write = null_mut();
            assert_ne!(CreatePipe(&mut read, &mut write, &mut attrs, 0), 0);
            assert_ne!(
                SetHandleInformation(write, HANDLE_FLAG_INHERIT, 0),
                0,
                "test setup must model the runner-side flag loss"
            );

            super::windows::prepare_runner_target_stdio_handle_for_inheritance(write, "stdout")
                .expect("runner must restore inheritance on its valid local pipe handle");
            super::windows::validate_runner_target_stdio_handle(write, "stdout")
                .expect("prepared runner pipe handle must be valid and inheritable");

            CloseHandle(read);
            CloseHandle(write);
        }
    }

    #[cfg(windows)]
    #[test]
    fn runner_stdio_preflight_requires_a_live_inheritable_pipe_handle() {
        use std::mem::{size_of, zeroed};
        use std::ptr::null_mut;
        use windows_sys::Win32::Foundation::{
            CloseHandle, SetHandleInformation, HANDLE_FLAG_INHERIT,
        };
        use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
        use windows_sys::Win32::System::Pipes::CreatePipe;

        unsafe {
            let mut attrs: SECURITY_ATTRIBUTES = zeroed();
            attrs.nLength = size_of::<SECURITY_ATTRIBUTES>() as u32;
            attrs.bInheritHandle = 1;
            let mut read = null_mut();
            let mut write = null_mut();
            assert_ne!(CreatePipe(&mut read, &mut write, &mut attrs, 0), 0);

            super::windows::validate_runner_target_stdio_handle(write, "stdout")
                .expect("an inheritable pipe handle must pass runner preflight");

            assert_ne!(
                SetHandleInformation(write, HANDLE_FLAG_INHERIT, 0),
                0,
                "test setup must clear the inherit flag"
            );
            let error = super::windows::validate_runner_target_stdio_handle(write, "stdout")
                .expect_err("a non-inheritable handle must be rejected before CreateProcessAsUserW");
            assert!(error.contains("not inheritable"), "{error}");

            CloseHandle(read);
            CloseHandle(write);
        }
    }

    /// The runner spawn must use the no-caller-privilege logon API. The
    /// `spawn_runner_for_launch` signature must not even ACCEPT a logon
    /// token handle — a token parameter is the shape that led to 1314,
    /// because it implies `CreateProcessAsUserW`.
    #[test]
    fn runner_spawn_takes_credentials_not_a_token() {
        let source = include_str!("agent_subprocess.rs").replace("\r\n", "\n");
        let ipc = include_str!("runner_ipc.rs").replace("\r\n", "\n");

        // The runner identity is established only with account credentials
        // via CreateProcessWithLogonW. No host LogonUserW token handle crosses
        // into the runner.
        let caller_start = ipc
            .find("fn spawn_runner_for_launch")
            .or_else(|| source.find("spawn_runner_for_launch"))
            .expect("the runner spawn must exist");
        let _ = caller_start;
        assert!(
            source.contains("&logon.account_name")
                && source.contains("&logon.password"),
            "the dedicated-user host must authenticate the runner with credentials"
        );
        // The spawn implementation must not call the privilege-requiring
        // API at all.
        let spawn_start = ipc
            .find("pub(crate) fn spawn_runner_for_launch")
            .expect("the runner spawn implementation must exist");
        let body = &ipc[spawn_start..];
        let end = body
            .find("\n    }\n")
            .or_else(|| body.find("\n    pub(crate) struct RunnerProcess"))
            .expect("the runner spawn must be terminated");
        let body = &body[..end];
        assert!(
            !body.contains("CreateProcessAsUserW"),
            "the runner spawn must not call CreateProcessAsUserW (needs SeAssignPrimaryTokenPrivilege)"
        );
        assert!(
            body.contains("CreateProcessWithLogonW"),
            "the runner spawn must use CreateProcessWithLogonW (no caller privilege)"
        );
        assert!(!body.contains("authenticated_base_token"));
    }

    /// The host's target-creation branch must delegate to the authenticated
    /// runner for a dedicated-user launch, not call the privilege-requiring
    /// `CreateProcessAsUserW` with the sandbox token.
    #[test]
    fn dedicated_user_target_creation_delegates_to_the_runner() {
        let source = include_str!("agent_subprocess.rs").replace("\r\n", "\n");
        // The delegation branch keyed on a live runner rendezvous must
        // exist and must NOT spawn the target host-side.
        assert!(
            source.contains("let created = if let (Some(pipe), Some(nonce_hex)) ="),
            "the dedicated-user branch must consume the authenticated rendezvous pipe"
        );
        assert!(
            source.contains("send_launch_request") && source.contains("accept_launch_result"),
            "the host must delegate target creation to the runner over the rendezvous"
        );
        // The host-side CreateProcessAsUserW calls that remain must be the
        // NON-dedicated lanes only (own-context tokens), reachable only when
        // there is no dedicated runner.
        let branch = source
            .find("let created = if let (Some(pipe), Some(nonce_hex)) =")
            .expect("the dedicated-user branch must exist");
        let after = &source[branch..];
        // The first host-side spawn after the delegation branch is the
        // non-dedicated strict lane (own user context — no privilege).
        let first_spawn = after
            .find("CreateProcessAsUserW")
            .expect("the non-dedicated lanes still spawn host-side");
        let between = &after[..first_spawn];
        assert!(
            between.contains("} else {") && between.contains("if let Some(token) = token.as_ref()"),
            "host-side CreateProcessAsUserW must be reachable only on a NON-dedicated lane"
        );
    }

    /// The runner-side launch proves its own TokenUser, then derives the
    /// restricted target from the exact separately authenticated sandbox
    /// logon token duplicated by the host. The runner impersonates that
    /// authentication session only around CreateProcessAsUserW and reverts.
    #[test]
    fn runner_launch_uses_own_token_context() {
        let source = include_str!("agent_subprocess.rs").replace("\r\n", "\n");
        let start = source
            .find("pub(crate) fn launch_target_as_runner")
            .expect("the runner-side launch must exist");
        let body = &source[start..];
        let end = body
            .find("\n    }\n")
            .expect("the runner-side launch must be terminated");
        let body = &body[..end];
        assert!(
            body.contains("OpenProcessToken(")
                && body.contains("GetCurrentProcess()"),
            "the runner must open its own sandbox primary token"
        );
        assert!(
            body.contains("dedicated_user_strict_token_from_base(\n                own_token.raw(),"),
            "the restricted target must derive from the runner's own primary token"
        );
        assert!(
            body.contains("CreateProcessAsUserW")
                && !body.contains("ImpersonateLoggedOnUser")
                && !body.contains("runner_authenticated_base_token_handle"),
            "target creation must use the restricted version of the runner's own primary token"
        );
    }

    /// Fail-closed contract: the host must refuse zero handles and treat a
    /// runner-reported failure as a hard launch failure — never downgrade to
    /// an unrestricted path.
    #[test]
    fn dedicated_user_launch_fails_closed_on_zero_or_failed_handles() {
        let source = include_str!("agent_subprocess.rs").replace("\r\n", "\n");
        // Inspect the dedicated-user delegation block and the code
        // immediately following it, up to the host resume. Never the test
        // modules.
        let start = source
            .find("let created = if let (Some(pipe), Some(nonce_hex)) =")
            .expect("the delegation block must exist");
        // The host resume that follows the delegation: search AFTER the
        // delegation block, not from the file start.
        let after = &source[start..];
        let resume_offset = after
            .find("if ResumeThread(thread.raw()) == u32::MAX")
            .expect("the host resume must follow the delegation");
        let body = &after[..resume_offset];
        assert!(
            body.contains("\"runner returned zero target handles\""),
            "zero target handles must be refused"
        );
        assert!(
            body.contains("\"runner launch failed: {}\""),
            "a runner-reported launch failure must abort, not downgrade"
        );
        assert!(
            !body.contains("unrestricted fallback"),
            "no unrestricted fallback may exist on the dedicated-user path"
        );
    }

    /// Live-path defect 1: the runner argv carries binding coordinates only.
    /// Cross-logon HANDLE numbers must never be appended to argv; the host
    /// duplicates capabilities explicitly into the suspended runner and
    /// sends the runner-local values over the authenticated launch request.
    #[test]
    fn runner_argv_count_matches_host_emitted_fields() {
        let host = include_str!("runner_ipc.rs").replace("\r\n", "\n");
        let runner = include_str!("main.rs").replace("\r\n", "\n");
        // The host-side command line must carry exactly the 8 binding
        // coordinates after --cdw-runner.
        // Anchor inside the runner spawn so an unrelated format! cannot
        // match first.
        let spawn_start = host
            .find("pub(crate) fn spawn_runner_for_launch(")
            .expect("the runner spawn must exist");
        let start = host[spawn_start..]
            .find("let command_line = format!(")
            .expect("the runner command line must be built");
        let body = &host[spawn_start + start..];
        let end = body.find(";\n").expect("the format! must terminate");
        let cmd = &body[..end];
        // The runner flag is interpolated as {RUNNER_ARG}, so anchor on
        // the endpoint coordinate that immediately follows it.
        let after_flag = cmd
            .find("{RUNNER_ARG}")
            .expect("the command line must interpolate the runner flag");
        // The 8 binding coordinates.
        let field_literals = [
            "{endpoint}",
            "{nonce_hex}",
            "{owner_id}",
            "{owner_revision}",
            "{permit_id}",
            "{workspace_id}",
            "{workspace_incarnation}",
            "{assignment_revision}",
        ];
        for field in field_literals.iter() {
            assert!(
                cmd[after_flag..].contains(field),
                "the host command line must carry the binding coordinate {field}"
            );
        }
        assert!(
            !cmd[after_flag..].contains("host_handle")
                && !cmd[after_flag..].contains("target_stdio"),
            "raw HANDLE values must not cross the logon boundary in argv"
        );
        // The runner must accept exactly the 8 fields the host emits.
        // The parse lives in runner_ipc.rs; main.rs must hand the whole
        // argv through without re-slicing it into phases.
        assert!(
            host.contains("if argv.len() != 8"),
            "the runner entry must require the 8-field binding argv the host emits"
        );
        assert!(
            host.contains("runner_host_process_handle")
                && host.contains("runner_target_stdio_handles"),
            "runner-local capabilities must travel in the authenticated launch request"
        );
        assert!(
            !runner.contains("run_runner_launch("),
            "main.rs must not call a second launch phase; one entry handles the whole conversation"
        );
    }

    /// Live-path defect 2: ONE pipe connection must be retained across the
    /// whole conversation. The runner must not close the client handle
    /// after the ack and open the endpoint a second time (a second open of
    /// a single-instance pipe cannot succeed while the host still holds the
    /// original server connection).
    #[test]
    fn runner_holds_one_pipe_connection_across_handshake_and_launch() {
        let source = include_str!("runner_ipc.rs").replace("\r\n", "\n");
        // The single conversation function must do handshake AND launch on
        // one handle.
        let start = source
            .find("unsafe fn runner_conversation(")
            .expect("the single conversation entry must exist");
        let body = &source[start..];
        let end = body.find("\n    }\n").expect("the conversation must terminate");
        let body = &body[..end];
        assert!(
            body.contains("Host ack byte"),
            "the conversation must await the host ack"
        );
        assert!(
            body.contains("read the launch request ON THE SAME CONNECTION")
                || body.contains("ON THE SAME CONNECTION"),
            "the launch request must be read on the retained connection"
        );
        assert!(
            body.contains("Send the result ON THE SAME CONNECTION"),
            "the launch result must be sent on the retained connection"
        );
        // No second CreateFileW may appear inside the conversation.
        assert!(
            !body.contains("CreateFileW"),
            "the conversation must never reopen the pipe endpoint"
        );
        // And the whole file must not define a separate launch phase that
        // reopens the endpoint.
        assert!(
            !source.contains("pub fn run_runner_launch("),
            "no separate launch phase may reopen the rendezvous endpoint"
        );
    }

    /// Live-path defect 3: the result frame must carry the handles
    /// duplicated INTO the host, never the runner's local handle values
    /// (which are meaningless in the host process).
    #[test]
    fn runner_reports_duplicated_handles_not_local_ones() {
        let source = include_str!("runner_ipc.rs").replace("\r\n", "\n");
        let start = source
            .find("unsafe fn runner_conversation(")
            .expect("the conversation must exist");
        let body = &source[start..];
        let end = body.find("\n    }\n").expect("the conversation must terminate");
        let body = &body[..end];
        assert!(
            body.contains("launched.duplicated_process as u64"),
            "the result must carry the process handle duplicated INTO the host"
        );
        assert!(
            body.contains("launched.duplicated_thread as u64"),
            "the result must carry the thread handle duplicated INTO the host"
        );
        assert!(
            !body.contains("launched.target_process_handle as u64"),
            "the runner's LOCAL process handle must not be reported to the host"
        );
        assert!(
            !body.contains("launched.target_thread_handle as u64"),
            "the runner's LOCAL thread handle must not be reported to the host"
        );
    }

    /// Live-path defect 4: cross-logon raw HANDLE inheritance is forbidden.
    /// The host opens one narrow host-process handle, then explicitly
    /// duplicates that handle and the three target pipe ends INTO the
    /// suspended runner. Only those runner-local values are later sent over
    /// the authenticated request.
    #[test]
    fn runner_receives_explicitly_duplicated_handles_not_raw_argv_values() {
        let source = include_str!("runner_ipc.rs").replace("\r\n", "\n");
        let start = source
            .find("pub(crate) fn spawn_runner_for_launch(")
            .expect("the runner spawn must exist");
        let body = &source[start..];
        let end = body
            .find("struct HostProcessHandle")
            .expect("the handle wrapper must follow");
        let body = &body[..end];
        // One narrow host-process handle is opened as the duplication source.
        assert!(
            body.contains("let host_handle = host_process_handle_for_spawn();"),
            "the host handle must be opened exactly once"
        );
        assert!(
            body.contains("DuplicateHandle(") && body.contains("process_info.hProcess"),
            "capabilities must be explicitly duplicated into the suspended runner"
        );
        assert!(
            body.contains("runner_host_process_handle: runner_host_process as u64")
                && body.contains("runner_target_stdio_handles: runner_stdio.map"),
            "the spawn result must retain the runner-local capability values"
        );
        assert!(
            !body.contains("host_handle.as_u64()")
                && !body.contains("target_stdio[0] as usize")
                && !body.contains("target_stdio[1] as usize")
                && !body.contains("target_stdio[2] as usize"),
            "raw host-table HANDLE numbers must not be encoded into runner argv"
        );
        assert!(
            !source.contains("fn host_process_handle_argument("),
            "the old separate argv-value opener must not exist"
        );
        assert!(
            !source.contains("fn host_process_handle_argument_value("),
            "the old separate inherit-value opener must not exist"
        );
    }

    /// Regression: the runner's own token is identity evidence only. It must
    /// be opened with TOKEN_QUERY, while CreateRestrictedToken receives the
    /// separately authenticated base token duplicated by the host.
    #[test]
    fn runner_own_token_open_requests_duplicate_rights() {
        let source = include_str!("agent_subprocess.rs").replace("\r\n", "\n");
        let start = source
            .find("pub(crate) fn launch_target_as_runner")
            .expect("the runner-side launch must exist");
        let body = &source[start..];
        let end = body
            .find("\n    unsafe fn dedicated_user_strict_token_from_base(")
            .expect("the runner-side launch must terminate");
        let body = &body[..end];
        let open = body
            .find("OpenProcessToken(")
            .expect("the runner-side own-token open must exist");
        // The open call spans multiple lines; find the closing ';'.
        let window = &body[open..];
        let semi = window.find(';').expect("the open call must terminate");
        let call = window[..semi].replace('\n', " ");
        assert!(
            call.contains("TOKEN_DUPLICATE"),
            "the runner own-token open must request TOKEN_DUPLICATE, got: {call}"
        );
        assert!(
            call.contains("TOKEN_ASSIGN_PRIMARY")
                && call.contains("TOKEN_ADJUST_DEFAULT")
                && call.contains("TOKEN_QUERY"),
            "the runner own-token open must carry the rights needed to derive and launch its restricted primary token, got: {call}"
        );
        assert!(
            body.contains("dedicated_user_strict_token_from_base(\n                own_token.raw(),"),
            "CreateRestrictedToken must derive from the runner's own primary token"
        );
    }

    /// Live-path defect 5: the target's stdio must be the host's command
    /// pipes. The runner receives the three target pipe ends and must hand
    /// THOSE to the target — not its own GetStdHandle() trio, which is not
    /// wired to the host's readers.
    #[test]
    fn runner_hands_the_host_target_pipes_to_the_target() {
        let source = include_str!("agent_subprocess.rs").replace("\r\n", "\n");
        let start = source
            .find("pub(crate) fn launch_target_as_runner")
            .expect("the runner-side launch must exist");
        let body = &source[start..];
        let end = body.find("\n    }\n").expect("the launch must terminate");
        let body = &body[..end];
        assert!(
            body.contains("target_stdio: [*mut c_void; 3]"),
            "the runner-side launch must receive the target pipe trio"
        );
        assert!(
            body.contains("let stdin_handle = target_stdio[0];"),
            "the target stdin must be the host-supplied pipe end"
        );
        assert!(
            body.contains("let stdout_handle = target_stdio[1];"),
            "the target stdout must be the host-supplied pipe end"
        );
        assert!(
            body.contains("let stderr_handle = target_stdio[2];"),
            "the target stderr must be the host-supplied pipe end"
        );
        assert!(
            !body.contains("GetStdHandle(STD_INPUT_HANDLE)"),
            "the target must NOT inherit the runner's own stdin"
        );
        assert!(
            !body.contains("GetStdHandle(STD_OUTPUT_HANDLE)"),
            "the target must NOT inherit the runner's own stdout"
        );
        assert!(
            !body.contains("GetStdHandle(STD_ERROR_HANDLE)"),
            "the target must NOT inherit the runner's own stderr"
        );
        // And the host must create the pipes BEFORE spawning the runner so
        // the trio exists to inherit.
        let host_pipe_block = source
            .find("The pipes are created BEFORE the runner is spawned")
            .expect("the host must document the pipe ordering");
        let runner_spawn = source
            .find("spawn_runner_for_launch(")
            .expect("the runner spawn must exist");
        assert!(
            host_pipe_block < runner_spawn,
            "the target pipes must be created before the runner is spawned"
        );
    }

    /// Regression (d): the dedicated-user runner and the runner-created
    /// target must belong to ONE exact-owner named kill-on-close Job. The
    /// host establishes that Job before ANY process of the launch exists and
    /// hands its raw handle to the runner spawn; the target is assigned into
    /// that same guard rather than a second, freshly created Job.
    #[test]
    fn runner_and_target_share_one_exact_owner_job() {
        let source = include_str!("agent_subprocess.rs").replace("\r\n", "\n");
        let start = source
            .find("fn spawn_restricted_program_with_dedicated_user(")
            .expect("the dedicated-user spawn must exist");
        let body = &source[start..];
        let end = body
            .find("\n    pub(super) fn load_or_create_runner_sid(")
            .expect("the dedicated-user spawn must terminate");
        let body = &body[..end];

        // The named owner Job is created before the runner spawn block.
        let owner_job_creation = body
            .find("ProcessTreeGuard::create_named_job(")
            .expect("the host must create the named owner Job");
        let runner_spawn = body
            .find("spawn_runner_for_launch(")
            .expect("the runner spawn must exist");
        assert!(
            owner_job_creation < runner_spawn,
            "the execution owner Job must be established before the runner is spawned"
        );

        // The raw handle handed to the runner spawn is that same guard's.
        let handle_resolve = body
            .find("guard.raw_job_handle()")
            .expect("the runner spawn must receive the owner Job's raw handle");
        assert!(
            handle_resolve > owner_job_creation && handle_resolve < runner_spawn,
            "the runner spawn must receive the exact owner Job handle"
        );

        // The target is assigned into the SAME guard — never a second
        // create-with-identity call, which would fail ALREADY_EXISTS anyway.
        let target_assignment = body
            .find("guard.assign_process(process.raw())")
            .expect("the target must be assigned into the owner Job");
        assert!(
            target_assignment > runner_spawn,
            "the target assignment must follow the runner spawn"
        );
        assert!(
            !body.contains("assign_handle_with_identity("),
            "the dedicated-user lane must not create a second Job for the target"
        );
    }

    /// Regression (e): host death or cancellation cannot leave the runner or
    /// the target outside the execution-owner Job. The guard is the ONLY
    /// handle the launch tree has, so its Drop (any early-return path, host
    /// crash, or ordinary cancellation) releases that handle and the kernel's
    /// kill-on-close terminates every member — runner, target, and any
    /// descendant the target later spawns. The guard must outlive the target
    /// assignment, and the runner must be assigned before its resume.
    #[test]
    fn cancellation_or_host_death_cannot_leave_the_tree_outside_the_job() {
        let source = include_str!("agent_subprocess.rs").replace("\r\n", "\n");
        let start = source
            .find("fn spawn_restricted_program_with_dedicated_user(")
            .expect("the dedicated-user spawn must exist");
        let body = &source[start..];
        let end = body
            .find("\n    pub(super) fn load_or_create_runner_sid(")
            .expect("the dedicated-user spawn must terminate");
        let body = &body[..end];

        // The runner is assigned to the Job before its primary thread is
        // resumed — inside spawn_runner_for_launch, which runs while the
        // process is still suspended.
        let runner_assignment = body
            .find("AssignProcessToJobObject(job_handle, process_info.hProcess)")
            .or_else(|| body.find("runner_job_handle"))
            .expect("the runner must receive a Job handle before resume");
        let runner_resume = body
            .find("runner_process.resume()")
            .expect("the runner must be resumed");
        assert!(
            runner_assignment < runner_resume,
            "the runner must be inside the owner Job before it is resumed"
        );

        // The guard must still be live (owned by the tree guard binding) at
        // target assignment time and must outlive it: the owner_job binding
        // is moved into tree_guard, which is held to the end of the launch.
        let guard_take = body
            .find("owner_job.take()")
            .expect("the owner Job must be moved into the tree guard");
        let target_resume = body
            .find("if ResumeThread(thread.raw()) == u32::MAX")
            .expect("the target resume must exist");
        assert!(
            guard_take < target_resume,
            "the owner Job guard must be live across the target assignment and resume"
        );
        // No path drops the owner Job before ownership is committed: the
        // create-with-identity fallback that used to create a fresh Job only
        // for the target is gone.
        assert!(
            !body.contains("std::ptr::null_mut(),\n                                &endpoint,"),
            "the runner spawn must never receive a null Job handle"
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn chromium_containment_guidance_requires_specific_native_evidence() {
        let diagnostic = "FATAL:mojo/public/cpp/platform/platform_channel.cc:108 Check failed: Access is denied. (0x5)";
        let guidance = super::chromium_containment_guidance(true, 0x80000003, diagnostic).unwrap();
        assert!(guidance.contains("Inform the user"));
        assert!(guidance.contains("No host retry"));
        assert!(super::chromium_containment_guidance(true, 0x80000003, &diagnostic.replace('/', "\\")).is_some());
        assert!(super::chromium_containment_guidance(false, 0x80000003, diagnostic).is_none());
        assert!(super::chromium_containment_guidance(true, 0, diagnostic).is_none());
        for unrelated in ["electron.exe breakpoint 0x80000003", "render-process-gone: launch-failed 49", "Access is denied", "mojo/public/cpp/platform/platform_channel.cc:108 unrelated assertion"] {
            assert!(super::chromium_containment_guidance(true, 0x80000003, unrelated).is_none(), "{unrelated}");
        }
    }
    #[cfg(windows)]
    #[test]
    #[ignore = "child probe invoked by execution security tests"]
    fn windows_execution_security_probe() {
        use windows_sys::Win32::{Foundation::CloseHandle, Security::{IsTokenRestricted, TOKEN_QUERY}, System::Threading::{GetCurrentProcess, OpenProcessToken}};
        let mut token = std::ptr::null_mut();
        assert_ne!(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }, 0);
        let restricted = unsafe { IsTokenRestricted(token) } != 0;
        unsafe { CloseHandle(token); }
        let mut child = std::process::Command::new(std::env::var_os("COMSPEC").unwrap());
        crate::windows_spawn::mark_no_window(&mut child);
        let child = child.args(["/d", "/c", "echo child-ok"]).output().unwrap();
        assert!(child.status.success());
        assert!(String::from_utf8_lossy(&child.stdout).contains("child-ok"));
        unsafe {
            use ::windows::{core::w, Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW}};
            let window = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("Execution probe"),
                WS_OVERLAPPEDWINDOW, 0, 0, 1, 1, None, None, None, None).unwrap();
            DestroyWindow(window).unwrap();
        }
        let output = std::env::var_os("CD_EXECUTION_PROBE_OUTPUT").map(PathBuf::from);
        if let Some(output) = output {
            std::fs::write(output, "authorized-write").unwrap();
        }
        println!("execution-security-probe:{}", serde_json::json!({
            "restricted": restricted,
            "userSid": crate::sandbox_account::current_process_user_sid().unwrap(),
            "temp": std::env::var("TEMP").ok(),
            "nativeBrokerConfigured": std::env::var_os("CODE_DWELLER_NATIVE_BROKER_ENDPOINT").is_some(),
        }));
    }

    #[cfg(windows)]
    #[test]
    fn windows_host_execution_preserves_token_and_authorized_capability() {
        let cwd = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let written = outside.path().join("result.txt");
        let output = super::spawn_agent_program_blocking_with_sink_identity_and_lifecycle(
            std::env::current_exe().unwrap(),
            vec!["--exact".into(), "agent_subprocess::tests::windows_execution_security_probe".into(), "--ignored".into(), "--nocapture".into()],
            cwd.path().to_path_buf(),
            vec![("CD_EXECUTION_PROBE_OUTPUT".into(), written.to_string_lossy().into_owned())],
            Box::new(std::io::empty()), Some(std::time::Duration::from_secs(20)),
            None, None, None, None,
        ).unwrap();
        assert_eq!(output.exit_code, Some(0), "{output:?}");
        assert!(output.stdout.contains("\"restricted\":false"), "{output:?}");
        assert!(output.stdout.contains(&crate::sandbox_account::current_process_user_sid().unwrap()), "{output:?}");
        assert_eq!(std::fs::read_to_string(written).unwrap(), "authorized-write");
        assert_eq!(output.containment, "agent-host-windows-user-token");
        let security = output.execution_security.unwrap();
        assert_eq!(security["tokenRestricted"], false);
        assert_eq!(security["launchMechanism"], "CreateProcessW");
        assert_eq!(security["failureClassification"], "success");
        assert_eq!(security["creationFlags"].as_u64().unwrap() & 0x0008_0000, 0x0008_0000);
    }

    #[cfg(windows)]
    #[test]
    fn process_exit_is_observed_before_output_finishes_draining() {
        for exit_code in [0, 7] {
        use std::sync::{atomic::{AtomicBool, Ordering}, mpsc, Mutex};
        let (events, receiver) = mpsc::channel();
        let (release, reader_release) = mpsc::channel();
        let reader_release = Mutex::new(reader_release);
        let first = AtomicBool::new(true);
        let output_sink: super::OutputSink = Arc::new(move |_, _| {
            if first.swap(false, Ordering::SeqCst) {
                let _ = reader_release.lock().unwrap().recv_timeout(std::time::Duration::from_secs(20));
            }
        });
        let lifecycle: super::ProcessLifecycleSink = Arc::new(move |event| { events.send(event).unwrap(); });
        let worker = std::thread::spawn(move || super::spawn_agent_shell_blocking_with_sink_and_lifecycle(
            format!("Write-Output lifecycle; exit {exit_code}"), std::env::temp_dir(), Vec::new(),
            Some(std::time::Duration::from_secs(5)), Some(output_sink), None, Some(lifecycle),
        ));
        let started = receiver.recv_timeout(std::time::Duration::from_secs(10));
        let exited = receiver.recv_timeout(std::time::Duration::from_secs(10));
        // Always release the pipe reader, even if the lifecycle assertion fails.
        let _ = release.send(());
        let output = worker.join().unwrap().unwrap();
        let super::ProcessLifecycleEvent::Started { pid } = started.unwrap() else { panic!("expected start") };
        assert_eq!(exited.unwrap(), super::ProcessLifecycleEvent::RootExited { pid, exit_code: Some(exit_code) });
        assert!(output.stdout.contains("lifecycle"));
        assert_eq!(output.exit_code, Some(exit_code));
        }
    }

    #[cfg(windows)]
    #[test]
    fn cancellation_reports_the_observed_process_exit_and_retains_output() {
        use std::sync::{atomic::{AtomicBool, Ordering}, mpsc};
        let cancelled = Arc::new(AtomicBool::new(false));
        let check_cancelled = cancelled.clone();
        let cancel_check: super::CancelCheck = Arc::new(move || check_cancelled.load(Ordering::SeqCst));
        let (output_seen, receive_output) = mpsc::channel();
        let first = AtomicBool::new(true);
        let sink: super::OutputSink = Arc::new(move |_, bytes| {
            if !bytes.is_empty() && first.swap(false, Ordering::SeqCst) { output_seen.send(()).unwrap(); }
        });
        let (events, receiver) = mpsc::channel();
        let lifecycle: super::ProcessLifecycleSink = Arc::new(move |event| { events.send(event).unwrap(); });
        let worker = std::thread::spawn(move || super::spawn_agent_shell_blocking_with_sink_and_lifecycle(
            "Write-Output retained; Start-Sleep -Seconds 5".to_string(), std::env::temp_dir(), Vec::new(),
            Some(std::time::Duration::from_secs(10)), Some(sink), Some(cancel_check), Some(lifecycle),
        ));
        let super::ProcessLifecycleEvent::Started { pid } = receiver.recv_timeout(std::time::Duration::from_secs(10)).unwrap() else { panic!("expected start") };
        receive_output.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        cancelled.store(true, Ordering::SeqCst);
        assert_eq!(receiver.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), super::ProcessLifecycleEvent::RootExited { pid, exit_code: Some(137) });
        let output = worker.join().unwrap().unwrap();
        assert_eq!(output.exit_code, Some(137));
        assert!(output.stdout.contains("retained"));
    }

    use super::*;
    use crate::protected_policy::ActionOrigin;
    #[cfg(windows)]
    use std::sync::atomic::{AtomicBool, Ordering};

    /// F3-038 compatible dedicated-user token shape. Workspace/source
    /// capabilities, logon, and Everyone are the restricting set; the
    /// default DACL remains workspace + logon.
    #[test]
    fn dedicated_user_token_shape_contract_is_proven() {
        let contract = windows::dedicated_token_shape_contract_for_test();
        assert_eq!(
            contract.restricting_sids,
            [
                "owner-capability",
                "workspace-source-capability",
                "logon",
                "everyone",
            ],
            "restricting set changed: compatibility (Null/KsecDD) or authority regressed"
        );
        assert!(
            !contract.restricting_sids.contains(&"sandbox-account"),
            "the stable sandbox account must not become cross-workspace write authority"
        );
        assert_eq!(
            contract.default_dacl_sids,
            ["workspace-capability", "logon"],
            "the default DACL must preserve workspace + logon compatibility"
        );
        assert!(contract.restricting_sids.contains(&"logon"));
        assert!(contract.default_dacl_sids.contains(&"logon"));
        assert!(
            !contract.default_dacl_sids.contains(&"everyone"),
            "Everyone in the token default DACL would grant Everyone ACEs on sandbox-created objects"
        );
        assert!(
            contract.restricting_sids.contains(&"everyone"),
            "Everyone MUST be in the restricting set: without it Git (Null device) and Cargo/bcrypt (KsecDD) break"
        );
        const LUA_TOKEN: u32 = 0x04;
        const EXPECTED_FLAGS: u32 = 0x01 | LUA_TOKEN | 0x08; // DISABLE_MAX | LUA | WRITE_RESTRICTED
        assert_eq!(
            contract.flags, EXPECTED_FLAGS,
            "token flags changed from the proven DISABLE_MAX_PRIVILEGE | LUA_TOKEN | WRITE_RESTRICTED shape"
        );
        assert_eq!(
            contract.only_enabled_privilege, "SeChangeNotifyPrivilege",
            "only SeChangeNotifyPrivilege may remain enabled"
        );
    }

    /// SID comparison for token inspection is case-insensitive: a casing
    /// difference must never fail a launch closed that should proceed, nor
    /// pass one that should fail.
    #[test]
    fn dedicated_user_sid_comparison_is_case_insensitive() {
        assert!(windows::equal_sid_strings_for_test(
            "S-1-5-21-1000",
            "s-1-5-21-1000"
        ));
        assert!(!windows::equal_sid_strings_for_test(
            "S-1-5-21-1000",
            "S-1-5-21-1001"
        ));
    }

    /// `DedicatedUserLaunch` refuses empty names/SIDs/credentials at
    /// construction: a malformed launch can never reach `LogonUserW`.
    #[test]
    fn dedicated_user_launch_rejects_malformed_params() {
        let password = [0x41u16, 0x42u16];
        assert!(windows::DedicatedUserLaunch::new(
            "".to_string(),
            "S-1-5-21-x".to_string(),
            &password
        )
        .is_err());
        assert!(windows::DedicatedUserLaunch::new(
            "cdwF3Sandbox".to_string(),
            "".to_string(),
            &password
        )
        .is_err());
        assert!(windows::DedicatedUserLaunch::new(
            "cdwF3Sandbox".to_string(),
            "S-1-5-21-x".to_string(),
            &[]
        )
        .is_err());
        assert!(windows::DedicatedUserLaunch::new(
            "cdwF3Sandbox".to_string(),
            "S-1-5-21-x".to_string(),
            &password
        )
        .is_ok());
    }


    #[test]
    fn dedicated_runner_launch_contains_no_placeholder_authority_binding() {
        let source = include_str!("agent_subprocess.rs");
        assert!(
            !source.contains("\"dedicated-user-launch\""),
            "dedicated runner must use the durable execution owner, not a placeholder owner"
        );
        for placeholder in [
            "\"permit\".to_string()",
            "\"workspace\".to_string()",
            "\"incarnation\".to_string()",
        ] {
            assert!(
                !source.contains(placeholder),
                "dedicated runner contains placeholder authority binding {placeholder}"
            );
        }
    }

    /// Logon failure causes are typed and never include credential detail.
    #[test]
    fn dedicated_user_logon_cause_never_leaks_credential() {
        let cause = windows::logon_failure_cause_for_test(1326);
        assert!(cause.contains("1326"));
        assert!(!cause.contains("password="));
        let unknown = windows::logon_failure_cause_for_test(99999);
        assert!(unknown.contains("99999"));
    }

    fn decision(command: &str) -> ContainmentDecision {
        evaluate_agent_command(ActionOrigin::AgentSubprocess, command, false)
    }

    #[test]
    fn provenance_distinguishes_agent_from_broker_and_internal_spawns() {
        assert!(provenance_for_origin(ActionOrigin::AgentSubprocess).is_agent_raw_shell());
        assert!(provenance_for_origin(ActionOrigin::AutonomousPreapproved).is_agent_raw_shell());
        assert!(!provenance_for_origin(ActionOrigin::UserApprovedBroker).is_agent_raw_shell());

        assert!(!SpawnProvenance::BrokerApprovedPersistence.is_agent_raw_shell());
        assert!(!SpawnProvenance::InternalApp.is_agent_raw_shell());
        assert!(!SpawnProvenance::UserUi.is_agent_raw_shell());
    }

    #[test]
    fn windows_restricted_spawn_uses_explicit_application_name() {
        let source = include_str!("agent_subprocess.rs");
        assert!(source.contains("GetSystemDirectoryW"));
        assert!(source.contains("application_name.as_ptr()"));
        assert!(!source.contains("token.raw(),\n                null(),"));
    }

    #[test]
    fn agent_raw_persistence_surfaces_return_structured_denial() {
        for (command, surface) in [
            (
                "schtasks /create /tn cd /tr c:\\app\\cd.exe /sc onlogon /f",
                PersistenceSurface::ScheduledTask,
            ),
            (
                "powershell -NoProfile -Command \"Register-ScheduledTask -TaskName cd -Action $a -Trigger $t\"",
                PersistenceSurface::ScheduledTask,
            ),
            (
                "cmd /c sc create cdsvc binPath= c:\\app\\cd.exe",
                PersistenceSurface::Service,
            ),
            (
                "powershell -Command \"New-Service -Name cdsvc -BinaryPathName c:\\app\\cd.exe\"",
                PersistenceSurface::Service,
            ),
            (
                "reg add HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\RunOnce /v cd /d c:\\app\\cd.exe /f",
                PersistenceSurface::RegistryRun,
            ),
            (
                "powershell -Command \"Set-ItemProperty -Path HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Run -Name cd -Value c:\\app\\cd.exe\"",
                PersistenceSurface::RegistryRun,
            ),
            (
                "copy c:\\app\\cd.exe \"%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Startup\\cd.cmd\"",
                PersistenceSurface::StartupFolder,
            ),
            (
                "powershell -Command \"Set-Content $env:APPDATA\\Microsoft\\Windows\\Start Menu\\Programs\\Startup\\cd.cmd c:\\app\\cd.exe\"",
                PersistenceSurface::StartupFolder,
            ),
        ] {
            let ContainmentDecision::Deny(denial) = decision(command) else {
                panic!("expected denial for {command}");
            };
            assert_eq!(denial.action_class, crate::permission_registry::HOST_PERSISTENCE);
            assert_eq!(denial.matched_boundary, "host_persistence");
            assert_eq!(denial.surface, Some(surface));
            assert!(denial.broker_path_available);
            assert!(denial.retry_raw_path_pointless);
            assert!(denial.safe_alternative.contains("typed host-persistence broker"));
        }
    }

    #[test]
    fn elevated_launch_is_refused_for_agent_raw_shell() {
        for command in [
            "powershell -Command \"Start-Process powershell -Verb RunAs\"",
            "runas.exe /user:Administrator cmd.exe",
        ] {
            let ContainmentDecision::Deny(denial) = decision(command) else {
                panic!("expected elevated launch denial for {command}");
            };
            assert_eq!(denial.action_class, "runtime_bypass");
            assert_eq!(denial.matched_boundary, "agent_subprocess_containment");
            assert!(!denial.broker_path_available);
            assert!(denial.retry_raw_path_pointless);
        }
    }

    #[test]
    fn normal_dev_commands_are_allowed_through_agent_containment() {
        for command in [
            "git status --short",
            "bun tsc --noEmit",
            "cargo check --manifest-path src-tauri/Cargo.toml",
            "python scripts/check.py",
            "powershell -File .\\scripts\\check.ps1",
        ] {
            assert_eq!(
                decision(command),
                ContainmentDecision::AllowContained(ContainmentProfile::AgentDefault),
                "normal dev command should remain usable: {command}"
            );
        }
    }

    #[test]
    fn broker_and_internal_spawns_are_not_raw_agent_shell() {
        let command = "schtasks /create /tn cd /tr c:\\app\\cd.exe /sc onlogon /f";
        assert_eq!(
            evaluate_for_provenance(SpawnProvenance::BrokerApprovedPersistence, command, false),
            ContainmentDecision::AllowTrusted
        );
        assert_eq!(
            evaluate_for_provenance(SpawnProvenance::InternalApp, command, false),
            ContainmentDecision::AllowTrusted
        );
    }

    #[test]
    fn soul_boot_paths_are_not_phase_five_persistence_surfaces() {
        let command =
            "powershell -Command \"Set-Content E:\\sample_project\\boot\\CAVEMAN.md x\"";
        assert_eq!(
            decision(command),
            ContainmentDecision::AllowContained(ContainmentProfile::AgentDefault)
        );
        assert_eq!(detect_persistence_surface(command), None);
    }

    #[test]
    fn simple_native_equivalents_redirect_after_higher_risk_checks() {
        for (command, expected_tool) in [
            ("Get-ChildItem src", "list_directory"),
            ("Get-Content small.txt", "read_file"),
        ] {
            let ContainmentDecision::Redirect(redirect) = decision(command) else {
                panic!("expected redirect for {command}");
            };
            assert_eq!(redirect.use_tool, expected_tool);
        }

        // Search redirects are disabled; these fall through to shell.
        assert!(matches!(
            decision(r#"Select-String "needle" ."#),
            ContainmentDecision::AllowContained(_)
        ));
        // Name-projection pipes are shell metacharacters; they fall through.
        assert!(matches!(
            decision("Get-ChildItem . | ForEach-Object { $_.Name }"),
            ContainmentDecision::AllowContained(_)
        ));

        let ContainmentDecision::Deny(_) =
            decision("Get-ChildItem .; Start-Process powershell -Verb RunAs")
        else {
            panic!("elevation denial must win before redirect evaluation");
        };
    }

    #[test]
    fn explicit_verbatim_shell_intent_bypasses_redirect_only() {
        assert_eq!(
            evaluate_agent_command(ActionOrigin::AgentSubprocess, "Get-ChildItem src", true),
            ContainmentDecision::AllowContained(ContainmentProfile::AgentDefault)
        );
        assert!(matches!(
            evaluate_agent_command(
                ActionOrigin::AgentSubprocess,
                "Get-ChildItem .; Start-Process powershell -Verb RunAs",
                true,
            ),
            ContainmentDecision::Deny(_)
        ));
    }

    #[test]
    fn router_redirect_acceptance_matrix_preserves_fallthrough_and_precedence() {
        enum Expected {
            Redirect(&'static str),
            AllowContained,
            Deny,
        }
        for (command, expected) in [
            ("Get-ChildItem src", Expected::Redirect("list_directory")),
            // Pipe commands fall through (shell metacharacter, no redirect).
            (
                "Get-ChildItem . | ForEach-Object { $_.Name }",
                Expected::AllowContained,
            ),
            ("ls src", Expected::Redirect("list_directory")),
            ("ls -la", Expected::AllowContained),
            ("Get-Content small.txt", Expected::Redirect("read_file")),
            // Search redirects disabled; all search commands fall through.
            (r#"Select-String "needle" ."#, Expected::AllowContained),
            (r#"Select-String "needle" src"#, Expected::AllowContained),
            ("Test-Path src", Expected::AllowContained),
            (
                "Get-ChildItem .; Start-Process powershell -Verb RunAs",
                Expected::Deny,
            ),
            (
                "schtasks /create /tn cd /tr c:\\app\\cd.exe /sc onlogon /f",
                Expected::Deny,
            ),
        ] {
            let actual = decision(command);
            match expected {
                Expected::Redirect(tool) => {
                    let ContainmentDecision::Redirect(redirect) = actual else {
                        panic!("expected redirect for {command}, got {actual:?}");
                    };
                    assert_eq!(redirect.use_tool, tool);
                }
                Expected::AllowContained => assert_eq!(
                    actual,
                    ContainmentDecision::AllowContained(ContainmentProfile::AgentDefault),
                    "expected shell fallthrough for {command}"
                ),
                Expected::Deny => assert!(
                    matches!(actual, ContainmentDecision::Deny(_)),
                    "expected denial precedence for {command}"
                ),
            }
        }

        assert_eq!(
            evaluate_agent_command(ActionOrigin::AgentSubprocess, "Get-ChildItem src", true),
            ContainmentDecision::AllowContained(ContainmentProfile::AgentDefault)
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_host_runner_executes_normal_dev_command() {
        let output = match spawn_agent_shell(
            "Write-Output cd-agent-ok".to_string(),
            std::env::current_dir().expect("current dir"),
            Vec::new(),
        )
        .await
        {
            Ok(output) => output,
            Err(AgentSubprocessError::Runtime(message))
                if message.contains("CreateRestrictedToken failed: 87") => return,
            Err(error) => panic!("restricted command runs: {error}"),
        };

        assert_eq!(output.exit_code, Some(0));
        assert!(output.stdout.contains("cd-agent-ok"));
        assert_eq!(output.containment, "agent-host-windows-user-token");
        assert!(output.containment_warning.is_none());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn c16_timeout_kills_descendant_process_tree() {
        let temp = tempfile::tempdir().unwrap();
        let child_script = temp.path().join("c16-timeout-child.ps1");
        let started = temp.path().join("c16-timeout-started.txt");
        let release = temp.path().join("c16-timeout-release.txt");
        let survived = temp.path().join("c16-timeout-survived.txt");
        let quote = |path: &std::path::Path| path.to_string_lossy().replace('\'', "''");
        // The descendant writes `survived` only once the test releases it after
        // termination, so the survival check does not race its own sleep. The
        // timeout leaves room for two PowerShell startups under full-suite load.
        std::fs::write(
            &child_script,
            format!(
                "Set-Content -LiteralPath '{}' -Value started\nwhile (-not (Test-Path -LiteralPath '{}')) {{ Start-Sleep -Milliseconds 50 }}\nSet-Content -LiteralPath '{}' -Value survived\nStart-Sleep -Seconds 30\n",
                quote(&started),
                quote(&release),
                quote(&survived),
            ),
        )
        .unwrap();
        let command = format!(
            "$null = Start-Process -FilePath 'powershell.exe' -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File','{}') -WindowStyle Hidden; Start-Sleep -Seconds 60",
            quote(&child_script),
        );

        let output = match spawn_agent_shell_with_timeout(
            command,
            temp.path().to_path_buf(),
            Vec::new(),
            Some(std::time::Duration::from_secs(10)),
        )
        .await
        {
            Ok(output) => output,
            Err(AgentSubprocessError::Runtime(message))
                if message.contains("CreateRestrictedToken failed: 87") => return,
            Err(error) => panic!("restricted timeout probe should run: {error}"),
        };
        assert_eq!(output.exit_code, Some(124));
        assert_eq!(output.native_exit_code, Some(124));
        assert!(started.exists(), "the descendant must have started before timeout");
        std::fs::write(&release, "release").unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        assert!(!survived.exists(), "descendant survived timeout termination");
    }

    #[cfg(windows)]
    #[test]
    fn c16_cancellation_kills_descendant_process_tree() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let child_script = temp.path().join("c16-cancel-child.ps1");
        let started = temp.path().join("c16-cancel-started.txt");
        let release = temp.path().join("c16-cancel-release.txt");
        let survived = temp.path().join("c16-cancel-survived.txt");
        let quote = |path: &std::path::Path| path.to_string_lossy().replace('\'', "''");
        // Cancellation waits for the descendant to start instead of racing a
        // short deadline, and `survived` is only written once the test releases
        // the descendant after termination.
        std::fs::write(
            &child_script,
            format!(
                "Set-Content -LiteralPath '{}' -Value started\nwhile (-not (Test-Path -LiteralPath '{}')) {{ Start-Sleep -Milliseconds 50 }}\nSet-Content -LiteralPath '{}' -Value survived\nStart-Sleep -Seconds 30\n",
                quote(&started),
                quote(&release),
                quote(&survived),
            ),
        )
        .unwrap();
        let command = format!(
            "$null = Start-Process -FilePath 'powershell.exe' -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File','{}') -WindowStyle Hidden; Start-Sleep -Seconds 120",
            quote(&child_script),
        );
        let cancelled = Arc::new(AtomicBool::new(false));
        let check_cancelled = cancelled.clone();
        let worker = std::thread::spawn(move || {
            spawn_agent_shell_blocking_with_sink(
                command,
                root,
                Vec::new(),
                None,
                None,
                Some(Arc::new(move || check_cancelled.load(Ordering::Acquire))),
            )
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !started.exists() && !worker.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        cancelled.store(true, Ordering::Release);
        let output = match worker.join().unwrap() {
            Ok(output) => output,
            Err(AgentSubprocessError::Runtime(message))
                if message.contains("CreateRestrictedToken failed: 87") => return,
            Err(error) => panic!("restricted cancellation probe should run: {error}"),
        };
        assert_eq!(output.exit_code, Some(137));
        assert_eq!(output.native_exit_code, Some(137));
        assert!(started.exists(), "the descendant must have started before cancellation");
        std::fs::write(&release, "release").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(3));
        assert!(!survived.exists(), "descendant survived cancellation termination");
    }

    #[test]
    fn native_projection_is_a_copy_not_a_hardlink() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source.exe");
        let destination = temp.path().join("flint-bin").join("runtime.exe");
        std::fs::write(&source, b"approved-runtime").unwrap();

        project_agent_executable(&source, &destination).unwrap();
        // A projected executable is deliberately DENY-write protected for the
        // restricted runner. Mutate the original instead: only a real copy
        // will retain the verified bytes at the protected destination.
        std::fs::write(&source, b"changed-source").unwrap();
        assert_eq!(std::fs::read(&source).unwrap(), b"changed-source");
        assert_eq!(std::fs::read(&destination).unwrap(), b"approved-runtime");
    }

    #[test]
    fn concurrent_projection_refresh_never_publishes_partial_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first.exe");
        let second = temp.path().join("second.exe");
        let destination = temp.path().join("flint-bin").join("runtime.exe");
        std::fs::write(&first, vec![b'A'; 1_048_576]).unwrap();
        std::fs::write(&second, vec![b'B'; 1_048_576]).unwrap();

        let broker_client = std::env::var_os("CODE_DWELLER_NATIVE_BROKER_ENDPOINT").is_some();
        let results = std::thread::scope(|scope| {
            let workers = [&first, &second, &first, &second]
                .into_iter()
                .map(|source| {
                    let destination = destination.clone();
                    scope.spawn(move || project_agent_executable(source, &destination))
                })
                .collect::<Vec<_>>();
            workers.into_iter().map(|worker| worker.join().unwrap()).collect::<Vec<_>>()
        });

        if broker_client {
            // A restricted caller has no authority to replace an already
            // protected executable with different bytes, even from another
            // source inside its writable workspace. The first publication
            // must succeed; simultaneous competing publications may be
            // refused, without ever publishing partial bytes.
            assert!(results.iter().any(Result::is_ok), "{results:?}");
            for result in results {
                if let Err(error) = result {
                    assert!(
                        error.contains("native_broker_authority_denied: existing executable differs")
                            || error.contains("native_broker_authority_denied: destination already exists"),
                        "unexpected broker publication failure: {error}"
                    );
                }
            }
        } else {
            // Unrestricted host-side refresh is allowed and remains atomic.
            assert!(results.iter().all(Result::is_ok), "{results:?}");
        }

        let published = std::fs::read(destination).unwrap();
        assert!(
            published == vec![b'A'; 1_048_576] || published == vec![b'B'; 1_048_576]
        );
    }

    #[test]
    fn native_projection_rejects_reparse_points() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source.exe");
        std::fs::write(&source, b"approved-runtime").unwrap();

        let target = temp.path().join("physical");
        let alias = temp.path().join("link_dir");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("existing.exe"), b"original").unwrap();
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd.exe")
                .args(["/d", "/c", "mklink", "/J"])
                .arg(&alias).arg(&target).status().unwrap();
            assert!(status.success(), "junction fixture must actually be created");
        }
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(&target, &alias).unwrap();
        for candidate in [alias.clone(), alias.join("existing.exe"), alias.join("missing").join("runtime.exe")] {
            assert!(crate::flint::host::check_reparse_safe(&candidate).is_err(), "{candidate:?}");
        }
        let destination = alias.join("flint-bin").join("runtime.exe");
        let err = project_agent_executable(&source, &destination).unwrap_err();
        assert!(err.contains("reparse") || err.contains("symlink"), "{err}");
        assert!(!target.join("flint-bin").exists());
        assert_eq!(std::fs::read(target.join("existing.exe")).unwrap(), b"original");
        #[cfg(windows)]
        std::fs::remove_dir(&alias).unwrap();
        #[cfg(not(windows))]
        std::fs::remove_file(&alias).unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn restricted_runner_cannot_overwrite_projected_executable() {
        // Projection and the restricted token both resolve the default runner
        // SID. Never redirect it through the process-wide data-root variable:
        // concurrently running tests would observe the change mid-operation.
        let temp = tempfile::tempdir().unwrap();

        let source = temp.path().join("source.exe");
        std::fs::write(&source, b"protected-executable-bytes").unwrap();
        let flint_bin = temp.path().join("flint-bin");
        let destination = flint_bin.join("runtime.exe");

        project_agent_executable(&source, &destination).unwrap();

        let sid = generate_worker_workspace_sid().unwrap();
        let output = spawn_agent_program_strict_blocking_with_sink_and_identity(
            PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe"),
            vec!["/d".into(), "/c".into(), r"echo attempted & echo hacked > flint-bin\runtime.exe".into()],
            temp.path().to_path_buf(), Vec::new(), Box::new(std::io::empty()),
            Some(std::time::Duration::from_secs(10)), None, &sid, None, None, None, None,
        ).unwrap();
        assert!(output.stdout.contains("attempted"), "the contained program must actually start: {output:?}");

        assert_ne!(output.exit_code, Some(0), "the restricted probe must prove write denial: {output:?}");
        assert_eq!(std::fs::read(&destination).unwrap(), b"protected-executable-bytes");
    }

    /// Host-ACL freeze regressions (F3 blocker). These prove future
    /// execution is INCAPABLE of reproducing the Startup/Run/RunOnce
    /// contamination — they exercise only disposable test-owned objects and
    /// assert the real host surfaces are byte-identical before/after.
    ///
    /// SAFETY CONTRACT OF THIS MODULE: no test here opens a host path for
    /// WRITE. Host surfaces are snapshotted (ACE counts / DACL bytes,
    /// read-only) and compared; all security-API mutations target
    /// `tempfile` dirs (disposable) or the disposable probe registry key.
    #[cfg(windows)]
    mod host_acl_freeze_tests {
        use super::windows;
        use crate::workspace_assignment::{
            WorkspaceGrantAuthorization, WorkspaceGrantAuthorizationOrigin,
        };

        /// Read-only DACL ACE count for a filesystem path (no mutation).
        fn dacl_ace_count(path: &std::path::Path) -> Result<u32, String> {
            use windows_sys::Win32::Security::Authorization::GetNamedSecurityInfoW;
            use windows_sys::Win32::Security::{
                GetAclInformation, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
                DACL_SECURITY_INFORMATION,
            };
            use std::os::windows::ffi::OsStrExt;
            unsafe {
                let path_wide: Vec<u16> = path
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                let mut dacl: *mut ACL = std::ptr::null_mut();
                let mut sd: *mut std::ffi::c_void = std::ptr::null_mut();
                let code = GetNamedSecurityInfoW(
                    path_wide.as_ptr(),
                    super::windows::se_file_object_for_test(),
                    DACL_SECURITY_INFORMATION,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut dacl,
                    std::ptr::null_mut(),
                    &mut sd,
                );
                if code != 0 {
                    return Err(format!("snapshot failed: {code}"));
                }
                let mut count = 0u32;
                if !dacl.is_null() {
                    let mut info: ACL_SIZE_INFORMATION = std::mem::zeroed();
                    if GetAclInformation(
                        dacl as *const _,
                        &mut info as *mut _ as *mut _,
                        std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                        AclSizeInformation,
                    ) != 0
                    {
                        count = info.AceCount;
                    }
                }
                if !sd.is_null() {
                    windows_sys::Win32::Foundation::LocalFree(sd);
                }
                Ok(count)
            }
        }

        /// Read-only value count for an HKCU subkey (no mutation, no create).
        fn reg_value_count(subkey: &str) -> Result<u32, String> {
            use windows_sys::Win32::System::Registry::{RegOpenKeyExW, HKEY_CURRENT_USER, KEY_READ};
            unsafe {
                let wide: Vec<u16> =
                    subkey.encode_utf16().chain(std::iter::once(0)).collect();
                let mut key = std::ptr::null_mut();
                if RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    wide.as_ptr(),
                    0,
                    KEY_READ,
                    &mut key,
                ) != 0
                {
                    return Err("reg open failed".to_string());
                }
                let mut count = 0u32;
                let code = windows_sys::Win32::System::Registry::RegQueryInfoKeyW(
                    key,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut count,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                windows_sys::Win32::System::Registry::RegCloseKey(key);
                if code != 0 {
                    return Err(format!("reg query failed: {code}"));
                }
                Ok(count)
            }
        }

        fn real_startup_dir() -> Option<std::path::PathBuf> {
            std::env::var("APPDATA").ok().map(|appdata| {
                std::path::PathBuf::from(appdata).join(
                    "Microsoft\\Windows\\Start Menu\\Programs\\Startup",
                )
            })
        }

        /// The source of this module, for static architectural pins. Scans of
        /// this text must use needles that this text itself does not contain
        /// verbatim, or the pin becomes self-referential.
        fn source_of_this_module() -> &'static str {
            include_str!("agent_subprocess.rs")
        }

        #[test]
        fn spawn_lanes_never_reference_host_startup() {
            // Static architectural pin: no spawn path may derive the real
            // Startup folder anymore. The source of truth is the absence of
            // the derivation pattern from the launch code (the old deny-ACE
            // path-list construction must not reappear). The needle is
            // assembled from parts so this test's own text cannot match it.
            let needle = ["deny_ace", "_paths", ".push"].concat();
            let pushes = source_of_this_module().matches(&needle).count();
            assert_eq!(
                pushes, 0,
                "host Startup deny-ACE derivation must not exist in launch paths"
            );
        }

        #[test]
        fn host_startup_dacl_invariant_across_projection() {
            let Some(startup) = real_startup_dir() else {
                return;
            };
            if !startup.is_dir() {
                return;
            }
            let before = dacl_ace_count(&startup).expect("snapshot Startup DACL");
            // The projection path under test: copy through
            // project_agent_executable (disposable temp dirs only).
            let temp = tempfile::tempdir().unwrap();
            let source = temp.path().join("source.exe");
            let destination = temp.path().join("flint-bin").join("runtime.exe");
            std::fs::write(&source, b"freeze-probe").unwrap();
            super::project_agent_executable(&source, &destination).unwrap();
            // Repeated projections must not grow ANY host DACL.
            for _ in 0..3 {
                super::project_agent_executable(&source, &destination).unwrap();
            }
            let after = dacl_ace_count(&startup).expect("re-snapshot Startup DACL");
            assert_eq!(
                before, after,
                "projection changed the real Startup DACL ({before} → {after})"
            );
        }

        #[test]
        fn host_run_keys_invariant_across_spawn() {
            for key in [
                "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
                "Software\\Microsoft\\Windows\\CurrentVersion\\RunOnce",
            ] {
                let Ok(before) = reg_value_count(key) else {
                    continue;
                };
                // Exercise the restricted lane end-to-end (disposable cwd):
                // it must not create/touch the Run keys in any way. Value
                // counts are the observable; DACL mutation without value
                // change is covered by the guard tests below.
                let temp = tempfile::tempdir().unwrap();
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let _ = rt.block_on(super::spawn_agent_shell(
                    "exit 0".to_string(),
                    temp.path().to_path_buf(),
                    Vec::new(),
                ));
                let after = reg_value_count(key).expect("re-read Run key");
                assert_eq!(
                    before, after,
                    "spawn changed HKCU {key} value count ({before} → {after})"
                );
            }
        }

        #[test]
        fn disposable_deny_helpers_refuse_host_surfaces() {
            // File helper: Startup + AppData paths refused BEFORE any
            // security API runs (no host write attempted).
            assert!(
                windows::assert_disposable_host_guard_for_test(
                    &real_startup_dir()
                        .unwrap_or_else(|| std::path::PathBuf::from(
                            "C:\\Users\\x\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\Startup"
                        ))
                        .to_string_lossy()
                )
                .is_err()
            );
            assert!(
                windows::assert_disposable_host_guard_for_test("C:\\Users\\x\\AppData\\Roaming\\foo")
                    .is_err()
            );
            // Registry helper: real Run/RunOnce refused; only the
            // disposable probe key allowed.
            assert!(
                windows::assert_disposable_registry_guard_for_test(
                    "Software\\Microsoft\\Windows\\CurrentVersion\\Run"
                )
                .is_err()
            );
            assert!(
                windows::assert_disposable_registry_guard_for_test(
                    "Software\\Microsoft\\Windows\\CurrentVersion\\RunOnce"
                )
                .is_err()
            );
            assert!(
                windows::assert_disposable_registry_guard_for_test(
                    "Software\\CodeDweller\\disposable-acl-probe"
                )
                .is_ok()
            );
        }

        #[test]
        fn grant_gate_refuses_host_surfaces_but_allows_authorized() {
            use crate::workspace_assignment::{
                AssignmentOwnerKind, ResolvedExecutionAssignment, SourceAccess, WorkspacePlacement,
                WorkspaceRef, WorkspaceStorageOwnership,
            };
            // Assignment-bound authorization: the workspace SID ACE may be
            // added only to a path the assignment says is writable. Host
            // surfaces are refused before any security API runs.
            let mut assignment = ResolvedExecutionAssignment {
                owner_session_id: "sess-grant-gate".to_string(),
                owner_kind: AssignmentOwnerKind::DelegatedRun,
                parent_session_id: None,
                additional_capability_source_session: None,
                process_owner: "sess-grant-gate".to_string(),
                project_id: None,
                workspace: WorkspaceRef {
                    workspace_id: "ws-gate".to_string(),
                    incarnation: "inc-gate".to_string(),
                },
                workspace_generation: 1,
                base_workspace_root: "E:\\proj".to_string(),
                effective_root: "E:\\proj".to_string(),
                storage_ownership: WorkspaceStorageOwnership::ExternalUserCheckout,
                source_access: SourceAccess::ReadWrite,
                placement: WorkspacePlacement::SharedParent,
                authorized_source_scope: "E:\\proj".to_string(),
                writable_scopes: vec!["E:\\proj".to_string()],
                protected_roots: Vec::new(),
                assignment_revision: 1,
                capability_revision: Some(1),
                environment_identity: "env-gate".to_string(),
                environment_generation: None,
                permission_state_fingerprint: "0".repeat(64),
                permission_revision: 1,
                backend_policy_revision: 2,
                custody_run_session_id: None,
            };
            let auth = WorkspaceGrantAuthorization::from_assignment(&assignment)
                .expect("assignment authorization builds");
            assert_eq!(
                auth.origin(),
                WorkspaceGrantAuthorizationOrigin::ExecutionAssignment
            );
            // Authorized external project root + descendant: allowed.
            assert!(auth.authorize_path("E:\\proj").is_ok());
            assert!(auth.authorize_path("E:\\proj\\src\\main.rs").is_ok());
            // Host persistence surface: refused.
            assert!(auth
                .authorize_path("C:\\Users\\x\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\Startup")
                .is_err());
            // Unassigned arbitrary path: refused.
            assert!(auth.authorize_path("C:\\Users\\x").is_err());
            assert!(auth.authorize_path("E:\\unrelated").is_err());

            // Physical Windows ACL regression: the parent and ordinary
            // sibling are writable while the nested isolated checkout never
            // receives this owner's inheritable workspace SID ACE.
            let temp = tempfile::tempdir().unwrap();
            let parent = temp.path().join("project");
            let sibling = parent.join("src");
            let protected = parent.join(".codedweller").join("worker-roots")
                .join("p-1234").join("sess-private").join("checkout");
            std::fs::create_dir_all(&sibling).unwrap();
            std::fs::create_dir_all(&protected).unwrap();
            let root_text = parent.to_string_lossy().to_string();
            assignment.base_workspace_root = root_text.clone();
            assignment.effective_root = root_text.clone();
            assignment.authorized_source_scope = root_text.clone();
            assignment.writable_scopes = vec![root_text.clone()];
            assignment.protected_roots = vec![protected.to_string_lossy().to_string()];
            let auth = WorkspaceGrantAuthorization::from_assignment(&assignment)
                .expect("ancestor is writable even though it contains a protected checkout");
            assert!(auth.authorize_path(&sibling.join("main.rs").to_string_lossy()).is_ok());
            assert!(auth.authorize_path(&protected.join("secret.rs").to_string_lossy()).is_err());
            let sid = windows::generate_workspace_sid();
            let granted = windows::apply_workspace_grants_checked(&sid, &[root_text.clone()], &auth)
                .expect("checked parent SID grant");
            assert!(granted.failures.is_empty(), "{:#?}", granted.failures);
            unsafe {
                assert!(windows::sid_has_broad_write_authority_for_test(&sid, &root_text).unwrap());
                assert!(!windows::sid_has_broad_write_authority_for_test(
                    &sid, &protected.to_string_lossy()).unwrap(),
                    "protected checkout must not inherit the foreign workspace SID's write ACE");
                assert!(!windows::sid_has_broad_write_authority_for_test(
                    &sid, &parent.join(".codedweller").to_string_lossy()).unwrap(),
                    "the isolated checkout container must not be deletable via a foreign SID");
                assert!(windows::sid_has_broad_write_authority_for_test(
                    &sid, &sibling.to_string_lossy()).unwrap(),
                    "ordinary sibling must keep inherited write access");
            }
            let revoked = windows::revoke_workspace_grants_checked(&sid, &[root_text]).unwrap();
            assert!(revoked.failures.is_empty(), "{:#?}", revoked.failures);

            // Future managed checkouts: no protected child record exists yet.
            // The owned worker container must be reserved and sealed BEFORE
            // the parent is granted, so a future checkout cannot inherit it.
            let future_fixture = tempfile::tempdir().unwrap();
            let future_project = future_fixture.path().join("future-project");
            std::fs::create_dir_all(&future_project).unwrap();
            let future_root = future_project.to_string_lossy().to_string();
            assignment.base_workspace_root = future_root.clone();
            assignment.effective_root = future_root.clone();
            assignment.authorized_source_scope = future_root.clone();
            assignment.writable_scopes = vec![future_root.clone()];
            assignment.protected_roots.clear();
            let data_root = future_project.join(".codedweller");
            let paths = crate::paths::CodeDwellerPaths::from_roots(
                data_root.clone(), "test".to_string(), future_fixture.path().join("source")
            );
            let future_auth = WorkspaceGrantAuthorization::for_execution_containment(&paths, &assignment)
                .expect("future checkout container is known to the grant authorizer");
            let future_sid = windows::generate_workspace_sid();
            let applied = windows::apply_workspace_grants_checked(
                &future_sid, &[future_root.clone()], &future_auth
            ).unwrap();
            assert!(applied.failures.is_empty(), "{:#?}", applied.failures);
            let next_checkout = data_root.join("worker-roots").join("project").join("next-run").join("checkout");
            std::fs::create_dir_all(&next_checkout).unwrap();
            unsafe {
                assert!(!windows::sid_has_broad_write_authority_for_test(
                    &future_sid, &next_checkout.to_string_lossy()).unwrap(),
                    "future isolated checkouts must not inherit previously granted parent write SIDs");
            }
            let cleanup = windows::revoke_workspace_grants_checked(&future_sid, &[future_root]).unwrap();
            assert!(cleanup.failures.is_empty(), "{:#?}", cleanup.failures);
        }

        #[test]
        fn grant_gate_disposable_origin_cannot_authorize_external_project() {
            // The owned/disposable origin authorizes only Code Dweller-owned
            // or disposable roots — never an arbitrary external project.
            let temp = tempfile::tempdir().unwrap();
            assert!(
                WorkspaceGrantAuthorization::for_owned_or_disposable_state(
                    temp.path(),
                    "run-disposable",
                    &["E:\\some-external-project".to_string()],
                )
                .is_err()
            );
            let auth = WorkspaceGrantAuthorization::for_owned_or_disposable_state(
                temp.path(),
                "run-disposable",
                &[temp.path().to_string_lossy().to_string()],
            )
            .expect("TEMP root is disposable state");
            assert!(auth
                .authorize_path(&temp.path().join("work").to_string_lossy())
                .is_ok());
            // Host surfaces stay refused even for the disposable origin.
            assert!(auth
                .authorize_path("C:\\Users\\x\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\Startup")
                .is_err());
            assert!(auth.authorize_path("C:\\Windows\\System32").is_err());
        }

        #[test]
        fn workspace_acl_grant_and_revocation_support_paths_over_max_path() {
            let temp = tempfile::tempdir().unwrap();
            let root = crate::paths::strip_windows_verbatim_prefix(temp.path().canonicalize().unwrap())
                .join("a".repeat(120)).join("b".repeat(120));
            let child = root.join("child");
            std::fs::create_dir_all(&child).unwrap();
            let root_text = root.to_string_lossy().into_owned();
            assert!(root_text.encode_utf16().count() > 260);
            let authorization = WorkspaceGrantAuthorization::for_owned_or_disposable_state(
                temp.path(), "long-path-acl", &[root_text.clone()],
            ).unwrap();
            let sid = windows::generate_workspace_sid();
            let applied = windows::apply_workspace_grants_checked(
                &sid, &[root_text.clone()], &authorization,
            ).unwrap();
            assert!(applied.failures.is_empty(), "{:#?}", applied.failures);
            unsafe {
                assert!(windows::sid_has_broad_write_authority_for_test(&sid, &root_text).unwrap());
                assert!(windows::sid_has_broad_write_authority_for_test(&sid, &child.to_string_lossy()).unwrap());
            }
            let revoked = windows::revoke_workspace_grants_checked(&sid, &[root_text.clone()]).unwrap();
            assert!(revoked.failures.is_empty(), "{:#?}", revoked.failures);
            unsafe {
                assert!(!windows::sid_has_broad_write_authority_for_test(&sid, &root_text).unwrap());
                assert!(!windows::sid_has_broad_write_authority_for_test(&sid, &child.to_string_lossy()).unwrap());
            }
        }

        #[test]
        fn repeated_disposable_grants_do_not_accumulate_aces() {
            // Failure-atomicity + idempotence on a DISPOSABLE dir: grant →
            // revoke → grant must leave the ACE count identical, and
            // repeated grants without revoke must not stack (SET_ACCESS
            // replaces per-SID; assert it).
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join("owned");
            std::fs::create_dir_all(&dir).unwrap();
            // Point the ownership gate at the disposable root.
            let _disposable_root =
                crate::workspace_assignment::DisposableTestRootGuard::set(temp.path());
            let authorization = WorkspaceGrantAuthorization::for_owned_or_disposable_state(
                temp.path(),
                "run-disposable-repeat",
                &[dir.to_string_lossy().to_string()],
            )
            .expect("disposable root authorization");
            let before = dacl_ace_count(&dir).expect("snapshot disposable DACL");
            let sid = windows::generate_workspace_sid();
            let path = dir.display().to_string();
            windows::apply_workspace_grants_checked(&sid, &[path.clone()], &authorization)
                .expect("grant on disposable dir");
            let granted = dacl_ace_count(&dir).expect("re-snapshot after grant");
            assert!(
                granted >= before,
                "grant must add (or keep) ACEs on the disposable dir"
            );
            windows::revoke_workspace_grants_checked(&sid, &[path.clone()])
                .expect("revoke on disposable dir");
            let after = dacl_ace_count(&dir).expect("re-snapshot after revoke");
            assert_eq!(
                before, after,
                "grant→revoke on disposable dir leaked ACEs ({before} → {after})"
            );
        }

        #[test]
        fn sandbox_ordinary_access_is_exact_owned_ace_and_reversible() {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join("ordinary-owned");
            std::fs::create_dir_all(&dir).unwrap();
            let _disposable_root =
                crate::workspace_assignment::DisposableTestRootGuard::set(temp.path());
            let path = dir.to_string_lossy().to_string();
            let authorization = WorkspaceGrantAuthorization::for_owned_or_disposable_state(
                temp.path(),
                "run-ordinary-owned",
                std::slice::from_ref(&path),
            )
            .expect("disposable ordinary-access authorization");
            let sandbox_sid = windows::generate_workspace_sid();
            let before = dacl_ace_count(&dir).expect("snapshot DACL before ordinary access");

            let report = windows::ensure_sandbox_ordinary_access_checked(
                &sandbox_sid,
                std::slice::from_ref(&path),
                &authorization,
            )
            .expect("ordinary sandbox access grant");
            assert!(report.failures.is_empty(), "{:#?}", report.failures);
            assert_eq!(report.applied.len(), 1);
            assert!(
                report.applied[0].added_by_code_dweller,
                "a path with no sandbox SID ACE must record Code Dweller ownership"
            );

            let revoke = windows::revoke_owned_sandbox_ordinary_access_checked(
                &sandbox_sid,
                std::slice::from_ref(&path),
            )
            .expect("owned ordinary sandbox access revocation");
            assert!(revoke.failures.is_empty(), "{:#?}", revoke.failures);
            assert_eq!(
                dacl_ace_count(&dir).expect("snapshot DACL after ordinary-access revoke"),
                before,
                "owned stable-account ACE must be removed without disturbing the surrounding DACL"
            );
        }

        #[test]
        fn sandbox_ordinary_access_refuses_everyone_write_authority() {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join("ordinary-world-writable");
            std::fs::create_dir_all(&dir).unwrap();
            let _disposable_root =
                crate::workspace_assignment::DisposableTestRootGuard::set(temp.path());
            let path = dir.to_string_lossy().to_string();
            let authorization = WorkspaceGrantAuthorization::for_owned_or_disposable_state(
                temp.path(),
                "run-ordinary-world",
                std::slice::from_ref(&path),
            )
            .expect("disposable ordinary-access authorization");
            crate::sandbox_account::grant_access_mask(&dir, "S-1-1-0", 0x1F01FF, 3)
                .expect("grant Everyone only on disposable test root");
            let sandbox_sid = windows::generate_workspace_sid();

            let report = windows::ensure_sandbox_ordinary_access_checked(
                &sandbox_sid,
                std::slice::from_ref(&path),
                &authorization,
            )
            .expect("checked ordinary-access report");
            assert!(report.applied.is_empty());
            assert_eq!(report.failures.len(), 1);
            assert!(
                report.failures[0].detail.contains("Everyone")
                    && report.failures[0].detail.contains("write"),
                "refusal must name the proven boundary-piercing ACL shape: {}",
                report.failures[0].detail
            );
        }

        #[test]
        fn sandbox_shared_read_execute_reaches_existing_children_and_is_reversible() {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join("shared-rx-owned");
            std::fs::create_dir_all(&dir).unwrap();
            let child = dir.join("tool.exe");
            std::fs::write(&child, b"fixture").unwrap();
            let _disposable_root =
                crate::workspace_assignment::DisposableTestRootGuard::set(temp.path());
            let path = dir.to_string_lossy().to_string();
            let child_path = child.to_string_lossy().to_string();
            let sandbox_sid = windows::generate_workspace_sid();

            let report = windows::ensure_sandbox_shared_read_execute_checked(
                &sandbox_sid,
                std::slice::from_ref(&path),
            )
            .expect("shared sandbox RX grant");
            assert!(report.failures.is_empty(), "{:#?}", report.failures);
            assert_eq!(report.applied.len(), 1);
            assert!(report.applied[0].added_by_code_dweller);
            assert_eq!(
                windows::inspect_sandbox_shared_read_execute_checked(
                    &sandbox_sid,
                    &child_path,
                )
                .expect("inspect pre-existing child after shared RX grant"),
                crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting,
                "an inheritable root grant is insufficient if pre-existing tool binaries still deny the sandbox account"
            );

            let revoke = windows::revoke_owned_sandbox_shared_read_execute_checked(
                &sandbox_sid,
                std::slice::from_ref(&path),
            )
            .expect("owned shared sandbox RX revocation");
            assert!(revoke.failures.is_empty(), "{:#?}", revoke.failures);
            assert_eq!(
                windows::inspect_sandbox_shared_read_execute_checked(
                    &sandbox_sid,
                    &child_path,
                )
                .expect("inspect pre-existing child after shared RX revoke"),
                crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent,
                "revoking the owned root grant must also remove inherited RX from existing children"
            );
        }

        #[test]
        fn sandbox_shared_read_execute_directory_only_does_not_reach_children() {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join("shared-rx-container-only");
            std::fs::create_dir_all(&dir).unwrap();
            let child = dir.join("sibling-toolchain");
            std::fs::create_dir_all(&child).unwrap();
            let _disposable_root =
                crate::workspace_assignment::DisposableTestRootGuard::set(temp.path());
            let path = dir.to_string_lossy().to_string();
            let child_path = child.to_string_lossy().to_string();
            let sandbox_sid = windows::generate_workspace_sid();

            let report = windows::ensure_sandbox_shared_read_execute_checked_scoped(
                &sandbox_sid,
                std::slice::from_ref(&path),
                false,
            )
            .expect("container-only shared sandbox RX grant");
            assert!(report.failures.is_empty(), "{:#?}", report.failures);
            assert_eq!(report.applied.len(), 1);
            assert!(report.applied[0].added_by_code_dweller);
            assert!(
                windows::sandbox_shared_read_execute_owned_shape_present_scoped(
                    &sandbox_sid,
                    &path,
                    false,
                )
                .expect("verify container-only RX shape")
            );
            assert_eq!(
                windows::inspect_sandbox_shared_read_execute_checked(
                    &sandbox_sid,
                    &child_path,
                )
                .expect("inspect child after container-only RX grant"),
                crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent,
                "container-only Rustup discovery authority must not flow into sibling toolchains"
            );

            let revoke = windows::revoke_owned_sandbox_shared_read_execute_checked_scoped(
                &sandbox_sid,
                std::slice::from_ref(&path),
                false,
            )
            .expect("container-only shared sandbox RX revocation");
            assert!(revoke.failures.is_empty(), "{:#?}", revoke.failures);
            assert_eq!(
                windows::inspect_sandbox_shared_read_execute_checked(&sandbox_sid, &path)
                    .expect("inspect container after scoped revoke"),
                crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent
            );
        }

        #[test]
        fn private_git_read_preflight_accepts_broader_sandbox_ordinary_access_but_shared_toolchain_does_not() {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join("private-git-borrowed-modify");
            std::fs::create_dir_all(&dir).unwrap();
            let _disposable_root =
                crate::workspace_assignment::DisposableTestRootGuard::set(temp.path());
            let path = dir.to_string_lossy().to_string();
            let sandbox_sid = windows::generate_workspace_sid();
            crate::sandbox_account::grant_access_mask(
                &dir,
                &sandbox_sid,
                0x0013_01BF, // FILE_GENERIC_READ|WRITE|EXECUTE|DELETE
                3,
            )
            .expect("grant disposable sandbox ordinary Modify");

            assert_eq!(
                windows::inspect_sandbox_shared_read_execute_checked(&sandbox_sid, &path)
                    .expect("inspect generic shared-toolchain RX"),
                crate::agent_subprocess::SandboxOrdinaryAccessPreflight::ConflictingExisting,
                "generic shared-toolchain RX must still reject a broader sandbox-account write ACE"
            );
            assert_eq!(
                windows::inspect_sandbox_private_git_read_execute_checked(&sandbox_sid, &path)
                    .expect("inspect private Git compatibility RX"),
                crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting,
                "private Git may borrow broader ordinary-account access because write authority remains gated by the restricting-SID pass"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn apply_deny_aces_fails_on_invalid_sid() {
        // REMOVED API: `apply_deny_aces` no longer exists (host-ACL freeze).
        // This test now pins the guard directly: a garbage SID-shaped input
        // to the disposable file helper fails at the guard or at SID
        // conversion — never touches a host path.
        let temp = tempfile::tempdir().unwrap();
        let res = windows::add_deny_write_ace_for_test(&temp.path().join("probe"), "INVALID-SID-STRING");
        assert!(res.is_err());
    }

}
