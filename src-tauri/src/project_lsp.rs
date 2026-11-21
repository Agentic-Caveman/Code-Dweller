//! Project preferences. Enabling code intelligence is not process permission.
//! These IPC commands are intentionally absent from the model tool registry.
use crate::paths::CodeDwellerPaths;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use tauri::State;

const DEFAULT_IDLE_MINUTES: u32 = 10;
const MAX_SETTINGS_BYTES: usize = 1024 * 1024;
static SETTINGS_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectLspPreference {
    pub root: String,
    pub enabled: bool,
    pub idle_minutes: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredPreference {
    enabled: bool,
    idle_minutes: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Settings {
    schema_version: u32,
    #[serde(default)]
    installed: bool,
    #[serde(default)]
    mode: Option<LspActivationMode>,
    projects: BTreeMap<String, StoredPreference>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LspActivationMode { AlwaysOn, PerProject }

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LspGlobalSettings { pub installed: bool, pub mode: Option<LspActivationMode> }

fn root_identity(root: &str) -> Result<String, String> {
    let path = Path::new(root);
    if !path.is_absolute() { return Err("LSP project root must be absolute".into()); }
    let canonical = path.canonicalize().map_err(|error| format!("resolve LSP project root: {error}"))?;
    if !canonical.is_dir() { return Err("LSP project root must be a directory".into()); }
    let text = canonical.to_str().ok_or("LSP project root must be valid Unicode")?;
    Ok(crate::path_safety::normalize(text))
}

fn idle_minutes_valid(minutes: u32) -> Result<(), String> {
    if !(1..=120).contains(&minutes) { return Err("LSP idle minutes must be between 1 and 120".into()); }
    Ok(())
}

fn settings_path(paths: &CodeDwellerPaths) -> PathBuf { paths.config.join("project-lsp.json") }

fn read_settings(path: &Path) -> Result<Settings, String> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Settings { schema_version: 1, installed: false, mode: None, projects: BTreeMap::new() });
        }
        Err(error) => return Err(format!("read LSP preferences: {error}")),
    };
    if metadata.len() > MAX_SETTINGS_BYTES as u64 { return Err("LSP preferences exceed size limit".into()); }
    let bytes = std::fs::read(path).map_err(|error| format!("read LSP preferences: {error}"))?;
    if bytes.len() > MAX_SETTINGS_BYTES { return Err("LSP preferences exceed size limit".into()); }
    let settings: Settings = serde_json::from_slice(&bytes).map_err(|error| format!("invalid LSP preferences: {error}"))?;
    if settings.schema_version != 1 { return Err("unsupported LSP preferences schema".into()); }
    for entry in settings.projects.values() { idle_minutes_valid(entry.idle_minutes)?; }
    Ok(settings)
}

/// Read at service-use time as well as in the UI. This does not activate LSP.
pub(crate) fn preference(paths: &CodeDwellerPaths, root: &str) -> Result<ProjectLspPreference, String> {
    let root = root_identity(root)?;
    let _guard = SETTINGS_LOCK.lock().map_err(|_| "LSP preferences lock poisoned")?;
    let settings = read_settings(&settings_path(paths))?;
    let entry = settings.projects.get(&root);
    Ok(ProjectLspPreference {
        root: root.clone(),
        enabled: settings.installed && settings.mode.is_some(),
        idle_minutes: entry.map_or(DEFAULT_IDLE_MINUTES, |entry| entry.idle_minutes),
    })
}

#[tauri::command]
pub fn project_lsp_global_get(paths: State<'_, CodeDwellerPaths>) -> Result<LspGlobalSettings, String> {
    global_settings(&paths)
}

fn global_settings(paths: &CodeDwellerPaths) -> Result<LspGlobalSettings, String> {
    let _guard = SETTINGS_LOCK.lock().map_err(|_| "LSP preferences lock poisoned")?;
    let settings = read_settings(&settings_path(paths))?;
    Ok(LspGlobalSettings { installed: settings.installed, mode: settings.mode })
}

#[tauri::command]
pub async fn project_lsp_global_set(
    paths: State<'_, CodeDwellerPaths>,
    service: State<'_, crate::project_lsp_service::ProjectLspService>,
    installed: bool,
    mode: Option<LspActivationMode>,
) -> Result<LspGlobalSettings, String>
{
    save_global_settings_with_runtime_reconciliation(&paths, &service, installed, mode).await
}

