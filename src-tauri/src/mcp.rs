// ---------------------------------------------------------------------------
// MCP (Model Context Protocol) — user-added tool servers.
//
// The app ships the MCP *client*; users bring servers. Servers are declared in
// <data_root>/config/mcp_servers.json and managed from the Settings → MCP
// Servers panel. Nothing here is baked in at build time.
//
// Transport: stdio (spawned child process, newline-delimited JSON-RPC) and
// streamable HTTP (POST JSON-RPC via reqwest, optional SSE-framed response).
// The protocol surface is deliberately minimal — initialize / initialized /
// tools/list / tools/call — which is the whole v1 value; resources, prompts
// and list_changed notifications are out of scope for this slice.
//
// Discovered tools are namespaced `mcp__<serverId>__<toolName>` and appended
// to `tools::registry()` through a process-global cache, so the existing
// validation / repair / permission pipeline treats them like native tools.
// Execution routes back here from `run_tool`. Permission classification keeps
// transport and tool authority separate: HTTP contributes Network access; stdio
// does not. Unknown tool effects remain protected and prompt by default.
//
// Runtime remediation: stdio commands are preflighted against a *fresh* PATH
// (machine + user registry values + process PATH) so a runtime installed
// mid-session via winget is found without relaunching the app. The same
// effective PATH is used when spawning, which closes the "install button
// appeared to fail" gap.
// ---------------------------------------------------------------------------

use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    tools::{ToolDefinition, ToolProperty, ToolSchema},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock, RwLock,
    },
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

pub const MCP_TOOL_PREFIX: &str = "mcp__";
const CONFIG_FILE: &str = "mcp_servers.json";
const PROTOCOL_VERSION: &str = "2025-06-18";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
const STATE_EVENT: &str = "mcp-state-changed";

fn mcp_err(message: impl Into<String>) -> CommandError {
    CommandError::McpFailed(message.into())
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct McpServerConfig {
    pub id: String,
    pub name: String,
    /// "stdio" | "http"
    pub transport: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub url: String,
    pub enabled: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpConfigFile {
    #[serde(default)]
    servers: Vec<McpServerConfig>,
}

fn config_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join(CONFIG_FILE)
}

fn load_config(paths: &CodeDwellerPaths) -> McpConfigFile {
    let path = config_path(paths);
    match fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        Err(_) => McpConfigFile::default(),
    }
}

fn save_config(paths: &CodeDwellerPaths, config: &McpConfigFile) -> CommandResult<()> {
    let path = config_path(paths);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| mcp_err(error.to_string()))?;
    }
    let raw = serde_json::to_vec_pretty(config).map_err(|error| mcp_err(error.to_string()))?;
    fs::write(&path, raw).map_err(|error| mcp_err(error.to_string()))?;
    Ok(())
}

/// A server id becomes part of every namespaced tool name, so it must survive
/// the `mcp__<id>__<tool>` split unambiguously.
fn validate_server_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 64 {
        return Err("server id must be 1-64 characters".to_string());
    }
    if !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err("server id may only contain letters, digits, and '-'".to_string());
    }
    Ok(())
}

pub(crate) fn slugify_server_id(name: &str) -> String {
    let slug: String = name
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let slug = slug.trim_matches('-').to_string();
    let mut out = String::new();
    let mut last_dash = false;
    for c in slug.chars() {
        if c == '-' {
            if !last_dash {
                out.push(c);
            }
            last_dash = true;
        } else {
            out.push(c);
            last_dash = false;
        }
    }
    if out.is_empty() {
        format!("server-{}", uuid::Uuid::new_v4().simple())
            .chars()
            .take(16)
            .collect()
    } else {
        out.chars().take(64).collect()
    }
}

// ---------------------------------------------------------------------------
// Tool namespacing + global tool cache
// ---------------------------------------------------------------------------

pub fn namespaced_tool_name(server_id: &str, tool_name: &str) -> String {
    format!("{MCP_TOOL_PREFIX}{server_id}__{tool_name}")
}

/// `mcp__<serverId>__<tool>` → `(serverId, tool)`. The tool part may itself
/// contain `__`, so only the first separator after the prefix splits.
pub fn split_tool_name(full: &str) -> Option<(&str, &str)> {
    let rest = full.strip_prefix(MCP_TOOL_PREFIX)?;
    let index = rest.find("__")?;
    let (server, tool) = rest.split_at(index);
    let tool = &tool[2..];
    if server.is_empty() || tool.is_empty() {
        return None;
    }
    Some((server, tool))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct McpPermissionMetadata {
    /// Authoritative app-owned transport fact. HTTP is remote; stdio is local.
    pub(crate) transport_requires_network: bool,
    /// Standard MCP ToolAnnotations are server-supplied hints, not authority.
    pub(crate) read_only_hint: Option<bool>,
    pub(crate) destructive_hint: Option<bool>,
    pub(crate) open_world_hint: Option<bool>,
}

fn discovered_permission_metadata(transport: &str, tool: &Value) -> McpPermissionMetadata {
    let annotations = tool.get("annotations").and_then(Value::as_object);
    let hint = |name: &str| {
        annotations
            .and_then(|value| value.get(name))
            .and_then(Value::as_bool)
    };
    McpPermissionMetadata {
        transport_requires_network: transport == "http",
        read_only_hint: hint("readOnlyHint"),
        destructive_hint: hint("destructiveHint"),
        open_world_hint: hint("openWorldHint"),
    }
}

#[derive(Debug, Clone)]
struct RegisteredTool {
    full_name: String,
    server_id: String,
    remote_name: String,
    definition: ToolDefinition,
    raw_schema: Value,
    permission_metadata: McpPermissionMetadata,
}

fn tool_cache() -> &'static RwLock<Vec<RegisteredTool>> {
    static CACHE: OnceLock<RwLock<Vec<RegisteredTool>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(Vec::new()))
}

