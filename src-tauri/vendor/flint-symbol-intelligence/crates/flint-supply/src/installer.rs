use flint_symbols::{
    decode_base64, parse_catalog, sha256_hex, verify_component, verify_installed_against_marker,
    verify_unpacked_file, ComponentArtifactProvider, InstalledMarker,
};
use std::path::{Path, PathBuf};
/// Installer version recorded in every marker.
/// Archive bounds for component artifacts.
const ARCHIVE_ENTRY_LIMIT: u64 = 20_000;
const ARCHIVE_BYTE_LIMIT: u64 = 512 * 1024 * 1024;

pub struct ComponentInstaller {
    state_root: PathBuf,
}

impl ComponentInstaller {
    pub fn new(state_root: &Path) -> Self {
        Self {
            state_root: state_root.to_path_buf(),
        }
    }

    fn symbols_root(&self) -> PathBuf {
        self.state_root.join("symbols")
    }

    pub fn component_dir(&self, component_id: &str, version: &str, target: &str) -> PathBuf {
        self.symbols_root()
            .join("components")
            .join(component_id)
            .join(version)
            .join(target)
    }

    fn marker_path(component_path: &Path) -> PathBuf {
        component_path.join("flint-marker.json")
    }

    /// Install (or reuse) a catalog-selected component.
    ///
    /// The prior verified component stays usable until the newly staged tree
    /// passes every check and is atomically swapped in; any failure before
    /// activation leaves it untouched. Identical inputs produce identical
    /// marker bytes regardless of provider.
    pub async fn install<P: ComponentArtifactProvider + ?Sized>(
        &self,
        catalog_document: &str,
        component_id: &str,
        target: &str,
        provider: &P,
        now_unix_millis: u64,
    ) -> Result<Vec<u8>, flint_core::FlintError> {
        let _lock = crate::process::component_lock::acquire_lock(&self.symbols_root().join("install.lock"))
            .map_err(|error| {
                flint_core::FlintError::new(
                    flint_core::ErrorCode::IoDenied,
                    format!("component install lock failed: {error}"),
                )
            })?;

        let catalog = parse_catalog(catalog_document).map_err(symbols_error)?;
        let record = catalog.select(component_id, target).map_err(symbols_error)?;
        let verified = verify_component(provider, record)
            .await
            .map_err(symbols_error)?;

        // Reuse an already-verified identical installation byte-stably.
        let destination = self.component_dir(
            &verified.manifest.component_id,
            &verified.manifest.server_version,
            &verified.manifest.target,
        );
        if let Some(existing) = self.read_marker(&destination)? {
            if existing.catalog_manifest_sha256 == record.manifest_sha256 {
                self.verify_marker_files(&destination, &existing)?;
                return serde_json::to_vec(&existing)
                    .map_err(|error| internal(format!("marker encode failed: {error}")));
            }
            return Err(flint_core::FlintError::new(
                flint_core::ErrorCode::CapabilityDrift,
                "repair may not change the selected version; uninstall first",
            ));
        }

        let unpacked = unpack(&verified.manifest, &verified.artifact)?;
        if unpacked.len() != verified.manifest.files.len() {
            return Err(internal(format!(
                "archive produced {} files but manifest lists {}",
                unpacked.len(),
                verified.manifest.files.len()
            )));
        }
        let mut staged: Vec<(PathBuf, Vec<u8>)> = Vec::new();
        for (relative, content) in unpacked {
            let path_text = relative.to_string_lossy().replace('\\', "/");
            verify_unpacked_file(&verified.manifest, &path_text, &content)
                .map_err(symbols_error)?;
            staged.push((relative, content));
        }

        let marker = InstalledMarker::from_manifest(
            &verified.manifest,
            &record.manifest_sha256,
            now_unix_millis,
        )
        ;
        let marker_bytes = marker
            .to_json_bytes()
            .map_err(|error| internal(error.message))?;
        staged.push((PathBuf::from("flint-marker.json"), marker_bytes.clone()));

        let filesystem = crate::filesystem::FileSystem::new(&self.state_root)?;
        let relative_destination = destination
            .strip_prefix(&self.state_root)
            .map_err(|_| internal("component destination escapes state root"))?
            .to_path_buf();
        if let Some(parent) = relative_destination.parent() {
            filesystem
                .create_dir(filesystem.root(), parent, true)
                .map_err(|error| internal(format!("component staging failed: {error}")))?;
        }
        filesystem
            .replace_tree_with_executables(
                filesystem.root(), &relative_destination, &staged,
                &verified.manifest.files.iter().filter(|file| file.executable)
                    .map(|file| PathBuf::from(&file.path)).collect::<Vec<_>>(),
            )
            .map_err(|error| {
                flint_core::FlintError::new(
                    flint_core::ErrorCode::CapabilitySpawnFailed,
                    format!("component activation failed: {error}"),
                )
            })?;
        Ok(marker_bytes)
    }

