//! WS-0: the standalone host boundary.
//!
//! Flint core describes effects; the host authorizes and performs the ones
//! that touch the operating system. This module is the only place in the
//! Flint lane that may use `std::process` (spawning) and platform APIs, and
//! it must never import Code Dweller application modules — Code Dweller
//! implements [`FlintHost`] on its side of the boundary
//! (`crate::flint_host::CodeDwellerFlintHost`) and hands it in.
//!
//! [`StandaloneHost`] is the pure-std reference implementation another agent
//! system (or the oracle) can use without Code Dweller, Tauri, or CAVEMAN.

use serde::Serialize;
use super::process_tree::ProcessTreeGuard;
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Output of a host-spawned external program.
pub struct HostSpawnOutput {
    pub execution_security: Option<serde_json::Value>,
    pub exit_code: Option<i32>,
    pub native_exit_code: Option<u32>,
    pub stdout: String,
    pub stderr: String,
}

/// Advisory byte observer for a host-spawned process. The host must continue
/// draining pipes and preserve the complete `HostSpawnOutput` if the observer
/// is slow or fails.
pub trait FlintOutputSink: Send + Sync {
    fn stdout(&self, bytes: &[u8]);
    fn stderr(&self, bytes: &[u8]);
    fn command_started(&self) {}
    fn command_resumed(&self) {}
    fn command_settling(&self) {}
    fn started(&self, _pid: u32) {}
    fn root_exited(&self, _pid: u32, _exit_code: Option<i32>) {}
    fn cancelled(&self) -> bool {
        false
    }
    /// Report a sink failure when the implementation can observe one. `None`
    /// means no failure was reported; it does not claim durable persistence.
    fn failure(&self) -> Option<String> {
        None
    }
}

/// A typed capability request emitted when the model invokes a
/// registry-recognized external command that has no grant yet (§8 airlock).
/// The host decides how to surface it; Flint only describes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CapabilityRequestKind {
    New,
    Missing,
    Changed,
    Invalid,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityRequest {
    pub command: String,
    pub category: String,
    pub risk: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub winget_id: Option<String>,
    pub kind: CapabilityRequestKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved_path: Option<String>,
    pub detail: String,
}

/// One requested use of a vaulted credential: which secret, sent where, and in
/// what role. A grant covers exactly this triple, so approving a token as a
/// bearer header for one origin never lets it travel to another origin or
/// into a different header.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CredentialSpend {
    /// Normalized vault handle id (`ref-...`), never the raw value.
    pub handle: String,
    /// `scheme://host[:port]`, lowercased, default port elided.
    pub origin: String,
    /// Lowercased header name the value is placed in, or `BASIC_AUTH_ROLE`
    /// for a `-u` password.
    pub role: String,
}

/// The credential role a `curl -u` password is approved under.
pub const BASIC_AUTH_ROLE: &str = "basic-auth";

/// Session-wide read authority is unavailable, not merely denied for this
/// particular path. A recursive reader must stop instead of retrying every
/// descendant. The host still owns the actual authorization decision.
#[derive(Debug)]
pub(crate) struct ReadAuthorityUnavailable(pub(crate) String);

impl std::fmt::Display for ReadAuthorityUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ReadAuthorityUnavailable {}

/// The narrow host interface Flint core executes against.
pub trait FlintHost: Sync {
    /// Native host launches can keep ordinary child-process discovery without
    /// granting additional Flint command heads. None selects the prepared environment.
    fn native_host_environment(&self) -> Option<Vec<(String, String)>> {
        None
    }

    /// Backend-owned identity for the request that created this host, when
    /// available. Flint still creates a distinct execution identity per run.
    fn request_id(&self) -> Option<String> {
        None
    }

    /// Containment identity for a path: canonicalize existing components in
    /// OS order, resolve the nonexistent tail lexically, return a normalized
    /// comparison string (see `path_identity_standalone`).
    fn path_identity(&self, path: &Path) -> String;

    /// Filesystem-free lexical normalization of path text.
    fn normalize_path(&self, raw: &str) -> String;

    /// Separator-anchored containment over two already-normalized identities.
    fn identity_within(&self, target: &str, root: &str) -> bool;

    /// Resolve and validate an external executable from the host's effective
    /// PATH. The default is deliberately empty: a host must provide positive
    /// evidence before a New capability request can be emitted.
    fn find_executable_on_path(&self, _command: &str) -> Option<PathBuf> {
        None
    }

    /// Test/host synchronization point immediately after a filesystem object
    /// has been authorized and immediately before the caller uses its bound
    /// handle. Production hosts leave this as a no-op; it deliberately carries
    /// no pathname so it cannot become another path-based operation.
    fn after_filesystem_authorized(&self) {}

