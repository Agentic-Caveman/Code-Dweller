//! Host-facing global source selection for the four Flint LSP languages.
//! Preferences never authorize a program, a download, or an execution.

use crate::paths::CodeDwellerPaths;
use flint_supply::symbol_supply::{
    language_source_mode, preview_explicit_server, set_language_source_mode, LanguageSourceMode,
};
use flint_symbols::LanguageKey;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

/// IPC representation uses the same stable names as the frontend and vendor.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum LanguageSourceSelection {
    Auto {},
    Managed {},
    Custom {
        version: String,
        catalog_path: std::path::PathBuf,
        #[serde(rename = "catalogSha256")]
        catalog_sha256: String,
    },
    Explicit {
        executable: std::path::PathBuf,
        #[serde(rename = "expectedSha256")]
        expected_sha256: String,
    },
}

impl From<LanguageSourceSelection> for LanguageSourceMode {
    fn from(value: LanguageSourceSelection) -> Self {
        match value {
            LanguageSourceSelection::Auto {} => Self::Auto,
            LanguageSourceSelection::Managed {} => Self::Managed,
            LanguageSourceSelection::Custom { version, catalog_path, catalog_sha256 } => {
                Self::Custom { version, catalog_path, catalog_sha256 }
            }
            LanguageSourceSelection::Explicit { executable, expected_sha256 } => {
                Self::Explicit { executable, expected_sha256 }
            }
        }
    }
}

impl From<LanguageSourceMode> for LanguageSourceSelection {
    fn from(value: LanguageSourceMode) -> Self {
        match value {
            LanguageSourceMode::Auto => Self::Auto {},
            LanguageSourceMode::Managed => Self::Managed {},
            LanguageSourceMode::Custom { version, catalog_path, catalog_sha256 } => {
                Self::Custom { version, catalog_path, catalog_sha256 }
            }
            LanguageSourceMode::Explicit { executable, expected_sha256 } => {
                Self::Explicit { executable, expected_sha256 }
            }
        }
    }
}

