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
    collections::{HashMap, HashSet},
    fs,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    thread,
    time::Duration,
};
use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

const PULSE_SCHEMA_VERSION: u32 = 5;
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

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum PulseModelRole {
    Both,
    Caveman,
    Subagent,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PulseModelRoute {
    pub model_binding: PersistedModelBinding,
    pub role: PulseModelRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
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
    /// Stable, never-reused configured Pulse identity. Ticks do not allocate it.
    #[serde(default)]
    pub ordinal: u64,
    #[serde(default)]
    pub session_id: String,
    /// Ordered per-Pulse choices. Empty on legacy Pulses that use the durable
    /// session binding until the owner edits their model choices.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_routing: Vec<PulseModelRoute>,
    #[serde(default = "default_pulse_interaction_mode")]
    pub interaction_mode: String,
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
    /// First-ranked Caveman-eligible model for this particular scheduled tick.
    /// Stored with the run so later Pulse edits cannot rewrite its provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_model_id: Option<String>,
    /// Model that produced the successful final result (absent on failure).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_model_id: Option<String>,
    /// Stable failure classification and optional HTTP status, kept without
    /// the provider response body for per-session Pulse failure history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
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
    pub model_routing: Option<Vec<PulseModelRoute>>,
    #[serde(default)]
    pub interaction_mode: Option<String>,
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
    pub model_routing: Option<Vec<PulseModelRoute>>,
    #[serde(default)]
    pub interaction_mode: Option<String>,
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
    #[serde(default)]
    ordinal_high_water: u64,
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
        pulses: pulses_for_editor(&paths)?,
        runs: list_runs_inner(&paths, Some(200))?,
        behaviors: behavior_descriptors(),
    })
}

#[tauri::command]
pub fn pulse_list_behaviors() -> Vec<PulseBehaviorDescriptor> { behavior_descriptors() }

#[tauri::command]
pub fn pulse_list(paths: State<'_, CodeDwellerPaths>, state: State<'_, PulseState>) -> CommandResult<Vec<Pulse>> {
    let _guard = state.lock.lock().unwrap();
    pulses_for_editor(&paths)
}

/// Legacy Pulses store their chosen models only in the owned session. Surface
/// that current binding in editor snapshots without silently migrating the
/// authoritative schedule or changing routing on disk. The first explicit
/// editor Save promotes this projection into the ranked Pulse configuration.
fn pulses_for_editor(paths: &CodeDwellerPaths) -> CommandResult<Vec<Pulse>> {
    let mut pulses = read_pulses(paths)?.pulses;
    for pulse in &mut pulses {
        if !pulse.model_routing.is_empty() { continue; }
        let bindings = crate::sessions::stored_session_bindings(paths, &pulse.session_id);
        let Some(main) = bindings.main_model else { continue; };
        match bindings.subagent_model {
            Some(sub) if !same_model_identity(&main, &sub) => {
                pulse.model_routing.push(PulseModelRoute {
                    model_binding: main,
                    role: PulseModelRole::Caveman,
                    reasoning_effort: bindings.caveman_reasoning_effort,
                });
                pulse.model_routing.push(PulseModelRoute {
                    model_binding: sub,
                    role: PulseModelRole::Subagent,
                    reasoning_effort: bindings.subagent_reasoning_effort,
                });
            }
            _ => pulse.model_routing.push(PulseModelRoute {
                model_binding: main,
                role: PulseModelRole::Both,
                reasoning_effort: bindings.caveman_reasoning_effort,
            }),
        }
    }
    Ok(pulses)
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
    let routing = input.model_routing.as_deref().unwrap_or(&[]);
    if input.model_routing.is_some() && validate_model_routing(routing).is_err() {
        return Ok(failed("invalid_model_routing"));
    }
    if let Err(error) = validate_prepicked_local_routes(paths.inner(), routing) {
        return Ok(failed(&error));
    }
    if input.interaction_mode.as_deref().is_some_and(|mode| !valid_pulse_interaction_mode(mode)) {
        return Ok(failed("invalid_interaction_mode"));
    }
    let Some(binding) = first_caveman_route(routing)
        .map(|route| route.model_binding.clone())
        .or_else(|| input.model_binding.clone().filter(valid_model_binding)) else {
        return Ok(failed("model_required"));
    };
    if let Err(error) = validate_prepicked_local_binding(paths.inner(), &binding) {
        return Ok(failed(&error));
    }
    let permission_mode = match creation_permission_mode(input.permission_mode.as_deref()) {
        Ok(mode) => mode.to_string(),
        Err(reason) => return Ok(failed(reason)),
    };
    if behavior_for(&input.behavior).is_none() {
        return Ok(failed("unknown_behavior"));
    }
    let mut store = read_pulses(&paths)?;
    store.pulse_seq = store.pulse_seq.saturating_add(1);
    store.ordinal_high_water = store.ordinal_high_water.saturating_add(1);
    let pulse_id = format!("pulse-{}-{}", Uuid::new_v4(), store.pulse_seq);
    let session_id = format!("sess-pulse-{}", Uuid::new_v4());
    let mut pulse = create_pulse_from_input(input, pulse_id.clone(), session_id.clone());
    pulse.ordinal = store.ordinal_high_water;
    crate::sessions::create_automation_session(
        paths.inner(),
        &session_id,
        &format!("Pulse {}: {}", pulse.ordinal, pulse.title),
        &permission_mode,
        binding,
    )?;
    if let Err(error) = crate::sessions::set_automation_interaction_mode(
        paths.inner(), &session_id, &pulse.interaction_mode,
    ) {
        let _ = crate::sessions::rollback_new_automation_session(paths.inner(), &session_id);
        return Err(error);
    }
    if !pulse.model_routing.is_empty() {
        if let Err(error) = configure_session_route(paths.inner(), &session_id, &pulse.model_routing, 0) {
            let _ = crate::sessions::rollback_new_automation_session(paths.inner(), &session_id);
            return Err(error);
        }
    }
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
    if let Some(routes) = patch.model_routing.as_deref() {
        if let Err(error) = validate_prepicked_local_routes(paths.inner(), routes) {
            return Ok(failed(&error));
        }
    }
    let mut store = read_pulses(&paths)?;
    let previous_store = store.clone();
    let routing_changed = patch.model_routing.is_some();
    let idle = !state.running.lock().unwrap().contains(&pulse_id);
    let Some(pulse) = store.pulses.iter_mut().find(|pulse| pulse.id == pulse_id) else { return Ok(failed("not_found")); };
    apply_update(pulse, patch)?;
    let session_id = pulse.session_id.clone();
    let previous_mode = crate::sessions::session_interaction_mode(paths.inner(), &session_id)?;
    let next_mode = pulse.interaction_mode.clone();
    let updated_routing = pulse.model_routing.clone();
    crate::sessions::set_automation_interaction_mode(paths.inner(), &session_id, &next_mode)?;
    if let Err(error) = write_pulses(&paths, &store) {
        let _ = crate::sessions::set_automation_interaction_mode(paths.inner(), &session_id, &previous_mode);
        return Err(error);
    }
    // An idle Pulse's model bar must reflect a saved MAIN/SUB routing edit.
    // A running tick owns its bindings until completion; never clobber it.
    if routing_changed && idle && !updated_routing.is_empty() {
        if let Err(error) = configure_session_route(paths.inner(), &session_id, &updated_routing, 0) {
            let _ = write_pulses(&paths, &previous_store);
            let _ = crate::sessions::set_automation_interaction_mode(paths.inner(), &session_id, &previous_mode);
            pulse_tick_sub_ranks().lock().unwrap().remove(&session_id);
            return Err(error);
        }
    }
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
    pulse_tick_sub_ranks().lock().unwrap().remove(&pulse.session_id);
    #[cfg(windows)]
    if let Err(error) = crate::browser_pane::close_owner_pane(&app, &pulse.session_id) {
        eprintln!("[Pulse] close deleted owner's browser failed: {error}");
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
        initial_model_id: first_caveman_route(&pulse.model_routing)
            .map(|entry| entry.model_binding.model_id.clone())
            .or_else(|| crate::sessions::stored_session_bindings(paths, &pulse.session_id)
                .main_model.map(|binding| binding.model_id)),
        completed_model_id: None,
        failure_code: None,
        http_status: None,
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
    let tick_pulse = pulse.clone();
    tauri::async_runtime::spawn(async move {
        let (result, routes_exhausted) = run_tick_with_routing(
            &app_handle, &tick_pulse, &session_id, &spawned_execution_id, payload,
        ).await;
        let Some(paths) = app_handle.try_state::<CodeDwellerPaths>() else { return; };
        let Some(state) = app_handle.try_state::<PulseState>() else { return; };
        let _guard = state.lock.lock().unwrap();
        state.running.lock().unwrap().remove(&pulse_id);
        let _ = finish_run(&app_handle, paths.inner(), &pulse_id, &run_record_id, result, routes_exhausted);
        pulse_tick_sub_ranks().lock().unwrap().remove(&session_id);
    });
    Ok(PulseMutationResult { ok: true, pulse_id: Some(pulse.id), session_id: Some(pulse.session_id), run_id: Some(execution_id), reason: None })
}

/// Existing inference/provider retries and session compaction run inside each
/// scheduled turn. A new model is eligible only after that path returns a
/// terminal model error; these attempts are one Pulse tick, not new schedules.
async fn run_tick_with_routing(
    app: &AppHandle,
    pulse: &Pulse,
    session_id: &str,
    execution_id: &str,
    payload: String,
) -> (CommandResult<crate::automation_turn::AutomationTurnOutcome>, bool) {
    let Some(initial_paths) = app.try_state::<CodeDwellerPaths>() else {
        return (Err(CommandError::PulseFailed("Pulse paths unavailable".to_string())), false);
    };
    if let Err(error) = crate::sessions::set_automation_interaction_mode(
        initial_paths.inner(), session_id, &pulse.interaction_mode,
    ) {
        return (Err(error), false);
    }
    let candidates = caveman_routes(&pulse.model_routing);
    if candidates.is_empty() {
        return (crate::automation_turn::run_session_turn(app, session_id, payload, Some(execution_id)).await, false);
    }
    let mut prior_failure_code = None;
    for index in 0..candidates.len() {
        let Some(paths) = app.try_state::<CodeDwellerPaths>() else {
            return (Err(CommandError::PulseFailed("Pulse paths unavailable".to_string())), false);
        };
        let previous = crate::sessions::stored_session_bindings(paths.inner(), session_id);
        if let Err(error) = configure_session_route(paths.inner(), session_id, &pulse.model_routing, index) {
            return (Err(error), false);
        }
        let (switch_reason, switch_initiator) = pulse_model_switch_cause(index);
        let selected = crate::sessions::stored_session_bindings(paths.inner(), session_id);
        let switch_provenance = [
            ("caveman", previous.main_model.as_ref(), selected.main_model.as_ref(), previous.caveman_reasoning_effort.as_deref(), selected.caveman_reasoning_effort.as_deref()),
            ("subagent", previous.subagent_model.as_ref(), selected.subagent_model.as_ref(), previous.subagent_reasoning_effort.as_deref(), selected.subagent_reasoning_effort.as_deref()),
        ];
        for (role, from, to, from_effort, to_effort) in switch_provenance {
            // A reasoning-only change (or a refreshed contextMax) is not a
            // model switch. These settings are persisted with the session;
            // `modelSwitched` is reserved for actual model identity changes.
            if !model_identity_switched(from, to) { continue; }
            if let Err(error) = emit_pulse_event(app, paths.inner(), ExecutionEventType::ModelSwitched, json!({
                "sessionId": session_id,
                "pulseId": pulse.id,
                "executionId": execution_id,
                "role": role,
                "fromModelId": from.map(|binding| binding.model_id.as_str()),
                "toModelId": to.map(|binding| binding.model_id.as_str()),
                "fromModelBinding": from,
                "toModelBinding": to,
                "reason": switch_reason,
                // Stable, sanitized provenance. Never put a provider's raw
                // error body, auth details, or model-authored text on this row.
                "failureCode": prior_failure_code,
                "initiator": switch_initiator,
                "fromReasoningEffort": from_effort,
                "toReasoningEffort": to_effort,
                "timestamp": now(),
            })) {
                return (Err(error), false);
            }
        }
        let result = crate::automation_turn::run_session_turn(
            app, session_id, payload.clone(), Some(execution_id),
        ).await;
        match result {
            Err(error) if terminal_model_error(&error) => {
                if index + 1 == candidates.len() { return (Err(error), true); }
                prior_failure_code = terminal_failure_code(&error);
            }
            other => return (other, false),
        }
    }
    (Err(CommandError::PulseFailed("no configured model routes".to_string())), false)
}

pub(crate) fn terminal_model_error(error: &CommandError) -> bool {
    terminal_failure_code(error).is_some()
}

fn terminal_failure_code(error: &CommandError) -> Option<&'static str> {
    use crate::commands::InferenceFailureCode as Code;
    match error {
        CommandError::ModelProviderDisconnected(_) => Some("model_provider_disconnected"),
        CommandError::ModelProfileFailed(_) => Some("model_profile_failed"),
        CommandError::ModelLoadFailed(_) => Some("model_load_failed"),
        // This model cannot be admitted with available VRAM; a later cloud
        // route can still run. Busy local slots are a defer, not a switch.
        CommandError::LocalModelStartResourceFailure(_) => Some("local_model_start_resource_failure"),
        // A typed 402 from an older provider adapter may still arrive as
        // ProviderRequestRejected. Payment Required is a terminal credit/billing
        // refusal, unlike HTTP 400 validation failures.
        CommandError::InferenceCallFailed(failure)
            if failure.code == Code::ProviderRequestRejected
                && failure.http_status == Some(402) => Some(Code::ProviderQuotaExhausted.as_str()),
        CommandError::InferenceCallFailed(failure)
            if failure.code == Code::ProviderRequestRejected
                && matches!(failure.http_status, Some(404 | 410)) => Some("provider_model_not_found"),
        CommandError::InferenceCallFailed(failure) => matches!(failure.code,
            Code::ProviderAuthenticationRejected | Code::ProviderQuotaExhausted
            | Code::RouteUnavailable | Code::LocalRuntimeUnavailable | Code::LocalRuntimeFault
            | Code::ProviderRateLimited | Code::ProviderUnavailable | Code::ProviderTimeout
            | Code::TransportDisconnected
        ).then(|| failure.code.as_str()),
        // Typed provider outage/rate-limit/timeout errors arrive here only
        // after the ordinary inference retry/reconnect policy has returned.
        // Context capacity and workflow budget stay on the compaction path.
        _ => None,
    }
}

