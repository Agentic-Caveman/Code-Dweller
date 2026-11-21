//! Component manifests and installed-state contracts per specification
//! Section 14.3.
//!
//! A manifest is a versioned canonical record of exactly what is installed:
//! every relative path with its SHA-256 and size, the entrypoint digest, the
//! archive format, and notice files. It is invalid if it carries an absolute
//! path, `..`, a platform device name, a duplicate normalized path, or an
//! identity that disagrees with the catalog.

use crate::catalog::CatalogRecord;
use crate::error::{SymbolError, SymbolErrorCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveFormat {
    TarXz,
    TarGzip,
    Gzip,
    Zip,
    Files,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EmbeddedFile {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileEntry {
    /// Safe component-relative path.
    pub path: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub executable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentManifest {
    pub schema_version: u32,
    pub component_id: String,
    pub server_version: String,
    pub target: String,
    pub source: String,
    pub artifact_sha256: String,
    pub source_verification: Option<crate::selection::SourceVerification>,
    pub archive_format: ArchiveFormat,
    /// Extraction root inside the component directory; v1 requires ".".
    pub extraction_root: String,
    pub archive_root: String,
    pub layout: crate::selection::InstallLayout,
    pub embedded_files: Vec<EmbeddedFile>,
    pub files: Vec<FileEntry>,
    pub entrypoint: String,
    pub entrypoint_sha256: String,
    pub notices: Vec<String>,
}

impl ComponentManifest {
    pub fn file_map(&self) -> BTreeMap<&str, &FileEntry> {
        self.files
            .iter()
            .map(|entry| (entry.path.as_str(), entry))
            .collect()
    }
}

fn invalid(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::RequestInvalid, message)
}

/// Windows reserved device names rejected in any path component.
pub fn is_windows_device_name(component: &str) -> bool {
    let upper = component
        .split('.')
        .next()
        .unwrap_or(component)
        .to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    )
}

/// Parse a manifest document strictly.
pub fn parse_manifest(document: &str) -> Result<ComponentManifest, SymbolError> {
    let root: serde_json::Value = serde_json::from_str(document)
        .map_err(|error| invalid(format!("manifest is not valid JSON: {error}")))?;
    let object = root
        .as_object()
        .ok_or_else(|| invalid("manifest must be a JSON object"))?;
    for field in [
        "schemaVersion",
        "componentId",
        "serverVersion",
        "target",
        "source",
        "artifactSha256",
        "archiveFormat",
        "extractionRoot",
        "files",
        "entrypoint",
        "entrypointSha256",
        "notices",
    ] {
        if !object.contains_key(field) {
            return Err(invalid(format!("manifest is missing {field}")));
        }
    }
    for field in object.keys() {
        if !matches!(
            field.as_str(),
            "schemaVersion"
                | "componentId"
                | "serverVersion"
                | "target"
                | "source"
                | "artifactSha256"
                | "sourceVerification"
                | "archiveFormat"
                | "extractionRoot"
                | "archiveRoot"
                | "layout"
                | "embeddedFiles"
                | "files"
                | "entrypoint"
                | "entrypointSha256"
                | "notices"
        ) {
            return Err(invalid(format!("unknown manifest field: {field}")));
        }
    }
    let schema_version = object
        .get("schemaVersion")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| invalid("manifest.schemaVersion must be a positive integer"))?;
    if schema_version != u64::from(MANIFEST_SCHEMA_VERSION) {
        return Err(invalid(format!(
            "unsupported manifest schemaVersion {schema_version}"
        )));
    }
    let get_str = |field: &str| -> Result<String, SymbolError> {
        object
            .get(field)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| invalid(format!("manifest.{field} must be a string")))
    };
    let component_id = get_str("componentId")?;
    let server_version = get_str("serverVersion")?;
    crate::catalog::validate_literal_version(&server_version)?;
    let target = get_str("target")?;
    let source = get_str("source")?;
    let artifact_sha256 = get_str("artifactSha256")?;
    if !crate::catalog::is_lower_hex_digest(&artifact_sha256) {
        return Err(invalid("artifactSha256 must be 64 lowercase hex digits"));
    }
    let source_verification = object.get("sourceVerification")
        .map(|value| serde_json::from_value(value.clone())).transpose()
        .map_err(|error| invalid(format!("invalid source verification: {error}")))?.flatten();

    let archive_format = match get_str("archiveFormat")?.as_str() {
        "tar_xz" | "tar-xz" => ArchiveFormat::TarXz,
        "tar_gzip" => ArchiveFormat::TarGzip,
        "gzip" => ArchiveFormat::Gzip,
        "zip" => ArchiveFormat::Zip,
        "files" => ArchiveFormat::Files,
        other => return Err(invalid(format!("unknown archiveFormat: {other}"))),
    };
    let extraction_root = get_str("extractionRoot")?;
    if extraction_root != "." {
        return Err(invalid("v1 extractionRoot must be \".\""));
    }
    let archive_root = match object.get("archiveRoot") {
        None => ".".to_string(),
        Some(value) => value.as_str().ok_or_else(|| invalid("archiveRoot must be a string"))?.to_string(),
    };
    if archive_root != "." { crate::catalog::validate_safe_relative_path(&archive_root)?; }
    let layout = object.get("layout").map(|value| serde_json::from_value(value.clone()))
        .transpose().map_err(|error| invalid(format!("invalid component layout: {error}")))?
        .unwrap_or(crate::selection::InstallLayout::Preserve);
    if layout == crate::selection::InstallLayout::BuildGoModule
        || (layout == crate::selection::InstallLayout::StripRoot && archive_root == ".")
        || (layout == crate::selection::InstallLayout::RustPayloads
            && (component_id != "rust-toolchain" || archive_format != ArchiveFormat::TarXz)) {
        return Err(invalid("invalid installed component layout"));
    }
    let embedded_files: Vec<EmbeddedFile> = object.get("embeddedFiles")
        .map(|value| serde_json::from_value(value.clone())).transpose()
        .map_err(|error| invalid(format!("invalid embedded files: {error}")))?.unwrap_or_default();
    if embedded_files.len() > 64 || embedded_files.iter().map(|file| file.content.len()).sum::<usize>() > 8 * 1024 * 1024 {
        return Err(invalid("embedded notice limit exceeded"));
    }

    let mut seen_normalized = BTreeMap::new();
    let mut files = Vec::new();
    let items = object
        .get("files")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| invalid("manifest.files must be an array"))?;
    for item in items {
        let entry = item
            .as_object()
            .ok_or_else(|| invalid("manifest.files entries must be objects"))?;
        if entry.keys().any(|key| !matches!(key.as_str(), "path" | "sha256" | "size" | "executable")) {
            return Err(invalid("unknown manifest file field"));
        }
        let path = entry
            .get("path")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| invalid("file entries require a path string"))?;
        crate::catalog::validate_safe_relative_path(path)?;
        // Duplicate normalized paths (case-folded) are rejected.
        let normalized = path.to_ascii_lowercase();
        if seen_normalized.insert(normalized, ()).is_some() {
            return Err(invalid(format!("duplicate normalized file path: {path}")));
        }
        let sha256 = entry
            .get("sha256")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| invalid("file entries require sha256"))?;
        if !crate::catalog::is_lower_hex_digest(sha256) {
            return Err(invalid(format!("file entry has invalid sha256: {path}")));
        }
        let size = entry
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| invalid("file entries require size"))?;
        files.push(FileEntry {
            path: path.to_string(),
            sha256: sha256.to_string(),
            size,
            executable: match entry.get("executable") {
                Some(value) => value.as_bool().ok_or_else(|| invalid("file executable must be boolean"))?,
                None => false,
            },
        });
    }

    let entrypoint = get_str("entrypoint")?;
    crate::catalog::validate_safe_relative_path(&entrypoint)?;
    let entrypoint_sha256 = get_str("entrypointSha256")?;
    if !crate::catalog::is_lower_hex_digest(&entrypoint_sha256) {
        return Err(invalid("entrypointSha256 must be 64 lowercase hex digits"));
    }
    let notices = object
        .get("notices")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| invalid("manifest.notices must be an array"))?
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| invalid("notice entries must be strings"))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let manifest = ComponentManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        component_id,
        server_version,
        target,
        source,
        artifact_sha256,
        source_verification,
        archive_format,
        extraction_root,
        archive_root,
        layout,
        embedded_files,
        files,
        entrypoint,
        entrypoint_sha256,
        notices,
    };
    validate_entrypoint(&manifest)?;
    let mut embedded_paths = std::collections::BTreeSet::new();
    for embedded in &manifest.embedded_files {
        if !manifest.notices.contains(&embedded.path) || embedded.content.is_empty() {
            return Err(invalid("embeddedFiles must contain nonempty declared notices"));
        }
        crate::catalog::validate_safe_relative_path(&embedded.path)?;
        if !embedded_paths.insert(embedded.path.to_ascii_lowercase()) {
            return Err(invalid("duplicate embedded component file"));
        }
        let map = manifest.file_map();
        let file = map.get(embedded.path.as_str()).ok_or_else(|| invalid("embedded file is absent from inventory"))?;
        if file.size != embedded.content.len() as u64 || file.sha256 != sha256_hex(embedded.content.as_bytes()) {
            return Err(invalid("embedded file disagrees with its inventory"));
        }
    }
    Ok(manifest)
}