    /// Code Dweller's runtime read boundary, separate from Flint's command
    /// effect declaration. The caller supplies the already-resolved identity
    /// (and checks again against a bound handle after opening). Standalone
    /// Flint has no Code Dweller workspace grants and retains its default.
    fn authorize_runtime_read(&self, _identity: &str, _logical_path: &Path) -> std::io::Result<()> {
        Ok(())
    }

    /// Metadata observations remain within the existing runtime read authority.
    fn authorize_read_metadata(&self, identity: &str, logical_path: &Path) -> std::io::Result<()> {
        self.authorize_runtime_read(identity, logical_path)
    }

    /// Authorize a bound mutation that does not replace a whole file through
    /// `commit_write_bound` — copy destinations and both sides of rename. The
    /// core passes only already-resolved identity metadata; a host must not
    /// reopen the logical path. Standalone hosts have no workspace boundary and
    /// keep the default allow.
    fn authorize_bound_path(
        &self,
        _identity: &str,
        _logical_path: &Path,
        _operation: &str,
    ) -> std::io::Result<()> {
        Ok(())
    }

    /// Non-mutating preview of a prepared redirection's bound write.
    /// This must not consume a one-shot approval. The actual commit still
    /// enforces mutation authority and consumes its own authorization.
    fn preview_bound_write(
        &self,
        _identity: &str,
        _logical_path: &Path,
    ) -> std::io::Result<()> {
        Ok(())
    }

    /// Opt-in host-owned creation of an initially absent native redirection.
    /// Hosts that only implement reads or custom test dispatch keep the old
    /// deferred publication behavior.
    #[cfg(windows)]
    fn create_native_redirection(&self, _request: super::io::BoundNativeCreateRequest<'_, '_>) -> Result<(), super::error::FlintError> {
        Ok(())
    }

    #[cfg(windows)]
    fn cleanup_native_redirection(&self, request: super::io::BoundNativeCleanupRequest) -> Result<(), super::error::FlintError> {
        request.execute().map(|_| ())
    }

    /// Commit an intent, not a stale whole-file snapshot. Hosts acquire their
    /// mutation domain lease before executing the request. The request binds
    /// the authorized entry under its own serialization scope. The callback
    /// authorizes the bound mutation, materializes bytes, and publishes via
    /// the existing bound transaction; it may not reopen the logical path.
    fn commit_write_bound(
        &self,
        request: super::io::BoundWriteRequest<'_>,
    ) -> Result<(), super::error::FlintError> {
        request.execute(|target, intent| {
            if let Some(stamp) = intent.timestamp {
                self.authorize_bound_path(target.identity(), target.logical_path(), "write")
                    .map_err(|e| super::io::io_error("authorize timestamp", target.logical_path(), e))?;
                return if target.existed() { target.set_bound_times(stamp) }
                    else { target.create_timestamp_target(stamp) };
            }
            let bytes = intent.materialize(target)?;
            #[cfg(windows)]
            if target.is_native_placeholder() {
                return crate::tool_loop::commit_native_placeholder_bytes(target, bytes).map(|_| ())
                    .map_err(|e| super::io::io_error("native output publication", target.logical_path(), std::io::Error::other(e.to_string())));
            }
            target.replace_contents(&bytes)
                .map_err(|e| super::io::io_error("write", target.logical_path(), e))
        })
    }

    /// A linked redirection publishes one replacement object to its complete,
    /// independently admitted name set. Hosts without a durable journal must
    /// never fall back to separate ordinary writes.
    fn commit_linked_redirection(
        &self, _request: super::io::BoundLinkedWriteRequest<'_>,
    ) -> Result<(), super::error::FlintError> {
        Err(super::error::FlintError::runtime(super::error::FlintErrorCode::ExecutionFailed,
            "linked redirection requires a durable host transaction journal"))
    }

    /// A redirected source rename is a distinct two-entry transaction.
    /// Hosts without a durable journal must refuse before changing either
    /// name; never fall back to two independent commits.
    fn commit_redirected_rename(
        &self, _request: super::io::BoundRedirectRenameRequest<'_>,
    ) -> Result<(), super::error::FlintError> {
        Err(super::error::FlintError::runtime(super::error::FlintErrorCode::ExecutionFailed,
            "redirected rename requires a durable host transaction journal"))
    }

    /// Remove a non-recursive target through its verified file/parent handle.
    /// Preserve the OS error kind so Flint can carry C09's typed `IoFailure`.
    fn commit_remove_bound(
        &self,
        target: &mut super::io::FlintBoundFile,
    ) -> std::io::Result<()> {
        target.remove_bound()
    }

    /// Remove a recursive target by walking its already-bound directory handle
    /// (or descriptor-relative parent on Unix). No pathname is reopened.
    /// Preserve the OS error kind so Flint can carry C09's typed `IoFailure`.
    fn commit_remove_tree_bound(
        &self,
        target: &mut super::io::FlintBoundFile,
    ) -> std::io::Result<()> {
        target.remove_tree_bound()
    }