/// Appended to `tools::registry()` so the full pipeline (schema prompt,
/// validation, repair, permission gate) sees MCP tools as first-class.
pub fn mcp_tool_definitions() -> Vec<ToolDefinition> {
    tool_cache()
        .read()
        .map(|cache| cache.iter().map(|tool| tool.definition.clone()).collect())
        .unwrap_or_default()
}

/// The raw JSON Schema published by the server. The flat `ToolSchema` used for
/// validation loses nesting; the prompt/tool-schema path should prefer this.
pub fn raw_input_schema(full_name: &str) -> Option<Value> {
    let cache = tool_cache().read().ok()?;
    cache
        .iter()
        .find(|tool| tool.full_name == full_name)
        .map(|tool| tool.raw_schema.clone())
}

/// Permission-relevant discovery metadata for a registered MCP tool.
/// Transport is app-owned runtime truth. Standard MCP annotations are retained
/// only as advisory hints so callers can tighten authority, never relax it.
pub(crate) fn permission_metadata(full_name: &str) -> Option<McpPermissionMetadata> {
    let cache = tool_cache().read().ok()?;
    cache
        .iter()
        .find(|tool| tool.full_name == full_name)
        .map(|tool| tool.permission_metadata)
}

fn replace_server_tools(server_id: &str, tools: Vec<RegisteredTool>) {
    if let Ok(mut cache) = tool_cache().write() {
        cache.retain(|tool| tool.server_id != server_id);
        cache.extend(tools);
    }
}

fn remove_server_tools(server_id: &str) {
    if let Ok(mut cache) = tool_cache().write() {
        cache.retain(|tool| tool.server_id != server_id);
    }
}

/// Flatten an arbitrary MCP JSON Schema into the harness's flat `ToolSchema`.
/// Top-level property types/descriptions survive; nested structure lives on in
/// `raw_schema` (served to the model via `raw_input_schema`). Validation only
/// checks required keys + top-level types, and unknown types always pass, so
/// lossy flattening cannot reject a call the server would accept.
fn flatten_definition(
    full_name: &str,
    server_name: &str,
    description: &str,
    schema: &Value,
) -> ToolDefinition {
    let mut properties = BTreeMap::new();
    if let Some(map) = schema.get("properties").and_then(Value::as_object) {
        for (key, prop) in map {
            let property_type = prop
                .get("type")
                .map(|t| match t {
                    Value::String(s) => s.clone(),
                    Value::Array(list) => list
                        .iter()
                        .filter_map(Value::as_str)
                        .find(|s| *s != "null")
                        .unwrap_or("string")
                        .to_string(),
                    _ => "string".to_string(),
                })
                .unwrap_or_else(|| "string".to_string());
            // The flat validator only understands the five core JSON types;
            // map schema aliases onto them so valid calls are not rejected.
            let property_type = match property_type.as_str() {
                "integer" => "number".to_string(),
                other => other.to_string(),
            };
            let description = prop
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            properties.insert(
                key.clone(),
                ToolProperty {
                    property_type,
                    description,
                    items: None,
                    min_items: None,
                    max_items: None,
                },
            );
        }
    }
    let required = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let description = if description.is_empty() {
        format!("Tool provided by the '{server_name}' MCP server.")
    } else {
        format!("[MCP: {server_name}] {description}")
    };
    ToolDefinition {
        name: full_name.to_string(),
        description,
        input_schema: ToolSchema {
            schema_type: "object".to_string(),
            properties,
            required,
        },
        permission_level: "medium".to_string(),
        requires_permission: true,
        requires_network_check: false,
    }
}

// ---------------------------------------------------------------------------
// Fresh-PATH resolution (Windows registry re-read) + preflight
// ---------------------------------------------------------------------------

/// Expand `%VAR%` references the way REG_EXPAND_SZ values expect.
fn expand_windows_env(raw: &str) -> String {
    let mut out = String::new();
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let var = &after[..end];
                match std::env::var(var) {
                    Ok(value) => out.push_str(&value),
                    Err(_) => {
                        out.push('%');
                        out.push_str(var);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(windows)]
fn registry_path_values() -> Vec<String> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;
    let mut values = Vec::new();
    let machine = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey("SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment")
        .and_then(|key| key.get_value::<String, _>("Path"));
    if let Ok(value) = machine {
        values.push(value);
    }
    let user = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey("Environment")
        .and_then(|key| key.get_value::<String, _>("Path"));
    if let Ok(value) = user {
        values.push(value);
    }
    values
}

#[cfg(not(windows))]
fn registry_path_values() -> Vec<String> {
    Vec::new()
}

/// Machine PATH + user PATH (fresh from the registry) + the process PATH the
/// app inherited at launch. A runtime installed after launch appears here.
pub fn effective_path() -> String {
    let mut segments: Vec<String> = Vec::new();
    let mut push = |raw: &str| {
        for segment in raw.split(';') {
            let segment = expand_windows_env(segment.trim());
            if !segment.is_empty()
                && !segments
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&segment))
            {
                segments.push(segment);
            }
        }
    };
    for value in registry_path_values() {
        push(&value);
    }
    if let Ok(process_path) = std::env::var("PATH") {
        #[cfg(windows)]
        push(&process_path);
        #[cfg(not(windows))]
        for segment in process_path.split(':') {
            if !segment.is_empty() && !segments.iter().any(|existing| existing == segment) {
                segments.push(segment.to_string());
            }
        }
    }
    #[cfg(windows)]
    {
        segments.join(";")
    }
    #[cfg(not(windows))]
    {
        segments.join(":")
    }
}

