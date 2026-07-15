use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    runtime_lanes::{self, RuntimeLaneState},
    sidecar::{self, EmbeddingSidecarState, LlamaSidecarState, MeasuredPlacement, SidecarStatus},
};
use base64::{engine::general_purpose, Engine as _};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Write,
    path::{Component, Path},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant, SystemTime},
};
use tauri::{AppHandle, Emitter, Manager, State};

/// Browser-style User-Agent. HuggingFace / its CDN edge rejects or throttles
/// requests with a missing or default User-Agent, which made the Explorer look
/// "not connected" (live search silently fell back to the curated list).
const HF_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const BUNDLED_RECOMMENDED_MODELS: &str = include_str!("../resources/recommended-models.json");

const DOWNLOAD_PROGRESS_EVENT: &str = "model-download:progress";

fn hf_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(HF_USER_AGENT)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelLibraryEntry {
    pub id: String,
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub size_mb: f64,
    pub last_modified: String,
    pub quant: String,
    pub family: String,
    pub is_mmproj: bool,
    pub is_embedding_candidate: bool,
    pub layer_count: u32,
    pub context_length: u32,
    pub metadata_available: bool,
    pub embedding_length: Option<u32>,
    pub head_count: Option<u32>,
    pub head_count_kv: Option<serde_json::Value>,
    pub n_kv_heads: Option<f64>,
    pub n_attention_layers: Option<u32>,
    pub key_length: Option<u32>,
    pub value_length: Option<u32>,
    pub key_length_swa: Option<u32>,
    pub value_length_swa: Option<u32>,
    pub sliding_window_pattern: Option<Vec<bool>>,
    pub metadata_unavailable_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelGpuInfo {
    pub index: u32,
    pub name: String,
    pub vram_total_mb: u64,
    pub vram_used_mb: u64,
    pub vram_free_mb: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelHardwareSummary {
    pub gpus: Vec<ModelGpuInfo>,
    pub total_vram_mb: u64,
    pub nvidia_smi_status: String,
    pub cuda_version: Option<String>,
    pub ffmpeg_available: bool,
    pub ffmpeg_path: Option<String>,
    pub runtime_lane: String,
    pub recommended_parallel: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HuggingFaceExplorerResult {
    pub id: String,
    pub name: String,
    pub family: String,
    pub provider: String,
    pub hf_org: String,
    pub hf_repo: String,
    pub filename: String,
    pub description: String,
    pub quantization: String,
    pub size_bytes: u64,
    pub required_vram_gb: f64,
    pub context_window: u32,
    pub vision: bool,
    pub tools: bool,
    pub reasoning: bool,
    pub fits_detected_vram: bool,
    pub source: String,
    /// Curated quantization options (recommended models only); empty for live
    /// HuggingFace search results, which expose their files via list-gguf-files.
    pub quantizations: Vec<ExplorerQuant>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplorerQuant {
    pub name: String,
    pub vram_gb: f64,
    pub recommended: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplorerGgufFile {
    pub path: String,
    pub name: String,
    pub size_bytes: u64,
    pub quantization: String,
}

#[derive(Debug, Clone, Deserialize)]
struct RecommendedModelRaw {
    id: String,
    name: String,
    family: String,
    provider: String,
    hf_org: String,
    hf_repo: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    capabilities: RecommendedCapsRaw,
    #[serde(default)]
    context_window: u32,
    #[serde(default)]
    quantizations: Vec<RecommendedQuantRaw>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RecommendedCapsRaw {
    #[serde(default)]
    vision: bool,
    #[serde(default)]
    tools: bool,
    #[serde(default)]
    reasoning: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct RecommendedQuantRaw {
    name: String,
    #[serde(default)]
    vram_gb: f64,
    #[serde(default)]
    recommended: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDownloadProgress {
    pub download_id: String,
    pub status: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub percent: f64,
    #[serde(default)]
    pub eta_seconds: Option<u64>,
    pub model_id: Option<String>,
    pub file_path: Option<String>,
    pub error: Option<String>,
    pub model_name: String,
    pub filename: String,
    #[serde(default)]
    pub quantization: Option<String>,
    #[serde(default)]
    pub hf_repo: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDownloadRequest {
    pub download_id: String,
    pub hf_repo: String,
    pub model_name: String,
    #[serde(default)]
    pub quantization: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone)]
struct HuggingFaceGgufFile {
    path: String,
    name: String,
    size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelControlState {
    pub data_root: String,
    pub models: Vec<ModelLibraryEntry>,
    pub embedding_models: Vec<ModelLibraryEntry>,
    pub mmproj_models: Vec<ModelLibraryEntry>,
    pub hardware: ModelHardwareSummary,
    pub runtime: RuntimeLaneState,
    pub inference_status: SidecarStatus,
    pub embedding_status: SidecarStatus,
    pub measured_placements: BTreeMap<String, Vec<MeasuredPlacement>>,
    pub explorer_results: Vec<HuggingFaceExplorerResult>,
    pub downloads: Vec<ModelDownloadProgress>,
    pub timestamp: String,
}

static LIVE_VRAM_CACHE: OnceLock<Mutex<Vec<(u32, f64, f64)>>> = OnceLock::new();

fn get_live_vram_cache() -> &'static Mutex<Vec<(u32, f64, f64)>> {
    LIVE_VRAM_CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

#[tauri::command]
pub fn model_control_get_state(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    embedding: State<'_, EmbeddingSidecarState>,
    poll_nvidia: Option<bool>,
) -> CommandResult<ModelControlState> {
    model_control_state(
        &app,
        paths.inner(),
        sidecar.inner(),
        embedding.inner().inner(),
        poll_nvidia.unwrap_or(true),
    )
}

#[tauri::command]
pub async fn model_control_search_huggingface(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    query: String,
    fit_vram_only: bool,
) -> CommandResult<Vec<HuggingFaceExplorerResult>> {
    let runtime = runtime_lanes::detection_hardware_summary(&app, paths.inner())?;
    let hardware = hardware_from_runtime(&runtime);
    let results = search_huggingface_or_curated(&query, fit_vram_only, &hardware).await?;
    write_json(
        &paths.cache.join("model-control-explorer-state.json"),
        &serde_json::json!({
            "query": query,
            "fitVramOnly": fit_vram_only,
            "resultCount": results.len(),
            "results": results,
            "timestamp": now(),
        }),
    )?;
    Ok(results)
}

#[tauri::command]
pub async fn model_control_list_gguf_files(
    hf_repo: String,
) -> CommandResult<Vec<ExplorerGgufFile>> {
    let client = hf_client();
    let files = get_huggingface_gguf_files(&client, &hf_repo).await?;
    Ok(files
        .into_iter()
        .map(|file| ExplorerGgufFile {
            quantization: infer_quant(&file.name),
            path: file.path,
            name: file.name,
            size_bytes: file.size_bytes,
        })
        .collect())
}

#[tauri::command]
pub async fn model_control_get_logo(
    paths: State<'_, CodeDwellerPaths>,
    org: String,
    provider: Option<String>,
    family: Option<String>,
) -> CommandResult<Option<String>> {
    let paths = paths.inner().clone();
    Ok(fetch_provider_logo(&paths, &org, provider.as_deref(), family.as_deref()).await)
}

/// Permanently delete a local GGUF model file (and optionally its associated
/// mmproj projector file). Ported from the Electron `modelsDelete` handler.
/// Refuses while the model is loaded so the sidecar never loses its file
/// out from under it; the frontend unloads first.
#[tauri::command]
pub fn model_control_delete_model(
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    model_id: String,
    delete_mmproj: Option<bool>,
    mmproj_id: Option<String>,
) -> CommandResult<Vec<String>> {
    let paths = paths.inner();
    let status = crate::sidecar::sidecar_status_snapshot(sidecar.inner());
    if status.loaded && status.model_id == model_id {
        return Err(CommandError::ModelControlFailed(
            "Model is currently loaded — unload it before deleting.".to_string(),
        ));
    }
    let mut deleted = Vec::new();
    delete_local_model_file(paths, &model_id, &mut deleted)?;
    if delete_mmproj.unwrap_or(false) {
        if let Some(mmproj) = mmproj_id.as_deref().filter(|id| !id.trim().is_empty()) {
            delete_local_model_file(paths, mmproj, &mut deleted)?;
        }
    }
    Ok(deleted)
}

fn delete_local_model_file(
    paths: &CodeDwellerPaths,
    model_id: &str,
    deleted: &mut Vec<String>,
) -> CommandResult<()> {
    let target = paths.models.join(model_id);
    if !crate::path_safety::contains(&paths.models, &target) {
        return Err(CommandError::ModelControlFailed(format!(
            "refusing to delete outside the models directory: {model_id}"
        )));
    }
    if !target.is_file() {
        return Err(CommandError::ModelControlFailed(format!(
            "model file not found: {model_id}"
        )));
    }
    fs::remove_file(&target)
        .map_err(|error| CommandError::ModelControlFailed(format!("delete {model_id}: {error}")))?;
    deleted.push(model_id.to_string());
    Ok(())
}

#[tauri::command]
pub async fn model_download_start(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    manager: State<'_, ModelDownloadManager>,
    request: ModelDownloadRequest,
) -> CommandResult<ModelDownloadProgress> {
    let paths = paths.inner().clone();
    let job = manager.insert(request.clone());
    let initial = ModelDownloadProgress::resolving(&request);
    write_active_download(&paths, &initial);
    let task_app = app.clone();
    tauri::async_runtime::spawn(async move {
        run_download_job(task_app, paths, job).await;
    });
    Ok(initial)
}

#[tauri::command]
pub fn model_download_pause(
    manager: State<'_, ModelDownloadManager>,
    download_id: String,
) -> CommandResult<()> {
    if let Some(job) = manager.handle(&download_id) {
        job.pause.store(true, Ordering::SeqCst);
    }
    Ok(())
}

#[tauri::command]
pub async fn model_download_resume(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    manager: State<'_, ModelDownloadManager>,
    download_id: String,
) -> CommandResult<()> {
    let paths = paths.inner().clone();
    if let Some(job) = manager.handle(&download_id) {
        job.pause.store(false, Ordering::SeqCst);
        job.cancel.store(false, Ordering::SeqCst);
        let task_app = app.clone();
        tauri::async_runtime::spawn(async move {
            run_download_job(task_app, paths, job).await;
        });
    }
    Ok(())
}

#[tauri::command]
pub fn model_download_cancel(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    manager: State<'_, ModelDownloadManager>,
    download_id: String,
) -> CommandResult<()> {
    if let Some(job) = manager.handle(&download_id) {
        job.cancel.store(true, Ordering::SeqCst);
        // If no streaming loop is active (e.g. a paused download), clean up here.
        if !job.active.load(Ordering::SeqCst) {
            cancel_cleanup(&app, paths.inner(), manager.inner(), &job);
        }
    }
    Ok(())
}

fn model_control_state(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    embedding: &LlamaSidecarState,
    poll_nvidia: bool,
) -> CommandResult<ModelControlState> {
    let mut models = list_models(paths)?;
    let inference_status = sidecar::sidecar_status_snapshot(sidecar);
    let embedding_status = sidecar::sidecar_status_snapshot(embedding);
    for model in &mut models {
        model.is_embedding_candidate = !model.is_mmproj;
    }
    let embedding_models = models
        .iter()
        .filter(|model| model.is_embedding_candidate)
        .cloned()
        .collect::<Vec<_>>();
    let mmproj_models = models
        .iter()
        .filter(|model| model.is_mmproj)
        .cloned()
        .collect::<Vec<_>>();
    let runtime = runtime_lanes::detection_hardware_summary(app, paths)?;
    let mut hardware = hardware_from_runtime(&runtime);
    // The runtime detection above is cached for 60s, so its VRAM-used figure is
    // stale right after a load/unload. Overlay a fresh nvidia-smi reading so the
    // allocator baseline reflects what the GPU actually holds right now.
    apply_live_vram_usage(&mut hardware, poll_nvidia);
    Ok(ModelControlState {
        data_root: paths.data_root.to_string_lossy().to_string(),
        explorer_results: explorer_results("", false, &hardware),
        downloads: read_downloads(paths),
        models,
        embedding_models,
        mmproj_models,
        hardware,
        runtime,
        inference_status,
        embedding_status,
        measured_placements: sidecar::read_measured_placements(paths),
        timestamp: now(),
    })
}

fn list_models(paths: &CodeDwellerPaths) -> CommandResult<Vec<ModelLibraryEntry>> {
    let mut entries = Vec::new();
    collect_models(paths, &paths.models, &mut entries)?;
    entries.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(entries)
}

fn collect_models(
    paths: &CodeDwellerPaths,
    dir: &Path,
    entries: &mut Vec<ModelLibraryEntry>,
) -> CommandResult<()> {
    for entry in fs::read_dir(dir)
        .map_err(|error| CommandError::ModelControlFailed(format!("read models dir: {error}")))?
    {
        let entry = entry.map_err(|error| {
            CommandError::ModelControlFailed(format!("read models entry: {error}"))
        })?;
        let file_type = entry.file_type().map_err(|error| {
            CommandError::ModelControlFailed(format!("read model file type: {error}"))
        })?;
        let path = entry.path();
        if file_type.is_dir() {
            collect_models(paths, &path, entries)?;
            continue;
        }
        if !file_type.is_file()
            || !path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
        {
            continue;
        }
        let metadata = entry.metadata().map_err(|error| {
            CommandError::ModelControlFailed(format!("read model metadata: {error}"))
        })?;
        let id = relative_model_id(paths, &path)?;
        let name = path
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or(id.as_str())
            .to_string();
        let lower = id.to_ascii_lowercase();
        let is_mmproj = lower.contains("mmproj") || lower.contains("mm-proj");
        let size_bytes = metadata.len();
        // Prefer real GGUF header metadata over filename guesses; fall back to
        // inference only when the header can't be read (mmproj files and the
        // occasional non-standard GGUF).
        let gguf = crate::gguf::read_model_info(&path);
        let context_length = gguf
            .as_ref()
            .and_then(|info| info.context_length)
            .unwrap_or_else(|| infer_context_length(&id));
        let layer_count = gguf
            .as_ref()
            .and_then(|info| info.block_count)
            .unwrap_or_else(|| infer_layer_count(&id));

        let metadata_unavailable_reason = if gguf.is_none() {
            Some("Metadata Unavailable: GGUF header parse failed or file is corrupted.".to_string())
        } else {
            None
        };

        let (
            embedding_length,
            head_count,
            head_count_kv,
            n_kv_heads,
            n_attention_layers,
            key_length,
            value_length,
            key_length_swa,
            value_length_swa,
            sliding_window_pattern,
        ) = if let Some(ref info) = gguf {
            (
                info.embedding_length,
                info.head_count,
                info.head_count_kv.clone(),
                info.n_kv_heads,
                info.n_attention_layers,
                info.key_length,
                info.value_length,
                info.key_length_swa,
                info.value_length_swa,
                info.sliding_window_pattern.clone(),
            )
        } else {
            (None, None, None, None, None, None, None, None, None, None)
        };

        entries.push(ModelLibraryEntry {
            id: id.clone(),
            name,
            path: path.to_string_lossy().to_string(),
            size_bytes,
            size_mb: (size_bytes as f64) / 1_048_576.0,
            last_modified: metadata
                .modified()
                .ok()
                .map(format_system_time)
                .unwrap_or_else(now),
            quant: infer_quant(&id),
            family: infer_family(&id),
            is_mmproj,
            is_embedding_candidate: !is_mmproj,
            layer_count,
            context_length,
            metadata_available: gguf.is_some(),
            embedding_length,
            head_count,
            head_count_kv,
            n_kv_heads,
            n_attention_layers,
            key_length,
            value_length,
            key_length_swa,
            value_length_swa,
            sliding_window_pattern,
            metadata_unavailable_reason,
        });
    }
    Ok(())
}

fn relative_model_id(paths: &CodeDwellerPaths, path: &Path) -> CommandResult<String> {
    let relative = path.strip_prefix(&paths.models).map_err(|error| {
        CommandError::ModelControlFailed(format!("strip model prefix {}: {error}", path.display()))
    })?;
    Ok(relative.to_string_lossy().replace('\\', "/"))
}

fn infer_quant(id: &str) -> String {
    let upper = id.to_ascii_uppercase();
    for token in upper.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_') {
        if token.starts_with('Q') || token.starts_with("IQ") || token.contains("MXFP") {
            return token.to_string();
        }
    }
    "GGUF".to_string()
}

fn infer_family(id: &str) -> String {
    let stem = Path::new(id)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(id);
    stem.split(['-', '_', '.'])
        .find(|part| !part.is_empty())
        .unwrap_or("local")
        .to_string()
}

fn infer_layer_count(id: &str) -> u32 {
    let lower = id.to_ascii_lowercase();
    if lower.contains("120b") || lower.contains("235b") {
        80
    } else if lower.contains("70b") {
        80
    } else if lower.contains("32b") || lower.contains("30b") {
        64
    } else if lower.contains("14b") || lower.contains("13b") {
        40
    } else if lower.contains("8b") || lower.contains("7b") {
        32
    } else {
        48
    }
}

fn infer_context_length(id: &str) -> u32 {
    let lower = id.to_ascii_lowercase();
    if lower.contains("262k") || lower.contains("262144") {
        262_144
    } else if lower.contains("128k") || lower.contains("128000") {
        128_000
    } else {
        131_072
    }
}

fn hardware_from_runtime(runtime: &RuntimeLaneState) -> ModelHardwareSummary {
    let gpus = runtime
        .detection
        .gpus
        .iter()
        .map(|gpu| ModelGpuInfo {
            index: gpu.index,
            name: gpu.name.clone(),
            vram_total_mb: gpu.vram_total_mb,
            vram_used_mb: gpu.vram_used_mb,
            vram_free_mb: gpu.vram_free_mb,
        })
        .collect::<Vec<_>>();
    ModelHardwareSummary {
        total_vram_mb: gpus.iter().map(|gpu| gpu.vram_total_mb).sum(),
        gpus,
        nvidia_smi_status: runtime.detection.nvidia_smi_status.clone(),
        cuda_version: runtime.detection.cuda_version.clone(),
        ffmpeg_available: runtime.detection.ffmpeg_available,
        ffmpeg_path: runtime.detection.ffmpeg_path.clone(),
        runtime_lane: runtime.resolved.lane.as_str().to_string(),
        recommended_parallel: runtime.recommended_parallel,
    }
}

fn apply_live_vram_usage(hardware: &mut ModelHardwareSummary, poll_nvidia: bool) {
    let cache = get_live_vram_cache();
    let mut cache_guard = cache.lock().unwrap();

    let live = if poll_nvidia || cache_guard.is_empty() {
        let fresh = sidecar::current_vram_usage();
        if !fresh.is_empty() {
            *cache_guard = fresh.clone();
        }
        fresh
    } else {
        cache_guard.clone()
    };

    if live.is_empty() {
        return;
    }
    for gpu in &mut hardware.gpus {
        if let Some((_, used_mib, total_mib)) =
            live.iter().find(|(index, _, _)| *index == gpu.index)
        {
            gpu.vram_used_mb = used_mib.round().max(0.0) as u64;
            if *total_mib > 0.0 {
                gpu.vram_total_mb = total_mib.round() as u64;
            }
            gpu.vram_free_mb = gpu.vram_total_mb.saturating_sub(gpu.vram_used_mb);
        }
    }
    hardware.total_vram_mb = hardware.gpus.iter().map(|gpu| gpu.vram_total_mb).sum();
}

fn explorer_results(
    query: &str,
    fit_vram_only: bool,
    hardware: &ModelHardwareSummary,
) -> Vec<HuggingFaceExplorerResult> {
    let total_vram_gb = (hardware.total_vram_mb as f64) / 1024.0;
    let query = query.trim().to_ascii_lowercase();
    curated_explorer_results(total_vram_gb)
        .into_iter()
        .filter(|model| {
            query.is_empty()
                || model.name.to_ascii_lowercase().contains(&query)
                || model.hf_repo.to_ascii_lowercase().contains(&query)
                || model.family.to_ascii_lowercase().contains(&query)
        })
        .filter(|model| !fit_vram_only || hardware.total_vram_mb == 0 || model.fits_detected_vram)
        .collect()
}

async fn search_huggingface_or_curated(
    query: &str,
    fit_vram_only: bool,
    hardware: &ModelHardwareSummary,
) -> CommandResult<Vec<HuggingFaceExplorerResult>> {
    if query.trim().is_empty() {
        return Ok(explorer_results(query, fit_vram_only, hardware));
    }
    match search_huggingface_api(query, fit_vram_only, hardware).await {
        Ok(results) if !results.is_empty() => Ok(results),
        _ => Ok(explorer_results(query, fit_vram_only, hardware)),
    }
}

async fn search_huggingface_api(
    query: &str,
    fit_vram_only: bool,
    hardware: &ModelHardwareSummary,
) -> CommandResult<Vec<HuggingFaceExplorerResult>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let client = hf_client();
    let response = client
        .get("https://huggingface.co/api/models")
        .query(&[
            ("search", query),
            ("filter", "gguf"),
            ("sort", "downloads"),
            ("direction", "-1"),
            ("limit", "20"),
        ])
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|error| {
            CommandError::ModelControlFailed(format!("search HuggingFace: {error}"))
        })?;
    if !response.status().is_success() {
        return Err(CommandError::ModelControlFailed(format!(
            "search HuggingFace: HTTP {}",
            response.status()
        )));
    }
    let body = response.json::<Value>().await.map_err(|error| {
        CommandError::ModelControlFailed(format!("parse HuggingFace search: {error}"))
    })?;
    let models = body.as_array().cloned().unwrap_or_default();
    let mut results = Vec::new();
    // Build each card straight from the search metadata and resolve its GGUF
    // file list lazily when the user expands it (see model_control_list_gguf_files).
    // The Electron build does the same, which is why it surfaces ~20 results
    // immediately; the previous Tauri path fetched every repo's file list up
    // front (sequential, 10s timeout each) and dropped any that didn't resolve,
    // capping the list at 8 and hiding most matches.
    for model in models.into_iter().take(20) {
        let Some(repo) = hf_model_repo(&model) else {
            continue;
        };
        if safe_hf_repo(&repo).is_err() {
            continue;
        }
        let result = hf_result_from_search_metadata(&repo, &model, hardware);
        // Size is unknown until the file list loads, so VRAM fit is an estimate
        // from the repo name; only filter when the user explicitly asked.
        if !fit_vram_only || hardware.total_vram_mb == 0 || result.fits_detected_vram {
            results.push(result);
        }
        if results.len() >= 20 {
            break;
        }
    }
    Ok(results)
}

fn hf_model_repo(value: &Value) -> Option<String> {
    ["id", "modelId"]
        .iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|repo| !repo.is_empty())
        .map(str::to_string)
}

async fn get_huggingface_gguf_files(
    client: &reqwest::Client,
    repo: &str,
) -> CommandResult<Vec<HuggingFaceGgufFile>> {
    let repo = safe_hf_repo(repo)?;
    let info_response = client
        .get(format!("https://huggingface.co/api/models/{repo}"))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|error| {
            CommandError::ModelControlFailed(format!("read HuggingFace model info: {error}"))
        })?;
    if !info_response.status().is_success() {
        return Err(CommandError::ModelControlFailed(format!(
            "read HuggingFace model info: HTTP {}",
            info_response.status()
        )));
    }
    let info = info_response.json::<Value>().await.map_err(|error| {
        CommandError::ModelControlFailed(format!("parse HuggingFace model info: {error}"))
    })?;
    let mut files = info
        .get("siblings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|sibling| {
            let path = sibling.get("rfilename").and_then(Value::as_str)?;
            gguf_file_from_parts(path, sibling_size_bytes(sibling))
        })
        .collect::<Vec<_>>();

    if files.is_empty() || files.iter().any(|file| file.size_bytes == 0) {
        let tree_files = get_huggingface_tree_gguf_files(client, &repo)
            .await
            .unwrap_or_default();
        if files.is_empty() {
            files = tree_files;
        } else {
            for file in &mut files {
                if file.size_bytes == 0 {
                    if let Some(tree_file) = tree_files
                        .iter()
                        .find(|candidate| candidate.path == file.path)
                    {
                        file.size_bytes = tree_file.size_bytes;
                    }
                }
            }
        }
    }
    files.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(files)
}

async fn get_huggingface_tree_gguf_files(
    client: &reqwest::Client,
    repo: &str,
) -> CommandResult<Vec<HuggingFaceGgufFile>> {
    let response = client
        .get(format!(
            "https://huggingface.co/api/models/{repo}/tree/main"
        ))
        .query(&[("recursive", "true")])
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|error| {
            CommandError::ModelControlFailed(format!("read HuggingFace model tree: {error}"))
        })?;
    if !response.status().is_success() {
        return Ok(Vec::new());
    }
    let body = response.json::<Value>().await.map_err(|error| {
        CommandError::ModelControlFailed(format!("parse HuggingFace model tree: {error}"))
    })?;
    Ok(body
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("file"))
        .filter_map(|item| {
            let path = item.get("path").and_then(Value::as_str)?;
            gguf_file_from_parts(path, sibling_size_bytes(item))
        })
        .collect())
}

fn gguf_file_from_parts(path: &str, size_bytes: u64) -> Option<HuggingFaceGgufFile> {
    if !path.to_ascii_lowercase().ends_with(".gguf") {
        return None;
    }
    Some(HuggingFaceGgufFile {
        path: path.to_string(),
        name: posix_basename(path),
        size_bytes,
    })
}

fn sibling_size_bytes(value: &Value) -> u64 {
    value
        .get("size")
        .and_then(Value::as_u64)
        .or_else(|| {
            value
                .get("lfs")
                .and_then(|lfs| lfs.get("size"))
                .and_then(Value::as_u64)
        })
        .unwrap_or(0)
}

fn pick_preferred_gguf_file(files: &[HuggingFaceGgufFile]) -> Option<&HuggingFaceGgufFile> {
    files
        .iter()
        .filter(|file| {
            let lower = file.name.to_ascii_lowercase();
            !lower.contains("mmproj") && !lower.contains("mm-proj")
        })
        .min_by_key(|file| preferred_gguf_score(&file.name))
        .or_else(|| files.first())
}

fn preferred_gguf_score(name: &str) -> u8 {
    let lower = name.to_ascii_lowercase();
    if lower.contains("q4_k_m") {
        0
    } else if lower.contains("q5_k_m") {
        1
    } else if lower.contains("q8_0") {
        2
    } else if lower.contains("q4") {
        3
    } else {
        4
    }
}

fn hf_result_from_search_metadata(
    repo: &str,
    model: &Value,
    hardware: &ModelHardwareSummary,
) -> HuggingFaceExplorerResult {
    let provider = repo.split('/').next().unwrap_or("HuggingFace").to_string();
    let name = repo
        .rsplit('/')
        .next()
        .unwrap_or(repo)
        .trim_end_matches("-GGUF")
        .replace(['-', '_'], " ");
    let family = infer_family(repo);
    // No resolved file yet — estimate VRAM from the repo name's parameter count.
    let required_vram_gb = required_vram_gb(0, repo);
    let total_vram_gb = (hardware.total_vram_mb as f64) / 1024.0;
    let downloads = model.get("downloads").and_then(Value::as_u64).unwrap_or(0);
    let tags = model
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|tag| tag.to_ascii_lowercase())
        .collect::<Vec<_>>();
    let lower_repo = repo.to_ascii_lowercase();
    HuggingFaceExplorerResult {
        id: stable_hf_id(repo, "gguf"),
        name,
        family,
        provider: provider.clone(),
        hf_org: provider,
        hf_repo: repo.to_string(),
        filename: String::new(),
        description: if downloads > 0 {
            format!("Live HuggingFace GGUF result · {downloads} downloads")
        } else {
            "Live HuggingFace GGUF result".to_string()
        },
        quantization: "GGUF".to_string(),
        size_bytes: 0,
        required_vram_gb,
        context_window: infer_context_length(repo),
        vision: tags.iter().any(|tag| tag.contains("vision"))
            || lower_repo.contains("llava")
            || lower_repo.contains("vl"),
        tools: lower_repo.contains("coder")
            || lower_repo.contains("tool")
            || lower_repo.contains("function"),
        reasoning: lower_repo.contains("qwen3")
            || lower_repo.contains("deepseek")
            || lower_repo.contains("reasoning"),
        fits_detected_vram: total_vram_gb <= 0.0 || required_vram_gb <= total_vram_gb,
        source: "search".to_string(),
        quantizations: Vec::new(),
    }
}

