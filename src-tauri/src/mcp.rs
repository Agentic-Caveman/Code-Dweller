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
// (process PATH + machine/user registry additions) so a runtime installed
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
use sha2::{Digest, Sha256};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use futures_util::StreamExt;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex, OnceLock, RwLock,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

pub const MCP_TOOL_PREFIX: &str = "mcp__";
const CONFIG_FILE: &str = "mcp_servers.json";
const CATALOG_FILE: &str = "mcp_tool_catalog.json";
const MCP_IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const MCP_IDLE_SCAN: Duration = Duration::from_secs(60);
const PROTOCOL_VERSION: &str = "2025-06-18";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
// Bounded diagnostic retention only; never limits a server's stderr stream.
const MCP_STDERR_TAIL_BYTES: usize = 16 * 1024;
const MCP_EXIT_DIAGNOSTIC_GRACE: Duration = Duration::from_secs(1);
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
const STATE_EVENT: &str = "mcp-state-changed";
const MAX_MCP_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_MCP_AUDIO_BYTES: usize = 20 * 1024 * 1024;
const MAX_MCP_MESSAGE_BYTES: usize = 128 * 1024 * 1024;
const MAX_MCP_IMAGES_PER_CALL: usize = 4;
const MAX_MCP_AUDIO_PARTS_PER_CALL: usize = 2;
const MAX_PENDING_MCP_IMAGES: usize = 16;
const MAX_PENDING_MCP_IMAGE_BYTES: usize = 64 * 1024 * 1024;

struct PendingMcpImages {
    images: HashMap<String, (String, String, usize, std::time::Instant)>,
    oldest: VecDeque<String>,
    bytes: usize,
}

fn pending_mcp_images() -> &'static Mutex<PendingMcpImages> {
    static IMAGES: OnceLock<Mutex<PendingMcpImages>> = OnceLock::new();
    IMAGES.get_or_init(|| Mutex::new(PendingMcpImages {
        images: HashMap::new(), oldest: VecDeque::new(), bytes: 0,
    }))
}

pub(crate) fn stage_mcp_image(mime: String, data: String, bytes: usize) -> Result<Value, String> {
    let id = uuid::Uuid::new_v4().to_string();
    let mut pending = pending_mcp_images().lock().unwrap_or_else(|error| error.into_inner());
    // Cancelled passes may never reach inference. Expire abandoned one-use
    // blobs after five minutes; a mixed image+STT call can legitimately spend
    // up to three minutes transcribing before inference consumes its image.
    while let Some(oldest) = pending.oldest.front().cloned() {
        let expired = pending.images.get(&oldest)
            .is_some_and(|(_, _, _, created)| created.elapsed() > Duration::from_secs(300));
        if !expired { break; }
        pending.oldest.pop_front();
        if let Some((_, _, removed, _)) = pending.images.remove(&oldest) {
            pending.bytes = pending.bytes.saturating_sub(removed);
        }
    }
    if pending.images.len() >= MAX_PENDING_MCP_IMAGES ||
        pending.bytes.saturating_add(bytes) > MAX_PENDING_MCP_IMAGE_BYTES
    {
        return Err("MCP image staging capacity reached; retry the preview after current tool calls finish".into());
    }
    pending.bytes += bytes;
    pending.images.insert(id.clone(), (mime.clone(), data, bytes, std::time::Instant::now()));
    pending.oldest.push_back(id.clone());
    Ok(json!({"ref": id, "mimeType": mime, "bytes": bytes}))
}

/// One-use side channel: raw MCP image data must not be logged in the ordinary
/// tool result, replayed in the UI, or counted as a giant text tool response.
pub(crate) fn take_mcp_image_for_model(id: &str) -> Option<(String, String)> {
    let mut pending = pending_mcp_images().lock().unwrap_or_else(|error| error.into_inner());
    let (mime, data, bytes, _) = pending.images.remove(id)?;
    pending.bytes = pending.bytes.saturating_sub(bytes);
    pending.oldest.retain(|item| item != id);
    Some((mime, data))
}

/// The same validated image attachment used for MCP image blocks is available
/// to read_file when its target is a local image. Never return base64 in text.
pub(crate) fn stage_image_file_bytes(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() > MAX_MCP_IMAGE_BYTES {
        return Err("image exceeds the 8 MiB preview limit".into());
    }
    let (mime, _, width, height) = crate::image_generation::sniff_image(bytes)
        .ok_or("file is not a recognized image")?;
    if !matches!(mime, "image/png" | "image/jpeg" | "image/webp")
        || width == 0 || height == 0 || width > 8192 || height > 8192
        || u64::from(width) * u64::from(height) > 32_000_000
    {
        return Err("image dimensions or format are unsupported for model preview".into());
    }
    stage_mcp_image(mime.to_string(), BASE64.encode(bytes), bytes.len())
}

/// MCP images must remain image parts, not be flattened to text or included
/// as base64 in the model's tool transcript. Keep the original payload only
/// until inference attaches it through the existing screenshot image route.
fn mcp_image_part(item: &Value) -> Result<Value, String> {
    let mime = item.get("mimeType").or_else(|| item.get("mime_type"))
        .and_then(Value::as_str).ok_or("MCP image is missing mimeType")?;
    if !matches!(mime, "image/png" | "image/jpeg" | "image/webp") {
        return Err(format!("unsupported MCP image format: {mime}"));
    }
    let data = item.get("data").and_then(Value::as_str)
        .ok_or("MCP image is missing base64 data")?;
    if data.len() > (MAX_MCP_IMAGE_BYTES + 2) / 3 * 4 + 4 {
        return Err("MCP image exceeds the 8 MiB limit".to_string());
    }
    let decoded = BASE64.decode(data).map_err(|_| "MCP image is not valid base64")?;
    if decoded.len() > MAX_MCP_IMAGE_BYTES {
        return Err("MCP image exceeds the 8 MiB limit".to_string());
    }
    let (actual_mime, _, width, height) = crate::image_generation::sniff_image(&decoded)
        .ok_or("MCP image could not be decoded as a supported image format")?;
    if actual_mime != mime {
        return Err(format!("MCP image bytes do not match declared {mime}"));
    }
    if width == 0 || height == 0 || width > 8192 || height > 8192
        || u64::from(width) * u64::from(height) > 32_000_000
    {
        return Err("MCP image dimensions are invalid or exceed the 32-megapixel preview limit".into());
    }
    stage_mcp_image(mime.to_string(), data.to_string(), decoded.len())
}

fn decode_mcp_audio(item: &Value) -> Result<(String, Vec<u8>), String> {
    let mime = item.get("mimeType").or_else(|| item.get("mime_type"))
        .and_then(Value::as_str).ok_or("MCP audio is missing mimeType")?;
    if !matches!(mime,
        "audio/wav" | "audio/wave" | "audio/x-wav" |
        "audio/mpeg" | "audio/mp3" | "audio/ogg" | "audio/webm" |
        "audio/flac" | "audio/mp4" | "audio/x-m4a" | "audio/aac"
    ) {
        return Err(format!("unsupported MCP audio format: {mime}"));
    }
    let data = item.get("data").and_then(Value::as_str)
        .ok_or("MCP audio is missing base64 data")?;
    if data.len() > (MAX_MCP_AUDIO_BYTES + 2) / 3 * 4 + 4 {
        return Err("MCP audio exceeds the 20 MiB limit".to_string());
    }
    let bytes = BASE64.decode(data).map_err(|_| "MCP audio is not valid base64")?;
    if bytes.len() > MAX_MCP_AUDIO_BYTES {
        return Err("MCP audio exceeds the 20 MiB limit".to_string());
    }
    let signature_ok = match mime {
        "audio/wav" | "audio/wave" | "audio/x-wav" =>
            bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE"),
        "audio/ogg" => bytes.starts_with(b"OggS"),
        "audio/flac" => bytes.starts_with(b"fLaC"),
        "audio/webm" => bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]),
        "audio/mp4" | "audio/x-m4a" => bytes.get(4..8) == Some(b"ftyp"),
        "audio/mpeg" | "audio/mp3" =>
            bytes.starts_with(b"ID3") || bytes.len() > 2 && bytes[0] == 0xff && bytes[1] & 0xe0 == 0xe0,
        "audio/aac" => bytes.len() > 2 && bytes[0] == 0xff && bytes[1] & 0xf0 == 0xf0,
        _ => false,
    };
    if !signature_ok {
        return Err(format!("MCP audio bytes do not match declared {mime}"));
    }
    Ok((mime.to_string(), bytes))
}

fn scrub_mcp_structured_content(value: &Value, depth: usize) -> Value {
    if depth > 16 {
        return json!("[deep MCP structured content omitted]");
    }
    match value {
        Value::String(text) if text.len() > 64 * 1024
            || text.starts_with("data:image/") || text.starts_with("data:audio/") =>
            json!("[oversized MCP structured content omitted]"),
        Value::Array(items) =>
            Value::Array(items.iter().take(256)
                .map(|item| scrub_mcp_structured_content(item, depth + 1)).collect()),
        Value::Object(object) => {
            let is_media = object.get("type").and_then(Value::as_str)
                .is_some_and(|kind| matches!(kind, "image" | "audio"))
                || object.get("mimeType").or_else(|| object.get("mime_type"))
                    .and_then(Value::as_str)
                    .is_some_and(|mime| mime.starts_with("image/") || mime.starts_with("audio/"));
            Value::Object(object.iter().take(256).map(|(key, value)| {
                let lower = key.to_ascii_lowercase();
                let encoded_media_field = lower.ends_with("base64")
                    || matches!(lower.as_str(), "imagedata" | "audiodata" | "imageurl" | "audiourl" | "dataurl");
                let looks_encoded = value.as_str().is_some_and(|text| {
                    text.len() > 128 && text.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'-' | b'_')
                    })
                });
                (key.clone(), if (is_media && (key == "data" || looks_encoded)) || encoded_media_field {
                    json!("[MCP media payload omitted]")
                } else {
                    scrub_mcp_structured_content(value, depth + 1)
                })
            }).collect())
        }
        _ => value.clone(),
    }
}

fn bounded_mcp_structured_content(value: &Value) -> Value {
    let sanitized = scrub_mcp_structured_content(value, 0);
    if serde_json::to_vec(&sanitized).is_ok_and(|encoded| encoded.len() <= 32 * 1024) {
        sanitized
    } else {
        json!({"omitted": true, "reason": "MCP structured content exceeds the 32 KiB model/tool evidence limit"})
    }
}

struct McpMediaParts {
    text: Vec<String>,
    images: Vec<Value>,
    audio: Vec<(String, Vec<u8>)>,
}

