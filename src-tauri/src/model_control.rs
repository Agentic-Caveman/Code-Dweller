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
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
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

// Auth-capable repository operations must never fall back to an unrestricted client.
fn hf_repository_client() -> CommandResult<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(HF_USER_AGENT)
        .https_only(true)
        .referer(false)
        .build()
        .map_err(|_| CommandError::ModelControlFailed("Could not initialize Hugging Face HTTPS client".into()))
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelLibraryEntry {
    pub id: String,
    pub name: String,
    pub path: String,
    pub read_only: bool,
    pub size_bytes: u64,
    pub size_mb: f64,
    pub last_modified: String,
    pub quant: String,
    pub family: String,
    /// What this file is. The lists show `Llm`; the companion selectors read
    /// the rest.
    pub role: ModelRole,
    /// A name a person can read, preferring what the converter wrote into the
    /// header over anything inferred from the filename.
    pub display_name: String,
    /// `general.size_label` — "27B", "35B-A3B", "A4B".
    pub params_label: Option<String>,
    /// Who published it: `general.organization` where present, otherwise the
    /// folder the file was downloaded into.
    pub organization: Option<String>,
    /// `general.architecture` — `qwen35`, `gemma4`, `llama`. A finetune can be
    /// called anything, but it keeps the architecture of what it was built
    /// from, which is what makes it recognisable.
    pub architecture: Option<String>,
    /// The model's self-declared identity, straight from the converter-written
    /// header: readable `general.name`, and `general.basename`. Branding uses
    /// their presence to tell a model that is its own thing from an anonymous
    /// or renamed copy, which decides whether the base architecture may lend
    /// its logo.
    #[serde(default)]
    pub general_name: Option<String>,
    #[serde(default)]
    pub general_basename: Option<String>,
    pub is_mmproj: bool,
    /// True only for real embedding models, not "anything that is not an
    /// mmproj", which is what it used to mean.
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
    /// Hub reach, for sorting and for the one judgement a stranger's repo can
    /// offer: whether anyone else uses it.
    pub downloads: u64,
    pub likes: u64,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HuggingFaceExplorerPage {
    pub results: Vec<HuggingFaceExplorerResult>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplorerQuant {
    pub name: String,
    pub vram_gb: f64,
    pub recommended: bool,
}

/// One `.gguf` in a repo, as the hub lists it.
///
/// Deliberately dumb. Turning a file list into the choices a person has —
/// shards collapsed, projectors marked, quants read off the names — is one set
/// of rules, and it lives in `explorerViews.ts` so there is one copy of it.
/// Keeping it here meant the dev server needed a second copy to show anything.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplorerRepoFile {
    pub path: String,
    pub name: String,
    pub size_bytes: u64,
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
    pub runtime_build_signature: String,
    pub lookup_table_architectures: Vec<String>,
    pub lookup_table_hybrid_architectures: Vec<String>,
    pub inference_status: SidecarStatus,
    pub embedding_status: SidecarStatus,
    pub local_servers: Vec<sidecar::LocalServerStatus>,
    pub measured_placements: BTreeMap<String, Vec<MeasuredPlacement>>,
    pub load_failures: BTreeMap<String, Vec<sidecar::ModelLoadFailure>>,
    pub explorer_results: Vec<HuggingFaceExplorerResult>,
    pub downloads: Vec<ModelDownloadProgress>,
    pub timestamp: String,
}

static LIVE_VRAM_CACHE: OnceLock<Mutex<Vec<(u32, f64, f64)>>> = OnceLock::new();

fn get_live_vram_cache() -> &'static Mutex<Vec<(u32, f64, f64)>> {
    LIVE_VRAM_CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

#[tauri::command(async)]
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
    cursor: Option<String>,
) -> CommandResult<HuggingFaceExplorerPage> {
    let runtime = runtime_lanes::detection_hardware_summary(&app, paths.inner())?;
    let hardware = hardware_from_runtime(&runtime);
    let page =
        search_huggingface_or_curated(&query, fit_vram_only, &hardware, cursor.as_deref()).await?;
    write_json(
        &paths.cache.join("model-control-explorer-state.json"),
        &serde_json::json!({
            "query": query,
            "fitVramOnly": fit_vram_only,
            "resultCount": page.results.len(),
            "results": page.results,
            "nextCursor": page.next_cursor,
            "timestamp": now(),
        }),
    )?;
    Ok(page)
}

#[tauri::command]
pub async fn model_control_list_gguf_files(
    hf_repo: String,
) -> CommandResult<Vec<ExplorerRepoFile>> {
    let client = hf_repository_client()?;
    let files = get_huggingface_gguf_files(&client, &hf_repo).await?;
    Ok(files
        .into_iter()
        .map(|file| ExplorerRepoFile {
            path: file.path,
            name: file.name,
            size_bytes: file.size_bytes,
        })
        .collect())
}

/// Everything the repo itself says about a model, for the detail pane.
///
/// The card is the only place the real numbers live. Parameter count,
/// architecture and context length were being guessed from substrings in the
/// repo name — `infer_context_length` answered 131072 for anything it didn't
/// recognise — while HuggingFace had read them out of the GGUF header and been
/// serving them all along.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCardInfo {
    pub repo: String,
    pub downloads: u64,
    pub likes: u64,
    pub last_modified: Option<String>,
    pub license: Option<String>,
    pub pipeline: Option<String>,
    pub tags: Vec<String>,
    /// From the GGUF header via HuggingFace, not from the name.
    pub architecture: Option<String>,
    pub parameters: Option<u64>,
    pub context_length: Option<u32>,
    pub readme: Option<String>,
}

/// A README is prose, and prose that long is a book. Enough for the highlights
/// section every model card opens with, and a link for the rest.
const MAX_README_BYTES: usize = 48 * 1024;

#[tauri::command]
pub async fn model_control_model_card(hf_repo: String) -> CommandResult<ModelCardInfo> {
    let repo = safe_hf_repo(&hf_repo)?;
    let client = hf_repository_client()?;
    let info = crate::huggingface::send(client
        .get(format!("https://huggingface.co/api/models/{repo}"))
        .timeout(Duration::from_secs(10))).await?;
    if !info.status().is_success() {
        return Err(CommandError::ModelControlFailed(format!(
            "read HuggingFace model info: HTTP {}",
            info.status()
        )));
    }
    let info = info.json::<Value>().await.map_err(|error| {
        CommandError::ModelControlFailed(format!("parse HuggingFace model info: {error}"))
    })?;
    // The README is a second request and the card is worth showing without it.
    let readme = fetch_model_readme(&client, &repo).await;
    Ok(model_card_from_info(&repo, &info, readme))
}

async fn fetch_model_readme(client: &reqwest::Client, repo: &str) -> Option<String> {
    let response = crate::huggingface::send(client
        .get(format!("https://huggingface.co/{repo}/resolve/main/README.md"))
        .timeout(Duration::from_secs(10))).await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = response.text().await.ok()?;
    Some(strip_front_matter(&body))
}

/// Model cards open with a YAML block of tags and licence metadata. It is data
/// for the hub, not text for a reader.
fn strip_front_matter(markdown: &str) -> String {
    let trimmed = markdown.trim_start_matches(['\u{feff}', '\n', '\r']);
    let body = if trimmed.starts_with("---") {
        trimmed
            .split_once('\n')
            .and_then(|(_, rest)| rest.split_once("\n---"))
            .map(|(_, rest)| rest.trim_start_matches(['-', '\r', '\n']))
            .unwrap_or(trimmed)
    } else {
        trimmed
    };
    let body = body.trim_start();
    if body.len() <= MAX_README_BYTES {
        return body.to_string();
    }
    let mut cut = MAX_README_BYTES;
    while cut > 0 && !body.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n\n…", &body[..cut])
}

fn model_card_from_info(repo: &str, info: &Value, readme: Option<String>) -> ModelCardInfo {
    let gguf = info.get("gguf");
    let card_data = info.get("cardData");
    ModelCardInfo {
        repo: repo.to_string(),
        downloads: info.get("downloads").and_then(Value::as_u64).unwrap_or(0),
        likes: info.get("likes").and_then(Value::as_u64).unwrap_or(0),
        last_modified: info
            .get("lastModified")
            .and_then(Value::as_str)
            .map(str::to_string),
        license: card_data
            .and_then(|data| data.get("license"))
            .and_then(Value::as_str)
            .map(str::to_string),
        pipeline: info
            .get("pipeline_tag")
            .and_then(Value::as_str)
            .map(str::to_string),
        tags: info
            .get("tags")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        architecture: gguf
            .and_then(|value| value.get("architecture"))
            .and_then(Value::as_str)
            .map(str::to_string),
        parameters: gguf
            .and_then(|value| value.get("total"))
            .and_then(Value::as_u64),
        context_length: gguf
            .and_then(|value| value.get("context_length"))
            .and_then(Value::as_u64)
            .map(|value| value.min(u32::MAX as u64) as u32),
        readme,
    }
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
    let mut requested = vec![model_id];
    if delete_mmproj.unwrap_or(false) {
        if let Some(mmproj) = mmproj_id.filter(|id| !id.trim().is_empty()) {
            if !requested.contains(&mmproj) { requested.push(mmproj); }
        }
    }
    if (status.loaded && requested.iter().any(|id| *id == status.model_id))
        || sidecar.local_server_statuses().iter().any(|server| {
            server.loaded && requested.iter().any(|id| *id == server.model_id)
        })
    {
        return Err(CommandError::ModelControlFailed(
            "Model is currently loaded — unload it before deleting.".to_string(),
        ));
    }
    // Validate the complete set before deleting any file. A requested
    // companion projector might belong to a linked, read-only root.
    let mut targets = Vec::new();
    for id in &requested {
        let (path, kind) = crate::model_storage::resolve_registered_model(paths, id)?;
        if kind == crate::model_storage::ModelRootKind::Additional {
            return Err(CommandError::ModelControlFailed(
                "Files from additional model directories are read-only inside Code Dweller.".into(),
            ));
        }
        targets.push((id.clone(), path));
    }
    let mut loaded_paths = HashSet::new();
    let mut record_loaded = |id: &str| {
        if let Ok((path, _)) = crate::model_storage::resolve_registered_model(paths, id) {
            loaded_paths.insert(crate::model_storage::canonical_path_key(&path));
        }
    };
    if status.loaded { record_loaded(&status.model_id); }
    for server in sidecar.local_server_statuses() {
        if server.loaded { record_loaded(&server.model_id); }
    }
    if targets.iter().any(|(_, path)| loaded_paths.contains(&crate::model_storage::canonical_path_key(path))) {
        return Err(CommandError::ModelControlFailed(
            "Model is currently loaded ? unload it before deleting.".into(),
        ));
    }
    let mut deleted = Vec::new();
    let mut removed_paths = HashSet::new();
    for (id, path) in targets {
        if !removed_paths.insert(crate::model_storage::canonical_path_key(&path)) {
            deleted.push(id);
            continue;
        }
        fs::remove_file(&path)
            .map_err(|error| CommandError::ModelControlFailed(format!("delete {id}: {error}")))?;
        deleted.push(id);
    }
    Ok(deleted)
}

