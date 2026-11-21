//! Operator-only production component materialization from the reviewed matrix.

use flint_core::{ErrorCode, FlintError};
use flint_symbols::selection::{ComponentSelection, InstallLayout, SourceFormat};
use flint_symbols::{ArtifactSource, CatalogLanguage, CatalogRecord, ComponentManifest, EmbeddedFile, FileEntry, LanguageKey};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::io::{Cursor, Read, Write};
use sha2::{Digest, Sha256};
use serde::{Deserialize, Serialize};
use flint_symbols::adapters::ResolvedComponent;

pub struct MaterializedComponent {
    pub manifest: ComponentManifest,
    pub manifest_bytes: Vec<u8>,
    pub catalog_record: CatalogRecord,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterializationReport {
    pub selection_sha256: String,
    pub catalog_complete: bool,
    pub catalog_sha256: Option<String>,
    pub network_delivery_complete: bool,
    pub rows: Vec<MaterializationRow>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterializationRow {
    pub component_id: String,
    pub target: String,
    pub manifest_sha256: Option<String>,
    pub source_sha256: Option<String>,
    pub error: Option<FlintError>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NoticeReview {
    schema_version: u32,
    component_id: String,
    version: String,
    selection_sha256: String,
    approved: bool,
    license_expressions: Vec<String>,
    notices: Vec<ReviewedNotice>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReviewedNotice { path: String, sha256: String }

pub async fn materialize_catalog(selection_path: &Path, output_root: &Path, active_install_root: &Path) -> Result<MaterializationReport, FlintError> {
    let input = read_bounded(selection_path, 1024 * 1024)?;
    let expected = include_str!("../../../packaging/symbols/component-selection-v1.sha256")
        .split_whitespace().next().ok_or_else(|| failed("reviewed selection digest missing"))?;
    let selection_sha256 = flint_symbols::sha256_hex(&input);
    if selection_sha256 != expected { return Err(failed("selection differs from the reviewed v1 matrix input")); }
    let selection = flint_symbols::selection::parse_selection(std::str::from_utf8(&input).map_err(|_| failed("selection is not UTF-8"))?)
        .map_err(|error| failed(error.message))?;
    let output_root = crate::filesystem::canonicalize_or_create(output_root).map_err(|error| failed(error.to_string()))?;
    let state_root = crate::filesystem::canonicalize_or_create(active_install_root).map_err(|error| failed(error.to_string()))?;
    let _lock = crate::process::component_lock::acquire_lock(&state_root.join("catalog-materialize.lock"))
        .map_err(|error| failed(format!("materialization lock failed: {error}")))?;
    let cache = state_root.parent().ok_or_else(|| failed("component state requires a parent directory"))?.join("symbol-source-cache");
    let mut report = MaterializationReport { selection_sha256, catalog_complete: false, catalog_sha256: None,
        network_delivery_complete: false, rows: Vec::new() };
    let mut records = Vec::new();
    let mut build_go = None;
    for component in &selection.components {
        for artifact in &component.artifacts {
            let mut result = materialize_catalog_row(&selection, &component.id, artifact, &output_root, &cache, build_go.as_ref()).await;
            if component.id == "go-toolchain" && Some(artifact.target.as_str()) == native_target() {
                if let Ok(built) = &result {
                    match prepare_build_go(&state_root, &cache, artifact, built).await {
                        Ok(go) => build_go = Some(go),
                        Err(error) => result = Err(error),
                    }
                }
            }
            let mut row = MaterializationRow { component_id: component.id.clone(), target: artifact.target.clone(),
                manifest_sha256: None, source_sha256: None, error: None };
            match result {
                Ok(built) => {
                    row.manifest_sha256 = Some(built.catalog_record.manifest_sha256.clone());
                    row.source_sha256 = Some(built.manifest.artifact_sha256.clone());
                    records.push(built.catalog_record);
                }
                Err(error) => row.error = Some(error),
            }
            report.rows.push(row);
            write_report(&state_root.join("materialization-report-v1.json"), &report)?;
        }
    }
    if report.rows.len() == 24 && report.rows.iter().all(|row| row.error.is_none()) {
        let catalog = flint_symbols::Catalog { schema_version: 1, records };
        let mut bytes = serde_json::to_vec_pretty(&catalog).map_err(|error| failed(error.to_string()))?;
        bytes.push(b'\n');
        flint_symbols::parse_catalog(std::str::from_utf8(&bytes).map_err(|_| failed("catalog is not UTF-8"))?)
            .map_err(|error| failed(error.message))?;
        let sha = flint_symbols::sha256_hex(&bytes);
        write_materialized_catalog(&output_root, &bytes)?;
        report.catalog_complete = true;
        report.catalog_sha256 = Some(sha);
    }
    write_report(&state_root.join("materialization-report-v1.json"), &report)?;
    Ok(report)
}

async fn materialize_catalog_row(selection: &ComponentSelection, id: &str, artifact: &flint_symbols::selection::SelectedArtifact,
    output: &Path, cache: &Path, build_go: Option<&ResolvedComponent>) -> Result<MaterializedComponent, FlintError> {
    let metadata_url = artifact.verification.metadata_url();
    let metadata = acquire(metadata_url, &cache.join("metadata").join(format!("{}.bin", flint_symbols::sha256_hex(metadata_url.as_bytes()))), 16 * 1024 * 1024).await?;
    selection.verify_published_metadata(id, &artifact.target, &metadata).map_err(|error| failed(error.message))?;
    let source = acquire_source(artifact, cache).await?;
    if artifact.format == SourceFormat::GoModule {
        let expected = match &artifact.verification { flint_symbols::selection::SourceVerification::GoModule { value, .. } => value, _ => return Err(failed("Go source verification missing")) };
        let files = verify_go_module_archive(&selection.gopls_build.module, &selection.gopls_build.version, &source, expected)?;
        let go_mod = files.iter().find(|(path, _)| path == Path::new("go.mod")).ok_or_else(|| failed("gopls go.mod missing"))?;
        verify_go_mod(&go_mod.1, &selection.gopls_build.go_mod_checksum)?;
        let go = build_go.ok_or_else(|| failed("verified host Go toolchain is not ready for the source build"))?;
        let (binary, graph, notice_candidate) = build_verified_gopls(selection, &artifact.target, go, &files, cache).await?;
        let candidate_path = output.join("review-candidates").join("gopls").join(format!("{}.txt", flint_symbols::sha256_hex(notice_candidate.as_bytes())));
        write_immutable(&candidate_path, notice_candidate.as_bytes())?;
        let component = selection.components.iter().find(|component| component.id == id).ok_or_else(|| failed("gopls selection missing"))?;
        let notices = load_reviewed_notices(output, component)?;
        if notices.get("THIRD_PARTY_NOTICES.txt") != Some(&notice_candidate) {
            return Err(failed(format!("gopls dependency notice review is missing or differs from the verified module graph; candidate: {}", candidate_path.display())));
        }
        let upstream_license = files.iter().find(|(path, _)| path == Path::new("LICENSE"))
            .ok_or_else(|| failed("gopls upstream LICENSE missing"))?;
        if notices.get("LICENSE").map(String::as_bytes) != Some(upstream_license.1.as_slice()) {
            return Err(failed("reviewed gopls license differs from the verified source"));
        }
        let (built, artifact_bytes) = materialize_built_gopls(selection, &artifact.target, &binary, &notices)?;
        let destination = output.join("manifests").join(id).join(&component.version).join(&artifact.target)
            .join(format!("{}.json", built.catalog_record.manifest_sha256));
        write_immutable(&destination, &built.manifest_bytes)?;
        write_immutable(&output.join("artifacts").join(format!("{}.gz", built.manifest.artifact_sha256)), &artifact_bytes)?;
        let proof = serde_json::json!({"schemaVersion":1,"componentId":"gopls","version":component.version,
            "target":artifact.target,"source":artifact,"sourceModuleSha256":flint_symbols::sha256_hex(&source),
            "goToolchainSha256":go.entrypoint_sha256,"goVersion":go.version,
            "buildRecipe":selection.gopls_build,"moduleGraph":graph,
            "artifactSha256":built.manifest.artifact_sha256,"manifestSha256":built.catalog_record.manifest_sha256,
            "noticeCandidateSha256":flint_symbols::sha256_hex(notice_candidate.as_bytes()),"secondCleanBuildMatched":true});
        let mut bytes = serde_json::to_vec_pretty(&proof).map_err(|error| failed(error.to_string()))?; bytes.push(b'\n');
        write_immutable(&output.join("source-verification").join(format!("{}.json", built.catalog_record.manifest_sha256)), &bytes)?;
        return Ok(built);
    }
    let component = selection.components.iter().find(|component| component.id == id).ok_or_else(|| failed("component missing"))?;
    let notices = load_reviewed_notices(output, component)?;
    let built = materialize_source_component(selection, id, &artifact.target, &source, &metadata, &notices)?;
    let destination = output.join("manifests").join(id).join(&component.version).join(&artifact.target)
        .join(format!("{}.json", built.catalog_record.manifest_sha256));
    write_immutable(&destination, &built.manifest_bytes)?;
    let proof = serde_json::json!({"schemaVersion":1,"componentId":id,"version":component.version,
        "target":artifact.target,"source":artifact,"artifactSha256":built.manifest.artifact_sha256,
        "manifestSha256":built.catalog_record.manifest_sha256,"normalizerVersion":1,
        "notices":built.manifest.notices});
    let mut bytes = serde_json::to_vec_pretty(&proof).map_err(|error| failed(error.to_string()))?; bytes.push(b'\n');
    write_immutable(&output.join("source-verification").join(format!("{}.json", built.catalog_record.manifest_sha256)), &bytes)?;
    Ok(built)
}

async fn acquire_source(artifact: &flint_symbols::selection::SelectedArtifact, cache: &Path) -> Result<Vec<u8>, FlintError> {
    let name = artifact.url.rsplit('/').next().ok_or_else(|| failed("source filename missing"))?;
    let path = cache.join(format!("{}--{name}", &flint_symbols::sha256_hex(artifact.url.as_bytes())[..16]));
    if cache.join(name).is_file() { read_bounded(&cache.join(name), 1024 * 1024 * 1024) }
    else { acquire(&artifact.url, &path, 1024 * 1024 * 1024).await }
}

struct ReleaseArtifactProvider { manifest: Vec<u8>, artifact: Vec<u8> }

#[async_trait::async_trait]
impl flint_symbols::ComponentArtifactProvider for ReleaseArtifactProvider {
    async fn fetch_manifest(&self, _: &CatalogRecord) -> Result<Vec<u8>, flint_symbols::SymbolError> { Ok(self.manifest.clone()) }
    async fn fetch_artifact(&self, _: &CatalogRecord) -> Result<Vec<u8>, flint_symbols::SymbolError> { Ok(self.artifact.clone()) }
}

async fn prepare_build_go(state: &Path, cache: &Path, artifact: &flint_symbols::selection::SelectedArtifact,
    built: &MaterializedComponent) -> Result<ResolvedComponent, FlintError> {
    let installer = crate::symbol_host::ComponentInstaller::new(state);
    let catalog = flint_symbols::Catalog { schema_version: 1, records: vec![built.catalog_record.clone()] };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|error| failed(error.to_string()))?.as_millis();
    installer.install(&serde_json::to_string(&catalog).map_err(|error| failed(error.to_string()))?,
        "go-toolchain", &artifact.target, &ReleaseArtifactProvider {
            manifest: built.manifest_bytes.clone(), artifact: acquire_source(artifact, cache).await?,
        }, u64::try_from(now).map_err(|_| failed("installation timestamp overflow"))?).await?;
    installer.verify_installed("go-toolchain", &built.manifest.server_version, &artifact.target)?;
    let root = installer.component_dir("go-toolchain", &built.manifest.server_version, &artifact.target);
    let executable = crate::process::host_execution_form(&root.join(&built.manifest.entrypoint));
    let process = crate::process::run_pinned(crate::process::ProcessSpec {
        executable: executable.clone(), args: vec!["version".into()],
        cwd: crate::process::host_execution_form(state), environment: BTreeMap::new(), stdin: crate::process::ProcessStdin::Closed,
    }, &built.manifest.entrypoint_sha256, std::time::Duration::from_secs(30), 1024 * 1024).await?;
    let platform = match native_target() {
        Some("windows-x86_64") => "windows/amd64", Some("linux-glibc-x86_64") => "linux/amd64",
        Some("linux-glibc-aarch64") => "linux/arm64", _ => return Err(failed("unsupported Go build host")),
    };
    let expected = format!("go version go{} {platform}", built.manifest.server_version);
    if String::from_utf8(process.stdout).map_err(|_| failed("Go version is not UTF-8"))?.trim() != expected {
        return Err(failed("managed Go toolchain version/target self-test mismatch"));
    }
    Ok(ResolvedComponent { component_id: "go-toolchain".into(), version: built.manifest.server_version.clone(),
        target: artifact.target.clone(), root, entrypoint: executable, entrypoint_sha256: built.manifest.entrypoint_sha256.clone() })
}

/// Rebuild from two isolated Go caches; neither the user's Go nor their project is consulted.
async fn build_verified_gopls(selection: &ComponentSelection, target: &str, go: &ResolvedComponent,
    files: &[(std::path::PathBuf, Vec<u8>)], cache: &Path)
    -> Result<(Vec<u8>, Vec<serde_json::Value>, String), FlintError> {
    let (goos, goarch) = match target {
        "windows-x86_64" => ("windows", "amd64"),
        "linux-glibc-x86_64" => ("linux", "amd64"),
        "linux-glibc-aarch64" => ("linux", "arm64"),
        _ => return Err(failed("unsupported gopls build target")),
    };
    if go.version != selection.gopls_build.go_version || go.target != native_target().unwrap_or_default() {
        return Err(failed("gopls builder is not the approved native Go toolchain"));
    }
    crate::filesystem::create_host_directory(cache).map_err(|error| failed(error.to_string()))?;
    let workspace = tempfile::tempdir_in(cache).map_err(|error| failed(error.to_string()))?;
    let source_root = workspace.path().join("source");
    for (relative, bytes) in files {
        let path = source_root.join(relative);
        if let Some(parent) = path.parent() { crate::filesystem::create_host_directory(parent).map_err(|error| failed(error.to_string()))?; }
        crate::filesystem::write_host_atomic(&path, bytes).map_err(|error| failed(error.to_string()))?;
    }
    let mut prior_binary: Option<Vec<u8>> = None;
    let mut prior_graph: Option<Vec<serde_json::Value>> = None;
    let mut prior_notice: Option<String> = None;
    for pass in 0..2 {
        let build_root = workspace.path().join(format!("pass-{pass}"));
        let gopath = build_root.join("go");
        let gomodcache = gopath.join("pkg").join("mod");
        let gocache = build_root.join("build-cache");
        let scratch = build_root.join("tmp");
        for directory in [&gopath, &gomodcache, &gocache, &scratch] {
            crate::filesystem::create_host_directory(directory).map_err(|error| failed(error.to_string()))?;
        }
        let mut env: BTreeMap<std::ffi::OsString, std::ffi::OsString> = selection.gopls_build.environment.iter()
            .map(|(key, value)| (key.into(), value.into())).collect();
        for (key, value) in [
            ("GOENV", "off".to_string()), ("GOWORK", "off".to_string()),
            ("GOPROXY", "https://proxy.golang.org".to_string()),
            ("GOVCS", "off".to_string()), ("GOOS", goos.to_string()), ("GOARCH", goarch.to_string()),
            ("GOPATH", go_build_path(&gopath)),
            ("GOMODCACHE", go_build_path(&gomodcache)),
            ("GOCACHE", go_build_path(&gocache)),
            ("TMP", go_build_path(&scratch)),
            ("TEMP", go_build_path(&scratch)),
            ("TMPDIR", go_build_path(&scratch)),
            ("SOURCE_DATE_EPOCH", selection.gopls_build.source_date_epoch.to_string()),
        ] { env.insert(key.into(), value.into()); }
        #[cfg(windows)]
        add_windows_resolver_root(&mut env)?;
        let run = |args: Vec<std::ffi::OsString>| crate::process::run_pinned(crate::process::ProcessSpec {
            executable: go.entrypoint.clone(), args,
            cwd: crate::process::host_execution_form(&source_root), environment: env.clone(),
            stdin: crate::process::ProcessStdin::Closed,
        }, &go.entrypoint_sha256, std::time::Duration::from_secs(600), 32 * 1024 * 1024);
        run(["mod", "download", "-json", "all"].into_iter().map(Into::into).collect()).await?;
        run(["mod", "verify"].into_iter().map(Into::into).collect()).await?;
        let graph_output = run(["list", "-m", "-json", "all"].into_iter().map(Into::into).collect()).await?;
        let modules: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(&graph_output.stdout)
            .into_iter::<serde_json::Value>()
            .collect::<Result<_, _>>().map_err(|error| failed(format!("Go module graph invalid: {error}")))?;
        if modules.is_empty() { return Err(failed("gopls module graph is empty")); }
        let mut graph = Vec::new();
        let mut notices = String::from("Flint gopls dependency attribution — review candidate\nBuilt from the verified Go module graph; not approved for distribution until review.json matches.\n\n");
        for module in &modules {
            let path = module["Path"].as_str().ok_or_else(|| failed("Go module graph path missing"))?;
            let main = module["Main"] == true;
            let version = module["Version"].as_str().unwrap_or_default();
            let sum = module["Sum"].as_str().unwrap_or_default();
            let mod_sum = module["GoModSum"].as_str().unwrap_or_default();
            if main {
                if path != selection.gopls_build.module { return Err(failed("unexpected main Go module")); }
            } else if version.is_empty() || !sum.starts_with("h1:") || !mod_sum.starts_with("h1:") {
                return Err(failed(format!("dependency {path} lacks verified module checksums")));
            }
            graph.push(serde_json::json!({"path":path,"version":version,"sum":sum,"goModSum":mod_sum,"main":main}));
            if main { continue; }
            let directory = module["Dir"].as_str().ok_or_else(|| failed(format!("dependency {path} has no module-cache directory")))?;
            let dir = std::fs::canonicalize(directory).map_err(|error| failed(error.to_string()))?;
            let cache_root = std::fs::canonicalize(&gomodcache).map_err(|error| failed(error.to_string()))?;
            if !dir.starts_with(&cache_root) { return Err(failed("Go module directory is outside the verified build cache")); }
            notices.push_str(&format!("Dependency: {path}@{version}\nModule sum: {sum}\nGo mod sum: {mod_sum}\n"));
            append_go_attribution(&dir, &mut notices)?;
        }
        notices.push_str(&format!("Go runtime/toolchain: {}\nEntrypoint SHA-256: {}\n", go.version, go.entrypoint_sha256));
        append_go_attribution(&go.root.join("go"), &mut notices)?;
        graph.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        let mut args: Vec<std::ffi::OsString> = vec!["build".into()];
        args.extend(selection.gopls_build.flags.iter().map(Into::into));
        let binary_path = build_root.join(if goos == "windows" { "gopls.exe" } else { "gopls" });
        args.extend(["-o".into(), go_build_path(&binary_path).into(), ".".into()]);
        run(args).await?;
        let binary = read_bounded(&binary_path, 512 * 1024 * 1024)?;
        if binary.is_empty() { return Err(failed("gopls build produced no executable")); }
        if let Some(previous) = &prior_binary {
            if previous != &binary || prior_graph.as_ref() != Some(&graph) || prior_notice.as_ref() != Some(&notices) {
                return Err(failed("gopls clean builds differ in executable, module graph, or license evidence"));
            }
        } else {
            prior_binary = Some(binary);
            prior_graph = Some(graph);
            prior_notice = Some(notices);
        }
    }
    Ok((prior_binary.ok_or_else(|| failed("gopls build missing"))?,
        prior_graph.ok_or_else(|| failed("gopls graph missing"))?,
        prior_notice.ok_or_else(|| failed("gopls dependency notices missing"))?))
}

/// Preserve all attribution files, including nested vendored licenses and
/// NOTICE/PATENTS accompanying a root license. Never follow cache links.
fn append_go_attribution(root: &Path, output: &mut String) -> Result<(), FlintError> {
    let mut pending = vec![root.to_path_buf()];
    let mut files = BTreeMap::new();
    let mut visited = 0usize;
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).map_err(|error| failed(error.to_string()))? {
            let entry = entry.map_err(|error| failed(error.to_string()))?;
            visited += 1;
            if visited > 100_000 { return Err(failed("Go attribution traversal limit exceeded")); }
            let kind = entry.file_type().map_err(|error| failed(error.to_string()))?;
            if kind.is_symlink() { return Err(failed("Go attribution link refused")); }
            if kind.is_dir() { pending.push(entry.path()); continue; }
            let name = entry.file_name().to_string_lossy().to_ascii_uppercase();
            if !["LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "PATENTS"].iter()
                .any(|prefix| name == *prefix || name.starts_with(&format!("{prefix}.")) || name.starts_with(&format!("{prefix}-"))) { continue; }
            if !kind.is_file() { return Err(failed("Go attribution special file refused")); }
            let bytes = read_bounded(&entry.path(), 512 * 1024)?;
            let text = String::from_utf8(bytes).map_err(|_| failed("Go attribution is not UTF-8"))?;
            if text.trim().is_empty() { return Err(failed("Go attribution file is empty")); }
            let relative = entry.path().strip_prefix(root).map_err(|_| failed("Go attribution escaped root"))?
                .to_string_lossy().replace('\\', "/");
            files.insert(relative, text);
        }
    }
    if !files.keys().any(|name| !name.contains('/') && ["LICENSE", "LICENCE", "COPYING"].iter()
        .any(|prefix| name.to_ascii_uppercase().starts_with(prefix))) {
        return Err(failed("Go dependency has no root license file for review"));
    }
    for (relative, text) in files {
        if output.len().saturating_add(text.len()) > 8 * 1024 * 1024 { return Err(failed("Go attribution byte limit exceeded")); }
        output.push_str(&format!("Attribution: {relative}\nSHA-256: {}\n\n{text}\n\n", flint_symbols::sha256_hex(text.as_bytes())));
    }
    Ok(())
}

#[cfg(test)]
mod go_attribution_tests {
    use super::*;

    #[test]
    fn attribution_keeps_notice_patents_and_nested_licenses_deterministically() {
        let root = tempfile::tempdir().unwrap();
        crate::filesystem::create_host_directory(&root.path().join("vendor")).unwrap();
        for (name, text) in [("LICENSE", "root license"), ("NOTICE", "required notice"),
            ("PATENTS", "patent terms"), ("vendor/LICENSE-MIT", "nested license")] {
            crate::filesystem::write_host_atomic(&root.path().join(name), text.as_bytes()).unwrap();
        }
        let mut first = String::new();
        append_go_attribution(root.path(), &mut first).unwrap();
        let mut second = String::new();
        append_go_attribution(root.path(), &mut second).unwrap();
        assert_eq!(first, second);
        for path in ["LICENSE", "NOTICE", "PATENTS", "vendor/LICENSE-MIT"] {
            assert!(first.contains(&format!("Attribution: {path}\n")));
        }
        let missing_license = tempfile::tempdir().unwrap();
        assert!(append_go_attribution(missing_license.path(), &mut String::new()).is_err());
    }
}

// Go's embed/glob implementation does not accept Windows extended-length
// prefixes in cache paths. Convert at the child-process boundary only, just as
// for cwd; internal containment and file identity continue to use canonical paths.
fn go_build_path(path: &Path) -> String {
    crate::process::host_execution_form(path).to_string_lossy().into_owned()
}

#[cfg(windows)]
fn add_windows_resolver_root(environment: &mut BTreeMap<std::ffi::OsString, std::ffi::OsString>) -> Result<(), FlintError> {
    // A cleared Windows child environment needs SystemRoot for OS name resolution.
    let root = std::env::var_os("SystemRoot").filter(|value| !value.is_empty())
        .ok_or_else(|| failed("Windows SystemRoot is unavailable for the isolated Go builder"))?;
    environment.insert("SystemRoot".into(), root);
    Ok(())
}

fn native_target() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("windows-x86_64"),
        ("linux", "x86_64") if cfg!(target_env = "gnu") => Some("linux-glibc-x86_64"),
        ("linux", "aarch64") if cfg!(target_env = "gnu") => Some("linux-glibc-aarch64"),
        _ => None,
    }
}

