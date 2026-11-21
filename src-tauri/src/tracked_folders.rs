//! F7.5 tracked-folder composition.
//!
//! Tracked folders are Main-session-owned read context. They stay outside the
//! F7 source-workspace graph and never create write/cwd/integration authority.

use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};
use tauri::State;

const TRACKED_FOLDER_SCHEMA_VERSION: u32 = 1;
const TRACKED_FOLDER_DELETE_INTENT_SCHEMA_VERSION: u32 = 1;
const MAX_TRACKED_FOLDERS: usize = 8;
const MAX_DIRECTORY_ENTRIES: usize = 500;
const MAX_READ_BYTES: u64 = 1024 * 1024;
const MAX_READ_LINES: usize = 4000;
const MAX_SEARCH_RESULTS: usize = 200;
const MAX_SEARCH_FILES: usize = 5000;
const MAX_SEARCH_BYTES: u64 = 32 * 1024 * 1024;

static COMPOSITION_LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();

#[cfg(test)]
#[derive(Clone)]
struct ContentAccessTestPause {
    session_id: String,
    admitted: std::sync::mpsc::Sender<()>,
    resume: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
}

#[cfg(test)]
impl ContentAccessTestPause {
    fn wait(&self) {
        self.admitted
            .send(())
            .expect("test admission receiver dropped");
        self.resume
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("timed out waiting to resume admitted tracked-folder operation");
    }
}