/// Reveal a catalogued GGUF file in the OS file manager. The renderer sends
/// only a library-relative model ID; never accept an arbitrary OS path here.
#[tauri::command]
pub fn model_control_reveal_model(
    paths: State<'_, CodeDwellerPaths>,
    model_id: String,
) -> CommandResult<()> {
    let paths = paths.inner();
    let (file, _) = crate::model_storage::resolve_registered_model(paths, &model_id)?;
    let key = crate::model_storage::canonical_path_key(&file);
    if !discover_model_files(paths)?.iter().any(|model| model.key == key) {
        return Err(CommandError::ModelControlFailed("Model is not in the local library.".into()));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    let parent = file.parent().ok_or_else(|| CommandError::ModelControlFailed("Model has no parent directory.".into()))?;
    #[cfg(target_os = "windows")]
    std::process::Command::new("explorer").arg("/select,").arg(&file).spawn()
        .map_err(|error| CommandError::ModelControlFailed(format!("reveal model in Explorer: {error}")))?;
    #[cfg(target_os = "macos")]
    std::process::Command::new("open").arg("-R").arg(&file).spawn()
        .map_err(|error| CommandError::ModelControlFailed(format!("reveal model in Finder: {error}")))?;
    #[cfg(all(unix, not(target_os = "macos")))]
    std::process::Command::new("xdg-open").arg(parent).spawn()
        .map_err(|error| CommandError::ModelControlFailed(format!("reveal model in file manager: {error}")))?;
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

/// The downloads a viewer should see right now, including any a previous
/// session left half-finished.
#[tauri::command]
pub fn model_download_list(
    paths: State<'_, CodeDwellerPaths>,
    manager: State<'_, ModelDownloadManager>,
) -> CommandResult<Vec<ModelDownloadProgress>> {
    Ok(rehydrate_downloads(paths.inner(), manager.inner()))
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
    if download_id.starts_with(ORPHAN_DOWNLOAD_PREFIX) {
        return Err(CommandError::ModelControlFailed(
            "This leftover file has no download to resume — cancel it to remove it.".to_string(),
        ));
    }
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
        model.is_embedding_candidate = model.role == ModelRole::Embedding;
    }
    // Real embedding models first. `is_embedding_candidate` used to mean
    // "anything that is not a projector", which offered the whole library.
    // Where the folder holds none, fall back to the chat models rather than
    // presenting an empty selector — llama.cpp will embed with any of them.
    let mut embedding_models = models
        .iter()
        .filter(|model| model.role == ModelRole::Embedding)
        .cloned()
        .collect::<Vec<_>>();
    if embedding_models.is_empty() {
        embedding_models = models
            .iter()
            .filter(|model| model.role == ModelRole::Llm)
            .cloned()
            .collect::<Vec<_>>();
    }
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
        downloads: rehydrate_downloads(paths, &app.state::<ModelDownloadManager>()),
        models,
        embedding_models,
        mmproj_models,
        hardware,
        runtime_build_signature: sidecar::runtime_build_signature(
            app,
            runtime.resolved.lane,
            &runtime_lanes::hardware_identity_signature(&runtime),
        ),
        lookup_table_architectures: sidecar::lookup_placement_architectures(app, runtime.resolved.lane),
        lookup_table_hybrid_architectures: sidecar::lookup_hybrid_architectures(app, runtime.resolved.lane),
        runtime,
        inference_status,
        embedding_status,
        local_servers: sidecar.local_server_statuses(),
        measured_placements: sidecar::read_measured_placements(paths),
        load_failures: sidecar::read_model_load_failures(paths),
        timestamp: now(),
    })
}

/// Header reads, remembered between scans.
///
/// Classifying a file correctly means reading its GGUF header, and a models
/// folder is dozens of multi-gigabyte files. The read itself is cheap — the
/// parser stops before the tokenizer arrays — but doing it for every file on
/// every listing is work with a known answer.
///
/// A file is identified by its size and modification time. Either one changing
/// means the header is read again; neither changing means it cannot have
/// changed. Nothing polls: the cache is consulted when something asks for the
/// library, and written back only when a scan actually learned something.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct HeaderCacheEntry {
    size_bytes: u64,
    modified_ms: u64,
    role: ModelRole,
    quant: String,
    family: String,
    layer_count: u32,
    context_length: u32,
    metadata_available: bool,
    #[serde(default)]
    general: crate::gguf::GgufGeneral,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    params_label: Option<String>,
    #[serde(default)]
    organization: Option<String>,
    #[serde(default)]
    architecture: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct HeaderCache {
    /// Bumped whenever the derivation changes. A cached entry records what we
    /// concluded, not just what the file is, so a smarter parser has to throw
    /// the old conclusions away.
    #[serde(default)]
    version: u32,
    #[serde(default)]
    entries: HashMap<String, HeaderCacheEntry>,
}

const HEADER_CACHE_VERSION: u32 = 6;

fn header_cache_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.data_root.join("model-header-cache.json")
}

fn read_header_cache(paths: &CodeDwellerPaths) -> HeaderCache {
    let cache: HeaderCache = fs::read_to_string(header_cache_path(paths))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    if cache.version == HEADER_CACHE_VERSION {
        cache
    } else {
        HeaderCache::default()
    }
}

fn write_header_cache(paths: &CodeDwellerPaths, cache: &HeaderCache) {
    if let Ok(text) = serde_json::to_string(cache) {
        let _ = fs::write(header_cache_path(paths), text);
    }
}

fn modified_ms(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|delta| delta.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn list_models(paths: &CodeDwellerPaths) -> CommandResult<Vec<ModelLibraryEntry>> {
    let mut entries = Vec::new();
    let cache = read_header_cache(paths);
    let mut fresh = HeaderCache {
        version: HEADER_CACHE_VERSION,
        ..HeaderCache::default()
    };
    let candidates = discover_model_files(paths)?;
    for candidate in candidates {
        entries.push(model_entry(candidate, &cache, &mut fresh)?);
    }
    if fresh.entries != cache.entries {
        write_header_cache(paths, &fresh);
    }
    entries.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(entries)
}

fn discover_model_files(paths: &CodeDwellerPaths) -> CommandResult<Vec<ModelFile>> {
    let preferred = crate::model_profiles::configured_model_ids(paths);
    let mut candidates = Vec::new();
    let mut by_path = HashMap::new();
    for root in crate::model_storage::model_roots(paths)? {
        // Missing removable drives must not disable the rest of the library.
        let Ok(canonical) = crate::model_storage::canonical_model_root(&root) else { continue; };
        collect_models(&root, &root.path, &canonical, &preferred, &mut candidates, &mut by_path)?;
    }
    Ok(candidates)
}

struct ModelFile {
    root: crate::model_storage::ModelRoot,
    path: PathBuf,
    relative: PathBuf,
    id: String,
    metadata: fs::Metadata,
    key: String,
}

fn collect_models(
    root: &crate::model_storage::ModelRoot,
    dir: &Path,
    canonical_root: &Path,
    preferred: &HashSet<String>,
    candidates: &mut Vec<ModelFile>,
    by_path: &mut HashMap<String, usize>,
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
        // Never cross the selected model root through symlinks, junctions or
        // other reparse points while scanning. The loader applies the same
        // canonical containment check before opening a model.
        let Ok(canonical) = path.canonicalize() else { continue; };
        if !crate::model_storage::within_model_root(&canonical, canonical_root) {
            continue;
        }
        if file_type.is_dir() {
            collect_models(root, &path, canonical_root, preferred, candidates, by_path)?;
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
        let relative = path.strip_prefix(&root.path)
            .map_err(|error| CommandError::ModelControlFailed(format!("strip model directory prefix: {error}")))?;
        let id = crate::model_storage::id_for_model(root, relative)?;
        let key = crate::model_storage::canonical_path_key(&canonical);
        // Roots are ordered legacy, managed, additional. Prefer an existing
        // configured ID over an unconfigured alias; ties retain root order.
        // Never merge or rewrite independently saved profiles or permissions.
        let existing = by_path.get(&key).copied();
        if existing.is_some_and(|i| !preferred.contains(&id) || preferred.contains(&candidates[i].id)) {
            continue;
        }
        let file = ModelFile {
            root: root.clone(), path: path.clone(), relative: relative.to_path_buf(), id, metadata, key: key.clone(),
        };
        if let Some(i) = existing {
            candidates[i] = file;
        } else {
            by_path.insert(key, candidates.len());
            candidates.push(file);
        }
    }
    Ok(())
}

fn model_entry(
    candidate: ModelFile,
    cache: &HeaderCache,
    fresh: &mut HeaderCache,
) -> CommandResult<ModelLibraryEntry> {
    let ModelFile { root, path, relative, id, metadata, .. } = candidate;
    // Stable root identity belongs in the model ID, but should never
    // influence branding, quantization or publisher inference.
    let local_id = relative.to_string_lossy().replace('\\', "/");
    let name = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(id.as_str())
        .to_string();
    let size_bytes = metadata.len();
    // Prefer real GGUF header metadata over filename guesses; fall back to
    // inference only when the header can't be read (mmproj files and the
    // occasional non-standard GGUF).
    // Only read the header when the file is new to us or has changed on
    // disk. Everything derived from it comes back off the cached entry.
    let stamp = modified_ms(&metadata);
    let cached = cache
        .entries
        .get(&id)
        .filter(|entry| entry.size_bytes == size_bytes && entry.modified_ms == stamp)
        .cloned();
    let gguf = if cached.is_some() {
        None
    } else {
        crate::gguf::read_model_info(&path)
    };
    let context_length = cached
        .as_ref()
        .map(|entry| entry.context_length)
        .or_else(|| gguf.as_ref().and_then(|info| info.context_length))
        .unwrap_or_else(|| infer_context_length(&local_id));
    let layer_count = cached
        .as_ref()
        .map(|entry| entry.layer_count)
        .or_else(|| gguf.as_ref().and_then(|info| info.block_count))
        .unwrap_or_else(|| infer_layer_count(&local_id));

    let metadata_available = cached
        .as_ref()
        .map(|entry| entry.metadata_available)
        .unwrap_or_else(|| gguf.is_some());
    let role = cached.as_ref().map(|entry| entry.role).unwrap_or_else(|| {
        classify_model_file(&local_id, &path, gguf.as_ref())
    });
    let general_now = cached
        .as_ref()
        .map(|entry| entry.general.clone())
        .or_else(|| gguf.as_ref().map(|info| info.general.clone()))
        .unwrap_or_default();
    let quant = cached
        .as_ref()
        .map(|entry| entry.quant.clone())
        .unwrap_or_else(|| {
            let named = infer_quant(&local_id);
            if named == "GGUF" {
                // Nothing in the name — the converter may have recorded it,
                // and failing that the file size measures it.
                general_now
                    .file_type
                    .and_then(quant_from_file_type)
                    .map(str::to_string)
                    // Last resort before giving up: the tensors carry their
                    // own type, and the type most of the weights use is the
                    // quantisation.
                    .or_else(|| crate::gguf::read_dominant_tensor_type(&path))
                    .or_else(|| {
                        measured_bits_per_weight(
                            size_bytes,
                            params_label_for(&local_id, &general_now).as_deref(),
                        )
                    })
                    .unwrap_or(named)
            } else {
                named
            }
        });
    let general = cached
        .as_ref()
        .map(|entry| entry.general.clone())
        .or_else(|| gguf.as_ref().map(|info| info.general.clone()))
        .unwrap_or_default();
    let display_name = cached
        .as_ref()
        .map(|entry| entry.display_name.clone())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| display_name_for(&local_id, &general));
    let params_label = cached
        .as_ref()
        .and_then(|entry| entry.params_label.clone())
        .or_else(|| params_label_for(&local_id, &general));
    let organization = cached
        .as_ref()
        .and_then(|entry| entry.organization.clone())
        .or_else(|| organization_for(&local_id, &general));
    let architecture = cached
        .as_ref()
        .and_then(|entry| entry.architecture.clone())
        .or_else(|| gguf.as_ref().and_then(|info| info.architecture.clone()));
    // Derived from the general block the cache already stores, so a new
    // field here needs no header-cache version bump.
    let general_name = general
        .name
        .as_deref()
        .filter(|value| is_readable_name(value))
        .map(str::to_string);
    let general_basename = general
        .basename
        .as_deref()
        .filter(|value| is_readable_name(value))
        .map(str::to_string);
    let family = cached
        .as_ref()
        .map(|entry| entry.family.clone())
        .unwrap_or_else(|| infer_family(&local_id));
    fresh.entries.insert(
        id.clone(),
        HeaderCacheEntry {
            size_bytes,
            modified_ms: stamp,
            role,
            quant: quant.clone(),
            family: family.clone(),
            layer_count,
            context_length,
            metadata_available,
            general: general.clone(),
            display_name: display_name.clone(),
            params_label: params_label.clone(),
            organization: organization.clone(),
            architecture: architecture.clone(),
        },
    );


    let metadata_unavailable_reason = if !metadata_available {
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

    Ok(ModelLibraryEntry {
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
        quant,
        family,
        role,
        display_name,
        params_label,
        organization,
        architecture,
        general_name,
        general_basename,
        is_mmproj: role == ModelRole::Mmproj,
        is_embedding_candidate: role == ModelRole::Embedding,
        layer_count,
        context_length,
        metadata_available,
        read_only: root.kind == crate::model_storage::ModelRootKind::Additional,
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
    })
}

#[cfg(test)]
fn relative_model_id(paths: &CodeDwellerPaths, path: &Path) -> CommandResult<String> {
    crate::model_storage::model_id_for_file(paths, path).ok_or_else(|| {
        CommandError::ModelControlFailed(format!("model file is outside configured roots: {}", path.display()))
    })
}

fn catalog_model_id_for_file(paths: &CodeDwellerPaths, path: &Path) -> CommandResult<String> {
    let canonical = path.canonicalize()
        .map_err(|error| CommandError::ModelControlFailed(format!("resolve downloaded model: {error}")))?;
    let key = crate::model_storage::canonical_path_key(&canonical);
    discover_model_files(paths)?.into_iter().find(|model| model.key == key)
        .map(|model| model.id).ok_or_else(|| {
        CommandError::ModelControlFailed("Downloaded model is not in the local library.".into())
    })
}

/// What a file in the models folder actually is.
///
/// The folder holds more than chat models: vision projectors, speculative
/// draft modules and embedding models all live alongside them, and all of them
/// used to appear in the model lists as if you could hold a conversation with
/// one. Each has its own selector in the local settings, so the lists show only
/// `Llm` and the selectors read the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelRole {
    Llm,
    /// Multimodal projector, paired with a vision model.
    Mmproj,
    /// Speculative-decoding draft module: `mtp-`, `dflash-`, `dspark-`.
    Draft,
    Embedding,
}

