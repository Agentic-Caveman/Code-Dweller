//! OAuth 2.1 for streamable-HTTP MCP servers. Tokens never enter MCP config,
//! renderer snapshots, agent context, or the tool catalog. Stdio is excluded.
use crate::mcp::{self, McpServerConfig};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::{Arc, Mutex, OnceLock}, time::{Duration, SystemTime, UNIX_EPOCH}};
use tauri::{AppHandle, Emitter};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};

const EVENT: &str = "mcp-oauth-state-changed";
const MAX_METADATA_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredTokens {
    server_url: String,
    client_id: String,
    token_endpoint: String,
    resource: String,
    access_token: String,
    refresh_token: Option<String>,
    expires_at: Option<u64>,
    scope: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthStart { pub authorization_url: String }

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthStatus { pub connected: bool }

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn key(config: &McpServerConfig) -> String {
    let digest = Sha256::digest(format!("{}\0{}", config.id, config.url).as_bytes());
    format!("CodeDweller_McpOAuth_{digest:x}")
}

async fn read_tokens(config: &McpServerConfig) -> Result<Option<StoredTokens>, String> {
    let target = key(config);
    let raw = tokio::task::spawn_blocking(move || crate::secure_keyring::get(&target))
        .await.map_err(|_| "MCP credential store task failed".to_string())??;
    raw.map(|value| serde_json::from_str::<StoredTokens>(&value)
        .map_err(|_| "Invalid stored MCP OAuth credentials".to_string())).transpose()
}

async fn write_tokens(config: &McpServerConfig, tokens: &StoredTokens) -> Result<(), String> {
    let target = key(config);
    let value = serde_json::to_string(tokens).map_err(|error| error.to_string())?;
    tokio::task::spawn_blocking(move || crate::secure_keyring::set(&target, &value))
        .await.map_err(|_| "MCP credential store task failed".to_string())?
}

async fn delete_tokens(config: &McpServerConfig) -> Result<(), String> {
    let target = key(config);
    tokio::task::spawn_blocking(move || crate::secure_keyring::delete(&target))
        .await.map_err(|_| "MCP credential store task failed".to_string())?
}

pub(crate) async fn forget_server(config: &McpServerConfig) {
    if config.transport == "http" {
        if let Err(error) = delete_tokens(config).await {
            eprintln!("[MCP] Unable to clear removed OAuth server credentials: {error}");
        }
    }
}

fn safe_url(value: &str, allow_loopback: bool) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(value).map_err(|_| "Invalid OAuth endpoint URL".to_string())?;
    let loopback = allow_loopback && url.scheme() == "http"
        && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if (url.scheme() != "https" && !loopback) || !url.username().is_empty()
        || url.password().is_some() || url.fragment().is_some() {
        return Err("OAuth endpoint must be HTTPS (or loopback HTTP for a local server), without embedded credentials".into());
    }
    Ok(url)
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .build().map_err(|_| "Unable to initialize OAuth HTTP client".to_string())
}

async fn read_json(response: reqwest::Response) -> Result<Value, String> {
    if !response.status().is_success() { return Err(format!("OAuth metadata returned HTTP {}", response.status())); }
    if response.content_length().is_some_and(|length| length > MAX_METADATA_BYTES as u64) {
        return Err("OAuth metadata exceeds size limit".into());
    }
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| "OAuth metadata read failed".to_string())?;
        if bytes.len().saturating_add(chunk.len()) > MAX_METADATA_BYTES {
            return Err("OAuth metadata exceeds size limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| "OAuth metadata is not valid JSON".to_string())
}

fn metadata_url(resource: &reqwest::Url, root: bool) -> Result<reqwest::Url, String> {
    let suffix = if root { "".to_string() } else { resource.path().to_string() };
    resource.join(&format!("/.well-known/oauth-protected-resource{suffix}"))
        .map_err(|_| "Invalid protected resource metadata URL".into())
}

fn challenge_metadata(header: &str) -> Option<&str> {
    if !header.trim_start().to_ascii_lowercase().starts_with("bearer ") { return None; }
    let pos = header.find("resource_metadata=")?;
    let value = header[pos + "resource_metadata=".len()..].trim_start();
    if let Some(value) = value.strip_prefix('"') { value.split('"').next() }
    else { value.split([',', ' ']).next() }
}

async fn resource_metadata(client: &reqwest::Client, resource: &reqwest::Url) -> Result<Value, String> {
    let probe = client.post(resource.clone())
        .header("MCP-Protocol-Version", "2025-06-18")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"Code Dweller","version":"1"}
        }})).send().await;
    let challenge = probe.ok().filter(|response| response.status() == reqwest::StatusCode::UNAUTHORIZED)
        .and_then(|response| response.headers().get("www-authenticate")?.to_str().ok().and_then(challenge_metadata).map(str::to_string));
    let mut candidates = Vec::new();
    if let Some(url) = challenge {
        candidates.push(safe_url(&url, resource.scheme() == "http")?);
    }
    candidates.push(metadata_url(resource, false)?);
    candidates.push(metadata_url(resource, true)?);
    for url in candidates {
        if let Ok(response) = client.get(url).send().await {
            if let Ok(metadata) = read_json(response).await {
                if metadata.get("resource").and_then(Value::as_str) == Some(resource.as_str())
                    && metadata.get("authorization_servers").and_then(Value::as_array)
                        .is_some_and(|servers| servers.iter().any(Value::is_string)) {
                    return Ok(metadata);
                }
            }
        }
    }
    Err("MCP server did not provide valid OAuth protected-resource metadata".into())
}