#[cfg(all(test, windows))]
mod windows_release_env_tests {
    use super::*;

    #[test]
    fn go_paths_use_host_spelling_without_changing_internal_identity() {
        let canonical = Path::new(r"\\?\E:\build\pass-0\go");
        let original = canonical.to_path_buf();
        assert_eq!(go_build_path(canonical), r"E:\build\pass-0\go");
        assert_eq!(canonical, original);
        assert_eq!(go_build_path(Path::new(r"\\?\UNC\server\share\cache")), r"\\server\share\cache");
    }

    #[test]
    fn isolated_go_child_retains_only_the_windows_resolver_root() {
        let mut environment = BTreeMap::from([
            (std::ffi::OsString::from("GOPROXY"), std::ffi::OsString::from("https://proxy.golang.org")),
        ]);
        add_windows_resolver_root(&mut environment).unwrap();
        assert_eq!(environment.get(std::ffi::OsStr::new("SystemRoot")), std::env::var_os("SystemRoot").as_ref());
        assert!(!environment.contains_key(std::ffi::OsStr::new("PATH")));
        assert_eq!(environment.len(), 2);
    }
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, FlintError> {
    let file = std::fs::File::open(path).map_err(|error| failed(format!("source read failed: {error}")))?;
    if file.metadata().map_err(|error| failed(error.to_string()))?.len() > limit { return Err(failed("source file exceeds its byte limit")); }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes).map_err(|error| failed(error.to_string()))?;
    if bytes.len() as u64 > limit { return Err(failed("source file exceeds its byte limit")); }
    Ok(bytes)
}

