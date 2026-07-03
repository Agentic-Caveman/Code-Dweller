use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write},
    path::Path,
};
use tauri::{AppHandle, State};

const HINTS_FILE: &str = "hints.json";
const HINT_IDS: &[&str] = &[
    "task_board_opened",
    "model_loaded",
    "task_completed",
    "context_compact",
    "frontier_connected",
    "autonomous_enabled",
    "incognito_enabled",
    "session_deleted",
];

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HintRecord {
    enabled: bool,
    fired: bool,
    fired_at: Option<String>,
    dismissed_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HintsFile {
    version: u32,
    global_enabled: bool,
    hints: BTreeMap<String, HintRecord>,
    updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HintStateSnapshot {
    global_enabled: bool,
    hints: BTreeMap<String, HintRecord>,
    path: String,
    data_root: String,
    atomic_write: bool,
    updated_at: String,
}

#[tauri::command]
pub fn hints_get_state(paths: State<'_, CodeDwellerPaths>) -> CommandResult<HintStateSnapshot> {
    read_snapshot(&paths)
}

#[tauri::command]
pub fn hints_mark_fired(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    hint_id: String,
    source: Option<String>,
) -> CommandResult<HintStateSnapshot> {
    validate_hint_id(&hint_id)?;
    let snapshot = update_hints(&paths, |file| {
        let record = ensure_hint(file, &hint_id);
        record.fired = true;
        record.fired_at.get_or_insert_with(now);
    })?;
    emit_execution_event(
        &app,
        &paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::HintTriggered,
            payload: json!({
                "hintId": hint_id,
                "source": source.unwrap_or_else(|| "hint-engine".to_string()),
            }),
        },
    )?;
    Ok(snapshot)
}

#[tauri::command]
pub fn hints_dismiss(
    paths: State<'_, CodeDwellerPaths>,
    hint_id: String,
) -> CommandResult<HintStateSnapshot> {
    validate_hint_id(&hint_id)?;
    update_hints(&paths, |file| {
        let stamp = now();
        let record = ensure_hint(file, &hint_id);
        record.fired = true;
        record.fired_at.get_or_insert_with(|| stamp.clone());
        record.dismissed_at = Some(stamp);
    })
}

#[tauri::command]
pub fn hints_disable_all(paths: State<'_, CodeDwellerPaths>) -> CommandResult<HintStateSnapshot> {
    disable_all_inner(&paths)
}

#[tauri::command]
pub fn hints_set_global_enabled(
    paths: State<'_, CodeDwellerPaths>,
    enabled: bool,
) -> CommandResult<HintStateSnapshot> {
    update_hints(&paths, |file| {
        file.global_enabled = enabled;
        for hint_id in HINT_IDS {
            ensure_hint(file, hint_id).enabled = enabled;
        }
    })
}

#[tauri::command]
pub fn hints_reset_all(paths: State<'_, CodeDwellerPaths>) -> CommandResult<HintStateSnapshot> {
    reset_all_inner(&paths)
}

#[tauri::command]
pub fn default_record() -> HintRecord {
    HintRecord {
        enabled: true,
        fired: false,
        fired_at: None,
        dismissed_at: None,
    }
}

fn default_hints_file() -> HintsFile {
    let mut hints = BTreeMap::new();
    for hint_id in HINT_IDS {
        hints.insert((*hint_id).to_string(), default_record());
    }
    HintsFile {
        version: 1,
        global_enabled: true,
        hints,
        updated_at: now(),
    }
}

fn now() -> String {
    Local::now().to_rfc3339()
}

fn hints_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.config.join(HINTS_FILE)
}

fn validate_hint_id(hint_id: &str) -> CommandResult<()> {
    if HINT_IDS.iter().any(|known| known == &hint_id) {
        Ok(())
    } else {
        Err(CommandError::ToolFailed(format!(
            "unknown hint id: {hint_id}"
        )))
    }
}

fn ensure_hint<'a>(file: &'a mut HintsFile, hint_id: &str) -> &'a mut HintRecord {
    file.hints
        .entry(hint_id.to_string())
        .or_insert_with(default_record)
}

fn read_hints(paths: &CodeDwellerPaths) -> CommandResult<HintsFile> {
    let path = hints_path(paths);
    let mut file = if path.is_file() {
        let raw = fs::read_to_string(&path)
            .map_err(|error| CommandError::ToolFailed(format!("read hints: {error}")))?;
        parse_hints_document(&raw)
            .map_err(|error| CommandError::ToolFailed(format!("parse hints: {error}")))?
    } else {
        default_hints_file()
    };
    for hint_id in HINT_IDS {
        ensure_hint(&mut file, hint_id);
    }
    Ok(file)
}

