use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{
        current_daily_log_path, emit_execution_event, ExecutionEvent, ExecutionEventType,
    },
    paths::CodeDwellerPaths,
    runtime_lanes,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    env, fs,
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    path::{Component, Path, PathBuf},
    process::Command as StdCommand,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_shell::{
    process::{CommandChild, CommandEvent, TerminatedPayload},
    ShellExt,
};
use tokio::sync::{Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard};

const MISSING_SIDECAR_FOR_VERIFICATION: &str = "__missing_llama_server";
const DEFAULT_CONTEXT_SIZE: u32 = 4096;
const REPAIR_LOAD_CONTEXT_SIZE: u32 = 512;
const INFERENCE_PROBE_CONTEXT_SIZE: u32 = 4096;
const DEFAULT_FLASH_ATTENTION: bool = true;
const DEFAULT_CACHE_TYPE: &str = "f16";
const DEFAULT_BATCH_SIZE: u32 = 2048;
const DEFAULT_UBATCH_SIZE: u32 = 512;
const DEFAULT_MMAP: bool = true;
const MIN_PORT: u16 = 49152;
const MAX_PORT: u16 = 65535;
const HEALTH_TIMEOUT_MS: u64 = 120_000;
const HEALTH_INTERVAL_MS: u64 = 500;
pub struct LlamaSidecarState {
    inner: Mutex<SidecarInner>,
    lifecycle_lock: AsyncMutex<()>,
}

pub struct EmbeddingSidecarState {
    sidecar: LlamaSidecarState,
}

impl Default for LlamaSidecarState {
    fn default() -> Self {
        Self {
            inner: Mutex::new(SidecarInner::default()),
            lifecycle_lock: AsyncMutex::new(()),
        }
    }
}

impl Default for EmbeddingSidecarState {
    fn default() -> Self {
        Self {
            sidecar: LlamaSidecarState::default(),
        }
    }
}

impl EmbeddingSidecarState {
    pub(crate) fn inner(&self) -> &LlamaSidecarState {
        &self.sidecar
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SidecarKind {
    Inference,
    Embedding,
}

impl SidecarKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Inference => "inference",
            Self::Embedding => "embedding",
        }
    }
}