fn required_vram_gb(size_bytes: u64, filename: &str) -> f64 {
    if size_bytes > 0 {
        return ((size_bytes as f64) / 1_000_000_000.0 + 1.5).max(2.0);
    }
    let lower = filename.to_ascii_lowercase();
    if lower.contains("70b") {
        42.0
    } else if lower.contains("30b") || lower.contains("32b") {
        18.0
    } else if lower.contains("14b") || lower.contains("13b") {
        10.0
    } else if lower.contains("8b") || lower.contains("7b") {
        6.0
    } else {
        4.0
    }
}

fn stable_hf_id(repo: &str, filename: &str) -> String {
    format!("{repo}-{filename}")
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn posix_basename(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

fn load_recommended_models_raw() -> Vec<RecommendedModelRaw> {
    serde_json::from_str::<Vec<RecommendedModelRaw>>(BUNDLED_RECOMMENDED_MODELS).unwrap_or_default()
}

fn recommended_result(raw: &RecommendedModelRaw, total_vram_gb: f64) -> HuggingFaceExplorerResult {
    // Prefer the curated "recommended" quant, else the first listed quant.
    let chosen = raw
        .quantizations
        .iter()
        .find(|quant| quant.recommended)
        .or_else(|| raw.quantizations.first());
    let required_vram_gb = chosen.map(|quant| quant.vram_gb).unwrap_or(0.0);
    let quantization = chosen
        .map(|quant| quant.name.clone())
        .unwrap_or_else(|| "Q4_K_M".to_string());
    HuggingFaceExplorerResult {
        id: raw.id.clone(),
        name: raw.name.clone(),
        family: raw.family.clone(),
        provider: raw.provider.clone(),
        hf_org: raw.hf_org.clone(),
        hf_repo: raw.hf_repo.clone(),
        // The concrete GGUF filename is resolved from the repo's file list at
        // download time (quant names don't map 1:1 to filenames across repos).
        filename: String::new(),
        description: raw.description.clone(),
        quantization,
        size_bytes: 0,
        required_vram_gb,
        context_window: raw.context_window,
        vision: raw.capabilities.vision,
        tools: raw.capabilities.tools,
        reasoning: raw.capabilities.reasoning,
        fits_detected_vram: total_vram_gb <= 0.0 || required_vram_gb <= total_vram_gb,
        source: "recommended".to_string(),
        quantizations: raw
            .quantizations
            .iter()
            .map(|quant| ExplorerQuant {
                name: quant.name.clone(),
                vram_gb: quant.vram_gb,
                recommended: quant.recommended,
            })
            .collect(),
    }
}

fn curated_explorer_results(total_vram_gb: f64) -> Vec<HuggingFaceExplorerResult> {
    load_recommended_models_raw()
        .iter()
        .map(|raw| recommended_result(raw, total_vram_gb))
        .collect()
}

/// Background download job registry. Each entry is a streaming HuggingFace
/// download that can be paused (keeps its `.part`), resumed (HTTP Range), or
/// cancelled (drops its `.part`). Progress streams to the renderer via the
/// `model-download:progress` event. Mirrors the Electron modelDownloadManager.
#[derive(Default)]
pub struct ModelDownloadManager {
    jobs: Mutex<HashMap<String, Arc<DownloadJob>>>,
}

struct DownloadJob {
    request: ModelDownloadRequest,
    cancel: AtomicBool,
    pause: AtomicBool,
    active: AtomicBool,
}

enum DownloadOutcome {
    Completed,
    Paused,
    Cancelled,
}

impl ModelDownloadManager {
    fn insert(&self, request: ModelDownloadRequest) -> Arc<DownloadJob> {
        let id = request.download_id.clone();
        let job = Arc::new(DownloadJob {
            request,
            cancel: AtomicBool::new(false),
            pause: AtomicBool::new(false),
            active: AtomicBool::new(false),
        });
        if let Ok(mut jobs) = self.jobs.lock() {
            jobs.insert(id, job.clone());
        }
        job
    }

    fn handle(&self, id: &str) -> Option<Arc<DownloadJob>> {
        self.jobs.lock().ok()?.get(id).cloned()
    }

    fn remove(&self, id: &str) {
        if let Ok(mut jobs) = self.jobs.lock() {
            jobs.remove(id);
        }
    }
}

impl ModelDownloadProgress {
    fn resolving(request: &ModelDownloadRequest) -> Self {
        ModelDownloadProgress {
            download_id: request.download_id.clone(),
            status: "resolving".to_string(),
            downloaded_bytes: 0,
            total_bytes: request.size_bytes.unwrap_or(0),
            percent: 0.0,
            eta_seconds: None,
            model_id: None,
            file_path: None,
            error: None,
            model_name: request.model_name.clone(),
            filename: request.filename.clone().unwrap_or_default(),
            quantization: request.quantization.clone(),
            hf_repo: Some(request.hf_repo.clone()),
        }
    }
}

fn download_progress(
    request: &ModelDownloadRequest,
    filename: &str,
    quant_fallback: &str,
    downloaded: u64,
    total: u64,
) -> ModelDownloadProgress {
    let percent = if total > 0 {
        ((downloaded as f64 / total as f64) * 100.0).min(100.0)
    } else {
        0.0
    };
    ModelDownloadProgress {
        download_id: request.download_id.clone(),
        status: "downloading".to_string(),
        downloaded_bytes: downloaded,
        total_bytes: total,
        percent,
        eta_seconds: None,
        model_id: None,
        file_path: None,
        error: None,
        model_name: request.model_name.clone(),
        filename: filename.to_string(),
        quantization: request
            .quantization
            .clone()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| Some(quant_fallback.to_string())),
        hf_repo: Some(request.hf_repo.clone()),
    }
}

fn emit_download_progress(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    progress: &ModelDownloadProgress,
) {
    write_active_download(paths, progress);
    let _ = app.emit(DOWNLOAD_PROGRESS_EVENT, progress);
}

fn write_active_download(paths: &CodeDwellerPaths, progress: &ModelDownloadProgress) {
    let mut list = read_downloads(paths);
    list.retain(|item| item.download_id != progress.download_id);
    if !matches!(progress.status.as_str(), "complete" | "cancelled") {
        list.push(progress.clone());
    }
    let _ = write_downloads(paths, &list);
}

fn readable_download_error(error: &CommandError, model_name: &str) -> String {
    let detail = format!("{error:?}");
    let trimmed = detail.split(['\n', '\r']).next().unwrap_or("").trim();
    if trimmed.is_empty() {
        format!("Download failed for {model_name}.")
    } else {
        format!("Download failed for {model_name}: {trimmed}")
    }
}

async fn resolve_download_file(
    client: &reqwest::Client,
    repo: &str,
    request: &ModelDownloadRequest,
) -> CommandResult<HuggingFaceGgufFile> {
    if let Some(filename) = request
        .filename
        .as_ref()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        return Ok(HuggingFaceGgufFile {
            path: filename.to_string(),
            name: posix_basename(filename),
            size_bytes: request.size_bytes.unwrap_or(0),
        });
    }
    let files = get_huggingface_gguf_files(client, repo).await?;
    if files.is_empty() {
        return Err(CommandError::ModelControlFailed(
            "No GGUF file found for this model.".to_string(),
        ));
    }
    if let Some(quant) = request.quantization.as_ref() {
        let needle = quant.to_ascii_lowercase();
        if let Some(found) = files
            .iter()
            .find(|file| file.name.to_ascii_lowercase().contains(&needle))
        {
            return Ok(found.clone());
        }
    }
    pick_preferred_gguf_file(&files).cloned().ok_or_else(|| {
        CommandError::ModelControlFailed("No GGUF file found for this model.".to_string())
    })
}

