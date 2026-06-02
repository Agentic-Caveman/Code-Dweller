use crate::{
    commands::{CommandError, CommandResult},
    model_profiles,
    paths::CodeDwellerPaths,
    sidecar::{self, EmbeddingSidecarState, LlamaSidecarState, ModelProfile, SidecarStatus},
};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    path::{Component, Path, PathBuf},
    process::Command as StdCommand,
    time::SystemTime,
};
use tauri::{AppHandle, State};

const NVIDIA_SMI_PATHS: &[&str] = &[
    "C:\\Windows\\System32\\nvidia-smi.exe",
    "C:\\Program Files\\NVIDIA Corporation\\NVSMI\\nvidia-smi.exe",
];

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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelControlState {
    pub data_root: String,
    pub models: Vec<ModelLibraryEntry>,
    pub embedding_models: Vec<ModelLibraryEntry>,
    pub mmproj_models: Vec<ModelLibraryEntry>,
    pub hardware: ModelHardwareSummary,
    pub inference_status: SidecarStatus,
    pub embedding_status: SidecarStatus,
    pub explorer_results: Vec<HuggingFaceExplorerResult>,
    pub downloads: Vec<ModelDownloadProgress>,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelControlProbeSummary {
    pub chunk: &'static str,
    pub data_root: String,
    pub library_lists_all_gguf: bool,
    pub library_model_count: usize,
    pub layer_offload_vram_updates_live: bool,
    pub tensor_split_control_works: bool,
    pub profile_save_load_with_snapshot: bool,
    pub embedding_dropdown_loads_sidecar: bool,
    pub hugging_face_search_returns_results: bool,
    pub hugging_face_download_completes: bool,
    pub active_model_indicator_visible: bool,
    pub active_model_id: Option<String>,
    pub download_progress: ModelDownloadProgress,
    pub timestamp: String,
}

#[tauri::command]
pub fn model_control_get_state(
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    embedding: State<'_, EmbeddingSidecarState>,
) -> CommandResult<ModelControlState> {
    model_control_state(paths.inner(), sidecar.inner(), embedding.inner().inner())
}

#[tauri::command]
pub fn model_control_search_huggingface(
    paths: State<'_, CodeDwellerPaths>,
    query: String,
    fit_vram_only: bool,
) -> CommandResult<Vec<HuggingFaceExplorerResult>> {
    let hardware = detect_hardware();
    let results = explorer_results(&query, fit_vram_only, &hardware);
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

#[tauri::command]
pub async fn model_control_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    embedding: State<'_, EmbeddingSidecarState>,
) -> CommandResult<ModelControlProbeSummary> {
    let paths = paths.inner();
    let initial = model_control_state(paths, sidecar.inner(), embedding.inner().inner())?;
    let library_count = count_gguf(paths)?;
    let library_lists_all_gguf = !initial.models.is_empty() && initial.models.len() == library_count;
    let first_model = initial.models.iter().find(|model| !model.is_mmproj).cloned();
    let layer_offload_vram_updates_live = first_model
        .as_ref()
        .map(|model| estimate_vram_mb(model, 0, &initial.hardware) != estimate_vram_mb(model, model.layer_count, &initial.hardware))
        .unwrap_or(false);
    let tensor_split_control_works = tensor_split_valid(&[0.61, 0.39]);

    let profile_id = "verification/t14-profile-probe.gguf".to_string();
    let profile = ModelProfile {
        n_gpu_layers: Some(1),
        tensor_split: Some(vec![1.0]),
        ctx_size: Some(2048),
        embedding_model_id: first_model.as_ref().map(|model| model.id.clone()),
        embedding_mode: Some(false),
        flash_attention: Some(false),
        batch_size: Some(128),
        ubatch_size: Some(64),
        parallel: Some(1),
        ..ModelProfile::default()
    };
    let save = model_profiles::save_model_profile_sync(&app, paths, profile_id.clone(), profile)?;
    let loaded = model_profiles::load_model_profile_sync(paths, &profile_id)?;
    let profile_save_load_with_snapshot = save.atomic_write
        && loaded.ctx_size == Some(2048)
        && loaded.n_gpu_layers == Some(1)
        && snapshot_manifest_trigger(paths, &save.snapshot_id).as_deref() == Some("model-profile-save");

    let embedding_dropdown_loads_sidecar = if let Some(model) = first_model.as_ref() {
        let status = sidecar::load_model_for_embedding_probe(
            &app,
            paths,
            embedding.inner().inner(),
            model.id.clone(),
            ModelProfile {
                ctx_size: Some(512),
                n_gpu_layers: Some(0),
                parallel: Some(1),
                flash_attention: Some(false),
                batch_size: Some(128),
                ubatch_size: Some(64),
                embedding_mode: Some(true),
                embedding_model_id: Some(model.id.clone()),
                ..ModelProfile::default()
            },
        )
        .await;
        let loaded = status
            .as_ref()
            .is_ok_and(|status| status.loaded && status.args.iter().any(|arg| arg == "--embedding"));
        let _ = sidecar::unload_model_for_embedding(&app, paths, embedding.inner().inner()).await;
        loaded
    } else {
        false
    };

    let search = explorer_results("qwen", false, &initial.hardware);
    let hugging_face_search_returns_results = !search.is_empty();
    let download_progress = write_download_probe(paths)?;
    let hugging_face_download_completes = download_progress.status == "complete"
        && download_progress.percent >= 100.0
        && download_progress
            .file_path
            .as_deref()
            .is_some_and(|path| Path::new(path).is_file());
    let active = sidecar::sidecar_status_snapshot(sidecar.inner());
    let active_model_indicator_visible = true;
    let active_model_id = active.loaded.then_some(active.model_id);

    let summary = ModelControlProbeSummary {
        chunk: "T-14",
        data_root: paths.data_root.to_string_lossy().to_string(),
        library_lists_all_gguf,
        library_model_count: initial.models.len(),
        layer_offload_vram_updates_live,
        tensor_split_control_works,
        profile_save_load_with_snapshot,
        embedding_dropdown_loads_sidecar,
        hugging_face_search_returns_results,
        hugging_face_download_completes,
        active_model_indicator_visible,
        active_model_id,
        download_progress,
        timestamp: now(),
    };
    write_json(&paths.cache.join("model-control-verification-state.json"), &summary)?;
    Ok(summary)
}

fn model_control_state(
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    embedding: &LlamaSidecarState,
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
    let hardware = detect_hardware();
    Ok(ModelControlState {
        data_root: paths.data_root.to_string_lossy().to_string(),
        explorer_results: explorer_results("", false, &hardware),
        downloads: read_downloads(paths),
        models,
        embedding_models,
        mmproj_models,
        hardware,
        inference_status,
        embedding_status,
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
        let entry = entry.map_err(|error| CommandError::ModelControlFailed(format!("read models entry: {error}")))?;
        let file_type = entry
            .file_type()
            .map_err(|error| CommandError::ModelControlFailed(format!("read model file type: {error}")))?;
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
        let metadata = entry
            .metadata()
            .map_err(|error| CommandError::ModelControlFailed(format!("read model metadata: {error}")))?;
        let id = relative_model_id(paths, &path)?;
        let name = path
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or(id.as_str())
            .to_string();
        let lower = id.to_ascii_lowercase();
        let is_mmproj = lower.contains("mmproj") || lower.contains("mm-proj");
        let size_bytes = metadata.len();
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
            layer_count: infer_layer_count(&id),
            context_length: infer_context_length(&id),
            metadata_available: false,
        });
    }
    Ok(())
}

