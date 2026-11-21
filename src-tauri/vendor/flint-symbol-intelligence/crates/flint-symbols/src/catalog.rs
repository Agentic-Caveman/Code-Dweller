//! Strict catalog parsing and selection per specification Section 14.1.
//!
//! The catalog selects identities; it never selects a mutable remote
//! endpoint. Every field is exact: unknown fields, symbolic versions,
//! wildcard values, mutable channels, unsafe paths, and unreviewed licenses
//! are rejected at parse time.

use crate::error::{SymbolError, SymbolErrorCode};
use crate::types::LanguageKey;
use serde::Serialize;
use std::collections::BTreeMap;

pub const CATALOG_SCHEMA_VERSION: u32 = 1;

/// Allowlisted component identifiers; anything else is rejected outright.
pub const ALLOWLISTED_COMPONENTS: &[&str] = &[
    "typescript-language-server",
    "pyright",
    "rust-analyzer",
    "gopls",
    "node-runtime",
    "typescript",
    "rust-toolchain",
    "go-toolchain",
];

/// Reviewed SPDX license expressions permitted in v1.
const REVIEWED_LICENSES: &[&str] = &[
    "MIT",
    "Apache-2.0",
    "Apache-2.0 OR MIT",
    "MIT OR Apache-2.0",
    "ISC",
    "BSD-3-Clause",
    "BSD-2-Clause",
    "MPL-2.0",
    "CC0-1.0",
];

/// Exact v1 target keys.
const KNOWN_TARGETS: &[&str] = &[
    "windows-x86_64",
    "linux-glibc-x86_64",
    "linux-glibc-aarch64",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogRecord {
    pub component_id: String,
    /// One supported v1 language, or `Shared` for runtime components.
    pub language: CatalogLanguage,
    pub server_version: String,
    pub adapter_version: u32,
    pub protocol_profile: String,
    pub target: String,
    pub artifact_source: ArtifactSource,
    pub manifest_sha256: String,
    pub entrypoint: String,
    pub argv: Vec<String>,
    /// Exact managed runtime identity where required (for example `node-runtime`).
    pub runtime_component: Option<String>,
    pub license: String,
    pub source_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogLanguage {
    Language(LanguageKey),
    Shared,
}

impl Serialize for CatalogLanguage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Language(language) => language.serialize(serializer),
            Self::Shared => serializer.serialize_str("shared"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case", tag = "kind", content = "url")]
pub enum ArtifactSource {
    /// Immutable HTTPS object at a catalog-trusted origin.
    Https(String),
    /// A verified local or offline bundle containing the exact object.
    OfflineBundle,
    /// A content-addressed in-memory fixture used by tests and hosts.
    InMemory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub schema_version: u32,
    #[serde(rename = "components")]
    pub records: Vec<CatalogRecord>,
}

impl Catalog {
    /// Select one executable record for a platform target. A record is
    /// executable only when its target and every runtime dependency match
    /// the current platform selection.
    pub fn select(
        &self,
        component_id: &str,
        target: &str,
    ) -> Result<&CatalogRecord, SymbolError> {
        let missing = |message: String| {
            SymbolError::new(SymbolErrorCode::ComponentMissing, message)
        };
        let record = self
            .records
            .iter()
            .find(|record| {
                record.component_id == component_id && record.target == target
            })
            .ok_or_else(|| {
                missing(format!(
                    "catalog has no record for {component_id} on {target}"
                ))
            })?;
        if let Some(runtime) = &record.runtime_component {
            if !self.records.iter().any(|dep| {
                dep.component_id == *runtime && dep.target == target
            }) {
                return Err(missing(format!(
                    "runtime dependency {runtime} has no record for {target}"
                )));
            }
        }
        Ok(record)
    }

    /// All records selecting one component across targets.
    pub fn records_for(&self, component_id: &str) -> Vec<&CatalogRecord> {
        self.records
            .iter()
            .filter(|record| record.component_id == component_id)
            .collect()
    }
}

fn invalid(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::RequestInvalid, message)
}

/// Parse a v1 catalog document strictly.
pub fn parse_catalog(document: &str) -> Result<Catalog, SymbolError> {
    let root: serde_json::Value = serde_json::from_str(document)
        .map_err(|error| invalid(format!("catalog is not valid JSON: {error}")))?;
    let object = root
        .as_object()
        .ok_or_else(|| invalid("catalog must be a JSON object"))?;
    if object.len() != 2 || !object.contains_key("schemaVersion") || !object.contains_key("components")
    {
        return Err(invalid("catalog allows exactly schemaVersion and components"));
    }
    let schema_version = object
        .get("schemaVersion")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| invalid("catalog.schemaVersion must be a positive integer"))?
        ;
    if schema_version != u64::from(CATALOG_SCHEMA_VERSION) {
        return Err(invalid(format!(
            "unsupported catalog schemaVersion {schema_version}"
        )));
    }
    let components = object
        .get("components")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| invalid("catalog.components must be an array"))?;

    let mut records = Vec::new();
    let mut seen = BTreeMap::new();
    for item in components {
        let record = parse_record(item)?;
        let key = (record.component_id.clone(), record.target.clone());
        if seen.insert(key, ()).is_some() {
            return Err(invalid(format!(
                "duplicate catalog record: {} on {}",
                record.component_id, record.target
            )));
        }
        records.push(record);
    }
    Ok(Catalog {
        schema_version: schema_version as u32,
        records,
    })
}