fn cancel_cleanup(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    manager: &ModelDownloadManager,
    job: &DownloadJob,
) {
    if let Some(filename) = job.request.filename.as_deref() {
        if let Ok(filename) = safe_filename(filename) {
            let part = paths.models.join(format!("{filename}.part"));
            let _ = fs::remove_file(part);
        }
    }
    let mut progress = ModelDownloadProgress::resolving(&job.request);
    progress.status = "cancelled".to_string();
    emit_download_progress(app, paths, &progress);
    manager.remove(&job.request.download_id);
}

async fn run_download_job(app: AppHandle, paths: CodeDwellerPaths, job: Arc<DownloadJob>) {
    job.active.store(true, Ordering::SeqCst);
    let outcome = stream_download(&app, &paths, &job).await;
    job.active.store(false, Ordering::SeqCst);
    let manager = app.state::<ModelDownloadManager>();
    match outcome {
        Ok(DownloadOutcome::Completed) | Ok(DownloadOutcome::Cancelled) => {
            manager.remove(&job.request.download_id);
        }
        Ok(DownloadOutcome::Paused) => {}
        Err(error) => {
            let mut progress = ModelDownloadProgress::resolving(&job.request);
            progress.status = "error".to_string();
            progress.error = Some(readable_download_error(&error, &job.request.model_name));
            emit_download_progress(&app, &paths, &progress);
            manager.remove(&job.request.download_id);
        }
    }
}