async fn server_metadata(client: &reqwest::Client, issuer: &reqwest::Url) -> Result<Value, String> {
    let path = issuer.path().trim_end_matches('/');
    let origin = issuer.origin().ascii_serialization();
    for route in [
        format!("/.well-known/oauth-authorization-server{path}"),
        format!("/.well-known/openid-configuration{path}"),
        format!("{path}/.well-known/openid-configuration"),
    ] {
        let endpoint = safe_url(&format!("{origin}{route}"), issuer.scheme() == "http")?;
        if let Ok(response) = client.get(endpoint).send().await {
            if let Ok(value) = read_json(response).await {
                if value.get("issuer").and_then(Value::as_str) == Some(issuer.as_str())
                    && value.get("code_challenge_methods_supported").and_then(Value::as_array)
                        .is_some_and(|methods| methods.iter().any(|method| method == "S256")) {
                    return Ok(value);
                }
            }
        }
    }
    Err("OAuth authorization server metadata missing or does not advertise S256 PKCE".into())
}

async fn refresh_token(client: &reqwest::Client, record: &StoredTokens) -> Result<StoredTokens, String> {
    let refresh = record.refresh_token.as_deref().ok_or("MCP OAuth session expired; sign in again")?;
    let token_endpoint = safe_url(&record.token_endpoint, record.resource.starts_with("http://127.0.0.1"))?;
    let response = client.post(token_endpoint).form(&[
        ("grant_type", "refresh_token"), ("refresh_token", refresh),
        ("client_id", record.client_id.as_str()), ("resource", record.resource.as_str()),
    ]).send().await.map_err(|_| "MCP OAuth token refresh failed".to_string())?;
    if !response.status().is_success() { return Err("MCP OAuth refresh rejected; sign in again".into()); }
    let value = read_json(response).await?;
    updated_tokens(record, &value)
}

fn updated_tokens(previous: &StoredTokens, value: &Value) -> Result<StoredTokens, String> {
    let access = value.get("access_token").and_then(Value::as_str)
        .filter(|value| !value.is_empty()).ok_or("OAuth token response missing access_token")?;
    if value.get("token_type").and_then(Value::as_str).is_some_and(|kind| !kind.eq_ignore_ascii_case("bearer")) {
        return Err("OAuth token response returned unsupported token_type".into());
    }
    let mut next = previous.clone();
    next.access_token = access.to_string();
    if let Some(refresh) = value.get("refresh_token").and_then(Value::as_str) {
        next.refresh_token = Some(refresh.to_string());
    }
    next.expires_at = value.get("expires_in").and_then(Value::as_u64).map(|seconds| now().saturating_add(seconds));
    if let Some(scope) = value.get("scope").and_then(Value::as_str) { next.scope = Some(scope.to_string()); }
    Ok(next)
}

fn refresh_gates() -> &'static Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>> {
    static GATES: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    GATES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Called by the MCP transport before EVERY HTTP request, not only handshake.
pub(crate) async fn bearer_token(config: &McpServerConfig) -> Result<Option<String>, String> {
    current_token(config, false).await
}

pub(crate) async fn refresh_after_unauthorized(config: &McpServerConfig) -> Result<String, String> {
    current_token(config, true).await?.ok_or("MCP OAuth sign-in required".to_string())
}

async fn current_token(config: &McpServerConfig, force_refresh: bool) -> Result<Option<String>, String> {
    let name = key(config);
    let gate = refresh_gates().lock().unwrap_or_else(|error| error.into_inner())
        .entry(name).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))).clone();
    let _guard = gate.lock().await;
    let Some(mut record) = read_tokens(config).await? else { return Ok(None); };
    if record.server_url != config.url { return Ok(None); }
    safe_url(&config.url, true)?;
    if force_refresh || record.expires_at.is_some_and(|expiry| expiry <= now().saturating_add(60)) {
        record = refresh_token(&client()?, &record).await?;
        write_tokens(config, &record).await?;
    }
    Ok(Some(record.access_token))
}

