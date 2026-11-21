#![cfg(feature = "embedded-symbol-catalog")]

use async_trait::async_trait;
use flint_core::ErrorCode;
use flint_runtime::host::{AuthorizationRequest, HostError, PolicyDecision, PolicyEngine};
use flint_runtime::symbol_supply::HttpsReleaseProvider;
use flint_symbols::{parse_catalog, sha256_hex, ComponentArtifactProvider, SymbolErrorCode};
use std::path::PathBuf;
use std::sync::Mutex;

fn release_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/symbols")
}

#[derive(Default)]
struct DenyNetwork(Mutex<Vec<String>>);

#[async_trait]
impl PolicyEngine for DenyNetwork {
    async fn evaluate(&self, request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        let AuthorizationRequest::NetworkConnect { url, .. } = request else {
            panic!("only network authorization belongs in this provider")
        };
        self.0.lock().unwrap().push(url);
        Ok(PolicyDecision::Deny {
            code: ErrorCode::NetworkDenied,
            reason: "HTTPS supply test denied network".into(),
            steer: None,
        })
    }
}

fn catalog() -> flint_symbols::Catalog {
    parse_catalog(include_str!(
        "../../../packaging/symbols/catalog-embedded-v1.json"
    ))
    .unwrap()
}

#[tokio::test]
async fn https_supply_policy_denial_does_not_fall_back_to_cached_bytes() {
    let policy = DenyNetwork::default();
    let provider = HttpsReleaseProvider::new(&release_root(), &policy, "supply-denial");
    let catalog = catalog();
    let record = catalog
        .select("typescript-language-server", "windows-x86_64")
        .unwrap();
    let error = provider.fetch_artifact(record).await.unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentInstallFailed);
    assert!(error.message.contains("test denied"));
    assert_eq!(
        error.steer.unwrap().kind,
        flint_symbols::SymbolSteerKind::AskOperator
    );
    let flint_symbols::ArtifactSource::Https(url) = &record.artifact_source else {
        panic!()
    };
    assert_eq!(*policy.0.lock().unwrap(), vec![url.clone()]);
}