    /// C13 capability boundary, and the ONLY way a Flint host launches an
    /// external program. The caller supplies the immutable digest authorized by
    /// the manifest; hosts must not turn this back into a pathname-only spawn.
    /// The default fails closed. Code Dweller overrides it with suspended
    /// process creation and verifies the actual child image before resume.
    ///
    /// There is deliberately no identity-less sibling. `spawn_program` and
    /// `spawn_program_streaming` used to sit beside this and let a caller launch
    /// a pathname with no digest attached; nothing in production used them once
    /// C13 landed, and leaving them here meant a future caller could bypass the
    /// digest check simply by picking the older method. Adding one back
    /// reintroduces that bypass -- see
    /// `c13_flint_host_exposes_no_identity_less_spawn_api`.
    fn spawn_program_streaming_verified(
        &self,
        program: PathBuf,
        expected_sha256: &str,
        args: Vec<String>,
        cwd: PathBuf,
        envs: Vec<(String, String)>,
        stdin: Box<dyn Read + Send>,
        timeout: Option<Duration>,
        sink: Option<Arc<dyn FlintOutputSink>>,
        _native: &mut crate::flint::io::NativeLaunchPreparation<'_, '_>,
    ) -> Result<HostSpawnOutput, String> {
        let _ = (program, expected_sha256, args, cwd, envs, stdin, timeout, sink);
        Err("host does not implement stable capability identity spawn".to_string())
    }

    /// Legacy destination-only authorization for the `fetch` builtin.
    fn authorize_egress(&self, url: &str, url_host: &str) -> Result<(), String>;

    /// Authorize the material that is about to leave through Flint HTTP.
    /// Production hosts override this to apply the shared secret-egress DLP;
    /// the default keeps legacy loopback and host-authorization behavior.
    fn authorize_egress_request(
        &self,
        url: &str,
        url_host: &str,
        _inspectable: &str,
    ) -> Result<(), String> {
        if super::http::is_loopback_host(url_host) {
            Ok(())
        } else {
            self.authorize_egress(url, url_host)
        }
    }

    /// Resolve one vaulted credential handle for one authenticated `fetch`
    /// (F3 Tier 1 use-API). The raw value is returned only to Flint's HTTP
    /// broker, which places it in the outgoing request and nowhere else.
    ///
    /// The host owns authority: it must refuse unless the user has approved
    /// this exact handle for this exact origin in this exact role. The default
    /// refuses, so a host that has not implemented the boundary cannot spend.
    fn resolve_credential(&self, spend: &CredentialSpend) -> Result<String, String> {
        let _ = spend;
        Err("this host cannot spend vaulted credentials".to_string())
    }

    /// Deliver a typed capability request to the host's grant surface.
    fn capability_request(&self, request: &CapabilityRequest);

    /// A host-owned FAFO policy may deliberately permit freshly built bytes
    /// at an already approved absolute executable path. Never alters the
    /// saved SHA-256, and does not apply to New/Missing/Invalid capabilities.
    /// The executor must still hash and pin the actual bytes at spawn.
    fn allow_changed_approved_program(&self, _command: &str, _path: &Path) -> bool {
        false
    }
    /// The authorization decision is separate from whether CreateProcess
    /// succeeded. Report it as host evidence without asserting execution.
    fn record_changed_program_fafo_allow(
        &self, _command: &str, _path: &Path, _sha256: &str,
    ) {}

    /// An explicit FAFO deny policy can prevent use of a granted program.
    fn deny_approved_program(&self, _command: &str) -> bool {
        false
    }

    /// Total and free bytes for the volume containing `path` (`df` builtin).
    fn disk_space(&self, path: &Path) -> Result<(u64, u64), String>;

}

#[cfg(test)]
fn verify_program_digest(program: &Path, expected_sha256: &str) -> Result<(), String> {
    if expected_sha256.len() != 64
        || !expected_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(format!(
            "invalid authorized capability digest for {}",
            program.display()
        ));
    }
    let observed = sha256_digest(program)?;
    let observed = observed
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if observed != expected_sha256 {
        return Err(format!(
            "capability identity drift for {}",
            program.display()
        ));
    }
    Ok(())
}


// --- Flint child-process registry -------------------------------------------
// `ps` and `kill` are scoped to Flint's own children only. Every host spawn
// registers the child for the duration of its run; `kill` refuses any pid
// that is not (or is no longer) a registered Flint child.

#[derive(Debug, Clone)]
pub struct FlintChild {
    pub pid: u32,
    pub program: String,
    pub started_at_ms: u64,
}

