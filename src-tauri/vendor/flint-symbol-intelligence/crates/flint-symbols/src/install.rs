//! Provider-neutral verification and installed markers per specification
//! Sections 14.2 and 14.3.
//!
//! A provider yields exactly the catalog-selected manifest bytes before any
//! file is trusted. Verification order is fixed: manifest bytes hash against
//! the catalog pin, the manifest parses and agrees with the record, then the
//! artifact bytes hash against the manifest, and every unpacked file is
//! checked per-file before activation.

use crate::catalog::{ArtifactSource, CatalogRecord};
use crate::error::{SymbolError, SymbolErrorCode};
use crate::manifest::{
    digest_mismatch, parse_manifest, sha256_hex, validate_against_catalog, ComponentManifest,
};
use async_trait::async_trait;
use serde::Serialize;

/// Marker schema written beside an activated component.
pub const MARKER_SCHEMA_VERSION: u32 = 1;

#[async_trait]
pub trait ComponentArtifactProvider: Send + Sync {
    /// Fetch the exact manifest bytes selected by this catalog record.
    async fn fetch_manifest(&self, record: &CatalogRecord)
        -> Result<Vec<u8>, SymbolError>;
    /// Fetch the artifact bytes (archive or inline file set container).
    async fn fetch_artifact(&self, record: &CatalogRecord) -> Result<Vec<u8>, SymbolError>;
}

/// The fully verified pair ready for staging.
#[derive(Debug, Clone)]
pub struct VerifiedComponent {
    pub manifest: ComponentManifest,
    pub artifact: Vec<u8>,
}

/// Verify one component end to end through a provider. No filesystem effect
/// happens here; callers stage only after this returns.
pub async fn verify_component<P: ComponentArtifactProvider + ?Sized>(
    provider: &P,
    record: &CatalogRecord,
) -> Result<VerifiedComponent, SymbolError> {
    if matches!(record.artifact_source, ArtifactSource::Https(_)) {
        // Network admission is policy-gated at the host layer; the engine
        // only records that this record's origin claims remote delivery.
    }
    let manifest_bytes = provider.fetch_manifest(record).await?;
    let actual = sha256_hex(&manifest_bytes);
    if actual != record.manifest_sha256 {
        return Err(digest_mismatch(
            "manifest",
            &record.manifest_sha256,
            &actual,
        ));
    }
    let manifest_text = std::str::from_utf8(&manifest_bytes)
        .map_err(|_| SymbolError::new(SymbolErrorCode::ComponentInstallFailed, "manifest is not UTF-8"))?;
    let manifest = parse_manifest(manifest_text)?;
    validate_against_catalog(&manifest, record)?;
    let artifact = provider.fetch_artifact(record).await?;
    let actual = sha256_hex(&artifact);
    if actual != manifest.artifact_sha256 {
        return Err(digest_mismatch("artifact", &manifest.artifact_sha256, &actual));
    }
    if let Some(verification) = &manifest.source_verification {
        if !matches!(verification, crate::selection::SourceVerification::GoModule { .. }) {
            verification.verify_bytes(&artifact)?;
        }
    }
    Ok(VerifiedComponent {
        manifest,
        artifact,
    })
}

/// Check one unpacked file against its manifest entry. Returns the verified
/// content for staging.
pub fn verify_unpacked_file<'a>(
    manifest: &'a ComponentManifest,
    path: &str,
    content: &[u8],
) -> Result<&'a crate::manifest::FileEntry, SymbolError> {
    let map = manifest.file_map();
    let entry = map
        .get(path)
        .ok_or_else(|| {
            SymbolError::new(
                SymbolErrorCode::ComponentInstallFailed,
                format!("unpacked file not present in manifest: {path}"),
            )
        })?;
    if entry.size != content.len() as u64 {
        return Err(SymbolError::new(
            SymbolErrorCode::ComponentInstallFailed,
            format!("file size mismatch for {path}: manifest {}, got {}", entry.size, content.len()),
        ));
    }
    let actual = sha256_hex(content);
    if actual != entry.sha256 {
        return Err(digest_mismatch(&format!("file {path}"), &entry.sha256, &actual));
    }
    Ok(entry)
}

/// The immutable marker written after verification and removed only with the
/// component. Serialized deterministically so identical inputs produce
/// identical marker bytes regardless of provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(serde::Deserialize)]
pub struct InstalledMarker {
    pub schema_version: u32,
    pub component_id: String,
    pub server_version: String,
    pub target: String,
    pub catalog_manifest_sha256: String,
    /// Sorted file digests; ordering is part of the byte-stable contract.
    pub files: Vec<crate::manifest::FileEntry>,
    pub entrypoint: String,
    pub entrypoint_sha256: String,
    pub notices: Vec<String>,
    pub installed_at_unix_millis: u64,
    pub installer_version: u32,
}

impl InstalledMarker {
    pub fn from_manifest(
        manifest: &ComponentManifest,
        catalog_manifest_sha256: &str,
        installed_at_unix_millis: u64,
    ) -> Self {
        let mut files = manifest.files.clone();
        files.sort_by(|left, right| left.path.cmp(&right.path));
        Self {
            schema_version: MARKER_SCHEMA_VERSION,
            component_id: manifest.component_id.clone(),
            server_version: manifest.server_version.clone(),
            target: manifest.target.clone(),
            catalog_manifest_sha256: catalog_manifest_sha256.to_string(),
            files,
            entrypoint: manifest.entrypoint.clone(),
            entrypoint_sha256: manifest.entrypoint_sha256.clone(),
            notices: manifest.notices.clone(),
            installed_at_unix_millis,
            installer_version: 1,
        }
    }

    pub fn to_json_bytes(&self) -> Result<Vec<u8>, SymbolError> {
        serde_json::to_vec(self)
            .map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.to_string()))
    }
}

/// Re-verify an installed component against its marker. Any drift blocks
/// launch with `symbol_component_drift`.
pub fn verify_installed_against_marker<I>(
    marker: &InstalledMarker,
    read_file: I,
) -> Result<(), SymbolError>
where
    I: Fn(&str) -> Option<Vec<u8>>,
{
    for entry in &marker.files {
        let Some(content) = read_file(&entry.path) else {
            return Err(drift(format!(
                "installed file missing: {}",
                entry.path
            )));
        };
        if content.len() as u64 != entry.size {
            return Err(drift(format!("installed file size drift: {}", entry.path)));
        }
        let actual = sha256_hex(&content);
        if actual != entry.sha256 {
            return Err(drift(format!("installed file digest drift: {}", entry.path)));
        }
    }
    Ok(())
}

fn drift(message: String) -> SymbolError {
    SymbolError::new(SymbolErrorCode::ComponentDrift, message)
}

/// Decode standard base64 (used by inline file-set artifacts).
pub fn decode_base64(encoded: &str) -> Result<Vec<u8>, SymbolError> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|error| SymbolError::new(
            SymbolErrorCode::ComponentInstallFailed,
            format!("invalid base64 artifact content: {error}"),
        ))
}
