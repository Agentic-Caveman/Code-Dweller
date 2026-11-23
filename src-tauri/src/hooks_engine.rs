// ---------------------------------------------------------------------------
// Hooks engine — opt-in, bounded, inspectable.
//
// Events: SessionStart, UserPromptSubmit, PreToolUse, PermissionRequest,
// PostToolUse, PostToolUseFailure, Stop.
//
// Operation classes:
//   * declarative `inject` — a bounded markdown context block surfaced at the
//     event boundary (no subprocess); `notify` records an execution event.
//   * `process` — argv subprocess protocol: JSON on stdin, JSON or clean exit
//     on stdout, explicit per-content approval, timeout, 64 KiB output cap,
//     environment allowlist, no shell anywhere.
//
// Hard boundaries (spec §7): PreToolUse may request a denial or attach
// advisory context but can never override a protected hard-deny, grant a
// capability, or mutate an approved call; PermissionRequest hooks audit only
// and never answer for the human. Executable hooks require per-content
// approval regardless of origin — opening a Git checkout containing
// hooks.json runs nothing. Workspace-declared hooks are not loaded at all;
// only installed, enabled plugins contribute hooks.
// ---------------------------------------------------------------------------

use crate::{flint::process_tree::ProcessTreeGuard, paths::CodeDwellerPaths};
use tauri::AppHandle;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::Read as _,
    path::{Component, Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MAX_STDOUT_BYTES: usize = 64 * 1024;
const MAX_STDIN_BYTES: usize = 1024 * 1024;
const MAX_INJECT_BYTES: usize = 8 * 1024;
const MAX_HOOKS_JSON_BYTES: usize = 1024 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 10_000;
const MAX_TIMEOUT_MS: u64 = 60_000;
/// A single hook may not fire more often than this per minute; sustained
/// loops (a hook whose output triggers the same event) trip this and are
/// reported instead of running.
const MIN_FIRE_INTERVAL: Duration = Duration::from_millis(250);
/// Hooks currently executing; re-entry of the same hook is refused rather
/// than recursed.
static RUNNING: Mutex<Option<HashMap<String, ()>>> = Mutex::new(None);
static LAST_FIRE: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum HookEvent {
    SessionStart,
    UserPromptSubmit,
    PreToolUse,
    PermissionRequest,
    PostToolUse,
    PostToolUseFailure,
    Stop,
}

impl HookEvent {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            HookEvent::SessionStart => "SessionStart",
            HookEvent::UserPromptSubmit => "UserPromptSubmit",
            HookEvent::PreToolUse => "PreToolUse",
            HookEvent::PermissionRequest => "PermissionRequest",
            HookEvent::PostToolUse => "PostToolUse",
            HookEvent::PostToolUseFailure => "PostToolUseFailure",
            HookEvent::Stop => "Stop",
        }
    }

    #[cfg(test)]
    pub(crate) fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "SessionStart" => HookEvent::SessionStart,
            "UserPromptSubmit" => HookEvent::UserPromptSubmit,
            "PreToolUse" => HookEvent::PreToolUse,
            "PermissionRequest" => HookEvent::PermissionRequest,
            "PostToolUse" => HookEvent::PostToolUse,
            "PostToolUseFailure" => HookEvent::PostToolUseFailure,
            "Stop" => HookEvent::Stop,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub(crate) enum HookOperation {
    /// Append `content` as a bounded context block at the event boundary.
    Inject { content: String },
    /// Record the event; no payload, no subprocess.
    Notify,
    /// argv subprocess: JSON stdin, JSON-or-clean-exit stdout.
    Process {
        command: Vec<String>,
        #[serde(default = "default_timeout_ms", rename = "timeoutMs", alias = "timeout_ms")]
        timeout_ms: u64,
        #[serde(default, rename = "envAllowlist", alias = "env_allowlist")]
        env_allowlist: Vec<String>,
    },
}

fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HookDeclaration {
    pub id: String,
    pub event: HookEvent,
    /// For tool events: hook runs only when the tool name contains this.
    #[serde(default)]
    pub matcher: Option<String>,
    #[serde(flatten)]
    pub operation: HookOperation,
}