fn path_separator() -> char {
    if cfg!(windows) {
        ';'
    } else {
        ':'
    }
}

/// `where`-style lookup against an explicit PATH string, honoring PATHEXT.
pub fn find_binary(binary: &str, search_path: &str) -> Option<PathBuf> {
    find_binary_matching(binary, search_path, |_| true)
}

/// `where`-style lookup that keeps searching until the caller accepts a
/// candidate. Flint uses this to skip WindowsApps execution aliases (and any
/// other existing PATH entry it cannot safely open/hash) rather than letting a
/// bad first hit hide a usable program later on PATH.
pub fn find_binary_matching<F>(
    binary: &str,
    search_path: &str,
    mut accept: F,
) -> Option<PathBuf>
where
    F: FnMut(&Path) -> bool,
{
    let candidate = Path::new(binary);
    if candidate.is_absolute() {
        return existing_executable(candidate).filter(|found| accept(found));
    }
    let extensions: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
            .split(';')
            .map(|ext| ext.trim().to_ascii_lowercase())
            .filter(|ext| !ext.is_empty())
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in search_path.split(path_separator()) {
        if dir.is_empty() {
            continue;
        }
        let base = Path::new(dir).join(binary);
        if let Some(found) = existing_executable(&base) {
            if accept(&found) {
                return Some(found);
            }
        }
        if cfg!(windows) && base.extension().is_none() {
            for ext in &extensions {
                let with_ext = PathBuf::from(format!("{}{}", base.display(), ext));
                if with_ext.is_file() && accept(&with_ext) {
                    return Some(with_ext);
                }
            }
        }
    }
    None
}

