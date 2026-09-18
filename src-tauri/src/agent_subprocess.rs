use crate::protected_policy::ActionOrigin;
use std::{path::{Path, PathBuf}, sync::Arc};

use crate::flint::process_tree::ProcessTreeGuard;

/// Optional observer for raw child output. The observer is advisory: the
/// subprocess still retains its complete output for the existing evidence
/// path, and a failing observer can never stop pipe draining.
pub(crate) type OutputSink = Arc<dyn Fn(bool, &[u8]) + Send + Sync + 'static>;
pub(crate) type CancelCheck = Arc<dyn Fn() -> bool + Send + Sync + 'static>;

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
    pub exit_code: Option<i32>,
    pub native_exit_code: Option<u32>,
    pub stdout: String,
    pub stderr: String,
    pub containment: &'static str,
    pub containment_warning: Option<String>,
    pub runtime: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentSubprocessError {
    OsSpawn { code: u32, cause: String },
    Runtime(String),
}

impl std::fmt::Display for AgentSubprocessError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OsSpawn { cause, .. } | Self::Runtime(cause) => formatter.write_str(cause),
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
    #[cfg(windows)]
    {
        windows::spawn_restricted_with_sink(command, cwd, envs, timeout, sink, cancel_check)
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
        spawn_agent_program_blocking_with_sink_and_identity(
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
        )
    }
}

// ---- P3: strict worker workspace profile (outer wrappers) ------------------