/// Durable event metadata: typed, stable identifiers only. Never include a
/// provider's response body or credentials in the failure code.
fn pulse_failure_event_code(error: &CommandError) -> Option<&'static str> {
    if model_fallback_blocked_by_turn_progress(error) {
        return Some(crate::automation_turn::PULSE_FALLBACK_BLOCKED_PRIOR_TURN_PROGRESS);
    }
    terminal_failure_code(error).or_else(|| match error {
        CommandError::InferenceCallFailed(failure) => Some(failure.code.as_str()),
        _ => None,
    })
}

/// One candidate after the role's currently failed model. A delegated run
/// receives its own binding at creation, so callers resolve by the exact
/// failed model identity rather than by a parent's mutable current rank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PulseRoleFallback {
    pub pulse_id: String,
    pub next: PulseModelRoute,
    pub failed_rank: usize,
    pub next_rank: usize,
}

fn same_model_identity(a: &PersistedModelBinding, b: &PersistedModelBinding) -> bool {
    a.kind == b.kind && a.provider_id == b.provider_id && a.model_id == b.model_id
}

/// An initial binding is selection, not a switch; a reasoning or context
/// setting change on the same provider/model is not a switch either.
fn model_identity_switched(
    from: Option<&PersistedModelBinding>,
    to: Option<&PersistedModelBinding>,
) -> bool {
    matches!((from, to), (Some(from), Some(to)) if !same_model_identity(from, to))
}

/// Restoring rank #1 for a new scheduled tick is different from switching
/// ranks after a terminal provider failure. Retain these reason literals for
/// timeline consumers, but identify the initiator accurately.
fn pulse_model_switch_cause(candidate_index: usize) -> (&'static str, &'static str) {
    if candidate_index == 0 {
        ("pulse_tick_reset", "pulse_scheduler")
    } else {
        ("terminal_model_failure", "pulse_ranked_fallback")
    }
}

fn eligible_pulse_role_routes(routing: &[PulseModelRoute], role: PulseModelRole) -> Vec<&PulseModelRoute> {
    let mut seen = HashSet::new();
    routing.iter().filter(|entry| {
        // BOTH belongs to the ordered MAIN list. It becomes the SUB binding
        // only when that MAIN rank is active, never as an early child fallback.
        (match role {
            PulseModelRole::Caveman => matches!(entry.role, PulseModelRole::Caveman | PulseModelRole::Both),
            PulseModelRole::Subagent => entry.role == PulseModelRole::Subagent,
            PulseModelRole::Both => false,
        })
            && seen.insert((
                entry.model_binding.kind.as_str(),
                entry.model_binding.provider_id.as_str(),
                entry.model_binding.model_id.as_str(),
            ))
    }).collect()
}

#[derive(Clone, Debug, Default)]
struct PulseTickSubRank {
    /// SUB-only list index; when MAIN is Both this names the NEXT available
    /// SUB rank, since the former active SUB rank is consumed by the override.
    sub_cursor: usize,
    last_main_rank: Option<usize>,
    forced_main: Option<PersistedModelBinding>,
}

fn pulse_tick_sub_ranks() -> &'static Mutex<HashMap<String, PulseTickSubRank>> {
    static RANKS: OnceLock<Mutex<HashMap<String, PulseTickSubRank>>> = OnceLock::new();
    RANKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn subagent_route_after_failure<'a>(
    routing: &'a [PulseModelRoute],
    failed: &PersistedModelBinding,
    state: &PulseTickSubRank,
) -> Option<(usize, &'a PulseModelRoute)> {
    let routes = eligible_pulse_role_routes(routing, PulseModelRole::Subagent);
    let next_index = if state.forced_main.as_ref().is_some_and(|main| same_model_identity(main, failed)) {
        state.sub_cursor
    } else {
        let failed_index = routes.iter().position(|entry| same_model_identity(&entry.model_binding, failed))?;
        // Another child already advanced the shared cursor: this stale
        // failure must stop, not skip the active rank or replay its work.
        if failed_index < state.sub_cursor { return None; }
        failed_index.saturating_add(1)
    };
    routes.get(next_index).map(|route| (next_index, *route))
}

/// Advance the shared SUB cursor after the child's model binding CAS and its
/// durable switch provenance BOTH succeed. A failed/aborted retry must not
/// consume ranks. The caller must reject false rather than silently replay.
pub(crate) fn note_pulse_subagent_route_advanced(
    paths: &CodeDwellerPaths,
    pulse_session_id: &str,
    failed: &PersistedModelBinding,
    next: &PersistedModelBinding,
) -> CommandResult<bool> {
    let Some(pulse) = read_pulses(paths)?.pulses.into_iter()
        .find(|pulse| pulse.session_id == pulse_session_id && !pulse.model_routing.is_empty())
    else { return Ok(false) };
    let mut ranks = pulse_tick_sub_ranks().lock().unwrap();
    let Some(state) = ranks.get_mut(pulse_session_id) else { return Ok(false) };
    let Some((next_idx, selected)) = subagent_route_after_failure(&pulse.model_routing, failed, state)
    else { return Ok(false) };
    if !same_model_identity(&selected.model_binding, next) { return Ok(false); }
    // `next` is now the active SUB rank, not a consumed failure. Do not skip
    // it on a later child failure (Both -> Sub1 -> Sub2) or on MAIN moving on.
    state.sub_cursor = next_idx;
    state.forced_main = None;
    Ok(true)
}

/// Preflight before the first provider call. Checking for a later eligible
/// route does not need an error; the terminal failure gate remains in
/// `next_pulse_model_route` after normal inference recovery.
pub(crate) fn has_next_pulse_model_route(
    paths: &CodeDwellerPaths,
    pulse_session_id: &str,
    role: PulseModelRole,
    failed: &PersistedModelBinding,
) -> CommandResult<bool> {
    if !matches!(role, PulseModelRole::Caveman | PulseModelRole::Subagent) {
        return Ok(false);
    }
    let Some(pulse) = read_pulses(paths)?.pulses.into_iter()
        .find(|pulse| pulse.session_id == pulse_session_id && !pulse.model_routing.is_empty())
    else { return Ok(false) };
    if role == PulseModelRole::Subagent {
        let state = pulse_tick_sub_ranks().lock().unwrap()
            .get(pulse_session_id).cloned().unwrap_or_default();
        return Ok(subagent_route_after_failure(&pulse.model_routing, failed, &state).is_some());
    }
    let eligible = eligible_pulse_role_routes(&pulse.model_routing, role);
    Ok(eligible.iter().position(|entry| same_model_identity(&entry.model_binding, failed))
        .is_some_and(|index| index + 1 < eligible.len()))
}