fn write_immutable(path: &Path, bytes: &[u8]) -> Result<(), FlintError> {
    if path.exists() {
        if read_bounded(path, bytes.len() as u64 + 1)? == bytes { return Ok(()); }
        return Err(failed("refusing to replace different bytes at a content-addressed path"));
    }
    crate::filesystem::write_host_atomic(path, bytes).map_err(|error| failed(error.to_string()))
}

fn write_report(path: &Path, report: &MaterializationReport) -> Result<(), FlintError> {
    let bytes = serde_json::to_vec_pretty(report).map_err(|error| failed(error.to_string()))?;
    crate::filesystem::write_host_atomic(path, &bytes).map_err(|error| failed(error.to_string()))
}

async fn acquire(url: &str, cache_path: &Path, limit: u64) -> Result<Vec<u8>, FlintError> {
    if cache_path.exists() { return read_bounded(cache_path, limit); }
    let response = crate::fetch::send("symbol-catalog-materialize", &crate::fetch::FetchRequest {
        url: url.to_string(), method: "GET".into(), headers: vec![("User-Agent".into(), "Flint-Symbol-Release/1".into())],
        body: None, timeout: std::time::Duration::from_secs(300), head_only: false,
    }, limit, &ReleaseSources).await.map_err(|error| failed(format!("source fetch failed for {url}: {:?}: {}", error.code, error.message)))?;
    if response.status != 200 || response.truncated { return Err(failed(format!("source fetch refused HTTP {} or truncated data for {url}", response.status))); }
    crate::filesystem::write_host_atomic(cache_path, &response.bytes).map_err(|error| failed(error.to_string()))?;
    Ok(response.bytes)
}

