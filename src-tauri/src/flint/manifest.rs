use super::{
    compatibility,
    error::{FlintError, FlintErrorCode},
    host::{CapabilityRequest, CapabilityRequestKind, FlintHost},
    io::{EffectKind, FlintIo},
    preference, registry, steer,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, env, path::{Path, PathBuf}, sync::Mutex};

/// Serializes the sanitized-`PATH` shim refresh.
///
/// The refresh rewrites Flint-owned shim files in place. Pipeline stages
/// dispatch concurrently, so two stages could otherwise replace the same shim
/// path at the same moment; the identity-bound write authorization then
/// refuses whichever replacement sees its authorized identity invalidated by
/// the sibling's replace ("undeclared Write effect"), failing one branch's
/// nested work for no semantic reason. The refresh is idempotent, so mutual
/// exclusion is all that is needed.
static SHIM_REFRESH_LOCK: Mutex<()> = Mutex::new(());

pub(crate) const INITIAL_CAPABILITIES: &[&str] = &[
    "git", "cargo", "rustc", "bun", "node", "python", "python3", "rg",
];

#[derive(Debug, Clone)]
pub struct CapabilityManifest {
    pub version: u32,
    pub commands: BTreeMap<String, Capability>,
    /// WS-D: user "deny always" decisions, persisted with the user's reason so
    /// the denial can teach it back.
    pub denied: BTreeMap<String, DeniedCapability>,
    config_dir: PathBuf,
    pub(crate) invalid_commands: BTreeMap<String, InvalidCapability>,
    /// C15: the trusted preference context for this execution.
    ///
    /// It lives on the PER-EXECUTION manifest on purpose. A manifest is loaded
    /// afresh for each `preflight`, and it is constructed by the runtime rather
    /// than parsed from a payload, so the value is unforgeable. Storing it here
    /// also means every actual external-command resolution — direct, pipeline,
    /// list, substitution, an expanded command head, `xargs`, `env`/`timeout` —
    /// reads the same trusted context without each call site having to thread
    /// it, so trusted intent cannot be lost after preflight.
    preferences: preference::PreferenceContext,
}

