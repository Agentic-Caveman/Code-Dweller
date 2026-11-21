use std::fs;
use std::path::{Path, PathBuf};

fn crate_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn rust_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if path.extension().and_then(|value| value.to_str()) == Some("rs") {
            files.push(path);
        }
    }
    files.sort();
    files
}

#[test]
fn symbol_engine_has_no_runtime_or_host_dependency() {
    let manifest = fs::read_to_string(crate_root().join("Cargo.toml")).unwrap();
    for forbidden in [
        "flint-runtime",
        "flint-protocol",
        "flint-cli",
        "flint-mcp",
        "tauri",
        "code-dweller",
    ] {
        assert!(
            !manifest.to_lowercase().contains(forbidden),
            "flint-symbols manifest depends on forbidden upper layer: {forbidden}"
        );
    }

    for file in rust_files(&crate_root().join("src")) {
        let text = fs::read_to_string(&file).unwrap().to_lowercase();
        for forbidden in [
            "flint_runtime",
            "flint_protocol",
            "flint_cli",
            "flint_mcp",
            "tauri",
            "code_dweller",
            "codedweller",
        ] {
            assert!(
                !text.contains(forbidden),
                "{} names forbidden upper layer {forbidden}",
                file.display()
            );
        }
    }
}

#[test]
fn every_symbol_host_trait_is_owned_by_flint_symbols() {
    let joined = rust_files(&crate_root().join("src"))
        .into_iter()
        .map(|file| fs::read_to_string(file).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    for trait_name in [
        "SymbolCapabilityResolver",
        "SymbolProcessSupervisor",
        "SymbolWorkspaceReader",
        "SymbolWorkspaceMutator",
        "SymbolWorkspaceMutationSource",
        "SymbolEvidenceSink",
        "SymbolEventSink",
        "SymbolClock",
        "SymbolInstaller",
        "SymbolApprovalRequester",
        "SymbolApprovalControl",
    ] {
        assert!(
            joined.contains(&format!("trait {trait_name}")),
            "missing host trait {trait_name}"
        );
    }
}
