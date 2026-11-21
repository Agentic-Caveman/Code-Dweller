use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::{Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{Manager, State};

const MAX_SAMPLE_BYTES: usize = 64 * 1024;
const NATIVE_WATCHDOG_INTERVAL: Duration = Duration::from_millis(500);
const NATIVE_WATCHDOG_TIMEOUT_MS: u32 = 250;
const NATIVE_WATCHDOG_CAPTURE_COOLDOWN: Duration = Duration::from_secs(5);
static UI_LAG_LOG_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontendErrorRecord {
    kind: String,
    occurred_at: String,
    session_id: Option<String>,
    message: String,
    stack: Option<String>,
    component_stack: Option<String>,
    source: Option<String>,
}

#[tauri::command]
pub fn frontend_error_diagnostics_record(
    paths: State<'_, CodeDwellerPaths>,
    record: FrontendErrorRecord,
) -> CommandResult<()> {
    append_frontend_error(paths.inner(), record)
}

fn append_frontend_error(paths: &CodeDwellerPaths, record: FrontendErrorRecord) -> CommandResult<()> {
    let record_bytes = serde_json::to_vec(&record)
        .map_err(|err| CommandError::SerializationFailed(err.to_string()))?;
    if record_bytes.len() > MAX_SAMPLE_BYTES {
        return Err(CommandError::ExecutionLogWriteFailed(format!(
            "frontend exception record exceeded {} bytes",
            MAX_SAMPLE_BYTES
        )));
    }

    fs::create_dir_all(&paths.logs).map_err(|err| {
        CommandError::ExecutionLogWriteFailed(format!(
            "create frontend diagnostics directory {}: {err}",
            paths.logs.display()
        ))
    })?;
    let path = paths.logs.join(format!(
        "frontend-errors-{}.jsonl",
        Local::now().format("%Y-%m-%d")
    ));
    let mut line = serde_json::to_vec(&json!({
        "schemaVersion": 1,
        "backendRecordedAt": Utc::now().to_rfc3339(),
        "record": record,
    }))
    .map_err(|err| CommandError::SerializationFailed(err.to_string()))?;
    line.push(b'\n');

    let _guard = UI_LAG_LOG_LOCK.lock().map_err(|_| {
        CommandError::ExecutionLogWriteFailed("frontend diagnostics writer lock poisoned".into())
    })?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|err| {
            CommandError::ExecutionLogWriteFailed(format!(
                "open frontend diagnostics log {}: {err}",
                path.display()
            ))
        })?;
    file.write_all(&line).map_err(|err| {
        CommandError::ExecutionLogWriteFailed(format!(
            "append frontend diagnostics log {}: {err}",
            path.display()
        ))
    })?;
    Ok(())
}

#[cfg(test)]
mod frontend_error_tests {
    use super::*;

