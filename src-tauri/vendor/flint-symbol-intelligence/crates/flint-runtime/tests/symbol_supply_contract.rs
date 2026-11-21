//! F04 symbol supply conformance: verified offline bundle providers,
//! language-closure install and atomic repair through the existing installer
//! (plus its new repair API), catalog publication, and installed-component
//! session resolution via the explicit trusted seam. All fixtures are
//! synthetic; no network and no real component release is claimed.
//!
//! Fixture manifests intentionally mirror production manifest shape: server
//! components carry non-empty notices backed by embedded files that are also
//! listed in the file inventory (the same shape `materialize_built_gopls`
//! and the materializer produce), because the production parser requires
//! component notices.

use flint_runtime::process::host_execution_form;
use flint_runtime::project::identity_for;
use flint_runtime::symbol_host::ComponentInstaller;
use flint_runtime::symbol_supply::{
    active_catalog_path, install_from_bundle, install_language, repair_from_bundle,
    repair_language, resolve_session, OfflineReleaseProvider,
};
use flint_symbols::{
    parse_catalog, parse_manifest, sha256_hex, CatalogRecord, ComponentArtifactProvider,
    LanguageKey, SymbolErrorCode,
};
use std::io::Write;
use std::path::{Path, PathBuf};

const TARGET: &str = if cfg!(target_os = "windows") {
    "windows-x86_64"
} else {
    "linux-glibc-x86_64"
};
const WRONG_TARGET: &str = if cfg!(target_os = "windows") {
    "linux-glibc-x86_64"
} else {
    "windows-x86_64"
};
const GOPLS_ENTRY: &str = if cfg!(target_os = "windows") {
    "gopls.exe"
} else {
    "gopls"
};
const GO_ENTRY: &str = if cfg!(target_os = "windows") {
    "bin/go.exe"
} else {
    "bin/go"
};
const GOPLS_BYTES: &[u8] = b"#!/fixture gopls\n";
const GOPLS_V2_BYTES: &[u8] = b"#!/fixture gopls version two\n";
const GO_BYTES: &[u8] = b"#!/fixture go\n";
const GOPLS_LICENSE: &[u8] = b"gopls BSD-3-Clause upstream license fixture\n";
const GOPLS_NOTICES: &[u8] = b"gopls dependency attribution fixture\n";
const GO_LICENSE: &[u8] = b"Go BSD-3-Clause fixture license\n";
const GO_PATENTS: &[u8] = b"Go patent notice fixture\n";

struct Bundle {
    root: PathBuf,
    catalog_bytes: Vec<u8>,
    gopls_manifest_sha256: String,
    gopls_artifact_path: PathBuf,
    gopls_manifest_path: PathBuf,
}

/// One manifest file entry digesting `bytes`.
fn file_entry(path: &str, bytes: &[u8], executable: bool) -> serde_json::Value {
    serde_json::json!({
        "path": path,
        "sha256": sha256_hex(bytes),
        "size": bytes.len(),
        "executable": executable,
    })
}

/// One embedded attribution file with its exact content.
fn embedded_entry(path: &str, bytes: &[u8]) -> serde_json::Value {
    serde_json::json!({
        "path": path,
        "content": String::from_utf8_lossy(bytes),
    })
}