#[cfg(test)]
struct TestPauseGuard(&'static OnceLock<Mutex<Option<ContentAccessTestPause>>>);

#[cfg(test)]
impl TestPauseGuard {
    fn install(
        slot: &'static OnceLock<Mutex<Option<ContentAccessTestPause>>>,
        pause: ContentAccessTestPause,
    ) -> Self {
        let mut installed = slot
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(installed.is_none(), "test pause already installed");
        *installed = Some(pause);
        Self(slot)
    }
}

#[cfg(test)]
impl Drop for TestPauseGuard {
    fn drop(&mut self) {
        *self
            .0
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

#[cfg(test)]
static CONTENT_ACCESS_TEST_PAUSE: OnceLock<Mutex<Option<ContentAccessTestPause>>> = OnceLock::new();

#[cfg(test)]
static ADD_ADMISSION_TEST_PAUSE: OnceLock<Mutex<Option<ContentAccessTestPause>>> = OnceLock::new();

#[cfg(test)]
static FAIL_SESSION_SOURCE_UNLINK_FOR: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();

fn composition_lock(session_id: &str) -> Arc<Mutex<()>> {
    let locks = COMPOSITION_LOCKS.get_or_init(Default::default);
    let mut locks = locks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    locks
        .entry(session_id.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

#[cfg(test)]
pub(crate) fn fail_session_source_unlink_for_test(session_id: &str, fail: bool) {
    let failures = FAIL_SESSION_SOURCE_UNLINK_FOR.get_or_init(Default::default);
    let mut failures = failures.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if fail {
        failures.insert(session_id.to_string(), true);
    } else {
        failures.remove(session_id);
    }
}

fn remove_session_source(_session_id: &str, source: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    {
        let should_fail = FAIL_SESSION_SOURCE_UNLINK_FOR
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(_session_id)
            .copied()
            .unwrap_or(false);
        if should_fail {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "forced session-source unlink failure",
            ));
        }
    }
    fs::remove_file(source)
}

#[cfg(test)]
fn maybe_pause_after_content_admission(session_id: &str) {
    let pause = CONTENT_ACCESS_TEST_PAUSE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .filter(|pause| pause.session_id == session_id)
        .cloned();
    if let Some(pause) = pause {
        pause.wait();
    }
}

#[cfg(test)]
fn maybe_pause_after_add_root_bind(session_id: &str) {
    let pause = ADD_ADMISSION_TEST_PAUSE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .filter(|pause| pause.session_id == session_id)
        .cloned();
    if let Some(pause) = pause {
        pause.wait();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackedFolderRecord {
    pub id: String,
    pub canonical_path: String,
    pub directory_identity: String,
    pub added_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct TrackedFolderComposition {
    schema_version: u32,
    revision: u64,
    #[serde(default)]
    folders: Vec<TrackedFolderRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct TrackedFolderDeleteIntent {
    schema_version: u32,
    session_id: String,
    session_created_at: String,
    source_path: String,
    composition: TrackedFolderComposition,
    prepared_at: String,
}

impl Default for TrackedFolderComposition {
    fn default() -> Self {
        Self {
            schema_version: TRACKED_FOLDER_SCHEMA_VERSION,
            revision: 0,
            folders: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TrackedFolderAvailability {
    Available,
    Missing,
    IdentityChanged,
    Unreadable,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackedFolderProjection {
    pub id: String,
    pub canonical_path: String,
    pub directory_identity: String,
    pub added_at: String,
    pub availability: TrackedFolderAvailability,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackedFolderListResult {
    pub session_id: String,
    pub revision: u64,
    pub folders: Vec<TrackedFolderProjection>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackedFolderDirectoryEntry {
    pub name: String,
    pub is_directory: bool,
    pub is_reparse: bool,
    pub followable: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackedFolderDirectoryResult {
    pub folder_id: String,
    pub composition_revision: u64,
    pub canonical_path: String,
    pub directory_identity: String,
    pub relative_path: String,
    pub entries: Vec<TrackedFolderDirectoryEntry>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackedFolderReadRange {
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackedFolderReadResult {
    pub folder_id: String,
    pub composition_revision: u64,
    pub canonical_path: String,
    pub directory_identity: String,
    pub relative_path: String,
    pub content: String,
    pub start_line: usize,
    pub end_line: usize,
    pub total_lines: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackedFolderSearchOptions {
    #[serde(default)]
    pub case_sensitive: bool,
    pub max_results: Option<usize>,
    pub max_files: Option<usize>,
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackedFolderSearchHit {
    pub path: String,
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackedFolderSearchResult {
    pub folder_id: String,
    pub composition_revision: u64,
    pub canonical_path: String,
    pub directory_identity: String,
    pub relative_path: String,
    pub hits: Vec<TrackedFolderSearchHit>,
    pub scanned_files: usize,
    pub scanned_bytes: u64,
    pub truncated: bool,
}

fn compositions_dir(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("tracked-folder-compositions")
}

fn composition_path(paths: &CodeDwellerPaths, session_id: &str) -> PathBuf {
    compositions_dir(paths).join(format!("{session_id}.json"))
}

fn delete_intents_dir(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("tracked-folder-delete-intents")
}

fn delete_intent_path(paths: &CodeDwellerPaths, session_id: &str) -> PathBuf {
    delete_intents_dir(paths).join(format!("{session_id}.json"))
}

fn read_composition(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<TrackedFolderComposition> {
    let path = composition_path(paths, session_id);
    let body = match fs::read(&path) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TrackedFolderComposition::default())
        }
        Err(error) => {
            return Err(CommandError::SessionFailed(format!(
                "read tracked-folder composition for {session_id}: {error}"
            )))
        }
    };
    let composition: TrackedFolderComposition = serde_json::from_slice(&body).map_err(|error| {
        CommandError::SessionFailed(format!(
            "decode tracked-folder composition for {session_id}: {error}"
        ))
    })?;
    if composition.schema_version != TRACKED_FOLDER_SCHEMA_VERSION {
        return Err(CommandError::SessionFailed(format!(
            "tracked-folder composition for {session_id} uses schema {}, supported {}",
            composition.schema_version, TRACKED_FOLDER_SCHEMA_VERSION
        )));
    }
    if composition.folders.len() > MAX_TRACKED_FOLDERS {
        return Err(CommandError::SessionFailed(format!(
            "tracked-folder composition for {session_id} exceeds the {MAX_TRACKED_FOLDERS}-folder limit"
        )));
    }
    let mut ids = std::collections::HashSet::new();
    if composition
        .folders
        .iter()
        .any(|folder| !ids.insert(folder.id.as_str()))
    {
        return Err(CommandError::SessionFailed(format!(
            "tracked-folder composition for {session_id} contains duplicate ids"
        )));
    }
    Ok(composition)
}

fn write_composition(
    paths: &CodeDwellerPaths,
    session_id: &str,
    composition: &TrackedFolderComposition,
) -> CommandResult<()> {
    let dir = compositions_dir(paths);
    fs::create_dir_all(&dir).map_err(|error| {
        CommandError::SessionFailed(format!("create tracked-folder store: {error}"))
    })?;
    let path = composition_path(paths, session_id);
    let temp = dir.join(format!(
        ".{session_id}-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let bytes = serde_json::to_vec_pretty(composition).map_err(|error| {
        CommandError::SessionFailed(format!("encode tracked-folder composition: {error}"))
    })?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|error| {
            CommandError::SessionFailed(format!("create tracked-folder temp file: {error}"))
        })?;
    file.write_all(&bytes).map_err(|error| {
        CommandError::SessionFailed(format!("write tracked-folder temp file: {error}"))
    })?;
    file.sync_all().map_err(|error| {
        CommandError::SessionFailed(format!("sync tracked-folder temp file: {error}"))
    })?;
    drop(file);
    crate::tool_loop::replace_staged(&temp, &path)
        .map_err(|error| CommandError::SessionFailed(format!("commit tracked-folder composition: {error}")))
}

fn read_delete_intent(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Option<TrackedFolderDeleteIntent>> {
    let path = delete_intent_path(paths, session_id);
    let body = match fs::read(&path) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(CommandError::SessionFailed(format!(
                "read tracked-folder delete intent for {session_id}: {error}"
            )))
        }
    };
    let intent: TrackedFolderDeleteIntent = serde_json::from_slice(&body).map_err(|error| {
        CommandError::SessionFailed(format!(
            "decode tracked-folder delete intent for {session_id}: {error}"
        ))
    })?;
    if intent.schema_version != TRACKED_FOLDER_DELETE_INTENT_SCHEMA_VERSION
        || intent.session_id != session_id
    {
        return Err(CommandError::SessionFailed(format!(
            "tracked-folder delete intent for {session_id} has invalid ownership/schema"
        )));
    }
    Ok(Some(intent))
}

fn write_delete_intent(
    paths: &CodeDwellerPaths,
    session_id: &str,
    intent: &TrackedFolderDeleteIntent,
) -> CommandResult<()> {
    let dir = delete_intents_dir(paths);
    fs::create_dir_all(&dir).map_err(|error| {
        CommandError::SessionFailed(format!("create tracked-folder delete-intent store: {error}"))
    })?;
    let path = delete_intent_path(paths, session_id);
    let temp = dir.join(format!(
        ".{session_id}-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let bytes = serde_json::to_vec_pretty(intent).map_err(|error| {
        CommandError::SessionFailed(format!("encode tracked-folder delete intent: {error}"))
    })?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|error| {
            CommandError::SessionFailed(format!("create tracked-folder delete-intent temp: {error}"))
        })?;
    file.write_all(&bytes).map_err(|error| {
        CommandError::SessionFailed(format!("write tracked-folder delete intent: {error}"))
    })?;
    file.sync_all().map_err(|error| {
        CommandError::SessionFailed(format!("sync tracked-folder delete intent: {error}"))
    })?;
    drop(file);
    crate::tool_loop::replace_staged(&temp, &path).map_err(|error| {
        CommandError::SessionFailed(format!("commit tracked-folder delete intent: {error}"))
    })
}

fn remove_delete_intent(paths: &CodeDwellerPaths, session_id: &str) -> CommandResult<()> {
    let path = delete_intent_path(paths, session_id);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CommandError::SessionFailed(format!(
            "remove tracked-folder delete intent for {session_id}: {error}"
        ))),
    }
}

fn remove_composition_file_locked(paths: &CodeDwellerPaths, session_id: &str) -> CommandResult<()> {
    let path = composition_path(paths, session_id);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CommandError::SessionFailed(format!(
            "remove tracked-folder metadata for deleted session {session_id}: {error}"
        ))),
    }
}

fn source_lifecycle_identity(source: &Path) -> CommandResult<Option<(String, String)>> {
    let body = match fs::read(source) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(CommandError::SessionFailed(format!(
                "read session source while recovering tracked-folder delete intent {}: {error}",
                source.display()
            )))
        }
    };
    let value: serde_json::Value = serde_json::from_slice(&body).map_err(|error| {
        CommandError::SessionFailed(format!(
            "decode session source while recovering tracked-folder delete intent {}: {error}",
            source.display()
        ))
    })?;
    let session_id = value
        .get("sessionId")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            CommandError::SessionFailed(format!(
                "session source {} has no sessionId during tracked-folder delete recovery",
                source.display()
            ))
        })?;
    let created_at = value
        .get("createdAt")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            CommandError::SessionFailed(format!(
                "session source {} has no createdAt during tracked-folder delete recovery",
                source.display()
            ))
        })?;
    Ok(Some((session_id.to_string(), created_at.to_string())))
}

fn reconcile_delete_intent_locked(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<()> {
    let Some(intent) = read_delete_intent(paths, session_id)? else {
        return Ok(());
    };
    let source = PathBuf::from(&intent.source_path);
    let source_is_original = source_lifecycle_identity(&source)?.is_some_and(|(id, created_at)| {
        id == intent.session_id && created_at == intent.session_created_at
    });
    if source_is_original {
        let composition_path = composition_path(paths, session_id);
        match fs::metadata(&composition_path) {
            Ok(metadata) if metadata.is_file() => {
                let current = read_composition(paths, session_id)?;
                if current != intent.composition {
                    return Err(CommandError::SessionFailed(format!(
                        "tracked-folder composition changed while delete intent for {session_id} was unresolved"
                    )));
                }
            }
            Ok(_) => {
                return Err(CommandError::SessionFailed(format!(
                    "tracked-folder composition path for {session_id} is not a file during delete recovery"
                )))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                write_composition(paths, session_id, &intent.composition)?;
            }
            Err(error) => {
                return Err(CommandError::SessionFailed(format!(
                    "inspect tracked-folder composition during delete recovery for {session_id}: {error}"
                )))
            }
        }
        remove_delete_intent(paths, session_id)?;
        return Ok(());
    }

    // The exact `(session_id, created_at)` source instance no longer exists at
    // the path that was being unlinked. The irreversible side committed, so
    // finish metadata cleanup rather than resurrecting stale composition for a
    // future session/path reuse.
    remove_composition_file_locked(paths, session_id)?;
    remove_delete_intent(paths, session_id)
}

pub(crate) fn recover_pending_delete_for_session(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<()> {
    let composition_lock = composition_lock(session_id);
    let _composition_guard = composition_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock tracked-folder composition: {error}"))
    })?;
    reconcile_delete_intent_locked(paths, session_id)
}

/// Transactionally unlinks a durable session/trash file without losing its
/// tracked-folder composition when the final unlink fails or the process dies
/// between metadata staging and unlink.
///
/// The caller must already hold the per-session write/lifecycle lock. This
/// helper then takes the tracked composition lock, preserving the established
/// lock order `session_write_lock -> composition_lock` used by add/remove.
pub(crate) fn unlink_session_file_with_composition(
    paths: &CodeDwellerPaths,
    session_id: &str,
    session_created_at: &str,
    source: &Path,
    error_context: &str,
) -> CommandResult<()> {
    let composition_lock = composition_lock(session_id);
    let _composition_guard = composition_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock tracked-folder composition: {error}"))
    })?;
    reconcile_delete_intent_locked(paths, session_id)?;

    let composition_file = composition_path(paths, session_id);
    let composition = match fs::metadata(&composition_file) {
        Ok(metadata) if metadata.is_file() => Some(read_composition(paths, session_id)?),
        Ok(_) => {
            return Err(CommandError::SessionFailed(format!(
                "tracked-folder composition path for {session_id} is not a file"
            )))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(CommandError::SessionFailed(format!(
                "inspect tracked-folder composition before deleting {session_id}: {error}"
            )))
        }
    };

    let Some(composition) = composition else {
        return remove_session_source(session_id, source).map_err(|error| {
            CommandError::SessionFailed(format!("{error_context}: {error}"))
        });
    };
    let current_identity = source_lifecycle_identity(source)?.ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "{error_context}: session source disappeared before tracked-folder delete staging"
        ))
    })?;
    if current_identity.0 != session_id || current_identity.1 != session_created_at {
        return Err(CommandError::SessionFailed(format!(
            "{error_context}: session source lifecycle changed before tracked-folder delete staging"
        )));
    }

    let intent = TrackedFolderDeleteIntent {
        schema_version: TRACKED_FOLDER_DELETE_INTENT_SCHEMA_VERSION,
        session_id: session_id.to_string(),
        session_created_at: session_created_at.to_string(),
        source_path: source.to_string_lossy().to_string(),
        composition: composition.clone(),
        prepared_at: Local::now().to_rfc3339(),
    };
    write_delete_intent(paths, session_id, &intent)?;
    if let Err(error) = remove_composition_file_locked(paths, session_id) {
        let _ = remove_delete_intent(paths, session_id);
        return Err(error);
    }

    match remove_session_source(session_id, source) {
        Ok(()) => remove_delete_intent(paths, session_id),
        Err(unlink_error) => {
            let restore = write_composition(paths, session_id, &composition);
            if restore.is_ok() {
                let _ = remove_delete_intent(paths, session_id);
            }
            if let Err(restore_error) = restore {
                return Err(CommandError::SessionFailed(format!(
                    "{error_context}: {unlink_error}; tracked-folder rollback also failed: {restore_error:?}"
                )));
            }
            Err(CommandError::SessionFailed(format!(
                "{error_context}: {unlink_error}"
            )))
        }
    }
}