pub(crate) fn oauth_config(app: &AppHandle, id: &str) -> Result<McpServerConfig, String> {
    mcp::oauth_http_config(app, id)
}

#[tauri::command]
pub async fn mcp_oauth_status(app: AppHandle, id: String) -> Result<OAuthStatus, String> {
    let config = oauth_config(&app, &id)?;
    Ok(OAuthStatus { connected: read_tokens(&config).await?.is_some() })
}

#[tauri::command]
pub async fn mcp_oauth_disconnect(app: AppHandle, id: String) -> Result<(), String> {
    let config = oauth_config(&app, &id)?;
    delete_tokens(&config).await?;
    mcp::disconnect_server(&app, &id).await;
    let _ = app.emit(EVENT, json!({"serverId":id,"status":"signed-out"}));
    Ok(())
}

async fn await_callback(listener: TcpListener, state: &str) -> Result<String, String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    loop {
        let (mut stream, _) = tokio::time::timeout_at(deadline, listener.accept()).await
            .map_err(|_| "MCP OAuth authorization timed out".to_string())?
            .map_err(|_| "MCP OAuth callback listener failed".to_string())?;
        let mut buf = [0_u8; 8192];
        let count = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await
            .map_err(|_| "MCP OAuth callback read timed out".to_string())?
            .map_err(|_| "MCP OAuth callback read failed".to_string())?;
        let line = String::from_utf8_lossy(&buf[..count]);
        let path = line.lines().next().unwrap_or_default().split_whitespace().nth(1).unwrap_or("");
        let parsed = reqwest::Url::parse(&format!("http://127.0.0.1{path}"));
        let callback = parsed.ok().filter(|url| url.path() == "/mcp/oauth/callback");
        let good_state = callback.as_ref().and_then(|url| url.query_pairs().find(|(key, _)| key == "state"))
            .is_some_and(|(_, value)| value == state);
        let code = callback.as_ref().and_then(|url| url.query_pairs().find(|(key, _)| key == "code"))
            .map(|(_, value)| value.to_string());
        let ok = good_state && code.as_ref().is_some_and(|code| !code.is_empty());
        let response = if ok { "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nAuthorization received. Return to Code Dweller."
        } else { "HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nInvalid authorization callback." };
        let _ = stream.write_all(response.as_bytes()).await;
        if ok { return Ok(code.unwrap_or_default()); }
    }
}

