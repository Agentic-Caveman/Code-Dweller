//! GGUF storage roots. The app-data models tree stays the legacy, managed root.
//! Additional user-selected roots are scanned without copying; only managed
//! download roots may be targets for in-app file deletion.
use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Component, Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use tauri::State;

const MODEL_STORAGE_CONFIG: &str = "model-storage.json";
const ROOT_MARKER: &str = "@cdw-root";
static STORAGE_MUTATION_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn mutation_guard() -> CommandResult<std::sync::MutexGuard<'static, ()>> {
    STORAGE_MUTATION_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .map_err(|_| error("Model storage settings are temporarily unavailable."))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelDirectory {
    pub id: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct StorageConfig {
    #[serde(default)]
    download_id: Option<String>,
    #[serde(default)]
    managed: Vec<ModelDirectory>,
    #[serde(default)]
    additional: Vec<ModelDirectory>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelStorageState {
    pub download_location: String,
    pub default_download_location: String,
    pub using_default_download_location: bool,
    pub additional_model_directories: Vec<ModelDirectory>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelRootKind {
    Legacy,
    Managed,
    Additional,
}

#[derive(Debug, Clone)]
pub struct ModelRoot {
    pub id: Option<String>,
    pub path: PathBuf,
    pub kind: ModelRootKind,
}

fn error(message: impl Into<String>) -> CommandError {
    CommandError::ModelControlFailed(message.into())
}

fn config_file(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join(MODEL_STORAGE_CONFIG)
}

fn read_config(paths: &CodeDwellerPaths) -> CommandResult<StorageConfig> {
    let file = config_file(paths);
    let raw = match fs::read_to_string(&file) {
        Ok(raw) => raw,
        Err(ref err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(StorageConfig::default())
        }
        Err(err) => return Err(error(format!("read model storage settings: {err}"))),
    };
    serde_json::from_str(&raw).map_err(|err| error(format!("parse model storage settings: {err}")))
}

fn write_config(paths: &CodeDwellerPaths, config: &StorageConfig) -> CommandResult<()> {
    fs::create_dir_all(&paths.config)
        .map_err(|err| error(format!("create model storage config directory: {err}")))?;
    let file = config_file(paths);
    let temporary = paths.config.join(format!(
        ".{MODEL_STORAGE_CONFIG}.{}.tmp",
        uuid::Uuid::new_v4()
    ));
    let contents = serde_json::to_vec_pretty(config)
        .map_err(|err| error(format!("encode model storage settings: {err}")))?;
    fs::write(&temporary, contents)
        .map_err(|err| error(format!("write model storage settings: {err}")))?;
    // Never remove the existing settings before a replacement is ready.
    #[cfg(windows)]
    let result = {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let wide = |path: &Path| {
            path.as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>()
        };
        let from = wide(&temporary);
        let to = wide(&file);
        let ok = unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    #[cfg(not(windows))]
    let result = fs::rename(&temporary, &file);
    if let Err(err) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error(format!("replace model storage settings: {err}")));
    }
    Ok(())
}

fn approved_folder(path: &str) -> CommandResult<PathBuf> {
    let candidate = PathBuf::from(path.trim());
    if !candidate.is_absolute() {
        return Err(error("Choose an absolute model directory."));
    }
    let metadata = fs::symlink_metadata(&candidate)
        .map_err(|err| error(format!("model directory not accessible: {err}")))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(error("Choose a real directory, not a symlink or file."));
    }
    candidate
        .canonicalize()
        .map(crate::paths::strip_windows_verbatim_prefix)
        .map_err(|err| error(format!("resolve model directory: {err}")))
}

fn same_path(a: &Path, b: &Path) -> bool {
    crate::path_safety::normalize(&a.to_string_lossy())
        == crate::path_safety::normalize(&b.to_string_lossy())
}

fn roots_overlap(a: &Path, b: &Path) -> bool {
    let a = crate::path_safety::normalize(&a.to_string_lossy());
    let b = crate::path_safety::normalize(&b.to_string_lossy());
    crate::path_safety::is_within(&a, &b) || crate::path_safety::is_within(&b, &a)
}

fn all_roots(paths: &CodeDwellerPaths, config: &StorageConfig) -> Vec<ModelRoot> {
    let mut roots = vec![ModelRoot {
        id: None,
        path: paths.models.clone(),
        kind: ModelRootKind::Legacy,
    }];
    roots.extend(config.managed.iter().map(|d| ModelRoot {
        id: Some(d.id.clone()),
        path: PathBuf::from(&d.path),
        kind: ModelRootKind::Managed,
    }));
    roots.extend(config.additional.iter().map(|d| ModelRoot {
        id: Some(d.id.clone()),
        path: PathBuf::from(&d.path),
        kind: ModelRootKind::Additional,
    }));
    roots
}

pub fn model_roots(paths: &CodeDwellerPaths) -> CommandResult<Vec<ModelRoot>> {
    Ok(all_roots(paths, &read_config(paths)?))
}

pub fn download_directory(paths: &CodeDwellerPaths) -> CommandResult<PathBuf> {
    let config = read_config(paths)?;
    match config.download_id {
        None => Ok(paths.models.clone()),
        Some(id) => {
            let record = config
                .managed
                .iter()
                .find(|r| r.id == id)
                .ok_or_else(|| error("Configured download directory is not registered."))?;
            let checked = approved_folder(&record.path)?;
            if !same_path(&checked, Path::new(&record.path)) {
                return Err(error(
                    "Configured model download directory has changed location.",
                ));
            }
            Ok(checked)
        }
    }
}

/// Safely create the organisation/repository subdirectory used by downloads.
/// Do not follow reparse points or symlinks to an unapproved destination.
pub fn prepare_download_directory(paths: &CodeDwellerPaths, repo: &str) -> CommandResult<PathBuf> {
    let root = download_directory(paths)?;
    let canonical_root = root
        .canonicalize()
        .map_err(|err| error(format!("resolve download directory: {err}")))?;
    let mut directory = root;
    for segment in repo.split('/') {
        if segment.is_empty()
            || matches!(segment, "." | "..")
            || !segment
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
        {
            return Err(error("Invalid model repository directory."));
        }
        directory.push(segment);
        match fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(error("Model download folder is not a real directory."));
            }
            Ok(_) => {}
            Err(ref err) if err.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&directory)
                    .map_err(|err| error(format!("create model download directory: {err}")))?;
            }
            Err(err) => return Err(error(format!("check model download directory: {err}"))),
        }
        let canonical = directory
            .canonicalize()
            .map_err(|err| error(format!("resolve model download directory: {err}")))?;
        if !crate::path_safety::is_within(
            &crate::path_safety::normalize(&canonical.to_string_lossy()),
            &crate::path_safety::normalize(&canonical_root.to_string_lossy()),
        ) {
            return Err(error(
                "Model download directory escaped the selected storage root.",
            ));
        }
    }
    Ok(directory)
}