fn require_main_session(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<crate::sessions::SessionWorkspaceState> {
    let state = crate::sessions::read_session_workspace_state(paths, session_id)?
        .ok_or_else(|| {
            CommandError::SessionFailed(format!(
                "tracked folders require a durable ordinary Main session: {session_id}"
            ))
        })?;
    if state.run.is_some() {
        return Err(CommandError::SessionFailed(format!(
            "delegated run {session_id} cannot own or use Main tracked-folder composition"
        )));
    }
    if crate::messaging::owns_session_id(session_id)
        || crate::pulse::owned_session_ids(paths)?.contains(session_id)
    {
        return Err(CommandError::SessionFailed(format!(
            "subsystem-owned session {session_id} cannot own or use Main tracked-folder composition"
        )));
    }
    Ok(state)
}

fn comparison_identity(path: &Path) -> String {
    crate::path_safety::resolve_for_containment(path)
}

fn paths_overlap(left: &str, right: &str) -> bool {
    crate::path_safety::is_within(left, right)
        || crate::path_safety::is_within(right, left)
}

fn path_spelling_is_unc_network(raw: &str) -> bool {
    let normalized = raw.trim().replace('/', "\\");
    let lower = normalized.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("\\\\?\\") {
        return rest.starts_with("unc\\");
    }
    lower.starts_with("\\\\")
}

fn bind_existing_local_dir(
    raw: &str,
) -> CommandResult<(crate::flint::io::FlintBoundReadTree, PathBuf)> {
    use crate::flint::io::EffectKind;
    let candidate = PathBuf::from(raw.trim());
    if raw.trim().is_empty() || !candidate.is_absolute() {
        return Err(CommandError::SessionFailed(
            "tracked folder must be an existing absolute local directory".to_string(),
        ));
    }
    if crate::flint::io::path_is_unsafe(&candidate) {
        return Err(CommandError::SessionFailed(
            "tracked folder uses a non-file/device namespace".to_string(),
        ));
    }
    // Reject network namespaces before authorize/bind performs any filesystem
    // operation. A rejected tracked-folder candidate must never initiate SMB
    // resolution/authentication as a side effect of admission validation.
    if path_spelling_is_unc_network(raw) {
        return Err(CommandError::SessionFailed(
            "UNC/network tracked folders are not supported in F7.5".to_string(),
        ));
    }
    let host = crate::flint::host::StandaloneHost::default();
    let io = crate::flint::io::FlintIo::new(&host);
    io.authorize_tree(EffectKind::Read, &candidate);
    let tree = io.bind_read_tree(&candidate).map_err(|error| {
        CommandError::SessionFailed(format!("bind tracked-folder admission root: {}", error.message))
    })?;
    let canonical = crate::paths::strip_windows_verbatim_prefix(tree.bound_root().to_path_buf());
    let normalized = crate::path_safety::normalize(&canonical.to_string_lossy());
    if normalized.starts_with("\\\\") {
        return Err(CommandError::SessionFailed(
            "UNC/network tracked folders are not supported in F7.5".to_string(),
        ));
    }
    Ok((tree, canonical))
}

fn ensure_disjoint(
    candidate_identity: &str,
    other: &Path,
    description: &str,
) -> CommandResult<()> {
    let other_identity = comparison_identity(other);
    if paths_overlap(candidate_identity, &other_identity) {
        return Err(CommandError::SessionFailed(format!(
            "tracked folder overlaps {description}: {}",
            other.display()
        )));
    }
    Ok(())
}

fn validate_new_folder(
    paths: &CodeDwellerPaths,
    state: &crate::sessions::SessionWorkspaceState,
    composition: &TrackedFolderComposition,
    raw_path: &str,
) -> CommandResult<(String, String)> {
    let (bound_root, canonical) = bind_existing_local_dir(raw_path)?;
    #[cfg(test)]
    maybe_pause_after_add_root_bind(&state.session_id);
    // `canonical` came from the same open directory handle as
    // `directory_identity`. Do not canonicalize this pathname again here: a
    // same-path junction/reparse replacement after the bind must not retarget
    // the authority facts being validated or persisted.
    let candidate_identity = crate::path_safety::normalize(&canonical.to_string_lossy());
    if let Some(project_root) = state.workspace_root.as_deref() {
        ensure_disjoint(
            &candidate_identity,
            Path::new(project_root),
            "the Main session's real project root",
        )?;
    }
    match crate::workspace_assignment::resolve_effective_workspace(paths, &state.session_id, None) {
        Ok(crate::workspace_assignment::EffectiveWorkspace::Assigned(resolved)) => {
            ensure_disjoint(
                &candidate_identity,
                Path::new(&resolved.effective_root),
                "the Main session's effective workspace",
            )?;
        }
        Ok(
            crate::workspace_assignment::EffectiveWorkspace::Unassigned(_)
            | crate::workspace_assignment::EffectiveWorkspace::Rootless
            | crate::workspace_assignment::EffectiveWorkspace::NotApplicable,
        ) => {}
        Err(error) => {
            return Err(CommandError::SessionFailed(format!(
                "verify Main workspace before tracking folder: {error}"
            )))
        }
    }
    for managed_root in
        crate::workspace_assignment::active_managed_workspace_roots_for_overlap(paths)
            .map_err(CommandError::from)?
    {
        ensure_disjoint(
            &candidate_identity,
            Path::new(&managed_root),
            "an active Code Dweller managed source workspace",
        )?;
    }
    for existing in &composition.folders {
        let existing_identity = comparison_identity(Path::new(&existing.canonical_path));
        if paths_overlap(&candidate_identity, &existing_identity) {
            return Err(CommandError::SessionFailed(format!(
                "tracked folder overlaps existing tracked folder {}",
                existing.id
            )));
        }
    }
    let directory_identity = bound_root.directory_identity().to_string();
    Ok((canonical.to_string_lossy().to_string(), directory_identity))
}

fn availability(record: &TrackedFolderRecord) -> TrackedFolderAvailability {
    let path = Path::new(&record.canonical_path);
    match path.try_exists() {
        Ok(false) => return TrackedFolderAvailability::Missing,
        Err(_) => return TrackedFolderAvailability::Unreadable,
        Ok(true) => {}
    }
    let Ok(canonical) = path.canonicalize() else {
        return TrackedFolderAvailability::Unreadable;
    };
    let canonical = crate::paths::strip_windows_verbatim_prefix(canonical);
    if comparison_identity(&canonical) != comparison_identity(path) {
        return TrackedFolderAvailability::IdentityChanged;
    }
    match crate::worker_filesystem::directory_instance_identity(&canonical) {
        Ok(identity) if identity == record.directory_identity => TrackedFolderAvailability::Available,
        Ok(_) => TrackedFolderAvailability::IdentityChanged,
        Err(_) => TrackedFolderAvailability::Unreadable,
    }
}

fn project_composition(
    session_id: &str,
    composition: &TrackedFolderComposition,
) -> TrackedFolderListResult {
    TrackedFolderListResult {
        session_id: session_id.to_string(),
        revision: composition.revision,
        folders: composition
            .folders
            .iter()
            .map(|record| TrackedFolderProjection {
                id: record.id.clone(),
                canonical_path: record.canonical_path.clone(),
                directory_identity: record.directory_identity.clone(),
                added_at: record.added_at.clone(),
                availability: availability(record),
            })
            .collect(),
    }
}

pub(crate) fn list_for_main(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
) -> CommandResult<TrackedFolderListResult> {
    recover_pending_delete_for_session(paths, main_session_id)?;
    require_main_session(paths, main_session_id)?;
    let composition_lock = composition_lock(main_session_id);
    let _composition_guard = composition_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock tracked-folder composition: {error}"))
    })?;
    let composition = read_composition(paths, main_session_id)?;
    Ok(project_composition(main_session_id, &composition))
}