async fn stream_download(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    job: &DownloadJob,
) -> CommandResult<DownloadOutcome> {
    let request = &job.request;
    let repo = safe_hf_repo(&request.hf_repo)?;
    fs::create_dir_all(&paths.models)
        .map_err(|error| CommandError::ModelControlFailed(format!("create models dir: {error}")))?;

    emit_download_progress(app, paths, &ModelDownloadProgress::resolving(request));

    let client = hf_client();
    let file = resolve_download_file(&client, &repo, request).await?;
    let filename = safe_filename(&file.path)?;
    let quant_fallback = infer_quant(&file.name);
    let target = paths.models.join(&filename);
    let part = paths.models.join(format!("{filename}.part"));

    let mut downloaded = fs::metadata(&part).map(|meta| meta.len()).unwrap_or(0);
    let url = hf_resolve_url(&repo, &file.path)?;
    let mut builder = client.get(&url);
    if downloaded > 0 {
        builder = builder.header("Range", format!("bytes={downloaded}-"));
    }
    let mut response = builder
        .send()
        .await
        .map_err(|error| CommandError::ModelControlFailed(format!("download {url}: {error}")))?;
    let status = response.status();
    if !status.is_success() && status.as_u16() != 206 {
        return Err(CommandError::ModelControlFailed(format!(
            "download {url}: HTTP {status}"
        )));
    }
    let content_length = response.content_length().unwrap_or(0);
    let resume = status.as_u16() == 206 && downloaded > 0;
    if !resume {
        downloaded = 0;
    }
    let total_bytes = if resume {
        downloaded + content_length
    } else {
        request
            .size_bytes
            .filter(|value| *value > 0)
            .or(Some(file.size_bytes))
            .filter(|value| *value > 0)
            .unwrap_or(content_length)
    };

    let mut out = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(resume)
        .truncate(!resume)
        .open(&part)
        .map_err(|error| {
            CommandError::ModelControlFailed(format!("write {}: {error}", part.display()))
        })?;

    let started = Instant::now();
    let resume_base = downloaded;
    let mut last_emit = Instant::now();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| CommandError::ModelControlFailed(format!("read download body: {error}")))?
    {
        if job.cancel.load(Ordering::SeqCst) {
            drop(out);
            let _ = fs::remove_file(&part);
            let mut progress =
                download_progress(request, &filename, &quant_fallback, 0, total_bytes);
            progress.status = "cancelled".to_string();
            progress.percent = 0.0;
            emit_download_progress(app, paths, &progress);
            return Ok(DownloadOutcome::Cancelled);
        }
        if job.pause.load(Ordering::SeqCst) {
            let _ = out.flush();
            drop(out);
            let mut progress =
                download_progress(request, &filename, &quant_fallback, downloaded, total_bytes);
            progress.status = "paused".to_string();
            emit_download_progress(app, paths, &progress);
            return Ok(DownloadOutcome::Paused);
        }
        out.write_all(&chunk).map_err(|error| {
            CommandError::ModelControlFailed(format!("write {}: {error}", part.display()))
        })?;
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if last_emit.elapsed() >= Duration::from_millis(200) {
            last_emit = Instant::now();
            let mut progress =
                download_progress(request, &filename, &quant_fallback, downloaded, total_bytes);
            let elapsed = started.elapsed().as_secs_f64().max(0.001);
            let speed = (downloaded.saturating_sub(resume_base) as f64) / elapsed;
            let remaining = total_bytes.saturating_sub(downloaded);
            progress.eta_seconds = if speed > 0.0 && remaining > 0 {
                Some((remaining as f64 / speed) as u64)
            } else {
                None
            };
            emit_download_progress(app, paths, &progress);
        }
    }
    drop(out);

    if job.cancel.load(Ordering::SeqCst) {
        let _ = fs::remove_file(&part);
        let mut progress = download_progress(request, &filename, &quant_fallback, 0, total_bytes);
        progress.status = "cancelled".to_string();
        progress.percent = 0.0;
        emit_download_progress(app, paths, &progress);
        return Ok(DownloadOutcome::Cancelled);
    }

    fs::rename(&part, &target).map_err(|error| {
        CommandError::ModelControlFailed(format!("commit {}: {error}", target.display()))
    })?;
    let final_total = if total_bytes > 0 {
        total_bytes
    } else {
        downloaded
    };
    let mut progress =
        download_progress(request, &filename, &quant_fallback, downloaded, final_total);
    progress.status = "complete".to_string();
    progress.percent = 100.0;
    progress.eta_seconds = Some(0);
    progress.model_id = Some(filename.clone());
    progress.file_path = Some(target.to_string_lossy().to_string());
    emit_download_progress(app, paths, &progress);
    Ok(DownloadOutcome::Completed)
}

