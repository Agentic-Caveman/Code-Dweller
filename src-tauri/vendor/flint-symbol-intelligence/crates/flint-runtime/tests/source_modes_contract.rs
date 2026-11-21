use flint_runtime::project::identity_for;
use flint_runtime::symbol_supply::{
    language_source_mode, resolve_session, set_language_source_mode, set_server_choice,
    LanguageSourceMode, ServerChoice,
};
use flint_symbols::{sha256_hex, LanguageKey, SymbolErrorCode};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

const TARGET: &str = if cfg!(target_os = "windows") {
    "windows-x86_64"
} else {
    "linux-glibc-x86_64"
};

fn entrypoint(language: LanguageKey) -> &'static str {
    match language {
        LanguageKey::Rust if cfg!(target_os = "windows") => "rust-analyzer.exe",
        LanguageKey::Rust => "rust-analyzer",
        LanguageKey::Go if cfg!(target_os = "windows") => "gopls.exe",
        LanguageKey::Go => "gopls",
        LanguageKey::Python => "package/langserver.index.js",
        LanguageKey::TypeScript => "package/lib/cli.mjs",
    }
}

fn source_url(component: &str) -> &'static str {
    match component {
        "rust-analyzer" => "https://github.com/rust-lang/rust-analyzer",
        "gopls" => "https://go.dev",
        "pyright" => "https://github.com/microsoft/pyright",
        "typescript-language-server" => {
            "https://github.com/typescript-language-server/typescript-language-server"
        }
        "typescript" => "https://github.com/microsoft/TypeScript",
        "node-runtime" => "https://nodejs.org",
        _ => unreachable!(),
    }
}

fn record(component: &str, language: &str, version: &str, entrypoint: &str) -> serde_json::Value {
    json!({
        "componentId": component,
        "language": language,
        "serverVersion": version,
        "adapterVersion": 1,
        "protocolProfile": "flint-symbols-v1",
        "target": TARGET,
        "artifactSource": {"kind": "offline-bundle"},
        "manifestSha256": "a".repeat(64),
        "entrypoint": entrypoint,
        "argv": if component == "typescript-language-server" || component == "pyright" { vec!["--stdio".to_string()] } else { Vec::<String>::new() },
        "runtimeComponent": if matches!(component, "typescript-language-server" | "typescript" | "pyright") { json!("node-runtime") } else { serde_json::Value::Null },
        "license": match component {
            "rust-analyzer" => "Apache-2.0 OR MIT",
            "gopls" => "BSD-3-Clause",
            "node-runtime" => "MIT",
            "pyright" => "MIT",
            _ => "Apache-2.0",
        },
        "sourceUrl": source_url(component),
    })
}

fn custom_catalog(language: LanguageKey, include_dependencies: bool) -> Vec<u8> {
    let mut components = vec![match language {
        LanguageKey::Rust => record("rust-analyzer", "rust", "9.9.9", entrypoint(language)),
        LanguageKey::Go => record("gopls", "go", "v9.9.9", entrypoint(language)),
        LanguageKey::Python => record("pyright", "python", "9.9.9", entrypoint(language)),
        LanguageKey::TypeScript => record(
            "typescript-language-server",
            "typescript",
            "9.9.9",
            entrypoint(language),
        ),
    }];
    if include_dependencies {
        match language {
            LanguageKey::Python => components.push(record(
                "node-runtime",
                "shared",
                "v99.0.0",
                if cfg!(target_os = "windows") { "node.exe" } else { "bin/node" },
            )),
            LanguageKey::TypeScript => {
                components.push(record(
                    "node-runtime",
                    "shared",
                    "v99.0.0",
                    if cfg!(target_os = "windows") { "node.exe" } else { "bin/node" },
                ));
                components.push(record("typescript", "shared", "99.0.0", "package/lib/tsserver.js"));
            }
            LanguageKey::Rust | LanguageKey::Go => {}
        }
    }
    serde_json::to_vec(&json!({"schemaVersion": 1, "components": components})).unwrap()
}

