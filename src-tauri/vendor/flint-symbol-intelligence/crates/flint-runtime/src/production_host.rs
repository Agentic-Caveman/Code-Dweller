//! Configured standalone authority, not a second runtime or an installer grant.
//! File format: docs/policy/host-policy-v1.md. Injected hosts need not use this module.
use crate::host::{AuthorizationRequest, EventSink, HostError, PolicyDecision, PolicyEngine};
use crate::{FlintRuntime, LocalHost, LocalHostOptions};
use async_trait::async_trait;
use flint_core::{ErrorCode, FlintError, Steer};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PolicyProfile { Operator, Locked, Headless, TrustedWorkspace, Supervised }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum FilesystemMode { Os, Roots }
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all(serialize = "camelCase", deserialize = "snake_case"))]
struct FilesystemPolicy {
    mode: FilesystemMode,
    #[serde(default)] read_roots: Vec<PathBuf>,
    #[serde(default)] write_roots: Vec<PathBuf>,
    #[serde(default)] delete_roots: Vec<PathBuf>,
    #[serde(default)] temporary_roots: Vec<PathBuf>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum NetworkMode { Allow, Deny, Loopback, Origins }
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NetworkPolicy { mode: NetworkMode, #[serde(default)] origins: Vec<String> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ProcessMode { GrantedOnly }
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessPolicy { mode: ProcessMode }
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyFile {
    schema_version: u32,
    filesystem: FilesystemPolicy,
    network: NetworkPolicy,
    process: ProcessPolicy,
}

/// Immutable effective authority. Only trusted host/launcher code constructs it;
/// no command, project configuration or protocol request selects this policy.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostPolicyConfig {
    schema_version: u32,
    profile: PolicyProfile,
    authority_source: String,
    filesystem: FilesystemPolicy,
    network: NetworkPolicy,
    process: ProcessPolicy,
    stronger_containment: bool,
    protected_paths: Vec<PathBuf>,
    #[serde(skip)] workspace: PathBuf,
    #[serde(skip)] state: PathBuf,
}

fn invalid(message: impl Into<String>) -> FlintError {
    FlintError::new(ErrorCode::PolicyDenied, message).construct("host_policy")
}
fn canonical(path: &Path) -> Result<PathBuf, FlintError> {
    let path = crate::filesystem::canonicalize_for_create(path)
        .map_err(|error| invalid(format!("cannot resolve policy path {}: {error}", path.display())))?;
    // Existing ancestors are resolved before normalizing any nonexistent tail.
    Ok(crate::filesystem::lexically_normalize(&path))
}
fn canonical_roots(roots: &mut Vec<PathBuf>) -> Result<(), FlintError> {
    for root in roots.iter_mut() {
        if !root.is_absolute() { return Err(invalid("policy roots must be absolute")); }
        *root = canonical(root)?;
    }
    roots.sort(); roots.dedup(); Ok(())
}
fn normalize_origin(text: &str) -> Result<String, FlintError> {
    let url = url::Url::parse(text).map_err(|_| invalid("invalid network origin"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none()
        || !url.username().is_empty() || url.password().is_some()
        || url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err(invalid("network origins must be exact credential-free HTTP(S) origins without a path/query/fragment"));
    }
    Ok(url.origin().ascii_serialization())
}
use crate::policy::identity_starts_with as path_starts_with;
fn within(roots: &[PathBuf], path: &Path) -> bool { roots.iter().any(|root| path_starts_with(path, root)) }
fn root_subset(requested: &[PathBuf], ceiling: &[PathBuf]) -> bool {
    requested.iter().all(|path| within(ceiling, path))
}

impl HostPolicyConfig {
    pub fn load(profile: PolicyProfile, policy_file: Option<&Path>, workspace: &Path, state: &Path) -> Result<Self, FlintError> {
        if profile == PolicyProfile::Supervised {
            return Err(FlintError::new(ErrorCode::ApprovalRequired,
                "supervised profile is unavailable without a generalized trusted approval responder").construct("host_policy"));
        }
        let workspace = canonical(workspace)?;
        let state = canonical(state)?;
        let writable = profile == PolicyProfile::TrustedWorkspace;
        let mut filesystem = FilesystemPolicy {
            mode: if profile == PolicyProfile::Operator { FilesystemMode::Os } else { FilesystemMode::Roots },
            read_roots: if profile == PolicyProfile::Operator { vec![] } else { vec![workspace.clone()] },
            write_roots: if writable { vec![workspace.clone()] } else { vec![] },
            delete_roots: if writable { vec![workspace.clone()] } else { vec![] },
            temporary_roots: if writable { vec![workspace.clone()] } else { vec![] },
        };
        let mut network = NetworkPolicy { mode: if profile == PolicyProfile::Operator { NetworkMode::Allow } else { NetworkMode::Deny }, origins: vec![] };
        let process = ProcessPolicy { mode: ProcessMode::GrantedOnly };
        // Ordinary command effects may never administer these host-owned stores.
        // Symbol component data is separate managed state: install/repair still
        // request FileWrite on that path through the exact same PolicyEngine.
        let mut protected_paths = vec![
            state.join("capabilities-v1.json"), state.join("evidence"),
            state.join("policy"), state.join("grants"), state.join("trust"),
            state.join("secrets"), state.join("integrity"),
        ];
        if let Ok(executable) = std::env::current_exe() { protected_paths.push(canonical(&executable)?); }
        let mut authority_source = "compiled-direct-or-trusted-launcher-profile".to_string();
        if let Some(file) = policy_file {
            if !file.is_absolute() { return Err(invalid("--policy-file must be absolute")); }
            let file = file.canonicalize().map_err(|error| invalid(format!("cannot load explicit policy: {error}")))?;
            let size = std::fs::metadata(&file).map_err(|error| invalid(error.to_string()))?.len();
            if size > 1024 * 1024 { return Err(invalid("policy file exceeds 1 MiB limit")); }
            let bytes = std::fs::read(&file).map_err(|error| invalid(error.to_string()))?;
            let source = std::str::from_utf8(&bytes).map_err(|_| invalid("policy file must be UTF-8"))?;
            let mut selected: PolicyFile = toml::from_str(source).map_err(|error| invalid(format!("invalid explicit policy: {error}")))?;
            if selected.schema_version != 1 { return Err(invalid("unsupported host policy schema_version")); }
            if selected.process.mode != ProcessMode::GrantedOnly { return Err(invalid("process policy must remain granted-only")); }
            for roots in [&mut selected.filesystem.read_roots, &mut selected.filesystem.write_roots,
                &mut selected.filesystem.delete_roots, &mut selected.filesystem.temporary_roots] { canonical_roots(roots)?; }
            if selected.filesystem.mode == FilesystemMode::Os &&
                [&selected.filesystem.read_roots, &selected.filesystem.write_roots, &selected.filesystem.delete_roots, &selected.filesystem.temporary_roots].iter().any(|roots| !roots.is_empty()) {
                return Err(invalid("os filesystem mode must not specify roots"));
            }
            if profile != PolicyProfile::Operator && (selected.filesystem.mode != FilesystemMode::Roots
                || !root_subset(&selected.filesystem.read_roots, &filesystem.read_roots)
                || !root_subset(&selected.filesystem.write_roots, &filesystem.write_roots)
                || !root_subset(&selected.filesystem.delete_roots, &filesystem.delete_roots)
                || !root_subset(&selected.filesystem.temporary_roots, &filesystem.temporary_roots)) {
                return Err(invalid("explicit policy cannot widen a restricted filesystem profile"));
            }
            selected.network.origins = selected.network.origins.iter().map(|origin| normalize_origin(origin)).collect::<Result<Vec<_>, _>>()?;
            selected.network.origins.sort(); selected.network.origins.dedup();
            if selected.network.mode != NetworkMode::Origins && !selected.network.origins.is_empty() {
                return Err(invalid("origins may only be specified in origins network mode"));
            }
            if profile != PolicyProfile::Operator && selected.network.mode != NetworkMode::Deny {
                return Err(invalid("explicit policy cannot widen a restricted network profile"));
            }
            filesystem = selected.filesystem; network = selected.network;
            protected_paths.push(file.clone());
            authority_source = format!("explicit-policy-file:{}", file.display());
        }
        protected_paths = protected_paths.into_iter().map(|path| canonical(&path)).collect::<Result<Vec<_>, _>>()?;
        Ok(Self { schema_version: 1, profile, authority_source, filesystem, network, process,
            stronger_containment: false, protected_paths, workspace, state })
    }
    pub fn policy_engine(&self) -> Arc<dyn PolicyEngine> { Arc::new(self.clone()) }
    fn protected_mutation(&self, path: &Path) -> bool {
        self.protected_paths.iter().any(|protected| path_starts_with(path, protected) || path_starts_with(protected, path))
    }
    fn filesystem_allows(&self, path: &Path, effect: u8) -> bool {
        if path == Path::new("NUL") || path == Path::new("/dev/null") { return true; }
        let Ok(path) = canonical(path) else { return false; };
        if effect != 0 && self.protected_mutation(&path) { return false; }
        if self.filesystem.mode == FilesystemMode::Os { return true; }
        let roots = match effect { 0 => &self.filesystem.read_roots, 1 => &self.filesystem.write_roots, _ => &self.filesystem.delete_roots };
        within(roots, &path) || (effect != 0 && within(&self.filesystem.temporary_roots, &path))
    }
    fn network_allows(&self, text: &str) -> bool {
        let Ok(url) = url::Url::parse(text) else { return false; };
        if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() || url.host_str().is_none() { return false; }
        match self.network.mode {
            NetworkMode::Allow => true,
            NetworkMode::Deny => false,
            NetworkMode::Origins => self.network.origins.contains(&url.origin().ascii_serialization()),
            NetworkMode::Loopback => match url.host() {
                Some(url::Host::Domain(domain)) => domain == "localhost",
                Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                None => false,
            },
        }
    }
}
#[async_trait]
impl PolicyEngine for HostPolicyConfig {
    async fn evaluate(&self, request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        let network = matches!(&request, AuthorizationRequest::NetworkConnect { .. });
        let allowed = match request {
            AuthorizationRequest::FileRead { path, .. } => self.filesystem_allows(&path, 0),
            AuthorizationRequest::FileWrite { path, .. } => self.filesystem_allows(&path, 1),
            AuthorizationRequest::FileDelete { path, .. } => self.filesystem_allows(&path, 2),
            AuthorizationRequest::ArchiveExpand { source, destination, .. } => self.filesystem_allows(&source, 0) && self.filesystem_allows(&destination, 1),
            AuthorizationRequest::ExternalProcess { cwd, .. } => self.filesystem_allows(&cwd, 0),
            AuthorizationRequest::NetworkConnect { url, .. } => self.network_allows(&url),
        };
        Ok(if allowed { PolicyDecision::Allow } else { PolicyDecision::Deny {
            code: if network { ErrorCode::NetworkDenied } else { ErrorCode::PolicyDenied },
            reason: format!("effect denied by selected {:?} host policy", self.profile),
            steer: Some(Steer::new("ask_operator")),
        } })
    }
    fn policy_metadata(&self) -> Option<serde_json::Value> { serde_json::to_value(self).ok() }
}

/// Concrete standalone composition. Execution, integrity, capabilities, sinks,
/// mutation brokerage and process ownership are shared with the existing host.
pub struct ProductionHost { host: LocalHost, config: HostPolicyConfig }
impl ProductionHost {
    pub async fn open(options: LocalHostOptions, config: HostPolicyConfig) -> Result<Self, FlintError> {
        Self::open_with_event_tee(options, config, None).await
    }
    pub async fn open_with_event_tee(options: LocalHostOptions, config: HostPolicyConfig, tee: Option<Arc<dyn EventSink>>) -> Result<Self, FlintError> {
        if canonical(&options.workspace_root)? != config.workspace || canonical(&options.state_root)? != config.state {
            return Err(invalid("host options differ from the policy's bound workspace/state roots"));
        }
        let host = LocalHost::open_with_policy(options, config.policy_engine(), tee).await?;
        Ok(Self { host, config })
    }
    pub fn runtime(&self) -> &FlintRuntime { self.host.runtime() }
    pub fn effective_policy(&self) -> &HostPolicyConfig { &self.config }
}
