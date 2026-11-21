//! S16: reviewed release input is strict and covers the complete v1 matrix.

use flint_symbols::selection::{parse_selection, SourceVerification};
use serde_json::{json, Value};

const INPUT: &str = include_str!("../../../packaging/symbols/component-selection-v1.json");

fn changed(change: impl FnOnce(&mut Value)) -> String {
    let mut value: Value = serde_json::from_str(INPUT).unwrap();
    change(&mut value);
    value.to_string()
}

#[test]
fn reviewed_selection_pins_all_eight_components_on_all_three_targets() {
    let pin = include_str!("../../../packaging/symbols/component-selection-v1.sha256")
        .split_whitespace().next().unwrap();
    assert_eq!(flint_symbols::sha256_hex(INPUT.as_bytes()), pin);
    let selection = parse_selection(INPUT).unwrap();
    let expected = [
        ("node-runtime", "v24.19.0"), ("typescript-language-server", "5.3.0"),
        ("typescript", "5.9.3"), ("pyright", "1.1.411"),
        ("rust-analyzer", "2026-08-10.1"), ("rust-toolchain", "1.97.1"),
        ("go-toolchain", "1.26.5"), ("gopls", "v0.23.0"),
    ];
    assert_eq!(selection.components.len(), expected.len());
    for (id, version) in expected {
        let component = selection.components.iter().find(|c| c.id == id).unwrap();
        assert_eq!(component.version, version);
        assert_eq!(component.artifacts.len(), 3);
    }
    let gopls = selection.components.iter().find(|c| c.id == "gopls").unwrap();
    assert!(matches!(gopls.artifacts[0].verification, SourceVerification::GoModule { .. }));
    assert!(selection.gopls_build.require_second_clean_build);
}

#[test]
fn unknown_fields_schemas_components_targets_and_dependencies_refuse() {
    for bad in [
        changed(|v| v["extra"] = json!(true)),
        changed(|v| v["schemaVersion"] = json!(2)),
        changed(|v| v["components"][0]["extra"] = json!(true)),
        changed(|v| v["components"][0]["id"] = json!("ambient-node")),
        changed(|v| v["components"][0]["artifacts"][0]["target"] = json!("macos")),
        changed(|v| v["components"][0]["dependencies"] = json!(["ambient-node"])),
        changed(|v| v["components"][1]["dependencies"] = json!([])),
        changed(|v| { v["components"].as_array_mut().unwrap().pop(); }),
    ] {
        assert!(parse_selection(&bad).is_err(), "accepted {bad}");
    }
}

#[test]
fn mutable_sources_missing_notices_and_unsafe_layouts_refuse() {
    for bad in [
        changed(|v| v["components"][0]["version"] = json!("latest")),
        changed(|v| v["components"][0]["artifacts"][0]["url"] = json!("https://nodejs.org/dist/latest/node.zip")),
        changed(|v| v["components"][0]["artifacts"][0]["url"] = json!("http://nodejs.org/v24.19.0/node.zip")),
        changed(|v| v["components"][0]["artifacts"][0]["verification"]["value"] = json!("bad")),
        changed(|v| v["components"][0]["notices"] = json!([])),
        changed(|v| v["components"][0]["notices"] = json!(["../LICENSE"])),
        changed(|v| v["components"][0]["license"] = json!("unreviewed")),
        changed(|v| v["components"][0]["artifacts"][0]["entrypoints"] = json!(["../node.exe"])),
    ] {
        assert!(parse_selection(&bad).is_err(), "accepted {bad}");
    }
}

#[test]
fn duplicate_target_and_wrong_component_identity_refuse() {
    assert!(parse_selection(&changed(|v| {
        v["components"][0]["artifacts"][1] = v["components"][0]["artifacts"][0].clone();
    })).is_err());
    assert!(parse_selection(&changed(|v| v["components"][0]["version"] = json!("v24.18.0"))).is_err());
    assert!(parse_selection(&changed(|v| {
        v["components"][0]["artifacts"][0]["url"] = v["components"][0]["artifacts"][1]["url"].clone();
    })).is_err());
    assert!(parse_selection(&changed(|v| {
        v["components"][0]["artifacts"][0]["entrypoints"] = json!(["bin/node"]);
    })).is_err());
}

#[test]
fn source_verification_and_reproducible_build_requirements_cannot_be_weakened() {
    for bad in [
        changed(|v| v["components"][7]["artifacts"][0]["verification"] = json!({
            "kind": "sha256", "value": "a".repeat(64),
            "metadataUrl": "https://sum.golang.org/lookup/golang.org/x/tools/gopls@v0.23.0",
        })),
        changed(|v| v["components"][0]["artifacts"][0]["layout"] = json!("preserve")),
        changed(|v| v["goplsBuild"]["goVersion"] = json!("1.26.4")),
        changed(|v| v["goplsBuild"]["requireSecondCleanBuild"] = json!(false)),
        changed(|v| v["goplsBuild"]["sourceDateEpoch"] = json!(0)),
        changed(|v| v["goplsBuild"]["environment"]["GOTOOLCHAIN"] = json!("auto")),
        changed(|v| v["goplsBuild"]["flags"] = json!([])),
    ] {
        assert!(parse_selection(&bad).is_err(), "accepted {bad}");
    }
}