fn write_catalog(root: &Path, bytes: &[u8]) -> PathBuf {
    let path = root.join("custom-catalog.json");
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn source_modes_default_and_round_trip_for_all_four_languages() {
    let root = tempfile::tempdir().unwrap();
    for language in [
        LanguageKey::Rust,
        LanguageKey::Go,
        LanguageKey::Python,
        LanguageKey::TypeScript,
    ] {
        assert_eq!(
            language_source_mode(root.path(), language).unwrap(),
            LanguageSourceMode::Auto
        );
    }

    set_language_source_mode(root.path(), LanguageKey::Python, LanguageSourceMode::Managed).unwrap();
    assert_eq!(
        language_source_mode(root.path(), LanguageKey::Python).unwrap(),
        LanguageSourceMode::Managed
    );

    let bytes = custom_catalog(LanguageKey::TypeScript, true);
    let path = write_catalog(root.path(), &bytes);
    let custom = LanguageSourceMode::Custom {
        version: "9.9.9".into(),
        catalog_path: path.canonicalize().unwrap(),
        catalog_sha256: sha256_hex(&bytes),
    };
    set_language_source_mode(root.path(), LanguageKey::TypeScript, custom.clone()).unwrap();
    assert_eq!(language_source_mode(root.path(), LanguageKey::TypeScript).unwrap(), custom);
}

#[test]
fn custom_mode_rejects_a_server_without_its_verified_runtime_dependencies() {
    let root = tempfile::tempdir().unwrap();
    let bytes = custom_catalog(LanguageKey::TypeScript, false);
    let path = write_catalog(root.path(), &bytes);
    let error = set_language_source_mode(
        root.path(),
        LanguageKey::TypeScript,
        LanguageSourceMode::Custom {
            version: "9.9.9".into(),
            catalog_path: path,
            catalog_sha256: sha256_hex(&bytes),
        },
    )
    .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentMissing);
    assert!(error.message.contains("node-runtime"));
}

#[test]
fn custom_mode_rejects_a_catalog_for_an_unrelated_upstream_program() {
    let root = tempfile::tempdir().unwrap();
    let mut document: serde_json::Value =
        serde_json::from_slice(&custom_catalog(LanguageKey::Python, true)).unwrap();
    document["components"][0]["sourceUrl"] = json!("https://example.invalid/unrelated");
    let bytes = serde_json::to_vec(&document).unwrap();
    let path = write_catalog(root.path(), &bytes);
    let error = set_language_source_mode(
        root.path(),
        LanguageKey::Python,
        LanguageSourceMode::Custom {
            version: "9.9.9".into(),
            catalog_path: path,
            catalog_sha256: sha256_hex(&bytes),
        },
    )
    .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
    assert!(error.message.contains("reviewed upstream"));
}

#[tokio::test]
async fn managed_mode_never_switches_to_a_system_server_when_managed_is_unavailable() {
    let root = tempfile::tempdir().unwrap();
    let project_root = root.path().join("project");
    fs::create_dir_all(&project_root).unwrap();
    let identity = identity_for(&project_root.canonicalize().unwrap());
    set_server_choice(root.path(), LanguageKey::Go, ServerChoice::Managed).unwrap();

    let error = resolve_session(root.path(), None, &identity, LanguageKey::Go)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentMissing);
    assert!(!error.message.contains("system"));
}

