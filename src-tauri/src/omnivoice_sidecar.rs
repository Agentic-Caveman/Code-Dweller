//! Fresh-install managed OmniVoice sidecar.
//!
//! Everything lives under `data_root/voice/omnivoice/`: a dedicated venv,
//! a pinned HF_HOME for the ~2 GB model weights, and the worker script
//! (embedded in the binary and written out on demand, so dev builds and
//! installed builds behave identically). Nothing points at any pre-existing
//! OmniVoice checkout on the machine.
//!
//! Lifecycle mirrors `sidecar.rs`: spawn → `/health` poll → serve; the
//! child is tracked in a process-wide slot and torn down on app exit.

use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    voice_models::{VoiceInstallProgress, VOICE_INSTALL_PROGRESS_EVENT},
};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read},
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter};

const WORKER_SCRIPT: &str = include_str!("../resources/voice/omnivoice_worker.py");
const ENGINE_ID: &str = "omnivoice";
/// GPU route needs roughly this much free VRAM (fp16 weights + activations).
pub const GPU_MIN_FREE_MIB: f64 = 3072.0;
/// First spawn downloads the model weights via from_pretrained; allow long.
const HEALTH_TIMEOUT_FIRST: Duration = Duration::from_secs(30 * 60);
const HEALTH_TIMEOUT_WARM: Duration = Duration::from_secs(5 * 60);
const CU130_INDEX_URL: &str = "https://download.pytorch.org/whl/cu130";
const CU121_INDEX_URL: &str = "https://download.pytorch.org/whl/cu121";
const CPU_INDEX_URL: &str = "https://download.pytorch.org/whl/cpu";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TorchInstallRoute {
    Cuda13Blackwell,
    Cuda121,
    Cpu,
}

impl TorchInstallRoute {
    fn label(self) -> &'static str {
        match self {
            Self::Cuda13Blackwell => "CUDA 13.0 PyTorch (Blackwell / RTX 50-series)",
            Self::Cuda121 => "CUDA 12.1 PyTorch (older NVIDIA GPU)",
            Self::Cpu => "CPU PyTorch",
        }
    }

    fn expects_cuda(self) -> bool {
        !matches!(self, Self::Cpu)
    }
}

struct WorkerHandle {
    child: Child,
    port: u16,
}

static WORKER: Mutex<Option<WorkerHandle>> = Mutex::new(None);

/// Keep package replacement out of a live worker's Python environment.
/// Conservatively report busy if the worker mutex is poisoned.
pub(crate) fn worker_running() -> bool {
    WORKER.lock().map(|mut slot| {
        slot.as_mut().is_some_and(|worker| matches!(worker.child.try_wait(), Ok(None)))
    }).unwrap_or(true)
}

pub fn omnivoice_root(paths: &CodeDwellerPaths) -> PathBuf {
    paths.data_root.join("voice").join("omnivoice")
}

fn venv_python(paths: &CodeDwellerPaths) -> PathBuf {
    if cfg!(windows) {
        omnivoice_root(paths)
            .join("venv")
            .join("Scripts")
            .join("python.exe")
    } else {
        omnivoice_root(paths)
            .join("venv")
            .join("bin")
            .join("python")
    }
}

fn hf_home(paths: &CodeDwellerPaths) -> PathBuf {
    omnivoice_root(paths).join("hf")
}

fn worker_script_path(paths: &CodeDwellerPaths) -> PathBuf {
    omnivoice_root(paths).join("omnivoice_worker.py")
}

fn worker_log_path(paths: &CodeDwellerPaths) -> PathBuf {
    omnivoice_root(paths).join("omnivoice-worker.log")
}

/// Venv + deps present. Weights may still be missing (fetched on first
/// spawn); the card reports that nuance via `weights_present`.
pub fn is_installed(paths: &CodeDwellerPaths) -> bool {
    venv_python(paths).is_file() && import_check(paths)
}

/// The from_pretrained cache holds the model once the first spawn finished.
pub fn weights_present(paths: &CodeDwellerPaths) -> bool {
    let hub = hf_home(paths).join("hub");
    fs::read_dir(hub)
        .map(|entries| {
            entries.flatten().any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .contains("omnivoice")
            })
        })
        .unwrap_or(false)
}