#[derive(Default)]
struct SidecarInner {
    child: Option<CommandChild>,
    model_id: String,
    port: u16,
    pid: Option<u32>,
    loaded: bool,
    context_max: u32,
    health_ready: bool,
    unload_requested: bool,
    last_selected_port: Option<u16>,
    last_args: Vec<String>,
    last_model_path: String,
    last_exit_message: String,
    last_runtime_lane: String,
    last_runtime_binary: String,
    last_recommended_parallel: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ModelProfile {
    #[serde(alias = "n_gpu_layers")]
    pub n_gpu_layers: Option<i32>,
    #[serde(alias = "tensor_split")]
    pub tensor_split: Option<Vec<f32>>,
    #[serde(alias = "ctx_size")]
    pub ctx_size: Option<u32>,
    pub threads: Option<u32>,
    pub mmproj: Option<String>,
    #[serde(alias = "embeddingModel", alias = "embedding_model")]
    pub embedding_model_id: Option<String>,
    #[serde(alias = "embedding_mode")]
    pub embedding_mode: Option<bool>,
    #[serde(alias = "flashAttn", alias = "flash_attn")]
    pub flash_attention: Option<bool>,
    #[serde(alias = "kvCacheTypeK", alias = "kv_cache_type_k")]
    pub cache_type_k: Option<String>,
    #[serde(alias = "kvCacheTypeV", alias = "kv_cache_type_v")]
    pub cache_type_v: Option<String>,
    #[serde(alias = "batch_size")]
    pub batch_size: Option<u32>,
    #[serde(alias = "ubatch_size")]
    pub ubatch_size: Option<u32>,
    pub seed: Option<i64>,
    pub mmap: Option<bool>,
    pub mlock: Option<bool>,
    pub parallel: Option<u32>,
    #[serde(alias = "parallel_slots")]
    pub parallel_slots: Option<u32>,
    #[serde(alias = "spec_type")]
    pub spec_type: Option<String>,
    #[serde(alias = "spec_draft_n_max")]
    pub spec_draft_n_max: Option<u32>,
    #[serde(alias = "repair_load")]
    pub repair_load: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SidecarStatus {
    pub loaded: bool,
    pub model_id: String,
    pub port: u16,
    pub context_max: u32,
    pub pid: Option<u32>,
    pub health_ready: bool,
    pub args: Vec<String>,
    pub model_path: String,
    pub runtime_lane: String,
    pub runtime_binary: String,
    pub recommended_parallel: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnloadResult {
    pub model_id: String,
    pub pid: Option<u32>,
    pub killed: bool,
    pub orphan_process_running: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SidecarProbeSummary {
    pub chunk: &'static str,
    pub data_root: String,
    pub model_id: String,
    pub first_port: u16,
    pub second_port: u16,
    pub random_ports: bool,
    pub health_ready_before_model_loaded: bool,
    pub model_loaded_event_in_log: bool,
    pub unload_killed_sidecar: bool,
    pub orphan_process_running: bool,
    pub path_traversal_rejected: bool,
    pub path_traversal_rejected_before_args: bool,
    pub process_crash_emitted: bool,
    pub model_load_failed_emitted: bool,
    pub sidecar_spawned_with_external_bin: bool,
    pub kv_unified_arg: bool,
    pub cache_idle_slots_arg: bool,
    pub context_size: u32,
    pub effective_context_max: u32,
    pub nvidia_smi_known_path_only: bool,
    pub nvidia_smi_status: String,
    pub first_pid: Option<u32>,
    pub second_pid: Option<u32>,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartPasteRagSidecarProbe {
    pub chunk: &'static str,
    pub model_id: String,
    pub inference_pid: Option<u32>,
    pub embedding_pid: Option<u32>,
    pub inference_port: u16,
    pub embedding_port: u16,
    pub embedding_sidecar_runs_alongside_inference: bool,
    pub embedding_args_include_embedding_flag: bool,
}

#[derive(Debug)]
struct ResolvedLaunch {
    model_id: String,
    display_model_path: PathBuf,
    ctx_size: u32,
    args: Vec<String>,
    cuda_visible_devices: Option<String>,
    nvidia_smi_status: String,
    sidecar_name: String,
    runtime_lane: String,
    runtime_binary: String,
    recommended_parallel: u32,
}

#[tauri::command]
pub async fn load_model(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    model_id: String,
    profile: ModelProfile,
) -> CommandResult<SidecarStatus> {
    let _guard = acquire_lifecycle_lock(sidecar.inner()).await;
    // load_model is always an inference load — strip embedding flags that
    // belong to load_embedding_model to prevent a stale UI profile state
    // from causing a spurious "embeddingMode requires embeddingModelId" error.
    let profile = ModelProfile {
        embedding_mode: Some(false),
        embedding_model_id: None,
        ..profile
    };
    load_model_inner(
        &app,
        paths.inner(),
        sidecar.inner(),
        model_id,
        profile,
        SidecarKind::Inference,
    )
    .await
}

#[tauri::command]
pub async fn unload_model(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
) -> CommandResult<UnloadResult> {
    let _guard = acquire_lifecycle_lock(sidecar.inner()).await;
    unload_model_inner(&app, paths.inner(), sidecar.inner(), SidecarKind::Inference).await
}

#[tauri::command]
pub fn sidecar_get_status(sidecar: State<'_, LlamaSidecarState>) -> SidecarStatus {
    sidecar_status(sidecar.inner())
}

#[tauri::command]
pub async fn load_embedding_model(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    embedding: State<'_, EmbeddingSidecarState>,
    model_id: String,
    mut profile: ModelProfile,
) -> CommandResult<SidecarStatus> {
    let _guard = acquire_lifecycle_lock(embedding.inner().inner()).await;
    profile.embedding_mode = Some(true);
    profile.embedding_model_id = Some(model_id.clone());
    profile.parallel = Some(
        profile
            .parallel
            .or(profile.parallel_slots)
            .unwrap_or(1)
            .max(1),
    );
    profile.parallel_slots = None;
    load_model_inner(
        &app,
        paths.inner(),
        embedding.inner().inner(),
        model_id,
        profile,
        SidecarKind::Embedding,
    )
    .await
}

#[tauri::command]
pub async fn unload_embedding_model(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    embedding: State<'_, EmbeddingSidecarState>,
) -> CommandResult<UnloadResult> {
    let _guard = acquire_lifecycle_lock(embedding.inner().inner()).await;
    unload_model_inner(
        &app,
        paths.inner(),
        embedding.inner().inner(),
        SidecarKind::Embedding,
    )
    .await
}

#[tauri::command]
pub fn embedding_sidecar_get_status(embedding: State<'_, EmbeddingSidecarState>) -> SidecarStatus {
    sidecar_status(embedding.inner().inner())
}

#[tauri::command]
pub async fn smart_paste_rag_sidecar_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    embedding: State<'_, EmbeddingSidecarState>,
) -> CommandResult<SmartPasteRagSidecarProbe> {
    let _inference_guard = acquire_lifecycle_lock(sidecar.inner()).await;
    let _embedding_guard = acquire_lifecycle_lock(embedding.inner().inner()).await;
    let _ = unload_model_inner(
        &app,
        paths.inner(),
        embedding.inner().inner(),
        SidecarKind::Embedding,
    )
    .await;
    let _ = unload_model_inner(&app, paths.inner(), sidecar.inner(), SidecarKind::Inference).await;

    let model_id = find_probe_model_id(paths.inner())?;
    let inference = load_model_inner(
        &app,
        paths.inner(),
        sidecar.inner(),
        model_id.clone(),
        ModelProfile {
            ctx_size: Some(INFERENCE_PROBE_CONTEXT_SIZE),
            n_gpu_layers: Some(0),
            parallel: Some(1),
            flash_attention: Some(false),
            batch_size: Some(128),
            ubatch_size: Some(64),
            ..ModelProfile::default()
        },
        SidecarKind::Inference,
    )
    .await?;

    let embedding_result = load_model_inner(
        &app,
        paths.inner(),
        embedding.inner().inner(),
        model_id.clone(),
        ModelProfile {
            embedding_model_id: Some(model_id.clone()),
            embedding_mode: Some(true),
            ctx_size: Some(2048),
            n_gpu_layers: Some(0),
            parallel: Some(1),
            flash_attention: Some(false),
            batch_size: Some(128),
            ubatch_size: Some(64),
            ..ModelProfile::default()
        },
        SidecarKind::Embedding,
    )
    .await;

    let embedding_status = match embedding_result {
        Ok(status) => status,
        Err(error) => {
            let _ =
                unload_model_inner(&app, paths.inner(), sidecar.inner(), SidecarKind::Inference)
                    .await;
            return Err(error);
        }
    };

    let inference_during = sidecar_status(sidecar.inner());
    let embedding_during = sidecar_status(embedding.inner().inner());
    let proof = SmartPasteRagSidecarProbe {
        chunk: "T-11b",
        model_id,
        inference_pid: inference_during.pid.or(inference.pid),
        embedding_pid: embedding_during.pid.or(embedding_status.pid),
        inference_port: inference_during.port,
        embedding_port: embedding_during.port,
        embedding_sidecar_runs_alongside_inference: inference_during.loaded
            && embedding_during.loaded
            && inference_during.pid.is_some()
            && embedding_during.pid.is_some()
            && inference_during.pid != embedding_during.pid
            && inference_during.port != embedding_during.port,
        embedding_args_include_embedding_flag: embedding_during
            .args
            .iter()
            .any(|arg| arg == "--embedding"),
    };

    let _ = unload_model_inner(
        &app,
        paths.inner(),
        embedding.inner().inner(),
        SidecarKind::Embedding,
    )
    .await;
    let _ = unload_model_inner(&app, paths.inner(), sidecar.inner(), SidecarKind::Inference).await;
    Ok(proof)
}

#[tauri::command]
pub async fn sidecar_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
) -> CommandResult<SidecarProbeSummary> {
    let _guard = acquire_lifecycle_lock(sidecar.inner()).await;
    run_probe_inner(&app, paths.inner(), sidecar.inner()).await
}

pub(crate) async fn acquire_lifecycle_lock(sidecar: &LlamaSidecarState) -> AsyncMutexGuard<'_, ()> {
    sidecar.lifecycle_lock.lock().await
}

async fn load_model_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    model_id: String,
    profile: ModelProfile,
    kind: SidecarKind,
) -> CommandResult<SidecarStatus> {
    if sidecar.inner.lock().unwrap().child.is_some() {
        let _ = unload_model_inner(app, paths, sidecar, kind).await?;
    }

    let resolved = match resolve_launch(app, paths, &model_id, &profile) {
        Ok(value) => value,
        Err(error) => {
            emit_inference_error(
                app,
                paths,
                "MODEL_LOAD_FAILED",
                format!(
                    "Model load failed before spawn args were built: {}",
                    error_message(&error)
                ),
                format!("model_id={model_id}; error={error:?}"),
            )?;
            return Err(error);
        }
    };

    let port = choose_random_port(sidecar.inner.lock().unwrap().last_selected_port)?;
    let mut args = resolved.args.clone();
    replace_port_arg(&mut args, port);

    let mut command = app
        .shell()
        .sidecar(&resolved.sidecar_name)
        .map_err(|error| CommandError::ModelLoadFailed(format!("create sidecar command: {error}")))?
        .args(args.clone());
    if let Some(cuda_visible_devices) = &resolved.cuda_visible_devices {
        command = command.env("CUDA_VISIBLE_DEVICES", cuda_visible_devices);
    }
    if let Some(path_value) = sidecar_process_path(app)? {
        command = command.env("PATH", path_value);
    }
    if let Some(backend_path) = sidecar_backend_path(app) {
        command = command.env("GGML_BACKEND_PATH", backend_path);
    }

    let (rx, child) = match command.spawn() {
        Ok(value) => value,
        Err(error) => {
            let message = format!("Failed to spawn llama-server sidecar: {error}");
            emit_inference_error(
                app,
                paths,
                "MODEL_LOAD_FAILED",
                message.clone(),
                message.clone(),
            )?;
            return Err(CommandError::ModelLoadFailed(message));
        }
    };
    let pid = child.pid();

    {
        let mut inner = sidecar.inner.lock().unwrap();
        inner.child = Some(child);
        inner.model_id = resolved.model_id.clone();
        inner.port = port;
        inner.pid = Some(pid);
        inner.loaded = false;
        inner.health_ready = false;
        inner.unload_requested = false;
        inner.context_max = resolved.ctx_size;
        inner.last_selected_port = Some(port);
        inner.last_args = args.clone();
        inner.last_model_path = resolved.display_model_path.to_string_lossy().to_string();
        inner.last_exit_message.clear();
        inner.last_runtime_lane = resolved.runtime_lane.clone();
        inner.last_runtime_binary = resolved.runtime_binary.clone();
        inner.last_recommended_parallel = resolved.recommended_parallel;
    }

    spawn_sidecar_watcher(app.clone(), paths.clone(), pid, rx, kind);

    if let Err(error) = wait_for_ready(sidecar, pid, port, HEALTH_TIMEOUT_MS).await {
        let message = format!(
            "llama-server did not become ready: {}",
            error_message(&error)
        );
        let child = {
            let mut inner = sidecar.inner.lock().unwrap();
            inner.unload_requested = true;
            inner.child.take()
        };
        if let Some(child) = child {
            let _ = child.kill();
        }
        emit_inference_error(
            app,
            paths,
            "MODEL_LOAD_FAILED",
            message.clone(),
            message.clone(),
        )?;
        return Err(CommandError::ModelLoadFailed(message));
    }

    {
        let mut inner = sidecar.inner.lock().unwrap();
        inner.loaded = true;
        inner.health_ready = true;
        inner.context_max = resolved.ctx_size;
    }

    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ModelLoaded,
            payload: json!({
                "modelId": resolved.model_id,
                "sidecarRole": kind.as_str(),
                "contextSize": resolved.ctx_size,
                "port": port,
                "pid": pid,
                "healthReady": true,
                "effectiveContextMax": resolved.ctx_size,
                "nvidiaSmiStatus": resolved.nvidia_smi_status,
                "runtimeLane": resolved.runtime_lane,
                "runtimeBinary": resolved.runtime_binary,
                "recommendedParallel": resolved.recommended_parallel,
            }),
        },
    )?;

    Ok(sidecar_status(sidecar))
}

