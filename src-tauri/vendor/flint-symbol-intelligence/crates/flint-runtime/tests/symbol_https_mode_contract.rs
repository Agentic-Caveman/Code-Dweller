#![cfg(feature = "embedded-symbol-catalog")]
use async_trait::async_trait;
use flint_runtime::host::*;
use flint_runtime::symbol_supply::{
    native_symbol_target, supply_language_https, HttpsReleaseProvider,
};
use flint_symbols::{ComponentArtifactProvider, LanguageKey, SymbolErrorCode};
use std::path::PathBuf;

struct NeverNetwork;
#[async_trait]
impl PolicyEngine for NeverNetwork {
    async fn evaluate(&self, _: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        panic!("offline-only closure must be refused before a network request")
    }
}
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("packaging/symbols")
}

#[tokio::test]
async fn https_mode_does_not_silently_supply_an_offline_only_artifact() {
    let catalog = flint_symbols::parse_catalog(include_str!(
        "../../../packaging/symbols/review-candidates/catalog-offline-v1.json"
    ))
    .unwrap();
    let record = catalog
        .select("gopls", native_symbol_target().unwrap())
        .unwrap();
    let root = root();
    let provider = HttpsReleaseProvider::new(&root, &NeverNetwork, "explicit-https-only");
    let error = provider
        .fetch_artifact(record)
        .await
        .map(|bytes| bytes.len())
        .expect_err("HTTPS mode silently returned offline bytes");
    assert_eq!(error.code, SymbolErrorCode::ComponentMissing);
    assert!(error.message.contains("offline-only"));
}

#[tokio::test]
async fn offline_only_closure_fails_before_downloading_or_installing_dependencies() {
    let state = tempfile::tempdir().unwrap();
    let release = tempfile::tempdir().unwrap();
    std::fs::write(
        release.path().join("catalog-v1.json"),
        include_bytes!("../../../packaging/symbols/review-candidates/catalog-offline-v1.json"),
    )
    .unwrap();
    let error = supply_language_https(
        state.path(),
        LanguageKey::Go,
        release.path(),
        &NeverNetwork,
        1,
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentMissing);
    assert!(!state.path().join("symbols").exists());
}