fn parse_record(value: &serde_json::Value) -> Result<CatalogRecord, SymbolError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("catalog record must be an object"))?;
    let get_str = |field: &str| -> Result<String, SymbolError> {
        object
            .get(field)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| invalid(format!("catalog record field {field} must be a string")))
    };

    for field in [
        "componentId",
        "language",
        "serverVersion",
        "adapterVersion",
        "protocolProfile",
        "target",
        "artifactSource",
        "manifestSha256",
        "entrypoint",
        "argv",
        "license",
        "sourceUrl",
    ] {
        if !object.contains_key(field) {
            return Err(invalid(format!("catalog record is missing {field}")));
        }
    }
    for field in object.keys() {
        if !matches!(
            field.as_str(),
            "componentId"
                | "language"
                | "serverVersion"
                | "adapterVersion"
                | "protocolProfile"
                | "target"
                | "artifactSource"
                | "manifestSha256"
                | "entrypoint"
                | "argv"
                | "runtimeComponent"
                | "license"
                | "sourceUrl"
        ) {
            return Err(invalid(format!("unknown catalog record field: {field}")));
        }
    }

    let component_id = get_str("componentId")?;
    if !ALLOWLISTED_COMPONENTS.contains(&component_id.as_str()) {
        return Err(invalid(format!("unknown componentId: {component_id}")));
    }
    let language_raw = get_str("language")?;
    let language = if language_raw == "shared" {
        CatalogLanguage::Shared
    } else {
        CatalogLanguage::Language(match language_raw.as_str() {
            "typescript" => LanguageKey::TypeScript,
            "python" => LanguageKey::Python,
            "rust" => LanguageKey::Rust,
            "go" => LanguageKey::Go,
            other => return Err(invalid(format!("unknown language: {other}"))),
        })
    };

    let server_version = get_str("serverVersion")?;
    validate_literal_version(&server_version)?;

    let adapter_version = object
        .get("adapterVersion")
        .and_then(serde_json::Value::as_u64)
        .filter(|version| *version > 0)
        .ok_or_else(|| invalid("adapterVersion must be a positive integer"))?
        as u32;

    let protocol_profile = get_str("protocolProfile")?;
    if protocol_profile.is_empty() {
        return Err(invalid("protocolProfile must not be empty"));
    }

    let target = get_str("target")?;
    if !KNOWN_TARGETS.contains(&target.as_str()) {
        return Err(invalid(format!("unknown target: {target}")));
    }

    let artifact_source_value = object.get("artifactSource").unwrap();
    let artifact_source = parse_artifact_source(artifact_source_value)?;

    let manifest_sha256 = get_str("manifestSha256")?;
    if !is_lower_hex_digest(&manifest_sha256) {
        return Err(invalid("manifestSha256 must be 64 lowercase hexadecimal digits"));
    }

    let entrypoint = get_str("entrypoint")?;
    validate_safe_relative_path(&entrypoint)?;

    let argv = object
        .get("argv")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| invalid("argv must be an array of strings"))?
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| invalid("argv entries must be strings"))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let runtime_component = match object.get("runtimeComponent") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| invalid("runtimeComponent must be a string"))?,
        ),
    };
    if let Some(runtime) = &runtime_component {
        if !ALLOWLISTED_COMPONENTS.contains(&runtime.as_str()) {
            return Err(invalid(format!(
                "unknown runtimeComponent dependency: {runtime}"
            )));
        }
        if *runtime == component_id {
            return Err(invalid("a component cannot depend on itself"));
        }
    }

    let license = get_str("license")?;
    if !REVIEWED_LICENSES.contains(&license.as_str()) {
        return Err(invalid(format!("unreviewed license: {license}")));
    }

    let source_url = get_str("sourceUrl")?;
    if !source_url.starts_with("https://") {
        return Err(invalid("sourceUrl must be an HTTPS canonical repository"));
    }

    Ok(CatalogRecord {
        component_id,
        language,
        server_version,
        adapter_version,
        protocol_profile,
        target,
        artifact_source,
        manifest_sha256,
        entrypoint,
        argv,
        runtime_component,
        license,
        source_url,
    })
}

