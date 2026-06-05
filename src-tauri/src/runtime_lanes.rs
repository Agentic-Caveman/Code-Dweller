use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};
use tauri::{AppHandle, State};
use tauri_plugin_store::StoreExt;

const DEFAULT_MODEL_ESTIMATE_MB: u64 = 4096;
const KV_SLOT_ESTIMATE_MB: u64 = 2048;
const MAX_RECOMMENDED_PARALLEL: u32 = 8;
const NVIDIA_SMI_PATHS: &[&str] = &[
    "C:\\Windows\\System32\\nvidia-smi.exe",
    "C:\\Program Files\\NVIDIA Corporation\\NVSMI\\nvidia-smi.exe",
];

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeLane {
    CudaBlackwell,
    CudaModern,
    CudaLegacy,
    CpuOnly,
    Wsl2,
}

impl RuntimeLane {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CudaBlackwell => "cuda-blackwell",
            Self::CudaModern => "cuda-modern",
            Self::CudaLegacy => "cuda-legacy",
            Self::CpuOnly => "cpu-only",
            Self::Wsl2 => "wsl2",
        }
    }

    pub fn sidecar_name(self) -> &'static str {
        match self {
            Self::CudaBlackwell => "llama-server-cuda-blackwell",
            Self::CudaModern => "llama-server-cuda-modern",
            Self::CudaLegacy => "llama-server-cuda-legacy",
            Self::CpuOnly => "llama-server-cpu-only",
            Self::Wsl2 => "llama-server-wsl2",
        }
    }

    pub fn binary_file(self) -> &'static str {
        match self {
            Self::CudaBlackwell => "llama-server-cuda-blackwell-x86_64-pc-windows-msvc.exe",
            Self::CudaModern => "llama-server-cuda-modern-x86_64-pc-windows-msvc.exe",
            Self::CudaLegacy => "llama-server-cuda-legacy-x86_64-pc-windows-msvc.exe",
            Self::CpuOnly => "llama-server-cpu-only-x86_64-pc-windows-msvc.exe",
            Self::Wsl2 => "llama-server-wsl2-x86_64-pc-windows-msvc.exe",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeGpuInfo {
    pub index: u32,
    pub name: String,
    pub vram_total_mb: u64,
    pub vram_used_mb: u64,
    pub vram_free_mb: u64,
    pub compute_capability: Option<String>,
    pub sm: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeCpuCapabilities {
    pub architecture: String,
    pub logical_cores: u32,
    pub avx2: bool,
    pub avx512f: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeDetection {
    pub gpus: Vec<RuntimeGpuInfo>,
    pub total_vram_mb: u64,
    pub cuda_version: Option<String>,
    pub cuda_major: Option<u32>,
    pub cuda_minor: Option<u32>,
    pub cpu: RuntimeCpuCapabilities,
    pub wsl_available: bool,
    pub running_under_wsl: bool,
    pub wsl_opt_in_enabled: bool,
    pub ffmpeg_available: bool,
    pub ffmpeg_path: Option<String>,
    pub nvidia_smi_status: String,
    pub os: String,
    pub recommended_parallel: u32,
    pub detected_at: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeLaneResolution {
    pub lane: RuntimeLane,
    pub lane_label: String,
    pub sidecar_name: String,
    pub binary_file: String,
    pub external_bin: String,
    pub reason: String,
    pub compatible_fallbacks: Vec<RuntimeLane>,
    pub wsl_blocked_by_opt_in: bool,
    pub migration_notice_required: bool,
}



#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeLaneState {
    pub chunk: String,
    pub data_root: String,
    pub store_path: String,
    pub model_launch_config_path: String,
    pub detection: RuntimeDetection,
    pub resolved: RuntimeLaneResolution,
    pub last_known_cuda: Option<String>,
    pub last_known_gpus: Vec<RuntimeGpuInfo>,
    pub last_known_lane: RuntimeLane,
    pub recommended_parallel: u32,
    pub ffmpeg_available: bool,
    pub signature: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeLaunchResolution {
    pub lane: RuntimeLane,
    pub sidecar_name: String,
    pub binary_file: String,
    pub parallel: u32,
    pub ffmpeg_available: bool,
    pub cuda_visible_devices: Option<String>,
    pub nvidia_smi_status: String,
}



#[tauri::command]
pub fn runtime_lane_get_state(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<RuntimeLaneState> {
    runtime_lane_state(app, paths.inner(), DEFAULT_MODEL_ESTIMATE_MB)
}



pub fn initialize_runtime_lane(app: &AppHandle, paths: &CodeDwellerPaths) -> CommandResult<()> {
    let _ = runtime_lane_state(app.clone(), paths, DEFAULT_MODEL_ESTIMATE_MB)?;
    Ok(())
}

pub(crate) fn runtime_lane_state(
    app: AppHandle,
    paths: &CodeDwellerPaths,
    model_estimate_mb: u64,
) -> CommandResult<RuntimeLaneState> {
    let previous = read_store_state(&app, paths)?;
    // Re-running nvidia-smi on every getModelControlState call adds ~200-500ms
    // of latency to every tab switch. If we have a cached detection that is
    // less than 60 seconds old and the hardware signature hasn't changed,
    // return the cached state directly without re-detecting.
    if let Some(ref prev) = previous {
        if let Ok(age) = chrono::DateTime::parse_from_rfc3339(&prev.detection.detected_at) {
            let age_secs = chrono::Local::now().signed_duration_since(age).num_seconds();
            if age_secs < 60 {
                return Ok(prev.clone());
            }
        }
    }
    let detection = detect_runtime(paths, model_estimate_mb);
    state_from_detection(&app, paths, detection, model_estimate_mb, previous, None)
}

pub(crate) fn resolve_launch_runtime(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    model_estimate_mb: u64,
    profile_parallel: Option<u32>,
) -> CommandResult<RuntimeLaunchResolution> {
    let state = runtime_lane_state(app.clone(), paths, model_estimate_mb)?;
    let parallel = profile_parallel.unwrap_or(state.recommended_parallel).max(1);
    write_model_launch_config(paths, &state, parallel, true)?;
    Ok(RuntimeLaunchResolution {
        lane: state.resolved.lane,
        sidecar_name: state.resolved.sidecar_name.clone(),
        binary_file: state.resolved.binary_file.clone(),
        parallel,
        ffmpeg_available: state.ffmpeg_available,
        cuda_visible_devices: cuda_visible_devices(&state.detection),
        nvidia_smi_status: state.detection.nvidia_smi_status.clone(),
    })
}

pub(crate) fn detection_hardware_summary(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
) -> CommandResult<RuntimeLaneState> {
    runtime_lane_state(app.clone(), paths, DEFAULT_MODEL_ESTIMATE_MB)
}

fn state_from_detection(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    detection: RuntimeDetection,
    _model_estimate_mb: u64,
    previous: Option<RuntimeLaneState>,
    fail_lanes: Option<&[RuntimeLane]>,
) -> CommandResult<RuntimeLaneState> {
    let start = Instant::now();
    let signature = detection_signature(&detection);
    let previous_signature = previous.as_ref().map(|state| state.signature.as_str());
    let system_changed = previous_signature != Some(signature.as_str());
    let resolved = if !system_changed {
        previous
            .as_ref()
            .map(|state| state.resolved.clone())
            .unwrap_or_else(|| resolve_lane(&detection))
    } else {
        resolve_lane(&detection)
    };
    let final_resolved = resolved.clone();
    let state = RuntimeLaneState {
        chunk: "T-28".to_string(),
        data_root: paths.data_root.to_string_lossy().to_string(),
        store_path: store_path(paths).to_string_lossy().to_string(),
        model_launch_config_path: model_launch_config_path(paths).to_string_lossy().to_string(),
        last_known_cuda: detection.cuda_version.clone(),
        last_known_gpus: detection.gpus.clone(),
        last_known_lane: final_resolved.lane,
        recommended_parallel: detection.recommended_parallel,
        ffmpeg_available: detection.ffmpeg_available,
        detection,
        resolved: final_resolved,
        signature,
        timestamp: now(),
    };
    write_store_state(app, paths, &state)?;
    write_model_launch_config(paths, &state, state.recommended_parallel, false)?;
    Ok(state)
}



fn runtime_failure_steps(detection: &RuntimeDetection) -> String {
    if detection.gpus.is_empty() {
        "No compatible GPU runtime was available. Use the CPU lane, confirm the bundled binary exists, then retry model loading.".to_string()
    } else {
        "The selected GPU runtime failed verification. Check the NVIDIA driver, CUDA compatibility, and bundled runtime files, then retry.".to_string()
    }
}

fn resolve_lane(detection: &RuntimeDetection) -> RuntimeLaneResolution {
    let wsl_blocked_by_opt_in =
        detection.running_under_wsl && detection.wsl_available && !detection.wsl_opt_in_enabled;
    let (lane, reason) = if detection.running_under_wsl
        && detection.wsl_available
        && detection.wsl_opt_in_enabled
    {
        (
            RuntimeLane::Wsl2,
            "Running under WSL2 and WSL integration is explicitly enabled.".to_string(),
        )
    } else if detection
        .gpus
        .iter()
        .any(|gpu| is_blackwell_gpu(gpu) && cuda_at_least(detection, 12, 8))
    {
        (
            RuntimeLane::CudaBlackwell,
            "RTX 50-series or SM120 GPU with CUDA 12.8+ detected.".to_string(),
        )
    } else if detection
        .gpus
        .iter()
        .any(|gpu| is_modern_cuda_gpu(gpu) && cuda_at_least(detection, 12, 0))
    {
        (
            RuntimeLane::CudaModern,
            "RTX 30/40-series GPU with CUDA 12+ detected.".to_string(),
        )
    } else if !detection.gpus.is_empty() && detection.cuda_major.unwrap_or(0) > 0 {
        (
            RuntimeLane::CudaLegacy,
            "CUDA-capable GPU detected below the modern CUDA lane.".to_string(),
        )
    } else {
        (
            RuntimeLane::CpuOnly,
            "No compatible CUDA GPU detected; using bundled CPU runtime.".to_string(),
        )
    };

    let compatible_fallbacks = match lane {
        RuntimeLane::CudaBlackwell => vec![RuntimeLane::CudaModern, RuntimeLane::CudaLegacy, RuntimeLane::CpuOnly],
        RuntimeLane::CudaModern => vec![RuntimeLane::CudaLegacy, RuntimeLane::CpuOnly],
        RuntimeLane::CudaLegacy => vec![RuntimeLane::CpuOnly],
        RuntimeLane::Wsl2 => vec![RuntimeLane::CpuOnly],
        RuntimeLane::CpuOnly => Vec::new(),
    };

    RuntimeLaneResolution {
        lane,
        lane_label: lane.as_str().to_string(),
        sidecar_name: lane.sidecar_name().to_string(),
        binary_file: lane.binary_file().to_string(),
        external_bin: format!("binaries/{}", lane.sidecar_name()),
        reason,
        compatible_fallbacks,
        wsl_blocked_by_opt_in,
        migration_notice_required: migration_notice_required(),
    }
}

fn detect_runtime(paths: &CodeDwellerPaths, model_estimate_mb: u64) -> RuntimeDetection {
    let (gpus, cuda_version, nvidia_smi_status) = detect_nvidia();
    let (ffmpeg_available, ffmpeg_path) = detect_ffmpeg(None);
    let wsl_opt_in_enabled = read_wsl_opt_in(paths);
    let wsl_available = detect_wsl_available();
    let running_under_wsl = running_under_wsl();
    let total_vram_mb = gpus.iter().map(|gpu| gpu.vram_total_mb).sum();
    let (cuda_major, cuda_minor) = parse_cuda_version(cuda_version.as_deref());
    RuntimeDetection {
        recommended_parallel: recommend_parallel(&gpus, model_estimate_mb),
        total_vram_mb,
        gpus,
        cuda_version,
        cuda_major,
        cuda_minor,
        cpu: detect_cpu(),
        wsl_available,
        running_under_wsl,
        wsl_opt_in_enabled,
        ffmpeg_available,
        ffmpeg_path,
        nvidia_smi_status,
        os: env::consts::OS.to_string(),
        detected_at: now(),
    }
}

fn detect_nvidia() -> (Vec<RuntimeGpuInfo>, Option<String>, String) {
    let Some(path) = NVIDIA_SMI_PATHS
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
    else {
        return (
            Vec::new(),
            None,
            format!("nvidia-smi not found at known paths: {}", NVIDIA_SMI_PATHS.join(", ")),
        );
    };

    let cuda_version = Command::new(&path)
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| parse_cuda_from_nvidia_smi(&text));

    let output = Command::new(&path)
        .args([
            "--query-gpu=index,name,memory.total,memory.used,compute_cap",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .or_else(|_| {
            Command::new(&path)
                .args([
                    "--query-gpu=index,name,memory.total,memory.used",
                    "--format=csv,noheader,nounits",
                ])
                .output()
        });

    let Ok(output) = output else {
        return (
            Vec::new(),
            cuda_version,
            format!("nvidia-smi failed at known path: {}", path.display()),
        );
    };
    if !output.status.success() {
        return (
            Vec::new(),
            cuda_version,
            format!("nvidia-smi exited nonzero at known path: {}", path.display()),
        );
    }
    let gpus = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(parse_gpu_line)
        .collect::<Vec<_>>();
    (
        gpus,
        cuda_version,
        format!("nvidia-smi resolved from known path: {}", path.display()),
    )
}

fn parse_gpu_line(line: &str) -> Option<RuntimeGpuInfo> {
    let parts = line.split(',').map(str::trim).collect::<Vec<_>>();
    if parts.len() < 4 {
        return None;
    }
    let index = parts[0].parse::<u32>().ok()?;
    let total = parts[2].parse::<u64>().ok()?;
    let used = parts[3].parse::<u64>().ok()?;
    let compute_capability = parts.get(4).map(|value| value.to_string()).filter(|value| !value.is_empty());
    let sm = compute_capability
        .as_deref()
        .and_then(|value| parse_compute_capability_sm(value));
    Some(RuntimeGpuInfo {
        index,
        name: parts[1].to_string(),
        vram_total_mb: total,
        vram_used_mb: used,
        vram_free_mb: total.saturating_sub(used),
        compute_capability,
        sm,
    })
}

fn parse_compute_capability_sm(value: &str) -> Option<u32> {
    let mut parts = value.split('.');
    let major = parts.next()?.trim().parse::<u32>().ok()?;
    let minor = parts
        .next()
        .and_then(|part| part.trim().parse::<u32>().ok())
        .unwrap_or(0);
    Some(major * 10 + minor)
}

fn parse_cuda_from_nvidia_smi(text: &str) -> Option<String> {
    // nvidia-smi header format varies by driver version:
    //   older: "CUDA Version: 12.2"
    //   newer WDDM drivers: "CUDA UMD Version: 13.3"
    // Try both markers, prefer the plain one if both appear.
    for marker in &["CUDA Version:", "CUDA UMD Version:"] {
        if let Some(start) = text.find(marker) {
            let tail = text[start + marker.len()..].trim_start();
            if let Some(version) = tail
                .split(|ch: char| ch.is_whitespace() || ch == '|')
                .find(|part| part.chars().any(|ch| ch.is_ascii_digit()))
            {
                let v = version.trim_matches(|ch: char| !ch.is_ascii_digit() && ch != '.');
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

fn parse_cuda_version(version: Option<&str>) -> (Option<u32>, Option<u32>) {
    let Some(version) = version else {
        return (None, None);
    };
    let mut parts = version.split('.');
    let major = parts.next().and_then(|part| part.parse::<u32>().ok());
    let minor = parts.next().and_then(|part| part.parse::<u32>().ok());
    (major, minor)
}

fn cuda_at_least(detection: &RuntimeDetection, major: u32, minor: u32) -> bool {
    match (detection.cuda_major, detection.cuda_minor.unwrap_or(0)) {
        (Some(found_major), _) if found_major > major => true,
        (Some(found_major), found_minor) if found_major == major => found_minor >= minor,
        _ => false,
    }
}

fn is_blackwell_gpu(gpu: &RuntimeGpuInfo) -> bool {
    let name = gpu.name.to_ascii_lowercase();
    gpu.sm.is_some_and(|sm| sm >= 120)
        || name.contains("rtx 50")
        || name.contains("5090")
        || name.contains("5080")
        || name.contains("5070")
}

fn is_modern_cuda_gpu(gpu: &RuntimeGpuInfo) -> bool {
    let name = gpu.name.to_ascii_lowercase();
    name.contains("rtx 30")
        || name.contains("rtx 40")
        || name.contains("3090")
        || name.contains("3080")
        || name.contains("3070")
        || name.contains("3060")
        || name.contains("4090")
        || name.contains("4080")
        || name.contains("4070")
        || name.contains("4060")
}

fn detect_cpu() -> RuntimeCpuCapabilities {
    RuntimeCpuCapabilities {
        architecture: env::consts::ARCH.to_string(),
        logical_cores: std::thread::available_parallelism()
            .map(|count| count.get() as u32)
            .unwrap_or(1),
        avx2: detect_avx2(),
        avx512f: detect_avx512f(),
    }
}

fn detect_avx2() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        false
    }
}

fn detect_avx512f() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        std::arch::is_x86_feature_detected!("avx512f")
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        false
    }
}

fn detect_wsl_available() -> bool {
    if !cfg!(windows) {
        return false;
    }
    Command::new("C:\\Windows\\System32\\wsl.exe")
        .arg("--status")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn running_under_wsl() -> bool {
    env::var_os("WSL_INTEROP").is_some() || env::var_os("WSL_DISTRO_NAME").is_some()
}

fn read_wsl_opt_in(paths: &CodeDwellerPaths) -> bool {
    let value = read_json(paths.config.join("console-preferences.json"));
    value
        .as_ref()
        .and_then(|value| {
            value
                .get("wslOptIn")
                .or_else(|| value.get("wslEnabled"))
                .and_then(Value::as_bool)
        })
        .unwrap_or(false)
}

fn migration_notice_required() -> bool {
    false
}

fn detect_ffmpeg(path_override: Option<&str>) -> (bool, Option<String>) {
    let path_value = path_override
        .map(str::to_string)
        .or_else(|| env::var("PATH").ok())
        .unwrap_or_default();
    let path_exts = if cfg!(windows) {
        env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.BAT;.CMD;.COM".to_string())
            .split(';')
            .map(|item| item.trim().to_string())
            .filter(|item| !item.is_empty())
            .collect::<Vec<_>>()
    } else {
        vec!["".to_string()]
    };
    for dir in env::split_paths(&path_value) {
        for ext in &path_exts {
            let candidate = dir.join(format!("ffmpeg{ext}"));
            if candidate.is_file() {
                return (true, Some(candidate.to_string_lossy().to_string()));
            }
        }
    }
    (false, None)
}

fn recommend_parallel(gpus: &[RuntimeGpuInfo], model_estimate_mb: u64) -> u32 {
    let free = gpus
        .iter()
        .map(|gpu| gpu.vram_free_mb)
        .max()
        .unwrap_or(0)
        .saturating_sub(model_estimate_mb);
    if free == 0 {
        return 1;
    }
    ((free / KV_SLOT_ESTIMATE_MB).max(1) as u32).min(MAX_RECOMMENDED_PARALLEL)
}

fn detection_signature(detection: &RuntimeDetection) -> String {
    serde_json::to_string(&json!({
        "gpus": detection.gpus,
        "cudaVersion": detection.cuda_version,
        "wslAvailable": detection.wsl_available,
        "runningUnderWsl": detection.running_under_wsl,
        "wslOptInEnabled": detection.wsl_opt_in_enabled,
        "ffmpegAvailable": detection.ffmpeg_available,
        "os": detection.os,
    }))
    .unwrap_or_default()
}

fn cuda_visible_devices(detection: &RuntimeDetection) -> Option<String> {
    let indexes = detection
        .gpus
        .iter()
        .map(|gpu| gpu.index.to_string())
        .collect::<Vec<_>>()
        .join(",");
    (!indexes.is_empty()).then_some(indexes)
}

fn store_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("runtime-lane.json")
}

fn model_launch_config_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("model-launch.json")
}

fn read_store_state(app: &AppHandle, paths: &CodeDwellerPaths) -> CommandResult<Option<RuntimeLaneState>> {
    let path = store_path(paths);
    if !path.is_file() {
        return Ok(None);
    }
    let store = app.store(&path).map_err(|error| {
        CommandError::ModelControlFailed(format!("open runtime lane store: {error}"))
    })?;
    Ok(store
        .get("runtime")
        .and_then(|value| serde_json::from_value::<RuntimeLaneState>(value).ok()))
}

fn write_store_state(app: &AppHandle, paths: &CodeDwellerPaths, state: &RuntimeLaneState) -> CommandResult<()> {
    let path = store_path(paths);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            CommandError::ModelControlFailed(format!("create runtime lane store dir: {error}"))
        })?;
    }
    let store = app.store(&path).map_err(|error| {
        CommandError::ModelControlFailed(format!("open runtime lane store: {error}"))
    })?;
    store.set(
        "runtime",
        serde_json::to_value(state).map_err(|error| {
            CommandError::ModelControlFailed(format!("serialize runtime lane store: {error}"))
        })?,
    );
    store.save().map_err(|error| {
        CommandError::ModelControlFailed(format!("save runtime lane store: {error}"))
    })?;
    Ok(())
}

fn write_model_launch_config(
    paths: &CodeDwellerPaths,
    state: &RuntimeLaneState,
    parallel: u32,
    consumed_by_sidecar: bool,
) -> CommandResult<()> {
    let config_path = model_launch_config_path(paths);
    let existing = read_json(&config_path);
    let prior_consumed_for_same_launch = !consumed_by_sidecar
        && existing.as_ref().is_some_and(|value| {
            value
                .get("consumedBySidecar")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                && value
                    .get("lane")
                    .and_then(Value::as_str)
                    .is_some_and(|lane| lane == state.resolved.lane.as_str())
                && value
                    .get("parallel")
                    .and_then(Value::as_u64)
                    .is_some_and(|current_parallel| current_parallel == u64::from(parallel))
        });
    write_json(
        config_path,
        &json!({
            "lane": state.resolved.lane.as_str(),
            "sidecarName": state.resolved.sidecar_name,
            "binaryFile": state.resolved.binary_file,
            "recommendedParallel": state.recommended_parallel,
            "parallel": parallel,
            "ffmpegAvailable": state.ffmpeg_available,
            "consumedBySidecar": consumed_by_sidecar || prior_consumed_for_same_launch,
            "updatedAt": now(),
        }),
    )
    .map_err(|error| CommandError::ModelControlFailed(format!("write model launch config: {error}")))
}

fn write_json<T: Serialize, P: AsRef<Path>>(path: P, value: &T) -> std::io::Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    fs::write(path, body)
}

fn read_json<P: AsRef<Path>>(path: P) -> Option<Value> {
    fs::read_to_string(path)
        .ok()
        .and_then(|body| serde_json::from_str::<Value>(&body).ok())
}

fn now() -> String {
    Local::now().to_rfc3339()
}

fn lane_fixtures(paths: &CodeDwellerPaths, model_estimate_mb: u64) -> Vec<RuntimeDetection> {
    vec![
        fixture_detection(
            paths,
            "blackwell",
            vec![fixture_gpu(0, "NVIDIA GeForce RTX 5090", 32_768, 4096, Some("12.0"))],
            Some("12.8"),
            false,
            false,
            false,
            model_estimate_mb,
        ),
        fixture_detection(
            paths,
            "modern",
            vec![fixture_gpu(0, "NVIDIA GeForce RTX 4090", 24_576, 4096, Some("8.9"))],
            Some("12.2"),
            false,
            false,
            false,
            model_estimate_mb,
        ),
        fixture_detection(
            paths,
            "legacy",
            vec![fixture_gpu(0, "NVIDIA GeForce GTX 1080", 8192, 1024, Some("6.1"))],
            Some("11.8"),
            false,
            false,
            false,
            model_estimate_mb,
        ),
        fixture_detection(
            paths,
            "cpu",
            Vec::new(),
            None,
            false,
            false,
            false,
            model_estimate_mb,
        ),
        fixture_detection(
            paths,
            "wsl",
            Vec::new(),
            None,
            true,
            true,
            true,
            model_estimate_mb,
        ),
    ]
}

fn fixture_detection(
    _paths: &CodeDwellerPaths,
    label: &str,
    gpus: Vec<RuntimeGpuInfo>,
    cuda_version: Option<&str>,
    wsl_available: bool,
    running_under_wsl: bool,
    wsl_opt_in_enabled: bool,
    model_estimate_mb: u64,
) -> RuntimeDetection {
    let (ffmpeg_available, ffmpeg_path) = detect_ffmpeg(None);
    let total_vram_mb = gpus.iter().map(|gpu| gpu.vram_total_mb).sum();
    let (cuda_major, cuda_minor) = parse_cuda_version(cuda_version);
    RuntimeDetection {
        recommended_parallel: recommend_parallel(&gpus, model_estimate_mb),
        total_vram_mb,
        gpus,
        cuda_version: cuda_version.map(str::to_string),
        cuda_major,
        cuda_minor,
        cpu: detect_cpu(),
        wsl_available,
        running_under_wsl,
        wsl_opt_in_enabled,
        ffmpeg_available,
        ffmpeg_path,
        nvidia_smi_status: format!("t28-fixture-{label}"),
        os: env::consts::OS.to_string(),
        detected_at: now(),
    }
}

fn fixture_gpu(
    index: u32,
    name: &str,
    total: u64,
    used: u64,
    compute: Option<&str>,
) -> RuntimeGpuInfo {
    RuntimeGpuInfo {
        index,
        name: name.to_string(),
        vram_total_mb: total,
        vram_used_mb: used,
        vram_free_mb: total.saturating_sub(used),
        compute_capability: compute.map(str::to_string),
        sm: compute.and_then(parse_compute_capability_sm),
    }
}

fn paths_from_binary_lane(lane: RuntimeLane) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("binaries")
        .join(lane.binary_file())
}

fn tauri_conf_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json")
}

fn module_contains_first_run_wizard() -> bool {
    fs::read_to_string("src-tauri/src/runtime_lanes.rs")
        .map(|body| body.contains("FirstRunFlow") || body.contains("FirstRunView"))
        .unwrap_or(false)
}
