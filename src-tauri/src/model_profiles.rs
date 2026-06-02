use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    sidecar::{self, LlamaSidecarState, ModelProfile},
    snapshot,
};
use chrono::Local;
use serde::Serialize;
use serde_json::{Map, Value};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Component, Path},
};
use tauri::{AppHandle, State};

const DEFAULT_CONTEXT_SIZE: u32 = 4096;
const DEFAULT_PARALLEL: u32 = 2;
const DEFAULT_FLASH_ATTENTION: bool = true;
const DEFAULT_CACHE_TYPE: &str = "f16";
const DEFAULT_BATCH_SIZE: u32 = 2048;
const DEFAULT_UBATCH_SIZE: u32 = 512;
const DEFAULT_MMAP: bool = true;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelProfileSaveResult {
    pub model_id: String,
    pub profile: ModelProfile,
    pub profile_path: String,
    pub snapshot_id: String,
    pub atomic_write: bool,
    pub data_root: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelProfileProbeSummary {
    pub chunk: &'static str,
    pub data_root: String,
    pub model_id: String,
    pub mmproj_id: Option<String>,
    pub missing_profile_returns_defaults: bool,
    pub profile_loads_correctly: bool,
    pub profile_saves_with_snapshot: bool,
    pub atomic_write_used: bool,
    pub flags_translated: bool,
    pub embedding_model_persisted: bool,
    pub mmproj_persisted: bool,
    pub spawned_args: Vec<String>,
    pub snapshot_id: String,
    pub timestamp: String,
}

#[tauri::command]
pub fn load_model_profile(
    paths: State<'_, CodeDwellerPaths>,
    model_id: String,
) -> CommandResult<ModelProfile> {
    load_model_profile_sync(paths.inner(), &model_id)
}

#[tauri::command]
pub async fn save_model_profile(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    model_id: String,
    profile: ModelProfile,
) -> CommandResult<ModelProfileSaveResult> {
    let paths = paths.inner().clone();
    run_profile_blocking(move || save_model_profile_sync(&app, &paths, model_id, profile)).await
}

#[tauri::command]
pub async fn model_profile_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
) -> CommandResult<ModelProfileProbeSummary> {
    let paths = paths.inner().clone();
    let model_id = find_probe_model_id(&paths)?;
    let mmproj_id = find_mmproj_for_model(&paths, &model_id).or_else(|| find_any_mmproj(&paths));
    let stamp = Local::now().format("%Y%m%d%H%M%S%3f").to_string();
    let missing = load_model_profile_sync(&paths, &format!("__missing_t06_profile_{stamp}.gguf"))?;
    let missing_profile_returns_defaults = missing.ctx_size == Some(DEFAULT_CONTEXT_SIZE)
        && missing.n_gpu_layers == Some(0)
        && missing.flash_attention == Some(DEFAULT_FLASH_ATTENTION)
        && missing.cache_type_k.as_deref() == Some(DEFAULT_CACHE_TYPE)
        && missing.cache_type_v.as_deref() == Some(DEFAULT_CACHE_TYPE);

    let profile = normalize_profile(ModelProfile {
        n_gpu_layers: Some(0),
        tensor_split: Some(vec![1.0]),
        ctx_size: Some(512),
        threads: None,
        mmproj: mmproj_id.clone(),
        embedding_model_id: Some(model_id.clone()),
        embedding_mode: Some(false),
        flash_attention: Some(false),
        cache_type_k: Some(DEFAULT_CACHE_TYPE.to_string()),
        cache_type_v: Some(DEFAULT_CACHE_TYPE.to_string()),
        batch_size: Some(128),
        ubatch_size: Some(64),
        seed: Some(42),
        mmap: Some(true),
        mlock: Some(false),
        parallel: Some(1),
        parallel_slots: None,
        spec_type: Some("disabled".to_string()),
        spec_draft_n_max: Some(2),
        repair_load: None,
    });
    let save = save_model_profile_sync(&app, &paths, model_id.clone(), profile.clone())?;
    let loaded = load_model_profile_sync(&paths, &model_id)?;
    let profile_loads_correctly = loaded.ctx_size == Some(512)
        && loaded.n_gpu_layers == Some(0)
        && loaded.tensor_split == Some(vec![1.0])
        && loaded.flash_attention == Some(false)
        && loaded.batch_size == Some(128)
        && loaded.ubatch_size == Some(64)
        && loaded.parallel == Some(1);
    let embedding_model_persisted = loaded.embedding_model_id.as_deref() == Some(&model_id);
    let mmproj_persisted = loaded.mmproj == mmproj_id;

    let spawned = sidecar::load_model_for_profile_probe(
        &app,
        &paths,
        sidecar.inner(),
        model_id.clone(),
        loaded.clone(),
    )
    .await?;
    let spawned_args = spawned.args.clone();
    let _ = sidecar::unload_model_for_inference(&app, &paths, sidecar.inner()).await;

    let flags_translated = arg_value(&spawned_args, "--ctx-size") == Some("512")
        && arg_value(&spawned_args, "--n-gpu-layers") == Some("0")
        && arg_value(&spawned_args, "--flash-attn") == Some("off")
        && arg_value(&spawned_args, "--cache-type-k") == Some(DEFAULT_CACHE_TYPE)
        && arg_value(&spawned_args, "--cache-type-v") == Some(DEFAULT_CACHE_TYPE)
        && arg_value(&spawned_args, "--batch-size") == Some("128")
        && arg_value(&spawned_args, "--ubatch-size") == Some("64")
        && arg_value(&spawned_args, "--parallel") == Some("1")
        && arg_value(&spawned_args, "--tensor-split") == Some("1")
        && flag_present(&spawned_args, "--mmap")
        && mmproj_id
            .as_deref()
            .map(|mmproj| {
                arg_value(&spawned_args, "--mmproj")
                    .is_some_and(|value| value.replace('\\', "/").ends_with(mmproj))
            })
            .unwrap_or(true);
    let profile_saves_with_snapshot = snapshot_manifest_trigger(&paths, &save.snapshot_id)
        .as_deref()
        == Some("model-profile-save");

    let summary = ModelProfileProbeSummary {
        chunk: "T-06",
        data_root: paths.data_root.to_string_lossy().to_string(),
        model_id,
        mmproj_id,
        missing_profile_returns_defaults,
        profile_loads_correctly,
        profile_saves_with_snapshot,
        atomic_write_used: save.atomic_write,
        flags_translated,
        embedding_model_persisted,
        mmproj_persisted,
        spawned_args,
        snapshot_id: save.snapshot_id,
        timestamp: Local::now().to_rfc3339(),
    };

    fs::write(
        paths.cache.join("model-profile-verification-state.json"),
        serde_json::to_vec_pretty(&summary).map_err(|error| {
            CommandError::ModelProfileProbeFailed(format!("serialize probe summary: {error}"))
        })?,
    )
    .map_err(|error| {
        CommandError::ModelProfileProbeFailed(format!("write probe summary: {error}"))
    })?;

    Ok(summary)
}