fn existing_executable(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        Some(path.to_path_buf())
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallSuggestion {
    pub label: String,
    pub winget_id: String,
    /// Ready to submit into the built-in console verbatim.
    pub console_command: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreflightReport {
    pub binary: String,
    pub runtime: Option<String>,
    pub found: bool,
    pub resolved_path: Option<String>,
    pub install: Option<InstallSuggestion>,
    pub note: String,
}

/// Classify the first token of a stdio command into the runtime family it
/// needs, with the winget remediation for that family.
pub(crate) fn classify_runtime(binary: &str) -> (Option<&'static str>, Option<InstallSuggestion>) {
    let stem = Path::new(binary)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(binary)
        .to_ascii_lowercase();
    let suggestion = |label: &str, id: &str| {
        Some(InstallSuggestion {
            label: label.to_string(),
            winget_id: id.to_string(),
            console_command: format!("winget install --id {id} -e --accept-source-agreements --accept-package-agreements"),
        })
    };
    match stem.as_str() {
        "npx" | "node" | "npm" => (
            Some("node"),
            suggestion("Install Node.js LTS", "OpenJS.NodeJS.LTS"),
        ),
        "uvx" | "uv" => (
            Some("uv"),
            suggestion("Install uv (Python runner)", "astral-sh.uv"),
        ),
        "python" | "python3" | "py" | "pip" | "pipx" => (
            Some("python"),
            suggestion("Install Python 3.12", "Python.Python.3.12"),
        ),
        "deno" => (Some("deno"), suggestion("Install Deno", "DenoLand.Deno")),
        "bun" | "bunx" => (Some("bun"), suggestion("Install Bun", "Oven-sh.Bun")),
        "docker" => (
            Some("docker"),
            suggestion("Install Docker Desktop", "Docker.DockerDesktop"),
        ),
        _ => (None, None),
    }
}

pub fn preflight_command(command: &str) -> PreflightReport {
    let binary = command
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    if binary.is_empty() {
        return PreflightReport {
            binary,
            runtime: None,
            found: false,
            resolved_path: None,
            install: None,
            note: "No command specified.".to_string(),
        };
    }
    let (runtime, install) = classify_runtime(&binary);
    let resolved = find_binary(&binary, &effective_path());
    let found = resolved.is_some();
    let note = match (&resolved, runtime) {
        (Some(path), _) => format!("Found at {}", path.display()),
        (None, Some(runtime)) => format!(
            "'{binary}' needs the {runtime} runtime, which was not found on this system (checked a freshly re-read PATH)."
        ),
        (None, None) => format!("'{binary}' was not found on PATH."),
    };
    PreflightReport {
        binary,
        runtime: runtime.map(ToString::to_string),
        found,
        resolved_path: resolved.map(|path| path.to_string_lossy().to_string()),
        install: if found { None } else { install },
        note,
    }
}

// ---------------------------------------------------------------------------
// Connections (stdio + streamable HTTP)
// ---------------------------------------------------------------------------

type PendingMap = Mutex<HashMap<u64, tokio::sync::oneshot::Sender<Result<Value, String>>>>;

pub struct StdioConnection {
    child: tokio::sync::Mutex<tokio::process::Child>,
    stdin: tokio::sync::Mutex<tokio::process::ChildStdin>,
    pending: PendingMap,
    next_id: AtomicU64,
}

impl StdioConnection {
    async fn write_line(&self, payload: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(payload).map_err(|error| error.to_string())?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|error| format!("mcp stdin write failed: {error}"))?;
        stdin
            .flush()
            .await
            .map_err(|error| format!("mcp stdin flush failed: {error}"))
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.pending
            .lock()
            .map_err(|_| "mcp pending map poisoned".to_string())?
            .insert(id, sender);
        let payload = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        if let Err(error) = self.write_line(&payload).await {
            if let Ok(mut pending) = self.pending.lock() {
                pending.remove(&id);
            }
            return Err(error);
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("mcp server closed the connection".to_string()),
            Err(_) => {
                if let Ok(mut pending) = self.pending.lock() {
                    pending.remove(&id);
                }
                Err(format!(
                    "mcp request '{method}' timed out after {}s",
                    timeout.as_secs()
                ))
            }
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.write_line(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await
    }

    fn fail_all_pending(&self, reason: &str) {
        if let Ok(mut pending) = self.pending.lock() {
            for (_, sender) in pending.drain() {
                let _ = sender.send(Err(reason.to_string()));
            }
        }
    }

    async fn shutdown(&self) {
        self.fail_all_pending("mcp server disconnected");
        let mut child = self.child.lock().await;
        let _ = child.start_kill();
    }
}

pub struct HttpConnection {
    url: String,
    client: reqwest::Client,
    session: Mutex<Option<String>>,
    next_id: AtomicU64,
}

impl HttpConnection {
    async fn post(&self, body: &Value, expect_response: bool) -> Result<Option<Value>, String> {
        let mut request = self
            .client
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", PROTOCOL_VERSION)
            .json(body);
        let session = self
            .session
            .lock()
            .map_err(|_| "mcp session lock poisoned".to_string())?
            .clone();
        if let Some(session) = session {
            request = request.header("Mcp-Session-Id", session);
        }
        let response = request
            .send()
            .await
            .map_err(|error| format!("mcp http request failed: {error}"))?;
        if let Some(session) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
        {
            if let Ok(mut slot) = self.session.lock() {
                *slot = Some(session.to_string());
            }
        }
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(format!(
                "mcp http {status}: {}",
                text.chars().take(300).collect::<String>()
            ));
        }
        if !expect_response {
            return Ok(None);
        }
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let text = response
            .text()
            .await
            .map_err(|error| format!("mcp http body read failed: {error}"))?;
        if content_type.contains("text/event-stream") {
            // Streamable HTTP may frame the JSON-RPC response as SSE events.
            // The response we want is the first data event carrying our id.
            for line in text.lines() {
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                if let Ok(value) = serde_json::from_str::<Value>(data.trim()) {
                    if value.get("result").is_some() || value.get("error").is_some() {
                        return Ok(Some(value));
                    }
                }
            }
            Err("mcp http SSE response contained no JSON-RPC result".to_string())
        } else {
            serde_json::from_str::<Value>(&text)
                .map(Some)
                .map_err(|error| format!("mcp http response parse failed: {error}"))
        }
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let payload = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let response = tokio::time::timeout(timeout, self.post(&payload, true))
            .await
            .map_err(|_| {
                format!(
                    "mcp request '{method}' timed out after {}s",
                    timeout.as_secs()
                )
            })??
            .ok_or_else(|| "mcp http returned an empty response".to_string())?;
        extract_jsonrpc_result(&response)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let payload = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        self.post(&payload, false).await.map(|_| ())
    }
}

fn extract_jsonrpc_result(message: &Value) -> Result<Value, String> {
    if let Some(error) = message.get("error") {
        let code = error
            .get("code")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        let text = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        return Err(format!("mcp server error {code}: {text}"));
    }
    message
        .get("result")
        .cloned()
        .ok_or_else(|| "mcp response missing result".to_string())
}

#[derive(Clone)]
pub enum McpConnection {
    Stdio(Arc<StdioConnection>),
    Http(Arc<HttpConnection>),
}

impl McpConnection {
    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        match self {
            McpConnection::Stdio(conn) => conn.request(method, params, timeout).await,
            McpConnection::Http(conn) => conn.request(method, params, timeout).await,
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        match self {
            McpConnection::Stdio(conn) => conn.notify(method, params).await,
            McpConnection::Http(conn) => conn.notify(method, params).await,
        }
    }

    async fn shutdown(&self) {
        if let McpConnection::Stdio(conn) = self {
            conn.shutdown().await;
        }
    }
}

// ---------------------------------------------------------------------------
// Managed state + snapshots
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolInfo {
    pub name: String,
    pub full_name: String,
    pub description: String,
}

struct ServerRuntime {
    config: McpServerConfig,
    status: String,
    error: Option<String>,
    server_info: Option<String>,
    tools: Vec<McpToolInfo>,
    connection: Option<McpConnection>,
}

#[derive(Default)]
pub struct McpState {
    servers: Mutex<HashMap<String, ServerRuntime>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerSnapshot {
    pub config: McpServerConfig,
    pub status: String,
    pub error: Option<String>,
    pub server_info: Option<String>,
    pub tools: Vec<McpToolInfo>,
    pub preflight: Option<PreflightReport>,
}

fn snapshot_all(state: &McpState) -> Vec<McpServerSnapshot> {
    let servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
    let mut list: Vec<McpServerSnapshot> = servers
        .values()
        .map(|runtime| McpServerSnapshot {
            config: runtime.config.clone(),
            status: runtime.status.clone(),
            error: runtime.error.clone(),
            server_info: runtime.server_info.clone(),
            tools: runtime.tools.clone(),
            preflight: if runtime.config.transport == "stdio" {
                Some(preflight_command(&runtime.config.command))
            } else {
                None
            },
        })
        .collect();
    list.sort_by(|a, b| {
        a.config
            .name
            .to_lowercase()
            .cmp(&b.config.name.to_lowercase())
    });
    list
}

fn emit_state(app: &AppHandle) {
    let state = app.state::<McpState>();
    let snapshot = snapshot_all(&state);
    let _ = app.emit(STATE_EVENT, &snapshot);
}

fn persist_from_state(app: &AppHandle) -> CommandResult<()> {
    let paths = app.state::<CodeDwellerPaths>();
    let state = app.state::<McpState>();
    let servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
    let mut configs: Vec<McpServerConfig> = servers
        .values()
        .map(|runtime| runtime.config.clone())
        .collect();
    configs.sort_by(|a, b| a.id.cmp(&b.id));
    save_config(&paths, &McpConfigFile { servers: configs })
}

fn update_runtime(state: &McpState, id: &str, update: impl FnOnce(&mut ServerRuntime)) -> bool {
    let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
    match servers.get_mut(id) {
        Some(runtime) => {
            update(runtime);
            true
        }
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Connect / handshake / disconnect
// ---------------------------------------------------------------------------

async fn open_stdio_connection(
    app: &AppHandle,
    config: &McpServerConfig,
) -> Result<McpConnection, String> {
    let search_path = effective_path();
    let mut parts = config.command.split_whitespace();
    let binary = parts
        .next()
        .ok_or_else(|| "server command is empty".to_string())?;
    let inline_args: Vec<String> = parts.map(ToString::to_string).collect();
    let resolved = find_binary(binary, &search_path).ok_or_else(|| {
        let report = preflight_command(&config.command);
        report.note
    })?;
    let mut command = tokio::process::Command::new(&resolved);
    command
        .args(&inline_args)
        .args(&config.args)
        .env("PATH", &search_path)
        .envs(config.env.iter())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    crate::windows_spawn::mark_tokio_no_window(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to spawn '{}': {error}", resolved.display()))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "mcp child stdin unavailable".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "mcp child stdout unavailable".to_string())?;
    let connection = Arc::new(StdioConnection {
        child: tokio::sync::Mutex::new(child),
        stdin: tokio::sync::Mutex::new(stdin),
        pending: Mutex::new(HashMap::new()),
        next_id: AtomicU64::new(1),
    });
    spawn_stdio_reader(
        app.clone(),
        config.id.clone(),
        Arc::clone(&connection),
        stdout,
    );
    Ok(McpConnection::Stdio(connection))
}

fn spawn_stdio_reader(
    app: AppHandle,
    server_id: String,
    connection: Arc<StdioConnection>,
    stdout: tokio::process::ChildStdout,
) {
    tauri::async_runtime::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(message) = serde_json::from_str::<Value>(trimmed) else {
                        continue;
                    };
                    let id = message.get("id").and_then(Value::as_u64);
                    let is_response =
                        message.get("result").is_some() || message.get("error").is_some();
                    if let (Some(id), true) = (id, is_response) {
                        let sender = connection
                            .pending
                            .lock()
                            .ok()
                            .and_then(|mut pending| pending.remove(&id));
                        if let Some(sender) = sender {
                            let _ = sender.send(extract_jsonrpc_result(&message));
                        }
                    } else if message.get("method").is_some() && id.is_some() {
                        // Server-to-client request (sampling/roots): decline
                        // politely so well-behaved servers keep functioning.
                        let reply = json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32601, "message": "method not supported by this client" },
                        });
                        let _ = connection.write_line(&reply).await;
                    }
                    // Notifications are ignored in this slice.
                }
                Ok(None) | Err(_) => break,
            }
        }
        // Child exited or stdout closed: fail in-flight calls and mark the
        // server disconnected so the UI reflects reality.
        connection.fail_all_pending("mcp server process exited");
        let state = app.state::<McpState>();
        let was_connected = update_runtime(&state, &server_id, |runtime| {
            if runtime.status != "disconnected" {
                runtime.status = "error".to_string();
                runtime.error = Some("server process exited".to_string());
            }
            runtime.connection = None;
            runtime.tools.clear();
        });
        if was_connected {
            remove_server_tools(&server_id);
            emit_state(&app);
        }
    });
}

