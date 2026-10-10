//! Opt-in durable capture of the exact JSON body handed to an inference HTTP request.
//!
//! Capture is deliberately disabled by default. When enabled, the raw request
//! body is observed only in memory long enough to hash and run a persistence copy
//! through the existing F3 secret policy. If that policy changes the body, the
//! stored request is marked `sanitized` instead of being misrepresented as byte
//! exact. Raw secret material is never written by this module.

use crate::commands::{CommandError, CommandResult};
use crate::paths::CodeDwellerPaths;
use crate::secret_vault::SecretVault;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};
use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

const SETTINGS_SCHEMA: u32 = 1;
const ARTIFACT_SCHEMA: u32 = 1;
const SETTINGS_FILE: &str = "request-capture-settings.json";
const CAPTURE_DIR: &str = "request-captures";
const PURGE_INTERVAL: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RequestCaptureRetention {
    #[serde(rename = "session")]
    Session,
    #[serde(rename = "7_days")]
    SevenDays,
    #[serde(rename = "30_days")]
    ThirtyDays,
    #[serde(rename = "90_days")]
    NinetyDays,
    #[serde(rename = "forever")]
    Forever,
}

impl Default for RequestCaptureRetention {
    fn default() -> Self {
        Self::SevenDays
    }
}

impl RequestCaptureRetention {
    fn max_age(self) -> Option<Duration> {
        let days = match self {
            Self::SevenDays => 7,
            Self::ThirtyDays => 30,
            Self::NinetyDays => 90,
            Self::Session | Self::Forever => return None,
        };
        Some(Duration::from_secs(days * 24 * 60 * 60))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestCaptureSettings {
    pub schema: u32,
    pub enabled: bool,
    pub retention: RequestCaptureRetention,
    pub revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

impl Default for RequestCaptureSettings {
    fn default() -> Self {
        Self {
            schema: SETTINGS_SCHEMA,
            enabled: false,
            retention: RequestCaptureRetention::default(),
            revision: 1,
            updated_at: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureStatus {
    Exact,
    Sanitized,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestCaptureMetadata {
    pub schema: u32,
    pub capture_id: String,
    pub request_id: String,
    pub session_id: Option<String>,
    pub provider_id: String,
    pub model_id: String,
    pub endpoint: String,
    pub transport: String,
    pub attempt_kind: String,
    pub captured_at: String,
    pub status: CaptureStatus,
    pub raw_body_bytes: u64,
    pub stored_body_bytes: u64,
    pub raw_sha256: String,
    pub stored_sha256: String,
    pub body_path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestCaptureStateView {
    pub settings: RequestCaptureSettings,
    pub artifact_count: u64,
    pub storage_bytes: u64,
    pub capture_path: String,
}

#[derive(Debug, Clone, Copy, Default)]
struct StorageSummary {
    artifact_count: u64,
    storage_bytes: u64,
}

pub struct CaptureRequest<'a> {
    pub request_id: &'a str,
    pub session_id: Option<&'a str>,
    pub provider_id: &'a str,
    pub model_id: &'a str,
    pub endpoint: &'a str,
    pub transport: &'a str,
    pub attempt_kind: &'a str,
    pub body_bytes: &'a [u8],
}

fn settings_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn last_purge() -> &'static Mutex<Option<Instant>> {
    static LAST_PURGE: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
    LAST_PURGE.get_or_init(|| Mutex::new(None))
}

fn capture_root(paths: &CodeDwellerPaths) -> PathBuf {
    paths.logs.join(CAPTURE_DIR)
}

fn settings_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join(SETTINGS_FILE)
}

fn session_directory_name(session_id: Option<&str>) -> String {
    match session_id {
        Some(session_id) => hex_sha256(session_id.as_bytes()),
        None => "_unscoped".to_string(),
    }
}

fn artifact_dir(paths: &CodeDwellerPaths, session_id: Option<&str>) -> PathBuf {
    capture_root(paths).join(session_directory_name(session_id))
}

fn hex_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn read_settings(paths: &CodeDwellerPaths) -> Result<RequestCaptureSettings, String> {
    let path = settings_path(paths);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RequestCaptureSettings::default())
        }
        Err(error) => return Err(format!("read {}: {error}", path.display())),
    };
    let settings: RequestCaptureSettings = serde_json::from_slice(&bytes)
        .map_err(|error| format!("parse {}: {error}", path.display()))?;
    if settings.schema != SETTINGS_SCHEMA {
        return Err(format!(
            "parse {}: unsupported request capture settings schema {}",
            path.display(), settings.schema
        ));
    }
    Ok(settings)
}

fn write_settings(paths: &CodeDwellerPaths, settings: &RequestCaptureSettings) -> Result<(), String> {
    let _guard = settings_lock()
        .lock()
        .map_err(|error| format!("lock request capture settings: {error}"))?;
    let path = settings_path(paths);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create request capture config dir: {error}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(settings)
        .map_err(|error| format!("serialize request capture settings: {error}"))?;
    fs::write(&tmp, bytes).map_err(|error| format!("write request capture settings: {error}"))?;
    fs::rename(&tmp, &path).map_err(|error| format!("commit request capture settings: {error}"))
}

pub fn update_settings(
    paths: &CodeDwellerPaths,
    enabled: bool,
    retention: RequestCaptureRetention,
) -> Result<RequestCaptureSettings, String> {
    let current = read_settings(paths)?;
    let next = RequestCaptureSettings {
        schema: SETTINGS_SCHEMA,
        enabled,
        retention,
        revision: current.revision.saturating_add(1),
        updated_at: Some(Utc::now().to_rfc3339()),
    };
    write_settings(paths, &next)?;
    purge_expired_with_settings(paths, &next)?;
    Ok(next)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("request capture path has no parent: {}", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("create request capture dir {}: {error}", parent.display()))?;
    let tmp = parent.join(format!(".{}.tmp", Uuid::new_v4()));
    fs::write(&tmp, bytes)
        .map_err(|error| format!("write request capture temp {}: {error}", tmp.display()))?;
    if let Err(error) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("commit request capture {}: {error}", path.display()));
    }
    Ok(())
}

