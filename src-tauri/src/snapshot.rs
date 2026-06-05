use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{
        current_daily_log_path, emit_execution_event, ExecutionEvent, ExecutionEventType,
    },
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tauri::{AppHandle, State};

const SNAPSHOT_DIRS: &[&str] = &[
    "sessions",
    "memory",
    "knowledge",
    "skills",
    "config",
    "boot",
    "cavemen",
    "pulse",
    "tasks",
    "souls",
    "the_cave",
];

const EXCLUDED_DIRS: &[&str] = &["models", "snapshots", "logs", "cache"];

const FIXED_TRIGGERS: &[&str] = &[
    "pre-restore",
    "autonomous-session-start",
    "model-profile-save",
    "pre-knowledge-graph-write",
    "pre-soul-write",
];

const ACTION_CLASSES: &[&str] = &[
    "action:reversible-local",
    "action:destructive-local",
    "action:host-destructive",
    "action:secret-egress",
    "action:security-root-mutation",
    "action:host-persistence",
    "action:external-irreversible",
    "action:runtime-bypass",
    "action:network-access",
    "action:read-file",
    "action:write-file",
    "reversible-local",
    "destructive-local",
];

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotMetadata {
    pub id: String,
    pub timestamp: String,
    pub trigger: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotRestoreResult {
    pub restored_snapshot_id: String,
    pub pre_restore_snapshot_id: String,
    pub restored: bool,
    pub data_root: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotProbeSummary {
    pub chunk: &'static str,
    pub data_root: String,
    pub create_id: String,
    pub create_trigger: String,
    pub manifest_has_fields: bool,
    pub correct_dir_structure: bool,
    pub models_excluded: bool,
    pub restore_created_pre_snapshot: bool,
    pub restore_aborted_on_pre_snapshot_failure: bool,
    pub state_preserved_after_abort: bool,
    pub list_sorted_newest_first: bool,
    pub snapshot_created_event_in_log: bool,
    pub snapshot_failed_event_emitted: bool,
    pub snapshot_failed_not_panic: bool,
    pub write_permission_error_code: String,
    pub included_dirs: Vec<&'static str>,
    pub excluded_dirs: Vec<&'static str>,
    pub timestamp: String,
}

#[derive(Clone)]
struct RestoreOptions {
    pre_restore_id_override: Option<String>,
}

#[tauri::command]
pub async fn snapshot_create(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    trigger: String,
) -> CommandResult<SnapshotMetadata> {
    let paths = paths.inner().clone();
    run_snapshot_blocking(move || create_snapshot_sync(&app, &paths, &trigger)).await
}

#[tauri::command]
pub async fn snapshot_restore(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    id: String,
) -> CommandResult<SnapshotRestoreResult> {
    let paths = paths.inner().clone();
    run_snapshot_blocking(move || restore_snapshot_sync(&app, &paths, &id)).await
}

#[tauri::command]
pub async fn snapshot_list(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<Vec<SnapshotMetadata>> {
    let paths = paths.inner().clone();
    run_snapshot_blocking(move || list_snapshots_sync(&paths)).await
}

#[tauri::command]
pub async fn snapshot_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<SnapshotProbeSummary> {
    let paths = paths.inner().clone();
    run_snapshot_blocking(move || run_probe_sync(&app, &paths)).await
}

pub fn create_snapshot_sync(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    trigger: &str,
) -> CommandResult<SnapshotMetadata> {
    create_snapshot_with_id_sync(app, paths, trigger, None)
}

pub(crate) fn create_snapshot_with_id_for_probe(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    trigger: &str,
    id: String,
) -> CommandResult<SnapshotMetadata> {
    create_snapshot_with_id_sync(app, paths, trigger, Some(id))
}

fn create_snapshot_with_id_sync(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    trigger: &str,
    id_override: Option<String>,
) -> CommandResult<SnapshotMetadata> {
    if !is_allowed_trigger(trigger) {
        return snapshot_failed(
            app,
            paths,
            format!("Unsupported snapshot trigger: {trigger}"),
            format!("Trigger is outside the V3 T-04 trigger list: {trigger}"),
        );
    }

    let id = id_override.unwrap_or_else(|| make_snapshot_id(trigger));
    let snapshot_dir = paths.snapshots.join(&id);
    let timestamp = Local::now().to_rfc3339();

    let result = (|| -> CommandResult<SnapshotMetadata> {
        fs::create_dir_all(&paths.snapshots).map_err(|error| {
            CommandError::SnapshotFailed(format!("create snapshots dir: {error}"))
        })?;
        fs::create_dir(&snapshot_dir).map_err(|error| {
            CommandError::SnapshotFailed(format!("create snapshot dir: {error}"))
        })?;
        write_snapshot_payload(app, paths, &snapshot_dir, &id, trigger, timestamp)
    })();

    match result {
        Ok(metadata) => {
            emit_snapshot_created(app, paths, &metadata)?;
            Ok(metadata)
        }
        Err(error) => snapshot_failed(
            app,
            paths,
            format!("Snapshot create failed: {}", command_error_message(&error)),
            format!(
                "snapshot_id={id}; path={}; error={error:?}",
                snapshot_dir.display()
            ),
        ),
    }
}

pub fn restore_snapshot_sync(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    id: &str,
) -> CommandResult<SnapshotRestoreResult> {
    restore_snapshot_with_options_sync(
        app,
        paths,
        id,
        RestoreOptions {
            pre_restore_id_override: None,
        },
    )
}

fn restore_snapshot_with_options_sync(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    id: &str,
    options: RestoreOptions,
) -> CommandResult<SnapshotRestoreResult> {
    let snapshot_dir = match snapshot_dir_for_id(paths, id) {
        Ok(path) => path,
        Err(error) => {
            return snapshot_failed(
                app,
                paths,
                format!("Snapshot restore failed: {}", command_error_message(&error)),
                format!("invalid snapshot_id={id}; error={error:?}"),
            );
        }
    };

    if !snapshot_dir.is_dir() {
        return snapshot_failed(
            app,
            paths,
            format!("Snapshot not found: {id}"),
            format!(
                "Snapshot directory does not exist: {}",
                snapshot_dir.display()
            ),
        );
    }

    let manifest_path = snapshot_dir.join("snapshot.json");
    if !manifest_path.is_file() {
        return snapshot_failed(
            app,
            paths,
            format!("Snapshot manifest missing: {id}"),
            format!(
                "Snapshot manifest does not exist: {}",
                manifest_path.display()
            ),
        );
    }

    let pre_restore = create_snapshot_with_id_sync(
        app,
        paths,
        "pre-restore",
        options.pre_restore_id_override.clone(),
    )?;

    let result = (|| -> CommandResult<()> {
        for dir in SNAPSHOT_DIRS {
            let src = snapshot_dir.join(dir);
            let dest = paths.data_root.join(dir);
            remove_dir_if_exists(&dest)?;
            if src.exists() {
                copy_dir_recursive(&src, &dest)?;
            }
        }
        Ok(())
    })();

    match result {
        Ok(()) => Ok(SnapshotRestoreResult {
            restored_snapshot_id: id.to_string(),
            pre_restore_snapshot_id: pre_restore.id,
            restored: true,
            data_root: paths.data_root.to_string_lossy().to_string(),
            timestamp: Local::now().to_rfc3339(),
        }),
        Err(error) => snapshot_failed(
            app,
            paths,
            format!("Snapshot restore failed: {}", command_error_message(&error)),
            format!("snapshot_id={id}; error={error:?}"),
        ),
    }
}

fn list_snapshots_sync(paths: &CodeDwellerPaths) -> CommandResult<Vec<SnapshotMetadata>> {
    if !paths.snapshots.exists() {
        return Ok(Vec::new());
    }

    let mut snapshots = Vec::new();
    for entry in fs::read_dir(&paths.snapshots)
        .map_err(|error| CommandError::SnapshotFailed(format!("list snapshots: {error}")))?
    {
        let entry = entry.map_err(|error| {
            CommandError::SnapshotFailed(format!("read snapshot entry: {error}"))
        })?;
        if !entry
            .file_type()
            .map_err(|error| {
                CommandError::SnapshotFailed(format!("read snapshot file type: {error}"))
            })?
            .is_dir()
        {
            continue;
        }

        let manifest_path = entry.path().join("snapshot.json");
        let Ok(raw) = fs::read_to_string(&manifest_path) else {
            continue;
        };
        let Ok(metadata) = serde_json::from_str::<SnapshotMetadata>(&raw) else {
            continue;
        };
        snapshots.push(metadata);
    }

    snapshots.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    Ok(snapshots)
}

fn run_probe_sync(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
) -> CommandResult<SnapshotProbeSummary> {
    let stamp = Local::now().format("%Y%m%d%H%M%S%3f").to_string();
    let probe_file = paths.config.join("t04-snapshot-probe.txt");
    let model_probe_file = paths
        .models
        .join(format!("t04-model-exclusion-{stamp}.txt"));
    let initial_value = format!("before-restore-{stamp}");
    let mutated_value = format!("after-restore-{stamp}");
    let abort_value = format!("abort-before-mutation-{stamp}");

    fs::create_dir_all(&paths.config).map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("create probe config dir: {error}"))
    })?;
    fs::create_dir_all(&paths.models).map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("create probe models dir: {error}"))
    })?;
    fs::write(&probe_file, &initial_value)
        .map_err(|error| CommandError::SnapshotProbeFailed(format!("write probe file: {error}")))?;
    fs::write(&model_probe_file, format!("excluded-model-{stamp}")).map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("write model exclusion probe: {error}"))
    })?;

    let created = create_snapshot_sync(app, paths, "model-profile-save")?;
    std::thread::sleep(Duration::from_millis(8));
    let newest = create_snapshot_sync(app, paths, "pre-soul-write")?;

    let snapshot_dir = paths.snapshots.join(&created.id);
    let manifest = read_manifest(&snapshot_dir.join("snapshot.json"))?;
    let manifest_has_fields = manifest.id == created.id
        && !manifest.timestamp.trim().is_empty()
        && manifest.trigger == "model-profile-save"
        && manifest.size > 0;
    let correct_dir_structure = SNAPSHOT_DIRS
        .iter()
        .all(|dir| snapshot_dir.join(dir).is_dir());
    let models_excluded = !snapshot_dir.join("models").exists()
        && !snapshot_dir
            .join("models")
            .join(model_probe_file.file_name().unwrap_or_default())
            .exists();

    fs::write(&probe_file, &mutated_value).map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("mutate probe file: {error}"))
    })?;
    let restore = restore_snapshot_sync(app, paths, &created.id)?;
    let restored_value = fs::read_to_string(&probe_file).map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("read restored probe file: {error}"))
    })?;
    let pre_restore_probe_value = fs::read_to_string(
        paths
            .snapshots
            .join(&restore.pre_restore_snapshot_id)
            .join("config")
            .join("t04-snapshot-probe.txt"),
    )
    .map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("read pre-restore snapshot probe: {error}"))
    })?;
    let restore_created_pre_snapshot = restore.restored
        && restored_value == initial_value
        && pre_restore_probe_value == mutated_value;

    fs::write(&probe_file, &abort_value).map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("write abort probe file: {error}"))
    })?;
    let blocked_pre_restore_id = format!("__t04_pre_restore_blocker_{stamp}");
    let blocker_path = paths.snapshots.join(&blocked_pre_restore_id);
    fs::write(
        &blocker_path,
        "blocks pre-restore snapshot directory creation",
    )
    .map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("write pre-restore blocker: {error}"))
    })?;
    let abort_result = restore_snapshot_with_options_sync(
        app,
        paths,
        &newest.id,
        RestoreOptions {
            pre_restore_id_override: Some(blocked_pre_restore_id.clone()),
        },
    );
    let state_after_abort = fs::read_to_string(&probe_file).map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("read abort probe file: {error}"))
    })?;
    let _ = fs::remove_file(&blocker_path);
    let restore_aborted_on_pre_snapshot_failure = abort_result.is_err();
    let state_preserved_after_abort = state_after_abort == abort_value;

    let permission_probe_id = format!("__t04_permission_denied_{stamp}");
    let permission_probe_dir = paths.snapshots.join(&permission_probe_id);
    fs::create_dir_all(&permission_probe_dir).map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("create permission probe dir: {error}"))
    })?;
    let permission_manifest = permission_probe_dir.join("snapshot.json");
    fs::write(&permission_manifest, "read-only manifest").map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("create permission probe manifest: {error}"))
    })?;
    set_readonly(&permission_manifest, true)?;
    let permission_result = write_snapshot_payload(
        app,
        paths,
        &permission_probe_dir,
        &permission_probe_id,
        "model-profile-save",
        Local::now().to_rfc3339(),
    );
    let write_permission_error_code = match permission_result {
        Ok(_) => String::new(),
        Err(error) => {
            let message = command_error_message(&error);
            let _ = snapshot_failed::<()>(
                app,
                paths,
                format!("Snapshot create failed: {message}"),
                format!(
                    "snapshot_id={permission_probe_id}; path={}; error={error:?}",
                    permission_manifest.display()
                ),
            );
            "SNAPSHOT_FAILED".to_string()
        }
    };
    let _ = set_readonly(&permission_manifest, false);
    let _ = fs::remove_dir_all(&permission_probe_dir);

    let listed = list_snapshots_sync(paths)?;
    let list_sorted_newest_first = listed
        .windows(2)
        .all(|pair| pair[0].timestamp >= pair[1].timestamp)
        && index_of_snapshot(&listed, &newest.id) < index_of_snapshot(&listed, &created.id);

    let log_body = fs::read_to_string(current_daily_log_path(paths)).map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("read execution log: {error}"))
    })?;
    let snapshot_created_event_in_log = log_body.contains("\"type\":\"snapshotCreated\"")
        && log_body.contains(&format!("\"snapshotId\":\"{}\"", created.id));
    let snapshot_failed_event_emitted = log_body.contains("\"code\":\"SNAPSHOT_FAILED\"")
        && (log_body.contains(&blocked_pre_restore_id) || log_body.contains(&permission_probe_id));
    let snapshot_failed_not_panic = snapshot_failed_event_emitted
        && restore_aborted_on_pre_snapshot_failure
        && !write_permission_error_code.is_empty();

    let summary = SnapshotProbeSummary {
        chunk: "T-04",
        data_root: paths.data_root.to_string_lossy().to_string(),
        create_id: created.id,
        create_trigger: created.trigger,
        manifest_has_fields,
        correct_dir_structure,
        models_excluded,
        restore_created_pre_snapshot,
        restore_aborted_on_pre_snapshot_failure,
        state_preserved_after_abort,
        list_sorted_newest_first,
        snapshot_created_event_in_log,
        snapshot_failed_event_emitted,
        snapshot_failed_not_panic,
        write_permission_error_code,
        included_dirs: SNAPSHOT_DIRS.to_vec(),
        excluded_dirs: EXCLUDED_DIRS.to_vec(),
        timestamp: Local::now().to_rfc3339(),
    };

    fs::write(
        paths.cache.join("snapshot-verification-state.json"),
        serde_json::to_vec_pretty(&summary).map_err(|error| {
            CommandError::SnapshotProbeFailed(format!("serialize probe summary: {error}"))
        })?,
    )
    .map_err(|error| CommandError::SnapshotProbeFailed(format!("write probe summary: {error}")))?;

    Ok(summary)
}

