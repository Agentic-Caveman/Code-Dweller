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
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use futures_util::StreamExt;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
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
                    items: None,
                    properties: None,
                    required: None,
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
    let (binary, inline_args) = split_mcp_command(&config.command);
    if binary.is_empty() {
        return Err("server command is empty".to_string());
    }
    let resolved = find_binary(&binary, &search_path).ok_or_else(|| {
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
        let mut reader = BufReader::new(stdout);
        loop {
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
                    server_name: config.name.clone(),
                    remote_name: remote_name.to_string(),
                    catalog_description: description.to_string(),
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