    /// Transactional repair: fetch and verify the full replacement byte set
    /// first, then atomically swap the installed tree with
    /// `replace_tree_with_executables` - there is no uninstall window. An
    /// identical already-healthy installation is reused byte-stably; a
    /// drift within the same selected identity is replaced; selecting a
    /// different manifest identity over an existing one is refused.
    pub async fn repair<P: ComponentArtifactProvider + ?Sized>(
        &self,
        catalog_document: &str,
        component_id: &str,
        target: &str,
        provider: &P,
        now_unix_millis: u64,
    ) -> Result<Vec<u8>, flint_core::FlintError> {
        let _lock = crate::process::component_lock::acquire_lock(&self.symbols_root().join("install.lock"))
            .map_err(|error| {
                flint_core::FlintError::new(
                    flint_core::ErrorCode::IoDenied,
                    format!("component install lock failed: {error}"),
                )
            })?;

        let catalog = parse_catalog(catalog_document).map_err(symbols_error)?;
        let record = catalog.select(component_id, target).map_err(symbols_error)?;
        // Every replacement byte is fetched and verified before the first
        // filesystem effect on the installed tree.
        let verified = verify_component(provider, record).await.map_err(symbols_error)?;

        let destination = self.component_dir(
            &verified.manifest.component_id,
            &verified.manifest.server_version,
            &verified.manifest.target,
        );
        if let Some(existing) = self.read_marker(&destination)? {
            if existing.catalog_manifest_sha256 == record.manifest_sha256 {
                let expected_marker = InstalledMarker::from_manifest(
                    &verified.manifest, &record.manifest_sha256, existing.installed_at_unix_millis,
                );
                let old_value = serde_json::to_value(&existing).map_err(|error| internal(error.to_string()))?;
                let expected_value = serde_json::to_value(&expected_marker).map_err(|error| internal(error.to_string()))?;
                if old_value == expected_value && self.verify_marker_files(&destination, &expected_marker).is_ok() {
                    return serde_json::to_vec(&existing)
                        .map_err(|error| internal(format!("marker encode failed: {error}")));
                }
                // The same verified identity drifted on disk; it is replaced
                // atomically below.
            } else {
                return Err(flint_core::FlintError::new(
                    flint_core::ErrorCode::CapabilityDrift,
                    "repair may not change the selected version; uninstall first",
                ));
            }
        }

        let unpacked = unpack(&verified.manifest, &verified.artifact)?;
        if unpacked.len() != verified.manifest.files.len() {
            return Err(internal(format!(
                "archive produced {} files but manifest lists {}",
                unpacked.len(),
                verified.manifest.files.len()
            )));
        }
        let mut staged: Vec<(PathBuf, Vec<u8>)> = Vec::new();
        for (relative, content) in unpacked {
            let path_text = relative.to_string_lossy().replace('\\', "/");
            verify_unpacked_file(&verified.manifest, &path_text, &content)
                .map_err(symbols_error)?;
            staged.push((relative, content));
        }

        let marker = InstalledMarker::from_manifest(
            &verified.manifest,
            &record.manifest_sha256,
            now_unix_millis,
        );
        let marker_bytes = marker
            .to_json_bytes()
            .map_err(|error| internal(error.message))?;
        staged.push((PathBuf::from("flint-marker.json"), marker_bytes.clone()));

        let filesystem = crate::filesystem::FileSystem::new(&self.state_root)?;
        let relative_destination = destination
            .strip_prefix(&self.state_root)
            .map_err(|_| internal("component destination escapes state root"))?
            .to_path_buf();
        if let Some(parent) = relative_destination.parent() {
            filesystem
                .create_dir(filesystem.root(), parent, true)
                .map_err(|error| internal(format!("component staging failed: {error}")))?;
        }
        filesystem
            .replace_tree_with_executables(
                filesystem.root(), &relative_destination, &staged,
                &verified.manifest.files.iter().filter(|file| file.executable)
                    .map(|file| PathBuf::from(&file.path)).collect::<Vec<_>>(),
            )
            .map_err(|error| {
                flint_core::FlintError::new(
                    flint_core::ErrorCode::CapabilitySpawnFailed,
                    format!("component repair activation failed: {error}"),
                )
            })?;
        Ok(marker_bytes)
    }

