use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    sidecar::{resolve_kv_settings, ModelProfile},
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
const DEFAULT_GPU_LAYERS_MODE: &str = "manual";
const DEFAULT_SPLIT_MODE: &str = "layer";
const DEFAULT_MAIN_GPU: u32 = 0;
const DEFAULT_FIT: bool = true;
const DEFAULT_FIT_TARGET: u32 = 1024;
const DEFAULT_CACHE_PROMPT: bool = true;
const DEFAULT_CACHE_REUSE: u32 = 0;
const DEFAULT_CACHE_RAM: i32 = 8192;
const DEFAULT_WARMUP: bool = false;
const DEFAULT_PERF: bool = false;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelProfileSaveResult {
    pub model_id: String,
    pub profile: ModelProfile,
    pub profile_path: String,
    pub snapshot_id: Option<String>,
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
    validate_kv_profile(&profile)?;
    let normalized = normalize_profile(profile);
    Ok(normalized)
}

pub(crate) fn save_model_profile_sync(
    _app: &AppHandle,
    paths: &CodeDwellerPaths,
    model_id: String,
    profile: ModelProfile,
) -> CommandResult<ModelProfileSaveResult> {
    validate_model_id(&model_id)?;
    validate_kv_profile(&profile)?;
    // Model profiles are a few hundred bytes of JSON, written atomically below.
    // This routine auto-persist path fires on every debounced UI mutation, so it
    // must NOT snapshot the entire data root — that was writing a full copy of
    // sessions/knowledge on every slider drag (see the sibling probe patch, which
    // deliberately avoids snapshotting for the same reason). Snapshots are
    // reserved for the genuinely destructive/meaningful triggers in snapshot.rs.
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
        snapshot_id: None,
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
        gpu_layers_mode: Some(
            non_empty(profile.gpu_layers_mode)
                .filter(|value| matches!(value.as_str(), "manual" | "auto" | "all"))
                .unwrap_or_else(|| DEFAULT_GPU_LAYERS_MODE.to_string()),
        ),
        tensor_split: profile
            .tensor_split
            .map(|values| {
                values
                    .into_iter()
                    .filter(|value| value.is_finite())
                    .collect::<Vec<_>>()
            })
            .filter(|values| !values.is_empty()),
        split_mode: Some(
            non_empty(profile.split_mode)
                .filter(|value| matches!(value.as_str(), "none" | "layer" | "row" | "tensor"))
                .unwrap_or_else(|| DEFAULT_SPLIT_MODE.to_string()),
        ),
        main_gpu: Some(profile.main_gpu.unwrap_or(DEFAULT_MAIN_GPU)),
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
        kv_mode: profile.kv_mode,
        context_per_slot: profile.context_per_slot,
        fit: Some(profile.fit.unwrap_or(DEFAULT_FIT)),
        fit_target: Some(profile.fit_target.unwrap_or(DEFAULT_FIT_TARGET)),
        cache_prompt: Some(profile.cache_prompt.unwrap_or(DEFAULT_CACHE_PROMPT)),
        cache_reuse: Some(profile.cache_reuse.unwrap_or(DEFAULT_CACHE_REUSE)),
        cache_ram: Some(profile.cache_ram.unwrap_or(DEFAULT_CACHE_RAM).max(-1)),
        warmup: Some(profile.warmup.unwrap_or(DEFAULT_WARMUP)),
        perf: Some(profile.perf.unwrap_or(DEFAULT_PERF)),
        // Several speculative types can run together, stored comma-separated.
        // This MUST use the same parser the launcher uses: when it enforced a
        // single value while the launcher accepted a list, picking a second
        // type normalized the whole field back to "disabled" on save and the
        // UI silently lost both selections.
        spec_type: Some({
            let types = crate::sidecar::parse_spec_types(profile.spec_type.as_deref());
            if types.is_empty() {
                "disabled".to_string()
            } else {
                types.join(",")
            }
        }),
        spec_draft_n_max: Some(profile.spec_draft_n_max.unwrap_or(2).clamp(1, 20)),
        spec_draft_model: non_empty(profile.spec_draft_model),
        // Left as None when unset so the launcher omits the flag and
        // llama.cpp's own default stands. Clamped, not defaulted: writing a
        // number here would freeze today's upstream default into every saved
        // profile and hide a future change to it.
        spec_ngram_mod_n_match: profile.spec_ngram_mod_n_match.map(|v| v.clamp(1, 4096)),
        spec_ngram_mod_n_min: profile.spec_ngram_mod_n_min.map(|v| v.clamp(1, 4096)),
        spec_ngram_mod_n_max: profile.spec_ngram_mod_n_max.map(|v| v.clamp(1, 4096)),
        moe_cache_profile: non_empty(profile.moe_cache_profile),
        moe_cache_slots: profile.moe_cache_slots.map(|v| v.min(4096)),
        moe_cache_multi_gpu: profile.moe_cache_multi_gpu,
        sched_async_cpu: profile.sched_async_cpu,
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

pub(crate) fn validate_kv_profile(profile: &ModelProfile) -> CommandResult<()> {
    resolve_kv_settings(
        profile,
        profile.ctx_size.unwrap_or(DEFAULT_CONTEXT_SIZE),
        profile
            .parallel
            .or(profile.parallel_slots)
            .unwrap_or(DEFAULT_PARALLEL),
    )
    .map(|_| ())
    .map_err(|error| {
        CommandError::ModelProfileFailed(format!("invalid {:?} KV profile: {error:?}", profile.kv_mode))
    })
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
    fn normalize_profile_defaults_to_unified_kv_and_preserves_reserved_settings() {
        let unified = normalize_profile(ModelProfile::default());
        assert_eq!(unified.kv_mode, crate::sidecar::KvCacheMode::Unified);
        assert_eq!(unified.context_per_slot, None);
        assert_eq!(unified.gpu_layers_mode.as_deref(), Some("manual"));
        assert_eq!(unified.split_mode.as_deref(), Some("layer"));
        assert_eq!(unified.fit_target, Some(1024));
        assert_eq!(unified.cache_ram, Some(8192));
        assert_eq!(unified.warmup, Some(false));

        let reserved = normalize_profile(ModelProfile {
            kv_mode: crate::sidecar::KvCacheMode::Reserved,
            parallel: Some(3),
            context_per_slot: Some(4096),
            ..ModelProfile::default()
        });
        assert_eq!(reserved.kv_mode, crate::sidecar::KvCacheMode::Reserved);
        assert_eq!(reserved.context_per_slot, Some(4096));
    }

    #[test]
    fn normalize_profile_rejects_unknown_optimization_modes() {
        let profile = normalize_profile(ModelProfile {
            gpu_layers_mode: Some("unsupported".to_string()),
            split_mode: Some("unsupported".to_string()),
            cache_ram: Some(-100),
            ..ModelProfile::default()
        });

        assert_eq!(profile.gpu_layers_mode.as_deref(), Some("manual"));
        assert_eq!(profile.split_mode.as_deref(), Some("layer"));
        assert_eq!(profile.cache_ram, Some(-1));
    }

    #[test]
    fn normalize_profile_preserves_combined_speculation() {
        // Regression: normalize_profile enforced a single spec type while the
        // launcher accepted a comma-separated list. Selecting a second type in
        // the UI produced "draft-mtp,draft-dflash", failed the single-value
        // check on save, and was rewritten to "disabled" -- so picking a second
        // option silently cleared the first as well.
        let profile = normalize_profile(ModelProfile {
            spec_type: Some("draft-mtp,draft-dflash".to_string()),
            ..ModelProfile::default()
        });
        assert_eq!(profile.spec_type.as_deref(), Some("draft-mtp,draft-dflash"));

        // unknown entries are dropped, known ones survive
        let mixed = normalize_profile(ModelProfile {
            spec_type: Some("draft-mtp,draft-bogus".to_string()),
            ..ModelProfile::default()
        });
        assert_eq!(mixed.spec_type.as_deref(), Some("draft-mtp"));

        // ngram-mod survives normalization, and its window stays None when the
        // user never set it so the launcher leaves llama.cpp's default alone.
        let ngram = normalize_profile(ModelProfile {
            spec_type: Some("ngram-mod".to_string()),
            ..ModelProfile::default()
        });
        assert_eq!(ngram.spec_type.as_deref(), Some("ngram-mod"));
        assert_eq!(ngram.spec_ngram_mod_n_match, None);
        assert_eq!(ngram.spec_ngram_mod_n_min, None);
        assert_eq!(ngram.spec_ngram_mod_n_max, None);

        let tuned = normalize_profile(ModelProfile {
            spec_type: Some("ngram-mod".to_string()),
            spec_ngram_mod_n_match: Some(0),
            spec_ngram_mod_n_min: Some(48),
            ..ModelProfile::default()
        });
        assert_eq!(tuned.spec_ngram_mod_n_match, Some(1));
        assert_eq!(tuned.spec_ngram_mod_n_min, Some(48));

        // an all-unknown value still normalizes to disabled
        let bogus = normalize_profile(ModelProfile {
            spec_type: Some("draft-bogus".to_string()),
            ..ModelProfile::default()
        });
        assert_eq!(bogus.spec_type.as_deref(), Some("disabled"));
    }

    #[test]
    fn normalize_profile_preserves_dflash_speculation() {
        let profile = normalize_profile(ModelProfile {
            spec_type: Some("draft-dflash".to_string()),
            spec_draft_model: Some("models/dflash-kquant.gguf".to_string()),
            ..ModelProfile::default()
        });

        assert_eq!(profile.spec_type.as_deref(), Some("draft-dflash"));
        assert_eq!(
            profile.spec_draft_model.as_deref(),
            Some("models/dflash-kquant.gguf")
        );
    }

    #[test]
    fn normalize_profile_preserves_dspark_speculation() {
        let profile = normalize_profile(ModelProfile {
            spec_type: Some("draft-dspark".to_string()),
            spec_draft_model: Some("models/dspark-qwen3-block7.gguf".to_string()),
            ..ModelProfile::default()
        });

        assert_eq!(profile.spec_type.as_deref(), Some("draft-dspark"));
        assert_eq!(
            profile.spec_draft_model.as_deref(),
            Some("models/dspark-qwen3-block7.gguf")
        );
    }

    #[test]
    fn optional_expert_features_preserve_off_and_round_trip() {
        let off = normalize_profile(ModelProfile::default());
        assert_eq!(off.moe_cache_profile, None);
        assert_eq!(off.moe_cache_slots, None);
        assert!(!off.moe_cache_multi_gpu.unwrap_or(false));
        assert!(!off.sched_async_cpu.unwrap_or(false));

        let zero = normalize_profile(ModelProfile {
            moe_cache_profile: Some(" routing.csv ".to_string()),
            moe_cache_slots: Some(0),
            moe_cache_multi_gpu: Some(false),
            sched_async_cpu: Some(false),
            ..ModelProfile::default()
        });
        assert_eq!(zero.moe_cache_profile.as_deref(), Some("routing.csv"));
        assert_eq!(zero.moe_cache_slots, Some(0));
        let restored: ModelProfile = serde_json::from_value(serde_json::to_value(&zero).unwrap()).unwrap();
        assert_eq!(restored.moe_cache_slots, Some(0));
        assert_eq!(restored.moe_cache_multi_gpu, Some(false));
        assert_eq!(restored.sched_async_cpu, Some(false));

        let enabled = normalize_profile(ModelProfile {
            moe_cache_slots: Some(u32::MAX),
            moe_cache_multi_gpu: Some(true),
            sched_async_cpu: Some(true),
            ..ModelProfile::default()
        });
        assert_eq!(enabled.moe_cache_slots, Some(4096));
        assert_eq!(enabled.moe_cache_multi_gpu, Some(true));
        assert_eq!(enabled.sched_async_cpu, Some(true));
    }

    #[test]
    fn reject_invalid_reserved_kv_profile_values() {
        let zero_slot_context = ModelProfile {
            kv_mode: crate::sidecar::KvCacheMode::Reserved,
            parallel: Some(2),
            context_per_slot: Some(0),
            ..ModelProfile::default()
        };
        assert!(validate_kv_profile(&zero_slot_context).is_err());

        let overflow = ModelProfile {
            kv_mode: crate::sidecar::KvCacheMode::Reserved,
            parallel: Some(u32::MAX),
            context_per_slot: Some(2),
            ..ModelProfile::default()
        };
        assert!(validate_kv_profile(&overflow).is_err());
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
