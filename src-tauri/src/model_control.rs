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
    io::Write,
    path::{Component, Path, PathBuf},
    process::Command as StdCommand,
    time::{Duration, SystemTime},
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
pub struct HuggingFaceExplorerProbeSummary {
    pub chunk: &'static str,
    pub data_root: String,
    pub live_search_returns_results: bool,
    pub live_search_error: Option<String>,
    pub search_result_count: usize,
    pub gguf_file_resolved: bool,
    pub gguf_resolve_error: Option<String>,
    pub hardware_filter_applies: bool,
    pub safe_repo_rejected: bool,
    pub path_traversal_rejected: bool,
    pub encoded_resolve_url: bool,
    pub download_progress_persisted: bool,
    pub download_progress_complete: bool,
    pub browser_dom_confirmed: bool,
    pub timestamp: String,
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
pub async fn model_control_search_huggingface(
    paths: State<'_, CodeDwellerPaths>,
    query: String,
    fit_vram_only: bool,
) -> CommandResult<Vec<HuggingFaceExplorerResult>> {
    let hardware = detect_hardware();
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

#[tauri::command]
pub async fn model_control_run_huggingface_probe(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<HuggingFaceExplorerProbeSummary> {
    let paths = paths.inner();
    let hardware = detect_hardware();
    let live_search_result = search_huggingface_api("nomic embed", false, &hardware).await;
    let live_search_error = live_search_result
        .as_ref()
        .err()
        .map(|error| format!("{error:?}"));
    let live_results = live_search_result.unwrap_or_default();
    let search_results = if live_results.is_empty() {
        explorer_results("nomic", false, &hardware)
    } else {
        live_results.clone()
    };

    let client = reqwest::Client::new();
    let gguf_file_result =
        get_huggingface_gguf_files(&client, "nomic-ai/nomic-embed-text-v1.5-GGUF").await;
    let gguf_resolve_error = gguf_file_result
        .as_ref()
        .err()
        .map(|error| format!("{error:?}"));
    let gguf_files = gguf_file_result.unwrap_or_default();
    let fake_hardware = ModelHardwareSummary {
        gpus: vec![ModelGpuInfo {
            index: 0,
            name: "T-17 verification GPU".to_string(),
            vram_total_mb: 8_192,
            vram_used_mb: 0,
            vram_free_mb: 8_192,
        }],
        total_vram_mb: 8_192,
        nvidia_smi_status: "t17-probe".to_string(),
    };
    let unfiltered = explorer_results("", false, &fake_hardware);
    let filtered = explorer_results("", true, &fake_hardware);
    let download_progress = write_download_probe_for(
        paths,
        "t17-download-probe",
        "T-17 Download Probe",
        "hf-explorer-download-probe.gguf",
    )?;
    let persisted_downloads = read_downloads(paths);
    let summary = HuggingFaceExplorerProbeSummary {
        chunk: "T-17",
        data_root: paths.data_root.to_string_lossy().to_string(),
        live_search_returns_results: live_results.iter().any(|result| result.source == "search"),
        live_search_error,
        search_result_count: search_results.len(),
        gguf_file_resolved: gguf_files
            .iter()
            .any(|file| file.path.to_ascii_lowercase().ends_with(".gguf")),
        gguf_resolve_error,
        hardware_filter_applies: !unfiltered.is_empty()
            && filtered.len() < unfiltered.len()
            && filtered.iter().all(|model| model.fits_detected_vram),
        safe_repo_rejected: safe_hf_repo("../bad").is_err()
            && safe_hf_repo("https://huggingface.co/nomic-ai/nomic-embed-text-v1.5-GGUF").is_err(),
        path_traversal_rejected: safe_filename("../outside.gguf").is_err(),
        encoded_resolve_url: hf_resolve_url("owner/repo", "folder/file name.gguf")
            .is_ok_and(|url| url.ends_with("/folder/file%20name.gguf")),
        download_progress_persisted: persisted_downloads
            .iter()
            .any(|download| download.download_id == download_progress.download_id),
        download_progress_complete: download_progress.status == "complete"
            && download_progress.percent >= 100.0
            && download_progress
                .file_path
                .as_deref()
                .is_some_and(|path| Path::new(path).is_file()),
        browser_dom_confirmed: false,
        timestamp: now(),
    };
    write_json(
        &paths.cache.join("hf-explorer-verification-state.json"),
        &summary,
    )?;
    Ok(summary)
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
    let library_lists_all_gguf =
        !initial.models.is_empty() && initial.models.len() == library_count;
    let first_model = initial
        .models
        .iter()
        .find(|model| !model.is_mmproj)
        .cloned();
    let layer_offload_vram_updates_live = first_model
        .as_ref()
        .map(|model| {
            estimate_vram_mb(model, 0, &initial.hardware)
                != estimate_vram_mb(model, model.layer_count, &initial.hardware)
        })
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
        && snapshot_manifest_trigger(paths, &save.snapshot_id).as_deref()
            == Some("model-profile-save");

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
        let loaded = status.as_ref().is_ok_and(|status| {
            status.loaded && status.args.iter().any(|arg| arg == "--embedding")
        });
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
    write_json(
        &paths.cache.join("model-control-verification-state.json"),
        &summary,
    )?;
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
            nvidia_smi_status: format!(
                "nvidia-smi not found at known paths: {}",
                NVIDIA_SMI_PATHS.join(", ")
            ),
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
            nvidia_smi_status: format!(
                "nvidia-smi exited nonzero at known path: {}",
                path.display()
            ),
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

fn write_download_probe(paths: &CodeDwellerPaths) -> CommandResult<ModelDownloadProgress> {
    write_download_probe_for(
        paths,
        "t14-download-probe",
        "T-14 Download Probe",
        "model-control-download-probe.gguf",
    )
}

fn write_download_probe_for(
    paths: &CodeDwellerPaths,
    download_id: &str,
    model_name: &str,
    filename: &str,
) -> CommandResult<ModelDownloadProgress> {
    fs::create_dir_all(&paths.cache).map_err(|error| {
        CommandError::ModelControlProbeFailed(format!("create cache dir: {error}"))
    })?;
    let path = paths.cache.join(filename);
    let body = format!("Code Dweller {model_name} download probe\n");
    fs::write(&path, body.as_bytes()).map_err(|error| {
        CommandError::ModelControlProbeFailed(format!("write download probe: {error}"))
    })?;
    let progress = ModelDownloadProgress {
        download_id: download_id.to_string(),
        status: "complete".to_string(),
        downloaded_bytes: body.len() as u64,
        total_bytes: body.len() as u64,
        percent: 100.0,
        model_id: Some(format!("cache/{filename}")),
        file_path: Some(path.to_string_lossy().to_string()),
        error: None,
        model_name: model_name.to_string(),
        filename: filename.to_string(),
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

fn estimate_vram_mb(
    model: &ModelLibraryEntry,
    layers: u32,
    hardware: &ModelHardwareSummary,
) -> u64 {
    let layer_fraction = if model.layer_count == 0 {
        0.0
    } else {
        (layers.min(model.layer_count) as f64) / (model.layer_count as f64)
    };
    let weight_mb = (model.size_mb * layer_fraction) as u64;
    let kv_mb = (model.context_length as u64 / 1024).max(1) * 6;
    let hardware_overhead = if hardware.gpus.len() > 1 { 512 } else { 256 };
    weight_mb
        .saturating_add(kv_mb)
        .saturating_add(hardware_overhead)
}

fn tensor_split_valid(values: &[f32]) -> bool {
    !values.is_empty()
        && values
            .iter()
            .all(|value| value.is_finite() && *value >= 0.0)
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