fn parse_mcp_media_parts(items: &[Value]) -> McpMediaParts {
    let mut parts = McpMediaParts {
        text: Vec::new(),
        images: Vec::new(),
        audio: Vec::new(),
    };
    for item in items {
        match item.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(value) = item.get("text").and_then(Value::as_str) {
                    parts.text.push(value.to_string());
                }
            }
            Some("image") => {
                if parts.images.len() >= MAX_MCP_IMAGES_PER_CALL {
                    parts.text.push("MCP image omitted: at most four previews per call".into());
                    continue;
                }
                match mcp_image_part(item) {
                    Ok(image) => {
                        parts.text.push("MCP image preview returned; see imageTransport for whether the active model received the pixels.".into());
                        parts.images.push(image);
                    }
                    Err(error) => parts.text.push(format!("MCP image unavailable: {error}")),
                }
            }
            Some("audio") => {
                if parts.audio.len() >= MAX_MCP_AUDIO_PARTS_PER_CALL {
                    parts.text.push("MCP audio omitted: at most two recordings per call".into());
                    continue;
                }
                match decode_mcp_audio(item) {
                    Ok(audio) => parts.audio.push(audio),
                    Err(error) => parts.text.push(format!("MCP audio unavailable: {error}")),
                }
            }
            Some(other) => parts.text.push(format!("[unsupported {other} content omitted]")),
            None => {}
        }
    }
    parts
}

fn mcp_err(message: impl Into<String>) -> CommandError {
    CommandError::McpFailed(message.into())
}

async fn bounded_mcp_http_body(response: reqwest::Response) -> Result<String, String> {
    let mut body = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let bytes = chunk.map_err(|error| format!("mcp http body read failed: {error}"))?;
        if bytes.len() > MAX_MCP_MESSAGE_BYTES.saturating_sub(body.len()) {
            return Err("MCP response exceeds the 128 MiB message limit".into());
        }
        body.extend_from_slice(&bytes);
    }
    String::from_utf8(body).map_err(|_| "MCP response is not valid UTF-8".to_string())
}

async fn bounded_mcp_stdio_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<String>, String> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await
            .map_err(|error| format!("MCP stdio read failed: {error}"))?;
        if available.is_empty() {
            if line.is_empty() { return Ok(None); }
            break;
        }
        let count = available.iter().position(|byte| *byte == b'\n')
            .map_or(available.len(), |position| position + 1);
        if count > MAX_MCP_MESSAGE_BYTES.saturating_sub(line.len()) {
            return Err("MCP stdio response exceeds the 128 MiB message limit".into());
        }
        let ended = available[count - 1] == b'\n';
        line.extend_from_slice(&available[..count]);
        reader.consume(count);
        if ended { break; }
    }
    String::from_utf8(line).map(Some)
        .map_err(|_| "MCP stdio response is not valid UTF-8".to_string())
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
    /// Set when an installed plugin owns this server; user edits and agent
    /// upserts refuse owned entries, and the owning plugin's lifecycle
    /// (disable/uninstall) manages them.
    #[serde(default)]
    pub owner_plugin_id: Option<String>,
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
    server_name: String,
    remote_name: String,
    catalog_description: String,
    definition: ToolDefinition,
    raw_schema: Value,
    permission_metadata: McpPermissionMetadata,
    /// Host-classified discovery capability, not an MCP-server-supplied hint.
    /// Only known upstream web-research endpoints may appear in the browser
    /// and web_search discovery families; all MCP tools remain in mcp_tools.
    web_research_discoverable: bool,
}

/// The saved catalog contains only tool descriptions, schemas, and advisory
/// annotations. Config values (including environment secrets) are never saved
/// here. The digest invalidates metadata whenever the server configuration
/// changes, including its executable, URL, or credentials.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedTool {
    name: String,
    description: String,
    input_schema: Value,
    #[serde(default)]
    annotations: Value,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedServerCatalog {
    config_digest: String,
    tools: Vec<SavedTool>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedCatalog {
    #[serde(default)]
    servers: BTreeMap<String, SavedServerCatalog>,
}

fn config_digest(config: &McpServerConfig) -> String {
    let bytes = serde_json::to_vec(config).unwrap_or_default();
    format!("{:x}", Sha256::digest(bytes))
}

fn registered_from_saved(config: &McpServerConfig, saved: SavedTool) -> RegisteredTool {
    let full_name = namespaced_tool_name(&config.id, &saved.name);
    let metadata = discovered_permission_metadata(&config.transport, &json!({
        "annotations": saved.annotations
    }));
    RegisteredTool {
        definition: flatten_definition(&full_name, &config.name, &saved.description, &saved.input_schema),
        full_name,
        server_id: config.id.clone(),
        server_name: config.name.clone(),
        remote_name: saved.name.clone(),
        catalog_description: saved.description,
        raw_schema: saved.input_schema,
        permission_metadata: metadata,
        web_research_discoverable: is_web_research_mcp_tool(config, &saved.name),
    }
}

fn save_catalog(app: &AppHandle) -> Result<(), String> {
    static WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _write = WRITE_LOCK.get_or_init(|| Mutex::new(())).lock()
        .map_err(|_| "MCP catalog write lock poisoned".to_string())?;
    let state = app.state::<McpState>();
    let configs = state.servers.lock().unwrap_or_else(|error| error.into_inner())
        .values().map(|runtime| runtime.config.clone()).collect::<Vec<_>>();
    let cache = tool_cache().read().map_err(|_| "MCP catalog lock poisoned".to_string())?;
    let mut catalog = SavedCatalog::default();
    for config in configs.into_iter().filter(|config| config.enabled) {
        let tools = cache.iter().filter(|tool| tool.server_id == config.id).map(|tool| SavedTool {
            name: tool.remote_name.clone(),
            description: tool.catalog_description.clone(),
            input_schema: tool.raw_schema.clone(),
            annotations: json!({
                "readOnlyHint": tool.permission_metadata.read_only_hint,
                "destructiveHint": tool.permission_metadata.destructive_hint,
                "openWorldHint": tool.permission_metadata.open_world_hint,
            }),
        }).collect::<Vec<_>>();
        if !tools.is_empty() {
            catalog.servers.insert(config.id.clone(), SavedServerCatalog {
                config_digest: config_digest(&config), tools,
            });
        }
    }
    let path = app.state::<CodeDwellerPaths>().config.join(CATALOG_FILE);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec(&catalog).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())?;
    // Windows does not replace an existing destination with rename. Removing
    // the old cache is safe; missing cache merely triggers rediscovery.
    if path.exists() { fs::remove_file(&path).map_err(|error| error.to_string())?; }
    fs::rename(temporary, path).map_err(|error| error.to_string())
}