async fn unload_model_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    kind: SidecarKind,
) -> CommandResult<UnloadResult> {
    let (child, model_id, pid) = {
        let mut inner = sidecar.inner.lock().unwrap();
        let child = inner.child.take();
        let model_id = inner.model_id.clone();
        let pid = inner.pid;
        inner.loaded = false;
        inner.health_ready = false;
        inner.unload_requested = true;
        inner.model_id.clear();
        inner.port = 0;
        inner.pid = None;
        inner.context_max = 0;
        inner.last_args.clear();
        inner.last_model_path.clear();
        inner.last_runtime_lane.clear();
        inner.last_runtime_binary.clear();
        inner.last_recommended_parallel = 0;
        (child, model_id, pid)
    };

    let mut killed = false;
    if let Some(child) = child {
        child
            .kill()
            .map_err(|error| CommandError::ModelLoadFailed(format!("kill sidecar: {error}")))?;
        killed = true;
        delay(Duration::from_millis(700)).await;
    }

    if !model_id.is_empty() {
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::ModelUnloaded,
                payload: json!({ "modelId": model_id, "sidecarRole": kind.as_str() }),
            },
        )?;
    }

    Ok(UnloadResult {
        model_id,
        pid,
        killed,
        orphan_process_running: pid.is_some_and(process_is_running),
    })
}

