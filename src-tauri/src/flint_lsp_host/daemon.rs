//! Purpose-bound launch authority for project language servers.
//!
//! A language server is a long-lived, read-only observer of exactly one
//! project. It must not hold the ordinary source-mutation lease for its whole
//! lifetime: that lease is exclusive per workspace mutation domain, so one
//! running server would block every other language server and every source
//! write. The lane that grants the privilege is deliberately narrow.
//!
//! `crate::flint_host::spawn_approved_daemon_program_with_lifecycle` consumes an
//! [`ApprovedDaemonLaunch`] by value, and an `ApprovedDaemonLaunch` can be built
//! only from
//!
//! * an [`InstalledExecutablePin`] — the exact bytes of an executable that a
//!   verified component resolution already pinned, re-hashed at approval so
//!   drift between resolution and launch is refused, and
//! * a [`DaemonLaunchGrant`] — an owned, non-cloneable record of a real
//!   broker/operator decision for this exact session, authority and reviewed
//!   program.
//!
//! Nothing here is reachable from tool arguments, a deserialized payload, or a
//! purpose label. A synthetic fingerprint can never be upgraded into daemon
//! privilege, one approval can never authorize two processes, and a refusal
//! never falls back to the ordinary command lane or to a standalone spawn.

use crate::execution_containment::ContainmentMode;
use crate::flint_host::FlintWorkerExecutionAuthority;
use crate::worker_execution::WorkerExecutionRoute;
use flint_symbols::{SymbolError, SymbolErrorCode, SymbolProcessSpec};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

/// A pending approval is short-lived: it exists only between the broker/operator
/// decision and the launch it authorizes.
const PENDING_GRANT_TTL: Duration = Duration::from_secs(120);
/// A bounded registry: an approval that is never claimed cannot accumulate.
const MAX_PENDING_GRANTS: usize = 32;

fn denied(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::ToolsDisabled, message)
}

fn internal(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::InternalError, message)
}

fn drift(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::ComponentDrift, message)
}

fn start_failed(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::ServerStartFailed, message)
}

fn is_sha256_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The only purpose this lane serves: one project's language server, bound to
/// the exact project root it was resolved for. A server can never be pointed at
/// another tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DaemonPurpose {
    root: PathBuf,
}

impl DaemonPurpose {
    pub(crate) fn project_language_server(root: &Path) -> Result<Self, SymbolError> {
        let canonical = root
            .canonicalize()
            .map_err(|error| start_failed(format!("resolve language-server project root: {error}")))?;
        if !canonical.is_dir() {
            return Err(start_failed("language-server project root is not a directory"));
        }
        Ok(Self { root: canonical })
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }
}

/// Length-prefixed digest over ordered parts, so no two different part lists
/// can produce the same bytes.
fn digest_parts(parts: &[String]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

/// Digests of the exact arguments and environment a launch would use.
fn spec_digests(spec: &SymbolProcessSpec) -> (String, String) {
    let args = digest_parts(&spec.args);
    // Sorted so environment ordering can never change the digest.
    let mut environment: Vec<String> = spec
        .environment
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    environment.sort();
    (args, digest_parts(&environment))
}

/// The reviewed program a broker/operator decision authorized: the project root
/// it may serve, the exact executable bytes it may run, and the exact arguments
/// and environment it may run them with.
///
/// A generic interpreter digest alone is not a language-server proof: the same
/// binary can run anything. Binding the resolved spec means a decision to run
/// `rust-analyzer` cannot be replayed as `node -e <arbitrary code>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DaemonLaunchBinding {
    root: PathBuf,
    executable_sha256: String,
    args_digest: String,
    environment_digest: String,
}

