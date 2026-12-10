use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    sidecar::{resolve_kv_settings, ModelProfile},
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::Mutex,
};
use tauri::{AppHandle, State};

const DEFAULT_CONTEXT_SIZE: u32 = 4096;
const DEFAULT_PARALLEL: u32 = 4;
const DEFAULT_FLASH_ATTENTION: bool = true;
const DEFAULT_CACHE_TYPE: &str = "f16";
const DEFAULT_BATCH_SIZE: u32 = 2048;
const DEFAULT_UBATCH_SIZE: u32 = 512;
const DEFAULT_MMAP: bool = false;
const DEFAULT_GPU_LAYERS_MODE: &str = "manual";
const DEFAULT_SPLIT_MODE: &str = "layer";
const DEFAULT_MAIN_GPU: u32 = 0;
const DEFAULT_FIT: bool = true;
const DEFAULT_CACHE_PROMPT: bool = true;
const DEFAULT_CACHE_REUSE: u32 = 0;
const DEFAULT_CACHE_RAM: i32 = 8192;
const DEFAULT_WARMUP: bool = false;
const DEFAULT_PERF: bool = false;

// A debounced profile save may race a sidecar's successful load completion.
// Serialize both writers so auto-seeding a missing profile can NEVER replace
// a just-edited explicit profile with launch-time defaults.
static MODEL_PROFILE_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalModelPrepickStatus {
    pub ready: bool,
    pub reason: Option<String>,
    pub context_max: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct HealthyInferenceLoadReceipt {
    profile: ModelProfile,
    context_max: u32,
    recorded_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effective_placement: Option<PlacementSeed>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    previous_placements: Vec<HistoricalPlacement>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlacementSeed {
    pub context: u32,
    pub tensor_split: Vec<f32>,
    pub mmap: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoricalPlacement {
    seed: PlacementSeed,
    kv_mode: crate::sidecar::KvCacheMode,
    cache_type_k: String,
    cache_type_v: String,
    parallel: u32,
}

impl HistoricalPlacement {
    fn from_load(profile: &ModelProfile, context: u32) -> Self {
        Self {
            seed: PlacementSeed {
                context,
                tensor_split: profile.tensor_split.clone().unwrap_or_default(),
                mmap: profile.mmap.unwrap_or(DEFAULT_MMAP),
            },
            kv_mode: profile.kv_mode,
            cache_type_k: profile.cache_type_k.clone().unwrap_or_else(|| DEFAULT_CACHE_TYPE.into()),
            cache_type_v: profile.cache_type_v.clone().unwrap_or_else(|| DEFAULT_CACHE_TYPE.into()),
            parallel: profile.parallel.or(profile.parallel_slots).unwrap_or(DEFAULT_PARALLEL),
        }
    }
}

impl HealthyInferenceLoadReceipt {
    fn placement(&self) -> HistoricalPlacement {
        let mut row = HistoricalPlacement::from_load(&self.profile, self.context_max);
        if let Some(effective) = &self.effective_placement { row.seed = effective.clone(); }
        row
    }
}

pub(crate) fn placement_seeds(
    paths: &CodeDwellerPaths, model_id: &str, current: &ModelProfile,
) -> CommandResult<Vec<PlacementSeed>> {
    let settings = HistoricalPlacement::from_load(current, 0);
    let mut seeds = Vec::new();
    let mut add = |row: HistoricalPlacement| {
        if row.kv_mode == settings.kv_mode && row.parallel == settings.parallel
            && row.cache_type_k.eq_ignore_ascii_case(&settings.cache_type_k)
            && row.cache_type_v.eq_ignore_ascii_case(&settings.cache_type_v)
            && row.seed.context > 0 && !seeds.contains(&row.seed) {
            seeds.push(row.seed);
        }
    };
    if let Some(receipt) = read_healthy_load_receipts(paths)?.remove(model_id) {
        add(receipt.placement());
        for row in receipt.previous_placements { add(row); }
    }
    if let Some(rows) = crate::sidecar::read_measured_placements(paths).remove(model_id) {
        for row in rows {
            if row.source == "measured-load" && row.model_id == model_id {
                if let Ok(context) = effective_inference_context_max(&row.profile) {
                    add(HistoricalPlacement::from_load(&row.profile, context));
                }
            }
        }
    }
    Ok(seeds)
}

fn healthy_load_receipts_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("local-model-healthy-loads.json")
}

fn read_healthy_load_receipts(
    paths: &CodeDwellerPaths,
) -> CommandResult<BTreeMap<String, HealthyInferenceLoadReceipt>> {
    let path = healthy_load_receipts_path(paths);
    if !path.exists() { return Ok(BTreeMap::new()); }
    let bytes = fs::read(&path).map_err(|error| CommandError::ModelProfileFailed(
        format!("read successful-load receipts: {error}"),
    ))?;
    serde_json::from_slice(&bytes).map_err(|error| CommandError::ModelProfileFailed(
        format!("parse successful-load receipts: {error}"),
    ))
}

/// Only fields affecting the actual inference process belong to readiness.
/// Probe results, last-probed time, model role and tool-transport policy are
/// not llama-server launch settings; changing them must not require a reload.
fn inference_launch_profile_value(profile: &ModelProfile) -> CommandResult<Value> {
    let normalized = normalize_profile(profile.clone());
    let context_max = effective_inference_context_max(&normalized)?;
    let fit_target = normalized.effective_fit_target();
    let mut value = serde_json::to_value(normalized).map_err(|error|
        CommandError::ModelProfileFailed(format!("serialize launch profile: {error}")))?;
    if let Value::Object(map) = &mut value {
        // For Reserved KV the UI stores a per-slot context, while the launch
        // profile may carry the expanded `--ctx-size` (slots × per-slot).
        // Compare the effective server allocation, not the raw slider value.
        map.insert("ctxSize".to_string(), json!(context_max));
        map.insert("fitTarget".to_string(), json!(fit_target));
        if map.get("contextMode").and_then(Value::as_str)!=Some("recommended")
            || !matches!(map.get("gpuLayersMode").and_then(Value::as_str),Some("adaptive" | "adaptive_ram")) {
            map.remove("recommendedMinContext");
        }
        if matches!(map.get("gpuLayersMode").and_then(Value::as_str),Some("adaptive" | "adaptive_ram")) {
            // Match the actual launch geometry, not inactive manual settings.
            map.insert("splitMode".into(), json!("layer"));
            map.insert("mainGpu".into(), json!(DEFAULT_MAIN_GPU));
        }
        for field in [
            "toolTransport", "toolTransportPolicy", "lastToolProbeAt",
            "lastToolProbeModelId", "lastToolProbeRuntimeBuild",
            "lastToolProbeContractVersion", "role",
        ] { map.remove(field); }
        // Repair mode is a temporary launch override. The normal disabled
        // forms (`None`/`Some(false)`) are equivalent, as they emit the same
        // launch flags; true is deliberately NOT equivalent to an ordinary
        // successful inference load.
        if map.get("repairLoad").is_some_and(Value::is_null)
            || map.get("repairLoad") == Some(&Value::Bool(false))
        { map.remove("repairLoad"); }
    }
    Ok(value)
}

fn effective_inference_context_max(profile: &ModelProfile) -> CommandResult<u32> {
    let kv = resolve_kv_settings(
        profile,
        profile.ctx_size.unwrap_or(DEFAULT_CONTEXT_SIZE),
        profile.parallel.or(profile.parallel_slots).unwrap_or(DEFAULT_PARALLEL),
    )?;
    if kv.total_context == 0 {
        return Err(CommandError::ModelProfileFailed("ctxSize must be greater than zero".into()));
    }
    Ok(kv.total_context)
}

fn matches_proven_load(current: &ModelProfile, successful: &ModelProfile) -> CommandResult<bool> {
    Ok(inference_launch_profile_value(current)? == inference_launch_profile_value(successful)?)
}

fn read_explicit_profile(
    profiles: &Map<String, Value>,
    model_id: &str,
) -> CommandResult<Option<ModelProfile>> {
    let Some(raw) = profiles.get(model_id) else { return Ok(None); };
    let object = raw.as_object().ok_or_else(|| CommandError::ModelProfileFailed(
        format!("invalid profile {model_id}: expected an object"),
    ))?;
    // Probe-only records can create an object with toolTransport but without
    // any saved launch settings. Do not mistake that for a configured local
    // model and silently fall back to the 4K/CPU defaults.
    if raw.get("ctxSize").is_none() && raw.get("ctx_size").is_none() {
        const PROBE_ONLY_FIELDS: &[&str] = &[
            "toolTransport", "toolTransportPolicy", "lastToolProbeAt",
            "lastToolProbeModelId", "lastToolProbeRuntimeBuild",
            "lastToolProbeContractVersion",
        ];
        return if object.keys().all(|key| PROBE_ONLY_FIELDS.contains(&key.as_str())) {
            Ok(None)
        } else {
            Err(CommandError::ModelProfileFailed(format!(
                "invalid profile {model_id}: explicit ctxSize is required",
            )))
        };
    }
    let profile: ModelProfile = serde_json::from_value(raw.clone()).map_err(|error|
        CommandError::ModelProfileFailed(format!("parse profile {model_id}: {error}")))?;
    if profile.ctx_size == Some(0) { return Err(CommandError::ModelProfileFailed(
        format!("invalid profile {model_id}: ctxSize must be greater than zero"),
    )); }
    validate_kv_profile(&profile)?;
    Ok(Some(normalize_profile(profile)))
}

/// This is intentionally read-only; selecting a model must never launch it,
/// nor promote the UI's auto-saved defaults into proof of compatibility.
pub(crate) fn local_model_prepick_status(
    paths: &CodeDwellerPaths,
    model_id: &str,
) -> CommandResult<LocalModelPrepickStatus> {
    validate_model_id(model_id)?;
    if crate::sidecar::resolve_model_file(paths, model_id).is_err() {
        return Ok(LocalModelPrepickStatus {
            ready: false, reason: Some("model_missing".to_string()), context_max: None,
        });
    }
    local_model_prepick_status_from_sources(
        model_id, &read_profiles(paths)?, &read_healthy_load_receipts(paths)?,
        &crate::sidecar::read_measured_placements(paths),
    )
}

fn local_model_prepick_status_from_sources(
    model_id: &str,
    profiles: &Map<String, Value>,
    receipts: &BTreeMap<String, HealthyInferenceLoadReceipt>,
    historical: &BTreeMap<String, Vec<crate::sidecar::MeasuredPlacement>>,
) -> CommandResult<LocalModelPrepickStatus> {
    let unavailable = |reason: &str, context_max: Option<u32>| LocalModelPrepickStatus {
        ready: false, reason: Some(reason.to_string()), context_max,
    };
    let profile = match read_explicit_profile(profiles, model_id) {
        Ok(Some(profile)) => profile,
        Ok(None) => return Ok(unavailable("profile_missing", None)),
        Err(_) => return Ok(unavailable("invalid_profile", None)),
    };
    let context_max = if profile.context_mode.as_deref()==Some("recommended") {
        receipts.get(model_id).filter(|r| matches_proven_load(&profile,&r.profile).unwrap_or(false)).map(|r|r.context_max)
            .or_else(||effective_inference_context_max(&profile).ok())
    } else {effective_inference_context_max(&profile).ok()};
    if context_max.is_none() { return Ok(unavailable("invalid_profile", None)); }

    // New receipts are written only after llama-server reports healthy.
    // Older measured-load records were also recorded only after successful
    // health readiness. Fit-print/preload rows are explicitly NOT proof.
    let mut successful_profiles = Vec::new();
    if let Some(receipt) = receipts.get(model_id) {
        if receipt.context_max > 0 { successful_profiles.push(&receipt.profile); }
    }
    if let Some(placements) = historical.get(model_id) {
        for placement in placements {
            if placement.source == "measured-load"
                && placement.context_size.is_some_and(|size| size > 0)
            { successful_profiles.push(&placement.profile); }
        }
    }
    if successful_profiles.is_empty() { return Ok(unavailable("never_loaded", context_max)); }
    for successful in successful_profiles {
        if matches_proven_load(&profile, successful)? {
            return Ok(LocalModelPrepickStatus { ready: true, reason: None, context_max });
        }
    }
    Ok(unavailable("profile_changed", context_max))
}

#[cfg(test)]
fn collect_prepick_model_ids(dir: &Path, root: &Path, ids: &mut BTreeSet<String>) -> CommandResult<()> {
    if !dir.exists() { return Ok(()); }
    for entry in fs::read_dir(dir).map_err(|error| CommandError::ModelProfileFailed(
        format!("scan local models: {error}"),
    ))? {
        let entry = entry.map_err(|error| CommandError::ModelProfileFailed(
            format!("scan local model entry: {error}"),
        ))?;
        let file_type = entry.file_type().map_err(|error| CommandError::ModelProfileFailed(
            format!("read local model type: {error}"),
        ))?;
        if file_type.is_dir() {
            collect_prepick_model_ids(&entry.path(), root, ids)?;
        } else if file_type.is_file() && entry.path().extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("gguf"))
        {
            if let Ok(relative) = entry.path().strip_prefix(root) {
                ids.insert(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    Ok(())
}

#[tauri::command]
pub fn get_local_model_prepick_statuses(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<BTreeMap<String, LocalModelPrepickStatus>> {
    let paths = paths.inner();
    let profiles = read_profiles(paths)?;
    let receipts = read_healthy_load_receipts(paths)?;
    let historical = crate::sidecar::read_measured_placements(paths);
    let mut ids = BTreeSet::new();
    ids.extend(crate::model_control::list_models(paths)?.into_iter().map(|model| model.id));
    ids.extend(profiles.keys().cloned());
    ids.extend(receipts.keys().cloned());
    let mut statuses = BTreeMap::new();
    for id in ids {
        if validate_model_id(&id).is_ok() {
            let status = if crate::sidecar::resolve_model_file(paths, &id).is_err() {
                LocalModelPrepickStatus {
                    ready: false, reason: Some("model_missing".to_string()), context_max: None,
                }
            } else {
                local_model_prepick_status_from_sources(&id, &profiles, &receipts, &historical)?
            };
            statuses.insert(id.clone(), status);
        }
    }
    Ok(statuses)
}

/// Called ONLY by a confirmed healthy inference load, never fit-print,
/// embedding, unsuccessful spawn/health polling or model selection. Preserve
/// an already edited explicit profile, even if it differs from the profile
/// used for this successful launch; the status then remains `profile_changed`.
pub(crate) fn record_healthy_inference_load(
    paths: &CodeDwellerPaths,
    model_id: &str,
    launched_profile: &ModelProfile,
    actual_context_max: u32,
    effective_placement: Option<PlacementSeed>,
) -> CommandResult<()> {
    validate_model_id(model_id)?;
    if actual_context_max == 0 || launched_profile.ctx_size == Some(0) {
        return Err(CommandError::ModelProfileFailed("healthy load has invalid zero ctxSize".into()));
    }
    let profile = normalize_profile(launched_profile.clone());
    validate_kv_profile(&profile)?;
    if profile.repair_load == Some(true) || profile.embedding_mode == Some(true) {
        return Ok(());
    }
    let _guard = MODEL_PROFILE_WRITE_LOCK.lock().map_err(|error|
        CommandError::ModelProfileFailed(format!("lock local model profiles: {error}")))?;
    let mut profiles = read_profiles(paths)?;
    if !profiles.contains_key(model_id) {
        profiles.insert(model_id.to_string(), serde_json::to_value(&profile).map_err(|error|
            CommandError::ModelProfileFailed(format!("serialize healthy profile: {error}")))?);
        write_profiles_atomic(paths, &profiles)?;
    } else if let Some(Value::Object(existing)) = profiles.get(model_id) {
        // The background tool-transport probe can seed a metadata-only object
        // before the first actual load. Fill its MISSING launch fields from
        // the proven profile without replacing any explicitly edited field.
        // If an edited profile has unusual partial settings, leave it alone:
        // it will correctly remain unavailable until configured and loaded.
        const PROBE_FIELDS: &[&str] = &[
            "toolTransport", "toolTransportPolicy", "lastToolProbeAt",
            "lastToolProbeModelId", "lastToolProbeRuntimeBuild",
            "lastToolProbeContractVersion",
        ];
        if existing.keys().all(|key| PROBE_FIELDS.contains(&key.as_str())) {
            let mut seeded = serde_json::to_value(&profile).map_err(|error|
                CommandError::ModelProfileFailed(format!("serialize healthy profile: {error}")))?;
            if let Value::Object(map) = &mut seeded {
                for (key, value) in existing { map.insert(key.clone(), value.clone()); }
            }
            profiles.insert(model_id.to_string(), seeded);
            write_profiles_atomic(paths, &profiles)?;
        }
    }
    let mut receipts = read_healthy_load_receipts(paths)?;
    let mut previous_placements = Vec::new();
    if let Some(previous) = receipts.remove(model_id) {
        let old = previous.placement();
        previous_placements = previous.previous_placements;
        if !previous_placements.contains(&old) { previous_placements.push(old); }
        let mut current = HistoricalPlacement::from_load(&profile, actual_context_max);
        if let Some(seed) = &effective_placement { current.seed = seed.clone(); }
        previous_placements.retain(|row| row != &current);
    }
    receipts.insert(model_id.to_string(), HealthyInferenceLoadReceipt {
        profile,
        context_max: actual_context_max,
        recorded_at: Local::now().to_rfc3339(),
        effective_placement,
        previous_placements,
    });
    fs::create_dir_all(&paths.config).map_err(|error|
        CommandError::ModelProfileFailed(format!("create successful-load config: {error}")))?;
    let destination = healthy_load_receipts_path(paths);
    let temp = paths.config.join(format!("local-model-healthy-loads.json.tmp-{}",
        Local::now().format("%Y%m%d%H%M%S%f")));
    let body = serde_json::to_vec_pretty(&receipts).map_err(|error|
        CommandError::ModelProfileFailed(format!("serialize successful-load receipts: {error}")))?;
    let mut file = File::create_new(&temp).map_err(|error|
        CommandError::ModelProfileFailed(format!("write successful-load receipt: {error}")))?;
    file.write_all(&body).and_then(|()| file.sync_all()).map_err(|error|
        CommandError::ModelProfileFailed(format!("sync successful-load receipt: {error}")))?;
    drop(file);
    replace_file_atomically(&temp, &destination).map_err(|error|
        CommandError::ModelProfileFailed(format!("commit successful-load receipt: {error}")))?;
    Ok(())
}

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
pub async fn load_model_profile(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    model_id: String,
) -> CommandResult<ModelProfile> {
    profile_for_launch(&app, paths.inner(), &model_id).await
}

pub(crate) async fn profile_for_launch(
    app: &AppHandle, paths: &CodeDwellerPaths, model_id: &str,
) -> CommandResult<ModelProfile> {
    let app = app.clone();
    let paths = paths.clone();
    let model_id = model_id.to_owned();
    // New profiles may need to verify the installed CUDA binaries. Never
    // perform that filesystem/cryptographic work on the native UI thread.
    run_profile_blocking(move || profile_for_launch_sync(&app, &paths, &model_id)).await
}

fn profile_for_launch_sync(
    app: &AppHandle, paths: &CodeDwellerPaths, model_id: &str,
) -> CommandResult<ModelProfile> {
    validate_model_id(model_id)?;
    let profiles = read_profiles(paths)?;
    if let Some(profile) = read_explicit_profile(&profiles, model_id)? { return Ok(profile); }
    let mut profile = profile_from_map(&profiles, model_id)?;
    // Default only for new compatible profiles. Never replace an existing
    // explicit Custom context or manual placement on upgrade.
    if crate::sidecar::recommended_profile_supported(app, paths, model_id) {
        profile.gpu_layers_mode=Some("adaptive".into());
        profile.context_mode=Some("recommended".into());
    }
    Ok(profile)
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
    profile_from_map(&read_profiles(paths)?, model_id)
}

fn profile_from_map(profiles: &Map<String, Value>, model_id: &str) -> CommandResult<ModelProfile> {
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
    let _guard = MODEL_PROFILE_WRITE_LOCK.lock().map_err(|error|
        CommandError::ModelProfileFailed(format!("lock local model profiles: {error}")))?;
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
    let _guard = MODEL_PROFILE_WRITE_LOCK.lock().map_err(|error|
        CommandError::ModelProfileFailed(format!("lock local model profiles: {error}")))?;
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
    let direct_ram = profile.gpu_layers_mode.as_deref() == Some("adaptive_ram");
    let direct_policy = direct_ram.then(||profile.effective_adaptive_ram_mode().to_owned());
    ModelProfile {
        n_gpu_layers: Some(profile.n_gpu_layers.unwrap_or(0)),
        gpu_layers_mode: Some(
            non_empty(profile.gpu_layers_mode)
                .filter(|value| matches!(value.as_str(), "manual" | "auto" | "adaptive" | "adaptive_ram" | "all"))
                .unwrap_or_else(|| DEFAULT_GPU_LAYERS_MODE.to_string()),
        ),
        adaptive_ram_offload: if direct_ram {Some(true)} else {profile.adaptive_ram_offload},
        adaptive_ram_mode: direct_policy.or_else(||non_empty(profile.adaptive_ram_mode).filter(|s|matches!(s.as_str(),"light"|"balanced"|"aggressive"|"off"))),
        pipeline_parallelism: profile.pipeline_parallelism,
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
        context_mode: non_empty(profile.context_mode).filter(|v|v=="recommended"),
        recommended_min_context: profile.recommended_min_context.filter(|n|*n>0),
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
        lookup_table_placement: non_empty(profile.lookup_table_placement).filter(|s|matches!(s.as_str(),"ram"|"ssd"|"hybrid")),
        lookup_cache_ram_mib: profile.lookup_cache_ram_mib,
        lookup_cache_gpu_mib: profile.lookup_cache_gpu_mib,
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
        fit_target: Some(profile.fit_target.unwrap_or(0)),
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
        n_cpu_moe: profile.n_cpu_moe.map(|v| v.min(4096)),
        moe_cache_mib: profile.moe_cache_mib.map(|v| v.min(65536)),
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

/// Catalog discovery uses these IDs only to preserve an already configured
/// alias when a storage redirect exposes the same file under multiple roots.
pub(crate) fn configured_model_ids(paths: &CodeDwellerPaths) -> std::collections::HashSet<String> {
    read_profiles(paths).map(|profiles| profiles.into_iter().map(|(id, _)| id).collect()).unwrap_or_default()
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
    crate::worker_filesystem::publish_synced_metadata(temp_path, target_path)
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
        assert_eq!(unified.fit_target, Some(0));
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
        let adaptive = normalize_profile(ModelProfile {
            gpu_layers_mode: Some("adaptive".into()),
            ..ModelProfile::default()
        });
        assert_eq!(adaptive.gpu_layers_mode.as_deref(), Some("adaptive"));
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
        assert_eq!(off.n_cpu_moe, None);
        assert_eq!(off.moe_cache_mib, None);
        assert_eq!(off.moe_cache_profile, None);
        assert_eq!(off.moe_cache_slots, None);
        assert!(!off.moe_cache_multi_gpu.unwrap_or(false));
        assert!(!off.sched_async_cpu.unwrap_or(false));

        let zero = normalize_profile(ModelProfile {
            n_cpu_moe: Some(0),
            moe_cache_mib: Some(0),
            moe_cache_profile: Some(" routing.csv ".to_string()),
            moe_cache_slots: Some(0),
            moe_cache_multi_gpu: Some(false),
            sched_async_cpu: Some(false),
            ..ModelProfile::default()
        });
        assert_eq!(zero.moe_cache_profile.as_deref(), Some("routing.csv"));
        assert_eq!(zero.n_cpu_moe, Some(0));
        assert_eq!(zero.moe_cache_mib, Some(0));
        assert_eq!(zero.moe_cache_slots, Some(0));
        let restored: ModelProfile = serde_json::from_value(serde_json::to_value(&zero).unwrap()).unwrap();
        assert_eq!(restored.moe_cache_slots, Some(0));
        assert_eq!(restored.moe_cache_multi_gpu, Some(false));
        assert_eq!(restored.sched_async_cpu, Some(false));

        let enabled = normalize_profile(ModelProfile {
            n_cpu_moe: Some(u32::MAX),
            moe_cache_mib: Some(u32::MAX),
            moe_cache_slots: Some(u32::MAX),
            moe_cache_multi_gpu: Some(true),
            sched_async_cpu: Some(true),
            ..ModelProfile::default()
        });
        assert_eq!(enabled.moe_cache_slots, Some(4096));
        assert_eq!(enabled.n_cpu_moe, Some(4096));
        assert_eq!(enabled.moe_cache_mib, Some(65536));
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

    fn setup_prepick_model(name: &str) -> (CodeDwellerPaths, std::path::PathBuf) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("cd-prepick-{name}-{nanos}"));
        let paths = CodeDwellerPaths::from_roots(root.clone(), "prepick-test".into(), root.clone());
        fs::create_dir_all(paths.models.join("local")).unwrap();
        fs::create_dir_all(&paths.config).unwrap();
        fs::write(paths.models.join("local/test.gguf"), b"small test model file").unwrap();
        (paths, root)
    }

    fn test_launch_profile(ctx_size: u32) -> ModelProfile {
        ModelProfile {
            ctx_size: Some(ctx_size),
            n_gpu_layers: Some(0), // CPU-only successes must count too.
            parallel: Some(1),
            ..ModelProfile::default()
        }
    }

    #[test]
    fn historical_manual_fit_targets_do_not_change_adaptive_execution_identity() {
        let mut legacy = test_launch_profile(4096);
        legacy.gpu_layers_mode = Some("adaptive".into());
        legacy.fit_target = Some(1024);
        let normalized = normalize_profile(legacy.clone());
        assert_eq!(normalized.fit_target, Some(1024));
        assert_eq!(normalized.effective_fit_target(), 0);
        let mut no_reserve = legacy.clone();
        no_reserve.fit_target = None;
        assert!(matches_proven_load(&legacy, &no_reserve).unwrap());
        legacy.gpu_layers_mode = Some("manual".into());
        assert_eq!(legacy.effective_fit_target(), 1024);
    }

    #[test]
    fn inactive_manual_split_modes_do_not_invalidate_adaptive_proven_loads() {
        let mut layer = test_launch_profile(143360);
        layer.gpu_layers_mode = Some("adaptive".into());
        layer.split_mode = Some("layer".into());
        for mode in ["none", "row", "tensor"] {
            let mut saved = layer.clone();
            saved.split_mode = Some(mode.into());
            saved.main_gpu = Some(1);
            assert!(matches_proven_load(&layer, &saved).unwrap());
            assert_eq!(normalize_profile(saved.clone()).split_mode.as_deref(), Some(mode));
            saved.gpu_layers_mode = Some("manual".into());
            assert!(!matches_proven_load(&layer, &saved).unwrap());
        }
    }

    fn save_raw_profile(paths: &CodeDwellerPaths, model_id: &str, raw: Value) {
        let mut profiles = read_profiles(paths).unwrap();
        profiles.insert(model_id.to_string(), raw);
        write_profiles_atomic(paths, &profiles).unwrap();
    }

    #[test]
    fn adaptive_seeds_preserve_older_healthy_context_across_new_loads() {
        let (paths, root) = setup_prepick_model("adaptive-seeds");
        let id = "local/test.gguf";
        let mut profile = test_launch_profile(143360);
        profile.tensor_split = Some(vec![0.6, 0.4]);
        profile.mmap = Some(false);
        profile.cache_type_k = Some("q8_0".into());
        profile.cache_type_v = Some("q8_0".into());
        profile.parallel = Some(4);
        // Files written before historical seeds existed have this shape.
        fs::write(healthy_load_receipts_path(&paths), serde_json::to_vec(&json!({
            (id): {"profile": &profile, "contextMax": 143360, "recordedAt": "2026-11-29"}
        })).unwrap()).unwrap();
        profile.ctx_size = Some(65536);
        record_healthy_inference_load(&paths, id, &profile, 65536, None).unwrap();
        record_healthy_inference_load(&paths, id, &profile, 65536, None).unwrap();
        let seeds = placement_seeds(&paths, id, &profile).unwrap();
        assert_eq!(seeds.len(), 2);
        assert_eq!(seeds[0].context, 65536);
        assert_eq!(seeds[1], PlacementSeed {
            context: 143360, tensor_split: vec![0.6, 0.4], mmap: false,
        });
        profile.parallel = Some(2);
        assert!(placement_seeds(&paths, id, &profile).unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prepick_missing_profile_does_not_default_to_a_4k_ready_model() {
        let (paths, root) = setup_prepick_model("missing-profile");
        let status = local_model_prepick_status(&paths, "local/test.gguf").unwrap();
        assert!(!status.ready);
        assert_eq!(status.reason.as_deref(), Some("profile_missing"));
        assert_eq!(status.context_max, None);
        let mut discovered = BTreeSet::new();
        collect_prepick_model_ids(&paths.models, &paths.models, &mut discovered).unwrap();
        assert!(discovered.contains("local/test.gguf"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prepick_saved_profile_without_successful_load_is_not_ready() {
        let (paths, root) = setup_prepick_model("saved-never-loaded");
        save_raw_profile(&paths, "local/test.gguf",
            serde_json::to_value(test_launch_profile(65536)).unwrap());
        let status = local_model_prepick_status(&paths, "local/test.gguf").unwrap();
        assert!(!status.ready);
        assert_eq!(status.reason.as_deref(), Some("never_loaded"));
        assert_eq!(status.context_max, Some(65536));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prepick_healthy_cpu_only_load_autosaves_exact_profile_and_survives_cold_restart() {
        let (paths, root) = setup_prepick_model("cold-restart");
        let launch = test_launch_profile(131072);
        assert_eq!(local_model_prepick_status(&paths, "local/test.gguf").unwrap().reason.as_deref(),
            Some("profile_missing"));
        // This is invoked exclusively at a successful /health boundary;
        // no measured GPU placement record is needed for CPU-only loads.
        record_healthy_inference_load(&paths, "local/test.gguf", &launch, 131072, None).unwrap();
        let stored = load_model_profile_sync(&paths, "local/test.gguf").unwrap();
        assert_eq!(stored.ctx_size, Some(131072));
        assert_eq!(stored.n_gpu_layers, Some(0));
        let cold = CodeDwellerPaths::from_roots(root.clone(), "new-process".into(), root.clone());
        let status = local_model_prepick_status(&cold, "local/test.gguf").unwrap();
        assert_eq!(status, LocalModelPrepickStatus {
            ready: true, reason: None, context_max: Some(131072),
        });
        assert!(crate::sidecar::read_measured_placements(&cold).is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prepick_profile_change_revokes_readiness_until_new_healthy_load() {
        let (paths, root) = setup_prepick_model("profile-change");
        let loaded = test_launch_profile(32768);
        record_healthy_inference_load(&paths, "local/test.gguf", &loaded, 32768, None).unwrap();
        let changed = test_launch_profile(65536);
        save_raw_profile(&paths, "local/test.gguf", serde_json::to_value(&changed).unwrap());
        let unavailable = local_model_prepick_status(&paths, "local/test.gguf").unwrap();
        assert!(!unavailable.ready);
        assert_eq!(unavailable.reason.as_deref(), Some("profile_changed"));
        assert_eq!(unavailable.context_max, Some(65536));
        record_healthy_inference_load(&paths, "local/test.gguf", &changed, 65536, None).unwrap();
        assert!(local_model_prepick_status(&paths, "local/test.gguf").unwrap().ready);

        // Probe metadata and role edits are not process/VRAM changes.
        let mut metadata = serde_json::to_value(&changed).unwrap();
        metadata["toolTransport"] = json!("native");
        metadata["role"] = json!("subagent");
        save_raw_profile(&paths, "local/test.gguf", metadata);
        assert!(local_model_prepick_status(&paths, "local/test.gguf").unwrap().ready);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prepick_reserved_kv_uses_effective_total_context_not_raw_ui_slider_value() {
        let (paths, root) = setup_prepick_model("reserved-kv-equivalence");
        let mut ui_saved = test_launch_profile(4096);
        ui_saved.kv_mode = crate::sidecar::KvCacheMode::Reserved;
        ui_saved.context_per_slot = Some(8192);
        ui_saved.parallel = Some(4);
        save_raw_profile(&paths, "local/test.gguf", serde_json::to_value(&ui_saved).unwrap());

        // `profileForLaunch` materializes total-context size (4×8192)
        // while the stored UI profile may retain its old slider ctxSize.
        let mut launched = ui_saved.clone();
        launched.ctx_size = Some(32768);
        record_healthy_inference_load(&paths, "local/test.gguf", &launched, 32768, None).unwrap();
        let status = local_model_prepick_status(&paths, "local/test.gguf").unwrap();
        assert_eq!(status, LocalModelPrepickStatus {
            ready: true, reason: None, context_max: Some(32768),
        });
        assert_eq!(load_model_profile_sync(&paths, "local/test.gguf").unwrap().ctx_size,
            Some(4096), "healthy proof must not replace UI's saved profile");

        let mut altered = ui_saved;
        altered.context_per_slot = Some(16384);
        save_raw_profile(&paths, "local/test.gguf", serde_json::to_value(&altered).unwrap());
        let changed = local_model_prepick_status(&paths, "local/test.gguf").unwrap();
        assert_eq!(changed.reason.as_deref(), Some("profile_changed"));
        assert_eq!(changed.context_max, Some(65536));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prepick_invalid_zero_context_and_probe_only_profile_fail_closed() {
        let (paths, root) = setup_prepick_model("invalid-context");
        save_raw_profile(&paths, "local/test.gguf", json!({"toolTransport":"native"}));
        assert_eq!(local_model_prepick_status(&paths, "local/test.gguf").unwrap().reason.as_deref(),
            Some("profile_missing"));
        record_healthy_inference_load(&paths, "local/test.gguf", &test_launch_profile(32768), 32768, None).unwrap();
        assert!(local_model_prepick_status(&paths, "local/test.gguf").unwrap().ready);
        assert_eq!(load_model_profile_sync(&paths, "local/test.gguf").unwrap().tool_transport.as_deref(), Some("native"));

        save_raw_profile(&paths, "local/test.gguf", json!({"ctxSize":0,"nGpuLayers":0}));
        let invalid = local_model_prepick_status(&paths, "local/test.gguf").unwrap();
        assert_eq!(invalid.reason.as_deref(), Some("invalid_profile"));
        assert!(!invalid.ready);
        assert_eq!(invalid.context_max, None);
        assert!(record_healthy_inference_load(&paths, "local/test.gguf", &test_launch_profile(0), 0, None).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prepick_success_receipt_never_overwrites_a_newer_edited_profile() {
        let (paths, root) = setup_prepick_model("edited-during-load");
        let edited = test_launch_profile(262144);
        save_raw_profile(&paths, "local/test.gguf", serde_json::to_value(&edited).unwrap());
        // A slower prior load just reached healthy after the user's save.
        record_healthy_inference_load(&paths, "local/test.gguf", &test_launch_profile(32768), 32768, None).unwrap();
        let stored = load_model_profile_sync(&paths, "local/test.gguf").unwrap();
        assert_eq!(stored.ctx_size, Some(262144));
        assert_eq!(local_model_prepick_status(&paths, "local/test.gguf").unwrap().reason.as_deref(),
            Some("profile_changed"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prepick_fit_print_is_not_proof_but_prior_measured_load_is() {
        let (paths, root) = setup_prepick_model("historic-placement");
        let profile = test_launch_profile(65536);
        save_raw_profile(&paths, "local/test.gguf", serde_json::to_value(&profile).unwrap());
        let mut placement = crate::sidecar::MeasuredPlacement {
            model_id: "local/test.gguf".to_string(),
            source: "fit-print-preload".to_string(),
            profile,
            runtime_signature: "test-runtime".to_string(),
            devices: vec![],
            measured_at: Local::now().to_rfc3339(),
            context_size: Some(65536),
            kv_per_token_mi_b: None,
        };
        fs::write(paths.config.join("vram-placements.json"),
            serde_json::to_vec(&json!({"local/test.gguf":[placement]})).unwrap()).unwrap();
        assert_eq!(local_model_prepick_status(&paths, "local/test.gguf").unwrap().reason.as_deref(),
            Some("never_loaded"));
        placement.source = "measured-load".to_string();
        fs::write(paths.config.join("vram-placements.json"),
            serde_json::to_vec(&json!({"local/test.gguf":[placement]})).unwrap()).unwrap();
        assert!(local_model_prepick_status(&paths, "local/test.gguf").unwrap().ready);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prepick_deleted_model_file_is_not_selectable_even_with_a_healthy_receipt() {
        let (paths, root) = setup_prepick_model("missing-weights");
        record_healthy_inference_load(&paths, "local/test.gguf", &test_launch_profile(32768), 32768, None).unwrap();
        fs::remove_file(paths.models.join("local/test.gguf")).unwrap();
        let status = local_model_prepick_status(&paths, "local/test.gguf").unwrap();
        assert!(!status.ready);
        assert_eq!(status.reason.as_deref(), Some("model_missing"));
        fs::remove_dir_all(root).unwrap();
    }
}