pub fn install_path(paths: &CodeDwellerPaths) -> String {
    omnivoice_root(paths).to_string_lossy().to_string()
}

fn import_check(paths: &CodeDwellerPaths) -> bool {
    // Cheap probe: the venv can import the omnivoice package.
    hidden_command(venv_python(paths))
        .args(["-c", "import omnivoice"])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn torch_cuda_available(paths: &CodeDwellerPaths) -> bool {
    hidden_command(venv_python(paths))
        .args([
            "-c",
            "import torch; raise SystemExit(0 if torch.cuda.is_available() else 1)",
        ])
        .env("PYTHONNOUSERSITE", "1")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn torch_version(paths: &CodeDwellerPaths) -> Option<String> {
    let output = hidden_command(venv_python(paths))
        .args(["-c", "import torch; print(torch.__version__)"])
        .env("PYTHONNOUSERSITE", "1")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!version.is_empty()).then_some(version)
}

/// Probe the actual installed distribution rather than relying on a wrapper
/// receipt. OmniVoice is sourced from PyPI, and an unpinned pip installation
/// can outlive multiple upstream releases without any source-code change.
pub(crate) fn installed_package_version(paths: &CodeDwellerPaths) -> Option<String> {
    let output = hidden_command(venv_python(paths))
        .args(["-c", "import importlib.metadata as m; print(m.version('omnivoice'))"])
        .env("PYTHONNOUSERSITE", "1")
        .output()
        .ok()?;
    if !output.status.success() { return None; }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!version.is_empty()).then_some(version)
}

pub(crate) fn desired_torch_route() -> &'static str {
    match select_torch_install_route() {
        TorchInstallRoute::Cuda13Blackwell => "torch-cu130",
        TorchInstallRoute::Cuda121 => "torch-cu121",
        TorchInstallRoute::Cpu => "torch-cpu",
    }
}

fn hidden_command(program: PathBuf) -> Command {
    let mut command = Command::new(program);
    crate::windows_spawn::mark_no_window(&mut command);
    command
}

fn tail_file(path: &PathBuf, max_lines: usize) -> String {
    fs::read_to_string(path)
        .map(|text| {
            let lines = text
                .lines()
                .rev()
                .filter(|line| !line.trim().is_empty())
                .take(max_lines)
                .map(str::to_string)
                .collect::<Vec<_>>();
            lines.into_iter().rev().collect::<Vec<_>>().join(" | ")
        })
        .unwrap_or_default()
}

fn emit_progress(app: &AppHandle, phase: &str, message: Option<String>) {
    let progress = VoiceInstallProgress {
        engine: ENGINE_ID.to_string(),
        phase: phase.to_string(),
        downloaded_bytes: 0,
        total_bytes: None,
        message,
    };
    let _ = app.emit(VOICE_INSTALL_PROGRESS_EVENT, &progress);
}

/// Find a system Python capable of creating the venv. Windows boxes often
/// only have the `py` launcher, so probe both before trying to make a venv.
fn detect_system_python() -> Result<(String, Vec<String>), String> {
    let candidates: [(&str, &[&str]); 2] = [("python", &[]), ("py", &["-3"])];
    for (program, prefix) in candidates {
        let ok = hidden_command(PathBuf::from(program))
            .args(prefix.iter().copied().chain(["--version"]))
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false);
        if ok {
            return Ok((
                program.to_string(),
                prefix.iter().map(|s| s.to_string()).collect(),
            ));
        }
    }
    Err("Python 3 was not found on this system. Install Python 3.10+ and try again.".to_string())
}

/// Provision the whole fresh install: venv → pip deps (torch CUDA build when
/// a GPU is present, CPU build otherwise) → worker script on disk. Blocking;
/// dispatched through `spawn_blocking` by the command layer. Progress streams
/// over the shared voice-install event so the card mirrors pip output.
pub fn install(app: &AppHandle, paths: &CodeDwellerPaths) -> CommandResult<()> {
    let result = install_inner(app, paths);
    if let Err(error) = &result {
        emit_progress(app, "failed", Some(format!("{error:?}")));
    }
    result
}