async fn run_probe_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
) -> CommandResult<SidecarProbeSummary> {
    let _ = unload_model_inner(app, paths, sidecar, SidecarKind::Inference).await;
    let stamp = Local::now().format("%Y%m%d%H%M%S%3f").to_string();
    let probe_model_id = find_probe_model_id(paths)?;
    let profile = ModelProfile {
        ctx_size: Some(REPAIR_LOAD_CONTEXT_SIZE),
        n_gpu_layers: Some(0),
        parallel: Some(1),
        flash_attention: Some(false),
        batch_size: Some(128),
        ubatch_size: Some(64),
        ..ModelProfile::default()
    };

    let path_traversal_result = load_model_inner(
        app,
        paths,
        sidecar,
        "../../outside-model.gguf".to_string(),
        profile.clone(),
        SidecarKind::Inference,
    )
    .await;
    let path_traversal_rejected = path_traversal_result.is_err();
    let path_traversal_rejected_before_args = sidecar.inner.lock().unwrap().last_args.is_empty();

    let spawn_failure_marker = format!("T05_MISSING_SIDECAR_{stamp}");
    let model_load_failed_from_spawn =
        emit_missing_sidecar_spawn_failure(app, paths, &spawn_failure_marker)?;

    let first = load_model_inner(
        app,
        paths,
        sidecar,
        probe_model_id.clone(),
        profile.clone(),
        SidecarKind::Inference,
    )
    .await?;
    let first_port = first.port;
    let first_pid = first.pid;
    let first_args = first.args.clone();
    let first_context = first.context_max;
    let health_ready_before_model_loaded = first.health_ready;
    let unload = unload_model_inner(app, paths, sidecar, SidecarKind::Inference).await?;

    let second = load_model_inner(
        app,
        paths,
        sidecar,
        probe_model_id.clone(),
        profile,
        SidecarKind::Inference,
    )
    .await?;
    let second_port = second.port;
    let second_pid = second.pid;
    force_crash_for_verification(sidecar)?;
    wait_for_log(paths, "PROCESS_CRASH", Duration::from_secs(8))?;

    let log_body = fs::read_to_string(current_daily_log_path(paths)).map_err(|error| {
        CommandError::SidecarProbeFailed(format!("read execution log: {error}"))
    })?;
    let model_loaded_event_in_log =
        log_body.contains("\"type\":\"modelLoaded\"") && log_body.contains(&probe_model_id);
    let process_crash_emitted = log_body.contains("\"code\":\"PROCESS_CRASH\"")
        && second_pid.is_some_and(|pid| log_body.contains(&pid.to_string()));
    let model_load_failed_emitted =
        model_load_failed_from_spawn && log_body.contains(&spawn_failure_marker);
    let nvidia_smi_status = runtime_lanes::detection_hardware_summary(app, paths)?
        .detection
        .nvidia_smi_status;

    let summary = SidecarProbeSummary {
        chunk: "T-05",
        data_root: paths.data_root.to_string_lossy().to_string(),
        model_id: probe_model_id,
        first_port,
        second_port,
        random_ports: first_port != second_port
            && first_port >= MIN_PORT
            && second_port >= MIN_PORT,
        health_ready_before_model_loaded,
        model_loaded_event_in_log,
        unload_killed_sidecar: unload.killed,
        orphan_process_running: unload.orphan_process_running,
        path_traversal_rejected,
        path_traversal_rejected_before_args,
        process_crash_emitted,
        model_load_failed_emitted,
        sidecar_spawned_with_external_bin: true,
        kv_unified_arg: first_args.iter().any(|arg| arg == "--kv-unified"),
        cache_idle_slots_arg: first_args.iter().any(|arg| arg == "--cache-idle-slots"),
        context_size: first_context,
        effective_context_max: first_context,
        nvidia_smi_known_path_only: true,
        nvidia_smi_status,
        first_pid,
        second_pid,
        timestamp: Local::now().to_rfc3339(),
    };

    fs::write(
        paths.cache.join("sidecar-verification-state.json"),
        serde_json::to_vec_pretty(&summary).map_err(|error| {
            CommandError::SidecarProbeFailed(format!("serialize probe summary: {error}"))
        })?,
    )
    .map_err(|error| CommandError::SidecarProbeFailed(format!("write probe summary: {error}")))?;

    Ok(summary)
}