static CHILDREN: Mutex<BTreeMap<u32, FlintChild>> = Mutex::new(BTreeMap::new());

/// Registration handle; dropping it removes the child from the registry.
pub struct ChildGuard(u32);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        CHILDREN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.0);
    }
}

pub fn register_child(pid: u32, program: &str) -> ChildGuard {
    let started_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0);
    CHILDREN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(
            pid,
            FlintChild {
                pid,
                program: program.to_string(),
                started_at_ms,
            },
        );
    ChildGuard(pid)
}

pub fn list_children() -> Vec<FlintChild> {
    CHILDREN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .values()
        .cloned()
        .collect()
}

/// Terminate a registered Flint child. Refuses unknown pids so `kill` can
/// never reach beyond processes Flint itself started.
pub fn kill_child(pid: u32) -> Result<(), String> {
    let registered = CHILDREN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains_key(&pid);
    if !registered {
        return Err(format!(
            "pid {pid} is not a running Flint child; kill is scoped to processes Flint started"
        ));
    }
    terminate_pid(pid)
}

fn terminate_pid(pid: u32) -> Result<(), String> {
    ProcessTreeGuard::terminate_unowned(pid)
        .map_err(|error| format!("could not terminate Flint child tree {pid}: {error}"))
}

// --- StandaloneHost ----------------------------------------------------------