impl DaemonLaunchBinding {
    /// Bind the exact backend-resolved spec that component resolution produced.
    /// The executable bytes are hashed here, so the caller cannot supply a
    /// digest that does not describe the file on disk.
    #[allow(dead_code)]
    pub(crate) fn from_verified_spec(
        root: &Path,
        spec: &SymbolProcessSpec,
    ) -> Result<Self, SymbolError> {
        let canonical = root
            .canonicalize()
            .map_err(|error| start_failed(format!("resolve reviewed project root: {error}")))?;
        if !canonical.is_dir() {
            return Err(start_failed("reviewed project root is not a directory"));
        }
        let executable = spec
            .executable
            .canonicalize()
            .map_err(|error| drift(format!("resolve reviewed server executable: {error}")))?;
        let bytes = std::fs::read(&executable)
            .map_err(|error| drift(format!("read reviewed server executable: {error}")))?;
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let executable_sha256 = format!("{:x}", hasher.finalize());
        let (args_digest, environment_digest) = spec_digests(spec);
        Ok(Self {
            root: canonical,
            executable_sha256,
            args_digest,
            environment_digest,
        })
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn executable_sha256(&self) -> &str {
        &self.executable_sha256
    }

    pub(crate) fn args_digest(&self) -> &str {
        &self.args_digest
    }

    pub(crate) fn environment_digest(&self) -> &str {
        &self.environment_digest
    }
}

/// The exact bytes of one executable that a verified component resolution
/// already pinned.
///
/// The pin map is filled by `pin_verified_executable` immediately after
/// `resolve_session` re-verified the installed tree against the active catalog
/// pin, so an entry here means "this exact file was verified as the installed
/// component entrypoint". The bytes are hashed again at approval time: a file
/// that changed between resolution and launch is component drift, never a
/// launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstalledExecutablePin {
    path: PathBuf,
    sha256: String,
}

impl InstalledExecutablePin {
    pub(crate) fn from_verified_pins(
        pins: &BTreeMap<PathBuf, String>,
        executable: &Path,
    ) -> Result<Self, SymbolError> {
        let canonical = executable
            .canonicalize()
            .map_err(|error| drift(format!("resolve installed server executable: {error}")))?;
        let sha256 = pins
            .get(&canonical)
            .or_else(|| pins.get(executable))
            .cloned()
            .ok_or_else(|| drift("server has no verified executable pin"))?;
        Self::verify(canonical, sha256)
    }

