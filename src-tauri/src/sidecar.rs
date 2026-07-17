use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
    runtime_lanes,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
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

const DEFAULT_CONTEXT_SIZE: u32 = 4096;
/// Context sizes used to sample fit-print for the pre-load plan. Two samples
/// let us separate the true per-token KV cost (slope) from llama.cpp's fixed
/// context-buffer overhead (intercept), which dominates at small contexts.
const FIT_PRINT_SAMPLE_CTX_LO: u32 = 8192;
const FIT_PRINT_SAMPLE_CTX_HI: u32 = 32768;
const REPAIR_LOAD_CONTEXT_SIZE: u32 = 512;
const DEFAULT_FLASH_ATTENTION: bool = true;
const DEFAULT_CACHE_TYPE: &str = "f16";
const DEFAULT_BATCH_SIZE: u32 = 2048;
const DEFAULT_UBATCH_SIZE: u32 = 512;
const DEFAULT_MMAP: bool = true;
const NVIDIA_SMI_PATHS: &[&str] = &[
    "C:\\Windows\\System32\\nvidia-smi.exe",
    "C:\\Program Files\\NVIDIA Corporation\\NVSMI\\nvidia-smi.exe",
];
const MIN_PORT: u16 = 49152;
const MAX_PORT: u16 = 65535;
const HEALTH_TIMEOUT_MS: u64 = 120_000;
const HEALTH_INTERVAL_MS: u64 = 500;
pub(crate) const LOAD_CANCELLED_MESSAGE: &str = "Model load cancelled.";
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
    // Set by cancel_model_load (which deliberately does NOT take the lifecycle
    // lock — an in-flight load holds it). The load path polls this flag and
    // aborts promptly, killing the launching llama-server process.
    load_cancel_requested: bool,
    last_selected_port: Option<u16>,
    last_args: Vec<String>,
    last_model_path: String,
    last_exit_message: String,
    last_runtime_lane: String,
    last_runtime_binary: String,
    last_recommended_parallel: u32,
    last_chat_template: Option<String>,
    last_chat_template_caps: Option<Value>,
    // Explicit vision capability from the profile the model was loaded with.
    last_vision: Option<bool>,
    // Role the model was loaded for ("caveman" | "subagent" | "both"), from the
    // profile at launch time. Drives the role-aware model pills.
    last_role: Option<String>,
    last_placement: Option<MeasuredPlacement>,
    pending_devices: Vec<PlacementDevice>,
    // Ring buffer of recent llama-server error/failure stderr lines, used to
    // surface the real load failure (e.g. "unknown model architecture: ...")
    // in the UI instead of a bare exit code.
    recent_error_lines: Vec<String>,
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
    /// Explicit vision capability of the model itself (native multimodal
    /// weights, e.g. embedded projector). `None` = unknown. This is the
    /// authoritative signal — vision support is never inferred from
    /// `--mmproj` alone; when unset, the loaded server's self-reported
    /// `/props` modalities fill the unknown after a successful load.
    pub vision: Option<bool>,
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
    #[serde(alias = "spec_draft_model")]
    pub spec_draft_model: Option<String>,
    #[serde(alias = "repair_load")]
    pub repair_load: Option<bool>,
    #[serde(alias = "tool_transport")]
    pub tool_transport: Option<String>,
    #[serde(alias = "tool_transport_policy")]
    pub tool_transport_policy: Option<String>,
    #[serde(alias = "last_tool_probe_at")]
    pub last_tool_probe_at: Option<String>,
    #[serde(alias = "last_tool_probe_model_id")]
    pub last_tool_probe_model_id: Option<String>,
    #[serde(alias = "last_tool_probe_runtime_build")]
    pub last_tool_probe_runtime_build: Option<String>,
    /// Probe request/classifier contract version that produced `tool_transport`.
    /// A cached result is only trustworthy when this matches the current
    /// `PROBE_CONTRACT_VERSION`; an older/missing version marks the entry
    /// repair-eligible so a corrected probe can replace a stale result.
    #[serde(alias = "last_tool_probe_contract_version")]
    pub last_tool_probe_contract_version: Option<u32>,
    /// Which agent(s) this model serves: "caveman" (main chat), "subagent", or "both".
    pub role: Option<String>,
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
    pub chat_template: Option<String>,
    pub chat_template_caps: Option<Value>,
    /// Vision capability: explicit profile value, else the loaded server's
    /// self-reported `/props` modalities; `None` = unknown.
    pub vision: Option<bool>,
    /// Role the loaded model serves ("caveman" | "subagent" | "both").
    pub role: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacementDevice {
    pub name: String,
    pub buffer_size_mi_b: f64,
    pub raw_pre_load_used_mi_b: Option<f64>,
    pub raw_post_load_used_mi_b: Option<f64>,
    pub used_vram_mi_b: Option<f64>,
    pub vram_total_mi_b: Option<f64>,
    pub measured_delta_mi_b: Option<f64>,
    pub model_buffer_mi_b: Option<f64>,
    pub context_buffer_mi_b: Option<f64>,
    pub compute_buffer_mi_b: Option<f64>,
    pub recurrent_buffer_mi_b: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeasuredPlacement {
    pub model_id: String,
    pub source: String,
    pub profile: ModelProfile,
    pub devices: Vec<PlacementDevice>,
    pub measured_at: String,
    pub context_size: Option<u32>,
    pub kv_per_token_mi_b: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnloadResult {
    pub model_id: String,
    pub pid: Option<u32>,
    pub killed: bool,
    pub orphan_process_running: bool,
}

#[derive(Debug)]
struct ResolvedLaunch {
    model_id: String,
    display_model_path: PathBuf,
    ctx_size: u32,
    args: Vec<String>,
    command_plan: Option<RuntimeCommandPlan>,
    cuda_visible_devices: Option<String>,
    nvidia_smi_status: String,
    sidecar_name: String,
    runtime_lane: String,
    runtime_binary: String,
    recommended_parallel: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RuntimeCommandPlan {
    executable_path: PathBuf,
    current_dir: PathBuf,
    path_prepend: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
struct SidecarProps {
    chat_template: Option<String>,
    chat_template_caps: Option<Value>,
    modalities: Option<SidecarModalities>,
}

/// Server-reported input modalities from `/props` — ground truth for what the
/// running llama-server actually accepts (present on current server builds;
/// absent on older ones, in which case capability stays unknown).
#[derive(Debug, Clone, Deserialize)]
struct SidecarModalities {
    vision: Option<bool>,
}

/// Abort an in-flight model load. Deliberately takes no lifecycle lock (the
/// load holds it): sets a cancel flag the load path polls, and kills the
/// launching llama-server process directly if it has already spawned.
#[tauri::command]
pub fn cancel_model_load(sidecar: State<'_, LlamaSidecarState>) {
    let child = {
        let mut inner = sidecar.inner.lock().unwrap();
        if inner.loaded {
            // Nothing in flight — never yank a fully loaded model from here.
            return;
        }
        inner.load_cancel_requested = true;
        inner.unload_requested = true;
        inner.child.take()
    };
    if let Some(child) = child {
        let _ = child.kill();
    }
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
    let is_repair_load = profile.repair_load == Some(true);
    let status = load_model_inner(
        &app,
        paths.inner(),
        sidecar.inner(),
        model_id,
        profile,
        SidecarKind::Inference,
    )
    .await?;
    // After a successful, non-repair inference load, classify the model's
    // tool-call transport in the background (Electron parity). A native result
    // clamps the prompt policy so the per-turn text-envelope nonce is never
    // injected into the early prompt — preserving llama.cpp's append-only
    // prompt prefix / cache.
    if status.loaded && !is_repair_load {
        let app_for_probe = app.clone();
        let probe_model_id = status.model_id.clone();
        let runtime_build = if status.runtime_binary.trim().is_empty() {
            None
        } else {
            Some(status.runtime_binary.clone())
        };
        let chat_template_caps = status.chat_template_caps.clone();
        tauri::async_runtime::spawn(async move {
            crate::inference::run_tool_transport_probe_if_needed(
                app_for_probe,
                probe_model_id,
                runtime_build,
                chat_template_caps,
            )
            .await;
        });
    }
    Ok(status)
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

/// Pre-load VRAM planning via `llama-fit-params --fit-print`.
///
/// This is the allocator-grade pre-load planning source: it reports the
/// per-device buffer sizes llama.cpp would allocate for the given profile
/// without performing a real load, so the Model Control Center can render a
/// fit verdict before the model is ever loaded. Profiles that fit-print cannot
/// plan (mmproj / embedding) are rejected with a clear reason so
/// the UI can fall back to the metadata-unavailable / repair flow.
#[tauri::command]
pub async fn plan_fit_print(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    model_id: String,
    profile: ModelProfile,
) -> CommandResult<MeasuredPlacement> {
    if profile
        .mmproj
        .as_deref()
        .map(|value| !value.is_empty())
        .unwrap_or(false)
    {
        return Err(CommandError::ModelLoadFailed(
            "Pre-load planning skipped: fit-print does not support local mmproj placement for this profile.".to_string(),
        ));
    }
    if profile.embedding_mode.unwrap_or(false)
        || profile
            .embedding_model_id
            .as_deref()
            .map(|value| !value.is_empty())
            .unwrap_or(false)
    {
        return Err(CommandError::ModelLoadFailed(
            "Pre-load planning skipped: fit-print does not support embedding placement for this profile.".to_string(),
        ));
    }

    let model_path = resolve_model_file(paths.inner(), &model_id)?;
    let model_estimate_mb = model_path
        .metadata()
        .map(|metadata| (metadata.len() / 1_048_576).saturating_add(512))
        .unwrap_or(4096);
    // Re-uses the 60s-cached runtime detection, so this does not re-poll
    // nvidia-smi on every profile edit — only the fit-print binary runs.
    let runtime = runtime_lanes::resolve_launch_runtime(
        &app,
        paths.inner(),
        model_estimate_mb,
        profile.parallel.or(profile.parallel_slots),
    )?;
    let plan = resolve_fit_print_command_plan(&app, runtime.lane).ok_or_else(|| {
        CommandError::ModelLoadFailed(format!(
            "Pre-load planning unavailable: llama-fit-params binary not found for the {} runtime lane.",
            runtime.lane.as_str()
        ))
    })?;
    let tensor_split = tensor_split_for_launch(
        profile.tensor_split.as_deref(),
        runtime.lane,
        runtime.detected_gpu_count,
    )?;
    let ctx_size = profile.ctx_size.unwrap_or(DEFAULT_CONTEXT_SIZE);
    let parallel_slots = runtime.parallel.max(1);

    // llama.cpp's context buffer carries a fixed overhead (allocation padding,
    // per-slot bookkeeping) that dwarfs the true per-token KV cost at small
    // contexts. Extrapolating `buffer / ctx` from a small-context plan inflates
    // the per-token rate by an order of magnitude. Sample fit-print at two
    // fixed context sizes instead and fit a line: the slope is the true
    // per-token KV rate and the intercept is the fixed overhead.
    let sample_ctx_hi = ctx_size.max(FIT_PRINT_SAMPLE_CTX_HI);
    let sample_ctx_lo = FIT_PRINT_SAMPLE_CTX_LO.min(sample_ctx_hi / 2).max(1);

    let build_args = |ctx: u32| -> Vec<String> {
        let mut args = vec![
            "--fit-print".to_string(),
            "on".to_string(),
            "--fit".to_string(),
            "off".to_string(),
            "--model".to_string(),
            model_path.to_string_lossy().to_string(),
            "--ctx-size".to_string(),
            ctx.to_string(),
            "--n-gpu-layers".to_string(),
            profile.n_gpu_layers.unwrap_or(0).to_string(),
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
            "--parallel".to_string(),
            parallel_slots.to_string(),
        ];
        if let Some(tensor_split) = tensor_split.as_ref() {
            args.push("--tensor-split".to_string());
            args.push(
                tensor_split
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
        args.push(if profile.mmap.unwrap_or(DEFAULT_MMAP) {
            "--mmap".to_string()
        } else {
            "--no-mmap".to_string()
        });
        if profile.mlock.unwrap_or(false) {
            args.push("--mlock".to_string());
        }
        args
    };

    let path_env = sidecar_process_path(&app, Some(plan.path_prepend.as_path()))?;
    let executable_path = plan.executable_path.clone();
    let current_dir = plan.current_dir.clone();
    let cuda_visible_devices = runtime.cuda_visible_devices.clone();
    let args_hi = build_args(sample_ctx_hi);
    let args_lo = build_args(sample_ctx_lo);

    let run_fit_print = move |args: Vec<String>| {
        let mut command = StdCommand::new(&executable_path);
        command.args(&args).current_dir(&current_dir);
        if let Some(path_env) = path_env.as_ref() {
            command.env("PATH", path_env);
        }
        if let Some(cuda_visible_devices) = cuda_visible_devices.as_ref() {
            command.env("CUDA_VISIBLE_DEVICES", cuda_visible_devices);
        }
        command.output()
    };

    let (output, output_lo) = tauri::async_runtime::spawn_blocking(move || {
        let hi = run_fit_print(args_hi);
        let lo = run_fit_print(args_lo);
        (hi, lo)
    })
    .await
    .map_err(|error| {
        CommandError::ModelLoadFailed(format!("fit-print task join error: {error}"))
    })?;

    let output = output.map_err(|error| {
        CommandError::ModelLoadFailed(format!("fit-print failed to launch: {error}"))
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(CommandError::ModelLoadFailed(format!(
            "fit-print failed: {}",
            stderr.trim()
        )));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut devices = parse_fit_print_output(&stdout);
    if !devices
        .iter()
        .any(|device| is_cuda_device_name(&device.name))
    {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(CommandError::ModelLoadFailed(format!(
            "fit-print returned no GPU placement rows{}",
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        )));
    }

    // The low-context sample is a refinement; if it fails, keep the
    // single-sample plan (context buffer taken at sample_ctx_hi).
    let devices_lo = output_lo
        .ok()
        .filter(|out| out.status.success())
        .map(|out| parse_fit_print_output(&String::from_utf8_lossy(&out.stdout)))
        .unwrap_or_default();
    separate_kv_slope_from_overhead(&mut devices, &devices_lo, sample_ctx_lo, sample_ctx_hi);

    let mut kv_per_token_mi_b = None;
    let total_kv: f64 = devices.iter().filter_map(|d| d.context_buffer_mi_b).sum();
    if total_kv > 0.0 {
        kv_per_token_mi_b = Some(total_kv / sample_ctx_hi as f64);
    }

    Ok(MeasuredPlacement {
        model_id,
        source: "fit-print-preload".to_string(),
        profile,
        devices,
        measured_at: Local::now().to_rfc3339(),
        context_size: Some(sample_ctx_hi),
        kv_per_token_mi_b,
    })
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
    if matches!(kind, SidecarKind::Inference) {
        crate::inference::reset_tool_transport_state_for_app(app);
    }
    {
        // Fresh load: clear any stale cancel request from a previous attempt.
        let mut inner = sidecar.inner.lock().unwrap();
        inner.load_cancel_requested = false;
    }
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
    let pre_load_vram = query_vram_snapshots();
    if sidecar.inner.lock().unwrap().load_cancel_requested {
        return Err(CommandError::ModelLoadFailed(
            LOAD_CANCELLED_MESSAGE.to_string(),
        ));
    }

    let port = choose_random_port(sidecar.inner.lock().unwrap().last_selected_port)?;
    let mut args = resolved.args.clone();
    replace_port_arg(&mut args, port);

    let mut command = if let Some(plan) = &resolved.command_plan {
        app.shell()
            .command(&plan.executable_path)
            .current_dir(&plan.current_dir)
    } else {
        app.shell()
            .sidecar(&resolved.sidecar_name)
            .map_err(|error| {
                CommandError::ModelLoadFailed(format!("create sidecar command: {error}"))
            })?
    }
    .args(args.clone());
    if let Some(cuda_visible_devices) = &resolved.cuda_visible_devices {
        command = command.env("CUDA_VISIBLE_DEVICES", cuda_visible_devices);
    }
    if let Some(path_value) = sidecar_process_path(
        app,
        resolved
            .command_plan
            .as_ref()
            .map(|plan| plan.path_prepend.as_path()),
    )? {
        command = command.env("PATH", path_value);
    }
    if resolved.command_plan.is_none() {
        if let Some(backend_path) = sidecar_backend_path(app) {
            command = command.env("GGML_BACKEND_PATH", backend_path);
        }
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
        inner.last_chat_template = None;
        inner.last_chat_template_caps = None;
        inner.last_vision = profile.vision;
        inner.pending_devices = Vec::new();
        inner.recent_error_lines = Vec::new();
    }

    spawn_sidecar_watcher(app.clone(), paths.clone(), pid, rx, kind);

    if let Err(error) = wait_for_ready(sidecar, pid, port, HEALTH_TIMEOUT_MS).await {
        let (child, cancelled) = {
            let mut inner = sidecar.inner.lock().unwrap();
            inner.unload_requested = true;
            let cancelled = inner.load_cancel_requested;
            inner.load_cancel_requested = false;
            (inner.child.take(), cancelled)
        };
        if let Some(child) = child {
            let _ = child.kill();
        }
        if cancelled {
            // User-initiated cancel: kill the launching process quietly instead
            // of surfacing a load-failure notification.
            return Err(CommandError::ModelLoadFailed(
                LOAD_CANCELLED_MESSAGE.to_string(),
            ));
        }
        let message = format!(
            "llama-server did not become ready: {}",
            error_message(&error)
        );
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
        inner.last_role = profile.role.clone();
    }

    if let Some(props) = capture_sidecar_props(port).await {
        let mut inner = sidecar.inner.lock().unwrap();
        inner.last_chat_template = props.chat_template;
        inner.last_chat_template_caps = props.chat_template_caps;
        // Explicit profile capability stays authoritative; the server's
        // self-reported modalities only fill in unknown (covers auto-attached
        // projectors and profiles that never set vision).
        if inner.last_vision.is_none() {
            inner.last_vision = props.modalities.and_then(|modalities| modalities.vision);
        }
    }

    let post_load_vram = query_vram_snapshots();
    let pending_devices = {
        let inner = sidecar.inner.lock().unwrap();
        inner.pending_devices.clone()
    };
    let measured_placement = build_measured_placement(
        paths,
        &resolved.model_id,
        &profile,
        &pre_load_vram,
        &post_load_vram,
        &pending_devices,
    );
    if let Some(placement) = measured_placement {
        {
            let mut inner = sidecar.inner.lock().unwrap();
            inner.last_placement = Some(placement.clone());
        }
        let _ = persist_measured_placement(paths, &placement);
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::ModelPlacement,
                payload: json!({
                    "modelId": placement.model_id,
                    "source": placement.source,
                    "profile": placement.profile,
                    "devices": placement.devices,
                    "measuredAt": placement.measured_at,
                }),
            },
        )?;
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

    crate::task_executor::wake_from_app(
        app,
        crate::task_executor::QueueWakeTrigger::ModelLoaded,
        "model loaded",
    );
    crate::reviewer_lane::start_reviewer_recovery_sweep(app);

    // A local inference model is now live — drop the frontier/subscription
    // route(s) for the role(s) it was loaded for, so it can never be shadowed
    // in resolve_route while routes assigned to the other role survive.
    if matches!(kind, SidecarKind::Inference) {
        crate::inference::note_local_model_loaded(app, profile.role.as_deref());
    }

    Ok(sidecar_status(sidecar))
}

async fn unload_model_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    kind: SidecarKind,
) -> CommandResult<UnloadResult> {
    if matches!(kind, SidecarKind::Inference) {
        crate::inference::reset_tool_transport_state_for_app(app);
    }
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
        inner.last_chat_template = None;
        inner.last_chat_template_caps = None;
        inner.last_role = None;
        (child, model_id, pid)
    };

    if matches!(kind, SidecarKind::Inference) {
        crate::inference::note_local_model_unloaded(app);
    }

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

/// Validate and sanitize a saved `tensor_split` profile value against the real
/// detected GPU count before it can reach `llama-server` spawn args. The policy
/// is intentionally forgiving of stale single-GPU values but rejects splits that
/// are definitely invalid for the detected hardware.
fn tensor_split_for_launch(
    tensor_split: Option<&[f32]>,
    lane: runtime_lanes::RuntimeLane,
    detected_gpu_count: usize,
) -> CommandResult<Option<Vec<f32>>> {
    let Some(values) = tensor_split else {
        return Ok(None);
    };
    if values.is_empty() {
        return Ok(None);
    }
    if values
        .iter()
        .any(|value| !value.is_finite() || *value < 0.0)
    {
        return Err(CommandError::ModelLoadFailed(
            "tensor_split values must be finite non-negative numbers.".to_string(),
        ));
    }
    if matches!(lane, runtime_lanes::RuntimeLane::CpuOnly) || detected_gpu_count == 0 {
        return Ok(None);
    }
    if detected_gpu_count == 1 {
        if values.len() > 1 {
            return Err(CommandError::ModelLoadFailed(format!(
                "tensor_split has {} entries but only 1 detected GPU is available.",
                values.len()
            )));
        }
        return Ok(None);
    }
    if values.len() != detected_gpu_count {
        return Err(CommandError::ModelLoadFailed(format!(
            "tensor_split has {} entries but {} detected GPUs are available.",
            values.len(),
            detected_gpu_count
        )));
    }
    Ok(Some(values.to_vec()))
}

/// Filename markers that identify a GGUF as a multimodal projector (same
/// predicate the model library scan uses for `is_mmproj`).
fn is_mmproj_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("mmproj") || lower.contains("mm-proj")
}

/// True for the head of a quantization marker: `q4`, `iq2`, `f16`, `bf16`, …
fn is_quant_head_token(token: &str) -> bool {
    if matches!(token, "f16" | "f32" | "bf16" | "fp16" | "fp32") {
        return true;
    }
    token
        .strip_prefix("iq")
        .or_else(|| token.strip_prefix('q'))
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Tokens that describe packaging rather than model identity.
fn is_packaging_token(token: &str) -> bool {
    matches!(
        token,
        "mmproj" | "mm" | "proj" | "gguf" | "model" | "it" | "instruct" | "chat" | "qat"
    )
}

/// Identity tokens of a model file stem: lowercase alphanumeric runs minus
/// projector/format/quant markers, so candidates are compared on family and
/// size ("gemma", "12b") rather than packaging ("mmproj", "q4_0", "f16").
fn model_identity_tokens(stem: &str) -> BTreeSet<String> {
    let lower = stem.to_ascii_lowercase();
    let raw: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    let mut tokens = BTreeSet::new();
    let mut index = 0;
    while index < raw.len() {
        let token = raw[index];
        if is_quant_head_token(token) {
            // Swallow the short suffix tokens of a split quant marker so
            // `q4_K_M` ("q4" "k" "m") contributes nothing to identity.
            index += 1;
            while index < raw.len() && raw[index].len() <= 2 && !is_quant_head_token(raw[index]) {
                index += 1;
            }
            continue;
        }
        if !is_packaging_token(token) {
            tokens.insert(token.to_string());
        }
        index += 1;
    }
    tokens
}

fn common_prefix_len(a: &str, b: &str) -> usize {
    a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count()
}

/// Choose a projector for a model among same-folder mmproj candidates.
/// Conservative on purpose: attach on strong identity overlap (≥2 shared
/// tokens, e.g. "gemma" + "12b"), or when the folder makes the pairing
/// unambiguous (a lone projector next to a lone model). Never pairs across
/// model families — a Qwen projector on a Gemma model fails at runtime.
fn pick_mmproj_candidate(
    model_stem: &str,
    candidate_stems: &[String],
    non_mmproj_sibling_count: usize,
) -> Option<usize> {
    let model_tokens = model_identity_tokens(model_stem);
    let model_lower = model_stem.to_ascii_lowercase();
    let mut best: Option<(usize, usize, usize)> = None; // (score, prefix, index)
    for (index, stem) in candidate_stems.iter().enumerate() {
        let score = model_identity_tokens(stem)
            .intersection(&model_tokens)
            .count();
        let prefix = common_prefix_len(&stem.to_ascii_lowercase(), &model_lower);
        let better = match best {
            None => true,
            Some((best_score, best_prefix, _)) => {
                score > best_score || (score == best_score && prefix > best_prefix)
            }
        };
        if better {
            best = Some((score, prefix, index));
        }
    }
    let (score, _, index) = best?;
    if score >= 2 {
        return Some(index);
    }
    if candidate_stems.len() == 1 && (score >= 1 || non_mmproj_sibling_count <= 1) {
        return Some(index);
    }
    None
}

/// Scan the model's folder for a matching multimodal projector GGUF, for
/// profiles that leave `mmproj` unset. Returns the projector path only when
/// one candidate confidently matches per `pick_mmproj_candidate`.
fn auto_locate_mmproj(model_path: &Path) -> Option<PathBuf> {
    let dir = model_path.parent()?;
    let model_stem = model_path.file_stem()?.to_str()?;
    if is_mmproj_file_name(model_stem) {
        return None;
    }
    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    let mut non_mmproj_siblings = 0usize;
    for entry in fs::read_dir(dir).ok()? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !path.is_file()
            || !path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
        {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        if is_mmproj_file_name(stem) {
            candidates.push((stem.to_string(), path));
        } else {
            non_mmproj_siblings += 1;
        }
    }
    let stems: Vec<String> = candidates.iter().map(|(stem, _)| stem.clone()).collect();
    let index = pick_mmproj_candidate(model_stem, &stems, non_mmproj_siblings)?;
    Some(candidates.swap_remove(index).1)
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
    let mut mmproj_path = profile
        .mmproj
        .as_deref()
        .filter(|mmproj| !mmproj.trim().is_empty())
        .map(|mmproj| resolve_model_file(paths, mmproj))
        .transpose()?;
    // Auto-attach a sibling projector when the profile leaves mmproj unset.
    // An explicit "text-only" profile opts out; embedding and repair loads
    // never need image input and skip the extra VRAM.
    if mmproj_path.is_none()
        && !embedding_mode
        && !profile.repair_load.unwrap_or(false)
        && profile.vision != Some(false)
    {
        mmproj_path = auto_locate_mmproj(&model_path);
    }
    let ctx_size = if profile.repair_load.unwrap_or(false) {
        REPAIR_LOAD_CONTEXT_SIZE
    } else {
        profile.ctx_size.unwrap_or(DEFAULT_CONTEXT_SIZE)
    };
    let mmproj_estimate_mb = mmproj_path
        .as_ref()
        .and_then(|path| path.metadata().ok())
        .map(|metadata| metadata.len() / 1_048_576)
        .unwrap_or(0);
    let model_estimate_mb = model_path
        .metadata()
        .map(|metadata| (metadata.len() / 1_048_576).saturating_add(512))
        .unwrap_or(4096)
        .saturating_add(mmproj_estimate_mb);
    let runtime = runtime_lanes::resolve_launch_runtime(
        app,
        paths,
        model_estimate_mb,
        profile.parallel.or(profile.parallel_slots),
    )?;
    let command_plan = resolve_runtime_command_plan(app, runtime.lane, &runtime.binary_file);
    let tensor_split = tensor_split_for_launch(
        profile.tensor_split.as_deref(),
        runtime.lane,
        runtime.detected_gpu_count,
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
        "--log-verbosity".to_string(),
        "4".to_string(),
    ];

    args.extend([
        "--n-gpu-layers".to_string(),
        profile.n_gpu_layers.unwrap_or(0).to_string(),
    ]);
    if let Some(tensor_split) = tensor_split {
        args.extend([
            "--tensor-split".to_string(),
            tensor_split
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
                .join(","),
        ]);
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
    let spec_type = profile.spec_type.as_deref().unwrap_or("disabled");
    if spec_type == "draft-mtp" || spec_type == "draft-simple" {
        args.extend([
            "--spec-type".to_string(),
            spec_type.to_string(),
            "--spec-draft-n-max".to_string(),
            profile.spec_draft_n_max.unwrap_or(16).to_string(),
        ]);
    }
    if spec_type == "draft-mtp" || spec_type == "draft-simple" {
        if let Some(draft_model) = profile
            .spec_draft_model
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            let draft_path = resolve_model_file(paths, draft_model)?;
            args.extend([
                "--spec-draft-model".to_string(),
                draft_path.to_string_lossy().to_string(),
            ]);
        }
    }

    Ok(ResolvedLaunch {
        model_id: model_id.to_string(),
        display_model_path: model_path,
        ctx_size,
        args,
        runtime_binary: command_plan
            .as_ref()
            .map(|plan| plan.executable_path.to_string_lossy().to_string())
            .unwrap_or_else(|| runtime.binary_file.clone()),
        command_plan,
        cuda_visible_devices: runtime.cuda_visible_devices,
        nvidia_smi_status: runtime.nvidia_smi_status,
        sidecar_name: runtime.sidecar_name,
        runtime_lane: runtime.lane.as_str().to_string(),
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

    // Containment comparison is owned by the shared path-safety primitive
    // (SEC-PATHSAFE-001): normalize both canonicalized paths (verbatim-strip,
    // case-fold, separator-anchor) instead of a raw `Path::starts_with`, which
    // matched correctly only because both sides happened to be canonicalized.
    if !crate::path_safety::is_within(
        &crate::path_safety::normalize(&canonical.to_string_lossy()),
        &crate::path_safety::normalize(&models_dir.to_string_lossy()),
    ) {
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
                    let text = String::from_utf8_lossy(&bytes);
                    for line in text.lines() {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            println!("[llama-server stderr] {}", trimmed);
                            match kind {
                                SidecarKind::Inference => {
                                    if let Some(s) = app.try_state::<LlamaSidecarState>() {
                                        capture_placement_line(s.inner(), trimmed);
                                        capture_error_line(s.inner(), trimmed);
                                    }
                                }
                                SidecarKind::Embedding => {
                                    if let Some(s) = app.try_state::<EmbeddingSidecarState>() {
                                        capture_placement_line(s.inner().inner(), trimmed);
                                        capture_error_line(s.inner().inner(), trimmed);
                                    }
                                }
                            }
                        }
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

fn sidecar_process_path(
    app: &AppHandle,
    path_prepend: Option<&Path>,
) -> CommandResult<Option<String>> {
    let fallback_dir = sidecar_dll_dir(app);
    let Some(first_dir) = path_prepend
        .map(Path::to_path_buf)
        .or_else(|| fallback_dir.clone())
    else {
        return Ok(None);
    };
    let mut entries = vec![first_dir];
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
        .filter(|path| path.join("ggml-cpu-x64.dll").is_file())
        .map(|path| path.to_string_lossy().to_string())
}

fn resolve_runtime_command_plan(
    app: &AppHandle,
    lane: runtime_lanes::RuntimeLane,
    binary_file: &str,
) -> Option<RuntimeCommandPlan> {
    runtime_binaries_dirs(app)
        .into_iter()
        .find_map(|binaries_dir| {
            runtime_command_plan_for_binaries(lane, binary_file, &binaries_dir)
        })
}

fn runtime_command_plan_for_binaries(
    lane: runtime_lanes::RuntimeLane,
    binary_file: &str,
    binaries_dir: &Path,
) -> Option<RuntimeCommandPlan> {
    let runtime_dir = match lane {
        runtime_lanes::RuntimeLane::CudaBlackwell => binaries_dir.join("llama").join("cuda13"),
        _ => binaries_dir.to_path_buf(),
    };
    let executable_path = runtime_dir.join(binary_file);
    executable_path.is_file().then(|| RuntimeCommandPlan {
        executable_path,
        current_dir: runtime_dir.clone(),
        path_prepend: runtime_dir.clone(),
    })
}

/// Locate the `llama-fit-params` binary that ships alongside the runtime-lane
/// llama-server build, so pre-load planning links against the same ggml/cuda
/// DLLs the real load uses.
fn resolve_fit_print_command_plan(
    app: &AppHandle,
    lane: runtime_lanes::RuntimeLane,
) -> Option<RuntimeCommandPlan> {
    runtime_binaries_dirs(app)
        .into_iter()
        .find_map(|binaries_dir| {
            runtime_command_plan_for_binaries(lane, "llama-fit-params.exe", &binaries_dir)
        })
}

fn runtime_binaries_dirs(app: &AppHandle) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    // Prefer the opt-in installed runtime (data_root/deps/llama-runtime), which
    // holds the same `llama/cuda13/` layout as the bundled tree. Purely
    // additive: if it's absent or incomplete, resolution falls through to the
    // bundled/dev candidates below exactly as before.
    if let Some(paths) = app.try_state::<CodeDwellerPaths>() {
        dirs.push(crate::deps_install::component_dir(&paths, "llama-runtime"));
    }
    if let Ok(resource_dir) = app.path().resource_dir() {
        dirs.push(resource_dir.join("binaries"));
    }
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        dirs.push(PathBuf::from(manifest_dir).join("binaries"));
    }
    dedupe_paths(dirs)
}

fn dedupe_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.into_iter().fold(Vec::new(), |mut deduped, path| {
        if !deduped.iter().any(|existing| existing == &path) {
            deduped.push(path);
        }
        deduped
    })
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
    if matches!(kind, SidecarKind::Inference) {
        crate::inference::reset_tool_transport_state_for_app(app);
    }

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
    // Prefer the real llama-server failure reason over a bare exit code.
    inner.last_exit_message = if inner.recent_error_lines.is_empty() {
        exit_message
    } else {
        let detail = inner.recent_error_lines.join("; ");
        format!("{exit_message} — {detail}")
    };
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
        if sidecar.inner.lock().unwrap().load_cancel_requested {
            return Err(CommandError::ModelLoadFailed(
                LOAD_CANCELLED_MESSAGE.to_string(),
            ));
        }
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

async fn capture_sidecar_props(port: u16) -> Option<SidecarProps> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .ok()?;
    let response = client
        .get(format!("http://127.0.0.1:{port}/props"))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json::<SidecarProps>().await.ok()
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

#[derive(Debug, Clone)]
struct VramSnapshot {
    index: u32,
    used_mib: f64,
    total_mib: f64,
}

/// Fresh per-GPU `(index, used_mib, total_mib)` straight from nvidia-smi, for
/// callers that need live VRAM rather than the 60s-cached runtime detection.
pub(crate) fn current_vram_usage() -> Vec<(u32, f64, f64)> {
    query_vram_snapshots()
        .into_iter()
        .map(|snapshot| (snapshot.index, snapshot.used_mib, snapshot.total_mib))
        .collect()
}

fn query_vram_snapshots() -> Vec<VramSnapshot> {
    let Some(path) = NVIDIA_SMI_PATHS
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
    else {
        return Vec::new();
    };
    let Ok(output) = StdCommand::new(path)
        .args([
            "--query-gpu=index,memory.total,memory.used",
            "--format=csv,noheader,nounits",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let parts = line.split(',').map(str::trim).collect::<Vec<_>>();
            if parts.len() < 3 {
                return None;
            }
            Some(VramSnapshot {
                index: parts[0].parse::<u32>().ok()?,
                total_mib: parts[1].parse::<f64>().ok()?,
                used_mib: parts[2].parse::<f64>().ok()?,
            })
        })
        .collect()
}

fn build_measured_placement(
    paths: &CodeDwellerPaths,
    model_id: &str,
    profile: &ModelProfile,
    pre_load: &[VramSnapshot],
    post_load: &[VramSnapshot],
    pending_devices: &[PlacementDevice],
) -> Option<MeasuredPlacement> {
    let mut devices = Vec::new();

    let has_parsed_logs = !pending_devices.is_empty()
        && pending_devices
            .iter()
            .any(|d| d.model_buffer_mi_b.is_some() || d.context_buffer_mi_b.is_some());

    if has_parsed_logs {
        for device in pending_devices {
            if device.name == "Host" {
                continue;
            }
            let mut dev = device.clone();
            if let Some(index) = parse_gpu_index(&device.name) {
                if let Some(post) = post_load.iter().find(|snapshot| snapshot.index == index) {
                    dev.vram_total_mi_b = Some(post.total_mib);
                    dev.used_vram_mi_b = Some(post.used_mib);
                    dev.raw_post_load_used_mi_b = Some(post.used_mib);
                    if let Some(pre) = pre_load.iter().find(|snapshot| snapshot.index == index) {
                        dev.raw_pre_load_used_mi_b = Some(pre.used_mib);
                        dev.measured_delta_mi_b = Some((post.used_mib - pre.used_mib).max(0.0));
                    }
                }
            }
            devices.push(dev);
        }
    } else {
        for post in post_load {
            let pre = pre_load
                .iter()
                .find(|snapshot| snapshot.index == post.index);
            let pre_used = pre
                .map(|snapshot| snapshot.used_mib)
                .unwrap_or(post.used_mib);
            let delta = (post.used_mib - pre_used).max(0.0);
            if delta <= 0.0 {
                continue;
            }
            devices.push(PlacementDevice {
                name: format!("CUDA{}", post.index),
                buffer_size_mi_b: delta,
                raw_pre_load_used_mi_b: Some(pre_used),
                raw_post_load_used_mi_b: Some(post.used_mib),
                used_vram_mi_b: Some(post.used_mib),
                vram_total_mi_b: Some(post.total_mib),
                measured_delta_mi_b: Some(delta),
                model_buffer_mi_b: None,
                context_buffer_mi_b: None,
                compute_buffer_mi_b: None,
                recurrent_buffer_mi_b: None,
            });
        }
    }

    if devices.is_empty() {
        return None;
    }

    let context_size = profile.ctx_size.unwrap_or(DEFAULT_CONTEXT_SIZE);
    let mut kv_per_token_mi_b = None;
    if has_parsed_logs {
        let all_placements = read_measured_placements(paths);
        let profile_key = placement_profile_value(profile);
        let fit_print_plan = all_placements.get(model_id).and_then(|entries| {
            entries.iter().find(|p| {
                p.source == "fit-print-preload"
                    && placement_profile_value(&p.profile) == profile_key
            })
        });

        if let Some(plan) = fit_print_plan {
            kv_per_token_mi_b = plan.kv_per_token_mi_b;
            for device in devices.iter_mut() {
                if let (Some(plan_dev), Some(plan_ctx_size)) = (
                    plan.devices.iter().find(|d| d.name == device.name),
                    plan.context_size,
                ) {
                    if let (Some(plan_ctx_buf), Some(device_ctx_buf)) =
                        (plan_dev.context_buffer_mi_b, device.context_buffer_mi_b)
                    {
                        let slope = (plan_ctx_buf / plan_ctx_size as f64).max(0.0);
                        let pure_ctx_cost = slope * context_size as f64;
                        let intercept = (device_ctx_buf - pure_ctx_cost).max(0.0);
                        device.context_buffer_mi_b = Some(pure_ctx_cost);
                        device.compute_buffer_mi_b =
                            Some(device.compute_buffer_mi_b.unwrap_or(0.0) + intercept);
                    }
                }
            }
        } else {
            let total_kv: f64 = devices.iter().filter_map(|d| d.context_buffer_mi_b).sum();
            if total_kv > 0.0 && context_size > 0 {
                kv_per_token_mi_b = Some(total_kv / context_size as f64);
            }
        }
    }

    Some(MeasuredPlacement {
        model_id: model_id.to_string(),
        source: "measured-load".to_string(),
        profile: profile.clone(),
        devices,
        measured_at: Local::now().to_rfc3339(),
        context_size: Some(context_size),
        kv_per_token_mi_b,
    })
}

fn is_cuda_device_name(name: &str) -> bool {
    name.len() > 4
        && name.starts_with("CUDA")
        && name[4..]
            .chars()
            .all(|character| character.is_ascii_digit())
}

/// Parse `llama-fit-params --fit-print` stdout rows of the form
/// `CUDA0 <model> <context> <compute>` (MiB) into placement devices, summing
/// the three buffers into a single residency figure (`bufferSizeMiB`) that the
/// allocator consumes the same way it consumes a measured nvidia-smi delta.
/// Fit a line through two fit-print context-buffer samples per device: the
/// slope is the true per-token KV cost, the intercept is llama.cpp's fixed
/// context-buffer overhead (allocation padding, per-slot bookkeeping).
/// Rewrites each device so `context_buffer / ctx_hi` recovers the pure slope
/// and folds the intercept into the compute buffer, keeping the projected
/// total at `ctx_hi` equal to what fit-print reported.
fn separate_kv_slope_from_overhead(
    devices: &mut [PlacementDevice],
    devices_lo: &[PlacementDevice],
    ctx_lo: u32,
    ctx_hi: u32,
) {
    if devices_lo.is_empty() || ctx_lo >= ctx_hi {
        return;
    }
    let ctx_span = (ctx_hi - ctx_lo) as f64;
    for device in devices.iter_mut() {
        let (Some(ctx_buf_hi), Some(lo_device)) = (
            device.context_buffer_mi_b,
            devices_lo.iter().find(|d| d.name == device.name),
        ) else {
            continue;
        };
        let Some(ctx_buf_lo) = lo_device.context_buffer_mi_b else {
            continue;
        };
        let slope = ((ctx_buf_hi - ctx_buf_lo) / ctx_span).max(0.0);
        let intercept = (ctx_buf_hi - slope * ctx_hi as f64).max(0.0);
        device.context_buffer_mi_b = Some(slope * ctx_hi as f64);
        device.compute_buffer_mi_b = Some(device.compute_buffer_mi_b.unwrap_or(0.0) + intercept);
        device.buffer_size_mi_b = device.model_buffer_mi_b.unwrap_or(0.0)
            + device.context_buffer_mi_b.unwrap_or(0.0)
            + device.compute_buffer_mi_b.unwrap_or(0.0);
    }
}

fn parse_fit_print_output(stdout: &str) -> Vec<PlacementDevice> {
    stdout
        .lines()
        .filter_map(|line| {
            let parts = line.split_whitespace().collect::<Vec<_>>();
            if parts.len() < 4 {
                return None;
            }
            let name = parts[0];
            if !(is_cuda_device_name(name) || name == "Host") {
                return None;
            }
            let model = parts[1].parse::<f64>().ok()?;
            let context = parts[2].parse::<f64>().ok()?;
            let compute = parts[3].parse::<f64>().ok()?;
            let residency = model + context + compute;
            Some(PlacementDevice {
                name: name.to_string(),
                buffer_size_mi_b: residency,
                raw_pre_load_used_mi_b: None,
                raw_post_load_used_mi_b: None,
                used_vram_mi_b: None,
                vram_total_mi_b: None,
                measured_delta_mi_b: None,
                model_buffer_mi_b: Some(model),
                context_buffer_mi_b: Some(context),
                compute_buffer_mi_b: Some(compute),
                recurrent_buffer_mi_b: None,
            })
        })
        .collect()
}

fn parse_gpu_index(name: &str) -> Option<u32> {
    if name.starts_with("CUDA") {
        name[4..].parse::<u32>().ok()
    } else {
        None
    }
}

fn parse_breakdown_line(
    line: &str,
) -> Option<(String, f64, f64, f64, f64, Option<f64>, Option<f64>)> {
    if !line.contains('|') {
        return None;
    }
    let parts: Vec<&str> = line.split('|').collect();
    if parts.len() < 3 {
        return None;
    }
    let part2 = parts[1].trim();
    let part3 = parts[2].trim();

    let name = if part2.contains("Host") {
        "Host".to_string()
    } else if let Some(idx) = part2.find("CUDA") {
        let after_cuda = &part2[idx..];
        let end_idx = after_cuda
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(after_cuda.len());
        after_cuda[..end_idx].to_string()
    } else {
        return None;
    };

    // Check for parentheses
    if let (Some(start), Some(end)) = (part3.find('('), part3.find(')')) {
        let inside = &part3[start + 1..end];
        let eq_parts: Vec<&str> = inside.split('=').map(|s| s.trim()).collect();
        if eq_parts.len() == 2 {
            let used = eq_parts[0].parse::<f64>().ok()?;
            let plus_parts: Vec<&str> = eq_parts[1].split('+').map(|s| s.trim()).collect();
            if plus_parts.len() == 3 {
                let model = plus_parts[0].parse::<f64>().ok()?;
                let context = plus_parts[1].parse::<f64>().ok()?;
                let compute = plus_parts[2].parse::<f64>().ok()?;

                // Parse total and free from the outer part
                let outer_eq_parts: Vec<&str> =
                    part3[..start].split('=').map(|s| s.trim()).collect();
                let mut total = None;
                let mut free = None;
                if !outer_eq_parts.is_empty() {
                    total = outer_eq_parts[0].parse::<f64>().ok();
                }
                if outer_eq_parts.len() >= 2 {
                    if let Some(plus_idx) = outer_eq_parts[1].find('+') {
                        free = outer_eq_parts[1][..plus_idx].trim().parse::<f64>().ok();
                    }
                }

                return Some((name, model, context, compute, used, total, free));
            }
        }
    } else {
        // Host format: 344 = 272 + 0 + 72
        let eq_parts: Vec<&str> = part3.split('=').map(|s| s.trim()).collect();
        if eq_parts.len() == 2 {
            let used = eq_parts[0].parse::<f64>().ok()?;
            let plus_parts: Vec<&str> = eq_parts[1].split('+').map(|s| s.trim()).collect();
            if plus_parts.len() == 3 {
                let model = plus_parts[0].parse::<f64>().ok()?;
                let context = plus_parts[1].parse::<f64>().ok()?;
                let compute = plus_parts[2].parse::<f64>().ok()?;
                return Some((name, model, context, compute, used, None, None));
            }
        }
    }
    None
}

fn parse_load_tensors_line(line: &str) -> Option<(String, f64)> {
    if !line.contains("load_tensors:") || !line.contains("model buffer size") {
        return None;
    }
    let parts: Vec<&str> = line.split("model buffer size").collect();
    if parts.len() < 2 {
        return None;
    }
    let left = parts[0].trim();
    let right = parts[1].trim();

    let name = if let Some(idx) = left.find("load_tensors:") {
        let device_part = left[idx + "load_tensors:".len()..].trim();
        if device_part.contains("CPU_Mapped") {
            "Host".to_string()
        } else {
            device_part.to_string()
        }
    } else {
        return None;
    };

    let val_part = right.trim_start_matches('=').trim();
    let val_tokens: Vec<&str> = val_part.split_whitespace().collect();
    if !val_tokens.is_empty() {
        if let Ok(val) = val_tokens[0].parse::<f64>() {
            return Some((name, val));
        }
    }
    None
}

fn parse_kv_cache_line(line: &str) -> Option<(String, f64)> {
    if !line.contains("llama_kv_cache:") || !line.contains("KV buffer size") {
        return None;
    }
    let parts: Vec<&str> = line.split("KV buffer size").collect();
    if parts.len() < 2 {
        return None;
    }
    let left = parts[0].trim();
    let right = parts[1].trim();

    let name = if let Some(idx) = left.find("llama_kv_cache:") {
        let device_part = left[idx + "llama_kv_cache:".len()..].trim();
        device_part.to_string()
    } else {
        return None;
    };

    let val_part = right.trim_start_matches('=').trim();
    let val_tokens: Vec<&str> = val_part.split_whitespace().collect();
    if !val_tokens.is_empty() {
        if let Ok(val) = val_tokens[0].parse::<f64>() {
            return Some((name, val));
        }
    }
    None
}

fn parse_recurrent_line(line: &str) -> Option<(String, f64)> {
    if !line.contains("llama_memory_recurrent:") || !line.contains("RS buffer size") {
        return None;
    }
    let parts: Vec<&str> = line.split("RS buffer size").collect();
    if parts.len() < 2 {
        return None;
    }
    let left = parts[0].trim();
    let right = parts[1].trim();

    let name = if let Some(idx) = left.find("llama_memory_recurrent:") {
        let device_part = left[idx + "llama_memory_recurrent:".len()..].trim();
        device_part.to_string()
    } else {
        return None;
    };

    let val_part = right.trim_start_matches('=').trim();
    let val_tokens: Vec<&str> = val_part.split_whitespace().collect();
    if !val_tokens.is_empty() {
        if let Ok(val) = val_tokens[0].parse::<f64>() {
            return Some((name, val));
        }
    }
    None
}

fn parse_compute_line(line: &str) -> Option<(String, f64)> {
    if !line.contains("sched_reserve:") || !line.contains("compute buffer size") {
        return None;
    }
    let parts: Vec<&str> = line.split("compute buffer size").collect();
    if parts.len() < 2 {
        return None;
    }
    let left = parts[0].trim();
    let right = parts[1].trim();

    let name = if let Some(idx) = left.find("sched_reserve:") {
        let device_part = left[idx + "sched_reserve:".len()..].trim();
        device_part.to_string()
    } else {
        return None;
    };

    let val_part = right.trim_start_matches('=').trim();
    let val_tokens: Vec<&str> = val_part.split_whitespace().collect();
    if !val_tokens.is_empty() {
        if let Ok(val) = val_tokens[0].parse::<f64>() {
            return Some((name, val));
        }
    }
    None
}

fn recalculate_buffer_size(device: &mut PlacementDevice) {
    let model = device.model_buffer_mi_b.unwrap_or(0.0);
    let context = device.context_buffer_mi_b.unwrap_or(0.0);
    let compute = device.compute_buffer_mi_b.unwrap_or(0.0);
    let recurrent = device.recurrent_buffer_mi_b.unwrap_or(0.0);
    device.buffer_size_mi_b = model + context + compute + recurrent;
}

// Retain llama-server stderr lines that describe a load failure so the load
// command can report the actual cause. llama.cpp prefixes error lines with
// " E " (level marker); we also match common failure keywords.
fn capture_error_line(sidecar: &LlamaSidecarState, line: &str) {
    let lower = line.to_ascii_lowercase();
    let is_error = line.contains(" E ")
        || lower.contains("error")
        || lower.contains("failed")
        || lower.contains("unknown model architecture")
        || lower.contains("exiting due to");
    if !is_error {
        return;
    }
    let mut inner = sidecar.inner.lock().unwrap();
    inner.recent_error_lines.push(line.to_string());
    let len = inner.recent_error_lines.len();
    if len > 16 {
        inner.recent_error_lines.drain(0..len - 16);
    }
}

fn capture_placement_line(sidecar: &LlamaSidecarState, line: &str) {
    if let Some((name, model, context, compute, used, total, free)) = parse_breakdown_line(line) {
        let mut inner = sidecar.inner.lock().unwrap();
        let idx_opt = inner.pending_devices.iter().position(|d| d.name == name);
        let mut device = PlacementDevice {
            name: name.clone(),
            buffer_size_mi_b: model + context + compute,
            raw_pre_load_used_mi_b: free.map(|f| total.unwrap_or(0.0) - f),
            model_buffer_mi_b: Some(model),
            context_buffer_mi_b: Some(context),
            compute_buffer_mi_b: Some(compute),
            recurrent_buffer_mi_b: None,
            raw_post_load_used_mi_b: Some(used),
            used_vram_mi_b: Some(used),
            vram_total_mi_b: total,
            measured_delta_mi_b: None,
        };
        if let Some(idx) = idx_opt {
            let existing = &mut inner.pending_devices[idx];
            existing.buffer_size_mi_b = device.buffer_size_mi_b;
            existing.model_buffer_mi_b = device.model_buffer_mi_b;
            existing.context_buffer_mi_b = device.context_buffer_mi_b;
            existing.compute_buffer_mi_b = device.compute_buffer_mi_b;
            existing.raw_post_load_used_mi_b = device.raw_post_load_used_mi_b;
            existing.used_vram_mi_b = device.used_vram_mi_b;
            existing.vram_total_mi_b = device.vram_total_mi_b;
            recalculate_buffer_size(existing);
        } else {
            recalculate_buffer_size(&mut device);
            inner.pending_devices.push(device);
        }
        return;
    }

    if let Some((name, model)) = parse_load_tensors_line(line) {
        let mut inner = sidecar.inner.lock().unwrap();
        let idx_opt = inner.pending_devices.iter().position(|d| d.name == name);
        if let Some(idx) = idx_opt {
            let existing = &mut inner.pending_devices[idx];
            existing.model_buffer_mi_b = Some(model);
            recalculate_buffer_size(existing);
        } else {
            let mut device = PlacementDevice {
                name,
                buffer_size_mi_b: model,
                raw_pre_load_used_mi_b: None,
                raw_post_load_used_mi_b: None,
                used_vram_mi_b: None,
                vram_total_mi_b: None,
                measured_delta_mi_b: None,
                model_buffer_mi_b: Some(model),
                context_buffer_mi_b: None,
                compute_buffer_mi_b: None,
                recurrent_buffer_mi_b: None,
            };
            recalculate_buffer_size(&mut device);
            inner.pending_devices.push(device);
        }
        return;
    }

    if let Some((name, kv)) = parse_kv_cache_line(line) {
        let mut inner = sidecar.inner.lock().unwrap();
        let idx_opt = inner.pending_devices.iter().position(|d| d.name == name);
        if let Some(idx) = idx_opt {
            let existing = &mut inner.pending_devices[idx];
            existing.context_buffer_mi_b = Some(kv);
            recalculate_buffer_size(existing);
        } else {
            let mut device = PlacementDevice {
                name,
                buffer_size_mi_b: kv,
                raw_pre_load_used_mi_b: None,
                raw_post_load_used_mi_b: None,
                used_vram_mi_b: None,
                vram_total_mi_b: None,
                measured_delta_mi_b: None,
                model_buffer_mi_b: None,
                context_buffer_mi_b: Some(kv),
                compute_buffer_mi_b: None,
                recurrent_buffer_mi_b: None,
            };
            recalculate_buffer_size(&mut device);
            inner.pending_devices.push(device);
        }
        return;
    }

    if let Some((name, rs)) = parse_recurrent_line(line) {
        let mut inner = sidecar.inner.lock().unwrap();
        let idx_opt = inner.pending_devices.iter().position(|d| d.name == name);
        if let Some(idx) = idx_opt {
            let existing = &mut inner.pending_devices[idx];
            existing.recurrent_buffer_mi_b = Some(rs);
            recalculate_buffer_size(existing);
        } else {
            let mut device = PlacementDevice {
                name,
                buffer_size_mi_b: rs,
                raw_pre_load_used_mi_b: None,
                raw_post_load_used_mi_b: None,
                used_vram_mi_b: None,
                vram_total_mi_b: None,
                measured_delta_mi_b: None,
                model_buffer_mi_b: None,
                context_buffer_mi_b: None,
                compute_buffer_mi_b: None,
                recurrent_buffer_mi_b: Some(rs),
            };
            recalculate_buffer_size(&mut device);
            inner.pending_devices.push(device);
        }
        return;
    }

    if let Some((name, compute)) = parse_compute_line(line) {
        let mut inner = sidecar.inner.lock().unwrap();
        let idx_opt = inner.pending_devices.iter().position(|d| d.name == name);
        if let Some(idx) = idx_opt {
            let existing = &mut inner.pending_devices[idx];
            existing.compute_buffer_mi_b = Some(compute);
            recalculate_buffer_size(existing);
        } else {
            let mut device = PlacementDevice {
                name,
                buffer_size_mi_b: compute,
                raw_pre_load_used_mi_b: None,
                raw_post_load_used_mi_b: None,
                used_vram_mi_b: None,
                vram_total_mi_b: None,
                measured_delta_mi_b: None,
                model_buffer_mi_b: None,
                context_buffer_mi_b: None,
                compute_buffer_mi_b: Some(compute),
                recurrent_buffer_mi_b: None,
            };
            recalculate_buffer_size(&mut device);
            inner.pending_devices.push(device);
        }
        return;
    }
}

fn measured_placements_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("vram-placements.json")
}

pub(crate) fn read_measured_placements(
    paths: &CodeDwellerPaths,
) -> BTreeMap<String, Vec<MeasuredPlacement>> {
    let path = measured_placements_path(paths);
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    serde_json::from_str::<BTreeMap<String, Vec<MeasuredPlacement>>>(&raw).unwrap_or_default()
}

fn persist_measured_placement(
    paths: &CodeDwellerPaths,
    placement: &MeasuredPlacement,
) -> CommandResult<()> {
    let mut placements = read_measured_placements(paths);
    let entries = placements.entry(placement.model_id.clone()).or_default();
    entries.retain(|entry| !same_placement_profile(&entry.profile, &placement.profile));
    entries.insert(0, placement.clone());
    entries.truncate(8);
    fs::create_dir_all(&paths.config)
        .map_err(|error| CommandError::ModelLoadFailed(format!("create config dir: {error}")))?;
    let bytes = serde_json::to_vec_pretty(&placements)
        .map_err(|error| CommandError::ModelLoadFailed(format!("serialize placements: {error}")))?;
    fs::write(measured_placements_path(paths), bytes)
        .map_err(|error| CommandError::ModelLoadFailed(format!("write placements: {error}")))?;
    Ok(())
}

fn same_placement_profile(left: &ModelProfile, right: &ModelProfile) -> bool {
    placement_profile_value(left) == placement_profile_value(right)
}

fn placement_profile_value(profile: &ModelProfile) -> Value {
    let mut value = Map::new();
    value.insert(
        "nGpuLayers".to_string(),
        json!(profile.n_gpu_layers.unwrap_or(0)),
    );
    value.insert("tensorSplit".to_string(), json!(profile.tensor_split));
    value.insert(
        "ctxSize".to_string(),
        json!(profile.ctx_size.unwrap_or(DEFAULT_CONTEXT_SIZE)),
    );
    value.insert(
        "cacheTypeK".to_string(),
        json!(profile
            .cache_type_k
            .as_deref()
            .unwrap_or(DEFAULT_CACHE_TYPE)),
    );
    value.insert(
        "cacheTypeV".to_string(),
        json!(profile
            .cache_type_v
            .as_deref()
            .unwrap_or(DEFAULT_CACHE_TYPE)),
    );
    value.insert(
        "batchSize".to_string(),
        json!(profile.batch_size.unwrap_or(DEFAULT_BATCH_SIZE)),
    );
    value.insert(
        "ubatchSize".to_string(),
        json!(profile.ubatch_size.unwrap_or(DEFAULT_UBATCH_SIZE)),
    );
    value.insert(
        "parallel".to_string(),
        json!(profile
            .parallel
            .or(profile.parallel_slots)
            .unwrap_or(1)
            .max(1)),
    );
    value.insert(
        "flashAttention".to_string(),
        json!(profile.flash_attention.unwrap_or(DEFAULT_FLASH_ATTENTION)),
    );
    value.insert("mmproj".to_string(), json!(profile.mmproj));
    value.insert(
        "embeddingModelId".to_string(),
        json!(profile.embedding_model_id),
    );
    value.insert(
        "embeddingMode".to_string(),
        json!(profile.embedding_mode.unwrap_or(false)),
    );
    value.insert(
        "specType".to_string(),
        json!(profile.spec_type.as_deref().unwrap_or("disabled")),
    );
    value.insert(
        "specDraftNMax".to_string(),
        json!(profile.spec_draft_n_max.unwrap_or(2).clamp(1, 20)),
    );
    Value::Object(value)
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
        chat_template: inner.last_chat_template.clone(),
        chat_template_caps: inner.last_chat_template_caps.clone(),
        vision: inner.last_vision,
        role: inner.last_role.clone(),
    }
}

pub(crate) fn sidecar_status_snapshot(sidecar: &LlamaSidecarState) -> SidecarStatus {
    sidecar_status(sidecar)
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

/// Best-effort synchronous termination of every running llama-server child,
/// called from the Tauri exit handler. Dropping a `CommandChild` only detaches
/// it, so without this an app close leaves the sidecar orphaned and still
/// holding the model in VRAM.
pub fn terminate_sidecars_on_exit(app: &AppHandle) {
    terminate_sidecar_child(app.state::<LlamaSidecarState>().inner());
    terminate_sidecar_child(app.state::<EmbeddingSidecarState>().inner().inner());
}

fn terminate_sidecar_child(state: &LlamaSidecarState) {
    let (child, pid) = {
        let Ok(mut inner) = state.inner.lock() else {
            return;
        };
        inner.loaded = false;
        inner.health_ready = false;
        (inner.child.take(), inner.pid.take())
    };
    if let Some(child) = child {
        let _ = child.kill();
    }
    // Fall back to a hard kill by PID (whole tree) in case the handle was
    // already gone but the process kept running.
    if let Some(pid) = pid {
        force_kill_pid(pid);
    }
}

fn force_kill_pid(pid: u32) {
    #[cfg(windows)]
    {
        let _ = StdCommand::new("C:\\Windows\\System32\\taskkill.exe")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .output();
    }
    #[cfg(not(windows))]
    {
        let _ = StdCommand::new("/bin/kill")
            .args(["-9", &pid.to_string()])
            .output();
    }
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
        | CommandError::EventEmitFailed(message)
        | CommandError::ExecutionLogWriteFailed(message)
        | CommandError::SerializationFailed(message)
        | CommandError::SnapshotFailed(message)
        | CommandError::ModelLoadFailed(message)
        | CommandError::ModelControlFailed(message)
        | CommandError::FrontierProviderFailed(message)
        | CommandError::SubscriptionFailed(message)
        | CommandError::PermissionFailed(message)
        | CommandError::AutonomousFailed(message)
        | CommandError::ToolFailed(message)
        | CommandError::GitFailed(message)
        | CommandError::InferenceFailed(message)
        | CommandError::ModelProfileFailed(message)
        | CommandError::EmbeddingFailed(message)
        | CommandError::TaskBoardFailed(message)
        | CommandError::SubagentExecutionUnavailable(message)
        | CommandError::LegacyDelegatedUnsupported(message)
        | CommandError::CompactFailed(message)
        | CommandError::SessionFailed(message)
        | CommandError::SlashCommandFailed(message)
        | CommandError::BootFailed(message)
        | CommandError::BootstrapFailed(message)
        | CommandError::KnowledgeFailed(message)
        | CommandError::PulseFailed(message)
        | CommandError::SubAgentFailed(message)
        | CommandError::BrowserFailed(message)
        | CommandError::ConsoleFailed(message)
        | CommandError::MessagingFailed(message)
        | CommandError::DataPortabilityFailed(message)
        | CommandError::PreferencesFailed(message)
        | CommandError::SecretVaultFailed(message)
        | CommandError::SecretSessionFailed(message)
        | CommandError::LogsFailed(message)
        | CommandError::ParserProfileFailed(message)
        | CommandError::SoulRegistryFailed(message)
        | CommandError::SkillFailed(message)
        | CommandError::McpFailed(message) => message.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_lanes::RuntimeLane;

    fn assert_model_load_failed(result: CommandResult<Option<Vec<f32>>>, expected: &str) {
        match result {
            Err(CommandError::ModelLoadFailed(message)) => {
                assert!(
                    message.contains(expected),
                    "expected error to contain {expected:?}, got {message:?}"
                );
            }
            other => panic!("expected ModelLoadFailed, got {other:?}"),
        }
    }

    // --- mmproj auto-attach: sibling projector matching ------------------------

    fn stems(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn mmproj_match_prefers_same_family_and_size() {
        let candidates = stems(&[
            "mmproj-Qwen2.5-VL-7B-Instruct-f16",
            "mmproj-google_gemma-3-12b-it-f16",
        ]);
        assert_eq!(
            pick_mmproj_candidate("google_gemma-3-12b-it-qat-q4_0", &candidates, 5),
            Some(1)
        );
    }

    #[test]
    fn mmproj_match_rejects_cross_family_even_when_lone_candidate() {
        let candidates = stems(&["mmproj-Qwen2.5-VL-7B-Instruct-f16"]);
        assert_eq!(
            pick_mmproj_candidate("google_gemma-3-12b-it-qat-q4_0", &candidates, 5),
            None
        );
    }

    #[test]
    fn mmproj_match_ignores_shared_quant_markers() {
        // q4_0 appears in both names but is packaging, not identity.
        let candidates = stems(&["mmproj-qwen2-vl-2b-q4_0"]);
        assert_eq!(pick_mmproj_candidate("llama-3-8b-q4_0", &candidates, 4), None);
    }

    #[test]
    fn mmproj_match_accepts_bare_projector_in_dedicated_folder() {
        // HF repo layout: one model + one "mmproj-f16.gguf" in its own folder.
        let candidates = stems(&["mmproj-f16"]);
        assert_eq!(
            pick_mmproj_candidate("gemma-3-12b-it-q4_0", &candidates, 1),
            Some(0)
        );
    }

    #[test]
    fn mmproj_match_rejects_bare_projector_in_shared_folder() {
        let candidates = stems(&["mmproj-f16"]);
        assert_eq!(pick_mmproj_candidate("gemma-3-12b-it-q4_0", &candidates, 3), None);
    }

    #[test]
    fn mmproj_match_picks_exact_size_variant_over_smaller_sibling() {
        let candidates = stems(&[
            "mmproj-gemma-3-4b-it-f16",
            "mmproj-gemma-3-12b-it-f16",
        ]);
        assert_eq!(
            pick_mmproj_candidate("gemma-3-12b-it-qat-q4_0", &candidates, 4),
            Some(1)
        );
    }

    #[test]
    fn identity_tokens_strip_quant_and_packaging() {
        let tokens = model_identity_tokens("google_gemma-3-12b-it-qat-q4_K_M");
        assert!(tokens.contains("gemma"));
        assert!(tokens.contains("12b"));
        assert!(tokens.contains("3"));
        assert!(!tokens.contains("q4"));
        assert!(!tokens.contains("k"));
        assert!(!tokens.contains("m"));
        assert!(!tokens.contains("qat"));
        assert!(!tokens.contains("it"));
    }

    // --- fit-print pre-load plan: KV slope/overhead separation ----------------

    fn fit_device(name: &str, model: f64, context: f64, compute: f64) -> PlacementDevice {
        PlacementDevice {
            name: name.to_string(),
            buffer_size_mi_b: model + context + compute,
            raw_pre_load_used_mi_b: None,
            raw_post_load_used_mi_b: None,
            used_vram_mi_b: None,
            vram_total_mi_b: None,
            measured_delta_mi_b: None,
            model_buffer_mi_b: Some(model),
            context_buffer_mi_b: Some(context),
            compute_buffer_mi_b: Some(compute),
            recurrent_buffer_mi_b: None,
        }
    }

    // Real fit-print samples (Qwythos-9B, q8_0 KV, parallel 5): the context
    // buffer at 8192 tokens is padding-dominated; dividing it by ctx inflates
    // the per-token rate ~25x. The two-point fit must recover the true slope.
    #[test]
    fn separate_kv_slope_strips_fixed_overhead() {
        let mut hi = vec![
            fit_device("CUDA0", 4605.0, 512.0, 228.0),
            fit_device("CUDA1", 3464.0, 280.0, 501.0),
        ];
        let lo = vec![
            fit_device("CUDA0", 4605.0, 260.0, 145.0),
            fit_device("CUDA1", 3464.0, 129.0, 501.0),
        ];
        separate_kv_slope_from_overhead(&mut hi, &lo, 8192, 32768);

        // Slopes: (512-260)/24576 and (280-129)/24576 MiB per token.
        let kv0 = hi[0].context_buffer_mi_b.unwrap();
        let kv1 = hi[1].context_buffer_mi_b.unwrap();
        assert!((kv0 / 32768.0 - 252.0 / 24576.0).abs() < 1e-9);
        assert!((kv1 / 32768.0 - 151.0 / 24576.0).abs() < 1e-9);
        // Intercepts folded into compute; total at ctx_hi unchanged.
        assert!((hi[0].buffer_size_mi_b - (4605.0 + 512.0 + 228.0)).abs() < 1e-6);
        assert!((hi[1].buffer_size_mi_b - (3464.0 + 280.0 + 501.0)).abs() < 1e-6);
        // Extrapolation to 1M context stays sane (~14 GiB on CUDA0, not 300+).
        let projected_1m = kv0 / 32768.0 * 1_048_576.0;
        assert!(projected_1m < 16_384.0, "got {projected_1m}");
    }

    #[test]
    fn separate_kv_slope_keeps_plan_when_low_sample_missing() {
        let mut hi = vec![fit_device("CUDA0", 4605.0, 512.0, 228.0)];
        let original = hi[0].clone();
        separate_kv_slope_from_overhead(&mut hi, &[], 8192, 32768);
        assert_eq!(hi[0].context_buffer_mi_b, original.context_buffer_mi_b);
        assert_eq!(hi[0].compute_buffer_mi_b, original.compute_buffer_mi_b);
    }

    #[test]
    fn separate_kv_slope_clamps_negative_slope() {
        // A noisy low sample larger than the high sample must not produce a
        // negative per-token rate.
        let mut hi = vec![fit_device("CUDA0", 4605.0, 200.0, 228.0)];
        let lo = vec![fit_device("CUDA0", 4605.0, 260.0, 145.0)];
        separate_kv_slope_from_overhead(&mut hi, &lo, 8192, 32768);
        assert_eq!(hi[0].context_buffer_mi_b, Some(0.0));
        assert_eq!(hi[0].compute_buffer_mi_b, Some(228.0 + 200.0));
    }

    // --- SEC-PATHSAFE-001: models-dir containment routed through path_safety ----

    fn temp_paths_with_models(label: &str) -> (PathBuf, CodeDwellerPaths) {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let data_root = std::env::temp_dir().join(format!("cd-sidecar-{label}-{unique}"));
        std::fs::create_dir_all(data_root.join("models")).unwrap();
        let source_root = data_root.join("project");
        std::fs::create_dir_all(&source_root).unwrap();
        let paths =
            CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), source_root);
        (data_root, paths)
    }

    #[test]
    fn resolve_model_file_accepts_model_under_models_dir() {
        let (data_root, paths) = temp_paths_with_models("ok");
        std::fs::create_dir_all(paths.models.join("sub")).unwrap();
        std::fs::write(paths.models.join("sub/model.gguf"), b"x").unwrap();
        let resolved =
            resolve_model_file(&paths, "sub/model.gguf").expect("resolves under models/");
        assert!(resolved.is_file());
        let _ = std::fs::remove_dir_all(&data_root);
    }

    // Backslash separators in the model id resolve to the same file.
    #[cfg(windows)]
    #[test]
    fn resolve_model_file_accepts_mixed_separators() {
        let (data_root, paths) = temp_paths_with_models("sep");
        std::fs::create_dir_all(paths.models.join("sub")).unwrap();
        std::fs::write(paths.models.join("sub/model.gguf"), b"x").unwrap();
        let resolved =
            resolve_model_file(&paths, "sub\\model.gguf").expect("resolves with backslash sep");
        assert!(resolved.is_file());
        let _ = std::fs::remove_dir_all(&data_root);
    }

    // Case-insensitive model id still resolves (NTFS) and passes containment.
    #[cfg(windows)]
    #[test]
    fn resolve_model_file_accepts_case_mismatch() {
        let (data_root, paths) = temp_paths_with_models("case");
        std::fs::write(paths.models.join("model.gguf"), b"x").unwrap();
        let resolved = resolve_model_file(&paths, "MODEL.GGUF").expect("case-insensitive resolve");
        assert!(resolved.is_file());
        let _ = std::fs::remove_dir_all(&data_root);
    }

    // A models root spelled in uppercase still contains the resolved model file
    // (the old raw `starts_with` relied on both sides being identically spelled
    // by canonicalize).
    #[cfg(windows)]
    #[test]
    fn resolve_model_file_tolerates_uppercase_root_spelling() {
        let (data_root, _paths) = temp_paths_with_models("rootcase");
        std::fs::write(data_root.join("models").join("model.gguf"), b"x").unwrap();
        let upper_root = PathBuf::from(data_root.to_string_lossy().to_uppercase());
        let paths =
            CodeDwellerPaths::from_roots(upper_root, "test".to_string(), data_root.join("project"));
        let resolved = resolve_model_file(&paths, "model.gguf")
            .expect("resolves under uppercase-spelled models root");
        assert!(resolved.is_file());
        let _ = std::fs::remove_dir_all(&data_root);
    }

    // A `..` hop in the model id is rejected before any filesystem resolution.
    #[test]
    fn resolve_model_file_rejects_parent_traversal() {
        let (data_root, paths) = temp_paths_with_models("escape");
        let err = resolve_model_file(&paths, "../secret.gguf").unwrap_err();
        assert!(matches!(err, CommandError::ModelLoadFailed(_)));
        let _ = std::fs::remove_dir_all(&data_root);
    }

    // A `..` hop with backslash in the model id is rejected before filesystem resolution (Windows-only).
    #[cfg(windows)]
    #[test]
    fn resolve_model_file_rejects_parent_traversal_windows() {
        let (data_root, paths) = temp_paths_with_models("escape_win");
        let err = resolve_model_file(&paths, "..\\secret.gguf").unwrap_err();
        assert!(matches!(err, CommandError::ModelLoadFailed(_)));
        let _ = std::fs::remove_dir_all(&data_root);
    }

    #[test]
    fn cpu_lane_does_not_pass_tensor_split() {
        let result = tensor_split_for_launch(Some(&[0.5, 0.5]), RuntimeLane::CpuOnly, 0)
            .expect("cpu lane tensor split should be ignored");

        assert_eq!(result, None);
    }

    #[test]
    fn sidecar_status_exposes_runtime_chat_template_props() {
        let sidecar = LlamaSidecarState::default();
        {
            let mut inner = sidecar.inner.lock().unwrap();
            inner.loaded = true;
            inner.model_id = "local.gguf".to_string();
            inner.port = 4321;
            inner.context_max = 8192;
            inner.last_chat_template = Some("{{ system }} {{ user }}".to_string());
            inner.last_chat_template_caps = Some(json!({ "supports_system_role": true }));
        }

        let status = sidecar_status(&sidecar);
        let serialized = serde_json::to_value(status).expect("status serializes");

        assert_eq!(serialized["chatTemplate"], "{{ system }} {{ user }}");
        assert_eq!(serialized["chatTemplateCaps"]["supports_system_role"], true);
    }

    #[test]
    fn single_gpu_omits_single_device_tensor_split() {
        let result = tensor_split_for_launch(Some(&[1.0]), RuntimeLane::CudaModern, 1)
            .expect("single-gpu tensor split should be omitted");

        assert_eq!(result, None);
    }

    #[test]
    fn single_gpu_rejects_multi_entry_tensor_split() {
        assert_model_load_failed(
            tensor_split_for_launch(Some(&[0.5, 0.5]), RuntimeLane::CudaModern, 1),
            "1 detected GPU",
        );
    }

    #[test]
    fn multi_gpu_accepts_matching_tensor_split_count() {
        let result = tensor_split_for_launch(Some(&[0.5, 0.5]), RuntimeLane::CudaModern, 2)
            .expect("matching multi-gpu tensor split should be accepted");

        assert_eq!(result, Some(vec![0.5, 0.5]));
    }

    #[test]
    fn multi_gpu_rejects_mismatched_tensor_split_count() {
        assert_model_load_failed(
            tensor_split_for_launch(Some(&[0.34, 0.33, 0.33]), RuntimeLane::CudaModern, 2),
            "2 detected GPUs",
        );
    }

    #[test]
    fn rejects_non_finite_tensor_split_values() {
        assert_model_load_failed(
            tensor_split_for_launch(Some(&[1.0, f32::NAN]), RuntimeLane::CudaModern, 2),
            "finite non-negative",
        );
    }

    #[test]
    fn cuda_blackwell_uses_colocated_cuda13_runtime_folder() {
        let root = std::env::temp_dir().join(format!(
            "code-dweller-cuda13-runtime-test-{}",
            std::process::id()
        ));
        let runtime_dir = root.join("llama").join("cuda13");
        std::fs::create_dir_all(&runtime_dir).expect("create runtime dir");
        let binary_file = RuntimeLane::CudaBlackwell.binary_file();
        std::fs::write(runtime_dir.join(binary_file), b"").expect("create runtime exe");

        let plan =
            runtime_command_plan_for_binaries(RuntimeLane::CudaBlackwell, binary_file, &root)
                .expect("cuda-blackwell should resolve to colocated runtime");

        assert_eq!(plan.executable_path, runtime_dir.join(binary_file));
        assert_eq!(plan.current_dir, runtime_dir);
        assert_eq!(plan.path_prepend, runtime_dir);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn non_blackwell_lanes_use_root_binaries_folder() {
        let root = std::env::temp_dir().join(format!(
            "code-dweller-root-runtime-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("create runtime dir");
        let binary_file = RuntimeLane::CpuOnly.binary_file();
        std::fs::write(root.join(binary_file), b"").expect("create runtime exe");

        let plan = runtime_command_plan_for_binaries(RuntimeLane::CpuOnly, binary_file, &root)
            .expect("non-blackwell lanes should resolve to root binaries");

        assert_eq!(plan.executable_path, root.join(binary_file));
        assert_eq!(plan.current_dir, root);
        assert_eq!(plan.path_prepend, root);

        let _ = std::fs::remove_dir_all(root);
    }
}