/// Pure-std host: `std::process` spawning with restricted environment,
/// lexical+canonical path identity, open egress, capability requests recorded
/// for the embedder to poll. This is the implementation the differential
/// oracle and any non-Code-Dweller embedder run against; inside Code Dweller
/// it is constructed only by tests, hence the non-test dead-code waiver.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Default)]
pub struct StandaloneHost {
    requests: Mutex<Vec<CapabilityRequest>>,
    /// Test hosts can provide an isolated effective PATH without mutating the
    /// process environment. `None` means use the standalone process PATH.
    path_entries: Option<Vec<PathBuf>>,
    #[cfg(test)]
    rename_store: Option<PathBuf>,
    #[cfg(all(test, windows))]
    native_store: Mutex<Option<tempfile::TempDir>>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl StandaloneHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct a host with a private PATH search list. This is intentionally
    /// host-local so tests never race on the process-wide PATH variable.
    pub fn with_effective_path<I>(paths: I) -> Self
    where
        I: IntoIterator<Item = PathBuf>,
    {
        Self {
            requests: Mutex::new(Vec::new()),
            path_entries: Some(paths.into_iter().collect()),
            #[cfg(test)]
            rename_store: None,
            #[cfg(all(test, windows))]
            native_store: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_rename_store(store: PathBuf) -> Self {
        Self { rename_store: Some(store), ..Self::default() }
    }

    /// Capability requests emitted so far (embedder grant surface).
    pub fn drain_capability_requests(&self) -> Vec<CapabilityRequest> {
        std::mem::take(
            &mut *self
                .requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    /// PRIVATE to StandaloneHost, no longer part of the host contract.
    ///
    /// This was the trait's `spawn_program`. It is real process execution and
    /// the in-crate tests need it, but exposing it on `FlintHost` is what let a
    /// caller launch a pathname with no authorized digest. It now sits behind
    /// this host's own verified implementation, which checks the digest first.
    fn spawn_std_program(
        &self,
        program: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
        envs: Vec<(String, String)>,
        stdin: Box<dyn Read + Send>,
        timeout: Option<Duration>,
    ) -> Result<HostSpawnOutput, String> {
        use std::process::{Command, Stdio};
        if !program.is_absolute() || !program.is_file() {
            return Err("resolved executable not found".to_string());
        }
        let mut command = Command::new(&program);
        command
            .args(&args)
            // CreateProcess rejects a `\?\` working directory (WinError
            // 267); project-scoped roots are canonicalized and carry it.
            .current_dir(crate::paths::strip_windows_verbatim_prefix(cwd.clone()))
            .env_clear()
            .envs(envs)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        ProcessTreeGuard::configure_std_command(
            &mut command,
            crate::windows_spawn::no_window_creation_flags(),
        );
        let mut child = command
            .spawn()
            .map_err(|error| format!("command failed: {error}"))?;
        let process_id = child.id();
        let mut tree_guard = ProcessTreeGuard::assign_std(&child).map_err(|error| {
            let _ = ProcessTreeGuard::terminate_unowned(process_id);
            let _ = child.kill();
            let _ = child.wait();
            format!("process-tree ownership failed: {error}")
        })?;
        let _guard = register_child(child.id(), &program.to_string_lossy());
        let stdin_writer = child.stdin.take().map(|mut child_stdin| {
            std::thread::spawn(move || {
                let mut stdin = stdin;
                let _ = std::io::copy(&mut stdin, &mut child_stdin);
            })
        });
        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        let stdout_reader = std::thread::spawn(move || {
            let mut buffer = Vec::new();
            if let Some(pipe) = stdout_pipe.as_mut() {
                let _ = pipe.read_to_end(&mut buffer);
            }
            buffer
        });
        let stderr_reader = std::thread::spawn(move || {
            let mut buffer = Vec::new();
            if let Some(pipe) = stderr_pipe.as_mut() {
                let _ = pipe.read_to_end(&mut buffer);
            }
            buffer
        });
        let deadline = timeout.map(|limit| std::time::Instant::now() + limit);
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
                        tree_guard
                            .terminate_with_code(124)
                            .map_err(|error| format!("terminate process tree: {error}"))?;
                        timed_out = true;
                        break child
                            .wait()
                            .map_err(|error| format!("wait command: {error}"))?;
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(error) => return Err(format!("wait command: {error}")),
            }
        };
        if !timed_out {
            tree_guard
                .terminate()
                .map_err(|error| format!("terminate process tree: {error}"))?;
        }
        if let Some(writer) = stdin_writer {
            let _ = writer.join();
        }
        let stdout = stdout_reader
            .join()
            .map_err(|_| "stdout reader failed".to_string())?;
        let stderr = stderr_reader
            .join()
            .map_err(|_| "stderr reader failed".to_string())?;
        Ok(HostSpawnOutput {
            execution_security: None,
            exit_code: if timed_out { Some(124) } else { status.code() },
            native_exit_code: status.code().map(|code| code as u32),
            stdout: String::from_utf8_lossy(&stdout).to_string(),
            stderr: String::from_utf8_lossy(&stderr).to_string(),
        })
    }
}

#[cfg_attr(not(test), allow(dead_code))]
impl FlintHost for StandaloneHost {
    #[cfg(all(test, windows))]
    fn create_native_redirection(&self, request: super::io::BoundNativeCreateRequest<'_, '_>) -> Result<(), super::error::FlintError> {
        let mut temporary = self.native_store.lock().unwrap_or_else(|p| p.into_inner());
        let store = if let Some(store) = &self.rename_store { store.clone() } else {
            if temporary.is_none() {
                *temporary = Some(tempfile::tempdir().map_err(|e| super::error::FlintError::runtime(
                    super::error::FlintErrorCode::ExecutionFailed, e.to_string()))?);
            }
            temporary.as_ref().unwrap().path().to_path_buf()
        };
        request.execute(&store, |_| Ok(super::io::NativeRedirectionGrant { scope: None, outside: false })).map(|_| ())
    }

    #[cfg(test)]
    fn commit_linked_redirection(&self, request: super::io::BoundLinkedWriteRequest<'_>) -> Result<(), super::error::FlintError> {
        let store = self.rename_store.as_ref().ok_or_else(|| super::error::FlintError::runtime(
            super::error::FlintErrorCode::ExecutionFailed, "standalone test journal store not configured"))?;
        request.execute(|targets, intent| {
            let bytes = intent.materialize(&mut targets[0])?;
            crate::tool_loop::commit_bound_linked_redirection(store, targets, bytes)
                .map_err(|e| super::io::io_error("linked redirection", targets[0].logical_path(), std::io::Error::other(e.to_string())))
        })
    }

    #[cfg(test)]
    fn commit_redirected_rename(&self, request: super::io::BoundRedirectRenameRequest<'_>) -> Result<(), super::error::FlintError> {
        let store = self.rename_store.as_ref().ok_or_else(|| super::error::FlintError::runtime(
            super::error::FlintErrorCode::ExecutionFailed, "standalone test journal store not configured"))?;
        request.execute(|source, destination, truncate| {
            crate::tool_loop::commit_bound_redirected_rename(store, source, destination, truncate)
                .map_err(|e| super::io::io_error("redirected rename", source.logical_path(), std::io::Error::other(e.to_string())))
        })
    }

    fn path_identity(&self, path: &Path) -> String {
        path_identity_standalone(path)
    }

    fn normalize_path(&self, raw: &str) -> String {
        normalize_standalone(raw)
    }

    fn identity_within(&self, target: &str, root: &str) -> bool {
        identity_within_standalone(target, root)
    }

    fn find_executable_on_path(&self, command: &str) -> Option<PathBuf> {
        let entries = self.path_entries.clone().unwrap_or_else(|| {
            std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).collect())
                .unwrap_or_default()
        });
        find_executable_in_paths(command, &entries)
    }

