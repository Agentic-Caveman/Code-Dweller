use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    runtime_lanes::{self, RuntimeLaneState},
    sidecar::{self, EmbeddingSidecarState, LlamaSidecarState, MeasuredPlacement, SidecarStatus},
};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Component, Path},
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime},
};
use tauri::{AppHandle, State};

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
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDownloadProgress {
    pub download_id: String,
    pub status: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub percent: f64,
    pub model_id: Option<String>,
    pub file_path: Option<String>,
    pub error: Option<String>,
    pub model_name: String,
    pub filename: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDownloadRequest {
    pub download_id: String,
    pub hf_repo: String,
    pub model_name: String,
    pub filename: String,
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
pub async fn model_control_download_huggingface(
    paths: State<'_, CodeDwellerPaths>,
    request: ModelDownloadRequest,
) -> CommandResult<ModelDownloadProgress> {
    download_huggingface(paths.inner(), request).await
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
    let client = reqwest::Client::new();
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
    for model in models.into_iter().take(8) {
        let Some(repo) = hf_model_repo(&model) else {
            continue;
        };
        if safe_hf_repo(&repo).is_err() {
            continue;
        }
        let files = get_huggingface_gguf_files(&client, &repo)
            .await
            .unwrap_or_default();
        let Some(file) = pick_preferred_gguf_file(&files).cloned() else {
            continue;
        };
        let result = hf_result_from_api_model(&repo, &model, &file, hardware);
        if !fit_vram_only || hardware.total_vram_mb == 0 || result.fits_detected_vram {
            results.push(result);
        }
        if results.len() >= 8 {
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

fn hf_result_from_api_model(
    repo: &str,
    model: &Value,
    file: &HuggingFaceGgufFile,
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
    let quantization = infer_quant(&file.name);
    let size_bytes = file.size_bytes;
    let required_vram_gb = required_vram_gb(size_bytes, &file.name);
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
        id: stable_hf_id(repo, &file.path),
        name,
        family,
        provider,
        hf_repo: repo.to_string(),
        filename: file.path.clone(),
        description: if downloads > 0 {
            format!(
                "Live HuggingFace GGUF result · {} downloads · {}",
                downloads, file.name
            )
        } else {
            format!("Live HuggingFace GGUF result · {}", file.name)
        },
        quantization,
        size_bytes,
        required_vram_gb,
        context_window: infer_context_length(&format!("{repo}/{}", file.name)),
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

fn curated_explorer_results(total_vram_gb: f64) -> Vec<HuggingFaceExplorerResult> {
    let specs = [
        (
            "qwen-coder-30b-a3b",
            "Qwen3 Coder 30B-A3B",
            "Qwen",
            "Qwen",
            "Qwen/Qwen3-Coder-30B-A3B-Instruct-GGUF",
            "qwen3-coder-30b-a3b-instruct-q4_k_m.gguf",
            "Agentic coding model with strong tool-use behavior and long-context repository reasoning.",
            "Q4_K_M",
            18_000_000_000,
            18.0,
            131_072,
            true,
            true,
            true,
        ),
        (
            "llama-3.1-8b-instruct",
            "Llama 3.1 8B Instruct",
            "Llama",
            "Meta",
            "bartowski/Meta-Llama-3.1-8B-Instruct-GGUF",
            "Meta-Llama-3.1-8B-Instruct-Q4_K_M.gguf",
            "Balanced local chat model for smaller GPUs and CPU fallback testing.",
            "Q4_K_M",
            4_900_000_000,
            6.0,
            131_072,
            false,
            true,
            false,
        ),
        (
            "nomic-embed-text",
            "Nomic Embed Text",
            "Nomic",
            "Nomic",
            "nomic-ai/nomic-embed-text-v1.5-GGUF",
            "nomic-embed-text-v1.5.Q4_K_M.gguf",
            "Embedding-focused GGUF for local retrieval and smart paste RAG.",
            "Q4_K_M",
            600_000_000,
            2.0,
            8192,
            false,
            false,
            false,
        ),
    ];
    specs
        .into_iter()
        .map(
            |(
                id,
                name,
                family,
                provider,
                hf_repo,
                filename,
                description,
                quantization,
                size_bytes,
                required_vram_gb,
                context_window,
                vision,
                tools,
                reasoning,
            )| HuggingFaceExplorerResult {
                id: id.to_string(),
                name: name.to_string(),
                family: family.to_string(),
                provider: provider.to_string(),
                hf_repo: hf_repo.to_string(),
                filename: filename.to_string(),
                description: description.to_string(),
                quantization: quantization.to_string(),
                size_bytes,
                required_vram_gb,
                context_window,
                vision,
                tools,
                reasoning,
                fits_detected_vram: total_vram_gb <= 0.0 || required_vram_gb <= total_vram_gb,
                source: "recommended".to_string(),
            },
        )
        .collect()
}

async fn download_huggingface(
    paths: &CodeDwellerPaths,
    request: ModelDownloadRequest,
) -> CommandResult<ModelDownloadProgress> {
    let filename = safe_filename(&request.filename)?;
    let repo = safe_hf_repo(&request.hf_repo)?;
    fs::create_dir_all(&paths.models)
        .map_err(|error| CommandError::ModelControlFailed(format!("create models dir: {error}")))?;
    let target = paths.models.join(&filename);
    let part = paths.models.join(format!("{filename}.part"));
    let url = hf_resolve_url(&repo, &request.filename)?;
    let mut response = reqwest::Client::new()
        .get(&url)
        .send()
        .await
        .map_err(|error| CommandError::ModelControlFailed(format!("download {url}: {error}")))?;
    if !response.status().is_success() {
        return Err(CommandError::ModelControlFailed(format!(
            "download {url}: HTTP {}",
            response.status()
        )));
    }
    let total_bytes = request
        .size_bytes
        .or_else(|| response.content_length())
        .unwrap_or(0);
    let mut progress = ModelDownloadProgress {
        download_id: request.download_id.clone(),
        status: "downloading".to_string(),
        downloaded_bytes: 0,
        total_bytes,
        percent: 0.0,
        model_id: None,
        file_path: Some(part.to_string_lossy().to_string()),
        error: None,
        model_name: request.model_name.clone(),
        filename: filename.clone(),
    };
    write_downloads(paths, &[progress.clone()])?;
    let mut file = fs::File::create(&part).map_err(|error| {
        CommandError::ModelControlFailed(format!("write {}: {error}", part.display()))
    })?;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| CommandError::ModelControlFailed(format!("read download body: {error}")))?
    {
        file.write_all(&chunk).map_err(|error| {
            CommandError::ModelControlFailed(format!("write {}: {error}", part.display()))
        })?;
        progress.downloaded_bytes = progress.downloaded_bytes.saturating_add(chunk.len() as u64);
        progress.percent = if progress.total_bytes > 0 {
            ((progress.downloaded_bytes as f64 / progress.total_bytes as f64) * 100.0).min(99.0)
        } else {
            0.0
        };
        write_downloads(paths, &[progress.clone()])?;
    }
    drop(file);
    fs::rename(&part, &target).map_err(|error| {
        CommandError::ModelControlFailed(format!("commit {}: {error}", target.display()))
    })?;
    progress = ModelDownloadProgress {
        download_id: request.download_id,
        status: "complete".to_string(),
        downloaded_bytes: progress.downloaded_bytes,
        total_bytes: if progress.total_bytes > 0 {
            progress.total_bytes
        } else {
            progress.downloaded_bytes
        },
        percent: 100.0,
        model_id: Some(filename.clone()),
        file_path: Some(target.to_string_lossy().to_string()),
        error: None,
        model_name: request.model_name,
        filename,
    };
    write_downloads(paths, &[progress.clone()])?;
    Ok(progress)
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
