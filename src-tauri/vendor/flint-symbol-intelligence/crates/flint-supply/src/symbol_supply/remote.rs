//! Default release delivery: versions come only from the compiled catalog;
//! manifests are content-addressed objects in the planned immutable release.
use super::*;
use crate::host::PolicyEngine;
use std::sync::Mutex;

pub const SYMBOL_COMPONENT_RELEASE_ORIGIN: &str =
    "https://dl.agenticcaveman.com/flint/symbol-components-v1.0.0";

/// No local fallback, mutable remote catalog, user-selected origin or separate
/// network policy. Every request consults the existing embedding host policy.
pub struct RemoteReleaseProvider<'a> {
    policy: &'a dyn PolicyEngine,
    execution_id: &'a str,
    manifests: Mutex<BTreeMap<String, Vec<u8>>>,
}
impl<'a> RemoteReleaseProvider<'a> {
    pub fn new(policy: &'a dyn PolicyEngine, execution_id: &'a str) -> Self {
        Self {
            policy,
            execution_id,
            manifests: Mutex::new(BTreeMap::new()),
        }
    }

    async fn manifest(
        &self,
        record: &CatalogRecord,
    ) -> Result<(Vec<u8>, ComponentManifest), SymbolError> {
        let cached = self
            .manifests
            .lock()
            .map_err(|_| internal("manifest cache poisoned"))?
            .get(&record.manifest_sha256)
            .cloned();
        let bytes = match cached {
            Some(bytes) => bytes,
            None => {
                let url = manifest_url(record)?;
                let bytes = super::https::download_pinned(
                    self.policy,
                    self.execution_id,
                    &url,
                    DOCUMENT_READ_LIMIT,
                    &record.manifest_sha256,
                )
                .await?;
                // Validate before caching, and validate the identity on cache hits too.
                decode_manifest(record, &bytes)?;
                self.manifests
                    .lock()
                    .map_err(|_| internal("manifest cache poisoned"))?
                    .insert(record.manifest_sha256.clone(), bytes.clone());
                bytes
            }
        };
        let manifest = decode_manifest(record, &bytes)?;
        Ok((bytes, manifest))
    }
}

fn manifest_url(record: &CatalogRecord) -> Result<String, SymbolError> {
    let pin = &record.manifest_sha256;
    if pin.len() != 64
        || !pin
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(invalid("invalid manifest pin"));
    }
    Ok(format!(
        "{SYMBOL_COMPONENT_RELEASE_ORIGIN}/manifest-{pin}.json"
    ))
}
fn decode_manifest(record: &CatalogRecord, bytes: &[u8]) -> Result<ComponentManifest, SymbolError> {
    if bytes.len() as u64 > DOCUMENT_READ_LIMIT || sha256_hex(bytes) != record.manifest_sha256 {
        return Err(drift_error(
            "downloaded manifest does not match the embedded catalog pin",
        ));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("manifest is not UTF-8"))?;
    let manifest = parse_manifest(text).map_err(|e| invalid(e.message))?;
    validate_against_catalog(&manifest, record).map_err(|e| invalid(e.message))?;
    Ok(manifest)
}

#[async_trait::async_trait]
impl ComponentArtifactProvider for RemoteReleaseProvider<'_> {
    async fn fetch_manifest(&self, record: &CatalogRecord) -> Result<Vec<u8>, SymbolError> {
        Ok(self.manifest(record).await?.0)
    }
    async fn fetch_artifact(&self, record: &CatalogRecord) -> Result<Vec<u8>, SymbolError> {
        let flint_symbols::ArtifactSource::Https(url) = &record.artifact_source else {
            return Err(missing(
                "catalog record is offline-only; choose offline installation explicitly",
            ));
        };
        let (_, manifest) = self.manifest(record).await?;
        super::https::download_pinned(
            self.policy,
            self.execution_id,
            url,
            ARTIFACT_READ_LIMIT,
            &manifest.artifact_sha256,
        )
        .await
    }
}

fn require_https_closure(
    catalog: &Catalog,
    language: LanguageKey,
    target: &str,
) -> Result<(), SymbolError> {
    // Complete delivery-mode preflight before the first manifest request.
    for component in closure_components(language) {
        if !matches!(
            catalog.select(component, target)?.artifact_source,
            flint_symbols::ArtifactSource::Https(_)
        ) {
            return Err(missing(format!(
                "{component} is offline-only; no HTTPS dependency installation was started"
            )));
        }
    }
    Ok(())
}