// ---------------------------------------------------------------------------
// Provider / family logos — fetched from the lobehub icon CDN (with a
// HuggingFace org-avatar fallback) and cached on disk as PNG, returned to the
// renderer as a data: URL. Ported from the Electron modelDownloadManager.
// ---------------------------------------------------------------------------

// Brand logos bundled with the app so provider / family icons resolve offline
// and instantly, instead of depending on a live CDN round-trip that silently
// fell back to letter placeholders when the network or disk cache was cold.
// Mirrors the curated CDN map in `provider_logo_url` one-for-one.
fn bundled_provider_logo(name: &str) -> Option<&'static [u8]> {
    match name.to_ascii_lowercase().as_str() {
        "nvidia" | "nemotron" => Some(include_bytes!("../resources/logos/nvidia-color.png")),
        "alibaba" | "qwen" => Some(include_bytes!("../resources/logos/qwen-color.png")),
        "google deepmind" | "google" | "gemma" => {
            Some(include_bytes!("../resources/logos/gemma-color.png"))
        }
        "zhipu ai" => Some(include_bytes!("../resources/logos/zhipu-color.png")),
        "glm" => Some(include_bytes!("../resources/logos/zai.png")),
        "liquid ai" | "liquidai" => Some(include_bytes!("../resources/logos/liquid.png")),
        "anthropic" | "claude" => Some(include_bytes!("../resources/logos/claude-color.png")),
        // The ChatGPT Subscription card reuses the OpenAI logo.
        "openai" | "chatgpt" => Some(include_bytes!("../resources/logos/openai.png")),
        "googleai" => Some(include_bytes!("../resources/logos/google-color.png")),
        "openrouter" => Some(include_bytes!("../resources/logos/openrouter.png")),
        // The Grok Subscription card uses the xAI/Grok logo.
        "xai" | "grok" => Some(include_bytes!("../resources/logos/grok.png")),
        _ => None,
    }
}