#[test]
fn published_metadata_must_correspond_to_the_selected_source() {
    let selection = parse_selection(INPUT).unwrap();
    let component = &selection.components[0];
    let artifact = &component.artifacts[0];
    let expected = match &artifact.verification { SourceVerification::Sha256 { value, .. } => value, _ => unreachable!() };
    let name = artifact.url.rsplit('/').next().unwrap();
    let metadata = format!("{expected}  {name}\n");
    selection.verify_published_metadata(&component.id, &artifact.target, metadata.as_bytes()).unwrap();
    assert!(selection.verify_published_metadata(&component.id, &artifact.target,
        format!("{}  {name}\n", "b".repeat(64)).as_bytes()).is_err());
    assert!(selection.verify_published_metadata(&component.id, &artifact.target,
        format!("{metadata}{}  {name}\n", "b".repeat(64)).as_bytes()).is_err());

    let component = &selection.components[1];
    let artifact = &component.artifacts[0];
    let integrity = match &artifact.verification { SourceVerification::SriSha512 { value, .. } => value, _ => unreachable!() };
    let metadata = json!({"version": component.version, "dist": {"tarball": artifact.url, "integrity": integrity}});
    selection.verify_published_metadata(&component.id, &artifact.target, metadata.to_string().as_bytes()).unwrap();
    let mut wrong = metadata.clone();
    wrong["version"] = "5.2.0".into();
    assert!(selection.verify_published_metadata(&component.id, &artifact.target, wrong.to_string().as_bytes()).is_err());
}

#[test]
fn downloaded_bytes_must_match_the_expected_sha_or_sri() {
    use base64::Engine;
    use sha2::{Digest, Sha512};
    let bytes = b"verified fixture";
    let sha = SourceVerification::Sha256 { value: flint_symbols::sha256_hex(bytes), metadata_url: "https://nodejs.org/checksums".into() };
    let sri = SourceVerification::SriSha512 {
        value: format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode(Sha512::digest(bytes))),
        metadata_url: "https://registry.npmjs.org/fixture/1.0.0".into(),
    };
    for verification in [sha, sri] {
        verification.verify_bytes(bytes).unwrap();
        assert!(verification.verify_bytes(b"changed fixture").is_err());
    }
}

#[test]
fn github_rust_go_and_checksum_db_metadata_are_bound_to_exact_selected_records() {
    let selection = parse_selection(INPUT).unwrap();
    let checksum = |artifact: &flint_symbols::selection::SelectedArtifact| match &artifact.verification {
        SourceVerification::Sha256 { value, .. } | SourceVerification::GoModule { value, .. } => value.clone(),
        _ => unreachable!(),
    };
    let ra = &selection.components[4].artifacts[0];
    let asset = json!({"name": ra.url.rsplit('/').next().unwrap(), "browser_download_url": ra.url, "digest": format!("sha256:{}", checksum(ra))});
    selection.verify_published_metadata("rust-analyzer", &ra.target, json!({"assets": [asset.clone()]}).to_string().as_bytes()).unwrap();
    let mut changed_asset = asset.clone();
    changed_asset["digest"] = format!("sha256:{}", "b".repeat(64)).into();
    assert!(selection.verify_published_metadata("rust-analyzer", &ra.target,
        json!({"assets": [asset, changed_asset]}).to_string().as_bytes()).is_err());

    let rust = &selection.components[5].artifacts[0];
    let rust_metadata = format!("[pkg.rust.target.x86_64-pc-windows-msvc]\nxz_url = {:?}\nxz_hash = {:?}\n", rust.url, checksum(rust));
    selection.verify_published_metadata("rust-toolchain", &rust.target, rust_metadata.as_bytes()).unwrap();
    assert!(selection.verify_published_metadata("rust-toolchain", &rust.target, rust_metadata.replace(&checksum(rust), &"b".repeat(64)).as_bytes()).is_err());

    let go = &selection.components[6].artifacts[0];
    let go_record = json!({"version": "go1.26.5", "files": [{"filename": go.url.rsplit('/').next().unwrap(), "sha256": checksum(go)}]});
    selection.verify_published_metadata("go-toolchain", &go.target, json!([go_record.clone()]).to_string().as_bytes()).unwrap();
    assert!(selection.verify_published_metadata("go-toolchain", &go.target, json!([go_record.clone(), go_record]).to_string().as_bytes()).is_err());

    let gopls = &selection.components[7].artifacts[0];
    let lookup = format!("57080297\ngolang.org/x/tools/gopls v0.23.0 {}\ngolang.org/x/tools/gopls v0.23.0/go.mod {}\n",
        checksum(gopls), selection.gopls_build.go_mod_checksum);
    selection.verify_published_metadata("gopls", &gopls.target, lookup.as_bytes()).unwrap();
    assert!(selection.verify_published_metadata("gopls", &gopls.target,
        lookup.replace(&selection.gopls_build.go_mod_checksum, "h1:wrong").as_bytes()).is_err());
}
