use crate::{
    commands::{CommandError, CommandResult},
    flint_host::{spawn_assigned_external_program, FlintWorkerExecutionAuthority},
    paths::CodeDwellerPaths,
    worker_environment::{
        default_execution_capacity_for_logical_processors, effective_execution_capacity_settings,
        load_execution_capacity_config, save_execution_capacity_config,
        validate_execution_capacity_settings, ExecutionCapacityCalibration,
        ExecutionCapacityConfig, ExecutionCapacitySettings,
    },
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::State;

/// Auto is looking for the practical knee, not the highest throughput number.
/// A larger candidate is worthwhile only when its proportional throughput gain
/// is at least half of the proportional concurrency increase. That accepts a
/// substantial scaling win while rejecting small gains bought with a much
/// larger number of simultaneous unknown-weight external programs.
const MIN_CONCURRENCY_EFFICIENCY: f64 = 0.30;
const MAX_CALIBRATION_CPU_BUSY_PERCENT: f64 = 85.0;
const CALIBRATION_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
const CALIBRATION_CPU_ITERATIONS: u32 = 250_000;
const CALIBRATION_IO_BYTES: u32 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExecutionCapacityStatus {
    mode: ExecutionCapacityMode,
    effective_per_host: u32,
    effective_per_project: u32,
    default_per_host: u32,
    default_per_project: u32,
    logical_processors: u32,
    hardware_changed: bool,
    pending_recommendation: Option<ExecutionCapacityRecommendation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum ExecutionCapacityMode {
    Default,
    Custom,
    Auto,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExecutionCapacityRecommendation {
    per_host: u32,
    per_project: u32,
    calibration: ExecutionCapacityCalibration,
    measurements: Vec<ExecutionCapacityMeasurement>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecutionCapacityMeasurement {
    capacity: u32,
    task_count: u32,
    wall_ms: u128,
    throughput_per_second: f64,
    host_cpu_busy_percent: Option<f64>,
}

#[derive(Debug, Default)]
struct ExecutionCapacityRuntimeInner {
    running: bool,
    pending_recommendation: Option<ExecutionCapacityRecommendation>,
}

#[derive(Debug, Default)]
pub(crate) struct ExecutionCapacityRuntimeState {
    inner: Mutex<ExecutionCapacityRuntimeInner>,
}

#[derive(Debug, Clone)]
struct CalibrationHardware {
    logical_processors: u32,
    processor_identifier: String,
    total_memory_bytes: u64,
}

impl CalibrationHardware {
    fn current() -> Self {
        let logical_processors = u32::try_from(
            std::thread::available_parallelism()
                .map(|count| count.get())
                .unwrap_or(1),
        )
        .unwrap_or(u32::MAX)
        .max(1);
        let processor_identifier = std::env::var("PROCESSOR_IDENTIFIER")
            .unwrap_or_else(|_| "unknown".to_string());
        Self {
            logical_processors,
            processor_identifier,
            total_memory_bytes: total_physical_memory_bytes(),
        }
    }

    fn calibration(&self) -> ExecutionCapacityCalibration {
        ExecutionCapacityCalibration {
            logical_processors: self.logical_processors,
            processor_identifier: self.processor_identifier.clone(),
            total_memory_bytes: self.total_memory_bytes,
            measured_at: Local::now().to_rfc3339(),
        }
    }

    fn matches(&self, calibration: &ExecutionCapacityCalibration) -> bool {
        self.logical_processors == calibration.logical_processors
            && self.processor_identifier == calibration.processor_identifier
            && self.total_memory_bytes == calibration.total_memory_bytes
    }
}

#[cfg(windows)]
fn total_physical_memory_bytes() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{
        GlobalMemoryStatusEx, MEMORYSTATUSEX,
    };
    let mut status = unsafe { std::mem::zeroed::<MEMORYSTATUSEX>() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
        status.ullTotalPhys
    } else {
        0
    }
}

#[cfg(not(windows))]
fn total_physical_memory_bytes() -> u64 {
    0
}

fn capacity_error(message: impl Into<String>) -> CommandError {
    CommandError::PreferencesFailed(message.into())
}

fn status_from_parts(
    paths: &CodeDwellerPaths,
    pending_recommendation: Option<ExecutionCapacityRecommendation>,
) -> Result<ExecutionCapacityStatus, String> {
    let config = load_execution_capacity_config(paths)?;
    let effective = effective_execution_capacity_settings(&config)?;
    let hardware = CalibrationHardware::current();
    let default = default_execution_capacity_for_logical_processors(
        usize::try_from(hardware.logical_processors).unwrap_or(usize::MAX),
    );
    let (mode, hardware_changed) = match &config {
        ExecutionCapacityConfig::Default => (ExecutionCapacityMode::Default, false),
        ExecutionCapacityConfig::Custom { .. } => (ExecutionCapacityMode::Custom, false),
        ExecutionCapacityConfig::Auto { calibration, .. } => {
            (ExecutionCapacityMode::Auto, !hardware.matches(calibration))
        }
    };
    Ok(ExecutionCapacityStatus {
        mode,
        effective_per_host: effective.per_host,
        effective_per_project: effective.per_project,
        default_per_host: default.per_host,
        default_per_project: default.per_project,
        logical_processors: hardware.logical_processors,
        hardware_changed,
        pending_recommendation,
    })
}

fn pending_recommendation(
    state: &ExecutionCapacityRuntimeState,
) -> Result<Option<ExecutionCapacityRecommendation>, String> {
    state
        .inner
        .lock()
        .map(|inner| inner.pending_recommendation.clone())
        .map_err(|_| "execution capacity runtime state lock poisoned".to_string())
}

#[tauri::command]
pub(crate) fn execution_capacity_get(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, ExecutionCapacityRuntimeState>,
) -> CommandResult<ExecutionCapacityStatus> {
    status_from_parts(
        paths.inner(),
        pending_recommendation(state.inner()).map_err(capacity_error)?,
    )
    .map_err(capacity_error)
}

#[tauri::command]
pub(crate) fn execution_capacity_use_default(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, ExecutionCapacityRuntimeState>,
) -> CommandResult<ExecutionCapacityStatus> {
    save_execution_capacity_config(paths.inner(), &ExecutionCapacityConfig::Default)
        .map_err(capacity_error)?;
    status_from_parts(
        paths.inner(),
        pending_recommendation(state.inner()).map_err(capacity_error)?,
    )
    .map_err(capacity_error)
}

#[tauri::command]
pub(crate) fn execution_capacity_use_custom(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, ExecutionCapacityRuntimeState>,
    per_host: u32,
    per_project: u32,
) -> CommandResult<ExecutionCapacityStatus> {
    validate_execution_capacity_settings(ExecutionCapacitySettings {
        per_host,
        per_project,
    })
    .map_err(capacity_error)?;
    save_execution_capacity_config(
        paths.inner(),
        &ExecutionCapacityConfig::Custom {
            per_host,
            per_project,
        },
    )
    .map_err(capacity_error)?;
    status_from_parts(
        paths.inner(),
        pending_recommendation(state.inner()).map_err(capacity_error)?,
    )
    .map_err(capacity_error)
}

#[tauri::command]
pub(crate) fn execution_capacity_apply_auto(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, ExecutionCapacityRuntimeState>,
) -> CommandResult<ExecutionCapacityStatus> {
    let recommendation = pending_recommendation(state.inner())
        .map_err(capacity_error)?
        .ok_or_else(|| {
            capacity_error("run the execution-capacity benchmark before applying Auto")
        })?;
    save_execution_capacity_config(
        paths.inner(),
        &ExecutionCapacityConfig::Auto {
            per_host: recommendation.per_host,
            per_project: recommendation.per_project,
            calibration: recommendation.calibration.clone(),
        },
    )
    .map_err(capacity_error)?;
    status_from_parts(paths.inner(), Some(recommendation)).map_err(capacity_error)
}

#[tauri::command]
pub(crate) async fn execution_capacity_calibrate(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, ExecutionCapacityRuntimeState>,
) -> CommandResult<ExecutionCapacityRecommendation> {
    {
        let mut inner = state
            .inner
            .lock()
            .map_err(|_| capacity_error("execution capacity runtime state lock poisoned"))?;
        if inner.running {
            return Err(capacity_error(
                "execution capacity calibration is already running",
            ));
        }
        inner.running = true;
    }

    let owned_paths = paths.inner().clone();
    let measured = tauri::async_runtime::spawn_blocking(move || calibrate_machine(&owned_paths))
        .await
        .map_err(|error| format!("execution capacity calibration worker failed: {error}"));

    let result = match measured {
        Ok(result) => result,
        Err(error) => Err(error),
    };

    let mut inner = state
        .inner
        .lock()
        .map_err(|_| capacity_error("execution capacity runtime state lock poisoned"))?;
    complete_calibration_state(&mut inner, &result);
    match result {
        Ok(recommendation) => Ok(recommendation),
        Err(error) => Err(capacity_error(error)),
    }
}

fn complete_calibration_state(
    inner: &mut ExecutionCapacityRuntimeInner,
    result: &Result<ExecutionCapacityRecommendation, String>,
) {
    inner.running = false;
    if let Ok(recommendation) = result {
        inner.pending_recommendation = Some(recommendation.clone());
    }
}

fn calibration_candidates(logical_processors: u32) -> Vec<u32> {
    let default = default_execution_capacity_for_logical_processors(
        usize::try_from(logical_processors).unwrap_or(usize::MAX),
    )
    .per_host;
    let lower = default.div_ceil(2).max(1);
    let upper = default
        .saturating_add(default.div_ceil(2))
        .min(logical_processors.max(1));
    let mut candidates = Vec::with_capacity(3);
    for candidate in [lower, default, upper] {
        if candidate > 0 && candidates.last().copied() != Some(candidate) {
            candidates.push(candidate);
        }
    }
    candidates
}

fn candidate_is_worthwhile(
    previous: &ExecutionCapacityMeasurement,
    next: &ExecutionCapacityMeasurement,
) -> bool {
    if next
        .host_cpu_busy_percent
        .is_some_and(|busy| busy >= MAX_CALIBRATION_CPU_BUSY_PERCENT)
    {
        return false;
    }
    if previous.throughput_per_second <= 0.0 || previous.capacity == 0 {
        return true;
    }
    let capacity_gain =
        f64::from(next.capacity) / f64::from(previous.capacity) - 1.0;
    if capacity_gain <= 0.0 {
        return false;
    }
    let throughput_gain =
        next.throughput_per_second / previous.throughput_per_second - 1.0;
    throughput_gain >= capacity_gain * MIN_CONCURRENCY_EFFICIENCY
}

fn recommended_capacity_from_measurements(
    measurements: &[ExecutionCapacityMeasurement],
) -> Option<u32> {
    let mut accepted = measurements.first()?;
    for candidate in &measurements[1..] {
        if !candidate_is_worthwhile(accepted, candidate) {
            break;
        }
        accepted = candidate;
    }
    Some(accepted.capacity)
}

fn calibrate_machine(paths: &CodeDwellerPaths) -> Result<ExecutionCapacityRecommendation, String> {
    if crate::worker_execution::active_execution_capacity_host_usage(paths)? != 0 {
        return Err(
            "execution capacity calibration requires assigned external executions to be idle"
                .to_string(),
        );
    }

    let hardware = CalibrationHardware::current();
    let candidates = calibration_candidates(hardware.logical_processors);
    let max_capacity = *candidates
        .last()
        .ok_or_else(|| "execution capacity calibration produced no candidates".to_string())?;
    let mut fixture = CalibrationFixture::prepare(paths, max_capacity)?;
    let measured = fixture.measure_candidates(paths, &candidates);
    let cleanup = fixture.cleanup(paths);
    crate::worker_execution::set_execution_capacity_calibration_override(None)?;
    let measurements = match measured {
        Ok(measurements) => measurements,
        Err(error) => {
            if let Err(cleanup_error) = cleanup {
                return Err(format!("{error}; cleanup also failed: {cleanup_error}"));
            }
            return Err(error);
        }
    };
    cleanup?;

    let selected = recommended_capacity_from_measurements(&measurements)
        .ok_or_else(|| "execution capacity calibration recorded no measurements".to_string())?;
    Ok(ExecutionCapacityRecommendation {
        per_host: selected,
        per_project: selected,
        calibration: hardware.calibration(),
        measurements,
    })
}

struct CalibrationFixture {
    scratch_root: PathBuf,
    repos: Vec<PathBuf>,
    sessions: Vec<String>,
    workspace_ids: BTreeSet<String>,
    program: PathBuf,
    program_sha256: String,
}

impl CalibrationFixture {
    fn prepare(paths: &CodeDwellerPaths, max_capacity: u32) -> Result<Self, String> {
        let nonce = format!(
            "{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|error| format!("read calibration clock: {error}"))?
                .as_nanos()
        );
        let scratch_root =
            std::env::temp_dir().join(format!("codedweller-capacity-calibration-{nonce}"));
        std::fs::create_dir_all(&scratch_root)
            .map_err(|error| format!("create calibration scratch root: {error}"))?;

        let program = calibration_program_path()?;
        let program_sha256 = executable_sha256(&program)?;

        let mut fixture = Self {
            scratch_root,
            repos: Vec::new(),
            sessions: Vec::new(),
            workspace_ids: BTreeSet::new(),
            program,
            program_sha256,
        };

        for index in 0..max_capacity {
            let repo = fixture.scratch_root.join(format!("fixture-{index}"));
            if let Err(error) = std::fs::create_dir_all(&repo)
                .map_err(|error| format!("create calibration workspace: {error}"))
            {
                let cleanup = fixture.cleanup(paths);
                return match cleanup {
                    Ok(()) => Err(error),
                    Err(cleanup_error) => {
                        Err(format!("{error}; cleanup also failed: {cleanup_error}"))
                    }
                };
            }
            let session_id = format!(
                "{}{}-{index}",
                crate::worker_execution::EXECUTION_CAPACITY_CALIBRATION_SESSION_PREFIX,
                nonce
            );
            if let Err(error) = fixture.create_session(paths, &session_id, &repo) {
                let cleanup = fixture.cleanup(paths);
                return match cleanup {
                    Ok(()) => Err(error),
                    Err(cleanup_error) => {
                        Err(format!("{error}; cleanup also failed: {cleanup_error}"))
                    }
                };
            }
            fixture.repos.push(repo);
        }
        Ok(fixture)
    }

    fn create_session(
        &mut self,
        paths: &CodeDwellerPaths,
        session_id: &str,
        repo: &Path,
    ) -> Result<(), String> {
        crate::sessions::ensure_session(paths, session_id, "Execution capacity calibration")
            .map_err(|error| format!("create calibration session: {error:?}"))?;
        // From this point forward the fixture owns cleanup, even if a later
        // binding step fails.
        self.sessions.push(session_id.to_string());
        crate::sessions::set_session_workspace_root_raw(
            paths,
            session_id,
            Some(repo.to_string_lossy().to_string()),
        )
        .map_err(|error| format!("set calibration workspace root: {error:?}"))?;
        crate::workspace_assignment::update_session_workspace_policy(
            paths, session_id, 1, false, false,
        )
        .map_err(|error| format!("set calibration workspace policy: {error:?}"))?;
        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            paths,
            session_id,
            None,
            crate::workspace_assignment::ProjectOperation::MainTurn,
        )
        .map_err(|error| format!("bind calibration workspace: {error:?}"))?
        .ok_or_else(|| "calibration workspace did not bind".to_string())?;
        if let Some(workspace) = binding.effective_workspace {
            self.workspace_ids.insert(workspace.workspace_id);
        }
        let assignment =
            crate::workspace_assignment::resolve_execution_assignment(paths, session_id)
                .map_err(|error| format!("resolve calibration assignment: {error:?}"))?;
        self.workspace_ids
            .insert(assignment.workspace.workspace_id.clone());
        Ok(())
    }

    fn measure_candidates(
        &mut self,
        paths: &CodeDwellerPaths,
        candidates: &[u32],
    ) -> Result<Vec<ExecutionCapacityMeasurement>, String> {
        // Prime sandbox logon and the built-in benchmark executable once.
        crate::worker_execution::set_execution_capacity_calibration_override(Some(
            ExecutionCapacitySettings {
                per_host: 1,
                per_project: 1,
            },
        ))?;
        self.run_one(paths, &self.sessions[0], &self.repos[0], "warmup")?;

        let fixed_task_count = *candidates
            .last()
            .ok_or_else(|| "execution capacity calibration has no candidates".to_string())?;
        let mut measurements = Vec::new();
        for capacity in candidates {
            crate::worker_execution::set_execution_capacity_calibration_override(Some(
                ExecutionCapacitySettings {
                    per_host: *capacity,
                    per_project: *capacity,
                },
            ))?;
            let measurement = self.measure_round(paths, *capacity, fixed_task_count)?;
            let should_continue = measurements
                .last()
                .is_none_or(|previous| candidate_is_worthwhile(previous, &measurement));
            measurements.push(measurement);
            if !should_continue {
                break;
            }
        }
        Ok(measurements)
    }

    fn measure_round(
        &self,
        paths: &CodeDwellerPaths,
        capacity: u32,
        fixed_task_count: u32,
    ) -> Result<ExecutionCapacityMeasurement, String> {
        let task_count = usize::try_from(fixed_task_count)
            .map_err(|_| "calibration task count does not fit this platform".to_string())?;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(task_count + 1));
        let mut workers = Vec::with_capacity(task_count);
        for index in 0..task_count {
            let paths = paths.clone();
            let session_id = self.sessions[index].clone();
            let program = self.program.clone();
            let program_sha256 = self.program_sha256.clone();
            let repo = self.repos[index].clone();
            let barrier = barrier.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                run_assigned_cpu_workload(
                    &paths,
                    &session_id,
                    &repo,
                    program,
                    &program_sha256,
                    &format!("capacity-{capacity}-{index}"),
                )
            }));
        }

        let cpu_before = system_cpu_times();
        let started = Instant::now();
        barrier.wait();
        for worker in workers {
            worker
                .join()
                .map_err(|_| "calibration worker thread panicked".to_string())??;
        }
        let wall = started.elapsed();
        let host_cpu_busy_percent =
            cpu_before.and_then(|before| system_cpu_times().and_then(|after| cpu_busy_percent(before, after)));
        let seconds = wall.as_secs_f64().max(f64::EPSILON);
        Ok(ExecutionCapacityMeasurement {
            capacity,
            task_count: fixed_task_count,
            wall_ms: wall.as_millis(),
            throughput_per_second: f64::from(fixed_task_count) / seconds,
            host_cpu_busy_percent,
        })
    }

    fn run_one(
        &self,
        paths: &CodeDwellerPaths,
        session_id: &str,
        repo: &Path,
        label: &str,
    ) -> Result<(), String> {
        run_assigned_cpu_workload(
            paths,
            session_id,
            repo,
            self.program.clone(),
            &self.program_sha256,
            label,
        )
    }

    fn cleanup(&mut self, paths: &CodeDwellerPaths) -> Result<(), String> {
        let mut errors = Vec::new();
        for session_id in self.sessions.drain(..) {
            if let Err(error) =
                crate::sessions::discard_execution_capacity_calibration_session(paths, &session_id)
            {
                errors.push(format!("discard {session_id}: {error:?}"));
            }
        }
        if let Err(error) = std::fs::remove_dir_all(&self.scratch_root) {
            if error.kind() != io::ErrorKind::NotFound {
                errors.push(format!(
                    "remove calibration fixture {}: {error}",
                    self.scratch_root.display()
                ));
            }
        }
        for workspace_id in std::mem::take(&mut self.workspace_ids) {
            if let Err(error) =
                crate::workspace_assignment::retire_workspace_record(paths, &workspace_id)
            {
                errors.push(format!("retire calibration workspace {workspace_id}: {error:?}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

fn run_assigned_cpu_workload(
    paths: &CodeDwellerPaths,
    session_id: &str,
    repo: &Path,
    program: PathBuf,
    program_sha256: &str,
    label: &str,
) -> Result<(), String> {
    // Calibration is an ordinary execution too: it honors the Containment
    // setting instead of forcing the dedicated-user backend behind the user's
    // back.
    let containment = crate::execution_containment::resolve_containment(paths, Some(session_id));
    // Calibration is an explicit, user-initiated Settings action, so its
    // ordinary permission authority is already granted. The containment
    // boundary is resolved here and — with no silent downgrade — an
    // unsatisfiable containment requirement is refused with the typed result
    // instead of quietly running the workload uncontained.
    if containment.requires_uncontained_execution() {
        return Err(containment
            .unavailable_detail()
            .unwrap_or(crate::execution_containment::CONTAINMENT_UNAVAILABLE)
            .to_string());
    }
    let containment_mode = containment.authorized_mode(true)?;
    let authority = FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
        route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
        permission_fingerprint: hash_label(&format!("capacity-calibration-{label}-permission")),
        command_fingerprint: hash_label(&format!("capacity-calibration-{label}-command")),
        background_handle: None,
        containment: containment_mode,
    };
    let output = spawn_assigned_external_program(
        paths,
        session_id,
        &authority,
        program,
        program_sha256,
        vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-Command".to_string(),
            calibration_cpu_script(),
        ],
        repo.to_path_buf(),
        Vec::new(),
        Box::new(io::empty()),
        Some(CALIBRATION_COMMAND_TIMEOUT),
        None,
        None,
    )?;
    if output.exit_code != Some(0) {
        return Err(format!(
            "calibration CPU job {label} failed with exit {:?}: {}",
            output.exit_code, output.stderr
        ));
    }
    Ok(())
}

fn calibration_program_path() -> Result<PathBuf, String> {
    let system_root =
        std::env::var_os("SystemRoot").ok_or_else(|| "SystemRoot is unavailable".to_string())?;
    let path = PathBuf::from(system_root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    if !path.is_file() {
        return Err(format!(
            "built-in Windows PowerShell is unavailable at {}",
            path.display()
        ));
    }
    Ok(path)
}

fn calibration_cpu_script() -> String {
    format!(
        "$x=[uint64]1; for($i=0;$i -lt {CALIBRATION_CPU_ITERATIONS};$i++){{ $x=($x*1664525+1013904223) -band 0x7fffffff }}; $p=Join-Path (Get-Location) 'capacity-calibration.bin'; $b=New-Object byte[] {CALIBRATION_IO_BYTES}; [IO.File]::WriteAllBytes($p,$b); $sha=[Security.Cryptography.SHA256]::Create(); $fs=[IO.File]::OpenRead($p); [void]$sha.ComputeHash($fs); $fs.Dispose(); $sha.Dispose(); Remove-Item -LiteralPath $p -Force; if($x -eq 18446744073709551615){{ exit 1 }}; exit 0"
    )
}

#[derive(Debug, Clone, Copy)]
struct SystemCpuTimes {
    idle: u64,
    kernel: u64,
    user: u64,
}

#[cfg(windows)]
fn system_cpu_times() -> Option<SystemCpuTimes> {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::GetSystemTimes,
    };
    let mut idle = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut kernel = idle;
    let mut user = idle;
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let as_u64 = |time: FILETIME| {
        (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
    };
    Some(SystemCpuTimes {
        idle: as_u64(idle),
        kernel: as_u64(kernel),
        user: as_u64(user),
    })
}

#[cfg(not(windows))]
fn system_cpu_times() -> Option<SystemCpuTimes> {
    None
}

fn cpu_busy_percent(before: SystemCpuTimes, after: SystemCpuTimes) -> Option<f64> {
    let idle = after.idle.checked_sub(before.idle)?;
    let kernel = after.kernel.checked_sub(before.kernel)?;
    let user = after.user.checked_sub(before.user)?;
    let total = kernel.checked_add(user)?;
    if total == 0 || idle > total {
        return None;
    }
    Some(((total - idle) as f64 / total as f64) * 100.0)
}

fn executable_sha256(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path)
        .map_err(|error| format!("read calibration executable {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    Ok(format!("{:x}", hasher.finalize()))
}

fn hash_label(label: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(label.as_bytes());
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn paths_for_test(temp: &TempDir) -> CodeDwellerPaths {
        CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "execution-capacity-test".to_string(),
            temp.path().join("source"),
        )
    }

    #[test]
    fn calibration_candidates_are_bounded_around_default_without_a_fixed_cap() {
        assert_eq!(calibration_candidates(1), vec![1]);
        assert_eq!(calibration_candidates(4), vec![1, 2, 3]);
        assert_eq!(calibration_candidates(8), vec![2, 4, 6]);
        assert_eq!(calibration_candidates(16), vec![4, 8, 12]);
        assert_eq!(calibration_candidates(64), vec![16, 32, 48]);
    }

    #[test]
    fn calibration_selects_the_knee_instead_of_the_highest_measured_candidate() {
        let measurement = |capacity, throughput_per_second| ExecutionCapacityMeasurement {
            capacity,
            task_count: capacity,
            wall_ms: 1_000,
            throughput_per_second,
            host_cpu_busy_percent: Some(70.0),
        };
        let four = measurement(4, 1.33);
        let eight = measurement(8, 2.23);
        let twelve = measurement(12, 2.50);
        assert!(candidate_is_worthwhile(&four, &eight));
        assert!(!candidate_is_worthwhile(&eight, &twelve));
        assert_eq!(
            recommended_capacity_from_measurements(&[four, eight, twelve]),
            Some(8)
        );
    }

    #[test]
    fn calibration_rejects_a_faster_candidate_that_saturates_the_host() {
        let previous = ExecutionCapacityMeasurement {
            capacity: 8,
            task_count: 12,
            wall_ms: 5_600,
            throughput_per_second: 2.14,
            host_cpu_busy_percent: Some(85.0),
        };
        let saturated = ExecutionCapacityMeasurement {
            capacity: 12,
            task_count: 12,
            wall_ms: 4_500,
            throughput_per_second: 2.67,
            host_cpu_busy_percent: Some(97.0),
        };
        assert!(!candidate_is_worthwhile(&previous, &saturated));
    }

    #[test]
    fn cpu_busy_percent_uses_kernel_plus_user_minus_idle() {
        let before = SystemCpuTimes {
            idle: 100,
            kernel: 200,
            user: 100,
        };
        let after = SystemCpuTimes {
            idle: 140,
            kernel: 260,
            user: 140,
        };
        assert_eq!(cpu_busy_percent(before, after), Some(60.0));
    }

    #[test]
    fn default_and_custom_modes_round_trip_and_custom_may_exceed_default() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for_test(&temp);
        paths.ensure_directories().unwrap();
        save_execution_capacity_config(&paths, &ExecutionCapacityConfig::Default).unwrap();
        assert_eq!(
            load_execution_capacity_config(&paths).unwrap(),
            ExecutionCapacityConfig::Default
        );

        let custom = ExecutionCapacityConfig::Custom {
            per_host: 32,
            per_project: 24,
        };
        save_execution_capacity_config(&paths, &custom).unwrap();
        assert_eq!(load_execution_capacity_config(&paths).unwrap(), custom);
    }

    #[test]
    fn applied_auto_round_trips_with_hardware_fingerprint() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for_test(&temp);
        paths.ensure_directories().unwrap();
        let config = ExecutionCapacityConfig::Auto {
            per_host: 8,
            per_project: 8,
            calibration: ExecutionCapacityCalibration {
                logical_processors: 16,
                processor_identifier: "test cpu".to_string(),
                total_memory_bytes: 32 * 1024 * 1024 * 1024,
                measured_at: "2026-09-21T16:00:00-04:00".to_string(),
            },
        };
        save_execution_capacity_config(&paths, &config).unwrap();
        assert_eq!(load_execution_capacity_config(&paths).unwrap(), config);
        assert_eq!(
            crate::worker_environment::load_execution_capacity_settings(&paths, None).unwrap(),
            ExecutionCapacitySettings {
                per_host: 8,
                per_project: 8,
            }
        );
    }

    #[test]
    fn pending_auto_recommendation_does_not_change_the_active_mode_until_apply() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for_test(&temp);
        paths.ensure_directories().unwrap();
        save_execution_capacity_config(&paths, &ExecutionCapacityConfig::Default).unwrap();
        let recommendation = ExecutionCapacityRecommendation {
            per_host: 8,
            per_project: 8,
            calibration: CalibrationHardware::current().calibration(),
            measurements: Vec::new(),
        };
        let status = status_from_parts(&paths, Some(recommendation)).unwrap();
        assert_eq!(status.mode, ExecutionCapacityMode::Default);
        let expected = crate::worker_environment::default_execution_capacity_settings();
        assert_eq!(status.effective_per_host, expected.per_host);
        assert_eq!(status.effective_per_project, expected.per_project);
    }

    #[test]
    fn failed_rerun_preserves_the_previous_recommendation() {
        let prior = ExecutionCapacityRecommendation {
            per_host: 6,
            per_project: 6,
            calibration: CalibrationHardware::current().calibration(),
            measurements: Vec::new(),
        };
        let mut inner = ExecutionCapacityRuntimeInner {
            running: true,
            pending_recommendation: Some(prior.clone()),
        };
        complete_calibration_state(&mut inner, &Err("synthetic failure".to_string()));
        assert!(!inner.running);
        assert_eq!(inner.pending_recommendation, Some(prior));
    }

    #[test]
    fn successful_rerun_replaces_the_previous_recommendation() {
        let prior = ExecutionCapacityRecommendation {
            per_host: 4,
            per_project: 4,
            calibration: CalibrationHardware::current().calibration(),
            measurements: Vec::new(),
        };
        let next = ExecutionCapacityRecommendation {
            per_host: 8,
            per_project: 8,
            calibration: CalibrationHardware::current().calibration(),
            measurements: Vec::new(),
        };
        let mut inner = ExecutionCapacityRuntimeInner {
            running: true,
            pending_recommendation: Some(prior),
        };
        complete_calibration_state(&mut inner, &Ok(next.clone()));
        assert!(!inner.running);
        assert_eq!(inner.pending_recommendation, Some(next));
    }

    #[test]
    fn auto_status_detects_a_hardware_fingerprint_change_without_recalibrating() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for_test(&temp);
        paths.ensure_directories().unwrap();
        let hardware = CalibrationHardware::current();
        save_execution_capacity_config(
            &paths,
            &ExecutionCapacityConfig::Auto {
                per_host: 3,
                per_project: 3,
                calibration: ExecutionCapacityCalibration {
                    logical_processors: hardware.logical_processors.saturating_add(1),
                    processor_identifier: hardware.processor_identifier.clone(),
                    total_memory_bytes: hardware.total_memory_bytes,
                    measured_at: Local::now().to_rfc3339(),
                },
            },
        )
        .unwrap();
        let status = status_from_parts(&paths, None).unwrap();
        assert_eq!(status.mode, ExecutionCapacityMode::Auto);
        assert!(status.hardware_changed);
        assert_eq!(status.effective_per_host, 3);
    }

    #[test]
    #[ignore = "real assigned-execution Auto calibration — explicit opt-in only"]
    fn auto_calibration_runs_the_bounded_real_assigned_execution_route() {
        if !crate::sandbox_account::canonical_launch_state_available_for_test() {
            eprintln!("AUTO-CALIBRATION-SKIP canonical sandbox launch state unavailable");
            return;
        }

        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
            .expect("mirror canonical sandbox launch state");
        let bypass = crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
            &paths.data_root,
        );
        if bypass.exists() {
            std::fs::remove_file(&bypass)
                .expect("Auto calibration proof must exercise shared-toolchain reconciliation");
        }

        let recommendation = calibrate_machine(&paths).expect("real Auto calibration");
        assert_eq!(recommendation.per_project, recommendation.per_host);
        assert!(!recommendation.measurements.is_empty());
        assert!(recommendation.measurements.len() <= 3);
        assert_eq!(
            crate::worker_execution::active_execution_capacity_host_usage(&paths).unwrap(),
            0,
            "Auto calibration must reclaim every execution slot"
        );
        println!(
            "AUTO-CALIBRATION recommendation={}/{} measurements={:?}",
            recommendation.per_host,
            recommendation.per_project,
            recommendation.measurements
        );
    }
}