struct ReleaseSources;

#[async_trait::async_trait]
impl crate::host::PolicyEngine for ReleaseSources {
    async fn evaluate(&self, request: crate::host::AuthorizationRequest) -> Result<crate::host::PolicyDecision, crate::host::HostError> {
        let allowed = match request {
            crate::host::AuthorizationRequest::NetworkConnect { url, .. } => url::Url::parse(&url).ok().is_some_and(|url|
                url.scheme() == "https" && url.username().is_empty() && url.password().is_none()
                    && matches!(url.host_str(), Some("nodejs.org" | "registry.npmjs.org" | "github.com" | "api.github.com"
                        | "raw.githubusercontent.com" | "release-assets.githubusercontent.com" | "objects.githubusercontent.com"
                        | "static.rust-lang.org" | "go.dev" | "dl.google.com" | "proxy.golang.org" | "sum.golang.org"))),
            _ => false,
        };
        Ok(if allowed { crate::host::PolicyDecision::Allow } else { crate::host::PolicyDecision::Deny {
            code: ErrorCode::NetworkDenied, reason: "release source is outside the reviewed HTTPS origins".into(), steer: None,
        } })
    }
}

fn load_reviewed_notices(output: &Path, component: &flint_symbols::selection::SelectedComponent) -> Result<BTreeMap<String, String>, FlintError> {
    let directory = output.join("reviewed-notices").join(&component.id).join(&component.version);
    let review_path = directory.join("review.json");
    if !review_path.exists() { return Ok(BTreeMap::new()); }
    let filesystem = crate::filesystem::FileSystem::new(output)?;
    let review_path = filesystem.resolve_existing(filesystem.root(), &review_path, crate::filesystem::EffectKind::Read)?;
    let review: NoticeReview = serde_json::from_slice(&read_bounded(&review_path, 1024 * 1024)?).map_err(|error| failed(error.to_string()))?;
    let selection_sha = include_str!("../../../packaging/symbols/component-selection-v1.sha256").split_whitespace().next().unwrap_or_default();
    if review.schema_version != 1 || !review.approved || review.component_id != component.id
        || review.version != component.version || review.selection_sha256 != selection_sha || review.license_expressions.is_empty() {
        return Err(failed("dependency attribution has no matching approved review"));
    }
    let mut notices = BTreeMap::new();
    for notice in review.notices {
        if !component.notices.contains(&notice.path) { return Err(failed("reviewed notice path is outside component attribution scope")); }
        let path = filesystem.resolve_existing(filesystem.root(), &directory.join(&notice.path), crate::filesystem::EffectKind::Read)?;
        let bytes = read_bounded(&path, 8 * 1024 * 1024)?;
        if flint_symbols::sha256_hex(&bytes) != notice.sha256 { return Err(failed("reviewed notice digest mismatch")); }
        if notices.insert(notice.path, String::from_utf8(bytes).map_err(|_| failed("notice is not UTF-8"))?).is_some() {
            return Err(failed("duplicate reviewed notice path"));
        }
    }
    Ok(notices)
}

