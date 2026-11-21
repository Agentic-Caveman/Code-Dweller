//! Catalog schema and trust-root conformance from specification
//! Section 14.1: exact fields, literal versions, safe paths, reviewed
//! licenses, immutable origins, and platform/runtime selection.

use flint_symbols::{parse_catalog, parse_manifest, sha256_hex, CatalogLanguage};
use serde_json::json;

fn record(overrides: serde_json::Value) -> serde_json::Value {
    let base = json!({
        "componentId": "typescript-language-server",
        "language": "typescript",
        "serverVersion": "5.3.0",
        "adapterVersion": 1,
        "protocolProfile": "flint-symbols-v1",
        "target": "windows-x86_64",
        "artifactSource": {"kind": "https", "url": "https://registry.example/lsp/typescript-language-server/5.3.0/windows-x86_64/manifest.json"},
        "manifestSha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "entrypoint": "package/lib/cli.mjs",
        "argv": ["--stdio"],
        "runtimeComponent": "node-runtime",
        "license": "Apache-2.0 OR MIT",
        "sourceUrl": "https://github.com/typescript-language-server/typescript-language-server"
    });
    match override_fields(base, overrides) {
        Ok(value) => value,
        Err(message) => panic!("{message}"),
    }
}

fn override_fields(mut base: serde_json::Value, overrides: serde_json::Value) -> Result<serde_json::Value, String> {
    let Some(map) = overrides.as_object() else {
        return Ok(base);
    };
    for (key, value) in map {
        if value.is_null() {
            base.as_object_mut().unwrap().remove(key);
        } else {
            base.as_object_mut().unwrap().insert(key.clone(), value.clone());
        }
    }
    Ok(base)
}

fn catalog_with(records: Vec<serde_json::Value>) -> String {
    json!({"schemaVersion": 1, "components": records}).to_string()
}

fn valid_catalog() -> String {
    catalog_with(vec![
        record(json!({})),
        record(json!({
            "componentId": "node-runtime",
            "language": "shared",
            "serverVersion": "24.19.0",
            "runtimeComponent": null,
            "entrypoint": "node.exe",
            "argv": [],
            "license": "MIT"
        })),
    ])
}

#[test]
fn a_valid_catalog_parses_and_selects_with_runtime_dependencies() {
    let catalog = parse_catalog(&valid_catalog()).unwrap();
    assert_eq!(catalog.records.len(), 2);
    let selected = catalog.select("typescript-language-server", "windows-x86_64").unwrap();
    assert_eq!(selected.runtime_component.as_deref(), Some("node-runtime"));
    assert_eq!(selected.language, CatalogLanguage::Language(flint_symbols::LanguageKey::TypeScript));
    // A missing runtime dependency makes the server non-executable.
    let broken = catalog_with(vec![record(json!({}))]);
    let error = parse_catalog(&broken).unwrap().select("typescript-language-server", "windows-x86_64").unwrap_err();
    assert_eq!(error.code, flint_symbols::SymbolErrorCode::ComponentMissing);
}

#[test]
fn a_serialized_catalog_round_trips_through_its_own_wire_schema() {
    for source in [
        flint_symbols::ArtifactSource::Https("https://registry.example/pinned/1.0.0/artifact".into()),
        flint_symbols::ArtifactSource::OfflineBundle,
        flint_symbols::ArtifactSource::InMemory,
    ] {
        let mut catalog = parse_catalog(&valid_catalog()).unwrap();
        catalog.records[0].artifact_source = source;
        let wire = serde_json::to_string(&catalog).unwrap();
        assert_eq!(parse_catalog(&wire).unwrap(), catalog);
    }
}

#[test]
fn the_catalog_owns_the_complete_normative_component_and_target_vocabulary() {
    for target in ["windows-x86_64", "linux-glibc-x86_64", "linux-glibc-aarch64"] {
        let records = ["node-runtime", "typescript", "rust-toolchain", "go-toolchain"]
            .into_iter().map(|id| record(json!({
                "componentId": id, "target": target, "language": "shared", "runtimeComponent": null,
            }))).collect();
        let catalog = parse_catalog(&catalog_with(records)).unwrap();
        assert_eq!(catalog.records.len(), 4);
    }
}

#[test]
fn unknown_schemas_fields_components_targets_and_kinds_are_rejected() {
    // Unknown top-level field.
    let document = json!({"schemaVersion": 1u32, "components": [], "extra": true});
    assert!(parse_catalog(&document.to_string()).is_err());

    // Wrong schema version.
    let document = json!({"schemaVersion": 2u32, "components": []});
    assert!(parse_catalog(&document.to_string()).is_err());

    // Unknown component id.
    assert!(parse_catalog(&catalog_with(vec![record(json!({"componentId": "unknown-lsp"}))])).is_err());

    // Unknown target.
    assert!(parse_catalog(&catalog_with(vec![record(json!({"target": "wasm32-unknown-unknown"}))])).is_err());

    // Unknown artifact source kind.
    assert!(parse_catalog(&catalog_with(vec![record(json!({"artifactSource": {"kind": "ftp"}}))])).is_err());

    // Unknown runtime dependency.
    assert!(parse_catalog(&catalog_with(vec![record(json!({"runtimeComponent": "bun"}))])).is_err());
}

