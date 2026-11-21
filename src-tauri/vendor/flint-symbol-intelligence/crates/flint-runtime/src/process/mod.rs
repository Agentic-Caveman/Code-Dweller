pub mod registry;

#[cfg(windows)]
pub use windows::run;

#[cfg(windows)]
pub(crate) use windows::disk_space_kib;
#[cfg(not(windows))]
pub(crate) use unix::disk_space_kib;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio::sync::oneshot;

#[derive(Debug, Clone)]
pub struct ProcessSpec {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    pub environment: BTreeMap<OsString, OsString>,
    pub stdin: ProcessStdin,
}

#[derive(Debug, Clone)]
pub enum ProcessStdin {
    Closed,
    Bytes(Vec<u8>),
}

#[derive(Debug)]
pub struct ProcessOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: i32,
    pub cancelled: bool,
    pub output_limit_exceeded: bool,
}

/// Spec §14.1.1 — canonical form is for deciding, not for executing.
///
/// `fs::canonicalize` returns the extended-length `\\?\` form on Windows. That form
/// is correct for identity, containment, and grant keys, and it is wrong for the
/// operating system: a child launched with it as its working directory inherits a
/// string many runtimes cannot resolve relative paths against. Critically the spawn
/// itself still *succeeds*, so the mistake never surfaces as a spawn error — it
/// surfaces as an unrelated fault inside the child (a missing file, a corrupt
/// dependency tree).
///
/// True on every non-Windows target, so callers need no `cfg`.
pub fn is_canonical_extended_length(path: &Path) -> bool {
    cfg!(windows) && path.to_string_lossy().starts_with(r"\\?\")
}

/// Convert a path to the form handed to the operating system.
///
/// Apply at the boundary — the call that launches the process, or builds an argument
/// naming a path (`git -C <dir>`) — and nowhere earlier. Converting at the source
/// would weaken identity: two spellings of one directory stop comparing equal and
/// containment silently loosens.
pub fn host_execution_form(path: &Path) -> PathBuf {
    if !cfg!(windows) {
        return path.to_path_buf();
    }
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match raw.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path.to_path_buf(),
    }
}

pub fn validate_spec(spec: &ProcessSpec) -> Result<(), flint_core::FlintError> {
    if !spec.executable.is_absolute() {
        return Err(flint_core::FlintError::new(
            flint_core::ErrorCode::InvalidPath,
            "external executable must be absolute",
        )
        .construct("executable"));
    }
    // Fail closed at the choke point every spawn implementation passes through,
    // whatever launch API it later chooses. A spec that reaches the OS carrying a
    // canonical cwd cannot be detected by the spawn's own return value.
    if is_canonical_extended_length(&spec.cwd) {
        return Err(flint_core::FlintError::new(
            flint_core::ErrorCode::InvalidPath,
            "working directory is in canonical extended-length form; convert with host_execution_form before launching",
        )
        .construct("cwd")
        .with_steer(
            flint_core::Steer::new("convert_to_host_execution_form")
                .detail("spec", "14.1.1")
                .detail("cwd", spec.cwd.to_string_lossy()),
        ));
    }
    Ok(())
}

/// A long-lived owned child with split async pipes and exactly one owner.
///
/// The child belongs to a Flint-owned containment guard for its whole life: a
/// Unix process group or a kill-on-close Windows Job Object. Dropping the
/// `OwnedProcess` terminates the owned tree; no detachable handle exists.
pub struct OwnedProcess {
    child: tokio::process::Child,
    registration: Option<registry::Registration>,
    stdin: Option<tokio::process::ChildStdin>,
    stdout: Option<tokio::process::ChildStdout>,
    stderr: Option<tokio::process::ChildStderr>,
    #[cfg(unix)]
    group: Option<ProcessGroup>,
    #[cfg(windows)]
    job: Option<Job>,
}

impl OwnedProcess {
    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    pub fn stdin_mut(&mut self) -> &mut Option<tokio::process::ChildStdin> {
        &mut self.stdin
    }

    pub fn stdout_mut(&mut self) -> &mut Option<tokio::process::ChildStdout> {
        &mut self.stdout
    }

    pub fn stderr_mut(&mut self) -> &mut Option<tokio::process::ChildStderr> {
        &mut self.stderr
    }

    /// Wait for graceful exit. Containment guards are released only after the
    /// child is reaped.
    pub async fn wait(mut self) -> Result<i32, flint_core::FlintError> {
        self.wait_mut().await
    }

    /// Wait without consuming the owner, allowing a cancelled bounded wait
    /// to be followed by forceful termination through the same guard.
    pub async fn wait_mut(&mut self) -> Result<i32, flint_core::FlintError> {
        let status = self.child.wait().await.map_err(process_io_error)?;
        self.registration = None;
        self.release_guards();
        Ok(status.code().unwrap_or(-1))
    }

    /// Forcefully terminate the owned tree (descendants included) and reap.
    pub async fn terminate(&mut self) -> Result<(), flint_core::FlintError> {
        self.signal_tree();
        self.child.wait().await.map_err(process_io_error)?;
        self.registration = None;
        self.release_guards();
        Ok(())
    }