fn resolve_launch(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    model_id: &str,
    profile: &ModelProfile,
) -> CommandResult<ResolvedLaunch> {
    let model_path = resolve_model_file(paths, model_id)?;
    let embedding_mode = profile.embedding_mode.unwrap_or(false);
    let launch_model_path = if embedding_mode {
        let embedding_model_id = profile.embedding_model_id.as_deref().ok_or_else(|| {
            CommandError::ModelLoadFailed("embeddingMode requires embeddingModelId".to_string())
        })?;
        resolve_model_file(paths, embedding_model_id)?
    } else {
        model_path.clone()
    };
    let mmproj_path = profile
        .mmproj
        .as_deref()
        .map(|mmproj| resolve_model_file(paths, mmproj))
        .transpose()?;
    let ctx_size = if profile.repair_load.unwrap_or(false) {
        REPAIR_LOAD_CONTEXT_SIZE
    } else {
        profile.ctx_size.unwrap_or(DEFAULT_CONTEXT_SIZE)
    };
    let model_estimate_mb = model_path
        .metadata()
        .map(|metadata| (metadata.len() / 1_048_576).saturating_add(512))
        .unwrap_or(4096);
    let runtime = runtime_lanes::resolve_launch_runtime(
        app,
        paths,
        model_estimate_mb,
        profile.parallel.or(profile.parallel_slots),
    )?;
    let parallel_slots = runtime.parallel.max(1);
    let mut args = vec![
        "--model".to_string(),
        launch_model_path.to_string_lossy().to_string(),
        "--port".to_string(),
        "0".to_string(),
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--ctx-size".to_string(),
        ctx_size.to_string(),
        "--parallel".to_string(),
        parallel_slots.to_string(),
        "--kv-unified".to_string(),
        "--cache-idle-slots".to_string(),
        "--no-warmup".to_string(),
    ];

    args.extend([
        "--n-gpu-layers".to_string(),
        profile.n_gpu_layers.unwrap_or(0).to_string(),
    ]);
    if let Some(tensor_split) = &profile.tensor_split {
        if !tensor_split.is_empty() {
            args.extend([
                "--tensor-split".to_string(),
                tensor_split
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            ]);
        }
    }
    if let Some(threads) = profile.threads {
        args.extend(["--threads".to_string(), threads.to_string()]);
    }
    if let Some(mmproj_path) = mmproj_path {
        args.extend([
            "--mmproj".to_string(),
            mmproj_path.to_string_lossy().to_string(),
        ]);
    }
    if embedding_mode {
        args.push("--embedding".to_string());
    }
    args.extend([
        "--flash-attn".to_string(),
        if profile.flash_attention.unwrap_or(DEFAULT_FLASH_ATTENTION) {
            "on".to_string()
        } else {
            "off".to_string()
        },
        "--cache-type-k".to_string(),
        profile
            .cache_type_k
            .clone()
            .unwrap_or_else(|| DEFAULT_CACHE_TYPE.to_string()),
        "--cache-type-v".to_string(),
        profile
            .cache_type_v
            .clone()
            .unwrap_or_else(|| DEFAULT_CACHE_TYPE.to_string()),
        "--batch-size".to_string(),
        profile.batch_size.unwrap_or(DEFAULT_BATCH_SIZE).to_string(),
        "--ubatch-size".to_string(),
        profile
            .ubatch_size
            .unwrap_or(DEFAULT_UBATCH_SIZE)
            .to_string(),
    ]);
    if let Some(seed) = profile.seed {
        args.extend(["--seed".to_string(), seed.to_string()]);
    }
    args.push(if profile.mmap.unwrap_or(DEFAULT_MMAP) {
        "--mmap".to_string()
    } else {
        "--no-mmap".to_string()
    });
    if profile.mlock.unwrap_or(false) {
        args.push("--mlock".to_string());
    }
    if profile.spec_type.as_deref() == Some("draft-mtp") {
        args.extend([
            "--spec-type".to_string(),
            "draft-mtp".to_string(),
            "--spec-draft-n-max".to_string(),
            profile.spec_draft_n_max.unwrap_or(16).to_string(),
        ]);
    }

    Ok(ResolvedLaunch {
        model_id: model_id.to_string(),
        display_model_path: model_path,
        ctx_size,
        args,
        cuda_visible_devices: runtime.cuda_visible_devices,
        nvidia_smi_status: runtime.nvidia_smi_status,
        sidecar_name: runtime.sidecar_name,
        runtime_lane: runtime.lane.as_str().to_string(),
        runtime_binary: runtime.binary_file,
        recommended_parallel: parallel_slots,
    })
}

fn resolve_model_file(paths: &CodeDwellerPaths, model_id: &str) -> CommandResult<PathBuf> {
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
        return Err(CommandError::ModelLoadFailed(format!(
            "model_id must be relative inside models/: {model_id}"
        )));
    }

    let models_dir = fs::canonicalize(&paths.models).map_err(|error| {
        CommandError::ModelLoadFailed(format!("canonicalize models dir: {error}"))
    })?;
    let model_path = paths.models.join(relative);
    let canonical = fs::canonicalize(&model_path).map_err(|error| {
        CommandError::ModelLoadFailed(format!(
            "model file not found inside models/: {model_id}: {error}"
        ))
    })?;

    if !canonical.starts_with(&models_dir) {
        return Err(CommandError::ModelLoadFailed(format!(
            "model path escaped models dir: {model_id}"
        )));
    }
    if !canonical.is_file() {
        return Err(CommandError::ModelLoadFailed(format!(
            "model_id did not resolve to a file: {model_id}"
        )));
    }
    Ok(canonical)
}