pub(crate) fn load_model_profile_sync(
    paths: &CodeDwellerPaths,
    model_id: &str,
) -> CommandResult<ModelProfile> {
    validate_model_id(model_id)?;
    let profiles = read_profiles(paths)?;
    let profile = profiles
        .get(model_id)
        .cloned()
        .map(serde_json::from_value::<ModelProfile>)
        .transpose()
        .map_err(|error| {
            CommandError::ModelProfileFailed(format!("parse profile {model_id}: {error}"))
        })?
        .unwrap_or_default();
    Ok(normalize_profile(profile))
}

pub(crate) fn save_model_profile_sync(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    model_id: String,
    profile: ModelProfile,
) -> CommandResult<ModelProfileSaveResult> {
    validate_model_id(&model_id)?;
    let snapshot = snapshot::create_snapshot_sync(app, paths, "model-profile-save")?;
    let mut profiles = read_profiles(paths)?;
    let normalized = normalize_profile(profile);
    profiles.insert(
        model_id.clone(),
        serde_json::to_value(&normalized).map_err(|error| {
            CommandError::ModelProfileFailed(format!("serialize profile: {error}"))
        })?,
    );
    let atomic_write = write_profiles_atomic(paths, &profiles)?;
    Ok(ModelProfileSaveResult {
        model_id,
        profile: normalized,
        profile_path: profiles_path(paths).to_string_lossy().to_string(),
        snapshot_id: snapshot.id,
        atomic_write,
        data_root: paths.data_root.to_string_lossy().to_string(),
        timestamp: Local::now().to_rfc3339(),
    })
}