    #[cfg(unix)]
    fn signal_tree(&mut self) {
        if let Some(group) = self.group.take() {
            let _ = group.signal(libc::SIGKILL);
        }
    }

    #[cfg(windows)]
    fn signal_tree(&mut self) {
        if let Some(job) = self.job.as_ref() {
            job.terminate();
        }
    }

    #[cfg(unix)]
    fn release_guards(&mut self) {
        self.group = None;
    }

    #[cfg(windows)]
    fn release_guards(&mut self) {
        self.job = None;
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        // Ownership invariant: drop may signal only this owned tree; the
        // platform guards below close their own kernel ownership objects.
        self.signal_tree();
    }
}

/// Spawn a long-lived owned process from a validated spec.
///
/// The environment is cleared to exactly `spec.environment` and the child is
/// placed under Flint's containment guard before any I/O can flow.
pub fn spawn_owned(spec: &ProcessSpec) -> Result<OwnedProcess, flint_core::FlintError> {
    validate_spec(spec)?;
    let mut command = tokio::process::Command::new(&spec.executable);
    command
        .args(&spec.args)
        .current_dir(&spec.cwd)
        .env_clear()
        .envs(&spec.environment)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(unix)]
    // Ownership invariant: this callback runs in the child before exec and makes that child the owner of its new process group.
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }

    let mut child = command.spawn().map_err(process_io_error)?;
    let registration = child.id().map(|pid| registry::Registration::new(
        pid,
        spec.executable.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
    ));
    #[cfg(unix)]
    let group = child.id().map(|pid| ProcessGroup(pid as i32));
    #[cfg(windows)]
    let job = Some(Job::attach(&child)?);
    Ok(OwnedProcess {
        registration,
        stdin: child.stdin.take(),
        stdout: child.stdout.take(),
        stderr: child.stderr.take(),
        child,
        #[cfg(unix)]
        group,
        #[cfg(windows)]
        job,
    })
}

#[cfg(unix)]
pub async fn run(
    spec: ProcessSpec,
    cancel: &mut oneshot::Receiver<()>,
    observed_limit: u64,
) -> Result<ProcessOutput, flint_core::FlintError> {
    let mut process = spawn_owned(&spec)?;

    if let ProcessStdin::Bytes(bytes) = &spec.stdin {
        if let Some(stdin) = process.stdin_mut().as_mut() {
            stdin.write_all(bytes).await.map_err(process_io_error)?;
        }
    }
    process.stdin = None;

    let observed = Arc::new(AtomicU64::new(0));
    let limit_exceeded = Arc::new(AtomicBool::new(false));
    let signal = process.tree_signal();
    let stdout_task = spawn_limited_reader(
        process.stdout.take(),
        observed_limit,
        observed.clone(),
        limit_exceeded.clone(),
        signal.clone(),
    );
    let stderr_task = spawn_limited_reader(
        process.stderr.take(),
        observed_limit,
        observed.clone(),
        limit_exceeded.clone(),
        signal,
    );

    let (exit_code, cancelled) = tokio::select! {
        result = process.child.wait() => (result.map_err(process_io_error)?.code().unwrap_or(-1), false),
        _ = cancel => {
            process.terminate().await?;
            (process.child.wait().await.map_err(process_io_error)?.code().unwrap_or(-1), true)
        }
    };
    // Reap descendants before waiting for pipes inherited from the parent.
    process.signal_tree();
    let stdout = stdout_task
        .await
        .map_err(process_join_error)?
        .map_err(process_io_error)?;
    let stderr = stderr_task
        .await
        .map_err(process_join_error)?
        .map_err(process_io_error)?;
    Ok(ProcessOutput {
        stdout,
        stderr,
        exit_code,
        cancelled,
        output_limit_exceeded: limit_exceeded.load(Ordering::Relaxed),
    })
}

#[cfg(unix)]
fn spawn_limited_reader<R>(
    reader: Option<R>,
    limit: u64,
    observed: Arc<AtomicU64>,
    exceeded: Arc<AtomicBool>,
    signal: TreeSignal,
) -> tokio::task::JoinHandle<std::io::Result<Vec<u8>>>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut bytes = Vec::new();
        let Some(mut reader) = reader else {
            return Ok(bytes);
        };
        let mut buffer = [0u8; 8192];
        loop {
            let read = reader.read(&mut buffer).await?;
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..read]);
            if observed
                .fetch_add(read as u64, Ordering::Relaxed)
                .saturating_add(read as u64)
                > limit
                && !exceeded.swap(true, Ordering::Relaxed)
            {
                signal.call();
            }
        }
        Ok(bytes)
    })
}

/// A cloneable callback that terminates one owned process tree. Only the
/// guards belonging to the originating `OwnedProcess` are signaled.
#[derive(Clone)]
#[cfg(unix)]
struct TreeSignal(Arc<dyn Fn() + Send + Sync>);

#[cfg(unix)]
impl TreeSignal {
    fn call(&self) {
        (self.0)();
    }
}