/// Build a synthetic verified release output for gopls (and optionally the
/// go-toolchain it depends on) on one target. `payload` is the gopls entry
/// bytes; two bundles with different payloads share no digest.
fn write_bundle(
    parent: &Path,
    target: &str,
    payload: &[u8],
    with_toolchain: bool,
    source_url: Option<&str>,
) -> Bundle {
    let root = parent.join("release");

    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gzip.write_all(payload).unwrap();
    let gopls_artifact = gzip.finish().unwrap();
    let gopls_artifact_sha256 = sha256_hex(&gopls_artifact);
    let gopls_manifest = serde_json::json!({
        "schemaVersion": 1,
        "componentId": "gopls",
        "serverVersion": "v0.23.0",
        "target": target,
        "source": "fixture://gopls",
        "artifactSha256": gopls_artifact_sha256,
        "archiveFormat": "gzip",
        "extractionRoot": ".",
        "archiveRoot": ".",
        "layout": "preserve",
        "files": [
            file_entry(GOPLS_ENTRY, payload, true),
            file_entry("LICENSE", GOPLS_LICENSE, false),
            file_entry("THIRD_PARTY_NOTICES.txt", GOPLS_NOTICES, false),
        ],
        "embeddedFiles": [
            embedded_entry("LICENSE", GOPLS_LICENSE),
            embedded_entry("THIRD_PARTY_NOTICES.txt", GOPLS_NOTICES),
        ],
        "entrypoint": GOPLS_ENTRY,
        "entrypointSha256": sha256_hex(payload),
        "notices": ["LICENSE", "THIRD_PARTY_NOTICES.txt"],
    });
    let gopls_manifest_text =
        format!("{}\n", serde_json::to_string_pretty(&gopls_manifest).unwrap());
    let gopls_manifest_sha256 = sha256_hex(gopls_manifest_text.as_bytes());

    let mut records = Vec::new();
    let artifact_source = match source_url {
        Some(url) => serde_json::json!({"kind": "https", "url": url}),
        None => serde_json::json!({"kind": "offline-bundle"}),
    };
    records.push(serde_json::json!({
        "componentId": "gopls",
        "language": "go",
        "serverVersion": "v0.23.0",
        "adapterVersion": 1,
        "protocolProfile": "flint-symbols-v1",
        "target": target,
        "artifactSource": artifact_source,
        "manifestSha256": gopls_manifest_sha256,
        "entrypoint": GOPLS_ENTRY,
        "argv": [],
        "runtimeComponent": null,
        "license": "BSD-3-Clause",
        "sourceUrl": "https://go.dev"
    }));

    if with_toolchain {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, bytes, executable) in [
            (format!("go/{GO_ENTRY}"), GO_BYTES, true),
            ("go/LICENSE".to_string(), GO_LICENSE, false),
            ("go/PATENTS".to_string(), GO_PATENTS, false),
        ] {
            let mut options = zip::write::SimpleFileOptions::default();
            if executable {
                options = options.unix_permissions(0o755);
            }
            zip.start_file(name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        let go_artifact = zip.finish().unwrap().into_inner();
        let go_artifact_sha256 = sha256_hex(&go_artifact);
        let go_manifest = serde_json::json!({
            "schemaVersion": 1,
            "componentId": "go-toolchain",
            "serverVersion": "1.26.5",
            "target": target,
            "source": "fixture://go",
            "artifactSha256": go_artifact_sha256,
            "archiveFormat": "zip",
            "extractionRoot": ".",
            "archiveRoot": "go",
            "layout": "preserve",
            "files": [
                file_entry(&format!("go/{GO_ENTRY}"), GO_BYTES, true),
                file_entry("go/LICENSE", GO_LICENSE, false),
                file_entry("go/PATENTS", GO_PATENTS, false),
            ],
            "entrypoint": format!("go/{GO_ENTRY}"),
            "entrypointSha256": sha256_hex(GO_BYTES),
            "notices": ["go/LICENSE", "go/PATENTS"],
        });
        let go_manifest_text =
            format!("{}\n", serde_json::to_string_pretty(&go_manifest).unwrap());
        let go_manifest_sha256 = sha256_hex(go_manifest_text.as_bytes());
        records.push(serde_json::json!({
            "componentId": "go-toolchain",
            "language": "shared",
            "serverVersion": "1.26.5",
            "adapterVersion": 1,
            "protocolProfile": "flint-symbols-v1",
            "target": target,
            "artifactSource": {"kind": "offline-bundle"},
            "manifestSha256": go_manifest_sha256,
            "entrypoint": format!("go/{GO_ENTRY}"),
            "argv": [],
            "runtimeComponent": null,
            "license": "BSD-3-Clause",
            "sourceUrl": "https://go.dev"
        }));

        let go_manifest_directory = root
            .join("manifests")
            .join("go-toolchain")
            .join("1.26.5")
            .join(target);
        std::fs::create_dir_all(&go_manifest_directory).unwrap();
        std::fs::create_dir_all(root.join("artifacts")).unwrap();
        std::fs::write(
            go_manifest_directory.join(format!("{go_manifest_sha256}.json")),
            go_manifest_text.as_bytes(),
        )
        .unwrap();
        // Zip artifacts carry no extension in the verified bundle layout;
        // only the gzip archive format appends `.gz`.
        std::fs::write(
            root.join("artifacts").join(&go_artifact_sha256),
            &go_artifact,
        )
        .unwrap();
    }

    let catalog_text = format!(
        "{}\n",
        serde_json::json!({"schemaVersion": 1u32, "components": records})
    );

    let gopls_manifest_directory = root
        .join("manifests")
        .join("gopls")
        .join("v0.23.0")
        .join(target);
    std::fs::create_dir_all(&gopls_manifest_directory).unwrap();
    std::fs::create_dir_all(root.join("artifacts")).unwrap();
    let gopls_manifest_path =
        gopls_manifest_directory.join(format!("{gopls_manifest_sha256}.json"));
    std::fs::write(&gopls_manifest_path, gopls_manifest_text.as_bytes()).unwrap();
    let gopls_artifact_path = root
        .join("artifacts")
        .join(format!("{gopls_artifact_sha256}.gz"));
    std::fs::write(&gopls_artifact_path, &gopls_artifact).unwrap();
    std::fs::write(root.join("catalog-v1.json"), catalog_text.as_bytes()).unwrap();

    Bundle {
        root,
        catalog_bytes: catalog_text.into_bytes(),
        gopls_manifest_sha256,
        gopls_artifact_path,
        gopls_manifest_path,
    }
}

#[tokio::test]
async fn offline_bundle_serves_the_pinned_manifest_and_artifact() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let catalog = parse_catalog(std::str::from_utf8(&bundle.catalog_bytes).unwrap()).unwrap();
    let record: &CatalogRecord = &catalog.records[0];
    let provider = OfflineReleaseProvider::new(&bundle.root, Vec::new());

    let manifest_bytes = provider.fetch_manifest(record).await.unwrap();
    assert_eq!(manifest_bytes, std::fs::read(&bundle.gopls_manifest_path).unwrap());
    let manifest = parse_manifest(std::str::from_utf8(&manifest_bytes).unwrap()).unwrap();
    assert_eq!(manifest.component_id, "gopls");
    assert_eq!(manifest.server_version, "v0.23.0");
    assert!(!manifest.notices.is_empty());
    assert!(manifest
        .files
        .iter()
        .any(|entry| entry.path == "LICENSE"));

    let artifact = provider.fetch_artifact(record).await.unwrap();
    assert_eq!(manifest.artifact_sha256, sha256_hex(&artifact));
}