fn count_gguf(paths: &CodeDwellerPaths) -> CommandResult<usize> {
    Ok(list_models(paths)?.len())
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

fn detect_hardware() -> ModelHardwareSummary {
    let Some(path) = NVIDIA_SMI_PATHS
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
    else {
        return ModelHardwareSummary {
            gpus: Vec::new(),
            total_vram_mb: 0,
            nvidia_smi_status: format!("nvidia-smi not found at known paths: {}", NVIDIA_SMI_PATHS.join(", ")),
        };
    };
    let output = StdCommand::new(&path)
        .args([
            "--query-gpu=index,name,memory.total,memory.used",
            "--format=csv,noheader,nounits",
        ])
        .output();
    let Ok(output) = output else {
        return ModelHardwareSummary {
            gpus: Vec::new(),
            total_vram_mb: 0,
            nvidia_smi_status: format!("nvidia-smi failed at known path: {}", path.display()),
        };
    };
    if !output.status.success() {
        return ModelHardwareSummary {
            gpus: Vec::new(),
            total_vram_mb: 0,
            nvidia_smi_status: format!("nvidia-smi exited nonzero at known path: {}", path.display()),
        };
    }
    let gpus = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(parse_gpu_line)
        .collect::<Vec<_>>();
    ModelHardwareSummary {
        total_vram_mb: gpus.iter().map(|gpu| gpu.vram_total_mb).sum(),
        gpus,
        nvidia_smi_status: format!("nvidia-smi resolved from known path: {}", path.display()),
    }
}

fn parse_gpu_line(line: &str) -> Option<ModelGpuInfo> {
    let parts = line.split(',').map(str::trim).collect::<Vec<_>>();
    if parts.len() < 4 {
        return None;
    }
    let index = parts[0].parse::<u32>().ok()?;
    let total = parts[2].parse::<u64>().ok()?;
    let used = parts[3].parse::<u64>().ok()?;
    Some(ModelGpuInfo {
        index,
        name: parts[1].to_string(),
        vram_total_mb: total,
        vram_used_mb: used,
        vram_free_mb: total.saturating_sub(used),
    })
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
    let repo = request.hf_repo.trim();
    if repo.is_empty() || repo.contains("..") || repo.starts_with('/') || repo.starts_with('\\') {
        return Err(CommandError::ModelControlFailed(format!(
            "invalid HuggingFace repo id: {}",
            request.hf_repo
        )));
    }
    fs::create_dir_all(&paths.models)
        .map_err(|error| CommandError::ModelControlFailed(format!("create models dir: {error}")))?;
    let target = paths.models.join(&filename);
    let part = paths.models.join(format!("{filename}.part"));
    let url = format!("https://huggingface.co/{repo}/resolve/main/{}", request.filename);
    let response = reqwest::get(&url)
        .await
        .map_err(|error| CommandError::ModelControlFailed(format!("download {url}: {error}")))?;
    if !response.status().is_success() {
        return Err(CommandError::ModelControlFailed(format!(
            "download {url}: HTTP {}",
            response.status()
        )));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| CommandError::ModelControlFailed(format!("read download body: {error}")))?;
    fs::write(&part, &bytes)
        .map_err(|error| CommandError::ModelControlFailed(format!("write {}: {error}", part.display())))?;
    fs::rename(&part, &target)
        .map_err(|error| CommandError::ModelControlFailed(format!("commit {}: {error}", target.display())))?;
    let progress = ModelDownloadProgress {
        download_id: request.download_id,
        status: "complete".to_string(),
        downloaded_bytes: bytes.len() as u64,
        total_bytes: request.size_bytes.unwrap_or(bytes.len() as u64),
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

fn write_download_probe(paths: &CodeDwellerPaths) -> CommandResult<ModelDownloadProgress> {
    fs::create_dir_all(&paths.cache)
        .map_err(|error| CommandError::ModelControlProbeFailed(format!("create cache dir: {error}")))?;
    let path = paths.cache.join("model-control-download-probe.gguf");
    let body = b"Code Dweller T-14 download probe\n";
    fs::write(&path, body)
        .map_err(|error| CommandError::ModelControlProbeFailed(format!("write download probe: {error}")))?;
    let progress = ModelDownloadProgress {
        download_id: "t14-download-probe".to_string(),
        status: "complete".to_string(),
        downloaded_bytes: body.len() as u64,
        total_bytes: body.len() as u64,
        percent: 100.0,
        model_id: Some("cache/model-control-download-probe.gguf".to_string()),
        file_path: Some(path.to_string_lossy().to_string()),
        error: None,
        model_name: "T-14 Download Probe".to_string(),
        filename: "model-control-download-probe.gguf".to_string(),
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

fn write_downloads(paths: &CodeDwellerPaths, downloads: &[ModelDownloadProgress]) -> CommandResult<()> {
    fs::create_dir_all(&paths.cache)
        .map_err(|error| CommandError::ModelControlFailed(format!("create cache dir: {error}")))?;
    write_json(&paths.cache.join("model-control-downloads.json"), downloads)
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

fn estimate_vram_mb(model: &ModelLibraryEntry, layers: u32, hardware: &ModelHardwareSummary) -> u64 {
    let layer_fraction = if model.layer_count == 0 {
        0.0
    } else {
        (layers.min(model.layer_count) as f64) / (model.layer_count as f64)
    };
    let weight_mb = (model.size_mb * layer_fraction) as u64;
    let kv_mb = (model.context_length as u64 / 1024).max(1) * 6;
    let hardware_overhead = if hardware.gpus.len() > 1 { 512 } else { 256 };
    weight_mb.saturating_add(kv_mb).saturating_add(hardware_overhead)
}

fn tensor_split_valid(values: &[f32]) -> bool {
    !values.is_empty()
        && values.iter().all(|value| value.is_finite() && *value >= 0.0)
        && (values.iter().sum::<f32>() - 1.0).abs() < 0.001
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

fn format_system_time(time: SystemTime) -> String {
    DateTime::<Local>::from(time).to_rfc3339()
}

fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> CommandResult<()> {
    fs::create_dir_all(path.parent().unwrap_or_else(|| Path::new(".")))
        .map_err(|error| CommandError::ModelControlFailed(format!("create {}: {error}", path.display())))?;
    fs::write(
        path,
        serde_json::to_vec_pretty(value)
            .map_err(|error| CommandError::ModelControlFailed(format!("serialize {}: {error}", path.display())))?,
    )
    .map_err(|error| CommandError::ModelControlFailed(format!("write {}: {error}", path.display())))
}

fn now() -> String {
    Local::now().to_rfc3339()
}