pub(crate) async fn save_global_settings_with_runtime_reconciliation(
    paths: &CodeDwellerPaths,
    service: &crate::project_lsp_service::ProjectLspService,
    installed: bool,
    mode: Option<LspActivationMode>,
) -> Result<LspGlobalSettings, String> {
    let saved = set_global_settings(&paths, installed, mode)?;
    // A global disable is authoritative immediately, including for sessions
    // that already own an LSP process. Existing broker prompts are NOT
    // cancelled: the pending tool independently rechecks this setting after
    // the operator's decision, while maintenance retires eligible servers.
    if let Err(error) = service.maintenance(&paths).await {
        // The choice is already durable. Cleanup failures are retried by the
        // ordinary coordinator and must not masquerade as a failed save.
        eprintln!("[project-lsp] global setting saved; runtime reconciliation failed: {}", error.message);
    }
    Ok(saved)
}

fn set_global_settings(paths: &CodeDwellerPaths, installed: bool,
    mode: Option<LspActivationMode>) -> Result<LspGlobalSettings, String>
{
    if mode.is_some() && !installed { return Err("Install Flint LSP before selecting its mode".into()); }
    let _guard = SETTINGS_LOCK.lock().map_err(|_| "LSP preferences lock poisoned")?;
    let path = settings_path(paths);
    let mut settings = read_settings(&path)?;
    settings.installed = installed;
    settings.mode = if installed { mode } else { None };
    let bytes = serde_json::to_vec_pretty(&settings).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_SETTINGS_BYTES { return Err("LSP preferences exceed size limit".into()); }
    crate::soul_defaults::atomic_write(&path, &bytes).map_err(|error| format!("save LSP settings: {error:?}"))?;
    Ok(LspGlobalSettings { installed: settings.installed, mode: settings.mode })
}

#[cfg(test)]
pub(crate) fn set_test_enabled(paths: &CodeDwellerPaths, enabled: bool) -> Result<(), String> {
    set_global_settings(paths, enabled,
        enabled.then_some(LspActivationMode::PerProject)).map(|_| ())
}

#[cfg(test)]
pub(crate) fn set_preference(paths: &CodeDwellerPaths, root: &str, enabled: bool, idle_minutes: u32)
    -> Result<ProjectLspPreference, String>
{
    idle_minutes_valid(idle_minutes)?;
    let root = root_identity(root)?;
    let _guard = SETTINGS_LOCK.lock().map_err(|_| "LSP preferences lock poisoned")?;
    let path = settings_path(paths);
    let mut settings = read_settings(&path)?;
    settings.projects.insert(root.clone(), StoredPreference { enabled, idle_minutes });
    let bytes = serde_json::to_vec_pretty(&settings).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_SETTINGS_BYTES { return Err("LSP preferences exceed size limit".into()); }
    crate::soul_defaults::atomic_write(&path, &bytes).map_err(|error| format!("save LSP preferences: {error:?}"))?;
    Ok(ProjectLspPreference { root, enabled, idle_minutes })
}

#[tauri::command]
pub fn project_lsp_get(paths: State<'_, CodeDwellerPaths>, root: String) -> Result<ProjectLspPreference, String> {
    preference(&paths, &root)
}

// Readiness re-verifies pinned component bytes (potentially hundreds of MiB).
// Never run that synchronous disk work on the Tauri UI/event-loop thread.
#[tauri::command(async)]
pub fn project_lsp_setup_status(
    paths: State<'_, CodeDwellerPaths>,
    service: State<'_, crate::project_lsp_service::ProjectLspService>,
    root: String,
) -> Result<crate::project_lsp_setup::SetupStatus, String> {
    let preference = preference(&paths, &root)?;
    Ok(crate::project_lsp_setup::verified_status(&paths, &preference.root,
        service.setup.snapshot(&preference.root, preference.enabled)))
}