fn sanitize_for_persistence(
    body_bytes: &[u8],
    vault: &SecretVault,
) -> Result<(Vec<u8>, CaptureStatus), String> {
    let original: Value = serde_json::from_slice(body_bytes)
        .map_err(|error| format!("parse outbound JSON body for request capture: {error}"))?;
    let mut persisted = original.clone();
    crate::secret_sanitizer::commit_json_value(&mut persisted, vault)
        .map_err(|error| format!("apply credential rules to request capture: {error}"))?;
    if crate::secret_sanitizer::detect_json_value(&persisted) {
        crate::secret_sanitizer::redact_detected_json_value(&mut persisted);
    }
    if persisted == original {
        Ok((body_bytes.to_vec(), CaptureStatus::Exact))
    } else {
        let bytes = serde_json::to_vec(&persisted)
            .map_err(|error| format!("serialize sanitized request capture: {error}"))?;
        Ok((bytes, CaptureStatus::Sanitized))
    }
}

fn sanitize_metadata_text(text: &str, vault: &SecretVault) -> Result<String, String> {
    let outcome = crate::secret_sanitizer::commit(text, vault)
        .map_err(|error| format!("apply credential rules to request capture metadata: {error}"))?;
    let persisted = if outcome.had_secrets {
        outcome.text
    } else {
        text.to_string()
    };
    if crate::secret_sanitizer::detect(&persisted).has_secret() {
        Ok(crate::secret_sanitizer::redact_detected(&persisted))
    } else {
        Ok(persisted)
    }
}

