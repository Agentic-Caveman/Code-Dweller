use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};
use tauri::AppHandle;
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
    Rocm,
    Sycl,
    Vulkan,
    CpuOnly,
}

impl RuntimeLane {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CudaBlackwell => "cuda-blackwell",
            Self::CudaModern => "cuda-modern",
            Self::CudaLegacy => "cuda-legacy",
            Self::Rocm => "rocm",
            Self::Sycl => "sycl",
            Self::Vulkan => "vulkan",
            Self::CpuOnly => "cpu-only",
        }
    }

    /// Name of the published runtime artifact this lane installs.
    ///
    /// NOT the same as `as_str()`. The three CUDA tiers differ only in which GPU
    /// architecture preferences and all install the *same* CUDA package
    /// (currently shipping SM 75/80/86/89/90/120a), and the CPU lane's label is `cpu-only` while its
    /// artifact is `cpu`. A test asserting `as_str()` against the published paths
    /// is what surfaced this -- the installer would have requested
    /// `llama/cuda-blackwell/manifest.json`, which does not exist.
    pub fn artifact_name(self) -> &'static str {
        match self {
            Self::CudaBlackwell | Self::CudaModern | Self::CudaLegacy => "cuda",
            Self::Rocm => "rocm",
            Self::Sycl => "sycl",
            Self::Vulkan => "vulkan",
            Self::CpuOnly => "cpu",
        }
    }

    pub fn sidecar_name(self) -> &'static str {
        match self {
            Self::CudaBlackwell => "llama-server-cuda-blackwell",
            Self::CudaModern => "llama-server-cuda-modern",
            Self::CudaLegacy => "llama-server-cuda-legacy",
            Self::Rocm => "llama-server-rocm",
            Self::Sycl => "llama-server-sycl",
            Self::Vulkan => "llama-server-vulkan",
            Self::CpuOnly => "llama-server-cpu-only",
        }
    }

    pub fn binary_file(self) -> &'static str {
        match self {
            Self::CudaBlackwell => "llama-server-cuda-blackwell-x86_64-pc-windows-msvc.exe",
            Self::CudaModern => "llama-server-cuda-modern-x86_64-pc-windows-msvc.exe",
            Self::CudaLegacy => "llama-server-cuda-legacy-x86_64-pc-windows-msvc.exe",
            Self::Rocm => "llama-server-rocm-x86_64-pc-windows-msvc.exe",
            Self::Sycl => "llama-server-sycl-x86_64-pc-windows-msvc.exe",
            Self::Vulkan => "llama-server-vulkan-x86_64-pc-windows-msvc.exe",
            Self::CpuOnly => "llama-server-cpu-only-x86_64-pc-windows-msvc.exe",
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

/// A non-NVIDIA display adapter, from the OS rather than a vendor tool.
/// Deliberately coarse: this answers "is there a GPU here at all", and the
/// backend probe decides whether it can actually be used.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeOtherGpuInfo {
    pub name: String,
    pub vendor: String,
    pub driver_version: Option<String>,
    pub vram_total_mb: Option<u64>,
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
    /// GPUs that are present but not NVIDIA/CUDA -- AMD, Intel, anything else.
    /// `gpus` above comes from nvidia-smi and is therefore NVIDIA-only, which
    /// meant a Radeon or Arc card was invisible to lane selection and its owner
    /// silently fell through to the CPU runtime.
    #[serde(default)]
    pub other_gpus: Vec<RuntimeOtherGpuInfo>,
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
    pub reason: String,
    pub compatible_fallbacks: Vec<RuntimeLane>,
    /// Whether the selected runtime passed a real executable/device check.
    #[serde(default = "default_probe_usable")]
    pub usable: bool,
    #[serde(default)]
    pub probe_failures: Vec<LaneProbeFailure>,
    pub wsl_blocked_by_opt_in: bool,
    pub migration_notice_required: bool,
}

fn default_probe_usable() -> bool { true }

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
    pub hardware_signature: String,
    pub parallel: u32,
    pub ffmpeg_available: bool,
    pub cuda_visible_devices: Option<String>,
    pub nvidia_smi_status: String,
    pub detected_gpu_count: usize,
}

