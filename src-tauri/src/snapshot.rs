use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{fs, path::Path};
use tauri::AppHandle;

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

const FIXED_TRIGGERS: &[&str] = &[
    "pre-restore",
    "pre-data-import-overwrite",
    "autonomous-session-start",
    "pre-knowledge-graph-write",
    "pre-soul-write",
];

/// Max snapshots retained per trigger. Each snapshot is a full recursive copy of
/// the data root, so an uncapped trigger silently balloons to tens of GB over
/// time (the routine `model-profile-save` path did exactly this). After every
/// successful create we prune the oldest snapshots for that trigger beyond this
/// many. Pruning is scoped to dirs carrying a `snapshot.json` manifest, so
/// foreign entries under the snapshots root (e.g. `code-mode/`) are never touched.
const SNAPSHOT_RETENTION_PER_TRIGGER: usize = 8;

fn is_permission_trigger(value: &str) -> bool {
    crate::permission_registry::CAPABILITY_KEYS.contains(&value)
        || crate::permission_registry::PROTECTED_ACTION_KEYS.contains(&value)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotMetadata {
    pub id: String,
    pub timestamp: String,
    pub trigger: String,
    pub size: u64,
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
    let timestamp = Utc::now().to_rfc3339();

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
            // Best-effort retention: never let a trigger's snapshots accumulate
            // unbounded. A prune failure must not fail the snapshot itself.
            prune_snapshots_for_trigger(paths, trigger);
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
            // Snapshots include live session JSON. A long fs::copy keeps its
            // source open and otherwise races Windows atomic session replace.
            let is_live_session_json = src_path.extension().is_some_and(|ext| ext == "json")
                && src_path.parent().and_then(Path::file_name).is_some_and(|name| name == "sessions");
            let copied = if is_live_session_json {
                crate::sessions::with_session_file_read(&src_path, || fs::copy(&src_path, &dest_path))
                    .map_err(|error| CommandError::SnapshotFailed(format!("lock session snapshot {}: {error}", src_path.display())))?
            } else {
                fs::copy(&src_path, &dest_path)
            };
            copied.map_err(|error| {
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

/// Prune the oldest snapshots for a given trigger beyond
/// `SNAPSHOT_RETENTION_PER_TRIGGER`. Only directories that carry a parseable
/// `snapshot.json` manifest for THIS trigger are considered — so foreign entries
/// under the snapshots root (`code-mode/`, or anything a future feature parks
/// there) are structurally invisible to pruning, and other triggers' snapshots
/// are never counted or removed. Ordering is by the manifest timestamp (falling
/// back to the directory name, which is timestamp-prefixed) so a mid-format
/// change in the id scheme can't misorder retention. Entirely best-effort:
/// unreadable dirs, parse failures, and remove errors are silently skipped.
fn prune_snapshots_for_trigger(paths: &CodeDwellerPaths, trigger: &str) {
    let Ok(entries) = fs::read_dir(&paths.snapshots) else {
        return;
    };

    let mut matching: Vec<(String, std::path::PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let manifest_path = path.join("snapshot.json");
        let Ok(body) = fs::read_to_string(&manifest_path) else {
            // No manifest => not a create_snapshot output (e.g. code-mode). Skip.
            continue;
        };
        let Ok(metadata) = serde_json::from_str::<SnapshotMetadata>(&body) else {
            continue;
        };
        if metadata.trigger != trigger {
            continue;
        }
        let order_key = if metadata.timestamp.is_empty() {
            entry.file_name().to_string_lossy().to_string()
        } else {
            metadata.timestamp.clone()
        };
        matching.push((order_key, path));
    }

    if matching.len() <= SNAPSHOT_RETENTION_PER_TRIGGER {
        return;
    }

    // Newest first, then drop everything past the retention window.
    matching.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, stale) in matching.into_iter().skip(SNAPSHOT_RETENTION_PER_TRIGGER) {
        let _ = fs::remove_dir_all(&stale);
    }
}

fn is_allowed_trigger(trigger: &str) -> bool {
    if FIXED_TRIGGERS.contains(&trigger) {
        return true;
    }
    if let Some(action_class) = trigger.strip_prefix("pre-") {
        return is_permission_trigger(action_class);
    }
    false
}


fn make_snapshot_id(trigger: &str) -> String {
    let timestamp = Utc::now().format("%Y-%m-%dT%H-%M-%S-%9fZ").to_string();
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

fn command_error_message(error: &CommandError) -> String {
    match error {
        CommandError::InferenceCallFailed(failure) => failure.detail.clone(),
        CommandError::VerificationWriteFailed(message)
        | CommandError::EventEmitFailed(message)
        | CommandError::ExecutionLogWriteFailed(message)
        | CommandError::SerializationFailed(message)
        | CommandError::SnapshotFailed(message)
        | CommandError::ModelLoadFailed(message)
        | CommandError::ModelControlFailed(message)
        | CommandError::FrontierProviderFailed(message)
        | CommandError::SubscriptionFailed(message)
        | CommandError::PermissionFailed(message)
        | CommandError::AutonomousFailed(message)
        | CommandError::ToolFailed(message)
        | CommandError::GitFailed(message)
        | CommandError::InferenceFailed(message)
        | CommandError::ModelProfileFailed(message)
        | CommandError::EmbeddingFailed(message)
        | CommandError::CompactFailed(message)
        | CommandError::ContextCapacityExhausted(message)
        | CommandError::LocalModelStartResourceFailure(message)
        | CommandError::SessionRequestConflict(message)
        | CommandError::SessionOwnerMismatch(message)
        | CommandError::ModelProviderDisconnected(message)
        | CommandError::SessionPersistenceFailed(message)
        | CommandError::LocalModelCapacityExhausted(message)
        | CommandError::SessionFailed(message)
        | CommandError::InvalidInput(message)
        | CommandError::SessionRevisionConflict(message)
        | CommandError::SlashCommandFailed(message)
        | CommandError::BootFailed(message)
        | CommandError::BootstrapFailed(message)
        | CommandError::KnowledgeFailed(message)
        | CommandError::PulseFailed(message)
        | CommandError::SubAgentFailed(message)
        | CommandError::DelegationContractFailed(message)
        | CommandError::DelegationCapabilityMismatch(message)
        | CommandError::DelegationPreflightFailed(message)
        | CommandError::BrowserFailed(message)
        | CommandError::ConsoleFailed(message)
        | CommandError::MessagingFailed(message)
        | CommandError::DataPortabilityFailed(message)
        | CommandError::PreferencesFailed(message)
        | CommandError::SecretVaultFailed(message)
        | CommandError::SecretSessionFailed(message)
        | CommandError::LogsFailed(message)
        | CommandError::ParserProfileFailed(message)
        | CommandError::SoulRegistryFailed(message)
        | CommandError::SkillFailed(message)
        | CommandError::McpFailed(message)
        | CommandError::RequiredIsolationUnavailable(message)
        | CommandError::WorkspaceAssignmentRefused(message)
        | CommandError::ExtensionFailed(message) => message.clone(),
    }
}