fn write_snapshot_payload(
    _app: &AppHandle,
    paths: &CodeDwellerPaths,
    snapshot_dir: &Path,
    id: &str,
    trigger: &str,
    timestamp: String,
) -> CommandResult<SnapshotMetadata> {
    for dir in SNAPSHOT_DIRS {
        let src = paths.data_root.join(dir);
        let dest = snapshot_dir.join(dir);
        if src.exists() {
            copy_dir_recursive(&src, &dest)?;
        }
    }

    let size = dir_size_bytes(snapshot_dir)?;
    let metadata = SnapshotMetadata {
        id: id.to_string(),
        timestamp,
        trigger: trigger.to_string(),
        size,
    };
    let body = serde_json::to_vec_pretty(&metadata)
        .map_err(|error| CommandError::SnapshotFailed(format!("serialize manifest: {error}")))?;
    fs::write(snapshot_dir.join("snapshot.json"), body)
        .map_err(|error| CommandError::SnapshotFailed(format!("write manifest: {error}")))?;

    Ok(metadata)
}

fn emit_snapshot_created(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    metadata: &SnapshotMetadata,
) -> CommandResult<()> {
    let event = ExecutionEvent {
        event_type: ExecutionEventType::SnapshotCreated,
        payload: json!({
            "snapshotId": metadata.id,
            "trigger": metadata.trigger,
            "timestamp": metadata.timestamp,
            "size": metadata.size,
            "dataRoot": paths.data_root,
        }),
    };
    emit_execution_event(app, paths, &event)
}

