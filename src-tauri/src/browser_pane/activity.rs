//! Browser tool usage is session-owned, regardless of whether a Browser panel
//! is open. These transitions drive the existing browser icon in every view.
use serde::Serialize;
use std::{collections::HashMap, sync::{Mutex, OnceLock}};
use tauri::{AppHandle, Emitter};

pub const CHANGED_EVENT: &str = "browser-activity-changed";

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserActivity {
    pub session_id: String,
    pub active_calls: u32,
    pub used: bool,
    pub last_error: Option<String>,
}

static ACTIVITY: OnceLock<Mutex<HashMap<String, BrowserActivity>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<String, BrowserActivity>> {
    ACTIVITY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn update(session_id: &str, mutate: impl FnOnce(&mut BrowserActivity)) -> BrowserActivity {
    let mut records = registry().lock().unwrap_or_else(|poison| poison.into_inner());
    let record = records.entry(session_id.to_string()).or_insert_with(|| BrowserActivity {
        session_id: session_id.to_string(), ..Default::default()
    });
    mutate(record);
    record.clone()
}

#[tauri::command]
pub fn browser_activity_snapshot() -> Vec<BrowserActivity> {
    registry().lock().unwrap_or_else(|poison| poison.into_inner()).values().cloned().collect()
}

pub(crate) fn is_busy(session_id: &str) -> bool {
    registry().lock().unwrap_or_else(|poison| poison.into_inner())
        .get(session_id).is_some_and(|record| record.active_calls > 0)
}

pub struct BrowserUseGuard {
    app: AppHandle,
    session_id: String,
}

impl BrowserUseGuard {
    pub fn start(app: &AppHandle, session_id: &str) -> Self {
        let current = update(session_id, |record| {
            record.active_calls = record.active_calls.saturating_add(1);
            record.used = true;
        });
        let _ = app.emit(CHANGED_EVENT, current);
        Self { app: app.clone(), session_id: session_id.to_string() }
    }

    pub fn report_error(&self, error: &str) {
        // Network errors and normal page-interaction failures are actionable
        // tool results, not persistent Browser-health alerts.
        if !unrecoverable_browser_failure(error) { return; }
        let current = update(&self.session_id, |record| {
            record.last_error = Some(error.to_string());
        });
        let _ = self.app.emit(CHANGED_EVENT, current);
    }

    pub fn report_success(&self) {
        let current = update(&self.session_id, |record| {
            record.last_error = None;
        });
        let _ = self.app.emit(CHANGED_EVENT, current);
    }
}

fn unrecoverable_browser_failure(error: &str) -> bool {
    ["browser pane not open", "window main missing", "invalid HWND", "CreateCoreWebView2",
     "DComposition", "CapturePreview", "timed out waiting for WebView2", "ui thread:",
     "native host", "composition controller:", "Page.captureScreenshot"]
        .iter().any(|fragment| error.contains(fragment))
}

impl Drop for BrowserUseGuard {
    fn drop(&mut self) {
        let current = update(&self.session_id, |record| {
            record.active_calls = record.active_calls.saturating_sub(1);
        });
        let _ = self.app.emit(CHANGED_EVENT, current.clone());
        if current.active_calls == 0 {
            // Stop offscreen composition between tool calls. The next tool
            // revives the same tabs; visible user panes are never parked.
            super::park_background_pane(&self.app, &self.session_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_native_failures_need_browser_attention() {
        assert!(unrecoverable_browser_failure("CapturePreview: operation aborted"));
        assert!(unrecoverable_browser_failure("window main missing"));
        assert!(!unrecoverable_browser_failure("Website address could not be resolved"));
        assert!(!unrecoverable_browser_failure("browser click failed: element not found"));
    }

    #[test]
    fn per_owner_activity_can_return_to_used_without_changing_another_owner() {
        let first = "pulse-test-activity-one";
        let second = "pulse-test-activity-two";
        update(first, |record| { record.used = true; record.active_calls = 2; });
        update(second, |record| { record.used = true; record.active_calls = 1; });
        let first_after = update(first, |record| { record.active_calls -= 2; });
        let second_after = registry().lock().unwrap().get(second).unwrap().clone();
        assert!(first_after.used);
        assert_eq!(first_after.active_calls, 0);
        assert_eq!(second_after.active_calls, 1);
    }
}