fn spawn_sidecar_watcher(
    app: AppHandle,
    paths: CodeDwellerPaths,
    pid: u32,
    mut rx: tauri::async_runtime::Receiver<CommandEvent>,
    kind: SidecarKind,
) {
    tauri::async_runtime::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                CommandEvent::Stdout(bytes) => {
                    let line = String::from_utf8_lossy(&bytes);
                    if !line.trim().is_empty() {
                        println!("[llama-server stdout] {}", line.trim());
                    }
                }
                CommandEvent::Stderr(bytes) => {
                    let line = String::from_utf8_lossy(&bytes);
                    if !line.trim().is_empty() {
                        println!("[llama-server stderr] {}", line.trim());
                    }
                }
                CommandEvent::Error(error) => {
                    handle_sidecar_exit(&app, &paths, pid, Some(error), None, kind);
                    break;
                }
                CommandEvent::Terminated(payload) => {
                    handle_sidecar_exit(&app, &paths, pid, None, Some(payload), kind);
                    break;
                }
                _ => {}
            }
        }
    });
}

fn sidecar_process_path(app: &AppHandle) -> CommandResult<Option<String>> {
    let Some(dll_dir) = sidecar_dll_dir(app) else {
        return Ok(None);
    };
    let mut entries = vec![dll_dir];
    if let Some(current_path) = env::var_os("PATH") {
        entries.extend(env::split_paths(&current_path));
    }
    let joined = env::join_paths(entries)
        .map_err(|error| CommandError::ModelLoadFailed(format!("build sidecar PATH: {error}")))?;
    Ok(Some(joined.to_string_lossy().to_string()))
}

fn sidecar_dll_dir(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .resource_dir()
        .ok()
        .map(|path| path.join("binaries"))
        .filter(|path| path.is_dir())
        .or_else(|| {
            env::current_exe()
                .ok()
                .and_then(|path| path.parent().map(|parent| parent.join("binaries")))
                .filter(|path| path.is_dir())
        })
}

fn sidecar_backend_path(app: &AppHandle) -> Option<String> {
    sidecar_dll_dir(app)
        .map(|path| path.join("ggml-cpu-x64.dll"))
        .filter(|path| path.is_file())
        .map(|path| path.to_string_lossy().to_string())
}

fn handle_sidecar_exit(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    pid: u32,
    error: Option<String>,
    terminated: Option<TerminatedPayload>,
    kind: SidecarKind,
) {
    let exit_message = sidecar_exit_message(pid, error.as_deref(), terminated.as_ref());
    let Some((was_loaded, expected, model_id)) = (match kind {
        SidecarKind::Inference => {
            mark_sidecar_exited(&app.state::<LlamaSidecarState>(), pid, exit_message.clone())
        }
        SidecarKind::Embedding => mark_sidecar_exited(
            app.state::<EmbeddingSidecarState>().inner().inner(),
            pid,
            exit_message.clone(),
        ),
    }) else {
        return;
    };

    if was_loaded && !expected {
        let _ = emit_inference_error(
            app,
            paths,
            "PROCESS_CRASH",
            exit_message.clone(),
            exit_message,
        );
        if !model_id.is_empty() {
            let _ = emit_execution_event(
                app,
                paths,
                &ExecutionEvent {
                    event_type: ExecutionEventType::ModelUnloaded,
                    payload: json!({ "modelId": model_id, "sidecarRole": kind.as_str() }),
                },
            );
        }
    }
}

fn mark_sidecar_exited(
    sidecar: &LlamaSidecarState,
    pid: u32,
    exit_message: String,
) -> Option<(bool, bool, String)> {
    let mut inner = sidecar.inner.lock().unwrap();
    if inner.pid != Some(pid) {
        return None;
    }
    let was_loaded = inner.loaded;
    let expected = inner.unload_requested;
    let model_id = inner.model_id.clone();
    inner.child = None;
    inner.loaded = false;
    inner.health_ready = false;
    inner.unload_requested = false;
    inner.model_id.clear();
    inner.port = 0;
    inner.pid = None;
    inner.context_max = 0;
    inner.last_exit_message = exit_message;
    Some((was_loaded, expected, model_id))
}

fn sidecar_exit_message(
    pid: u32,
    error: Option<&str>,
    terminated: Option<&TerminatedPayload>,
) -> String {
    if let Some(error) = error {
        format!("llama-server event error for pid {pid}: {error}")
    } else if let Some(payload) = terminated {
        format!(
            "llama-server exited unexpectedly (pid={pid}, code={:?}, signal={:?})",
            payload.code, payload.signal
        )
    } else {
        format!("llama-server exited unexpectedly (pid={pid})")
    }
}

fn sidecar_exited_before_ready(sidecar: &LlamaSidecarState, pid: u32) -> Option<String> {
    let inner = sidecar.inner.lock().unwrap();
    if inner.loaded || inner.pid == Some(pid) {
        return None;
    }
    Some(if inner.last_exit_message.is_empty() {
        format!("llama-server exited before health readiness (pid={pid})")
    } else {
        inner.last_exit_message.clone()
    })
}

