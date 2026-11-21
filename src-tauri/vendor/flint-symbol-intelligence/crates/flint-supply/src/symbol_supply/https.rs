//! Explicit host opt-in to HTTPS artifact delivery. Manifests still come from
//! the trusted operator release root; this does not invent a publication URL.

use super::*;
use crate::host::{AuthorizationRequest, HostError, PolicyDecision, PolicyEngine};
use std::time::Duration;

/// A host-selected provider for catalog-pinned upstream HTTPS artifacts.
///
/// The host supplies its existing network policy; every redirect is authorized
/// by `fetch::send` and additionally restricted to HTTPS. There is no ambient
/// proxy, user-selected URL, network fallback on enablement, or source build.
/// Offline-only catalog records are refused without attempting network I/O.
/// Manifests are read from the explicit release root and checked before I/O.
pub struct HttpsReleaseProvider<'a> {
    offline: OfflineReleaseProvider,
    policy: &'a dyn PolicyEngine,
    execution_id: &'a str,
}

impl<'a> HttpsReleaseProvider<'a> {
    pub fn new(release_root: &Path, policy: &'a dyn PolicyEngine, execution_id: &'a str) -> Self {
        Self {
            offline: OfflineReleaseProvider::new(release_root, Vec::new()),
            policy,
            execution_id,
        }
    }

    fn manifest(
        &self,
        record: &CatalogRecord,
    ) -> Result<(Vec<u8>, ComponentManifest), SymbolError> {
        let (bytes, manifest) = self.offline.manifest_bytes(record)?;
        validate_against_catalog(&manifest, record).map_err(|error| invalid(error.message))?;
        Ok((bytes, manifest))
    }
}

/// Restricts rather than replaces the host's policy. In particular an HTTPS
/// response cannot redirect the downloader to HTTP even if the host allows it.
struct HttpsOnly<'a>(&'a dyn PolicyEngine);

#[async_trait::async_trait]
impl PolicyEngine for HttpsOnly<'_> {
    async fn evaluate(&self, request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        let permitted = match &request {
            AuthorizationRequest::NetworkConnect { url, .. } => url::Url::parse(url)
                .map(|url| url.scheme() == "https" && url.fragment().is_none())
                .unwrap_or(false),
            _ => false,
        };
        if !permitted {
            return Ok(PolicyDecision::Deny {
                code: flint_core::ErrorCode::NetworkDenied,
                reason: "symbol component delivery requires HTTPS at every hop".into(),
                steer: None,
            });
        }
        self.0.evaluate(request).await
    }
}

#[async_trait::async_trait]
impl ComponentArtifactProvider for HttpsReleaseProvider<'_> {
    async fn fetch_manifest(&self, record: &CatalogRecord) -> Result<Vec<u8>, SymbolError> {
        Ok(self.manifest(record)?.0)
    }

    async fn fetch_artifact(&self, record: &CatalogRecord) -> Result<Vec<u8>, SymbolError> {
        // No request, including a policy request, precedes manifest binding.
        let (_, manifest) = self.manifest(record)?;
        let flint_symbols::ArtifactSource::Https(url) = &record.artifact_source else {
            return Err(missing(
                "catalog record is offline-only; choose offline installation explicitly",
            ));
        };
        download_pinned(
            self.policy,
            self.execution_id,
            url,
            ARTIFACT_READ_LIMIT,
            &manifest.artifact_sha256,
        )
        .await
    }
}

pub(super) async fn download_pinned(
    policy: &dyn PolicyEngine,
    execution_id: &str,
    url: &str,
    limit: u64,
    digest: &str,
) -> Result<Vec<u8>, SymbolError> {
    let request = crate::fetch::FetchRequest {
        url: url.to_string(),
        method: "GET".into(),
        headers: Vec::new(),
        body: None,
        timeout: Duration::from_secs(600),
        head_only: false,
    };
    let policy = HttpsOnly(policy);
    // The outer deadline bounds all redirects together, not each hop only.
    let response = tokio::time::timeout(
        request.timeout,
        crate::fetch::send(execution_id, &request, limit, &policy),
    )
    .await
    .map_err(|_| {
        SymbolError::new(
            SymbolErrorCode::RequestTimedOut,
            "symbol artifact download timed out",
        )
    })?
    .map_err(|error| {
        let denied = matches!(
            error.code,
            flint_core::ErrorCode::NetworkDenied | flint_core::ErrorCode::PolicyDenied
        );
        let result = install_failed(format!("{:?}: {}", error.code, error.message));
        result.with_steer(if denied {
            SymbolSteerKind::AskOperator
        } else {
            SymbolSteerKind::RetrySymbolOperation
        })
    })?;
    checked_response(response, digest).map_err(|error| {
        if error.code == SymbolErrorCode::ComponentInstallFailed {
            error.with_steer(SymbolSteerKind::RetrySymbolOperation)
        } else {
            error
        }
    })
}

fn checked_response(
    response: crate::fetch::FetchResponse,
    digest: &str,
) -> Result<Vec<u8>, SymbolError> {
    if response.status != 200 {
        return Err(install_failed(format!(
            "symbol artifact download returned HTTP {}",
            response.status
        )));
    }
    if response.truncated {
        return Err(install_failed(
            "symbol artifact download exceeds its byte limit",
        ));
    }
    if sha256_hex(&response.bytes) != digest {
        return Err(drift_error(
            "downloaded artifact digest does not match the pinned manifest",
        ));
    }
    Ok(response.bytes)
}

