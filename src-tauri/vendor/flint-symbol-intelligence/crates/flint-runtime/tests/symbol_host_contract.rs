//! Installer conformance from specification Sections 14.2 through 14.4:
//! verified offline/in-memory providers, byte-identical markers, digest
//! mismatch rejection without mutation, drift blocking, repair, rollback,
//! uninstall-in-use, and bounded tar.xz extraction.

use flint_runtime::symbol_host::ComponentInstaller;
use flint_runtime::project::ProjectRegistry;
use flint_runtime::symbol_watcher::RuntimeSymbolWatcher;
use flint_symbols::{sha256_hex, ComponentArtifactProvider, CatalogRecord};
use async_trait::async_trait;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

const TARGET: &str = if cfg!(target_os = "windows") {
    "windows-x86_64"
} else {
    "linux-glibc-x86_64"
};

struct Fixture {
    catalog: String,
    manifest: Vec<u8>,
    artifact: Vec<u8>,
}

impl Fixture {
    fn entrypoint_bytes(&self) -> Vec<u8> {
        b"#!/usr/bin/env node\nconsole.log('tls');\n".to_vec()
    }
    fn notice_bytes(&self) -> Vec<u8> {
        b"Apache-2.0 OR MIT notices live here.\n".to_vec()
    }

    fn build_tar(&self) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, bytes) in [
            ("package/lib/cli.mjs", self.entrypoint_bytes()),
            ("NOTICE", self.notice_bytes()),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, name, bytes.as_slice())
                .unwrap();
        }
        builder.into_inner().unwrap()
    }

    /// Build a real tar.xz archive containing the manifest's files.
    fn build_tar_xz(&self) -> Vec<u8> {
        let tar = self.build_tar();
        let mut writer = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::default()).unwrap();
        writer.write_all(&tar).unwrap();
        writer.finish().unwrap()
    }

    fn manifest_document(&self, archive_sha256: &str) -> String {
        serde_json::json!({
            "schemaVersion": 1,
            "componentId": "typescript-language-server",
            "serverVersion": "5.3.0",
            "target": TARGET,
            "source": format!("fixture://{archive_sha256}"),
            "artifactSha256": archive_sha256,
            "archiveFormat": "tar_xz",
            "extractionRoot": ".",
            "files": [
                {"path": "package/lib/cli.mjs", "sha256": sha256_hex(&self.entrypoint_bytes()), "size": self.entrypoint_bytes().len(), "executable": true},
                {"path": "NOTICE", "sha256": sha256_hex(&self.notice_bytes()), "size": self.notice_bytes().len()}
            ],
            "entrypoint": "package/lib/cli.mjs",
            "entrypointSha256": sha256_hex(&self.entrypoint_bytes()),
            "notices": ["NOTICE"]
        })
        .to_string()
    }

    fn catalog_document(&self, manifest_sha256: &str) -> String {
        let record = serde_json::json!({
            "componentId": "typescript-language-server",
            "language": "typescript",
            "serverVersion": "5.3.0",
            "adapterVersion": 1,
            "protocolProfile": "flint-symbols-v1",
            "target": TARGET,
            "artifactSource": {"kind": "in-memory"},
            "manifestSha256": manifest_sha256,
            "entrypoint": "package/lib/cli.mjs",
            "argv": ["--stdio"],
            "runtimeComponent": null,
            "license": "Apache-2.0 OR MIT",
            "sourceUrl": "https://github.com/typescript-language-server/typescript-language-server"
        });
        serde_json::json!({"schemaVersion": 1u32, "components": [record]}).to_string()
    }

    fn valid(&self) -> Self {
        let artifact = self.build_tar_xz();
        let archive_hash = sha256_hex(&artifact);
        let manifest_text = self.manifest_document(&archive_hash);
        let manifest_hash = sha256_hex(manifest_text.as_bytes());
        Self {
            catalog: self.catalog_document(&manifest_hash),
            manifest: manifest_text.into_bytes(),
            artifact,
        }
    }

    #[allow(dead_code)]
    fn corrupted_artifact(mut self) -> Self {
        self.artifact.push(0);
        self
    }
}


#[derive(Clone)]
struct InMemoryProvider {
    fixture: Arc<Fixture>,
    corrupt_manifest: bool,
}