pub fn validate_download_file(path: &Path, root: &Path) -> CommandResult<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(ref err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(error(format!("check existing model download file: {err}"))),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(error(
            "Model download destination cannot be a symlink or directory.",
        ));
    }
    let canonical = path
        .canonicalize()
        .map_err(|err| error(format!("resolve existing model download file: {err}")))?;
    if !crate::path_safety::is_within(
        &crate::path_safety::normalize(&canonical.to_string_lossy()),
        &crate::path_safety::normalize(
            &root
                .canonicalize()
                .map_err(|err| error(format!("resolve download root: {err}")))?
                .to_string_lossy(),
        ),
    ) {
        return Err(error(
            "Model download destination escaped the selected storage root.",
        ));
    }
    Ok(())
}

pub fn storage_state(paths: &CodeDwellerPaths) -> CommandResult<ModelStorageState> {
    let config = read_config(paths)?;
    let current = config
        .download_id
        .as_ref()
        .and_then(|id| config.managed.iter().find(|r| &r.id == id));
    Ok(ModelStorageState {
        download_location: current
            .map(|r| r.path.clone())
            .unwrap_or_else(|| paths.models.to_string_lossy().into_owned()),
        default_download_location: paths.models.to_string_lossy().into_owned(),
        using_default_download_location: config.download_id.is_none(),
        additional_model_directories: config.additional,
    })
}