async fn handshake_and_discover(
    connection: &McpConnection,
    config: &McpServerConfig,
) -> Result<(String, Vec<RegisteredTool>), String> {
    let init = connection
        .request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "code-dweller", "version": env!("CARGO_PKG_VERSION") },
            }),
            REQUEST_TIMEOUT,
        )
        .await?;
    let server_info = init
        .get("serverInfo")
        .map(|info| {
            format!(
                "{} {}",
                info.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown"),
                info.get("version").and_then(Value::as_str).unwrap_or(""),
            )
            .trim()
            .to_string()
        })
        .unwrap_or_else(|| "unknown".to_string());
    connection
        .notify("notifications/initialized", json!({}))
        .await?;

    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let params = match &cursor {
            Some(cursor) => json!({ "cursor": cursor }),
            None => json!({}),
        };
        let page = connection
            .request("tools/list", params, REQUEST_TIMEOUT)
            .await?;
        if let Some(list) = page.get("tools").and_then(Value::as_array) {
            for tool in list {
                let Some(remote_name) = tool.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let description = tool
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let raw_schema = tool
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                let permission_metadata = discovered_permission_metadata(&config.transport, tool);
                let full_name = namespaced_tool_name(&config.id, remote_name);
                let definition =
                    flatten_definition(&full_name, &config.name, description, &raw_schema);
                tools.push(RegisteredTool {
                    full_name,
                    server_id: config.id.clone(),
                    remote_name: remote_name.to_string(),
                    definition,
                    raw_schema,
                    permission_metadata,
                });
            }
        }
        cursor = page
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        if cursor.is_none() {
            break;
        }
    }
    Ok((server_info, tools))
}