/// Explicit host install/repair seam for a language dependency set. Catalog
/// and manifests come from the trusted operator release, not a project file.
/// This API does not make network delivery a default or authorize publication.
pub async fn supply_language_https(
    state_root: &Path,
    language: LanguageKey,
    release_root: &Path,
    policy: &dyn PolicyEngine,
    now_unix_millis: u64,
    repair: bool,
) -> Result<Vec<InstalledMarker>, SymbolError> {
    let (catalog, bytes, _) = load_release_catalog(release_root)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| invalid("release catalog is not UTF-8"))?;
    let target = native_symbol_target()
        .ok_or_else(|| missing("no reviewed component target matches this host"))?;
    let provider = HttpsReleaseProvider::new(release_root, policy, "symbol-component-supply");
    // Preflight the entire dependency set before partially installing it.
    for component in closure_components(language) {
        let record = catalog.select(component, target)?;
        if !matches!(
            record.artifact_source,
            flint_symbols::ArtifactSource::Https(_)
        ) {
            return Err(missing(format!(
                "{} is offline-only; no HTTPS dependency installation was started",
                record.component_id
            )));
        }
        provider.manifest(record)?;
    }
    let mut markers = Vec::new();
    for component in closure_components(language) {
        let record = catalog.select(component, target)?;
        // Delivery errors retain their SymbolError code and steer before the
        // legacy installer boundary (which classifies verification failures as drift).
        let manifest_bytes = provider.fetch_manifest(record).await?;
        let verified = flint_symbols::verify_component(&provider, record).await?;
        let supplied = VerifiedDownload {
            record: record.clone(),
            manifest_bytes,
            artifact: std::sync::Mutex::new(Some(verified.artifact)),
        };
        markers.push(if repair {
            repair_selected(state_root, text, record, &supplied, now_unix_millis).await?
        } else {
            install_selected(state_root, text, record, &supplied, now_unix_millis).await?
        });
    }
    publish_active_catalog(state_root, &bytes)?;
    Ok(markers)
}

// The installer receives the already verified pair, not a second network fetch.
// Move the artifact once to avoid another toolchain-sized allocation.
pub(super) struct VerifiedDownload {
    pub(super) record: CatalogRecord,
    pub(super) manifest_bytes: Vec<u8>,
    pub(super) artifact: std::sync::Mutex<Option<Vec<u8>>>,
}

#[async_trait::async_trait]
impl ComponentArtifactProvider for VerifiedDownload {
    async fn fetch_manifest(&self, record: &CatalogRecord) -> Result<Vec<u8>, SymbolError> {
        if record != &self.record {
            return Err(invalid("verified supply record changed"));
        }
        Ok(self.manifest_bytes.clone())
    }
    async fn fetch_artifact(&self, record: &CatalogRecord) -> Result<Vec<u8>, SymbolError> {
        if record != &self.record {
            return Err(invalid("verified supply record changed"));
        }
        self.artifact
            .lock()
            .map_err(|_| internal("verified supply lock poisoned"))?
            .take()
            .ok_or_else(|| internal("verified artifact already consumed"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(status: u16, truncated: bool, bytes: &[u8]) -> crate::fetch::FetchResponse {
        crate::fetch::FetchResponse {
            bytes: bytes.to_vec(),
            #[cfg(not(flint_supply_build))]
            method: "GET".into(),
            status,
            #[cfg(not(flint_supply_build))]
            headers: Vec::new(),
            #[cfg(not(flint_supply_build))]
            host: "fixture.invalid".into(),
            #[cfg(not(flint_supply_build))]
            final_url: "https://fixture.invalid/pin".into(),
            #[cfg(not(flint_supply_build))]
            authorized_urls: Vec::new(),
            truncated,
        }
    }

    #[test]
    fn downloaded_status_size_and_digest_are_fail_closed() {
        let digest = sha256_hex(b"expected");
        assert_eq!(
            checked_response(response(200, false, b"expected"), &digest).unwrap(),
            b"expected"
        );
        for (status, truncated) in [(404, false), (206, false), (302, false), (200, true)] {
            assert_eq!(
                checked_response(response(status, truncated, b"expected"), &digest)
                    .unwrap_err()
                    .code,
                SymbolErrorCode::ComponentInstallFailed
            );
        }
        assert_eq!(
            checked_response(response(200, false, b"tampered"), &digest)
                .unwrap_err()
                .code,
            SymbolErrorCode::ComponentDrift
        );
    }

    struct NeverCalled;
    #[async_trait::async_trait]
    impl PolicyEngine for NeverCalled {
        async fn evaluate(&self, _: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
            panic!("unsafe URL must be refused before host authorization")
        }
    }

    #[tokio::test]
    async fn downgrade_and_fragment_are_refused_before_delegation() {
        for url in [
            "http://fixture.invalid/pin",
            "https://fixture.invalid/pin#fragment",
        ] {
            let decision = HttpsOnly(&NeverCalled)
                .evaluate(AuthorizationRequest::NetworkConnect {
                    execution_id: "redirect".into(),
                    url: url.into(),
                })
                .await
                .unwrap();
            assert!(matches!(decision, PolicyDecision::Deny { .. }));
        }
    }
}
