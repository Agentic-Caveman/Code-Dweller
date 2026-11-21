use super::{base_profile, child, component, component_version, controlled_path, requirements, server_identity, AdapterInputs, AdapterProfile, ExternalServerExecutable};
use crate::LanguageKey;
use serde_json::json;

pub(super) fn profile(inputs: &AdapterInputs) -> Result<AdapterProfile, crate::SymbolError> {
    profile_with_server(inputs, None)
}

pub(super) fn profile_external(
    inputs: &AdapterInputs,
    external: &ExternalServerExecutable,
) -> Result<AdapterProfile, crate::SymbolError> {
    profile_with_server(inputs, Some(external))
}

fn profile_with_server(
    inputs: &AdapterInputs,
    external: Option<&ExternalServerExecutable>,
) -> Result<AdapterProfile, crate::SymbolError> {
    let server_version = component_version(inputs, "rust-analyzer", "2026-08-10.1");
    let toolchain_version = component_version(inputs, "rust-toolchain", "1.97.1");
    let managed = if external.is_none() {
        Some(component(inputs, "rust-analyzer", &server_version, server_entrypoint(&inputs.target))?)
    } else {
        None
    };
    let rustc = child(inputs, "rustc", &toolchain_version)?;
    let cargo = child(inputs, "cargo", &toolchain_version)?;
    let mut profile = base_profile(LanguageKey::Rust, inputs);
    if let Some(server) = managed {
        profile.components = requirements(&[("rust-analyzer", &server_version)]);
        profile.process.executable = server.entrypoint.clone();
        profile.server = server_identity(server);
    } else if let Some(external) = external {
        profile.process.executable = external.executable.clone();
        profile.server = crate::tools::ServerIdentity {
            component_id: "rust-analyzer".into(),
            version: "unknown".into(),
            entrypoint_sha256: external.executable_sha256.clone(),
        };
    }
    profile.initialization_options = json!({
        "cargo": {"buildScripts": {"enable": false}},
        "procMacro": {"enable": false},
        "checkOnSave": false,
        "updates": {"channel": null}
    });
    profile.server_configuration = json!([profile.initialization_options.clone()]);
    profile.markers = vec!["Cargo.toml".into()];
    profile.extensions = vec!["rs".into()];
    profile.filters = ["target", ".cargo/registry", ".cargo/git"].map(str::to_string).to_vec();
    profile.gaps.push("macro_expansion_unavailable".into());
    profile.gaps.push("build_configuration_specific".into());
    if let (Some(cargo), Some(rustc)) = (cargo, rustc) {
        profile.process.environment.insert("PATH".into(), controlled_path(&[cargo, rustc])?);
        profile.child_capabilities = vec![format!("cargo@{toolchain_version}"), format!("rustc@{toolchain_version}")];
    } else {
        profile.gaps.push("project_toolchain_missing".into());
    }
    Ok(profile)
}

fn server_entrypoint(target: &str) -> &'static str {
    if target == "windows-x86_64" { "rust-analyzer.exe" } else { "rust-analyzer" }
}
