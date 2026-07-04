use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    sidecar::ModelProfile,
    snapshot,
};
use chrono::Local;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Component, Path},
};
use tauri::{AppHandle, State};

const DEFAULT_CONTEXT_SIZE: u32 = 4096;
const DEFAULT_PARALLEL: u32 = 4;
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

/// Lightweight merge of the tool-transport probe outcome into a model profile,
/// preserving every other field. Mirrors Electron's `patchModelToolTransportProbe`
/// — it does not snapshot, so it is cheap enough to run on the background probe
/// completion path.
pub(crate) fn patch_tool_transport_probe_sync(
    paths: &CodeDwellerPaths,
    model_id: &str,
    tool_transport: &str,
    runtime_build: Option<&str>,
    contract_version: u32,
) -> CommandResult<()> {
    if model_id.trim().is_empty() {
        return Ok(());
    }
    validate_model_id(model_id)?;
    let mut profiles = read_profiles(paths)?;
    let entry = profiles
        .entry(model_id.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    if let Value::Object(object) = entry {
        object.insert("toolTransport".to_string(), json!(tool_transport));
        object.insert(
            "lastToolProbeAt".to_string(),
            json!(Local::now().to_rfc3339()),
        );
        object.insert("lastToolProbeModelId".to_string(), json!(model_id));
        object.insert(
            "lastToolProbeRuntimeBuild".to_string(),
            json!(runtime_build),
        );
        object.insert(
            "lastToolProbeContractVersion".to_string(),
            json!(contract_version),
        );
    }
    write_profiles_atomic(paths, &profiles)?;
    Ok(())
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
        vision: profile.vision,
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
                .filter(|value| value == "draft-mtp" || value == "draft-simple")
                .unwrap_or_else(|| "disabled".to_string()),
        ),
        spec_draft_n_max: Some(profile.spec_draft_n_max.unwrap_or(2).clamp(1, 20)),
        spec_draft_model: non_empty(profile.spec_draft_model),
        repair_load: profile.repair_load,
        tool_transport: normalize_tool_transport_probe(profile.tool_transport),
        tool_transport_policy: normalize_tool_transport_policy_string(
            profile.tool_transport_policy,
        ),
        last_tool_probe_at: non_empty(profile.last_tool_probe_at),
        last_tool_probe_model_id: non_empty(profile.last_tool_probe_model_id),
        last_tool_probe_runtime_build: non_empty(profile.last_tool_probe_runtime_build),
        last_tool_probe_contract_version: profile.last_tool_probe_contract_version,
        role: non_empty(profile.role)
            .filter(|r| matches!(r.as_str(), "caveman" | "subagent" | "both")),
    }
}

fn normalize_tool_transport_probe(value: Option<String>) -> Option<String> {
    non_empty(value).filter(|value| {
        matches!(
            value.as_str(),
            "native" | "text-envelope" | "unsupported" | "unknown"
        )
    })
}

fn normalize_tool_transport_policy_string(value: Option<String>) -> Option<String> {
    non_empty(value).filter(|value| {
        matches!(
            value.as_str(),
            "native" | "text-envelope" | "native-or-envelope" | "unsupported" | "unknown"
        )
    })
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

fn migrations_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.config.join("migrations.json")
}

fn read_migrations(paths: &CodeDwellerPaths) -> Map<String, Value> {
    let path = migrations_path(paths);
    if !path.exists() {
        return Map::new();
    }
    fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| {
            if let Value::Object(m) = v {
                Some(m)
            } else {
                None
            }
        })
        .unwrap_or_default()
}

fn write_migrations(
    paths: &CodeDwellerPaths,
    migrations: &Map<String, Value>,
) -> CommandResult<()> {
    fs::create_dir_all(&paths.config)
        .map_err(|e| CommandError::ModelProfileFailed(format!("create config dir: {e}")))?;
    let body = serde_json::to_vec_pretty(migrations)
        .map_err(|e| CommandError::ModelProfileFailed(format!("serialize migrations: {e}")))?;
    fs::write(migrations_path(paths), &body)
        .map_err(|e| CommandError::ModelProfileFailed(format!("write migrations.json: {e}")))?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationV1Result {
    pub already_run: bool,
    pub profiles_updated: usize,
}

/// One-time migration: bump profiles that still carry the old defaults
/// (ctxSize=4096, parallel=2) to the new defaults (ctxSize=262144, parallel=4).
/// Guarded by a flag in migrations.json; safe to call on every startup.
#[tauri::command]
pub async fn migrate_profile_defaults_v1(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<MigrationV1Result> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let migrations = read_migrations(&paths);
        if migrations
            .get("profileDefaultsV1")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Ok(MigrationV1Result {
                already_run: true,
                profiles_updated: 0,
            });
        }

        let mut profiles = read_profiles(&paths)?;
        let mut updated = 0usize;
        for value in profiles.values_mut() {
            let obj = match value.as_object_mut() {
                Some(o) => o,
                None => continue,
            };
            // Only migrate the exact old defaults — don't clobber user-edited values.
            let ctx_is_old_default = obj
                .get("ctxSize")
                .and_then(Value::as_u64)
                .map(|v| v == 4096)
                .unwrap_or(true); // absent → was never set → also needs migration
            let parallel_is_old_default = obj
                .get("parallel")
                .and_then(Value::as_u64)
                .map(|v| v == 2)
                .unwrap_or(true);
            let mut changed = false;
            if ctx_is_old_default {
                obj.insert("ctxSize".to_string(), Value::from(262144u32));
                changed = true;
            }
            if parallel_is_old_default {
                obj.insert("parallel".to_string(), Value::from(4u32));
                changed = true;
            }
            if changed {
                updated += 1;
            }
        }
        if updated > 0 {
            write_profiles_atomic(&paths, &profiles)?;
        }

        let mut migrations = migrations;
        migrations.insert("profileDefaultsV1".to_string(), Value::from(true));
        write_migrations(&paths, &migrations)?;

        Ok(MigrationV1Result {
            already_run: false,
            profiles_updated: updated,
        })
    })
    .await
    .map_err(|e| CommandError::ModelProfileFailed(format!("migration task failed: {e}")))?
}