fn install_inner(app: &AppHandle, paths: &CodeDwellerPaths) -> CommandResult<()> {
    let root = omnivoice_root(paths);
    fs::create_dir_all(&root).map_err(io_error)?;
    write_worker_script(paths)?;

    emit_progress(
        app,
        "resolving",
        Some("Locating system Python…".to_string()),
    );
    let (python, prefix) = detect_system_python().map_err(CommandError::ModelControlFailed)?;

    let venv_dir = root.join("venv");
    if !venv_python(paths).is_file() {
        emit_progress(
            app,
            "installing",
            Some("Creating Python environment…".to_string()),
        );
        let output = hidden_command(PathBuf::from(&python))
            .args(prefix.iter().map(String::as_str))
            .args(["-m", "venv", &venv_dir.to_string_lossy()])
            .output()
            .map_err(|error| {
                CommandError::ModelControlFailed(format!("create OmniVoice venv: {error}"))
            })?;
        if !output.status.success() {
            return Err(CommandError::ModelControlFailed(format!(
                "OmniVoice venv creation failed: {}",
                String::from_utf8_lossy(&output.stderr)
            )));
        }
    }

    let install_route = select_torch_install_route();
    // Torch dominates the download (~2.5 GB CUDA / ~200 MB CPU); surface which
    // route was chosen before pip starts pulling wheels.
    emit_progress(
        app,
        "installing",
        Some(format!("Installing {}...", install_route.label())),
    );

    let torch_args = torch_pip_args(install_route);
    run_pip_streaming(app, venv_python(paths), &torch_args)?;

    emit_progress(
        app,
        "installing",
        Some("Installing OmniVoice package + runtime deps...".to_string()),
    );
    let package_args: Vec<String> = vec![
        "-m".into(),
        "pip".into(),
        "install".into(),
        "--upgrade".into(),
        "--disable-pip-version-check".into(),
        "omnivoice".into(),
        "numpy".into(),
    ];
    run_pip_streaming(app, venv_python(paths), &package_args)?;

    if install_route.expects_cuda() && !torch_cuda_available(paths) {
        let version = torch_version(paths).unwrap_or_else(|| "unknown".to_string());
        return Err(CommandError::ModelControlFailed(format!(
            "Installed {} but PyTorch CUDA is unavailable (torch {version}).",
            install_route.label()
        )));
    }

    if !import_check(paths) {
        return Err(CommandError::ModelControlFailed(
            "OmniVoice installed but the package failed its import check.".to_string(),
        ));
    }
    emit_progress(
        app,
        "ready",
        Some("Installed. Model weights (~2 GB) download on first use.".to_string()),
    );
    Ok(())
}

fn run_pip_streaming(app: &AppHandle, python: PathBuf, args: &[String]) -> CommandResult<()> {
    let mut child = hidden_command(python)
        .args(args.iter().map(String::as_str))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| CommandError::ModelControlFailed(format!("start pip: {error}")))?;

    // Drain stderr on its own thread *concurrently* with stdout. A large torch
    // install writes heavily to both pipes; if we only read stdout to EOF first
    // (as this used to), pip can fill the OS stderr pipe buffer and block on the
    // write, which deadlocks the whole install since it never closes stdout.
    let stderr_handle = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        })
    });

    let mut last_lines: Vec<String> = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        let mut last_emit = Instant::now();
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim().to_string();
            if trimmed.is_empty() {
                continue;
            }
            last_lines.push(trimmed.clone());
            if last_lines.len() > 8 {
                last_lines.remove(0);
            }
            if last_emit.elapsed() >= Duration::from_millis(300) {
                last_emit = Instant::now();
                emit_progress(app, "installing", Some(trimmed));
            }
        }
    }
    let stderr_text = stderr_handle
        .map(|handle| handle.join().unwrap_or_default())
        .unwrap_or_default();
    let status = child
        .wait()
        .map_err(|error| CommandError::ModelControlFailed(format!("pip wait: {error}")))?;
    if !status.success() {
        let detail = stderr_text
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map(str::to_string)
            .or_else(|| last_lines.last().cloned())
            .unwrap_or_else(|| "pip failed without output".to_string());
        return Err(CommandError::ModelControlFailed(format!(
            "OmniVoice dependency install failed: {detail}"
        )));
    }
    Ok(())
}