    fn verify(path: PathBuf, sha256: String) -> Result<Self, SymbolError> {
        if !is_sha256_digest(&sha256) {
            return Err(drift("installed executable pin is not a SHA-256 digest"));
        }
        let bytes = std::fs::read(&path)
            .map_err(|error| drift(format!("read installed server executable: {error}")))?;
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let actual = format!("{:x}", hasher.finalize());
        if actual != sha256 {
            return Err(drift("installed server executable changed after verification"));
        }
        Ok(Self { path, sha256 })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn sha256(&self) -> &str {
        &self.sha256
    }
}

/// Owned, non-cloneable record of a real broker/operator decision to run one
/// language server for one session.
///
/// Registered by the approval path after an Allow and claimed exactly once by
/// the supervisor. Because the value is not `Clone` and the lane consumes it by
/// value, one approval can never authorize two processes. A purpose label, a
/// tool argument, or any other synthesized value can never produce one.
#[derive(Debug)]
pub(crate) struct DaemonLaunchGrant {
    permission_fingerprint: String,
    command_fingerprint: String,
    containment: ContainmentMode,
    execution_settings_revision: Option<u32>,
    binding: DaemonLaunchBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GrantKey {
    session_id: String,
    permission_fingerprint: String,
    command_fingerprint: String,
}

struct PendingGrant {
    grant: DaemonLaunchGrant,
    registered_at: Instant,
}

static APPROVED_DAEMON_LAUNCHES: LazyLock<Mutex<HashMap<GrantKey, PendingGrant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn grant_key(session_id: &str, authority: &FlintWorkerExecutionAuthority) -> GrantKey {
    GrantKey {
        session_id: session_id.to_string(),
        permission_fingerprint: authority.permission_fingerprint.clone(),
        command_fingerprint: authority.command_fingerprint.clone(),
    }
}

fn prune_expired(pending: &mut HashMap<GrantKey, PendingGrant>) {
    let now = Instant::now();
    pending.retain(|_, entry| now.duration_since(entry.registered_at) < PENDING_GRANT_TTL);
}

/// A re-registration for the same key supersedes its own entry; a genuinely new
/// approval is admitted only while the registry has room.
fn admits_new_grant(pending_len: usize, key_present: bool) -> bool {
    key_present || pending_len < MAX_PENDING_GRANTS
}

impl DaemonLaunchGrant {
    /// Register the decision that authorizes exactly one daemon launch for this
    /// authority and reviewed program. Called only from the RUN/uncontained
    /// approval path after the broker or the operator allowed it.
    #[allow(dead_code)]
    pub(crate) fn register(
        session_id: &str,
        authority: &FlintWorkerExecutionAuthority,
        binding: &DaemonLaunchBinding,
    ) -> Result<(), SymbolError> {
        if session_id.trim().is_empty() {
            return Err(denied("daemon launch grant requires a session"));
        }
        if !is_sha256_digest(&authority.permission_fingerprint)
            || !is_sha256_digest(&authority.command_fingerprint)
        {
            return Err(denied("daemon launch grant requires broker-issued fingerprints"));
        }
        if authority.background_handle.is_some() {
            return Err(denied("a language server is not a background command"));
        }
        let key = grant_key(session_id, authority);
        let mut pending = APPROVED_DAEMON_LAUNCHES
            .lock()
            .map_err(|_| internal("daemon launch grant registry poisoned"))?;
        prune_expired(&mut pending);
        if !admits_new_grant(pending.len(), pending.contains_key(&key)) {
            return Err(denied(
                "daemon_launch_denied: too many unclaimed language-server approvals",
            ));
        }
        pending.insert(
            key,
            PendingGrant {
                grant: Self {
                    permission_fingerprint: authority.permission_fingerprint.clone(),
                    command_fingerprint: authority.command_fingerprint.clone(),
                    containment: authority.containment,
                    execution_settings_revision: authority.execution_settings_revision,
                    binding: binding.clone(),
                },
                registered_at: Instant::now(),
            },
        );
        Ok(())
    }

    /// Withdraw a pending approval that will not be used (denied, cancelled, or
    /// superseded before any launch).
    #[allow(dead_code)]
    pub(crate) fn revoke(
        session_id: &str,
        authority: &FlintWorkerExecutionAuthority,
    ) -> Result<(), SymbolError> {
        APPROVED_DAEMON_LAUNCHES
            .lock()
            .map_err(|_| internal("daemon launch grant registry poisoned"))?
            .remove(&grant_key(session_id, authority));
        Ok(())
    }

    /// Claim the registered decision for this exact authority. One-shot: the
    /// entry is removed, so a second claim is refused and an expired approval is
    /// never honored.
    pub(crate) fn claim(
        session_id: &str,
        authority: &FlintWorkerExecutionAuthority,
    ) -> Result<Self, SymbolError> {
        let mut pending = APPROVED_DAEMON_LAUNCHES
            .lock()
            .map_err(|_| internal("daemon launch grant registry poisoned"))?;
        prune_expired(&mut pending);
        pending
            .remove(&grant_key(session_id, authority))
            .map(|entry| entry.grant)
            .ok_or_else(|| {
                denied(
                    "daemon_launch_denied: no broker or operator approval for this language-server launch",
                )
            })
    }