#[tokio::test]
async fn absent_artifact_fails_closed_and_installs_nothing() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let catalog = parse_catalog(std::str::from_utf8(&bundle.catalog_bytes).unwrap()).unwrap();
    let record: &CatalogRecord = &catalog.records[0];

    std::fs::remove_file(&bundle.gopls_artifact_path).unwrap();
    let provider = OfflineReleaseProvider::new(&bundle.root, Vec::new());
    let error = provider.fetch_artifact(record).await.unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentMissing);

    let state = tempfile::tempdir().unwrap();
    let error = install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
    assert!(!state
        .path()
        .join("symbols")
        .join("components")
        .join("gopls")
        .exists());
    assert!(!active_catalog_path(state.path()).exists());
}

#[tokio::test]
async fn install_publishes_the_verified_catalog_and_resolves_the_session() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let state = tempfile::tempdir().unwrap();

    let marker = install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap();
    assert_eq!(marker.component_id, "gopls");
    assert_eq!(marker.server_version, "v0.23.0");
    assert_eq!(marker.target, TARGET);
    assert_eq!(
        std::fs::read(active_catalog_path(state.path())).unwrap(),
        bundle.catalog_bytes
    );
    let installer = ComponentInstaller::new(state.path());
    installer.verify_installed("gopls", "v0.23.0", TARGET).unwrap();

    let project_root = area.path().join("project");
    std::fs::create_dir_all(&project_root).unwrap();
    let identity = identity_for(&project_root.canonicalize().unwrap());
    let explicit = active_catalog_path(state.path());
    let config = resolve_session(state.path(), Some(&explicit), &identity, LanguageKey::Go)
        .await
        .unwrap();
    assert_eq!(config.project, identity);
    let expected_entrypoint = installer
        .component_dir("gopls", "v0.23.0", TARGET)
        .join(GOPLS_ENTRY);
    // Compare resolved files, not spellings: a Windows runner hands the test an
    // 8.3 short temp path while the session resolves the installed entrypoint
    // to its long name.
    assert_eq!(
        std::fs::canonicalize(&config.process.executable).unwrap(),
        std::fs::canonicalize(host_execution_form(&expected_entrypoint)).unwrap()
    );
    assert_eq!(config.process.working_directory, identity.canonical_root);
    assert_eq!(config.server_identity.component_id, "gopls");
    assert_eq!(config.server_identity.version, "v0.23.0");
    assert_eq!(config.server_identity.entrypoint_sha256, sha256_hex(GOPLS_BYTES));
    assert_eq!(config.adapter_version, 1);
    assert!(config
        .initial_gaps
        .iter()
        .any(|gap| gap == "project_toolchain_missing"));
    assert_eq!(config.catalog_version, sha256_hex(&bundle.catalog_bytes));
    assert_eq!(config.policy_fingerprint.len(), 64);
    assert_eq!(config.settings_fingerprint.len(), 64);
    assert!(!config.operation_id.is_empty());
}