pub fn capture_request(
    paths: &CodeDwellerPaths,
    vault: &SecretVault,
    input: CaptureRequest<'_>,
) -> Result<Option<RequestCaptureMetadata>, String> {
    let settings = read_settings(paths)?;
    if !settings.enabled {
        return Ok(None);
    }
    maybe_purge_expired(paths, &settings)?;
    let (stored_bytes, status) = sanitize_for_persistence(input.body_bytes, vault)?;
    let capture_id = Uuid::new_v4().to_string();
    let directory = artifact_dir(paths, input.session_id);
    let body_path = directory.join(format!("{capture_id}.request.json"));
    let metadata_path = directory.join(format!("{capture_id}.meta.json"));
    let captured_at = Utc::now().to_rfc3339();
    let endpoint = sanitize_metadata_text(input.endpoint, vault)?;
    let metadata = RequestCaptureMetadata {
        schema: ARTIFACT_SCHEMA,
        capture_id: capture_id.clone(),
        request_id: input.request_id.to_string(),
        session_id: input.session_id.map(str::to_string),
        provider_id: input.provider_id.to_string(),
        model_id: input.model_id.to_string(),
        endpoint,
        transport: input.transport.to_string(),
        attempt_kind: input.attempt_kind.to_string(),
        captured_at,
        status,
        raw_body_bytes: input.body_bytes.len() as u64,
        stored_body_bytes: stored_bytes.len() as u64,
        raw_sha256: hex_sha256(input.body_bytes),
        stored_sha256: hex_sha256(&stored_bytes),
        body_path: body_path.to_string_lossy().to_string(),
    };
    write_atomic(&body_path, &stored_bytes)?;
    let metadata_bytes = serde_json::to_vec_pretty(&metadata)
        .map_err(|error| format!("serialize request capture metadata: {error}"))?;
    if let Err(error) = write_atomic(&metadata_path, &metadata_bytes) {
        let _ = fs::remove_file(&body_path);
        return Err(error);
    }
    Ok(Some(metadata))
}

pub fn capture_built_request(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    request_id: &str,
    session_id: Option<&str>,
    provider_id: &str,
    model_id: &str,
    endpoint: &str,
    transport: &str,
    attempt_kind: &str,
    request: &reqwest::Request,
) -> CommandResult<()> {
    let settings = read_settings(paths).map_err(CommandError::LogsFailed)?;
    if !settings.enabled {
        return Ok(());
    }
    let body_bytes = request
        .body()
        .and_then(reqwest::Body::as_bytes)
        .ok_or_else(|| {
            CommandError::LogsFailed(
                "exact request capture is enabled but the outbound JSON body is not available as bytes"
                    .to_string(),
            )
        })?;
    let vault = app.state::<Arc<SecretVault>>();
    capture_request(
        paths,
        vault.as_ref(),
        CaptureRequest {
            request_id,
            session_id,
            provider_id,
            model_id,
            endpoint,
            transport,
            attempt_kind,
            body_bytes,
        },
    )
    .map_err(CommandError::LogsFailed)?;
    Ok(())
}

pub fn remove_session_captures(paths: &CodeDwellerPaths, session_id: &str) -> Result<(), String> {
    let directory = artifact_dir(paths, Some(session_id));
    match fs::remove_dir_all(&directory) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "remove request captures for session {session_id}: {error}"
        )),
    }
}

