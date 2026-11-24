use std::path::PathBuf;

fn main() {
    // Baked into the compiled binary, never read from the mutable runtime
    // environment. The release gate supplies an exact commit and per-build id;
    // a normal local build can still run without either release-only field.
    println!("cargo:rerun-if-env-changed=CODE_DWELLER_RELEASE_COMMIT");
    println!("cargo:rerun-if-env-changed=CODE_DWELLER_RELEASE_BUILD_ID");
    let release_commit = std::env::var("CODE_DWELLER_RELEASE_COMMIT").ok();
    let release_build_id = std::env::var("CODE_DWELLER_RELEASE_BUILD_ID").ok();
    assert_eq!(
        release_commit.is_some(),
        release_build_id.is_some(),
        "release commit and build id must be supplied together"
    );
    let commit = if let Some(expected) = release_commit {
        assert!(
            expected.len() == 40 && expected.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "CODE_DWELLER_RELEASE_COMMIT must be a full 40-digit Git SHA"
        );
        let repo_head = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .output()
            .expect("release build requires Git to verify the source revision");
        assert!(repo_head.status.success(), "could not resolve release source revision");
        let actual = String::from_utf8(repo_head.stdout).expect("Git SHA is UTF-8");
        assert_eq!(
            actual.trim(),
            expected,
            "release source revision changed after preflight"
        );
        expected
    } else {
        "development-unverified".to_owned()
    };
    let build_id = release_build_id.unwrap_or_else(|| "development-unverified".to_owned());
    assert!(
        !build_id.is_empty()
            && build_id.len() <= 128
            && build_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
        "build id must be 1-128 ASCII alphanumeric or hyphen characters"
    );
    println!("cargo:rustc-env=CODE_DWELLER_BUILD_COMMIT={commit}");
    println!("cargo:rustc-env=CODE_DWELLER_BUILD_ID={build_id}");

    // Pin the exact MSYS shim bytes into the host binary. The runtime refuses
    // to stage a shim whose hash differs, so a writable source directory or an
    // install-time replacement cannot substitute a different DLL.
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let debug = std::env::var("PROFILE").as_deref() == Ok("debug");
    let candidates = if debug {
        [
            manifest.join("target/pipe-compatibility-poc/cdw-msys-shim.dll"),
            manifest.join("resources/msys-shim/cdw-msys-shim.dll"),
        ]
    } else {
        [
            manifest.join("resources/msys-shim/cdw-msys-shim.dll"),
            manifest.join("target/pipe-compatibility-poc/cdw-msys-shim.dll"),
        ]
    };
    let mut shim_hash = String::new();
    for candidate in &candidates {
        println!("cargo:rerun-if-changed={}", candidate.display());
        if shim_hash.is_empty() && candidate.is_file() {
            use sha2::{Digest, Sha256};
            let bytes = std::fs::read(candidate).expect("read MSYS shim artifact");
            shim_hash = format!("{:x}", Sha256::digest(&bytes));
        }
    }
    if !debug
        && std::env::var_os("CARGO_FEATURE_MSYS_COMPAT_SHIM").is_some()
        && shim_hash.is_empty()
    {
        panic!(
            "msys-compat-shim release builds require src-tauri/resources/msys-shim/cdw-msys-shim.dll; run `bun run build:msys-shim` first"
        );
    }
    println!("cargo:rustc-env=CDW_MSYS_SHIM_SHA256={shim_hash}");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // Unit-test executables do not receive Tauri's application manifest.
        // The Windows UI bindings used by the library import TaskDialogIndirect,
        // which only exists in Common Controls v6. Without this test-only
        // activation-context dependency, Windows binds comctl32 v5.82 and the
        // test process dies in the loader with STATUS_ENTRYPOINT_NOT_FOUND
        // before Rust's test harness starts.
        let out_dir = PathBuf::from(
            std::env::var_os("OUT_DIR").expect("Cargo must set OUT_DIR for Windows builds"),
        );
        let common_controls_manifest = out_dir.join("common-controls-v6.manifest");
        std::fs::write(
            &common_controls_manifest,
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*"
      />
    </dependentAssembly>
  </dependency>
</assembly>
"#,
        )
        .expect("write Common Controls v6 linker manifest");
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTINPUT:{}",
            common_controls_manifest.display()
        );
    }

    println!("cargo:rustc-check-cfg=cfg(code_dweller_internal_flint_oracle)");
    println!("cargo:rerun-if-env-changed=CODE_DWELLER_INTERNAL_FLINT_ORACLE");
    println!("cargo:rerun-if-changed=flint-oracle");

    let oracle_enabled = match std::env::var("CODE_DWELLER_INTERNAL_FLINT_ORACLE") {
        Ok(value) if value == "1" => true,
        Ok(value) if value == "0" => false,
        Ok(value) => panic!(
            "CODE_DWELLER_INTERNAL_FLINT_ORACLE must be 1, 0, or unset; got {value:?}"
        ),
        Err(std::env::VarError::NotPresent) => false,
        Err(error) => panic!("invalid CODE_DWELLER_INTERNAL_FLINT_ORACLE: {error}"),
    };

    if oracle_enabled {
        let manifest_dir = PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo must set CARGO_MANIFEST_DIR"),
        );
        let oracle_dir = manifest_dir.join("flint-oracle");
        assert!(
            oracle_dir.is_dir(),
            "internal Flint oracle tests are enabled but src-tauri/flint-oracle is absent"
        );
        const REQUIRED_ORACLE_FILES: &[&str] = &[
            "cases-v1.json",
            "c44-cases-v1.json",
            "convergence-cases-v1.json",
            "corpus-v1.json",
            "observed-argv-v1.json",
            "fixture-argv-v1.json",
            "census-conformance-v1.json",
            "roadmap-census-v1.json",
            "g-context-boundary-v1.json",
            "g-filter-boundary-v1.json",
            "shell-certificates-v1.json",
            "defect-overlap-v1.json",
            "demonstrated-defects-v1.json",
            "certificates-v1.json",
            "fixture-proof-keys-v1.json",
            "census-classification-v1.json",
        ];
        let missing: Vec<&str> = REQUIRED_ORACLE_FILES
            .iter()
            .copied()
            .filter(|name| !oracle_dir.join(name).is_file())
            .collect();
        assert!(
            missing.is_empty(),
            "internal Flint oracle directory is incomplete; missing: {}",
            missing.join(", ")
        );
        println!("cargo:rustc-cfg=code_dweller_internal_flint_oracle");
    }

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // The linker manifest above is byte-for-byte the same Common Controls
        // v6 dependency as tauri-build 2.6.3's default Windows app manifest.
        // Keep one manifest source for both unit-test executables and the app;
        // otherwise the app links Tauri's RT_MANIFEST resource plus
        // /MANIFESTINPUT and fails with CVT1100 duplicate resource.
        let attributes = tauri_build::Attributes::new().windows_attributes(
            tauri_build::WindowsAttributes::new_without_app_manifest(),
        );
        tauri_build::try_build(attributes).expect("failed to run tauri build script");
    } else {
        tauri_build::build()
    }
}