/// One-time migration: revert profiles that carry ctxSize=262144 (set by v1)
/// back to 4096, and revert generation-config.json temperature=1.0 back to 0.7.
/// Guarded by "profileDefaultsV2" flag in migrations.json.
#[tauri::command]
pub async fn migrate_profile_defaults_v2(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<MigrationV1Result> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut migrations = read_migrations(&paths);
        if migrations
            .get("profileDefaultsV2")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Ok(MigrationV1Result {
                already_run: true,
                profiles_updated: 0,
            });
        }

        // --- model profiles ---
        let mut profiles = read_profiles(&paths)?;
        let mut updated = 0usize;
        for value in profiles.values_mut() {
            let obj = match value.as_object_mut() {
                Some(o) => o,
                None => continue,
            };
            let ctx_is_v1_default = obj
                .get("ctxSize")
                .and_then(Value::as_u64)
                .map(|v| v == 262144)
                .unwrap_or(false);
            if ctx_is_v1_default {
                obj.insert("ctxSize".to_string(), Value::from(4096u32));
                updated += 1;
            }
        }
        if updated > 0 {
            write_profiles_atomic(&paths, &profiles)?;
        }

        // --- generation-config.json ---
        let gen_path = paths.config.join("generation-config.json");
        if gen_path.exists() {
            if let Ok(raw) = fs::read_to_string(&gen_path) {
                if let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(&raw) {
                    let temp_is_v1_default = obj
                        .get("temperature")
                        .and_then(Value::as_f64)
                        .map(|v| (v - 1.0_f64).abs() < 1e-9)
                        .unwrap_or(false);
                    if temp_is_v1_default {
                        obj.insert("temperature".to_string(), Value::from(0.7_f64));
                        if let Ok(body) = serde_json::to_vec_pretty(&Value::Object(obj)) {
                            let _ = fs::write(&gen_path, &body);
                        }
                    }
                }
            }
        }

        migrations.insert("profileDefaultsV2".to_string(), Value::from(true));
        write_migrations(&paths, &migrations)?;

        Ok(MigrationV1Result {
            already_run: false,
            profiles_updated: updated,
        })
    })
    .await
    .map_err(|e| CommandError::ModelProfileFailed(format!("migration v2 task failed: {e}")))?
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_profile_preserves_valid_tool_transport_fields() {
        let profile = normalize_profile(ModelProfile {
            tool_transport: Some("text-envelope".to_string()),
            tool_transport_policy: Some("native-or-envelope".to_string()),
            last_tool_probe_at: Some("2026-06-07T00:00:00Z".to_string()),
            last_tool_probe_model_id: Some("models/local.gguf".to_string()),
            last_tool_probe_runtime_build: Some("llama.cpp-test".to_string()),
            ..ModelProfile::default()
        });

        assert_eq!(profile.tool_transport.as_deref(), Some("text-envelope"));
        assert_eq!(
            profile.tool_transport_policy.as_deref(),
            Some("native-or-envelope")
        );
        assert_eq!(
            profile.last_tool_probe_model_id.as_deref(),
            Some("models/local.gguf")
        );
    }

    #[test]
    fn patch_tool_transport_probe_persists_and_round_trips() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("cd-probe-{nanos}"));
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        fs::create_dir_all(&paths.config).unwrap();

        patch_tool_transport_probe_sync(&paths, "models/local.gguf", "native", Some("llama-b1"), 2)
            .unwrap();

        let profile = load_model_profile_sync(&paths, "models/local.gguf").unwrap();
        assert_eq!(profile.tool_transport.as_deref(), Some("native"));
        assert_eq!(
            profile.last_tool_probe_model_id.as_deref(),
            Some("models/local.gguf")
        );
        assert_eq!(
            profile.last_tool_probe_runtime_build.as_deref(),
            Some("llama-b1")
        );
        assert_eq!(profile.last_tool_probe_contract_version, Some(2));
        assert!(profile.last_tool_probe_at.is_some());

        // A re-probe updates the cached fields in place.
        patch_tool_transport_probe_sync(
            &paths,
            "models/local.gguf",
            "text-envelope",
            Some("llama-b2"),
            3,
        )
        .unwrap();
        let updated = load_model_profile_sync(&paths, "models/local.gguf").unwrap();
        assert_eq!(updated.tool_transport.as_deref(), Some("text-envelope"));
        assert_eq!(
            updated.last_tool_probe_runtime_build.as_deref(),
            Some("llama-b2")
        );
        assert_eq!(updated.last_tool_probe_contract_version, Some(3));

        let _ = fs::remove_dir_all(&root);
    }
}