fn failed(message: impl Into<String>) -> FlintError {
    FlintError::new(ErrorCode::ExecutionFailed, message).construct("symbol_component_materialization")
}

/// Go 1.26.5's filename-sorted h1 file-content checksum:
/// https://raw.githubusercontent.com/golang/go/go1.26.5/src/cmd/vendor/golang.org/x/mod/sumdb/dirhash/hash.go
pub fn verify_go_module_archive(module: &str, version: &str, bytes: &[u8], checksum: &str) -> Result<Vec<(std::path::PathBuf, Vec<u8>)>, FlintError> {
    let prefix = format!("{module}@{version}/");
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|error| failed(error.to_string()))?;
    if archive.len() > 20_000 { return Err(failed("Go module entry limit exceeded")); }
    let mut files = BTreeMap::new();
    let mut names = BTreeSet::new();
    let mut total = 0u64;
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).map_err(|error| failed(error.to_string()))?;
        let name = std::str::from_utf8(file.name_raw()).map_err(|_| failed("Go module path is not UTF-8"))?.to_string();
        if name.contains('\\') || name.chars().any(char::is_control) { return Err(failed("invalid Go module path")); }
        let relative = name.strip_prefix(&prefix).ok_or_else(|| failed("Go module path has the wrong module/version prefix"))?;
        let path = crate::archive::safe_path(relative)?;
        if !names.insert(path.to_string_lossy().to_ascii_lowercase()) { return Err(failed("duplicate Go module path")); }
        let kind = file.unix_mode().map(|mode| mode & 0o170000).unwrap_or(0);
        if !matches!(kind, 0 | 0o100000 | 0o040000) || (kind == 0o040000 && !file.is_dir()) {
            return Err(failed("Go module link or special member refused"));
        }
        let remaining = (512 * 1024 * 1024u64).saturating_sub(total);
        if file.size() > remaining { return Err(failed("Go module expanded byte limit exceeded")); }
        let mut content = Vec::new();
        file.by_ref().take(remaining.saturating_add(1)).read_to_end(&mut content).map_err(|error| failed(error.to_string()))?;
        if content.len() as u64 > remaining || (file.is_dir() && !content.is_empty()) {
            return Err(failed("invalid Go module expanded member size"));
        }
        total += content.len() as u64;
        if files.insert(name, content).is_some() { return Err(failed("duplicate Go module archive member")); }
    }
    let mut summary = Sha256::new();
    for (name, content) in &files {
        summary.update(format!("{:x}  {name}\n", Sha256::digest(content)).as_bytes());
    }
    check_h1(&summary.finalize(), checksum)?;
    files.into_iter().filter(|(name, _)| !name.ends_with('/')).map(|(name, bytes)| {
        let relative = name.strip_prefix(&prefix).ok_or_else(|| failed("invalid module prefix"))?;
        Ok((crate::archive::safe_path(relative)?, bytes))
    }).collect()
}