/// Validated, session-bound Read-only folder capabilities for consumers that
/// need actual filesystem-read scopes (not Git checkout or write authority).
/// Resolve each folder through the same identity-checked access seam as the
/// dedicated tracked read/search tools; a revoked or replaced folder fails
/// closed instead of handing a stale path to a process broker.
pub(crate) fn read_roots_for_main(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
) -> CommandResult<Vec<PathBuf>> {
    let listing = list_for_main(paths, main_session_id)?;
    let mut roots = Vec::new();
    for folder in &listing.folders {
        if folder.availability != TrackedFolderAvailability::Available {
            // A revoked/missing/replaced capability must never become a
            // broker read root, but must not block an unrelated command.
            eprintln!(
                "[flint/read-scopes] tracked folder {} unavailable ({:?}); read scope omitted",
                folder.id, folder.availability
            );
            continue;
        }
        roots.push(permission_target_for_main(paths, main_session_id, &folder.id, ".")?);
    }
    Ok(roots)
}

pub(crate) fn add_for_main(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    raw_path: &str,
) -> CommandResult<TrackedFolderListResult> {
    let session_lock = crate::sessions::session_write_lock(main_session_id)?;
    let _guard = session_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock tracked-folder add: {error}"))
    })?;
    recover_pending_delete_for_session(paths, main_session_id)?;
    let composition_lock = composition_lock(main_session_id);
    let _composition_guard = composition_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock tracked-folder composition: {error}"))
    })?;
    let state = require_main_session(paths, main_session_id)?;
    let mut composition = read_composition(paths, main_session_id)?;
    if composition.folders.len() >= MAX_TRACKED_FOLDERS {
        return Err(CommandError::SessionFailed(format!(
            "a Main session can track at most {MAX_TRACKED_FOLDERS} folders"
        )));
    }
    let (canonical_path, directory_identity) =
        validate_new_folder(paths, &state, &composition, raw_path)?;
    composition.folders.push(TrackedFolderRecord {
        id: format!("tracked-{}", uuid::Uuid::new_v4().simple()),
        canonical_path,
        directory_identity,
        added_at: Local::now().to_rfc3339(),
    });
    composition.revision = composition.revision.saturating_add(1);
    write_composition(paths, main_session_id, &composition)?;
    Ok(project_composition(main_session_id, &composition))
}

fn remove_for_main(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    folder_id: &str,
) -> CommandResult<TrackedFolderListResult> {
    let session_lock = crate::sessions::session_write_lock(main_session_id)?;
    let _guard = session_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock tracked-folder remove: {error}"))
    })?;
    recover_pending_delete_for_session(paths, main_session_id)?;
    let composition_lock = composition_lock(main_session_id);
    let _composition_guard = composition_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock tracked-folder composition: {error}"))
    })?;
    require_main_session(paths, main_session_id)?;
    let mut composition = read_composition(paths, main_session_id)?;
    let index = composition
        .folders
        .iter()
        .position(|folder| folder.id == folder_id)
        .ok_or_else(|| {
            CommandError::SessionFailed(format!(
                "tracked folder {folder_id} does not exist for Main session {main_session_id}"
            ))
        })?;
    composition.folders.remove(index);
    composition.revision = composition.revision.saturating_add(1);
    write_composition(paths, main_session_id, &composition)?;
    Ok(project_composition(main_session_id, &composition))
}

pub(crate) fn ensure_primary_root_disjoint(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    proposed_root: &str,
) -> Result<(), String> {
    recover_pending_delete_for_session(paths, main_session_id)
        .map_err(|error| format!("{error:?}"))?;
    let composition_lock = composition_lock(main_session_id);
    let _composition_guard = composition_lock
        .lock()
        .map_err(|error| format!("lock tracked-folder composition: {error}"))?;
    let composition =
        read_composition(paths, main_session_id).map_err(|error| format!("{error:?}"))?;
    if composition.folders.is_empty() {
        return Ok(());
    }
    let proposed = PathBuf::from(proposed_root)
        .canonicalize()
        .map(crate::paths::strip_windows_verbatim_prefix)
        .map_err(|error| format!("canonicalize proposed project root: {error}"))?;
    let proposed_identity = comparison_identity(&proposed);
    for folder in &composition.folders {
        let tracked_identity = comparison_identity(Path::new(&folder.canonical_path));
        if paths_overlap(&proposed_identity, &tracked_identity) {
            return Err(format!(
                "tracked_folder_overlap: proposed project root {} overlaps tracked folder {} ({})",
                proposed.display(), folder.id, folder.canonical_path
            ));
        }
    }
    Ok(())
}

struct AccessTarget {
    composition_revision: u64,
    record: TrackedFolderRecord,
    root: PathBuf,
    relative_path: PathBuf,
    resolved_path: PathBuf,
    relative: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrackedFolderGitRoot {
    pub main_session_id: String,
    pub folder_id: String,
    pub canonical_path: PathBuf,
    pub directory_identity: String,
}

fn verify_record_identity(record: &TrackedFolderRecord) -> CommandResult<()> {
    match availability(record) {
        TrackedFolderAvailability::Available => Ok(()),
        TrackedFolderAvailability::Missing => Err(CommandError::SessionFailed(format!(
            "tracked folder {} is missing",
            record.id
        ))),
        TrackedFolderAvailability::IdentityChanged => Err(CommandError::SessionFailed(format!(
            "tracked folder {} physical identity changed",
            record.id
        ))),
        TrackedFolderAvailability::Unreadable => Err(CommandError::SessionFailed(format!(
            "tracked folder {} is unreadable",
            record.id
        ))),
    }
}

fn resolve_relative_target(
    root: &Path,
    relative_path: &str,
) -> CommandResult<(PathBuf, PathBuf, String)> {
    let relative = relative_path.trim();
    let relative = if relative.is_empty() { "." } else { relative };
    let relative_buf = PathBuf::from(relative);
    if relative_buf.is_absolute()
        || relative_buf.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(CommandError::SessionFailed(
            "tracked-folder content paths must be relative and cannot contain parent traversal"
                .to_string(),
        ));
    }
    let resolution = crate::path_safety::resolve_with_execution_path(&root.join(&relative_buf));
    let root_identity = comparison_identity(root);
    if !crate::path_safety::is_within(&resolution.comparison_identity, &root_identity) {
        return Err(CommandError::SessionFailed(
            "tracked-folder path resolves outside the tracked root".to_string(),
        ));
    }
    Ok((
        relative_buf,
        resolution.execution_path,
        relative.replace('\\', "/"),
    ))
}

fn access_target(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    folder_id: &str,
    relative_path: &str,
) -> CommandResult<AccessTarget> {
    require_main_session(paths, main_session_id)?;
    let composition = read_composition(paths, main_session_id)?;
    let record = composition
        .folders
        .iter()
        .find(|folder| folder.id == folder_id)
        .cloned()
        .ok_or_else(|| {
            CommandError::SessionFailed(format!(
                "tracked folder {folder_id} does not exist for Main session {main_session_id}"
            ))
        })?;
    verify_record_identity(&record)?;
    let root = PathBuf::from(&record.canonical_path);
    let (relative_path, resolved_path, relative) = resolve_relative_target(&root, relative_path)?;
    Ok(AccessTarget {
        composition_revision: composition.revision,
        record,
        root,
        relative_path,
        resolved_path,
        relative,
    })
}

pub(crate) fn permission_target_for_main(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    folder_id: &str,
    relative_path: &str,
) -> CommandResult<PathBuf> {
    recover_pending_delete_for_session(paths, main_session_id)?;
    let composition_lock = composition_lock(main_session_id);
    let _composition_guard = composition_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock tracked-folder composition: {error}"))
    })?;
    let target = access_target(paths, main_session_id, folder_id, relative_path)?;
    Ok(target.resolved_path)
}