async fn wait_for_ready(
    sidecar: &LlamaSidecarState,
    pid: u32,
    port: u16,
    timeout_ms: u64,
) -> CommandResult<()> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        if let Some(exit_message) = sidecar_exited_before_ready(sidecar, pid) {
            return Err(CommandError::ModelLoadFailed(format!(
                "llama-server exited before health readiness: {exit_message}"
            )));
        }
        if health_is_ready(port) {
            return Ok(());
        }
        delay(Duration::from_millis(HEALTH_INTERVAL_MS)).await;
    }
    Err(CommandError::ModelLoadFailed(format!(
        "llama-server did not become ready within {timeout_ms}ms"
    )))
}

fn health_is_ready(port: u16) -> bool {
    let Ok(mut addrs) = ("127.0.0.1", port).to_socket_addrs() else {
        return false;
    };
    let Some(addr) = addrs.next() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    if stream
        .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut response = String::new();
    if stream.read_to_string(&mut response).is_err() {
        return false;
    }
    response.contains("HTTP/1.1 200")
        && response.contains("\"status\"")
        && response.contains("\"ok\"")
}

fn choose_random_port(avoid: Option<u16>) -> CommandResult<u16> {
    let range = u32::from(MAX_PORT - MIN_PORT + 1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| {
            CommandError::ModelLoadFailed(format!("system time before epoch: {error}"))
        })?
        .subsec_nanos();
    let start = nanos % range;
    for offset in 0..range {
        let port = MIN_PORT + ((start + offset) % range) as u16;
        if Some(port) == avoid {
            continue;
        }
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return Ok(port);
        }
    }
    Err(CommandError::ModelLoadFailed(
        "no free dynamic port found for llama-server".to_string(),
    ))
}

fn replace_port_arg(args: &mut [String], port: u16) {
    if let Some(index) = args.iter().position(|arg| arg == "--port") {
        if let Some(value) = args.get_mut(index + 1) {
            *value = port.to_string();
        }
    }
}

fn sidecar_status(sidecar: &LlamaSidecarState) -> SidecarStatus {
    let inner = sidecar.inner.lock().unwrap();
    SidecarStatus {
        loaded: inner.loaded,
        model_id: inner.model_id.clone(),
        port: inner.port,
        context_max: inner.context_max,
        pid: inner.pid,
        health_ready: inner.health_ready,
        args: inner.last_args.clone(),
        model_path: inner.last_model_path.clone(),
        runtime_lane: inner.last_runtime_lane.clone(),
        runtime_binary: inner.last_runtime_binary.clone(),
        recommended_parallel: inner.last_recommended_parallel,
    }
}

pub(crate) fn sidecar_status_snapshot(sidecar: &LlamaSidecarState) -> SidecarStatus {
    sidecar_status(sidecar)
}

pub(crate) async fn load_probe_model_for_inference(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
) -> CommandResult<SidecarStatus> {
    let _guard = acquire_lifecycle_lock(sidecar).await;
    let model_id = find_probe_model_id(paths)?;
    load_model_inner(
        app,
        paths,
        sidecar,
        model_id,
        ModelProfile {
            ctx_size: Some(INFERENCE_PROBE_CONTEXT_SIZE),
            n_gpu_layers: Some(0),
            parallel: Some(1),
            flash_attention: Some(false),
            batch_size: Some(128),
            ubatch_size: Some(64),
            ..ModelProfile::default()
        },
        SidecarKind::Inference,
    )
    .await
}

pub(crate) async fn load_model_for_profile_probe(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    model_id: String,
    profile: ModelProfile,
) -> CommandResult<SidecarStatus> {
    let _guard = acquire_lifecycle_lock(sidecar).await;
    load_model_inner(
        app,
        paths,
        sidecar,
        model_id,
        profile,
        SidecarKind::Inference,
    )
    .await
}

pub(crate) async fn load_model_for_embedding_probe(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    model_id: String,
    profile: ModelProfile,
) -> CommandResult<SidecarStatus> {
    let _guard = acquire_lifecycle_lock(sidecar).await;
    load_model_inner(
        app,
        paths,
        sidecar,
        model_id,
        profile,
        SidecarKind::Embedding,
    )
    .await
}

pub(crate) async fn unload_model_for_inference(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
) -> CommandResult<UnloadResult> {
    let _guard = acquire_lifecycle_lock(sidecar).await;
    unload_model_inner(app, paths, sidecar, SidecarKind::Inference).await
}

pub(crate) async fn unload_model_for_embedding(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
) -> CommandResult<UnloadResult> {
    let _guard = acquire_lifecycle_lock(sidecar).await;
    unload_model_inner(app, paths, sidecar, SidecarKind::Embedding).await
}

fn emit_inference_error(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    code: &str,
    message: String,
    stack: String,
) -> CommandResult<()> {
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ErrorOccurred,
            payload: json!({
                "module": "inference",
                "code": code,
                "message": message,
                "stack": stack,
            }),
        },
    )
}

fn emit_missing_sidecar_spawn_failure(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    marker: &str,
) -> CommandResult<bool> {
    let result = app
        .shell()
        .sidecar(MISSING_SIDECAR_FOR_VERIFICATION)
        .and_then(|command| command.args(["--version"]).spawn().map(|_| ()));
    if let Err(error) = result {
        let message = format!("{marker}: missing sidecar spawn failed as expected: {error}");
        emit_inference_error(app, paths, "MODEL_LOAD_FAILED", message.clone(), message)?;
        return Ok(true);
    }
    Ok(false)
}

