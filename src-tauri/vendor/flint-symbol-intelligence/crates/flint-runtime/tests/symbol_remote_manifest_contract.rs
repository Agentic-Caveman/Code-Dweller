#![cfg(feature = "embedded-symbol-catalog")]
use async_trait::async_trait;
use flint_runtime::host::*;
use flint_runtime::symbol_supply::{
    load_active_catalog, native_symbol_target, supply_language_release_https,
    RemoteReleaseProvider, SYMBOL_COMPONENT_RELEASE_ORIGIN,
};
use flint_symbols::{ComponentArtifactProvider, LanguageKey, SymbolErrorCode};
use std::sync::Mutex;

#[derive(Default)]
struct Deny(Mutex<Vec<String>>);
#[async_trait]
impl PolicyEngine for Deny {
    async fn evaluate(&self, request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        let AuthorizationRequest::NetworkConnect { url, .. } = request else {
            panic!()
        };
        self.0.lock().unwrap().push(url);
        Ok(PolicyDecision::Deny {
            code: flint_core::ErrorCode::NetworkDenied,
            reason: "remote manifest denied by host".into(),
            steer: None,
        })
    }
}

#[tokio::test]
async fn remote_manifests_use_embedded_pins_and_existing_host_policy_without_local_fallback() {
    let policy = Deny::default();
    let active = load_active_catalog(None).unwrap();
    let record = active
        .catalog
        .select(
            "typescript-language-server",
            native_symbol_target().unwrap(),
        )
        .unwrap();
    let provider = RemoteReleaseProvider::new(&policy, "remote-manifest-contract");
    let error = provider
        .fetch_manifest(record)
        .await
        .map(|bytes| bytes.len())
        .expect_err("must not read local manifests after host denial");
    assert_eq!(error.code, SymbolErrorCode::ComponentInstallFailed);
    assert!(error.message.contains("remote manifest denied by host"));
    assert_eq!(
        *policy.0.lock().unwrap(),
        vec![format!(
            "{SYMBOL_COMPONENT_RELEASE_ORIGIN}/manifest-{}.json",
            record.manifest_sha256
        )]
    );
}

#[tokio::test]
async fn remote_go_closure_preserves_host_denial_without_installing_dependencies() {
    let state = tempfile::tempdir().unwrap();
    let policy = Deny::default();
    let error = supply_language_release_https(state.path(), LanguageKey::Go, &policy, 1, false)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentInstallFailed);
    assert!(error.message.contains("remote manifest denied by host"));
    assert_eq!(policy.0.lock().unwrap().len(), 1);
    assert!(!state.path().join("symbols").exists());
}