fn normalize_profile(profile: ModelProfile) -> ModelProfile {
    ModelProfile {
        n_gpu_layers: Some(profile.n_gpu_layers.unwrap_or(0)),
        tensor_split: profile
            .tensor_split
            .map(|values| {
                values
                    .into_iter()
                    .filter(|value| value.is_finite())
                    .collect::<Vec<_>>()
            })
            .filter(|values| !values.is_empty()),
        ctx_size: Some(profile.ctx_size.unwrap_or(DEFAULT_CONTEXT_SIZE)),
        threads: profile.threads,
        mmproj: non_empty(profile.mmproj),
        embedding_model_id: non_empty(profile.embedding_model_id),
        embedding_mode: Some(profile.embedding_mode.unwrap_or(false)),
        flash_attention: Some(profile.flash_attention.unwrap_or(DEFAULT_FLASH_ATTENTION)),
        cache_type_k: Some(
            non_empty(profile.cache_type_k).unwrap_or_else(|| DEFAULT_CACHE_TYPE.to_string()),
        ),
        cache_type_v: Some(
            non_empty(profile.cache_type_v).unwrap_or_else(|| DEFAULT_CACHE_TYPE.to_string()),
        ),
        batch_size: Some(profile.batch_size.unwrap_or(DEFAULT_BATCH_SIZE)),
        ubatch_size: Some(profile.ubatch_size.unwrap_or(DEFAULT_UBATCH_SIZE)),
        seed: profile.seed,
        mmap: Some(profile.mmap.unwrap_or(DEFAULT_MMAP)),
        mlock: Some(profile.mlock.unwrap_or(false)),
        parallel: Some(
            profile
                .parallel
                .or(profile.parallel_slots)
                .unwrap_or(DEFAULT_PARALLEL)
                .max(1),
        ),
        parallel_slots: None,
        spec_type: Some(
            non_empty(profile.spec_type)
                .filter(|value| value == "draft-mtp")
                .unwrap_or_else(|| "disabled".to_string()),
        ),
        spec_draft_n_max: Some(profile.spec_draft_n_max.unwrap_or(2).clamp(1, 20)),
        repair_load: profile.repair_load,
    }
}

fn read_profiles(paths: &CodeDwellerPaths) -> CommandResult<Map<String, Value>> {
    let path = profiles_path(paths);
    if !path.exists() {
        return Ok(Map::new());
    }
    let raw = fs::read_to_string(&path).map_err(|error| {
        CommandError::ModelProfileFailed(format!("read {}: {error}", path.display()))
    })?;
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(CommandError::ModelProfileFailed(format!(
            "{} must contain a JSON object",
            path.display()
        ))),
        Err(error) => Err(CommandError::ModelProfileFailed(format!(
            "parse {}: {error}",
            path.display()
        ))),
    }
}

fn write_profiles_atomic(
    paths: &CodeDwellerPaths,
    profiles: &Map<String, Value>,
) -> CommandResult<bool> {
    fs::create_dir_all(&paths.config)
        .map_err(|error| CommandError::ModelProfileFailed(format!("create config dir: {error}")))?;
    let path = profiles_path(paths);
    let stamp = Local::now().format("%Y%m%d%H%M%S%3f").to_string();
    let temp_path = paths
        .config
        .join(format!("model-profiles.json.tmp-{stamp}"));
    let body = serde_json::to_vec_pretty(profiles).map_err(|error| {
        CommandError::ModelProfileFailed(format!("serialize profiles: {error}"))
    })?;
    let mut temp_file = File::create_new(&temp_path).map_err(|error| {
        CommandError::ModelProfileFailed(format!("write temp profile file: {error}"))
    })?;
    temp_file.write_all(&body).map_err(|error| {
        CommandError::ModelProfileFailed(format!("write temp profile file: {error}"))
    })?;
    temp_file.sync_all().map_err(|error| {
        CommandError::ModelProfileFailed(format!("sync temp profile file: {error}"))
    })?;
    drop(temp_file);
    replace_file_atomically(&temp_path, &path).map_err(|error| {
        CommandError::ModelProfileFailed(format!("commit profile file: {error}"))
    })?;
    Ok(path.is_file() && !temp_path.exists())
}

