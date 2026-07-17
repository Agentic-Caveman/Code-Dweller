use crate::{
    commands::CommandResult,
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    inference::{inference_request_is_active, InferenceState},
    paths::CodeDwellerPaths,
    task_board::{emit_board_updated, release_task_binding_inner, TaskBoardState},
    task_board_store::TaskBoardStore,
};
use chrono::Local;
use serde_json::json;
use std::time::Duration;
use tauri::{AppHandle, Manager};

pub(crate) const WATCHDOG_TICK_SECONDS: u64 = 30;
pub(crate) const INFERENCE_EXPECTED_GRACE_SECONDS: i64 = 120;

pub(crate) fn start(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(WATCHDOG_TICK_SECONDS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let _ = sweep(&app);
        }
    });
}

pub(crate) fn sweep(app: &AppHandle) -> CommandResult<usize> {
    let Some(paths) = app.try_state::<CodeDwellerPaths>() else {
        return Ok(0);
    };
    let store = TaskBoardStore::open(paths.inner())?;
    let now_at = Local::now().to_rfc3339();
    let mut interrupted = 0;

    for orphan in store.quarantine_orphan_attempts()? {
        interrupted += 1;
        let active_request_lookup = orphan.request_id.as_deref().is_some_and(|request_id| {
            app.try_state::<InferenceState>().is_some_and(|state| {
                inference_request_is_active(state.inner(), request_id)
            })
        });
        if let Some(request_id) = orphan.request_id.as_deref() {
            crate::inference::inference_cancel_from_app(app, request_id);
        }
        emit_execution_event(
            app,
            paths.inner(),
            &ExecutionEvent {
                event_type: ExecutionEventType::ErrorOccurred,
                payload: json!({
                    "module": "taskWatchdog",
                    "code": "ORPHAN_RUNTIME_QUARANTINED",
                    "task_id": orphan.task_id,
                    "attempt_id": orphan.attempt_id,
                    "run_id": orphan.run_id,
                    "request_id": orphan.request_id,
                    "runtime_substate": orphan.runtime_substate,
                    "inference_expected_at": orphan.inference_expected_at,
                    "request_registered_at": orphan.request_registered_at,
                    "last_token_at": orphan.last_token_at,
                    "active_request_lookup": active_request_lookup,
                    "active_tool_lookup": false,
                    "decision_gate_lookup": false,
                }),
            },
        )?;
    }

    for task_id in store.interrupt_active_tasks_without_attempt()? {
        interrupted += 1;
        emit_execution_event(
            app,
            paths.inner(),
            &ExecutionEvent {
                event_type: ExecutionEventType::ErrorOccurred,
                payload: json!({
                    "module": "taskWatchdog",
                    "code": "ACTIVE_TASK_RUNTIME_MISSING",
                    "task_id": task_id,
                    "attempt_id": null,
                    "run_id": null,
                    "request_id": null,
                    "runtime_substate": null,
                    "inference_expected_at": null,
                    "request_registered_at": null,
                    "last_token_at": null,
                    "active_request_lookup": false,
                    "active_tool_lookup": false,
                    "decision_gate_lookup": false,
                }),
            },
        )?;
    }

    let inference = app.try_state::<InferenceState>();
    for attempt in store.watchdog_candidates()? {
        let matching_request_active = attempt.request_id.as_deref().is_some_and(|request_id| {
            inference
                .as_ref()
                .is_some_and(|state| inference_request_is_active(state.inner(), request_id))
        });
        if matching_request_active {
            continue;
        }
        let Some(diagnostic) = store.watchdog_interrupt_if_missing(
            &attempt.attempt_id,
            false,
            &now_at,
            INFERENCE_EXPECTED_GRACE_SECONDS,
        )? else {
            continue;
        };
        interrupted += 1;
        emit_execution_event(
            app,
            paths.inner(),
            &ExecutionEvent {
                event_type: ExecutionEventType::ErrorOccurred,
                payload: json!({
                    "module": "taskWatchdog",
                    "code": "INFERENCE_OWNER_MISSING",
                    "task_id": diagnostic.task_id,
                    "attempt_id": diagnostic.attempt_id,
                    "run_id": diagnostic.run_id,
                    "request_id": diagnostic.request_id,
                    "runtime_substate": diagnostic.runtime_substate,
                    "inference_expected_at": diagnostic.inference_expected_at,
                    "request_registered_at": diagnostic.request_registered_at,
                    "last_token_at": diagnostic.last_token_at,
                    "active_request_lookup": diagnostic.active_request_lookup,
                    "active_tool_lookup": diagnostic.active_tool_lookup,
                    "decision_gate_lookup": diagnostic.decision_gate_lookup,
                }),
            },
        )?;
        if let Some(board_state) = app.try_state::<TaskBoardState>() {
            let _ = release_task_binding_inner(
                app,
                paths.inner(),
                board_state.inner(),
                &attempt.task_id,
            );
        }
        if let Some(executor) = app.try_state::<crate::task_executor::TaskExecutorState>() {
            executor.untrack_sub_agent(&attempt.task_id);
        }
    }

    if interrupted > 0 {
        emit_board_updated(app, paths.inner())?;
    }
    Ok(interrupted)
}
