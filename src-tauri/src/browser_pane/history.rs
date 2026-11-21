//! Minimal, session-owned browser tab restoration. WebView2's profile persists
//! cookies, not which tabs were open; remember safe navigation addresses
//! separately so an Amber browser does not reopen as about:blank on restart.
use crate::paths::CodeDwellerPaths;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};

const MAX_TABS: usize = 32;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SavedTabs {
    pub tabs: Vec<String>,
    pub active_index: Option<usize>,
}

fn location(paths: &CodeDwellerPaths, pane_id: &str) -> PathBuf {
    let digest = format!("{:x}", Sha256::digest(pane_id.as_bytes()));
    paths.data_root.join("browser-profile").join("session-tabs").join(format!("{digest}.json"))
}

fn resumable_url(url: &str) -> bool {
    if url.len() > 2048 { return false; }
    let Ok(parsed) = url.parse::<tauri::Url>() else { return false };
    matches!(parsed.scheme(), "https" | "http")
        && parsed.host_str().is_some()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && !matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "::1"))
}

pub(crate) fn save(paths: &CodeDwellerPaths, pane_id: &str, state: &SavedTabs) -> Result<(), String> {
    let target = location(paths, pane_id);
    let active_url = state.active_index.and_then(|index| state.tabs.get(index));
    let tabs = state.tabs.iter().filter(|url| resumable_url(url))
        .take(MAX_TABS).cloned().collect::<Vec<_>>();
    let filtered = SavedTabs {
        active_index: active_url.and_then(|url| tabs.iter().position(|saved| saved == url)),
        tabs,
    };
    let encoded = serde_json::to_vec(&filtered).map_err(|e| format!("encode browser tabs: {e}"))?;
    let parent = target.parent().ok_or("browser state location missing parent")?;
    fs::create_dir_all(parent).map_err(|e| format!("create browser state folder: {e}"))?;
    // Never write screenshot pixels or page content into tab state.
    let temporary = target.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    fs::write(&temporary, encoded).map_err(|e| format!("write browser tabs: {e}"))?;
    if let Err(error) = fs::rename(&temporary, &target) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("commit browser tabs: {error}"));
    }
    Ok(())
}

pub(crate) fn load(paths: &CodeDwellerPaths, pane_id: &str) -> Result<Option<SavedTabs>, String> {
    match fs::read(location(paths, pane_id)) {
        Ok(bytes) => {
            let mut state: SavedTabs = serde_json::from_slice(&bytes)
                .map_err(|e| format!("decode browser tabs: {e}"))?;
            state.tabs.retain(|url| resumable_url(url));
            state.tabs.truncate(MAX_TABS);
            if state.active_index.is_some_and(|index| index >= state.tabs.len()) {
                state.active_index = state.tabs.len().checked_sub(1);
            }
            Ok(Some(state))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // Only the pre-persistence Pulse browser needs legacy log recovery.
            // A newly opened ordinary browser must not scan historical logs.
            Ok(pane_id.starts_with("sess-pulse-")
                .then(|| last_captured_url(paths, pane_id)).flatten().map(|url| SavedTabs {
                tabs: vec![url], active_index: Some(0),
            }))
        }
        Err(error) => Err(format!("read browser tabs: {error}")),
    }
}

// Existing Pulse screenshots predate browser-tab persistence. Their logged
// source URL gives one evidence-backed recovery destination, without guessing
// from chat prose or opening a second browser. Only used when no state exists.
fn last_captured_url(paths: &CodeDwellerPaths, pane_id: &str) -> Option<String> {
    use std::io::{BufRead, BufReader, Seek, SeekFrom};
    const MAX_SCAN_BYTES: u64 = 32 * 1024 * 1024;
    let mut files = fs::read_dir(&paths.logs).ok()?.filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.file_name().and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("execution-") && name.ends_with(".log")))
        .collect::<Vec<_>>();
    files.sort_by(|a, b| b.cmp(a));
    for path in files.into_iter().take(4) {
        let Ok(mut file) = fs::File::open(path) else { continue };
        let length = file.metadata().ok().map(|info| info.len()).unwrap_or(0);
        if length > MAX_SCAN_BYTES && file.seek(SeekFrom::Start(length - MAX_SCAN_BYTES)).is_err() {
            continue;
        }
        let mut last = None;
        let mut reader = BufReader::new(file);
        if length > MAX_SCAN_BYTES {
            // The bounded tail may start midway through a JSON line.
            let mut partial = String::new();
            let _ = reader.read_line(&mut partial);
        }
        for line in reader.lines().map_while(Result::ok) {
            if !line.contains("browserScreenshotCaptured") || !line.contains(pane_id) { continue; }
            let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
            if event.get("sessionId").and_then(serde_json::Value::as_str) != Some(pane_id)
                || event.get("type").and_then(serde_json::Value::as_str) != Some("browserScreenshotCaptured") { continue; }
            if let Some(url) = event.get("url").and_then(serde_json::Value::as_str)
                .filter(|url| resumable_url(url)) { last = Some(url.to_string()); }
        }
        if last.is_some() { return last; }
    }
    None
}

pub(crate) fn forget(paths: &CodeDwellerPaths, pane_id: &str) -> Result<(), String> {
    match fs::remove_file(location(paths, pane_id)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("delete browser tabs: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_restore_separately_without_restoring_unsafe_addresses() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(root.path().join("data"), "test".into(), root.path().into());
        save(&paths, "sess-pulse-one", &SavedTabs {
            tabs: vec!["file:///C:/secrets".into(), "https://agenticcaveman.com/".into()],
            active_index: Some(1),
        }).unwrap();
        let restored = load(&paths, "sess-pulse-one").unwrap().unwrap();
        assert_eq!(restored.tabs, vec!["https://agenticcaveman.com/"]);
        assert_eq!(restored.active_index, Some(0));
        save(&paths, "sess-pulse-one", &SavedTabs {
            tabs: vec!["https://new.example/".into()], active_index: Some(0),
        }).unwrap();
        assert_eq!(load(&paths, "sess-pulse-one").unwrap().unwrap().tabs,
            vec!["https://new.example/"]);
        assert!(load(&paths, "sess-pulse-two").unwrap().is_none());
        forget(&paths, "sess-pulse-one").unwrap();
        assert!(load(&paths, "sess-pulse-one").unwrap().is_none());
    }

    #[test]
    fn old_pulse_uses_actual_screenshot_source_only_when_no_saved_state_exists() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(root.path().join("data"), "test".into(), root.path().into());
        fs::create_dir_all(&paths.logs).unwrap();
        fs::write(paths.logs.join("execution-2026-11-03.log"), [
            serde_json::json!({"type":"browserScreenshotCaptured","sessionId":"sess-pulse-one","url":"https://agenticcaveman.com/"}).to_string(),
            serde_json::json!({"type":"browserScreenshotCaptured","sessionId":"sess-pulse-two","url":"https://unrelated.com/"}).to_string(),
        ].join("\n")).unwrap();
        assert_eq!(load(&paths, "sess-pulse-one").unwrap().unwrap().tabs,
            vec!["https://agenticcaveman.com/"]);
        save(&paths, "sess-pulse-one", &SavedTabs::default()).unwrap();
        assert!(load(&paths, "sess-pulse-one").unwrap().unwrap().tabs.is_empty());
    }
}
