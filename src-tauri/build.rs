use std::path::PathBuf;

fn main() {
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

    tauri_build::build()
}