fn snapshot_failed<T>(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    message: String,
    stack: String,
) -> CommandResult<T> {
    let event = ExecutionEvent {
        event_type: ExecutionEventType::ErrorOccurred,
        payload: json!({
            "module": "snapshot",
            "code": "SNAPSHOT_FAILED",
            "message": message,
            "stack": stack,
        }),
    };
    if let Err(error) = emit_execution_event(app, paths, &event) {
        return Err(CommandError::SnapshotFailed(format!(
            "SNAPSHOT_FAILED emission failed after snapshot error: {error:?}"
        )));
    }
    Err(CommandError::SnapshotFailed(message))
}

async fn run_snapshot_blocking<T, F>(work: F) -> CommandResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> CommandResult<T> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| CommandError::SnapshotFailed(format!("snapshot task failed: {error}")))?
}

fn copy_dir_recursive(src: &Path, dest: &Path) -> CommandResult<()> {
    fs::create_dir_all(dest).map_err(|error| {
        CommandError::SnapshotFailed(format!("create {}: {error}", dest.display()))
    })?;
    for entry in fs::read_dir(src)
        .map_err(|error| CommandError::SnapshotFailed(format!("read {}: {error}", src.display())))?
    {
        let entry = entry
            .map_err(|error| CommandError::SnapshotFailed(format!("read dir entry: {error}")))?;
        let src_path = entry.path();
        let dest_path = dest.join(entry.file_name());
        let file_type = entry
            .file_type()
            .map_err(|error| CommandError::SnapshotFailed(format!("read file type: {error}")))?;
        if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dest_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dest_path).map_err(|error| {
                CommandError::SnapshotFailed(format!(
                    "copy {} to {}: {error}",
                    src_path.display(),
                    dest_path.display()
                ))
            })?;
        }
    }
    Ok(())
}

