use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    inference::{self, InferenceState},
    paths::CodeDwellerPaths,
    sessions::PersistedModelBinding,
    sidecar::LlamaSidecarState,
};
use chrono::{Duration as ChronoDuration, Local, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashSet,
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

const PULSE_SCHEMA_VERSION: u32 = 3;
const PULSE_MIN_INTERVAL_SECONDS: u64 = 30;
const PULSE_DEFAULT_FAILURE_THRESHOLD: u32 = 3;
const PULSE_DEFAULT_DEFER_RETRY_SECONDS: u64 = 60;
const PULSE_RUN_HISTORY_LIMIT: usize = 500;
const SCHEDULER_TICK_SECONDS: u64 = 15;

#[derive(Default)]
pub struct PulseState {
    lock: Mutex<()>,
    scheduler_started: AtomicBool,
    running: Mutex<HashSet<String>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PulseBehaviorId {
    AgentRunReview,
    LocalProjectStatusSummary,
    BrowserResearchPulse,
    CustomTask,
    SkillSandboxCleanup,
}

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

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PulseBehaviorDescriptor {
    pub id: PulseBehaviorId,
    pub title: String,
    pub description: String,
    pub default_interval_seconds: u64,
    pub available: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pulse {
    pub id: String,
    #[serde(default)]
    pub session_id: String,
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
    pub run_id: Option<String>,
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
    pub model_binding: Option<PersistedModelBinding>,
    pub permission_mode: Option<String>,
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
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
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

#[tauri::command]
pub fn pulse_snapshot(paths: State<'_, CodeDwellerPaths>, state: State<'_, PulseState>) -> CommandResult<PulseSnapshot> {
    let _guard = state.lock.lock().unwrap();
    Ok(PulseSnapshot {
        pulses: read_pulses(&paths)?.pulses,
        runs: list_runs_inner(&paths, Some(200))?,
        behaviors: behavior_descriptors(),
    })
}

#[tauri::command]
pub fn pulse_list_behaviors() -> Vec<PulseBehaviorDescriptor> { behavior_descriptors() }

#[tauri::command]
pub fn pulse_list(paths: State<'_, CodeDwellerPaths>, state: State<'_, PulseState>) -> CommandResult<Vec<Pulse>> {
    let _guard = state.lock.lock().unwrap();
    Ok(read_pulses(&paths)?.pulses)
}

#[tauri::command]
pub fn pulse_list_runs(paths: State<'_, CodeDwellerPaths>, state: State<'_, PulseState>, limit: Option<usize>) -> CommandResult<Vec<PulseRun>> {
    let _guard = state.lock.lock().unwrap();
    list_runs_inner(&paths, limit)
}

#[tauri::command]
pub fn pulse_create(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, PulseState>,
    autonomous: State<'_, crate::autonomous::AutonomousState>,
    input: PulseCreateInput,
) -> CommandResult<PulseMutationResult> {
    let _guard = state.lock.lock().unwrap();
    let Some(binding) = input.model_binding.clone().filter(valid_model_binding) else {
        return Ok(failed("model_required"));
    };
    let permission_mode = match creation_permission_mode(input.permission_mode.as_deref()) {
        Ok(mode) => mode.to_string(),
        Err(reason) => return Ok(failed(reason)),
    };
    if behavior_for(&input.behavior).is_none() {
        return Ok(failed("unknown_behavior"));
    }
    let mut store = read_pulses(&paths)?;
    store.pulse_seq = store.pulse_seq.saturating_add(1);
    let pulse_id = format!("pulse-{}-{}", Uuid::new_v4(), store.pulse_seq);
    let session_id = format!("sess-pulse-{}", Uuid::new_v4());
    let pulse = create_pulse_from_input(input, pulse_id.clone(), session_id.clone());
    crate::sessions::create_automation_session(
        paths.inner(),
        &session_id,
        &format!("Pulse: {}", pulse.title),
        &permission_mode,
        binding,
    )?;
    autonomous.seed_permission_mode(&session_id, &permission_mode);
    store.pulses.push(pulse.clone());
    if let Err(error) = write_pulses(&paths, &store) {
        let _ = crate::sessions::rollback_new_automation_session(paths.inner(), &session_id);
        return Err(error);
    }
    let _ = emit_scheduled(&app, &paths, &pulse);
    let _ = emit_pulse_event(&app, &paths, ExecutionEventType::PulseUpdated, json!({"pulseId": pulse_id, "sessionId": session_id}));
    Ok(PulseMutationResult { ok: true, pulse_id: Some(pulse_id), session_id: Some(session_id), run_id: None, reason: None })
}

#[tauri::command]
pub fn pulse_update(app: AppHandle, paths: State<'_, CodeDwellerPaths>, state: State<'_, PulseState>, pulse_id: String, patch: PulseUpdateInput) -> CommandResult<PulseMutationResult> {
    let _guard = state.lock.lock().unwrap();
    let mut store = read_pulses(&paths)?;
    let Some(pulse) = store.pulses.iter_mut().find(|pulse| pulse.id == pulse_id) else { return Ok(failed("not_found")); };
    apply_update(pulse, patch)?;
    let session_id = pulse.session_id.clone();
    write_pulses(&paths, &store)?;
    let _ = emit_pulse_event(&app, &paths, ExecutionEventType::PulseUpdated, json!({"pulseId": pulse_id}));
    Ok(PulseMutationResult { ok: true, pulse_id: Some(pulse_id), session_id: Some(session_id), run_id: None, reason: None })
}

#[tauri::command]
pub fn pulse_set_enabled(app: AppHandle, paths: State<'_, CodeDwellerPaths>, state: State<'_, PulseState>, pulse_id: String, enabled: bool) -> CommandResult<PulseMutationResult> {
    let _guard = state.lock.lock().unwrap();
    let mut store = read_pulses(&paths)?;
    let Some(pulse) = store.pulses.iter_mut().find(|pulse| pulse.id == pulse_id) else { return Ok(failed("not_found")); };
    pulse.enabled = enabled;
    pulse.updated_at = now();
    if enabled {
        pulse.paused_reason = None;
        pulse.consecutive_failures = 0;
        pulse.next_run_at = Some(compute_next_run_at(now_millis(), pulse.start_at_hour, pulse.start_at_minute, pulse.interval_seconds));
    } else {
        pulse.next_run_at = None;
    }
    let session_id = pulse.session_id.clone();
    write_pulses(&paths, &store)?;
    let _ = emit_pulse_event(&app, &paths, ExecutionEventType::PulseUpdated, json!({"pulseId": pulse_id, "enabled": enabled}));
    Ok(PulseMutationResult { ok: true, pulse_id: Some(pulse_id), session_id: Some(session_id), run_id: None, reason: None })
}

#[tauri::command]
pub fn pulse_delete(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, PulseState>,
    sidecar: State<'_, LlamaSidecarState>,
    inference_state: State<'_, InferenceState>,
    pulse_id: String,
) -> CommandResult<PulseMutationResult> {
    let _guard = state.lock.lock().unwrap();
    if state.running.lock().unwrap().contains(&pulse_id) {
        return Ok(failed("busy_running"));
    }
    let mut store = read_pulses(&paths)?;
    let Some(index) = store.pulses.iter().position(|pulse| pulse.id == pulse_id) else { return Ok(failed("not_found")); };
    let pulse = store.pulses[index].clone();
    if inference::active_inference_runs(inference_state.inner()).iter().any(|run| run.session_id.as_deref() == Some(&pulse.session_id)) {
        return Ok(failed("busy_running"));
    }
    store.pulses.remove(index);
    write_pulses(&paths, &store)?;
    if let Err(error) = crate::sessions::delete_owned_session(paths.inner(), sidecar.inner(), &pulse.session_id) {
        store.pulses.insert(index, pulse.clone());
        let _ = write_pulses(&paths, &store);
        return Err(error);
    }
    let _ = emit_pulse_event(&app, &paths, ExecutionEventType::PulseDeleted, json!({"pulseId": pulse_id, "sessionId": pulse.session_id}));
    Ok(PulseMutationResult { ok: true, pulse_id: Some(pulse_id), session_id: Some(pulse.session_id), run_id: None, reason: None })
}

#[tauri::command]
pub fn pulse_run_now(app: AppHandle, paths: State<'_, CodeDwellerPaths>, state: State<'_, PulseState>, pulse_id: String) -> CommandResult<PulseMutationResult> {
    let _guard = state.lock.lock().unwrap();
    run_one_pulse(&app, &paths, state.inner(), &pulse_id)
}

#[tauri::command]
pub fn pulse_run_due(app: AppHandle, paths: State<'_, CodeDwellerPaths>, state: State<'_, PulseState>) -> CommandResult<Option<String>> {
    let _guard = state.lock.lock().unwrap();
    run_due_inner(&app, &paths, state.inner())
}

pub(crate) fn start_scheduler(app: &AppHandle) {
    let state = app.state::<PulseState>();
    if state.scheduler_started.swap(true, Ordering::SeqCst) { return; }
    if let Some(paths) = app.try_state::<CodeDwellerPaths>() {
        let _ = reconcile_interrupted_runs(paths.inner());
    }
    let app = app.clone();
    thread::spawn(move || loop {
        thread::sleep(Duration::from_secs(SCHEDULER_TICK_SECONDS));
        let state = app.state::<PulseState>();
        let Ok(_guard) = state.lock.lock() else { continue; };
        let paths = app.state::<CodeDwellerPaths>();
        let _ = run_due_inner(&app, &paths, state.inner());
    });
}

fn reconcile_interrupted_runs(paths: &CodeDwellerPaths) -> CommandResult<()> {
    let mut store = read_runs(paths)?;
    let mut changed = false;
    for run in &mut store.runs {
        if run.finished_at.is_none() && matches!(run.status, PulseRunStatus::Queued | PulseRunStatus::Running) {
            run.status = PulseRunStatus::Cancelled;
            run.finished_at = Some(now());
            run.error = Some("Interrupted by application restart".to_string());
            changed = true;
        }
    }
    if changed { write_runs(paths, &store)?; }
    Ok(())
}

fn run_due_inner(app: &AppHandle, paths: &CodeDwellerPaths, state: &PulseState) -> CommandResult<Option<String>> {
    let store = read_pulses(paths)?;
    let Some(pulse) = pick_due_tick(&store.pulses) else { return Ok(None); };
    let id = pulse.id.clone();
    let _ = fire_tick(app, paths, state, pulse)?;
    Ok(Some(id))
}

fn run_one_pulse(app: &AppHandle, paths: &CodeDwellerPaths, state: &PulseState, pulse_id: &str) -> CommandResult<PulseMutationResult> {
    let store = read_pulses(paths)?;
    let Some(pulse) = store.pulses.into_iter().find(|pulse| pulse.id == pulse_id) else { return Ok(failed("not_found")); };
    if !pulse.enabled { return Ok(failed("disabled")); }
    fire_tick(app, paths, state, pulse)
}

fn fire_tick(app: &AppHandle, paths: &CodeDwellerPaths, state: &PulseState, pulse: Pulse) -> CommandResult<PulseMutationResult> {
    {
        let mut running = state.running.lock().unwrap();
        if !running.insert(pulse.id.clone()) {
            return Ok(failed("busy_running"));
        }
    }
    let tick_id = format!("pulse-tick-{}", Uuid::new_v4());
    let execution_id = format!("pulse-execution-{}", Uuid::new_v4());
    let run = PulseRun {
        id: format!("pulse-run-{}", Uuid::new_v4()),
        pulse_id: pulse.id.clone(),
        tick_id: tick_id.clone(),
        scheduled_at: pulse.next_run_at.clone().unwrap_or_else(now),
        started_at: Some(now()),
        finished_at: None,
        status: PulseRunStatus::Running,
        run_id: Some(execution_id.clone()),
        summary: None,
        error: None,
        defer_reason: None,
    };
    if let Err(error) = append_run(paths, run.clone()).and_then(|_| update_pulse_after_queue(paths, &pulse.id)) {
        state.running.lock().unwrap().remove(&pulse.id);
        return Err(error);
    }
    let _ = emit_pulse_event(app, paths, ExecutionEventType::PulseTickStarted, json!({"pulseId": pulse.id, "sessionId": pulse.session_id, "tickId": tick_id, "runId": execution_id}));
    let app_handle = app.clone();
    let pulse_id = pulse.id.clone();
    let session_id = pulse.session_id.clone();
    let payload = build_tick_payload(&pulse);
    let run_record_id = run.id.clone();
    let spawned_execution_id = execution_id.clone();
    tauri::async_runtime::spawn(async move {
        let result = crate::automation_turn::run_session_turn(&app_handle, &session_id, payload, Some(&spawned_execution_id)).await;
        let Some(paths) = app_handle.try_state::<CodeDwellerPaths>() else { return; };
        let Some(state) = app_handle.try_state::<PulseState>() else { return; };
        let _guard = state.lock.lock().unwrap();
        state.running.lock().unwrap().remove(&pulse_id);
        let _ = finish_run(&app_handle, paths.inner(), &pulse_id, &run_record_id, result);
    });
    Ok(PulseMutationResult { ok: true, pulse_id: Some(pulse.id), session_id: Some(pulse.session_id), run_id: Some(execution_id), reason: None })
}

/// One intentional payload-construction seam. Today it is just instructions;
/// future compact state and unread inbox content can be added here.
fn build_tick_payload(pulse: &Pulse) -> String {
    pulse.task_description.as_deref().map(str::trim).filter(|value| !value.is_empty()).map(str::to_string).unwrap_or_else(|| {
        behavior_for(&pulse.behavior).map(|behavior| behavior.description).unwrap_or_else(|| "Run the scheduled Pulse task.".to_string())
    })
}

fn finish_run(app: &AppHandle, paths: &CodeDwellerPaths, pulse_id: &str, run_record_id: &str, result: CommandResult<crate::automation_turn::AutomationTurnOutcome>) -> CommandResult<()> {
    let mut runs = read_runs(paths)?;
    let Some(run) = runs.runs.iter_mut().find(|run| run.id == run_record_id) else { return Ok(()); };
    run.finished_at = Some(now());
    let mut pulses = read_pulses(paths)?;
    let Some(pulse) = pulses.pulses.iter_mut().find(|pulse| pulse.id == pulse_id) else { return Ok(()); };
    match result {
        Ok(outcome) => {
            run.status = if pulse.require_user_review { PulseRunStatus::NeedsReview } else { PulseRunStatus::Completed };
            run.run_id = Some(outcome.request_id);
            run.summary = Some(outcome.summary);
            pulse.consecutive_failures = 0;
            let _ = emit_pulse_event(app, paths, ExecutionEventType::PulseRunCompleted, json!({"pulseId": pulse.id, "sessionId": pulse.session_id, "runId": run.id}));
        }
        Err(error) => {
            let (status, reason, blocked) = classify_execution_error(&error);
            run.status = status;
            if run.status == PulseRunStatus::Deferred { run.defer_reason = Some(reason.clone()); } else { run.error = Some(reason.clone()); }
            if blocked {
                pulse.enabled = false;
                pulse.next_run_at = None;
                pulse.paused_reason = Some(reason.clone());
            } else if run.status == PulseRunStatus::Deferred {
                pulse.next_run_at = Some((Local::now() + ChronoDuration::seconds(pulse.defer_retry_seconds as i64)).to_rfc3339());
            } else if run.status == PulseRunStatus::Cancelled {
                // Cancellation is terminal for this tick but is not an execution
                // failure and must not contribute to auto-pause thresholds.
            } else {
                pulse.consecutive_failures = pulse.consecutive_failures.saturating_add(1);
                if pulse.consecutive_failures >= pulse.failure_threshold {
                    pulse.enabled = false;
                    pulse.next_run_at = None;
                    pulse.paused_reason = Some(format!("Auto-paused after {} consecutive failures: {reason}", pulse.consecutive_failures));
                }
            }
            let event = if run.status == PulseRunStatus::Deferred { ExecutionEventType::PulseTickDeferred } else { ExecutionEventType::PulseRunFailed };
            let _ = emit_pulse_event(app, paths, event, json!({"pulseId": pulse.id, "sessionId": pulse.session_id, "runId": run.id, "reason": reason}));
        }
    }
    pulse.updated_at = now();
    write_runs(paths, &runs)?;
    write_pulses(paths, &pulses)
}

fn classify_execution_error(error: &CommandError) -> (PulseRunStatus, String, bool) {
    match error {
        CommandError::SessionRequestConflict(_) => (
            PulseRunStatus::Deferred,
            "Deferred — session busy".to_string(),
            false,
        ),
        CommandError::LocalModelCapacityExhausted(message) => {
            let reason = if message.contains("active claims") && !message.contains("across 0 active claims") {
                "Deferred — no compatible local slot"
            } else {
                "Deferred — insufficient VRAM"
            };
            (PulseRunStatus::Deferred, reason.to_string(), false)
        }
        CommandError::LocalModelStartResourceFailure(_) => (PulseRunStatus::Deferred, "Deferred — insufficient VRAM".to_string(), false),
        CommandError::ModelProviderDisconnected(_) | CommandError::ModelProfileFailed(_) => (PulseRunStatus::Failed, "Blocked — selected model unavailable".to_string(), true),
        CommandError::PermissionFailed(message) => (PulseRunStatus::Failed, format!("Blocked — permission failure: {message}"), true),
        CommandError::InferenceCallFailed(failure) if failure.code == crate::commands::InferenceFailureCode::UserCancelled => (PulseRunStatus::Cancelled, "Cancelled — scheduled turn stopped".to_string(), false),
        CommandError::InferenceCallFailed(failure) if matches!(failure.code, crate::commands::InferenceFailureCode::RouteUnavailable | crate::commands::InferenceFailureCode::LocalRuntimeUnavailable) => (PulseRunStatus::Failed, "Blocked — selected model unavailable".to_string(), true),
        other => (PulseRunStatus::Failed, format!("Pulse turn failed: {other:?}"), false),
    }
}

pub(crate) fn owned_session_ids(paths: &CodeDwellerPaths) -> CommandResult<HashSet<String>> {
    Ok(read_pulses(paths)?.pulses.into_iter().map(|pulse| pulse.session_id).filter(|id| !id.is_empty()).collect())
}

fn read_pulses(paths: &CodeDwellerPaths) -> CommandResult<PulseStoreFile> {
    let path = paths.pulse.join("pulses.json");
    if !path.exists() { return Ok(PulseStoreFile { schema_version: PULSE_SCHEMA_VERSION, ..PulseStoreFile::default() }); }
    let body = fs::read_to_string(&path).map_err(|error| CommandError::PulseFailed(format!("read {}: {error}", path.display())))?;
    let mut store: PulseStoreFile = serde_json::from_str(&body).map_err(|error| CommandError::PulseFailed(format!("parse {}: {error}", path.display())))?;
    if store.schema_version < PULSE_SCHEMA_VERSION {
        for pulse in &mut store.pulses {
            if pulse.session_id.trim().is_empty() { pulse.session_id = format!("sess-pulse-{}", pulse.id); }
            pulse.enabled = false;
            pulse.next_run_at = None;
            pulse.paused_reason.get_or_insert_with(|| "Blocked — select a model and permission mode by recreating this legacy Pulse".to_string());
        }
        store.schema_version = PULSE_SCHEMA_VERSION;
        write_pulses(paths, &store)?;
    }
    Ok(store)
}

fn write_pulses(paths: &CodeDwellerPaths, store: &PulseStoreFile) -> CommandResult<()> { atomic_write_json(paths, "pulses.json", store) }
fn read_runs(paths: &CodeDwellerPaths) -> CommandResult<PulseRunStoreFile> {
    let path = paths.pulse.join("runs.json");
    if !path.exists() { return Ok(PulseRunStoreFile::default()); }
    let body = fs::read_to_string(&path).map_err(|error| CommandError::PulseFailed(format!("read {}: {error}", path.display())))?;
    serde_json::from_str(&body).map_err(|error| CommandError::PulseFailed(format!("parse {}: {error}", path.display())))
}
fn write_runs(paths: &CodeDwellerPaths, store: &PulseRunStoreFile) -> CommandResult<()> { atomic_write_json(paths, "runs.json", store) }
fn list_runs_inner(paths: &CodeDwellerPaths, limit: Option<usize>) -> CommandResult<Vec<PulseRun>> {
    let mut runs = read_runs(paths)?.runs;
    runs.reverse();
    if let Some(limit) = limit { runs.truncate(limit); }
    Ok(runs)
}
fn append_run(paths: &CodeDwellerPaths, run: PulseRun) -> CommandResult<()> {
    let mut store = read_runs(paths)?;
    store.run_seq = store.run_seq.saturating_add(1);
    store.runs.push(run);
    if store.runs.len() > PULSE_RUN_HISTORY_LIMIT { store.runs = store.runs.split_off(store.runs.len() - PULSE_RUN_HISTORY_LIMIT); }
    write_runs(paths, &store)
}
fn atomic_write_json<T: Serialize>(paths: &CodeDwellerPaths, filename: &str, value: &T) -> CommandResult<()> {
    fs::create_dir_all(&paths.pulse).map_err(|error| CommandError::PulseFailed(format!("create pulse dir: {error}")))?;
    let target = paths.pulse.join(filename);
    let temp = paths.pulse.join(format!("{filename}.tmp-{}", Uuid::new_v4()));
    fs::write(&temp, serde_json::to_vec_pretty(value).map_err(|error| CommandError::PulseFailed(format!("serialize {}: {error}", target.display())))?).map_err(|error| CommandError::PulseFailed(format!("write {}: {error}", temp.display())))?;
    if target.exists() { fs::remove_file(&target).map_err(|error| CommandError::PulseFailed(format!("replace {}: {error}", target.display())))?; }
    fs::rename(&temp, &target).map_err(|error| CommandError::PulseFailed(format!("commit {}: {error}", target.display())))
}

fn valid_model_binding(binding: &PersistedModelBinding) -> bool {
    matches!(binding.kind.as_str(), "local" | "frontier" | "api_key" | "subscription")
        && !binding.model_id.trim().is_empty()
        && (binding.kind == "local" || !binding.provider_id.trim().is_empty())
}
fn creation_permission_mode(value: Option<&str>) -> Result<&str, &'static str> {
    match value {
        Some(mode @ ("autonomous" | "fafo")) => Ok(mode),
        Some("ask") => Err("ask_not_allowed"),
        _ => Err("permission_mode_required"),
    }
}

fn create_pulse_from_input(input: PulseCreateInput, id: String, session_id: String) -> Pulse {
    let interval_count = input.interval_count.max(1);
    let interval_seconds = interval_seconds_for(interval_count, &input.interval_unit);
    let enabled = input.enabled.unwrap_or(true);
    let created = now();
    Pulse {
        id, session_id,
        title: fallback_string(&input.title, "Pulse"),
        behavior: input.behavior,
        task_description: input.task_description.map(|value| value.trim().to_string()).filter(|value| !value.is_empty()),
        interval_seconds, interval_count, interval_unit: input.interval_unit,
        start_at_hour: input.start_at_hour.min(23), start_at_minute: input.start_at_minute.min(59),
        missed_run_behavior: input.missed_run_behavior, enabled,
        require_user_review: input.require_user_review.unwrap_or(false),
        notify_on_failure: input.notify_on_failure.unwrap_or(true),
        defer_when_busy: input.defer_when_busy.unwrap_or(true),
        defer_retry_seconds: input.defer_retry_seconds.unwrap_or(PULSE_DEFAULT_DEFER_RETRY_SECONDS).max(15),
        max_deferred_age_ms: None,
        failure_threshold: input.failure_threshold.unwrap_or(PULSE_DEFAULT_FAILURE_THRESHOLD).max(1),
        last_run_at: None,
        next_run_at: enabled.then(|| compute_next_run_at(now_millis(), input.start_at_hour, input.start_at_minute, interval_seconds)),
        consecutive_failures: 0, paused_reason: None, created_at: created.clone(), updated_at: created,
    }
}

fn apply_update(pulse: &mut Pulse, patch: PulseUpdateInput) -> CommandResult<()> {
    if let Some(behavior) = patch.behavior { if behavior_for(&behavior).is_none() { return Err(CommandError::PulseFailed("unknown behavior".to_string())); } pulse.behavior = behavior; }
    if let Some(title) = patch.title { pulse.title = fallback_string(&title, &pulse.title); }
    let mut schedule_dirty = false;
    if let Some(count) = patch.interval_count { pulse.interval_count = count.max(1); schedule_dirty = true; }
    if let Some(unit) = patch.interval_unit { pulse.interval_unit = unit; schedule_dirty = true; }
    if let Some(hour) = patch.start_at_hour { pulse.start_at_hour = hour.min(23); schedule_dirty = true; }
    if let Some(minute) = patch.start_at_minute { pulse.start_at_minute = minute.min(59); schedule_dirty = true; }
    if let Some(value) = patch.missed_run_behavior { pulse.missed_run_behavior = value; }
    if let Some(value) = patch.task_description { pulse.task_description = Some(value.trim().to_string()).filter(|value| !value.is_empty()); }
    if let Some(value) = patch.require_user_review { pulse.require_user_review = value; }
    if let Some(value) = patch.notify_on_failure { pulse.notify_on_failure = value; }
    if let Some(value) = patch.defer_when_busy { pulse.defer_when_busy = value; }
    if let Some(value) = patch.defer_retry_seconds { pulse.defer_retry_seconds = value.max(15); }
    if let Some(value) = patch.failure_threshold { pulse.failure_threshold = value.max(1); }
    if schedule_dirty {
        pulse.interval_seconds = interval_seconds_for(pulse.interval_count, &pulse.interval_unit);
        if pulse.enabled { pulse.next_run_at = Some(compute_next_run_at(now_millis(), pulse.start_at_hour, pulse.start_at_minute, pulse.interval_seconds)); }
    }
    pulse.updated_at = now();
    Ok(())
}

fn pick_due_tick(pulses: &[Pulse]) -> Option<Pulse> {
    let timestamp = now_millis();
    pulses.iter().find(|pulse| pulse.enabled && pulse.paused_reason.is_none() && pulse.next_run_at.as_deref().and_then(parse_millis).is_some_and(|due| due <= timestamp)).cloned()
}
fn update_pulse_after_queue(paths: &CodeDwellerPaths, pulse_id: &str) -> CommandResult<()> {
    let mut store = read_pulses(paths)?;
    if let Some(pulse) = store.pulses.iter_mut().find(|pulse| pulse.id == pulse_id) {
        pulse.last_run_at = Some(now());
        pulse.next_run_at = Some((Local::now() + ChronoDuration::seconds(pulse.interval_seconds as i64)).to_rfc3339());
        pulse.updated_at = now();
    }
    write_pulses(paths, &store)
}

fn behavior_descriptors() -> Vec<PulseBehaviorDescriptor> {
    vec![
        descriptor(PulseBehaviorId::CustomTask, "Custom task", "Run the configured scheduled task.", 3600),
        descriptor(PulseBehaviorId::AgentRunReview, "Agent run review", "Review delegated runs that need attention.", 21600),
        descriptor(PulseBehaviorId::LocalProjectStatusSummary, "Local project status summary", "Summarize project activity and blockers.", 86400),
        descriptor(PulseBehaviorId::BrowserResearchPulse, "Browser research pulse", "Perform the configured periodic web research.", 43200),
        descriptor(PulseBehaviorId::SkillSandboxCleanup, "Skill sandbox cleanup", "Review and prune expired sandbox skills using ordinary CAVEMAN tools.", 604800),
    ]
}
fn descriptor(id: PulseBehaviorId, title: &str, description: &str, default_interval_seconds: u64) -> PulseBehaviorDescriptor {
    PulseBehaviorDescriptor { id, title: title.to_string(), description: description.to_string(), default_interval_seconds, available: true }
}
fn behavior_for(id: &PulseBehaviorId) -> Option<PulseBehaviorDescriptor> { behavior_descriptors().into_iter().find(|behavior| &behavior.id == id) }
fn interval_seconds_for(count: u32, unit: &PulseIntervalUnit) -> u64 {
    ((count.max(1) as u64) * match unit { PulseIntervalUnit::Minutes => 60, PulseIntervalUnit::Hours => 3600, PulseIntervalUnit::Days => 86400 }).max(PULSE_MIN_INTERVAL_SECONDS)
}
fn compute_next_run_at(from_ms: i64, hour: u32, minute: u32, interval_seconds: u64) -> String {
    let from = Local.timestamp_millis_opt(from_ms).single().unwrap_or_else(Local::now);
    let anchor = Local.with_ymd_and_hms(chrono::Datelike::year(&from), chrono::Datelike::month(&from), chrono::Datelike::day(&from), hour.min(23), minute.min(59), 0).single().unwrap_or(from);
    let step = ChronoDuration::seconds(interval_seconds.max(PULSE_MIN_INTERVAL_SECONDS) as i64);
    let mut next = anchor;
    while next <= from { next += step; }
    next.to_rfc3339()
}
fn emit_scheduled(app: &AppHandle, paths: &CodeDwellerPaths, pulse: &Pulse) -> CommandResult<()> {
    if let Some(next) = &pulse.next_run_at { emit_pulse_event(app, paths, ExecutionEventType::PulseScheduled, json!({"pulseId": pulse.id, "sessionId": pulse.session_id, "nextRunAt": next}))?; }
    Ok(())
}
fn emit_pulse_event(app: &AppHandle, paths: &CodeDwellerPaths, event_type: ExecutionEventType, payload: serde_json::Value) -> CommandResult<()> {
    emit_execution_event(app, paths, &ExecutionEvent { event_type, payload })
}
fn failed(reason: &str) -> PulseMutationResult { PulseMutationResult { ok: false, pulse_id: None, session_id: None, run_id: None, reason: Some(reason.to_string()) } }
fn fallback_string(value: &str, fallback: &str) -> String { let value = value.trim(); if value.is_empty() { fallback.to_string() } else { value.to_string() } }
fn parse_millis(value: &str) -> Option<i64> { chrono::DateTime::parse_from_rfc3339(value).ok().map(|date| date.timestamp_millis()) }
fn now_millis() -> i64 { Local::now().timestamp_millis() }
fn now() -> String { Local::now().to_rfc3339() }

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn paths() -> (tempfile::TempDir, CodeDwellerPaths) {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::create_dir_all(&source).unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            PathBuf::from(source),
        );
        fs::create_dir_all(&paths.sessions).unwrap();
        fs::create_dir_all(&paths.pulse).unwrap();
        (temp, paths)
    }

    fn binding(kind: &str, provider: &str, model: &str) -> PersistedModelBinding {
        PersistedModelBinding {
            kind: kind.to_string(),
            provider_id: provider.to_string(),
            model_id: model.to_string(),
            context_max: 32768,
        }
    }

    #[test]
    fn creation_requires_model_and_rejects_ask() {
        assert!(!valid_model_binding(&binding("local", "local", "")));
        assert!(!valid_model_binding(&binding("subscription", "", "gpt-5")));
        assert!(valid_model_binding(&binding("local", "local", "qwen.gguf")));
        assert_eq!(creation_permission_mode(Some("ask")), Err("ask_not_allowed"));
        assert_eq!(creation_permission_mode(Some("autonomous")), Ok("autonomous"));
        assert_eq!(creation_permission_mode(Some("fafo")), Ok("fafo"));
    }

    #[test]
    fn dedicated_session_binding_and_permission_survive_reload() {
        let (_temp, paths) = paths();
        let selected = binding("subscription", "chatgpt", "gpt-5.6");
        crate::sessions::create_automation_session(
            &paths,
            "sess-pulse-home",
            "Pulse: Nightly",
            "fafo",
            selected.clone(),
        )
        .unwrap();
        assert_eq!(
            crate::sessions::stored_session_bindings(&paths, "sess-pulse-home").main_model,
            Some(selected)
        );
        assert_eq!(crate::sessions::session_permission_mode(&paths, "sess-pulse-home").unwrap(), "fafo");
        assert_eq!(crate::sessions::session_interaction_mode(&paths, "sess-pulse-home").unwrap(), "caveman");
    }

    #[test]
    fn pulse_ownership_is_explicit_and_stable_across_ticks() {
        let (_temp, paths) = paths();
        let timestamp = now();
        let pulse = Pulse {
            id: "pulse-one".to_string(),
            session_id: "sess-stable-home".to_string(),
            title: "Stable".to_string(),
            behavior: PulseBehaviorId::CustomTask,
            task_description: Some("check tests".to_string()),
            interval_seconds: 60,
            interval_count: 1,
            interval_unit: PulseIntervalUnit::Minutes,
            start_at_hour: 0,
            start_at_minute: 0,
            missed_run_behavior: PulseMissedRunBehavior::Skip,
            enabled: true,
            require_user_review: false,
            notify_on_failure: true,
            defer_when_busy: true,
            defer_retry_seconds: 60,
            max_deferred_age_ms: None,
            failure_threshold: 3,
            last_run_at: None,
            next_run_at: Some(timestamp.clone()),
            consecutive_failures: 0,
            paused_reason: None,
            created_at: timestamp.clone(),
            updated_at: timestamp,
        };
        write_pulses(&paths, &PulseStoreFile { schema_version: PULSE_SCHEMA_VERSION, pulse_seq: 1, pulses: vec![pulse] }).unwrap();
        assert_eq!(owned_session_ids(&paths).unwrap(), HashSet::from(["sess-stable-home".to_string()]));
        update_pulse_after_queue(&paths, "pulse-one").unwrap();
        assert_eq!(read_pulses(&paths).unwrap().pulses[0].session_id, "sess-stable-home");
    }

    #[test]
    fn later_session_model_and_permission_edits_drive_next_resolution() {
        let (_temp, paths) = paths();
        crate::sessions::create_automation_session(
            &paths,
            "sess-pulse-edited",
            "Pulse: edited",
            "autonomous",
            binding("frontier", "openai", "model-a"),
        )
        .unwrap();
        let sidecar = LlamaSidecarState::default();
        let inference = InferenceState::default();
        assert_eq!(
            crate::inference::automation_route_binding_for_test(&paths, &sidecar, &inference, "sess-pulse-edited").unwrap().model_id,
            "model-a"
        );
        crate::sessions::mutate_session_bindings(&paths, "sess-pulse-edited", |session| {
            session.set_model_binding(false, Some(binding("frontier", "openai", "model-b")));
        }).unwrap();
        crate::sessions::set_session_permission_mode(&paths, "sess-pulse-edited", "ask").unwrap();
        assert_eq!(
            crate::inference::automation_route_binding_for_test(&paths, &sidecar, &inference, "sess-pulse-edited").unwrap().model_id,
            "model-b"
        );
        assert_eq!(crate::sessions::session_permission_mode(&paths, "sess-pulse-edited").unwrap(), "ask");
    }

    #[test]
    fn session_busy_is_a_bounded_defer_reason() {
        let (status, reason, blocked) = classify_execution_error(
            &CommandError::SessionRequestConflict("session already has an active foreground request: sess-busy".to_string()),
        );
        assert_eq!(status, PulseRunStatus::Deferred);
        assert_eq!(reason, "Deferred — session busy");
        assert!(!blocked);
    }

    #[test]
    fn user_cancelled_inference_is_a_cancelled_pulse_run() {
        let failure = crate::commands::InferenceCallFailure::new(
            crate::commands::InferenceFailureCode::UserCancelled,
            None,
            None,
            "scheduled turn cancelled",
        );
        let (status, _reason, blocked) =
            classify_execution_error(&failure);
        assert_eq!(status, PulseRunStatus::Cancelled);
        assert!(!blocked);
    }

    #[test]
    fn restart_terminalizes_interrupted_tick_record() {
        let (_temp, paths) = paths();
        append_run(&paths, PulseRun {
            id: "run-interrupted".to_string(), pulse_id: "pulse-one".to_string(), tick_id: "tick-one".to_string(),
            scheduled_at: now(), started_at: Some(now()), finished_at: None, status: PulseRunStatus::Running,
            run_id: Some("request-one".to_string()), summary: None, error: None, defer_reason: None,
        }).unwrap();
        reconcile_interrupted_runs(&paths).unwrap();
        let run = read_runs(&paths).unwrap().runs.remove(0);
        assert_eq!(run.status, PulseRunStatus::Cancelled);
        assert!(run.finished_at.is_some());
        assert_eq!(run.error.as_deref(), Some("Interrupted by application restart"));
    }
}