#[tauri::command]
pub async fn mcp_oauth_start(app: AppHandle, id: String, client_id: Option<String>, scope: Option<String>) -> Result<OAuthStart, String> {
    let config = oauth_config(&app, &id)?;
    if !config.enabled { return Err("Enable this MCP server before signing in".into()); }
    let resource = safe_url(&config.url, true)?;
    let http = client()?;
    let metadata = resource_metadata(&http, &resource).await?;
    let issuer = metadata.get("authorization_servers").and_then(Value::as_array)
        .and_then(|servers| servers.iter().filter_map(Value::as_str).next())
        .ok_or("MCP resource metadata has no OAuth authorization server")?;
    let issuer = safe_url(issuer, resource.scheme() == "http")?;
    let authorization = server_metadata(&http, &issuer).await?;
    let auth_endpoint = safe_url(authorization.get("authorization_endpoint").and_then(Value::as_str)
        .ok_or("Missing OAuth authorization endpoint")?, resource.scheme() == "http")?;
    let token_endpoint = safe_url(authorization.get("token_endpoint").and_then(Value::as_str)
        .ok_or("Missing OAuth token endpoint")?, resource.scheme() == "http")?;
    let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|_| "Unable to bind OAuth callback".to_string())?;
    let redirect_uri = format!("http://127.0.0.1:{}/mcp/oauth/callback", listener.local_addr()
        .map_err(|_| "Unable to read OAuth callback port".to_string())?.port());
    let client_id = match client_id.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
        Some(id) => id.to_string(),
        None => {
            let endpoint = authorization.get("registration_endpoint").and_then(Value::as_str)
                .ok_or("OAuth provider requires a registered client ID; enter one in MCP settings")?;
            let endpoint = safe_url(endpoint, resource.scheme() == "http")?;
            let response = http.post(endpoint).json(&json!({
                "client_name":"Code Dweller","redirect_uris":[redirect_uri],
                "grant_types":["authorization_code","refresh_token"],
                "response_types":["code"],"token_endpoint_auth_method":"none"
            })).send().await.map_err(|_| "MCP OAuth client registration failed".to_string())?;
            let registered = read_json(response).await?;
            registered.get("client_id").and_then(Value::as_str).filter(|value| !value.is_empty())
                .ok_or("MCP OAuth registration did not return a client_id")?.to_string()
        }
    };
    let verifier = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = uuid::Uuid::new_v4().to_string();
    let requested_scope = scope.as_deref().map(str::trim).filter(|value| !value.is_empty()).map(str::to_string);
    let mut url = auth_endpoint;
    {
        let mut params = url.query_pairs_mut();
        params.append_pair("response_type", "code").append_pair("client_id", &client_id)
            .append_pair("redirect_uri", &redirect_uri).append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256").append_pair("state", &state)
            .append_pair("resource", resource.as_str());
        if let Some(scope) = &requested_scope { params.append_pair("scope", scope); }
    }
    let result = OAuthStart { authorization_url: url.to_string() };
    tauri::async_runtime::spawn(async move {
        let exchange = async {
            let code = await_callback(listener, &state).await?;
            let current = oauth_config(&app, &id)?;
            if !current.enabled || current != config { return Err("MCP server settings changed during OAuth sign-in".to_string()); }
            let response = http.post(token_endpoint.as_str()).form(&[
                ("grant_type", "authorization_code"), ("code", code.as_str()),
                ("client_id", client_id.as_str()), ("redirect_uri", redirect_uri.as_str()),
                ("code_verifier", verifier.as_str()), ("resource", resource.as_str()),
            ]).send().await.map_err(|_| "MCP OAuth token exchange failed".to_string())?;
            let value = read_json(response).await?;
            let original = StoredTokens {
                server_url: config.url.clone(), client_id, token_endpoint: token_endpoint.to_string(),
                resource: resource.to_string(), access_token: String::new(), refresh_token: None,
                expires_at: None, scope: requested_scope,
            };
            let tokens = updated_tokens(&original, &value)?;
            let current = oauth_config(&app, &id)?;
            if !current.enabled || current != config { return Err("MCP server settings changed during OAuth sign-in".to_string()); }
            write_tokens(&config, &tokens).await?;
            mcp::disconnect_server(&app, &id).await;
            mcp::connect_server(&app, &id).await?;
            Ok::<(), String>(())
        }.await;
        let _ = app.emit(EVENT, match exchange {
            Ok(()) => json!({"serverId":id,"status":"connected"}),
            Err(error) => json!({"serverId":id,"status":"error","error":error}),
        });
    });
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tokens_are_scoped_to_server_id_and_url() {
        let base = McpServerConfig { id:"one".into(),name:"One".into(),transport:"http".into(),
            command:String::new(),args:vec![],env:Default::default(),url:"https://mcp.example/mcp".into(),
            enabled:true,owner_plugin_id:None };
        assert_ne!(key(&base), key(&McpServerConfig { id:"two".into(), ..base.clone() }));
        assert_ne!(key(&base), key(&McpServerConfig { url:"https://other.example/mcp".into(), ..base }));
    }
    #[test]
    fn refuse_insecure_and_embedded_auth_endpoints() {
        assert!(safe_url("http://example.org/token", false).is_err());
        assert!(safe_url("https://u:p@example.org/token", false).is_err());
        assert!(safe_url("https://example.org/token", false).is_ok());
        assert!(safe_url("http://127.0.0.1:9000/token", true).is_ok());
    }
    #[test]
    fn refresh_keeps_rotating_refresh_token_and_enforces_bearer() {
        let original = StoredTokens { server_url:"https://mcp.example/mcp".into(), client_id:"client".into(),
            token_endpoint:"https://issuer.example/token".into(), resource:"https://mcp.example/mcp".into(),
            access_token:"old".into(), refresh_token:Some("refresh".into()), expires_at:None, scope:None };
        let next = updated_tokens(&original, &json!({"access_token":"new","token_type":"Bearer","expires_in":3600})).unwrap();
        assert_eq!(next.access_token,"new");
        assert_eq!(next.refresh_token.as_deref(), Some("refresh"));
        assert!(next.expires_at.unwrap() > now());
        assert!(updated_tokens(&original,&json!({"access_token":"x","token_type":"mac"})).is_err());
    }
    #[test]
    fn challenge_metadata_parser_extracts_resource_metadata() {
        assert_eq!(challenge_metadata("Bearer realm=\"mcp\", resource_metadata=\"https://api.example/.well-known/oauth-protected-resource\""),
            Some("https://api.example/.well-known/oauth-protected-resource"));
    }
}
