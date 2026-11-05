use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::{Duration as ChronoDuration, Local};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    sync::{atomic::{AtomicBool, Ordering}, Mutex, OnceLock},
    thread,
    time::Duration,
};
use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

const LOOP_SCHEMA_VERSION: u32 = 1;
const LOOP_SCHEDULER_TICK_SECONDS: u64 = 15;

#[derive(Default)]
pub struct SessionLoopState {
    running: Mutex<HashSet<String>>,
    scheduler_started: AtomicBool,
}

static SESSION_LOOP_STORE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn store_lock() -> &'static Mutex<()> {
    SESSION_LOOP_STORE_LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLoop {
    pub id: String,
    pub session_id: String,
    pub prompt: String,
    pub interval_count: u32,
    pub interval_unit: String,
    pub interval_seconds: u64,
    pub enabled: bool,
    pub next_run_at: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLoopCreateInput {
    pub session_id: String,
    pub prompt: String,
    pub interval_count: u32,
    pub interval_unit: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLoopMutationResult {
    pub ok: bool,
    pub loop_id: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionLoopStore {
    schema_version: u32,
    loops: Vec<SessionLoop>,
}

#[tauri::command]
pub fn session_loop_create(
    paths: State<'_, CodeDwellerPaths>,
    _state: State<'_, SessionLoopState>,
    input: SessionLoopCreateInput,
) -> CommandResult<SessionLoopMutationResult> {
    let _guard = store_lock().lock().unwrap();
    if input.session_id.trim().is_empty() || !crate::sessions::session_exists(paths.inner(), &input.session_id) {
        return Ok(failed("owning session not found"));
    }
    let prompt = input.prompt.trim();
    if prompt.is_empty() { return Ok(failed("prompt required")); }
    let interval_seconds = interval_seconds(input.interval_count, &input.interval_unit)?;
    let timestamp = now();
    let record = SessionLoop {
        id: format!("loop-{}", Uuid::new_v4()),
        session_id: input.session_id,
        prompt: prompt.to_string(),
        interval_count: input.interval_count.max(1),
        interval_unit: input.interval_unit,
        interval_seconds,
        enabled: true,
        next_run_at: (Local::now() + ChronoDuration::seconds(interval_seconds as i64)).to_rfc3339(),
        created_at: timestamp.clone(),
        updated_at: timestamp,
    };
    let id = record.id.clone();
    let mut store = read_store(&paths)?;
    store.loops.push(record);
    write_store(&paths, &store)?;
    Ok(SessionLoopMutationResult { ok: true, loop_id: Some(id), reason: None })
}

#[tauri::command]
pub fn session_loop_list(
    paths: State<'_, CodeDwellerPaths>,
    _state: State<'_, SessionLoopState>,
    session_id: String,
) -> CommandResult<Vec<SessionLoop>> {
    let _guard = store_lock().lock().unwrap();
    let mut loops = read_store(&paths)?.loops.into_iter().filter(|record| record.session_id == session_id).collect::<Vec<_>>();
    loops.sort_by(|left, right| left.created_at.cmp(&right.created_at));
    Ok(loops)
}

#[tauri::command]
pub fn session_loop_stop(
    paths: State<'_, CodeDwellerPaths>,
    _state: State<'_, SessionLoopState>,
    session_id: String,
    loop_id: String,
) -> CommandResult<SessionLoopMutationResult> {
    let _guard = store_lock().lock().unwrap();
    let mut store = read_store(&paths)?;
    let before = store.loops.len();
    store.loops.retain(|record| !(record.session_id == session_id && record.id == loop_id));
    if store.loops.len() == before { return Ok(failed("no matching loop in this session")); }
    write_store(&paths, &store)?;
    Ok(SessionLoopMutationResult { ok: true, loop_id: Some(loop_id), reason: None })
}

pub(crate) fn start_scheduler(app: &AppHandle) {
    let state = app.state::<SessionLoopState>();
    if state.scheduler_started.swap(true, Ordering::SeqCst) { return; }
    if let Some(paths) = app.try_state::<CodeDwellerPaths>() {
        let _guard = store_lock().lock().unwrap();
        let _ = read_store(paths.inner());
    }
    let app = app.clone();
    thread::spawn(move || loop {
        thread::sleep(Duration::from_secs(LOOP_SCHEDULER_TICK_SECONDS));
        let state = app.state::<SessionLoopState>();
        let Ok(_guard) = store_lock().lock() else { continue; };
        let paths = app.state::<CodeDwellerPaths>();
        let _ = run_due(&app, paths.inner(), state.inner());
    });
}

fn run_due(app: &AppHandle, paths: &CodeDwellerPaths, state: &SessionLoopState) -> CommandResult<()> {
    let mut store = read_store(paths)?;
    let timestamp = Local::now();
    let due = store.loops.iter_mut().find(|record| {
        record.enabled
            && chrono::DateTime::parse_from_rfc3339(&record.next_run_at).ok().is_some_and(|next| next <= timestamp)
            && !state.running.lock().unwrap().contains(&record.id)
    });
    let Some(record) = due else { return Ok(()); };
    record.next_run_at = (timestamp + ChronoDuration::seconds(record.interval_seconds as i64)).to_rfc3339();
    record.updated_at = now();
    let record = record.clone();
    write_store(paths, &store)?;
    state.running.lock().unwrap().insert(record.id.clone());
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = crate::automation_turn::run_session_turn(&app, &record.session_id, record.prompt, None).await;
        if let Some(state) = app.try_state::<SessionLoopState>() {
            state.running.lock().unwrap().remove(&record.id);
        }
    });
    Ok(())
}

fn interval_seconds(count: u32, unit: &str) -> CommandResult<u64> {
    let multiplier = match unit {
        "minutes" => 60,
        "hours" => 3600,
        "days" => 86400,
        _ => return Err(CommandError::InvalidInput("invalid loop interval unit".to_string())),
    };
    Ok(u64::from(count.max(1)) * multiplier)
}
fn store_path(paths: &CodeDwellerPaths) -> std::path::PathBuf { paths.data_root.join("session-loops.json") }
fn read_store_raw(paths: &CodeDwellerPaths) -> CommandResult<SessionLoopStore> {
    let path = store_path(paths);
    if !path.exists() { return Ok(SessionLoopStore { schema_version: LOOP_SCHEMA_VERSION, loops: Vec::new() }); }
    let body = fs::read_to_string(&path).map_err(|error| CommandError::SessionFailed(format!("read session loops: {error}")))?;
    serde_json::from_str(&body).map_err(|error| CommandError::SessionFailed(format!("parse session loops: {error}")))
}
fn read_store(paths: &CodeDwellerPaths) -> CommandResult<SessionLoopStore> {
    let mut store = read_store_raw(paths)?;
    let before = store.loops.len();
    store.loops.retain(|record| crate::sessions::session_exists(paths, &record.session_id));
    if store.loops.len() != before { write_store(paths, &store)?; }
    Ok(store)
}

pub(crate) fn retire_session_loops(paths: &CodeDwellerPaths, session_id: &str) -> CommandResult<usize> {
    if session_id.trim().is_empty() { return Ok(0); }
    let _guard = store_lock().lock().unwrap();
    let mut store = read_store_raw(paths)?;
    let before = store.loops.len();
    store.loops.retain(|record| record.session_id != session_id);
    let retired = before.saturating_sub(store.loops.len());
    if retired > 0 { write_store(paths, &store)?; }
    Ok(retired)
}
fn write_store(paths: &CodeDwellerPaths, store: &SessionLoopStore) -> CommandResult<()> {
    let target = store_path(paths);
    let temp = paths.data_root.join(format!("session-loops.json.tmp-{}", Uuid::new_v4()));
    fs::write(&temp, serde_json::to_vec_pretty(store).map_err(|error| CommandError::SessionFailed(format!("serialize session loops: {error}")))?).map_err(|error| CommandError::SessionFailed(format!("write session loops: {error}")))?;
    if target.exists() { fs::remove_file(&target).map_err(|error| CommandError::SessionFailed(format!("replace session loops: {error}")))?; }
    fs::rename(&temp, &target).map_err(|error| CommandError::SessionFailed(format!("commit session loops: {error}")))
}
fn failed(reason: &str) -> SessionLoopMutationResult { SessionLoopMutationResult { ok: false, loop_id: None, reason: Some(reason.to_string()) } }
fn now() -> String { Local::now().to_rfc3339() }

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> (tempfile::TempDir, CodeDwellerPaths) {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::create_dir_all(&source).unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            source,
        );
        fs::create_dir_all(&paths.data_root).unwrap();
        (temp, paths)
    }

    #[test]
    fn loop_store_is_session_local_and_restart_durable() {
        let (_temp, paths) = paths();
        crate::sessions::ensure_session(&paths, "sess-loop-a", "A").unwrap();
        crate::sessions::ensure_session(&paths, "sess-loop-b", "B").unwrap();
        let timestamp = now();
        write_store(&paths, &SessionLoopStore {
            schema_version: LOOP_SCHEMA_VERSION,
            loops: vec![
                SessionLoop { id: "loop-a".to_string(), session_id: "sess-loop-a".to_string(), prompt: "A".to_string(), interval_count: 1, interval_unit: "minutes".to_string(), interval_seconds: 60, enabled: true, next_run_at: timestamp.clone(), created_at: timestamp.clone(), updated_at: timestamp.clone() },
                SessionLoop { id: "loop-b".to_string(), session_id: "sess-loop-b".to_string(), prompt: "B".to_string(), interval_count: 1, interval_unit: "hours".to_string(), interval_seconds: 3600, enabled: true, next_run_at: timestamp.clone(), created_at: timestamp.clone(), updated_at: timestamp },
            ],
        }).unwrap();
        let restarted = read_store(&paths).unwrap();
        assert_eq!(restarted.loops.len(), 2);
        assert_eq!(restarted.loops.iter().filter(|record| record.session_id == "sess-loop-a").count(), 1);
        assert_eq!(restarted.loops.iter().find(|record| record.id == "loop-a").unwrap().prompt, "A");
    }

    fn loop_record(id: &str, session_id: &str) -> SessionLoop {
        let timestamp = now();
        SessionLoop {
            id: id.to_string(),
            session_id: session_id.to_string(),
            prompt: format!("prompt-{id}"),
            interval_count: 1,
            interval_unit: "minutes".to_string(),
            interval_seconds: 60,
            enabled: true,
            next_run_at: timestamp.clone(),
            created_at: timestamp.clone(),
            updated_at: timestamp,
        }
    }

    #[test]
    fn deleting_session_a_retires_only_a_loops() {
        let (_temp, paths) = paths();
        crate::sessions::ensure_session(&paths, "sess-loop-a", "A").unwrap();
        crate::sessions::ensure_session(&paths, "sess-loop-b", "B").unwrap();
        write_store(&paths, &SessionLoopStore {
            schema_version: LOOP_SCHEMA_VERSION,
            loops: vec![loop_record("loop-a", "sess-loop-a"), loop_record("loop-b", "sess-loop-b")],
        }).unwrap();

        let sidecar = crate::sidecar::LlamaSidecarState::default();
        assert!(crate::sessions::delete_owned_session(&paths, &sidecar, "sess-loop-a").unwrap());

        let remaining = read_store(&paths).unwrap();
        assert_eq!(remaining.loops.len(), 1);
        assert_eq!(remaining.loops[0].session_id, "sess-loop-b");
    }

    #[test]
    fn deleting_all_sessions_retires_all_associated_loops() {
        let (_temp, paths) = paths();
        crate::sessions::ensure_session(&paths, "sess-loop-a", "A").unwrap();
        crate::sessions::ensure_session(&paths, "sess-loop-b", "B").unwrap();
        write_store(&paths, &SessionLoopStore {
            schema_version: LOOP_SCHEMA_VERSION,
            loops: vec![loop_record("loop-a", "sess-loop-a"), loop_record("loop-b", "sess-loop-b")],
        }).unwrap();

        let sidecar = crate::sidecar::LlamaSidecarState::default();
        assert!(crate::sessions::delete_owned_session(&paths, &sidecar, "sess-loop-a").unwrap());
        assert!(crate::sessions::delete_owned_session(&paths, &sidecar, "sess-loop-b").unwrap());

        assert!(read_store(&paths).unwrap().loops.is_empty());
    }

    #[test]
    fn persisted_orphan_is_pruned_instead_of_being_retried_forever() {
        let (_temp, paths) = paths();
        crate::sessions::ensure_session(&paths, "sess-loop-live", "Live").unwrap();
        write_store(&paths, &SessionLoopStore {
            schema_version: LOOP_SCHEMA_VERSION,
            loops: vec![
                loop_record("loop-live", "sess-loop-live"),
                loop_record("loop-orphan", "sess-loop-missing"),
            ],
        }).unwrap();

        let reconciled = read_store(&paths).unwrap();
        assert_eq!(reconciled.loops.len(), 1);
        assert_eq!(reconciled.loops[0].id, "loop-live");
    }
}