impl InMemoryProvider {
    fn new(fixture: &Fixture) -> Self {
        Self {
            fixture: Arc::new(Fixture {
                catalog: fixture.catalog.clone(),
                manifest: fixture.manifest.clone(),
                artifact: fixture.artifact.clone(),
            }),
            corrupt_manifest: false,
        }
    }
    fn with_corrupt_manifest(fixture: &Fixture) -> Self {
        let mut provider = Self::new(fixture);
        provider.corrupt_manifest = true;
        provider
    }
}

#[async_trait]
impl ComponentArtifactProvider for InMemoryProvider {
    async fn fetch_manifest(
        &self,
        _record: &CatalogRecord,
    ) -> Result<Vec<u8>, flint_symbols::SymbolError> {
        if self.corrupt_manifest {
            let mut bytes = self.fixture.manifest.clone();
            bytes[0] ^= 0xff;
            return Ok(bytes);
        }
        Ok(self.fixture.manifest.clone())
    }

    async fn fetch_artifact(
        &self,
        _record: &CatalogRecord,
    ) -> Result<Vec<u8>, flint_symbols::SymbolError> {
        Ok(self.fixture.artifact.clone())
    }
}

fn build_fixture() -> Fixture {
    Fixture {
        catalog: String::new(),
        manifest: Vec::new(),
        artifact: Vec::new(),
    }
    .valid()
}

#[tokio::test]
async fn an_altered_archive_is_rejected_even_when_its_extracted_files_match() {
    let fixture = build_fixture().corrupted_artifact();
    let state = tempfile::tempdir().unwrap();
    let installer = ComponentInstaller::new(state.path());
    let result = installer.install(
        &fixture.catalog, "typescript-language-server", TARGET,
        &InMemoryProvider::new(&fixture), 1000,
    ).await;
    assert!(result.is_err(), "archive identity must be checked before extraction");
    assert!(!installer.component_dir("typescript-language-server", "5.3.0", TARGET).exists());
}

#[tokio::test]
async fn duplicate_component_archive_members_refuse_before_activation() {
    let mut fixture = build_fixture();
    let mut builder = tar::Builder::new(Vec::new());
    for (name, bytes) in [
        ("package/lib/cli.mjs", fixture.entrypoint_bytes()),
        ("package/lib/cli.mjs", fixture.entrypoint_bytes()),
        ("NOTICE", fixture.notice_bytes()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, bytes.as_slice()).unwrap();
    }
    let mut writer = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::default()).unwrap();
    writer.write_all(&builder.into_inner().unwrap()).unwrap();
    fixture.artifact = writer.finish().unwrap();
    fixture.manifest = fixture.manifest_document(&sha256_hex(&fixture.artifact)).into_bytes();
    fixture.catalog = fixture.catalog_document(&sha256_hex(&fixture.manifest));
    let state = tempfile::tempdir().unwrap();
    let installer = ComponentInstaller::new(state.path());
    assert!(installer.install(&fixture.catalog, "typescript-language-server", TARGET,
        &InMemoryProvider::new(&fixture), 1000).await.is_err());
    assert!(!installer.component_dir("typescript-language-server", "5.3.0", TARGET).exists());
}

#[tokio::test]
async fn component_root_normalization_and_embedded_notices_share_the_verified_inventory() {
    let mut fixture = build_fixture();
    let mut builder = tar::Builder::new(Vec::new());
    for (name, bytes) in [
        ("bundle/package/lib/cli.mjs", fixture.entrypoint_bytes()),
        ("bundle/NOTICE", fixture.notice_bytes()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, bytes.as_slice()).unwrap();
    }
    let mut writer = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::default()).unwrap();
    writer.write_all(&builder.into_inner().unwrap()).unwrap();
    fixture.artifact = writer.finish().unwrap();
    let mut manifest: serde_json::Value = serde_json::from_slice(&fixture.manifest).unwrap();
    manifest["artifactSha256"] = sha256_hex(&fixture.artifact).into();
    manifest["archiveRoot"] = "bundle".into();
    manifest["layout"] = "strip_root".into();
    manifest["embeddedFiles"] = serde_json::json!([{"path": "LICENSE", "content": "reviewed license\n"}]);
    manifest["files"].as_array_mut().unwrap().push(serde_json::json!({
        "path": "LICENSE", "sha256": sha256_hex(b"reviewed license\n"), "size": 17,
    }));
    manifest["notices"].as_array_mut().unwrap().push("LICENSE".into());
    fixture.manifest = serde_json::to_vec(&manifest).unwrap();
    fixture.catalog = fixture.catalog_document(&sha256_hex(&fixture.manifest));
    let state = tempfile::tempdir().unwrap();
    let installer = ComponentInstaller::new(state.path());
    installer.install(&fixture.catalog, "typescript-language-server", TARGET,
        &InMemoryProvider::new(&fixture), 1000).await.unwrap();
    let installed = installer.component_dir("typescript-language-server", "5.3.0", TARGET);
    assert!(!installed.join("bundle").exists());
    assert_eq!(std::fs::read(installed.join("package/lib/cli.mjs")).unwrap(), fixture.entrypoint_bytes());
    assert_eq!(std::fs::read(installed.join("LICENSE")).unwrap(), b"reviewed license\n");
}