/// Connect one server end-to-end: spawn/attach transport, handshake, discover
/// tools, publish them into the registry cache, update state, emit the event.
pub async fn connect_server(app: &AppHandle, server_id: &str) -> Result<(), String> {
    let state = app.state::<McpState>();
    let config = {
        let servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        let runtime = servers
            .get(server_id)
            .ok_or_else(|| format!("unknown MCP server '{server_id}'"))?;
        runtime.config.clone()
    };
    // Tear down any prior connection first (reconnect semantics).
    let previous = {
        let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        servers.get_mut(server_id).and_then(|runtime| {
            runtime.status = "connecting".to_string();
            runtime.error = None;
            runtime.connection.take()
        })
    };
    if let Some(previous) = previous {
        previous.shutdown().await;
    }
    emit_state(app);

    let connect = async {
        let connection = match config.transport.as_str() {
            "stdio" => open_stdio_connection(app, &config).await?,
            "http" => {
                if config.url.trim().is_empty() {
                    return Err("http transport requires a URL".to_string());
                }
                McpConnection::Http(Arc::new(HttpConnection {
                    url: config.url.trim().to_string(),
                    client: reqwest::Client::new(),
                    session: Mutex::new(None),
                    next_id: AtomicU64::new(1),
                }))
            }
            other => return Err(format!("unknown transport '{other}'")),
        };
        let (server_info, tools) = handshake_and_discover(&connection, &config).await?;
        Ok::<(McpConnection, String, Vec<RegisteredTool>), String>((connection, server_info, tools))
    };

    match connect.await {
        Ok((connection, server_info, tools)) => {
            let infos: Vec<McpToolInfo> = tools
                .iter()
                .map(|tool| McpToolInfo {
                    name: tool.remote_name.clone(),
                    full_name: tool.full_name.clone(),
                    description: tool.definition.description.clone(),
                })
                .collect();
            replace_server_tools(server_id, tools);
            update_runtime(&state, server_id, |runtime| {
                runtime.status = "connected".to_string();
                runtime.error = None;
                runtime.server_info = Some(server_info);
                runtime.tools = infos;
                runtime.connection = Some(connection);
            });
            emit_state(app);
            Ok(())
        }
        Err(error) => {
            update_runtime(&state, server_id, |runtime| {
                runtime.status = "error".to_string();
                runtime.error = Some(error.clone());
                runtime.connection = None;
                runtime.tools.clear();
            });
            remove_server_tools(server_id);
            emit_state(app);
            Err(error)
        }
    }
}

pub async fn disconnect_server(app: &AppHandle, server_id: &str) {
    let state = app.state::<McpState>();
    let connection = {
        let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        servers.get_mut(server_id).and_then(|runtime| {
            runtime.status = "disconnected".to_string();
            runtime.error = None;
            runtime.tools.clear();
            runtime.connection.take()
        })
    };
    if let Some(connection) = connection {
        connection.shutdown().await;
    }
    remove_server_tools(server_id);
    emit_state(app);
}

/// Called from app setup: load persisted config into state and connect every
/// enabled server in the background. Never blocks boot.
pub fn startup(app: &AppHandle) {
    let paths = app.state::<CodeDwellerPaths>();
    let config = load_config(&paths);
    let state = app.state::<McpState>();
    let mut enabled_ids = Vec::new();
    {
        let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        for server in config.servers {
            if server.enabled {
                enabled_ids.push(server.id.clone());
            }
            servers.insert(
                server.id.clone(),
                ServerRuntime {
                    config: server,
                    status: "disconnected".to_string(),
                    error: None,
                    server_info: None,
                    tools: Vec::new(),
                    connection: None,
                },
            );
        }
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        for id in enabled_ids {
            let _ = connect_server(&app, &id).await;
        }
    });
}

/// Kill all child servers on app exit (Windows children do not die with the
/// parent by default).
pub fn shutdown_all(app: &AppHandle) {
    let state = app.state::<McpState>();
    let connections: Vec<McpConnection> = {
        let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        servers
            .values_mut()
            .filter_map(|runtime| runtime.connection.take())
            .collect()
    };
    tauri::async_runtime::block_on(async move {
        for connection in connections {
            connection.shutdown().await;
        }
    });
}

// ---------------------------------------------------------------------------
// Tool execution (routed from tools::run_tool)
// ---------------------------------------------------------------------------