#[derive(Debug, Clone)]
pub(crate) struct InvalidCapability {
    pub raw: Value,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CapabilityHealth {
    Ready,
    Missing,
    Changed,
    Invalid,
}

impl CapabilityHealth {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Missing => "missing",
            Self::Changed => "changed",
            Self::Invalid => "invalid",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CapabilityHealthReport {
    pub health: CapabilityHealth,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capability {
    pub executable: PathBuf,
    #[serde(default = "default_encoding")]
    pub argument_encoding: String,
    /// SHA-256 of the exact executable bytes authorized by the grant. The
    /// pathname alone is not a stable capability identity: it can be replaced
    /// after resolution and before process creation. Legacy manifests may omit
    /// this field; they remain readable, but resolving that capability fails
    /// closed and requires a fresh grant rather than silently trusting a
    /// digest captured after the fact.
    #[serde(default)]
    pub sha256: String,
    /// Airlock provenance: how this grant entered the manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<CapabilityProvenance>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityProvenance {
    /// `bootstrap`, `path-grant`, or `winget-grant`.
    pub method: String,
    pub granted_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeniedCapability {
    pub reason: String,
    pub denied_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityManifestWire {
    version: u32,
    commands: BTreeMap<String, Value>,
    #[serde(default)]
    denied: BTreeMap<String, DeniedCapability>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityManifestPersist<'a> {
    version: u32,
    commands: BTreeMap<String, Value>,
    denied: &'a BTreeMap<String, DeniedCapability>,
}

fn default_encoding() -> String {
    "windows-native".to_string()
}

fn digest_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn path_scoped_capability_alias(base: &str, identity: &str) -> String {
    const PREFIX_BYTES: usize = 31;
    let prefix = &base[..base.len().min(PREFIX_BYTES)];
    let identity_hash = digest_hex(&Sha256::digest(identity.as_bytes()));
    format!("{prefix}-{}", &identity_hash[..32])
}

fn digest_for_path(path: &Path) -> Result<String, FlintError> {
    super::host::sha256_digest(path)
        .map(|digest| digest_hex(&digest))
        .map_err(|error| {
            FlintError::runtime(
                FlintErrorCode::CapabilityDenied,
                format!("could not verify capability executable {}: {error}", path.display()),
            )
        })
}

fn capture_capability_digest(path: &Path) -> Result<String, FlintError> {
    digest_for_path(path)
}

/// Validate exactly the properties a grant will rely on without persisting
/// anything. First-run discovery uses this so WindowsApps execution aliases
/// (and any other PATH entry Flint cannot safely open/hash) are reported as
/// unavailable instead of being staged as an approval that can never commit.
#[allow(clippy::result_large_err)]
pub(crate) fn validate_grant_target(
    executable: &Path,
    io: &FlintIo<'_>,
) -> Result<String, FlintError> {
    if !executable.is_absolute() {
        return Err(FlintError::runtime(
            FlintErrorCode::CapabilityDenied,
            "capability grants must pin an absolute executable path",
        ));
    }

    io.authorize_path(EffectKind::Read, executable);
    if !io.exists(executable)? {
        return Err(FlintError::runtime(
            FlintErrorCode::CapabilityDenied,
            format!("grant target does not exist or cannot be opened safely: {}", executable.display()),
        ));
    }
    capture_capability_digest(executable)
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn manifest_path(config_dir: &Path) -> PathBuf {
    config_dir.join("flint-capabilities.json")
}

fn capability_request(
    command: &str,
    kind: CapabilityRequestKind,
    approved_path: Option<&Path>,
    detail: String,
) -> CapabilityRequest {
    let known = registry::lookup(command);
    CapabilityRequest {
        command: command.to_string(),
        category: known
            .map(|entry| entry.category.to_string())
            .unwrap_or_else(|| "other".to_string()),
        risk: known
            .map(|entry| entry.risk.as_str().to_string())
            .unwrap_or_else(|| "process_execution".to_string()),
        winget_id: known
            .and_then(|entry| entry.winget_id)
            .filter(|id| !id.trim().is_empty())
            .map(str::to_string),
        kind,
        approved_path: approved_path.map(|path| path.to_string_lossy().to_string()),
        detail,
    }
}

/// Construct a New request only when the request carries positive evidence:
/// either an absolute validated PATH result or real registry acquisition
/// metadata. Callers must not bypass this constructor for New requests.
fn new_capability_request(
    command: &str,
    approved_path: Option<&Path>,
    detail: String,
) -> Option<CapabilityRequest> {
    // The constructor is the final safety boundary: shell builtins and
    // recognized-but-unsupported shell forms can never become New requests,
    // even if a direct caller bypasses normal executor dispatch.
    if super::builtins::is_builtin(command) || compatibility::classify(command).is_some() {
        return None;
    }
    let has_path_evidence = approved_path.map(Path::is_absolute).unwrap_or(false);
    let has_acquisition_metadata = registry::lookup(command)
        .and_then(|entry| entry.winget_id)
        .map(|id| !id.trim().is_empty())
        .unwrap_or(false);
    (has_path_evidence || has_acquisition_metadata)
        .then(|| capability_request(command, CapabilityRequestKind::New, approved_path, detail))
}

/// FLINT-ENV-001: the single source of truth for what crosses into a child
/// process, so the policy can be reported to an agent rather than only
/// enforced against it. A variable that is absent because it was filtered
/// looks exactly like one the machine does not have, and that ambiguity cost
/// two sessions a long hunt for an LLVM that was installed the whole time.
pub(crate) const ENVIRONMENT_ALLOWLIST: &[&str] = &[
            "SystemRoot", "WINDIR", "TEMP", "TMP", "USERPROFILE", "HOME", "APPDATA",
            "LOCALAPPDATA", "LANG", "LC_ALL", "TERM",
            // Windows toolchain discovery. rustc/cc locate MSVC through
            // vswhere/COM starting from these standard variables — without
            // them every `cargo build` dies with `link.exe not found` even on
            // a machine with Build Tools installed. They are machine-neutral
            // (present on every Windows install) and carry no user secrets.
            "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData",
            "CommonProgramFiles", "CommonProgramFiles(x86)", "CommonProgramW6432",
            "SystemDrive", "COMSPEC", "PATHEXT",
            "PROCESSOR_ARCHITECTURE", "NUMBER_OF_PROCESSORS",
            // Toolchain homes and an already-configured MSVC environment (a
            // VS developer shell) pass through when the host process has them.
            "CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN",
            "VSINSTALLDIR", "VCINSTALLDIR", "VCToolsInstallDir",
            "WindowsSdkDir", "WindowsSDKVersion", "WindowsSdkVerBinPath",
            "LIB", "INCLUDE", "LIBPATH",
            // Native-dependency build inputs. A `-sys` crate's build.rs locates
            // its toolchain through these; without them the build fails inside
            // a dependency with an error that reads as a broken machine.
            // `LIBCLANG_PATH` is the one that cost two sessions: bindgen
            // panics without it, and PATH is replaced below, so its fallback
            // search finds nothing either. Since the move to the first-party
            // `sherpa-onnx` bindings (which ship pre-generated bindings), the
            // only crate still reaching for bindgen is `coreaudio-sys`, so on
            // Windows this variable is now belt-and-braces rather than load-
            // bearing. It stays because macOS builds still need it.
            //
            // Admission rule for anything added here: the variable must name a
            // toolchain location or build switch, never a credential, endpoint,
            // or per-user identity. Prefer adding the specific variable a build
            // script declares in `cargo:rerun-if-env-changed` over guessing at
            // a family.
            "LIBCLANG_PATH", "CC", "CXX", "AR",
            "CMAKE", "CMAKE_GENERATOR", "CMAKE_TOOLCHAIN_FILE", "CMAKE_BUILD_PARALLEL_LEVEL",
            "SHERPA_ONNX_ARCHIVE_DIR", "SHERPA_ONNX_LIB_DIR",
        ];

impl CapabilityManifest {
    pub fn load(config_dir: &Path, io: &FlintIo<'_>) -> Result<Self, FlintError> {
        let path = manifest_path(config_dir);
        io.authorize_path(EffectKind::Read, &path);
        if !io.exists(&path)? {
            return Ok(Self::empty(config_dir));
        }

        let body = io.read_physical_to_string(&path)?;
        let wire = serde_json::from_str::<CapabilityManifestWire>(&body).map_err(|error| {
            FlintError::runtime(
                FlintErrorCode::CapabilityDenied,
                format!("invalid Flint capability manifest: {error}"),
            )
        })?;
        if wire.version != 1 {
            return Err(FlintError::runtime(
                FlintErrorCode::CapabilityDenied,
                format!("unsupported Flint capability manifest version: {}", wire.version),
            ));
        }

        let mut commands = BTreeMap::new();
        let mut invalid_commands = BTreeMap::new();
        for (command, raw) in wire.commands {
            match serde_json::from_value::<Capability>(raw.clone()) {
                Ok(capability) => {
                    commands.insert(command, capability);
                }
                Err(error) => {
                    invalid_commands.insert(
                        command,
                        InvalidCapability {
                            raw,
                            detail: format!("invalid capability entry: {error}"),
                        },
                    );
                }
            }
        }

        Ok(Self {
            version: wire.version,
            commands,
            denied: wire.denied,
            config_dir: config_dir.to_path_buf(),
            invalid_commands,
            preferences: preference::PreferenceContext::none(),
        })
    }

    pub fn initialize(
        config_dir: &Path,
        approvals: &[(String, PathBuf, String)],
        io: &FlintIo<'_>,
    ) -> Result<Self, FlintError> {
        let mut manifest = Self::load(config_dir, io)?;
        for (command, executable, method) in approvals {
            manifest.insert_grant(command, executable.clone(), method, io)?;
        }
        manifest.persist(io)?;
        Ok(manifest)
    }

    fn empty(config_dir: &Path) -> Self {
        Self {
            version: 1,
            commands: BTreeMap::new(),
            denied: BTreeMap::new(),
            config_dir: config_dir.to_path_buf(),
            invalid_commands: BTreeMap::new(),
            preferences: preference::PreferenceContext::none(),
        }
    }

    /// C15: attach the trusted preference context for this execution.
    pub(crate) fn with_preferences(mut self, preferences: preference::PreferenceContext) -> Self {
        self.preferences = preferences;
        self
    }

    pub fn health(
        &self,
        command: &str,
        host: &dyn FlintHost,
    ) -> Option<CapabilityHealthReport> {
        if let Some(invalid) = self.invalid_commands.get(command) {
            return Some(CapabilityHealthReport {
                health: CapabilityHealth::Invalid,
                detail: invalid.detail.clone(),
            });
        }
        self.commands
            .get(command)
            .map(|capability| self.health_for(command, capability, host))
    }

    fn health_for(
        &self,
        command: &str,
        capability: &Capability,
        host: &dyn FlintHost,
    ) -> CapabilityHealthReport {
        if let Err(error) = validate_capability_name(command) {
            return CapabilityHealthReport {
                health: CapabilityHealth::Invalid,
                detail: error.message,
            };
        }
        if self.has_case_collision(command) {
            return CapabilityHealthReport {
                health: CapabilityHealth::Invalid,
                detail: format!("case-insensitive capability collision for {command:?}"),
            };
        }
        if !capability.executable.is_absolute() {
            return CapabilityHealthReport {
                health: CapabilityHealth::Invalid,
                detail: "approved executable path is not absolute".to_string(),
            };
        }
        if !valid_digest(&capability.sha256) {
            let detail = if capability.sha256.trim().is_empty() {
                format!(
                    "approved capability '{command}' predates executable fingerprinting; re-authorize it once to pin the current executable identity"
                )
            } else {
                format!("approved capability '{command}' has an invalid executable fingerprint")
            };
            return CapabilityHealthReport {
                health: CapabilityHealth::Invalid,
                detail,
            };
        }
        let io = FlintIo::new(host);
        // Capability health is a brokered read of the exact path the user
        // approved. A fresh FlintIo has no declared effects, so declare that
        // narrow read before asking it for metadata; otherwise every healthy
        // capability is misreported as missing via IoDenied.
        io.authorize_path(EffectKind::Read, &capability.executable);
        match io.metadata(&capability.executable) {
            Ok(metadata) if !metadata.is_file() => {
                return CapabilityHealthReport {
                    health: CapabilityHealth::Invalid,
                    detail: format!(
                        "approved executable is not a file: {}",
                        capability.executable.display()
                    ),
                };
            }
            Ok(_) => {}
            Err(error) => {
                return CapabilityHealthReport {
                    health: CapabilityHealth::Missing,
                    detail: format!(
                        "approved executable is unavailable at {}: {error}",
                        capability.executable.display()
                    ),
                };
            }
        }
        match digest_for_path(&capability.executable) {
            Ok(observed) if observed == capability.sha256 => CapabilityHealthReport {
                health: CapabilityHealth::Ready,
                detail: "approved executable identity matches".to_string(),
            },
            Ok(_) => CapabilityHealthReport {
                health: CapabilityHealth::Changed,
                detail: format!(
                    "approved executable has changed at {}",
                    capability.executable.display()
                ),
            },
            Err(error) => CapabilityHealthReport {
                health: CapabilityHealth::Missing,
                detail: error.message,
            },
        }
    }

    fn has_case_collision(&self, command: &str) -> bool {
        self.commands
            .keys()
            .chain(self.invalid_commands.keys())
            .any(|existing| existing != command && existing.eq_ignore_ascii_case(command))
    }

    /// The pinned executable for a manifested command, if any (for `which`).
    pub fn executable_for(&self, command: &str, host: &dyn FlintHost) -> Option<&PathBuf> {
        let capability = self.commands.get(command)?;
        (self.health_for(command, capability, host).health == CapabilityHealth::Ready)
            .then_some(&capability.executable)
    }

    /// WS-C + WS-D: resolve an external command, or produce a denial that
    /// teaches. Every branch out of here carries a steer (I1/I2) — after this
    /// build no denial is an unexplained dead end.
    ///
    /// The trusted preference context travels on this per-execution manifest, so
    /// this one method carries it to every actual resolution — including a
    /// command head that only becomes known at execution time.
    pub fn resolve(&self, command: &str, host: &dyn FlintHost) -> Result<&Capability, FlintError> {
        let command = super::canonical_executable_name(command);
        let command = command.as_str();
        // Command heads that are recognized shell syntax must never be
        // interpreted as external programs, regardless of manifest contents or
        // PATH state. Parser-level checks cover the first command; this resolver
        // check covers later pipeline/&&/|| positions and direct callers.
        if let Some(error) = compatibility::refusal(command, 0) {
            return Err(error);
        }
        // WS-D deny-always is a user decision about this executable, and it
        // outranks every steer. C15 never alters it.
        if let Some(denied) = self.denied.get(command) {
            return Err(FlintError {
                code: FlintErrorCode::PolicyDenied,
                message: format!("'{command}' was permanently denied by the user"),
                io_failure: None,
                offset: 0,
                construct: None,
                retryable: false,
                steer: Some(
                    super::error::Steer::new("user_denied")
                        .use_instead("a different approach")
                        .note(format!("user's reason: {}", denied.reason)),
                ),
                partial_mutations: Vec::new(),
                execution_result: None,
                shell_exit_code: None,
                required_parameter_failure: false,
                partial_output: None,
                read_authority_unavailable: false,
                mutation_operand: None,
            });
        }
        // C15 ordering, from strongest claim to weakest:
        //
        // 1. an UNCONDITIONAL compatibility classification (`alias_steer`) —
        //    its destination is a Flint-owned path, so no preference can make the
        //    original form correct;
        // 2. a PREFERENCE steer (`preference_steer`), which is skipped when
        //    trusted user or project evidence says this tool belongs here, and
        //    which is only emitted when its destination is ACTIONABLE;
        // 3. the capability path: grant, then PATH/acquisition evidence, then an
        //    honest unknown.
        //
        // Step 2 deliberately runs BEFORE the grant check. A grant answers "may
        // npm run?", not "should the agent be choosing npm here?", so a durable
        // global grant must not by itself suppress the preference.
        if let Some(alias) = steer::alias_steer(command) {
            return Err(FlintError::runtime(
                FlintErrorCode::UnsupportedConstruct,
                format!("Flint redirects unsupported command '{command}' to a supported path"),
            )
            .with_steer(alias));
        }
        if let Some(preference) = steer::preference_steer(command, &self.preferences) {
            if let Some(head) = steer::preference_destination_head(command) {
                if self.destination_is_actionable(head, host) {
                    return Err(FlintError::runtime(
                        FlintErrorCode::PreferenceRedirect,
                        format!(
                            "Code Dweller prefers a different package manager than '{command}' here"
                        ),
                    )
                    .with_steer(preference));
                }
            }
            // The advertised destination is not provably reachable, so steering
            // toward it would be a dead end. Fall through and classify the
            // original tool on its own evidence instead.
        }
        if let Some(capability) = self.commands.get(command) {
            if host.deny_approved_program(command) {
                return Err(FlintError::runtime(
                    FlintErrorCode::PolicyDenied,
                    format!("FAFO approved-program execution is disabled for '{command}' by user policy"),
                ));
            }
            let report = self.health_for(command, capability, host);
            match report.health {
                CapabilityHealth::Ready => return Ok(capability),
                CapabilityHealth::Missing => {
                    host.capability_request(&capability_request(
                        command,
                        CapabilityRequestKind::Missing,
                        Some(&capability.executable),
                        report.detail.clone(),
                    ));
                    return Err(FlintError::runtime(
                        FlintErrorCode::CapabilityDenied,
                        format!(
                            "approved capability '{command}' is no longer available at {}",
                            capability.executable.display()
                        ),
                    )
                    .with_steer(steer::grant_steer(command)));
                }
                CapabilityHealth::Changed => {
                    if host.allow_changed_approved_program(command, &capability.executable) {
                        // Intentional FAFO choice: run the current verified
                        // bytes, without rewriting the durable user grant.
                        return Ok(capability);
                    }
                    host.capability_request(&capability_request(
                        command,
                        CapabilityRequestKind::Changed,
                        Some(&capability.executable),
                        report.detail.clone(),
                    ));
                    return Err(FlintError::runtime(
                        FlintErrorCode::CapabilityDenied,
                        format!(
                            "approved capability '{command}' changed since approval at {}",
                            capability.executable.display()
                        ),
                    )
                    .with_steer(steer::grant_steer(command)));
                }
                CapabilityHealth::Invalid => {
                    host.capability_request(&capability_request(
                        command,
                        CapabilityRequestKind::Invalid,
                        Some(&capability.executable),
                        report.detail.clone(),
                    ));
                    return Err(FlintError::runtime(
                        FlintErrorCode::CapabilityDenied,
                        format!("approved capability '{command}' is invalid: {}", report.detail),
                    )
                    .with_steer(steer::grant_steer(command)));
                }
            }
        }
        if let Some(invalid) = self.invalid_commands.get(command) {
            let approved_path = invalid
                .raw
                .get("executable")
                .and_then(Value::as_str)
                .map(Path::new);
            host.capability_request(&capability_request(
                command,
                CapabilityRequestKind::Invalid,
                approved_path,
                invalid.detail.clone(),
            ));
            return Err(FlintError::runtime(
                FlintErrorCode::CapabilityDenied,
                format!("approved capability '{command}' is invalid: {}", invalid.detail),
            )
            .with_steer(steer::grant_steer(command)));
        }
        if let Some(denied) = self.denied.get(command) {
            return Err(FlintError {
                code: FlintErrorCode::PolicyDenied,
                message: format!("'{command}' was permanently denied by the user"),
                io_failure: None,
                offset: 0,
                construct: None,
                retryable: false,
                steer: Some(
                    super::error::Steer::new("user_denied")
                        .use_instead("a different approach")
                        .note(format!("user's reason: {}", denied.reason)),
                ),
                partial_mutations: Vec::new(),
                execution_result: None,
                shell_exit_code: None,
                required_parameter_failure: false,
                partial_output: None,
                read_authority_unavailable: false,
                mutation_operand: None,
            });
        }
        // (C15 note: the unconditional `alias_steer` and the `preference_steer`
        // were both already decided ABOVE, before this grant check. An
        // unconditional compatibility form wins outright. A preference steer is
        // bypassed by trusted intent, and when it is not bypassed it only fires
        // if its destination is actionable — otherwise it deliberately falls
        // through to here, because steering toward an unreachable tool would be
        // a dead end. A grant is NOT preference evidence, so it is consulted
        // only after those two decisions, never to suppress them.)
        validate_capability_name(command)?;

        if let Some(path) = host.find_executable_on_path(command) {
            if let Some(request) = new_capability_request(
                command,
                Some(&path),
                format!(
                    "{command} resolves to a validated executable on the effective PATH at {}",
                    path.display()
                ),
            ) {
                host.capability_request(&request);
                return Err(FlintError::runtime(
                    FlintErrorCode::CapabilityRequired,
                    format!(
                        "external command is not present in the Flint capability manifest: {command}"
                    ),
                )
                .with_steer(steer::grant_steer(command)));
            }
        }

        if registry::lookup(command).is_some() {
            if let Some(request) = new_capability_request(
                command,
                None,
                format!("{command} is not currently in the Approved Program List"),
            ) {
                host.capability_request(&request);
                return Err(FlintError::runtime(
                    FlintErrorCode::CapabilityRequired,
                    format!(
                        "external command is not present in the Flint capability manifest: {command}"
                    ),
                )
                .with_steer(steer::grant_steer(command)));
            }
        }

        Err(FlintError::runtime(
            FlintErrorCode::CapabilityUnknown,
            format!("unknown or unsupported command: {command}"),
        )
        .with_steer(steer::unknown_command_steer(command)))
    }

    /// Resolve a user-supplied executable path through the same pinned program
    /// approvals as a bare command. The path itself is never a projection name
    /// and must never become an unverified process launch.
    pub(crate) fn resolve_invocation(
        &self,
        head: &str,
        host: &dyn FlintHost,
    ) -> Result<(String, &Capability), FlintError> {
        let path = Path::new(head);
        if !path.is_absolute() {
            return self.resolve(head, host)
                .map(|capability| (super::canonical_executable_name(head), capability));
        }
        let identity = host.path_identity(path);
        // A manifested executable may use a different alias from its filename.
        // Exact host path identity is the only authority to use that alias.
        if let Some((alias, _)) = self.commands.iter().find(|(_, capability)| {
            host.path_identity(&capability.executable) == identity
        }) {
            return self.resolve(alias, host).map(|capability| (alias.clone(), capability));
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            return Err(FlintError::runtime(
                FlintErrorCode::CapabilityDenied,
                "qualified executable has no valid program name",
            ));
        };
        let base_alias = stem.to_ascii_lowercase();
        validate_capability_name(&base_alias)?;
        if self.denied.contains_key(&base_alias) {
            return self
                .resolve(&base_alias, host)
                .map(|capability| (base_alias, capability));
        }
        // Keep a separate manifest key when this basename already names a
        // different executable; the request still pins the exact path and bytes.
        let alias = if self.commands.contains_key(&base_alias)
            || self.invalid_commands.contains_key(&base_alias)
        {
            path_scoped_capability_alias(&base_alias, &identity)
        } else {
            base_alias
        };
        validate_capability_name(&alias)?;
        if let Some(capability) = self.commands.get(&alias) {
            if host.path_identity(&capability.executable) == identity {
                return self.resolve(&alias, host).map(|capability| (alias, capability));
            }
            return Err(FlintError::runtime(
                FlintErrorCode::CapabilityDenied,
                format!("path-scoped capability '{alias}' is already approved for {}, not {}", capability.executable.display(), path.display()),
            ));
        }
        if self.denied.contains_key(&alias) || self.invalid_commands.contains_key(&alias) {
            return self.resolve(&alias, host).map(|capability| (alias, capability));
        }
        let io = FlintIo::new(host);
        // Do not manufacture a permission prompt from a nonexistent path,
        // directory, or an executable whose bytes cannot be verified.
        validate_grant_target(path, &io)?;
        if let Some(request) = new_capability_request(
            &alias, Some(path),
            format!("Explicit executable {} requires user approval and a pinned SHA-256 before it can run", path.display()),
        ) {
            host.capability_request(&request);
            return Err(FlintError::runtime(
                FlintErrorCode::CapabilityRequired,
                format!("unapproved executable path: {}; approve '{alias}' for this exact executable", path.display()),
            ).with_steer(steer::grant_steer(&alias)));
        }
        Err(FlintError::runtime(
            FlintErrorCode::CapabilityDenied,
            format!("executable path cannot be approved as a Flint capability: {}", path.display()),
        ))
    }

    /// C15: is a preference row's destination something the agent could actually
    /// reach if it followed the advice?
    ///
    /// A preference steer that names an unreachable tool is itself a dead end, so
    /// it may only be emitted when the destination is genuinely actionable:
    ///
    /// - a Flint builtin (a first-party path), or
    /// - already granted, or
    /// - a validated executable on the effective PATH, or
    /// - present in the capability registry (real acquisition metadata).
    ///
    /// Every probe here is SIDE-EFFECT FREE. It calls no `capability_request`, so
    /// checking the destination never manufactures the grant card that would
    /// otherwise have to come from the agent actually running the destination.
    fn destination_is_actionable(&self, head: &str, host: &dyn FlintHost) -> bool {
        let head = super::canonical_executable_name(head);
        let head = head.as_str();
        if self.denied.contains_key(head) {
            return false;
        }
        super::builtins::is_builtin(head)
            || self.commands.contains_key(head)
            || host.find_executable_on_path(head).is_some()
            || registry::lookup(head).is_some()
    }

    /// WS-D grant: pin an absolute executable path (never a runtime PATH
    /// lookup), record provenance, persist, and refresh the shim directory.
    pub fn grant(
        &mut self,
        command: &str,
        executable: PathBuf,
        method: &str,
        io: &FlintIo<'_>,
    ) -> Result<(), FlintError> {
        self.insert_grant(command, executable, method, io)?;
        self.persist(io)
    }

    pub(crate) fn grant_expected(
        &mut self, command: &str, executable: PathBuf, method: &str,
        io: &FlintIo<'_>, expected_sha256: &str,
    ) -> Result<(), FlintError> {
        // insert_grant computes the identity once. Validate that exact value
        // before persisting; a second hash cannot silently approve new bytes.
        let before = self.clone();
        self.insert_grant(command, executable, method, io)?;
        if self.commands.get(command).map(|c| c.sha256.as_str()) != Some(expected_sha256) {
            *self = before;
            return Err(FlintError::runtime(FlintErrorCode::CapabilityDenied, "program changed after review; refresh the approval request"));
        }
        self.persist(io)
    }

    /// FAFO may re-pin a previously approved program whose legacy grant has no
    /// fingerprint. This is not a general invalid-capability repair: a missing,
    /// changed, malformed or differently located executable cannot acquire
    /// authority through this path. The caller must have selected FAFO's
    /// explicit automatic-approval policy.
    pub(crate) fn repin_legacy_expected(
        &mut self,
        command: &str,
        executable: PathBuf,
        io: &FlintIo<'_>,
        expected_sha256: &str,
    ) -> Result<(), FlintError> {
        let eligible = self.commands.get(command).is_some_and(|existing| {
            existing.sha256.trim().is_empty()
                && existing.executable.is_absolute()
                && existing.executable == executable
        }) && !self.denied.contains_key(command)
            && !self.has_case_collision(command);
        if !eligible {
            return Err(FlintError::runtime(
                FlintErrorCode::CapabilityDenied,
                format!("'{command}' is not a legacy, unfingerprinted grant at the same approved executable path; manual review is required"),
            ));
        }
        self.grant_expected(command, executable, "fafo-legacy-reapproval", io, expected_sha256)
    }

    fn insert_grant(
        &mut self,
        command: &str,
        executable: PathBuf,
        method: &str,
        io: &FlintIo<'_>,
    ) -> Result<(), FlintError> {
        let key = command.to_ascii_lowercase();
        for existing in self.commands.keys().chain(self.invalid_commands.keys()) {
            if existing.to_ascii_lowercase() == key && existing != command {
                return Err(FlintError::runtime(
                    FlintErrorCode::CapabilityDenied,
                    format!("case-insensitive capability collision: {existing:?} and {command:?}"),
                ));
            }
        }
        validate_capability_name(command)?;

        let sha256 = validate_grant_target(&executable, io)?;
        self.denied.remove(command);
        self.invalid_commands.remove(command);
        self.commands.insert(
            command.to_string(),
            Capability {
                executable,
                argument_encoding: default_encoding(),
                sha256,
                provenance: Some(CapabilityProvenance {
                    method: method.to_string(),
                    granted_at: now_stamp(),
                }),
            },
        );
        Ok(())
    }

    /// WS-D deny-always: a persisted permanent policy denial carrying the
    /// user's reason in the steer text.
    pub fn deny_always(
        &mut self,
        command: &str,
        reason: &str,
        io: &FlintIo<'_>,
    ) -> Result<(), FlintError> {
        self.commands.remove(command);
        self.invalid_commands.remove(command);
        self.denied.insert(
            command.to_string(),
            DeniedCapability {
                reason: if reason.trim().is_empty() {
                    "denied by the user".to_string()
                } else {
                    reason.trim().to_string()
                },
                denied_at: now_stamp(),
            },
        );
        self.persist(io)
    }

    fn persist(&self, io: &FlintIo<'_>) -> Result<(), FlintError> {
        io.authorize_path(EffectKind::Write, &self.config_dir);
        io.create_dir_all(&self.config_dir)?;
        let path = manifest_path(&self.config_dir);
        io.authorize_path(EffectKind::Write, &path);
        let mut commands = BTreeMap::new();
        for (command, invalid) in &self.invalid_commands {
            commands.insert(command.clone(), invalid.raw.clone());
        }
        for (command, capability) in &self.commands {
            commands.insert(
                command.clone(),
                serde_json::to_value(capability).map_err(|error| {
                    FlintError::runtime(FlintErrorCode::CapabilityDenied, error.to_string())
                })?,
            );
        }
        let persisted = CapabilityManifestPersist {
            version: self.version,
            commands,
            denied: &self.denied,
        };
        let body = serde_json::to_vec_pretty(&persisted).map_err(|error| {
            FlintError::runtime(FlintErrorCode::CapabilityDenied, error.to_string())
        })?;
        io.write(&path, &body, false)
    }

    #[allow(dead_code)]
    pub fn sanitized_environment(

        &self,
        additions: &[(String, String)],
        io: &FlintIo<'_>,
    ) -> Result<Vec<(String, String)>, FlintError> {
        let first = self.commands.keys().next().map(|s| s.as_str()).unwrap_or("");
        self.sanitized_environment_for(first, additions, io)
    }

    /// Runtime discovery for an authorized process does not authorize Flint command heads.
    pub(crate) fn native_runtime_directories(
        &self,
        host: &dyn FlintHost,
    ) -> Result<Vec<PathBuf>, FlintError> {
        let mut directories = Vec::<PathBuf>::new();
        for (name, capability) in &self.commands {
            if self.health_for(name, capability, host).health == CapabilityHealth::Ready {
                if let Some(parent) = capability.executable.parent() {
                    let parent = crate::paths::strip_windows_verbatim_prefix(parent.to_path_buf());
                    if !directories.iter().any(|existing| host.path_identity(existing) == host.path_identity(&parent)) {
                        directories.push(parent);
                    }
                }
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
            let mut buffer = vec![0u16; 32768];
            let written = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
            if written == 0 || written as usize >= buffer.len() {
                return Err(FlintError::runtime(FlintErrorCode::CapabilityDenied, "Windows system directory unavailable"));
            }
            let system = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..written as usize]));
            for directory in [system.clone(), system.join(r"WindowsPowerShell\v1.0")] {
                if directory.is_dir() && !directories.contains(&directory) {
                    directories.push(directory);
                }
            }
        }
        Ok(directories)
    }

    pub fn sanitized_environment_for(
        &self,
        _root_command: &str,
        additions: &[(String, String)],
        io: &FlintIo<'_>,
    ) -> Result<Vec<(String, String)>, FlintError> {
        let mut values = BTreeMap::new();
        for key in ENVIRONMENT_ALLOWLIST {
            if let Ok(value) = env::var(key) {
                values.insert(key.to_string(), value);
            }
        }
        let runtime_directories = self.native_runtime_directories(io.host())?;
        let _refresh = SHIM_REFRESH_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let shim_dir = self.config_dir.join("flint-bin");
        super::host::check_reparse_safe(&shim_dir)
            .map_err(|err| FlintError::runtime(FlintErrorCode::CapabilityDenied, err))?;
        io.authorize_tree(EffectKind::Write, &shim_dir);
        io.create_dir_all(&shim_dir)?;
        super::host::check_reparse_safe(&shim_dir)
            .map_err(|err| FlintError::runtime(FlintErrorCode::CapabilityDenied, err))?;
        for (name, capability) in &self.commands {
            #[cfg(windows)]
            remove_projection_files(&shim_dir, name, io)?;
            if self.health_for(name, capability, io.host()).health != CapabilityHealth::Ready {
                continue;
            }
            #[cfg(windows)]
            {
                let shim = shim_dir.join(format!("{name}.cmd"));
                io.authorize_path(EffectKind::Write, &shim);
                let target = capability.executable.to_string_lossy().replace('"', "\"\"");
                io.write_runtime_owned(&shim, format!("@echo off\r\n\"{target}\" %*\r\n").as_bytes())?;
            }
        }
        #[cfg(windows)]
        for name in self.invalid_commands.keys().chain(self.denied.keys()) {
            if validate_capability_name(name).is_ok() {
                remove_projection_files(&shim_dir, name, io)?;
            }
        }
        // Native tools keep their installation layout; copied EXEs can lose DLLs or sibling tools.
        let path = env::join_paths(runtime_directories.into_iter().chain(std::iter::once(shim_dir)))
            .map_err(|err| FlintError::runtime(FlintErrorCode::CapabilityDenied, format!("runtime PATH: {err}")))?;
        values.insert("PATH".to_string(), path.to_string_lossy().to_string());
        values.insert("FLINT_ENV_FILTERED".to_string(), "1".to_string());
        for (key, value) in additions {
            if matches!(key.to_ascii_uppercase().as_str(), "HTTP_PROXY" | "HTTPS_PROXY" | "NO_PROXY") {
                values.insert(key.clone(), value.clone());
            }
        }
        Ok(values.into_iter().collect())
    }

}

#[cfg(test)]
#[cfg(all(test, code_dweller_internal_flint_oracle))]
pub(crate) fn capability_name_is_safe(command: &str) -> bool {
    validate_capability_name(command).is_ok()
}

fn validate_capability_name(command: &str) -> Result<(), FlintError> {
    let valid_len = (1..=64).contains(&command.len());
    let valid_chars = command
        .bytes()
        .enumerate()
        .all(|(index, byte)| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || (index > 0 && matches!(byte, b'.' | b'_' | b'+' | b'-'))
        });
    let lower = command.to_ascii_lowercase();
    let stem = lower.split('.').next().unwrap_or_default();
    let reserved = matches!(stem, "con" | "prn" | "aux" | "nul")
        || matches!(stem.strip_prefix("com"), Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"))
        || matches!(stem.strip_prefix("lpt"), Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"));
    let generated_suffix = lower.ends_with(".cmd") || lower.ends_with(".exe");
    let invalid_ending = command.ends_with('.') || command.ends_with(' ');
    if !valid_len || !valid_chars || reserved || generated_suffix || invalid_ending {
        return Err(FlintError::runtime(
            FlintErrorCode::CapabilityDenied,
            format!("invalid capability name for Flint projection: {command:?}"),
        ));
    }
    Ok(())
}

fn now_stamp() -> String {
    chrono::Utc::now().to_rfc3339()
}

#[cfg(windows)]
fn remove_projection_files(
    shim_dir: &Path,
    command: &str,
    io: &FlintIo<'_>,
) -> Result<(), FlintError> {
    for extension in ["cmd", "exe"] {
        let path = shim_dir.join(format!("{command}.{extension}"));
        io.authorize_path(EffectKind::Read, &path);
        io.authorize_path(EffectKind::Delete, &path);
        if io.exists(&path)? {
            io.remove_runtime_owned(&path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flint::host::{CapabilityRequest, FlintHost, StandaloneHost};

    #[cfg(windows)]
    struct WorkspaceRejectingHost {
        inner: StandaloneHost,
    }

    #[cfg(windows)]
    impl FlintHost for WorkspaceRejectingHost {
        fn path_identity(&self, path: &Path) -> String {
            self.inner.path_identity(path)
        }

        fn normalize_path(&self, raw: &str) -> String {
            self.inner.normalize_path(raw)
        }

        fn identity_within(&self, target: &str, root: &str) -> bool {
            self.inner.identity_within(target, root)
        }

        fn commit_write_bound(
            &self,
            request: crate::flint::io::BoundWriteRequest<'_>,
        ) -> Result<(), crate::flint::FlintError> {
            request.execute(|target, _intent| Err(crate::flint::io::io_error(
                "write", target.logical_path(), std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "workspace mutation broker rejected runtime file",
                ),
            )))
        }

        fn authorize_egress(&self, _url: &str, _url_host: &str) -> Result<(), String> {
            Ok(())
        }

        fn capability_request(&self, _request: &CapabilityRequest) {}

        fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> {
            self.inner.disk_space(path)
        }

    }

    #[test]
    fn sanitized_path_does_not_inherit_an_unapproved_host_path() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        assert!(manifest.resolve("definitely-not-manifested", &host).is_err());
        let env = manifest.sanitized_environment(&[], &io).unwrap();
        let path = env.iter().find(|(key, _)| key == "PATH").map(|(_, value)| value).unwrap();
        let entries = env::split_paths(path).collect::<Vec<_>>();
        assert_eq!(entries.last(), Some(&temp.path().join("flint-bin")));
        assert!(!entries.contains(&temp.path().join("unapproved-bin")));
    }

    #[test]
    fn native_build_toolchain_variables_reach_the_child() {
        // Regression: LIBCLANG_PATH was stripped, so every `cargo` run under
        // Flint died inside a dependency's bindgen step. The shell's own env
        // probe reads the same stripped environment, so the failure presented
        // as "this machine has no LLVM" and two sessions looped on it.
        //
        // The crate that originally triggered it (sherpa-rs-sys) is gone, but
        // the stripping bug it exposed is general to every `-sys` crate, so
        // the guard stays.
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::with_effective_path(Vec::<PathBuf>::new());
        let io = FlintIo::new(&host);
        let manifest = CapabilityManifest::load(temp.path(), &io).unwrap();

        std::env::set_var("LIBCLANG_PATH", "C:\\some\\clang\\native");
        let env = manifest.sanitized_environment(&[], &io).unwrap();
        std::env::remove_var("LIBCLANG_PATH");

        let value = env
            .iter()
            .find(|(key, _)| key == "LIBCLANG_PATH")
            .map(|(_, value)| value.as_str());
        assert_eq!(value, Some("C:\\some\\clang\\native"));
    }

    #[cfg(windows)]
    #[test]
    fn native_runtime_discovery_excludes_changed_missing_and_denied_grants() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        for name in ["ready", "changed", "missing", "denied"] {
            let directory = temp.path().join(name);
            std::fs::create_dir_all(&directory).unwrap();
            let executable = directory.join("tool.cmd");
            std::fs::write(&executable, b"@echo off\r\nexit /b 0\r\n").unwrap();
            manifest.grant(name, executable, "test", &io).unwrap();
        }
        std::fs::write(temp.path().join("changed/tool.cmd"), b"changed").unwrap();
        std::fs::remove_file(temp.path().join("missing/tool.cmd")).unwrap();
        manifest.deny_always("denied", "test denial", &io).unwrap();
        let shim_dir = temp.path().join("flint-bin");
        std::fs::create_dir_all(&shim_dir).unwrap();
        std::fs::write(shim_dir.join("denied.exe"), b"stale denied executable").unwrap();
        manifest.sanitized_environment_for("ready", &[], &io).unwrap();
        assert!(!shim_dir.join("denied.exe").exists());
        let directories = manifest.native_runtime_directories(&host).unwrap();
        assert!(directories.contains(&temp.path().join("ready")));
        for name in ["changed", "missing", "denied"] {
            assert!(!directories.contains(&temp.path().join(name)), "{name} is not runtime discovery authority");
        }
    }

    #[test]
    fn every_resolve_denial_teaches_and_registry_emits_a_grant_request() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::with_effective_path(Vec::<PathBuf>::new());
        let io = FlintIo::new(&host);
        let manifest = CapabilityManifest::load(temp.path(), &io).unwrap();

        // Alias steer: a shell-host wrapper names its sanctioned replacement,
        // and the destination is a path Flint actually takes.
        //
        // C15: this row is an UNCONDITIONAL compatibility classification —
        // `run_command` already is the shell, so dropping the wrapper is always
        // correct and no preference context can change it.
        let bash = manifest.resolve("bash", &host).unwrap_err();
        assert_eq!(bash.code, FlintErrorCode::UnsupportedConstruct);
        assert_eq!(
            bash.steer.as_ref().unwrap().use_instead.as_deref(),
            Some("the command directly")
        );

        // Registry recognition: denial + a typed capability request.
        let ffmpeg = manifest.resolve("ffmpeg", &host).unwrap_err();
        assert_eq!(ffmpeg.code, FlintErrorCode::CapabilityRequired);
        assert_eq!(ffmpeg.steer.as_ref().unwrap().kind, "request_capability");
        let requests = host.drain_capability_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].command, "ffmpeg");
        assert_eq!(requests[0].kind, CapabilityRequestKind::New);
        assert_eq!(requests[0].winget_id.as_deref(), Some("Gyan.FFmpeg"));

        // Unknown-but-safe and not present: ordinary command failure, no
        // capability request, and no capability-grant steer.
        let unknown = manifest.resolve("no-such-tool-xyz", &host).unwrap_err();
        assert_eq!(unknown.code, FlintErrorCode::CapabilityUnknown);
        assert_eq!(unknown.steer.as_ref().unwrap().kind, "unknown_command");

        // C15: the package-manager family is a PREFERENCE steer, not an alias. It
        // fires only when the preferred destination is ACTIONABLE, so this test
        // provides a real Bun on the effective PATH. (The destinations ARE
        // reachable capabilities — `INITIAL_CAPABILITIES` seeds `bun`, and the
        // production host resolves real executables on `mcp::effective_path()`.)
        let bin = temp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let bun = if cfg!(windows) {
            bin.join("bun.exe")
        } else {
            bin.join("bun")
        };
        std::fs::write(&bun, b"bun fixture").unwrap();
        let host = StandaloneHost::with_effective_path([bin]);

        let npm = manifest.resolve("npm", &host).unwrap_err();
        assert_eq!(npm.code, FlintErrorCode::PreferenceRedirect);
        assert_eq!(npm.steer.as_ref().unwrap().kind, "preference");
        assert_eq!(npm.steer.as_ref().unwrap().use_instead.as_deref(), Some("bun"));
        assert!(
            host.drain_capability_requests().is_empty(),
            "a preference steer must not fabricate a grant card"
        );

        // C15: trusted preference evidence removes the steer entirely and
        // restores ordinary classification, which with no evidence is an honest
        // unknown.
        let bypassed = manifest
            .clone()
            .with_preferences(preference::PreferenceContext::with_user_tool(
                preference::PackageTool::Npm,
            ))
            .resolve("npm", &host)
            .unwrap_err();
        assert_eq!(bypassed.code, FlintErrorCode::CapabilityUnknown, "{bypassed:?}");
        assert_eq!(
            bypassed.steer.as_ref().map(|steer| steer.kind.as_str()),
            Some("unknown_command")
        );

        // C15: the installer family has no special steer. With no evidence it is
        // an honest unknown; the removed "capability airlock" row pointed at a
        // bespoke steer that C15's converged known-external contract replaces.
        for command in ["apt-get", "apt", "brew", "winget", "choco", "scoop"] {
            let error = manifest.resolve(command, &host).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::CapabilityUnknown, "{command}");
            assert_eq!(
                error.steer.as_ref().map(|steer| steer.kind.as_str()),
                Some("unknown_command"),
                "{command}"
            );
        }
        let requests = host.drain_capability_requests();
        assert!(
            requests.is_empty(),
            "no installer has evidence here, so none may produce a grant card"
        );
    }