    /// Re-verify an installed component against its marker. Any drift blocks
    /// launch.
    pub fn verify_installed(
        &self,
        component_id: &str,
        version: &str,
        target: &str,
    ) -> Result<(), flint_core::FlintError> {
        let dir = self.component_dir(component_id, version, target);
        let marker = self
            .read_marker(&dir)?
            .ok_or_else(|| internal("no installed marker found"))?;
        self.verify_marker_files(&dir, &marker)
    }

    /// Remove one installed component. Rejected while a session uses it.
    pub fn uninstall(
        &self,
        component_id: &str,
        version: &str,
        target: &str,
        in_use: bool,
    ) -> Result<(), flint_core::FlintError> {
        if in_use {
            return Err(flint_core::FlintError::new(
                flint_core::ErrorCode::CapabilityDrift,
                format!("component {component_id} is in use and cannot be removed"),
            ));
        }
        let _lock = crate::process::component_lock::acquire_lock(&self.symbols_root().join("install.lock"))
            .map_err(|error| {
                flint_core::FlintError::new(
                    flint_core::ErrorCode::IoDenied,
                    format!("component install lock failed: {error}"),
                )
            })?;
        let dir = self.component_dir(component_id, version, target);
        if !dir.exists() {
            return Err(internal("component is not installed"));
        }
        let relative = dir
            .strip_prefix(&self.state_root)
            .map_err(|_| internal("component path escapes state root"))?
            .to_path_buf();
        let filesystem = crate::filesystem::FileSystem::new(&self.state_root)?;
        filesystem.remove(filesystem.root(), &relative, true, true)?;
        Ok(())
    }

    fn read_marker(
        &self,
        component_path: &Path,
    ) -> Result<Option<InstalledMarker>, flint_core::FlintError> {
        let path = Self::marker_path(component_path);
        if !path.exists() {
            return Ok(None);
        }
        let bytes = std::fs::read(&path)
            .map_err(|error| internal(format!("marker read failed: {error}")))?;
        let marker: InstalledMarker = serde_json::from_slice(&bytes)
            .map_err(|error| internal(format!("marker parse failed: {error}")))?;
        Ok(Some(marker))
    }

    pub fn verify_marker_files(
        &self,
        component_path: &Path,
        marker: &InstalledMarker,
    ) -> Result<(), flint_core::FlintError> {
        let filesystem = crate::filesystem::FileSystem::new(component_path)?;
        let executable_files: std::collections::BTreeMap<_, _> = marker.files.iter()
            .map(|entry| (entry.path.as_str(), entry.executable)).collect();
        verify_installed_against_marker(marker, |relative| {
            filesystem.read_component_file(Path::new(relative), executable_files[relative]).ok()
        })
        .map_err(symbols_error)
    }
}