/// Returns None for ordinary non-Pulse parents, nonterminal errors, missing
/// current identity, and an exhausted role-specific list. Does not modify
/// a session or launch inference: the caller must independently verify that
/// the failed request has no uncommitted tool or model progress to replay.
pub(crate) fn next_pulse_model_route(
    paths: &CodeDwellerPaths,
    pulse_session_id: &str,
    role: PulseModelRole,
    failed_model: &PersistedModelBinding,
    error: &CommandError,
) -> CommandResult<Option<PulseRoleFallback>> {
    if !matches!(role, PulseModelRole::Caveman | PulseModelRole::Subagent)
        || !terminal_model_error(error)
    {
        return Ok(None);
    }
    let Some(pulse) = read_pulses(paths)?.pulses.into_iter()
        .find(|pulse| pulse.session_id == pulse_session_id && !pulse.model_routing.is_empty())
    else { return Ok(None) };
    if role == PulseModelRole::Subagent {
        let state = pulse_tick_sub_ranks().lock().unwrap()
            .get(pulse_session_id).cloned().unwrap_or_default();
        let Some((next_rank, next)) = subagent_route_after_failure(&pulse.model_routing, failed_model, &state)
        else { return Ok(None) };
        let failed_rank = eligible_pulse_role_routes(&pulse.model_routing, role).iter()
            .position(|entry| same_model_identity(&entry.model_binding, failed_model))
            .unwrap_or(next_rank.saturating_sub(1));
        return Ok(Some(PulseRoleFallback {
            pulse_id: pulse.id, next: next.clone(), failed_rank, next_rank,
        }));
    }
    let eligible = eligible_pulse_role_routes(&pulse.model_routing, role);
    let Some(failed_rank) = eligible.iter().position(|entry|
        same_model_identity(&entry.model_binding, failed_model)
    ) else { return Ok(None) };
    let next_rank = failed_rank + 1;
    Ok(eligible.get(next_rank).map(|next| PulseRoleFallback {
        pulse_id: pulse.id,
        next: (*next).clone(),
        failed_rank,
        next_rank,
    }))
}

/// An emitted content/reasoning token or a started tool means the previous
/// request made progress that a fresh model request cannot safely replay.
/// Keep future ticks scheduled, but never retry this failed tick.
fn model_fallback_blocked_by_turn_progress(error: &CommandError) -> bool {
    matches!(error, CommandError::InferenceFailed(reason)
        if reason.starts_with(crate::automation_turn::PULSE_FALLBACK_BLOCKED_PRIOR_TURN_PROGRESS))
}

fn should_auto_pause_after_failure(pulse: &Pulse, preserve_schedule: bool) -> bool {
    !preserve_schedule && pulse.consecutive_failures >= pulse.failure_threshold
}

/// One intentional payload-construction seam. Today it is just instructions;
/// future compact state and unread inbox content can be added here.
fn build_tick_payload(pulse: &Pulse) -> String {
    pulse.task_description.as_deref().map(str::trim).filter(|value| !value.is_empty()).map(str::to_string).unwrap_or_else(|| {
        behavior_for(&pulse.behavior).map(|behavior| behavior.description).unwrap_or_else(|| "Run the scheduled Pulse task.".to_string())
    })
}

fn finish_run(app: &AppHandle, paths: &CodeDwellerPaths, pulse_id: &str, run_record_id: &str, result: CommandResult<crate::automation_turn::AutomationTurnOutcome>, routes_exhausted: bool) -> CommandResult<()> {
    let mut runs = read_runs(paths)?;
    let Some(run) = runs.runs.iter_mut().find(|run| run.id == run_record_id) else { return Ok(()); };
    run.finished_at = Some(now());
    let mut pulses = read_pulses(paths)?;
    let Some(pulse) = pulses.pulses.iter_mut().find(|pulse| pulse.id == pulse_id) else { return Ok(()); };
    // The UI refreshes its Pulse snapshot as soon as an execution event
    // arrives. Build the event now, but publish only after BOTH durable store
    // writes finish so a listener never reads a stale Running record.
    let event_to_emit = match result {
        Ok(outcome) => {
            run.status = if pulse.require_user_review { PulseRunStatus::NeedsReview } else { PulseRunStatus::Completed };
            run.run_id = Some(outcome.request_id);
            run.summary = Some(outcome.summary);
            run.completed_model_id = Some(outcome.completed_model_id);
            pulse.consecutive_failures = 0;
            (ExecutionEventType::PulseRunCompleted, json!({"pulseId": pulse.id, "sessionId": pulse.session_id, "runId": run.id}))
        }
        Err(error) => {
            let (status, reason, blocked) = classify_execution_error(&error);
            let failure_code = pulse_failure_event_code(&error);
            let http_status = match &error {
                CommandError::InferenceCallFailed(failure) => failure.http_status,
                _ => None,
            };
            run.failure_code = failure_code.map(str::to_string);
            run.http_status = http_status;
            run.status = status;
            let reason = if routes_exhausted { format!("All configured Pulse model routes exhausted: {reason}") } else { reason };
            if run.status == PulseRunStatus::Deferred { run.defer_reason = Some(reason.clone()); } else { run.error = Some(reason.clone()); }
            let preserve_schedule = routes_exhausted || model_fallback_blocked_by_turn_progress(&error);
            if blocked && !preserve_schedule {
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
                if should_auto_pause_after_failure(pulse, preserve_schedule) {
                    pulse.enabled = false;
                    pulse.next_run_at = None;
                    pulse.paused_reason = Some(format!("Auto-paused after {} consecutive failures: {reason}", pulse.consecutive_failures));
                }
            }
            let event = if run.status == PulseRunStatus::Deferred { ExecutionEventType::PulseTickDeferred } else { ExecutionEventType::PulseRunFailed };
            (event, json!({"pulseId": pulse.id, "sessionId": pulse.session_id, "runId": run.id, "reason": reason, "failureCode": failure_code, "httpStatus": http_status}))
        }
    };
    pulse.updated_at = now();
    persist_finished_run_before_notification(paths, &runs, &pulses, || {
        let _ = emit_pulse_event(app, paths, event_to_emit.0, event_to_emit.1);
    })
}

/// The notification must never race the durable PulseRun/Pulse snapshot that
/// the frontend immediately reloads in response to that notification.
fn persist_finished_run_before_notification(
    paths: &CodeDwellerPaths,
    runs: &PulseRunStoreFile,
    pulses: &PulseStoreFile,
    notify: impl FnOnce(),
) -> CommandResult<()> {
    write_runs(paths, runs)?;
    write_pulses(paths, pulses)?;
    notify();
    Ok(())
}