#[tokio::test]
async fn install_language_covers_the_closure_and_removes_the_toolchain_gap() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, true, None);
    let state = tempfile::tempdir().unwrap();

    let markers = install_language(state.path(), LanguageKey::Go, Some(&bundle.root), &[], 1000)
        .await
        .unwrap();
    assert_eq!(markers.len(), 2);
    assert_eq!(markers[0].component_id, "go-toolchain");
    assert_eq!(markers[1].component_id, "gopls");

    let installer = ComponentInstaller::new(state.path());
    installer.verify_installed("go-toolchain", "1.26.5", TARGET).unwrap();
    installer.verify_installed("gopls", "v0.23.0", TARGET).unwrap();

    let project_root = area.path().join("project");
    std::fs::create_dir_all(&project_root).unwrap();
    let identity = identity_for(&project_root.canonicalize().unwrap());
    let explicit = active_catalog_path(state.path());
    let config = resolve_session(state.path(), Some(&explicit), &identity, LanguageKey::Go)
        .await
        .unwrap();
    let gopls_entry = installer.component_dir("gopls", "v0.23.0", TARGET).join(GOPLS_ENTRY);
    assert_eq!(
        std::fs::canonicalize(&config.process.executable).unwrap(),
        std::fs::canonicalize(host_execution_form(&gopls_entry)).unwrap()
    );
    assert!(!config
        .initial_gaps
        .iter()
        .any(|gap| gap == "project_toolchain_missing"));
    assert!(config.process.environment.contains_key("PATH"));
    assert!(installer
        .component_dir("go-toolchain", "1.26.5", TARGET)
        .join(format!("go/{GO_ENTRY}"))
        .is_file());
}

#[tokio::test]
async fn damaged_optional_toolchain_does_not_block_the_server() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, true, None);
    let state = tempfile::tempdir().unwrap();
    install_language(state.path(), LanguageKey::Go, Some(&bundle.root), &[], 1000).await.unwrap();
    let installer = ComponentInstaller::new(state.path());
    let go = installer.component_dir("go-toolchain", "1.26.5", TARGET).join(format!("go/{GO_ENTRY}"));
    std::fs::write(go, b"corrupt optional toolchain").unwrap();
    let project_root = area.path().join("project");
    std::fs::create_dir_all(&project_root).unwrap();
    let identity = identity_for(&project_root.canonicalize().unwrap());
    let catalog = active_catalog_path(state.path());
    let config = resolve_session(state.path(), Some(&catalog), &identity, LanguageKey::Go).await.unwrap();
    assert_eq!(config.server_identity.component_id, "gopls");
    assert!(config.initial_gaps.iter().any(|gap| gap == "project_toolchain_drift"));
    assert!(!config.process.environment.contains_key("PATH"));
}