pub fn unpack(
    manifest: &flint_symbols::ComponentManifest,
    artifact: &[u8],
) -> Result<Vec<(PathBuf, Vec<u8>)>, flint_core::FlintError> {
    use flint_symbols::ArchiveFormat::*;
    let (entry_limit, byte_limit) = component_archive_limits(manifest);
    let files = match manifest.archive_format {
        TarXz => {
            let omissions = approved_node_link_omissions(manifest);
            let prefixes = rust_payload_prefixes(manifest)?;
            if omissions.is_empty() && prefixes.is_empty() {
                crate::archive::extract_tar_xz(artifact, entry_limit, byte_limit)
            } else {
                crate::archive::extract_component_tar_xz(artifact, entry_limit, byte_limit, &omissions, &prefixes)
            }.map(component_files)
        },
        Zip => crate::archive::extract_component_zip(artifact, entry_limit, byte_limit)
            .map(component_files),
        TarGzip => crate::archive::extract_component_tar_gzip(artifact, entry_limit, byte_limit)
            .map(component_files),
        Gzip => crate::archive::extract_component_gzip(artifact, Path::new(&manifest.entrypoint), byte_limit)
            .map(component_files),
        Files => {
            // Inline container: {"files": [{"path": "...", "base64": "..."}]}.
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct InlineFile {
                path: String,
                base64: String,
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct InlineContainer {
                files: Vec<InlineFile>,
            }
            let container: InlineContainer = serde_json::from_slice(artifact)
                .map_err(|error| internal(format!("inline artifact invalid: {error}")))?;
            let mut entries = Vec::new();
            let mut bytes = 0u64;
            if container.files.len() as u64 > entry_limit { return Err(internal("inline component entry limit exceeded")); }
            for file in container.files {
                let decoded = decode_base64(&file.base64).map_err(symbols_error)?;
                bytes = bytes.checked_add(decoded.len() as u64).ok_or_else(|| internal("inline component size overflow"))?;
                if bytes > byte_limit { return Err(internal("inline component byte limit exceeded")); }
                entries.push((PathBuf::from(&file.path), decoded));
            }
            Ok(entries)
        }
    }?;
    normalize_component_files(manifest, files)
}

pub fn component_archive_limits(manifest: &flint_symbols::ComponentManifest) -> (u64, u64) {
    if manifest.component_id == "rust-toolchain" && manifest.layout == flint_symbols::selection::InstallLayout::RustPayloads {
        (100_000, 3 * 1024 * 1024 * 1024)
    } else { (ARCHIVE_ENTRY_LIMIT, ARCHIVE_BYTE_LIMIT) }
}

pub fn rust_payload_prefixes(manifest: &flint_symbols::ComponentManifest) -> Result<Vec<PathBuf>, flint_core::FlintError> {
    if manifest.layout != flint_symbols::selection::InstallLayout::RustPayloads { return Ok(Vec::new()); }
    let triple = match manifest.target.as_str() {
        "windows-x86_64" => "x86_64-pc-windows-msvc",
        "linux-glibc-x86_64" => "x86_64-unknown-linux-gnu",
        "linux-glibc-aarch64" => "aarch64-unknown-linux-gnu",
        _ => return Err(internal("unsupported Rust payload target")),
    };
    Ok(["rustc".into(), "cargo".into(), format!("rust-std-{triple}"), "components".into(),
        "LICENSE-APACHE".into(), "LICENSE-MIT".into(), "COPYRIGHT".into()]
        .into_iter().map(|path: String| Path::new(&manifest.archive_root).join(path)).collect())
}

fn normalize_component_files(
    manifest: &flint_symbols::ComponentManifest,
    files: Vec<(PathBuf, Vec<u8>)>,
) -> Result<Vec<(PathBuf, Vec<u8>)>, flint_core::FlintError> {
    use flint_symbols::selection::InstallLayout;
    let mut normalized = std::collections::BTreeMap::new();
    let root = Path::new(&manifest.archive_root);
    let rust_std = if manifest.layout == InstallLayout::RustPayloads {
        let triple = match manifest.target.as_str() {
            "windows-x86_64" => "x86_64-pc-windows-msvc",
            "linux-glibc-x86_64" => "x86_64-unknown-linux-gnu",
            "linux-glibc-aarch64" => "aarch64-unknown-linux-gnu",
            _ => return Err(internal("unsupported Rust payload target")),
        };
        let name = format!("rust-std-{triple}");
        let components = files.iter().find(|(path, _)| path == &root.join("components"))
            .ok_or_else(|| internal("Rust distribution components file missing"))?;
        let text = std::str::from_utf8(&components.1).map_err(|_| internal("invalid Rust components file"))?;
        if ["rustc", "cargo", name.as_str()].iter().any(|name| !text.lines().any(|line| line == *name)) {
            return Err(internal("Rust distribution is missing a required payload"));
        }
        Some(name)
    } else { None };
    let mut rust_payloads = std::collections::BTreeSet::new();
    for (path, bytes) in files {
        let relative = if root == Path::new(".") { path.as_path() }
            else { path.strip_prefix(root).map_err(|_| internal("component member is outside archiveRoot"))? };
        let destination = match manifest.layout {
            InstallLayout::Preserve => path.clone(),
            InstallLayout::StripRoot => relative.to_path_buf(),
            InstallLayout::RustPayloads => {
                let mut parts = relative.components();
                let first = parts.next().ok_or_else(|| internal("empty Rust payload member"))?;
                let payload = first.as_os_str().to_str().ok_or_else(|| internal("non-UTF-8 Rust payload"))?;
                if payload == "rustc" || payload == "cargo" || Some(payload) == rust_std.as_deref() {
                    let rest = parts.as_path();
                    if rest == Path::new("manifest.in") || rest.as_os_str().is_empty() { continue; }
                    rust_payloads.insert(payload.to_string());
                    rest.to_path_buf()
                } else if ["LICENSE-APACHE", "LICENSE-MIT", "COPYRIGHT"].contains(&payload) && parts.next().is_none() {
                    relative.to_path_buf()
                } else { continue; }
            }
            InstallLayout::BuildGoModule => return Err(internal("Go source modules must be built before installation")),
        };
        match normalized.entry(destination) {
            std::collections::btree_map::Entry::Vacant(entry) => { entry.insert(bytes); }
            std::collections::btree_map::Entry::Occupied(entry) => {
                if manifest.layout != InstallLayout::RustPayloads || entry.get() != &bytes {
                    return Err(internal("component layout produced duplicate files"));
                }
            }
        }
    }
    if rust_std.is_some() {
        let suffix = if manifest.target == "windows-x86_64" { ".exe" } else { "" };
        if rust_payloads.len() != 3 || ["cargo", "rustc"].iter()
            .any(|name| !normalized.contains_key(&PathBuf::from(format!("bin/{name}{suffix}")))) {
            return Err(internal("Rust payload is missing a required executable or library"));
        }
    }
    for embedded in &manifest.embedded_files {
        if normalized.insert(PathBuf::from(&embedded.path), embedded.content.as_bytes().to_vec()).is_some() {
            return Err(internal("embedded component file collides with an archive member"));
        }
    }
    Ok(normalized.into_iter().collect())
}

fn component_files(entries: Vec<crate::archive::ArchiveEntry>) -> Vec<(PathBuf, Vec<u8>)> {
    entries.into_iter().filter_map(|entry| match entry {
        crate::archive::ArchiveEntry::File(path, bytes) => Some((path, bytes)),
        crate::archive::ArchiveEntry::Directory(_) => None,
    }).collect()
}

fn approved_node_link_omissions(manifest: &flint_symbols::ComponentManifest) -> std::collections::BTreeMap<PathBuf, String> {
    if manifest.component_id != "node-runtime" || manifest.server_version != "v24.19.0"
        || manifest.archive_format != flint_symbols::ArchiveFormat::TarXz {
        return std::collections::BTreeMap::new();
    }
    let root = match (manifest.target.as_str(), manifest.artifact_sha256.as_str()) {
        ("linux-glibc-x86_64", "14b342e71204f811bde6153be8e04b62aef63c236fef92b55f9c83154b409647") => "node-v24.19.0-linux-x64",
        ("linux-glibc-aarch64", "01443c1e1a29e531ccad5a46fefa6df490d2189c49f7955904aecdbb0fe86fdc") => "node-v24.19.0-linux-arm64",
        _ => return std::collections::BTreeMap::new(),
    };
    [
        ("corepack", "../lib/node_modules/corepack/dist/corepack.js"),
        ("npm", "../lib/node_modules/npm/bin/npm-cli.js"),
        ("npx", "../lib/node_modules/npm/bin/npx-cli.js"),
    ].into_iter().map(|(name, target)| (Path::new(root).join("bin").join(name), target.to_string())).collect()
}

fn internal(message: impl Into<String>) -> flint_core::FlintError {
    flint_core::FlintError::new(flint_core::ErrorCode::InternalError, message)
}

fn symbols_error(error: flint_symbols::SymbolError) -> flint_core::FlintError {
    flint_core::FlintError::new(
        flint_core::ErrorCode::CapabilityDrift,
        format!("{}: {}", serde_json::to_value(error.code).map(|v| v.to_string()).unwrap_or_default(), error.message),
    )
}

/// Convenience re-export so hosts can hash without pulling sha2 directly.
pub fn component_digest(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node_manifest() -> flint_symbols::ComponentManifest {
        flint_symbols::ComponentManifest {
            schema_version: 1,
            component_id: "node-runtime".into(),
            server_version: "v24.19.0".into(),
            target: "linux-glibc-x86_64".into(),
            source: "https://nodejs.org/dist/v24.19.0/node-v24.19.0-linux-x64.tar.xz".into(),
            artifact_sha256: "14b342e71204f811bde6153be8e04b62aef63c236fef92b55f9c83154b409647".into(),
            source_verification: None,
            archive_format: flint_symbols::ArchiveFormat::TarXz,
            extraction_root: ".".into(), files: Vec::new(), entrypoint: "bin/node".into(),
            archive_root: ".".into(), layout: flint_symbols::selection::InstallLayout::Preserve,
            embedded_files: Vec::new(),
            entrypoint_sha256: "a".repeat(64), notices: Vec::new(),
        }
    }

    #[test]
    fn node_link_exception_requires_the_exact_approved_component_identity() {
        let mut manifest = node_manifest();
        let omissions = approved_node_link_omissions(&manifest);
        assert_eq!(omissions.len(), 3);
        assert_eq!(omissions[Path::new("node-v24.19.0-linux-x64/bin/npm")], "../lib/node_modules/npm/bin/npm-cli.js");
        manifest.artifact_sha256 = "a".repeat(64);
        assert!(approved_node_link_omissions(&manifest).is_empty());
        manifest.artifact_sha256 = "14b342e71204f811bde6153be8e04b62aef63c236fef92b55f9c83154b409647".into();
        manifest.server_version = "v24.18.0".into();
        assert!(approved_node_link_omissions(&manifest).is_empty());
        manifest.server_version = "v24.19.0".into();
        manifest.component_id = "typescript-language-server".into();
        assert!(approved_node_link_omissions(&manifest).is_empty());
    }

    #[test]
    fn rust_layout_selects_only_the_three_verified_payloads() {
        let mut manifest = node_manifest();
        manifest.component_id = "rust-toolchain".into();
        manifest.server_version = "1.97.1".into();
        manifest.archive_root = "rust-1.97.1-x86_64-unknown-linux-gnu".into();
        manifest.layout = flint_symbols::selection::InstallLayout::RustPayloads;
        let file = |path: &str, bytes: &[u8]| (Path::new(&manifest.archive_root).join(path), bytes.to_vec());
        let files = vec![
            file("components", b"rustc\ncargo\nrust-std-x86_64-unknown-linux-gnu\nrust-docs\n"),
            file("rustc/bin/rustc", b"compiler"),
            file("cargo/bin/cargo", b"cargo"),
            file("rust-std-x86_64-unknown-linux-gnu/lib/rustlib/x86_64-unknown-linux-gnu/lib/std.rlib", b"std"),
            file("rustc/manifest.in", b"bin/rustc\n"),
            file("rust-docs/share/doc/ignored", b"excluded"),
            file("COPYRIGHT", b"copyright"),
            file("rustc/share/common", b"same"),
            file("cargo/share/common", b"same"),
        ];
        let output = normalize_component_files(&manifest, files.clone()).unwrap();
        assert_eq!(output.len(), 5);
        assert!(output.iter().any(|(path, bytes)| path == Path::new("bin/rustc") && bytes == b"compiler"));
        assert!(!output.iter().any(|(path, _)| path.to_string_lossy().contains("ignored")));
        let mut conflict = files.clone();
        conflict.last_mut().unwrap().1 = b"different".to_vec();
        assert!(normalize_component_files(&manifest, conflict).is_err());
        let missing: Vec<_> = files.into_iter().filter(|(path, _)| !path.ends_with("bin/cargo")).collect();
        assert!(normalize_component_files(&manifest, missing).is_err());
    }
}