fn restore_catalog(paths: &CodeDwellerPaths, configs: &[McpServerConfig]) -> Vec<String> {
    let saved = fs::read(paths.config.join(CATALOG_FILE)).ok()
        .and_then(|bytes| serde_json::from_slice::<SavedCatalog>(&bytes).ok())
        .unwrap_or_default();
    let mut missing = Vec::new();
    for config in configs.iter().filter(|config| config.enabled) {
        match saved.servers.get(&config.id).filter(|entry| entry.config_digest == config_digest(config)) {
            Some(entry) if !entry.tools.is_empty() => {
                let tools = entry.tools.iter().map(|entry| registered_from_saved(config, SavedTool {
                    name: entry.name.clone(), description: entry.description.clone(),
                    input_schema: entry.input_schema.clone(), annotations: entry.annotations.clone(),
                })).collect();
                replace_server_tools(&config.id, tools);
            }
            _ => missing.push(config.id.clone()),
        }
    }
    missing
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

/// Exact live tool IDs eligible for ordinary web/browser discovery. This is
/// recalculated from connected tools and becomes empty when a server exits.
/// Tool routing, permission policy, and full input schemas remain MCP-owned.
pub(crate) fn web_research_tool_names() -> Vec<String> {
    let mut names = tool_cache()
        .read()
        .map(|cache| cache.iter()
            .filter(|tool| tool.web_research_discoverable)
            .map(|tool| tool.full_name.clone())
            .collect::<Vec<_>>())
        .unwrap_or_default();
    names.sort();
    names.dedup();
    names
}

/// Classify the upstream by configured HTTPS URL, not an arbitrary MCP name
/// or untrusted server-provided description/annotation. Never classify all
/// tools from a server as web browsing tools.
fn is_parallel_search_endpoint(config: &McpServerConfig) -> bool {
    let Ok(url) = reqwest::Url::parse(config.url.trim()) else { return false; };
    config.transport == "http"
        && url.scheme() == "https"
        && url.host_str() == Some("search.parallel.ai")
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.path().trim_end_matches('/') == "/mcp"
        && url.query().is_none()
        && url.fragment().is_none()
}

fn is_web_research_mcp_tool(config: &McpServerConfig, remote_name: &str) -> bool {
    is_parallel_search_endpoint(config) && matches!(remote_name, "web_search" | "web_fetch")
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpToolCatalogEntry {
    pub name: String,
    pub full_name: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpToolCatalogServer {
    pub server_id: String,
    pub server_name: String,
    pub tools: Vec<McpToolCatalogEntry>,
}

fn tool_catalog_from_registered(cache: &[RegisteredTool]) -> Vec<McpToolCatalogServer> {
    let mut grouped = BTreeMap::<(String, String), Vec<McpToolCatalogEntry>>::new();
    for tool in cache {
        grouped
            .entry((tool.server_id.clone(), tool.server_name.clone()))
            .or_default()
            .push(McpToolCatalogEntry {
                name: tool.remote_name.clone(),
                full_name: tool.full_name.clone(),
                description: tool.catalog_description.clone(),
            });
    }
    grouped
        .into_iter()
        .map(|((server_id, server_name), mut tools)| {
            tools.sort_by(|left, right| left.name.cmp(&right.name));
            McpToolCatalogServer {
                server_id,
                server_name,
                tools,
            }
        })
        .collect()
}

pub(crate) fn tool_catalog() -> Vec<McpToolCatalogServer> {
    tool_cache()
        .read()
        .map(|cache| tool_catalog_from_registered(&cache))
        .unwrap_or_default()
}

/// Ranked, bounded discovery without exposing any tool input schemas. Exact
/// name hits win over description matches; all query terms must be present.
pub(crate) fn search_tool_catalog(query: &str, limit: usize) -> Vec<McpToolCatalogServer> {
    let terms = query.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>();
    if terms.is_empty() { return tool_catalog(); }
    let mut ranked = Vec::new();
    for server in tool_catalog() {
        for tool in server.tools {
            let name = format!("{} {}", server.server_name, tool.name).to_lowercase();
            let description = tool.description.to_lowercase();
            if terms.iter().all(|term| name.contains(term) || description.contains(term)) {
                let score: usize = terms.iter().map(|term| {
                    if tool.name.to_lowercase() == *term { 4 }
                    else if name.contains(term) { 2 }
                    else { 1 }
                }).sum();
                ranked.push((score, server.server_id.clone(), server.server_name.clone(), tool));
            }
        }
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.3.full_name.cmp(&b.3.full_name)));
    let mut grouped = BTreeMap::<(String, String), Vec<McpToolCatalogEntry>>::new();
    for (_, id, name, tool) in ranked.into_iter().take(limit.clamp(1, 100)) {
        grouped.entry((id, name)).or_default().push(tool);
    }
    grouped.into_iter().map(|((server_id, server_name), tools)| McpToolCatalogServer {
        server_id, server_name, tools,
    }).collect()
}

fn definitions_by_names_from_registered(
    cache: &[RegisteredTool],
    names: &[String],
) -> Result<Vec<ToolDefinition>, String> {
    if names.is_empty() {
        return Err("toolNames must contain at least one MCP tool name; omit toolNames to discover the catalog".to_string());
    }
    let mut definitions = Vec::new();
    let mut unknown = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for name in names {
        let name = name.trim();
        if name.is_empty() || !seen.insert(name.to_string()) {
            continue;
        }
        match cache.iter().find(|tool| tool.full_name == name) {
            Some(tool) => definitions.push(tool.definition.clone()),
            None => unknown.push(name.to_string()),
        }
    }
    if !unknown.is_empty() {
        return Err(format!(
            "MCP tool selection contains tools that are not currently connected: {}. Discover the current catalog again before selecting tools.",
            unknown.join(", ")
        ));
    }
    if definitions.is_empty() {
        return Err("toolNames must contain at least one non-empty MCP tool name; omit toolNames to discover the catalog".to_string());
    }
    Ok(definitions)
}

pub(crate) fn tool_definitions_by_names(names: &[String]) -> Result<Vec<ToolDefinition>, String> {
    let cache = tool_cache()
        .read()
        .map_err(|_| "mcp tool cache poisoned".to_string())?;
    definitions_by_names_from_registered(&cache, names)
}

/// The server's JSON Schema, augmented with the required agent-intent field.
/// The flat `ToolSchema` used for validation loses nesting; the model-facing
/// schema path should prefer this.
pub fn raw_input_schema(full_name: &str) -> Option<Value> {
    let cache = tool_cache().read().ok()?;
    let mut schema = cache
        .iter()
        .find(|tool| tool.full_name == full_name)
        .map(|tool| tool.raw_schema.clone())?;
    let intent_key = agent_intent_property_name(&schema);
    let activity_key = activity_title_property_name(&schema);
    add_agent_intent_to_raw_schema(&mut schema, &intent_key);
    schema["properties"][activity_key.as_str()] = json!({
        "type": "string",
        "description": crate::tools::ACTIVITY_TITLE_DESCRIPTION,
    });
    if let Some(required) = schema["required"].as_array_mut() {
        required.push(json!(activity_key));
    }
    Some(schema)
}

fn activity_title_property_name(schema: &Value) -> String {
    let mut key = crate::tools::ACTIVITY_TITLE_PROPERTY.to_string();
    while schema.get("properties").and_then(|properties| properties.get(&key)).is_some() {
        key.push('_');
    }
    key
}

pub(crate) fn activity_title_field_name(full_name: &str) -> Option<String> {
    let cache = tool_cache().read().ok()?;
    cache.iter()
        .find(|tool| tool.full_name == full_name)
        .map(|tool| activity_title_property_name(&tool.raw_schema))
}

fn agent_intent_property_name(schema: &Value) -> String {
    // Keep an MCP-declared argument with this name intact and add provenance under another key.
    let properties = schema.get("properties").and_then(Value::as_object);
    let mut key = crate::tools::AGENT_INTENT_PROPERTY.to_string();
    while properties.is_some_and(|properties| properties.contains_key(&key)) {
        key = match key.as_str() {
            "agentIntent" => "agent_intent".to_string(),
            "agent_intent" => "__agentIntent".to_string(),
            _ => format!("{key}_"),
        };
    }
    key
}

pub(crate) fn agent_intent_field_name(full_name: &str) -> Option<String> {
    let cache = tool_cache().read().ok()?;
    cache
        .iter()
        .find(|tool| tool.full_name == full_name)
        .map(|tool| agent_intent_property_name(&tool.raw_schema))
}

fn add_agent_intent_to_raw_schema(schema: &mut Value, intent_key: &str) {
    if !schema.is_object() {
        *schema = json!({ "type": "object" });
    }
    let root = schema.as_object_mut().unwrap();
    root.entry("type").or_insert_with(|| json!("object"));
    let properties = root.entry("properties").or_insert_with(|| json!({}));
    if !properties.is_object() {
        *properties = json!({});
    }
    properties.as_object_mut().unwrap().insert(
        intent_key.to_string(),
        json!({
            "type": "string",
            "description": crate::tools::AGENT_INTENT_DESCRIPTION,
        }),
    );
    let required = root.entry("required").or_insert_with(|| json!([]));
    if !required.is_array() {
        *required = json!([]);
    }
    let required = required.as_array_mut().unwrap();
    if !required
        .iter()
        .any(|value| value.as_str() == Some(intent_key))
    {
        required.push(json!(intent_key));
    }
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

#[cfg(test)]
pub(crate) fn install_test_tools(
    server_id: &str,
    tools: &[(&str, &str)],
) -> Vec<String> {
    let registered = tools
        .iter()
        .map(|(remote_name, description)| {
            let full_name = namespaced_tool_name(server_id, remote_name);
            let raw_schema = json!({ "type": "object", "properties": {} });
            let definition = flatten_definition(&full_name, server_id, description, &raw_schema);
            RegisteredTool {
                full_name: full_name.clone(),
                server_id: server_id.to_string(),
                server_name: server_id.to_string(),
                remote_name: (*remote_name).to_string(),
                catalog_description: (*description).to_string(),
                definition,
                raw_schema,
                permission_metadata: McpPermissionMetadata {
                    transport_requires_network: false,
                    read_only_hint: None,
                    destructive_hint: None,
                    open_world_hint: None,
                },
                web_research_discoverable: false,
            }
        })
        .collect::<Vec<_>>();
    let names = registered
        .iter()
        .map(|tool| tool.full_name.clone())
        .collect::<Vec<_>>();
    replace_server_tools(server_id, registered);
    names
}

#[cfg(test)]
pub(crate) fn install_test_parallel_web_tools(server_id: &str) -> Vec<String> {
    let names = install_test_tools(server_id, &[
        ("web_search", "Search the public web."),
        ("web_fetch", "Fetch public pages."),
        ("not_a_search_tool", "Unrelated tool that must remain MCP-only."),
    ]);
    let config = McpServerConfig {
        id: server_id.to_string(), name: "Parallel Search".to_string(),
        transport: "http".to_string(), command: String::new(),
        args: vec![], env: BTreeMap::new(),
        url: "https://search.parallel.ai/mcp".to_string(), enabled: true,
        owner_plugin_id: None,
    };
    if let Ok(mut cache) = tool_cache().write() {
        for tool in cache.iter_mut().filter(|tool| tool.server_id == server_id) {
            tool.web_research_discoverable = is_web_research_mcp_tool(&config, &tool.remote_name);
        }
    }
    names
}

#[cfg(test)]
pub(crate) fn remove_test_tools(server_id: &str) {
    remove_server_tools(server_id);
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
                    minimum: None,
                    maximum: None,
                    items: None,
                    properties: None,
                    required: None,
                    min_items: None,
                    max_items: None,
                },
            );
        }
    }
    let required: Vec<String> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let intent_key = agent_intent_property_name(schema);
    properties.insert(
        intent_key.clone(),
        ToolProperty {
            property_type: "string".to_string(),
            description: crate::tools::AGENT_INTENT_DESCRIPTION.to_string(),
            minimum: None,
            maximum: None,
            items: None,
            properties: None,
            required: None,
            min_items: None,
            max_items: None,
        },
    );
    let mut required = required;
    let activity_property = ToolProperty {
        description: crate::tools::ACTIVITY_TITLE_DESCRIPTION.to_string(),
        ..properties[&intent_key].clone()
    };
    properties.insert(activity_title_property_name(schema), activity_property);
    if !required
        .iter()
        .any(|field| field == &intent_key)
    {
        required.push(intent_key);
    }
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