/// Apply tensor-directory evidence to models whose metadata looks like a
/// standalone LLM. Detached MTP files can copy the full parent's metadata.
/// This runs only on a cache miss; ordinary embedded MTP models stay LLMs.
fn classify_model_file(id: &str, path: &Path, info: Option<&crate::gguf::GgufModelInfo>) -> ModelRole {
    let role = classify_model(
        id,
        info.and_then(|info| info.architecture.as_deref()),
        info.and_then(|info| info.general.model_type.as_deref()),
        info.and_then(|info| info.block_count),
    );
    if role == ModelRole::Llm && info.is_some() && crate::gguf::has_only_mtp_blocks(path) == Some(true) {
        ModelRole::Draft
    } else {
        role
    }
}

/// Classify a file from its GGUF metadata, falling back to the filename only
/// when there is no header to read.
///
/// The filename cannot do this job. `gemma-4-12B-it-MTP-Q8_0.gguf` reads like an
/// ordinary chat model and is a 4-layer speculative draft module; a real chat
/// model can carry `-MTP-` in the middle of its name because it *supports*
/// multi-token prediction. Header metadata identifies these common roles;
/// the file classifier additionally checks the tensor directory for detached
/// prediction heads that reuse the parent architecture:
///
/// - projectors declare `general.type = "mmproj"` and `general.architecture =
///   "clip"`;
/// - draft modules declare their own architecture — `gemma4-assistant`,
///   `dflash`, `dspark` — and carry a handful of layers;
/// - embedding models declare a BERT-family architecture.
///
/// Other files are provisional LLMs, subject to the tensor-directory check.
fn classify_model(
    id: &str,
    architecture: Option<&str>,
    model_type: Option<&str>,
    block_count: Option<u32>,
) -> ModelRole {
    // Written by the converter, and unambiguous where present.
    if model_type.is_some_and(|value| value.eq_ignore_ascii_case("mmproj")) {
        return ModelRole::Mmproj;
    }
    if let Some(arch) = architecture.map(str::to_ascii_lowercase) {
        if arch == "clip" || arch.starts_with("clip-") {
            return ModelRole::Mmproj;
        }
        // A draft module is a separate architecture from the model it drafts
        // for, and says so.
        if arch.ends_with("-assistant")
            || arch.ends_with("-draft")
            || arch.ends_with("-mtp")
            || matches!(arch.as_str(), "dflash" | "dspark" | "eagle" | "medusa")
        {
            return ModelRole::Draft;
        }
        if arch.contains("bert") || arch.contains("embed") {
            return ModelRole::Embedding;
        }
        // Real declared depth is provisional evidence of a chat model. The
        // file-level tensor check distinguishes copied parent metadata from
        // actual full models such as `Qwen3.8-27B-MTP` (65 layers).
        if block_count.is_some_and(|count| count > DRAFT_MAX_BLOCKS) {
            return ModelRole::Llm;
        }
        // A known architecture with almost no layers is a companion module
        // regardless of what it calls itself.
        if block_count.is_some_and(|count| count <= DRAFT_MAX_BLOCKS) {
            return ModelRole::Draft;
        }
    }

    // No readable header. Fall back to the filename, and only trust a leading
    // token — a marker in the middle of a name describes a capability, not a
    // role.
    classify_by_name(id)
}

/// Draft modules run a handful of layers; the smallest real chat models in
/// circulation run well above this.
const DRAFT_MAX_BLOCKS: u32 = 12;

fn classify_by_name(id: &str) -> ModelRole {
    let lower = id.to_ascii_lowercase();
    let stem = lower
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&lower)
        .trim_end_matches(".gguf");
    if lower.contains("mmproj") || lower.contains("mm-proj") {
        return ModelRole::Mmproj;
    }
    for prefix in ["mtp-", "dflash-", "dspark-", "draft-", "eagle-", "medusa-"] {
        if stem.starts_with(prefix) {
            return ModelRole::Draft;
        }
    }
    for marker in ["embed", "bge-", "gte-", "e5-", "minilm", "nomic"] {
        if stem.contains(marker) {
            return ModelRole::Embedding;
        }
    }
    ModelRole::Llm
}

/// `general.file_type`, the quantisation the converter recorded.
///
/// Filenames do not always carry the encoding — `Qwen3.6-27B-PRISM-PRO-DQ.gguf`
/// has none — and the header always does. Values are llama.cpp's `LLAMA_FTYPE`
/// enum.
fn quant_from_file_type(file_type: u32) -> Option<&'static str> {
    Some(match file_type {
        0 => "F32",
        1 => "F16",
        2 => "Q4_0",
        3 => "Q4_1",
        7 => "Q8_0",
        8 => "Q5_0",
        9 => "Q5_1",
        10 => "Q2_K",
        11 => "Q3_K_S",
        12 => "Q3_K_M",
        13 => "Q3_K_L",
        14 => "Q4_K_S",
        15 => "Q4_K_M",
        16 => "Q5_K_S",
        17 => "Q5_K_M",
        18 => "Q6_K",
        19 => "IQ2_XXS",
        20 => "IQ2_XS",
        21 => "Q2_K_S",
        22 => "IQ3_XS",
        23 => "IQ3_XXS",
        24 => "IQ1_S",
        25 => "IQ4_NL",
        26 => "IQ3_S",
        27 => "IQ3_M",
        28 => "IQ2_S",
        29 => "IQ2_M",
        30 => "IQ4_XS",
        31 => "IQ1_M",
        32 => "BF16",
        36 => "TQ1_0",
        37 => "TQ2_0",
        38 => "MXFP4",
        _ => return None,
    })
}

/// The measured bits per weight, for files that record their quantisation
/// nowhere.
///
/// `Hermes3.6-35B-A3B-...gguf` carries no quant token in its name and no
/// `general.file_type` in its header, so there is nothing to read. The file
/// size against the parameter count still says what it is — a 35B model in
/// 17.4 GB is a 4-bit build — and that is the thing you actually need in order
/// to tell two copies apart.
fn measured_bits_per_weight(size_bytes: u64, params_label: Option<&str>) -> Option<String> {
    let label = params_label?;
    // The total, not the MoE active count: "35B-A3B" is 35 billion on disk.
    let total = label.split('-').next()?.trim().to_ascii_uppercase();
    let digits = total.strip_suffix('B')?;
    let billions: f64 = digits.parse().ok()?;
    if billions <= 0.0 {
        return None;
    }
    let bits = (size_bytes as f64) * 8.0 / (billions * 1e9);
    // Outside this range the parameter count is wrong, not the arithmetic.
    (bits > 1.0 && bits < 17.0).then(|| format!("~{bits:.1} bpw"))
}

/// Words that are a file format or a build step, not a model name. A header
/// that offers one of these is offering nothing.
fn is_generic_name(value: &str) -> bool {
    let squashed = value.trim().to_ascii_lowercase().replace([' ', '-', '_'], "");
    matches!(
        squashed.as_str(),
        "safetensors"
            | "model"
            | "models"
            | "gguf"
            | "unquantized"
            | "quantized"
            | "merged"
            | "final"
            | "output"
            | "converted"
            | "hf"
            | "local"
    )
}

/// A parameter count a person can read.
///
/// `general.size_label` is sometimes written as the expert product for MoE
/// models — `256x2.6B` — which says nothing about the size of the thing you are
/// about to load. Where the name carries a plain count, prefer it.
fn params_label_for(id: &str, general: &crate::gguf::GgufGeneral) -> Option<String> {
    let from_name = size_token_from_name(id);
    match general.size_label.as_deref().map(str::trim) {
        Some(label) if !label.is_empty() => {
            let expert_product = label.contains('x') || label.contains('X');
            if expert_product {
                from_name.or_else(|| Some(label.to_string()))
            } else {
                Some(label.to_string())
            }
        }
        _ => from_name,
    }
}

/// `27B`, `35B-A3B`, `9B` — the size tokens as they appear in a filename.
fn size_token_from_name(id: &str) -> Option<String> {
    let stem = Path::new(id)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(id);
    let parts: Vec<&str> = stem.split('-').collect();
    let is_size = |part: &str| {
        let upper = part.to_ascii_uppercase();
        upper.len() <= 8
            && upper.ends_with('B')
            && upper[..upper.len() - 1]
                .chars()
                .all(|ch| ch.is_ascii_digit() || ch == '.')
            && upper.chars().next().is_some_and(|ch| ch.is_ascii_digit())
    };
    let index = parts.iter().position(|part| is_size(part))?;
    let total = parts[index].to_ascii_uppercase();
    // An MoE model states its active parameters right after the total.
    let active = parts.get(index + 1).filter(|part| {
        let upper = part.to_ascii_uppercase();
        upper.starts_with('A') && upper.ends_with('B') && upper.len() <= 6
    });
    Some(match active {
        Some(active) => format!("{total}-{}", active.to_ascii_uppercase()),
        None => total,
    })
}

/// A readable name for a model file.
///
/// The GGUF naming convention exists because filenames are unreliable, and the
/// converter writes the same information into the header as `general.name`,
/// `general.basename` and `general.size_label`. Prefer that; fall back to
/// tidying the filename only when the header has nothing to say.
fn display_name_for(id: &str, general: &crate::gguf::GgufGeneral) -> String {
    if let Some(name) = general.name.as_deref().filter(|value| is_readable_name(value)) {
        return name.to_string();
    }
    if let Some(base) = general.basename.as_deref().filter(|value| is_readable_name(value)) {
        let base = prettify(base);
        return match general.size_label.as_deref() {
            Some(size) if !base.to_ascii_lowercase().contains(&size.to_ascii_lowercase()) => {
                format!("{base} {size}")
            }
            _ => base,
        };
    }
    prettify(
        Path::new(id)
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or(id),
    )
}

/// Some converters write a content hash into `general.name`. A name that is
/// nothing but hex digits is not a name.
fn is_readable_name(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_generic_name(trimmed) {
        return false;
    }
    !(trimmed.len() >= 24 && trimmed.chars().all(|ch| ch.is_ascii_hexdigit()))
}

/// Strip the parts of a filename that are not the name: the quantisation, and
/// the separators standing in for spaces.
fn prettify(stem: &str) -> String {
    // Split on '-' only. '.' is a version separator as often as a field
    // separator ("Qwopus3.6"), and '_' holds quant tokens together ("Q8_0") —
    // splitting either leaves debris behind once the quant is dropped.
    let words: Vec<String> = stem
        .split('-')
        .filter(|part| !part.is_empty() && quant_token(part).is_none())
        .map(|part| part.replace('_', " "))
        .collect();
    if words.is_empty() {
        return stem.to_string();
    }
    words.join(" ")
}

/// The publisher, from the header where the converter recorded it and from the
/// download folder otherwise — models land in `<org>/<repo>/file.gguf`.
fn organization_for(id: &str, general: &crate::gguf::GgufGeneral) -> Option<String> {
    if let Some(org) = general.organization.as_deref().filter(|value| !value.trim().is_empty()) {
        return Some(org.trim().to_string());
    }
    let mut parts = id.split(['/', '\\']).filter(|part| !part.is_empty());
    let first = parts.next()?;
    // A file sitting directly in the models folder, or in the catch-all
    // `local` folder, has no publisher to report.
    if parts.next().is_none() || first.eq_ignore_ascii_case("local") {
        return None;
    }
    Some(first.to_string())
}

/// The quantisation, read out of the filename.
///
/// This used to return the first token starting with `Q`, which for
/// `Qwen3.8-27B-MTP-Q4_K_M` is `QWEN3` — the model name in the quant field, on
/// every Qwen and Qwopus in the library. A quant token is `Q` or `IQ` followed
/// by a digit, or one of the float types; the last one in the name wins, since
/// the convention puts the encoding at the end.
fn infer_quant(id: &str) -> String {
    let stem = Path::new(id)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(id);
    stem.split(['-', '.', ' ', '/', '\\'])
        .filter_map(quant_token)
        .next_back()
        .unwrap_or_else(|| "GGUF".to_string())
}