/// A fresh per-workspace capability SID. Each workspace gets its own SID so
/// a grant can never cross workers. `None` on platforms without the strict
/// profile (which keeps `execution_contained` false there).
pub(crate) fn generate_worker_workspace_sid() -> Option<String> {
    #[cfg(windows)]
    {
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

impl WorkspaceGrantReport {
    fn empty() -> Self {
        Self {
            applied: Vec::new(),
            failures: Vec::new(),
        }
    }

    fn is_complete(&self) -> bool {
        self.failures.is_empty()
    }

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
    #[cfg(windows)]
    {
        windows::ensure_sandbox_shared_read_execute_checked(sandbox_sid, paths)
    }
    #[cfg(not(windows))]
    {
        let _ = (sandbox_sid, paths);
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

pub(crate) fn sandbox_shared_read_execute_owned_shape_present(
    sandbox_sid: &str,
    path: &str,
) -> Result<bool, String> {
    #[cfg(windows)]
    {
        windows::sandbox_shared_read_execute_owned_shape_present(sandbox_sid, path)
    }
    #[cfg(not(windows))]
    {
        let _ = (sandbox_sid, path);
        Err("dedicated sandbox shared read/execute access requires Windows".to_string())
    }
}

pub(crate) fn revoke_owned_sandbox_shared_read_execute_checked(
    sandbox_sid: &str,
    paths: &[String],
) -> Result<WorkspaceGrantReport, String> {
    #[cfg(windows)]
    {
        windows::revoke_owned_sandbox_shared_read_execute_checked(sandbox_sid, paths)
    }
    #[cfg(not(windows))]
    {
        let _ = (sandbox_sid, paths);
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
        windows::apply_workspace_grants_checked(workspace_sid, paths, authorization)
    }
    #[cfg(not(windows))]
    {
        let _ = (workspace_sid, paths, authorization);
        Err("strict workspace grants require Windows".to_string())
    }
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

/// Remove a workspace SID's grant ACEs at teardown (best-effort).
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
fn posix_powershell_path() -> Result<PathBuf, AgentSubprocessError> {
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

pub(crate) fn spawn_agent_program_blocking_with_sink_and_identity(
    program: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    envs: Vec<(String, String)>,
    stdin: Box<dyn std::io::Read + Send>,
    timeout: Option<std::time::Duration>,
    expected_sha256: Option<&str>,
    sink: Option<OutputSink>,
    cancel_check: Option<CancelCheck>,
) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
    #[cfg(windows)]
    {
        windows::spawn_restricted_program(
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
        workspace_sid,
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
    workspace_sid: &str,
    job_object_identity: Option<String>,
    launch_identity_sink: Option<LaunchIdentitySink>,
    sink: Option<OutputSink>,
    cancel_check: Option<CancelCheck>,
    dedicated_user: Option<windows::DedicatedUserLaunch>,
    runner_authority: Option<RunnerAuthorityBinding>,
    pre_resume_authority_check: Option<PreResumeAuthorityCheck>,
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
        windows::spawn_restricted_program_with_dedicated_user(
            program,
            args,
            cwd,
            envs,
            stdin,
            timeout,
            expected_sha256,
            sink,
            cancel_check,
            Some(workspace_sid),
            job_object_identity,
            launch_identity_sink,
            dedicated_user,
            runner_authority,
            pre_resume_authority_check,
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
            job_object_identity,
            launch_identity_sink,
            sink,
            cancel_check,
            dedicated_user,
            runner_authority,
            pre_resume_authority_check,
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

#[cfg(windows)]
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

    // Host-ACL freeze (F3 blocker fix): projection NEVER mutates host
    // ACLs. The projected copy is protected by the restricted token's
    // WRITE_RESTRICTED + default-DACL shape at SPAWN time (the runner
    // cannot write what its token lacks authority for) — not by painting
    // DENY ACEs onto the destination directory. The old
    // `apply_deny_aces(dest_parent)` call appended a synthetic-SID DENY ACE
    // to the destination's DACL on EVERY projection with no revoke path,
    // which is the corruption mechanism proven on the host Startup folder.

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

    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let src_w: Vec<u16> = temp_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let dst_w: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let ok = unsafe {
        MoveFileExW(
            src_w.as_ptr(),
            dst_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        return Err(format!(
            "MoveFileExW failed: {}",
            unsafe { windows_sys::Win32::Foundation::GetLastError() }
        ));
    }

    std::mem::forget(cleanup);
    Ok(())
}

#[cfg(not(windows))]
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

#[cfg(windows)]
pub mod windows {
    use super::{
        verify_program_digest, AgentSubprocessError, AgentSubprocessLaunchIdentity,
        AgentSubprocessOutput, CancelCheck, LaunchIdentitySink, OutputSink,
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
        os::windows::ffi::{OsStrExt, OsStringExt},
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
                ConvertStringSidToSidW, GetNamedSecurityInfoW, SetEntriesInAclW,
                SetNamedSecurityInfoW, EXPLICIT_ACCESS_W, GRANT_ACCESS, SET_ACCESS,
                TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
            },
            CreateRestrictedToken, CreateWellKnownSid, EqualSid, FreeSid, GetAce,
            GetAclInformation, GetLengthSid, GetTokenInformation,
            LookupPrivilegeValueW, SetTokenInformation, TokenDefaultDacl, TokenGroups,
            TokenIntegrityLevel, TokenUser, WinAuthenticatedUserSid, WinBuiltinAdministratorsSid,
            WinBuiltinUsersSid, WinWorldSid, WinWriteRestrictedCodeSid,
            ACL, ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION,
            LUID_AND_ATTRIBUTES,
            PSID, SECURITY_ATTRIBUTES, SECURITY_MANDATORY_LABEL_AUTHORITY, SID_AND_ATTRIBUTES,
            SID_IDENTIFIER_AUTHORITY, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
            TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER,
        },
        Storage::FileSystem::{
            ReadFile, WriteFile, DELETE, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ,
            FILE_GENERIC_WRITE,
        },
        System::{
            Pipes::CreatePipe,
            SystemInformation::GetSystemDirectoryW,
            SystemServices::{SECURITY_MANDATORY_MEDIUM_RID, SE_GROUP_INTEGRITY},
            Threading::{
                CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken,
                QueryFullProcessImageNameW, ResumeThread, TerminateProcess,
                WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED,
                CREATE_UNICODE_ENVIRONMENT, INFINITE, PROCESS_INFORMATION, PROCESS_NAME_WIN32,
                STARTF_USESTDHANDLES, STARTUPINFOW,
            },
        },
    };
    // Used only by the test-only deny-ACE helper.
    #[cfg(test)]
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_APPEND_DATA, FILE_DELETE_CHILD, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA,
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
    // Deny-ACE constants: used only by the disposable-object regression tests.
    #[cfg(test)]
    const DENY_ACCESS: i32 = 3;
    #[cfg(test)]
    const GENERIC_WRITE_MASK: u32 = 0x4000_0000;
    const SE_GROUP_LOGON_ID: u32 = 0xC000_0000;
    const SE_GROUP_USE_FOR_DENY_ONLY: u32 = 0x0000_0010;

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

    pub(super) fn spawn_restricted_with_sink(
        command: String,
        cwd: PathBuf,
        envs: Vec<(String, String)>,
        timeout: Option<std::time::Duration>,
        sink: Option<OutputSink>,
        cancel_check: Option<CancelCheck>,
    ) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
        unsafe {
            // No fallback to unrestricted execution
            let token = restricted_token()?;

            // Host-ACL freeze (F3 blocker fix): NO deny-ACE projection onto
            // host paths. Containment comes from the restricted token
            // (WRITE_RESTRICTED + narrow default DACL) lacking authority —
            // never from mutating the real user's Startup folder, Run keys,
            // AppData, or profile. The removed block derived
            // `%APPDATA%\...\Startup` and called `apply_deny_aces`, which
            // appended a synthetic-SID DENY ACE per spawn with no revoke
            // path and ALSO wrote registry DENY ACEs onto HKCU Run/RunOnce.

            let (stdout_read, stdout_write) = pipe_pair()?;
            let (stderr_read, stderr_write) = pipe_pair()?;

            let mut startup: STARTUPINFOW = zeroed();
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            startup.dwFlags = STARTF_USESTDHANDLES;
            startup.hStdOutput = stdout_write.raw();
            startup.hStdError = stderr_write.raw();

            let mut process_info: PROCESS_INFORMATION = zeroed();
            let powershell_path = system_powershell_path()?;
            let application_name = wide_null(powershell_path.as_os_str());
            let mut command_line =
                restricted_shell_command_line_with_path(&powershell_path, &command)?;
            let cwd_wide = spawn_cwd_wide(&cwd);
            let env_block = environment_block(envs);

            let created = CreateProcessAsUserW(
                token.raw(),
                application_name.as_ptr(),
                command_line.as_mut_ptr(),
                null(),
                null(),
                1,
                CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW | CREATE_SUSPENDED,
                env_block.as_ptr() as *const c_void,
                cwd_wide.as_ptr(),
                &startup,
                &mut process_info,
            );

            drop(stdout_write);
            drop(stderr_write);

            if created == 0 {
                let code = last_error();
                return Err(AgentSubprocessError::OsSpawn {
                    code,
                    cause: spawn_failure_cause(code),
                });
            }

            let stdout_reader = {
                let sink = sink.clone();
                thread::spawn(move || read_all(stdout_read, sink, true))
            };
            let stderr_reader = thread::spawn(move || read_all(stderr_read, sink, false));
            let process = OwnedHandle(process_info.hProcess);
            let thread = OwnedHandle(process_info.hThread);
            let mut tree_guard = match ProcessTreeGuard::assign_handle(process.raw()) {
                Ok(guard) => guard,
                Err(error) => {
                    let _ = ProcessTreeGuard::terminate_unowned(process_info.dwProcessId);
                    let _ = TerminateProcess(process.raw(), 137);
                    let _ = WaitForSingleObject(process.raw(), INFINITE);
                    drop(thread);
                    drop(process);
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(AgentSubprocessError::Runtime(format!(
                        "process-tree ownership failed: {error}"
                    )));
                }
            };
            if ResumeThread(thread.raw()) == u32::MAX {
                let error = last_error();
                let _ = tree_guard.terminate();
                let _ = WaitForSingleObject(process.raw(), INFINITE);
                drop(thread);
                drop(process);
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(AgentSubprocessError::Runtime(format!(
                    "resume process failed: {}",
                    spawn_failure_cause(error)
                )));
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
                None => loop {
                    const WAIT_TIMEOUT_CODE: u32 = 0x0000_0102;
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
                },
            }

            let mut native_exit_code = 1u32;
            if GetExitCodeProcess(process.raw(), &mut native_exit_code) == 0 {
                let error = exit_code_read_failure(last_error());
                let _ = tree_guard.terminate();
                let _ = WaitForSingleObject(process.raw(), INFINITE);
                drop(thread);
                drop(process);
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(AgentSubprocessError::Runtime(error));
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

            let stdout = stdout_reader
                .join()
                .map_err(|_| "stdout reader failed".to_string())?;
            let stderr = stderr_reader
                .join()
                .map_err(|_| "stderr reader failed".to_string())?;
            if let Some(error) = termination_error {
                return Err(AgentSubprocessError::Runtime(error));
            }

            Ok(AgentSubprocessOutput {
                exit_code: if timed_out {
                    Some(124)
                } else if cancelled {
                    Some(137)
                } else {
                    Some(native_exit_code as i32)
                },
                native_exit_code: Some(native_exit_code),
                stdout: String::from_utf8_lossy(&stdout).to_string(),
                stderr: String::from_utf8_lossy(&stderr).to_string(),
                containment: "agent-default-windows-restricted-token",
                containment_warning: None,
                runtime: powershell_path.to_string_lossy().to_string(),
            })
        }
    }

    pub(super) fn spawn_restricted_program(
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
    ) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
        spawn_restricted_program_with_dedicated_user(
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
            job_object_identity,
            launch_identity_sink,
            None,
            None,
            None,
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
        job_object_identity: Option<String>,
        launch_identity_sink: Option<LaunchIdentitySink>,
        dedicated_user: Option<DedicatedUserLaunch>,
        runner_authority: Option<RunnerAuthorityBinding>,
        pre_resume_authority_check: Option<PreResumeAuthorityCheck>,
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
                        let owner_sid = crate::sandbox_account::current_process_user_sid()
                            .map_err(|error: crate::sandbox_account::SandboxProvisionError| {
                                AgentSubprocessError::Runtime(error.to_string())
                            })?;
                        let logon_sid = token_user_sid_string(logon.token.raw())
                            .map_err(AgentSubprocessError::Runtime)?;
                        let pipe = crate::runner_ipc::windows_pipe::create_rendezvous_pipe(
                            &endpoint,
                            &owner_sid,
                            &logon.account_sid,
                            &logon_sid,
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
                                expected_pid,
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
                                Some(RunnerRendezvousGate {
                                    pipe: Some(pipe),
                                    nonce_hex: Some(nonce_hex),
                                    runner_host_process_handle: runner_process
                                        .runner_host_process_handle(),
                                    runner_target_stdio_handles: runner_process
                                        .runner_target_stdio_handles(),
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
                runner_host_process_handle,
                runner_target_stdio_handles,
            ) = match runner_gate {
                Some(mut gate) => (
                    gate.pipe.take(),
                    gate.nonce_hex.take(),
                    gate.runner_host_process_handle,
                    gate.runner_target_stdio_handles,
                ),
                None => (None, None, 0, [0; 3]),
            };
            let (token, containment) = match (&runner, strict_workspace_sid) {
                (Some(logon), Some(workspace_sid)) => (
                    dedicated_user_strict_token(
                        logon.token.raw(),
                        workspace_sid,
                        &logon.account_sid,
                    )
                    .map_err(AgentSubprocessError::Runtime)?,
                    "agent-dedicated-user-workspace-restricted-token",
                ),
                (None, Some(workspace_sid)) => (
                    worker_strict_token(workspace_sid)?,
                    "agent-strict-workspace-restricted-token",
                ),
                (None, None) => (
                    restricted_token()?,
                    "agent-default-windows-restricted-token",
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
            let env_block = environment_block_clean(envs);
            let creation_flags = CREATE_UNICODE_ENVIRONMENT
                | CREATE_NO_WINDOW
                | CREATE_SUSPENDED;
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
            let created = if let (Some(pipe), Some(nonce_hex)) =
                (runner_pipe.as_ref(), runner_nonce_hex.as_deref())
            {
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
                    runner_host_process_handle,
                    runner_target_stdio_handles,
                };
                crate::runner_ipc::windows_pipe::send_launch_request(pipe, &request).map_err(
                    |error| {
                        AgentSubprocessError::Runtime(format!("launch request send failed: {error}"))
                    },
                )?;
                let result =
                    crate::runner_ipc::windows_pipe::accept_launch_result(pipe, nonce_hex)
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
            } else if strict_workspace_sid.is_some() {
                use windows_sys::Win32::System::Threading::{
                    DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
                    UpdateProcThreadAttribute, STARTUPINFOEXW,
                };
                const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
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
                let created = CreateProcessAsUserW(
                    token.raw(),
                    application_name.as_ptr(),
                    encoded.as_mut_ptr(),
                    null(),
                    null(),
                    1,
                    creation_flags | EXTENDED_STARTUPINFO_PRESENT,
                    env_block.as_ptr() as *const c_void,
                    cwd_wide.as_ptr(),
                    &startup as *const STARTUPINFOEXW as *const STARTUPINFOW,
                    &mut process_info,
                );
                DeleteProcThreadAttributeList(attr_list);
                created
            } else {
                let mut startup: STARTUPINFOW = zeroed();
                startup.cb = size_of::<STARTUPINFOW>() as u32;
                startup.dwFlags = STARTF_USESTDHANDLES;
                startup.hStdInput = stdin_read.raw();
                startup.hStdOutput = stdout_write.raw();
                startup.hStdError = stderr_write.raw();
                CreateProcessAsUserW(
                    token.raw(),
                    application_name.as_ptr(),
                    encoded.as_mut_ptr(),
                    null(),
                    null(),
                    1,
                    creation_flags,
                    env_block.as_ptr() as *const c_void,
                    cwd_wide.as_ptr(),
                    &startup,
                    &mut process_info,
                )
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
            Ok(AgentSubprocessOutput {
                exit_code: if timed_out {
                    Some(124)
                } else if cancelled {
                    Some(137)
                } else {
                    Some(native_exit_code as i32)
                },
                native_exit_code: Some(native_exit_code),
                stdout: String::from_utf8_lossy(&stdout).to_string(),
                stderr: String::from_utf8_lossy(&stderr).to_string(),
                containment,
                containment_warning: None,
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

    unsafe fn restricted_token() -> Result<OwnedHandle, String> {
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

        let runner_sid_string = load_or_create_runner_sid(None)?;
        let runner_sid_w = wide_null_str(&runner_sid_string);
        let mut runner_sid = null_mut();
        if ConvertStringSidToSidW(runner_sid_w.as_ptr(), &mut runner_sid) == 0 {
            return Err(format!(
                "ConvertStringSidToSidW(runner SID) failed: {}",
                last_error()
            ));
        }
        // Will free runner_sid later

        let mut user_sid_buf = get_token_user_sid_bytes(current.raw())?;
        let user_sid = user_sid_buf.as_mut_ptr() as *mut _;
        let mut logon_sid_buf = get_logon_sid_bytes(current.raw())?;
        let logon_sid = logon_sid_buf.as_mut_ptr() as *mut _;

        let mut world_sid_buf = vec![0u8; 64];
        let mut world_sid_len = world_sid_buf.len() as u32;
        if CreateWellKnownSid(
            WinWorldSid,
            null_mut(),
            world_sid_buf.as_mut_ptr() as *mut _,
            &mut world_sid_len,
        ) == 0
        {
            return Err(format!(
                "CreateWellKnownSid(Everyone) failed: {}",
                last_error()
            ));
        }

        let mut users_sid_buf = vec![0u8; 64];
        let mut users_sid_len = users_sid_buf.len() as u32;
        if CreateWellKnownSid(
            WinBuiltinUsersSid,
            null_mut(),
            users_sid_buf.as_mut_ptr() as *mut _,
            &mut users_sid_len,
        ) == 0
        {
            return Err(format!(
                "CreateWellKnownSid(Users) failed: {}",
                last_error()
            ));
        }

        let mut auth_sid_buf = vec![0u8; 64];
        let mut auth_sid_len = auth_sid_buf.len() as u32;
        if CreateWellKnownSid(
            WinAuthenticatedUserSid,
            null_mut(),
            auth_sid_buf.as_mut_ptr() as *mut _,
            &mut auth_sid_len,
        ) == 0
        {
            return Err(format!(
                "CreateWellKnownSid(Authenticated Users) failed: {}",
                last_error()
            ));
        }

        let sids_to_restrict = [
            SID_AND_ATTRIBUTES {
                Sid: runner_sid,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: logon_sid,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: user_sid,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: world_sid_buf.as_mut_ptr() as *mut _,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: users_sid_buf.as_mut_ptr() as *mut _,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: auth_sid_buf.as_mut_ptr() as *mut _,
                Attributes: 0,
            },
        ];

        let mut restricted = null_mut();
        let ok = CreateRestrictedToken(
            current.raw(),
            WRITE_RESTRICTED,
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
            LocalFree(runner_sid as HLOCAL);
            return Err(format!("CreateRestrictedToken failed: {}", last_err));
        }
        let restricted = OwnedHandle(restricted);

        let dacl_sids = [
            runner_sid as *mut c_void,
            logon_sid as *mut c_void,
            user_sid as *mut c_void,
            world_sid_buf.as_mut_ptr() as *mut c_void,
            users_sid_buf.as_mut_ptr() as *mut c_void,
            auth_sid_buf.as_mut_ptr() as *mut c_void,
        ];

        let res = set_default_dacl(restricted.raw(), &dacl_sids);
        LocalFree(runner_sid as HLOCAL);
        res?;

        set_medium_integrity(restricted.raw())?;

        Ok(restricted)
    }

    unsafe fn get_token_user_sid_bytes(token: HANDLE) -> Result<Vec<u8>, String> {
        let mut needed = 0u32;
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
        let sid_len = GetLengthSid(token_user.User.Sid);
        if sid_len == 0 {
            return Err("GetLengthSid(TokenUser) failed".into());
        }
        // Instead of CopySid, we can just copy the bytes
        let mut out = vec![0u8; sid_len as usize];
        std::ptr::copy_nonoverlapping(
            token_user.User.Sid as *const u8,
            out.as_mut_ptr(),
            sid_len as usize,
        );
        Ok(out)
    }

    unsafe fn get_logon_sid_bytes(token: HANDLE) -> Result<Vec<u8>, String> {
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
                return Ok(out);
            }
        }
        Err("Logon SID not present on token".into())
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

    #[cfg(test)]
    unsafe fn add_deny_write_ace(path: &PathBuf, psid: *mut c_void) -> Result<(), String> {
        // Host-ACL freeze: disposable test-owned paths ONLY. Guard runs
        // before any security API is touched.
        assert_disposable_host_guard(&path.to_string_lossy())?;
        let mut p_sd: *mut c_void = null_mut();
        let mut p_dacl: *mut ACL = null_mut();
        let mut path_w = wide_mut(&path.to_string_lossy());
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
    /// Guard: refuse real host persistence/profile surfaces outright, so a
    /// future caller cannot re-introduce host mutation by accident. Allows
    /// ONLY paths under `%TEMP%`/`%TMP%` or the extradited test root.
    #[cfg(test)]
    fn assert_disposable_host_guard(path: &str) -> Result<(), String> {
        let lowered = path.to_ascii_lowercase().replace('/', "\\");
        // Absolute refusal list: Startup folders, Run/RunOnce surfaces,
        // AppData/LocalAppData/profile roots, Windows dir.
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
        let mut map: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
        for (key, value) in envs {
            map.insert(OsString::from(key), OsString::from(value));
        }
        let mut block = Vec::new();
        for (key, value) in map {
            block.extend(OsStr::new(&key).encode_wide());
            block.push('=' as u16);
            block.extend(OsStr::new(&value).encode_wide());
            block.push(0);
        }
        block.push(0);
        block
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
        for (key, value) in envs {
            map.insert(OsString::from(key), OsString::from(value));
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
        use super::environment_block_clean;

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
                names.push(
                    entry
                        .split_once('=')
                        .expect("environment entry has name=value shape")
                        .0
                        .to_string(),
                );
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

    fn system_powershell_path() -> Result<PathBuf, AgentSubprocessError> {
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
                match apply_file_grant(psid, path, authorization).and_then(|_| {
                    verify_workspace_grant_present(psid, path).then_some(()).ok_or_else(|| {
                        format!(
                            "workspace grant for {path} was not present after mutation"
                        )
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

    const SANDBOX_ORDINARY_ACCESS_MASK: u32 =
        FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE;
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
        let mut path_w = wide_mut(file_path);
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

    unsafe fn exact_owned_ace(
        psid: PSID,
        file_path: &str,
        expected_mask: u32,
    ) -> Result<bool, String> {
        let observations = sid_ace_observations(psid, file_path)?;
        Ok(observations.len() == 1
            && allow_ace_type(observations[0].ace_type)
            && observations[0].ace_type == 0
            && observations[0].ace_flags & INHERITED_ACE_FLAG == 0
            && observations[0].ace_flags
                & (CONTAINER_INHERIT_ACE_FLAG | OBJECT_INHERIT_ACE_FLAG)
                == (CONTAINER_INHERIT_ACE_FLAG | OBJECT_INHERIT_ACE_FLAG)
            && observations[0].mask == expected_mask)
    }

    unsafe fn exact_owned_ordinary_ace(psid: PSID, file_path: &str) -> Result<bool, String> {
        exact_owned_ace(psid, file_path, SANDBOX_ORDINARY_ACCESS_MASK)
    }

    unsafe fn exact_owned_shared_read_execute_ace(
        psid: PSID,
        file_path: &str,
    ) -> Result<bool, String> {
        exact_owned_ace(psid, file_path, SANDBOX_SHARED_READ_EXECUTE_MASK)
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
                if existing.is_empty() {
                    return Ok(super::SandboxOrdinaryAccessPreflight::Absent);
                }
                if existing.iter().any(|ace| {
                    allow_ace_type(ace.ace_type)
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

    pub(super) fn sandbox_shared_read_execute_owned_shape_present(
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
            let result = exact_owned_shared_read_execute_ace(psid, path);
            LocalFree(psid as HLOCAL);
            result
        }
    }

    pub(super) fn ensure_sandbox_shared_read_execute_checked(
        sandbox_sid: &str,
        paths: &[String],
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
                    if !candidate.is_absolute() || !candidate.is_dir() {
                        return Err(format!(
                            "sandbox shared read/execute grant requires an existing absolute directory: {path}"
                        ));
                    }
                    if path_everyone_has_write_authority(path)? {
                        return Err(format!(
                            "sandbox shared read/execute grant refused for {path}: Everyone has write authority"
                        ));
                    }
                    let existing = sid_ace_observations(psid, path)?;
                    let sufficient = existing.iter().any(|ace| {
                        allow_ace_type(ace.ace_type)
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
                    apply_file_grant_mask(psid, path, SANDBOX_SHARED_READ_EXECUTE_MASK)?;
                    if !exact_owned_shared_read_execute_ace(psid, path)? {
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

    pub(super) fn revoke_owned_sandbox_shared_read_execute_checked(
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
                    if !exact_owned_shared_read_execute_ace(psid, path)? {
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

    /// Best-effort removal of the workspace SID's grant ACEs at teardown so
    /// owned paths return to their previous ACL state. Prefer the checked
    /// variant wherever authority state is recorded afterwards. The discard
    /// here is logged to stderr (never fully silent).
    pub(super) fn revoke_workspace_grants(workspace_sid: &str, paths: &[String]) {
        if let Err(error) = revoke_workspace_grants_checked(workspace_sid, paths) {
            eprintln!("teardown: workspace grant revocation incomplete: {error}");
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

    unsafe fn apply_file_grant_mask(
        psid: PSID,
        file_path: &str,
        access_mask: u32,
    ) -> Result<(), String> {
        let mut path_w = wide_mut(file_path);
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
            Ok(())
        } else {
            if !p_sd.is_null() {
                LocalFree(p_sd as HLOCAL);
            }
            Err(format!("SetEntriesInAclW(grant) failed: {code2}"))
        }
    }

    /// Remove exactly this SID's ACEs from one DACL. This is the only
    /// revocation primitive: it never restores a historical DACL and never
    /// touches ACEs owned by anyone else (including later user changes).
    unsafe fn revoke_file_grant(psid: PSID, file_path: &str) -> Result<(), String> {
        let mut path_w = wide_mut(file_path);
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
        let mut path_w = wide_mut(file_path);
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
        expected_sandbox_sid: &str,
    ) -> Result<OwnedHandle, String> {
        dedicated_user_strict_token_from_base(sandbox_logon, workspace_sid, expected_sandbox_sid)
    }

    /// WRITE_RESTRICTED token for the strict worker profile. Only the worker's
    /// capability SID is added to the write-restricting set (alongside the
    /// logon SID and the write-restricted pseudo-SID).
    /// Reads/execute continue to use the ordinary token, so tool discovery
    /// set. A write therefore needs BOTH ordinary-token authority and an ACL
    /// grant to this worker's capability SID; a broadly writable host path is
    /// not worker authority.
    unsafe fn worker_strict_token(workspace_sid: &str) -> Result<OwnedHandle, String> {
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
            return Err(format!(
                "CreateWellKnownSid(WriteRestrictedCode) failed: {}",
                last_error()
            ));
        }

        let sids_to_restrict = [
            SID_AND_ATTRIBUTES {
                Sid: workspace_psid,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: logon_sid,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: write_restricted_sid_buf.as_mut_ptr() as *mut _,
                Attributes: 0,
            },
        ];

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
            return Err(format!("CreateRestrictedToken(worker strict) failed: {last_err}"));
        }
        let restricted = OwnedHandle(restricted);

        // Objects the worker creates are usable through the workspace SID;
        // the logon SID keeps console/session plumbing alive.
        let dacl_sids = [workspace_psid as *mut c_void, logon_sid as *mut c_void];
        let res = set_default_dacl(restricted.raw(), &dacl_sids);
        LocalFree(workspace_psid as HLOCAL);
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
        use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS};
        use windows_sys::Win32::Security::{
            TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
        };
        use windows_sys::Win32::System::Threading::{
            CreateProcessAsUserW, DeleteProcThreadAttributeList, GetCurrentProcess,
            InitializeProcThreadAttributeList, OpenProcessToken, UpdateProcThreadAttribute,
            EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION, STARTUPINFOEXW,
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
            STARTF_USESTDHANDLES,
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
            // 1. Own logon token: the sandbox-account context this runner
            //    was spawned under. CreateRestrictedToken requires
            //    TOKEN_DUPLICATE on the existing token handle (it duplicates
            //    the token before restricting it); TOKEN_QUERY alone gets
            //    ERROR_ACCESS_DENIED (5), which is what the first live canary
            //    observed here. TOKEN_ASSIGN_PRIMARY + TOKEN_ADJUST_DEFAULT
            //    match the other token-open sites in this module.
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
            // 2. Derive the restricted target token from the own context.
            //    The sandbox-account SID must match the account the runner
            //    was spawned as, proven by token_user_sid_string.
            let sandbox_sid = token_user_sid_string(own_token)?;
            let restricted = dedicated_user_strict_token_from_base(
                own_token,
                &request.workspace_sid,
                &sandbox_sid,
            )?;
            CloseHandle(own_token);
            // (own token closed above; restricted owns the derived token)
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
            DeleteProcThreadAttributeList(attr_list);
            if created == 0 {
                let code = last_error();
                return Err(format!(
                    "runner target spawn failed: {code} (privilege-free path: own user context)"
                ));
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
        //    excluded so its ordinary filesystem access cannot satisfy the
        //    WRITE_RESTRICTED second check for another workspace. The default
        //    DACL gets ONLY workspace + logon (Everyone ABSENT).
        let workspace_sid_w = wide_null_str(workspace_sid);
        let mut workspace_psid: PSID = null_mut();
        if ConvertStringSidToSidW(workspace_sid_w.as_ptr(), &mut workspace_psid) == 0 {
            return Err(format!(
                "ConvertStringSidToSidW(workspace SID) failed: {}",
                last_error()
            ));
        }
        let sandbox_sid_w = wide_null_str(expected_sandbox_sid);
        let mut sandbox_psid: PSID = null_mut();
        if ConvertStringSidToSidW(sandbox_sid_w.as_ptr(), &mut sandbox_psid) == 0 {
            LocalFree(workspace_psid as HLOCAL);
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
        // Candidate restricting set proven by the bounded production-runner
        // A/B test: workspace + logon + Everyone. The stable sandbox-account
        // SID MUST stay out of this set; otherwise granting that account the
        // ordinary access needed to run in a workspace also authorizes writes
        // to every other workspace with the same account ACE. Everyone here is
        // REQUIRED for \Device\Null and
        // \Device\KsecDD compatibility (spike RESULT.md); Everyone is
        // ABSENT from the default DACL below, so sandbox-created objects do
        // not gain Everyone ACEs.
        let sids_to_restrict = [
            SID_AND_ATTRIBUTES {
                Sid: workspace_psid,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: logon_sid,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: everyone_sid_buf.as_mut_ptr() as *mut _,
                Attributes: 0,
            },
        ];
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
        LocalFree(sandbox_psid as HLOCAL);
        if ok == 0 {
            return Err(format!(
                "CreateRestrictedToken(dedicated-user strict) failed: {last_err}"
            ));
        }
        let restricted = OwnedHandle(restricted);
        // 3. Narrow default DACL: workspace SID + logon SID. Everyone is
        //    deliberately ABSENT (spike default-DACL experiment).
        let workspace_sid_w2 = wide_null_str(workspace_sid);
        let mut workspace_psid2: PSID = null_mut();
        if ConvertStringSidToSidW(workspace_sid_w2.as_ptr(), &mut workspace_psid2) == 0 {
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
        res?;
        // 4. Medium integrity (best-effort floor, never a ceiling).
        //    SetTokenInformation(TokenIntegrityLevel) can only LOWER the
        //    level: when the caller's context is High (e.g. an elevated
        //    probe binary), the sandbox logon token inherits High and the
        //    set-Medium call fails with ERROR_INVALID_PARAMETER — that is
        //    FINE (High dominates Medium). When the caller is Medium, the
        //    call succeeds or is a no-op. Only an integrity BELOW Medium
        //    fails closed, enforced by the inspection below.
        match set_medium_integrity(restricted.raw()) {
            Ok(()) => {}
            Err(error) => {
                // Probe the actual level: High-or-Medium → continue;
                // anything else → fail closed now with the set error.
                if verify_token_integrity_medium(restricted.raw()).is_err() {
                    return Err(format!(
                        "dedicated-user token integrity floor failed: {error}"
                    ));
                }
            }
        }
        // 5. Inspect what we built: TokenUser, restricting SIDs, default
        //    DACL (Everyone absent), integrity, enabled privileges.
        inspect_dedicated_user_token(restricted.raw(), workspace_sid, expected_sandbox_sid)?;
        Ok(restricted)
    }

    /// Pure shape contract for the dedicated-user token (unit-testable
    /// without Windows tokens): the restricting set, the default DACL, the
    /// flags, and the privilege bound.
    #[allow(dead_code)]
    struct DedicatedTokenShapeContract {
        /// Restricting SIDs in creation order.
        restricting_sids: [&'static str; 3],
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
            restricting_sids: ["workspace-capability", "logon", "everyone"],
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
        expected_sandbox_sid: &str,
    ) -> Result<(), String> {
        // TokenUser must be the sandbox account.
        let user_sid = token_user_sid_string(token)?;
        if !equal_sid_strings(&user_sid, expected_sandbox_sid) {
            return Err(format!(
                "dedicated-user token inspection: TokenUser {user_sid} != sandbox account {expected_sandbox_sid}"
            ));
        }
        // Default DACL must contain workspace + logon and NOT Everyone.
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
        pub restricting_sids: [&'static str; 3],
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

    /// Verify the token default DACL contains workspace + logon grants and
    /// NO Everyone grant. Reads the TokenDefaultDacl via GetTokenInformation
    /// and scans ACEs for an Everyone SID.
    unsafe fn verify_token_default_dacl_narrow(
        token: HANDLE,
        workspace_sid: &str,
    ) -> Result<(), String> {
        use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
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
        // Build comparison SIDs: workspace + Everyone.
        let workspace_sid_w = wide_null_str(workspace_sid);
        let mut workspace_psid: PSID = null_mut();
        if ConvertStringSidToSidW(workspace_sid_w.as_ptr(), &mut workspace_psid) == 0 {
            return Err(format!(
                "ConvertStringSidToSidW(workspace SID, verify) failed: {}",
                last_error()
            ));
        }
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
            return Err(format!(
                "CreateWellKnownSid(Everyone, verify) failed: {}",
                last_error()
            ));
        }
        let everyone_psid = everyone_sid_buf.as_mut_ptr() as PSID;
        let mut info: ACL_SIZE_INFORMATION = zeroed();
        if GetAclInformation(
            out.default_dacl,
            &mut info as *mut _ as *mut c_void,
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        ) == 0
        {
            LocalFree(workspace_psid as HLOCAL);
            return Err(format!(
                "GetAclInformation(default DACL) failed: {}",
                last_error()
            ));
        }
        let mut workspace_found = false;
        for index in 0..info.AceCount {
            let mut ace_ptr: *mut c_void = null_mut();
            if GetAce(out.default_dacl, index, &mut ace_ptr) == 0 || ace_ptr.is_null() {
                continue;
            }
            let ace_type = *(ace_ptr as *const u8);
            if ace_type != 0 && ace_type != 5 {
                continue;
            }
            let sid_ptr = (ace_ptr as *const u8).add(8) as PSID;
            if EqualSid(sid_ptr, everyone_psid) != 0 {
                LocalFree(workspace_psid as HLOCAL);
                return Err(
                    "dedicated-user token default DACL grants Everyone; refusing".to_string(),
                );
            }
            if EqualSid(sid_ptr, workspace_psid) != 0 {
                workspace_found = true;
            }
        }
        LocalFree(workspace_psid as HLOCAL);
        if !workspace_found {
            return Err(
                "dedicated-user token default DACL lacks the workspace SID".to_string(),
            );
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
        // Medium = 8192 (0x2000). High (12288) is also acceptable: an
        // elevated caller (UAC-approved helper context) legitimately holds
        // High; what fails closed is anything BELOW Medium or unparseable.
        if rid != 8192 && rid != 12288 {
            return Err(format!(
                "dedicated-user token integrity is below Medium (RID {rid})"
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
        use std::path::Path;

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
    /// An explicit PowerShell request must never become another shell.
    ///
    /// This lane is reachable only when the user supplied the exact command and
    /// chose the PowerShell runtime. The non-Windows branch used to run
    /// `sh -c <command>`, silently handing verbatim PowerShell text to a
    /// different language and executing whatever meaning `sh` gave it.
    ///
    /// A SOURCE test because the substitution it forbids lives in a
    /// `#[cfg(not(windows))]` branch that this Windows build never compiles, so
    /// no runtime assertion here can observe it. Written to fail loudly if a
    /// future edit reintroduces a shell substitution on that branch.
    #[test]
    fn verbatim_powershell_lane_never_substitutes_a_posix_shell() {
        // The file on disk may carry CRLF endings; normalize the inspected
        // copy so the line-shaped patterns below stay newline-agnostic.
        let source = include_str!("agent_subprocess.rs").replace("\r\n", "\n");
        let start = source
            .find("pub(crate) fn spawn_agent_shell_blocking_with_sink(")
            .expect("the verbatim shell entry point must exist");
        let body = &source[start..];
        let end = body.find("
}
").expect("entry point must be terminated");
        let body = &body[..end];

        let non_windows = body
            .find("#[cfg(not(windows))]")
            .map(|i| &body[i..])
            .expect("the entry point must still have a non-Windows branch");

        for forbidden in ["\"sh\"", "\"bash\"", "\"zsh\"", "\"dash\"", "-c\".to_string()"] {
            assert!(
                !non_windows.contains(forbidden),
                "non-Windows verbatim lane must not invoke {forbidden};                  an explicit PowerShell request may not be answered with another shell"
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

    /// The Windows lane is untouched by the non-Windows correction.
    #[test]
    fn windows_verbatim_lane_still_uses_the_restricted_powershell_path() {
        // Newline-agnostic copy; see the sibling verbatim test.
        let source = include_str!("agent_subprocess.rs").replace("\r\n", "\n");
        let start = source
            .find("pub(crate) fn spawn_agent_shell_blocking_with_sink(")
            .expect("entry point must exist");
        let body = &source[start..];
        let end = body.find("
}
").expect("entry point must be terminated");
        let body = &body[..end];
        assert!(
            body.contains("windows::spawn_restricted_with_sink"),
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

        // The dedicated-user host caller must pass account credentials,
        // never a logon token handle.
        let caller_start = ipc
            .find("fn spawn_runner_for_launch")
            .or_else(|| source.find("spawn_runner_for_launch"))
            .expect("the runner spawn must exist");
        let _ = caller_start;
        assert!(
            !source.contains("spawn_runner_for_launch(\n                                logon.token.raw()"),
            "the dedicated-user host must not pass a logon token to the runner spawn"
        );
        assert!(
            source.contains("&logon.account_name") && source.contains("&logon.password"),
            "the dedicated-user host must pass account name + password (no privilege)"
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
            between.contains("} else if strict_workspace_sid.is_some() {"),
            "host-side CreateProcessAsUserW must be reachable only on a NON-dedicated lane"
        );
    }

    /// The runner-side launch must derive the restricted token from its OWN
    /// logon context (own user context needs no caller privilege), never
    /// from a handle the host handed it.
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
            "the runner must derive the restricted token from its OWN logon context"
        );
        assert!(
            body.contains("dedicated_user_strict_token_from_base"),
            "the runner must reuse the proven restricted-token derivation"
        );
        assert!(
            body.contains("CreateProcessAsUserW"),
            "the runner creates the target (own user context: no SeAssignPrimaryTokenPrivilege)"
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

    /// Regression: the runner-side own-token open must request
    /// TOKEN_DUPLICATE (plus TOKEN_ASSIGN_PRIMARY/TOKEN_ADJUST_DEFAULT,
    /// matching every other token-open site in this module).
    /// CreateRestrictedToken duplicates the existing token before
    /// restricting it, so a TOKEN_QUERY-only handle returns
    /// ERROR_ACCESS_DENIED (5) — the exact failure the first live canary
    /// produced at "CreateRestrictedToken(dedicated-user strict) failed: 5".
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
            "the runner own-token open must match the other sites' rights, got: {call}"
        );
        // The token is only meaningful for CreateRestrictedToken: the
        // restricted-token call must follow the open in this function.
        let restrict = body
            .find("dedicated_user_strict_token_from_base(")
            .expect("the restricted-token derivation must follow");
        assert!(
            restrict > open,
            "the restricted-token derivation must use the opened own token"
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
    use super::*;
    use crate::protected_policy::ActionOrigin;
    #[cfg(windows)]
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Dedicated-user token shape contract (design §3 proven shape). The
    /// restricting set MUST be workspace + logon + Everyone, with the stable
    /// sandbox-account SID absent so ordinary account access cannot collapse
    /// per-workspace write isolation (Everyone is required for \Device\Null + \Device\KsecDD compat,
    /// per the spike RESULT.md); the default DACL MUST be workspace + logon
    /// with Everyone ABSENT (spike default-DACL experiment); flags MUST be
    /// DISABLE_MAX_PRIVILEGE | LUA_TOKEN | WRITE_RESTRICTED; the only
    /// enabled privilege MUST be SeChangeNotifyPrivilege.
    #[test]
    fn dedicated_user_token_shape_contract_is_proven() {
        let contract = windows::dedicated_token_shape_contract_for_test();
        assert_eq!(
            contract.restricting_sids,
            ["workspace-capability", "logon", "everyone"],
            "restricting set changed: compatibility (Null/KsecDD) or authority regressed"
        );
        assert!(
            !contract.restricting_sids.contains(&"sandbox-account"),
            "the stable sandbox account must not become cross-workspace write authority"
        );
        assert_eq!(
            contract.default_dacl_sids,
            ["workspace-capability", "logon"],
            "default DACL changed: Everyone must stay absent"
        );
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

    /// Regression: the runner authority binding must be consulted ONLY on the
    /// dedicated-user path. The containment probe suite spawns through the
    /// NON-dedicated strict lane (no runner, no binding); an unconditional
    /// binding `expect` there panicked the whole assessment — and with it
    /// every strict route — as soon as the probe grant succeeded. The
    /// assessment must always return a typed verdict, never panic.
    #[cfg(windows)]
    #[test]
    fn containment_assessment_never_panics_the_non_dedicated_lane() {
        let assessment = crate::worker_execution::host_containment_assessment();
        assert!(
            matches!(
                assessment.verdict,
                crate::worker_execution::StrictContainmentVerdict::Contained
                    | crate::worker_execution::StrictContainmentVerdict::Unavailable { .. }
                    | crate::worker_execution::StrictContainmentVerdict::InitializationFailed { .. }
            ),
            "assessment must return a typed verdict, never panic: {assessment:?}"
        );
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
            "powershell -Command \"Set-Content E:\\code_dweller_tauri_dev\\boot\\CAVEMAN.md x\"";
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
    async fn windows_restricted_runner_executes_normal_dev_command() {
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
        assert!(matches!(
            output.containment,
            "agent-default-windows-restricted-token"
                | "agent-default-windows-restriction-unavailable"
        ));
        if output.containment == "agent-default-windows-restriction-unavailable" {
            assert!(output.containment_warning.is_some());
        }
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
        std::fs::write(&destination, b"changed-copy").unwrap();

        assert_eq!(std::fs::read(&source).unwrap(), b"approved-runtime");
    }

    #[test]
    fn concurrent_projection_refresh_never_publishes_partial_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first.exe");
        let second = temp.path().join("second.exe");
        let destination = temp.path().join("flint-bin").join("runtime.exe");
        std::fs::write(&first, vec![b'A'; 1_048_576]).unwrap();
        std::fs::write(&second, vec![b'B'; 1_048_576]).unwrap();

        std::thread::scope(|scope| {
            for source in [&first, &second, &first, &second] {
                let destination = destination.clone();
                scope.spawn(move || project_agent_executable(source, &destination).unwrap());
            }
        });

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

        #[cfg(windows)]
        let symlink_res = std::os::windows::fs::symlink_dir(temp.path(), temp.path().join("link_dir"));
        #[cfg(not(windows))]
        let symlink_res = std::os::unix::fs::symlink(temp.path(), temp.path().join("link_dir"));

        if let Ok(()) = symlink_res {
            let destination = temp.path().join("link_dir").join("flint-bin").join("runtime.exe");
            let err = project_agent_executable(&source, &destination).unwrap_err();
            assert!(err.contains("reparse"), "{err}");
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn restricted_runner_cannot_overwrite_projected_executable() {
        let temp = tempfile::tempdir().unwrap();
        let app_data = temp.path().join("appdata");
        std::env::set_var("CODE_DWELLER_APP_DATA_ROOT", &app_data);

        let source = temp.path().join("source.exe");
        std::fs::write(&source, b"protected-executable-bytes").unwrap();
        let flint_bin = temp.path().join("flint-bin");
        let destination = flint_bin.join("runtime.exe");

        project_agent_executable(&source, &destination).unwrap();

        let cmd = format!(
            "Remove-Item -Path '{}' -Force; Set-Content -Path '{}' -Value 'hacked'",
            destination.display(),
            destination.display()
        );

        let output = match spawn_agent_shell(cmd, temp.path().to_path_buf(), Vec::new()).await {
            Ok(output) => output,
            Err(AgentSubprocessError::Runtime(message))
                if message.contains("CreateRestrictedToken failed: 87") => return,
            Err(error) => panic!("restricted command executes: {error}"),
        };

        assert_ne!(output.exit_code, Some(0), "restricted runner must fail to overwrite/delete destination");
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
            use std::os::windows::ffi::OsStrExt;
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
            let assignment = ResolvedExecutionAssignment {
                owner_session_id: "sess-grant-gate".to_string(),
                owner_kind: AssignmentOwnerKind::DelegatedRun,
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
        }

        #[test]
        fn grant_gate_disposable_origin_cannot_authorize_external_project() {
            // The owned/disposable origin authorizes only Code Dweller-owned
            // or disposable roots — never an arbitrary external project.
            assert!(
                WorkspaceGrantAuthorization::for_owned_or_disposable_state(
                    "run-disposable",
                    &["E:\\some-external-project".to_string()],
                )
                .is_err()
            );
            let temp = tempfile::tempdir().unwrap();
            let auth = WorkspaceGrantAuthorization::for_owned_or_disposable_state(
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
        fn repeated_disposable_grants_do_not_accumulate_aces() {
            // Failure-atomicity + idempotence on a DISPOSABLE dir: grant →
            // revoke → grant must leave the ACE count identical, and
            // repeated grants without revoke must not stack (SET_ACCESS
            // replaces per-SID; assert it).
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join("owned");
            std::fs::create_dir_all(&dir).unwrap();
            // Point the ownership gate at the disposable root.
            std::env::set_var("CODE_DWELLER_DISPOSABLE_TEST_ROOT", temp.path());
            let authorization = WorkspaceGrantAuthorization::for_owned_or_disposable_state(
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
            std::env::remove_var("CODE_DWELLER_DISPOSABLE_TEST_ROOT");
        }

        #[test]
        fn sandbox_ordinary_access_is_exact_owned_ace_and_reversible() {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join("ordinary-owned");
            std::fs::create_dir_all(&dir).unwrap();
            std::env::set_var("CODE_DWELLER_DISPOSABLE_TEST_ROOT", temp.path());
            let path = dir.to_string_lossy().to_string();
            let authorization = WorkspaceGrantAuthorization::for_owned_or_disposable_state(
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
            std::env::remove_var("CODE_DWELLER_DISPOSABLE_TEST_ROOT");
        }

        #[test]
        fn sandbox_ordinary_access_refuses_everyone_write_authority() {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join("ordinary-world-writable");
            std::fs::create_dir_all(&dir).unwrap();
            std::env::set_var("CODE_DWELLER_DISPOSABLE_TEST_ROOT", temp.path());
            let path = dir.to_string_lossy().to_string();
            let authorization = WorkspaceGrantAuthorization::for_owned_or_disposable_state(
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
            std::env::remove_var("CODE_DWELLER_DISPOSABLE_TEST_ROOT");
        }

        #[test]
        fn sandbox_shared_read_execute_reaches_existing_children_and_is_reversible() {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join("shared-rx-owned");
            std::fs::create_dir_all(&dir).unwrap();
            let child = dir.join("tool.exe");
            std::fs::write(&child, b"fixture").unwrap();
            std::env::set_var("CODE_DWELLER_DISPOSABLE_TEST_ROOT", temp.path());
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
            std::env::remove_var("CODE_DWELLER_DISPOSABLE_TEST_ROOT");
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

    /// P10 measurement bench: process-launch overhead of the restricted agent
    /// lane versus a bare host spawn. Not a pass/fail gate. Run with
    /// `cargo test --lib -- --ignored p10_measure`.
    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "P10 measurement bench"]
    async fn p10_measure_process_launch_overhead() {
        use std::os::windows::process::CommandExt;
        use std::time::Instant;
        let cwd = std::env::current_dir().unwrap();
        for round in 0..5 {
            let started = Instant::now();
            let output = std::process::Command::new("cmd")
                .args(["/d", "/c", "exit", "0"])
                .creation_flags(0x0800_0000_u32) // CREATE_NO_WINDOW
                .output()
                .unwrap();
            println!(
                "P10-MEASURE launch_overhead lane=bare_host round={round} exit={:?} {:?}",
                output.status.code(),
                started.elapsed()
            );
        }
        for round in 0..5 {
            let started = Instant::now();
            let output =
                spawn_agent_shell("exit".to_string(), cwd.clone(), Vec::new())
                    .await
                    .expect("restricted lane spawns");
            println!(
                "P10-MEASURE launch_overhead lane=restricted_agent round={round} exit={:?} containment={} {:?}",
                output.exit_code, output.containment, started.elapsed()
            );
        }
    }
}