#[tokio::test]
async fn repair_is_byte_stable_then_atomic_replacement_restores_drift() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let state = tempfile::tempdir().unwrap();

    let first = install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap();
    let second = install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 2000)
        .await
        .unwrap();
    assert_eq!(first.installed_at_unix_millis, 1000);
    assert_eq!(second.installed_at_unix_millis, 1000);

    let installer = ComponentInstaller::new(state.path());
    let entry_path = installer
        .component_dir("gopls", "v0.23.0", TARGET)
        .join(GOPLS_ENTRY);
    std::fs::write(&entry_path, b"tampered").unwrap();
    assert!(installer.verify_installed("gopls", "v0.23.0", TARGET).is_err());

    // Install refuses the drifted same-identity selection; nothing is replaced.
    let error = install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 3000)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentDrift);

    // Atomic repair verifies the bundle and swaps the tree in place — the
    // verified bytes are restored with no uninstall window.
    let marker = repair_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 4000)
        .await
        .unwrap();
    assert_eq!(marker.installed_at_unix_millis, 4000);
    assert_eq!(std::fs::read(&entry_path).unwrap(), GOPLS_BYTES);
    installer
        .verify_installed("gopls", "v0.23.0", TARGET)
        .unwrap();

    // Repair also installs when nothing is installed yet.
    let fresh = tempfile::tempdir().unwrap();
    repair_from_bundle(fresh.path(), "gopls", Some(&bundle.root), &[], 5000)
        .await
        .unwrap();
    let installer = ComponentInstaller::new(fresh.path());
    installer.verify_installed("gopls", "v0.23.0", TARGET).unwrap();
    assert!(active_catalog_path(fresh.path()).is_file());
}

#[tokio::test]
async fn digest_broken_bundles_are_refused_by_verification() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let state = tempfile::tempdir().unwrap();
    install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap();

    // Flip one byte of a digest-consistent bundle's artifact file: the bundle
    // no longer matches its own manifest, so verification refuses first.
    let mutated = write_bundle(area.path(), TARGET, GOPLS_V2_BYTES, false, None);
    let bytes = std::fs::read(&mutated.gopls_artifact_path).unwrap();
    let mut different = bytes.clone();
    different[0] ^= 1;
    std::fs::write(&mutated.gopls_artifact_path, &different).unwrap();
    let error = install_from_bundle(state.path(), "gopls", Some(&mutated.root), &[], 2000)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
    assert!(error.message.contains("digest mismatch"));
}

#[tokio::test]
async fn a_verified_new_identity_over_an_existing_install_is_refused() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let state = tempfile::tempdir().unwrap();
    install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap();

    // A fully digest-consistent but different build (v2 payload) under the
    // SAME component/version/target is a version-change attempt for that
    // destination: refused, never swapped.
    let second = write_bundle(area.path(), TARGET, GOPLS_V2_BYTES, false, None);
    let error = install_from_bundle(state.path(), "gopls", Some(&second.root), &[], 2000)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
    assert!(error.message.contains("repair may not change"));

    // The previously verified bytes are untouched.
    let installer = ComponentInstaller::new(state.path());
    let entry_path = installer
        .component_dir("gopls", "v0.23.0", TARGET)
        .join(GOPLS_ENTRY);
    assert_eq!(std::fs::read(&entry_path).unwrap(), GOPLS_BYTES);
    installer.verify_installed("gopls", "v0.23.0", TARGET).unwrap();
}

#[tokio::test]
async fn wrong_target_records_fail_closed() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), WRONG_TARGET, GOPLS_BYTES, false, None);
    let state = tempfile::tempdir().unwrap();
    let error = install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentMissing);
    assert!(error.message.contains(&format!("gopls on {TARGET}")));
    assert!(!active_catalog_path(state.path()).exists());
}

#[tokio::test]
async fn session_resolution_requires_the_explicit_catalog_seam() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let state = tempfile::tempdir().unwrap();
    let identity = identity_for(&area.path().canonicalize().unwrap());

    // No explicit seam: fail closed with the standing message.
    let error = resolve_session(state.path(), None, &identity, LanguageKey::Go)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentMissing);
    #[cfg(not(feature = "embedded-symbol-catalog"))]
    assert_eq!(
        error.message,
        "the standalone production component catalog is not installed"
    );
    #[cfg(feature = "embedded-symbol-catalog")]
    assert!(error.message.contains("component gopls"));

    // An explicit seam pointing at an absent file: still typed missing.
    let seam = active_catalog_path(state.path());
    let error = resolve_session(state.path(), Some(&seam), &identity, LanguageKey::Go)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentMissing);

    install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap();

    // A tampered catalog pin must fail identity welding.
    let text = std::str::from_utf8(&bundle.catalog_bytes).unwrap();
    let tampered = text.replace(&bundle.gopls_manifest_sha256, &"a".repeat(64));
    std::fs::write(&seam, tampered.as_bytes()).unwrap();
    let error = resolve_session(state.path(), Some(&seam), &identity, LanguageKey::Go)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
}