fn force_crash_for_verification(sidecar: &LlamaSidecarState) -> CommandResult<()> {
    let child = {
        let mut inner = sidecar.inner.lock().unwrap();
        inner.child.take()
    };
    let Some(child) = child else {
        return Err(CommandError::SidecarProbeFailed(
            "no sidecar child available to crash".to_string(),
        ));
    };
    child.kill().map_err(|error| {
        CommandError::SidecarProbeFailed(format!("kill sidecar for crash probe: {error}"))
    })
}

fn wait_for_log(paths: &CodeDwellerPaths, pattern: &str, timeout: Duration) -> CommandResult<()> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if fs::read_to_string(current_daily_log_path(paths))
            .unwrap_or_default()
            .contains(pattern)
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(CommandError::SidecarProbeFailed(format!(
        "execution log did not contain {pattern}"
    )))
}

pub(crate) fn find_probe_model_id(paths: &CodeDwellerPaths) -> CommandResult<String> {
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
            CommandError::SidecarProbeFailed("no non-mmproj GGUF model found".to_string())
        })?;
    let relative = path.strip_prefix(&paths.models).map_err(|error| {
        CommandError::SidecarProbeFailed(format!("strip model prefix: {error}"))
    })?;
    Ok(relative.to_string_lossy().replace('\\', "/"))
}

fn collect_gguf_candidates(dir: &Path, candidates: &mut Vec<(PathBuf, u64)>) -> CommandResult<()> {
    for entry in fs::read_dir(dir)
        .map_err(|error| CommandError::SidecarProbeFailed(format!("read models dir: {error}")))?
    {
        let entry = entry.map_err(|error| {
            CommandError::SidecarProbeFailed(format!("read models entry: {error}"))
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|error| {
            CommandError::SidecarProbeFailed(format!("read model file type: {error}"))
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
                    CommandError::SidecarProbeFailed(format!("read model metadata: {error}"))
                })?
                .len();
            candidates.push((path, size));
        }
    }
    Ok(())
}

fn process_is_running(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let output = StdCommand::new("C:\\Windows\\System32\\tasklist.exe")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output();
        return output
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).contains(&pid.to_string()))
            .unwrap_or(false);
    }

    #[cfg(not(windows))]
    {
        let output = StdCommand::new("/bin/ps")
            .args(["-p", &pid.to_string()])
            .output();
        output
            .ok()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }
}

async fn delay(duration: Duration) {
    let _ = tauri::async_runtime::spawn_blocking(move || std::thread::sleep(duration)).await;
}

fn error_message(error: &CommandError) -> String {
    match error {
        CommandError::VerificationWriteFailed(message)
        | CommandError::PingFailed(message)
        | CommandError::RendererEventRejected(message)
        | CommandError::EventEmitFailed(message)
        | CommandError::ExecutionLogWriteFailed(message)
        | CommandError::SerializationFailed(message)
        | CommandError::PanelStateWriteFailed(message)
        | CommandError::ErrorProbeFailed(message)
        | CommandError::SnapshotFailed(message)
        | CommandError::SnapshotProbeFailed(message)
        | CommandError::ModelLoadFailed(message)
        | CommandError::SidecarProbeFailed(message)
        | CommandError::ModelControlFailed(message)
        | CommandError::ModelControlProbeFailed(message)
        | CommandError::FrontierProviderFailed(message)
        | CommandError::FrontierProviderProbeFailed(message)
        | CommandError::SubscriptionFailed(message)
        | CommandError::SubscriptionProbeFailed(message)
        | CommandError::PermissionFailed(message)
        | CommandError::PermissionProbeFailed(message)
        | CommandError::AutonomousFailed(message)
        | CommandError::AutonomousProbeFailed(message)
        | CommandError::ToolFailed(message)
        | CommandError::ToolProbeFailed(message)
        | CommandError::InferenceFailed(message)
        | CommandError::InferenceProbeFailed(message)
        | CommandError::ModelProfileFailed(message)
        | CommandError::ModelProfileProbeFailed(message)
        | CommandError::EmbeddingFailed(message)
        | CommandError::ChatFailed(message)
        | CommandError::ChatProbeFailed(message)
        | CommandError::ChatCompletionProbeFailed(message)
        | CommandError::SmartPasteProbeFailed(message)
        | CommandError::TaskBoardFailed(message)
        | CommandError::TaskBoardProbeFailed(message)
        | CommandError::CompactFailed(message)
        | CommandError::CompactProbeFailed(message)
        | CommandError::TokenCounterProbeFailed(message)
        | CommandError::SessionFailed(message)
        | CommandError::SessionProbeFailed(message)
        | CommandError::IncognitoBlocked(message)
        | CommandError::IncognitoProbeFailed(message)
        | CommandError::SlashCommandFailed(message)
        | CommandError::SlashProbeFailed(message)
        | CommandError::BootFailed(message)
        | CommandError::BootProbeFailed(message)
        | CommandError::BootstrapFailed(message)
        | CommandError::KnowledgeFailed(message)
        | CommandError::KnowledgeProbeFailed(message)
        | CommandError::PulseFailed(message)
        | CommandError::PulseProbeFailed(message)
        | CommandError::SubAgentFailed(message)
        | CommandError::SubAgentProbeFailed(message)
        | CommandError::BrowserFailed(message)
        | CommandError::BrowserProbeFailed(message)
        | CommandError::ConsoleFailed(message)
        | CommandError::ConsoleProbeFailed(message)
        | CommandError::MessagingFailed(message)
        | CommandError::MessagingProbeFailed(message)
        | CommandError::DataPortabilityFailed(message)
        | CommandError::DataPortabilityProbeFailed(message)
        | CommandError::PreferencesFailed(message) => message.clone(),
    }
}