/// The entrypoint must be one of the installed files and its recorded digest
/// must agree.
fn validate_entrypoint(manifest: &ComponentManifest) -> Result<(), SymbolError> {
    let map = manifest.file_map();
    if manifest.notices.is_empty() { return Err(invalid("component notices are required")); }
    for notice in &manifest.notices {
        crate::catalog::validate_safe_relative_path(notice)?;
        if !map.contains_key(notice.as_str()) { return Err(invalid("notice is absent from the file inventory")); }
    }
    let entry = map
        .get(manifest.entrypoint.as_str())
        .ok_or_else(|| {
            invalid(format!(
                "entrypoint {} is not an installed file",
                manifest.entrypoint
            ))
        })?;
    if entry.sha256 != manifest.entrypoint_sha256 {
        return Err(invalid("entrypointSha256 disagrees with the file entry"));
    }
    Ok(())
}

/// The manifest must agree with the catalog record that selected it.
pub fn validate_against_catalog(
    manifest: &ComponentManifest,
    record: &CatalogRecord,
) -> Result<(), SymbolError> {
    if manifest.component_id != record.component_id {
        return Err(invalid("manifest componentId disagrees with the catalog"));
    }
    if manifest.server_version != record.server_version {
        return Err(invalid("manifest serverVersion disagrees with the catalog"));
    }
    if manifest.target != record.target {
        return Err(invalid("manifest target disagrees with the catalog"));
    }
    if manifest.entrypoint != record.entrypoint {
        return Err(invalid("manifest entrypoint disagrees with the catalog"));
    }
    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// Typed digest mismatch used across artifact, manifest, and file checks.
pub(crate) fn digest_mismatch(kind: &str, expected: &str, actual: &str) -> SymbolError {
    SymbolError::new(
        SymbolErrorCode::ComponentInstallFailed,
        format!("{kind} digest mismatch: expected {expected}, calculated {actual}"),
    )
}