/// The backend to *download* is selected from the hardware, not from which
/// runtime happens to be installed already. Launches probe installed binaries
/// separately; otherwise a first-time CUDA user would download CPU instead.
///
/// Used by the dependency installer to pick which runtime artifact to download.
/// It is deliberately the *resolved* lane rather than the preferred one: a
/// machine whose preferred backend fails its probe must download the backend it
/// will really run, not the one it wishes it had.
pub fn resolved_lane_label(app: &AppHandle, paths: &CodeDwellerPaths) -> Option<String> {
    runtime_lane_state(app.clone(), paths, DEFAULT_MODEL_ESTIMATE_MB)
        .ok()
        .map(|state| resolve_lane(&state.detection).lane.artifact_name().to_string())
}

/// Walk the resolution chain, returning the first lane whose runtime is actually
/// present and usable, plus a diagnostic trail of everything that was rejected.
///
/// Probing matters because lane *preference* is derived from hardware detection
/// (an AMD adapter exists -> prefer ROCm) while lane *usability* depends on the
/// runtime being installed and the backend loading. Those are different
/// questions, and conflating them is how a user ends up staring at a dead
/// preferred lane with no explanation.
pub fn resolve_lane_with_probe(
    preferred: RuntimeLane,
    fallbacks: &[RuntimeLane],
    probe: impl Fn(RuntimeLane) -> Result<(), String>,
) -> LaneProbeOutcome {
    let mut trail = Vec::new();
    for lane in std::iter::once(preferred).chain(fallbacks.iter().copied()) {
        match probe(lane) {
            Ok(()) => {
                return LaneProbeOutcome {
                    lane,
                    fell_back: lane != preferred,
                    trail,
                    usable: true,
                }
            }
            Err(reason) => trail.push(LaneProbeFailure {
                lane: lane.as_str().to_string(),
                reason,
            }),
        }
    }
    // Nothing probed clean. CPU is the floor: it needs no GPU runtime, so
    // reporting it with the full trail is more useful than reporting nothing.
    LaneProbeOutcome {
        lane: RuntimeLane::CpuOnly,
        fell_back: preferred != RuntimeLane::CpuOnly,
        trail,
        usable: false,
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaneProbeFailure {
    pub lane: String,
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaneProbeOutcome {
    pub lane: RuntimeLane,
    pub fell_back: bool,
    pub usable: bool,
    /// Every lane rejected before the chosen one, with why. This is what turns a
    /// failing AMD machine into a usable bug report instead of "it doesn't work".
    pub trail: Vec<LaneProbeFailure>,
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
    if previous.as_ref().is_some_and(runtime_detection_fresh) {
        return Ok(previous.unwrap());
    }
    // MCC's live VRAM polling is allowed during calibration, but refreshing
    // backend capabilities spawns llama-server --list-devices. That probe
    // must not compete with an application-owned calibration.
    let Ok(gate) = crate::placement_management::LAUNCH_GATE.try_lock() else {
        return previous.ok_or_else(|| CommandError::ModelControlFailed(
            "Runtime capability detection is deferred while a model launch is active.".into()
        ));
    };
    runtime_lane_state_locked(&app, paths, model_estimate_mb, &gate)
}

fn runtime_detection_fresh(state: &RuntimeLaneState) -> bool {
    chrono::DateTime::parse_from_rfc3339(&state.detection.detected_at)
        .is_ok_and(|at| chrono::Local::now().signed_duration_since(at).num_seconds() < 60)
}

fn runtime_lane_state_locked(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    model_estimate_mb: u64,
    _gate: &tokio::sync::MutexGuard<'_, ()>,
) -> CommandResult<RuntimeLaneState> {
    let previous = read_store_state(app, paths)?;
    // Re-running nvidia-smi on every getModelControlState call adds ~200-500ms
    // of latency to every tab switch. If we have a cached detection that is
    // less than 60 seconds old and the hardware signature hasn't changed,
    // return the cached state directly without re-detecting.
    if previous.as_ref().is_some_and(runtime_detection_fresh) {
        return Ok(previous.unwrap());
    }
    let detection = detect_runtime(paths, model_estimate_mb);
    state_from_detection(app, paths, detection, model_estimate_mb, previous, None)
}

pub(crate) fn resolve_launch_runtime(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    model_estimate_mb: u64,
    profile_parallel: Option<u32>,
    gate: &tokio::sync::MutexGuard<'_, ()>,
) -> CommandResult<RuntimeLaunchResolution> {
    let mut state = runtime_lane_state_locked(app, paths, model_estimate_mb, gate)?;
    // The 60-second hardware cache must never turn a previously successful
    // backend probe into a promise about a currently installed executable.
    // Reprobe at the launch boundary, including immediately after an install.
    let refreshed = probe_resolution(app, &state.detection);
    if refreshed.lane != state.resolved.lane || refreshed.usable != state.resolved.usable
        || refreshed.probe_failures.len() != state.resolved.probe_failures.len()
    {
        state.resolved = refreshed;
        state.last_known_lane = state.resolved.lane;
        write_store_state(app, paths, &state)?;
    } else {
        state.resolved = refreshed;
    }
    if !state.resolved.usable {
        return Err(CommandError::ModelControlFailed(format!(
            "No usable llama.cpp runtime found: {}",
            state.resolved.reason
        )));
    }
    let parallel = profile_parallel
        .unwrap_or(state.recommended_parallel)
        .max(1);
    write_model_launch_config(paths, &state, parallel, true)?;
    Ok(RuntimeLaunchResolution {
        lane: state.resolved.lane,
        sidecar_name: state.resolved.sidecar_name.clone(),
        binary_file: state.resolved.binary_file.clone(),
        hardware_signature: hardware_identity_signature(&state),
        parallel,
        ffmpeg_available: state.ffmpeg_available,
        cuda_visible_devices: cuda_visible_devices(&state.detection),
        nvidia_smi_status: state.detection.nvidia_smi_status.clone(),
        detected_gpu_count: state.detection.gpus.len(),
    })
}

pub(crate) fn detection_hardware_summary(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
) -> CommandResult<RuntimeLaneState> {
    runtime_lane_state(app.clone(), paths, DEFAULT_MODEL_ESTIMATE_MB)
}

pub(crate) fn hardware_identity_signature(state: &RuntimeLaneState) -> String {
    let detection = &state.detection;
    serde_json::to_string(&json!({
        "lane": state.resolved.lane,
        "cudaVersion": detection.cuda_version,
        "gpus": detection.gpus.iter().map(|gpu| json!({
            "index": gpu.index,
            "name": gpu.name,
            "vramTotalMb": gpu.vram_total_mb,
            "computeCapability": gpu.compute_capability,
            "sm": gpu.sm,
        })).collect::<Vec<_>>(),
        "otherGpus": detection.other_gpus.iter().map(|gpu| json!({
            "name": gpu.name,
            "vendor": gpu.vendor,
            "driverVersion": gpu.driver_version,
            "vramTotalMb": gpu.vram_total_mb,
        })).collect::<Vec<_>>(),
        "os": detection.os,
        "runningUnderWsl": detection.running_under_wsl,
    }))
    .unwrap_or_default()
}

fn state_from_detection(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    detection: RuntimeDetection,
    _model_estimate_mb: u64,
    _previous: Option<RuntimeLaneState>,
    _fail_lanes: Option<&[RuntimeLane]>,
) -> CommandResult<RuntimeLaneState> {
    let _start = Instant::now();
    let signature = detection_signature(&detection);
    let resolved = probe_resolution(app, &detection);
    let final_resolved = resolved.clone();
    let state = RuntimeLaneState {
        chunk: "T-28".to_string(),
        data_root: paths.data_root.to_string_lossy().to_string(),
        store_path: store_path(paths).to_string_lossy().to_string(),
        model_launch_config_path: model_launch_config_path(paths)
            .to_string_lossy()
            .to_string(),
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

fn probe_resolution(app: &AppHandle, detection: &RuntimeDetection) -> RuntimeLaneResolution {
    let mut preferred = resolve_lane(detection);
    // Prefer the hardware-selected artifact once; the CUDA tiers share a
    // single set of DLLs, so retrying it as "modern" or "legacy" after it
    // failed as Blackwell cannot fix a missing driver.
    let mut tried_artifacts = std::collections::BTreeSet::from([preferred.lane.artifact_name()]);
    let fallbacks = preferred.compatible_fallbacks.iter().copied()
        .filter(|lane| tried_artifacts.insert(lane.artifact_name()))
        .collect::<Vec<_>>();
    let outcome = resolve_lane_with_probe(preferred.lane, &fallbacks,
        |lane| crate::sidecar::probe_runtime_lane(app, lane));
    let original = preferred.lane;
    preferred.lane = outcome.lane;
    preferred.lane_label = outcome.lane.as_str().to_string();
    preferred.sidecar_name = outcome.lane.sidecar_name().to_string();
    preferred.binary_file = outcome.lane.binary_file().to_string();
    preferred.compatible_fallbacks = fallback_lanes(outcome.lane);
    preferred.usable = outcome.usable;
    preferred.probe_failures = outcome.trail;
    if outcome.fell_back && outcome.usable {
        preferred.reason = format!(
            "{} Preferred {} unavailable; launched {} after probing. {}",
            preferred.reason, original.as_str(), outcome.lane.as_str(),
            preferred.probe_failures.iter().map(|failure|
                format!("{}: {}", failure.lane, failure.reason)).collect::<Vec<_>>().join("; ")
        );
    } else if !outcome.usable {
        preferred.reason = format!(
            "Hardware prefers {}, but no usable installed or bundled runtime passed validation. {}",
            original.as_str(),
            preferred.probe_failures.iter().map(|failure|
                format!("{}: {}", failure.lane, failure.reason)).collect::<Vec<_>>().join("; ")
        );
    }
    preferred
}

fn fallback_lanes(lane: RuntimeLane) -> Vec<RuntimeLane> {
    match lane {
        RuntimeLane::CudaBlackwell => vec![
            RuntimeLane::CudaModern,
            RuntimeLane::CudaLegacy,
            RuntimeLane::Vulkan,
            RuntimeLane::CpuOnly,
        ],
        RuntimeLane::CudaModern => vec![RuntimeLane::CudaLegacy, RuntimeLane::Vulkan, RuntimeLane::CpuOnly],
        RuntimeLane::CudaLegacy => vec![RuntimeLane::Vulkan, RuntimeLane::CpuOnly],
        RuntimeLane::Rocm => vec![RuntimeLane::Vulkan, RuntimeLane::CpuOnly],
        RuntimeLane::Sycl => vec![RuntimeLane::Vulkan, RuntimeLane::CpuOnly],
        RuntimeLane::Vulkan => vec![RuntimeLane::CpuOnly],
        RuntimeLane::CpuOnly => Vec::new(),
    }
}

fn resolve_lane(detection: &RuntimeDetection) -> RuntimeLaneResolution {
    // NOTE: there is no WSL inference lane. One used to exist, but it selected
    // `llama-server-wsl2-x86_64-pc-windows-msvc.exe` -- a renamed *Windows* PE,
    // not a Linux build -- so it never ran anything under WSL. Running under WSL
    // now resolves by GPU exactly like any other host. The WSL bash option in the
    // Terminal is a separate, real feature and is untouched.
    let wsl_blocked_by_opt_in =
        detection.running_under_wsl && detection.wsl_available && !detection.wsl_opt_in_enabled;
    let (lane, reason) =
        if detection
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
        } else if detection
            .other_gpus
            .iter()
            .any(|gpu| gpu_is_amd(gpu))
        {
            // AMD: HIP/ROCm is the vendor-native path, Vulkan the fallback under
            // it. Neither is validated on AMD hardware here -- see the runtime
            // README. The probe + fallback chain is what makes shipping them
            // honest rather than reckless.
            (
                RuntimeLane::Rocm,
                format!(
                    "AMD GPU detected ({}); using the ROCm/HIP runtime.",
                    amd_or_intel_names(&detection.other_gpus, gpu_is_amd)
                ),
            )
        } else if detection
            .other_gpus
            .iter()
            .any(|gpu| gpu_is_intel(gpu))
        {
            (
                RuntimeLane::Sycl,
                format!(
                    "Intel GPU detected ({}); using the SYCL runtime.",
                    amd_or_intel_names(&detection.other_gpus, gpu_is_intel)
                ),
            )
        } else if !detection.other_gpus.is_empty() {
            // No usable CUDA GPU, but some other vendor's GPU is present. Vulkan
            // is the cross-vendor backend, so this is what stops AMD and Intel
            // owners being dumped onto CPU -- which for a 27B model is close to
            // not supporting them at all.
            (
                RuntimeLane::Vulkan,
                format!(
                    "Non-NVIDIA GPU detected ({}); using the cross-vendor Vulkan runtime.",
                    detection
                        .other_gpus
                        .iter()
                        .map(|gpu| gpu.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
        } else {
            (
                RuntimeLane::CpuOnly,
                "No compatible GPU detected; using bundled CPU runtime.".to_string(),
            )
        };

    let compatible_fallbacks = fallback_lanes(lane);

    RuntimeLaneResolution {
        lane,
        lane_label: lane.as_str().to_string(),
        sidecar_name: lane.sidecar_name().to_string(),
        binary_file: lane.binary_file().to_string(),
        reason,
        compatible_fallbacks,
        usable: true, // hardware preference is not a probe result
        probe_failures: Vec::new(),
        wsl_blocked_by_opt_in,
        migration_notice_required: migration_notice_required(),
    }
}

fn detect_runtime(paths: &CodeDwellerPaths, model_estimate_mb: u64) -> RuntimeDetection {
    let (gpus, cuda_version, nvidia_smi_status) = detect_nvidia();
    let other_gpus = detect_other_gpus(&gpus);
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
        other_gpus,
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

/// Enumerate display adapters the OS knows about and keep the ones that are not
/// already covered by nvidia-smi. Uses WMI via PowerShell rather than a new
/// dependency, matching the existing habit of shelling out to nvidia-smi.
///
/// This intentionally proves only that an adapter *exists*. Whether a backend
/// can actually run on it is the backend probe's job -- a name string is not
/// evidence that a driver works.
fn gpu_is_amd(gpu: &RuntimeOtherGpuInfo) -> bool {
    let hay = format!("{} {}", gpu.vendor, gpu.name).to_lowercase();
    hay.contains("amd") || hay.contains("advanced micro devices") || hay.contains("radeon")
}

fn gpu_is_intel(gpu: &RuntimeOtherGpuInfo) -> bool {
    let hay = format!("{} {}", gpu.vendor, gpu.name).to_lowercase();
    hay.contains("intel") || hay.contains("arc(tm)") || hay.contains("iris")
}

fn amd_or_intel_names(gpus: &[RuntimeOtherGpuInfo], pred: fn(&RuntimeOtherGpuInfo) -> bool) -> String {
    gpus.iter()
        .filter(|gpu| pred(gpu))
        .map(|gpu| gpu.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn detect_other_gpus(nvidia: &[RuntimeGpuInfo]) -> Vec<RuntimeOtherGpuInfo> {
    let mut command = Command::new("powershell");
    crate::windows_spawn::mark_no_window(&mut command);
    let output = command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-CimInstance Win32_VideoController | Select-Object Name,AdapterCompatibility,DriverVersion,AdapterRAM | ConvertTo-Json -Compress",
        ])
        .output();

    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let parsed: Value = match serde_json::from_str(text.trim()) {
        Ok(value) => value,
        Err(_) => return Vec::new(),
    };
    // ConvertTo-Json emits a bare object when there is exactly one adapter.
    let items: Vec<Value> = match parsed {
        Value::Array(items) => items,
        other => vec![other],
    };

    items
        .into_iter()
        .filter_map(|item| {
            let name = item.get("Name")?.as_str()?.trim().to_string();
            if name.is_empty() {
                return None;
            }
            let vendor = item
                .get("AdapterCompatibility")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();

            // Skip anything nvidia-smi already reported, and skip NVIDIA parts
            // generally -- those belong to the CUDA lanes, not the Vulkan one.
            let looks_nvidia = vendor.to_lowercase().contains("nvidia")
                || name.to_lowercase().contains("nvidia");
            if looks_nvidia || nvidia.iter().any(|gpu| gpu.name.eq_ignore_ascii_case(&name)) {
                return None;
            }

            // Basic display adapters are not GPUs worth routing inference to.
            let lower = name.to_lowercase();
            if lower.contains("microsoft basic display") || lower.contains("remote display") {
                return None;
            }

            Some(RuntimeOtherGpuInfo {
                name,
                vendor,
                driver_version: item
                    .get("DriverVersion")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                // AdapterRAM is a 32-bit field and lies above 4 GB, so it is a
                // rough hint only and deliberately not used for fitting.
                vram_total_mb: item
                    .get("AdapterRAM")
                    .and_then(|v| v.as_u64())
                    .map(|bytes| bytes / (1024 * 1024)),
            })
        })
        .collect()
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
            format!(
                "nvidia-smi not found at known paths: {}",
                NVIDIA_SMI_PATHS.join(", ")
            ),
        );
    };

    let mut cuda_command = Command::new(&path);
    crate::windows_spawn::mark_no_window(&mut cuda_command);
    let cuda_version = cuda_command
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| parse_cuda_from_nvidia_smi(&text));

    let mut query_command = Command::new(&path);
    crate::windows_spawn::mark_no_window(&mut query_command);
    let output = query_command
        .args([
            "--query-gpu=index,name,memory.total,memory.used,compute_cap",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .or_else(|_| {
            let mut fallback = Command::new(&path);
            crate::windows_spawn::mark_no_window(&mut fallback);
            fallback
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
            format!(
                "nvidia-smi exited nonzero at known path: {}",
                path.display()
            ),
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
    let compute_capability = parts
        .get(4)
        .map(|value| value.to_string())
        .filter(|value| !value.is_empty());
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
    let mut command = Command::new("C:\\Windows\\System32\\wsl.exe");
    crate::windows_spawn::mark_no_window(&mut command);
    command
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

fn read_store_state(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
) -> CommandResult<Option<RuntimeLaneState>> {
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

fn write_store_state(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &RuntimeLaneState,
) -> CommandResult<()> {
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
    .map_err(|error| {
        CommandError::ModelControlFailed(format!("write model launch config: {error}"))
    })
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

#[cfg(test)]
mod lane_resolution_tests {
    use super::*;

    fn amd(name: &str) -> RuntimeOtherGpuInfo {
        RuntimeOtherGpuInfo { name: name.into(), vendor: "Advanced Micro Devices, Inc.".into(), driver_version: None, vram_total_mb: None }
    }
    fn intel(name: &str) -> RuntimeOtherGpuInfo {
        RuntimeOtherGpuInfo { name: name.into(), vendor: "Intel Corporation".into(), driver_version: None, vram_total_mb: None }
    }
    fn other(name: &str) -> RuntimeOtherGpuInfo {
        RuntimeOtherGpuInfo { name: name.into(), vendor: "Moore Threads".into(), driver_version: None, vram_total_mb: None }
    }

    fn chain(lane: RuntimeLane) -> Vec<RuntimeLane> {
        // mirrors compatible_fallbacks in resolve_lane
        match lane {
            RuntimeLane::CudaBlackwell => vec![RuntimeLane::CudaModern, RuntimeLane::CudaLegacy, RuntimeLane::Vulkan, RuntimeLane::CpuOnly],
            RuntimeLane::CudaModern => vec![RuntimeLane::CudaLegacy, RuntimeLane::Vulkan, RuntimeLane::CpuOnly],
            RuntimeLane::CudaLegacy => vec![RuntimeLane::Vulkan, RuntimeLane::CpuOnly],
            RuntimeLane::Rocm => vec![RuntimeLane::Vulkan, RuntimeLane::CpuOnly],
            RuntimeLane::Sycl => vec![RuntimeLane::Vulkan, RuntimeLane::CpuOnly],
            RuntimeLane::Vulkan => vec![RuntimeLane::CpuOnly],
            RuntimeLane::CpuOnly => vec![],
        }
    }

    #[test]
    fn amd_prefers_rocm_then_vulkan_then_cpu() {
        assert!(gpu_is_amd(&amd("AMD Radeon RX 7900 XTX")));
        assert!(!gpu_is_intel(&amd("AMD Radeon RX 7900 XTX")));
        // ROCm usable
        let out = resolve_lane_with_probe(RuntimeLane::Rocm, &chain(RuntimeLane::Rocm), |_| Ok(()));
        assert_eq!(out.lane, RuntimeLane::Rocm);
        assert!(!out.fell_back);
        assert!(out.usable);
        // ROCm runtime missing -> Vulkan
        let out = resolve_lane_with_probe(RuntimeLane::Rocm, &chain(RuntimeLane::Rocm), |l| {
            if l == RuntimeLane::Rocm { Err("hip runtime not installed".into()) } else { Ok(()) }
        });
        assert_eq!(out.lane, RuntimeLane::Vulkan);
        assert!(out.fell_back);
        assert!(out.usable);
        assert_eq!(out.trail.len(), 1);
        assert_eq!(out.trail[0].lane, "rocm");
        // both GPU backends dead -> CPU, with both failures recorded
        let out = resolve_lane_with_probe(RuntimeLane::Rocm, &chain(RuntimeLane::Rocm), |l| match l {
            RuntimeLane::CpuOnly => Ok(()),
            other => Err(format!("{} unavailable", other.as_str())),
        });
        assert_eq!(out.lane, RuntimeLane::CpuOnly);
        assert_eq!(out.trail.len(), 2);
    }

    #[test]
    fn intel_prefers_sycl_then_vulkan_then_cpu() {
        assert!(gpu_is_intel(&intel("Intel(R) Arc(TM) B580 Graphics")));
        assert!(!gpu_is_amd(&intel("Intel(R) Arc(TM) B580 Graphics")));
        let out = resolve_lane_with_probe(RuntimeLane::Sycl, &chain(RuntimeLane::Sycl), |l| {
            if l == RuntimeLane::Sycl { Err("level-zero driver missing".into()) } else { Ok(()) }
        });
        assert_eq!(out.lane, RuntimeLane::Vulkan);
        assert_eq!(out.trail[0].reason, "level-zero driver missing");
    }

    #[test]
    fn nvidia_walks_cuda_tiers_then_vulkan_then_cpu() {
        let out = resolve_lane_with_probe(RuntimeLane::CudaBlackwell, &chain(RuntimeLane::CudaBlackwell), |l| match l {
            RuntimeLane::CudaBlackwell | RuntimeLane::CudaModern | RuntimeLane::CudaLegacy =>
                Err(format!("{} runtime not installed", l.as_str())),
            _ => Ok(()),
        });
        assert_eq!(out.lane, RuntimeLane::Vulkan);
        assert_eq!(out.trail.len(), 3, "all three CUDA tiers should be tried and recorded");

        // everything dead -> CPU floor
        let out = resolve_lane_with_probe(RuntimeLane::CudaBlackwell, &chain(RuntimeLane::CudaBlackwell), |_| Err("nope".into()));
        assert_eq!(out.lane, RuntimeLane::CpuOnly);
        assert_eq!(out.trail.len(), 5);
        assert!(!out.usable, "a CPU label is not a successful fallback without an executable");
    }

    #[test]
    fn unknown_vendor_gpu_uses_vulkan() {
        let gpu = other("Moore Threads MTT S80");
        assert!(!gpu_is_amd(&gpu) && !gpu_is_intel(&gpu));
        let out = resolve_lane_with_probe(RuntimeLane::Vulkan, &chain(RuntimeLane::Vulkan), |_| Ok(()));
        assert_eq!(out.lane, RuntimeLane::Vulkan);
    }

    #[test]
    fn lane_labels_match_published_manifest_paths() {
        // The installer builds https://.../llama/<label>/manifest.json, so these
        // strings are a wire contract with the published artifacts.
        assert_eq!(RuntimeLane::Rocm.artifact_name(), "rocm");
        assert_eq!(RuntimeLane::Sycl.artifact_name(), "sycl");
        assert_eq!(RuntimeLane::Vulkan.artifact_name(), "vulkan");
        // the label and the artifact deliberately differ here
        assert_eq!(RuntimeLane::CpuOnly.as_str(), "cpu-only");
        assert_eq!(RuntimeLane::CpuOnly.artifact_name(), "cpu");
        // all three CUDA tiers install the same package
        assert_eq!(RuntimeLane::CudaBlackwell.artifact_name(), "cuda");
        assert_eq!(RuntimeLane::CudaModern.artifact_name(), "cuda");
        assert_eq!(RuntimeLane::CudaLegacy.artifact_name(), "cuda");
    }
}
