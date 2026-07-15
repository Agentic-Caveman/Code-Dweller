use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::ExecutionEventType,
    inference::{self, InferenceState},
    paths::CodeDwellerPaths,
    sidecar::LlamaSidecarState,
    task_board::{
        emit_board_updated, emit_task_event, held_binding, read_tasks, write_tasks,
        ActivationPolicy, TaskBoardState, TaskBoardTask, TaskIntakeStatus, TaskStatus,
    },
    task_executor::{self, TaskExecutorState},
};
use chrono::{Duration as ChronoDuration, Local, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    thread,
    time::Duration,
};
use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

const PULSE_SCHEMA_VERSION: u32 = 2;
const PULSE_MIN_INTERVAL_SECONDS: u64 = 30;
const PULSE_DEFAULT_FAILURE_THRESHOLD: u32 = 3;
const PULSE_DEFAULT_DEFER_RETRY_SECONDS: u64 = 60;
const PULSE_RUN_HISTORY_LIMIT: usize = 500;
const SCHEDULER_TICK_SECONDS: u64 = 15;

#[derive(Default)]
pub struct PulseState {
    lock: Mutex<()>,
    scheduler_started: AtomicBool,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PulseBehaviorId {
    TaskBoardCleanup,
    LocalProjectStatusSummary,
    BrowserResearchPulse,
    CustomTask,
    SkillSandboxCleanup,
}

/// Unpromoted sandbox skills older than this are pruned by the
/// `skill_sandbox_cleanup` native behavior. Promotion out of skills/sandbox/
/// is the only way a generated skill survives long-term.
const SANDBOX_SKILL_RETENTION_DAYS: u64 = 7;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PulseIntervalUnit {
    Minutes,
    Hours,
    Days,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PulseMissedRunBehavior {
    RunOnStartup,
    Skip,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PulseRunStatus {
    Queued,
    SkippedBusy,
    Deferred,
    Running,
    Completed,
    Failed,
    NeedsReview,
    Cancelled,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PulseBusyReason {
    ActiveInference,
    TaskBindingHeld,
    TaskExecutorRunning,
    NoModelLoaded,
    StaleDeferred,
}

impl PulseBusyReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::ActiveInference => "active_inference",
            Self::TaskBindingHeld => "task_binding_held",
            Self::TaskExecutorRunning => "task_executor_running",
            Self::NoModelLoaded => "no_model_loaded",
            Self::StaleDeferred => "stale_deferred",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PulseBehaviorDescriptor {
    pub id: PulseBehaviorId,
    pub title: String,
    pub description: String,
    pub default_interval_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_capability: Option<String>,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pulse {
    pub id: String,
    pub title: String,
    pub behavior: PulseBehaviorId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_description: Option<String>,
    pub interval_seconds: u64,
    pub interval_count: u32,
    pub interval_unit: PulseIntervalUnit,
    pub start_at_hour: u32,
    pub start_at_minute: u32,
    pub missed_run_behavior: PulseMissedRunBehavior,
    pub enabled: bool,
    pub require_user_review: bool,
    pub notify_on_failure: bool,
    pub defer_when_busy: bool,
    pub defer_retry_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_deferred_age_ms: Option<i64>,
    pub failure_threshold: u32,
    pub last_run_at: Option<String>,
    pub next_run_at: Option<String>,
    pub consecutive_failures: u32,
    pub paused_reason: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PulseRun {
    pub id: String,
    pub pulse_id: String,
    pub tick_id: String,
    pub scheduled_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub status: PulseRunStatus,
    pub task_id: Option<String>,
    pub summary: Option<String>,
    pub error: Option<String>,
    pub defer_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PulseCreateInput {
    pub title: String,
    pub behavior: PulseBehaviorId,
    pub interval_count: u32,
    pub interval_unit: PulseIntervalUnit,
    pub start_at_hour: u32,
    pub start_at_minute: u32,
    pub missed_run_behavior: PulseMissedRunBehavior,
    pub task_description: Option<String>,
    pub require_user_review: Option<bool>,
    pub notify_on_failure: Option<bool>,
    pub defer_when_busy: Option<bool>,
    pub defer_retry_seconds: Option<u64>,
    pub failure_threshold: Option<u32>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PulseUpdateInput {
    pub title: Option<String>,
    pub behavior: Option<PulseBehaviorId>,
    pub interval_count: Option<u32>,
    pub interval_unit: Option<PulseIntervalUnit>,
    pub start_at_hour: Option<u32>,
    pub start_at_minute: Option<u32>,
    pub missed_run_behavior: Option<PulseMissedRunBehavior>,
    pub task_description: Option<String>,
    pub require_user_review: Option<bool>,
    pub notify_on_failure: Option<bool>,
    pub defer_when_busy: Option<bool>,
    pub defer_retry_seconds: Option<u64>,
    pub failure_threshold: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PulseMutationResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pulse_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PulseSnapshot {
    pub pulses: Vec<Pulse>,
    pub runs: Vec<PulseRun>,
    pub behaviors: Vec<PulseBehaviorDescriptor>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct PulseStoreFile {
    schema_version: u32,
    pulse_seq: u64,
    pulses: Vec<Pulse>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct PulseRunStoreFile {
    run_seq: u64,
    runs: Vec<PulseRun>,
}

#[derive(Debug, Clone, Copy, Default)]
struct PulseGateOverride {
    model_loaded: Option<bool>,
    inference_busy: Option<bool>,
    binding_held: Option<bool>,
    active_task: Option<bool>,
}

#[tauri::command]
pub fn pulse_snapshot(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, PulseState>,
) -> CommandResult<PulseSnapshot> {
    let _guard = state.lock.lock().unwrap();
    Ok(PulseSnapshot {
        pulses: read_pulses(&paths)?.pulses,
        runs: list_runs_inner(&paths, Some(200))?,
        behaviors: behavior_descriptors(),
    })
}

#[tauri::command]
pub fn pulse_list_behaviors() -> Vec<PulseBehaviorDescriptor> {
    behavior_descriptors()
}

#[tauri::command]
pub fn pulse_list(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, PulseState>,
) -> CommandResult<Vec<Pulse>> {
    let _guard = state.lock.lock().unwrap();
    Ok(read_pulses(&paths)?.pulses)
}

#[tauri::command]
pub fn pulse_list_runs(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, PulseState>,
    limit: Option<usize>,
) -> CommandResult<Vec<PulseRun>> {
    let _guard = state.lock.lock().unwrap();
    list_runs_inner(&paths, limit)
}

#[tauri::command]
pub fn pulse_create(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, PulseState>,
    input: PulseCreateInput,
) -> CommandResult<PulseMutationResult> {
    let _guard = state.lock.lock().unwrap();
    let mut store = read_pulses(&paths)?;
    let Some(behavior) = behavior_for(&input.behavior) else {
        return Ok(failed("unknown_behavior"));
    };
    if !behavior.available {
        return Ok(failed(
            behavior
                .unavailable_reason
                .as_deref()
                .unwrap_or("behavior_unavailable"),
        ));
    }
    store.pulse_seq += 1;
    let pulse = create_pulse_from_input(input, behavior, store.pulse_seq);
    let pulse_id = pulse.id.clone();
    store.pulses.push(pulse.clone());
    write_pulses(&paths, &store)?;
    emit_scheduled(&app, &paths, &pulse)?;
    emit_task_event(
        &app,
        &paths,
        ExecutionEventType::PulseUpdated,
        json!({ "pulseId": pulse_id }),
    )?;
    Ok(PulseMutationResult {
        ok: true,
        pulse_id: Some(pulse_id),
        task_id: None,
        reason: None,
    })
}

#[tauri::command]
pub fn pulse_update(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, PulseState>,
    pulse_id: String,
    patch: PulseUpdateInput,
) -> CommandResult<PulseMutationResult> {
    let _guard = state.lock.lock().unwrap();
    let mut store = read_pulses(&paths)?;
    let Some(pulse) = store.pulses.iter_mut().find(|pulse| pulse.id == pulse_id) else {
        return Ok(failed("not_found"));
    };
    apply_update(pulse, patch)?;
    write_pulses(&paths, &store)?;
    emit_task_event(
        &app,
        &paths,
        ExecutionEventType::PulseUpdated,
        json!({ "pulseId": pulse_id }),
    )?;
    Ok(PulseMutationResult {
        ok: true,
        pulse_id: Some(pulse_id),
        task_id: None,
        reason: None,
    })
}

#[tauri::command]
pub fn pulse_set_enabled(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, PulseState>,
    pulse_id: String,
    enabled: bool,
) -> CommandResult<PulseMutationResult> {
    let _guard = state.lock.lock().unwrap();
    let mut store = read_pulses(&paths)?;
    let Some(pulse) = store.pulses.iter_mut().find(|pulse| pulse.id == pulse_id) else {
        return Ok(failed("not_found"));
    };
    pulse.enabled = enabled;
    pulse.updated_at = now();
    if enabled {
        pulse.paused_reason = None;
        pulse.consecutive_failures = 0;
        pulse.next_run_at = Some(compute_next_run_at(
            now_millis(),
            pulse.start_at_hour,
            pulse.start_at_minute,
            pulse.interval_seconds,
        ));
    } else {
        pulse.next_run_at = None;
    }
    write_pulses(&paths, &store)?;
    emit_task_event(
        &app,
        &paths,
        ExecutionEventType::PulseUpdated,
        json!({ "pulseId": pulse_id, "enabled": enabled }),
    )?;
    Ok(PulseMutationResult {
        ok: true,
        pulse_id: Some(pulse_id),
        task_id: None,
        reason: None,
    })
}

#[tauri::command]
pub fn pulse_delete(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, PulseState>,
    pulse_id: String,
) -> CommandResult<PulseMutationResult> {
    let _guard = state.lock.lock().unwrap();
    let mut store = read_pulses(&paths)?;
    let before = store.pulses.len();
    store.pulses.retain(|pulse| pulse.id != pulse_id);
    if store.pulses.len() == before {
        return Ok(failed("not_found"));
    }
    write_pulses(&paths, &store)?;
    emit_task_event(
        &app,
        &paths,
        ExecutionEventType::PulseDeleted,
        json!({ "pulseId": pulse_id }),
    )?;
    Ok(PulseMutationResult {
        ok: true,
        pulse_id: Some(pulse_id),
        task_id: None,
        reason: None,
    })
}

#[tauri::command]
pub fn pulse_run_now(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    pulse_state: State<'_, PulseState>,
    task_board_state: State<'_, TaskBoardState>,
    sidecar: State<'_, LlamaSidecarState>,
    inference_state: State<'_, InferenceState>,
    executor_state: State<'_, TaskExecutorState>,
    pulse_id: String,
) -> CommandResult<PulseMutationResult> {
    let _guard = pulse_state.lock.lock().unwrap();
    run_one_pulse(
        &app,
        &paths,
        task_board_state.inner(),
        sidecar.inner(),
        inference_state.inner(),
        executor_state.inner(),
        &pulse_id,
        PulseGateOverride::default(),
    )
}

#[tauri::command]
pub fn pulse_run_due(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    pulse_state: State<'_, PulseState>,
    task_board_state: State<'_, TaskBoardState>,
    sidecar: State<'_, LlamaSidecarState>,
    inference_state: State<'_, InferenceState>,
    executor_state: State<'_, TaskExecutorState>,
) -> CommandResult<Option<String>> {
    let _guard = pulse_state.lock.lock().unwrap();
    run_due_inner(
        &app,
        &paths,
        task_board_state.inner(),
        sidecar.inner(),
        inference_state.inner(),
        executor_state.inner(),
        PulseGateOverride::default(),
    )
}

pub(crate) fn start_scheduler(app: &AppHandle) {
    let pulse_state = app.state::<PulseState>();
    if pulse_state.scheduler_started.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    thread::spawn(move || loop {
        thread::sleep(Duration::from_secs(SCHEDULER_TICK_SECONDS));
        let pulse_state = app.state::<PulseState>();
        let Ok(_guard) = pulse_state.lock.lock() else {
            continue;
        };
        let paths = app.state::<CodeDwellerPaths>();
        let task_board_state = app.state::<TaskBoardState>();
        let sidecar = app.state::<LlamaSidecarState>();
        let inference_state = app.state::<InferenceState>();
        let executor_state = app.state::<TaskExecutorState>();
        let _ = run_due_inner(
            &app,
            &paths,
            task_board_state.inner(),
            sidecar.inner(),
            inference_state.inner(),
            executor_state.inner(),
            PulseGateOverride::default(),
        );
    });
}

fn run_due_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task_board_state: &TaskBoardState,
    sidecar: &LlamaSidecarState,
    inference_state: &InferenceState,
    executor_state: &TaskExecutorState,
    gate_override: PulseGateOverride,
) -> CommandResult<Option<String>> {
    let store = read_pulses(paths)?;
    let Some(pulse) = pick_due_tick(&store.pulses) else {
        return Ok(None);
    };
    let pulse_id = pulse.id.clone();
    let result = fire_tick(
        app,
        paths,
        task_board_state,
        sidecar,
        inference_state,
        executor_state,
        pulse,
        gate_override,
    )?;
    Ok(result.pulse_id.or(Some(pulse_id)))
}

fn run_one_pulse(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task_board_state: &TaskBoardState,
    sidecar: &LlamaSidecarState,
    inference_state: &InferenceState,
    executor_state: &TaskExecutorState,
    pulse_id: &str,
    gate_override: PulseGateOverride,
) -> CommandResult<PulseMutationResult> {
    run_one_pulse_with_override(
        app,
        paths,
        task_board_state,
        sidecar,
        inference_state,
        executor_state,
        pulse_id,
        gate_override,
    )
}

fn run_one_pulse_with_override(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task_board_state: &TaskBoardState,
    sidecar: &LlamaSidecarState,
    inference_state: &InferenceState,
    executor_state: &TaskExecutorState,
    pulse_id: &str,
    gate_override: PulseGateOverride,
) -> CommandResult<PulseMutationResult> {
    let store = read_pulses(paths)?;
    let Some(pulse) = store.pulses.into_iter().find(|pulse| pulse.id == pulse_id) else {
        return Ok(failed("not_found"));
    };
    if !pulse.enabled {
        return Ok(failed("disabled"));
    }
    fire_tick(
        app,
        paths,
        task_board_state,
        sidecar,
        inference_state,
        executor_state,
        pulse,
        gate_override,
    )
}

fn fire_tick(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task_board_state: &TaskBoardState,
    sidecar: &LlamaSidecarState,
    inference_state: &InferenceState,
    executor_state: &TaskExecutorState,
    pulse: Pulse,
    gate_override: PulseGateOverride,
) -> CommandResult<PulseMutationResult> {
    let tick_id = format!("pulse-tick-{}", Uuid::new_v4());
    let run_id = format!("pulse-run-{}", Uuid::new_v4());
    let scheduled_at = pulse.next_run_at.clone().unwrap_or_else(now);
    let mut run = PulseRun {
        id: run_id.clone(),
        pulse_id: pulse.id.clone(),
        tick_id: tick_id.clone(),
        scheduled_at,
        started_at: None,
        finished_at: None,
        status: PulseRunStatus::Queued,
        task_id: None,
        summary: None,
        error: None,
        defer_reason: None,
    };

    // Native behaviors run in-process: no model, no task-board task, and no
    // busy gate (they don't compete for inference).
    if pulse.behavior == PulseBehaviorId::SkillSandboxCleanup {
        run.status = PulseRunStatus::Running;
        run.started_at = Some(now());
        match prune_sandbox_skills(paths, SANDBOX_SKILL_RETENTION_DAYS * 24 * 60 * 60) {
            Ok(pruned) => {
                run.status = PulseRunStatus::Completed;
                run.summary = Some(if pruned.is_empty() {
                    "sandbox clean: nothing past retention".to_string()
                } else {
                    format!("pruned {}: {}", pruned.len(), pruned.join(", "))
                });
            }
            Err(error) => {
                run.status = PulseRunStatus::Failed;
                run.error = Some(error);
            }
        }
        run.finished_at = Some(now());
        let ok = run.status == PulseRunStatus::Completed;
        append_run(paths, run)?;
        update_pulse_after_queue(paths, &pulse.id)?;
        emit_task_event(
            app,
            paths,
            ExecutionEventType::PulseTickStarted,
            json!({ "pulseId": pulse.id, "tickId": tick_id, "runId": run_id, "native": true }),
        )?;
        return Ok(PulseMutationResult {
            ok,
            pulse_id: Some(pulse.id),
            task_id: None,
            reason: None,
        });
    }

    if let Some(reason) = check_busy(
        paths,
        task_board_state,
        sidecar,
        inference_state,
        executor_state,
        gate_override,
    )? {
        handle_busy(app, paths, &pulse, run, reason)?;
        return Ok(PulseMutationResult {
            ok: true,
            pulse_id: None,
            task_id: None,
            reason: Some(reason.as_str().to_string()),
        });
    }

    let task_id = queue_pulse_task(app, paths, &pulse, &tick_id)?;
    run.status = PulseRunStatus::Running;
    run.started_at = Some(now());
    run.task_id = Some(task_id.clone());
    append_run(paths, run)?;
    update_pulse_after_queue(paths, &pulse.id)?;

    emit_task_event(
        app,
        paths,
        ExecutionEventType::PulseTickStarted,
        json!({ "pulseId": pulse.id, "tickId": tick_id, "runId": run_id }),
    )?;
    emit_task_event(
        app,
        paths,
        ExecutionEventType::PulseTaskQueued,
        json!({ "pulseId": pulse.id, "tickId": tick_id, "runId": run_id, "taskId": task_id }),
    )?;
    Ok(PulseMutationResult {
        ok: true,
        pulse_id: Some(pulse.id),
        task_id: Some(task_id),
        reason: None,
    })
}

/// Delete skills/sandbox/*.md older than `retention_seconds` (by mtime).
/// Missing directory means nothing to prune. Returns the pruned file names.
fn prune_sandbox_skills(
    paths: &CodeDwellerPaths,
    retention_seconds: u64,
) -> Result<Vec<String>, String> {
    let dir = paths.skills.join("sandbox");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("read {}: {error}", dir.display())),
    };
    let cutoff = std::time::SystemTime::now()
        .checked_sub(Duration::from_secs(retention_seconds))
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    let mut pruned = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let is_md = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("md"));
        if !is_md {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        if modified < cutoff && fs::remove_file(&path).is_ok() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                pruned.push(name.to_string());
            }
        }
    }
    pruned.sort();
    Ok(pruned)
}

fn check_busy(
    paths: &CodeDwellerPaths,
    task_board_state: &TaskBoardState,
    sidecar: &LlamaSidecarState,
    inference_state: &InferenceState,
    executor_state: &TaskExecutorState,
    gate_override: PulseGateOverride,
) -> CommandResult<Option<PulseBusyReason>> {
    let loaded = gate_override
        .model_loaded
        .unwrap_or_else(|| inference::inference_status_snapshot(sidecar, inference_state).loaded);
    if !loaded {
        return Ok(Some(PulseBusyReason::NoModelLoaded));
    }
    if gate_override
        .inference_busy
        .unwrap_or_else(|| inference::inference_has_active_requests(inference_state))
    {
        return Ok(Some(PulseBusyReason::ActiveInference));
    }
    if gate_override
        .binding_held
        .unwrap_or_else(|| held_binding(task_board_state, "CAVEMAN").is_some())
    {
        return Ok(Some(PulseBusyReason::TaskBindingHeld));
    }
    if task_executor::task_executor_has_in_flight(executor_state) {
        return Ok(Some(PulseBusyReason::TaskExecutorRunning));
    }
    let has_active_task = gate_override.active_task.unwrap_or_else(|| {
        read_tasks(paths).unwrap_or_default().iter().any(|task| {
            matches!(task.status, TaskStatus::Active | TaskStatus::Delegated)
                && !is_probe_task(task)
        })
    });
    if has_active_task {
        return Ok(Some(PulseBusyReason::TaskExecutorRunning));
    }
    Ok(None)
}

fn handle_busy(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    pulse: &Pulse,
    mut run: PulseRun,
    reason: PulseBusyReason,
) -> CommandResult<()> {
    let scheduled_ms = parse_millis(&run.scheduled_at).unwrap_or_else(now_millis);
    let age_ms = now_millis() - scheduled_ms;
    let max_age = pulse
        .max_deferred_age_ms
        .unwrap_or_else(|| ((pulse.interval_seconds * 1000 * 4).max(4 * 60 * 60 * 1000)) as i64);
    if !pulse.defer_when_busy || age_ms > max_age {
        run.status = PulseRunStatus::SkippedBusy;
        run.finished_at = Some(now());
        run.defer_reason = Some(if age_ms > max_age {
            PulseBusyReason::StaleDeferred.as_str().to_string()
        } else {
            reason.as_str().to_string()
        });
        append_run(paths, run.clone())?;
        update_pulse_after_skip(paths, &pulse.id)?;
        emit_task_event(
            app,
            paths,
            ExecutionEventType::PulseTickSkipped,
            json!({ "pulseId": pulse.id, "tickId": run.tick_id, "runId": run.id, "reason": run.defer_reason }),
        )?;
        return Ok(());
    }

    run.status = PulseRunStatus::Deferred;
    run.finished_at = Some(now());
    run.defer_reason = Some(reason.as_str().to_string());
    let retry_at =
        (Local::now() + ChronoDuration::seconds(pulse.defer_retry_seconds as i64)).to_rfc3339();
    append_run(paths, run.clone())?;
    update_pulse_next_run(paths, &pulse.id, Some(retry_at.clone()))?;
    emit_task_event(
        app,
        paths,
        ExecutionEventType::PulseTickDeferred,
        json!({ "pulseId": pulse.id, "tickId": run.tick_id, "runId": run.id, "reason": reason.as_str(), "retryAt": retry_at }),
    )
}

fn queue_pulse_task(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    pulse: &Pulse,
    tick_id: &str,
) -> CommandResult<String> {
    let behavior = behavior_for(&pulse.behavior)
        .ok_or_else(|| CommandError::PulseFailed("unknown pulse behavior".to_string()))?;
    let task_id = format!("pulse-task-{}", Uuid::new_v4());
    let description = format!(
        "[Pulse] {}\n\n{}",
        pulse.title,
        build_task_description(pulse, &behavior)
    );
    let mut tasks = read_tasks(paths)?;
    tasks.push(TaskBoardTask {
        id: task_id.clone(),
        task_id: task_id.clone(),
        description,
        status: TaskStatus::Queued,
        created: now(),
        source: "pulse".to_string(),
        host_message_id: None,
        locked_at: None,
        assigned_agent: Some("CAVEMAN".to_string()),
        priority: Some("normal".to_string()),
        error: None,
        task_type: Some("pulse".to_string()),
        intake_status: Some(TaskIntakeStatus::NotRequired),
        activation_policy: Some(ActivationPolicy::ResumeWhenFree),
        completion_criteria: Some(
            "Complete this scheduled Pulse task through the normal executor and submit evidence for review."
                .to_string(),
        ),
        context_injections: vec![
            format!("Pulse ID: {}", pulse.id),
            format!("Pulse tick ID: {tick_id}"),
            "Pulse is scheduler-only; the task executor owns execution.".to_string(),
        ],
        has_unread_activity: None,
        agent_summary: None,
        reviewer_notes: None,
        rejection_history: Vec::new(),
        phase_registry: None,
        agentic: None,
        state_history: Vec::new(),
        waiting_for_prerequisite: None,
        last_evidence_fingerprint: None,
        blocker_type: None,
        review_retry: None,
    });
    write_tasks(paths, &tasks)?;
    emit_task_event(
        app,
        paths,
        ExecutionEventType::TaskQueued,
        json!({ "taskId": task_id, "source": "pulse", "pulseId": pulse.id, "tickId": tick_id }),
    )?;
    emit_board_updated(app, paths)?;
    Ok(task_id)
}

pub(crate) fn finalize_task_run(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task_id: &str,
) -> CommandResult<()> {
    finalize_task_run_with_emitter(paths, task_id, |event_type, payload| {
        emit_task_event(app, paths, event_type, payload)
    })
}

fn finalize_task_run_with_emitter<F>(
    paths: &CodeDwellerPaths,
    task_id: &str,
    mut emit: F,
) -> CommandResult<()>
where
    F: FnMut(ExecutionEventType, serde_json::Value) -> CommandResult<()>,
{
    let task = read_tasks(paths)?
        .into_iter()
        .find(|task| task.task_id == task_id);
    let Some(task) = task else {
        return Ok(());
    };
    let mut run_store = read_runs(paths)?;
    let Some(run) = run_store
        .runs
        .iter_mut()
        .rev()
        .find(|run| run.task_id.as_deref() == Some(task_id) && run.finished_at.is_none())
    else {
        return Ok(());
    };
    let mut pulse_store = read_pulses(paths)?;
    let Some(pulse) = pulse_store
        .pulses
        .iter_mut()
        .find(|pulse| pulse.id == run.pulse_id)
    else {
        return Ok(());
    };
    run.finished_at = Some(now());
    match task.status {
        TaskStatus::Completed => {
            run.status = if pulse.require_user_review {
                PulseRunStatus::NeedsReview
            } else {
                PulseRunStatus::Completed
            };
            run.summary = task.agent_summary.clone();
            pulse.consecutive_failures = 0;
            emit(
                ExecutionEventType::PulseRunCompleted,
                json!({ "pulseId": pulse.id, "runId": run.id, "taskId": task_id, "needsReview": pulse.require_user_review }),
            )?;
        }
        TaskStatus::PendingUserReview => {
            run.status = PulseRunStatus::NeedsReview;
            run.summary = task.agent_summary.clone();
            pulse.consecutive_failures = 0;
            emit(
                ExecutionEventType::PulseRunCompleted,
                json!({ "pulseId": pulse.id, "runId": run.id, "taskId": task_id, "needsReview": true }),
            )?;
        }
        TaskStatus::Cancelled => {
            run.status = PulseRunStatus::Cancelled;
        }
        TaskStatus::Failed | TaskStatus::FailedPendingReview => {
            run.status = PulseRunStatus::Failed;
            run.error = task
                .error
                .clone()
                .or_else(|| Some("Task failed.".to_string()));
            pulse.consecutive_failures += 1;
            emit(
                ExecutionEventType::PulseRunFailed,
                json!({ "pulseId": pulse.id, "runId": run.id, "taskId": task_id, "error": run.error, "consecutiveFailures": pulse.consecutive_failures }),
            )?;
            maybe_auto_pause(
                pulse,
                run.error.as_deref().unwrap_or("Task failed."),
                &mut emit,
            )?;
        }
        _ => return Ok(()),
    }
    write_runs(paths, &run_store)?;
    write_pulses(paths, &pulse_store)
}

fn maybe_auto_pause<F>(pulse: &mut Pulse, reason_hint: &str, emit: &mut F) -> CommandResult<()>
where
    F: FnMut(ExecutionEventType, serde_json::Value) -> CommandResult<()>,
{
    if pulse.consecutive_failures < pulse.failure_threshold {
        return Ok(());
    }
    pulse.enabled = false;
    pulse.next_run_at = None;
    pulse.paused_reason = Some(format!(
        "Auto-paused after {} consecutive failures: {reason_hint}",
        pulse.consecutive_failures
    ));
    emit(
        ExecutionEventType::PulsePaused,
        json!({ "pulseId": pulse.id, "reason": pulse.paused_reason, "consecutiveFailures": pulse.consecutive_failures }),
    )
}

fn read_pulses(paths: &CodeDwellerPaths) -> CommandResult<PulseStoreFile> {
    let path = paths.pulse.join("pulses.json");
    if !path.exists() {
        return Ok(PulseStoreFile {
            schema_version: PULSE_SCHEMA_VERSION,
            ..PulseStoreFile::default()
        });
    }
    let body = fs::read_to_string(&path)
        .map_err(|error| CommandError::PulseFailed(format!("read {}: {error}", path.display())))?;
    let mut store: PulseStoreFile = serde_json::from_str(&body)
        .map_err(|error| CommandError::PulseFailed(format!("parse {}: {error}", path.display())))?;
    if store.schema_version != PULSE_SCHEMA_VERSION {
        store = PulseStoreFile {
            schema_version: PULSE_SCHEMA_VERSION,
            ..PulseStoreFile::default()
        };
        write_pulses(paths, &store)?;
    }
    Ok(store)
}

fn write_pulses(paths: &CodeDwellerPaths, store: &PulseStoreFile) -> CommandResult<()> {
    atomic_write_json(paths, "pulses.json", store)
}

/// Task ids that still have an unfinished pulse run on record. Cheap read used
/// by the board-emit finalization sweep so pulse bookkeeping cannot depend on
/// which of the many finishing transition paths a task happened to take.
pub(crate) fn open_task_run_ids(paths: &CodeDwellerPaths) -> Vec<String> {
    let Ok(store) = read_runs(paths) else {
        return Vec::new();
    };
    store
        .runs
        .iter()
        .filter(|run| run.finished_at.is_none())
        .filter_map(|run| run.task_id.clone())
        .collect()
}

fn read_runs(paths: &CodeDwellerPaths) -> CommandResult<PulseRunStoreFile> {
    let path = paths.pulse.join("runs.json");
    if !path.exists() {
        return Ok(PulseRunStoreFile::default());
    }
    let body = fs::read_to_string(&path)
        .map_err(|error| CommandError::PulseFailed(format!("read {}: {error}", path.display())))?;
    serde_json::from_str(&body)
        .map_err(|error| CommandError::PulseFailed(format!("parse {}: {error}", path.display())))
}

fn write_runs(paths: &CodeDwellerPaths, store: &PulseRunStoreFile) -> CommandResult<()> {
    atomic_write_json(paths, "runs.json", store)
}

fn list_runs_inner(paths: &CodeDwellerPaths, limit: Option<usize>) -> CommandResult<Vec<PulseRun>> {
    let mut runs = read_runs(paths)?.runs;
    if runs.len() > PULSE_RUN_HISTORY_LIMIT {
        runs = runs.split_off(runs.len() - PULSE_RUN_HISTORY_LIMIT);
    }
    runs.reverse();
    if let Some(limit) = limit {
        runs.truncate(limit);
    }
    Ok(runs)
}

fn append_run(paths: &CodeDwellerPaths, run: PulseRun) -> CommandResult<()> {
    let mut store = read_runs(paths)?;
    store.run_seq += 1;
    store.runs.push(run);
    if store.runs.len() > PULSE_RUN_HISTORY_LIMIT {
        store.runs = store
            .runs
            .split_off(store.runs.len() - PULSE_RUN_HISTORY_LIMIT);
    }
    write_runs(paths, &store)
}

fn atomic_write_json<T: Serialize>(
    paths: &CodeDwellerPaths,
    filename: &str,
    value: &T,
) -> CommandResult<()> {
    fs::create_dir_all(&paths.pulse)
        .map_err(|error| CommandError::PulseFailed(format!("create pulse dir: {error}")))?;
    let target = paths.pulse.join(filename);
    let temp = paths
        .pulse
        .join(format!("{filename}.tmp-{}", Uuid::new_v4()));
    fs::write(
        &temp,
        serde_json::to_vec_pretty(value).map_err(|error| {
            CommandError::PulseFailed(format!("serialize {}: {error}", target.display()))
        })?,
    )
    .map_err(|error| CommandError::PulseFailed(format!("write {}: {error}", temp.display())))?;
    if target.exists() {
        fs::remove_file(&target).map_err(|error| {
            CommandError::PulseFailed(format!("replace {}: {error}", target.display()))
        })?;
    }
    fs::rename(&temp, &target)
        .map_err(|error| CommandError::PulseFailed(format!("commit {}: {error}", target.display())))
}

fn create_pulse_from_input(
    input: PulseCreateInput,
    behavior: PulseBehaviorDescriptor,
    sequence: u64,
) -> Pulse {
    let interval_count = input.interval_count.max(1);
    let interval_unit = input.interval_unit;
    let interval_seconds = interval_seconds_for(interval_count, &interval_unit);
    let start_at_hour = input.start_at_hour.min(23);
    let start_at_minute = input.start_at_minute.min(59);
    let enabled = input.enabled.unwrap_or(true);
    let created = now();
    Pulse {
        id: format!("pulse-{}-{sequence}", Uuid::new_v4()),
        title: fallback_string(&input.title, &behavior.title),
        behavior: input.behavior,
        task_description: input
            .task_description
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty()),
        interval_seconds,
        interval_count,
        interval_unit,
        start_at_hour,
        start_at_minute,
        missed_run_behavior: input.missed_run_behavior,
        enabled,
        require_user_review: input.require_user_review.unwrap_or(false),
        notify_on_failure: input.notify_on_failure.unwrap_or(true),
        defer_when_busy: input.defer_when_busy.unwrap_or(true),
        defer_retry_seconds: input
            .defer_retry_seconds
            .unwrap_or(PULSE_DEFAULT_DEFER_RETRY_SECONDS)
            .max(15),
        max_deferred_age_ms: None,
        failure_threshold: input
            .failure_threshold
            .unwrap_or(PULSE_DEFAULT_FAILURE_THRESHOLD)
            .max(1),
        last_run_at: None,
        next_run_at: enabled.then(|| {
            compute_next_run_at(
                now_millis(),
                start_at_hour,
                start_at_minute,
                interval_seconds,
            )
        }),
        consecutive_failures: 0,
        paused_reason: None,
        created_at: created.clone(),
        updated_at: created,
    }
}

fn apply_update(pulse: &mut Pulse, patch: PulseUpdateInput) -> CommandResult<()> {
    if let Some(behavior) = patch.behavior {
        let Some(descriptor) = behavior_for(&behavior) else {
            return Err(CommandError::PulseFailed("unknown behavior".to_string()));
        };
        if !descriptor.available {
            return Err(CommandError::PulseFailed(
                descriptor
                    .unavailable_reason
                    .unwrap_or_else(|| "behavior unavailable".to_string()),
            ));
        }
        pulse.behavior = behavior;
    }
    if let Some(title) = patch.title {
        pulse.title = fallback_string(&title, &pulse.title);
    }
    let mut schedule_dirty = false;
    if let Some(count) = patch.interval_count {
        pulse.interval_count = count.max(1);
        schedule_dirty = true;
    }
    if let Some(unit) = patch.interval_unit {
        pulse.interval_unit = unit;
        schedule_dirty = true;
    }
    if let Some(hour) = patch.start_at_hour {
        pulse.start_at_hour = hour.min(23);
        schedule_dirty = true;
    }
    if let Some(minute) = patch.start_at_minute {
        pulse.start_at_minute = minute.min(59);
        schedule_dirty = true;
    }
    if let Some(missed) = patch.missed_run_behavior {
        pulse.missed_run_behavior = missed;
    }
    if schedule_dirty {
        pulse.interval_seconds = interval_seconds_for(pulse.interval_count, &pulse.interval_unit);
        if pulse.enabled {
            pulse.next_run_at = Some(compute_next_run_at(
                now_millis(),
                pulse.start_at_hour,
                pulse.start_at_minute,
                pulse.interval_seconds,
            ));
        }
    }
    if let Some(description) = patch.task_description {
        let trimmed = description.trim().to_string();
        pulse.task_description = (!trimmed.is_empty()).then_some(trimmed);
    }
    if let Some(value) = patch.require_user_review {
        pulse.require_user_review = value;
    }
    if let Some(value) = patch.notify_on_failure {
        pulse.notify_on_failure = value;
    }
    if let Some(value) = patch.defer_when_busy {
        pulse.defer_when_busy = value;
    }
    if let Some(seconds) = patch.defer_retry_seconds {
        pulse.defer_retry_seconds = seconds.max(15);
    }
    if let Some(threshold) = patch.failure_threshold {
        pulse.failure_threshold = threshold.max(1);
    }
    pulse.updated_at = now();
    Ok(())
}

fn pick_due_tick(pulses: &[Pulse]) -> Option<Pulse> {
    let now = now_millis();
    pulses
        .iter()
        .find(|pulse| {
            pulse.enabled
                && pulse.paused_reason.is_none()
                && pulse
                    .next_run_at
                    .as_deref()
                    .and_then(parse_millis)
                    .is_some_and(|due| due <= now)
        })
        .cloned()
}

fn update_pulse_after_queue(paths: &CodeDwellerPaths, pulse_id: &str) -> CommandResult<()> {
    let mut store = read_pulses(paths)?;
    if let Some(pulse) = store.pulses.iter_mut().find(|pulse| pulse.id == pulse_id) {
        pulse.last_run_at = Some(now());
        pulse.next_run_at = Some(
            (Local::now() + ChronoDuration::seconds(pulse.interval_seconds as i64)).to_rfc3339(),
        );
        pulse.updated_at = now();
    }
    write_pulses(paths, &store)
}

fn update_pulse_after_skip(paths: &CodeDwellerPaths, pulse_id: &str) -> CommandResult<()> {
    let mut store = read_pulses(paths)?;
    if let Some(pulse) = store.pulses.iter_mut().find(|pulse| pulse.id == pulse_id) {
        pulse.last_run_at = Some(now());
        pulse.next_run_at = Some(compute_next_run_at(
            now_millis(),
            pulse.start_at_hour,
            pulse.start_at_minute,
            pulse.interval_seconds,
        ));
        pulse.updated_at = now();
    }
    write_pulses(paths, &store)
}

fn update_pulse_next_run(
    paths: &CodeDwellerPaths,
    pulse_id: &str,
    next_run_at: Option<String>,
) -> CommandResult<()> {
    let mut store = read_pulses(paths)?;
    if let Some(pulse) = store.pulses.iter_mut().find(|pulse| pulse.id == pulse_id) {
        pulse.next_run_at = next_run_at;
        pulse.updated_at = now();
    }
    write_pulses(paths, &store)
}

fn behavior_descriptors() -> Vec<PulseBehaviorDescriptor> {
    vec![
        PulseBehaviorDescriptor {
            id: PulseBehaviorId::TaskBoardCleanup,
            title: "Task board cleanup".to_string(),
            description: "Review archived tasks and surface stale or stuck ones for review."
                .to_string(),
            default_interval_seconds: 60 * 60 * 6,
            requires_capability: None,
            available: true,
            unavailable_reason: None,
        },
        PulseBehaviorDescriptor {
            id: PulseBehaviorId::LocalProjectStatusSummary,
            title: "Local project status summary".to_string(),
            description: "Summarize recent local project activity and outstanding work."
                .to_string(),
            default_interval_seconds: 60 * 60 * 24,
            requires_capability: None,
            available: true,
            unavailable_reason: None,
        },
        PulseBehaviorDescriptor {
            id: PulseBehaviorId::BrowserResearchPulse,
            title: "Browser research pulse".to_string(),
            description: "Periodic web research run.".to_string(),
            default_interval_seconds: 60 * 60 * 12,
            requires_capability: Some("browser_controller".to_string()),
            available: true,
            unavailable_reason: None,
        },
        PulseBehaviorDescriptor {
            id: PulseBehaviorId::CustomTask,
            title: "Custom task".to_string(),
            description: "Run a user-defined scheduled task.".to_string(),
            default_interval_seconds: 60 * 60,
            requires_capability: None,
            available: true,
            unavailable_reason: None,
        },
        PulseBehaviorDescriptor {
            id: PulseBehaviorId::SkillSandboxCleanup,
            title: "Skill sandbox cleanup".to_string(),
            description: format!(
                "Prune unpromoted sandbox skills older than {SANDBOX_SKILL_RETENTION_DAYS} days. Runs natively — no model required."
            ),
            default_interval_seconds: 60 * 60 * 24 * 7,
            requires_capability: None,
            available: true,
            unavailable_reason: None,
        },
    ]
}

fn behavior_for(id: &PulseBehaviorId) -> Option<PulseBehaviorDescriptor> {
    behavior_descriptors()
        .into_iter()
        .find(|behavior| &behavior.id == id)
}

fn build_task_description(pulse: &Pulse, behavior: &PulseBehaviorDescriptor) -> String {
    if let Some(description) = pulse
        .task_description
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return description.to_string();
    }
    match behavior.id {
        PulseBehaviorId::TaskBoardCleanup => "Review the task board archive. Identify completed, failed, cancelled, active, or queued tasks that deserve attention. Report findings concisely.".to_string(),
        PulseBehaviorId::LocalProjectStatusSummary => "Produce a short status summary of the active project: recent task activity, outstanding follow-ups, and anything blocking progress. Keep it under 200 words.".to_string(),
        PulseBehaviorId::BrowserResearchPulse => "Scheduled browser research task. Delegate current research to a browser-designated sub-agent and record sourced findings.".to_string(),
        PulseBehaviorId::CustomTask => "Pulse: custom task. No description was provided; ask for clarification in the task review.".to_string(),
        // Native behavior; never reaches the task board. Present only to keep
        // this match exhaustive.
        PulseBehaviorId::SkillSandboxCleanup => "Prune unpromoted sandbox skills past retention.".to_string(),
    }
}

fn interval_seconds_for(count: u32, unit: &PulseIntervalUnit) -> u64 {
    let multiplier = match unit {
        PulseIntervalUnit::Minutes => 60,
        PulseIntervalUnit::Hours => 3600,
        PulseIntervalUnit::Days => 86_400,
    };
    ((count.max(1) as u64) * multiplier).max(PULSE_MIN_INTERVAL_SECONDS)
}

fn compute_next_run_at(
    from_ms: i64,
    start_at_hour: u32,
    start_at_minute: u32,
    interval_seconds: u64,
) -> String {
    let from = Local
        .timestamp_millis_opt(from_ms)
        .single()
        .unwrap_or_else(Local::now);
    let anchor = Local
        .with_ymd_and_hms(
            from.year(),
            from.month(),
            from.day(),
            start_at_hour.min(23),
            start_at_minute.min(59),
            0,
        )
        .single()
        .unwrap_or(from);
    let step = ChronoDuration::seconds(interval_seconds.max(PULSE_MIN_INTERVAL_SECONDS) as i64);
    let mut next = anchor;
    while next <= from {
        next = next + step;
    }
    next.to_rfc3339()
}

fn emit_scheduled(app: &AppHandle, paths: &CodeDwellerPaths, pulse: &Pulse) -> CommandResult<()> {
    if let Some(next_run_at) = &pulse.next_run_at {
        emit_task_event(
            app,
            paths,
            ExecutionEventType::PulseScheduled,
            json!({ "pulseId": pulse.id, "nextRunAt": next_run_at }),
        )?;
    }
    Ok(())
}

fn failed(reason: &str) -> PulseMutationResult {
    PulseMutationResult {
        ok: false,
        pulse_id: None,
        task_id: None,
        reason: Some(reason.to_string()),
    }
}

fn fallback_string(value: &str, fallback: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn parse_millis(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|date| date.timestamp_millis())
}

fn now_millis() -> i64 {
    Local::now().timestamp_millis()
}

fn now() -> String {
    Local::now().to_rfc3339()
}

fn is_probe_task(task: &TaskBoardTask) -> bool {
    task.task_id.starts_with("t12-probe-")
        || task.task_id.starts_with("t12b-probe-")
        || task.task_id.starts_with("t20b-probe-")
}

trait LocalDateParts {
    fn year(&self) -> i32;
    fn month(&self) -> u32;
    fn day(&self) -> u32;
}

impl<Tz: chrono::TimeZone> LocalDateParts for chrono::DateTime<Tz> {
    fn year(&self) -> i32 {
        chrono::Datelike::year(self)
    }

    fn month(&self) -> u32 {
        chrono::Datelike::month(self)
    }

    fn day(&self) -> u32 {
        chrono::Datelike::day(self)
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use crate::task_board::{write_tasks, TaskBoardTask, TaskIntakeStatus};
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU32, Ordering},
    };

    fn temp_paths() -> (PathBuf, CodeDwellerPaths) {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let unique = format!(
            "cd-pulse-lifecycle-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let base = std::env::temp_dir().join(unique);
        let data_root = base.join("data");
        let source_root = base.join("src");
        let paths = CodeDwellerPaths::from_roots(data_root, "test".to_string(), source_root);
        fs::create_dir_all(&paths.tasks).unwrap();
        fs::create_dir_all(&paths.pulse).unwrap();
        (base, paths)
    }

    fn finalize_without_tauri(paths: &CodeDwellerPaths, task_id: &str) -> CommandResult<()> {
        finalize_task_run_with_emitter(paths, task_id, |_event_type, _payload| Ok(()))
    }

    fn pulse(consecutive_failures: u32) -> Pulse {
        Pulse {
            id: "pulse-1".to_string(),
            title: "Pulse One".to_string(),
            behavior: PulseBehaviorId::CustomTask,
            task_description: Some("Do pulse work".to_string()),
            interval_seconds: 60,
            interval_count: 1,
            interval_unit: PulseIntervalUnit::Minutes,
            start_at_hour: 0,
            start_at_minute: 0,
            missed_run_behavior: PulseMissedRunBehavior::Skip,
            enabled: true,
            require_user_review: false,
            notify_on_failure: false,
            defer_when_busy: true,
            defer_retry_seconds: PULSE_DEFAULT_DEFER_RETRY_SECONDS,
            max_deferred_age_ms: None,
            failure_threshold: 99,
            last_run_at: None,
            next_run_at: None,
            consecutive_failures,
            paused_reason: None,
            created_at: now(),
            updated_at: now(),
        }
    }

    fn task(
        task_id: &str,
        source: &str,
        task_type: Option<&str>,
        status: TaskStatus,
    ) -> TaskBoardTask {
        TaskBoardTask {
            id: task_id.to_string(),
            task_id: task_id.to_string(),
            description: "task".to_string(),
            status,
            created: now(),
            source: source.to_string(),
            host_message_id: None,
            locked_at: None,
            assigned_agent: None,
            priority: None,
            error: Some("boom".to_string()),
            task_type: task_type.map(str::to_string),
            intake_status: Some(TaskIntakeStatus::NotRequired),
            activation_policy: None,
            completion_criteria: None,
            context_injections: Vec::new(),
            has_unread_activity: None,
            agent_summary: Some("done".to_string()),
            reviewer_notes: None,
            rejection_history: Vec::new(),
            phase_registry: None,
            agentic: None,
            state_history: Vec::new(),
            waiting_for_prerequisite: None,
            last_evidence_fingerprint: None,
            blocker_type: None,
            review_retry: None,
        }
    }

    fn running_run(task_id: &str) -> PulseRun {
        PulseRun {
            id: "run-1".to_string(),
            pulse_id: "pulse-1".to_string(),
            tick_id: "tick-1".to_string(),
            scheduled_at: now(),
            started_at: Some(now()),
            finished_at: None,
            status: PulseRunStatus::Running,
            task_id: Some(task_id.to_string()),
            summary: None,
            error: None,
            defer_reason: None,
        }
    }

    fn seed(paths: &CodeDwellerPaths, task: TaskBoardTask, pulse: Pulse, run: PulseRun) {
        write_tasks(paths, &[task]).unwrap();
        write_pulses(
            paths,
            &PulseStoreFile {
                schema_version: PULSE_SCHEMA_VERSION,
                pulse_seq: 1,
                pulses: vec![pulse],
            },
        )
        .unwrap();
        write_runs(
            paths,
            &PulseRunStoreFile {
                run_seq: 1,
                runs: vec![run],
            },
        )
        .unwrap();
    }

    #[test]
    fn pulse_origin_completed_task_finalizes_unfinished_run() {
        let (base, paths) = temp_paths();
        seed(
            &paths,
            task("task-1", "pulse", Some("pulse"), TaskStatus::Completed),
            pulse(2),
            running_run("task-1"),
        );
        finalize_without_tauri(&paths, "task-1").unwrap();
        let runs = read_runs(&paths).unwrap();
        assert_eq!(runs.runs[0].status, PulseRunStatus::Completed);
        assert!(runs.runs[0].finished_at.is_some());
        assert_eq!(runs.runs[0].summary.as_deref(), Some("done"));
        assert_eq!(
            read_pulses(&paths).unwrap().pulses[0].consecutive_failures,
            0
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn pulse_origin_failed_task_finalizes_run_and_increments_failures_once() {
        let (base, paths) = temp_paths();
        seed(
            &paths,
            task("task-1", "pulse", Some("pulse"), TaskStatus::Failed),
            pulse(2),
            running_run("task-1"),
        );
        finalize_without_tauri(&paths, "task-1").unwrap();
        finalize_without_tauri(&paths, "task-1").unwrap();
        let runs = read_runs(&paths).unwrap();
        assert_eq!(runs.runs[0].status, PulseRunStatus::Failed);
        assert_eq!(runs.runs[0].error.as_deref(), Some("boom"));
        assert!(runs.runs[0].finished_at.is_some());
        assert_eq!(
            read_pulses(&paths).unwrap().pulses[0].consecutive_failures,
            3
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn pulse_origin_cancelled_task_finalizes_run_as_cancelled() {
        let (base, paths) = temp_paths();
        seed(
            &paths,
            task("task-1", "pulse", Some("pulse"), TaskStatus::Cancelled),
            pulse(0),
            running_run("task-1"),
        );
        finalize_without_tauri(&paths, "task-1").unwrap();
        let runs = read_runs(&paths).unwrap();
        assert_eq!(runs.runs[0].status, PulseRunStatus::Cancelled);
        assert!(runs.runs[0].finished_at.is_some());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn pulse_origin_pending_user_review_task_finalizes_run_as_needs_review() {
        let (base, paths) = temp_paths();
        seed(
            &paths,
            task(
                "task-1",
                "pulse",
                Some("pulse"),
                TaskStatus::PendingUserReview,
            ),
            pulse(1),
            running_run("task-1"),
        );
        finalize_without_tauri(&paths, "task-1").unwrap();
        assert_eq!(
            read_runs(&paths).unwrap().runs[0].status,
            PulseRunStatus::NeedsReview
        );
        assert_eq!(
            read_pulses(&paths).unwrap().pulses[0].consecutive_failures,
            0
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn non_pulse_task_completion_does_not_mutate_pulse_run_history_when_guarded() {
        let (base, paths) = temp_paths();
        let non_pulse = task("task-1", "user", None, TaskStatus::Completed);
        seed(&paths, non_pulse.clone(), pulse(2), running_run("task-1"));
        assert!(!crate::task_board::should_finalize_pulse_task_run_for_test(
            &non_pulse
        ));
        assert_eq!(
            read_runs(&paths).unwrap().runs[0].status,
            PulseRunStatus::Running
        );
        assert!(read_runs(&paths).unwrap().runs[0].finished_at.is_none());
        assert_eq!(
            read_pulses(&paths).unwrap().pulses[0].consecutive_failures,
            2
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn sandbox_cleanup_prunes_only_stale_markdown() {
        let (base, paths) = temp_paths();
        let sandbox = paths.skills.join("sandbox");
        fs::create_dir_all(&sandbox).unwrap();
        fs::write(sandbox.join("stale.md"), "# Skill: Stale").unwrap();
        fs::write(sandbox.join("notes.txt"), "not a skill").unwrap();

        // Long retention keeps everything.
        assert!(prune_sandbox_skills(&paths, 24 * 60 * 60)
            .unwrap()
            .is_empty());
        assert!(sandbox.join("stale.md").exists());

        // Zero retention prunes the markdown but never touches non-md files.
        let pruned = prune_sandbox_skills(&paths, 0).unwrap();
        assert_eq!(pruned, vec!["stale.md".to_string()]);
        assert!(!sandbox.join("stale.md").exists());
        assert!(sandbox.join("notes.txt").exists());

        // Missing directory is not an error.
        fs::remove_dir_all(&sandbox).unwrap();
        assert!(prune_sandbox_skills(&paths, 0).unwrap().is_empty());
        let _ = fs::remove_dir_all(base);
    }
}