/// `Q4_K_M`, `IQ4_XS`, `Q8_0`, `BF16`, `MXFP4` — but never `QWEN3`.
fn quant_token(part: &str) -> Option<String> {
    let upper = part.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let digit_at = |index: usize| bytes.get(index).is_some_and(u8::is_ascii_digit);
    let looks_quantised = (bytes.first() == Some(&b'Q') && digit_at(1))
        || (upper.starts_with("IQ") && digit_at(2))
        || upper.starts_with("MXFP")
        || matches!(upper.as_str(), "F16" | "F32" | "BF16" | "F64");
    looks_quantised.then_some(upper)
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
    let query = query.trim().to_ascii_lowercase();
    curated_explorer_results(hardware)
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
    cursor: Option<&str>,
) -> CommandResult<HuggingFaceExplorerPage> {
    if query.trim().is_empty() {
        return Ok(HuggingFaceExplorerPage {
            results: explorer_results(query, fit_vram_only, hardware),
            next_cursor: None,
        });
    }
    match search_huggingface_api(query, fit_vram_only, hardware, cursor).await {
        Ok(page)
            if !page.results.is_empty() || page.next_cursor.is_some() || cursor.is_some() =>
        {
            Ok(page)
        }
        Ok(_) | Err(_) if cursor.is_none() => Ok(HuggingFaceExplorerPage {
            results: explorer_results(query, fit_vram_only, hardware),
            next_cursor: None,
        }),
        Err(error) => Err(error),
        Ok(page) => Ok(page),
    }
}

async fn search_huggingface_api(
    query: &str,
    fit_vram_only: bool,
    hardware: &ModelHardwareSummary,
    cursor: Option<&str>,
) -> CommandResult<HuggingFaceExplorerPage> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(HuggingFaceExplorerPage {
            results: Vec::new(),
            next_cursor: None,
        });
    }
    let client = hf_client();
    let request = if let Some(next_page) = cursor {
        let url = reqwest::Url::parse(next_page).map_err(|error| {
            CommandError::ModelControlFailed(format!("invalid HuggingFace next-page URL: {error}"))
        })?;
        let valid_page = url.scheme() == "https"
            && url.host_str() == Some("huggingface.co")
            && url.path() == "/api/models"
            && url
                .query_pairs()
                .any(|(key, value)| key == "search" && value == query)
            && url
                .query_pairs()
                .any(|(key, value)| key == "filter" && value == "gguf")
            && url
                .query_pairs()
                .any(|(key, value)| key == "limit" && value == "20");
        if !valid_page {
            return Err(CommandError::ModelControlFailed(
                "invalid HuggingFace next-page URL".to_string(),
            ));
        }
        client.get(url)
    } else {
        client
            .get("https://huggingface.co/api/models")
            .query(&[
                ("search", query),
                ("filter", "gguf"),
                ("sort", "downloads"),
                ("direction", "-1"),
                ("limit", "20"),
            ])
    };
    let response = request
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
    let next_cursor = next_huggingface_page(&response);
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
    }
    Ok(HuggingFaceExplorerPage { results, next_cursor })
}

fn next_huggingface_page(response: &reqwest::Response) -> Option<String> {
    let link = response.headers().get(reqwest::header::LINK)?.to_str().ok()?;
    let next = link
        .split(',')
        .find(|part| {
            let lower = part.to_ascii_lowercase();
            lower.contains("rel=\"next\"") || lower.contains("rel=next")
        })?;
    let start = next.find('<')? + 1;
    let end = next[start..].find('>')? + start;
    let url = reqwest::Url::parse(&next[start..end]).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("huggingface.co")
        || url.path() != "/api/models"
    {
        return None;
    }
    Some(url.to_string())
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
    let info_response = crate::huggingface::send(client
        .get(format!("https://huggingface.co/api/models/{repo}"))
        .timeout(Duration::from_secs(10))).await?;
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
    let response = crate::huggingface::send(client
        .get(format!(
            "https://huggingface.co/api/models/{repo}/tree/main"
        ))
        .query(&[("recursive", "true")])
        .timeout(Duration::from_secs(10))).await?;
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
    let downloads = model.get("downloads").and_then(Value::as_u64).unwrap_or(0);
    let tags = model
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|tag| tag.to_ascii_lowercase())
        .collect::<Vec<_>>();
    HuggingFaceExplorerResult {
        id: stable_hf_id(repo, "gguf"),
        name,
        family,
        provider: provider.clone(),
        hf_org: provider,
        hf_repo: repo.to_string(),
        filename: String::new(),
        // A stranger's repo has no description we can honestly write. The card
        // has one; the row shows what we know — reach, recency, capabilities —
        // instead of a sentence that only says the search ran.
        description: String::new(),
        quantization: "GGUF".to_string(),
        size_bytes: 0,
        required_vram_gb,
        context_window: infer_context_length(repo),
        vision: tag_claims(&tags, VISION_TAGS) || repo_says(repo, &["llava", "vl", "vision"]),
        tools: tag_claims(&tags, TOOL_TAGS) || repo_says(repo, &["coder", "tools"]),
        reasoning: tag_claims(&tags, REASONING_TAGS) || repo_says(repo, &["reasoning", "thinking"]),
        fits_detected_vram: fits_detected_vram(required_vram_gb, hardware),
        source: "search".to_string(),
        quantizations: Vec::new(),
        downloads,
        likes: model.get("likes").and_then(Value::as_u64).unwrap_or(0),
        updated_at: model
            .get("lastModified")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

const VISION_TAGS: &[&str] = &["image-text-to-text", "vision", "multimodal", "image-to-text"];
const TOOL_TAGS: &[&str] = &["tool-use", "function-calling", "agent"];
const REASONING_TAGS: &[&str] = &["reasoning", "chain-of-thought"];

fn tag_claims(tags: &[String], wanted: &[&str]) -> bool {
    tags.iter()
        .any(|tag| wanted.iter().any(|needle| tag == needle))
}

/// Whole segments only.
///
/// This used to be `repo.contains("vl")`, which reads a vision encoder into
/// `vllm`, `owl` and every `Devlin` on the hub, and `contains("qwen3")` was
/// declaring every Qwen a reasoning model. A name is weak evidence at best;
/// as a substring it is not evidence at all.
fn repo_says(repo: &str, needles: &[&str]) -> bool {
    repo.to_ascii_lowercase()
        .split(['-', '_', '.', '/', ' '])
        .any(|part| needles.iter().any(|needle| part == *needle))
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
    serde_json::from_str::<Vec<RecommendedModelRaw>>(BUNDLED_RECOMMENDED_MODELS)
        .expect("bundled recommended-models.json must be valid")
}

fn recommended_result(
    raw: &RecommendedModelRaw,
    hardware: &ModelHardwareSummary,
) -> HuggingFaceExplorerResult {
    // Prefer the curated "recommended" quant, else the first listed quant.
    let chosen = raw
        .quantizations
        .iter()
        .find(|quant| quant.recommended)
        .or_else(|| raw.quantizations.first());
    let required_vram_gb = chosen.map(|quant| quant.vram_gb).unwrap_or(0.0);
    let quantization = chosen
        .map(|quant| quant.name.clone())
        .unwrap_or_else(|| "unknown".to_string());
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
        fits_detected_vram: fits_detected_vram(required_vram_gb, hardware),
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
        // A curated pick is vouched for by us, not by the hub's counters; those
        // arrive with the model card when the detail pane opens it.
        downloads: 0,
        likes: 0,
        updated_at: None,
    }
}

fn curated_explorer_results(hardware: &ModelHardwareSummary) -> Vec<HuggingFaceExplorerResult> {
    load_recommended_models_raw()
        .iter()
        .map(|raw| recommended_result(raw, hardware))
        .collect()
}

fn fits_detected_vram(required_vram_gb: f64, hardware: &ModelHardwareSummary) -> bool {
    if hardware.gpus.is_empty() || hardware.total_vram_mb == 0 {
        return true;
    }
    if !required_vram_gb.is_finite() || required_vram_gb <= 0.0 {
        return false;
    }
    // A repository-level size estimate is split by physical VRAM; reserve room
    // on every card for context and runtime buffers before calling it a likely fit.
    let required_bytes = required_vram_gb * 1_000_000_000.0;
    let reserve_bytes = 2.0 * 1024.0 * 1024.0 * 1024.0;
    hardware.gpus.iter().all(|gpu| {
        let share = gpu.vram_total_mb as f64 / hardware.total_vram_mb as f64;
        let free_mb = if gpu.vram_free_mb == 0 && gpu.vram_used_mb == 0 {
            gpu.vram_total_mb
        } else {
            gpu.vram_free_mb
        };
        required_bytes * share <= free_mb as f64 * 1024.0 * 1024.0 - reserve_bytes
    })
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
    pub(crate) fn has_unsettled_downloads(&self, paths: &CodeDwellerPaths) -> bool {
        let live = self.jobs.lock().map(|jobs| !jobs.is_empty()).unwrap_or(true);
        live || read_downloads(paths).iter().any(|progress| {
            matches!(progress.status.as_str(), "resolving" | "downloading" | "paused")
        })
    }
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

    /// Register a job for a `.part` a previous process left behind, paused, so
    /// pause/resume/cancel have something to act on. An id already running in
    /// this session wins — a live job must never be replaced by a snapshot of
    /// how it looked at boot.
    fn adopt_paused(&self, request: ModelDownloadRequest) {
        let Ok(mut jobs) = self.jobs.lock() else {
            return;
        };
        jobs.entry(request.download_id.clone()).or_insert_with(|| {
            Arc::new(DownloadJob {
                request,
                cancel: AtomicBool::new(false),
                pause: AtomicBool::new(true),
                active: AtomicBool::new(false),
            })
        });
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
    if let Some(part) = part_path_for(paths, &job.request) {
        let _ = fs::remove_file(part);
    }
    let mut progress = ModelDownloadProgress::resolving(&job.request);
    progress.status = "cancelled".to_string();
    emit_download_progress(app, paths, &progress);
    manager.remove(&job.request.download_id);
}

/// A `.part` file found on disk with no manifest entry naming it. It can be
/// listed and deleted, but not resumed: nothing records which repo it came
/// from. The id encodes its path under `models/` so cancelling one resolves
/// back to a file this scan actually saw, rather than to renderer-supplied text.
const ORPHAN_DOWNLOAD_PREFIX: &str = "orphan:";

fn orphan_download_id(paths: &CodeDwellerPaths, part: &Path) -> Option<String> {
    crate::model_storage::model_id_for_file(paths, part)
        .map(|id| format!("{ORPHAN_DOWNLOAD_PREFIX}{id}"))
}

/// Where a job's partial file lives, or `None` when the request does not name
/// a repo and file yet — a download interrupted while still resolving has no
/// `.part` to find.
fn part_path_for(paths: &CodeDwellerPaths, request: &ModelDownloadRequest) -> Option<PathBuf> {
    if request.download_id.starts_with(ORPHAN_DOWNLOAD_PREFIX) {
        return crate::model_storage::model_roots(paths).ok()?
            .into_iter()
            .filter(|root| root.kind != crate::model_storage::ModelRootKind::Additional)
            .flat_map(|root| collect_root_part_files(&root).into_iter().map(|(path, _)| path))
            .find(|path| {
                orphan_download_id(paths, path).as_deref() == Some(request.download_id.as_str())
            });
    }
    let repo = safe_hf_repo(&request.hf_repo).ok()?;
    let filename = safe_filename(request.filename.as_deref()?).ok()?;
    let root = crate::model_storage::download_directory(paths).ok()?;
    let part = model_download_dir(paths, &repo).ok()?.join(format!("{filename}.part"));
    // A manifest may name a missing partial; callers already handle that.
    // Existing files must not resolve outside the selected managed root.
    if fs::symlink_metadata(&part).is_ok() {
        crate::model_storage::validate_download_file(&part, &root).ok()?;
    }
    Some(part)
}

/// Every `.part` under the models tree, with the bytes already on disk.
fn collect_root_part_files(root: &crate::model_storage::ModelRoot) -> Vec<(PathBuf, u64)> {
    let Ok(canonical) = crate::model_storage::canonical_model_root(root) else { return Vec::new(); };
    collect_part_files(&root.path, &canonical)
}

fn collect_part_files(dir: &Path, canonical_root: &Path) -> Vec<(PathBuf, u64)> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let Ok(canonical) = path.canonicalize() else { continue; };
        if !crate::model_storage::within_model_root(&canonical, canonical_root) {
            continue;
        }
        if file_type.is_dir() {
            found.extend(collect_part_files(&path, canonical_root));
            continue;
        }
        let is_part = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("part"));
        if !is_part || !file_type.is_file() {
            continue;
        }
        if let Ok(metadata) = entry.metadata() {
            found.push((path, metadata.len()));
        }
    }
    found
}