    /// The source-side StandaloneHost is only used by unit tests inside Code
    /// Dweller. Keep those tests runnable without importing the restricted
    /// application subprocess lane; production Code Dweller hosts must use
    /// their own verified-spawn implementation above.
    #[cfg(test)]
    fn spawn_program_streaming_verified(
        &self,
        program: PathBuf,
        expected_sha256: &str,
        args: Vec<String>,
        cwd: PathBuf,
        envs: Vec<(String, String)>,
        stdin: Box<dyn Read + Send>,
        timeout: Option<Duration>,
        sink: Option<Arc<dyn FlintOutputSink>>,
        native: &mut crate::flint::io::NativeLaunchPreparation<'_, '_>,
    ) -> Result<HostSpawnOutput, String> {
        verify_program_digest(&program, expected_sha256)?;
        #[cfg(windows)]
        native.run(|request| self.create_native_redirection(request))?;
        #[cfg(not(windows))]
        let _ = native;
        // The removed streaming default ignored the sink and delegated to the
        // batch spawn; calling the helper directly preserves that exactly.
        let _ = sink;
        self.spawn_std_program(program, args, cwd, envs, stdin, timeout)
    }

    fn authorize_egress(&self, _url: &str, _url_host: &str) -> Result<(), String> {
        Ok(())
    }

    fn capability_request(&self, request: &CapabilityRequest) {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(request.clone());
    }

    fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> {
        disk_space_standalone(path)
    }

}