/// Operator-only supply using the embedded catalog and release-published exact
/// manifests. Calling this API grants no network or managed-state authority;
/// hosts authorize managed mutation before calling it, and provide their policy.
pub async fn supply_language_release_https(
    state_root: &Path,
    language: LanguageKey,
    policy: &dyn PolicyEngine,
    now_unix_millis: u64,
    repair: bool,
) -> Result<Vec<InstalledMarker>, SymbolError> {
    let active = load_active_catalog(None)?;
    let text = std::str::from_utf8(&active.bytes).map_err(|_| invalid("catalog is not UTF-8"))?;
    let target = native_symbol_target()
        .ok_or_else(|| missing("no reviewed component target matches this host"))?;
    let provider = RemoteReleaseProvider::new(policy, "symbol-component-supply");
    require_https_closure(&active.catalog, language, target)?;
    for component in closure_components(language) {
        provider
            .fetch_manifest(active.catalog.select(component, target)?)
            .await?;
    }
    let mut markers = Vec::new();
    for component in closure_components(language) {
        let record = active.catalog.select(component, target)?;
        let manifest_bytes = provider.fetch_manifest(record).await?;
        let verified = flint_symbols::verify_component(&provider, record).await?;
        let supplied = super::https::VerifiedDownload {
            record: record.clone(),
            manifest_bytes,
            artifact: Mutex::new(Some(verified.artifact)),
        };
        markers.push(if repair {
            repair_selected(state_root, text, record, &supplied, now_unix_millis).await?
        } else {
            install_selected(state_root, text, record, &supplied, now_unix_millis).await?
        });
    }
    publish_active_catalog(state_root, &active.bytes)?;
    Ok(markers)
}

/// Supply only missing server requirements, retaining verified shared components.
pub async fn supply_required_language_release_https(
    state_root: &Path,
    language: LanguageKey,
    policy: &dyn PolicyEngine,
    now_unix_millis: u64,
    repair: bool,
) -> Result<Vec<InstalledMarker>, SymbolError> {
    let active = load_active_catalog(None)?;
    let text = std::str::from_utf8(&active.bytes).map_err(|_| invalid("catalog is not UTF-8"))?;
    let target = native_symbol_target()
        .ok_or_else(|| missing("no reviewed component target matches this host"))?;
    let installer = crate::symbol_host::ComponentInstaller::new(state_root);
    let provider = RemoteReleaseProvider::new(policy, "symbol-component-supply");
    let mut missing_records = Vec::new();
    for id in required_components(language) {
        let record = active.catalog.select(id, target)?;
        let dir = installer.component_dir(&record.component_id, &record.server_version, &record.target);
        if dir.join("flint-marker.json").is_file() {
            match resolve_installed(state_root, record) {
                Ok(_) if !repair => continue,
                Ok(_) => {},
                Err(error) if error.code == SymbolErrorCode::ComponentDrift => {},
                Err(error) => return Err(error),
            }
        }
        if !matches!(record.artifact_source, flint_symbols::ArtifactSource::Https(_)) {
            return Err(missing(format!("{id} cannot be installed from the release catalog")));
        }
        missing_records.push(record);
    }
    for record in &missing_records {
        provider.fetch_manifest(record).await?;
    }
    let mut markers = Vec::new();
    for record in missing_records {
        let manifest_bytes = provider.fetch_manifest(record).await?;
        let verified = flint_symbols::verify_component(&provider, record).await?;
        let supplied = super::https::VerifiedDownload {
            record: record.clone(),
            manifest_bytes,
            artifact: Mutex::new(Some(verified.artifact)),
        };
        markers.push(if installer.component_dir(&record.component_id, &record.server_version, &record.target).join("flint-marker.json").is_file() {
            repair_selected(state_root, text, record, &supplied, now_unix_millis).await?
        } else {
            install_selected(state_root, text, record, &supplied, now_unix_millis).await?
        });
    }
    if !markers.is_empty() {
        publish_active_catalog(state_root, &active.bytes)?;
    }
    Ok(markers)
}

#[cfg(all(test, feature = "embedded-symbol-catalog"))]
mod tests {
    use super::*;
    #[test]
    fn offline_closure_is_rejected_by_the_production_preflight() {
        let catalog = parse_catalog(include_str!(
            "../../../../packaging/symbols/review-candidates/catalog-offline-v1.json"
        ))
        .unwrap();
        for target in [
            "windows-x86_64",
            "linux-glibc-x86_64",
            "linux-glibc-aarch64",
        ] {
            let error = require_https_closure(&catalog, LanguageKey::Go, target).unwrap_err();
            assert_eq!(error.code, SymbolErrorCode::ComponentMissing);
            assert!(error
                .message
                .contains("no HTTPS dependency installation was started"));
        }
    }
    #[test]
    fn release_objects_decode_the_same_twenty_four_offline_manifest_bytes() {
        let root = std::env::var_os("FLINT_STAGE4_MANIFEST_FIXTURES")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/symbols"));
        let active = load_active_catalog(None).unwrap();
        assert_eq!(active.catalog.records.len(), 24);
        for record in &active.catalog.records {
            let bytes = std::fs::read(
                root.join("manifests")
                    .join(&record.component_id)
                    .join(&record.server_version)
                    .join(&record.target)
                    .join(format!("{}.json", record.manifest_sha256)),
            )
            .unwrap();
            decode_manifest(record, &bytes).unwrap();
            assert_eq!(
                manifest_url(record).unwrap(),
                format!(
                    "{SYMBOL_COMPONENT_RELEASE_ORIGIN}/manifest-{}.json",
                    record.manifest_sha256
                )
            );
            let mut corrupt = bytes;
            corrupt.push(b' ');
            assert_eq!(
                decode_manifest(record, &corrupt).unwrap_err().code,
                SymbolErrorCode::ComponentDrift
            );
        }
    }
}