fn request_from_progress(progress: &ModelDownloadProgress) -> ModelDownloadRequest {
    ModelDownloadRequest {
        download_id: progress.download_id.clone(),
        hf_repo: progress.hf_repo.clone().unwrap_or_default(),
        model_name: progress.model_name.clone(),
        quantization: progress.quantization.clone(),
        filename: Some(progress.filename.clone()).filter(|value| !value.is_empty()),
        size_bytes: Some(progress.total_bytes).filter(|value| *value > 0),
    }
}

fn paused_snapshot(
    request: &ModelDownloadRequest,
    downloaded: u64,
    total: u64,
) -> ModelDownloadProgress {
    let mut progress = ModelDownloadProgress::resolving(request);
    progress.status = "paused".to_string();
    // An orphan has no repo behind it. Saying so as absence rather than as an
    // empty string is what lets the viewer tell "cannot be resumed" from
    // "resume from this repo".
    progress.hf_repo = progress.hf_repo.filter(|repo| !repo.is_empty());
    progress.downloaded_bytes = downloaded;
    progress.total_bytes = total;
    progress.percent = if total > 0 {
        ((downloaded as f64 / total as f64) * 100.0).min(100.0)
    } else {
        0.0
    };
    progress
}

/// Rebuild the download list a previous session left behind.
///
/// The manifest and the `.part` files outlive the process; the job registry
/// does not. Without this, a download interrupted by a crash or a quit was
/// invisible on the next launch and `model_download_resume` had no handle to
/// act on, so 20 GB of a finished-but-for-the-last-megabyte file sat on disk
/// with no way to reach it. Every surviving `.part` comes back as a paused row
/// the viewer can resume or cancel; `stream_download` already continues from
/// whatever the file holds via a Range request.
///
/// Manifest entries whose `.part` is gone are dropped — the download either
/// completed or was cleaned up — and stray `.part` files nothing claims are
/// listed so they can be deleted rather than leaked.
pub(crate) fn rehydrate_downloads(
    paths: &CodeDwellerPaths,
    manager: &ModelDownloadManager,
) -> Vec<ModelDownloadProgress> {
    let mut snapshots = Vec::new();
    let mut claimed = HashSet::new();

    let mut records = read_downloads(paths);
    records.sort_by_key(|record| record.download_id.starts_with(ORPHAN_DOWNLOAD_PREFIX));
    for record in records {
        let request = request_from_progress(&record);
        let Some(part) = part_path_for(paths, &request) else {
            continue;
        };
        let Ok(metadata) = fs::metadata(&part) else {
            continue;
        };
        let Ok(canonical) = part.canonicalize() else { continue; };
        let first = claimed.insert(crate::model_storage::canonical_path_key(&canonical));
        if !first && request.download_id.starts_with(ORPHAN_DOWNLOAD_PREFIX) {
            manager.remove(&request.download_id);
            continue;
        }
        // A job streaming right now owns its own row. Rebuilding is for what
        // the last process left behind, and must never demote a live download
        // to paused or overwrite its progress with a manifest snapshot.
        if manager
            .handle(&request.download_id)
            .is_some_and(|job| job.active.load(Ordering::SeqCst))
        {
            snapshots.push(record);
            continue;
        }
        let downloaded = metadata.len();
        let total = record.total_bytes.max(downloaded);
        manager.adopt_paused(request.clone());
        snapshots.push(paused_snapshot(&request, downloaded, total));
    }

    let part_files = crate::model_storage::model_roots(paths).unwrap_or_default()
        .into_iter()
        .filter(|root| root.kind != crate::model_storage::ModelRootKind::Additional)
        .flat_map(|root| collect_root_part_files(&root))
        .collect::<Vec<_>>();
    for (part, downloaded) in part_files {
        let Ok(canonical) = part.canonicalize() else { continue; };
        if !claimed.insert(crate::model_storage::canonical_path_key(&canonical)) {
            continue;
        }
        let Some(download_id) = orphan_download_id(paths, &part) else {
            continue;
        };
        let name = part
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_else(|| download_id.clone());
        let request = ModelDownloadRequest {
            download_id,
            hf_repo: String::new(),
            model_name: name.clone(),
            quantization: None,
            filename: Some(name),
            size_bytes: None,
        };
        manager.adopt_paused(request.clone());
        snapshots.push(paused_snapshot(&request, downloaded, 0));
    }

    let _ = write_downloads(paths, &snapshots);
    snapshots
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

    emit_download_progress(app, paths, &ModelDownloadProgress::resolving(request));

    let client = hf_repository_client()?;
    let file = resolve_download_file(&client, &repo, request).await?;
    let filename = safe_filename(&file.path)?;
    let quant_fallback = infer_quant(&file.name);
    let dir = crate::model_storage::prepare_download_directory(paths, &repo)?;
    let target = dir.join(&filename);
    let part = dir.join(format!("{filename}.part"));
    let managed_root = crate::model_storage::download_directory(paths)?;
    crate::model_storage::validate_download_file(&part, &managed_root)?;
    crate::model_storage::validate_download_file(&target, &managed_root)?;
    adopt_legacy_part(paths, &filename, &part);
    crate::model_storage::validate_download_file(&part, &managed_root)?;

    let mut downloaded = fs::metadata(&part).map(|meta| meta.len()).unwrap_or(0);
    let url = hf_resolve_url(&repo, &file.path)?;
    let mut builder = client.get(&url);
    if downloaded > 0 {
        builder = builder.header("Range", format!("bytes={downloaded}-"));
    }
    let mut response = crate::huggingface::send(builder).await?;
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
        .map_err(|error| CommandError::ModelControlFailed(format!("read download body: {}", error.without_url())))?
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
    // The id the library will know this file by, which is its path under the
    // models folder — not its bare name.
    progress.model_id = Some(catalog_model_id_for_file(paths, &target)?);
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
        // MiMo is Xiaomi's model family, even when ggml-org publishes the
        // downloadable GGUF. The image is XiaomiMiMo's official HF org avatar.
        "xiaomimimo" | "mimo" => Some(include_bytes!("../resources/logos/xiaomimimo.webp")),
        "nvidia" | "nemotron" => Some(include_bytes!("../resources/logos/nvidia-color.png")),
        "alibaba" | "qwen" => Some(include_bytes!("../resources/logos/qwen-color.png")),
        "google deepmind" | "google" | "gemma" => {
            Some(include_bytes!("../resources/logos/gemma-color.png"))
        }
        "zhipu ai" => Some(include_bytes!("../resources/logos/zhipu-color.png")),
        "glm" => Some(include_bytes!("../resources/logos/zai.png")),
        "liquid ai" | "liquidai" | "liquid" => Some(include_bytes!("../resources/logos/liquid.png")),
        "anthropic" | "claude" => Some(include_bytes!("../resources/logos/claude-color.png")),
        // The ChatGPT Subscription card reuses the OpenAI logo.
        "openai" | "chatgpt" => Some(include_bytes!("../resources/logos/openai.png")),
        "cline" | "cline-pass" | "clinepass" | "cline pass" => {
            Some(include_bytes!("../../src/assets/cline.svg"))
        }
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
        "liquid ai" | "liquidai" | "liquid" => {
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
        // Brands that show up in local model names. lobe-icons ships all of
        // these; anything not listed still resolves through the publisher's
        // HuggingFace avatar.
        "meta" | "llama" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/meta-color.png")
        }
        "mistral" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/mistral-color.png")
        }
        "deepseek" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/deepseek-color.png")
        }
        "microsoft" | "phi" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/microsoft-color.png")
        }
        "cohere" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/cohere-color.png")
        }
        "moonshot" | "kimi" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/moonshot.png")
        }
        "minimax" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/minimax-color.png")
        }
        "yi" | "01-ai" => Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/yi-color.png"),
        "internlm" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/internlm-color.png")
        }
        "ibm" | "granite" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/ibm-color.png")
        }
        "falcon" | "tii" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/tii-color.png")
        }
        "nousresearch" | "hermes" => {
            Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/nousresearch.png")
        }
        "nomic" => Some("https://unpkg.com/@lobehub/icons-static-png@latest/dark/nomic-color.png"),
        _ => None,
    }
}

/// The lobehub static-PNG URL for an arbitrary brand slug.
///
/// `provider_logo_url` above is a curated map of the brands the app names
/// itself. Inference hosts are a different, open-ended set — OpenRouter routes
/// through 83 companies and adds more — so they get resolved by slug instead
/// of by a list somebody has to keep up to date. lobehub covers most of them
/// under exactly their OpenRouter slug (`deepinfra`, `novita`, `together`);
/// the ones it does not answer for fall through to the frontend's lettering.
/// Both spellings are tried, because the two catalogs disagree about hyphens:
/// OpenRouter routes to `z-ai` and lobehub files the same company under `zai`.
fn lobehub_slug_logo_urls(name: &str) -> Vec<String> {
    let hyphenated: String = name
        .to_ascii_lowercase()
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
        .collect();
    let bare = hyphenated.replace('-', "");
    [hyphenated, bare]
        .into_iter()
        .filter(|slug| !slug.is_empty())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(|slug| format!("https://unpkg.com/@lobehub/icons-static-png@latest/dark/{slug}.png"))
        .collect()
}

/// How long a "lobehub has no icon for this brand" answer stays believed.
///
/// Without this, every view of a routing table re-asks the CDN for the same
/// nine brands it has already said no to. With it forever, a host lobehub adds
/// next month would never appear. A week is short enough to pick up new icons
/// and long enough that the misses cost nothing day to day.
const LOGO_MISS_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