    #[test]
    fn frontend_errors_are_durable_jsonl_with_session_and_component_stack() {
        let root = std::env::temp_dir().join(format!(
            "cd-frontend-errors-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".into(), root.join("project"));
        append_frontend_error(
            &paths,
            FrontendErrorRecord {
                kind: "react-caught".into(),
                occurred_at: "2026-11-02T19:42:00Z".into(),
                session_id: Some("sess-test".into()),
                message: "render broke".into(),
                stack: Some("Error: render broke".into()),
                component_stack: Some("at BrokenMap".into()),
                source: None,
            },
        )
        .unwrap();
        let path = paths.logs.join(format!(
            "frontend-errors-{}.jsonl",
            Local::now().format("%Y-%m-%d")
        ));
        let content = fs::read_to_string(path).unwrap();
        let line: Value = serde_json::from_str(content.trim_end()).unwrap();
        assert_eq!(line["record"]["sessionId"], "sess-test");
        assert_eq!(line["record"]["componentStack"], "at BrokenMap");
        assert_eq!(line["schemaVersion"], 1);
        fs::remove_dir_all(root).unwrap();
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiLagPing {
    pub backend_received_at_ms: i64,
}

#[tauri::command]
pub fn ui_lag_diagnostics_ping() -> UiLagPing {
    UiLagPing {
        backend_received_at_ms: Utc::now().timestamp_millis(),
    }
}

#[tauri::command]
pub fn ui_lag_diagnostics_record(
    paths: State<'_, CodeDwellerPaths>,
    sample: Value,
) -> CommandResult<()> {
    append_ui_lag_sample(paths.inner(), sample)
}

fn append_ui_lag_sample(paths: &CodeDwellerPaths, sample: Value) -> CommandResult<()> {
    let sample_bytes = serde_json::to_vec(&sample)
        .map_err(|err| CommandError::SerializationFailed(err.to_string()))?;
    if sample_bytes.len() > MAX_SAMPLE_BYTES {
        return Err(CommandError::ExecutionLogWriteFailed(format!(
            "UI lag diagnostic sample exceeded {} bytes",
            MAX_SAMPLE_BYTES
        )));
    }

    fs::create_dir_all(&paths.logs).map_err(|err| {
        CommandError::ExecutionLogWriteFailed(format!(
            "create UI lag diagnostics directory {}: {err}",
            paths.logs.display()
        ))
    })?;

    let path = paths.logs.join(format!(
        "ui-lag-{}.jsonl",
        Local::now().format("%Y-%m-%d")
    ));
    let envelope = json!({
        "schemaVersion": 1,
        "backendRecordedAt": Utc::now().to_rfc3339(),
        "sample": sample,
    });
    let mut line = serde_json::to_vec(&envelope)
        .map_err(|err| CommandError::SerializationFailed(err.to_string()))?;
    line.push(b'\n');

    let _guard = UI_LAG_LOG_LOCK.lock().map_err(|_| {
        CommandError::ExecutionLogWriteFailed("UI lag diagnostics writer lock poisoned".into())
    })?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|err| {
            CommandError::ExecutionLogWriteFailed(format!(
                "open UI lag diagnostics log {}: {err}",
                path.display()
            ))
        })?;
    file.write_all(&line).map_err(|err| {
        CommandError::ExecutionLogWriteFailed(format!(
            "append UI lag diagnostics log {}: {err}",
            path.display()
        ))
    })?;
    Ok(())
}

#[cfg(all(windows, debug_assertions))]
pub(crate) fn start_native_window_watchdog(app: &tauri::AppHandle, paths: &CodeDwellerPaths) {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, SEND_MESSAGE_TIMEOUT_FLAGS, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_NULL,
    };

    let Some(window) = app.get_webview_window("main") else {
        eprintln!("[ui-lag-diag] native watchdog skipped: main window missing");
        return;
    };
    let hwnd = match window.hwnd() {
        Ok(hwnd) => hwnd,
        Err(error) => {
            eprintln!("[ui-lag-diag] native watchdog skipped: main window handle: {error}");
            return;
        }
    };
    // HWND wraps a raw pointer, which is not Send. The numeric window handle is
    // process-stable for this window lifetime and is reconstructed on the
    // watchdog thread instead of moving the wrapper across threads.
    let hwnd_value = hwnd.0 as isize;
    let paths = paths.clone();

    if let Err(error) = std::thread::Builder::new()
        .name("ui-hang-watchdog".into())
        .spawn(move || {
            let mut last_capture: Option<Instant> = None;
            let mut last_recovery_capture: Option<Instant> = None;
            let mut hang_started: Option<Instant> = None;
            loop {
                std::thread::sleep(NATIVE_WATCHDOG_INTERVAL);
                let probe_started = Instant::now();
                let mut result = 0usize;
                let hwnd = HWND(hwnd_value as *mut core::ffi::c_void);
                let response = unsafe {
                    SendMessageTimeoutW(
                        hwnd,
                        WM_NULL,
                        WPARAM(0),
                        LPARAM(0),
                        SEND_MESSAGE_TIMEOUT_FLAGS(SMTO_ABORTIFHUNG.0 | SMTO_BLOCK.0),
                        NATIVE_WATCHDOG_TIMEOUT_MS,
                        Some(&mut result),
                    )
                };
                let elapsed = probe_started.elapsed();
                let timed_out = response.0 == 0 && elapsed >= Duration::from_millis(200);

                if timed_out {
                    let started = hang_started.get_or_insert_with(Instant::now);
                    let should_capture = last_capture
                        .map(|at| at.elapsed() >= NATIVE_WATCHDOG_CAPTURE_COOLDOWN)
                        .unwrap_or(true);
                    if should_capture {
                        let sample = json!({
                            "schemaVersion": 1,
                            "capturedAt": Utc::now().to_rfc3339(),
                            "trigger": {
                                "kind": "nativeWindowTimeout",
                                "durationMs": elapsed.as_millis(),
                                "hangAgeMs": started.elapsed().as_millis(),
                            },
                            "source": "nativeWindowWatchdog",
                        });
                        if let Err(error) = append_ui_lag_sample(&paths, sample) {
                            eprintln!("[ui-lag-diag] native watchdog capture failed: {error:?}");
                        }
                        last_capture = Some(Instant::now());
                    }
                    continue;
                }

                if let Some(started) = hang_started.take() {
                    // A busy window may alternate between 250ms timeouts and
                    // successful probes for minutes. Record representative
                    // recoveries, not a disk append for every oscillation.
                    if last_recovery_capture
                        .map(|at| at.elapsed() < NATIVE_WATCHDOG_CAPTURE_COOLDOWN)
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    last_recovery_capture = Some(Instant::now());
                    let sample = json!({
                        "schemaVersion": 1,
                        "capturedAt": Utc::now().to_rfc3339(),
                        "trigger": {
                            "kind": "nativeWindowRecovered",
                            "hangDurationMs": started.elapsed().as_millis(),
                            "probeDurationMs": elapsed.as_millis(),
                        },
                        "source": "nativeWindowWatchdog",
                    });
                    if let Err(error) = append_ui_lag_sample(&paths, sample) {
                        eprintln!("[ui-lag-diag] native watchdog recovery capture failed: {error:?}");
                    }
                }
            }
        })
    {
        eprintln!("[ui-lag-diag] native watchdog thread failed to start: {error}");
    }
}

#[cfg(not(all(windows, debug_assertions)))]
pub(crate) fn start_native_window_watchdog(_app: &tauri::AppHandle, _paths: &CodeDwellerPaths) {}