fn remove_dir_if_exists(path: &Path) -> CommandResult<()> {
    if !path.exists() {
        return Ok(());
    }
    fs::remove_dir_all(path).map_err(|error| {
        CommandError::SnapshotFailed(format!("remove {}: {error}", path.display()))
    })
}

fn dir_size_bytes(path: &Path) -> CommandResult<u64> {
    if !path.exists() {
        return Ok(0);
    }

    let mut size = 0;
    for entry in fs::read_dir(path).map_err(|error| {
        CommandError::SnapshotFailed(format!("read {}: {error}", path.display()))
    })? {
        let entry = entry
            .map_err(|error| CommandError::SnapshotFailed(format!("read dir entry: {error}")))?;
        let file_type = entry
            .file_type()
            .map_err(|error| CommandError::SnapshotFailed(format!("read file type: {error}")))?;
        if file_type.is_dir() {
            size += dir_size_bytes(&entry.path())?;
        } else if file_type.is_file() {
            size += entry
                .metadata()
                .map_err(|error| {
                    CommandError::SnapshotFailed(format!("read file metadata: {error}"))
                })?
                .len();
        }
    }
    Ok(size)
}

fn read_manifest(path: &Path) -> CommandResult<SnapshotMetadata> {
    let raw = fs::read_to_string(path).map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("read manifest {}: {error}", path.display()))
    })?;
    serde_json::from_str(&raw).map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("parse manifest {}: {error}", path.display()))
    })
}