/// Resolve an explicit Git target against the current Main-session read-only
/// folder grants. This never grants command cwd or source-workspace authority.
pub(crate) fn tracked_folder_for_git_cwd(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    cwd: &Path,
) -> CommandResult<TrackedFolderGitRoot> {
    if !cwd.is_absolute() {
        return Err(CommandError::SessionFailed(
            "read-only Git inspection requires an absolute tracked-folder cwd".to_string(),
        ));
    }
    if path_spelling_is_unc_network(&cwd.to_string_lossy()) {
        return Err(CommandError::SessionFailed(
            "read-only Git inspection does not support UNC/network roots".to_string(),
        ));
    }
    require_main_session(paths, main_session_id)?;
    let cwd = crate::paths::strip_windows_verbatim_prefix(cwd.canonicalize().map_err(|error| {
        CommandError::SessionFailed(format!("resolve Git inspection cwd: {error}"))
    })?);
    if !cwd.is_dir() {
        return Err(CommandError::SessionFailed(
            "read-only Git inspection cwd must be an existing directory".to_string(),
        ));
    }
    let cwd_identity = comparison_identity(&cwd);
    let composition = read_composition(paths, main_session_id)?;
    for record in composition.folders {
        let root = PathBuf::from(&record.canonical_path);
        let Ok(root) = root.canonicalize() else {
            continue;
        };
        let root = crate::paths::strip_windows_verbatim_prefix(root);
        let root_identity = comparison_identity(&root);
        if !crate::path_safety::is_within(&cwd_identity, &root_identity) {
            continue;
        }
        verify_record_identity(&record)?;
        let verified_root = permission_target_for_main(paths, main_session_id, &record.id, ".")?;
        if comparison_identity(&verified_root) != root_identity {
            return Err(CommandError::SessionFailed(format!(
                "tracked folder {} changed while authorizing Git inspection",
                record.id
            )));
        }
        return Ok(TrackedFolderGitRoot {
            main_session_id: main_session_id.to_string(),
            folder_id: record.id,
            canonical_path: root,
            directory_identity: record.directory_identity,
        });
    }
    Err(CommandError::SessionFailed(
        "Git inspection cwd is not contained in an explicitly tracked Main folder".to_string(),
    ))
}

/// Do not let a tracked subdirectory widen Git's discovery to an untracked
/// ancestor repository. Re-read the Main grant immediately before use.
pub(crate) fn ensure_git_repository_within_tracked_folder(
    paths: &CodeDwellerPaths,
    tracked: &TrackedFolderGitRoot,
    repository_root: &Path,
) -> CommandResult<()> {
    if !repository_root.is_absolute() || path_spelling_is_unc_network(&repository_root.to_string_lossy()) {
        return Err(CommandError::SessionFailed(
            "read-only Git repository root must be an absolute local path".to_string(),
        ));
    }
    let repository_root = crate::paths::strip_windows_verbatim_prefix(
        repository_root.canonicalize().map_err(|error| {
            CommandError::SessionFailed(format!("resolve Git repository root: {error}"))
        })?,
    );
    if !repository_root.is_dir() {
        return Err(CommandError::SessionFailed(
            "read-only Git repository root must be an existing directory".to_string(),
        ));
    }
    let current = tracked_folder_for_git_cwd(
        paths,
        &tracked.main_session_id,
        &tracked.canonical_path,
    )?;
    if current != *tracked
        || !crate::path_safety::is_within(
            &comparison_identity(&repository_root),
            &comparison_identity(&tracked.canonical_path),
        )
    {
        return Err(CommandError::SessionFailed(
            "Git repository metadata escapes or no longer matches the tracked read-only folder".to_string(),
        ));
    }
    Ok(())
}

fn authorized_read_tree(
    target: &AccessTarget,
) -> CommandResult<crate::flint::io::FlintBoundReadTree> {
    use crate::flint::io::EffectKind;
    let host = crate::flint::host::StandaloneHost::default();
    let io = crate::flint::io::FlintIo::new(&host);
    io.authorize_tree(EffectKind::Read, &target.root);
    verify_record_identity(&target.record)?;
    let tree = io.bind_read_tree(&target.root).map_err(|error| {
        CommandError::SessionFailed(format!("bind tracked-folder read tree: {}", error.message))
    })?;
    if tree.directory_identity() != target.record.directory_identity {
        return Err(CommandError::SessionFailed(format!(
            "tracked folder {} physical identity changed during read admission",
            target.record.id
        )));
    }
    Ok(tree)
}

fn verify_after_content_access(target: &AccessTarget) -> CommandResult<()> {
    verify_record_identity(&target.record)
}

pub(crate) fn list_directory_for_main(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    folder_id: &str,
    relative_path: &str,
    limit: Option<usize>,
) -> CommandResult<TrackedFolderDirectoryResult> {
    recover_pending_delete_for_session(paths, main_session_id)?;
    let composition_lock = composition_lock(main_session_id);
    let _composition_guard = composition_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock tracked-folder composition: {error}"))
    })?;
    let target = access_target(paths, main_session_id, folder_id, relative_path)?;
    let tree = authorized_read_tree(&target)?;
    let cap = limit.unwrap_or(200).clamp(1, MAX_DIRECTORY_ENTRIES);
    let mut raw = tree.read_dir(&target.relative_path).map_err(|error| {
        CommandError::SessionFailed(format!("list tracked folder: {}", error.message))
    })?;
    raw.sort_by_key(|entry| entry.file_name());
    let truncated = raw.len() > cap;
    let entries = raw
        .into_iter()
        .take(cap)
        .map(|entry| TrackedFolderDirectoryEntry {
            name: entry.file_name().to_string_lossy().to_string(),
            is_directory: entry.is_dir(),
            is_reparse: entry.is_reparse(),
            followable: entry.followable(),
        })
        .collect();
    verify_after_content_access(&target)?;
    Ok(TrackedFolderDirectoryResult {
        folder_id: target.record.id,
        composition_revision: target.composition_revision,
        canonical_path: target.record.canonical_path,
        directory_identity: target.record.directory_identity,
        relative_path: target.relative,
        entries,
        truncated,
    })
}

pub(crate) fn read_file_for_main(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    folder_id: &str,
    relative_path: &str,
    range: Option<TrackedFolderReadRange>,
) -> CommandResult<TrackedFolderReadResult> {
    recover_pending_delete_for_session(paths, main_session_id)?;
    let composition_lock = composition_lock(main_session_id);
    let _composition_guard = composition_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock tracked-folder composition: {error}"))
    })?;
    let target = access_target(paths, main_session_id, folder_id, relative_path)?;
    let tree = authorized_read_tree(&target)?;
    #[cfg(test)]
    maybe_pause_after_content_admission(main_session_id);
    let mut file = tree.open_read(&target.relative_path).map_err(|error| {
        CommandError::SessionFailed(format!("open tracked file: {}", error.message))
    })?;
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(MAX_READ_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| CommandError::SessionFailed(format!("read tracked file: {error}")))?;
    if bytes.len() as u64 > MAX_READ_BYTES {
        return Err(CommandError::SessionFailed(format!(
            "tracked file exceeds {MAX_READ_BYTES} byte read limit"
        )));
    }
    let content = String::from_utf8(bytes).map_err(|_| {
        CommandError::SessionFailed("tracked file is not UTF-8 text".to_string())
    })?;
    verify_after_content_access(&target)?;
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();
    let requested = range.unwrap_or(TrackedFolderReadRange {
        start_line: 1,
        end_line: total_lines.max(1).min(MAX_READ_LINES),
    });
    if requested.start_line == 0
        || requested.end_line < requested.start_line
        || requested.end_line.saturating_sub(requested.start_line) >= MAX_READ_LINES
    {
        return Err(CommandError::SessionFailed(format!(
            "tracked file range must be 1-based, ordered, and no wider than {MAX_READ_LINES} lines"
        )));
    }
    let start_index = requested.start_line.saturating_sub(1).min(total_lines);
    let end_index = requested.end_line.min(total_lines);
    let selected = if start_index < end_index {
        lines[start_index..end_index].join("\n")
    } else {
        String::new()
    };
    Ok(TrackedFolderReadResult {
        folder_id: target.record.id,
        composition_revision: target.composition_revision,
        canonical_path: target.record.canonical_path,
        directory_identity: target.record.directory_identity,
        relative_path: target.relative,
        content: selected,
        start_line: requested.start_line,
        end_line: end_index,
        total_lines,
    })
}

struct SearchBudget {
    max_results: usize,
    max_files: usize,
    max_bytes: u64,
    scanned_files: usize,
    scanned_bytes: u64,
    truncated: bool,
}