    #[test]
    fn c15_public_resolution_canonicalizes_case_and_exe_before_classification() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::with_effective_path(Vec::<PathBuf>::new());
        let io = FlintIo::new(&host);
        let manifest = CapabilityManifest::load(temp.path(), &io).unwrap();

        for command in [
            "frobnicate-3000",
            "Frobnicate-3000",
            "FROBNICATE-3000.EXE",
            "NewTool",
            "nEwToOl.ExE",
        ] {
            let error = manifest.resolve(command, &host).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::CapabilityUnknown, "{command}");
            assert_eq!(error.steer.as_ref().unwrap().kind, "unknown_command", "{command}");
            assert!(host.drain_capability_requests().is_empty(), "{command}");
        }

        let error = manifest.resolve("FFMPEG.EXE", &host).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::CapabilityRequired);
        assert_eq!(error.steer.as_ref().unwrap().kind, "request_capability");
        let requests = host.drain_capability_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].command, "ffmpeg");
        assert_eq!(requests[0].kind, CapabilityRequestKind::New);
        assert_eq!(requests[0].winget_id.as_deref(), Some("Gyan.FFmpeg"));
    }

    #[test]
    fn new_requests_require_path_or_acquisition_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let bin_dir = temp.path().join("bin");
        std::fs::create_dir(&bin_dir).unwrap();
        let executable = if cfg!(windows) {
            bin_dir.join("controlled-tool.exe")
        } else {
            bin_dir.join("controlled-tool")
        };
        std::fs::write(&executable, b"controlled executable fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&executable).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&executable, permissions).unwrap();
        }

        let host = StandaloneHost::with_effective_path([bin_dir]);
        let io = FlintIo::new(&host);
        let manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        let error = manifest.resolve("controlled-tool", &host).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::CapabilityRequired);
        assert_eq!(error.steer.as_ref().unwrap().kind, "request_capability");

        let requests = host.drain_capability_requests();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.kind, CapabilityRequestKind::New);
        assert_eq!(request.command, "controlled-tool");
        assert_eq!(request.approved_path.as_deref(), Some(executable.to_string_lossy().as_ref()));
        assert!(Path::new(request.approved_path.as_deref().unwrap()).is_absolute());
        assert!(request.winget_id.is_none());
    }

    #[test]
    fn c15_denied_preference_destination_is_not_actionable_even_when_on_path() {
        let temp = tempfile::tempdir().unwrap();
        let bin_dir = temp.path().join("bin");
        std::fs::create_dir(&bin_dir).unwrap();
        let bun = if cfg!(windows) {
            bin_dir.join("bun.exe")
        } else {
            bin_dir.join("bun")
        };
        std::fs::write(&bun, b"controlled bun fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&bun).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&bun, permissions).unwrap();
        }

        let host = StandaloneHost::with_effective_path([bin_dir]);
        let io = FlintIo::new(&host);
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        manifest
            .deny_always("bun", "do not use bun", &io)
            .unwrap();

        let error = manifest.resolve("npm", &host).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::CapabilityUnknown);
        assert_eq!(
            error.steer.as_ref().map(|steer| steer.kind.as_str()),
            Some("unknown_command"),
            "a durable deny-always on Bun must prevent npm from steering to Bun"
        );
        assert!(host.drain_capability_requests().is_empty());
    }

    /// The category regression, driven by the real mined corpus rather than by
    /// the one token that was reported.
    ///
    /// `commandHeadsByUniqueCommand` is the head distribution across 1,027 real
    /// `run_command` invocations from both data roots. Every one of those heads
    /// can reach the approval boundary, and under the previous rule every head
    /// that was not a builtin or a denied alias produced an Approved Program
    /// Request — including PowerShell cmdlets, DOS verbs and script filenames
    /// that no PATH approval could ever make runnable.
    ///
    /// The PATH here is deliberately EMPTY. That makes PATH evidence impossible
    /// by construction, so the assertion is machine-independent: on a host with
    /// nothing installed, the only approval card the entire corpus may produce
    /// is a registry-backed acquisition offer. A test that read the real PATH
    /// would pass or fail according to what happens to be installed on it.
    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn no_corpus_head_can_request_approval_without_acquisition_evidence() {
        #[derive(serde::Deserialize)]
        struct Observed {
            #[serde(rename = "commandHeadsByUniqueCommand")]
            command_heads_by_unique_command: std::collections::BTreeMap<String, u64>,
        }
        #[derive(serde::Deserialize)]
        struct Corpus {
            observed: Observed,
        }

        let corpus: Corpus =
            serde_json::from_str(include_str!("../../flint-oracle/corpus-v1.json")).unwrap();
        let heads = corpus.observed.command_heads_by_unique_command;
        assert!(
            heads.contains_key("command") && heads.contains_key("exit"),
            "the corpus must still carry the reported heads, or this test has stopped covering them"
        );

        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::with_effective_path(Vec::<PathBuf>::new());
        let io = FlintIo::new(&host);
        let manifest = CapabilityManifest::load(temp.path(), &io).unwrap();

        let mut builtins = 0_usize;
        let mut unsupported_shell_forms = 0_usize;
        let mut acquisition_offers = Vec::new();
        let mut denied_without_request = 0_usize;

        for head in heads.keys() {
            if super::super::builtins::is_builtin(head) {
                builtins += 1;
                continue;
            }
            if compatibility::classify(head).is_some() {
                assert!(
                    manifest.resolve(head, &host).is_err(),
                    "{head} is a recognized shell form and must be refused"
                );
                assert!(
                    host.drain_capability_requests().is_empty(),
                    "{head} is shell syntax and must never reach the Approved Program List"
                );
                unsupported_shell_forms += 1;
                continue;
            }

            let _ = manifest.resolve(head, &host);
            let requests = host.drain_capability_requests();
            if requests.is_empty() {
                denied_without_request += 1;
                continue;
            }
            for request in requests {
                assert_eq!(
                    request.kind,
                    CapabilityRequestKind::New,
                    "{head} produced a non-New request against an empty manifest"
                );
                let winget = request.winget_id.clone().unwrap_or_default();
                assert!(
                    !winget.trim().is_empty(),
                    "{head} offered approval with neither PATH evidence nor an acquisition route"
                );
                acquisition_offers.push(head.clone());
            }
        }

        // Printed rather than pinned to an exact number: the corpus is a frozen
        // artifact but the registry is not, so pinning the tally would turn a
        // legitimate registry addition into a failing test. The invariant above
        // is what is actually being asserted.
        println!(
            "corpus heads={} builtins={} unsupported_shell_forms={} acquisition_offers={} denied_without_request={} offers={:?}",
            heads.len(),
            builtins,
            unsupported_shell_forms,
            acquisition_offers.len(),
            denied_without_request,
            acquisition_offers,
        );
    }

    /// A PATH hit is only evidence if the platform could actually run it.
    /// The fixture is non-executable for each platform's own reason — no
    /// PATHEXT extension on Windows, no mode bits on Unix — so both arms
    /// assert the same invariant rather than one arm asserting nothing.
    #[test]
    fn a_non_executable_path_hit_is_not_evidence_for_a_new_request() {
        let temp = tempfile::tempdir().unwrap();
        let bin_dir = temp.path().join("bin");
        std::fs::create_dir(&bin_dir).unwrap();
        let data_file = bin_dir.join("controlled-data");
        std::fs::write(&data_file, b"not a program").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&data_file).unwrap().permissions();
            permissions.set_mode(0o644);
            std::fs::set_permissions(&data_file, permissions).unwrap();
        }

        let host = StandaloneHost::with_effective_path([bin_dir]);
        let io = FlintIo::new(&host);
        let manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        let error = manifest.resolve("controlled-data", &host).unwrap_err();

        assert_eq!(error.code, FlintErrorCode::CapabilityUnknown);
        assert_eq!(error.steer.as_ref().unwrap().kind, "unknown_command");
        assert!(
            host.drain_capability_requests().is_empty(),
            "a readable data file on PATH is not an approvable program"
        );
    }

    #[test]
    fn projection_unsafe_unknown_commands_are_denied_without_capability_requests() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let manifest = CapabilityManifest::load(temp.path(), &io).unwrap();

        for command in ["../tool", "tools\\tool", "", "tool.cmd"] {
            let error = manifest.resolve(command, &host).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::CapabilityDenied, "{command:?}");
            assert!(error.message.contains("invalid capability name"), "{error:?}");
        }
        assert!(host.drain_capability_requests().is_empty());
    }

    #[test]
    fn absolute_executable_invocations_require_matching_pinned_capability() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let executable = std::env::current_exe().unwrap();
        let path = executable.to_string_lossy().to_string();
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();

        let pending = manifest.resolve_invocation(&path, &host).unwrap_err();
        assert_eq!(pending.code, FlintErrorCode::CapabilityRequired, "{pending:?}");
        let requests = host.drain_capability_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].approved_path.as_deref(), Some(path.as_str()));
        assert_eq!(requests[0].kind, CapabilityRequestKind::New);

        // The manifest can use any approved logical name; the path is matched
        // to its exact executable identity and is never used as a shim name.
        manifest.grant("approved-probe", executable.clone(), "test", &io).unwrap();
        let (name, capability) = manifest.resolve_invocation(&path, &host).unwrap();
        assert_eq!(name, "approved-probe");
        assert_eq!(capability.executable, executable);
        assert!(host.drain_capability_requests().is_empty());
    }

    #[test]
    fn same_basename_node_executables_receive_independent_path_bound_approvals() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let system_node = temp.path().join("system").join("node.exe");
        let bundled_node = temp.path().join("bundled").join("node.exe");
        std::fs::create_dir_all(system_node.parent().unwrap()).unwrap();
        std::fs::create_dir_all(bundled_node.parent().unwrap()).unwrap();
        let system_bytes = b"system node executable";
        let bundled_bytes = b"bundled node executable";
        std::fs::write(&system_node, system_bytes).unwrap();
        std::fs::write(&bundled_node, bundled_bytes).unwrap();
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        manifest.grant("node", system_node.clone(), "test", &io).unwrap();
        let system_sha256 = manifest.commands["node"].sha256.clone();
        let bundled_path = bundled_node.to_string_lossy().into_owned();
        let bundled_command = format!("{bundled_path:?} --version");

        let error = crate::flint::preflight(&bundled_command, temp.path(), &host)
            .expect_err("preflight must request approval for the different node.exe");
        assert_eq!(error.code, FlintErrorCode::CapabilityRequired, "{error:?}");
        let requests = host.drain_capability_requests();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.kind, CapabilityRequestKind::New);
        let reviewed_path = request
            .approved_path
            .as_deref()
            .map(Path::new)
            .expect("the path-scoped Node approval identifies an executable")
            .canonicalize()
            .unwrap();
        assert_eq!(reviewed_path, bundled_node.canonicalize().unwrap());
        assert_ne!(request.command, "node");
        assert!(request.command.starts_with("node-"), "{}", request.command);
        assert!(!manifest.commands.contains_key(&request.command));

        use sha2::{Digest as _, Sha256};
        let bundled_sha256 = Sha256::digest(bundled_bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        manifest
            .grant_expected(
                &request.command,
                bundled_node.clone(),
                "path-grant",
                &io,
                &bundled_sha256,
            )
            .unwrap();

        assert!(
            crate::flint::preflight(
                &format!("{:?} --version", system_node.to_string_lossy()),
                temp.path(),
                &host,
            )
            .is_ok(),
            "the original system Node approval remains usable"
        );
        assert!(
            crate::flint::preflight(&bundled_command, temp.path(), &host).is_ok(),
            "the exact bundled Node approval is usable after the normal grant"
        );

        let (system_name, system) = manifest
            .resolve_invocation(&system_node.to_string_lossy(), &host)
            .unwrap();
        let (bundled_name, bundled) = manifest
            .resolve_invocation(&bundled_path, &host)
            .unwrap();
        assert_eq!(system_name, "node");
        assert_eq!(system.executable, system_node);
        assert_eq!(system.sha256, system_sha256);
        assert_eq!(bundled_name, request.command);
        assert_eq!(bundled.executable, bundled_node);
        assert_eq!(bundled.sha256, bundled_sha256);
        assert!(host.drain_capability_requests().is_empty());
    }

    #[test]
    fn grants_pin_absolute_paths_and_deny_always_persists_the_reason() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();

        // Relative grant target is refused (no runtime PATH lookups, ever).
        let error = manifest
            .grant("probe", PathBuf::from("probe.exe"), "path-grant", &io)
            .unwrap_err();
        assert!(error.message.contains("absolute"));

        // A real absolute target pins with provenance and persists.
        let target = temp.path().join("probe.exe");
        io.authorize_path(EffectKind::Write, &target);
        io.write(&target, b"stub", false).unwrap();
        manifest
            .grant("probe", target.clone(), "path-grant", &io)
            .unwrap();
        let reloaded = CapabilityManifest::load(temp.path(), &io).unwrap();
        let granted = reloaded.resolve("probe", &host).unwrap();
        assert_eq!(granted.provenance.as_ref().unwrap().method, "path-grant");

        // Deny-always persists the user's reason into the steer.
        let mut reloaded = reloaded;
        reloaded
            .deny_always("probe", "we use the builtin instead", &io)
            .unwrap();
        let denied = CapabilityManifest::load(temp.path(), &io).unwrap();
        let error = denied.resolve("probe", &host).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        assert!(!error.retryable);
        assert!(error
            .steer
            .unwrap()
            .note
            .unwrap()
            .contains("we use the builtin instead"));
    }

    #[test]
    fn c13_grants_pin_digest_and_resolution_rejects_replaced_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        let executable = temp.path().join("fixture.bin");
        std::fs::write(&executable, b"authorized-bytes").unwrap();

        manifest
            .grant("fixture", executable.clone(), "path-grant", &io)
            .unwrap();
        let granted = manifest.resolve("fixture", &host).unwrap();
        assert_eq!(granted.sha256.len(), 64);
        let persisted = std::fs::read_to_string(temp.path().join("flint-capabilities.json"))
            .unwrap();
        assert!(persisted.contains("\"sha256\""));

        std::fs::write(&executable, b"replacement-bytes").unwrap();
        let error = manifest
            .resolve("fixture", &host)
            .expect_err("a replacement must invalidate the old capability");
        assert_eq!(error.code, FlintErrorCode::CapabilityDenied);
        assert!(error.message.contains("changed since approval"), "{error:?}");
        let requests = host.drain_capability_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].kind, CapabilityRequestKind::Changed);
        let executable_text = executable.to_string_lossy().to_string();
        assert_eq!(
            requests[0].approved_path.as_deref(),
            Some(executable_text.as_str())
        );
        let after = std::fs::read_to_string(temp.path().join("flint-capabilities.json")).unwrap();
        assert_eq!(persisted, after, "digest drift must not rewrite authorization");
    }

    #[test]
    fn fafo_repin_restores_legacy_executable_grant_without_weakening_normal_resolution() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let executable = temp.path().join("nvidia-smi.exe");
        std::fs::write(&executable, b"previously-approved-gpu-utility").unwrap();
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        manifest.grant("nvidia-smi", executable.clone(), "path-grant", &io).unwrap();
        manifest.commands.get_mut("nvidia-smi").unwrap().sha256.clear();
        manifest.persist(&io).unwrap();
        let expected = validate_grant_target(&executable, &io).unwrap();

        let mut legacy = CapabilityManifest::load(temp.path(), &io).unwrap();
        assert_eq!(legacy.health("nvidia-smi", &host).unwrap().health, CapabilityHealth::Invalid);
        assert_eq!(legacy.resolve("nvidia-smi", &host).unwrap_err().code, FlintErrorCode::CapabilityDenied);
        let request = host.drain_capability_requests().pop().unwrap();
        assert_eq!(request.kind, CapabilityRequestKind::Invalid);
        assert!(request.detail.contains("predates executable fingerprinting"));

        legacy.repin_legacy_expected("nvidia-smi", executable.clone(), &io, &expected).unwrap();
        let reloaded = CapabilityManifest::load(temp.path(), &io).unwrap();
        assert_eq!(reloaded.commands["nvidia-smi"].sha256, expected);
        assert_eq!(reloaded.health("nvidia-smi", &host).unwrap().health, CapabilityHealth::Ready);
        assert_eq!(reloaded.resolve("nvidia-smi", &host).unwrap().executable, executable);
        assert_eq!(reloaded.commands["nvidia-smi"].provenance.as_ref().unwrap().method, "fafo-legacy-reapproval");
    }

    #[test]
    fn fafo_repin_rejects_swaps_missing_files_and_nonlegacy_invalid_grants() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let executable = temp.path().join("nvidia-smi.exe");
        let other = temp.path().join("other.exe");
        std::fs::write(&executable, b"approved").unwrap();
        std::fs::write(&other, b"different").unwrap();
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        manifest.grant("nvidia-smi", executable.clone(), "test", &io).unwrap();
        let digest = validate_grant_target(&executable, &io).unwrap();
        assert!(manifest.repin_legacy_expected("nvidia-smi", executable.clone(), &io, &digest).is_err(), "fingerprinted grants are not legacy");

        manifest.commands.get_mut("nvidia-smi").unwrap().sha256.clear();
        manifest.persist(&io).unwrap();
        let original = std::fs::read(temp.path().join("flint-capabilities.json")).unwrap();
        let other_digest = validate_grant_target(&other, &io).unwrap();
        assert!(manifest.repin_legacy_expected("nvidia-smi", other, &io, &other_digest).is_err(), "do not substitute PATH candidate for approved path");
        assert!(manifest.repin_legacy_expected("nvidia-smi", executable.clone(), &io, &"0".repeat(64)).is_err(), "reject replacement bytes after preview");
        assert_eq!(std::fs::read(temp.path().join("flint-capabilities.json")).unwrap(), original);

        std::fs::remove_file(&executable).unwrap();
        assert!(manifest.repin_legacy_expected("nvidia-smi", executable.clone(), &io, &digest).is_err(), "missing program is not silently repaired");
        assert_eq!(std::fs::read(temp.path().join("flint-capabilities.json")).unwrap(), original);

        std::fs::write(&executable, b"approved").unwrap();
        manifest.commands.get_mut("nvidia-smi").unwrap().sha256 = "malformed".into();
        assert!(manifest.repin_legacy_expected("nvidia-smi", executable.clone(), &io, &digest).is_err(), "malformed nonempty digest requires review");
        manifest.commands.get_mut("nvidia-smi").unwrap().sha256.clear();
        manifest.deny_always("nvidia-smi", "revoked", &io).unwrap();
        assert!(manifest.repin_legacy_expected("nvidia-smi", executable, &io, &digest).is_err(), "revoked programs cannot be revived");
    }

    #[test]
    fn reviewed_digest_cannot_authorize_replacement_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let executable = temp.path().join("reviewed.bin");
        std::fs::write(&executable, b"reviewed").unwrap();
        let digest = validate_grant_target(&executable, &io).unwrap();
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        std::fs::write(&executable, b"replaced").unwrap();
        assert!(manifest.grant_expected("fixture", executable.clone(), "bridge", &io, &digest).is_err());
        assert!(!manifest.commands.contains_key("fixture"));
        std::fs::write(&executable, b"reviewed").unwrap();
        manifest.grant_expected("fixture", executable, "bridge", &io, &digest).unwrap();
        assert_eq!(manifest.commands["fixture"].sha256, digest);
    }

    #[test]
    fn missing_capability_emits_targeted_repair_request_and_keeps_authorization_history() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let executable = temp.path().join("missing-tool.bin");
        std::fs::write(&executable, b"approved").unwrap();
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        manifest
            .grant("git", executable.clone(), "path-grant", &io)
            .unwrap();
        let persisted = std::fs::read_to_string(temp.path().join("flint-capabilities.json")).unwrap();

        std::fs::remove_file(&executable).unwrap();
        let error = manifest.resolve("git", &host).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::CapabilityDenied);
        assert!(error.message.contains("no longer available"), "{error:?}");
        let requests = host.drain_capability_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].kind, CapabilityRequestKind::Missing);
        let executable_text = executable.to_string_lossy().to_string();
        assert_eq!(requests[0].approved_path.as_deref(), Some(executable_text.as_str()));
        assert_eq!(
            persisted,
            std::fs::read_to_string(temp.path().join("flint-capabilities.json")).unwrap(),
            "missing executables must remain remembered, not silently deleted"
        );
    }

    #[test]
    fn explicit_reauthorization_captures_new_digest_and_restores_resolution() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let executable = temp.path().join("upgrade.bin");
        std::fs::write(&executable, b"version-one").unwrap();
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        manifest
            .grant("git", executable.clone(), "path-grant", &io)
            .unwrap();
        let old_digest = manifest.commands["git"].sha256.clone();

        std::fs::write(&executable, b"version-two").unwrap();
        manifest.resolve("git", &host).unwrap_err();
        assert_eq!(host.drain_capability_requests()[0].kind, CapabilityRequestKind::Changed);
        assert_eq!(manifest.commands["git"].sha256, old_digest);

        manifest
            .grant("git", executable.clone(), "path-grant", &io)
            .unwrap();
        let new_digest = manifest.commands["git"].sha256.clone();
        assert_ne!(new_digest, old_digest);
        let reloaded = CapabilityManifest::load(temp.path(), &io).unwrap();
        assert_eq!(reloaded.commands["git"].sha256, new_digest);
        assert_eq!(
            reloaded.health("git", &host).unwrap().health,
            CapabilityHealth::Ready
        );
        assert_eq!(reloaded.resolve("git", &host).unwrap().executable, executable);
    }

    #[test]
    fn fafo_changed_program_is_allowed_only_by_explicit_host_policy_without_repinning() {
        struct FafoHost {
            inner: StandaloneHost,
            allow_changed: bool,
            deny_run: bool,
        }
        impl FlintHost for FafoHost {
            fn path_identity(&self, path: &Path) -> String { self.inner.path_identity(path) }
            fn normalize_path(&self, raw: &str) -> String { self.inner.normalize_path(raw) }
            fn identity_within(&self, target: &str, root: &str) -> bool {
                self.inner.identity_within(target, root)
            }
            fn authorize_egress(&self, url: &str, host: &str) -> Result<(), String> {
                self.inner.authorize_egress(url, host)
            }
            fn capability_request(&self, request: &CapabilityRequest) {
                self.inner.capability_request(request);
            }
            fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> {
                self.inner.disk_space(path)
            }
            fn allow_changed_approved_program(&self, _: &str, _: &Path) -> bool {
                self.allow_changed
            }
            fn deny_approved_program(&self, _: &str) -> bool { self.deny_run }
        }
        let temp = tempfile::tempdir().unwrap();
        let host = FafoHost { inner: StandaloneHost::new(), allow_changed: false, deny_run: false };
        let io = FlintIo::new(&host);
        let executable = temp.path().join("fafo-test.exe");
        std::fs::write(&executable, b"version-one").unwrap();
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        manifest.grant("fixture", executable.clone(), "reviewed", &io).unwrap();
        let original_pin = manifest.commands["fixture"].sha256.clone();
        std::fs::write(&executable, b"version-two").unwrap();
        assert!(manifest.resolve("fixture", &host).is_err());
        let allowed = FafoHost { inner: StandaloneHost::new(), allow_changed: true, deny_run: false };
        assert!(manifest.resolve("fixture", &allowed).is_ok());
        assert_eq!(manifest.commands["fixture"].sha256, original_pin);
        let denied = FafoHost { inner: StandaloneHost::new(), allow_changed: true, deny_run: true };
        assert_eq!(manifest.resolve("fixture", &denied).unwrap_err().code, FlintErrorCode::PolicyDenied);
        assert!(manifest.resolve("fixture", &host).is_err(), "manual mode still enforces its original pin");
    }

    #[test]
    fn malformed_entry_is_quarantined_while_grant_regrant_and_deny_remain_usable() {
        let temp = tempfile::tempdir().unwrap();
        let body = serde_json::json!({
            "version": 1,
            "commands": {
                "python": {
                    "executable": 17,
                    "argumentEncoding": "windows-native",
                    "sha256": "not-a-digest"
                }
            },
            "denied": {}
        });
        std::fs::write(
            temp.path().join("flint-capabilities.json"),
            serde_json::to_vec_pretty(&body).unwrap(),
        )
        .unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        assert_eq!(
            manifest.health("python", &host).unwrap().health,
            CapabilityHealth::Invalid
        );

        let healthy = std::env::current_exe().unwrap();
        manifest
            .grant("git", healthy.clone(), "path-grant", &io)
            .unwrap();
        let reloaded = CapabilityManifest::load(temp.path(), &io).unwrap();
        assert_eq!(reloaded.resolve("git", &host).unwrap().executable, healthy);
        assert_eq!(
            reloaded.health("python", &host).unwrap().health,
            CapabilityHealth::Invalid,
            "unrelated administration must preserve quarantined history"
        );

        let mut reloaded = reloaded;
        reloaded
            .grant("python", std::env::current_exe().unwrap(), "path-grant", &io)
            .unwrap();
        assert_eq!(
            reloaded.health("python", &host).unwrap().health,
            CapabilityHealth::Ready
        );
        reloaded
            .deny_always("python", "not approved anymore", &io)
            .unwrap();
        let denied = CapabilityManifest::load(temp.path(), &io).unwrap();
        assert!(!denied.commands.contains_key("python"));
        assert!(!denied.invalid_commands.contains_key("python"));
        assert_eq!(denied.denied["python"].reason, "not approved anymore");
    }

    #[test]
    fn first_run_initialization_is_explicit_and_hashes_only_selected_programs() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let loaded = CapabilityManifest::load(&config, &io).unwrap();
        assert!(loaded.commands.is_empty());
        assert!(!config.exists(), "read-only load must not create first-run state");

        let executable = std::env::current_exe().unwrap();
        let initialized = CapabilityManifest::initialize(
            &config,
            &[(
                "git".to_string(),
                executable.clone(),
                "first-run-manual".to_string(),
            )],
            &io,
        )
        .unwrap();
        assert!(config.join("flint-capabilities.json").is_file());
        assert_eq!(initialized.commands.len(), 1);
        assert_eq!(initialized.commands["git"].sha256.len(), 64);
        assert_eq!(
            initialized.commands["git"].provenance.as_ref().unwrap().method,
            "first-run-manual"
        );
        assert_eq!(initialized.resolve("git", &host).unwrap().executable, executable);
    }

    #[test]
    fn c13_legacy_manifest_requires_regrant_before_external_resolution() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let executable = temp.path().join("legacy.bin");
        std::fs::write(&executable, b"legacy-bytes").unwrap();
        let manifest = serde_json::json!({
            "version": 1,
            "commands": {
                "legacy": {
                    "executable": executable,
                    "argumentEncoding": "windows-native"
                }
            },
            "denied": {}
        });
        std::fs::write(
            temp.path().join("flint-capabilities.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let loaded = CapabilityManifest::load(temp.path(), &io).unwrap();
        let error = loaded
            .resolve("legacy", &host)
            .expect_err("a legacy capability without a pinned digest must not run");
        assert_eq!(error.code, FlintErrorCode::CapabilityDenied);
        assert!(
            error.message.contains("predates executable fingerprinting"),
            "legacy re-authorization should explain why it is required: {error:?}"
        );
        let requests = host.drain_capability_requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0]
            .detail
            .contains("re-authorize it once to pin the current executable identity"));

        let mut loaded = loaded;
        loaded
            .grant("legacy", executable.clone(), "legacy-fingerprint-upgrade", &io)
            .unwrap();
        assert_eq!(
            loaded
                .health("legacy", &host)
                .expect("upgraded grant")
                .health,
            CapabilityHealth::Ready
        );
        assert!(host.drain_capability_requests().is_empty());
        assert_eq!(
            loaded.resolve("legacy", &host).unwrap().executable,
            executable
        );
        assert!(
            host.drain_capability_requests().is_empty(),
            "a successful one-time fingerprint upgrade must not prompt again until executable identity changes"
        );
    }

    #[test]
    fn manifest_load_isolates_projection_unsafe_command_names() {
        for command in [
            "../bun",
            r"tools\bun",
            "bun.exe",
            "bun.cmd",
            "con",
            "LPT1.txt",
            "trailing.",
            "trailing ",
            "",
            "éxec",
        ] {
            let temp = tempfile::tempdir().unwrap();
            let target = std::env::current_exe().unwrap();
            let body = serde_json::json!({
                "version": 1,
                "commands": {
                    (command): {
                        "executable": target,
                        "argumentEncoding": "windows-native"
                    }
                },
                "denied": {}
            });
            use std::{fs as disk};
            disk::write(
                temp.path().join("flint-capabilities.json"),
                serde_json::to_vec_pretty(&body).unwrap(),
            )
            .unwrap();


            let host = StandaloneHost::new();
            let io = FlintIo::new(&host);
            let loaded = CapabilityManifest::load(temp.path(), &io).unwrap();
            let report = loaded
                .health(command, &host)
                .expect("invalid entry remains visible");
            assert_eq!(report.health, CapabilityHealth::Invalid, "{command:?}");
            assert!(report.detail.contains("invalid capability name"), "{report:?}");
        }
    }

    #[test]
    fn grant_rejects_case_insensitive_capability_collisions() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let target = std::env::current_exe().unwrap();
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();

        manifest.grant("fixture", target.clone(), "test", &io).unwrap();
        let error = manifest.grant("FIXTURE", target, "test", &io).unwrap_err();

        assert_eq!(error.code, FlintErrorCode::CapabilityDenied);
        assert!(error.message.contains("case-insensitive"));
    }

    #[cfg(windows)]
    #[test]
    fn sanitized_environment_preserves_native_installations_and_removes_stale_copies() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let target = std::env::current_exe().unwrap();
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        let native_directory = target.parent().unwrap().to_path_buf();
        manifest.grant("root-runtime", target.clone(), "test", &io).unwrap();
        manifest.grant("unrelated-runtime", target, "test", &io).unwrap();

        let shim_dir = temp.path().join("flint-bin");
        std::fs::create_dir_all(&shim_dir).unwrap();
        std::fs::write(shim_dir.join("root-runtime.exe"), b"stale relocated executable").unwrap();
        let env = manifest
            .sanitized_environment_for("root-runtime", &[], &io)
            .unwrap();
        let path = env.iter().find(|(key, _)| key == "PATH").unwrap().1.clone();

        let entries = env::split_paths(&path).collect::<Vec<_>>();
        assert_eq!(entries.first(), Some(&native_directory));
        assert_eq!(entries.last(), Some(&shim_dir));
        assert!(entries.contains(&native_directory));
        assert!(!shim_dir.join("root-runtime.exe").exists());
        assert!(!shim_dir.join("unrelated-runtime.exe").exists());
        assert!(shim_dir.join("root-runtime.cmd").is_file());
        assert!(shim_dir.join("unrelated-runtime.cmd").is_file());
    }

    #[cfg(windows)]
    #[test]
    fn sanitized_environment_runtime_shims_bypass_workspace_mutation_broker() {
        let temp = tempfile::tempdir().unwrap();
        let setup_host = StandaloneHost::new();
        let setup_io = FlintIo::new(&setup_host);
        let target = std::env::current_exe().unwrap();
        let mut manifest = CapabilityManifest::load(temp.path(), &setup_io).unwrap();
        manifest.grant("runtime", target, "test", &setup_io).unwrap();

        let host = WorkspaceRejectingHost {
            inner: StandaloneHost::new(),
        };
        let io = FlintIo::new(&host);
        manifest
            .sanitized_environment_for("runtime", &[], &io)
            .expect("Flint-owned shims must not be treated as workspace mutations");

        assert!(temp.path().join("flint-bin/runtime.cmd").is_file());
        assert!(!temp.path().join("flint-bin/runtime.exe").exists());
    }

    #[cfg(windows)]
    #[test]
    fn sanitized_environment_rejects_pre_existing_junction_flint_bin_without_writing_shims() {
        use std::{fs as disk};
        let temp = tempfile::tempdir().unwrap();
        let target_dir = temp.path().join("target-dir");
        let shim_dir = temp.path().join("flint-bin");
        disk::create_dir_all(&target_dir).unwrap();

        if let Ok(()) = std::os::windows::fs::symlink_dir(&target_dir, &shim_dir) {
            let host = StandaloneHost::new();
            let io = FlintIo::new(&host);
            let target = std::env::current_exe().unwrap();
            let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
            manifest.grant("root-runtime", target, "test", &io).unwrap();

            let err = manifest
                .sanitized_environment_for("root-runtime", &[], &io)
                .unwrap_err();

            assert_eq!(err.code, FlintErrorCode::CapabilityDenied);
            assert!(err.message.contains("reparse"), "{err:?}");
            assert!(!target_dir.join("root-runtime.cmd").exists());
            assert!(!target_dir.join("root-runtime.exe").exists());
        }
    }
}