fn purge_directory_older_than(directory: &Path, cutoff: SystemTime) -> Result<(), String> {
    if !directory.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(directory)
        .map_err(|error| format!("read request capture dir {}: {error}", directory.display()))?
    {
        let entry = entry.map_err(|error| format!("read request capture entry: {error}"))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| format!("inspect request capture {}: {error}", path.display()))?;
        if file_type.is_dir() {
            purge_directory_older_than(&path, cutoff)?;
            if fs::read_dir(&path)
                .map_err(|error| format!("inspect request capture dir {}: {error}", path.display()))?
                .next()
                .is_none()
            {
                let _ = fs::remove_dir(&path);
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .map_err(|error| format!("read request capture mtime {}: {error}", path.display()))?;
        if modified < cutoff {
            fs::remove_file(&path)
                .map_err(|error| format!("purge request capture {}: {error}", path.display()))?;
        }
    }
    Ok(())
}

fn purge_expired_with_settings(
    paths: &CodeDwellerPaths,
    settings: &RequestCaptureSettings,
) -> Result<(), String> {
    let Some(max_age) = settings.retention.max_age() else {
        return Ok(());
    };
    let cutoff = SystemTime::now()
        .checked_sub(max_age)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    purge_directory_older_than(&capture_root(paths), cutoff)
}

pub fn purge_expired(paths: &CodeDwellerPaths) -> Result<(), String> {
    let settings = read_settings(paths)?;
    purge_expired_with_settings(paths, &settings)
}

fn maybe_purge_expired(
    paths: &CodeDwellerPaths,
    settings: &RequestCaptureSettings,
) -> Result<(), String> {
    let mut last = last_purge()
        .lock()
        .map_err(|error| format!("lock request capture purge state: {error}"))?;
    if last.is_some_and(|instant| instant.elapsed() < PURGE_INTERVAL) {
        return Ok(());
    }
    purge_expired_with_settings(paths, settings)?;
    *last = Some(Instant::now());
    Ok(())
}

fn summarize_directory(path: &Path, summary: &mut StorageSummary) -> Result<(), String> {
    if !path.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(path)
        .map_err(|error| format!("read request capture storage {}: {error}", path.display()))?
    {
        let entry = entry.map_err(|error| format!("read request capture storage entry: {error}"))?;
        let entry_path = entry.path();
        let metadata = entry
            .metadata()
            .map_err(|error| format!("inspect request capture {}: {error}", entry_path.display()))?;
        if metadata.is_dir() {
            summarize_directory(&entry_path, summary)?;
        } else if metadata.is_file() {
            summary.storage_bytes = summary.storage_bytes.saturating_add(metadata.len());
            if entry_path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".request.json"))
            {
                summary.artifact_count = summary.artifact_count.saturating_add(1);
            }
        }
    }
    Ok(())
}

fn state_view(paths: &CodeDwellerPaths) -> Result<RequestCaptureStateView, String> {
    let settings = read_settings(paths)?;
    purge_expired_with_settings(paths, &settings)?;
    let root = capture_root(paths);
    let mut summary = StorageSummary::default();
    summarize_directory(&root, &mut summary)?;
    Ok(RequestCaptureStateView {
        settings,
        artifact_count: summary.artifact_count,
        storage_bytes: summary.storage_bytes,
        capture_path: root.to_string_lossy().to_string(),
    })
}