fn search_file(
    tree: &crate::flint::io::FlintBoundReadTree,
    file_path: &Path,
    query: &str,
    case_sensitive: bool,
    budget: &mut SearchBudget,
    hits: &mut Vec<TrackedFolderSearchHit>,
) -> CommandResult<()> {
    if budget.scanned_files >= budget.max_files || budget.scanned_bytes >= budget.max_bytes {
        budget.truncated = true;
        return Ok(());
    }
    let size = tree.metadata(file_path).map_err(|error| {
        CommandError::SessionFailed(format!(
            "inspect tracked search file: {}",
            error.message
        ))
    })?.len();
    let remaining = budget.max_bytes.saturating_sub(budget.scanned_bytes);
    if size > remaining {
        budget.truncated = true;
        return Ok(());
    }
    let mut file = tree.open_read(file_path).map_err(|error| {
        CommandError::SessionFailed(format!(
            "open tracked search file: {}",
            error.message
        ))
    })?;
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(remaining.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| {
            CommandError::SessionFailed(format!("read tracked search file: {error}"))
        })?;
    if bytes.len() as u64 > remaining {
        budget.truncated = true;
        return Ok(());
    }
    budget.scanned_files = budget.scanned_files.saturating_add(1);
    budget.scanned_bytes = budget.scanned_bytes.saturating_add(bytes.len() as u64);
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(());
    };
    let needle = if case_sensitive {
        query.to_string()
    } else {
        query.to_lowercase()
    };
    for (index, line) in text.lines().enumerate() {
        let matches = if case_sensitive {
            line.contains(&needle)
        } else {
            line.to_lowercase().contains(&needle)
        };
        if !matches {
            continue;
        }
        if hits.len() >= budget.max_results {
            budget.truncated = true;
            return Ok(());
        }
        hits.push(TrackedFolderSearchHit {
            path: file_path
                .strip_prefix(Path::new("."))
                .unwrap_or(file_path)
                .to_string_lossy()
                .replace('\\', "/"),
            line: index + 1,
            text: line.to_string(),
        });
    }
    Ok(())
}

fn search_walk(
    tree: &crate::flint::io::FlintBoundReadTree,
    path: &Path,
    query: &str,
    case_sensitive: bool,
    budget: &mut SearchBudget,
    hits: &mut Vec<TrackedFolderSearchHit>,
) -> CommandResult<()> {
    if budget.truncated {
        return Ok(());
    }
    let metadata = tree.metadata(path).map_err(|error| {
        CommandError::SessionFailed(format!(
            "inspect tracked search target: {}",
            error.message
        ))
    })?;
    if metadata.is_file() {
        return search_file(tree, path, query, case_sensitive, budget, hits);
    }
    if !metadata.is_dir() {
        return Ok(());
    }
    let mut entries = tree.read_dir(path).map_err(|error| {
        CommandError::SessionFailed(format!(
            "walk tracked search directory: {}",
            error.message
        ))
    })?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if budget.truncated {
            break;
        }
        if entry.is_reparse() {
            continue;
        }
        let child = path.join(entry.file_name());
        search_walk(
            tree,
            &child,
            query,
            case_sensitive,
            budget,
            hits,
        )?;
    }
    Ok(())
}

pub(crate) fn search_for_main(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    folder_id: &str,
    relative_path: &str,
    query: &str,
    options: Option<TrackedFolderSearchOptions>,
) -> CommandResult<TrackedFolderSearchResult> {
    if query.is_empty() {
        return Err(CommandError::SessionFailed(
            "tracked-folder search query is empty".to_string(),
        ));
    }
    recover_pending_delete_for_session(paths, main_session_id)?;
    let composition_lock = composition_lock(main_session_id);
    let _composition_guard = composition_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock tracked-folder composition: {error}"))
    })?;
    let target = access_target(paths, main_session_id, folder_id, relative_path)?;
    let options = options.unwrap_or(TrackedFolderSearchOptions {
        case_sensitive: false,
        max_results: None,
        max_files: None,
        max_bytes: None,
    });
    let mut budget = SearchBudget {
        max_results: options
            .max_results
            .unwrap_or(100)
            .clamp(1, MAX_SEARCH_RESULTS),
        max_files: options.max_files.unwrap_or(1000).clamp(1, MAX_SEARCH_FILES),
        max_bytes: options
            .max_bytes
            .unwrap_or(8 * 1024 * 1024)
            .clamp(1, MAX_SEARCH_BYTES),
        scanned_files: 0,
        scanned_bytes: 0,
        truncated: false,
    };
    let tree = authorized_read_tree(&target)?;
    let mut hits = Vec::new();
    search_walk(
        &tree,
        &target.relative_path,
        query,
        options.case_sensitive,
        &mut budget,
        &mut hits,
    )?;
    verify_after_content_access(&target)?;
    Ok(TrackedFolderSearchResult {
        folder_id: target.record.id,
        composition_revision: target.composition_revision,
        canonical_path: target.record.canonical_path,
        directory_identity: target.record.directory_identity,
        relative_path: target.relative,
        hits,
        scanned_files: budget.scanned_files,
        scanned_bytes: budget.scanned_bytes,
        truncated: budget.truncated,
    })
}

#[tauri::command]
pub(crate) fn tracked_folders_list(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
) -> CommandResult<TrackedFolderListResult> {
    list_for_main(paths.inner(), &session_id)
}

#[tauri::command]
pub(crate) fn tracked_folders_add(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    path: String,
) -> CommandResult<TrackedFolderListResult> {
    add_for_main(paths.inner(), &session_id, &path)
}

#[tauri::command]
pub(crate) fn tracked_folders_remove(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    folder_id: String,
) -> CommandResult<TrackedFolderListResult> {
    remove_for_main(paths.inner(), &session_id, &folder_id)
}

#[tauri::command]
pub(crate) fn tracked_folder_list_directory(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    folder_id: String,
    relative_path: String,
    limit: Option<usize>,
) -> CommandResult<TrackedFolderDirectoryResult> {
    list_directory_for_main(
        paths.inner(),
        &session_id,
        &folder_id,
        &relative_path,
        limit,
    )
}

#[tauri::command]
pub(crate) fn tracked_folder_read_file(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    folder_id: String,
    relative_path: String,
    optional_range: Option<TrackedFolderReadRange>,
) -> CommandResult<TrackedFolderReadResult> {
    read_file_for_main(
        paths.inner(),
        &session_id,
        &folder_id,
        &relative_path,
        optional_range,
    )
}