#[tokio::test]
async fn corrupt_bundle_inputs_fail_closed_before_any_effect() {
    let area = tempfile::tempdir().unwrap();

    // Unparsable catalog.
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    std::fs::write(bundle.root.join("catalog-v1.json"), b"{\"schemaVersion\":99}").unwrap();
    let state = tempfile::tempdir().unwrap();
    let error = install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::RequestInvalid);
    assert!(!active_catalog_path(state.path()).exists());

    // Manifest bytes that do not hash to the catalog pin.
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let mut manifest = std::fs::read(&bundle.gopls_manifest_path).unwrap();
    manifest[0] ^= 1;
    std::fs::write(&bundle.gopls_manifest_path, &manifest).unwrap();
    let state = tempfile::tempdir().unwrap();
    let error = install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
    assert!(error.message.contains("digest"));
    assert!(!state
        .path()
        .join("symbols")
        .join("components")
        .join("gopls")
        .exists());
    assert!(!active_catalog_path(state.path()).exists());

    // Missing manifest: typed missing, nothing installed or published.
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    std::fs::remove_file(&bundle.gopls_manifest_path).unwrap();
    let state = tempfile::tempdir().unwrap();
    let error = install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentMissing);
    assert!(!state
        .path()
        .join("symbols")
        .join("components")
        .join("gopls")
        .exists());
    assert!(!active_catalog_path(state.path()).exists());

    // Missing release catalog.
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    std::fs::remove_file(bundle.root.join("catalog-v1.json")).unwrap();
    let state = tempfile::tempdir().unwrap();
    let error = install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentMissing);
    assert!(!active_catalog_path(state.path()).exists());
}

#[tokio::test]
async fn source_cache_roots_supply_bundle_absent_artifacts() {
    let area = tempfile::tempdir().unwrap();
    let url = "https://fixture.invalid/some-gopls.tgz";
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, Some(url));
    let catalog = parse_catalog(std::str::from_utf8(&bundle.catalog_bytes).unwrap()).unwrap();
    let record: &CatalogRecord = &catalog.records[0];

    // Move the artifact out of the bundle into a cache root using the
    // materializer's cache naming.
    let cache = area.path().join("cache-root");
    std::fs::create_dir_all(&cache).unwrap();
    let digest = sha256_hex(url.as_bytes());
    let hashed = format!("{}--some-gopls.tgz", &digest[..16]);
    std::fs::rename(&bundle.gopls_artifact_path, cache.join(&hashed)).unwrap();

    let manifest_bytes = OfflineReleaseProvider::new(&bundle.root, vec![cache.clone()])
        .fetch_manifest(record)
        .await
        .unwrap();
    let manifest = parse_manifest(std::str::from_utf8(&manifest_bytes).unwrap()).unwrap();
    let artifact = OfflineReleaseProvider::new(&bundle.root, vec![cache.clone()])
        .fetch_artifact(record)
        .await
        .unwrap();
    assert_eq!(manifest.artifact_sha256, sha256_hex(&artifact));

    // Without the cache root the same provider fails closed.
    let error = OfflineReleaseProvider::new(&bundle.root, Vec::new())
        .fetch_artifact(record)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentMissing);

    // A full install honors the cache root.
    let state = tempfile::tempdir().unwrap();
    let caches = vec![cache];
    install_from_bundle(state.path(), "gopls", Some(&bundle.root), &caches, 1000)
        .await
        .unwrap();
    let installer = ComponentInstaller::new(state.path());
    installer.verify_installed("gopls", "v0.23.0", TARGET).unwrap();
}