fn write_worker_script(paths: &CodeDwellerPaths) -> CommandResult<()> {
    let path = worker_script_path(paths);
    let stale = fs::read_to_string(&path)
        .map(|current| current != WORKER_SCRIPT)
        .unwrap_or(true);
    if stale {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io_error)?;
        }
        fs::write(&path, WORKER_SCRIPT).map_err(io_error)?;
    }
    Ok(())
}

/// GPU route only when nvidia-smi reports enough free VRAM on some device
/// after whatever the LLM has already claimed.
fn has_gpu_headroom() -> bool {
    crate::sidecar::current_vram_usage()
        .iter()
        .any(|(_, used, total)| total - used >= GPU_MIN_FREE_MIB)
}

fn select_torch_install_route() -> TorchInstallRoute {
    let gpus = detected_omnivoice_gpus();
    if gpus.is_empty() {
        return TorchInstallRoute::Cpu;
    }
    if gpus.iter().any(|gpu| gpu.is_blackwell()) {
        TorchInstallRoute::Cuda13Blackwell
    } else {
        TorchInstallRoute::Cuda121
    }
}

fn torch_pip_args(route: TorchInstallRoute) -> Vec<String> {
    let mut args = vec![
        "-m".into(),
        "pip".into(),
        "install".into(),
        "--disable-pip-version-check".into(),
    ];
    match route {
        TorchInstallRoute::Cuda13Blackwell => {
            args.extend([
                "torch==2.12.0+cu130".into(),
                "torchaudio==2.11.0+cu130".into(),
                "--extra-index-url".into(),
                CU130_INDEX_URL.into(),
            ]);
        }
        TorchInstallRoute::Cuda121 => {
            args.extend([
                "torch".into(),
                "torchaudio".into(),
                "--index-url".into(),
                CU121_INDEX_URL.into(),
            ]);
        }
        TorchInstallRoute::Cpu => {
            args.extend([
                "torch".into(),
                "torchaudio".into(),
                "--index-url".into(),
                CPU_INDEX_URL.into(),
            ]);
        }
    }
    args
}

#[derive(Debug, Clone)]
struct OmniVoiceGpuInfo {
    name: String,
    sm: Option<u32>,
}

impl OmniVoiceGpuInfo {
    fn is_blackwell(&self) -> bool {
        let name = self.name.to_ascii_lowercase();
        self.sm.is_some_and(|sm| sm >= 120)
            || name.contains("rtx 50")
            || name.contains("5090")
            || name.contains("5080")
            || name.contains("5070")
    }
}