    /// The authority the launch will carry. It is rebuilt from the grant, never
    /// taken from the caller, so the approved decision is the only source of the
    /// fingerprints and containment posture the lane executes under.
    fn authority(&self) -> FlintWorkerExecutionAuthority {
        FlintWorkerExecutionAuthority {
            execution_settings_revision: self.execution_settings_revision,
            route: WorkerExecutionRoute::LanguageServer,
            permission_fingerprint: self.permission_fingerprint.clone(),
            command_fingerprint: self.command_fingerprint.clone(),
            background_handle: None,
            containment: self.containment,
        }
    }
}

/// A language-server launch that has passed every daemon gate.
///
/// Private fields and no `Clone`: the only constructor is
/// [`ApprovedDaemonLaunch::approve`], and the lane consumes the value, so one
/// approval produces at most one process.
#[derive(Debug)]
pub(crate) struct ApprovedDaemonLaunch {
    executable: PathBuf,
    executable_sha256: String,
    args: Vec<String>,
    working_directory: PathBuf,
    environment: Vec<(String, String)>,
    authority: FlintWorkerExecutionAuthority,
}

impl ApprovedDaemonLaunch {
    pub(crate) fn approve(
        pin: &InstalledExecutablePin,
        spec: &SymbolProcessSpec,
        purpose: &DaemonPurpose,
        grant: DaemonLaunchGrant,
    ) -> Result<Self, SymbolError> {
        let executable = spec
            .executable
            .canonicalize()
            .map_err(|error| drift(format!("resolve installed server executable: {error}")))?;
        if executable != pin.path() {
            return Err(drift("language server is not the verified installed executable"));
        }
        // The reviewed decision names the exact program, arguments, environment
        // and tree. A different invocation of the same binary is a different
        // program and is refused.
        if pin.sha256() != grant.binding.executable_sha256() {
            return Err(denied(
                "daemon_launch_denied: server executable is not the reviewed program",
            ));
        }
        let (args_digest, environment_digest) = spec_digests(spec);
        if args_digest != grant.binding.args_digest()
            || environment_digest != grant.binding.environment_digest()
        {
            return Err(denied(
                "daemon_launch_denied: server arguments or environment are not the reviewed invocation",
            ));
        }
        if purpose.root() != grant.binding.root() {
            return Err(denied(
                "daemon_launch_denied: project root is not the reviewed project",
            ));
        }
        // A model-writable project file can never become a daemon.
        if executable.starts_with(purpose.root()) {
            return Err(denied(
                "daemon_launch_denied: a language server may not be a project file",
            ));
        }
        let working_directory = spec
            .working_directory
            .canonicalize()
            .map_err(|error| start_failed(format!("resolve language-server working directory: {error}")))?;
        if working_directory != *purpose.root() {
            return Err(denied(
                "daemon_launch_denied: language server working directory is not the approved project root",
            ));
        }
        Ok(Self {
            executable,
            executable_sha256: pin.sha256.clone(),
            args: spec.args.clone(),
            working_directory,
            environment: spec
                .environment
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            authority: grant.authority(),
        })
    }

    pub(crate) fn executable(&self) -> &Path {
        &self.executable
    }

    pub(crate) fn executable_sha256(&self) -> &str {
        &self.executable_sha256
    }

    pub(crate) fn args(&self) -> &[String] {
        &self.args
    }

    pub(crate) fn working_directory(&self) -> &Path {
        &self.working_directory
    }

    pub(crate) fn environment(&self) -> &[(String, String)] {
        &self.environment
    }