pub fn verify_go_mod(bytes: &[u8], checksum: &str) -> Result<(), FlintError> {
    let summary = format!("{:x}  go.mod\n", Sha256::digest(bytes));
    check_h1(&Sha256::digest(summary.as_bytes()), checksum)
}

fn check_h1(digest: &[u8], checksum: &str) -> Result<(), FlintError> {
    let expected = flint_symbols::decode_base64(checksum.strip_prefix("h1:").ok_or_else(|| failed("Go checksum requires h1 prefix"))?)
        .map_err(|error| failed(error.message))?;
    if expected.as_slice() != digest { return Err(failed("Go module checksum mismatch")); }
    Ok(())
}

pub fn materialize_source_component(
    selection: &ComponentSelection,
    id: &str,
    target: &str,
    artifact_bytes: &[u8],
    published_metadata: &[u8],
    supplied_notices: &BTreeMap<String, String>,
) -> Result<MaterializedComponent, FlintError> {
    let component = selection.components.iter().find(|component| component.id == id)
        .ok_or_else(|| failed("component is absent from the reviewed selection"))?;
    let artifact = component.artifacts.iter().find(|artifact| artifact.target == target)
        .ok_or_else(|| failed("target is absent from the reviewed selection"))?;
    selection.verify_published_metadata(id, target, published_metadata).map_err(|error| failed(error.message))?;
    artifact.verification.verify_bytes(artifact_bytes).map_err(|error| failed(error.message))?;
    if supplied_notices.keys().any(|path| !component.notices.contains(path)) {
        return Err(failed("supplied notice is not declared by the reviewed selection"));
    }
    let archive_format = match artifact.format {
        SourceFormat::Zip => flint_symbols::ArchiveFormat::Zip,
        SourceFormat::TarXz | SourceFormat::RustDistribution => flint_symbols::ArchiveFormat::TarXz,
        SourceFormat::TarGzip => flint_symbols::ArchiveFormat::TarGzip,
        SourceFormat::Gzip => flint_symbols::ArchiveFormat::Gzip,
        SourceFormat::GoModule => return Err(failed("gopls requires the reproducible source-build pipeline")),
    };
    let mut manifest = ComponentManifest {
        schema_version: 1, component_id: id.to_string(), server_version: component.version.clone(),
        target: target.to_string(), source: artifact.url.clone(), artifact_sha256: flint_symbols::sha256_hex(artifact_bytes),
        source_verification: Some(artifact.verification.clone()), archive_format,
        extraction_root: ".".into(), archive_root: artifact.archive_root.clone(), layout: artifact.layout,
        embedded_files: Vec::new(), files: Vec::new(),
        entrypoint: artifact.entrypoints.first().ok_or_else(|| failed("component has no entrypoint"))?.clone(),
        entrypoint_sha256: String::new(), notices: component.notices.clone(),
    };
    let unpacked = crate::symbol_host::unpack(&manifest, artifact_bytes)?;
    let mut files: BTreeMap<String, Vec<u8>> = unpacked.into_iter()
        .map(|(path, bytes)| (path.to_string_lossy().replace('\\', "/"), bytes)).collect();
    let raw_executables = crate::archive::component_executable_paths(&manifest, artifact_bytes)?;
    let mut executables = BTreeSet::new();
    let rust_prefixes = crate::symbol_host::rust_payload_prefixes(&manifest)?;
    for path in raw_executables {
        let normalized = match manifest.layout {
            InstallLayout::Preserve => Some(path.clone()),
            InstallLayout::StripRoot => path.strip_prefix(&manifest.archive_root).ok().map(Path::to_path_buf),
            InstallLayout::RustPayloads => rust_prefixes.iter().take(3)
                .find_map(|prefix| path.strip_prefix(prefix).ok().map(Path::to_path_buf)),
            InstallLayout::BuildGoModule => None,
        };
        if let Some(path) = normalized { executables.insert(path.to_string_lossy().replace('\\', "/")); }
    }
    if matches!(id, "node-runtime" | "rust-analyzer" | "rust-toolchain" | "go-toolchain" | "gopls") {
        for entrypoint in &artifact.entrypoints {
            if !files.contains_key(entrypoint) { return Err(failed(format!("required entrypoint missing: {entrypoint}"))); }
            executables.insert(entrypoint.clone());
        }
    }
    for path in &component.notices {
        if id == "rust-toolchain" && path == "THIRD_PARTY_NOTICES.txt"
            && !files.contains_key(path) && !supplied_notices.contains_key(path) {
            let copyright = files.get("COPYRIGHT").ok_or_else(|| failed("Rust distribution COPYRIGHT missing"))?;
            let text = std::str::from_utf8(copyright).map_err(|_| failed("Rust COPYRIGHT is not UTF-8"))?;
            let content = format!("Rust {} upstream attribution record\nSource: {}\nArchive SHA-256: {}\n\nComplete upstream COPYRIGHT follows unchanged:\n\n{text}",
                manifest.server_version, manifest.source, manifest.artifact_sha256);
            manifest.embedded_files.push(EmbeddedFile { path: path.clone(), content: content.clone() });
            files.insert(path.clone(), content.into_bytes());
        }
        match (files.get(path), supplied_notices.get(path)) {
            (Some(bytes), Some(text)) if bytes.as_slice() != text.as_bytes() => return Err(failed("supplied notice disagrees with the upstream file")),
            (Some(_), _) => {},
            (None, Some(text)) if !text.is_empty() => {
                manifest.embedded_files.push(EmbeddedFile { path: path.clone(), content: text.clone() });
                files.insert(path.clone(), text.as_bytes().to_vec());
            }
            _ => return Err(failed(format!("required reviewed notice missing: {path}"))),
        }
    }
    manifest.files = files.iter().map(|(path, bytes)| FileEntry {
        path: path.clone(), sha256: flint_symbols::sha256_hex(bytes), size: bytes.len() as u64,
        executable: executables.contains(path),
    }).collect();
    manifest.entrypoint_sha256 = files.get(&manifest.entrypoint).map(|bytes| flint_symbols::sha256_hex(bytes))
        .ok_or_else(|| failed("selected entrypoint is absent from the source"))?;
    let mut manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|error| failed(error.to_string()))?;
    manifest_bytes.push(b'\n');
    flint_symbols::parse_manifest(std::str::from_utf8(&manifest_bytes).map_err(|error| failed(error.to_string()))?)
        .map_err(|error| failed(error.message))?;
    let language = match id {
        "typescript-language-server" => CatalogLanguage::Language(LanguageKey::TypeScript),
        "pyright" => CatalogLanguage::Language(LanguageKey::Python),
        "rust-analyzer" => CatalogLanguage::Language(LanguageKey::Rust),
        "gopls" => CatalogLanguage::Language(LanguageKey::Go),
        _ => CatalogLanguage::Shared,
    };
    let catalog_record = CatalogRecord {
        component_id: id.into(), language, server_version: component.version.clone(), adapter_version: 1,
        protocol_profile: "flint-symbols-v1".into(), target: target.into(),
        artifact_source: ArtifactSource::Https(artifact.url.clone()),
        manifest_sha256: flint_symbols::sha256_hex(&manifest_bytes), entrypoint: manifest.entrypoint.clone(),
        argv: if matches!(id, "typescript-language-server" | "pyright") { vec!["--stdio".into()] } else { Vec::new() },
        runtime_component: matches!(id, "typescript-language-server" | "typescript" | "pyright").then(|| "node-runtime".into()),
        license: component.license.clone(), source_url: upstream_repository(id)?.into(),
    };
    flint_symbols::validate_against_catalog(&manifest, &catalog_record).map_err(|error| failed(error.message))?;
    Ok(MaterializedComponent { manifest, manifest_bytes, catalog_record })
}