fn detected_omnivoice_gpus() -> Vec<OmniVoiceGpuInfo> {
    let Some(path) = [
        "C:\\Windows\\System32\\nvidia-smi.exe",
        "C:\\Program Files\\NVIDIA Corporation\\NVSMI\\nvidia-smi.exe",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|path| path.is_file()) else {
        return Vec::new();
    };
    let Ok(output) = hidden_command(path)
        .args([
            "--query-gpu=name,compute_cap",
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
        .filter_map(parse_omnivoice_gpu_line)
        .collect()
}

fn parse_omnivoice_gpu_line(line: &str) -> Option<OmniVoiceGpuInfo> {
    let parts = line.split(',').map(str::trim).collect::<Vec<_>>();
    let name = parts.first()?.to_string();
    let sm = parts
        .get(1)
        .and_then(|value| parse_compute_capability_sm(value));
    Some(OmniVoiceGpuInfo { name, sm })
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

fn can_run_omnivoice_on_cuda(paths: &CodeDwellerPaths) -> bool {
    has_gpu_headroom() && torch_cuda_available(paths)
}

/// Human-readable route summary for the Integrations card.
pub fn route_summary(paths: &CodeDwellerPaths) -> String {
    let gpus = crate::sidecar::current_vram_usage();
    if gpus.is_empty() {
        return "No NVIDIA GPU detected — OmniVoice would run on CPU (slower than realtime); Kokoro is recommended.".to_string();
    }
    let install_route = select_torch_install_route();
    match gpus
        .iter()
        .map(|(_, used, total)| total - used)
        .fold(f64::MIN, f64::max)
    {
        free if free >= GPU_MIN_FREE_MIB && torch_cuda_available(paths) => {
            format!(
                "{} active ({:.1} GB VRAM free ≥ {:.1} GB needed).",
                install_route.label(),
                free / 1024.0,
                GPU_MIN_FREE_MIB / 1024.0
            )
        }
        free if free >= GPU_MIN_FREE_MIB => {
            let version = torch_version(paths).unwrap_or_else(|| "not installed".to_string());
            format!(
                "{} expected, but current PyTorch is {version}; reinstall OmniVoice to fetch the matching CUDA wheel.",
                install_route.label()
            )
        }
        free => format!(
            "Only {:.1} GB VRAM free (needs {:.1} GB) — CPU route only; Kokoro is recommended.",
            free.max(0.0) / 1024.0,
            GPU_MIN_FREE_MIB / 1024.0
        ),
    }
}

fn ensure_worker(paths: &CodeDwellerPaths) -> Result<u16, String> {
    let mut guard = WORKER
        .lock()
        .map_err(|_| "omnivoice worker slot poisoned")?;
    if let Some(handle) = guard.as_mut() {
        match handle.child.try_wait() {
            Ok(None) => return Ok(handle.port),
            _ => {
                *guard = None; // exited or unknown — respawn below
            }
        }
    }

    if !is_installed(paths) {
        return Err(
            "OmniVoice is not installed. Use Install on the OmniVoice card first.".to_string(),
        );
    }
    write_worker_script(paths).map_err(|error| format!("{error:?}"))?;

    let port = free_port()?;
    let device = if can_run_omnivoice_on_cuda(paths) {
        "cuda:0"
    } else {
        "cpu"
    };
    let first_run = !weights_present(paths);
    let log_path = worker_log_path(paths);
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("create OmniVoice log dir: {error}"))?;
    }
    let stdout = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|error| format!("open OmniVoice worker log: {error}"))?;
    let stderr = stdout
        .try_clone()
        .map_err(|error| format!("clone OmniVoice worker log: {error}"))?;
    let venv_scripts = venv_python(paths)
        .parent()
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or_default();
    let existing_path = std::env::var("PATH").unwrap_or_default();
    let mut child = hidden_command(venv_python(paths))
        .arg(worker_script_path(paths))
        .args(["--device", device, "--port", &port.to_string()])
        .env("HF_HOME", hf_home(paths))
        .env("PYTHONNOUSERSITE", "1")
        .env("PATH", format!("{venv_scripts};{existing_path}"))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .map_err(|error| format!("start OmniVoice worker: {error}"))?;

    let timeout = if first_run {
        HEALTH_TIMEOUT_FIRST
    } else {
        HEALTH_TIMEOUT_WARM
    };
    let deadline = Instant::now() + timeout;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|error| format!("omnivoice health client: {error}"))?;
    let health_url = format!("http://127.0.0.1:{port}/health");
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            let detail = tail_file(&log_path, 12);
            return Err(if detail.trim().is_empty() {
                format!("OmniVoice worker exited during startup ({status})")
            } else {
                format!("OmniVoice worker exited during startup ({status}): {detail}")
            });
        }
        if let Ok(response) = client.get(&health_url).send() {
            if response.status().is_success() {
                break;
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let detail = tail_file(&log_path, 12);
            return Err(if detail.trim().is_empty() {
                "OmniVoice worker did not become healthy in time.".to_string()
            } else {
                format!("OmniVoice worker did not become healthy in time: {detail}")
            });
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    *guard = Some(WorkerHandle { child, port });
    Ok(port)
}

fn free_port() -> Result<u16, String> {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .map_err(|error| format!("allocate OmniVoice port: {error}"))
}

/// Kill the worker (app exit or explicit engine switch-off).
pub fn shutdown() {
    if let Ok(mut guard) = WORKER.lock() {
        if let Some(mut handle) = guard.take() {
            let _ = handle.child.kill();
            let _ = handle.child.wait();
        }
    }
}

/// Stream `/stream` frames to `on_frame(sample_rate, samples)` as they arrive
/// (4-byte BE length + float32 LE PCM, 0-length sentinel). The voice-clone
/// reference (ref_audio/ref_text) comes from the saved voice profile.
pub fn synthesize_streaming(
    paths: &CodeDwellerPaths,
    text: &str,
    speed: f32,
    mut on_frame: impl FnMut(u32, Vec<f32>) -> Result<(), String>,
) -> Result<(), String> {
    let port = ensure_worker(paths)?;

    let mut body = serde_json::json!({ "text": text, "speed": speed });
    if let Some((ref_audio, ref_text)) = crate::tts::voice_clone_profile(paths) {
        body["ref_audio"] = serde_json::Value::String(ref_audio);
        if let Some(ref_text) = ref_text {
            body["ref_text"] = serde_json::Value::String(ref_text);
        }
    }

    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60 * 20))
        .build()
        .map_err(|error| format!("omnivoice stream client: {error}"))?;
    let response = client
        .post(format!("http://127.0.0.1:{port}/stream"))
        .json(&body)
        .send()
        .map_err(|error| format!("omnivoice stream request: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("omnivoice stream returned {}", response.status()));
    }
    let sample_rate: u32 = response
        .headers()
        .get("X-Sample-Rate")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .unwrap_or(24_000);

    let mut reader = response;
    loop {
        let mut len_bytes = [0u8; 4];
        read_exact(&mut reader, &mut len_bytes)?;
        let frame_len = u32::from_be_bytes(len_bytes) as usize;
        if frame_len == 0 {
            return Ok(()); // sentinel
        }
        if frame_len % 4 != 0 {
            return Err("omnivoice stream frame is not float32-aligned".to_string());
        }
        let mut raw = vec![0u8; frame_len];
        read_exact(&mut reader, &mut raw)?;
        let samples = raw
            .chunks_exact(4)
            .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect();
        on_frame(sample_rate, samples)?;
    }
}