impl HookDeclaration {
    /// Stable digest over the security-relevant declaration content, so
    /// approval is bound to the exact bytes the user reviewed.
    pub(crate) fn security_digest(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.id.as_bytes());
        hasher.update(self.event.as_str().as_bytes());
        hasher.update(self.matcher.as_deref().unwrap_or("").as_bytes());
        match &self.operation {
            HookOperation::Inject { content } => {
                hasher.update(b"inject\0");
                hasher.update(content.as_bytes());
            }
            HookOperation::Notify => hasher.update(b"notify\0"),
            HookOperation::Process { command, timeout_ms, env_allowlist } => {
                hasher.update(b"process\0");
                for part in command {
                    hasher.update(part.as_bytes());
                    hasher.update(b"\x01");
                }
                hasher.update(timeout_ms.to_le_bytes());
                for env in env_allowlist {
                    hasher.update(env.as_bytes());
                    hasher.update(b"\x01");
                }
            }
        }
        format!("{:x}", hasher.finalize())
    }

    pub(crate) fn is_executable(&self) -> bool {
        matches!(self.operation, HookOperation::Process { .. })
    }

    pub(crate) fn matches_tool(&self, tool_name: &str) -> bool {
        match &self.matcher {
            None => true,
            Some(matcher) if matcher.is_empty() => true,
            Some(matcher) => tool_name.contains(matcher.as_str()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HookOutcome {
    pub plugin_id: String,
    pub hook_id: String,
    pub event: String,
    pub outcome: &'static str, // ran | skipped | denied | failed | timeout | cancelled | unapproved
    pub detail: Option<String>,
    /// Context blocks the caller should surface (declarative inject results).
    pub injected_context: Option<String>,
    /// PreToolUse advisories: a requested denial with reason. Advisory only —
    /// protected policy still decides.
    pub request_deny: Option<String>,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct EventOutcomeSet {
    pub outcomes: Vec<HookOutcome>,
    /// Concatenated inject blocks for this event.
    pub context_blocks: Vec<String>,
    /// Advisory denial requests from PreToolUse hooks.
    pub deny_requests: Vec<String>,
}

/// Shell programs a process hook may not launch as its program. Shell-string
/// behavior is unsupported: call the target program directly.
const SHELL_PROGRAMS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "cmd", "cmd.exe", "powershell", "powershell.exe",
    "pwsh", "pwsh.exe", "wsl", "wsl.exe",
];

pub(crate) fn parse_hooks_file(path: &Path) -> Result<Vec<HookDeclaration>, String> {
    let file = fs::File::open(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    let length = file.metadata().map_err(|error| error.to_string())?.len();
    if length as usize > MAX_HOOKS_JSON_BYTES {
        return Err(format!("hooks file exceeds {MAX_HOOKS_JSON_BYTES} byte cap"));
    }
    let mut raw = Vec::with_capacity(length as usize);
    file.take((MAX_HOOKS_JSON_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(|error| error.to_string())?;
    if raw.len() > MAX_HOOKS_JSON_BYTES {
        return Err(format!("hooks file exceeds {MAX_HOOKS_JSON_BYTES} byte cap"));
    }
    let raw = String::from_utf8(raw).map_err(|error| format!("hooks file is not UTF-8: {error}"))?;
    parse_hooks_json(&raw)
}

pub(crate) fn parse_hooks_json(raw: &str) -> Result<Vec<HookDeclaration>, String> {
    if raw.len() > MAX_HOOKS_JSON_BYTES {
        return Err(format!("hooks file exceeds {MAX_HOOKS_JSON_BYTES} byte cap"));
    }
    let value: Value = serde_json::from_str(raw).map_err(|error| format!("parse hooks JSON: {error}"))?;
    let object = value.as_object().ok_or("hooks file must be a JSON object")?;
    if let Some(field) = object.keys().find(|field| field.as_str() != "hooks") {
        return Err(format!("unsupported hooks file field {field:?}"));
    }
    let list = value
        .get("hooks")
        .and_then(Value::as_array)
        .ok_or("hooks file must be an object with a \"hooks\" array")?;
    let mut declarations = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in list {
        validate_hook_fields(entry)?;
        let declaration: HookDeclaration = serde_json::from_value(entry.clone())
            .map_err(|error| format!("hook entry is invalid: {error}"))?;
        if !valid_hook_id(&declaration.id) {
            return Err(format!("hook id {:?} is invalid (kebab-case, 1-64 chars)", declaration.id));
        }
        if !seen.insert(declaration.id.clone()) {
            return Err(format!("duplicate hook id {:?}", declaration.id));
        }
        if let HookOperation::Process { command, timeout_ms, env_allowlist } = &declaration.operation {
            if command.is_empty() || command.iter().any(String::is_empty) {
                return Err(format!("process hook {:?} needs a non-empty argv command", declaration.id));
            }
            let program = command[0].rsplit(['/', '\\']).next().unwrap_or(&command[0]).to_ascii_lowercase();
            if SHELL_PROGRAMS.contains(&program.as_str()) {
                return Err(format!(
                    "process hook {:?} launches a shell ({program}); shell-string hooks are unsupported — invoke the target program directly",
                    declaration.id
                ));
            }
            if *timeout_ms == 0 || *timeout_ms > MAX_TIMEOUT_MS {
                return Err(format!(
                    "process hook {:?} timeout must be 1-{MAX_TIMEOUT_MS} ms",
                    declaration.id
                ));
            }
            for env in env_allowlist {
                if env.is_empty()
                    || !env
                        .bytes()
                        .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == b'_')
                {
                    return Err(format!(
                        "process hook {:?} env allowlist entry {env:?} is not an environment variable name",
                        declaration.id
                    ));
                }
            }
        }
        declarations.push(declaration);
    }
    Ok(declarations)
}

fn validate_hook_fields(entry: &Value) -> Result<(), String> {
    let object = entry.as_object().ok_or("hook entry must be a JSON object")?;
    let operation = object.get("type").and_then(Value::as_str).ok_or("hook entry needs a string type")?;
    let fields: &[&str] = match operation {
        "notify" => &["id", "event", "matcher", "type"],
        "inject" => &["id", "event", "matcher", "type", "content"],
        "process" => &["id", "event", "matcher", "type", "command", "timeoutMs", "timeout_ms", "envAllowlist", "env_allowlist"],
        _ => return Err(format!("unsupported hook operation {operation:?}")),
    };
    if let Some(field) = object.keys().find(|field| !fields.contains(&field.as_str())) {
        return Err(format!("unsupported {operation} hook field {field:?}"));
    }
    Ok(())
}

fn valid_hook_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && !id.ends_with('-')
        && id.bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
}

/// A hook whose declaration came from an installed plugin, with the approval
/// digest resolved at load time.
#[derive(Debug, Clone)]
pub(crate) struct LoadedHook {
    pub plugin_id: String,
    pub declaration: HookDeclaration,
    pub package_root: PathBuf,
}

/// Pin the executable bytes reviewed by the Run permission broker.
pub(crate) struct AuthorizedHookProgram {
    pub path: PathBuf,
    sha256: Vec<u8>,
}

pub(crate) fn pin_hook_program(path: PathBuf) -> Result<AuthorizedHookProgram, String> {
    let sha256 = crate::flint::host::sha256_digest(&path)
        .map_err(|error| format!("cannot fingerprint hook executable: {error}"))?;
    Ok(AuthorizedHookProgram { path, sha256 })
}

fn verify_authorized_program(
    resolved_program: &Path,
    authorized: &AuthorizedHookProgram,
) -> Result<fs::File, ProcessHookError> {
    if resolved_program != authorized.path {
        return Err(ProcessHookError::Spawn("hook executable path changed after Run authorization".to_string()));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Hold a share-read-only handle across CreateProcess so approved bytes
        // cannot be rewritten, renamed, or replaced between hash and spawn.
        options.share_mode(0x00000001); // FILE_SHARE_READ
    }
    let locked_file = options.open(resolved_program)
        .map_err(|error| ProcessHookError::Spawn(format!("lock hook executable for spawn: {error}")))?;
    let current = crate::flint::host::sha256_digest(resolved_program)
        .map_err(|error| ProcessHookError::Spawn(format!("verify hook executable: {error}")))?;
    if current != authorized.sha256 {
        return Err(ProcessHookError::Spawn("hook executable bytes changed after Run authorization".to_string()));
    }
    Ok(locked_file)
}

/// Load every hook contributed by installed, enabled plugins. Approval is
/// checked at execution time (not load time) so the outcome can distinguish
/// `unapproved` from absent.
pub(crate) fn load_enabled_hooks(paths: &CodeDwellerPaths) -> Vec<LoadedHook> {
    let state = match crate::extension_registry::load_state(paths) {
        Ok(state) => state,
        Err(_) => return Vec::new(),
    };
    let mut hooks = Vec::new();
    for (plugin_id, record) in &state.plugins {
        if record.enabled {
            if let Ok(verified) = verified_plugin_hooks(paths, &state, plugin_id, record) {
                hooks.extend(verified);
            }
        }
    }
    hooks
}

/// Shared verification for executing and reviewing installed hooks. Never read
/// declarations from a mutable source checkout when granting trust.
pub(crate) fn verified_plugin_hooks(
    paths: &CodeDwellerPaths,
    state: &crate::extension_registry::ExtensionState,
    plugin_id: &str,
    record: &crate::extension_registry::PluginRecord,
) -> Result<Vec<LoadedHook>, String> {
    let package_root = crate::extension_registry::package_root(paths, state, plugin_id, record)
        .map_err(|error| format!("{error:?}"))?;
    let package = crate::plugin_packages::validate_package(&package_root)
        .map_err(|error| format!("{error:?}"))?;
    if !package.errors.is_empty() || package.digest != record.digest
        || package.manifest != record.manifest || package.manifest.id != plugin_id {
        return Err(format!("installed plugin {plugin_id} failed exact package integrity verification"));
    }
    let Some(pointer) = &record.manifest.hooks else { return Ok(Vec::new()) };
    let path = if pointer == "." {
        package_root.join("hooks.json")
    } else {
        let candidate = package_root.join(pointer);
        if candidate.is_file() { candidate } else { candidate.join("hooks.json") }
    };
    let declarations = parse_hooks_file(&path)?;
    Ok(declarations.into_iter().map(|declaration| LoadedHook {
        plugin_id: plugin_id.to_string(),
        declaration,
        package_root: package_root.clone(),
    }).collect())
}

fn gate_fire(key: &str) -> Option<FireGuard> {
    {
        let mut running = RUNNING.lock().unwrap();
        let running = running.get_or_insert_with(HashMap::new);
        if running.contains_key(key) {
            return None; // re-entry refused
        }
        running.insert(key.to_string(), ());
    }
    let throttled = {
        let mut last = LAST_FIRE.lock().unwrap();
        let last = last.get_or_insert_with(HashMap::new);
        if let Some(instant) = last.get(key) {
            if instant.elapsed() < MIN_FIRE_INTERVAL {
                true
            } else {
                last.insert(key.to_string(), Instant::now());
                false
            }
        } else {
            last.insert(key.to_string(), Instant::now());
            false
        }
    };
    if throttled {
        if let Ok(mut running) = RUNNING.lock() {
            if let Some(running) = running.as_mut() {
                running.remove(key);
            }
        }
        return None;
    }
    Some(FireGuard { key: key.to_string() })
}

struct FireGuard {
    key: String,
}

impl Drop for FireGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = RUNNING.lock() {
            if let Some(running) = guard.as_mut() {
                running.remove(&self.key);
            }
        }
    }
}

fn base_outcome(hook: &LoadedHook, event: HookEvent) -> HookOutcome {
    HookOutcome {
        plugin_id: hook.plugin_id.clone(),
        hook_id: hook.declaration.id.clone(),
        event: event.as_str().to_string(),
        outcome: "ran",
        detail: None,
        injected_context: None,
        request_deny: None,
        duration_ms: None,
    }
}

fn apply_inject(set: &mut EventOutcomeSet, hook: &LoadedHook, event: HookEvent, content: &str) {
    let mut outcome = base_outcome(hook, event);
    if content.len() > MAX_INJECT_BYTES {
        outcome.outcome = "failed";
        outcome.detail = Some(format!("inject content exceeds {MAX_INJECT_BYTES} byte cap"));
    } else {
        set.context_blocks.push(content.to_string());
        outcome.injected_context = Some(content.to_string());
    }
    set.outcomes.push(outcome);
}

fn sanitize_hook_text(raw: &str) -> String {
    const MAX_CHARS: usize = 2048;
    let redacted = crate::secret_sanitizer::redact_detected(raw);
    let mut chars = redacted.chars();
    let head: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() { format!("{head}…") } else { head }
}

fn pretool_request_deny(stdout: &str) -> Result<Option<String>, String> {
    if stdout.trim().is_empty() {
        return Ok(None);
    }
    let response: Value = serde_json::from_str(stdout.trim()).map_err(|error| format!("invalid hook response: {error}"))?;
    let object = response.as_object().ok_or("PreToolUse response must be a JSON object")?;
    if let Some(field) = object.keys().find(|field| !matches!(field.as_str(), "decision" | "reason")) {
        return Err(format!("unsupported PreToolUse response field {field:?}"));
    }
    match object.get("decision") {
        None if object.contains_key("reason") => Err("PreToolUse reason requires a deny decision".to_string()),
        None => Ok(None),
        Some(Value::String(decision)) if decision == "deny" => object
            .get("reason")
            .and_then(Value::as_str)
            .filter(|reason| !reason.trim().is_empty())
            .map(str::to_string)
            .map(Some)
            .ok_or_else(|| "PreToolUse deny response needs a non-empty string reason".to_string()),
        Some(Value::String(decision)) => Err(format!("unsupported PreToolUse decision {decision:?}; hooks cannot authorize or rewrite a tool call")),
        Some(_) => Err("PreToolUse decision must be the string \"deny\"".to_string()),
    }
}

/// Fire an event across every matching hook. Never fails the caller: hook
/// problems become typed outcomes on the returned set.
#[cfg(test)]
pub(crate) async fn fire_event(
    paths: &CodeDwellerPaths,
    event: HookEvent,
    payload: Value,
) -> EventOutcomeSet {
    fire_event_with_cancel(paths, event, payload, None).await
}

#[cfg(test)]
pub(crate) async fn fire_event_with_cancel(
    paths: &CodeDwellerPaths,
    event: HookEvent,
    payload: Value,
    cancel_check: Option<crate::agent_subprocess::CancelCheck>,
) -> EventOutcomeSet {
    fire_event_filtered_with_cancel(paths, event, payload, None, cancel_check).await
}

#[cfg(test)]
pub(crate) async fn fire_event_filtered_with_cancel(
    paths: &CodeDwellerPaths,
    event: HookEvent,
    payload: Value,
    tool_name: Option<&str>,
    cancel_check: Option<crate::agent_subprocess::CancelCheck>,
) -> EventOutcomeSet {
    fire_event_impl(paths, event, payload, tool_name, cancel_check, None).await
}

/// The production entry point. An executable declaration is never sufficient
/// authority by itself: the normal Run broker must authorize each execution.
pub(crate) async fn fire_event_brokered(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    event: HookEvent,
    payload: Value,
    tool_name: Option<&str>,
    session_id: Option<&str>,
) -> EventOutcomeSet {
    fire_event_impl(paths, event, payload, tool_name, None, Some((app, session_id))).await
}

async fn fire_event_impl(
    paths: &CodeDwellerPaths,
    event: HookEvent,
    payload: Value,
    tool_name: Option<&str>,
    cancel_check: Option<crate::agent_subprocess::CancelCheck>,
    broker: Option<(&AppHandle, Option<&str>)>,
) -> EventOutcomeSet {
    let mut set = EventOutcomeSet::default();
    let hooks = load_enabled_hooks(paths);
    if hooks.is_empty() {
        return set;
    }
    let approvals = crate::extension_registry::load_state(paths)
        .map(|state| state.hook_approvals)
        .unwrap_or_default();

    for hook in &hooks {
        if hook.declaration.event != event {
            continue;
        }
        if let Some(tool) = tool_name {
            if !hook.declaration.matches_tool(tool) {
                continue;
            }
        }
        if cancel_check.as_ref().is_some_and(|check| check()) {
            set.outcomes.push(HookOutcome {
                outcome: "cancelled",
                detail: Some("event cancelled before hook execution".to_string()),
                ..base_outcome(hook, event)
            });
            continue;
        }
        let key = format!("{}:{}", hook.plugin_id, hook.declaration.id);
        let approved_digest = approvals.get(&key);
        let needs_approval = hook.declaration.is_executable();
        let digest = hook.declaration.security_digest();
        if needs_approval && approved_digest.map(String::as_str) != Some(digest.as_str()) {
            set.outcomes.push(HookOutcome {
                outcome: "unapproved",
                detail: Some(
                    "executable hook requires approval for this exact content; approve it in the plugin detail view".to_string(),
                ),
                ..base_outcome(hook, event)
            });
            continue;
        }

        let Some(_guard) = gate_fire(&key) else {
            set.outcomes.push(HookOutcome {
                outcome: "skipped",
                detail: Some("re-entry or rate limit".to_string()),
                ..base_outcome(hook, event)
            });
            continue;
        };

        match &hook.declaration.operation {
            HookOperation::Notify => {
                set.outcomes.push(base_outcome(hook, event));
            }
            HookOperation::Inject { content } => {
                apply_inject(&mut set, hook, event, content);
            }
            HookOperation::Process { command, timeout_ms, env_allowlist } => {
                let started = Instant::now();
                let mut outcome = base_outcome(hook, event);
                let authorization = match broker {
                    Some((app, session_id)) => crate::tools::authorize_executable_hook(
                        app, paths, hook, event, session_id, command,
                    ).await,
                    None => Err("no Run permission broker available".to_string()),
                };
                let authorized_program = match authorization.and_then(|program| {
                    verify_hook_after_authorization(paths, hook)?;
                    Ok(program)
                }) {
                    Ok(program) => program,
                    Err(error) => {
                        outcome.outcome = "denied";
                        outcome.detail = Some(sanitize_hook_text(&error));
                        outcome.duration_ms = Some(started.elapsed().as_millis() as u64);
                        set.outcomes.push(outcome);
                        continue;
                    }
                };
                match run_process_hook(hook, command, *timeout_ms, env_allowlist, &payload, cancel_check.as_ref(), Some(&authorized_program)).await {
                    Ok(stdout) => {
                        outcome.duration_ms = Some(started.elapsed().as_millis() as u64);
                        // A JSON object result may carry advice; a PreToolUse
                        // hook may request a denial (advisory only).
                        if event == HookEvent::PreToolUse {
                            match pretool_request_deny(&stdout) {
                                Ok(Some(reason)) => {
                                    let reason = sanitize_hook_text(&reason);
                                    outcome.request_deny = Some(reason.clone());
                                    set.deny_requests.push(reason);
                                }
                                Ok(None) => {}
                                Err(error) => {
                                    outcome.outcome = "failed";
                                    outcome.detail = Some(sanitize_hook_text(&error));
                                }
                            }
                        }
                        set.outcomes.push(outcome);
                    }
                    Err(error) => {
                        outcome.duration_ms = Some(started.elapsed().as_millis() as u64);
                        let (status, detail) = match error {
                            ProcessHookError::Timeout => ("timeout", "hook exceeded its timeout and was terminated".to_string()),
                            ProcessHookError::Cancelled => ("cancelled", "hook process was cancelled and terminated".to_string()),
                            ProcessHookError::Spawn(message) => ("failed", format!("spawn failed: {message}")),
                            ProcessHookError::Output(message) => ("failed", message),
                            ProcessHookError::Exit(code) => ("failed", format!("hook exited unsuccessfully with status {code:?}")),
                        };
                        outcome.outcome = status;
                        outcome.detail = Some(sanitize_hook_text(&detail));
                        set.outcomes.push(outcome);
                    }
                }
            }
        }
    }
    set
}

// A broker prompt may outlive the plugin revision or its trust toggle.
fn verify_hook_after_authorization(paths: &CodeDwellerPaths, hook: &LoadedHook) -> Result<(), String> {
    let state = crate::extension_registry::load_state(paths).map_err(|error| format!("{error:?}"))?;
    let record = state.plugins.get(&hook.plugin_id)
        .filter(|record| record.enabled)
        .ok_or("hook plugin was disabled or uninstalled while awaiting Run permission")?;
    let approved_key = format!("{}:{}", hook.plugin_id, hook.declaration.id);
    if state.hook_approvals.get(&approved_key).map(String::as_str)
        != Some(hook.declaration.security_digest().as_str()) {
        return Err("hook approval was revoked while awaiting Run permission".to_string());
    }
    let current = verified_plugin_hooks(paths, &state, &hook.plugin_id, record)?;
    if !current.iter().any(|loaded| loaded.package_root == hook.package_root && loaded.declaration == hook.declaration) {
        return Err("hook package or declaration changed while awaiting Run permission".to_string());
    }
    Ok(())
}

#[derive(Debug)]
enum ProcessHookError {
    Timeout,
    Cancelled,
    Spawn(String),
    Output(String),
    Exit(Option<i32>),
}

fn resolve_hook_program(hook: &LoadedHook, program: &str, search_path: &str) -> Result<PathBuf, ProcessHookError> {
    let root = hook.package_root.canonicalize()
        .map_err(|error| ProcessHookError::Spawn(format!("resolve plugin package: {error}")))?;
    let candidate = Path::new(program);
    if candidate.is_absolute() {
        let resolved = crate::mcp::find_binary(program, search_path).ok_or_else(|| {
            ProcessHookError::Spawn(crate::mcp::preflight_command(program).note)
        })?;
        let canonical = resolved.canonicalize()
            .map_err(|error| ProcessHookError::Spawn(format!("resolve {}: {error}", resolved.display())))?;
        if !canonical.is_file() {
            return Err(ProcessHookError::Spawn(format!("{} is not a regular executable file", canonical.display())));
        }
        return Ok(crate::paths::strip_windows_verbatim_prefix(canonical));
    }

    if program.contains('/') || program.contains('\\') {
        let mut path = root.clone();
        for component in candidate.components() {
            let Component::Normal(name) = component else {
                return Err(ProcessHookError::Spawn("relative hook program contains traversal".to_string()));
            };
            path.push(name);
            let metadata = fs::symlink_metadata(&path)
                .map_err(|error| ProcessHookError::Spawn(format!("{}: {error}", path.display())))?;
            if metadata.file_type().is_symlink() {
                return Err(ProcessHookError::Spawn("hook program path contains a symlink".to_string()));
            }
        }
        let canonical = path.canonicalize()
            .map_err(|error| ProcessHookError::Spawn(format!("{}: {error}", path.display())))?;
        if !canonical.starts_with(&root) || !canonical.is_file() {
            return Err(ProcessHookError::Spawn("hook program path escapes the package or is not a file".to_string()));
        }
        return Ok(crate::paths::strip_windows_verbatim_prefix(canonical));
    }

    let resolved = crate::mcp::find_binary(program, search_path)
        .ok_or_else(|| ProcessHookError::Spawn(crate::mcp::preflight_command(program).note))?;
    let canonical = resolved.canonicalize()
        .map_err(|error| ProcessHookError::Spawn(format!("resolve {}: {error}", resolved.display())))?;
    if !canonical.is_file() {
        return Err(ProcessHookError::Spawn(format!("{} is not a regular executable file", canonical.display())));
    }
    Ok(crate::paths::strip_windows_verbatim_prefix(canonical))
}

pub(crate) fn preflight_hook_program(hook: &LoadedHook, program: &str) -> Result<PathBuf, String> {
    resolve_hook_program(hook, program, &crate::mcp::effective_path())
        .map_err(|error| format!("{error:?}"))
}

async fn wait_for_cancel(check: Option<&crate::agent_subprocess::CancelCheck>) {
    if let Some(check) = check {
        loop {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    } else {
        std::future::pending::<()>().await;
    }
}

async fn terminate_hook_tree(
    tree: &mut ProcessTreeGuard,
    child: &mut tokio::process::Child,
    exit_code: u32,
) -> Result<(), String> {
    if let Err(error) = tree.terminate_with_code(exit_code) {
        let fallback = child.id().map(ProcessTreeGuard::terminate_unowned).transpose();
        let _ = child.kill().await;
        let _ = child.wait().await;
        if let Err(fallback_error) = fallback {
            return Err(format!("terminate process tree: {error}; fallback termination failed: {fallback_error}"));
        }
        return Ok(());
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
    Ok(())
}

async fn run_process_hook(
    hook: &LoadedHook,
    command: &[String],
    timeout_ms: u64,
    env_allowlist: &[String],
    payload: &Value,
    cancel_check: Option<&crate::agent_subprocess::CancelCheck>,
    authorized_program: Option<&AuthorizedHookProgram>,
) -> Result<String, ProcessHookError> {
    if command.is_empty() || command[0].is_empty() {
        return Err(ProcessHookError::Spawn("hook command is empty".to_string()));
    }
    if timeout_ms == 0 || timeout_ms > MAX_TIMEOUT_MS {
        return Err(ProcessHookError::Spawn(format!("hook timeout must be 1-{MAX_TIMEOUT_MS} ms")));
    }
    if cancel_check.is_some_and(|check| check()) {
        return Err(ProcessHookError::Cancelled);
    }
    let program = &command[0];
    let search_path = crate::mcp::effective_path();
    let resolved_program = resolve_hook_program(hook, program, &search_path)?;
    let executable_lock = authorized_program
        .map(|approved| verify_authorized_program(&resolved_program, approved))
        .transpose()?;

    let stdin_payload = json!({
        "event": payload.get("event").cloned().unwrap_or(Value::Null),
        "sessionId": payload.get("sessionId").cloned().unwrap_or(Value::Null),
        "pluginId": hook.plugin_id,
        "hookId": hook.declaration.id,
        "payload": payload,
    });
    let stdin_bytes = serde_json::to_vec(&stdin_payload)
        .map_err(|error| ProcessHookError::Spawn(format!("serialize stdin: {error}")))?;
    if stdin_bytes.len() > MAX_STDIN_BYTES {
        return Err(ProcessHookError::Output(format!("hook stdin exceeds {MAX_STDIN_BYTES} byte cap")));
    }

    let mut child = {
        let mut command_build = tokio::process::Command::new(&resolved_program);
        command_build
            .args(&command[1..])
            .current_dir(&hook.package_root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        // Deny-by-default environment: PATH + Windows essentials + the
        // declared allowlist only. Use the same freshly resolved PATH as preflight.
        command_build.env_clear();
        command_build.env("PATH", &search_path);
        for essential in ["SystemRoot", "TEMP", "TMP", "USERPROFILE"] {
            if let Some(value) = std::env::var_os(essential) {
                command_build.env(essential, value);
            }
        }
        for name in env_allowlist {
            if name.eq_ignore_ascii_case("PATH") {
                continue;
            }
            if let Some(value) = std::env::var_os(name) {
                command_build.env(name, value);
            }
        }
        ProcessTreeGuard::configure_tokio_command(
            &mut command_build,
            crate::windows_spawn::no_window_creation_flags(),
        );
        command_build
            .spawn()
            .map_err(|error| ProcessHookError::Spawn(format!("{}: {error}", resolved_program.display())))?
    };
    drop(executable_lock);
    let mut tree = match ProcessTreeGuard::assign_tokio(&child) {
        Ok(tree) => tree,
        Err(error) => {
            if let Some(pid) = child.id() {
                let _ = ProcessTreeGuard::terminate_unowned(pid);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(ProcessHookError::Spawn(format!("assign hook process ownership: {error}")));
        }
    };
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let result = {
        let work = async {
            let write_stdin = async {
                stdin.write_all(&stdin_bytes).await
                    .map_err(|error| ProcessHookError::Output(format!("write hook stdin: {error}")))?;
                stdin.shutdown().await
                    .map_err(|error| ProcessHookError::Output(format!("close hook stdin: {error}")))
            };
            let read_stdout = async {
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let read = stdout.read(&mut chunk).await
                        .map_err(|error| ProcessHookError::Output(format!("read hook stdout: {error}")))?;
                    if read == 0 {
                        break;
                    }
                    if buffer.len() + read > MAX_STDOUT_BYTES {
                        return Err(ProcessHookError::Output(format!("hook stdout exceeds {MAX_STDOUT_BYTES} byte cap")));
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                }
                Ok::<_, ProcessHookError>(buffer)
            };
            tokio::pin!(write_stdin);
            tokio::pin!(read_stdout);
            let mut stdin_result = None;
            let mut stdout_bytes = None;
            while stdin_result.is_none() || stdout_bytes.is_none() {
                tokio::select! {
                    result = &mut write_stdin, if stdin_result.is_none() => stdin_result = Some(result),
                    result = &mut read_stdout, if stdout_bytes.is_none() => match result {
                        Ok(bytes) => stdout_bytes = Some(bytes),
                        Err(error) => return Err(error),
                    },
                }
            }
            let status = child.wait().await.map_err(|error| ProcessHookError::Output(format!("wait for hook: {error}")))?;
            if !status.success() {
                return Err(ProcessHookError::Exit(status.code()));
            }
            stdin_result.expect("hook stdin write completed")?;
            let bytes = stdout_bytes.expect("hook stdout read completed");
            let stdout = String::from_utf8(bytes)
                .map_err(|error| ProcessHookError::Output(format!("hook stdout is not UTF-8: {error}")))?;
            if !stdout.trim().is_empty() {
                let response: Value = serde_json::from_str(stdout.trim())
                    .map_err(|error| ProcessHookError::Output(format!("hook stdout must be one JSON object: {error}")))?;
                if !response.is_object() {
                    return Err(ProcessHookError::Output("hook stdout JSON must be an object".to_string()));
                }
            }
            Ok(stdout)
        };
        tokio::pin!(work);
        tokio::select! {
            result = &mut work => result,
            _ = tokio::time::sleep(Duration::from_millis(timeout_ms)) => Err(ProcessHookError::Timeout),
            _ = wait_for_cancel(cancel_check) => Err(ProcessHookError::Cancelled),
        }
    };
    match result {
        Ok(stdout) => {
            tree.terminate().map_err(|error| ProcessHookError::Output(format!("terminate hook descendants: {error}")))?;
            Ok(stdout)
        }
        Err(error) => {
            let exit_code = match &error {
                ProcessHookError::Timeout => 124,
                ProcessHookError::Cancelled => 137,
                _ => 1,
            };
            if let Err(cleanup_error) = terminate_hook_tree(&mut tree, &mut child, exit_code).await {
                return Err(ProcessHookError::Output(format!("hook cleanup failed: {cleanup_error}; original outcome: {error:?}")));
            }
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorized_hook_executable_rejects_same_path_with_changed_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("hook-program.exe");
        fs::write(&file, b"original-image").unwrap();
        let pinned = pin_hook_program(file.clone()).unwrap();
        assert!(verify_authorized_program(&file, &pinned).is_ok());

        fs::write(&file, b"replacement-image").unwrap();
        assert!(matches!(
            verify_authorized_program(&file, &pinned),
            Err(ProcessHookError::Spawn(message)) if message.contains("bytes changed")
        ));

        fs::write(&file, b"original-image").unwrap();
        assert!(matches!(
            verify_authorized_program(&temp.path().join("other.exe"), &pinned),
            Err(ProcessHookError::Spawn(message)) if message.contains("path changed")
        ));
    }

    #[cfg(windows)]
    #[test]
    fn authorized_executable_cannot_be_replaced_while_spawn_lock_is_held() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("locked-hook.exe");
        fs::write(&file, b"approved-image").unwrap();
        let pinned = pin_hook_program(file.clone()).unwrap();
        let lock = verify_authorized_program(&file, &pinned).unwrap();
        assert!(fs::write(&file, b"replaced-image").is_err());
        assert!(fs::rename(&file, temp.path().join("moved.exe")).is_err());
        drop(lock);
        fs::write(&file, b"replacement-after-spawn").unwrap();
    }

    #[test]
    fn parses_seven_event_kinds_and_operations() {
        let raw = r#"{"hooks":[
            {"id":"notify-stop","event":"Stop","type":"notify"},
            {"id":"inject-context","event":"UserPromptSubmit","type":"inject","content":"Always answer briefly."},
            {"id":"guard-writes","event":"PreToolUse","matcher":"write_file","type":"process","command":["guard.exe","--check"],"timeoutMs":2500,"envAllowlist":["HOME"]}
        ]}"#;
        let declarations = parse_hooks_json(raw).unwrap();
        assert_eq!(declarations.len(), 3);
        assert_eq!(declarations[0].event, HookEvent::Stop);
        assert!(declarations[1].security_digest().len() == 64);
        assert!(declarations[2].matches_tool("write_file"));
        assert!(!declarations[2].matches_tool("read_file"));
        // Digest stability: identical declaration → identical digest.
        let again = parse_hooks_json(raw).unwrap();
        assert_eq!(declarations[2].security_digest(), again[2].security_digest());
    }

    #[test]
    fn rejects_unknown_events_shells_and_duplicates() {
        assert!(parse_hooks_json(r#"{"hooks":[{"id":"a","event":"SessionResume","type":"notify"}]}"#).is_err());
        assert!(parse_hooks_json(
            r#"{"hooks":[{"id":"a","event":"Stop","type":"process","command":["bash","-c","echo hi"]}]}"#
        ).is_err());
        assert!(parse_hooks_json(
            r#"{"hooks":[{"id":"a","event":"Stop","type":"notify"},{"id":"a","event":"Stop","type":"notify"}]}"#
        ).is_err());
        assert!(parse_hooks_json(r#"{"hooks":[{"id":"A","event":"Stop","type":"notify"}]}"#).is_err());
        // SessionResume/compaction deliberately absent from the event set.
        assert!(HookEvent::from_str("SessionResume").is_none());
        for name in ["SessionStart","UserPromptSubmit","PreToolUse","PermissionRequest","PostToolUse","PostToolUseFailure","Stop"] {
            assert!(HookEvent::from_str(name).is_some());
        }
    }

    #[test]
    fn timeout_bounds_are_enforced_at_parse() {
        assert!(parse_hooks_json(
            r#"{"hooks":[{"id":"a","event":"Stop","type":"process","command":["x"],"timeoutMs":120000}]}"#
        ).is_err());
    }

    #[test]
    fn camel_case_process_fields_are_read_and_unknown_fields_are_rejected() {
        let declarations = parse_hooks_json(
            r#"{"hooks":[{"id":"a","event":"Stop","type":"process","command":["tool"],"timeoutMs":2500,"envAllowlist":["HOME"]}]}"#,
        ).unwrap();
        assert!(matches!(
            &declarations[0].operation,
            HookOperation::Process { timeout_ms: 2500, env_allowlist, .. } if env_allowlist == &["HOME"]
        ));
        assert!(parse_hooks_json(
            r#"{"hooks":[{"id":"a","event":"Stop","type":"notify","vendorHook":"ignored"}]}"#
        ).is_err());
    }

    #[test]
    fn hook_file_size_is_bounded_before_parsing() {
        let path = std::env::temp_dir().join(format!("cd-hooks-large-{}.json", std::process::id()));
        fs::write(&path, vec![b' '; MAX_HOOKS_JSON_BYTES + 1]).unwrap();
        assert!(parse_hooks_file(&path).unwrap_err().contains("byte cap"));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn hook_diagnostic_text_is_length_bounded() {
        let sanitized = sanitize_hook_text(&"x".repeat(3000));
        assert!(sanitized.chars().count() <= 2049);
        assert!(sanitized.ends_with('…'));
    }

    #[test]
    fn pretool_hook_output_can_only_request_a_denial() {
        assert_eq!(
            pretool_request_deny(r#"{"decision":"deny","reason":"blocked"}"#).unwrap().as_deref(),
            Some("blocked")
        );
        assert_eq!(pretool_request_deny("{}").unwrap(), None);
        assert!(pretool_request_deny(r#"{"decision":"allow"}"#).is_err());
        assert!(pretool_request_deny(r#"{"decision":"deny"}"#).is_err());
        assert!(pretool_request_deny(r#"{"decision":"deny","reason":"no","toolArgs":{}}"#).is_err());
    }

    #[test]
    fn hook_execution_refuses_reentry_and_immediate_retrigger() {
        let key = format!("reentry-test-{}", uuid::Uuid::new_v4());
        let active = gate_fire(&key).expect("first hook run accepted");
        assert!(gate_fire(&key).is_none(), "same hook cannot re-enter while running");
        drop(active);
        assert!(gate_fire(&key).is_none(), "same hook cannot immediately retrigger");
        std::thread::sleep(MIN_FIRE_INTERVAL + Duration::from_millis(10));
        assert!(gate_fire(&key).is_some(), "hook may run again after cooldown");
    }

    #[tokio::test]
    async fn event_without_installed_hooks_returns_empty_outcomes() {
        let paths = CodeDwellerPaths::from_roots(
            std::env::temp_dir().join(format!("cd-hooks-{:?}", std::process::id())),
            "test".to_string(),
            std::env::temp_dir(),
        );
        paths.ensure_directories().unwrap();
        // No plugins installed → no hooks fire, empty set.
        let set = fire_event(&paths, HookEvent::UserPromptSubmit, json!({"event":"UserPromptSubmit"})).await;
        assert!(set.outcomes.is_empty());
        let _ = std::fs::remove_dir_all(&paths.data_root);
    }

    #[tokio::test]
    async fn all_seven_event_kinds_fire_only_their_matching_installed_hook() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        paths.ensure_directories().unwrap();
        let source = temp.path().join("events-plugin");
        fs::create_dir_all(source.join(".code-dweller")).unwrap();
        fs::write(source.join(".code-dweller/plugin.json"),
            r#"{"schemaVersion":1,"id":"events-plugin","version":"1","hooks":"hooks.json"}"#).unwrap();
        let names = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PermissionRequest", "PostToolUse", "PostToolUseFailure", "Stop"];
        let declarations: Vec<Value> = names.iter().enumerate().map(|(index, name)| json!({
            "id": format!("notify-{index}"), "event": name, "type": "notify",
        })).collect();
        fs::write(source.join("hooks.json"), serde_json::to_vec(&json!({"hooks": declarations})).unwrap()).unwrap();
        let package = crate::plugin_packages::validate_package(&source).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        let installed = crate::extension_registry::versioned_package_root(&paths, "events-plugin", &package.digest).unwrap();
        crate::plugin_packages::stage_package(&package, &installed).unwrap();
        let mut state = crate::extension_registry::ExtensionState::default();
        state.package_generations.insert("events-plugin".to_string(), package.digest.clone());
        state.plugins.insert("events-plugin".to_string(), crate::extension_registry::PluginRecord {
            manifest: package.manifest, source_uri: "test".to_string(), source_revision: None,
            digest: package.digest, enabled: true, diagnostics: vec![],
        });
        crate::extension_registry::save_state(&paths, &state).unwrap();

        for (index, name) in names.into_iter().enumerate() {
            let event = HookEvent::from_str(name).unwrap();
            let result = fire_event(&paths, event, json!({"event": name, "sessionId": "test-session"})).await;
            assert_eq!(result.outcomes.len(), 1, "{name}: {result:?}");
            assert_eq!(result.outcomes[0].hook_id, format!("notify-{index}"));
            assert_eq!(result.outcomes[0].event, name);
            assert_eq!(result.outcomes[0].outcome, "ran");
            assert!(result.context_blocks.is_empty());
        }
    }

    #[tokio::test]
    async fn executable_hook_without_exact_approval_is_not_spawned() {
        let data = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(data.path().join("data"), "test".to_string(), data.path().join("workspace"));
        paths.ensure_directories().unwrap();
        let source_root = data.path().join("approval-package");
        fs::create_dir_all(source_root.join(".code-dweller")).unwrap();
        fs::write(source_root.join(".code-dweller/plugin.json"),
            r#"{"schemaVersion":1,"id":"approval-check","version":"1","hooks":"hooks.json"}"#).unwrap();
        fs::write(source_root.join("hooks.json"),
            r#"{"hooks":[{"id":"must-not-run","event":"Stop","type":"process","command":["no-such-hook-executable-cdw"],"timeoutMs":1000},{"id":"safe-notification","event":"Stop","type":"notify"}]}"#).unwrap();
        let package = crate::plugin_packages::validate_package(&source_root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        let plugin_root = crate::extension_registry::versioned_package_root(&paths, "approval-check", &package.digest).unwrap();
        crate::plugin_packages::stage_package(&package, &plugin_root).unwrap();
        let mut state = crate::extension_registry::ExtensionState::default();
        state.package_generations.insert("approval-check".to_string(), package.digest.clone());
        state.plugins.insert("approval-check".to_string(), crate::extension_registry::PluginRecord {
            manifest: package.manifest,
            source_uri: "test".to_string(),
            source_revision: None,
            digest: package.digest,
            enabled: true,
            diagnostics: vec![],
        });
        crate::extension_registry::save_state(&paths, &state).unwrap();

        let outcomes = fire_event(&paths, HookEvent::Stop, json!({"event":"Stop"})).await;

        assert_eq!(outcomes.outcomes.len(), 2);
        assert_eq!(outcomes.outcomes[0].outcome, "unapproved");
        assert!(outcomes.outcomes[0].detail.as_deref().unwrap().contains("exact content"));
        assert_eq!(outcomes.outcomes[1].hook_id, "safe-notification");
        assert_eq!(outcomes.outcomes[1].outcome, "ran");

        fs::write(plugin_root.join("hooks.json"), r#"{"hooks":[]}"#).unwrap();
        assert!(load_enabled_hooks(&paths).is_empty(), "changed package bytes must fail the pinned digest check");
    }

    #[tokio::test]
    async fn always_on_declarations_follow_default_and_session_toggles_immediately() {
        let data = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(data.path().join("data"));
        paths.ensure_directories().unwrap();
        let source_root = data.path().join("always-on-package");
        fs::create_dir_all(source_root.join(".code-dweller")).unwrap();
        fs::create_dir_all(source_root.join("skills/focus-skill")).unwrap();
        fs::write(source_root.join(".code-dweller/plugin.json"),
            r#"{"schemaVersion":1,"id":"always-on-plugin","version":"1","skills":"skills","alwaysOn":{"skill":"focus-skill","defaultEnabled":true}}"#).unwrap();
        fs::write(source_root.join("skills/focus-skill/SKILL.md"),
            "---\nname: focus-skill\ndescription: Focus instructions for a session.\n---\n\nRemember the agreed next step.").unwrap();
        let package = crate::plugin_packages::validate_package(&source_root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        let plugin_root = crate::extension_registry::versioned_package_root(&paths, "always-on-plugin", &package.digest).unwrap();
        crate::plugin_packages::stage_package(&package, &plugin_root).unwrap();
        let mut state = crate::extension_registry::ExtensionState::default();
        state.package_generations.insert("always-on-plugin".to_string(), package.digest.clone());
        state.plugins.insert("always-on-plugin".to_string(), crate::extension_registry::PluginRecord {
            manifest: package.manifest,
            source_uri: "test".to_string(),
            source_revision: None,
            digest: package.digest,
            enabled: true,
            diagnostics: vec![],
        });
        crate::extension_registry::save_state(&paths, &state).unwrap();
        let payload = json!({"event":"UserPromptSubmit","sessionId":"session-1"});
        let session_id = payload["sessionId"].as_str();

        let initially_off = crate::extension_registry::always_on_hooks(&paths, session_id).unwrap();
        assert!(initially_off.is_empty(), "defaultEnabled must not enable injection on install");

        state.always_on.insert("always-on-plugin:always-on".to_string(), true);
        crate::extension_registry::save_state(&paths, &state).unwrap();
        let enabled = crate::extension_registry::always_on_hooks(&paths, session_id).unwrap();
        assert_eq!(enabled.len(), 1);
        assert_eq!(enabled[0].declaration.event, HookEvent::UserPromptSubmit);
        assert!(matches!(&enabled[0].declaration.operation, HookOperation::Inject { content } if content.contains("Remember the agreed next step.")));

        state.always_on.insert("always-on-plugin:always-on:session-1".to_string(), false);
        crate::extension_registry::save_state(&paths, &state).unwrap();
        let disabled = crate::extension_registry::always_on_hooks(&paths, session_id).unwrap();
        assert!(disabled.is_empty(), "session off must override user on immediately");

        state.always_on.insert("always-on-plugin:always-on:session-1".to_string(), true);
        crate::extension_registry::save_state(&paths, &state).unwrap();
        let reenabled = crate::extension_registry::always_on_hooks(&paths, session_id).unwrap();
        assert_eq!(reenabled.len(), 1);
        assert!(matches!(&reenabled[0].declaration.operation, HookOperation::Inject { content } if content.contains("Remember the agreed next step.")));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn process_hook_protocol_runs_a_real_subprocess() {
        // This test-only PowerShell launcher is called directly because hook
        // declarations reject shells; calling run_process_hook here tests the
        // transport itself — argv spawn, JSON stdin, captured stdout.
        let hook = LoadedHook {
            plugin_id: "test-plugin".to_string(),
            declaration: HookDeclaration {
                id: "echo-hook".to_string(),
                event: HookEvent::Stop,
                matcher: None,
                operation: HookOperation::Process {
                    command: [
                        "powershell.exe".to_string(),
                        "-NoProfile".to_string(),
                        "-Command".to_string(),
                        "[Console]::Out.Write('{\"ok\":true}')".to_string(),
                    ].to_vec(),
                    timeout_ms: 10_000,
                    env_allowlist: vec![],
                },
            },
            package_root: std::env::temp_dir(),
        };
        let command = match &hook.declaration.operation {
            HookOperation::Process { command, .. } => command,
            _ => unreachable!(),
        };
        let approved = pin_hook_program(preflight_hook_program(&hook, &command[0]).unwrap()).unwrap();
        let result = run_process_hook(
            &hook,
            command,
            10_000,
            &[],
            &json!({"event":"Stop","sessionId":"s1"}),
            None,
            Some(&approved),
        )
        .await
        .unwrap();
        let parsed: Value = serde_json::from_str(result.trim()).unwrap();
        assert_eq!(parsed["ok"], true);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn process_hook_timeout_terminates_runaway_subprocess() {
        let hook = LoadedHook {
            plugin_id: "test-plugin".to_string(),
            declaration: HookDeclaration {
                id: "stuck-hook".to_string(),
                event: HookEvent::Stop,
                matcher: None,
                operation: HookOperation::Process {
                    command: ["cmd".to_string(), "/c".to_string(), "ping -n 30 127.0.0.1 > NUL".to_string()].to_vec(),
                    timeout_ms: 300,
                    env_allowlist: vec![],
                },
            },
            package_root: std::env::temp_dir(),
        };
        let started = Instant::now();
        let result = run_process_hook(
            &hook,
            match &hook.declaration.operation {
                HookOperation::Process { command, .. } => command,
                _ => unreachable!(),
            },
            300,
            &[],
            &json!({"event":"Stop"}),
            None,
            None,
        )
        .await;
        assert!(matches!(result, Err(ProcessHookError::Timeout)));
        assert!(started.elapsed().as_millis() < 5000, "timeout must actually terminate the child");
    }

    #[cfg(windows)]
    fn shell_command(script: &str) -> Vec<String> {
        ["cmd.exe", "/d", "/c", script].into_iter().map(str::to_string).collect()
    }

    #[cfg(unix)]
    fn shell_command(script: &str) -> Vec<String> {
        ["/bin/sh", "-c", script].into_iter().map(str::to_string).collect()
    }

    fn process_hook(root: PathBuf, command: Vec<String>) -> LoadedHook {
        LoadedHook {
            plugin_id: "test-plugin".to_string(),
            declaration: HookDeclaration {
                id: "test-hook".to_string(),
                event: HookEvent::Stop,
                matcher: None,
                operation: HookOperation::Process {
                    command,
                    timeout_ms: 2_000,
                    env_allowlist: vec![],
                },
            },
            package_root: root,
        }
    }

    #[cfg(any(windows, unix))]
    #[tokio::test]
    async fn process_hook_rejects_nonzero_exit_and_invalid_json() {
        let root = std::env::temp_dir();
        let command = shell_command(if cfg!(windows) { "exit /b 7" } else { "exit 7" });
        let hook = process_hook(root.clone(), command.clone());
        let result = run_process_hook(&hook, &command, 2_000, &[], &json!({}), None, None).await;
        assert!(matches!(result, Err(ProcessHookError::Exit(Some(7)))), "{result:?}");

        let command = shell_command(if cfg!(windows) { "echo not-json" } else { "printf not-json" });
        let hook = process_hook(root, command.clone());
        assert!(matches!(
            run_process_hook(&hook, &command, 2_000, &[], &json!({}), None, None).await,
            Err(ProcessHookError::Output(_))
        ));
    }

    #[cfg(any(windows, unix))]
    #[tokio::test]
    async fn process_hook_output_limit_terminates_the_process_tree() {
        let command = shell_command(if cfg!(windows) {
            // Keep producing until the cap wins; increase the deadline so
            // an oversubscribed full-suite host does not cause a false timeout.
            "for /L %i in (1,1,1000000000) do @echo xx"
        } else {
            "yes x"
        });
        let hook = process_hook(std::env::temp_dir(), command.clone());
        let result = run_process_hook(&hook, &command, 20_000, &[], &json!({}), None, None).await;
        assert!(matches!(&result, Err(ProcessHookError::Output(_))), "{result:?}");
    }

    #[cfg(any(windows, unix))]
    #[tokio::test]
    async fn process_hook_cancellation_terminates_the_process_tree() {
        use std::sync::{atomic::{AtomicBool, Ordering}, Arc};

        let cancelled = Arc::new(AtomicBool::new(false));
        let check_flag = Arc::clone(&cancelled);
        let check: crate::agent_subprocess::CancelCheck = Arc::new(move || check_flag.load(Ordering::SeqCst));
        let signal_flag = Arc::clone(&cancelled);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            signal_flag.store(true, Ordering::SeqCst);
        });
        let command = shell_command(if cfg!(windows) { "ping -n 30 127.0.0.1 > NUL" } else { "sleep 30" });
        let hook = process_hook(std::env::temp_dir(), command.clone());

        let result = run_process_hook(&hook, &command, 5_000, &[], &json!({}), Some(&check), None).await;

        assert!(matches!(result, Err(ProcessHookError::Cancelled)));
    }
}