#[tokio::test]
async fn repair_language_covers_the_full_closure_atomically() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, true, None);
    let state = tempfile::tempdir().unwrap();

    install_language(state.path(), LanguageKey::Go, Some(&bundle.root), &[], 1000)
        .await
        .unwrap();

    let installer = ComponentInstaller::new(state.path());
    let go_path = installer
        .component_dir("go-toolchain", "1.26.5", TARGET)
        .join(format!("go/{GO_ENTRY}"));
    std::fs::write(&go_path, b"tampered").unwrap();
    assert!(installer.verify_installed("go-toolchain", "1.26.5", TARGET).is_err());

    let markers = repair_language(state.path(), LanguageKey::Go, Some(&bundle.root), &[], 2000)
        .await
        .unwrap();
    assert_eq!(markers.len(), 2);
    assert_eq!(std::fs::read(&go_path).unwrap(), GO_BYTES);
    installer.verify_installed("go-toolchain", "1.26.5", TARGET).unwrap();
    installer.verify_installed("gopls", "v0.23.0", TARGET).unwrap();
}

#[tokio::test]
async fn missing_marker_blocks_session_resolution_before_drift_checks() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let state = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(active_catalog_path(state.path()).parent().unwrap()).unwrap();
    std::fs::write(active_catalog_path(state.path()), &bundle.catalog_bytes).unwrap();
    let identity = identity_for(&area.path().canonicalize().unwrap());
    let seam = active_catalog_path(state.path());
    let error = resolve_session(state.path(), Some(&seam), &identity, LanguageKey::Go)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentMissing);
}

#[tokio::test]
async fn pinned_manifest_is_persisted_and_required_by_session_resolution() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let state = tempfile::tempdir().unwrap();
    install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap();

    let store = state
        .path()
        .join("symbols")
        .join("manifests")
        .join("gopls")
        .join("v0.23.0")
        .join(TARGET)
        .join(format!("{}.json", bundle.gopls_manifest_sha256));
    assert_eq!(
        std::fs::read(&store).unwrap(),
        std::fs::read(&bundle.gopls_manifest_path).unwrap(),
        "the exact verified manifest bytes are persisted before activation"
    );

    let project_root = area.path().join("project");
    std::fs::create_dir_all(&project_root).unwrap();
    let identity = identity_for(&project_root.canonicalize().unwrap());
    let seam = active_catalog_path(state.path());

    // Removing the pinned manifest fails resolution even though the marker
    // still self-claims the same pin.
    std::fs::remove_file(&store).unwrap();
    let error = resolve_session(state.path(), Some(&seam), &identity, LanguageKey::Go)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
    assert!(error.message.contains("pinned manifest"));

    // A corrupted pinned manifest (same path, different bytes) likewise.
    std::fs::write(&store, b"corrupt").unwrap();
    let error = resolve_session(state.path(), Some(&seam), &identity, LanguageKey::Go)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
}

#[tokio::test]
async fn a_tampered_binary_cannot_launch_with_an_untouched_marker() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let state = tempfile::tempdir().unwrap();
    install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap();

    let project_root = area.path().join("project");
    std::fs::create_dir_all(&project_root).unwrap();
    let identity = identity_for(&project_root.canonicalize().unwrap());
    let seam = active_catalog_path(state.path());

    let installer = ComponentInstaller::new(state.path());
    let entry = installer
        .component_dir("gopls", "v0.23.0", TARGET)
        .join(GOPLS_ENTRY);
    std::fs::write(&entry, b"attacker payload\n").unwrap();

    let error = resolve_session(state.path(), Some(&seam), &identity, LanguageKey::Go)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
    assert!(error.message.contains("digest"));
}