fn parse_artifact_source(value: &serde_json::Value) -> Result<ArtifactSource, SymbolError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("artifactSource must be an object"))?;
    let kind = object
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| invalid("artifactSource.kind must be a string"))?;
    match kind {
        "https" => {
            let url = object
                .get("url")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| invalid("https artifactSource requires url"))?;
            if !url.starts_with("https://") {
                return Err(invalid("https artifactSource url must be HTTPS"));
            }
            if url.split('?').count() > 1 {
                return Err(invalid("https artifactSource url must not carry query parameters"));
            }
            Ok(ArtifactSource::Https(url.to_string()))
        }
        "offline-bundle" => Ok(ArtifactSource::OfflineBundle),
        "in-memory" => Ok(ArtifactSource::InMemory),
        other => Err(invalid(format!("unknown artifactSource kind: {other}"))),
    }
}

/// Literal immutable versions only: no ranges, channels, wildcards, or
/// floating labels like `latest`.
pub(crate) fn validate_literal_version(version: &str) -> Result<(), SymbolError> {
    if version.is_empty() {
        return Err(invalid("serverVersion must not be empty"));
    }
    let lowered = version.to_ascii_lowercase();
    if lowered == "latest" || lowered.ends_with("-latest") || lowered.ends_with("-snapshot") {
        return Err(invalid(format!("mutable version label: {version}")));
    }
    if version
        .chars()
        .any(|c| matches!(c, '^' | '~' | '*' | ' ' | '<' | '>' | '|' | ',' | 'x' | 'X'))
    {
        return Err(invalid(format!(
            "serverVersion must be a literal immutable version; got {version}"
        )));
    }
    let digits_start = version.strip_prefix('v').unwrap_or(version);
    if !digits_start.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return Err(invalid(format!(
            "serverVersion must start with a version number; got {version}"
        )));
    }
    Ok(())
}

/// Safe component-relative path: no absolute forms, `..`, backslashes, or
/// Windows device names.
pub(crate) fn validate_safe_relative_path(path: &str) -> Result<(), SymbolError> {
    if path.is_empty() {
        return Err(invalid("path must not be empty"));
    }
    if path.starts_with('/') || path.starts_with('\\') || path.contains('\\') {
        return Err(invalid(format!("unsafe path separator or absolute form: {path}")));
    }
    if path.contains(':') {
        return Err(invalid(format!("drive-qualified path rejected: {path}")));
    }
    for component in path.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Err(invalid(format!("unsafe path component in: {path}")));
        }
        if crate::manifest::is_windows_device_name(component) {
            return Err(invalid(format!("Windows device name in path: {path}")));
        }
    }
    Ok(())
}

pub(crate) fn is_lower_hex_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