/// Electron's legacy `config/hints.json` array record. Only the fields needed to
/// preserve state during migration are read.
#[derive(Debug, Deserialize)]
struct ElectronHintRecord {
    id: String,
    #[serde(default)]
    fired: bool,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_true() -> bool {
    true
}

/// Parse a hints document, accepting both the canonical Tauri object schema and
/// Electron's legacy array schema. The array form is normalized into the object
/// form, preserving each hint's `fired`/`enabled` state.
fn parse_hints_document(raw: &str) -> Result<HintsFile, serde_json::Error> {
    if let Ok(file) = serde_json::from_str::<HintsFile>(raw) {
        return Ok(file);
    }
    let records = serde_json::from_str::<Vec<ElectronHintRecord>>(raw)?;
    let mut hints = BTreeMap::new();
    for record in records {
        hints.insert(
            record.id,
            HintRecord {
                enabled: record.enabled,
                fired: record.fired,
                fired_at: None,
                dismissed_at: None,
            },
        );
    }
    Ok(HintsFile {
        version: 1,
        global_enabled: true,
        hints,
        updated_at: now(),
    })
}

/// First-run bootstrap seeder for config/hints.json. Creates the canonical
/// object-schema file if missing. If the file is an Electron-format array, it is
/// migrated in place to the object schema (preserving fired/enabled state). An
/// existing object file or an unrecognized/invalid file is left untouched.
/// Returns whether the file was written.
pub(crate) fn ensure_hints_file(paths: &CodeDwellerPaths) -> CommandResult<bool> {
    let path = hints_path(paths);
    if !path.is_file() {
        let mut file = default_hints_file();
        write_hints(paths, &mut file)?;
        return Ok(true);
    }
    let raw = fs::read_to_string(&path)
        .map_err(|error| CommandError::ToolFailed(format!("read hints: {error}")))?;
    if serde_json::from_str::<HintsFile>(&raw).is_ok() {
        return Ok(false); // already canonical object schema
    }
    // Object parse failed above, so a successful parse here is the Electron
    // array form being normalized to the object schema.
    if let Ok(mut migrated) = parse_hints_document(&raw) {
        for hint_id in HINT_IDS {
            ensure_hint(&mut migrated, hint_id);
        }
        write_hints(paths, &mut migrated)?;
        return Ok(true);
    }
    // Unrecognized or invalid JSON: never overwrite (data-loss rule).
    Ok(false)
}

fn write_hints(paths: &CodeDwellerPaths, file: &mut HintsFile) -> CommandResult<bool> {
    fs::create_dir_all(&paths.config)
        .map_err(|error| CommandError::ToolFailed(format!("create hints dir: {error}")))?;
    file.updated_at = now();
    let path = hints_path(paths);
    let stamp = Local::now().format("%Y%m%d%H%M%S%3f").to_string();
    let temp_path = paths.config.join(format!("{HINTS_FILE}.tmp-{stamp}"));
    let body = serde_json::to_vec_pretty(file)
        .map_err(|error| CommandError::ToolFailed(format!("serialize hints: {error}")))?;
    let mut temp_file = File::create_new(&temp_path)
        .map_err(|error| CommandError::ToolFailed(format!("create temp hints: {error}")))?;
    temp_file
        .write_all(&body)
        .map_err(|error| CommandError::ToolFailed(format!("write temp hints: {error}")))?;
    temp_file
        .sync_all()
        .map_err(|error| CommandError::ToolFailed(format!("sync temp hints: {error}")))?;
    drop(temp_file);
    replace_file_atomically(&temp_path, &path)
        .map_err(|error| CommandError::ToolFailed(format!("commit hints: {error}")))?;
    Ok(path.is_file() && !temp_path.exists())
}

fn snapshot_from_file(
    paths: &CodeDwellerPaths,
    file: HintsFile,
    atomic_write: bool,
) -> HintStateSnapshot {
    HintStateSnapshot {
        global_enabled: file.global_enabled,
        hints: file.hints,
        path: hints_path(paths).to_string_lossy().to_string(),
        data_root: paths.data_root.to_string_lossy().to_string(),
        atomic_write,
        updated_at: file.updated_at,
    }
}

fn read_snapshot(paths: &CodeDwellerPaths) -> CommandResult<HintStateSnapshot> {
    let mut file = read_hints(paths)?;
    let atomic_write = if hints_path(paths).is_file() {
        true
    } else {
        write_hints(paths, &mut file)?
    };
    Ok(snapshot_from_file(paths, file, atomic_write))
}

fn update_hints<F>(paths: &CodeDwellerPaths, mutate: F) -> CommandResult<HintStateSnapshot>
where
    F: FnOnce(&mut HintsFile),
{
    let mut file = read_hints(paths)?;
    mutate(&mut file);
    let atomic_write = write_hints(paths, &mut file)?;
    Ok(snapshot_from_file(paths, file, atomic_write))
}

fn disable_all_inner(paths: &CodeDwellerPaths) -> CommandResult<HintStateSnapshot> {
    update_hints(paths, |file| {
        file.global_enabled = false;
        for hint_id in HINT_IDS {
            ensure_hint(file, hint_id).enabled = false;
        }
    })
}

fn reset_all_inner(paths: &CodeDwellerPaths) -> CommandResult<HintStateSnapshot> {
    let mut file = default_hints_file();
    let atomic_write = write_hints(paths, &mut file)?;
    Ok(snapshot_from_file(paths, file, atomic_write))
}

#[cfg(windows)]
fn replace_file_atomically(temp_path: &Path, target_path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    unsafe extern "system" {
        fn MoveFileExW(
            existing_file_name: *const u16,
            new_file_name: *const u16,
            flags: u32,
        ) -> i32;
    }

    let temp_path_wide = temp_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let target_path_wide = target_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let replaced = unsafe {
        MoveFileExW(
            temp_path_wide.as_ptr(),
            target_path_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if replaced == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file_atomically(temp_path: &Path, target_path: &Path) -> io::Result<()> {
    fs::rename(temp_path, target_path)
}