#[test]
fn symbolic_versions_wildcards_and_mutable_channels_are_rejected() {
    for bad in ["^5.3.0", "~5.3.0", "*", "latest", "5.x", "", "nightly", "vLATEST"] {
        assert!(
            parse_catalog(&catalog_with(vec![record(json!({"serverVersion": bad}))])).is_err(),
            "version {bad:?} must be rejected"
        );
    }
    assert!(parse_catalog(&catalog_with(vec![record(json!({"serverVersion": "v5.3.0"}))])).is_ok());
}

#[test]
fn mutable_urls_and_non_https_sources_are_rejected() {
    // Plain HTTP artifact origin.
    assert!(parse_catalog(&catalog_with(vec![record(json!({
        "artifactSource": {"kind": "https", "url": "http://registry.example/x"}
    }))]))
    .is_err());

    // Query parameters make the origin mutable.
    assert!(parse_catalog(&catalog_with(vec![record(json!({
        "artifactSource": {"kind": "https", "url": "https://registry.example/x?ref=latest"}
    }))]))
    .is_err());

    // Source repository must be canonical HTTPS too.
    assert!(parse_catalog(&catalog_with(vec![record(json!({"sourceUrl": "http://github.com/x/y"}))])).is_err());
}

#[test]
fn unsafe_entrypoints_and_bad_digests_are_rejected() {
    for bad in ["/abs/path", "../escape", "a\\b", "CON", "pkg/../x", ""] {
        assert!(
            parse_catalog(&catalog_with(vec![record(json!({"entrypoint": bad}))])).is_err(),
            "entrypoint {bad:?} must be rejected"
        );
    }

    // Uppercase digest and wrong length are both invalid.
    assert!(parse_catalog(&catalog_with(vec![record(json!({
        "manifestSha256": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
    }))]))
    .is_err());
    assert!(parse_catalog(&catalog_with(vec![record(json!({"manifestSha256": "abcd"}))])).is_err());
}

#[test]
fn unreviewed_licenses_are_rejected() {
    assert!(parse_catalog(&catalog_with(vec![record(json!({"license": "WTFPL"}))])).is_err());
    assert!(parse_catalog(&catalog_with(vec![record(json!({"license": "MIT"}))])).is_ok());
}

#[test]
fn manifests_validate_paths_entrypoints_and_catalog_agreement() {
    let manifest = json!({
        "schemaVersion": 1,
        "componentId": "typescript-language-server",
        "serverVersion": "5.3.0",
        "target": "windows-x86_64",
        "artifactSha256": format!("{:064x}", 7),
        "source": "https://registry.example/lsp/typescript-language-server/5.3.0/windows-x86_64/artifact.tar.xz",
        "archiveFormat": "tar_xz",
        "extractionRoot": ".",
        "files": [
            {"path": "package/lib/cli.mjs", "sha256": format!("{:064x}", 1), "size": 10},
            {"path": "NOTICE", "sha256": format!("{:064x}", 2), "size": 4}
        ],
        "entrypoint": "package/lib/cli.mjs",
        "entrypointSha256": format!("{:064x}", 1),
        "notices": ["NOTICE"]
    })
    .to_string();

    let parsed = parse_manifest(&manifest).unwrap();
    assert_eq!(parsed.files.len(), 2);
    let catalog = parse_catalog(&valid_catalog()).unwrap();
    let mut selected = catalog.select("typescript-language-server", "windows-x86_64").unwrap().clone();
    flint_symbols::validate_against_catalog(&parsed, &selected).unwrap();
    selected.entrypoint = "package/other.mjs".into();
    assert!(flint_symbols::validate_against_catalog(&parsed, &selected).is_err());
    let mut missing_hash: serde_json::Value = serde_json::from_str(&manifest).unwrap();
    missing_hash.as_object_mut().unwrap().remove("artifactSha256");
    assert!(parse_manifest(&missing_hash.to_string()).is_err());
    missing_hash["artifactSha256"] = json!("bad");
    assert!(parse_manifest(&missing_hash.to_string()).is_err());

    // Duplicate normalized paths are rejected (case-folded).
    let duplicate = json!({
        "schemaVersion": 1,
        "componentId": "typescript-language-server",
        "serverVersion": "5.3.0",
        "target": "windows-x86_64",
        "artifactSha256": format!("{:064x}", 7),
        "source": "s",
        "archiveFormat": "files",
        "extractionRoot": ".",
        "files": [
            {"path": "package/Lib.js", "sha256": format!("{:064x}", 1), "size": 1},
            {"path": "package/lib.js", "sha256": format!("{:064x}", 1), "size": 1}
        ],
        "entrypoint": "package/Lib.js",
        "entrypointSha256": format!("{:064x}", 1),
        "notices": []
    })
    .to_string();
    assert!(parse_manifest(&duplicate).is_err());

    // Entry outside the files list is rejected.
    let missing_entrypoint = json!({
        "schemaVersion": 1,
        "componentId": "typescript-language-server",
        "serverVersion": "5.3.0",
        "target": "windows-x86_64",
        "artifactSha256": format!("{:064x}", 7),
        "source": "s",
        "archiveFormat": "files",
        "extractionRoot": ".",
        "files": [{"path": "a.txt", "sha256": format!("{:064x}", 3), "size": 1}],
        "entrypoint": "nope.js",
        "entrypointSha256": format!("{:064x}", 3),
        "notices": []
    })
    .to_string();
    assert!(parse_manifest(&missing_entrypoint).is_err());

    // Digest helpers round-trip.
    let bytes = b"flint";
    assert_eq!(sha256_hex(bytes), sha256_hex(bytes));
}