#[tauri::command]
pub(crate) fn tracked_folder_search(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    folder_id: String,
    relative_path: String,
    query: String,
    options: Option<TrackedFolderSearchOptions>,
) -> CommandResult<TrackedFolderSearchResult> {
    search_for_main(
        paths.inner(),
        &session_id,
        &folder_id,
        &relative_path,
        &query,
        options,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        sync::mpsc,
        time::Duration,
    };

    fn fixture(name: &str) -> (tempfile::TempDir, CodeDwellerPaths, PathBuf, PathBuf) {
        let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let source = temp.path().join("source");
        let project = temp.path().join("project");
        let tracked = temp.path().join("tracked");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&tracked).unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            name.to_string(),
            source,
        );
        paths.ensure_directories().unwrap();
        (temp, paths, project, tracked)
    }

    fn ordinary_main(paths: &CodeDwellerPaths, session_id: &str, project: &Path) {
        crate::sessions::ensure_session(paths, session_id, "Main").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            paths,
            session_id,
            Some(project.to_string_lossy().to_string()),
        )
        .unwrap();
    }

    #[test]
    fn tracked_git_authority_allows_nested_aliases_but_not_ancestors_or_siblings() {
        let (temp, paths, project, tracked) = fixture("tracked-git-authority");
        let session_id = "sess-tracked-git-authority";
        ordinary_main(&paths, session_id, &project);
        let nested = tracked.join("src");
        fs::create_dir_all(&nested).unwrap();
        let added = add_for_main(&paths, session_id, &tracked.to_string_lossy()).unwrap();
        let folder = &added.folders[0];
        let root = crate::paths::strip_windows_verbatim_prefix(tracked.canonicalize().unwrap());

        let lexical_alias = nested.join("..");
        let authorized = tracked_folder_for_git_cwd(&paths, session_id, &lexical_alias)
            .expect("a nested path canonicalizes inside the tracked folder");
        ensure_git_repository_within_tracked_folder(&paths, &authorized, &root)
            .expect("the resolved Git root remains inside the tracked folder");
        assert_eq!(authorized.folder_id, folder.id);
        assert_eq!(authorized.canonical_path, root);

        let alias = temp.path().join("tracked-alias");
        create_dir_link(&tracked, &alias);
        let authorized_alias = tracked_folder_for_git_cwd(
            &paths,
            session_id,
            &alias.join("src"),
        )
        .expect("a path alias resolves to the same tracked directory identity");
        ensure_git_repository_within_tracked_folder(&paths, &authorized_alias, &root).unwrap();
        assert_eq!(authorized_alias.directory_identity, folder.directory_identity);

        let sibling = temp.path().join("tracked-sibling");
        fs::create_dir_all(&sibling).unwrap();
        assert!(tracked_folder_for_git_cwd(&paths, session_id, &sibling).is_err());
        assert!(ensure_git_repository_within_tracked_folder(&paths, &authorized, temp.path()).is_err());
    }

    #[cfg(windows)]
    fn create_dir_link(target: &Path, link: &Path) {
        let mut command = std::process::Command::new("cmd");
        command.args([
            "/D", // Never execute the user's cmd.exe AutoRun hooks inside tests.
            "/C",
            "mklink",
            "/J",
            link.to_string_lossy().as_ref(),
            target.to_string_lossy().as_ref(),
        ]);
        crate::windows_spawn::mark_no_window(&mut command);
        let output = command.output().expect("mklink /J runs");
        assert!(
            output.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    fn create_dir_link(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[test]
    fn unc_network_spellings_are_classified_before_any_root_bind() {
        for raw in [
            r"\\server\share\folder",
            r"//server/share/folder",
            r"\\?\UNC\server\share\folder",
            r"//?/UNC/server/share/folder",
        ] {
            assert!(
                path_spelling_is_unc_network(raw),
                "UNC spelling must be recognized lexically before Flint bind: {raw}"
            );
        }
        assert!(!path_spelling_is_unc_network(r"C:\local\folder"));
        assert!(!path_spelling_is_unc_network(r"\\?\C:\local\folder"));
    }

    #[test]
    fn protected_app_state_root_is_admissible_tracked_context() {
        let (_temp, paths, project, _tracked) = fixture("tracked-permission-owned-root");
        let session_id = "sess-f75-permission-owned-root";
        ordinary_main(&paths, session_id, &project);

        let added =
            add_for_main(&paths, session_id, &paths.data_root.to_string_lossy()).unwrap();
        assert_eq!(added.folders.len(), 1);
        assert_eq!(
            comparison_identity(Path::new(&added.folders[0].canonical_path)),
            comparison_identity(&paths.data_root)
        );
    }

    #[test]
    fn tracked_folder_round_trip_reads_without_becoming_source() {
        let (_temp, paths, project, tracked) = fixture("tracked-round-trip");
        let session_id = "sess-f75-round-trip";
        ordinary_main(&paths, session_id, &project);
        fs::create_dir_all(tracked.join("nested")).unwrap();
        fs::write(
            tracked.join("nested").join("notes.txt"),
            "alpha\nneedle here\nomega\n",
        )
        .unwrap();

        let added = add_for_main(&paths, session_id, &tracked.to_string_lossy()).unwrap();
        assert_eq!(added.revision, 1);
        assert_eq!(added.folders.len(), 1);
        let folder_id = added.folders[0].id.clone();
        assert_eq!(
            added.folders[0].availability,
            TrackedFolderAvailability::Available
        );

        let listed =
            list_directory_for_main(&paths, session_id, &folder_id, "nested", None).unwrap();
        assert!(listed.entries.iter().any(|entry| entry.name == "notes.txt"));

        let read = read_file_for_main(
            &paths,
            session_id,
            &folder_id,
            "nested/notes.txt",
            Some(TrackedFolderReadRange {
                start_line: 2,
                end_line: 2,
            }),
        )
        .unwrap();
        assert_eq!(read.content, "needle here");

        let search = search_for_main(
            &paths,
            session_id,
            &folder_id,
            ".",
            "NEEDLE",
            None,
        )
        .unwrap();
        assert_eq!(search.hits.len(), 1);
        assert_eq!(search.hits[0].path, "nested/notes.txt");
        assert_eq!(search.hits[0].line, 2);

        let removed = remove_for_main(&paths, session_id, &folder_id).unwrap();
        assert_eq!(removed.revision, 2);
        assert!(removed.folders.is_empty());
        assert_eq!(
            fs::read_to_string(tracked.join("nested").join("notes.txt")).unwrap(),
            "alpha\nneedle here\nomega\n"
        );
        assert!(
            read_file_for_main(&paths, session_id, &folder_id, "nested/notes.txt", None)
                .is_err()
        );
    }

    #[test]
    fn overlap_and_replaced_identity_fail_closed_but_removal_stays_available() {
        let (_temp, paths, project, tracked) = fixture("tracked-overlap");
        let session_id = "sess-f75-overlap";
        ordinary_main(&paths, session_id, &project);
        let child = tracked.join("child");
        fs::create_dir_all(&child).unwrap();
        fs::write(tracked.join("before.txt"), "before").unwrap();

        let added = add_for_main(&paths, session_id, &tracked.to_string_lossy()).unwrap();
        let folder_id = added.folders[0].id.clone();
        assert_eq!(
            read_roots_for_main(&paths, session_id).unwrap(),
            vec![permission_target_for_main(&paths, session_id, &folder_id, ".").unwrap()],
            "Main's read-only folder must be available to the read-side host scope"
        );
        let broker = crate::native_broker::BrokerAuthority::new(
            read_roots_for_main(&paths, session_id).unwrap(),
            Vec::new(),
        ).unwrap();
        assert!(broker.authorize_path(&tracked.join("readable.txt"), false).is_ok());
        assert!(broker.authorize_path(&tracked.join("readable.txt"), true).is_err(),
            "a tracked Read folder must never become a broker write capability");
        assert!(add_for_main(&paths, session_id, &child.to_string_lossy()).is_err());
        assert!(
            crate::sessions::apply_session_root_command(
                &paths,
                session_id,
                Some(&tracked.to_string_lossy())
            )
            .is_err()
        );

        fs::remove_dir_all(&tracked).unwrap();
        fs::create_dir_all(&tracked).unwrap();
        fs::write(tracked.join("after.txt"), "after").unwrap();
        let projected = list_for_main(&paths, session_id).unwrap();
        assert_eq!(
            projected.folders[0].availability,
            TrackedFolderAvailability::IdentityChanged
        );
        assert!(read_file_for_main(&paths, session_id, &folder_id, "after.txt", None).is_err());
        assert!(remove_for_main(&paths, session_id, &folder_id).is_ok());
        assert!(tracked.join("after.txt").is_file());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn add_admission_same_path_swap_cannot_retarget_into_primary_project() {
        let (_temp, paths, project, tracked) = fixture("tracked-add-admission-swap");
        let session_id = "sess-f75-add-admission-swap";
        ordinary_main(&paths, session_id, &project);
        fs::write(project.join("project-secret.txt"), "project-secret").unwrap();
        fs::write(tracked.join("tracked-only.txt"), "tracked-original").unwrap();
        let parked = tracked.parent().unwrap().join("tracked-original-parked");

        let (admitted_sender, admitted) = mpsc::channel();
        let (resume, resume_receiver) = mpsc::channel();
        let _pause_guard = TestPauseGuard::install(
            &ADD_ADMISSION_TEST_PAUSE,
            ContentAccessTestPause {
                session_id: session_id.to_string(),
                admitted: admitted_sender,
                resume: Arc::new(Mutex::new(resume_receiver)),
            },
        );

        let added = std::thread::scope(|scope| {
            let add = scope.spawn(|| add_for_main(&paths, session_id, &tracked.to_string_lossy()));
            admitted
                .recv_timeout(Duration::from_secs(10))
                .expect("tracked-folder add never reached admission");

            fs::rename(&tracked, &parked).unwrap();
            create_dir_link(&project, &tracked);
            resume.send(()).unwrap();
            add.join().unwrap().unwrap()
        });

        assert_eq!(added.folders.len(), 1);
        let folder = &added.folders[0];
        assert_eq!(
            folder.directory_identity,
            crate::worker_filesystem::directory_instance_identity(&parked).unwrap(),
            "persisted physical identity must belong to the directory handle admitted before the swap"
        );
        assert_ne!(
            folder.directory_identity,
            crate::worker_filesystem::directory_instance_identity(&project).unwrap(),
            "same-path replacement must not retarget admission to the protected primary project"
        );
        assert_eq!(
            list_for_main(&paths, session_id).unwrap().folders[0].availability,
            TrackedFolderAvailability::IdentityChanged,
            "the replaced pathname must immediately fail closed"
        );
        assert!(
            read_file_for_main(
                &paths,
                session_id,
                &folder.id,
                "project-secret.txt",
                None,
            )
            .is_err(),
            "a post-bind junction/symlink swap must never expose primary-project bytes"
        );
    }

    #[test]
    fn delegated_and_subsystem_owned_sessions_cannot_use_tracked_composition() {
        let (_temp, paths, project, tracked) = fixture("tracked-main-only");
        let parent = "sess-f75-main-owner";
        ordinary_main(&paths, parent, &project);
        let run = crate::sessions::create_legacy_run_session_fixture(
            &paths,
            parent,
            "CODING",
            "objective",
        )
        .unwrap();
        assert!(list_for_main(&paths, run.session_id()).is_err());

        let bridge_session = "sess-bridge-discord";
        crate::sessions::ensure_session(&paths, bridge_session, "Discord").unwrap();
        assert!(list_for_main(&paths, bridge_session).is_err());
        assert!(
            add_for_main(&paths, bridge_session, &tracked.to_string_lossy()).is_err(),
            "messaging bridge-owned sessions must not create tracked composition"
        );

        let pulse_session = "sess-f75-pulse-owner";
        crate::sessions::ensure_session(&paths, pulse_session, "Pulse").unwrap();
        let timestamp = Local::now().to_rfc3339();
        fs::write(
            paths.pulse.join("pulses.json"),
            serde_json::to_vec_pretty(&json!({
                "schemaVersion": 3,
                "pulseSeq": 1,
                "pulses": [{
                    "id": "pulse-f75",
                    "sessionId": pulse_session,
                    "title": "Pulse",
                    "behavior": "custom_task",
                    "taskDescription": "check",
                    "intervalSeconds": 60,
                    "intervalCount": 1,
                    "intervalUnit": "minutes",
                    "startAtHour": 0,
                    "startAtMinute": 0,
                    "missedRunBehavior": "skip",
                    "enabled": true,
                    "requireUserReview": false,
                    "notifyOnFailure": true,
                    "deferWhenBusy": true,
                    "deferRetrySeconds": 60,
                    "failureThreshold": 3,
                    "lastRunAt": null,
                    "nextRunAt": timestamp,
                    "consecutiveFailures": 0,
                    "pausedReason": null,
                    "createdAt": timestamp,
                    "updatedAt": timestamp
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(list_for_main(&paths, pulse_session).is_err());
    }

    #[test]
    fn successful_remove_is_the_content_revocation_boundary() {
        let (_temp, paths, project, tracked) = fixture("tracked-remove-race");
        let session_id = "sess-f75-remove-race";
        ordinary_main(&paths, session_id, &project);
        fs::write(tracked.join("notes.txt"), "still here").unwrap();
        let folder_id = add_for_main(&paths, session_id, &tracked.to_string_lossy())
            .unwrap()
            .folders[0]
            .id
            .clone();

        let (admitted_sender, admitted) = mpsc::channel();
        let (resume, resume_receiver) = mpsc::channel();
        let _pause_guard = TestPauseGuard::install(
            &CONTENT_ACCESS_TEST_PAUSE,
            ContentAccessTestPause {
                session_id: session_id.to_string(),
                admitted: admitted_sender,
                resume: Arc::new(Mutex::new(resume_receiver)),
            },
        );

        std::thread::scope(|scope| {
            let read = scope.spawn(|| {
                read_file_for_main(&paths, session_id, &folder_id, "notes.txt", None)
            });
            admitted
                .recv_timeout(Duration::from_secs(10))
                .expect("tracked-folder read never reached admission");

            let (tx, rx) = mpsc::channel();
            let remove_paths = &paths;
            let remove_folder_id = &folder_id;
            scope.spawn(move || {
                tx.send(remove_for_main(remove_paths, session_id, remove_folder_id))
                    .unwrap();
            });
            assert!(
                rx.recv_timeout(Duration::from_millis(100)).is_err(),
                "remove returned while an admitted tracked read still held composition authority"
            );
            resume.send(()).unwrap();
            assert_eq!(read.join().unwrap().unwrap().content, "still here");
            assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap().is_ok());
        });

        assert!(
            read_file_for_main(&paths, session_id, &folder_id, "notes.txt", None).is_err(),
            "successful removal must revoke identical subsequent tracked reads"
        );
    }

    #[test]
    fn tracked_composition_is_persistent_and_isolated_per_main_session() {
        let (_temp, paths, project_a, tracked_a) = fixture("tracked-owner-isolation");
        let project_b = project_a.parent().unwrap().join("project-b");
        let tracked_b = project_a.parent().unwrap().join("tracked-b");
        fs::create_dir_all(&project_b).unwrap();
        fs::create_dir_all(&tracked_b).unwrap();
        fs::write(tracked_a.join("a.txt"), "A").unwrap();
        fs::write(tracked_b.join("b.txt"), "B").unwrap();

        ordinary_main(&paths, "sess-f75-a", &project_a);
        ordinary_main(&paths, "sess-f75-b", &project_b);
        let a = add_for_main(&paths, "sess-f75-a", &tracked_a.to_string_lossy()).unwrap();
        let a_id = a.folders[0].id.clone();
        let a_identity = a.folders[0].directory_identity.clone();

        // The side record is the durable source of truth: another read gets
        // the same id/identity/revision without any renderer-owned state.
        let a_reloaded = list_for_main(&paths, "sess-f75-a").unwrap();
        assert_eq!(a_reloaded.revision, 1);
        assert_eq!(a_reloaded.folders[0].id, a_id);
        assert_eq!(a_reloaded.folders[0].directory_identity, a_identity);

        let b_empty = list_for_main(&paths, "sess-f75-b").unwrap();
        assert!(b_empty.folders.is_empty());
        assert!(
            read_file_for_main(&paths, "sess-f75-b", &a_id, "a.txt", None).is_err(),
            "another Main session must not gain tracked authority from a known folder id"
        );

        let b = add_for_main(&paths, "sess-f75-b", &tracked_b.to_string_lossy()).unwrap();
        assert_ne!(b.folders[0].id, a_id);
        assert_eq!(
            read_file_for_main(&paths, "sess-f75-a", &a_id, "a.txt", None)
                .unwrap()
                .content,
            "A"
        );
    }

    #[test]
    fn tracked_composition_and_additional_writable_locations_are_independent() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let (_temp, paths, project, tracked) = fixture("tracked-write-independence");
        let session_id = "sess-f75-write-independent";
        ordinary_main(&paths, session_id, &project);
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);
        let workspace_root_id = crate::tool_loop::project_root_id(&project);

        let added = add_for_main(&paths, session_id, &tracked.to_string_lossy()).unwrap();
        let folder_id = added.folders[0].id.clone();
        assert!(
            crate::path_authority::list_additional_roots(&workspace_root_id).is_empty(),
            "tracking must never mint an Additional Writable Location"
        );

        crate::path_authority::add_additional_root(
            &paths,
            &workspace_root_id,
            &tracked.to_string_lossy(),
        )
        .unwrap();
        assert_eq!(
            crate::path_authority::list_additional_roots(&workspace_root_id).len(),
            1
        );
        let composition = list_for_main(&paths, session_id).unwrap();
        assert_eq!(composition.folders.len(), 1);
        assert_eq!(composition.folders[0].id, folder_id);

        remove_for_main(&paths, session_id, &folder_id).unwrap();
        assert!(read_roots_for_main(&paths, session_id).unwrap().is_empty(),
            "revoked Read authority must not survive in the host scope");
        assert_eq!(
            crate::path_authority::list_additional_roots(&workspace_root_id).len(),
            1,
            "removing tracked composition must not revoke an independent write grant"
        );

        assert!(
            crate::path_authority::remove_additional_root(
                &paths,
                &workspace_root_id,
                &tracked.to_string_lossy(),
            )
            .unwrap()
        );
        assert!(list_for_main(&paths, session_id).unwrap().folders.is_empty());
        crate::path_authority::reset_additional_roots_for_tests();
    }
}