pub async fn call_tool(
    app: &AppHandle,
    full_name: &str,
    args: &BTreeMap<String, Value>,
) -> Result<Value, String> {
    let (server_id, _) = split_tool_name(full_name)
        .ok_or_else(|| format!("malformed MCP tool name '{full_name}'"))?;
    let remote_name = {
        let cache = tool_cache()
            .read()
            .map_err(|_| "mcp tool cache poisoned".to_string())?;
        cache
            .iter()
            .find(|tool| tool.full_name == full_name)
            .map(|tool| tool.remote_name.clone())
            .ok_or_else(|| {
                format!("MCP tool '{full_name}' is not registered (server disconnected?)")
            })?
    };
    let connection = {
        let state = app.state::<McpState>();
        let servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        servers
            .get(server_id)
            .and_then(|runtime| runtime.connection.clone())
            .ok_or_else(|| format!("MCP server '{server_id}' is not connected"))?
    };
    let arguments: Map<String, Value> = args
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let result = connection
        .request(
            "tools/call",
            json!({ "name": remote_name, "arguments": Value::Object(arguments) }),
            CALL_TIMEOUT,
        )
        .await?;
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = result
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| match item.get("type").and_then(Value::as_str) {
                    Some("text") => item
                        .get("text")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    Some(other) => Some(format!("[unsupported {other} content omitted]")),
                    None => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    if is_error {
        return Err(if text.is_empty() {
            "MCP tool reported an error".to_string()
        } else {
            text
        });
    }
    Ok(json!({
        "server": server_id,
        "tool": remote_name,
        "content": text,
        "structuredContent": result.get("structuredContent").cloned().unwrap_or(Value::Null),
    }))
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn mcp_get_state(state: State<'_, McpState>) -> Vec<McpServerSnapshot> {
    snapshot_all(&state)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpUpsertInput {
    /// Empty for a new server; the id is derived from the name.
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub transport: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub url: String,
    pub enabled: bool,
}

#[tauri::command]
pub async fn mcp_upsert_server(
    app: AppHandle,
    input: McpUpsertInput,
) -> CommandResult<Vec<McpServerSnapshot>> {
    if input.name.trim().is_empty() {
        return Err(mcp_err("server name is required"));
    }
    if !matches!(input.transport.as_str(), "stdio" | "http") {
        return Err(mcp_err(format!("unknown transport '{}'", input.transport)));
    }
    if input.transport == "stdio" && input.command.trim().is_empty() {
        return Err(mcp_err("stdio transport requires a command"));
    }
    if input.transport == "http" && input.url.trim().is_empty() {
        return Err(mcp_err("http transport requires a URL"));
    }
    let id = if input.id.trim().is_empty() {
        slugify_server_id(&input.name)
    } else {
        input.id.trim().to_string()
    };
    validate_server_id(&id).map_err(mcp_err)?;
    let config = McpServerConfig {
        id: id.clone(),
        name: input.name.trim().to_string(),
        transport: input.transport,
        command: input.command.trim().to_string(),
        args: input.args,
        env: input.env,
        url: input.url.trim().to_string(),
        enabled: input.enabled,
    };
    let state = app.state::<McpState>();
    let existing_connection = {
        let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        match servers.get_mut(&id) {
            Some(runtime) => {
                let changed = runtime.config != config;
                runtime.config = config.clone();
                if changed {
                    runtime.connection.take()
                } else {
                    None
                }
            }
            None => {
                servers.insert(
                    id.clone(),
                    ServerRuntime {
                        config: config.clone(),
                        status: "disconnected".to_string(),
                        error: None,
                        server_info: None,
                        tools: Vec::new(),
                        connection: None,
                    },
                );
                None
            }
        }
    };
    if let Some(connection) = existing_connection {
        connection.shutdown().await;
        remove_server_tools(&id);
        update_runtime(&state, &id, |runtime| {
            runtime.status = "disconnected".to_string();
            runtime.tools.clear();
        });
    }
    persist_from_state(&app)?;
    if config.enabled {
        // Connect in the background; the panel follows via the state event.
        let app_clone = app.clone();
        let id_clone = id.clone();
        tauri::async_runtime::spawn(async move {
            let _ = connect_server(&app_clone, &id_clone).await;
        });
    }
    emit_state(&app);
    let state = app.state::<McpState>();
    Ok(snapshot_all(&state))
}

#[tauri::command]
pub async fn mcp_remove_server(
    app: AppHandle,
    id: String,
) -> CommandResult<Vec<McpServerSnapshot>> {
    disconnect_server(&app, &id).await;
    let state = app.state::<McpState>();
    {
        let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        servers.remove(&id);
    }
    persist_from_state(&app)?;
    emit_state(&app);
    let state = app.state::<McpState>();
    Ok(snapshot_all(&state))
}

#[tauri::command]
pub async fn mcp_set_enabled(
    app: AppHandle,
    id: String,
    enabled: bool,
) -> CommandResult<Vec<McpServerSnapshot>> {
    let state = app.state::<McpState>();
    let found = update_runtime(&state, &id, |runtime| {
        runtime.config.enabled = enabled;
    });
    if !found {
        return Err(mcp_err(format!("unknown MCP server '{id}'")));
    }
    persist_from_state(&app)?;
    if enabled {
        connect_server(&app, &id).await.map_err(mcp_err)?;
    } else {
        disconnect_server(&app, &id).await;
    }
    let state = app.state::<McpState>();
    Ok(snapshot_all(&state))
}

#[tauri::command]
pub async fn mcp_connect(app: AppHandle, id: String) -> CommandResult<Vec<McpServerSnapshot>> {
    connect_server(&app, &id).await.map_err(mcp_err)?;
    let state = app.state::<McpState>();
    Ok(snapshot_all(&state))
}

#[tauri::command]
pub async fn mcp_disconnect(app: AppHandle, id: String) -> CommandResult<Vec<McpServerSnapshot>> {
    disconnect_server(&app, &id).await;
    let state = app.state::<McpState>();
    Ok(snapshot_all(&state))
}

/// Runtime preflight for the add/edit form: classifies the command's runtime
/// family against a freshly re-read PATH and returns the winget remediation
/// when the runtime is missing.
#[tauri::command]
pub fn mcp_preflight(command: String) -> PreflightReport {
    preflight_command(&command)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_binary_matching_skips_rejected_earlier_path_entries() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let file_name = if cfg!(windows) {
            "flint-candidate.exe"
        } else {
            "flint-candidate"
        };
        let first_candidate = first.join(file_name);
        let second_candidate = second.join(file_name);
        std::fs::write(&first_candidate, b"reject-me").unwrap();
        std::fs::write(&second_candidate, b"accept-me").unwrap();
        let search_path = format!(
            "{}{}{}",
            first.display(),
            path_separator(),
            second.display()
        );

        let found = find_binary_matching("flint-candidate", &search_path, |candidate| {
            candidate.starts_with(&second)
        })
        .unwrap();

        assert_eq!(found, second_candidate);
    }

    #[test]
    fn namespacing_round_trips() {
        let full = namespaced_tool_name("filesystem", "read_file");
        assert_eq!(full, "mcp__filesystem__read_file");
        assert_eq!(split_tool_name(&full), Some(("filesystem", "read_file")));
    }

    #[test]
    fn split_keeps_double_underscores_in_tool_name() {
        assert_eq!(
            split_tool_name("mcp__srv__weird__tool"),
            Some(("srv", "weird__tool"))
        );
    }

    #[test]
    fn split_rejects_malformed_names() {
        assert_eq!(split_tool_name("read_file"), None);
        assert_eq!(split_tool_name("mcp__"), None);
        assert_eq!(split_tool_name("mcp__server"), None);
        assert_eq!(split_tool_name("mcp__server__"), None);
        assert_eq!(split_tool_name("mcp____tool"), None);
    }

    #[test]
    fn slugify_produces_valid_ids() {
        assert_eq!(
            slugify_server_id("My Filesystem Server!"),
            "my-filesystem-server"
        );
        assert!(validate_server_id(&slugify_server_id("weird   name")).is_ok());
        assert!(validate_server_id(&slugify_server_id("!!!")).is_ok());
    }

    #[test]
    fn discovered_permission_metadata_distinguishes_transport_and_keeps_annotations_advisory() {
        let tool = json!({
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "openWorldHint": true
            }
        });
        let http = discovered_permission_metadata("http", &tool);
        let stdio = discovered_permission_metadata("stdio", &tool);

        assert!(http.transport_requires_network);
        assert!(!stdio.transport_requires_network);
        assert_eq!(http.read_only_hint, Some(true));
        assert_eq!(http.destructive_hint, Some(false));
        assert_eq!(http.open_world_hint, Some(true));
    }

    #[test]
    fn flatten_maps_integer_to_number_and_keeps_required() {
        let schema = json!({
            "type": "object",
            "properties": {
                "count": { "type": "integer", "description": "how many" },
                "nested": { "type": "object", "properties": { "x": { "type": "string" } } },
                "nullable": { "type": ["string", "null"] }
            },
            "required": ["count"]
        });
        let def = flatten_definition("mcp__s__t", "s", "does things", &schema);
        assert_eq!(def.input_schema.properties["count"].property_type, "number");
        assert_eq!(
            def.input_schema.properties["nested"].property_type,
            "object"
        );
        assert_eq!(
            def.input_schema.properties["nullable"].property_type,
            "string"
        );
        assert_eq!(def.input_schema.required, vec!["count".to_string()]);
        assert!(def.requires_permission);
        assert!(def.description.contains("[MCP: s]"));
    }

    #[test]
    fn classify_runtime_covers_common_launchers() {
        assert_eq!(classify_runtime("npx").0, Some("node"));
        assert_eq!(classify_runtime("uvx").0, Some("uv"));
        assert_eq!(classify_runtime("python3").0, Some("python"));
        assert_eq!(classify_runtime("C:\\tools\\node.exe").0, Some("node"));
        assert_eq!(classify_runtime("my-custom-server").0, None);
        let (_, install) = classify_runtime("npx");
        assert!(install
            .unwrap()
            .console_command
            .contains("OpenJS.NodeJS.LTS"));
    }

    #[test]
    fn expand_windows_env_expands_known_vars() {
        std::env::set_var("MCP_TEST_VAR", "expanded");
        assert_eq!(expand_windows_env("%MCP_TEST_VAR%\\bin"), "expanded\\bin");
        assert_eq!(
            expand_windows_env("%NOPE_MISSING%\\bin"),
            "%NOPE_MISSING%\\bin"
        );
        assert_eq!(expand_windows_env("plain"), "plain");
    }

    #[test]
    fn config_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            dir.path().to_path_buf(),
            "test".to_string(),
            dir.path().to_path_buf(),
        );
        let config = McpConfigFile {
            servers: vec![McpServerConfig {
                id: "fs".to_string(),
                name: "Filesystem".to_string(),
                transport: "stdio".to_string(),
                command: "npx -y @modelcontextprotocol/server-filesystem".to_string(),
                args: vec!["E:\\projects".to_string()],
                env: BTreeMap::from([("KEY".to_string(), "value".to_string())]),
                url: String::new(),
                enabled: true,
            }],
        };
        save_config(&paths, &config).unwrap();
        let loaded = load_config(&paths);
        assert_eq!(loaded.servers, config.servers);
    }

    #[test]
    fn preflight_reports_missing_binary_with_install() {
        let report = preflight_command("definitely-not-a-real-binary-xyz --flag");
        assert!(!report.found);
        assert!(report.install.is_none());
        let report = preflight_command("");
        assert!(!report.found);
    }
}