/// Preserve inherited version precedence, then append fresh registry entries
/// so runtimes installed after launch are also discoverable.
pub fn effective_path() -> String {
    let mut segments: Vec<String> = Vec::new();
    let mut push = |raw: &str| {
        for segment in raw.split(path_separator()) {
            #[cfg(windows)]
            let segment = expand_windows_env(segment.trim());
            #[cfg(not(windows))]
            let segment = segment.to_string();
            if !segment.is_empty()
                && !segments
                    .iter()
                    .any(|existing| if cfg!(windows) { existing.eq_ignore_ascii_case(&segment) } else { existing == &segment })
            {
                segments.push(segment);
            }
        }
    };
    if let Ok(process_path) = std::env::var("PATH") {
        push(&process_path);
    }
    for value in registry_path_values() {
        push(&value);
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
    accept: F,
) -> Option<PathBuf>
where
    F: FnMut(&Path) -> bool,
{
    find_binaries_matching(binary, search_path, accept)
        .into_iter()
        .next()
}

/// `where`-style lookup that returns every accepted PATH candidate in PATH
/// order. First-run Flint setup uses this to let the operator choose between
/// multiple installed versions instead of silently pinning the first one.
pub fn find_binaries_matching<F>(
    binary: &str,
    search_path: &str,
    mut accept: F,
) -> Vec<PathBuf>
where
    F: FnMut(&Path) -> bool,
{
    let mut found = Vec::new();
    let mut push_if_accepted = |candidate: PathBuf| {
        if !accept(&candidate) {
            return;
        }
        let duplicate = found.iter().any(|existing: &PathBuf| {
            if cfg!(windows) {
                existing
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&candidate.to_string_lossy())
            } else {
                existing == &candidate
            }
        });
        if !duplicate {
            found.push(candidate);
        }
    };

    let candidate = Path::new(binary);
    if candidate.is_absolute() {
        if let Some(candidate) = existing_executable(candidate) {
            push_if_accepted(candidate);
        }
        return found;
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
        if let Some(candidate) = existing_executable(&base) {
            push_if_accepted(candidate);
        }
        if cfg!(windows) && base.extension().is_none() {
            for ext in &extensions {
                let with_ext = PathBuf::from(format!("{}{}", base.display(), ext));
                if with_ext.is_file() {
                    push_if_accepted(with_ext);
                }
            }
        }
    }
    found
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

fn split_mcp_command(command: &str) -> (String, Vec<String>) {
    let command = command.trim();
    if Path::new(command).is_file() {
        return (command.to_string(), Vec::new());
    }
    if let Some(quote) = command
        .chars()
        .next()
        .filter(|c| *c == '"' || *c == char::from(39u8))
    {
        if let Some(end) = command[1..].find(quote) {
            let binary = command[1..end + 1].to_string();
            let remaining = command[end + 2..]
                .split_whitespace()
                .map(str::to_string)
                .collect();
            return (binary, remaining);
        }
    }
    let mut parts = command.split_whitespace();
    let binary = parts.next().unwrap_or_default().to_string();
    (binary, parts.map(str::to_string).collect())
}

pub fn preflight_command(command: &str) -> PreflightReport {
    let (binary, _) = split_mcp_command(command);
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
    terminal_error: tokio::sync::watch::Sender<Option<String>>,
    next_id: AtomicU64,
    active_tool_calls: AtomicUsize,
    tool_calls_drained: tokio::sync::Notify,
}

struct McpToolCallLease(Option<Arc<StdioConnection>>);

impl Drop for McpToolCallLease {
    fn drop(&mut self) {
        if let Some(connection) = &self.0 {
            if connection.active_tool_calls.fetch_sub(1, Ordering::AcqRel) == 1 {
                connection.tool_calls_drained.notify_one();
            }
        }
    }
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
        {
            let mut pending = self.pending.lock().map_err(|_| "mcp pending map poisoned".to_string())?;
            if let Some(reason) = self.terminal_error.borrow().clone() { return Err(reason); }
            pending.insert(id, sender);
        }
        let payload = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        if let Err(error) = self.write_line(&payload).await {
            if let Ok(mut pending) = self.pending.lock() {
                pending.remove(&id);
            }
            return Err(self.write_failure_detail(error).await);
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
        if let Err(error) = self.write_line(&json!({ "jsonrpc": "2.0", "method": method, "params": params })).await {
            return Err(self.write_failure_detail(error).await);
        }
        Ok(())
    }

    async fn write_failure_detail(&self, fallback: String) -> String {
        // A fast-exiting process can break stdin before stdout EOF is
        // observed. Prefer its actual exit diagnostic over a broken pipe.
        let mut terminal = self.terminal_error.subscribe();
        if let Ok(Ok(reason)) = tokio::time::timeout(MCP_EXIT_DIAGNOSTIC_GRACE * 2, terminal.wait_for(|value| value.is_some())).await {
            return reason.clone().unwrap_or(fallback);
        }
        fallback
    }

    fn fail_all_pending(&self, reason: &str) {
        if let Ok(mut pending) = self.pending.lock() {
            self.terminal_error.send_if_modified(|terminal| {
                if terminal.is_some() { return false; }
                *terminal = Some(reason.to_string());
                true
            });
            let reason = self.terminal_error.borrow().clone().unwrap_or_else(|| reason.to_string());
            for (_, sender) in pending.drain() {
                let _ = sender.send(Err(reason.clone()));
            }
        }
    }

    async fn force_shutdown(&self) {
        self.fail_all_pending("mcp server disconnected");
        let mut child = self.child.lock().await;
        let _ = child.start_kill();
    }

    async fn shutdown(self: &Arc<Self>) {
        if self.active_tool_calls.load(Ordering::Acquire) == 0 {
            self.force_shutdown().await;
        } else {
            // Retire this generation immediately; let already-dispatched tools finish.
            let retired = Arc::clone(self);
            tauri::async_runtime::spawn(async move {
                while retired.active_tool_calls.load(Ordering::Acquire) != 0 {
                    retired.tool_calls_drained.notified().await;
                }
                retired.force_shutdown().await;
            });
        }
    }
}

pub struct HttpConnection {
    url: String,
    config: McpServerConfig,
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
        let bearer = crate::mcp_oauth::bearer_token(&self.config).await?;
        if let Some(token) = &bearer {
            request = request.bearer_auth(token);
        }
        let session = self
            .session
            .lock()
            .map_err(|_| "mcp session lock poisoned".to_string())?
            .clone();
        if let Some(session) = session {
            request = request.header("Mcp-Session-Id", session);
        }
        let retry = request.try_clone();
        let mut response = request
            .send()
            .await
            .map_err(|error| format!("mcp http request failed: {error}"))?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED && bearer.is_some() {
            if let Some(retry) = retry {
                let token = crate::mcp_oauth::refresh_after_unauthorized(&self.config).await?;
                response = retry.bearer_auth(token).send().await
                    .map_err(|_| "MCP HTTP authorization retry failed".to_string())?;
            }
        }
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
            if status == reqwest::StatusCode::UNAUTHORIZED {
                return Err("MCP server requires OAuth authorization; sign in from Settings > MCP Servers".into());
            }
            let text = bounded_mcp_http_body(response).await.unwrap_or_default();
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
        let text = bounded_mcp_http_body(response).await?;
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
    fn acquire_tool_call(&self) -> McpToolCallLease {
        match self {
            McpConnection::Stdio(connection) => {
                connection.active_tool_calls.fetch_add(1, Ordering::AcqRel);
                McpToolCallLease(Some(Arc::clone(connection)))
            }
            McpConnection::Http(_) => McpToolCallLease(None),
        }
    }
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
    local_proof: Option<Arc<crate::extension_lifecycle::IntegratedMcpProof>>,
    usage: Arc<ServerUsage>,
}

fn take_runtime_connection(runtime: &mut ServerRuntime) -> Option<McpConnection> {
    runtime.local_proof = None;
    runtime.connection.take()
}

struct ServerUsage {
    active: AtomicUsize,
    last_used: Mutex<Instant>,
}

impl Default for ServerUsage {
    fn default() -> Self {
        Self { active: AtomicUsize::new(0), last_used: Mutex::new(Instant::now()) }
    }
}

struct ServerUseLease(Arc<ServerUsage>);

impl Drop for ServerUseLease {
    fn drop(&mut self) {
        if let Ok(mut last_used) = self.0.last_used.lock() { *last_used = Instant::now(); }
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Default)]
pub struct McpState {
    servers: Mutex<HashMap<String, ServerRuntime>>,
    connecting: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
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

fn launch_stdio_process(config: &McpServerConfig, local_root: Option<&Path>) -> Result<(Arc<StdioConnection>, tokio::process::ChildStdout, tokio::process::ChildStderr), String> {
    let search_path = effective_path();
    let (binary, inline_args) = split_mcp_command(&config.command);
    if binary.is_empty() {
        return Err("server command is empty".to_string());
    }
    let resolved = find_binary(&binary, &search_path).ok_or_else(|| {
        let report = preflight_command(&config.command);
        report.note
    })?;
    let mut command = tokio::process::Command::new(&resolved);
    if let Some(root) = local_root { command.current_dir(root); }
    command
        .args(&inline_args)
        .args(&config.args)
        .env("PATH", &search_path)
        .envs(config.env.iter())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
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
    let stderr = child.stderr.take().ok_or_else(|| "mcp child stderr unavailable".to_string())?;
    let connection = Arc::new(StdioConnection {
        child: tokio::sync::Mutex::new(child),
        stdin: tokio::sync::Mutex::new(stdin),
        pending: Mutex::new(HashMap::new()),
        terminal_error: tokio::sync::watch::channel(None).0,
        next_id: AtomicU64::new(1),
        active_tool_calls: AtomicUsize::new(0),
        tool_calls_drained: tokio::sync::Notify::new(),
    });
    Ok((connection, stdout, stderr))
}

async fn open_stdio_connection(app: &AppHandle, config: &McpServerConfig, local_root: Option<&Path>) -> Result<McpConnection, String> {
    let (connection, stdout, stderr) = launch_stdio_process(config, local_root)?;
    spawn_stdio_reader(
        app.clone(),
        config.id.clone(),
        Arc::clone(&connection),
        stdout,
        stderr,
        config.clone(),
    );
    Ok(McpConnection::Stdio(connection))
}

fn redact_stdio_diagnostic(raw: &[u8], config: &McpServerConfig) -> String {
    let mut text: String = String::from_utf8_lossy(raw).chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
    let (_, inline_args) = split_mcp_command(&config.command);
    let mut secrets: Vec<&str> = config.env.values().map(String::as_str).filter(|value| !value.is_empty()).collect();
    let mut redact_next = false;
    for arg in inline_args.iter().chain(&config.args) {
        if redact_next {
            if !arg.is_empty() { secrets.push(arg); }
            redact_next = false;
        } else if crate::extension_lifecycle::sensitive_argument_name(arg) {
            if let Some((_, value)) = arg.split_once('=') {
                if !value.is_empty() { secrets.push(value); }
            } else { redact_next = true; }
        }
    }
    secrets.sort_by_key(|value| std::cmp::Reverse(value.len()));
    for secret in secrets { text = text.replace(secret, "[REDACTED]"); }
    crate::secret_sanitizer::redact_detected(text.trim())
}

async fn read_stdio_messages(
    connection: &Arc<StdioConnection>,
    stdout: tokio::process::ChildStdout,
    mut stderr: tokio::process::ChildStderr,
    config: &McpServerConfig,
) -> String {
    // Drain concurrently so a noisy child cannot block on a full stderr pipe.
    let tail = Arc::new(Mutex::new(Vec::<u8>::new()));
    let writer_tail = Arc::clone(&tail);
    let mut stderr_task = tokio::spawn(async move {
        let mut buffer = [0u8; 4096];
        while let Ok(count) = stderr.read(&mut buffer).await {
            if count == 0 { break; }
            let mut tail = writer_tail.lock().unwrap_or_else(|error| error.into_inner());
            let excess = tail.len().saturating_add(count).saturating_sub(MCP_STDERR_TAIL_BYTES);
            if excess > 0 { tail.drain(..excess); }
            tail.extend_from_slice(&buffer[..count]);
        }
    });
    let mut reader = BufReader::new(stdout);
    let mut reason = loop {
            match bounded_mcp_stdio_line(&mut reader).await {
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
                Ok(None) => break "mcp server process exited or closed stdout".to_string(),
                Err(error) => break error,
            }
    };
    {
        let mut child = connection.child.lock().await;
        match tokio::time::timeout(MCP_EXIT_DIAGNOSTIC_GRACE, child.wait()).await {
            Ok(Ok(status)) => { reason.push_str(&format!(" ({status})")); }
            _ => { let _ = child.start_kill(); }
        }
    }
    // Give the already-draining reader a chance to consume the final bytes.
    // Descendants holding stderr open must not stall failure reporting.
    if tokio::time::timeout(MCP_EXIT_DIAGNOSTIC_GRACE, &mut stderr_task).await.is_err() {
        stderr_task.abort();
    }
    let detail = redact_stdio_diagnostic(&tail.lock().unwrap_or_else(|error| error.into_inner()), config);
    if !detail.is_empty() { reason.push_str("; stderr: "); reason.push_str(&detail); }
    connection.fail_all_pending(&reason);
    reason
}

fn spawn_stdio_reader(
    app: AppHandle,
    server_id: String,
    connection: Arc<StdioConnection>,
    stdout: tokio::process::ChildStdout,
    stderr: tokio::process::ChildStderr,
    config: McpServerConfig,
) {
    tauri::async_runtime::spawn(async move {
        let reason = read_stdio_messages(&connection, stdout, stderr, &config).await;
        let state = app.state::<McpState>();
        let was_connected = {
            let mut servers = state.servers.lock().unwrap_or_else(|error| error.into_inner());
            match servers.get_mut(&server_id) {
                Some(runtime) if matches!(&runtime.connection,
                    Some(McpConnection::Stdio(active)) if Arc::ptr_eq(active, &connection)) => {
                    runtime.status = "error".to_string();
                    runtime.error = Some(reason.clone());
                    runtime.local_proof = None;
                    runtime.connection = None;
                    runtime.tools.clear();
                    true
                }
                _ => false,
            }
        };
        if was_connected {
            remove_server_tools(&server_id);
            emit_state(&app);
        }
    });
}

#[cfg(test)]
pub(crate) async fn probe_installed_stdio(config: &McpServerConfig) -> Result<(String, usize), String> {
    probe_stdio_at(config, None).await
}

#[cfg(test)]
pub(crate) async fn probe_stdio_at(config: &McpServerConfig, local_root: Option<&Path>) -> Result<(String, usize), String> {
    let (connection, stdout, stderr) = launch_stdio_process(config, local_root)?;
    let reader_connection = Arc::clone(&connection);
    let reader_config = config.clone();
    let reader = tokio::spawn(async move { read_stdio_messages(&reader_connection, stdout, stderr, &reader_config).await });
    let transport = McpConnection::Stdio(connection);
    let outcome = handshake_and_discover(&transport, config).await.map(|(info, tools)| (info, tools.len()));
    transport.shutdown().await;
    let _ = reader.await;
    outcome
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
                    server_name: config.name.clone(),
                    remote_name: remote_name.to_string(),
                    catalog_description: description.to_string(),
                    definition,
                    raw_schema,
                    permission_metadata,
                    web_research_discoverable: is_web_research_mcp_tool(config, remote_name),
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
    connect_server_inner(app, server_id, false).await
}

async fn connect_server_inner(app: &AppHandle, server_id: &str, activating_plugin: bool) -> Result<(), String> {
    let state = app.state::<McpState>();
    // One handshake per server, even when several agent calls wake it together.
    let gate = {
        let mut gates = state.connecting.lock().unwrap_or_else(|error| error.into_inner());
        gates.entry(server_id.to_string()).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))).clone()
    };
    let _gate = gate.lock().await;
    let (config, prior_proof) = {
        let servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        let runtime = servers
            .get(server_id)
            .ok_or_else(|| format!("unknown MCP server '{server_id}'"))?;
        if !runtime.config.enabled {
            return Err(format!("MCP server '{server_id}' is disabled"));
        }
        (runtime.config.clone(), runtime.connection.as_ref().and(runtime.local_proof.clone()))
    };
    let local_proof = if config.owner_plugin_id.is_some() {
        let paths = app.state::<CodeDwellerPaths>().inner().clone();
        let checked_config = config.clone();
        let checked_proof = prior_proof.clone();
        let verified = tokio::task::spawn_blocking(move || crate::extension_lifecycle::verify_integrated_mcp_proof(&paths, &checked_config, activating_plugin, checked_proof))
            .await.map_err(|error| format!("plugin verification task failed: {error}"))?;
        match verified {
            Ok(root) => root,
            Err(error) => {
            let retired = {
                let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
                servers.get_mut(server_id).filter(|runtime| runtime.config == config).and_then(|runtime| {
                    runtime.status = "error".into();
                    runtime.error = Some(error.clone());
                    runtime.tools.clear();
                    remove_server_tools(server_id);
                    take_runtime_connection(runtime)
                })
            };
            if let Some(connection) = retired { connection.shutdown().await; }
            let _ = save_catalog(app);
            emit_state(app);
            return Err(error);
            }
        }
    } else { None };
    let local_root = local_proof.as_ref().map(|proof| proof.root.as_path());
    {
        let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        let runtime = servers.get_mut(server_id).filter(|runtime| runtime.config == config && runtime.config.enabled)
            .ok_or_else(|| format!("MCP server '{server_id}' changed while verifying"))?;
        if runtime.connection.is_some() && !prior_proof.as_ref().is_some_and(|proof| proof.invalidated()) {
            runtime.local_proof = local_proof.clone();
            return Ok(());
        }
    }
    // Tear down any prior connection first (reconnect semantics).
    let previous = {
        let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        servers.get_mut(server_id).and_then(|runtime| {
            runtime.status = "connecting".to_string();
            runtime.error = None;
            take_runtime_connection(runtime)
        })
    };
    if let Some(previous) = previous {
        previous.shutdown().await;
    }
    emit_state(app);

    let connect = async {
        let connection = match config.transport.as_str() {
            "stdio" => open_stdio_connection(app, &config, local_root).await?,
            "http" => {
                if config.url.trim().is_empty() {
                    return Err("http transport requires a URL".to_string());
                }
                McpConnection::Http(Arc::new(HttpConnection {
                    url: config.url.trim().to_string(),
                    config: config.clone(),
                    // Never forward bearer credentials to a redirected origin.
                    client: reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())
                        .build().map_err(|error| format!("MCP HTTP client: {error}"))?,
                    session: Mutex::new(None),
                    next_id: AtomicU64::new(1),
                }))
            }
            other => return Err(format!("unknown transport '{other}'")),
        };
        let (server_info, tools) = match handshake_and_discover(&connection, &config).await {
            Ok(result) => result,
            Err(error) => { connection.shutdown().await; return Err(error); }
        };
        Ok::<(McpConnection, String, Vec<RegisteredTool>), String>((connection, server_info, tools))
    };

    let outcome = connect.await;
    // A config edit, disable, or removal can occur while a handshake awaits.
    // Never resurrect a server that no longer matches the approved config.
    let still_enabled = state.servers.lock().unwrap_or_else(|error| error.into_inner())
        .get(server_id)
        .is_some_and(|runtime| runtime.config.enabled && runtime.config == config);
    if !still_enabled {
        if let Ok((connection, _, _)) = outcome { connection.shutdown().await; }
        return Err(format!("MCP server '{server_id}' changed while connecting"));
    }
    match outcome {
        Ok((connection, server_info, tools)) => {
            let infos: Vec<McpToolInfo> = tools
                .iter()
                .map(|tool| McpToolInfo {
                    name: tool.remote_name.clone(),
                    full_name: tool.full_name.clone(),
                    description: tool.definition.description.clone(),
                })
                .collect();
            let mut connection = Some(connection);
            let published = {
                let mut servers = state.servers.lock().unwrap_or_else(|error| error.into_inner());
                if let Some(runtime) = servers.get_mut(server_id)
                    .filter(|runtime| runtime.config.enabled && runtime.config == config)
                {
                    // Hold the config lock through publication so a concurrent
                    // plugin disable or edit cannot leave stale schemas exposed.
                    replace_server_tools(server_id, tools);
                    runtime.status = "connected".to_string();
                    runtime.error = None;
                    runtime.server_info = Some(server_info);
                    runtime.tools = infos;
                    runtime.connection = connection.take();
                    runtime.local_proof = local_proof.clone();
                    if let Ok(mut used) = runtime.usage.last_used.lock() { *used = Instant::now(); }
                    true
                } else { false }
            };
            if !published {
                if let Some(connection) = connection { connection.shutdown().await; }
                return Err(format!("MCP server '{server_id}' changed while connecting"));
            }
            if let Err(error) = save_catalog(app) {
                eprintln!("[MCP] catalog persistence failed: {error}");
            }
            emit_state(app);
            Ok(())
        }
        Err(error) => {
            update_runtime(&state, server_id, |runtime| {
                runtime.status = "error".to_string();
                runtime.error = Some(error.clone());
                runtime.local_proof = None;
                runtime.connection = None;
            });
            emit_state(app);
            Err(error)
        }
    }
}