fn data_url_from_bytes(bytes: &[u8]) -> Option<String> {
    let mime = detect_image_mime(bytes)?;
    Some(format!(
        "data:{mime};base64,{}",
        general_purpose::STANDARD.encode(bytes)
    ))
}

fn provider_logo_url(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "nvidia" | "nemotron" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/nvidia-color.png")
        }
        "alibaba" | "qwen" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/qwen-color.png")
        }
        "google deepmind" | "google" | "gemma" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/gemma-color.png")
        }
        "zhipu ai" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/zhipu-color.png")
        }
        "glm" => Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/zai.png"),
        "liquid ai" | "liquidai" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/liquid.png")
        }
        "anthropic" | "claude" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/claude-color.png")
        }
        "openai" => Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/openai.png"),
        "googleai" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/google-color.png")
        }
        "openrouter" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/openrouter.png")
        }
        "xai" | "grok" => Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/grok.png"),
        _ => None,
    }
}

fn sanitize_logo_key(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a] {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes[..3] == [0xff, 0xd8, 0xff] {
        return Some("image/jpeg");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    let prefix = String::from_utf8_lossy(&bytes[..bytes.len().min(256)])
        .trim_start()
        .to_ascii_lowercase();
    if prefix.starts_with("<svg") || prefix.starts_with("<?xml") {
        return Some("image/svg+xml");
    }
    None
}

fn read_logo_data_url(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let mime = detect_image_mime(&bytes)?;
    Some(format!(
        "data:{mime};base64,{}",
        general_purpose::STANDARD.encode(&bytes)
    ))
}

async fn fetch_and_cache_logo(
    client: &reqwest::Client,
    url: &str,
    logo_path: &Path,
) -> Option<String> {
    let response = client
        .get(url)
        .header(
            "Accept",
            "image/avif,image/webp,image/png,image/jpeg,image/svg+xml,image/*",
        )
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !content_type.starts_with("image/") {
        return None;
    }
    let bytes = response.bytes().await.ok()?;
    if bytes.is_empty() {
        return None;
    }
    fs::write(logo_path, &bytes).ok()?;
    read_logo_data_url(logo_path)
}

async fn fetch_provider_logo(
    paths: &CodeDwellerPaths,
    org: &str,
    provider: Option<&str>,
    family: Option<&str>,
) -> Option<String> {
    let key_source = [family, provider, Some(org)]
        .into_iter()
        .flatten()
        .map(|part| part.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("-");
    let key = sanitize_logo_key(&format!("v1-{key_source}"));
    let dir = paths.cache.join("logos");
    let logo_path = dir.join(format!("{key}.png"));
    if logo_path.exists() {
        if let Some(data_url) = read_logo_data_url(&logo_path) {
            return Some(data_url);
        }
    }
    let _ = fs::create_dir_all(&dir);

    // Prefer a bundled brand logo (offline, instant) before any network fetch.
    for candidate in [family, provider, Some(org)].into_iter().flatten() {
        if let Some(bytes) = bundled_provider_logo(candidate) {
            let _ = fs::write(&logo_path, bytes);
            if let Some(data_url) = data_url_from_bytes(bytes) {
                return Some(data_url);
            }
        }
    }

    let curated = [
        family.and_then(provider_logo_url),
        provider.and_then(provider_logo_url),
        provider_logo_url(org),
    ]
    .into_iter()
    .flatten()
    .map(str::to_string)
    .collect::<Vec<_>>();

    let is_provider_card = family
        .map(|value| value.eq_ignore_ascii_case("provider"))
        .unwrap_or(false);
    let encoded_org = percent_encode_path_segment(org);
    let avatar = format!("https://huggingface.co/{encoded_org}/avatar");

    let mut urls = Vec::new();
    if is_provider_card {
        urls.extend(curated);
        urls.push(avatar);
    } else {
        urls.push(avatar);
        urls.extend(curated);
    }

    let client = hf_client();
    for url in urls {
        if let Some(data_url) = fetch_and_cache_logo(&client, &url, &logo_path).await {
            return Some(data_url);
        }
    }
    None
}

fn read_downloads(paths: &CodeDwellerPaths) -> Vec<ModelDownloadProgress> {
    fs::read_to_string(paths.cache.join("model-control-downloads.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<ModelDownloadProgress>>(&raw).ok())
        .unwrap_or_default()
}

fn write_downloads(
    paths: &CodeDwellerPaths,
    downloads: &[ModelDownloadProgress],
) -> CommandResult<()> {
    fs::create_dir_all(&paths.cache)
        .map_err(|error| CommandError::ModelControlFailed(format!("create cache dir: {error}")))?;
    write_json(&paths.cache.join("model-control-downloads.json"), downloads)
}

fn safe_hf_repo(repo: &str) -> CommandResult<String> {
    let repo = repo.trim();
    let parts = repo.split('/').collect::<Vec<_>>();
    let valid = parts.len() == 2
        && parts.iter().all(|part| {
            !part.is_empty()
                && !part.contains("..")
                && part
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
        });
    if !valid {
        return Err(CommandError::ModelControlFailed(format!(
            "invalid HuggingFace repo id: {repo}"
        )));
    }
    Ok(repo.to_string())
}

fn hf_resolve_url(repo: &str, filename: &str) -> CommandResult<String> {
    let repo = safe_hf_repo(repo)?;
    let filename = filename.trim();
    if filename.is_empty()
        || filename.contains("..")
        || filename.starts_with('/')
        || filename.starts_with('\\')
    {
        return Err(CommandError::ModelControlFailed(format!(
            "invalid HuggingFace filename: {filename}"
        )));
    }
    let encoded = filename
        .split('/')
        .map(percent_encode_path_segment)
        .collect::<Vec<_>>()
        .join("/");
    Ok(format!(
        "https://huggingface.co/{repo}/resolve/main/{encoded}"
    ))
}

fn percent_encode_path_segment(segment: &str) -> String {
    segment
        .as_bytes()
        .iter()
        .map(|byte| match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (*byte as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

fn safe_filename(filename: &str) -> CommandResult<String> {
    let path = Path::new(filename);
    if filename.trim().is_empty()
        || path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(CommandError::ModelControlFailed(format!(
            "download filename must stay inside models/: {filename}"
        )));
    }
    path.file_name()
        .and_then(|value| value.to_str())
        .map(str::to_string)
        .ok_or_else(|| CommandError::ModelControlFailed(format!("invalid filename: {filename}")))
}

fn format_system_time(time: SystemTime) -> String {
    DateTime::<Local>::from(time).to_rfc3339()
}

fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> CommandResult<()> {
    fs::create_dir_all(path.parent().unwrap_or_else(|| Path::new("."))).map_err(|error| {
        CommandError::ModelControlFailed(format!("create {}: {error}", path.display()))
    })?;
    fs::write(
        path,
        serde_json::to_vec_pretty(value).map_err(|error| {
            CommandError::ModelControlFailed(format!("serialize {}: {error}", path.display()))
        })?,
    )
    .map_err(|error| CommandError::ModelControlFailed(format!("write {}: {error}", path.display())))
}

fn now() -> String {
    Local::now().to_rfc3339()
}