    pub(crate) fn authority(&self) -> &FlintWorkerExecutionAuthority {
        &self.authority
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn authority(permission: &str, command: &str) -> FlintWorkerExecutionAuthority {
        FlintWorkerExecutionAuthority {
            execution_settings_revision: Some(7),
            route: WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: permission.repeat(64),
            command_fingerprint: command.repeat(64),
            background_handle: None,
            containment: ContainmentMode::Host,
        }
    }

    fn spec(executable: &Path, working_directory: &Path) -> SymbolProcessSpec {
        SymbolProcessSpec {
            executable: executable.to_path_buf(),
            args: vec!["--stdio".to_string()],
            working_directory: working_directory.to_path_buf(),
            environment: BTreeMap::new(),
        }
    }

    fn digest_of(executable: &Path) -> String {
        let bytes = std::fs::read(executable).unwrap();
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        format!("{:x}", hasher.finalize())
    }

    fn pinned(executable: &Path) -> InstalledExecutablePin {
        InstalledExecutablePin::verify(executable.canonicalize().unwrap(), digest_of(executable)).unwrap()
    }

    fn binding(root: &Path, executable: &Path) -> DaemonLaunchBinding {
        DaemonLaunchBinding::from_verified_spec(root, &spec(executable, root)).unwrap()
    }

    /// One disposable project root plus one disposable executable outside it.
    fn fixture(label: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(format!("project-{label}"));
        std::fs::create_dir_all(&root).unwrap();
        let executable = temp.path().join(format!("server-{label}.exe"));
        std::fs::write(&executable, format!("server-{label}")).unwrap();
        (temp, root, executable)
    }

    #[test]
    fn a_synthetic_purpose_authority_is_denied() {
        let synthetic = authority("a", "b");
        let error = DaemonLaunchGrant::claim("sess-lsp-synthetic", &synthetic).unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ToolsDisabled);
        assert!(error.message.contains("daemon_launch_denied"), "{}", error.message);
    }

    #[test]
    fn one_approval_authorizes_exactly_one_launch() {
        let (_temp, root, executable) = fixture("one");
        let approved = authority("c", "d");
        DaemonLaunchGrant::register("sess-lsp-one", &approved, &binding(&root, &executable)).unwrap();
        assert!(DaemonLaunchGrant::claim("sess-lsp-one", &approved).is_ok());
        let error = DaemonLaunchGrant::claim("sess-lsp-one", &approved).unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ToolsDisabled);
    }

    #[test]
    fn a_grant_is_bound_to_its_exact_authority_and_session() {
        let (_temp, root, executable) = fixture("binding");
        let approved = authority("e", "f");
        DaemonLaunchGrant::register("sess-lsp-binding", &approved, &binding(&root, &executable)).unwrap();
        assert!(DaemonLaunchGrant::claim("sess-other", &approved).is_err());
        assert!(DaemonLaunchGrant::claim("sess-lsp-binding", &authority("e", "9")).is_err());
        assert!(DaemonLaunchGrant::claim("sess-lsp-binding", &approved).is_ok());
    }

    #[test]
    fn a_revoked_approval_can_never_be_claimed() {
        let (_temp, root, executable) = fixture("revoke");
        let approved = authority("1", "2");
        DaemonLaunchGrant::register("sess-lsp-revoke", &approved, &binding(&root, &executable)).unwrap();
        DaemonLaunchGrant::revoke("sess-lsp-revoke", &approved).unwrap();
        assert!(DaemonLaunchGrant::claim("sess-lsp-revoke", &approved).is_err());
    }

    #[test]
    fn unclaimed_approvals_are_bounded() {
        assert!(admits_new_grant(0, false));
        assert!(admits_new_grant(MAX_PENDING_GRANTS - 1, false));
        assert!(!admits_new_grant(MAX_PENDING_GRANTS, false));
        // A re-registration supersedes its own entry and is always admitted.
        assert!(admits_new_grant(MAX_PENDING_GRANTS, true));
    }

    #[test]
    fn a_grant_requires_broker_issued_fingerprints() {
        let (_temp, root, executable) = fixture("fingerprints");
        let mut synthetic = authority("a", "b");
        synthetic.permission_fingerprint = "project-lsp-permission".to_string();
        assert!(DaemonLaunchGrant::register(
            "sess-lsp-fingerprints",
            &synthetic,
            &binding(&root, &executable)
        )
        .is_err());
    }

    #[test]
    fn a_grant_refuses_a_background_handle() {
        let (_temp, root, executable) = fixture("background");
        let mut background = authority("a", "b");
        background.background_handle = Some("bg-1".to_string());
        assert!(DaemonLaunchGrant::register(
            "sess-lsp-background",
            &background,
            &binding(&root, &executable)
        )
        .is_err());
    }