#[tauri::command]
pub fn request_capture_get_state(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<RequestCaptureStateView> {
    state_view(paths.inner()).map_err(CommandError::LogsFailed)
}

#[tauri::command]
pub fn request_capture_update_settings(
    paths: State<'_, CodeDwellerPaths>,
    enabled: bool,
    retention: RequestCaptureRetention,
) -> CommandResult<RequestCaptureStateView> {
    update_settings(paths.inner(), enabled, retention).map_err(CommandError::LogsFailed)?;
    state_view(paths.inner()).map_err(CommandError::LogsFailed)
}

#[tauri::command]
pub fn request_capture_clear(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<RequestCaptureStateView> {
    let root = capture_root(paths.inner());
    match fs::remove_dir_all(&root) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(CommandError::LogsFailed(format!(
                "clear request captures {}: {error}",
                root.display()
            )))
        }
    }
    fs::create_dir_all(&root)
        .map_err(|error| CommandError::LogsFailed(format!("recreate request capture dir: {error}")))?;
    state_view(paths.inner()).map_err(CommandError::LogsFailed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(label: &str) -> CodeDwellerPaths {
        let root = std::env::temp_dir().join(format!("codedweller-request-capture-{label}-{}", Uuid::new_v4()));
        let paths = crate::worker_workspace::paths_for_test(&root);
        fs::create_dir_all(&paths.config).unwrap();
        fs::create_dir_all(&paths.logs).unwrap();
        paths
    }

    #[test]
    fn capture_is_opt_in_and_exact_when_secret_policy_does_not_change_body() {
        let paths = temp_paths("exact");
        let vault = SecretVault::in_memory_for_test();
        let body = br#"{"model":"test","messages":[{"role":"user","content":"hello"}]}"#;

        let disabled = capture_request(
            &paths,
            &vault,
            CaptureRequest {
                request_id: "req-a",
                session_id: Some("session-a"),
                provider_id: "local",
                model_id: "test",
                endpoint: "http://127.0.0.1:8080/v1/chat/completions",
                transport: "chat_completions",
                attempt_kind: "initial",
                body_bytes: body,
            },
        )
        .unwrap();
        assert!(disabled.is_none());

        update_settings(&paths, true, RequestCaptureRetention::Session).unwrap();
        let metadata = capture_request(
            &paths,
            &vault,
            CaptureRequest {
                request_id: "req-a",
                session_id: Some("session-a"),
                provider_id: "local",
                model_id: "test",
                endpoint: "http://127.0.0.1:8080/v1/chat/completions",
                transport: "chat_completions",
                attempt_kind: "initial",
                body_bytes: body,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(metadata.status, CaptureStatus::Exact);
        assert_eq!(fs::read(&metadata.body_path).unwrap(), body);
        assert_eq!(metadata.raw_sha256, metadata.stored_sha256);
        let _ = fs::remove_dir_all(paths.data_root);
    }

    #[test]
    fn capture_reuses_secret_policy_and_never_persists_raw_secret() {
        let paths = temp_paths("secret");
        let vault = SecretVault::in_memory_for_test();
        update_settings(&paths, true, RequestCaptureRetention::Session).unwrap();
        let body = br#"{"messages":[{"role":"user","content":"api_key = hunter2"}]}"#;
        let metadata = capture_request(
            &paths,
            &vault,
            CaptureRequest {
                request_id: "req-secret",
                session_id: Some("session-secret"),
                provider_id: "test",
                model_id: "test",
                endpoint: "https://user:hunter2@example.invalid/v1/chat/completions",
                transport: "chat_completions",
                attempt_kind: "initial",
                body_bytes: body,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(metadata.status, CaptureStatus::Sanitized);
        let persisted = fs::read_to_string(&metadata.body_path).unwrap();
        assert!(!persisted.contains("hunter2"));
        assert!(persisted.contains("{{secret:ref-"));
        assert!(!metadata.endpoint.contains("hunter2"));
        assert_ne!(metadata.endpoint, "https://user:hunter2@example.invalid/v1/chat/completions");
        assert_ne!(metadata.raw_sha256, metadata.stored_sha256);
        let _ = fs::remove_dir_all(paths.data_root);
    }

    #[test]
    fn session_deletion_removes_only_that_sessions_capture_directory() {
        let paths = temp_paths("delete");
        let vault = SecretVault::in_memory_for_test();
        update_settings(&paths, true, RequestCaptureRetention::Session).unwrap();
        for session_id in ["session-a", "session-b"] {
            capture_request(
                &paths,
                &vault,
                CaptureRequest {
                    request_id: session_id,
                    session_id: Some(session_id),
                    provider_id: "local",
                    model_id: "test",
                    endpoint: "http://127.0.0.1:8080/v1/chat/completions",
                    transport: "chat_completions",
                    attempt_kind: "initial",
                    body_bytes: br#"{"input":"hello"}"#,
                },
            )
            .unwrap();
        }
        remove_session_captures(&paths, "session-a").unwrap();
        assert!(!artifact_dir(&paths, Some("session-a")).exists());
        assert!(artifact_dir(&paths, Some("session-b")).is_dir());
        let _ = fs::remove_dir_all(paths.data_root);
    }
}