pub(crate) fn check_reparse_safe(path: &Path) -> Result<(), String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_err(|e| format!("cannot resolve current directory: {e}"))?.join(path)
    };
    // Inspect parents BEFORE their children. A metadata check of a leaf
    // follows ancestor junctions; even a missing leaf can hide a redirect.
    let ancestors: Vec<_> = absolute.ancestors().filter(|part| part.is_absolute()).collect();
    for component in ancestors.into_iter().rev() {
        match std::fs::symlink_metadata(component) {
            Ok(meta) => {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                        return Err(format!("reparse point detected on {}", component.display()));
                    }
                }
                #[cfg(not(windows))]
                if meta.file_type().is_symlink() {
                    return Err(format!("symlink detected on {}", component.display()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot verify path safety for {}: {e}", component.display())),
        }
    }
    Ok(())
}

#[allow(dead_code)]
pub(crate) fn has_reparse_point(path: &Path) -> bool {

    check_reparse_safe(path).is_err()
}


pub(crate) fn sha256_digest(path: &Path) -> Result<Vec<u8>, String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path).map_err(|e| format!("open failed: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let count = file.read(&mut buffer).map_err(|e| format!("read failed: {e}"))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hasher.finalize().to_vec())
}


// --- Standalone path identity ------------------------------------------------
// Mirrors the host application's containment primitive (Code Dweller's
// `path_safety`): canonicalize existing components in OS order, collapse the
// nonexistent tail lexically, normalize separators/case. Code Dweller's
// adapter delegates to its own `path_safety` and a drift-tripwire test
// asserts both implementations agree.

#[cfg(windows)]
const SEP: char = '\\';
#[cfg(not(windows))]
const SEP: char = '/';

#[cfg_attr(not(test), allow(dead_code))]
#[cfg(windows)]
pub fn normalize_standalone(path: &str) -> String {
    let lowered = path.replace('/', "\\").to_ascii_lowercase();
    let trimmed = lowered.trim_end_matches('\\');
    let stripped = if let Some(rest) = trimmed.strip_prefix("\\\\?\\unc\\") {
        format!("\\\\{rest}")
    } else {
        trimmed
            .strip_prefix("\\\\?\\")
            .unwrap_or(trimmed)
            .to_string()
    };
    let (root, rest) = split_windows_root(&stripped);
    let mut out: Vec<&str> = Vec::new();
    for segment in rest.split('\\') {
        match segment {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    let body = out.join("\\");
    match root {
        WindowsRoot::None => body,
        WindowsRoot::Unc(prefix) => format!("{prefix}{body}"),
        WindowsRoot::Drive(drive) => {
            if body.is_empty() {
                drive.to_string()
            } else {
                format!("{drive}\\{body}")
            }
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
#[cfg(not(windows))]
pub fn normalize_standalone(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    let body = out.join("/");
    if absolute {
        format!("/{body}")
    } else {
        body
    }
}

#[cfg_attr(not(test), allow(dead_code))]
#[cfg(windows)]
enum WindowsRoot<'a> {
    None,
    Drive(&'a str),
    Unc(&'a str),
}

#[cfg_attr(not(test), allow(dead_code))]
#[cfg(windows)]
fn split_windows_root(path: &str) -> (WindowsRoot<'_>, &str) {
    if let Some(rest) = path.strip_prefix("\\\\") {
        return (WindowsRoot::Unc("\\\\"), rest);
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = path[2..].trim_start_matches('\\');
        return (WindowsRoot::Drive(&path[..2]), rest);
    }
    (WindowsRoot::None, path)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn identity_within_standalone(target: &str, root: &str) -> bool {
    if root.is_empty() {
        return false;
    }
    target == root || target.starts_with(&format!("{root}{SEP}"))
}

#[cfg_attr(not(test), allow(dead_code))]
fn find_executable_in_paths(command: &str, entries: &[PathBuf]) -> Option<PathBuf> {
    if command.is_empty() {
        return None;
    }
    let candidate = Path::new(command);
    if candidate.is_absolute() {
        return validated_executable_candidate(candidate);
    }

    let extensions: Vec<String> = if cfg!(windows) && candidate.extension().is_none() {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
            .split(';')
            .map(|extension| extension.trim().to_ascii_lowercase())
            .filter(|extension| !extension.is_empty())
            .collect()
    } else {
        Vec::new()
    };

    for directory in entries {
        let base = directory.join(command);
        if let Some(found) = validated_executable_candidate(&base) {
            return Some(found);
        }
        if !extensions.is_empty() {
            for extension in &extensions {
                let with_extension = PathBuf::from(format!("{}{}", base.display(), extension));
                if let Some(found) = validated_executable_candidate(&with_extension) {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Whether a PATH hit is a program the platform can actually run.
///
/// "A readable regular file on PATH" is NOT that claim, and treating it as one
/// is what lets an Approved Program Request be offered for something no
/// approval could ever make runnable. On Windows executability is carried by
/// the extension (PATHEXT), so an extensionless file named `command` sitting in
/// a PATH directory is data, not a program. On Unix it is carried by the mode
/// bits.
///
/// Deliberately no stricter than PATHEXT: the bar is "the platform would
/// execute this", not "Flint prefers this shape". Narrowing it further would
/// silently drop the `.cmd`/`.bat` shims that package-manager bins rely on.
pub(crate) fn is_executable_file(path: &Path, metadata: &std::fs::Metadata) -> bool {
    if !metadata.is_file() {
        return false;
    }
    #[cfg(windows)]
    {
        let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
            return false;
        };
        let extension = extension.to_ascii_lowercase();
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
            .split(';')
            .map(|candidate| candidate.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|candidate| !candidate.is_empty())
            .any(|candidate| candidate == extension)
    }
    #[cfg(unix)]
    {
        let _ = path;
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn validated_executable_candidate(path: &Path) -> Option<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    check_reparse_safe(&absolute).ok()?;
    let metadata = std::fs::metadata(&absolute).ok()?;
    if !is_executable_file(&absolute, &metadata) {
        return None;
    }
    // Reading the complete file is intentional: the later capability grant
    // pins a SHA-256, so an unreadable PATH hit is not positive evidence.
    sha256_digest(&absolute).ok()?;
    Some(absolute)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn path_identity_standalone(path: &Path) -> String {
    #[cfg(windows)]
    let spelling = {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let wide: Vec<u16> = path.as_os_str().encode_wide()
            .map(|unit| if unit == u16::from(b'/') { u16::from(b'\\') } else { unit })
            .collect();
        PathBuf::from(OsString::from_wide(&wide))
    };
    #[cfg(windows)]
    let path = spelling.as_path();
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };

    if let Ok(canonical) = absolute.canonicalize() {
        return normalize_standalone(&canonical.to_string_lossy());
    }

    let mut resolved = PathBuf::new();
    let mut nonexistent_stack: Vec<String> = Vec::new();
    for component in absolute.components() {
        if nonexistent_stack.is_empty() {
            resolved.push(component.as_os_str());
            match resolved.canonicalize() {
                Ok(canonical) => resolved = canonical,
                Err(_) => match component {
                    std::path::Component::Normal(name) => {
                        resolved.pop();
                        nonexistent_stack.push(name.to_string_lossy().into_owned());
                    }
                    std::path::Component::ParentDir => {
                        resolved.pop();
                        nonexistent_stack.push("..".to_string());
                    }
                    _ => {}
                },
            }
        } else {
            match component {
                std::path::Component::Normal(name) => {
                    nonexistent_stack.push(name.to_string_lossy().into_owned());
                }
                std::path::Component::ParentDir => {
                    if !nonexistent_stack.is_empty() {
                        nonexistent_stack.pop();
                    } else {
                        resolved.push("..");
                        match resolved.canonicalize() {
                            Ok(canonical) => resolved = canonical,
                            Err(_) => {
                                resolved.pop();
                                nonexistent_stack.push("..".to_string());
                            }
                        }
                    }
                }
                std::path::Component::CurDir => {}
                _ => {
                    resolved = PathBuf::from(component.as_os_str());
                    nonexistent_stack.clear();
                }
            }
        }
    }

    let mut final_path = resolved;
    for segment in nonexistent_stack {
        final_path.push(segment);
    }
    normalize_standalone(&final_path.to_string_lossy())
}

#[cfg(windows)]
pub fn disk_space_standalone(path: &Path) -> Result<(u64, u64), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_to_caller = 0u64;
    let mut total = 0u64;
    let mut free = 0u64;
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free_to_caller, &mut total, &mut free) };
    if ok == 0 {
        return Err(format!("could not query disk space for {}", path.display()));
    }
    Ok((total, free_to_caller))
}

#[cfg(not(windows))]
pub fn disk_space_standalone(_path: &Path) -> Result<(u64, u64), String> {
    Err("disk-space queries are not implemented for this platform; ask the user for a granted platform tool".to_string())
}

#[cfg(test)]
mod c13_spawn_contract_tests {
    /// The FlintHost trait must expose exactly ONE way to launch an external
    /// program, and that way must carry the authorized digest.
    ///
    /// `spawn_program` and `spawn_program_streaming` used to sit beside the
    /// verified method. Nothing in production called them after C13, but a
    /// future caller could have reached for either and launched a pathname with
    /// no identity attached -- silently bypassing the digest check the manifest
    /// exists to enforce. They were removed for that reason, not to quiet a
    /// dead-code warning.
    ///
    /// This reads the trait's own source. A source check rather than a
    /// behavioural one because the property being defended is the ABSENCE of an
    /// API: no runtime test can observe a method that nobody added yet. If this
    /// fails, someone reintroduced an identity-less spawn and must justify it
    /// here rather than leave the bypass open.
    #[test]
    fn c13_flint_host_exposes_no_identity_less_spawn_api() {
        let source = include_str!("host.rs").replace("\r\n", "\n");
        let trait_start = source
            .find("pub trait FlintHost")
            .expect("FlintHost trait must exist");
        // The trait body ends at the first line that closes it at column zero.
        let trait_body = &source[trait_start..];
        let trait_end = trait_body
            .find("
}
")
            .expect("FlintHost trait must be terminated");
        let trait_body = &trait_body[..trait_end];

        let spawn_methods: Vec<&str> = trait_body
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with("fn spawn"))
            .collect();

        assert_eq!(
            spawn_methods.len(),
            1,
            "FlintHost must expose exactly one spawn method; found {spawn_methods:?}"
        );
        assert!(
            spawn_methods[0].starts_with("fn spawn_program_streaming_verified("),
            "the sole spawn method must be the identity-verified one, got {:?}",
            spawn_methods[0]
        );
    }

    /// A host that does not implement verified spawning must FAIL CLOSED, never
    /// fall back to launching the pathname unchecked.
    #[test]
    fn c13_default_host_spawn_fails_closed_without_verification() {
        use super::*;
        use std::path::PathBuf;

        struct NoSpawnHost;
        // Only the members with no default are implemented; the verified spawn
        // deliberately falls through to the trait default.
        impl FlintHost for NoSpawnHost {
            fn path_identity(&self, path: &std::path::Path) -> String {
                path.to_string_lossy().to_string()
            }
            fn normalize_path(&self, raw: &str) -> String {
                raw.to_string()
            }
            fn identity_within(&self, target: &str, root: &str) -> bool {
                target.starts_with(root)
            }
            fn authorize_egress(&self, _url: &str, _url_host: &str) -> Result<(), String> {
                Ok(())
            }
            fn capability_request(&self, _request: &CapabilityRequest) {}
            fn disk_space(&self, _path: &std::path::Path) -> Result<(u64, u64), String> {
                Err("no disk".to_string())
            }
        }

        let error = NoSpawnHost
            .spawn_program_streaming_verified(
                PathBuf::from("/bin/true"),
                "0000000000000000000000000000000000000000000000000000000000000000",
                Vec::new(),
                PathBuf::from("."),
                Vec::new(),
                Box::new(std::io::empty()),
                None,
                None,
                &mut crate::flint::io::NativeLaunchPreparation::default(),
            )
            .err()
            .expect("a host without verified spawn must refuse, not launch");
        assert!(
            error.contains("stable capability identity spawn"),
            "refusal must name the missing capability contract, got: {error}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kill_refuses_unregistered_pids() {
        let error = kill_child(u32::MAX - 7).unwrap_err();
        assert!(error.contains("not a running Flint child"));
    }

    #[test]
    fn child_registry_registers_and_clears() {
        let guard = register_child(987_654_321, "probe.exe");
        assert!(list_children().iter().any(|child| child.pid == 987_654_321));
        drop(guard);
        assert!(!list_children().iter().any(|child| child.pid == 987_654_321));
    }

    #[test]
    fn standalone_identity_collapses_traversal_on_nonexistent_tails() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("missing").join("..").join("target.txt");
        let direct = temp.path().join("target.txt");
        assert_eq!(
            path_identity_standalone(&base),
            path_identity_standalone(&direct)
        );
    }

}