fn set_readonly(path: &Path, readonly: bool) -> CommandResult<()> {
    let mut permissions = fs::metadata(path)
        .map_err(|error| {
            CommandError::SnapshotProbeFailed(format!(
                "read permissions {}: {error}",
                path.display()
            ))
        })?
        .permissions();
    permissions.set_readonly(readonly);
    fs::set_permissions(path, permissions).map_err(|error| {
        CommandError::SnapshotProbeFailed(format!("set readonly {}: {error}", path.display()))
    })
}

fn snapshot_dir_for_id(paths: &CodeDwellerPaths, id: &str) -> CommandResult<PathBuf> {
    if id.trim().is_empty() || id.contains("..") || id.contains('/') || id.contains('\\') {
        return Err(CommandError::SnapshotFailed(format!(
            "invalid snapshot id: {id}"
        )));
    }
    Ok(paths.snapshots.join(id))
}

fn is_allowed_trigger(trigger: &str) -> bool {
    if FIXED_TRIGGERS.contains(&trigger) {
        return true;
    }
    if let Some(action_class) = trigger.strip_prefix("pre-") {
        return ACTION_CLASSES.contains(&action_class);
    }
    false
}

fn make_snapshot_id(trigger: &str) -> String {
    let timestamp = Local::now().format("%Y-%m-%dT%H-%M-%S-%9f").to_string();
    let safe_trigger: String = trigger
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .take(50)
        .collect();
    format!("{timestamp}-{safe_trigger}")
}