#[tokio::test]
async fn gzip_and_tgz_components_install_all_declared_content() {
    for format in ["gzip", "tar_gzip"] {
        let mut fixture = build_fixture();
        let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        writer.write_all(&if format == "gzip" { fixture.entrypoint_bytes() } else { fixture.build_tar() }).unwrap();
        fixture.artifact = writer.finish().unwrap();
        let mut manifest: serde_json::Value = serde_json::from_slice(&fixture.manifest).unwrap();
        manifest["artifactSha256"] = sha256_hex(&fixture.artifact).into();
        manifest["archiveFormat"] = format.into();
        if format == "gzip" {
            manifest["embeddedFiles"] = serde_json::json!([{
                "path": "NOTICE", "content": String::from_utf8(fixture.notice_bytes()).unwrap(),
            }]);
        }
        fixture.manifest = serde_json::to_vec(&manifest).unwrap();
        fixture.catalog = fixture.catalog_document(&sha256_hex(&fixture.manifest));
        let state = tempfile::tempdir().unwrap();
        let installer = ComponentInstaller::new(state.path());
        installer.install(&fixture.catalog, "typescript-language-server", TARGET,
            &InMemoryProvider::new(&fixture), 1000).await.unwrap();
        let installed = installer.component_dir("typescript-language-server", "5.3.0", TARGET);
        assert_eq!(std::fs::read(installed.join("package/lib/cli.mjs")).unwrap(), fixture.entrypoint_bytes());
        assert_eq!(std::fs::read(installed.join("NOTICE")).unwrap(), fixture.notice_bytes());
    }
}

#[tokio::test]
async fn install_verifies_and_activates_with_byte_stable_markers() {
    let fixture = build_fixture();
    let state = tempfile::tempdir().unwrap();
    let installer = ComponentInstaller::new(state.path());
    let provider = InMemoryProvider::new(&fixture);

    let first = installer
        .install(&fixture.catalog, "typescript-language-server", TARGET, &provider, 1000)
        .await
        .unwrap();
    let second = installer
        .install(&fixture.catalog, "typescript-language-server", TARGET, &provider, 2000)
        .await
        .unwrap();
    // Byte-stable reuse: the second install returns the same marker even
    // though the clock moved.
    assert_eq!(first, second);

    let marker: serde_json::Value = serde_json::from_slice(&first).unwrap();
    assert_eq!(marker["componentId"], "typescript-language-server");
    assert_eq!(marker["installedAtUnixMillis"], 1000);
    let cli = marker["files"].as_array().unwrap().iter()
        .find(|entry| entry["path"] == "package/lib/cli.mjs").unwrap();
    assert_eq!(cli["executable"], true);

    // The activated files exist and re-verify against the marker.
    installer.verify_installed("typescript-language-server", "5.3.0", TARGET).unwrap();
    let component_dir = state.path().join("symbols/components/typescript-language-server/5.3.0").join(TARGET);
    assert!(component_dir.join("package/lib/cli.mjs").exists());
    assert!(component_dir.join("NOTICE").exists());
    assert!(component_dir.join("flint-marker.json").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(component_dir.join("package/lib/cli.mjs")).unwrap().permissions().mode() & 0o777, 0o755);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn executable_permission_drift_blocks_component_verification() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = build_fixture();
    let state = tempfile::tempdir().unwrap();
    let installer = ComponentInstaller::new(state.path());
    installer.install(&fixture.catalog, "typescript-language-server", TARGET,
        &InMemoryProvider::new(&fixture), 1000).await.unwrap();
    let file = installer.component_dir("typescript-language-server", "5.3.0", TARGET).join("package/lib/cli.mjs");
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(installer.verify_installed("typescript-language-server", "5.3.0", TARGET).is_err());
}