fn classify_execution_error(error: &CommandError) -> (PulseRunStatus, String, bool) {
    match error {
        error if model_fallback_blocked_by_turn_progress(error) => (
            PulseRunStatus::Failed,
            "Pulse fallback stopped — prior model or tool progress cannot be replayed safely".to_string(),
            false,
        ),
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
        CommandError::InferenceCallFailed(failure) if failure.code == crate::commands::InferenceFailureCode::ProviderQuotaExhausted
            || (failure.code == crate::commands::InferenceFailureCode::ProviderRequestRejected && failure.http_status == Some(402)) => (
            PulseRunStatus::Failed, "Pulse turn failed — provider payment required or quota exhausted".to_string(), false,
        ),
        CommandError::InferenceCallFailed(failure) => (
            PulseRunStatus::Failed, format!("Pulse turn failed — {}", failure.code.as_str()), false,
        ),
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
    if store.schema_version < 3 {
        for pulse in &mut store.pulses {
            if pulse.session_id.trim().is_empty() { pulse.session_id = format!("sess-pulse-{}", pulse.id); }
            pulse.enabled = false;
            pulse.next_run_at = None;
            pulse.paused_reason.get_or_insert_with(|| "Blocked — select a model and permission mode by recreating this legacy Pulse".to_string());
        }
    }
    let max_existing = store.pulses.iter().map(|pulse| pulse.ordinal).max().unwrap_or(0);
    let ordinal_repair = store.schema_version < 4 || store.pulses.iter().any(|pulse| pulse.ordinal == 0)
        || store.ordinal_high_water < max_existing;
    if ordinal_repair {
        // Old pulses have no ordinal. Preserve chronological creation order
        // and their existing session IDs, without resetting valid schedules.
        store.pulses.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        store.ordinal_high_water = store.ordinal_high_water.max(max_existing);
        for pulse in &mut store.pulses {
            if pulse.ordinal == 0 {
                store.ordinal_high_water = store.ordinal_high_water.saturating_add(1);
                pulse.ordinal = store.ordinal_high_water;
            }
        }
    }
    if store.schema_version < PULSE_SCHEMA_VERSION || ordinal_repair {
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

fn valid_reasoning_effort(effort: &Option<String>) -> bool {
    effort.as_deref().is_none_or(|value| !value.trim().is_empty() && value.len() <= 64)
}

fn default_pulse_interaction_mode() -> String { "caveman".to_string() }
fn valid_pulse_interaction_mode(value: &str) -> bool {
    matches!(value, "caveman" | "agentic" | "code")
}

/// Preselected local models must have an explicit saved launch profile backed
/// by a successful inference load. This must be checked at the native API
/// boundary, not just in the picker (which can be bypassed or become stale).
/// Frontier and subscription bindings keep their existing routing rules.
fn validate_prepicked_local_binding(
    paths: &CodeDwellerPaths,
    binding: &PersistedModelBinding,
) -> Result<(), String> {
    if binding.kind != "local" { return Ok(()); }
    let status = crate::model_profiles::local_model_prepick_status(paths, &binding.model_id)
        .map_err(|_| format!("Local model {} cannot be verified. Check it in Model Control Center.", binding.model_id))?;
    if !status.ready {
        let explanation = match status.reason.as_deref() {
            Some("model_missing") => "is missing its local model file",
            Some("profile_missing") => "has no saved load profile",
            Some("profile_changed") => "has profile settings that have not successfully loaded",
            Some("invalid_profile") => "has an invalid load profile",
            _ => "has not successfully loaded once",
        };
        return Err(format!(
            "Local model {} {explanation}. Load it successfully in Model Control Center before adding it to Pulse.",
            binding.model_id,
        ));
    }
    if status.context_max != Some(binding.context_max) {
        return Err(format!(
            "Local model {} has changed its validated context. Select the model again in Pulse to use its saved profile.",
            binding.model_id,
        ));
    }
    Ok(())
}

fn validate_prepicked_local_routes(
    paths: &CodeDwellerPaths,
    routes: &[PulseModelRoute],
) -> Result<(), String> {
    for route in routes {
        validate_prepicked_local_binding(paths, &route.model_binding)?;
    }
    Ok(())
}

fn validate_model_routing(routing: &[PulseModelRoute]) -> Result<(), &'static str> {
    if routing.is_empty() || routing.len() > 32 || first_caveman_route(routing).is_none() {
        return Err("invalid_model_routing");
    }
    let mut identities = HashSet::new();
    let mut inside_sub_list = false;
    for entry in routing {
        if entry.role == PulseModelRole::Subagent {
            inside_sub_list = true;
        } else if inside_sub_list {
            // MAIN Caveman/Both rows must precede the independent SUB rows.
            return Err("invalid_model_routing");
        }
        if !valid_model_binding(&entry.model_binding) || !valid_reasoning_effort(&entry.reasoning_effort) {
            return Err("invalid_model_routing");
        }
        let key = (
            entry.role == PulseModelRole::Subagent,
            entry.model_binding.kind.as_str(),
            entry.model_binding.provider_id.as_str(),
            entry.model_binding.model_id.as_str(),
        );
        if !identities.insert(key) {
            return Err("invalid_model_routing");
        }
    }
    Ok(())
}

fn first_caveman_route(routing: &[PulseModelRoute]) -> Option<&PulseModelRoute> {
    routing.iter().find(|entry| matches!(entry.role, PulseModelRole::Both | PulseModelRole::Caveman))
}

fn first_subagent_route(routing: &[PulseModelRoute]) -> Option<&PulseModelRoute> {
    routing.iter().find(|entry| matches!(entry.role, PulseModelRole::Both | PulseModelRole::Subagent))
}

/// `None` means the session is not Pulse-owned (or is a legacy Pulse without
/// explicit role routing). `Some(false)` means it is a ranked Pulse whose
/// child role was explicitly left without a model: delegation must fail closed
/// rather than inheriting a Caveman-only model from the session's main binding.
pub(crate) fn pulse_role_has_model(
    paths: &CodeDwellerPaths,
    pulse_session_id: &str,
    role: PulseModelRole,
) -> CommandResult<Option<bool>> {
    let Some(pulse) = read_pulses(paths)?.pulses.into_iter()
        .find(|pulse| pulse.session_id == pulse_session_id && !pulse.model_routing.is_empty())
    else { return Ok(None) };
    let active_subagent = || pulse_tick_sub_ranks().lock().unwrap()
        .get(pulse_session_id).map(|state| state.forced_main.is_some()
            || state.sub_cursor < eligible_pulse_role_routes(&pulse.model_routing, PulseModelRole::Subagent).len());
    Ok(Some(match role {
        PulseModelRole::Caveman => first_caveman_route(&pulse.model_routing).is_some(),
        PulseModelRole::Subagent => active_subagent().unwrap_or_else(|| {
            first_caveman_route(&pulse.model_routing).is_some_and(|route| route.role == PulseModelRole::Both)
                || first_subagent_route(&pulse.model_routing).is_some()
        }),
        PulseModelRole::Both => first_caveman_route(&pulse.model_routing).is_some()
            && active_subagent().unwrap_or_else(|| first_subagent_route(&pulse.model_routing).is_some()),
    }))
}

fn caveman_routes(routing: &[PulseModelRoute]) -> Vec<&PulseModelRoute> {
    let mut seen = HashSet::new();
    routing.iter().filter(|entry| {
        matches!(entry.role, PulseModelRole::Both | PulseModelRole::Caveman)
            && seen.insert((&entry.model_binding.kind, &entry.model_binding.provider_id, &entry.model_binding.model_id))
    }).collect()
}

/// A Pulse owns its ordered choices. Session model preferences may change
/// between ticks, so restore the configured first choice at each tick start.
fn configure_session_route(
    paths: &CodeDwellerPaths,
    session_id: &str,
    routing: &[PulseModelRoute],
    attempted_caveman_routes: usize,
) -> CommandResult<()> {
    let main = caveman_routes(routing)
        .get(attempted_caveman_routes)
        .copied()
        .ok_or_else(|| CommandError::PulseFailed("no remaining Pulse model route".to_string()))?;
    // A pre-picked local profile may be deleted or edited after Pulse was
    // saved. Refuse to bind a now-unverified model instead of silently
    // launching llama.cpp with default 4K / zero GPU-layer settings.
    validate_prepicked_local_binding(paths, &main.model_binding)
        .map_err(CommandError::PulseFailed)?;
    let sub_routes = eligible_pulse_role_routes(routing, PulseModelRole::Subagent);
    let mut rank_map = pulse_tick_sub_ranks().lock().unwrap();
    let rank_state = rank_map.entry(session_id.to_string()).or_default();
    if attempted_caveman_routes == 0 {
        // Every scheduled tick starts with fresh independent ranks.
        *rank_state = PulseTickSubRank::default();
    }
    if rank_state.last_main_rank != Some(attempted_caveman_routes) {
        if main.role == PulseModelRole::Both {
            // The active MAIN Both temporarily owns the child role. Its
            // takeover consumes a previously active SUB rank. Starting a tick
            // directly on Both has no prior SUB rank to consume: independent
            // child fallback must still be able to try SUB #1, then SUB #2.
            if rank_state.last_main_rank.is_some() && rank_state.forced_main.is_none() {
                rank_state.sub_cursor = rank_state.sub_cursor.saturating_add(1);
            }
            rank_state.forced_main = Some(main.model_binding.clone());
        } else {
            rank_state.forced_main = None;
        }
    }
    rank_state.last_main_rank = Some(attempted_caveman_routes);
    let subagent = if main.role == PulseModelRole::Both {
        Some(main)
    } else {
        sub_routes.get(rank_state.sub_cursor).copied()
    };
    if let Some(subagent) = subagent {
        validate_prepicked_local_binding(paths, &subagent.model_binding)
            .map_err(CommandError::PulseFailed)?;
    }
    let stored = crate::sessions::stored_session_bindings(paths, session_id);
    if stored.main_model.as_ref() == Some(&main.model_binding)
        && stored.caveman_reasoning_effort == main.reasoning_effort
        && stored.subagent_model.as_ref() == subagent.map(|entry| &entry.model_binding)
        && stored.subagent_reasoning_effort == subagent.and_then(|entry| entry.reasoning_effort.clone())
    {
        return Ok(());
    }
    crate::sessions::mutate_session_bindings(paths, session_id, |session| {
        session.set_model_binding(false, Some(main.model_binding.clone()));
        session.set_reasoning_effort(false, main.reasoning_effort.clone());
        session.set_model_binding(true, subagent.map(|entry| entry.model_binding.clone()));
        session.set_reasoning_effort(true, subagent.and_then(|entry| entry.reasoning_effort.clone()));
    })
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
        id, ordinal: 0, session_id,
        model_routing: input.model_routing.unwrap_or_default(),
        interaction_mode: input.interaction_mode.unwrap_or_else(default_pulse_interaction_mode),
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
    if let Some(routing) = patch.model_routing.as_deref() {
        validate_model_routing(routing).map_err(|reason| CommandError::PulseFailed(reason.to_string()))?;
    }
    if patch.interaction_mode.as_deref().is_some_and(|mode| !valid_pulse_interaction_mode(mode)) {
        return Err(CommandError::PulseFailed("invalid_interaction_mode".to_string()));
    }
    if let Some(routing) = patch.model_routing { pulse.model_routing = routing; }
    if let Some(mode) = patch.interaction_mode { pulse.interaction_mode = mode; }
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

    fn route(model: &str, role: PulseModelRole, effort: Option<&str>) -> PulseModelRoute {
        PulseModelRoute {
            model_binding: binding("frontier", "openai", model),
            role,
            reasoning_effort: effort.map(str::to_string),
        }
    }

    #[test]
    fn model_routing_validates_role_and_identity_and_round_trips_camel_case() {
        let routes = vec![
            route("main-first", PulseModelRole::Caveman, Some("high")),
            route("both-next", PulseModelRole::Both, None),
            route("sub-only", PulseModelRole::Subagent, Some("low")),
        ];
        assert!(validate_model_routing(&routes).is_ok());
        let serialized = serde_json::to_value(&routes).unwrap();
        assert_eq!(serialized[0]["modelBinding"]["modelId"], "main-first");
        assert_eq!(serialized[2]["role"], "subagent");
        assert_eq!(serialized[0]["reasoningEffort"], "high");
        assert_eq!(serde_json::from_value::<Vec<PulseModelRoute>>(serialized).unwrap(), routes);
        assert!(validate_model_routing(&[routes[2].clone()]).is_err()); // subagent-only cannot run a Pulse
        assert!(validate_model_routing(&[routes[0].clone(), routes[2].clone(), routes[1].clone()]).is_err()); // MAIN after SUB
        assert!(validate_model_routing(&[route("cave-only", PulseModelRole::Caveman, None)]).is_ok());
        assert!(validate_model_routing(&[]).is_err());
        assert!(validate_model_routing(&[routes[1].clone(), routes[1].clone()]).is_err());
        assert!(validate_model_routing(&[
            route("same", PulseModelRole::Both, None),
            route("same", PulseModelRole::Subagent, None),
        ]).is_ok()); // MAIN and SUB are independent lanes
        assert!(validate_model_routing(&[
            route("same", PulseModelRole::Both, None),
            route("same", PulseModelRole::Caveman, None),
        ]).is_err()); // duplicate within MAIN lane
        assert!(validate_model_routing(&[route("main-first", PulseModelRole::Both, Some(" "))]).is_err());
    }

    #[test]
    fn prepicked_local_model_must_have_verified_load_not_just_saved_settings() {
        let (_temp, paths) = paths();
        let local = binding("local", "local", "models/unverified.gguf");
        let frontier = binding("subscription", "chatgpt", "ready-frontier");
        assert!(validate_prepicked_local_binding(&paths, &frontier).is_ok());
        let model_file = paths.models.join(&local.model_id);
        fs::create_dir_all(model_file.parent().unwrap()).unwrap();
        fs::write(&model_file, b"GGUF pre-pick test").unwrap();
        let no_profile = validate_prepicked_local_binding(&paths, &local).unwrap_err();
        assert!(no_profile.contains("no saved load profile"));

        fs::create_dir_all(&paths.config).unwrap();
        fs::write(paths.config.join("model-profiles.json"),
            r#"{"models/unverified.gguf":{"ctxSize":16384,"nGpuLayers":24}}"#).unwrap();
        let no_verified_load = validate_prepicked_local_binding(&paths, &local).unwrap_err();
        assert!(no_verified_load.contains("not successfully loaded once"));

        let routes = vec![
            route("hosted-main", PulseModelRole::Caveman, None),
            PulseModelRoute { model_binding: local, role: PulseModelRole::Subagent, reasoning_effort: None },
        ];
        assert!(validate_prepicked_local_routes(&paths, &routes).is_err());
    }

    #[test]
    fn route_update_rejects_invalid_input_without_replacing_existing_ranks() {
        let mut pulse = create_pulse_from_input(PulseCreateInput {
            title: "Update".into(), behavior: PulseBehaviorId::CustomTask,
            interval_count: 1, interval_unit: PulseIntervalUnit::Hours,
            start_at_hour: 0, start_at_minute: 0,
            missed_run_behavior: PulseMissedRunBehavior::Skip,
            task_description: None, model_binding: None,
            model_routing: Some(vec![route("first", PulseModelRole::Both, Some("high"))]),
            interaction_mode: None, permission_mode: None, require_user_review: None, notify_on_failure: None,
            defer_when_busy: None, defer_retry_seconds: None,
            failure_threshold: None, enabled: Some(true),
        }, "pulse-update".into(), "sess-update".into());
        let original = pulse.model_routing.clone();
        let invalid: PulseUpdateInput = serde_json::from_value(json!({
            "modelRouting": [{"role":"subagent", "modelBinding": {
                "kind":"frontier", "providerId":"openai", "modelId":"sub-only", "contextMax":32768
            }}]
        })).unwrap();
        assert!(apply_update(&mut pulse, invalid).is_err());
        assert_eq!(pulse.model_routing, original);
        let valid: PulseUpdateInput = serde_json::from_value(json!({
            "modelRouting": [{"role":"caveman", "reasoningEffort":"medium", "modelBinding": {
                "kind":"frontier", "providerId":"openai", "modelId":"next", "contextMax":32768
            }}]
        })).unwrap();
        apply_update(&mut pulse, valid).unwrap();
        assert_eq!(pulse.model_routing[0].model_binding.model_id, "next");
        assert_eq!(pulse.model_routing[0].reasoning_effort.as_deref(), Some("medium"));
        assert_eq!(pulse.interaction_mode, "caveman");
        let invalid_mode: PulseUpdateInput = serde_json::from_value(json!({
            "interactionMode": "not-a-mode",
        })).unwrap();
        assert!(apply_update(&mut pulse, invalid_mode).is_err());
        assert_eq!(pulse.interaction_mode, "caveman");
        let valid_mode: PulseUpdateInput = serde_json::from_value(json!({
            "interactionMode": "agentic",
        })).unwrap();
        apply_update(&mut pulse, valid_mode).unwrap();
        assert_eq!(pulse.interaction_mode, "agentic");
    }

    #[test]
    fn pulse_interaction_mode_round_trips_and_writes_owned_session() {
        let (_temp, paths) = paths();
        let session_id = "sess-pulse-mode-persisted";
        let pulse = create_pulse_from_input(PulseCreateInput {
            title: "Mode".into(), behavior: PulseBehaviorId::CustomTask,
            interval_count: 1, interval_unit: PulseIntervalUnit::Hours,
            start_at_hour: 0, start_at_minute: 0,
            missed_run_behavior: PulseMissedRunBehavior::Skip,
            task_description: None, model_binding: None,
            model_routing: Some(vec![route("main", PulseModelRole::Caveman, None)]),
            interaction_mode: Some("code".to_string()), permission_mode: None,
            require_user_review: None, notify_on_failure: None,
            defer_when_busy: None, defer_retry_seconds: None, failure_threshold: None,
            enabled: Some(true),
        }, "pulse-mode".to_string(), session_id.to_string());
        assert_eq!(pulse.interaction_mode, "code");
        crate::sessions::create_automation_session(
            &paths, session_id, "Pulse mode test", "autonomous",
            binding("frontier", "openai", "main"),
        ).unwrap();
        assert_eq!(crate::sessions::session_interaction_mode(&paths, session_id).unwrap(), "caveman");
        crate::sessions::set_automation_interaction_mode(&paths, session_id, &pulse.interaction_mode).unwrap();
        assert_eq!(crate::sessions::session_interaction_mode(&paths, session_id).unwrap(), "code");
        write_pulses(&paths, &PulseStoreFile {
            schema_version: PULSE_SCHEMA_VERSION, pulse_seq: 1,
            ordinal_high_water: 1, pulses: vec![pulse],
        }).unwrap();
        let reloaded = read_pulses(&paths).unwrap().pulses.remove(0);
        assert_eq!(reloaded.interaction_mode, "code");
        crate::sessions::set_automation_interaction_mode(&paths, session_id, "agentic").unwrap();
        assert_eq!(crate::sessions::session_interaction_mode(&paths, session_id).unwrap(), "agentic");
        let mut old = serde_json::to_value(reloaded).unwrap();
        old.as_object_mut().unwrap().remove("interactionMode");
        let defaulted: Pulse = serde_json::from_value(old).unwrap();
        assert_eq!(defaulted.interaction_mode, "caveman");
        assert!(!valid_pulse_interaction_mode("unknown"));
    }

    #[test]
    fn existing_single_model_pulse_editor_reads_durable_session_model_without_migrating_schedule() {
        let (_temp, paths) = paths();
        let pulse = create_pulse_from_input(PulseCreateInput {
            title: "Legacy".into(), behavior: PulseBehaviorId::CustomTask,
            interval_count: 1, interval_unit: PulseIntervalUnit::Hours,
            start_at_hour: 0, start_at_minute: 0,
            missed_run_behavior: PulseMissedRunBehavior::Skip,
            task_description: None, model_binding: Some(binding("frontier", "openai", "legacy-model")),
            model_routing: None, interaction_mode: None, permission_mode: Some("autonomous".into()),
            require_user_review: None, notify_on_failure: None, defer_when_busy: None,
            defer_retry_seconds: None, failure_threshold: None, enabled: Some(true),
        }, "pulse-legacy".into(), "sess-pulse-legacy".into());
        crate::sessions::create_automation_session(
            &paths, &pulse.session_id, "Legacy", "autonomous",
            binding("frontier", "openai", "legacy-model"),
        ).unwrap();
        write_pulses(&paths, &PulseStoreFile {
            schema_version: PULSE_SCHEMA_VERSION, pulse_seq: 1, ordinal_high_water: 1,
            pulses: vec![pulse.clone()],
        }).unwrap();
        let editor = pulses_for_editor(&paths).unwrap().remove(0);
        assert_eq!(editor.model_routing.len(), 1);
        assert_eq!(editor.model_routing[0].model_binding.model_id, "legacy-model");
        assert_eq!(editor.model_routing[0].role, PulseModelRole::Both);
        assert_eq!(editor.next_run_at, pulse.next_run_at);
        // An editor read is not a hidden write/migration. Only Save upgrades
        // the legacy binding to a ranked Pulse policy.
        assert!(read_pulses(&paths).unwrap().pulses[0].model_routing.is_empty());
    }

    #[test]
    fn ranked_routing_survives_pulse_store_reload() {
        let (_temp, paths) = paths();
        let routes = vec![
            route("primary", PulseModelRole::Both, Some("high")),
            route("reserve", PulseModelRole::Caveman, Some("medium")),
        ];
        let pulse = create_pulse_from_input(PulseCreateInput {
            title: "Persisted".into(), behavior: PulseBehaviorId::CustomTask,
            interval_count: 1, interval_unit: PulseIntervalUnit::Hours,
            start_at_hour: 0, start_at_minute: 0,
            missed_run_behavior: PulseMissedRunBehavior::Skip,
            task_description: None, model_binding: None,
            model_routing: Some(routes.clone()), interaction_mode: None, permission_mode: None,
            require_user_review: None, notify_on_failure: None,
            defer_when_busy: None, defer_retry_seconds: None,
            failure_threshold: None, enabled: Some(true),
        }, "pulse-persisted".into(), "sess-persisted".into());
        let original_due = pulse.next_run_at.clone();
        write_pulses(&paths, &PulseStoreFile {
            schema_version: PULSE_SCHEMA_VERSION,
            pulse_seq: 1, ordinal_high_water: 1,
            pulses: vec![pulse],
        }).unwrap();
        let persisted = read_pulses(&paths).unwrap().pulses.remove(0);
        assert_eq!(persisted.model_routing, routes);
        assert_eq!(persisted.next_run_at, original_due);
        assert!(persisted.enabled);
    }

    #[test]
    fn role_fallback_selects_only_later_models_eligible_for_that_role() {
        use crate::commands::{InferenceCallFailure, InferenceFailureCode as Code};
        let (_temp, paths) = paths();
        let routes = vec![
            route("main-one", PulseModelRole::Caveman, Some("high")),
            route("shared-next", PulseModelRole::Both, Some("low")),
            route("main-last", PulseModelRole::Caveman, None),
            route("sub-one", PulseModelRole::Subagent, Some("medium")),
            route("sub-last", PulseModelRole::Subagent, None),
        ];
        let pulse = create_pulse_from_input(PulseCreateInput {
            title: "Role routing".into(), behavior: PulseBehaviorId::CustomTask,
            interval_count: 1, interval_unit: PulseIntervalUnit::Hours,
            start_at_hour: 0, start_at_minute: 0,
            missed_run_behavior: PulseMissedRunBehavior::Skip, task_description: None,
            model_binding: None, model_routing: Some(routes.clone()), interaction_mode: None, permission_mode: None,
            require_user_review: None, notify_on_failure: None, defer_when_busy: None,
            defer_retry_seconds: None, failure_threshold: None, enabled: Some(true),
        }, "pulse-role".into(), "sess-role".into());
        write_pulses(&paths, &PulseStoreFile {
            schema_version: PULSE_SCHEMA_VERSION, pulse_seq: 1, ordinal_high_water: 1,
            pulses: vec![pulse],
        }).unwrap();
        let terminal = InferenceCallFailure::new(Code::ProviderUnavailable, None, None, "outage");
        let context = InferenceCallFailure::new(Code::WorkflowContextBudgetExceeded, None, None, "compact");
        let sub = next_pulse_model_route(&paths, "sess-role", PulseModelRole::Subagent,
            &routes[3].model_binding, &terminal).unwrap().unwrap();
        assert_eq!(sub.pulse_id, "pulse-role");
        assert_eq!((sub.failed_rank, sub.next_rank), (0, 1));
        assert_eq!(sub.next.model_binding.model_id, "sub-last");
        let main = next_pulse_model_route(&paths, "sess-role", PulseModelRole::Caveman,
            &routes[0].model_binding, &terminal).unwrap().unwrap();
        assert_eq!(main.next.model_binding.model_id, "shared-next");
        // A provider-reported HTTP 402 must select the next Caveman route,
        // even if an older adapter classified it as generic request rejection.
        let payment = InferenceCallFailure::provider(402, None, "Payment Required: credits exhausted");
        assert_eq!(terminal_failure_code(&payment), Some("provider_quota_exhausted"));
        let paid_fallback = next_pulse_model_route(&paths, "sess-role", PulseModelRole::Caveman,
            &routes[0].model_binding, &payment).unwrap().unwrap();
        assert_eq!(paid_fallback.next.model_binding.model_id, "shared-next");
        assert_eq!((paid_fallback.failed_rank, paid_fallback.next_rank), (0, 1));
        let legacy_payment = InferenceCallFailure::new(Code::ProviderRequestRejected,
            Some(402), None, "Payment Required");
        assert_eq!(terminal_failure_code(&legacy_payment), Some("provider_quota_exhausted"));
        assert_eq!(next_pulse_model_route(&paths, "sess-role", PulseModelRole::Subagent,
            &routes[3].model_binding, &legacy_payment).unwrap().unwrap().next.model_binding.model_id, "sub-last");
        let invalid_400 = InferenceCallFailure::provider(400, None, "invalid input");
        assert!(next_pulse_model_route(&paths, "sess-role", PulseModelRole::Caveman,
            &routes[0].model_binding, &invalid_400).unwrap().is_none());
        assert_eq!(pulse_failure_event_code(&invalid_400), Some("provider_request_rejected"));
        assert!(next_pulse_model_route(&paths, "sess-role", PulseModelRole::Subagent,
            &routes[1].model_binding, &terminal).unwrap().is_none()); // Future MAIN Both isn't SUB fallback
        assert!(next_pulse_model_route(&paths, "sess-role", PulseModelRole::Subagent,
            &routes[4].model_binding, &terminal).unwrap().is_none());
        assert!(next_pulse_model_route(&paths, "sess-role", PulseModelRole::Subagent,
            &routes[3].model_binding, &context).unwrap().is_none());
        assert!(next_pulse_model_route(&paths, "not-a-pulse", PulseModelRole::Subagent,
            &routes[3].model_binding, &terminal).unwrap().is_none());
        assert!(next_pulse_model_route(&paths, "sess-role", PulseModelRole::Caveman,
            &routes[3].model_binding, &terminal).unwrap().is_none());
    }

    #[test]
    fn preflight_checks_later_role_rank_without_error_or_duplicate_promotions() {
        let (_temp, paths) = paths();
        let routes = vec![
            route("main-first", PulseModelRole::Caveman, None),
            route("shared-second", PulseModelRole::Both, None),
            route("sub-first", PulseModelRole::Subagent, None),
            route("sub-last", PulseModelRole::Subagent, None),
        ];
        let pulse = create_pulse_from_input(PulseCreateInput {
            title: "Preflight".into(), behavior: PulseBehaviorId::CustomTask,
            interval_count: 1, interval_unit: PulseIntervalUnit::Hours,
            start_at_hour: 0, start_at_minute: 0,
            missed_run_behavior: PulseMissedRunBehavior::Skip,
            task_description: None, model_binding: None, model_routing: Some(routes.clone()),
            interaction_mode: None, permission_mode: None, require_user_review: None, notify_on_failure: None,
            defer_when_busy: None, defer_retry_seconds: None,
            failure_threshold: None, enabled: Some(true),
        }, "pulse-preflight".into(), "sess-preflight".into());
        write_pulses(&paths, &PulseStoreFile {
            schema_version: PULSE_SCHEMA_VERSION, pulse_seq: 1, ordinal_high_water: 1,
            pulses: vec![pulse],
        }).unwrap();
        assert!(has_next_pulse_model_route(&paths, "sess-preflight", PulseModelRole::Subagent, &routes[2].model_binding).unwrap());
        assert!(has_next_pulse_model_route(&paths, "sess-preflight", PulseModelRole::Caveman, &routes[0].model_binding).unwrap());
        assert!(!has_next_pulse_model_route(&paths, "sess-preflight", PulseModelRole::Subagent, &routes[3].model_binding).unwrap());
        assert!(!has_next_pulse_model_route(&paths, "sess-preflight", PulseModelRole::Subagent, &routes[1].model_binding).unwrap());
        assert!(!has_next_pulse_model_route(&paths, "ordinary-session", PulseModelRole::Subagent, &routes[2].model_binding).unwrap());
        assert!(!has_next_pulse_model_route(&paths, "sess-preflight", PulseModelRole::Both, &routes[0].model_binding).unwrap());
    }

    #[test]
    fn caveman_only_pulse_reports_no_subagent_route_instead_of_inheriting_main() {
        let (_temp, paths) = paths();
        let pulse = create_pulse_from_input(PulseCreateInput {
            title: "No child route".into(), behavior: PulseBehaviorId::CustomTask,
            interval_count: 1, interval_unit: PulseIntervalUnit::Hours,
            start_at_hour: 0, start_at_minute: 0,
            missed_run_behavior: PulseMissedRunBehavior::Skip, task_description: None,
            model_binding: None,
            model_routing: Some(vec![route("main-only", PulseModelRole::Caveman, Some("high"))]),
            interaction_mode: None, permission_mode: None, require_user_review: None, notify_on_failure: None,
            defer_when_busy: None, defer_retry_seconds: None,
            failure_threshold: None, enabled: Some(true),
        }, "pulse-caveman-only".into(), "sess-caveman-only".into());
        write_pulses(&paths, &PulseStoreFile {
            schema_version: PULSE_SCHEMA_VERSION, pulse_seq: 1, ordinal_high_water: 1,
            pulses: vec![pulse],
        }).unwrap();
        assert_eq!(pulse_role_has_model(&paths, "sess-caveman-only", PulseModelRole::Caveman).unwrap(), Some(true));
        assert_eq!(pulse_role_has_model(&paths, "sess-caveman-only", PulseModelRole::Subagent).unwrap(), Some(false));
        assert_eq!(pulse_role_has_model(&paths, "ordinary", PulseModelRole::Subagent).unwrap(), None);
    }

    #[test]
    fn each_tick_resets_first_rank_without_promoting_subagent_models() {
        let (_temp, paths) = paths();
        crate::sessions::create_automation_session(
            &paths, "sess-ranked", "Pulse: ranked", "autonomous",
            binding("frontier", "openai", "legacy"),
        ).unwrap();
        let routes = vec![
            route("first", PulseModelRole::Caveman, Some("high")),
            route("fallback", PulseModelRole::Both, Some("medium")),
            route("sub-only", PulseModelRole::Subagent, Some("low")),
        ];
        configure_session_route(&paths, "sess-ranked", &routes, 0).unwrap();
        let primary = crate::sessions::stored_session_bindings(&paths, "sess-ranked");
        assert_eq!(primary.main_model.unwrap().model_id, "first");
        assert_eq!(primary.subagent_model.unwrap().model_id, "sub-only");
        assert_eq!(primary.caveman_reasoning_effort.as_deref(), Some("high"));
        assert_eq!(primary.subagent_reasoning_effort.as_deref(), Some("low"));

        configure_session_route(&paths, "sess-ranked", &routes, 1).unwrap();
        let fallback = crate::sessions::stored_session_bindings(&paths, "sess-ranked");
        assert_eq!(fallback.main_model.unwrap().model_id, "fallback");
        assert_eq!(fallback.subagent_model.unwrap().model_id, "fallback");
        assert_eq!(fallback.caveman_reasoning_effort.as_deref(), Some("medium"));

        configure_session_route(&paths, "sess-ranked", &routes, 0).unwrap();
        let next_tick = crate::sessions::stored_session_bindings(&paths, "sess-ranked");
        assert_eq!(next_tick.main_model.unwrap().model_id, "first");
        assert_eq!(next_tick.subagent_model.unwrap().model_id, "sub-only");
        assert_eq!(next_tick.caveman_reasoning_effort.as_deref(), Some("high"));
    }

    #[test]
    fn initial_main_both_keeps_first_sub_rank_available_on_later_main_fallback() {
        let (_temp, paths) = paths();
        crate::sessions::create_automation_session(
            &paths, "sess-independent", "Pulse: independent", "autonomous",
            binding("frontier", "openai", "shared-first"),
        ).unwrap();
        let routes = vec![
            route("shared-first", PulseModelRole::Both, Some("high")),
            route("main-second", PulseModelRole::Caveman, Some("low")),
            route("sub-second", PulseModelRole::Subagent, Some("medium")),
        ];
        configure_session_route(&paths, "sess-independent", &routes, 0).unwrap();
        configure_session_route(&paths, "sess-independent", &routes, 1).unwrap();
        let selected = crate::sessions::stored_session_bindings(&paths, "sess-independent");
        assert_eq!(selected.main_model.as_ref().unwrap().model_id, "main-second");
        assert_eq!(selected.subagent_model.as_ref().unwrap().model_id, "sub-second");
        assert_eq!(selected.caveman_reasoning_effort.as_deref(), Some("low"));
        assert_eq!(selected.subagent_reasoning_effort.as_deref(), Some("medium"));
    }

    #[test]
    fn independent_main_and_sub_ranks_follow_luna_grok_sol_both_then_sub_two() {
        let (_temp, paths) = paths();
        let session_id = "sess-separate-main-sub-ranked";
        crate::sessions::create_automation_session(
            &paths, session_id, "Pulse main and sub ranks", "autonomous",
            binding("frontier", "openai", "luna"),
        ).unwrap();
        let routing = vec![
            route("luna", PulseModelRole::Caveman, Some("high")),
            route("sol", PulseModelRole::Both, Some("medium")),
            route("main-three", PulseModelRole::Caveman, None),
            route("grok", PulseModelRole::Subagent, Some("low")),
            route("sub-two", PulseModelRole::Subagent, Some("high")),
        ];
        assert!(validate_model_routing(&routing).is_ok());
        let pulse = create_pulse_from_input(PulseCreateInput {
            title: "Rank cursor".into(), behavior: PulseBehaviorId::CustomTask,
            interval_count: 1, interval_unit: PulseIntervalUnit::Hours,
            start_at_hour: 0, start_at_minute: 0,
            missed_run_behavior: PulseMissedRunBehavior::Skip,
            task_description: None, model_binding: None, model_routing: Some(routing.clone()),
            interaction_mode: None, permission_mode: None, require_user_review: None,
            notify_on_failure: None, defer_when_busy: None, defer_retry_seconds: None,
            failure_threshold: None, enabled: Some(true),
        }, "pulse-main-sub-rank".into(), session_id.into());
        write_pulses(&paths, &PulseStoreFile {
            schema_version: PULSE_SCHEMA_VERSION, pulse_seq: 1,
            ordinal_high_water: 1, pulses: vec![pulse],
        }).unwrap();

        configure_session_route(&paths, session_id, &routing, 0).unwrap();
        let rank_one = crate::sessions::stored_session_bindings(&paths, session_id);
        assert_eq!(rank_one.main_model.unwrap().model_id, "luna");
        assert_eq!(rank_one.subagent_model.unwrap().model_id, "grok");

        configure_session_route(&paths, session_id, &routing, 1).unwrap();
        let rank_two = crate::sessions::stored_session_bindings(&paths, session_id);
        assert_eq!(rank_two.main_model.unwrap().model_id, "sol");
        assert_eq!(rank_two.subagent_model.unwrap().model_id, "sol");
        let terminal = crate::commands::InferenceCallFailure::provider(402, None, "credits exhausted");
        assert!(has_next_pulse_model_route(&paths, session_id, PulseModelRole::Subagent,
            &routing[1].model_binding).unwrap());
        let sub_fallback = next_pulse_model_route(&paths, session_id,
            PulseModelRole::Subagent, &routing[1].model_binding, &terminal).unwrap().unwrap();
        assert_eq!(sub_fallback.next.model_binding.model_id, "sub-two");

        configure_session_route(&paths, session_id, &routing, 2).unwrap();
        let rank_three = crate::sessions::stored_session_bindings(&paths, session_id);
        assert_eq!(rank_three.main_model.unwrap().model_id, "main-three");
        assert_eq!(rank_three.subagent_model.unwrap().model_id, "sub-two");
        assert_eq!(rank_three.subagent_reasoning_effort.as_deref(), Some("high"));
        // Next scheduled tick starts clean rather than permanently advancing.
        configure_session_route(&paths, session_id, &routing, 0).unwrap();
        let fresh_tick = crate::sessions::stored_session_bindings(&paths, session_id);
        assert_eq!(fresh_tick.main_model.unwrap().model_id, "luna");
        assert_eq!(fresh_tick.subagent_model.unwrap().model_id, "grok");
    }

    #[test]
    fn child_fallback_from_initial_both_tries_sub_one_then_sub_two_without_skips() {
        let (_temp, paths) = paths();
        let session_id = "sess-both-child-rank-cas";
        crate::sessions::create_automation_session(
            &paths, session_id, "Pulse Both child", "autonomous",
            binding("frontier", "openai", "sol"),
        ).unwrap();
        let routing = vec![
            route("sol", PulseModelRole::Both, None),
            route("main-second", PulseModelRole::Caveman, None),
            route("sub-one", PulseModelRole::Subagent, None),
            route("sub-two", PulseModelRole::Subagent, None),
        ];
        let pulse = create_pulse_from_input(PulseCreateInput {
            title: "Both sub fallback".into(), behavior: PulseBehaviorId::CustomTask,
            interval_count: 1, interval_unit: PulseIntervalUnit::Hours,
            start_at_hour: 0, start_at_minute: 0,
            missed_run_behavior: PulseMissedRunBehavior::Skip,
            task_description: None, model_binding: None, model_routing: Some(routing.clone()),
            interaction_mode: None, permission_mode: None, require_user_review: None,
            notify_on_failure: None, defer_when_busy: None, defer_retry_seconds: None,
            failure_threshold: None, enabled: Some(true),
        }, "pulse-both-child".into(), session_id.into());
        write_pulses(&paths, &PulseStoreFile {
            schema_version: PULSE_SCHEMA_VERSION, pulse_seq: 1,
            ordinal_high_water: 1, pulses: vec![pulse],
        }).unwrap();
        configure_session_route(&paths, session_id, &routing, 0).unwrap();
        assert_eq!(crate::sessions::stored_session_bindings(&paths, session_id)
            .subagent_model.unwrap().model_id, "sol");
        let terminal = crate::commands::InferenceCallFailure::provider(402, None, "credits exhausted");
        let next_one = next_pulse_model_route(&paths, session_id,
            PulseModelRole::Subagent, &routing[0].model_binding, &terminal).unwrap().unwrap();
        assert_eq!(next_one.next.model_binding.model_id, "sub-one");
        assert!(note_pulse_subagent_route_advanced(&paths, session_id,
            &routing[0].model_binding, &routing[2].model_binding).unwrap());
        let next_two = next_pulse_model_route(&paths, session_id,
            PulseModelRole::Subagent, &routing[2].model_binding, &terminal).unwrap().unwrap();
        assert_eq!(next_two.next.model_binding.model_id, "sub-two");
        assert!(note_pulse_subagent_route_advanced(&paths, session_id,
            &routing[2].model_binding, &routing[3].model_binding).unwrap());
        assert!(!has_next_pulse_model_route(&paths, session_id, PulseModelRole::Subagent,
            &routing[2].model_binding).unwrap());
        assert!(!note_pulse_subagent_route_advanced(&paths, session_id,
            &routing[2].model_binding, &routing[3].model_binding).unwrap());
        assert!(!has_next_pulse_model_route(&paths, session_id, PulseModelRole::Subagent,
            &routing[3].model_binding).unwrap());
    }

    #[test]
    fn pulse_model_switch_requires_distinct_model_identity_not_reasoning_or_context() {
        let grok = binding("subscription", "xai", "grok-4.7");
        let mut same_model_new_context = grok.clone();
        same_model_new_context.context_max = 131_072;
        // Reproduces the stored Pulse's Grok 4.7 medium reasoning update:
        // neither the effort change nor context metadata is a model switch.
        assert!(!model_identity_switched(Some(&grok), Some(&grok)));
        assert!(!model_identity_switched(Some(&grok), Some(&same_model_new_context)));
        assert!(!model_identity_switched(None, Some(&grok)));
        assert!(!model_identity_switched(Some(&grok), None));

        let luna = binding("subscription", "chatgpt", "gpt-6-luna");
        assert!(model_identity_switched(Some(&grok), Some(&luna)));
        assert!(model_identity_switched(Some(&luna), Some(&grok)));
        // Identically named models can still be different actual bindings.
        let other_provider = binding("subscription", "other-provider", "grok-4.7");
        assert!(model_identity_switched(Some(&grok), Some(&other_provider)));
    }

    #[test]
    fn saved_grok_and_luna_routes_do_not_fake_subagent_switch_on_reasoning_reset() {
        let (_temp, paths) = paths();
        let grok = binding("subscription", "xai", "grok-4.7");
        let luna = binding("subscription", "chatgpt", "gpt-6-luna");
        crate::sessions::create_automation_session(
            &paths, "sess-pulse-provenance", "Pulse: stock", "autonomous", grok.clone(),
        ).unwrap();
        crate::sessions::mutate_session_bindings(&paths, "sess-pulse-provenance", |session| {
            session.set_model_binding(true, Some(grok.clone()));
            session.set_reasoning_effort(false, None);
            session.set_reasoning_effort(true, None);
        }).unwrap();
        let routing = vec![
            PulseModelRoute { model_binding: grok, role: PulseModelRole::Both,
                reasoning_effort: Some("medium".to_string()) },
            PulseModelRoute { model_binding: luna, role: PulseModelRole::Both,
                reasoning_effort: None },
        ];

        let before_reset = crate::sessions::stored_session_bindings(&paths, "sess-pulse-provenance");
        configure_session_route(&paths, "sess-pulse-provenance", &routing, 0).unwrap();
        let after_reset = crate::sessions::stored_session_bindings(&paths, "sess-pulse-provenance");
        assert_eq!(after_reset.subagent_reasoning_effort.as_deref(), Some("medium"));
        assert!(!model_identity_switched(before_reset.subagent_model.as_ref(), after_reset.subagent_model.as_ref()));
        assert!(!model_identity_switched(before_reset.main_model.as_ref(), after_reset.main_model.as_ref()));

        configure_session_route(&paths, "sess-pulse-provenance", &routing, 1).unwrap();
        let after_fallback = crate::sessions::stored_session_bindings(&paths, "sess-pulse-provenance");
        assert!(model_identity_switched(after_reset.main_model.as_ref(), after_fallback.main_model.as_ref()));
        assert!(model_identity_switched(after_reset.subagent_model.as_ref(), after_fallback.subagent_model.as_ref()));
    }

    #[test]
    fn scheduled_tick_reset_has_distinct_provenance_from_terminal_rank_fallback() {
        assert_eq!(pulse_model_switch_cause(0), ("pulse_tick_reset", "pulse_scheduler"));
        assert_eq!(pulse_model_switch_cause(1), ("terminal_model_failure", "pulse_ranked_fallback"));
        assert_eq!(pulse_model_switch_cause(2), ("terminal_model_failure", "pulse_ranked_fallback"));
    }

    #[test]
    fn model_fallback_is_terminal_only_and_context_overflow_never_falls_back() {
        use crate::commands::{InferenceCallFailure, InferenceFailureCode as Code};
        for code in [Code::ProviderQuotaExhausted, Code::ProviderAuthenticationRejected,
            Code::RouteUnavailable, Code::LocalRuntimeUnavailable, Code::LocalRuntimeFault,
            Code::ProviderRateLimited, Code::ProviderTimeout,
            Code::ProviderUnavailable, Code::TransportDisconnected] {
            assert!(terminal_model_error(&InferenceCallFailure::new(code, None, None, "failed")), "{code:?}");
            assert_eq!(terminal_failure_code(&InferenceCallFailure::new(code, None, None, "secret provider response")), Some(code.as_str()));
        }
        for code in [Code::WorkflowContextBudgetExceeded, Code::UserCancelled] {
            assert!(!terminal_model_error(&InferenceCallFailure::new(code, None, None, "failed")), "{code:?}");
        }
        assert!(!terminal_model_error(&CommandError::ContextCapacityExhausted("full".into())));
        assert!(!terminal_model_error(&CommandError::CompactFailed("failed compact".into())));
        assert_eq!(terminal_failure_code(&CommandError::LocalModelStartResourceFailure("out of VRAM".into())), Some("local_model_start_resource_failure"));
        assert!(!terminal_model_error(&CommandError::LocalModelCapacityExhausted("all compatible slots busy".into())));
        for status in [404, 410] {
            assert_eq!(terminal_failure_code(&InferenceCallFailure::new(
                Code::ProviderRequestRejected, Some(status), None, "unknown model",
            )), Some("provider_model_not_found"));
        }
        assert!(!terminal_model_error(&InferenceCallFailure::new(
            Code::ProviderRequestRejected, Some(400), None, "invalid request",
        )));
        let payment = InferenceCallFailure::provider(402, None, "PRIVATE_PROVIDER_RESPONSE_BODY");
        assert_eq!(pulse_failure_event_code(&payment), Some("provider_quota_exhausted"));
        let (status, reason, blocked) = classify_execution_error(&payment);
        assert_eq!(status, PulseRunStatus::Failed);
        assert_eq!(reason, "Pulse turn failed — provider payment required or quota exhausted");
        assert!(!blocked);
        assert!(!reason.contains("PRIVATE_PROVIDER_RESPONSE_BODY"));
        let legacy_payment = InferenceCallFailure::new(Code::ProviderRequestRejected, Some(402), None,
            "PRIVATE_PROVIDER_RESPONSE_BODY");
        assert_eq!(pulse_failure_event_code(&legacy_payment), Some("provider_quota_exhausted"));
        assert_eq!(classify_execution_error(&legacy_payment).1, reason);
        let protected = CommandError::InferenceFailed("pulse_fallback_blocked_prior_turn_progress: model emitted text".into());
        assert!(model_fallback_blocked_by_turn_progress(&protected));
        assert!(!terminal_model_error(&protected));
        assert_eq!(pulse_failure_event_code(&protected), Some("pulse_fallback_blocked_prior_turn_progress"));
        let (status, reason, blocked) = classify_execution_error(&protected);
        assert_eq!(status, PulseRunStatus::Failed);
        assert_eq!(reason, "Pulse fallback stopped — prior model or tool progress cannot be replayed safely");
        assert!(!blocked);
    }

    #[test]
    fn exhausted_model_routes_do_not_auto_pause_future_scheduled_ticks() {
        let pulse = create_pulse_from_input(PulseCreateInput {
            title: "Exhaustion".into(), behavior: PulseBehaviorId::CustomTask,
            interval_count: 1, interval_unit: PulseIntervalUnit::Minutes,
            start_at_hour: 0, start_at_minute: 0,
            missed_run_behavior: PulseMissedRunBehavior::Skip,
            task_description: None, model_binding: None,
            model_routing: Some(vec![route("first", PulseModelRole::Both, None)]),
            interaction_mode: None, permission_mode: None, require_user_review: None, notify_on_failure: None,
            defer_when_busy: None, defer_retry_seconds: None,
            failure_threshold: Some(1), enabled: Some(true),
        }, "pulse-scheduled".into(), "sess-scheduled".into());
        let mut pulse = pulse;
        pulse.consecutive_failures = 1;
        assert!(should_auto_pause_after_failure(&pulse, false));
        assert!(!should_auto_pause_after_failure(&pulse, true));
        assert!(!should_auto_pause_after_failure(&pulse, model_fallback_blocked_by_turn_progress(
            &CommandError::InferenceFailed("pulse_fallback_blocked_prior_turn_progress: earlier content".into()),
        )));
        assert!(pulse.enabled);
        assert!(pulse.next_run_at.is_some());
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
            ordinal: 1,
            session_id: "sess-stable-home".to_string(),
            model_routing: Vec::new(),
            interaction_mode: "caveman".to_string(),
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
        write_pulses(&paths, &PulseStoreFile { schema_version: PULSE_SCHEMA_VERSION, pulse_seq: 1, ordinal_high_water: 1, pulses: vec![pulse] }).unwrap();
        assert_eq!(owned_session_ids(&paths).unwrap(), HashSet::from(["sess-stable-home".to_string()]));
        update_pulse_after_queue(&paths, "pulse-one").unwrap();
        assert_eq!(read_pulses(&paths).unwrap().pulses[0].session_id, "sess-stable-home");
    }

    #[test]
    fn migrating_existing_pulses_assigns_stable_ordinals_without_disabling_them() {
        let (_temp, paths) = paths();
        let mut first = create_pulse_from_input(PulseCreateInput {
            title: "Tech news".into(), behavior: PulseBehaviorId::CustomTask,
            interval_count: 1, interval_unit: PulseIntervalUnit::Hours,
            start_at_hour: 18, start_at_minute: 0,
            missed_run_behavior: PulseMissedRunBehavior::RunOnStartup,
            task_description: None, model_binding: None, model_routing: None, interaction_mode: None, permission_mode: None,
            require_user_review: None, notify_on_failure: None, defer_when_busy: None,
            defer_retry_seconds: None, failure_threshold: None, enabled: Some(true),
        }, "legacy-one".into(), "sess-pulse-one".into());
        first.created_at = "2026-11-03T17:37:00-05:00".into();
        let mut second = first.clone();
        second.id = "legacy-two".into();
        second.session_id = "sess-pulse-two".into();
        second.created_at = "2026-11-03T17:38:00-05:00".into();
        write_pulses(&paths, &PulseStoreFile {
            schema_version: 3, pulse_seq: 19, ordinal_high_water: 0,
            pulses: vec![second, first],
        }).unwrap();
        let migrated = read_pulses(&paths).unwrap();
        assert_eq!(migrated.pulses.iter().map(|p| (p.id.as_str(), p.ordinal, p.enabled)).collect::<Vec<_>>(),
            vec![("legacy-one", 1, true), ("legacy-two", 2, true)]);
        let persisted = read_pulses(&paths).unwrap();
        assert_eq!(persisted.ordinal_high_water, 2);
        assert_eq!(persisted.pulses[0].session_id, "sess-pulse-one");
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
            run_id: Some("request-one".to_string()), initial_model_id: None, completed_model_id: None,
            failure_code: None, http_status: None,
            summary: None, error: None, defer_reason: None,
        }).unwrap();
        reconcile_interrupted_runs(&paths).unwrap();
        let run = read_runs(&paths).unwrap().runs.remove(0);
        assert_eq!(run.status, PulseRunStatus::Cancelled);
        assert!(run.finished_at.is_some());
        assert_eq!(run.error.as_deref(), Some("Interrupted by application restart"));
    }

    #[test]
    fn per_tick_initial_and_final_model_audit_survives_reload_and_legacy_runs() {
        let (_temp, paths) = paths();
        let run = PulseRun {
            id: "audited-run".to_string(), pulse_id: "pulse-audit".to_string(),
            tick_id: "tick-audit".to_string(), scheduled_at: now(), started_at: Some(now()),
            finished_at: Some(now()), status: PulseRunStatus::Completed,
            run_id: Some("request-audit".to_string()),
            initial_model_id: Some("first-model".to_string()),
            completed_model_id: Some("fallback-model".to_string()),
            failure_code: None, http_status: None,
            summary: Some("Done".to_string()), error: None, defer_reason: None,
        };
        append_run(&paths, run.clone()).unwrap();
        let loaded = read_runs(&paths).unwrap().runs.remove(0);
        assert_eq!(loaded.initial_model_id.as_deref(), Some("first-model"));
        assert_eq!(loaded.completed_model_id.as_deref(), Some("fallback-model"));
        let mut failed = run.clone();
        failed.id = "failed-payment".to_string();
        failed.status = PulseRunStatus::Failed;
        failed.completed_model_id = None;
        failed.failure_code = Some("provider_quota_exhausted".to_string());
        failed.http_status = Some(402);
        failed.error = Some("Pulse turn failed — provider payment required or quota exhausted".to_string());
        append_run(&paths, failed).unwrap();
        let loaded_failure = read_runs(&paths).unwrap().runs.pop().unwrap();
        assert_eq!(loaded_failure.failure_code.as_deref(), Some("provider_quota_exhausted"));
        assert_eq!(loaded_failure.http_status, Some(402));
        let mut legacy = serde_json::to_value(run).unwrap();
        legacy.as_object_mut().unwrap().remove("initialModelId");
        legacy.as_object_mut().unwrap().remove("completedModelId");
        legacy.as_object_mut().unwrap().remove("failureCode");
        legacy.as_object_mut().unwrap().remove("httpStatus");
        let migrated: PulseRun = serde_json::from_value(legacy).unwrap();
        assert_eq!(migrated.initial_model_id, None);
        assert_eq!(migrated.completed_model_id, None);
        assert_eq!(migrated.failure_code, None);
        assert_eq!(migrated.http_status, None);
    }

    #[test]
    fn finished_run_event_observes_both_durable_stores() {
        let (_temp, paths) = paths();
        let runs = PulseRunStoreFile { run_seq: 17, runs: vec![] };
        let pulses = PulseStoreFile {
            schema_version: PULSE_SCHEMA_VERSION, pulse_seq: 29,
            ordinal_high_water: 0, pulses: vec![],
        };
        let mut notified = false;
        persist_finished_run_before_notification(&paths, &runs, &pulses, || {
            assert_eq!(read_runs(&paths).unwrap().run_seq, 17);
            assert_eq!(read_pulses(&paths).unwrap().pulse_seq, 29);
            notified = true;
        }).unwrap();
        assert!(notified);
    }
}