fn read_exact(reader: &mut impl Read, buffer: &mut [u8]) -> Result<(), String> {
    reader
        .read_exact(buffer)
        .map_err(|error| format!("omnivoice stream read: {error}"))
}

fn io_error(error: std::io::Error) -> CommandError {
    CommandError::ModelControlFailed(format!("omnivoice io: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blackwell_gpu_selects_cuda13_route() {
        let gpu = parse_omnivoice_gpu_line("NVIDIA GeForce RTX 5070 Ti, 12.0").unwrap();
        assert!(gpu.is_blackwell());
        assert_eq!(gpu.sm, Some(120));
    }

    #[test]
    fn older_nvidia_gpu_is_not_blackwell() {
        let gpu = parse_omnivoice_gpu_line("NVIDIA GeForce RTX 3080, 8.6").unwrap();
        assert!(!gpu.is_blackwell());
        assert_eq!(gpu.sm, Some(86));
    }

    #[test]
    fn cuda13_pip_args_pin_working_blackwell_wheels() {
        let args = torch_pip_args(TorchInstallRoute::Cuda13Blackwell);
        assert!(args.contains(&"torch==2.12.0+cu130".to_string()));
        assert!(args.contains(&"torchaudio==2.11.0+cu130".to_string()));
        assert!(args.contains(&CU130_INDEX_URL.to_string()));
    }

    #[test]
    fn cuda121_pip_args_use_pytorch_cuda_index() {
        let args = torch_pip_args(TorchInstallRoute::Cuda121);
        assert!(args.contains(&"torch".to_string()));
        assert!(args.contains(&"torchaudio".to_string()));
        assert!(args.contains(&"--index-url".to_string()));
        assert!(args.contains(&CU121_INDEX_URL.to_string()));
    }

    #[test]
    fn cpu_pip_args_use_cpu_index() {
        let args = torch_pip_args(TorchInstallRoute::Cpu);
        assert!(args.contains(&"--index-url".to_string()));
        assert!(args.contains(&CPU_INDEX_URL.to_string()));
    }
}