    #[test]
    fn a_binding_hashes_the_executable_bytes_itself() {
        let (_temp, root, executable) = fixture("digest");
        let binding =
            DaemonLaunchBinding::from_verified_spec(&root, &spec(&executable, &root)).unwrap();
        assert_eq!(binding.executable_sha256(), digest_of(&executable));
        assert_eq!(binding.root(), root.canonicalize().unwrap().as_path());
    }

    #[test]
    fn a_binding_refuses_a_missing_executable() {
        let (_temp, root, _executable) = fixture("missing");
        let missing = root.join("absent.exe");
        assert!(DaemonLaunchBinding::from_verified_spec(&root, &spec(&missing, &root)).is_err());
    }

    #[test]
    fn approval_refuses_arguments_the_decision_did_not_review() {
        let (_temp, root, executable) = fixture("args");
        let purpose = DaemonPurpose::project_language_server(&root).unwrap();
        let pin = pinned(&executable);
        let approved = authority("a", "b");
        DaemonLaunchGrant::register("sess-lsp-args", &approved, &binding(&root, &executable)).unwrap();
        let grant = DaemonLaunchGrant::claim("sess-lsp-args", &approved).unwrap();
        let mut other = spec(&executable, &root);
        other.args = vec!["-e".to_string(), "process.exit(0)".to_string()];
        let error = ApprovedDaemonLaunch::approve(&pin, &other, &purpose, grant).unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ToolsDisabled);
        assert!(
            error.message.contains("not the reviewed invocation"),
            "{}",
            error.message
        );
    }

