use super::{base_profile, component, component_version, requirements, server_identity, AdapterInputs, AdapterProfile};
use crate::{ExpectedNotification, LanguageKey};
use serde_json::json;

pub(super) fn profile(inputs: &AdapterInputs) -> Result<AdapterProfile, crate::SymbolError> {
    let node_version = component_version(inputs, "node-runtime", "v24.19.0");
    let server_version = component_version(inputs, "typescript-language-server", "5.3.0");
    let typescript_version = component_version(inputs, "typescript", "5.9.3");
    let node = component(inputs, "node-runtime", &node_version, node_entrypoint(&inputs.target))?;
    let server = component(inputs, "typescript-language-server", &server_version, "package/lib/cli.mjs")?;
    let typescript = component(inputs, "typescript", &typescript_version, "package/lib/tsserver.js")?;
    let mut profile = base_profile(LanguageKey::TypeScript, inputs);
    profile.components = requirements(&[
        ("node-runtime", &node_version),
        ("typescript-language-server", &server_version),
        ("typescript", &typescript_version),
    ]);
    profile.process.executable = node.entrypoint.clone();
    profile.server = server_identity(server);
    profile.process.args = vec![server.entrypoint.to_string_lossy().into_owned(), "--stdio".into()];
    profile.initialization_options = json!({
        "tsserver": {"path": typescript.entrypoint, "logVerbosity": "off"},
        "preferences": {"includePackageJsonAutoImports": "off"},
        "disableAutomaticTypingAcquisition": true
    });
    profile.server_configuration = json!([{
        "typescript": {"disableAutomaticTypeAcquisition": true},
        "javascript": {"disableAutomaticTypeAcquisition": true}
    }]);
    profile.expected_notifications.push(ExpectedNotification {
        method: "$/typescriptVersion".into(),
        json_pointer: "/version".into(),
        expected: json!(typescript_version),
        required: true,
    });
    profile.markers = ["tsconfig.json", "jsconfig.json", "package.json"].map(str::to_string).to_vec();
    profile.extensions = ["ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs"].map(str::to_string).to_vec();
    profile.filters = ["node_modules", "generated declaration output", "dependency trees"].map(str::to_string).to_vec();
    Ok(profile)
}

fn node_entrypoint(target: &str) -> &'static str {
    if target == "windows-x86_64" { "node.exe" } else { "bin/node" }
}