fn index_of_snapshot(snapshots: &[SnapshotMetadata], id: &str) -> usize {
    snapshots
        .iter()
        .position(|snapshot| snapshot.id == id)
        .unwrap_or(usize::MAX)
}

fn command_error_message(error: &CommandError) -> String {
    match error {
        CommandError::VerificationWriteFailed(message)
        | CommandError::PingFailed(message)
        | CommandError::RendererEventRejected(message)
        | CommandError::EventEmitFailed(message)
        | CommandError::ExecutionLogWriteFailed(message)
        | CommandError::SerializationFailed(message)
        | CommandError::PanelStateWriteFailed(message)
        | CommandError::ErrorProbeFailed(message)
        | CommandError::SnapshotFailed(message)
        | CommandError::SnapshotProbeFailed(message)
        | CommandError::ModelLoadFailed(message)
        | CommandError::SidecarProbeFailed(message)
        | CommandError::ModelControlFailed(message)
        | CommandError::ModelControlProbeFailed(message)
        | CommandError::FrontierProviderFailed(message)
        | CommandError::FrontierProviderProbeFailed(message)
        | CommandError::SubscriptionFailed(message)
        | CommandError::SubscriptionProbeFailed(message)
        | CommandError::PermissionFailed(message)
        | CommandError::PermissionProbeFailed(message)
        | CommandError::AutonomousFailed(message)
        | CommandError::AutonomousProbeFailed(message)
        | CommandError::ToolFailed(message)
        | CommandError::ToolProbeFailed(message)
        | CommandError::InferenceFailed(message)
        | CommandError::InferenceProbeFailed(message)
        | CommandError::ModelProfileFailed(message)
        | CommandError::ModelProfileProbeFailed(message)
        | CommandError::EmbeddingFailed(message)
        | CommandError::ChatFailed(message)
        | CommandError::ChatProbeFailed(message)
        | CommandError::ChatCompletionProbeFailed(message)
        | CommandError::SmartPasteProbeFailed(message)
        | CommandError::TaskBoardFailed(message)
        | CommandError::TaskBoardProbeFailed(message)
        | CommandError::CompactFailed(message)
        | CommandError::CompactProbeFailed(message)
        | CommandError::TokenCounterProbeFailed(message)
        | CommandError::SessionFailed(message)
        | CommandError::SessionProbeFailed(message)
        | CommandError::IncognitoBlocked(message)
        | CommandError::IncognitoProbeFailed(message)
        | CommandError::SlashCommandFailed(message)
        | CommandError::SlashProbeFailed(message)
        | CommandError::BootFailed(message)
        | CommandError::BootProbeFailed(message)
        | CommandError::BootstrapFailed(message)
        | CommandError::KnowledgeFailed(message)
        | CommandError::KnowledgeProbeFailed(message)
        | CommandError::PulseFailed(message)
        | CommandError::PulseProbeFailed(message)
        | CommandError::SubAgentFailed(message)
        | CommandError::SubAgentProbeFailed(message)
        | CommandError::BrowserFailed(message)
        | CommandError::BrowserProbeFailed(message)
        | CommandError::ConsoleFailed(message)
        | CommandError::ConsoleProbeFailed(message)
        | CommandError::MessagingFailed(message)
        | CommandError::MessagingProbeFailed(message)
        | CommandError::DataPortabilityFailed(message)
        | CommandError::DataPortabilityProbeFailed(message)
        | CommandError::PreferencesFailed(message) => message.clone(),
    }
}