/// Map roots to stable, relative model IDs. Existing app-data model IDs are
/// unchanged so previously saved profiles and selected models keep working.
pub fn id_for_model(root: &ModelRoot, relative: &Path) -> CommandResult<String> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(error("Invalid relative model path."));
    }
    let part = relative.to_string_lossy().replace('\\', "/");
    Ok(match &root.id {
        Some(id) => format!("{ROOT_MARKER}/{id}/{part}"),
        None => part,
    })
}

fn parse_model_root(
    paths: &CodeDwellerPaths,
    model_id: &str,
) -> CommandResult<(ModelRoot, PathBuf)> {
    let sanitized = model_id.replace('\\', "/");
    let mut parts = sanitized.split('/');
    let root = if parts.next() == Some(ROOT_MARKER) {
        let id = parts
            .next()
            .ok_or_else(|| error("Missing registered model root."))?;
        model_roots(paths)?
            .into_iter()
            .find(|root| root.id.as_deref() == Some(id))
            .ok_or_else(|| error("Model directory is no longer configured."))?
    } else {
        ModelRoot {
            id: None,
            path: paths.models.clone(),
            kind: ModelRootKind::Legacy,
        }
    };
    let relative = if root.id.is_some() {
        PathBuf::from(parts.collect::<Vec<_>>().join("/"))
    } else {
        PathBuf::from(sanitized)
    };
    if relative.as_os_str().is_empty()
        || relative.is_absolute()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(error(
            "Model ID must be a path within its registered directory.",
        ));
    }
    Ok((root, relative))
}

pub fn resolve_registered_model(
    paths: &CodeDwellerPaths,
    model_id: &str,
) -> CommandResult<(PathBuf, ModelRootKind)> {
    let (root, relative) = parse_model_root(paths, model_id)?;
    let canonical_root = root
        .path
        .canonicalize()
        .map_err(|err| error(format!("model directory is unavailable: {err}")))?;
    // A configured folder cannot silently resolve to a different directory.
    if root.id.is_some() && !same_path(&canonical_root, &root.path) {
        return Err(error("Registered model directory has changed location."));
    }
    let model = root
        .path
        .join(relative)
        .canonicalize()
        .map_err(|err| error(format!("model file is unavailable: {err}")))?;
    let normalized_file = crate::path_safety::normalize(&model.to_string_lossy());
    let normalized_root = crate::path_safety::normalize(&canonical_root.to_string_lossy());
    if !crate::path_safety::is_within(&normalized_file, &normalized_root) || !model.is_file() {
        return Err(error("Model file is outside its registered directory."));
    }
    Ok((model, root.kind))
}

pub fn model_id_for_file(paths: &CodeDwellerPaths, file: &Path) -> Option<String> {
    for root in model_roots(paths).ok()? {
        if let Ok(relative) = file.strip_prefix(&root.path) {
            if let Ok(id) = id_for_model(&root, relative) {
                return Some(id);
            }
        }
    }
    None
}

fn ensure_distinct(
    paths: &CodeDwellerPaths,
    config: &StorageConfig,
    chosen: &Path,
) -> CommandResult<()> {
    if all_roots(paths, config)
        .iter()
        .any(|existing| roots_overlap(chosen, &existing.path))
    {
        return Err(error(
            "Model directories must not overlap with an already configured model directory.",
        ));
    }
    Ok(())
}

pub fn set_download_directory(
    paths: &CodeDwellerPaths,
    directory: Option<String>,
    downloads_busy: bool,
) -> CommandResult<ModelStorageState> {
    let _guard = mutation_guard()?;
    if downloads_busy {
        return Err(error(
            "Pause/cancel active and paused downloads before changing model download storage.",
        ));
    }
    let mut config = read_config(paths)?;
    let chosen = match directory.as_deref().filter(|path| !path.trim().is_empty()) {
        None => None,
        Some(path) => {
            let canonical = approved_folder(path)?;
            if same_path(
                &canonical,
                &paths.models.canonicalize().unwrap_or(paths.models.clone()),
            ) {
                None
            } else {
                if let Some(root) = config
                    .managed
                    .iter()
                    .find(|r| same_path(Path::new(&r.path), &canonical))
                {
                    Some(root.id.clone())
                } else {
                    ensure_distinct(paths, &config, &canonical)?;
                    let id = uuid::Uuid::new_v4().to_string();
                    config.managed.push(ModelDirectory {
                        id: id.clone(),
                        path: canonical.to_string_lossy().into_owned(),
                    });
                    Some(id)
                }
            }
        }
    };
    config.download_id = chosen;
    write_config(paths, &config)?;
    storage_state(paths)
}