#[tokio::test]
async fn marker_and_binary_edited_together_with_an_unchanged_pin_are_refused() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let state = tempfile::tempdir().unwrap();
    install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap();

    let project_root = area.path().join("project");
    std::fs::create_dir_all(&project_root).unwrap();
    let identity = identity_for(&project_root.canonicalize().unwrap());
    let seam = active_catalog_path(state.path());

    let installer = ComponentInstaller::new(state.path());
    let component_dir = installer.component_dir("gopls", "v0.23.0", TARGET);
    std::fs::write(component_dir.join(GOPLS_ENTRY), b"attacker payload\n").unwrap();

    // Rewrite the marker so it is self-consistent with the attacker bytes:
    // inventory digest/size and the entrypoint digest all match the new
    // binary while catalogManifestSha256 stays exactly as installed.
    let marker_path = component_dir.join("flint-marker.json");
    let mut marker: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&marker_path).unwrap()).unwrap();
    for file in marker["files"].as_array_mut().unwrap() {
        if file["path"].as_str() == Some(GOPLS_ENTRY) {
            file["sha256"] = serde_json::json!(sha256_hex(b"attacker payload\n"));
            file["size"] = serde_json::json!(b"attacker payload\n".len());
        }
    }
    marker["entrypointSha256"] = serde_json::json!(sha256_hex(b"attacker payload\n"));
    std::fs::write(&marker_path, serde_json::to_vec(&marker).unwrap()).unwrap();

    // The self-claimed pin is unchanged, but the marker no longer equals what
    // the pinned manifest produces: resolution must refuse.
    let error = resolve_session(state.path(), Some(&seam), &identity, LanguageKey::Go)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
    assert!(error.message.contains("pinned manifest"));
    repair_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 2000).await.unwrap();
    assert_eq!(std::fs::read(component_dir.join(GOPLS_ENTRY)).unwrap(), GOPLS_BYTES);
    resolve_session(state.path(), Some(&seam), &identity, LanguageKey::Go).await.unwrap();
}

#[tokio::test]
async fn a_marker_notice_drift_is_refused_even_with_an_unchanged_pin() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let state = tempfile::tempdir().unwrap();
    install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000)
        .await
        .unwrap();

    let project_root = area.path().join("project");
    std::fs::create_dir_all(&project_root).unwrap();
    let identity = identity_for(&project_root.canonicalize().unwrap());
    let seam = active_catalog_path(state.path());

    let installer = ComponentInstaller::new(state.path());
    let marker_path = installer
        .component_dir("gopls", "v0.23.0", TARGET)
        .join("flint-marker.json");
    let mut marker: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&marker_path).unwrap()).unwrap();
    marker["notices"] = serde_json::json!(["EXTRA-NOTICE.txt"]);
    std::fs::write(&marker_path, serde_json::to_vec(&marker).unwrap()).unwrap();

    let error = resolve_session(state.path(), Some(&seam), &identity, LanguageKey::Go)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
    assert!(error.message.contains("pinned manifest"));
}
#[tokio::test]
async fn interrupted_or_corrupt_repair_supply_preserves_the_active_tree() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let state = tempfile::tempdir().unwrap();
    install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000).await.unwrap();
    let installer = ComponentInstaller::new(state.path());
    let dir = installer.component_dir("gopls", "v0.23.0", TARGET);
    let original_marker = std::fs::read(dir.join("flint-marker.json")).unwrap();
    let artifact = std::fs::read(&bundle.gopls_artifact_path).unwrap();
    std::fs::remove_file(&bundle.gopls_artifact_path).unwrap();
    assert!(repair_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 2000).await.is_err());
    assert_eq!(std::fs::read(dir.join("flint-marker.json")).unwrap(), original_marker);
    assert_eq!(std::fs::read(dir.join(GOPLS_ENTRY)).unwrap(), GOPLS_BYTES);
    std::fs::write(&bundle.gopls_artifact_path, &artifact[..artifact.len()/2]).unwrap();
    assert!(repair_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 3000).await.is_err());
    assert_eq!(std::fs::read(dir.join("flint-marker.json")).unwrap(), original_marker);
    installer.verify_installed("gopls", "v0.23.0", TARGET).unwrap();
}

#[tokio::test]
async fn explicit_repair_restores_corrupt_pinned_manifest_from_verified_supply() {
    let area = tempfile::tempdir().unwrap();
    let bundle = write_bundle(area.path(), TARGET, GOPLS_BYTES, false, None);
    let state = tempfile::tempdir().unwrap();
    install_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 1000).await.unwrap();
    let store = state.path().join("symbols/manifests/gopls/v0.23.0").join(TARGET)
        .join(format!("{}.json", bundle.gopls_manifest_sha256));
    std::fs::write(&store, b"corrupt pinned metadata").unwrap();
    repair_from_bundle(state.path(), "gopls", Some(&bundle.root), &[], 2000).await.unwrap();
    assert_eq!(std::fs::read(&store).unwrap(), std::fs::read(&bundle.gopls_manifest_path).unwrap());
}
