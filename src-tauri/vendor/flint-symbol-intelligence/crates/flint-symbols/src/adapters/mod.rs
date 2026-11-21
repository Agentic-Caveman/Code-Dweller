//! Exact, declarative v1 language adapter profiles.

mod go;
mod python;
mod rust;
mod typescript;

use crate::{
    ExpectedNotification, LanguageKey, LanguageSessionConfig, ServerCapability, SymbolError,
    SymbolErrorCode, SymbolProcessSpec,
};
use crate::tools::ServerIdentity;
use flint_core::CanonicalProjectIdentity;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const ADAPTER_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedComponent {
    pub component_id: String,
    pub version: String,
    pub target: String,
    pub root: PathBuf,
    pub entrypoint: PathBuf,
    pub entrypoint_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedChildCapability {
    pub capability_id: String,
    pub version: String,
    pub executable: PathBuf,
    pub executable_sha256: String,
}

/// Independently verified native executable from the system PATH. This is not
/// a managed catalog component, and its upstream version has not been proved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalServerExecutable {
    pub executable: PathBuf,
    pub executable_sha256: String,
}

#[derive(Debug, Clone)]
pub struct AdapterInputs {
    pub project_root: PathBuf,
    pub target: String,
    pub components: BTreeMap<String, ResolvedComponent>,
    pub child_capabilities: BTreeMap<String, ResolvedChildCapability>,
    /// Empty for the pinned Code Dweller catalog. Custom mode supplies the
    /// exact versions selected by its verified catalog.
    pub component_versions: BTreeMap<String, String>,
    pub catalog_version: String,
    pub policy_fingerprint: String,
    pub settings_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentRequirement {
    pub component_id: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterSupport {
    pub overview: bool,
    pub find: bool,
    pub references: bool,
    pub rename: bool,
}

impl AdapterSupport {
    fn all_v1_tools() -> Self {
        Self {
            overview: true,
            find: true,
            references: true,
            rename: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterProfile {
    pub adapter_version: u32,
    pub language: LanguageKey,
    pub components: Vec<ComponentRequirement>,
    pub process: SymbolProcessSpec,
    pub server: ServerIdentity,
    pub initialization_options: Value,
    pub server_configuration: Value,
    pub workspace_folders: Value,
    pub required_capabilities: Vec<ServerCapability>,
    pub optional_capabilities: Vec<ServerCapability>,
    pub expected_notifications: Vec<ExpectedNotification>,
    pub markers: Vec<String>,
    pub extensions: Vec<String>,
    pub filters: Vec<String>,
    pub child_capabilities: Vec<String>,
    pub gaps: Vec<String>,
    pub support: AdapterSupport,
    pub catalog_version: String,
    pub policy_fingerprint: String,
    pub settings_fingerprint: String,
}

impl AdapterProfile {
    pub fn into_session_config(
        self,
        project: CanonicalProjectIdentity,
        operation_id: impl Into<String>,
    ) -> LanguageSessionConfig {
        LanguageSessionConfig {
            project,
            language: self.language,
            process: self.process,
            initialization_options: self.initialization_options,
            server_configuration: self.server_configuration,
            workspace_folders: self.workspace_folders,
            required_capabilities: self.required_capabilities,
            optional_capabilities: self.optional_capabilities,
            expected_notifications: self.expected_notifications,
            initial_gaps: self.gaps,
            child_capabilities: self.child_capabilities,
            adapter_version: self.adapter_version,
            server_identity: self.server,
            catalog_version: self.catalog_version,
            policy_fingerprint: self.policy_fingerprint,
            settings_fingerprint: self.settings_fingerprint,
            operation_id: operation_id.into(),
        }
    }
}

pub fn adapter_for(language: LanguageKey, inputs: &AdapterInputs) -> Result<AdapterProfile, SymbolError> {
    if !inputs.project_root.is_absolute() {
        return Err(drift("adapter project root must be absolute"));
    }
    if !matches!(
        inputs.target.as_str(),
        "windows-x86_64" | "linux-glibc-x86_64" | "linux-glibc-aarch64"
    ) {
        return Err(drift("adapter target is outside the v1 matrix"));
    }
    match language {
        LanguageKey::TypeScript => typescript::profile(inputs),
        LanguageKey::Python => python::profile(inputs),
        LanguageKey::Rust => rust::profile(inputs),
        LanguageKey::Go => go::profile(inputs),
    }
}

/// Build the same restricted Rust/Go adapter around a host-discovered native
/// server. The host must verify its bytes and authorize execution separately.
pub fn adapter_for_external(
    language: LanguageKey,
    inputs: &AdapterInputs,
    external: &ExternalServerExecutable,
) -> Result<AdapterProfile, SymbolError> {
    if !inputs.project_root.is_absolute()
        || !external.executable.is_absolute()
        || !valid_digest(&external.executable_sha256)
    {
        return Err(drift("external server identity must contain an absolute path and SHA-256"));
    }
    if !matches!(
        inputs.target.as_str(),
        "windows-x86_64" | "linux-glibc-x86_64" | "linux-glibc-aarch64"
    ) {
        return Err(drift("adapter target is outside the v1 matrix"));
    }
    let mut profile = match language {
        LanguageKey::Rust => rust::profile_external(inputs, external)?,
        LanguageKey::Go => go::profile_external(inputs, external)?,
        _ => return Err(drift("external native servers are supported only for Rust and Go")),
    };
    // A system executable does not inherit the embedded catalog's provenance.
    // Keep its identity in evidence/cache keys without inventing a version.
    profile.catalog_version = format!("system-path-sha256:{}", external.executable_sha256);
    profile.gaps.push("system_server_version_unverified".into());
    Ok(profile)
}

fn component<'a>(
    inputs: &'a AdapterInputs,
    id: &str,
    version: &str,
    entrypoint: &str,
) -> Result<&'a ResolvedComponent, SymbolError> {
    let component = inputs
        .components
        .get(id)
        .ok_or_else(|| SymbolError::new(SymbolErrorCode::ComponentMissing, format!("managed component missing: {id}")))?;
    let valid = component.component_id == id
        && component.version == version
        && component.target == inputs.target
        && component.root.is_absolute()
        && component.entrypoint.is_absolute()
        && component.entrypoint.starts_with(&component.root)
        && component
            .entrypoint
            .strip_prefix(&component.root)
            .is_ok_and(|relative| relative == Path::new(entrypoint))
        && valid_digest(&component.entrypoint_sha256);
    if !valid {
        return Err(drift(format!("managed component identity drift: {id}")));
    }
    Ok(component)
}

pub(super) fn component_version(inputs: &AdapterInputs, id: &str, managed: &str) -> String {
    inputs
        .component_versions
        .get(id)
        .cloned()
        .unwrap_or_else(|| managed.to_string())
}

fn child<'a>(
    inputs: &'a AdapterInputs,
    id: &str,
    version: &str,
) -> Result<Option<&'a ResolvedChildCapability>, SymbolError> {
    let Some(child) = inputs.child_capabilities.get(id) else {
        return Ok(None);
    };
    if child.capability_id != id
        || child.version != version
        || !child.executable.is_absolute()
        || !valid_digest(&child.executable_sha256)
    {
        return Err(drift(format!("managed child capability drift: {id}")));
    }
    Ok(Some(child))
}

fn controlled_path(children: &[&ResolvedChildCapability]) -> Result<String, SymbolError> {
    let Some(first) = children.first() else {
        return Ok(String::new());
    };
    let parent = first
        .executable
        .parent()
        .ok_or_else(|| drift("managed child shim has no parent"))?;
    if children.iter().any(|child| child.executable.parent() != Some(parent)) {
        return Err(drift("managed child shims must share one controlled directory"));
    }
    Ok(parent.to_string_lossy().into_owned())
}

fn requirements(items: &[(&str, &str)]) -> Vec<ComponentRequirement> {
    items
        .iter()
        .map(|(component_id, version)| ComponentRequirement {
            component_id: (*component_id).into(),
            version: (*version).into(),
        })
        .collect()
}

fn server_identity(component: &ResolvedComponent) -> ServerIdentity {
    ServerIdentity {
        component_id: component.component_id.clone(),
        version: component.version.clone(),
        entrypoint_sha256: component.entrypoint_sha256.clone(),
    }
}

fn base_profile(language: LanguageKey, inputs: &AdapterInputs) -> AdapterProfile {
    AdapterProfile {
        adapter_version: ADAPTER_VERSION,
        language,
        components: Vec::new(),
        process: SymbolProcessSpec {
            executable: PathBuf::new(),
            args: Vec::new(),
            working_directory: inputs.project_root.clone(),
            environment: BTreeMap::new(),
        },
        server: ServerIdentity {
            component_id: String::new(),
            version: String::new(),
            entrypoint_sha256: String::new(),
        },
        initialization_options: Value::Null,
        server_configuration: Value::Array(Vec::new()),
        workspace_folders: serde_json::json!([{
            "uri": file_uri(&inputs.project_root),
            "name": inputs.project_root.file_name().and_then(|name| name.to_str()).unwrap_or("project")
        }]),
        required_capabilities: vec![
            ServerCapability::DocumentSymbols,
            ServerCapability::References,
            ServerCapability::Rename,
            ServerCapability::PrepareRename,
        ],
        optional_capabilities: vec![ServerCapability::WorkspaceSymbols],
        expected_notifications: Vec::new(),
        markers: Vec::new(),
        extensions: Vec::new(),
        filters: Vec::new(),
        child_capabilities: Vec::new(),
        gaps: Vec::new(),
        support: AdapterSupport::all_v1_tools(),
        catalog_version: inputs.catalog_version.clone(),
        policy_fingerprint: inputs.policy_fingerprint.clone(),
        settings_fingerprint: inputs.settings_fingerprint.clone(),
    }
}

fn file_uri(path: &Path) -> String {
    // Canonical Windows paths carry an OS namespace prefix, not a URI query.
    let path = path.to_string_lossy().replace('\\', "/");
    if let Some(unc) = path.strip_prefix("//?/UNC/") {
        format!("file://{unc}")
    } else {
        let path = path.strip_prefix("//?/").unwrap_or(&path);
        format!("file:///{}", path.trim_start_matches('/'))
    }
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn drift(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::ComponentDrift, message)
}

#[cfg(test)]
mod workspace_uri_tests {
    use super::file_uri;
    use std::path::Path;

    #[test]
    fn workspace_uri_removes_windows_namespace_prefix() {
        for (path, expected) in [
            ("//?/C:/project", "file:///C:/project"),
            ("//?/UNC/server/share/project", "file://server/share/project"),
            ("C:/project", "file:///C:/project"),
            ("/home/user/project", "file:///home/user/project"),
        ] {
            assert_eq!(file_uri(Path::new(path)), expected);
        }
        assert_eq!(file_uri(Path::new(r"\\?\C:\project")), "file:///C:/project");
    }
}