#[cfg(unix)]
impl OwnedProcess {
    /// Captures this process's containment guards into a shareable signal.
    fn tree_signal(&self) -> TreeSignal {
        #[cfg(unix)]
        {
            let pid = self.group.as_ref().map(|group| group.0);
            TreeSignal(Arc::new(move || {
                // Ownership invariant: the captured PID is the root of the process group created by this supervisor.
                if let Some(pid) = pid {
                    unsafe {
                        libc::kill(-pid, libc::SIGKILL);
                    }
                }
            }))
        }
        #[cfg(windows)]
        {
            let job = self.job.as_ref().map(|job| job.handle());
            TreeSignal(Arc::new(move || {
                // Ownership invariant: the captured HANDLE belongs to this supervisor's kill-on-close Job Object.
                if let Some(job) = job {
                    unsafe {
                        windows_sys::Win32::System::JobObjects::TerminateJobObject(
                            job as _,
                            1,
                        );
                    }
                }
            }))
        }
    }
}

#[cfg(unix)]
struct ProcessGroup(i32);

#[cfg(unix)]
impl ProcessGroup {
    fn signal(&self, signal: i32) -> Result<bool, flint_core::FlintError> {
        // Ownership invariant: `self.0` is the root PID of the process group created and retained by this supervisor.
        if unsafe { libc::kill(-self.0, signal) } == 0 {
            return Ok(true);
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(false);
        }
        Err(
            flint_core::FlintError::new(flint_core::ErrorCode::CleanupFailed, error.to_string())
                .construct("process_group")
                .cleanup(false),
        )
    }
}

#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        // Ownership invariant: drop may signal only the process group represented by this owned guard.
        unsafe {
            libc::kill(-self.0, libc::SIGKILL);
        }
    }
}

#[cfg(windows)]
mod windows_job;

#[cfg(windows)]
pub use windows_job::Job;

#[cfg(unix)]
fn process_io_error(error: std::io::Error) -> flint_core::FlintError {
    flint_core::FlintError::new(
        flint_core::ErrorCode::CapabilitySpawnFailed,
        error.to_string(),
    )
    .construct("external_process")
}

#[cfg(windows)]
pub(crate) fn process_io_error(error: std::io::Error) -> flint_core::FlintError {
    flint_core::FlintError::new(
        flint_core::ErrorCode::CapabilitySpawnFailed,
        error.to_string(),
    )
    .construct("external_process")
}

#[cfg(unix)]
fn process_join_error(error: tokio::task::JoinError) -> flint_core::FlintError {
    flint_core::FlintError::new(flint_core::ErrorCode::InternalError, error.to_string())
        .construct("process_output")
}

#[cfg(unix)]
pub mod unix;
#[cfg(windows)]
pub mod windows;
pub mod component_lock;

/// Raw OS local-time queries (`find -newermt`'s threshold resolution).
pub mod clock;

#[cfg(feature = "release-tools")]
pub(crate) async fn run_pinned(spec: ProcessSpec, digest: &str, timeout: std::time::Duration, observed_limit: u64) -> Result<ProcessOutput, flint_core::FlintError> {
    use flint_core::{ErrorCode, FlintError};
    let deadline = tokio::time::Instant::now() + timeout;
    crate::capability::verify_digest(&spec.executable, digest, "symbol-release-tool")?;
    if tokio::time::Instant::now() >= deadline {
        return Err(FlintError::new(ErrorCode::TimedOut, "release tool deadline expired before spawn").cleanup(true));
    }
    let (cancel, mut cancelled) = tokio::sync::oneshot::channel();
    let execution = run(spec, &mut cancelled, observed_limit);
    tokio::pin!(execution);
    let output = tokio::select! {
        result = &mut execution => result?,
        _ = tokio::time::sleep_until(deadline) => {
            let _ = cancel.send(());
            execution.await?;
            return Err(FlintError::new(ErrorCode::TimedOut, "release tool deadline expired").cleanup(true));
        }
    };
    if output.output_limit_exceeded {
        return Err(FlintError::new(ErrorCode::OutputLimitExceeded, "release tool output limit exceeded").cleanup(true));
    }
    if output.exit_code != 0 {
        return Err(FlintError::new(ErrorCode::ExecutionFailed, format!("release tool exited {}: {}", output.exit_code,
            String::from_utf8_lossy(&output.stderr))));
    }
    Ok(output)
}

#[cfg(all(test, feature = "release-tools"))]
mod release_tests {
    use super::*;

    #[tokio::test]
    async fn release_tool_drift_refuses_before_launch() {
        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("changed-executable");
        crate::filesystem::write_host_atomic(&executable, b"changed").unwrap();
        let error = run_pinned(ProcessSpec {
            executable,
            args: Vec::new(), cwd: host_execution_form(root.path()),
            environment: BTreeMap::new(), stdin: ProcessStdin::Closed,
        }, &flint_symbols::sha256_hex(b"reviewed"), std::time::Duration::from_secs(1), 1024).await.unwrap_err();
        assert_eq!(error.code, flint_core::ErrorCode::CapabilityDrift);
    }
}