#[tokio::test]
async fn manifest_digest_mismatch_installs_nothing() {
    let fixture = build_fixture();
    let state = tempfile::tempdir().unwrap();
    let installer = ComponentInstaller::new(state.path());
    let provider = InMemoryProvider::with_corrupt_manifest(&fixture);

    let error = installer
        .install(&fixture.catalog, "typescript-language-server", TARGET, &provider, 1000)
        .await
        .unwrap_err();
    assert!(
        error.message.contains("digest mismatch"),
        "typed mismatch expected, got: {error}"
    );
    assert!(!state.path().join("symbols/components").join("typescript-language-server").exists());
}

#[tokio::test]
async fn drift_blocks_and_repair_restores_the_same_identity() {
    let fixture = build_fixture();
    let state = tempfile::tempdir().unwrap();
    let installer = ComponentInstaller::new(state.path());
    let provider = InMemoryProvider::new(&fixture);

    installer
        .install(&fixture.catalog, "typescript-language-server", TARGET, &provider, 1000)
        .await
        .unwrap();

    // Tamper with an installed file: launch-time verification must block.
    let cli_path = state
        .path()
        .join("symbols/components/typescript-language-server/5.3.0")
        .join(TARGET)
        .join("package/lib/cli.mjs");
    std::fs::write(&cli_path, b"tampered").unwrap();
    assert!(installer.verify_installed("typescript-language-server", "5.3.0", TARGET).is_err());

    // Repair replaces only the same selected identity: with matching marker
    // digest but drifted files, install refuses; the host flow is
    // uninstall-then-install.
    installer
        .install(&fixture.catalog, "typescript-language-server", TARGET, &provider, 3000)
        .await
        .unwrap_err();
    installer.uninstall("typescript-language-server", "5.3.0", TARGET, false).unwrap();
    installer
        .install(&fixture.catalog, "typescript-language-server", TARGET, &provider, 4000)
        .await
        .unwrap();
    installer.verify_installed("typescript-language-server", "5.3.0", TARGET).unwrap();
    assert_eq!(std::fs::read(&cli_path).unwrap(), fixture.entrypoint_bytes());
}

#[tokio::test]
async fn uninstall_in_use_is_rejected() {
    let fixture = build_fixture();
    let state = tempfile::tempdir().unwrap();
    let installer = ComponentInstaller::new(state.path());
    let provider = InMemoryProvider::new(&fixture);

    installer
        .install(&fixture.catalog, "typescript-language-server", TARGET, &provider, 1000)
        .await
        .unwrap();
    let error = installer
        .uninstall("typescript-language-server", "5.3.0", TARGET, true)
        .unwrap_err();
    assert!(error.message.contains("in use"));
    assert!(installer.component_dir("typescript-language-server", "5.3.0", TARGET).exists());

    installer.uninstall("typescript-language-server", "5.3.0", TARGET, false).unwrap();
    assert!(!installer.component_dir("typescript-language-server", "5.3.0", TARGET).exists());
}

#[tokio::test]
async fn concurrent_installs_serialize_on_the_native_lock() {
    let fixture = Arc::new(build_fixture());
    let state = Arc::new(tempfile::tempdir().unwrap());
    let lock_path = state.path().join("symbols/install.lock");
    std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();

    // Hold the native lock; a second installer must fail fast, not corrupt.
    let guard = flint_runtime::process::component_lock::acquire_lock(&lock_path).unwrap();
    let installer = ComponentInstaller::new(state.path());
    let result = installer
        .install(&fixture.catalog, "typescript-language-server", TARGET, &InMemoryProvider::new(&fixture), 1000)
        .await;
    assert!(result.is_err(), "locked install must fail fast");
    drop(guard);
}


#[tokio::test]
async fn cache_watcher_publishes_project_relative_changes_and_coverage_loss() {
    let workspace = tempfile::tempdir().unwrap();
    let registry = ProjectRegistry::new();
    let lease = registry.lease(workspace.path()).unwrap();
    let mut watcher = RuntimeSymbolWatcher::start(&lease).unwrap();
    std::fs::write(workspace.path().join("watched.rs"), b"fn watched() {}\n").unwrap();

    let event = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = watcher.next_event().await.unwrap();
            if event
                .paths
                .iter()
                .any(|path| path.path == std::path::Path::new("watched.rs"))
            {
                break event;
            }
        }
    })
    .await
    .unwrap();
    assert!(event.complete);
    assert!(event.paths.iter().all(|path| !path.path.is_absolute()));

    let lost = watcher.coverage_lost();
    assert!(!lost.complete);
    assert_eq!(lost.paths[0].kind, flint_core::MutationKind::CoverageLost);
    assert!(lost.epoch > event.epoch);
}