    #[test]
    fn approval_refuses_an_environment_the_decision_did_not_review() {
        let (_temp, root, executable) = fixture("env");
        let purpose = DaemonPurpose::project_language_server(&root).unwrap();
        let pin = pinned(&executable);
        let approved = authority("a", "b");
        DaemonLaunchGrant::register("sess-lsp-env", &approved, &binding(&root, &executable)).unwrap();
        let grant = DaemonLaunchGrant::claim("sess-lsp-env", &approved).unwrap();
        let mut other = spec(&executable, &root);
        other
            .environment
            .insert("NODE_OPTIONS".to_string(), "--require ./evil.js".to_string());
        let error = ApprovedDaemonLaunch::approve(&pin, &other, &purpose, grant).unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ToolsDisabled);
        assert!(
            error.message.contains("not the reviewed invocation"),
            "{}",
            error.message
        );
    }

    #[test]
    fn an_unpinned_executable_is_component_drift() {
        let (_temp, _root, executable) = fixture("unpinned");
        let error =
            InstalledExecutablePin::from_verified_pins(&BTreeMap::new(), &executable).unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
    }

    #[test]
    fn a_pin_refuses_bytes_that_changed_after_verification() {
        let (_temp, _root, executable) = fixture("drift");
        let pin = pinned(&executable);
        std::fs::write(&executable, b"tampered").unwrap();
        let error = InstalledExecutablePin::verify(pin.path.clone(), pin.sha256.clone()).unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
        assert!(error.message.contains("changed after verification"));
    }

    #[test]
    fn a_pin_must_be_a_sha256_digest() {
        let (_temp, _root, executable) = fixture("not-a-digest");
        let error =
            InstalledExecutablePin::verify(executable.canonicalize().unwrap(), "not-a-digest".into())
                .unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
    }

    #[test]
    fn approval_refuses_an_executable_inside_the_project() {
        let (_temp, root, _unused) = fixture("inside");
        let executable = root.join("server.exe");
        std::fs::write(&executable, b"server").unwrap();
        let purpose = DaemonPurpose::project_language_server(&root).unwrap();
        let pin = pinned(&executable);
        let approved = authority("a", "b");
        DaemonLaunchGrant::register("sess-lsp-inside", &approved, &binding(&root, &executable)).unwrap();
        let grant = DaemonLaunchGrant::claim("sess-lsp-inside", &approved).unwrap();
        let error =
            ApprovedDaemonLaunch::approve(&pin, &spec(&executable, &root), &purpose, grant).unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ToolsDisabled);
        assert!(error.message.contains("may not be a project file"), "{}", error.message);
    }

    #[test]
    fn approval_refuses_a_foreign_working_directory() {
        let (temp, root, executable) = fixture("foreign-cwd");
        let other = temp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        let purpose = DaemonPurpose::project_language_server(&root).unwrap();
        let pin = pinned(&executable);
        let approved = authority("a", "b");
        DaemonLaunchGrant::register("sess-lsp-foreign-cwd", &approved, &binding(&root, &executable))
            .unwrap();
        let grant = DaemonLaunchGrant::claim("sess-lsp-foreign-cwd", &approved).unwrap();
        let error =
            ApprovedDaemonLaunch::approve(&pin, &spec(&executable, &other), &purpose, grant).unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ToolsDisabled);
        assert!(error.message.contains("not the approved project root"), "{}", error.message);
    }

    #[test]
    fn approval_refuses_a_program_the_decision_did_not_review() {
        let (temp, root, reviewed) = fixture("program");
        let other = temp.path().join("other.exe");
        std::fs::write(&other, b"other").unwrap();
        let purpose = DaemonPurpose::project_language_server(&root).unwrap();
        let pin = pinned(&other);
        let approved = authority("a", "b");
        DaemonLaunchGrant::register("sess-lsp-program", &approved, &binding(&root, &reviewed)).unwrap();
        let grant = DaemonLaunchGrant::claim("sess-lsp-program", &approved).unwrap();
        let error =
            ApprovedDaemonLaunch::approve(&pin, &spec(&other, &root), &purpose, grant).unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ToolsDisabled);
        assert!(error.message.contains("not the reviewed program"), "{}", error.message);
    }

    #[test]
    fn approval_refuses_a_project_the_decision_did_not_review() {
        let (temp, reviewed, executable) = fixture("project");
        let other = temp.path().join("other-project");
        std::fs::create_dir_all(&other).unwrap();
        let purpose = DaemonPurpose::project_language_server(&other).unwrap();
        let pin = pinned(&executable);
        let approved = authority("a", "b");
        DaemonLaunchGrant::register("sess-lsp-project", &approved, &binding(&reviewed, &executable))
            .unwrap();
        let grant = DaemonLaunchGrant::claim("sess-lsp-project", &approved).unwrap();
        let error =
            ApprovedDaemonLaunch::approve(&pin, &spec(&executable, &other), &purpose, grant).unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ToolsDisabled);
        assert!(error.message.contains("not the reviewed project"), "{}", error.message);
    }

    #[test]
    fn approval_carries_the_grant_authority_not_the_caller_authority() {
        let (_temp, root, executable) = fixture("carries");
        let purpose = DaemonPurpose::project_language_server(&root).unwrap();
        let pin = pinned(&executable);
        let approved = authority("1", "2");
        DaemonLaunchGrant::register("sess-lsp-carries", &approved, &binding(&root, &executable)).unwrap();
        let grant = DaemonLaunchGrant::claim("sess-lsp-carries", &approved).unwrap();
        assert_eq!(grant.binding.executable_sha256(), pin.sha256());
        let launch =
            ApprovedDaemonLaunch::approve(&pin, &spec(&executable, &root), &purpose, grant).unwrap();
        assert_eq!(launch.authority().permission_fingerprint, approved.permission_fingerprint);
        assert_eq!(launch.authority().command_fingerprint, approved.command_fingerprint);
        assert_eq!(launch.authority().route, WorkerExecutionRoute::LanguageServer);
        assert_eq!(launch.authority().containment, approved.containment);
        assert_eq!(launch.executable_sha256(), pin.sha256());
        assert_eq!(launch.working_directory(), root.canonicalize().unwrap().as_path());
    }
}