#[cfg(windows)]
fn replace_file_atomically(temp_path: &Path, target_path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    unsafe extern "system" {
        fn MoveFileExW(
            existing_file_name: *const u16,
            new_file_name: *const u16,
            flags: u32,
        ) -> i32;
    }

    let temp_path_wide = temp_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let target_path_wide = target_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let replaced = unsafe {
        MoveFileExW(
            temp_path_wide.as_ptr(),
            target_path_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if replaced == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file_atomically(temp_path: &Path, target_path: &Path) -> io::Result<()> {
    fs::rename(temp_path, target_path)
}

fn profiles_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.config.join("model-profiles.json")
}

fn validate_model_id(model_id: &str) -> CommandResult<()> {
    let relative = Path::new(model_id);
    if model_id.trim().is_empty()
        || relative.is_absolute()
        || relative.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(CommandError::ModelProfileFailed(format!(
            "model_id must be relative inside models/: {model_id}"
        )));
    }
    Ok(())
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|index| args.get(index + 1))
        .map(String::as_str)
}

fn flag_present(args: &[String], flag: &str) -> bool {
    args.iter().any(|arg| arg == flag)
}

fn snapshot_manifest_trigger(paths: &CodeDwellerPaths, snapshot_id: &str) -> Option<String> {
    fs::read_to_string(paths.snapshots.join(snapshot_id).join("snapshot.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|value| {
            value
                .get("trigger")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
}

fn find_probe_model_id(paths: &CodeDwellerPaths) -> CommandResult<String> {
    let mut candidates = Vec::new();
    collect_gguf_candidates(&paths.models, &mut candidates)?;
    candidates.sort_by_key(|(_, size)| *size);
    let (path, _) = candidates
        .into_iter()
        .find(|(path, _)| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| !name.to_ascii_lowercase().contains("mmproj"))
        })
        .ok_or_else(|| {
            CommandError::ModelProfileProbeFailed("no non-mmproj GGUF model found".to_string())
        })?;
    relative_model_id(paths, &path)
}

fn find_mmproj_for_model(paths: &CodeDwellerPaths, model_id: &str) -> Option<String> {
    let model_path = paths.models.join(model_id);
    let dir = model_path.parent()?;
    fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.to_ascii_lowercase().contains("mmproj"))
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
        })
        .and_then(|path| relative_model_id(paths, &path).ok())
}

fn find_any_mmproj(paths: &CodeDwellerPaths) -> Option<String> {
    let mut candidates = Vec::new();
    collect_gguf_candidates(&paths.models, &mut candidates).ok()?;
    candidates
        .into_iter()
        .map(|(path, _)| path)
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.to_ascii_lowercase().contains("mmproj"))
        })
        .and_then(|path| relative_model_id(paths, &path).ok())
}

fn collect_gguf_candidates(
    dir: &Path,
    candidates: &mut Vec<(std::path::PathBuf, u64)>,
) -> CommandResult<()> {
    for entry in fs::read_dir(dir).map_err(|error| {
        CommandError::ModelProfileProbeFailed(format!("read models dir: {error}"))
    })? {
        let entry = entry.map_err(|error| {
            CommandError::ModelProfileProbeFailed(format!("read models entry: {error}"))
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|error| {
            CommandError::ModelProfileProbeFailed(format!("read model file type: {error}"))
        })?;
        if file_type.is_dir() {
            collect_gguf_candidates(&path, candidates)?;
        } else if file_type.is_file()
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
        {
            let size = entry
                .metadata()
                .map_err(|error| {
                    CommandError::ModelProfileProbeFailed(format!("read model metadata: {error}"))
                })?
                .len();
            candidates.push((path, size));
        }
    }
    Ok(())
}

fn relative_model_id(paths: &CodeDwellerPaths, path: &Path) -> CommandResult<String> {
    let relative = path.strip_prefix(&paths.models).map_err(|error| {
        CommandError::ModelProfileProbeFailed(format!("strip model prefix: {error}"))
    })?;
    Ok(relative.to_string_lossy().replace('\\', "/"))
}

async fn run_profile_blocking<T, F>(work: F) -> CommandResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> CommandResult<T> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| {
            CommandError::ModelProfileFailed(format!("profile task failed: {error}"))
        })?
}