#[tokio::test]
async fn explicit_native_resolution_carries_source_and_exact_hash_into_host_launch() {
    let root = tempfile::tempdir().unwrap();
    let project_root = root.path().join("project");
    let binaries = root.path().join("trusted-native");
    fs::create_dir_all(&project_root).unwrap();
    fs::create_dir_all(&binaries).unwrap();
    let identity = identity_for(&project_root.canonicalize().unwrap());

    for (language, name) in [
        (LanguageKey::Rust, if cfg!(windows) { "rust-analyzer.exe" } else { "rust-analyzer" }),
        (LanguageKey::Go, if cfg!(windows) { "gopls.exe" } else { "gopls" }),
    ] {
        let executable = binaries.join(name);
        let mut bytes = vec![0u8; 128];
        #[cfg(windows)]
        {
            bytes[..2].copy_from_slice(b"MZ");
            bytes[60..64].copy_from_slice(&64u32.to_le_bytes());
            bytes[64..68].copy_from_slice(b"PE\0\0");
            bytes[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
        }
        #[cfg(not(windows))]
        {
            bytes[..4].copy_from_slice(b"\x7fELF");
            bytes[4] = 2;
            bytes[5] = 1;
            bytes[18..20].copy_from_slice(
                &(if cfg!(target_arch = "aarch64") { 0xb7u16 } else { 0x3eu16 }).to_le_bytes(),
            );
        }
        fs::write(&executable, &bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let hash = sha256_hex(&bytes);
        set_server_choice(root.path(), language, ServerChoice::Explicit {
            executable: executable.clone(), expected_sha256: hash.clone(),
        }).unwrap();
        let config = resolve_session(root.path(), None, &identity, language).await.unwrap();
        assert_eq!(config.catalog_version, format!("system-explicit-sha256:{hash}"));
        assert_eq!(config.server_identity.entrypoint_sha256, hash);
        assert_eq!(config.process.executable.canonicalize().unwrap(), executable.canonicalize().unwrap());
        assert!(config.process.args.is_empty());
        assert_eq!(config.process.working_directory.canonicalize().unwrap(), project_root.canonicalize().unwrap());

        fs::write(&executable, b"tampered").unwrap();
        assert_eq!(
            resolve_session(root.path(), None, &identity, language).await.unwrap_err().code,
            SymbolErrorCode::ComponentDrift,
            "explicit native source drift must fail closed"
        );
    }
}

#[tokio::test]
async fn custom_resolution_uses_the_selected_catalog_identity_and_never_falls_back() {
    let root = tempfile::tempdir().unwrap();
    let project_root = root.path().join("project");
    fs::create_dir_all(&project_root).unwrap();
    let identity = identity_for(&project_root.canonicalize().unwrap());
    let bytes = custom_catalog(LanguageKey::Rust, false);
    let path = write_catalog(root.path(), &bytes);
    set_language_source_mode(
        root.path(),
        LanguageKey::Rust,
        LanguageSourceMode::Custom {
            version: "9.9.9".into(),
            catalog_path: path,
            catalog_sha256: sha256_hex(&bytes),
        },
    )
    .unwrap();

    let error = resolve_session(root.path(), None, &identity, LanguageKey::Rust)
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ComponentMissing);
    assert!(error.message.contains("9.9.9"));
}

#[test]
fn custom_source_verification_reports_exact_catalog_closure_without_creating_process_state() {
    let root = tempfile::tempdir().unwrap();
    let project_root = root.path().join("project");
    fs::create_dir_all(&project_root).unwrap();
    let identity = identity_for(&project_root.canonicalize().unwrap());
    let bytes = custom_catalog(LanguageKey::TypeScript, true);
    let path = write_catalog(root.path(), &bytes).canonicalize().unwrap();
    let mode = LanguageSourceMode::Custom {
        version: "9.9.9".into(),
        catalog_path: path.clone(),
        catalog_sha256: sha256_hex(&bytes),
    };
    set_language_source_mode(root.path(), LanguageKey::TypeScript, mode.clone()).unwrap();

    let selected = flint_runtime::symbol_supply::verify_selected_source(
        root.path(), None, &identity, LanguageKey::TypeScript,
    ).unwrap();
    assert_eq!(selected.mode, mode);
    assert!(matches!(selected.source, flint_runtime::symbol_supply::SelectedSourceKind::Custom {
        version, catalog_sha256,
    } if version == "9.9.9" && catalog_sha256 == sha256_hex(&bytes)));
    assert_eq!(selected.components.iter().map(|component| component.record.component_id.as_str()).collect::<Vec<_>>(),
        vec!["typescript-language-server", "typescript", "node-runtime"]);
    assert!(selected.components.iter().all(|component| !component.verified));
    assert!(!root.path().join("symbols/process-state").exists());
}