#[tokio::test]
async fn https_supply_bad_manifest_refuses_before_network_authorization() {
    let policy = DenyNetwork::default();
    let provider = HttpsReleaseProvider::new(&release_root(), &policy, "supply-manifest");
    let catalog = catalog();
    let mut record = catalog
        .select("typescript-language-server", "windows-x86_64")
        .unwrap()
        .clone();
    record.entrypoint = "unreviewed.js".into();
    let error = provider.fetch_artifact(&record).await.unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::RequestInvalid);
    assert!(policy.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn https_supply_offline_gopls_is_explicitly_refused_without_network() {
    let policy = DenyNetwork::default();
    let root = release_root();
    let provider = HttpsReleaseProvider::new(&root, &policy, "supply-offline");
    let catalog = parse_catalog(include_str!(
        "../../../packaging/symbols/review-candidates/catalog-offline-v1.json"
    ))
    .unwrap();
    let record = catalog.select("gopls", "windows-x86_64").unwrap();
    // Do not require ignored binary artifacts in an ordinary checkout.
    let manifests = provider.fetch_manifest(record).await.unwrap();
    assert_eq!(sha256_hex(&manifests), record.manifest_sha256);
    let error = provider
        .fetch_artifact(record)
        .await
        .map(|bytes| bytes.len())
        .expect_err("offline fallback is forbidden");
    assert_eq!(error.code, SymbolErrorCode::ComponentMissing);
    assert!(error.message.contains("offline-only"));
    assert!(policy.0.lock().unwrap().is_empty());
}

struct AllowHttps;

#[async_trait]
impl PolicyEngine for AllowHttps {
    async fn evaluate(&self, request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        let AuthorizationRequest::NetworkConnect { url, .. } = request else {
            panic!()
        };
        assert_eq!(url::Url::parse(&url).unwrap().scheme(), "https");
        Ok(PolicyDecision::Allow)
    }
}

#[tokio::test]
#[ignore = "explicit real upstream HTTPS download; FLINT_RUN_REAL_SYMBOL_DOWNLOADS=1 required"]
async fn https_supply_real_pinned_typescript_server_artifact() {
    assert_eq!(
        std::env::var("FLINT_RUN_REAL_SYMBOL_DOWNLOADS").as_deref(),
        Ok("1")
    );
    let root = release_root();
    let provider = HttpsReleaseProvider::new(&root, &AllowHttps, "real-upstream-supply");
    let catalog = catalog();
    let record = catalog
        .select("typescript-language-server", "windows-x86_64")
        .unwrap();
    let verified = flint_symbols::verify_component(&provider, record)
        .await
        .unwrap();
    assert_eq!(
        sha256_hex(&verified.artifact),
        verified.manifest.artifact_sha256
    );
    println!(
        "real HTTPS artifact: {} bytes, SHA-256 {}",
        verified.artifact.len(),
        verified.manifest.artifact_sha256
    );
}

#[tokio::test]
#[ignore = "explicit real HTTPS dependency-set installation; FLINT_RUN_REAL_SYMBOL_DOWNLOADS=1 required"]
async fn https_supply_real_typescript_clean_install_and_repair() {
    use flint_runtime::symbol_host::ComponentInstaller;
    use flint_runtime::symbol_supply::{native_symbol_target, supply_language_https};
    use flint_symbols::LanguageKey;
    assert_eq!(
        std::env::var("FLINT_RUN_REAL_SYMBOL_DOWNLOADS").as_deref(),
        Ok("1")
    );
    let root = release_root();
    let state = tempfile::tempdir().unwrap();
    let markers = supply_language_https(
        state.path(),
        LanguageKey::TypeScript,
        &root,
        &AllowHttps,
        1,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        markers
            .iter()
            .map(|marker| marker.component_id.as_str())
            .collect::<Vec<_>>(),
        vec!["node-runtime", "typescript", "typescript-language-server"]
    );
    let catalog = catalog();
    let record = catalog
        .select(
            "typescript-language-server",
            native_symbol_target().unwrap(),
        )
        .unwrap();
    let installer = ComponentInstaller::new(state.path());
    let directory =
        installer.component_dir(&record.component_id, &record.server_version, &record.target);
    let entrypoint = directory.join(&record.entrypoint);
    let original = std::fs::read(&entrypoint).unwrap();
    std::fs::write(&entrypoint, b"corrupt server").unwrap();
    let provider = HttpsReleaseProvider::new(&root, &AllowHttps, "real-network-repair");
    let catalog_text = serde_json::to_string(&catalog).unwrap();
    let denied = DenyNetwork::default();
    let refused = HttpsReleaseProvider::new(&root, &denied, "real-denied-repair");
    assert!(installer
        .repair(
            &catalog_text,
            &record.component_id,
            &record.target,
            &refused,
            2
        )
        .await
        .is_err());
    assert_eq!(std::fs::read(&entrypoint).unwrap(), b"corrupt server");
    installer
        .repair(
            &catalog_text,
            &record.component_id,
            &record.target,
            &provider,
            3,
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&entrypoint).unwrap(), original);
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("package.json"),
        "{\"name\":\"https-fixture\",\"private\":true}",
    )
    .unwrap();
    std::fs::write(
        project.path().join("tsconfig.json"),
        "{\"compilerOptions\":{\"strict\":true},\"include\":[\"main.ts\"]}",
    )
    .unwrap();
    std::fs::write(
        project.path().join("main.ts"),
        "export function greeting(name: string): string { return name; }\n",
    )
    .unwrap();
    let host =
        flint_runtime::local_host::LocalHost::open(flint_runtime::local_host::LocalHostOptions {
            workspace_root: project.path().into(),
            state_root: state.path().into(),
            noninteractive: true,
        })
        .await
        .unwrap();
    let handle = host.runtime().open_project(project.path()).await.unwrap();
    let symbols = handle.symbols();
    symbols
        .activate(vec![LanguageKey::TypeScript])
        .await
        .unwrap();
    let overview = symbols
        .overview(
            flint_symbols::OverviewRequest {
                queries: vec![flint_symbols::OverviewQuery {
                    path: "main.ts".into(),
                    depth: 1,
                    kinds: None,
                    limit: 100,
                    cursor: None,
                }],
            },
            flint_symbols::SymbolCancellation::new(),
        )
        .await
        .unwrap();
    let value = serde_json::to_value(overview).unwrap();
    let result = &value["results"][0];
    assert!(result["error"].is_null(), "{value}");
    assert_eq!(
        result["server"]["componentId"],
        "typescript-language-server"
    );
    assert!(
        result["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "greeting"),
        "{value}"
    );
    symbols.deactivate().await.unwrap();
    println!("clean HTTPS install: all three TypeScript dependencies; denied repair preserved installed bytes; allowed repair restored pinned bytes; real LocalHost activation and overview passed");
}