/// Package a verified source-built gopls executable as an installable artifact.
/// Its artifact digest belongs to the produced gzip, never to the Go module ZIP.
pub fn materialize_built_gopls(selection: &ComponentSelection, target: &str, binary: &[u8],
    supplied_notices: &BTreeMap<String, String>) -> Result<(MaterializedComponent, Vec<u8>), FlintError> {
    let component = selection.components.iter().find(|component| component.id == "gopls")
        .ok_or_else(|| failed("gopls is absent from the reviewed selection"))?;
    let source = component.artifacts.iter().find(|artifact| artifact.target == target)
        .ok_or_else(|| failed("gopls target is absent from the reviewed selection"))?;
    if binary.is_empty() || binary.len() > 512 * 1024 * 1024 {
        return Err(failed("built gopls executable is empty or exceeds the artifact limit"));
    }
    if component.notices.len() != supplied_notices.len()
        || component.notices.iter().any(|path| supplied_notices.get(path).is_none_or(|text| text.is_empty())) {
        return Err(failed("built gopls requires every reviewed attribution file"));
    }
    let entrypoint = source.entrypoints.first().ok_or_else(|| failed("gopls entrypoint missing"))?.clone();
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gzip.write_all(binary).map_err(|error| failed(error.to_string()))?;
    let artifact = gzip.finish().map_err(|error| failed(error.to_string()))?;
    let mut files = vec![FileEntry { path: entrypoint.clone(), sha256: flint_symbols::sha256_hex(binary),
        size: binary.len() as u64, executable: true }];
    let mut embedded_files = Vec::new();
    for (path, content) in supplied_notices {
        files.push(FileEntry { path: path.clone(), sha256: flint_symbols::sha256_hex(content.as_bytes()),
            size: content.len() as u64, executable: false });
        embedded_files.push(EmbeddedFile { path: path.clone(), content: content.clone() });
    }
    let manifest = ComponentManifest {
        schema_version: 1, component_id: "gopls".into(), server_version: component.version.clone(),
        target: target.into(), source: source.url.clone(), artifact_sha256: flint_symbols::sha256_hex(&artifact),
        source_verification: None, archive_format: flint_symbols::ArchiveFormat::Gzip,
        extraction_root: ".".into(), archive_root: ".".into(), layout: InstallLayout::Preserve,
        embedded_files, files, entrypoint: entrypoint.clone(),
        entrypoint_sha256: flint_symbols::sha256_hex(binary), notices: component.notices.clone(),
    };
    let mut manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|error| failed(error.to_string()))?;
    manifest_bytes.push(b'\n');
    flint_symbols::parse_manifest(std::str::from_utf8(&manifest_bytes).map_err(|error| failed(error.to_string()))?)
        .map_err(|error| failed(error.message))?;
    let catalog_record = CatalogRecord {
        component_id: "gopls".into(), language: CatalogLanguage::Language(LanguageKey::Go),
        server_version: component.version.clone(), adapter_version: 1, protocol_profile: "flint-symbols-v1".into(),
        target: target.into(), artifact_source: ArtifactSource::OfflineBundle,
        manifest_sha256: flint_symbols::sha256_hex(&manifest_bytes), entrypoint,
        argv: Vec::new(), runtime_component: None, license: component.license.clone(),
        source_url: upstream_repository("gopls")?.into(),
    };
    flint_symbols::validate_against_catalog(&manifest, &catalog_record).map_err(|error| failed(error.message))?;
    Ok((MaterializedComponent { manifest, manifest_bytes, catalog_record }, artifact))
}