const LANGUAGES: [LanguageKey; 4] = [
    LanguageKey::Rust,
    LanguageKey::Python,
    LanguageKey::TypeScript,
    LanguageKey::Go,
];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LanguageSourceVersion {
    version: String,
    catalog_path: std::path::PathBuf,
    catalog_sha256: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanguageSourceView {
    language: LanguageKey,
    mode: LanguageSourceSelection,
    /// Renderer-facing identities returned only by the trusted source catalog.
    custom_versions: Vec<LanguageSourceVersion>,
    /// A clear reason when Custom cannot be offered; never substitute Managed.
    custom_unavailable_reason: Option<String>,
}

fn view(state_root: &std::path::Path, language: LanguageKey) -> Result<LanguageSourceView, String> {
    let mode = language_source_mode(state_root, language).map_err(|error| error.message)?;
    let (custom_versions, custom_unavailable_reason) = match LanguageSourceMode::custom_version_options(state_root, language) {
        Ok(modes) => {
            let versions = modes.into_iter().filter_map(|mode| match mode {
                LanguageSourceMode::Custom { version, catalog_path, catalog_sha256 } => {
                    Some(LanguageSourceVersion { version, catalog_path, catalog_sha256 })
                }
                _ => None,
            }).collect::<Vec<_>>();
            let reason = if versions.is_empty() {
                Some("No verified alternate catalog metadata is available; the pinned managed version cannot be reused as Custom.".into())
            } else {
                None
            };
            (versions, reason)
        }
        Err(error) => (Vec::new(), Some(error.message)),
    };
    Ok(LanguageSourceView {
        language,
        mode: mode.into(),
        custom_versions,
        custom_unavailable_reason,
    })
}

#[tauri::command]
pub fn project_lsp_source_modes(
    paths: State<'_, CodeDwellerPaths>,
) -> Result<Vec<LanguageSourceView>, String> {
    let state = crate::project_lsp_runtime::component_state_root(&paths);
    LANGUAGES.iter().copied().map(|language| view(&state, language)).collect()
}

/// Let the operator choose a native Rust Analyzer or gopls binary. The shared
/// verifier checks its role, executable format and digest before it is saved.
#[tauri::command]
pub async fn project_lsp_source_mode_pick_explicit(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    language: LanguageKey,
) -> Result<Option<LanguageSourceSelection>, String> {
    if !matches!(language, LanguageKey::Rust | LanguageKey::Go) {
        return Err("Explicit native executables are supported only for Rust and Go.".into());
    }
    let parent = app
        .get_webview_window("main")
        .ok_or_else(|| "Code Dweller main window is unavailable.".to_string())?;
    let title = match language {
        LanguageKey::Rust => "Choose rust-analyzer executable",
        LanguageKey::Go => "Choose gopls executable",
        _ => unreachable!("language was checked above"),
    };
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_parent(&parent)
        .set_title(title)
        .pick_file(move |selected| {
            let _ = sender.send(selected);
        });
    let selected = receiver
        .await
        .map_err(|_| "native file picker was interrupted".to_string())?;
    let Some(selected) = selected else {
        return Ok(None);
    };
    let executable = selected
        .into_path()
        .map_err(|error| format!("could not resolve selected executable: {error}"))?;
    let state_root = crate::project_lsp_runtime::component_state_root(&paths);
    let verified = preview_explicit_server(&state_root, language, &executable)
        .map_err(|error| error.message)?;
    Ok(Some(LanguageSourceSelection::Explicit {
        executable: verified.executable,
        expected_sha256: verified.sha256,
    }))
}

#[tauri::command]
pub async fn project_lsp_source_mode_set(
    paths: State<'_, CodeDwellerPaths>,
    service: State<'_, crate::project_lsp_service::ProjectLspService>,
    language: LanguageKey,
    mode: LanguageSourceSelection,
) -> Result<LanguageSourceView, String> {
    let state = crate::project_lsp_runtime::component_state_root(&paths);
    let requested: LanguageSourceMode = mode.clone().into();
    if let LanguageSourceMode::Custom { version, catalog_path, catalog_sha256 } = &requested {
        let options = LanguageSourceMode::custom_version_options(&state, language)
            .map_err(|error| error.message)?;
        if !options.iter().any(|candidate| matches!(candidate,
            LanguageSourceMode::Custom {
                version: candidate_version,
                catalog_path: candidate_path,
                catalog_sha256: candidate_sha,
            } if candidate_version == version && candidate_path == catalog_path && candidate_sha == catalog_sha256
        )) {
            return Err("Custom version is not present in the trusted alternate catalog; no installation was attempted.".into());
        }
    }
    // This is a global preference; wait for active semantic operations before
    // invalidating language sessions and recording a different server identity.
    let _guard = service.begin_component_maintenance().await;
    let saved = set_language_source_mode(&state, language, requested)
        .map_err(|error| error.message)?;
    if let Err(error) = service.retire_language_for_source_change(language).await {
        eprintln!("[flint-lsp] source saved; runtime retirement failed: {}", error.message);
    }
    service.setup.invalidate_all();
    drop(_guard);
    let mut selected = view(&state, language)?;
    selected.mode = saved.into();
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_source_ipc_round_trips_the_verified_digest_field() {
        let input: LanguageSourceSelection = serde_json::from_value(serde_json::json!({
            "mode":"explicit",
            "executable":"C:/tools/rust-analyzer.exe",
            "expectedSha256":"a".repeat(64),
        })).unwrap();
        let value = serde_json::to_value(input).unwrap();
        assert_eq!(value["expectedSha256"], "a".repeat(64));
        assert!(serde_json::from_value::<LanguageSourceSelection>(serde_json::json!({
            "mode":"explicit",
            "executable":"C:/tools/rust-analyzer.exe",
            "expectedSha256":"bad",
            "verified":true,
        })).is_err());
    }

    #[test]
    fn custom_catalog_identity_uses_the_frontend_field_names() {
        let digest = "a".repeat(64);
        let value = serde_json::json!({
            "mode": "custom", "version": "1.2.3",
            "catalog_path": "C:/catalogs/rust.json", "catalogSha256": digest,
        });
        let input: LanguageSourceSelection = serde_json::from_value(value.clone()).unwrap();
        let emitted = serde_json::to_value(input).unwrap();
        assert_eq!(emitted, value);
        assert!(serde_json::from_value::<LanguageSourceSelection>(serde_json::json!({
            "mode": "custom", "version": "1.2.3",
            "catalog_path": "C:/catalogs/rust.json", "catalog_sha256": "a".repeat(64),
        })).is_err());
    }

    #[test]
    fn explicit_source_mode_uses_exact_path_and_digest_fields() {
        let value = serde_json::json!({
            "mode": "explicit",
            "executable": "C:/tools/rust-analyzer.exe",
            "expectedSha256": "a".repeat(64),
        });
        let input: LanguageSourceSelection = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(input).unwrap(), value);
    }

    #[test]
    fn source_mode_never_includes_executable_approval() {
        let value = serde_json::json!({ "mode": "managed", "executable": "C:/bin/unknown.exe" });
        assert!(serde_json::from_value::<LanguageSourceSelection>(value).is_err());
    }
}
