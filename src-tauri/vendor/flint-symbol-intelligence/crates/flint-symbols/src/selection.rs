//! Strict reviewed release input for the pinned S16 component materializer.

use crate::catalog::{is_lower_hex_digest, validate_literal_version, validate_safe_relative_path};
use crate::{decode_base64, SymbolError, SymbolErrorCode};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const SELECTION_TARGETS: [&str; 3] = [
    "windows-x86_64", "linux-glibc-x86_64", "linux-glibc-aarch64",
];
pub const SELECTION_COMPONENTS: [&str; 8] = [
    "node-runtime", "typescript-language-server", "typescript", "pyright",
    "rust-analyzer", "rust-toolchain", "go-toolchain", "gopls",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ComponentSelection {
    pub schema_version: u32,
    pub targets: Vec<String>,
    pub components: Vec<SelectedComponent>,
    pub gopls_build: GoBuildRecipe,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectedComponent {
    pub id: String,
    pub version: String,
    pub license: String,
    pub dependencies: Vec<String>,
    pub notices: Vec<String>,
    pub artifacts: Vec<SelectedArtifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectedArtifact {
    pub target: String,
    pub url: String,
    pub format: SourceFormat,
    pub archive_root: String,
    pub entrypoints: Vec<String>,
    pub verification: SourceVerification,
    pub layout: InstallLayout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceFormat { Zip, TarXz, TarGzip, Gzip, RustDistribution, GoModule }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallLayout { StripRoot, Preserve, RustPayloads, BuildGoModule }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum SourceVerification {
    Sha256 { value: String, metadata_url: String },
    SriSha512 { value: String, metadata_url: String },
    GoModule { value: String, metadata_url: String },
}

impl SourceVerification {
    pub fn metadata_url(&self) -> &str {
        match self {
            Self::Sha256 { metadata_url, .. } | Self::SriSha512 { metadata_url, .. }
                | Self::GoModule { metadata_url, .. } => metadata_url,
        }
    }

    pub fn verify_bytes(&self, bytes: &[u8]) -> Result<(), SymbolError> {
        use base64::Engine;
        use sha2::{Digest, Sha512};
        let (expected, actual) = match self {
            Self::Sha256 { value, .. } => (value, crate::sha256_hex(bytes)),
            Self::SriSha512 { value, .. } => (value, format!("sha512-{}",
                base64::engine::general_purpose::STANDARD.encode(Sha512::digest(bytes)))),
            Self::GoModule { .. } => return Err(invalid("Go module checksums require normalized ZIP-entry hashing")),
        };
        if *expected != actual {
            return Err(SymbolError::new(SymbolErrorCode::ComponentInstallFailed, "upstream source digest mismatch"));
        }
        Ok(())
    }
}

impl ComponentSelection {
    pub fn verify_published_metadata(&self, id: &str, target: &str, metadata: &[u8]) -> Result<(), SymbolError> {
        if metadata.len() > 16 * 1024 * 1024 { return Err(invalid("source metadata exceeds 16 MiB")); }
        let component = self.components.iter().find(|component| component.id == id)
            .ok_or_else(|| invalid("component is absent from selection"))?;
        let artifact = component.artifacts.iter().find(|artifact| artifact.target == target)
            .ok_or_else(|| invalid("target is absent from selection"))?;
        let expected = match &artifact.verification {
            SourceVerification::Sha256 { value, .. } | SourceVerification::SriSha512 { value, .. }
                | SourceVerification::GoModule { value, .. } => value,
        };
        let text = std::str::from_utf8(metadata).map_err(|_| invalid("source metadata is not UTF-8"))?;
        let json = || serde_json::from_str::<serde_json::Value>(text)
            .map_err(|error| invalid(format!("invalid published source JSON: {error}")));
        let name = artifact.url.rsplit('/').next().unwrap_or_default();
        let matches = match id {
            "node-runtime" => {
                let records: Vec<Vec<_>> = text.lines().map(|line| line.split_whitespace().collect())
                    .filter(|fields: &Vec<_>| fields.get(1) == Some(&name)).collect();
                records.len() == 1 && records[0].len() == 2 && records[0][0] == expected
            }
            "typescript-language-server" | "typescript" | "pyright" => {
                let value = json()?;
                value["version"] == component.version && value["dist"]["tarball"] == artifact.url
                    && value["dist"]["integrity"] == *expected
            }
            "rust-analyzer" => {
                let value = json()?;
                value["assets"].as_array().is_some_and(|assets| {
                    let records: Vec<_> = assets.iter().filter(|asset| asset["name"] == name).collect();
                    records.len() == 1 && records[0]["browser_download_url"] == artifact.url
                        && records[0]["digest"] == format!("sha256:{expected}")
                })
            }
            "rust-toolchain" => {
                let value: toml::Value = toml::from_str(text)
                    .map_err(|error| invalid(format!("invalid Rust release manifest: {error}")))?;
                value.get("pkg").and_then(|pkg| pkg.get("rust"))
                    .and_then(|rust| rust.get("target")).and_then(toml::Value::as_table)
                    .is_some_and(|targets| {
                        let records: Vec<_> = targets.values().filter(|record|
                            record.get("xz_url").and_then(toml::Value::as_str) == Some(artifact.url.as_str())).collect();
                        records.len() == 1 && records[0].get("xz_hash").and_then(toml::Value::as_str) == Some(expected.as_str())
                    })
            }
            "go-toolchain" => {
                let value = json()?;
                value.as_array().is_some_and(|versions| {
                    let records: Vec<_> = versions.iter().filter(|version| version["version"] == format!("go{}", component.version)).collect();
                    records.len() == 1 && records[0]["files"].as_array().is_some_and(|files| {
                        let artifacts: Vec<_> = files.iter().filter(|file| file["filename"] == name).collect();
                        artifacts.len() == 1 && artifacts[0]["sha256"] == *expected
                    })
                })
            }
            "gopls" => {
                let source = format!("{} {} {expected}", self.gopls_build.module, self.gopls_build.version);
                let go_mod = format!("{} {}/go.mod {}", self.gopls_build.module,
                    self.gopls_build.version, self.gopls_build.go_mod_checksum);
                let source_prefix = format!("{} {} ", self.gopls_build.module, self.gopls_build.version);
                let mod_prefix = format!("{} {}/go.mod ", self.gopls_build.module, self.gopls_build.version);
                let sources: Vec<_> = text.lines().filter(|line| line.starts_with(&source_prefix)).collect();
                let modules: Vec<_> = text.lines().filter(|line| line.starts_with(&mod_prefix)).collect();
                sources == [source.as_str()] && modules == [go_mod.as_str()]
            }
            _ => false,
        };
        if !matches {
            return Err(SymbolError::new(SymbolErrorCode::ComponentInstallFailed,
                format!("published metadata disagrees with selected {id} on {target}")));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoBuildRecipe {
    pub module: String,
    pub version: String,
    pub go_version: String,
    pub go_mod_checksum: String,
    pub flags: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub require_second_clean_build: bool,
    pub source_date_epoch: u64,
}

fn invalid(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::RequestInvalid, message)
}

fn exact_set(values: &[String], expected: &[&str]) -> bool {
    values.len() == expected.len()
        && values.iter().map(String::as_str).collect::<BTreeSet<_>>()
            == expected.iter().copied().collect()
}

fn source_url(url: &str, version: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false; };
    let host = rest.split('/').next().unwrap_or_default();
    matches!(host, "nodejs.org" | "registry.npmjs.org" | "github.com" | "api.github.com"
        | "static.rust-lang.org" | "go.dev" | "proxy.golang.org" | "sum.golang.org")
        && !url.contains(['\\', '#', ' ', '\n', '\r'])
        && !url.to_ascii_lowercase().contains("latest")
        && url.contains(version)
}

fn base64_digest(value: &str, prefix: &str, bytes: usize) -> bool {
    value.strip_prefix(prefix)
        .and_then(|encoded| decode_base64(encoded).ok())
        .is_some_and(|decoded| decoded.len() == bytes)
}

fn matrix_layout(component: &SelectedComponent, artifact: &SelectedArtifact) -> bool {
    let windows = artifact.target == "windows-x86_64";
    let arm = artifact.target == "linux-glibc-aarch64";
    let version = &component.version;
    let (url, root, entrypoints): (String, String, Vec<String>) = match component.id.as_str() {
        "node-runtime" => {
            let platform = if windows { "win-x64" } else if arm { "linux-arm64" } else { "linux-x64" };
            let root = format!("node-{version}-{platform}");
            (format!("https://nodejs.org/dist/{version}/{root}.{}", if windows { "zip" } else { "tar.xz" }),
                root, vec![if windows { "node.exe".into() } else { "bin/node".into() }])
        }
        "typescript-language-server" | "typescript" | "pyright" => {
            let id = &component.id;
            let entry = match id.as_str() {
                "typescript-language-server" => "package/lib/cli.mjs",
                "typescript" => "package/lib/tsserver.js",
                _ => "package/langserver.index.js",
            };
            (format!("https://registry.npmjs.org/{id}/-/{id}-{version}.tgz"), "package".into(), vec![entry.into()])
        }
        "rust-analyzer" | "rust-toolchain" => {
            let triple = if windows { "x86_64-pc-windows-msvc" }
                else if arm { "aarch64-unknown-linux-gnu" } else { "x86_64-unknown-linux-gnu" };
            if component.id == "rust-analyzer" {
                (format!("https://github.com/rust-lang/rust-analyzer/releases/download/{version}/rust-analyzer-{triple}.{}", if windows { "zip" } else { "gz" }),
                    ".".into(), vec![if windows { "rust-analyzer.exe".into() } else { "rust-analyzer".into() }])
            } else {
                let root = format!("rust-{version}-{triple}");
                (format!("https://static.rust-lang.org/dist/2026-07-16/{root}.tar.xz"), root,
                    if windows { vec!["bin/cargo.exe".into(), "bin/rustc.exe".into()] }
                    else { vec!["bin/cargo".into(), "bin/rustc".into()] })
            }
        }
        "go-toolchain" => {
            let platform = if windows { "windows-amd64.zip" } else if arm { "linux-arm64.tar.gz" } else { "linux-amd64.tar.gz" };
            (format!("https://go.dev/dl/go{version}.{platform}"), "go".into(),
                vec![if windows { "go/bin/go.exe".into() } else { "go/bin/go".into() }])
        }
        "gopls" => (format!("https://proxy.golang.org/golang.org/x/tools/gopls/@v/{version}.zip"),
            format!("golang.org/x/tools/gopls@{version}"), vec![if windows { "gopls.exe".into() } else { "gopls".into() }]),
        _ => return false,
    };
    artifact.url == url && artifact.archive_root == root && artifact.entrypoints == entrypoints
}

pub fn parse_selection(document: &str) -> Result<ComponentSelection, SymbolError> {
    let selection: ComponentSelection = serde_json::from_str(document)
        .map_err(|error| invalid(format!("invalid component selection: {error}")))?;
    if selection.schema_version != 1 || !exact_set(&selection.targets, &SELECTION_TARGETS) {
        return Err(invalid("selection requires schema 1 and exactly the three v1 targets"));
    }
    let ids: Vec<_> = selection.components.iter().map(|c| c.id.clone()).collect();
    if !exact_set(&ids, &SELECTION_COMPONENTS) {
        return Err(invalid("selection requires exactly the eight v1 components"));
    }
    for component in &selection.components {
        validate_literal_version(&component.version)?;
        let license = match component.id.as_str() {
            "node-runtime" | "pyright" => "MIT",
            "typescript-language-server" | "typescript" => "Apache-2.0",
            "rust-analyzer" | "rust-toolchain" => "Apache-2.0 OR MIT",
            "go-toolchain" | "gopls" => "BSD-3-Clause",
            _ => unreachable!("component set checked above"),
        };
        if component.license != license || component.notices.is_empty() {
            return Err(invalid(format!("missing reviewed license/notices for {}", component.id)));
        }
        for path in &component.notices { validate_safe_relative_path(path)?; }
        let dependencies: BTreeSet<_> = component.dependencies.iter().collect();
        let expected_dependencies: &[&str] = match component.id.as_str() {
            "typescript-language-server" => &["node-runtime", "typescript"],
            "typescript" | "pyright" => &["node-runtime"],
            "gopls" => &["go-toolchain"],
            _ => &[],
        };
        if dependencies.len() != component.dependencies.len()
            || !exact_set(&component.dependencies, expected_dependencies) {
            return Err(invalid(format!("invalid dependencies for {}", component.id)));
        }
        let targets: Vec<_> = component.artifacts.iter().map(|a| a.target.clone()).collect();
        if !exact_set(&targets, &SELECTION_TARGETS) {
            return Err(invalid(format!("incomplete or duplicate targets for {}", component.id)));
        }
        for artifact in &component.artifacts {
            if !source_url(&artifact.url, &component.version) || !matrix_layout(component, artifact) {
                return Err(invalid(format!("mutable or mismatched source for {}", component.id)));
            }
            if artifact.archive_root != "." { validate_safe_relative_path(&artifact.archive_root)?; }
            for path in &artifact.entrypoints { validate_safe_relative_path(path)?; }
            let (valid, metadata_url) = match &artifact.verification {
                SourceVerification::Sha256 { value, metadata_url } => (is_lower_hex_digest(value), metadata_url),
                SourceVerification::SriSha512 { value, metadata_url } => (base64_digest(value, "sha512-", 64), metadata_url),
                SourceVerification::GoModule { value, metadata_url } => (base64_digest(value, "h1:", 32), metadata_url),
            };
            let metadata_is_versioned = source_url(metadata_url, &component.version)
                || (component.id == "go-toolchain" && metadata_url == "https://go.dev/dl/?mode=json&include=all");
            if !valid || !metadata_is_versioned {
                return Err(invalid(format!("invalid source verification for {}", component.id)));
            }
            let expected = match component.id.as_str() {
                "node-runtime" => (if artifact.target == "windows-x86_64" { SourceFormat::Zip } else { SourceFormat::TarXz }, InstallLayout::StripRoot),
                "typescript-language-server" | "typescript" | "pyright" => (SourceFormat::TarGzip, InstallLayout::Preserve),
                "rust-analyzer" => (if artifact.target == "windows-x86_64" { SourceFormat::Zip } else { SourceFormat::Gzip }, InstallLayout::Preserve),
                "rust-toolchain" => (SourceFormat::RustDistribution, InstallLayout::RustPayloads),
                "go-toolchain" => (if artifact.target == "windows-x86_64" { SourceFormat::Zip } else { SourceFormat::TarGzip }, InstallLayout::Preserve),
                "gopls" => (SourceFormat::GoModule, InstallLayout::BuildGoModule),
                _ => unreachable!("component set checked above"),
            };
            let verification_matches = match &artifact.verification {
                SourceVerification::SriSha512 { .. } => matches!(component.id.as_str(), "typescript-language-server" | "typescript" | "pyright"),
                SourceVerification::GoModule { .. } => component.id == "gopls",
                SourceVerification::Sha256 { .. } => !matches!(component.id.as_str(), "typescript-language-server" | "typescript" | "pyright" | "gopls"),
            };
            if (artifact.format, artifact.layout) != expected || !verification_matches {
                return Err(invalid(format!("source/layout mismatch for {}", component.id)));
            }
        }
    }
    let build = &selection.gopls_build;
    let version = |id: &str| selection.components.iter().find(|c| c.id == id).map(|c| c.version.as_str()).unwrap();
    if build.module != "golang.org/x/tools/gopls" || build.version != version("gopls")
        || build.go_version != version("go-toolchain")
        || !base64_digest(&build.go_mod_checksum, "h1:", 32)
        || build.flags != ["-trimpath".to_string(), "-buildvcs=false".to_string(),
            format!("-ldflags=-buildid= -X golang.org/x/tools/gopls/internal/version.VersionOverride={}", build.version)]
        || build.environment != BTreeMap::from([
            ("GOTOOLCHAIN".into(), "local".into()), ("GOSUMDB".into(), "sum.golang.org".into()),
            ("CGO_ENABLED".into(), "0".into()),
        ]) || !build.require_second_clean_build || build.source_date_epoch == 0 {
        return Err(invalid("gopls requires the pinned toolchain and reproducible verified build recipe"));
    }
    Ok(selection)
}