#[tauri::command]
pub async fn project_lsp_detect(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
) -> Result<serde_json::Value, String> {
    let detected = crate::project_lsp_service::detect_session_languages(&paths, &session_id)
        .await
        .map_err(|error| error.message)?;
    let state = crate::project_lsp_runtime::component_state_root(&paths);
    let tooling: Vec<_> = detected.candidates.iter().map(|candidate| {
        let language = candidate.language;
        let candidate = flint_supply::symbol_supply::verify_selected_source(
            &state, None, &detected.project, language,
        );
        let (source, detail) = match candidate {
            Ok(selected) => match selected.source {
                flint_supply::symbol_supply::SelectedSourceKind::System(status) => ("system", Some(status.executable.to_string_lossy().into_owned())),
                _ if selected.components.iter().any(|component| !component.verified) => ("setup_when_needed", None),
                flint_supply::symbol_supply::SelectedSourceKind::Managed { .. } => ("managed", None),
                flint_supply::symbol_supply::SelectedSourceKind::Custom { version, .. } => ("custom", Some(version)),
            },
            Err(error) => ("unavailable", Some(error.message)),
        };
        serde_json::json!({ "language": language, "source": source, "detail": detail })
    }).collect();
    let mut result = serde_json::to_value(detected).map_err(|error| error.to_string())?;
    result.as_object_mut().ok_or("invalid language detection result")?
        .insert("tooling".to_string(), serde_json::Value::Array(tooling));
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn paths(root: &Path) -> CodeDwellerPaths { CodeDwellerPaths::for_data_root(root.join("app")) }

    #[test]
    fn default_is_opt_out_and_does_not_write_settings() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let pref = preference(&paths, temp.path().to_str().unwrap()).unwrap();
        assert!(!pref.enabled);
        assert_eq!(pref.idle_minutes, 10);
        assert!(!settings_path(&paths).exists());
    }

    #[test]
    fn fresh_install_is_unconfigured_and_legacy_project_flags_cannot_start_setup() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let root = temp.path().to_str().unwrap();
        set_preference(&paths, root, true, 10).unwrap();
        assert!(!preference(&paths, root).unwrap().enabled);
        let settings = read_settings(&settings_path(&paths)).unwrap();
        assert!(!settings.installed);
        assert_eq!(settings.mode, None);
    }

    #[test]
    fn global_install_and_mode_are_persisted_without_installing_components() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let root = temp.path().to_str().unwrap();
        assert!(!global_settings(&paths).unwrap().installed);
        assert!(set_global_settings(&paths, false, Some(LspActivationMode::AlwaysOn)).is_err());
        assert!(!settings_path(&paths).exists());
        assert!(set_global_settings(&paths, true, None).unwrap().mode.is_none());
        assert!(!preference(&paths, root).unwrap().enabled);
        assert_eq!(set_global_settings(&paths, true, Some(LspActivationMode::PerProject)).unwrap().mode,
            Some(LspActivationMode::PerProject));
        assert!(preference(&paths, root).unwrap().enabled);
        assert_eq!(set_global_settings(&paths, true, Some(LspActivationMode::AlwaysOn)).unwrap().mode,
            Some(LspActivationMode::AlwaysOn));
        assert!(preference(&paths, root).unwrap().enabled);
        assert_eq!(set_global_settings(&paths, false, None).unwrap().mode, None);
        assert!(!preference(&paths, root).unwrap().enabled);
        assert!(!paths.data_root.join("flint-symbols").exists());
    }

    #[test]
    fn preferences_round_trip_and_preserve_other_roots() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let second = temp.path().join("second");
        std::fs::create_dir(&second).unwrap();
        let first = temp.path().to_str().unwrap();
        set_preference(&paths, first, true, 5).unwrap();
        set_preference(&paths, second.to_str().unwrap(), true, 15).unwrap();
        set_preference(&paths, first, false, 5).unwrap();
        assert!(!preference(&paths, first).unwrap().enabled);
        assert_eq!(preference(&paths, second.to_str().unwrap()).unwrap().idle_minutes, 15);
        assert_eq!(read_settings(&settings_path(&paths)).unwrap().projects.len(), 2);
    }

    #[test]
    fn equivalent_root_spellings_share_one_preference() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let root = temp.path().to_str().unwrap();
        set_preference(&paths, root, true, 10).unwrap();
        let alias = temp.path().join(".");
        assert_eq!(preference(&paths, root).unwrap(), preference(&paths, alias.to_str().unwrap()).unwrap());
        #[cfg(windows)]
        assert_eq!(preference(&paths, root).unwrap(), preference(&paths, &root.replace('\\', "/").to_ascii_uppercase()).unwrap());
        assert_eq!(read_settings(&settings_path(&paths)).unwrap().projects.len(), 1);
    }

    #[test]
    fn invalid_preferences_are_rejected_without_writes() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let root = temp.path().to_str().unwrap();
        for minutes in [0, 121] { assert!(set_preference(&paths, root, true, minutes).is_err()); }
        assert!(preference(&paths, "relative/project").is_err());
        assert!(preference(&paths, temp.path().join("missing").to_str().unwrap()).is_err());
        assert!(!settings_path(&paths).exists());
    }

    #[test]
    fn malformed_preferences_are_not_silently_reset() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        std::fs::create_dir_all(&paths.config).unwrap();
        let path = settings_path(&paths);
        std::fs::write(&path, b"{broken").unwrap();
        let root = temp.path().to_str().unwrap();
        assert!(preference(&paths, root).is_err());
        assert!(set_preference(&paths, root, true, 10).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{broken");
    }
}