fn logo_miss_is_fresh(marker: &Path) -> bool {
    fs::metadata(marker)
        .and_then(|meta| meta.modified())
        .map(|modified| modified.elapsed().map(|age| age < LOGO_MISS_TTL).unwrap_or(false))
        .unwrap_or(false)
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

/// Bump when logo resolution changes what a given key resolves to, so entries
/// cached under the old rules — possibly holding a wrong logo — stop being
/// served. v2: local branding follows model identity over architecture, and
/// `liquid` resolves bundled instead of a stranger's avatar. v3: creator
/// avatars resolve through the org page's square `cdn-avatars` image; the
/// previous path stored the 1200×648 social-preview banner, which is mud at
/// logo size.
const LOGO_CACHE_KEY_VERSION: &str = "v3";

async fn fetch_provider_logo(
    paths: &CodeDwellerPaths,
    org: &str,
    provider: Option<&str>,
    family: Option<&str>,
) -> Option<String> {
    // Use the bundled Cline mark even when an older cache contains an avatar
    // or a recorded miss for this provider.
    if [family, provider, Some(org)].into_iter().flatten().any(|candidate| {
        matches!(candidate.to_ascii_lowercase().as_str(), "cline" | "cline-pass" | "clinepass" | "cline pass")
    }) {
        return bundled_provider_logo("cline").and_then(data_url_from_bytes);
    }
    let key_source = [family, provider, Some(org)]
        .into_iter()
        .flatten()
        .map(|part| part.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("-");
    let key = sanitize_logo_key(&format!("{LOGO_CACHE_KEY_VERSION}-{key_source}"));
    let dir = paths.cache.join("logos");
    let logo_path = dir.join(format!("{key}.png"));
    if logo_path.exists() {
        if let Some(data_url) = read_logo_data_url(&logo_path) {
            return Some(data_url);
        }
    }
    // A brand nothing has an icon for is answered from disk too, or a table of
    // two dozen hosts re-asks the CDN about the same misses on every view.
    let miss_path = dir.join(format!("{key}.miss"));
    if logo_miss_is_fresh(&miss_path) {
        return None;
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

    let mut curated = [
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

    // Provider cards only. A local model's `org` is its publisher — asking a
    // brand-icon CDN about "DavidAU" is a request that can only ever 404, and
    // the publisher's own avatar is the right answer for those.
    if is_provider_card {
        curated.extend(lobehub_slug_logo_urls(org));
    }

    let client = hf_client();
    // Local models lead with their creator's avatar; provider cards lead with
    // the curated brand and keep the organisation mark as the last resort.
    if !is_provider_card {
        if let Some(data_url) = fetch_org_avatar(&client, &logo_path, org).await {
            return Some(data_url);
        }
    }
    for url in &curated {
        if let Some(data_url) = fetch_and_cache_logo(&client, url, &logo_path).await {
            return Some(data_url);
        }
    }
    if is_provider_card {
        if let Some(data_url) = fetch_org_avatar(&client, &logo_path, org).await {
            return Some(data_url);
        }
    }
    let _ = fs::write(&miss_path, b"");
    None
}

/// Resolve a creator organisation's avatar into the logo cache.
///
/// The org's own page embeds its square profile avatar (the `cdn-avatars`
/// host) ahead of anything else, so that is the only HuggingFace avatar
/// source. If the page yields no real avatar, return None so the frontend
/// can render its clean lettering avatar fallback ("LO") rather than a
/// 1200×648 banner thumbnail.
async fn fetch_org_avatar(
    client: &reqwest::Client,
    logo_path: &Path,
    org: &str,
) -> Option<String> {
    let encoded = percent_encode_path_segment(org);
    let page_url = format!("https://huggingface.co/{encoded}");
    let page_response = client.get(&page_url).timeout(Duration::from_secs(5)).send().await.ok();
    if let Some(response) = page_response {
        if response.status().is_success() {
            if let Ok(html) = response.text().await {
                if let Some(avatar_url) = org_avatar_from_page(&html, org) {
                    if let Some(data_url) = fetch_and_cache_logo(client, &avatar_url, logo_path).await {
                        return Some(data_url);
                    }
                }
            }
        }
    }
    None
}

/// The org's own square avatar on its page.
///
/// The header image sits inside an `<a href="/{org}">`, and every HuggingFace
/// avatar lives on the `cdn-avatars` host. Prefer the one anchored to the
/// org's profile link; failing that, the first avatar URL on the page is
/// still the org's own — the header renders before any member list.
fn org_avatar_from_page(html: &str, org: &str) -> Option<String> {
    const AVATAR_CDN: &str = "https://cdn-avatars.huggingface.co/";

    let url_after = |from: usize| -> Option<String> {
        let window = html.get(from..)?;
        let start = from + window.find(AVATAR_CDN)?;
        let end = start + html.get(start..)?.find('"')?;
        Some(html[start..end].to_string())
    };

    let anchor = format!("href=\"/{}\"", percent_encode_path_segment(org));
    if let Some(anchor_at) = html.find(&anchor) {
        // Only accept an avatar found within a small window after the link,
        // so a later member's avatar cannot masquerade as the org mark.
        let limit = (anchor_at + 2_000).min(html.len());
        if html.is_char_boundary(limit) && html[anchor_at..limit].contains(AVATAR_CDN) {
            return url_after(anchor_at);
        }
    }
    url_after(0)
}

#[cfg(test)]
mod download_recovery_tests {
    use super::*;

    fn paths_in(root: &Path) -> CodeDwellerPaths {
        CodeDwellerPaths::from_roots(
            root.to_path_buf(),
            "test".to_string(),
            root.to_path_buf(),
        )
    }

    fn part_file(paths: &CodeDwellerPaths, repo: &str, filename: &str, bytes: usize) -> PathBuf {
        let dir = model_download_dir(paths, repo).unwrap();
        fs::create_dir_all(&dir).unwrap();
        let part = dir.join(format!("{filename}.part"));
        fs::write(&part, vec![0u8; bytes]).unwrap();
        part
    }

    fn manifest_entry(repo: &str, filename: &str, total: u64) -> ModelDownloadProgress {
        ModelDownloadProgress {
            download_id: format!("dl-{filename}"),
            status: "downloading".to_string(),
            downloaded_bytes: 1,
            total_bytes: total,
            percent: 0.0,
            eta_seconds: None,
            model_id: None,
            file_path: None,
            error: None,
            model_name: "Some Model".to_string(),
            filename: filename.to_string(),
            quantization: Some("Q6_K".to_string()),
            hf_repo: Some(repo.to_string()),
        }
    }

    /// The crash case: the process died mid-download, so the manifest still
    /// says "downloading" and the job registry is empty. What survives is the
    /// `.part`, and it must come back as a row that can be resumed.
    #[test]
    fn an_interrupted_download_returns_paused_and_sized_from_the_part_file() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_in(root.path());
        part_file(&paths, "TeichAI/Qwen3.8-27B", "model.gguf", 4096);
        write_downloads(
            &paths,
            &[manifest_entry("TeichAI/Qwen3.8-27B", "model.gguf", 8192)],
        )
        .unwrap();

        let manager = ModelDownloadManager::default();
        let restored = rehydrate_downloads(&paths, &manager);

        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].status, "paused");
        // Sized from the file on disk, not from the stale figure the manifest
        // was last able to write before the process went away.
        assert_eq!(restored[0].downloaded_bytes, 4096);
        assert_eq!(restored[0].total_bytes, 8192);
        assert_eq!(restored[0].percent, 50.0);
        // Resume needs a handle; without one the command is a silent no-op.
        assert!(manager.handle(&restored[0].download_id).is_some());
    }

    /// A finished (or cancelled) download leaves no `.part`. Its manifest row
    /// is stale and must not come back as a download that can never progress.
    #[test]
    fn a_manifest_row_whose_part_file_is_gone_is_dropped() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_in(root.path());
        write_downloads(&paths, &[manifest_entry("Org/Repo", "vanished.gguf", 10)]).unwrap();

        let manager = ModelDownloadManager::default();
        assert!(rehydrate_downloads(&paths, &manager).is_empty());
        // The reconciled list is written back, so the row does not return.
        assert!(read_downloads(&paths).is_empty());
    }

    /// A `.part` nothing claims is still a large file sitting in the models
    /// folder. It is listed so it can be deleted, and marked unresumable --
    /// no repo was ever recorded for it.
    #[test]
    fn a_stray_part_file_is_listed_so_it_can_be_cleared() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_in(root.path());
        let part = part_file(&paths, "Ghost/Forgotten", "orphan.gguf", 32);

        let manager = ModelDownloadManager::default();
        let restored = rehydrate_downloads(&paths, &manager);

        assert_eq!(restored.len(), 1);
        assert!(restored[0].download_id.starts_with(ORPHAN_DOWNLOAD_PREFIX));
        assert_eq!(restored[0].downloaded_bytes, 32);
        assert_eq!(restored[0].hf_repo, None);
        // The id round-trips back to the file this scan actually saw.
        let request = request_from_progress(&restored[0]);
        assert_eq!(part_path_for(&paths, &request), Some(part));
    }

    /// The same file must not appear twice: once from its manifest row and
    /// again as an orphan.
    #[test]
    fn a_claimed_part_file_is_not_also_reported_as_a_stray() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_in(root.path());
        part_file(&paths, "Org/Repo", "model.gguf", 64);
        write_downloads(&paths, &[manifest_entry("Org/Repo", "model.gguf", 128)]).unwrap();

        let manager = ModelDownloadManager::default();
        let restored = rehydrate_downloads(&paths, &manager);

        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].download_id, "dl-model.gguf");
    }

    /// Cancelling used to delete `models/<file>.part` while downloads land in
    /// `models/<org>/<repo>/`, so the partial file it meant to remove stayed
    /// on disk and came back as an orphan on the next launch.
    #[test]
    fn the_part_path_follows_the_org_repo_layout_downloads_actually_use() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_in(root.path());
        let request = ModelDownloadRequest {
            download_id: "dl-1".to_string(),
            hf_repo: "TeichAI/Qwen3.8-27B".to_string(),
            model_name: "Qwen".to_string(),
            quantization: None,
            filename: Some("model.gguf".to_string()),
            size_bytes: None,
        };
        assert_eq!(
            part_path_for(&paths, &request),
            Some(paths.models.join("TeichAI").join("Qwen3.8-27B").join("model.gguf.part")),
        );
    }

    #[test]
    fn custom_download_root_keeps_part_recovery_and_managed_model_ids() {
        let fixture = tempfile::tempdir().unwrap();
        let paths = paths_in(fixture.path());
        let downloads = fixture.path().join("external-drive");
        fs::create_dir_all(&downloads).unwrap();
        crate::model_storage::set_download_directory(
            &paths, Some(downloads.to_string_lossy().into_owned()), false,
        ).unwrap();
        let part = part_file(&paths, "Org/Repo", "big.gguf", 64);
        assert!(crate::path_safety::contains(&downloads, &part));
        let request = ModelDownloadRequest {
            download_id: "dl-big.gguf".into(),
            hf_repo: "Org/Repo".into(),
            model_name: "Big".into(),
            quantization: None,
            filename: Some("big.gguf".into()),
            size_bytes: None,
        };
        assert_eq!(part_path_for(&paths, &request), Some(part.clone()));
        write_downloads(&paths, &[manifest_entry("Org/Repo", "big.gguf", 128)]).unwrap();
        let manager = ModelDownloadManager::default();
        let restored = rehydrate_downloads(&paths, &manager);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].status, "paused");
        assert_eq!(restored[0].downloaded_bytes, 64);
        assert!(manager.has_unsettled_downloads(&paths));
        assert!(crate::model_storage::set_download_directory(&paths, None, manager.has_unsettled_downloads(&paths)).is_err());
        let id = relative_model_id(&paths, &part).unwrap();
        assert!(id.starts_with("@cdw-root/"));
        assert!(id.ends_with("/Org/Repo/big.gguf.part"));
    }

    /// Rebuilding runs on every state read, so it must be harmless while a
    /// download is streaming: the live row survives untouched rather than
    /// being demoted to paused and written back over its own progress.
    #[test]
    fn a_streaming_download_keeps_its_live_row() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_in(root.path());
        part_file(&paths, "Org/Repo", "model.gguf", 16);
        let mut record = manifest_entry("Org/Repo", "model.gguf", 100);
        record.downloaded_bytes = 90;
        record.percent = 90.0;
        write_downloads(&paths, &[record]).unwrap();

        let manager = ModelDownloadManager::default();
        let job = manager.insert(request_from_progress(&manifest_entry(
            "Org/Repo",
            "model.gguf",
            100,
        )));
        job.active.store(true, Ordering::SeqCst);

        let restored = rehydrate_downloads(&paths, &manager);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].status, "downloading");
        assert_eq!(restored[0].downloaded_bytes, 90);
    }

    /// A download running right now is newer than any snapshot of how it
    /// looked at boot; adopting must not overwrite its live handle.
    #[test]
    fn adopting_never_replaces_a_job_this_session_already_started() {
        let manager = ModelDownloadManager::default();
        let live = ModelDownloadRequest {
            download_id: "dl-1".to_string(),
            hf_repo: "Org/Repo".to_string(),
            model_name: "Live".to_string(),
            quantization: None,
            filename: Some("model.gguf".to_string()),
            size_bytes: None,
        };
        manager.insert(live.clone());
        let mut stale = live.clone();
        stale.model_name = "Stale".to_string();
        manager.adopt_paused(stale);

        let job = manager.handle("dl-1").unwrap();
        assert_eq!(job.request.model_name, "Live");
        assert!(!job.pause.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod logo_tests {
    use super::*;

    // OpenRouter and lobehub disagree about hyphens for the same company, so a
    // host slug is asked for under both spellings or Z.AI — the one host whose
    // cache behaviour started this whole thing — renders as lettering.
    #[test]
    fn a_host_slug_is_asked_for_with_and_without_its_hyphens() {
        let urls = lobehub_slug_logo_urls("z-ai");
        assert!(urls.iter().any(|url| url.ends_with("/zai.png")), "{urls:?}");
        assert!(urls.iter().any(|url| url.ends_with("/z-ai.png")), "{urls:?}");

        // A slug with no hyphen has one spelling, not two identical ones.
        assert_eq!(lobehub_slug_logo_urls("deepinfra").len(), 1);
        assert!(lobehub_slug_logo_urls("").is_empty());
    }

    /// Every brand key the frontend's `MODEL_CREATOR_BRANDS`, `LOCAL_BRANDS`
    /// and `ARCH_BRANDS` tables can emit that is expected to resolve through
    /// the curated icon CDN must exist here. A key that falls through used to
    /// send the renderer to the HuggingFace avatar of whoever happened to own
    /// that handle — `liquid` resolved to a stranger before this map knew it.
    /// (Creator keys without a CDN icon ride the org-avatar path instead; see
    /// `AVATAR_RESOLVED_CREATOR_KEYS`.)
    const FRONTEND_LOCAL_LOGO_KEYS: &[&str] = &[
        "qwen",
        "gemma",
        "meta",
        "mistral",
        "deepseek",
        "nvidia",
        "glm",
        "microsoft",
        "openai",
        "anthropic",
        "xai",
        "cohere",
        "falcon",
        "ibm",
        "yi",
        "internlm",
        "minimax",
        "moonshot",
        "liquid",
        "nousresearch",
        "nomic",
    ];

    #[test]
    fn every_frontend_local_logo_key_resolves_to_a_curated_url() {
        for key in FRONTEND_LOCAL_LOGO_KEYS {
            assert!(
                provider_logo_url(key).is_some(),
                "provider_logo_url cannot resolve {key:?}"
            );
        }
    }

    /// Creators the curated icon CDN does not carry resolve through their
    /// HuggingFace org avatar instead — a stable, legitimate source. The key
    /// must survive sanitising unchanged so the avatar URL it builds is
    /// exactly the creator's organisation.
    const AVATAR_RESOLVED_CREATOR_KEYS: &[&str] = &["ornith-ai", "nex-agi", "thinkingmachines"];

    #[test]
    fn avatar_resolved_creator_keys_reach_the_right_organisation() {
        for key in AVATAR_RESOLVED_CREATOR_KEYS {
            // Deliberately outside the curated maps — these ride the avatar path.
            assert!(bundled_provider_logo(key).is_none(), "{key:?}");
            assert!(provider_logo_url(key).is_none(), "{key:?}");
            assert_eq!(&sanitize_logo_key(key), key, "{key:?}");
        }
    }

    #[test]
    fn org_page_without_avatar_yields_no_fallback_logo() {
        let page_with_only_banner = concat!(
            "<html><head>",
            "<meta property=\"og:image\" content=\"https://cdn-thumbnails.huggingface.co/social-thumbnails/test-org.png\" />",
            "</head><body>",
            "<div>No avatar mark here</div>",
            "</body></html>"
        );
        assert!(org_avatar_from_page(page_with_only_banner, "test-org").is_none());
    }

    /// The org page's own header avatar wins — a square `cdn-avatars` image
    /// anchored to the profile link, not the wide social-preview banner.
    #[test]
    fn org_page_avatar_extraction_prefers_the_anchored_square_mark() {
        let page = concat!(
            "<html><head>",
            "<meta property=\"og:image\" content=\"https://cdn-thumbnails.huggingface.co/social-thumbnails/test-org.png\" />",
            "</head><body>",
            "<a href=\"/test-org\" title=\"Test Org\"><img alt=\"\" src=\"https://cdn-avatars.huggingface.co/v1/production/uploads/org-avatar.png\"/></a>",
            // A member avatar appears later on the page.
            "<span><img src=\"https://cdn-avatars.huggingface.co/v1/production/uploads/member.jpeg\"/></span>",
            "</body></html>"
        );
        assert_eq!(
            org_avatar_from_page(page, "test-org").as_deref(),
            Some("https://cdn-avatars.huggingface.co/v1/production/uploads/org-avatar.png")
        );
        // No anchored link (layout drift): the first avatar URL is still the
        // org's own — the header renders before any member list.
        let mut drifted = page.to_string();
        drifted = drifted.replace("<a href=\"/test-org\" title=\"Test Org\">", "<div>");
        assert_eq!(
            org_avatar_from_page(&drifted, "test-org").as_deref(),
            Some("https://cdn-avatars.huggingface.co/v1/production/uploads/org-avatar.png")
        );
        // An unrelated page yields nothing.
        assert!(org_avatar_from_page("<html><body>nothing here</body></html>", "test-org").is_none());
    }

    #[test]
    fn non_image_bytes_are_never_accepted_or_cached_as_logos() {
        let html = b"<html>401 page</html>";
        assert!(detect_image_mime(html).is_none());
        assert!(data_url_from_bytes(html).is_none());
        let png = [0x89u8, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 1];
        assert_eq!(detect_image_mime(&png), Some("image/png"));
        let data = data_url_from_bytes(&png).expect("png becomes a data url");
        assert!(data.starts_with("data:image/png;base64,"), "{data}");
    }

    /// Live check of the whole avatar chain — network required, so it only
    /// runs when asked for (`CODE_DWELLER_TEST_LOGOS=1 cargo test logo_tests`).
    /// This is the test the previous fix lacked: constructing a URL string was
    /// proven while the endpoint itself returned 401 HTML. Asserts the org's
    /// square avatar resolves, never the wide social-preview banner.
    #[test]
    fn live_creator_avatars_return_usable_images() {
        if std::env::var("CODE_DWELLER_TEST_LOGOS").as_deref() != Ok("1") {
            return;
        }
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(async {
            let client = hf_client();
            for org in ["ornith-ai", "nex-agi", "meta-models", "thinkingmachines"] {
                // The page must advertise the square avatar.
                let page_url = format!("https://huggingface.co/{org}");
                let html = client
                    .get(&page_url)
                    .send()
                    .await
                    .expect("org page request")
                    .text()
                    .await
                    .expect("org page body");
                let avatar_url = org_avatar_from_page(&html, org).expect("avatar on page");
                assert!(
                    avatar_url.starts_with("https://cdn-avatars.huggingface.co/"),
                    "{org}: {avatar_url} is not a real avatar"
                );
                let response = client.get(&avatar_url).send().await.expect("request");
                assert!(response.status().is_success(), "{org}: {}", response.status());
                let content_type = response
                    .headers()
                    .get("content-type")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                assert!(content_type.starts_with("image/"), "{org}: {content_type}");
                let bytes = response.bytes().await.expect("bytes");
                assert!(
                    detect_image_mime(&bytes).is_some(),
                    "{org}: {} bytes are not a supported image",
                    bytes.len()
                );
            }
        });
    }

    /// Live end-to-end check of `fetch_provider_logo` itself — the exact
    /// acceptance path: creator key → avatar resolution → image bytes →
    /// cached file → data URL. Network required; run with
    /// `CODE_DWELLER_TEST_LOGOS=1`.
    #[test]
    fn live_fetch_provider_logo_resolves_creators_end_to_end() {
        if std::env::var("CODE_DWELLER_TEST_LOGOS").as_deref() != Ok("1") {
            return;
        }
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(async {
            let root = std::env::temp_dir().join(format!("cd-logo-e2e-{}", std::process::id()));
            let cache = root.join("cache");
            let paths = crate::paths::CodeDwellerPaths {
                data_root: root.clone(),
                source: "test".into(),
                source_root: root.clone(),
                sessions: root.join("sessions"),
                models: root.join("models"),
                memory: root.join("memory"),
                knowledge: root.join("knowledge"),
                skills: root.join("skills"),
                commands: root.join("commands"),
                plugins: root.join("plugins"),
                plugins_data: root.join("plugins-data"),
                builtin_skills: Vec::new(),
                snapshots: root.join("snapshots"),
                logs: root.join("logs"),
                config: root.join("config"),
                boot: root.join("boot"),
                cavemen: root.join("cavemen"),
                cache: cache.clone(),
                pulse: root.join("pulse"),
                tasks: root.join("tasks"),
                souls: root.join("souls"),
                the_cave: root.join("the-cave"),
            };
            for org in ["ornith-ai", "nex-agi"] {
                let result = fetch_provider_logo(&paths, org, None, None).await;
                let data_url = result.unwrap_or_else(|| panic!("{org}: no logo resolved"));
                assert!(
                    data_url.starts_with("data:image/"),
                    "{org}: {data_url} is not an image data URL"
                );
                // The resolved bytes were cached for offline runs. Real org
                // avatars are often WebP — any decodable image is accepted,
                // but the wide social-preview banner must not be what landed.
                let key = sanitize_logo_key(&format!("{LOGO_CACHE_KEY_VERSION}-{org}"));
                let cached = cache.join("logos").join(format!("{key}.png"));
                let bytes = fs::read(&cached).unwrap_or_else(|_| panic!("{org}: not cached at {}", cached.display()));
                let mime = detect_image_mime(&bytes)
                    .unwrap_or_else(|| panic!("{org}: cached bytes are not a supported image"));
                assert_ne!(mime, "image/svg+xml", "{org}: svg is not a resolved avatar");
                // And a second call is served from that cache.
                let again = fetch_provider_logo(&paths, org, None, None).await;
                assert_eq!(again.as_deref(), Some(data_url.as_str()), "{org}: cache replay differs");
            }
            let _ = fs::remove_dir_all(root);
        });
    }

    #[test]
    fn liquid_resolves_offline_through_the_bundled_logo() {
        // The exact alias the frontend emits, not just "liquid ai"/"liquidai".
        assert!(bundled_provider_logo("liquid").is_some());
        assert!(provider_logo_url("liquid").is_some());
    }

    #[test]
    fn xiaomi_mimo_brand_logo_is_bundled_and_valid_offline() {
        let source = bundled_provider_logo("xiaomimimo").expect("official XiaomiMiMo avatar bundled");
        assert_eq!(detect_image_mime(source), Some("image/webp"));
        let data = data_url_from_bytes(source).expect("MiMo logo is a valid image");
        assert!(data.starts_with("data:image/webp;base64,"));
        assert_eq!(bundled_provider_logo("mimo"), Some(source));
    }

    #[tokio::test]
    async fn cline_logo_aliases_ignore_cached_wrong_logos_and_misses() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(root.path().to_path_buf());
        let cache = paths.cache.join("logos");
        fs::create_dir_all(&cache).unwrap();
        let expected = data_url_from_bytes(bundled_provider_logo("cline").unwrap()).unwrap();
        for alias in ["cline", "cline-pass", "clinepass", "cline pass"] {
            let key = sanitize_logo_key(&format!("{LOGO_CACHE_KEY_VERSION}-provider-{alias}-{alias}"));
            fs::write(cache.join(format!("{key}.png")), bundled_provider_logo("openai").unwrap()).unwrap();
            fs::write(cache.join(format!("{key}.miss")), b"old miss").unwrap();
            let logo = fetch_provider_logo(&paths, alias, Some(alias), Some("provider")).await;
            assert_eq!(logo.as_deref(), Some(expected.as_str()), "{alias}");
        }
    }

    #[test]
    fn unknown_keys_still_fall_through() {
        assert!(bundled_provider_logo("davidau").is_none());
        assert!(provider_logo_url("davidau").is_none());
    }

    /// The cache key version is part of the resolution contract: when the
    /// semantics change, old entries — possibly holding a wrong logo fetched
    /// under the previous rules — must stop being served.
    #[test]
    fn logo_cache_keys_are_versioned_past_v1() {
        assert_ne!(LOGO_CACHE_KEY_VERSION, "v1");
        let source = sanitize_logo_key(&format!("{LOGO_CACHE_KEY_VERSION}-liquid"));
        assert!(source.starts_with(&format!("{}-", LOGO_CACHE_KEY_VERSION)));
        assert!(!source.starts_with("v1"));
        // v3 exists because the banner-shaped thumbnails cached under v2 were
        // wrong for the logo slot; they must not be served again.
        assert!(LOGO_CACHE_KEY_VERSION >= "v3");
    }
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

pub(crate) fn safe_hf_repo(repo: &str) -> CommandResult<String> {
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

/// Where a download lands: `models/<org>/<repo>/`.
///
/// It used to land in the models root under its bare name. `mmproj-F16.gguf`
/// is the name dozens of unrelated repos give their projector, so the second
/// vision model you downloaded silently overwrote the first one's encoder —
/// and now that a projector comes down with its model automatically, that
/// stopped being a rare coincidence.
///
/// The rest of the app was already written for this layout: `collect_models`
/// walks subdirectories, and `organization_for` reads the publisher out of
/// `<org>/<repo>/file.gguf`. Flat downloads were the outlier, and they showed
/// no publisher because of it. `safe_hf_repo` has already guaranteed the two
/// segments are alphanumeric with no traversal.
fn model_download_dir(paths: &CodeDwellerPaths, repo: &str) -> CommandResult<PathBuf> {
    Ok(repo.split('/')
        .fold(crate::model_storage::download_directory(paths)?, |dir, part| dir.join(part)))
}

/// A download paused before the layout changed left its `.part` in the models
/// root. Resuming 20 GB should not start over because the folder moved.
fn adopt_legacy_part(paths: &CodeDwellerPaths, filename: &str, part: &Path) {
    if part.exists() {
        return;
    }
    // The legacy flat layout is only part of the original managed root.
    // Switching download directories must never migrate someone else's part.
    if !part.starts_with(&paths.models) { return; }
    let legacy = paths.models.join(format!("{filename}.part"));
    if legacy.exists() && crate::model_storage::validate_download_file(&legacy, &paths.models).is_ok() {
        let _ = fs::rename(&legacy, part);
    }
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

#[cfg(test)]
mod role_tests {
    use super::*;

    #[test]
    fn library_reclassifies_detached_mtp_without_hiding_embedded_models_or_shards() {
        fn string(bytes: &mut Vec<u8>, text: &str) {
            bytes.extend_from_slice(&(text.len() as u64).to_le_bytes());
            bytes.extend_from_slice(text.as_bytes());
        }
        fn fixture(path: &Path, tensors: &[&str], split: bool) {
            let mut bytes = b"GGUF".to_vec();
            bytes.extend_from_slice(&3u32.to_le_bytes());
            bytes.extend_from_slice(&(tensors.len() as u64).to_le_bytes());
            bytes.extend_from_slice(&(if split { 5u64 } else { 4u64 }).to_le_bytes());
            for (key, value) in [("general.architecture", "qwen4exp"), ("general.type", "model")] {
                string(&mut bytes, key);
                bytes.extend_from_slice(&8u32.to_le_bytes());
                string(&mut bytes, value);
            }
            for (key, value) in [("qwen4exp.block_count", 41u32), ("qwen4exp.nextn_predict_layers", 1)] {
                string(&mut bytes, key);
                bytes.extend_from_slice(&4u32.to_le_bytes());
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            if split {
                string(&mut bytes, "split.count");
                bytes.extend_from_slice(&2u32.to_le_bytes());
                bytes.extend_from_slice(&2u16.to_le_bytes());
            }
            for name in tensors {
                string(&mut bytes, name);
                bytes.extend_from_slice(&1u32.to_le_bytes()); // dimensions
                bytes.extend_from_slice(&32u64.to_le_bytes()); // shape
                bytes.extend_from_slice(&8u32.to_le_bytes()); // Q8_0
                bytes.extend_from_slice(&0u64.to_le_bytes()); // offset
            }
            fs::write(path, bytes).unwrap();
        }

        let dir = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(dir.path().join("data"));
        fs::create_dir_all(&paths.models).unwrap();
        let heads = ["output.weight", "token_embd.weight", "blk.40.attn_q.weight", "blk.40.nextn.eh_proj.weight"];
        // A filename without an MTP marker must still be classified by its tensors.
        fixture(&paths.models.join("renamed-Q8_0.gguf"), &heads, false);
        fixture(&paths.models.join("mtp-full-Q8_0.gguf"), &["blk.0.attn_q.weight", "blk.40.nextn.eh_proj.weight"], false);
        fixture(&paths.models.join("shard-Q8_0.gguf"), &heads, true);

        let check = |models: Vec<ModelLibraryEntry>| {
            assert_eq!(models.len(), 3);
            for model in models {
                let expected = if model.id == "renamed-Q8_0.gguf" { ModelRole::Draft } else { ModelRole::Llm };
                assert_eq!(model.role, expected, "{}", model.id);
            }
        };
        check(list_models(&paths).unwrap());
        let mut stale = read_header_cache(&paths);
        stale.version = HEADER_CACHE_VERSION - 1;
        stale.entries.get_mut("renamed-Q8_0.gguf").unwrap().role = ModelRole::Llm;
        write_header_cache(&paths, &stale);
        check(list_models(&paths).unwrap());
        assert_eq!(read_header_cache(&paths).version, HEADER_CACHE_VERSION);
        check(list_models(&paths).unwrap()); // warm-cache path
    }

    /// Every case here is a real file out of a real models folder, with the
    /// header values it actually declares. The filename alone cannot separate
    /// rows 3 and 4 — that is the point of classifying on the header.
    #[test]
    fn header_evidence_separates_models_from_their_companions() {
        let cases: &[(&str, Option<&str>, Option<&str>, Option<u32>, ModelRole)] = &[
            // A projector says so outright.
            (
                "local/mmproj-F32/mmproj-F32.gguf",
                Some("clip"),
                Some("mmproj"),
                None,
                ModelRole::Mmproj,
            ),
            // Draft modules declare their own architecture and a few layers.
            (
                "local/mtp-gemma-4-31B-it/mtp-gemma-4-31B-it.gguf",
                Some("gemma4-assistant"),
                Some("model"),
                Some(4),
                ModelRole::Draft,
            ),
            (
                "local/Muse-Glimmer-30B-UD-Q4_K_XL/dflash-kquant.gguf",
                Some("dflash"),
                Some("model"),
                Some(5),
                ModelRole::Draft,
            ),
            // Reads like an ordinary chat model, is a 4-layer draft module.
            (
                "local/gemma-4-12B-it-MTP-Q8_0/gemma-4-12B-it-MTP-Q8_0.gguf",
                Some("gemma4-assistant"),
                Some("model"),
                Some(4),
                ModelRole::Draft,
            ),
            // Carries -MTP- in its name and is a 65-layer chat model.
            (
                "local/Qwen3.8-27B-MTP-Q4_K_M/Qwen3.8-27B-MTP-Q4_K_M.gguf",
                Some("qwen35"),
                Some("model"),
                Some(65),
                ModelRole::Llm,
            ),
            (
                "local/Muse-Glimmer-30B-UD-Q4_K_XL/Muse-Glimmer-30B-UD-Q4_K_XL.gguf",
                Some("muse-glimmer"),
                Some("model"),
                Some(52),
                ModelRole::Llm,
            ),
            (
                "local/ornith-1.0-9b-Q8_0/ornith-1.0-9b-Q8_0.gguf",
                Some("qwen35"),
                Some("model"),
                Some(32),
                ModelRole::Llm,
            ),
        ];
        for (id, arch, kind, blocks, expected) in cases {
            assert_eq!(
                classify_model(id, *arch, *kind, *blocks),
                *expected,
                "{id}"
            );
        }
    }

    #[test]
    fn without_a_header_only_a_leading_marker_counts() {
        // A marker in the middle of a name describes a capability.
        assert_eq!(
            classify_model("local/Qwen3.8-27B-MTP-Q4_K_M.gguf", None, None, None),
            ModelRole::Llm
        );
        assert_eq!(
            classify_model("local/mtp-gemma-4-31B-it.gguf", None, None, None),
            ModelRole::Draft
        );
        assert_eq!(
            classify_model("local/mmproj-F32.gguf", None, None, None),
            ModelRole::Mmproj
        );
    }

    #[test]
    fn the_header_name_beats_the_filename() {
        let general = crate::gguf::GgufGeneral {
            name: Some("Qwen3.8 27B".to_string()),
            basename: Some("Qwen3.8".to_string()),
            size_label: Some("27B".to_string()),
            ..Default::default()
        };
        assert_eq!(
            display_name_for("local/Qwen3.8-27B-MTP-Q4_K_M.gguf", &general),
            "Qwen3.8 27B"
        );
        // A content hash is not a name.
        let hashed = crate::gguf::GgufGeneral {
            name: Some("F22041Be82998A006C9Fde642C7900Fb42Aff94E".to_string()),
            basename: Some("Qwopus3.6".to_string()),
            size_label: Some("27B".to_string()),
            ..Default::default()
        };
        assert_eq!(display_name_for("x/y.gguf", &hashed), "Qwopus3.6 27B");
        // No header at all: tidy the filename and drop the quantisation.
        assert_eq!(
            display_name_for(
                "local/ornith-1.0-9b-Q8_0/ornith-1.0-9b-Q8_0.gguf",
                &crate::gguf::GgufGeneral::default()
            ),
            "ornith 1.0 9b"
        );
    }

    #[test]
    fn a_size_label_written_as_an_expert_product_gives_way_to_the_name() {
        let moe = crate::gguf::GgufGeneral {
            size_label: Some("256x2.6B".to_string()),
            ..Default::default()
        };
        assert_eq!(
            params_label_for("local/Qwopus3.6-35B-A3B-v1-Q4_K_M.gguf", &moe).as_deref(),
            Some("35B-A3B")
        );
        // A plain label is already the answer.
        let plain = crate::gguf::GgufGeneral {
            size_label: Some("27B".to_string()),
            ..Default::default()
        };
        assert_eq!(
            params_label_for("local/Qwen3.8-27B-Q4_K_M.gguf", &plain).as_deref(),
            Some("27B")
        );
        // No header at all: read it off the name.
        assert_eq!(
            params_label_for(
                "local/ornith-1.0-9b-Q8_0.gguf",
                &crate::gguf::GgufGeneral::default()
            )
            .as_deref(),
            Some("9B")
        );
    }

    #[test]
    fn a_file_format_is_not_a_model_name() {
        let junk = crate::gguf::GgufGeneral {
            name: Some("SafeTensors".to_string()),
            ..Default::default()
        };
        assert_eq!(
            display_name_for("local/OpenAI_GPT-OSS-120B_Pruned_REAP_58B.IQ4_XS.gguf", &junk),
            "OpenAI GPT OSS 120B Pruned REAP 58B.IQ4 XS"
        );
    }

    #[test]
    fn the_header_names_the_quant_when_the_filename_does_not() {
        assert_eq!(quant_from_file_type(15), Some("Q4_K_M"));
        assert_eq!(quant_from_file_type(7), Some("Q8_0"));
        assert_eq!(quant_from_file_type(30), Some("IQ4_XS"));
        assert_eq!(quant_from_file_type(9999), None);
        // The filename still wins where it says something.
        assert_eq!(infer_quant("local/Qwen3.6-27B-PRISM-PRO-DQ.gguf"), "GGUF");
    }

    #[test]
    fn the_publisher_comes_from_the_header_or_the_download_folder() {
        let empty = crate::gguf::GgufGeneral::default();
        assert_eq!(
            organization_for("DavidAU/MN-GRAND-23.5B/MN-GRAND.gguf", &empty).as_deref(),
            Some("DavidAU")
        );
        // The catch-all folder is not a publisher, and neither is the root.
        assert_eq!(organization_for("local/ornith/ornith.gguf", &empty), None);
        assert_eq!(organization_for("Qwen3.8-27B.gguf", &empty), None);
    }

    #[test]
    fn quantisation_is_read_from_the_end_not_the_first_q_word() {
        // `infer_quant` used to return the first token starting with Q, which
        // for these is the model name.
        assert_eq!(infer_quant("local/Qwen3.8-27B-MTP-Q4_K_M.gguf"), "Q4_K_M");
        assert_eq!(infer_quant("local/Qwopus3.6-27B-Coder-MTP-Q5_K_M.gguf"), "Q5_K_M");
        assert_eq!(infer_quant("local/ornith-1.0-9b-Q8_0.gguf"), "Q8_0");
        assert_eq!(
            infer_quant("local/OpenAI_GPT-OSS-120B_Pruned_REAP_58B-SafeTensors.IQ4_XS.gguf"),
            "IQ4_XS"
        );
        assert_eq!(
            infer_quant("local/Muse-Glimmer-30B-UD-Q4_K_XL.gguf"),
            "Q4_K_XL"
        );
    }

    #[test]
    fn capability_claims_need_a_whole_word() {
        // `contains("vl")` read a vision encoder into every repo with those two
        // letters anywhere in it.
        assert!(repo_says("Qwen/Qwen3-VL-8B-GGUF", &["vl"]));
        assert!(!repo_says("someone/vllm-runner-GGUF", &["vl"]));
        assert!(!repo_says("someone/Devlin-7B-GGUF", &["vl"]));
        assert!(tag_claims(
            &["image-text-to-text".to_string()],
            VISION_TAGS
        ));
        assert!(!tag_claims(&["text-generation".to_string()], VISION_TAGS));
    }

    #[test]
    fn the_model_card_reads_the_header_numbers_the_hub_already_parsed() {
        let info = serde_json::json!({
            "downloads": 872_724,
            "likes": 39,
            "lastModified": "2026-08-17T10:00:00.000Z",
            "tags": ["gguf", "image-text-to-text"],
            "pipeline_tag": "text-generation",
            "cardData": { "license": "apache-2.0" },
            "gguf": { "architecture": "qwen3moe", "total": 30_500_000_000u64, "context_length": 262_144 }
        });
        let card = model_card_from_info("qwen/qwen3.8-27b", &info, None);
        assert_eq!(card.architecture.as_deref(), Some("qwen3moe"));
        assert_eq!(card.parameters, Some(30_500_000_000));
        assert_eq!(card.context_length, Some(262_144));
        assert_eq!(card.license.as_deref(), Some("apache-2.0"));
        assert_eq!(card.downloads, 872_724);
    }

    #[test]
    fn a_card_starts_at_its_prose_not_its_front_matter() {
        let body = strip_front_matter(
            "---
license: apache-2.0
tags:
  - gguf
---

# Qwen3.8 27B

Compact.",
        );
        assert!(body.starts_with("# Qwen3.8 27B"));
        assert!(!body.contains("license:"));
        // No front matter is not an error.
        assert!(strip_front_matter("# Plain
").starts_with("# Plain"));
    }
}

#[cfg(test)]
mod recommended_catalog_tests {
    #[test]
    fn bundled_explorer_picks_deserialize_without_fabricated_quantization() {
        let models = super::load_recommended_models_raw();
        assert_eq!(models.len(), 20);
        assert_eq!(models.first().unwrap().hf_repo, "BoldingBuilds/orcarouter_GLM-5.3-Flash-Uncensored-GGUF");
        assert_eq!(models.last().unwrap().hf_repo, "orcarouter/Hy4-flash-abliterated-GGUF");
        assert!(models.iter().all(|model| model.quantizations.is_empty()));
        assert!(models.iter().all(|model| model.context_window == 0));
        assert!(models.iter().all(|model| model.hf_repo.starts_with(&format!("{}/", model.hf_org))));
    }
}