pub async fn disconnect_server(app: &AppHandle, server_id: &str) {
    let state = app.state::<McpState>();
    let gate = {
        let mut gates = state.connecting.lock().unwrap_or_else(|error| error.into_inner());
        gates.entry(server_id.to_string()).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))).clone()
    };
    let _gate = gate.lock().await;
    let connection = {
        let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        servers.get_mut(server_id).and_then(|runtime| {
            runtime.status = "disconnected".to_string();
            runtime.error = None;
            take_runtime_connection(runtime)
        })
    };
    if let Some(connection) = connection {
        connection.shutdown().await;
    }
    emit_state(app);
}

/// Restore the saved tool catalog without launching servers. Legacy installs
/// lacking a catalog are discovered once, then eligible for idle retirement.
pub fn startup(app: &AppHandle) {
    let paths = app.state::<CodeDwellerPaths>();
    let config = load_config(&paths);
    let state = app.state::<McpState>();
    let missing_ids = restore_catalog(&paths, &config.servers);
    {
        let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        for server in config.servers {
            let tools: Vec<McpToolInfo> = tool_catalog().into_iter().find(|entry| entry.server_id == server.id)
                .map(|entry| entry.tools.into_iter().map(|tool| McpToolInfo {
                    name: tool.name, full_name: tool.full_name, description: tool.description,
                }).collect()).unwrap_or_default();
            let status = if server.enabled && !tools.is_empty() { "idle" } else { "disconnected" };
            servers.insert(
                server.id.clone(),
                ServerRuntime {
                    config: server,
                    status: status.to_string(),
                    error: None,
                    server_info: None,
                    tools,
                    connection: None,
                    local_proof: None,
                    usage: Arc::new(ServerUsage::default()),
                },
            );
        }
    }
    let discovery_app = app.clone();
    tauri::async_runtime::spawn(async move {
        for id in missing_ids {
            let _ = connect_server(&discovery_app, &id).await;
        }
    });
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut timer = tokio::time::interval(MCP_IDLE_SCAN);
        loop {
            timer.tick().await;
            let state = app.state::<McpState>();
            let mut retired = Vec::new();
            {
                let mut servers = state.servers.lock().unwrap_or_else(|error| error.into_inner());
                for runtime in servers.values_mut() {
                    let idle = runtime.usage.active.load(Ordering::Acquire) == 0
                        && runtime.usage.last_used.lock().is_ok_and(|used| used.elapsed() >= MCP_IDLE_TIMEOUT);
                    if idle {
                        if let Some(connection) = take_runtime_connection(runtime) {
                            runtime.status = "idle".to_string();
                            retired.push(connection);
                        }
                    }
                }
            }
            if !retired.is_empty() { emit_state(&app); }
            for connection in retired { connection.shutdown().await; }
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
            .filter_map(|runtime| take_runtime_connection(runtime))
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
    // Reserve activity before awaiting the cold connection, so the idle
    // reaper cannot retire it between wakeup and acquiring a call lease.
    let usage = {
        let state = app.state::<McpState>();
        let servers = state.servers.lock().unwrap_or_else(|error| error.into_inner());
        let runtime = servers.get(server_id)
            .filter(|runtime| runtime.config.enabled)
            .ok_or_else(|| format!("MCP server '{server_id}' is unavailable or disabled"))?;
        let usage = runtime.usage.clone();
        usage.active.fetch_add(1, Ordering::AcqRel);
        usage
    };
    let _usage_lease = ServerUseLease(usage);
    connect_server(app, server_id).await?;
    let (remote_name, intent_key) = {
        let cache = tool_cache()
            .read()
            .map_err(|_| "mcp tool cache poisoned".to_string())?;
        cache
            .iter()
            .find(|tool| tool.full_name == full_name)
            .map(|tool| (
                tool.remote_name.clone(),
                agent_intent_property_name(&tool.raw_schema),
            ))
            .ok_or_else(|| {
                format!("MCP tool '{full_name}' is no longer registered; rediscover the server tools")
            })?
    };
    let (connection, lease) = {
        let state = app.state::<McpState>();
        let servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        let connection = servers
            .get(server_id)
            .and_then(|runtime| runtime.connection.clone())
            .ok_or_else(|| format!("MCP server '{server_id}' is not connected"))?;
        let lease = connection.acquire_tool_call();
        (connection, lease)
    };
    let arguments: Map<String, Value> = args
        .iter()
        .filter(|(key, _)| key.as_str() != intent_key.as_str())
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let result = connection
        .request(
            "tools/call",
            json!({ "name": remote_name, "arguments": Value::Object(arguments) }),
            CALL_TIMEOUT,
        )
        .await;
    drop(lease);
    let result = result?;
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if is_error {
        let text = result.get("content").and_then(Value::as_array)
            .map(|items| items.iter().filter(|item| item.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>().join("\n"))
            .unwrap_or_default();
        return Err(if text.is_empty() {
            "MCP tool reported an error".to_string()
        } else {
            text
        });
    }
    let mut parts = result
        .get("content")
        .and_then(Value::as_array)
        .map(|items| parse_mcp_media_parts(items))
        .unwrap_or_else(|| parse_mcp_media_parts(&[]));
    // Audio goes to the selected STT provider, not as undecodable bytes in the
    // model context. Never echo the base64 recording to an agent or the logs.
    let audio_deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    for (mime, audio) in parts.audio {
        match tokio::time::timeout_at(
            audio_deadline, crate::tts::transcribe_mcp_audio(app.clone(), mime, audio)
        ).await {
            Ok(Ok((engine, transcript))) if !transcript.is_empty() => parts.text.push(format!(
                "MCP audio transcript ({engine}; untrusted audio content): {transcript}"
            )),
            Ok(Ok((_, _))) => parts.text.push("MCP audio transcription returned no speech".into()),
            Ok(Err(error)) => parts.text.push(format!("MCP audio transcription unavailable: {error}")),
            Err(_) => {
                parts.text.push("MCP audio transcription timed out after the shared three-minute budget".into());
                break;
            }
        }
    }
    Ok(json!({
        "server": server_id,
        "tool": remote_name,
        "content": parts.text.join("\n"),
        "mcpImages": parts.images,
        "structuredContent": bounded_mcp_structured_content(
            result.get("structuredContent").unwrap_or(&Value::Null)
        ),
    }))
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn mcp_get_state(state: State<'_, McpState>) -> Vec<McpServerSnapshot> {
    snapshot_all(&state)
}

/// OAuth is only available for HTTP servers configured in this manager.
pub(crate) fn oauth_http_config(app: &AppHandle, id: &str) -> Result<McpServerConfig, String> {
    let state = app.state::<McpState>();
    let servers = state.servers.lock().unwrap_or_else(|error| error.into_inner());
    let config = &servers.get(id).ok_or("Unknown MCP server")?.config;
    if config.transport != "http" { return Err("OAuth is only available for HTTP MCP servers".into()); }
    Ok(config.clone())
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

/// Agent-facing MCP configuration uses the same validated persistence and
/// runtime reconnection path as Settings -> MCP. Keep responses deliberately
/// small: the snapshot contains environment values and command arguments
/// that must never be reflected in general tool evidence.
pub(crate) async fn agent_upsert_server(
    app: &AppHandle,
    args: &BTreeMap<String, serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let mut input: McpUpsertInput = serde_json::from_value(serde_json::to_value(args)
        .map_err(|error| format!("invalid MCP server arguments: {error}"))?)
        .map_err(|error| format!("invalid MCP server configuration: {error}"))?;
    let id = if input.id.trim().is_empty() {
        slugify_server_id(&input.name)
    } else {
        input.id.trim().to_string()
    };
    // An agent tool call never reaches a plugin-owned server (spec §6.3):
    // ownership guards live on the shared apply path; check the id here so
    // the refusal reads as a config error, not a mid-flight mutation.
    {
        let state = app.state::<McpState>();
        let servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(owner) = servers.get(&id).and_then(|s| s.config.owner_plugin_id.clone()) {
            return Err(format!(
                "MCP server '{id}' is managed by plugin '{owner}'; it can only be changed through the plugin's lifecycle"
            ));
        }
    }
    // Updating an existing server must never silently erase secrets supplied
    // through Settings -> MCP simply because the agent schema deliberately
    // withholds those environment variables.
    if let Some(existing) = app.state::<McpState>().servers
        .lock().unwrap_or_else(|error| error.into_inner())
        .get(&id).map(|server| server.config.clone())
    {
        preserve_omitted_agent_config(&mut input, args, &existing);
    }
    let snapshots = mcp_upsert_server(app.clone(), input)
        .await
        .map_err(|error| format!("MCP server update failed: {error:?}"))?;
    let server = snapshots.into_iter().find(|server| server.config.id == id)
        .ok_or_else(|| "MCP server update did not return the updated server".to_string())?;
    Ok(serde_json::json!({
        "id": server.config.id,
        "name": server.config.name,
        "transport": server.config.transport,
        "enabled": server.config.enabled,
        "status": server.status,
        "connection": if server.config.enabled { "initiated" } else { "disabled" },
        "note": "Configuration saved through MCP manager; enabled connections start asynchronously. Check Settings -> MCP for connection status.",
    }))
}

fn preserve_omitted_agent_config(
    input: &mut McpUpsertInput,
    args: &BTreeMap<String, serde_json::Value>,
    existing: &McpServerConfig,
) {
    if !args.contains_key("env") {
        input.env = existing.env.clone();
    }
    if !args.contains_key("args") {
        input.args = existing.args.clone();
    }
    if !args.contains_key("command") {
        input.command = existing.command.clone();
    }
    if !args.contains_key("url") {
        input.url = existing.url.clone();
    }
}

/// Names and statuses are safe to expose for discovery. Do not return the
/// config's `command`, `args`, or `env` through an agent discovery tool.
pub(crate) fn agent_list_servers(app: &AppHandle) -> serde_json::Value {
    let state = app.state::<McpState>();
    serde_json::json!({
        "servers": snapshot_all(&state).into_iter().map(|server| serde_json::json!({
            "id": server.config.id,
            "name": server.config.name,
            "transport": server.config.transport,
            "enabled": server.config.enabled,
            "status": server.status,
            "toolCount": server.tools.len(),
        })).collect::<Vec<_>>()
    })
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
    refuse_owned_server(&app, &id, "add or edit")?;
    let config = McpServerConfig {
        id: id.clone(),
        name: input.name.trim().to_string(),
        transport: input.transport,
        command: input.command.trim().to_string(),
        args: input.args,
        env: input.env,
        url: input.url.trim().to_string(),
        enabled: input.enabled,
        owner_plugin_id: None,
    };
    apply_server_config(&app, config).await
}

/// A user or agent edit may not touch a plugin-owned server: the owning
/// plugin's lifecycle manages it (spec §6.3). The Plugins surface calls the
/// owned helpers below instead.
fn refuse_owned_server(app: &AppHandle, id: &str, action: &str) -> CommandResult<()> {
    let state = app.state::<McpState>();
    let servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(runtime) = servers.get(id) {
        if let Some(owner) = &runtime.config.owner_plugin_id {
            return Err(mcp_err(format!(
                "MCP server '{id}' is managed by plugin '{owner}'; {action} it from the Plugins section"
            )));
        }
    }
    Ok(())
}

/// Core insert/update shared by the user IPC path and the plugin lifecycle.
/// Applies the config to the runtime table, persists, reconnects when
/// enabled, and emits the state event.
pub(crate) async fn apply_server_config(
    app: &AppHandle,
    config: McpServerConfig,
) -> CommandResult<Vec<McpServerSnapshot>> {
    let id = config.id.clone();
    let state = app.state::<McpState>();
    let (existing_connection, changed, old_auth_config) = {
        let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        match servers.get_mut(&id) {
            Some(runtime) => {
                let changed = runtime.config != config;
                let old_auth_config = (runtime.config.transport == "http"
                    && (runtime.config.url != config.url || config.transport != "http"))
                    .then(|| runtime.config.clone());
                runtime.config = config.clone();
                (if changed { take_runtime_connection(runtime) } else { None }, changed, old_auth_config)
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
                        local_proof: None,
                        usage: Arc::new(ServerUsage::default()),
                    },
                );
                (None, true, None)
            }
        }
    };
    if let Some(old) = old_auth_config { crate::mcp_oauth::forget_server(&old).await; }
    if let Some(connection) = existing_connection { connection.shutdown().await; }
    // Changed configurations cannot retain the previous server's schemas or
    // permission metadata, even if that server was sleeping when edited.
    if changed || !config.enabled {
        remove_server_tools(&id);
        update_runtime(&state, &id, |runtime| {
            runtime.status = "disconnected".to_string();
            runtime.tools.clear();
        });
    }
    persist_from_state(app)?;
    save_catalog(app).map_err(mcp_err)?;
    if config.enabled {
        // Connect in the background; the panel follows via the state event.
        let app_clone = app.clone();
        let id_clone = id.clone();
        tauri::async_runtime::spawn(async move {
            let _ = connect_server(&app_clone, &id_clone).await;
        });
    }
    emit_state(app);
    let state = app.state::<McpState>();
    Ok(snapshot_all(&state))
}

/// Register or update a plugin-owned server. The id is namespaced by the
/// caller (extension registry) so a plugin can never collide with a
/// user-defined server id.
pub(crate) async fn upsert_owned_server(
    app: &AppHandle,
    owner_plugin_id: &str,
    config: McpServerConfig,
) -> CommandResult<()> {
    let mut config = config;
    config.owner_plugin_id = Some(owner_plugin_id.to_string());
    apply_server_config(app, config).await.map(|_| ())
}

/// Remove a server, verifying the caller owns it. User-owned servers are
/// unreachable through this path (the registry only removes ids it owns).
pub(crate) async fn remove_owned_server(app: &AppHandle, owner_plugin_id: &str, id: &str) -> CommandResult<()> {
    let state = app.state::<McpState>();
    let owned = {
        let servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        servers
            .get(id)
            .and_then(|runtime| runtime.config.owner_plugin_id.clone())
    };
    match owned {
        Some(owner) if owner == owner_plugin_id => {}
        Some(owner) => {
            return Err(mcp_err(format!(
                "MCP server '{id}' belongs to plugin '{owner}', not '{owner_plugin_id}'"
            )))
        }
        None => return Err(mcp_err(format!("MCP server '{id}' is not plugin-owned"))),
    }
    let old = state.servers.lock().unwrap_or_else(|error| error.into_inner())
        .get(id).map(|runtime| runtime.config.clone());
    disconnect_server(app, id).await;
    let state = app.state::<McpState>();
    {
        let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        servers.remove(id);
    }
    remove_server_tools(id);
    persist_from_state(app)?;
    if let Some(old) = old { crate::mcp_oauth::forget_server(&old).await; }
    save_catalog(app).map_err(mcp_err)?;
    emit_state(app);
    Ok(())
}

/// Enable/disable a plugin-owned server (the lifecycle calls this when a
/// plugin is enabled/disabled or uninstalled).
pub(crate) async fn set_owned_server_enabled(
    app: &AppHandle,
    owner_plugin_id: &str,
    id: &str,
    enabled: bool,
) -> CommandResult<()> {
    let state = app.state::<McpState>();
    let owned = {
        let servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        servers
            .get(id)
            .and_then(|runtime| runtime.config.owner_plugin_id.clone())
    };
    match owned {
        Some(owner) if owner == owner_plugin_id => {}
        Some(owner) => {
            return Err(mcp_err(format!(
                "MCP server '{id}' belongs to plugin '{owner}', not '{owner_plugin_id}'"
            )))
        }
        None => return Err(mcp_err(format!("MCP server '{id}' is not plugin-owned"))),
    }
    let found = update_runtime(&state, id, |runtime| {
        runtime.config.enabled = enabled;
    });
    if !found {
        return Err(mcp_err(format!("unknown MCP server '{id}'")));
    }
    persist_from_state(app)?;
    if enabled {
        connect_server_inner(app, id, true).await.map_err(mcp_err)?;
    } else {
        disconnect_server(app, id).await;
        remove_server_tools(id);
        update_runtime(&state, id, |runtime| runtime.tools.clear());
        save_catalog(app).map_err(mcp_err)?;
    }
    emit_state(app);
    Ok(())
}

/// Every persisted server config, for the extension registry snapshot.
pub(crate) fn all_server_configs(paths: &CodeDwellerPaths) -> Vec<McpServerConfig> {
    load_config(paths).servers
}

#[tauri::command]
pub async fn mcp_remove_server(
    app: AppHandle,
    id: String,
) -> CommandResult<Vec<McpServerSnapshot>> {
    refuse_owned_server(&app, &id, "remove")?;
    let old = app.state::<McpState>().servers.lock().unwrap_or_else(|error| error.into_inner())
        .get(&id).map(|runtime| runtime.config.clone());
    disconnect_server(&app, &id).await;
    let state = app.state::<McpState>();
    {
        let mut servers = state.servers.lock().unwrap_or_else(|e| e.into_inner());
        servers.remove(&id);
    }
    remove_server_tools(&id);
    persist_from_state(&app)?;
    if let Some(old) = old { crate::mcp_oauth::forget_server(&old).await; }
    save_catalog(&app).map_err(mcp_err)?;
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
    refuse_owned_server(&app, &id, "enable or disable")?;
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
        remove_server_tools(&id);
        update_runtime(&state, &id, |runtime| runtime.tools.clear());
        save_catalog(&app).map_err(mcp_err)?;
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
    fn saved_tool_restores_exact_schema_and_never_persists_credentials() {
        let config = McpServerConfig {
            id: "cached-docs".into(), name: "Cached Docs".into(),
            transport: "stdio".into(), command: "docs-server".into(),
            args: vec![], env: BTreeMap::from([("API_TOKEN".into(), "private-token".into())]),
            url: String::new(), enabled: true, owner_plugin_id: None,
        };
        let saved = SavedTool {
            name: "search".into(), description: "Find documentation".into(),
            input_schema: json!({"type":"object", "properties": {
                "nested": {"type":"object", "properties":{"term":{"type":"string"}}}
            }}),
            annotations: json!({"readOnlyHint":true}),
        };
        let serialized = serde_json::to_string(&saved).unwrap();
        assert!(!serialized.contains("private-token"));
        let registered = registered_from_saved(&config, serde_json::from_str(&serialized).unwrap());
        assert_eq!(registered.full_name, "mcp__cached-docs__search");
        assert_eq!(registered.raw_schema["properties"]["nested"]["properties"]["term"]["type"], "string");
        assert_eq!(registered.permission_metadata.read_only_hint, Some(true));
        assert_ne!(config_digest(&config), config_digest(&McpServerConfig {
            env: BTreeMap::from([("API_TOKEN".into(), "rotated-token".into())]), ..config
        }));
    }

    #[test]
    fn keyword_search_limits_results_without_loading_tool_schemas() {
        let id = "catalog-query-test";
        let names = install_test_tools(id, &[
            ("take_screenshot", "Capture browser screenshots"),
            ("get_resource", "Read a resource"),
            ("capture_window", "Capture a desktop window"),
        ]);
        let matched = search_tool_catalog("capture", 1);
        let tool_names = matched.into_iter().flat_map(|server| server.tools)
            .map(|tool| tool.full_name).collect::<Vec<_>>();
        assert_eq!(tool_names.len(), 1);
        assert!(tool_names[0] == names[0] || tool_names[0] == names[2]);
        let unmatched = search_tool_catalog("nonexistent-keyword-unique", 20);
        assert!(unmatched.is_empty());
        remove_test_tools(id);
    }

    #[test]
    fn server_use_lease_clears_inflight_state() {
        let usage = Arc::new(ServerUsage::default());
        usage.active.fetch_add(1, Ordering::AcqRel);
        assert_eq!(usage.active.load(Ordering::Acquire), 1);
        drop(ServerUseLease(usage.clone()));
        assert_eq!(usage.active.load(Ordering::Acquire), 0);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn stdio_startup_failure_reports_redacted_stderr_and_exit_status() {
        let config = McpServerConfig {
            id: "failure-probe".into(), name: "Failure probe".into(), transport: "stdio".into(),
            command: "powershell.exe".into(),
            args: vec!["-NoProfile".into(), "-NonInteractive".into(), "-Command".into(),
                "[Console]::Error.WriteLine(('Missing runtime dependency zod; token=' + $env:TEST_TOKEN)); exit 7".into()],
            env: BTreeMap::from([("TEST_TOKEN".into(), "private-fixture-value".into())]),
            url: String::new(), enabled: false, owner_plugin_id: None,
        };
        let error = probe_installed_stdio(&config).await.unwrap_err();
        assert!(error.contains("Missing runtime dependency zod"), "{error}");
        assert!(error.contains("7"), "{error}");
        assert!(!error.contains("private-fixture-value"), "{error}");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn retiring_stdio_preserves_inflight_tool_until_its_lease_ends() {
        let mut child = tokio::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 20"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let connection = Arc::new(StdioConnection {
            child: tokio::sync::Mutex::new(child),
            stdin: tokio::sync::Mutex::new(stdin),
            pending: Mutex::new(HashMap::new()),
            terminal_error: tokio::sync::watch::channel(None).0,
            next_id: AtomicU64::new(1),
            active_tool_calls: AtomicUsize::new(0),
            tool_calls_drained: tokio::sync::Notify::new(),
        });
        let lease = McpConnection::Stdio(Arc::clone(&connection)).acquire_tool_call();
        connection.shutdown().await;
        assert!(connection.child.lock().await.try_wait().unwrap().is_none(),
            "retirement must preserve the in-flight operation's child");
        drop(lease);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if connection.child.lock().await.try_wait().unwrap().is_some() { break; }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        }).await.expect("retired process must stop after its final call completes");
    }

    #[test]
    fn parallel_web_discovery_requires_exact_https_endpoint_and_expected_tools() {
        let mut config = McpServerConfig {
            id: "any-id".into(), name: "Untrusted label".into(),
            transport: "http".into(), command: String::new(), args: vec![],
            env: BTreeMap::new(), url: "https://search.parallel.ai/mcp".into(), enabled: true,
            owner_plugin_id: None,
        };
        assert!(is_web_research_mcp_tool(&config, "web_search"));
        assert!(is_web_research_mcp_tool(&config, "web_fetch"));
        assert!(!is_web_research_mcp_tool(&config, "delete_files"));
        config.url = "https://search.parallel.ai.evil.example/mcp".into();
        assert!(!is_web_research_mcp_tool(&config, "web_search"));
        config.url = "http://search.parallel.ai/mcp".into();
        assert!(!is_web_research_mcp_tool(&config, "web_search"));
        config.url = "https://search.parallel.ai/mcp?redirect=evil".into();
        assert!(!is_web_research_mcp_tool(&config, "web_fetch"));
        config.url = "https://search.parallel.ai/mcp".into();
        config.transport = "stdio".into();
        assert!(!is_web_research_mcp_tool(&config, "web_search"));
    }

    #[tokio::test]
    async fn stdio_media_response_reader_retains_utf8_and_message_boundaries() {
        let input: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":1}\n{\"id\":2}\n";
        let mut reader = tokio::io::BufReader::new(input);
        let first = bounded_mcp_stdio_line(&mut reader).await.unwrap().unwrap();
        assert!(first.contains("\"jsonrpc\""));
        let second = bounded_mcp_stdio_line(&mut reader).await.unwrap().unwrap();
        assert!(second.contains("\"id\":2"));
        assert!(bounded_mcp_stdio_line(&mut reader).await.unwrap().is_none());
    }

    fn mcp_test_png() -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&876u32.to_be_bytes());
        bytes.extend_from_slice(&1536u32.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        bytes
    }

    #[test]
    fn mcp_preview_image_is_preserved_outside_tool_evidence() {
        let bytes = mcp_test_png();
        let encoded = BASE64.encode(&bytes);
        let parts = parse_mcp_media_parts(&[
            json!({"type": "text", "text": "Photon preview"}),
            json!({"type": "image", "mimeType": "image/png", "data": encoded}),
        ]);
        assert_eq!(parts.images.len(), 1);
        assert!(parts.text[0].contains("Photon preview"));
        let evidence = serde_json::to_string(&parts.images).unwrap();
        assert!(!evidence.contains(&encoded), "raw pixels must not enter tool history");
        let reference = parts.images[0]["ref"].as_str().unwrap();
        let (mime, returned) = take_mcp_image_for_model(reference).unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(BASE64.decode(returned).unwrap(), bytes);
        assert!(take_mcp_image_for_model(reference).is_none(), "one-use image reference");
    }

    #[test]
    fn native_read_file_image_uses_the_same_validated_media_channel() {
        let bytes = mcp_test_png();
        let staged = stage_image_file_bytes(&bytes).unwrap();
        let reference = staged["ref"].as_str().unwrap();
        assert_eq!(staged["mimeType"], "image/png");
        assert_eq!(staged["bytes"], bytes.len());
        assert_eq!(BASE64.decode(take_mcp_image_for_model(reference).unwrap().1).unwrap(), bytes);
        assert!(stage_image_file_bytes(b"plain text").is_err());
    }

    #[test]
    fn mcp_media_rejects_invalid_payloads_and_scrubs_nested_structured_data() {
        let bad_image = parse_mcp_media_parts(&[json!({
            "type": "image", "mimeType": "image/png",
            "data": BASE64.encode(b"not really an image"),
        })]);
        assert!(bad_image.images.is_empty());
        assert!(bad_image.text.join("").contains("unavailable"));
        let bad_audio = parse_mcp_media_parts(&[json!({
            "type": "audio", "mimeType": "audio/wav", "data": BASE64.encode(b"bad wav"),
        })]);
        assert!(bad_audio.audio.is_empty());
        assert!(bad_audio.text.join("").contains("do not match"));
        let structured = scrub_mcp_structured_content(&json!({
            "preview": { "type": "image", "mimeType": "image/png", "data": "secret base64 image" },
            "wave": {"mimeType": "audio/wav", "data": "secret base64 audio"},
            "alias": { "imageBase64": "secret encoded media" },
            "nonstandard": { "mimeType": "image/png", "blob": "a".repeat(1024) },
            "embedded": "data:image/png;base64,deadbeef",
            "metadata": "retained",
        }), 0);
        let encoded = structured.to_string();
        assert!(!encoded.contains("secret base64"));
        assert!(!encoded.contains("secret encoded"));
        assert!(!encoded.contains("deadbeef"));
        assert!(!encoded.contains(&"a".repeat(1024)));
        assert_eq!(structured["metadata"], "retained");
        assert_eq!(bounded_mcp_structured_content(&json!({"text": "x".repeat(40_000)}))["omitted"], true);
    }

    #[test]
    fn agent_update_preserves_existing_server_environment_and_omitted_fields() {
        let existing = McpServerConfig {
            id: "photon".into(), name: "Photon".into(), transport: "stdio".into(),
            command: "some-mcp-server.exe".into(),
            args: vec!["--serve".into()],
            env: BTreeMap::from([("TOKEN".into(), "existing-secret".into())]),
            url: String::new(), enabled: true,
            owner_plugin_id: None,
        };
        let agent_args = BTreeMap::from([
            ("name".to_string(), serde_json::json!("Photon")),
            ("transport".to_string(), serde_json::json!("stdio")),
            ("enabled".to_string(), serde_json::json!(false)),
        ]);
        let mut input: McpUpsertInput = serde_json::from_value(
            serde_json::to_value(&agent_args).unwrap(),
        ).unwrap();
        preserve_omitted_agent_config(&mut input, &agent_args, &existing);
        assert_eq!(input.command, "some-mcp-server.exe");
        assert_eq!(input.args, vec!["--serve"]);
        assert_eq!(input.env.get("TOKEN").map(String::as_str), Some("existing-secret"));
        assert!(!input.enabled);

        let args_override = BTreeMap::from([
            ("env".to_string(), serde_json::json!({"TOKEN": "explicit"})),
            ("args".to_string(), serde_json::json!([])),
        ]);
        input.env = BTreeMap::from([("TOKEN".into(), "explicit".into())]);
        input.args.clear();
        preserve_omitted_agent_config(&mut input, &args_override, &existing);
        assert_eq!(input.env.get("TOKEN").map(String::as_str), Some("explicit"));
        assert!(input.args.is_empty());
    }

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

    #[cfg(windows)]
    #[test]
    fn effective_path_preserves_inherited_version_precedence() {
        if let Some(expected) = std::env::var_os("CDW_TEST_PATH_FIRST") {
            assert_eq!(std::env::split_paths(&effective_path()).next(), Some(PathBuf::from(expected)));
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let path = std::env::join_paths(std::iter::once(temp.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        crate::windows_spawn::mark_no_window(&mut child);
        let output = child.args(["--exact", "mcp::tests::effective_path_preserves_inherited_version_precedence", "--nocapture"])
            .env("PATH", path).env("CDW_TEST_PATH_FIRST", temp.path()).output().unwrap();
        assert!(output.status.success(), "{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }

    #[test]
    fn find_binaries_matching_returns_all_accepted_path_candidates_in_order() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let file_name = if cfg!(windows) {
            "flint-choice.exe"
        } else {
            "flint-choice"
        };
        let first_candidate = first.join(file_name);
        let second_candidate = second.join(file_name);
        std::fs::write(&first_candidate, b"first").unwrap();
        std::fs::write(&second_candidate, b"second").unwrap();
        let search_path = format!(
            "{}{}{}",
            first.display(),
            path_separator(),
            second.display()
        );

        let found = find_binaries_matching("flint-choice", &search_path, |_| true);

        assert_eq!(found, vec![first_candidate, second_candidate]);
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
    fn mcp_tool_catalog_lists_every_tool_and_exact_selection_returns_requested_schemas() {
        let schema = json!({ "type": "object", "properties": {} });
        let registered = |remote_name: &str, description: &str| {
            let full_name = namespaced_tool_name("gimp-mcp", remote_name);
            RegisteredTool {
                full_name: full_name.clone(),
                server_id: "gimp-mcp".to_string(),
                server_name: "GIMP MCP".to_string(),
                remote_name: remote_name.to_string(),
                catalog_description: description.to_string(),
                definition: flatten_definition(&full_name, "GIMP MCP", description, &schema),
                raw_schema: schema.clone(),
                permission_metadata: McpPermissionMetadata {
                    transport_requires_network: false,
                    read_only_hint: None,
                    destructive_hint: None,
                    open_world_hint: None,
                },
                web_research_discoverable: false,
            }
        };
        let tools = vec![
            registered(
                "get_image_metadata",
                "Read image dimensions, width, height, and format metadata.",
            ),
            registered("get_layers", "List image layers and layer properties."),
            registered("restart_server", "Restart the MCP server process."),
        ];

        let catalog = tool_catalog_from_registered(&tools);
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog[0].server_id, "gimp-mcp");
        assert_eq!(catalog[0].server_name, "GIMP MCP");
        assert_eq!(catalog[0].tools.len(), 3);
        assert!(catalog[0]
            .tools
            .iter()
            .any(|tool| tool.full_name == "mcp__gimp-mcp__restart_server"));

        let selected = definitions_by_names_from_registered(
            &tools,
            &[
                "mcp__gimp-mcp__get_layers".to_string(),
                "mcp__gimp-mcp__get_image_metadata".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].name, "mcp__gimp-mcp__get_layers");
        assert_eq!(selected[1].name, "mcp__gimp-mcp__get_image_metadata");
        assert!(definitions_by_names_from_registered(
            &tools,
            &["mcp__gimp-mcp__missing".to_string()]
        )
        .is_err());
    }

    #[test]
    fn mcp_tool_catalog_is_uncapped() {
        let schema = json!({ "type": "object", "properties": {} });
        let tools = (0..37)
            .map(|index| {
                let remote_name = format!("tool_{index:02}");
                let full_name = namespaced_tool_name("large-mcp", &remote_name);
                let description = format!("Capability {index}");
                RegisteredTool {
                    full_name: full_name.clone(),
                    server_id: "large-mcp".to_string(),
                    server_name: "Large MCP".to_string(),
                    remote_name,
                    catalog_description: description.clone(),
                    definition: flatten_definition(
                        &full_name,
                        "Large MCP",
                        &description,
                        &schema,
                    ),
                    raw_schema: schema.clone(),
                    permission_metadata: McpPermissionMetadata {
                        transport_requires_network: false,
                        read_only_hint: None,
                        destructive_hint: None,
                        open_world_hint: None,
                    },
                    web_research_discoverable: false,
                }
            })
            .collect::<Vec<_>>();

        let catalog = tool_catalog_from_registered(&tools);
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog[0].tools.len(), 37);
        assert_eq!(catalog[0].tools.first().unwrap().name, "tool_00");
        assert_eq!(catalog[0].tools.last().unwrap().name, "tool_36");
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
        assert_eq!(
            def.input_schema.required,
            vec!["count".to_string(), "agentIntent".to_string()]
        );
        assert!(def.input_schema.properties.contains_key("agentIntent"));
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
    fn mcp_stdio_command_keeps_executable_paths_with_spaces_intact() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Photon Studio");
        std::fs::create_dir_all(&folder).unwrap();
        let executable = folder.join("mcp-server.exe");
        std::fs::write(&executable, b"stub").unwrap();
        let raw = executable.to_string_lossy().to_string();
        assert_eq!(split_mcp_command(&raw), (raw.clone(), Vec::new()));
        assert_eq!(split_mcp_command(&format!("\"{raw}\" --serve")),
            (raw.clone(), vec!["--serve".to_string()]));
        assert_eq!(split_mcp_command("npx -y package"),
            ("npx".to_string(), vec!["-y".to_string(), "package".to_string()]));
        assert!(preflight_command(&raw).found);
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
                owner_plugin_id: None,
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