fn upstream_repository(id: &str) -> Result<&'static str, FlintError> {
    Ok(match id {
        "node-runtime" => "https://nodejs.org",
        "typescript-language-server" => "https://github.com/typescript-language-server/typescript-language-server",
        "typescript" => "https://github.com/microsoft/TypeScript",
        "pyright" => "https://github.com/microsoft/pyright",
        "rust-analyzer" => "https://github.com/rust-lang/rust-analyzer",
        "rust-toolchain" => "https://www.rust-lang.org",
        "go-toolchain" | "gopls" => "https://go.dev",
        _ => return Err(failed("unknown upstream repository")),
    })
}

// Materialization produces an offline candidate, never demotes an admitted catalog.
fn write_materialized_catalog(root: &Path, bytes: &[u8]) -> Result<(), FlintError> {
    write_immutable(&root.join("catalog-v1.json"), bytes)?;
    let sha = flint_symbols::sha256_hex(bytes);
    write_immutable(&root.join("catalogs").join(format!("{sha}.json")), bytes)
}

#[cfg(test)]
mod catalog_publication_tests {
    use super::*;
    #[test]
    fn rematerialization_cannot_demote_an_admitted_catalog() {
        let area = tempfile::tempdir().unwrap();
        let online = include_bytes!("../../../packaging/symbols/review-candidates/catalog-r2-online-v1.json");
        let offline = include_bytes!("../../../packaging/symbols/review-candidates/catalog-offline-v1.json");
        write_materialized_catalog(area.path(), online).unwrap();
        write_materialized_catalog(area.path(), online).unwrap();
        assert!(write_materialized_catalog(area.path(), offline).is_err());
        assert_eq!(std::fs::read(area.path().join("catalog-v1.json")).unwrap(), online);
        assert!(!area.path().join("catalogs").join(format!("{}.json", flint_symbols::sha256_hex(offline))).exists());
    }
}