pub fn add_model_directory(
    paths: &CodeDwellerPaths,
    directory: &str,
) -> CommandResult<ModelStorageState> {
    let _guard = mutation_guard()?;
    let canonical = approved_folder(directory)?;
    let mut config = read_config(paths)?;
    ensure_distinct(paths, &config, &canonical)?;
    config.additional.push(ModelDirectory {
        id: uuid::Uuid::new_v4().to_string(),
        path: canonical.to_string_lossy().into_owned(),
    });
    write_config(paths, &config)?;
    storage_state(paths)
}

pub fn remove_model_directory(
    paths: &CodeDwellerPaths,
    id: &str,
) -> CommandResult<ModelStorageState> {
    let _guard = mutation_guard()?;
    let mut config = read_config(paths)?;
    let before = config.additional.len();
    config.additional.retain(|directory| directory.id != id);
    if config.additional.len() == before {
        return Err(error("Model directory is not configured."));
    }
    write_config(paths, &config)?;
    storage_state(paths)
}

#[tauri::command]
pub fn model_storage_get_state(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<ModelStorageState> {
    storage_state(paths.inner())
}

#[tauri::command]
pub fn model_storage_set_download_directory(
    paths: State<'_, CodeDwellerPaths>,
    manager: State<'_, crate::model_control::ModelDownloadManager>,
    directory: Option<String>,
) -> CommandResult<ModelStorageState> {
    set_download_directory(
        paths.inner(),
        directory,
        manager.has_unsettled_downloads(paths.inner()),
    )
}

#[tauri::command]
pub fn model_storage_add_directory(
    paths: State<'_, CodeDwellerPaths>,
    directory: String,
) -> CommandResult<ModelStorageState> {
    add_model_directory(paths.inner(), &directory)
}

#[tauri::command]
pub fn model_storage_remove_directory(
    paths: State<'_, CodeDwellerPaths>,
    id: String,
) -> CommandResult<ModelStorageState> {
    remove_model_directory(paths.inner(), &id)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (tempfile::TempDir, CodeDwellerPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(dir.path().join("data"));
        fs::create_dir_all(&paths.models).unwrap();
        fs::create_dir_all(&paths.config).unwrap();
        (dir, paths)
    }

    #[test]
    fn preserves_old_ids_and_separates_external_models() {
        let (fixture, paths) = fixture();
        let legacy = paths.models.join("old.gguf");
        fs::write(&legacy, b"GGUF").unwrap();
        let imported = fixture.path().join("imported");
        fs::create_dir_all(&imported).unwrap();
        fs::write(imported.join("existing.gguf"), b"GGUF").unwrap();
        let state = add_model_directory(&paths, &imported.to_string_lossy()).unwrap();
        let root = model_roots(&paths)
            .unwrap()
            .into_iter()
            .find(|r| r.kind == ModelRootKind::Additional)
            .unwrap();
        assert_eq!(state.additional_model_directories.len(), 1);
        assert_eq!(
            id_for_model(&root, Path::new("existing.gguf")).unwrap(),
            format!("@cdw-root/{}/existing.gguf", root.id.as_ref().unwrap())
        );
        assert_eq!(
            resolve_registered_model(&paths, "old.gguf").unwrap().0,
            legacy.canonicalize().unwrap()
        );
        let id = id_for_model(&root, Path::new("existing.gguf")).unwrap();
        assert_eq!(
            resolve_registered_model(&paths, &id).unwrap().1,
            ModelRootKind::Additional
        );
        let discovered = crate::model_control::list_models(&paths).unwrap();
        assert!(discovered
            .iter()
            .any(|model| model.id == "old.gguf" && !model.read_only));
        assert!(discovered
            .iter()
            .any(|model| model.id == id && model.read_only));
        assert_eq!(
            crate::sidecar::resolve_model_file(&paths, &id).unwrap(),
            imported.join("existing.gguf").canonicalize().unwrap(),
        );
        assert!(resolve_registered_model(
            &paths,
            &format!("@cdw-root/{}/../escape.gguf", root.id.unwrap())
        )
        .is_err());
    }

    #[test]
    fn download_switch_keeps_previous_managed_root_and_rejects_overlaps() {
        let (fixture, paths) = fixture();
        let first = fixture.path().join("downloads");
        let second = fixture.path().join("other-downloads");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        assert!(
            set_download_directory(&paths, Some(first.to_string_lossy().into_owned()), true)
                .is_err()
        );
        assert!(
            storage_state(&paths)
                .unwrap()
                .using_default_download_location
        );
        set_download_directory(&paths, Some(first.to_string_lossy().into_owned()), false).unwrap();
        assert!(same_path(
            &download_directory(&paths).unwrap(),
            &first.canonicalize().unwrap()
        ));
        assert!(add_model_directory(&paths, &first.to_string_lossy()).is_err());
        fs::write(first.join("previous.gguf"), b"GGUF").unwrap();
        let previous_id = crate::model_control::list_models(&paths)
            .unwrap()
            .into_iter()
            .find(|model| model.name == "previous")
            .unwrap()
            .id;
        set_download_directory(&paths, Some(second.to_string_lossy().into_owned()), false).unwrap();
        assert_eq!(
            model_roots(&paths)
                .unwrap()
                .iter()
                .filter(|r| r.kind == ModelRootKind::Managed)
                .count(),
            2
        );
        assert_eq!(
            crate::sidecar::resolve_model_file(&paths, &previous_id).unwrap(),
            first.join("previous.gguf").canonicalize().unwrap()
        );
        set_download_directory(&paths, None, false).unwrap();
        assert!(
            storage_state(&paths)
                .unwrap()
                .using_default_download_location
        );
    }

    #[test]
    fn removing_external_directory_never_removes_files() {
        let (fixture, paths) = fixture();
        let imported = fixture.path().join("imported");
        fs::create_dir_all(&imported).unwrap();
        fs::write(imported.join("untouched.gguf"), b"GGUF").unwrap();
        let state = add_model_directory(&paths, &imported.to_string_lossy()).unwrap();
        let id = &state.additional_model_directories[0].id;
        remove_model_directory(&paths, id).unwrap();
        assert!(imported.join("untouched.gguf").exists());
        assert!(model_roots(&paths)
            .unwrap()
            .iter()
            .all(|r| r.kind != ModelRootKind::Additional));
    }

    #[test]
    fn download_directories_cannot_escape_through_existing_files_or_traversal() {
        let (fixture, paths) = fixture();
        let downloads = fixture.path().join("downloads");
        fs::create_dir_all(&downloads).unwrap();
        set_download_directory(
            &paths,
            Some(downloads.to_string_lossy().into_owned()),
            false,
        )
        .unwrap();
        assert!(prepare_download_directory(&paths, "../unapproved").is_err());
        fs::write(downloads.join("Org"), b"not a directory").unwrap();
        assert!(prepare_download_directory(&paths, "Org/Repo").is_err());
        assert_eq!(fs::read(downloads.join("Org")).unwrap(), b"not a directory");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_is_rejected() {
        use std::os::unix::fs::symlink;
        let (fixture, paths) = fixture();
        let imported = fixture.path().join("imported");
        fs::create_dir_all(&imported).unwrap();
        let outside = fixture.path().join("outside.gguf");
        fs::write(&outside, b"GGUF").unwrap();
        symlink(&outside, imported.join("link.gguf")).unwrap();
        let state = add_model_directory(&paths, &imported.to_string_lossy()).unwrap();
        assert!(resolve_registered_model(
            &paths,
            &format!(
                "@cdw-root/{}/link.gguf",
                state.additional_model_directories[0].id
            )
        )
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn download_symlink_redirects_are_rejected_before_writing() {
        use std::os::unix::fs::symlink;
        let (fixture, paths) = fixture();
        let downloads = fixture.path().join("downloads");
        let outside = fixture.path().join("outside");
        fs::create_dir_all(&downloads).unwrap();
        fs::create_dir_all(&outside).unwrap();
        set_download_directory(
            &paths,
            Some(downloads.to_string_lossy().into_owned()),
            false,
        )
        .unwrap();
        symlink(&outside, downloads.join("Org")).unwrap();
        assert!(prepare_download_directory(&paths, "Org/Repo").is_err());
        assert!(!outside.join("Repo").exists());
    }
}
