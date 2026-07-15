use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
    secure_keyring,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Local;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::{async_runtime, AppHandle, State};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::oneshot,
};
use uuid::Uuid;

const OAUTH_CONFIG_FILE: &str = "oauth-providers.json";
const PENDING_XAI_OAUTH_FILE: &str = "xai-oauth-pending.json";
const BUNDLED_OAUTH_PROVIDERS: &str = include_str!("../../config/oauth-providers.json");
const DEFAULT_SUBSCRIPTION_PROVIDER: &str = "chatgpt";
const XAI_SUBSCRIPTION_PROVIDER: &str = "xai";

const ACCESS_TOKEN_SAFETY_WINDOW_MS: u64 = 60_000;
const SUBSCRIPTION_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Clone, Default)]
pub struct SubscriptionState {
    inner: Arc<Mutex<SubscriptionInner>>,
}

#[derive(Clone, Default)]
struct SubscriptionInner {
    providers: BTreeMap<String, ProviderSubscriptionInner>,
}

#[derive(Clone, Default)]
struct ProviderSubscriptionInner {
    connected: bool,
    needs_reauth: bool,
    last_error: Option<String>,
    persistence_degraded: bool,
    pending: Option<PendingAuthInternal>,
    access_token: Option<CachedAccessToken>,
    volatile_refresh_token: Option<String>,
}

#[derive(Clone)]
struct CachedAccessToken {
    token: String,
    expires_at_ms: u64,
}

#[derive(Clone)]
struct PendingAuthInternal {
    device_auth_id: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: String,
    expires_at_ms: u64,
    poll_interval_seconds: u64,
    nonce: String,
    manual_token_endpoint: Option<String>,
    manual_redirect_uri: Option<String>,
    manual_code_verifier: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct PersistedPendingAuth {
    expires_at_ms: u64,
    token_endpoint: String,
    redirect_uri: String,
    code_verifier: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ChatGptSubscriptionModel {
    id: String,
    label: String,
    context_window: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SubscriptionProviderConfig {
    id: String,
    label: String,
    #[serde(default)]
    oauth_flow: Option<String>,
    #[serde(default)]
    discovery_endpoint: Option<String>,
    #[serde(default)]
    authorization_endpoint: Option<String>,
    client_id: String,
    scope: String,
    audience: Option<String>,
    device_authorization_endpoint: String,
    token_poll_endpoint: String,
    token_endpoint: String,
    device_redirect_uri: String,
    verification_uri: String,
    responses_endpoint: String,
    default_model: String,
    available_models: Vec<ChatGptSubscriptionModel>,
    default_poll_interval_seconds: u64,
    default_expires_in_seconds: u64,
}

#[derive(Debug, Deserialize)]
struct OAuthProvidersFile {
    providers: BTreeMap<String, SubscriptionProviderConfig>,
}

#[derive(Debug, Deserialize)]
struct XaiDiscoveryResponse {
    authorization_endpoint: String,
    token_endpoint: String,
}

struct PkcePair {
    verifier: String,
    challenge: String,
}

struct XaiOAuthStart {
    pending: PendingAuthInternal,
    callback: XaiCallbackWaiter,
    token_endpoint: String,
    redirect_uri: String,
    code_verifier: String,
}

struct XaiCallbackWaiter {
    receiver: oneshot::Receiver<Result<XaiCallbackResult, String>>,
}

#[derive(Debug)]
struct XaiCallbackResult {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Debug, Clone)]
struct SubscriptionConfigLoad {
    providers: BTreeMap<String, SubscriptionProviderConfig>,
    source: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionPendingStatus {
    user_code: String,
    verification_uri: String,
    verification_uri_complete: String,
    expires_at: String,
    manual_exchange: Option<ManualCodeExchange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualCodeExchange {
    token_endpoint: String,
    redirect_uri: String,
    code_verifier: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionStatus {
    chunk: &'static str,
    data_root: String,
    provider_id: String,
    provider_label: String,
    connected: bool,
    pending_auth: bool,
    needs_reauth: bool,
    last_error: Option<String>,
    persistence_degraded: bool,
    access_token_cached: bool,
    pending: Option<SubscriptionPendingStatus>,
    config_source: String,
    responses_endpoint: Option<String>,
    default_model: Option<String>,
    model_count: usize,
    timestamp: String,
}

#[derive(Debug, Deserialize)]
struct DeviceCodeResponse {
    device_auth_id: String,
    user_code: String,
    interval: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct DevicePollSuccessResponse {
    authorization_code: String,
    code_verifier: String,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
}

impl SubscriptionState {
    pub fn initialize(_paths: &CodeDwellerPaths) -> Self {
        let mut providers = BTreeMap::new();
        for provider_id in [DEFAULT_SUBSCRIPTION_PROVIDER, "xai"] {
            let connected = secure_keyring::get(&credential_target(provider_id))
                .ok()
                .flatten()
                .is_some();
            providers.insert(
                provider_id.to_string(),
                ProviderSubscriptionInner {
                    connected,
                    ..ProviderSubscriptionInner::default()
                },
            );
        }
        Self {
            inner: Arc::new(Mutex::new(SubscriptionInner { providers })),
        }
    }

    fn snapshot(
        &self,
        paths: &CodeDwellerPaths,
        provider_id: Option<&str>,
    ) -> CommandResult<SubscriptionStatus> {
        let provider_id = normalize_provider_id(provider_id);
        let config = load_subscription_config(paths).ok();
        let mut inner = self.inner.lock().unwrap();
        let provider = inner.providers.entry(provider_id.clone()).or_default();
        if provider_id == XAI_SUBSCRIPTION_PROVIDER && provider.pending.is_none() {
            provider.pending = load_pending_xai_oauth(paths);
        }
        if !provider.needs_reauth {
            provider.connected = provider.volatile_refresh_token.is_some()
                || secure_keyring::get(&credential_target(&provider_id))
                    .map_err(|error| {
                        CommandError::SubscriptionFailed(format!("read refresh token: {error}"))
                    })?
                    .is_some();
        }
        Ok(status_from_inner(
            paths,
            &provider_id,
            provider,
            config.as_ref(),
        ))
    }

    pub fn is_provider_connected(&self, paths: &CodeDwellerPaths, provider_id: &str) -> bool {
        self.snapshot(paths, Some(provider_id))
            .map(|status| status.connected)
            .unwrap_or(false)
    }
}

pub fn subscription_responses_endpoint_for_provider(
    paths: &CodeDwellerPaths,
    provider_id: &str,
) -> CommandResult<String> {
    Ok(subscription_provider_config(paths, provider_id)?.responses_endpoint)
}

/// Resolve a subscription model id (empty → the configured default) to its
/// concrete model id and context window for route activation.
pub fn subscription_model_target_for_provider(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    model_id: &str,
) -> CommandResult<(String, u32)> {
    let config = subscription_provider_config(paths, provider_id)?;
    let resolved = if model_id.trim().is_empty() {
        config.default_model.clone()
    } else {
        model_id.to_string()
    };
    let context_window = config
        .available_models
        .iter()
        .find(|model| model.id == resolved)
        .map(|model| model.context_window)
        .unwrap_or(0);
    Ok((resolved, context_window))
}

// Async so the keyring read + config file load run off the UI thread. These are
// fetched on every Frontier-tab open and were a visible source of stutter.
#[tauri::command]
pub async fn subscription_get_status(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
    provider_id: Option<String>,
) -> CommandResult<SubscriptionStatus> {
    state.snapshot(paths.inner(), provider_id.as_deref())
}

#[tauri::command]
pub async fn subscription_list_models(
    paths: State<'_, CodeDwellerPaths>,
    provider_id: Option<String>,
) -> CommandResult<Vec<ChatGptSubscriptionModel>> {
    Ok(subscription_provider_config(
        paths.inner(),
        &normalize_provider_id(provider_id.as_deref()),
    )?
    .available_models)
}

#[tauri::command]
pub async fn subscription_start_device_flow(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
    provider_id: Option<String>,
) -> CommandResult<SubscriptionStatus> {
    let provider_id = normalize_provider_id(provider_id.as_deref());
    if state
        .inner
        .lock()
        .unwrap()
        .providers
        .entry(provider_id.clone())
        .or_default()
        .pending
        .is_some()
    {
        return state.snapshot(paths.inner(), Some(&provider_id));
    }
    let config = subscription_provider_config(paths.inner(), &provider_id)?;
    let client = subscription_client()?;
    if provider_id == XAI_SUBSCRIPTION_PROVIDER {
        return start_xai_oauth_flow(app, paths, state, provider_id, config, client).await;
    }
    validate_device_flow_config(&config)?;
    let response = client
        .post(&config.device_authorization_endpoint)
        .header("content-type", "application/json")
        .header("user-agent", SUBSCRIPTION_USER_AGENT)
        .header("accept", "application/json, text/plain, */*")
        .header("accept-language", "en-US,en;q=0.9")
        .json(&json!({ "client_id": config.client_id }))
        .send()
        .await
        .map_err(|error| {
            CommandError::SubscriptionFailed(format!("device authorization request: {error}"))
        })?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        return Err(CommandError::SubscriptionFailed(format!(
            "device authorization failed: HTTP {status}: {}",
            detail.chars().take(240).collect::<String>()
        )));
    }
    let body = response
        .json::<DeviceCodeResponse>()
        .await
        .map_err(|error| {
            CommandError::SubscriptionFailed(format!("parse device authorization: {error}"))
        })?;
    if body.device_auth_id.trim().is_empty() || body.user_code.trim().is_empty() {
        return Err(CommandError::SubscriptionFailed(
            "device authorization returned an invalid payload".to_string(),
        ));
    }
    let interval = body
        .interval
        .as_ref()
        .and_then(json_number_or_string)
        .unwrap_or(config.default_poll_interval_seconds)
        .max(1);
    let expires_at_ms = now_ms() + config.default_expires_in_seconds * 1000;
    let pending = PendingAuthInternal {
        device_auth_id: body.device_auth_id,
        user_code: body.user_code.clone(),
        verification_uri: config.verification_uri.clone(),
        verification_uri_complete: format!(
            "{}?user_code={}",
            config.verification_uri,
            encode_query_component(&body.user_code)
        ),
        expires_at_ms,
        poll_interval_seconds: interval,
        nonce: Uuid::new_v4().to_string(),
        manual_token_endpoint: None,
        manual_redirect_uri: None,
        manual_code_verifier: None,
    };
    {
        let mut inner = state.inner.lock().unwrap();
        let provider = inner.providers.entry(provider_id.clone()).or_default();
        provider.pending = Some(pending.clone());
        provider.needs_reauth = false;
        provider.last_error = None;
    }
    emit_status_changed(&app, paths.inner(), &state, &provider_id)?;
    spawn_device_poll(
        app.clone(),
        paths.inner().clone(),
        state.inner().inner.clone(),
        provider_id.clone(),
        config,
        pending,
    );
    state.snapshot(paths.inner(), Some(&provider_id))
}

#[tauri::command]
pub fn subscription_cancel_device_flow(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
    provider_id: Option<String>,
) -> CommandResult<SubscriptionStatus> {
    let provider_id = normalize_provider_id(provider_id.as_deref());
    state
        .inner
        .lock()
        .unwrap()
        .providers
        .entry(provider_id.clone())
        .or_default()
        .pending = None;
    if provider_id == XAI_SUBSCRIPTION_PROVIDER {
        clear_pending_xai_oauth(paths.inner());
    }
    emit_status_changed(&app, paths.inner(), &state, &provider_id)?;
    state.snapshot(paths.inner(), Some(&provider_id))
}

#[tauri::command]
pub async fn subscription_complete_manual_code(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
    provider_id: Option<String>,
    code: String,
    manual_exchange: Option<ManualCodeExchange>,
) -> CommandResult<SubscriptionStatus> {
    let provider_id = normalize_provider_id(provider_id.as_deref());
    if provider_id != XAI_SUBSCRIPTION_PROVIDER {
        return Err(CommandError::SubscriptionFailed(
            "Manual OAuth code entry is only supported for Grok Subscription.".to_string(),
        ));
    }
    let code = code.trim().to_string();
    if code.is_empty() {
        return Err(CommandError::SubscriptionFailed(
            "Paste the xAI authorization code first.".to_string(),
        ));
    }
    if secure_keyring::get(&credential_target(&provider_id))
        .ok()
        .flatten()
        .is_some()
    {
        clear_pending_xai_oauth(paths.inner());
        {
            let mut inner = state.inner.lock().unwrap();
            let provider = inner.providers.entry(provider_id.clone()).or_default();
            provider.connected = true;
            provider.needs_reauth = false;
            provider.last_error = None;
            provider.pending = None;
        }
        emit_status_changed(&app, paths.inner(), &state, &provider_id)?;
        return state.snapshot(paths.inner(), Some(&provider_id));
    }
    let pending = {
        let inner = state.inner.lock().unwrap();
        inner
            .providers
            .get(&provider_id)
            .and_then(|provider| provider.pending.clone())
            .or_else(|| load_pending_xai_oauth(paths.inner()))
            .or_else(|| manual_exchange.clone().map(pending_from_manual_exchange))
            .ok_or_else(|| {
                CommandError::SubscriptionFailed(
                    "No pending Grok Subscription OAuth login. Click Connect first.".to_string(),
                )
            })?
    };
    let token_endpoint = pending.manual_token_endpoint.clone().ok_or_else(|| {
        CommandError::SubscriptionFailed(
            "Pending Grok OAuth login is missing token endpoint.".to_string(),
        )
    })?;
    let redirect_uri = pending.manual_redirect_uri.clone().ok_or_else(|| {
        CommandError::SubscriptionFailed(
            "Pending Grok OAuth login is missing redirect URI.".to_string(),
        )
    })?;
    let code_verifier = pending.manual_code_verifier.clone().ok_or_else(|| {
        CommandError::SubscriptionFailed(
            "Pending Grok OAuth login is missing PKCE verifier.".to_string(),
        )
    })?;
    let config = subscription_provider_config(paths.inner(), &provider_id)?;
    let client = subscription_client()?;
    let tokens = match exchange_xai_authorization_code(
        &client,
        &config,
        &token_endpoint,
        &redirect_uri,
        &code_verifier,
        &code,
    )
    .await
    {
        Ok(tokens) => tokens,
        Err(error) if xai_code_already_used_error(&error) => {
            if secure_keyring::get(&credential_target(&provider_id))
                .ok()
                .flatten()
                .is_some()
            {
                clear_pending_xai_oauth(paths.inner());
                {
                    let mut inner = state.inner.lock().unwrap();
                    let provider = inner.providers.entry(provider_id.clone()).or_default();
                    provider.connected = true;
                    provider.needs_reauth = false;
                    provider.last_error = None;
                    provider.pending = None;
                }
                emit_status_changed(&app, paths.inner(), &state, &provider_id)?;
                return state.snapshot(paths.inner(), Some(&provider_id));
            }
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    persist_tokens(
        &app,
        paths.inner(),
        state.inner.clone(),
        &provider_id,
        tokens,
    )
    .map_err(CommandError::SubscriptionFailed)?;
    clear_pending_xai_oauth(paths.inner());
    emit_status_changed(&app, paths.inner(), &state, &provider_id)?;
    state.snapshot(paths.inner(), Some(&provider_id))
}

#[tauri::command]
pub fn subscription_disconnect(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
    provider_id: Option<String>,
) -> CommandResult<SubscriptionStatus> {
    let provider_id = normalize_provider_id(provider_id.as_deref());
    secure_keyring::delete(&credential_target(&provider_id)).map_err(|error| {
        CommandError::SubscriptionFailed(format!("delete refresh token: {error}"))
    })?;
    if provider_id == XAI_SUBSCRIPTION_PROVIDER {
        clear_pending_xai_oauth(paths.inner());
    }
    {
        let mut inner = state.inner.lock().unwrap();
        let provider = inner.providers.entry(provider_id.clone()).or_default();
        provider.connected = false;
        provider.needs_reauth = false;
        provider.last_error = None;
        provider.persistence_degraded = false;
        provider.pending = None;
        provider.access_token = None;
        provider.volatile_refresh_token = None;
    }
    emit_status_changed(&app, paths.inner(), &state, &provider_id)?;
    state.snapshot(paths.inner(), Some(&provider_id))
}

pub(crate) async fn subscription_access_token(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &SubscriptionState,
    provider_id: &str,
    force_refresh: bool,
) -> CommandResult<String> {
    let provider_id = normalize_provider_id(Some(provider_id));
    {
        let inner = state.inner.lock().unwrap();
        if !force_refresh {
            if let Some(cached) = inner
                .providers
                .get(&provider_id)
                .and_then(|provider| provider.access_token.as_ref())
            {
                if !cached.token.is_empty() && cached.expires_at_ms > now_ms() {
                    return Ok(cached.token.clone());
                }
            }
        }
    }

    let config = subscription_provider_config(paths, &provider_id)?;
    let refresh = {
        let inner = state.inner.lock().unwrap();
        inner
            .providers
            .get(&provider_id)
            .and_then(|provider| provider.volatile_refresh_token.clone())
    }
    .or_else(|| {
        secure_keyring::get(&credential_target(&provider_id))
            .ok()
            .flatten()
    });

    let Some(refresh) = refresh else {
        handle_subscription_unauthorized(app, paths, state, &provider_id)?;
        return Err(CommandError::SubscriptionFailed(format!(
            "{} is not connected.",
            config.label
        )));
    };

    let client = subscription_client()?;
    let mut request = client
        .post(&config.token_endpoint)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("user-agent", SUBSCRIPTION_USER_AGENT)
        .header("accept", "application/json, text/plain, */*")
        .header("accept-language", "en-US,en;q=0.9")
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh.as_str()),
            ("client_id", config.client_id.as_str()),
        ]);
    if provider_id == DEFAULT_SUBSCRIPTION_PROVIDER {
        request = request
            .header("origin", "https://chat.openai.com")
            .header("referer", "https://chat.openai.com/");
    }
    let response = request.send().await.map_err(|error| {
        CommandError::SubscriptionFailed(format!("refresh access token: {error}"))
    })?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        if status.as_u16() == 400 || status.as_u16() == 401 {
            handle_subscription_unauthorized(app, paths, state, &provider_id)?;
        }
        return Err(CommandError::SubscriptionFailed(format!(
            "refresh access token failed: HTTP {status}: {}",
            detail.chars().take(240).collect::<String>()
        )));
    }
    let tokens = response.json::<TokenResponse>().await.map_err(|error| {
        CommandError::SubscriptionFailed(format!("parse token response: {error}"))
    })?;
    let access_token = tokens.access_token.clone();
    persist_tokens(app, paths, state.inner.clone(), &provider_id, tokens)
        .map_err(CommandError::SubscriptionFailed)?;
    emit_status_changed(app, paths, state, &provider_id)?;
    Ok(access_token)
}

pub(crate) fn handle_subscription_unauthorized(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &SubscriptionState,
    provider_id: &str,
) -> CommandResult<()> {
    let provider_id = normalize_provider_id(Some(provider_id));
    let label = subscription_provider_config(paths, &provider_id)
        .map(|config| config.label)
        .unwrap_or_else(|_| provider_id.clone());
    mark_reauth_required(
        app,
        paths,
        state.inner.clone(),
        &provider_id,
        format!("Your {label} connection needs refreshing - please sign in again."),
    )
}

fn spawn_device_poll(
    app: AppHandle,
    paths: CodeDwellerPaths,
    state: Arc<Mutex<SubscriptionInner>>,
    provider_id: String,
    config: SubscriptionProviderConfig,
    pending: PendingAuthInternal,
) {
    async_runtime::spawn(async move {
        if let Err(error) = poll_for_authorization(
            &app,
            &paths,
            state.clone(),
            provider_id.clone(),
            config,
            pending,
        )
        .await
        {
            let _ = mark_reauth_required(&app, &paths, state, &provider_id, &error);
        }
    });
}

async fn start_xai_oauth_flow(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
    provider_id: String,
    config: SubscriptionProviderConfig,
    client: Client,
) -> CommandResult<SubscriptionStatus> {
    validate_xai_oauth_config(&config)?;
    let oauth = prepare_xai_oauth(&client, &config).await?;
    {
        let mut inner = state.inner.lock().unwrap();
        let provider = inner.providers.entry(provider_id.clone()).or_default();
        provider.pending = Some(oauth.pending.clone());
        provider.needs_reauth = false;
        provider.last_error = None;
    }
    persist_pending_xai_oauth(paths.inner(), &oauth.pending)
        .map_err(CommandError::SubscriptionFailed)?;
    emit_status_changed(&app, paths.inner(), &state, &provider_id)?;
    spawn_xai_oauth_callback(
        app.clone(),
        paths.inner().clone(),
        state.inner().inner.clone(),
        provider_id.clone(),
        config,
        oauth,
    );
    state.snapshot(paths.inner(), Some(&provider_id))
}

async fn prepare_xai_oauth(
    client: &Client,
    config: &SubscriptionProviderConfig,
) -> CommandResult<XaiOAuthStart> {
    let discovery = discover_xai_oauth(client, config).await?;
    let pkce = pkce_pair();
    let state = Uuid::new_v4().simple().to_string();
    let nonce = Uuid::new_v4().simple().to_string();
    let callback = start_xai_callback_server(state.clone()).await?;
    let authorize_endpoint = discovery.authorization_endpoint.as_str();
    let authorize_url = build_xai_authorize_url(
        authorize_endpoint,
        config,
        &callback.redirect_uri,
        &pkce.challenge,
        &state,
        &nonce,
    );
    let pending = PendingAuthInternal {
        device_auth_id: state,
        user_code: "Browser OAuth".to_string(),
        verification_uri: authorize_endpoint.to_string(),
        verification_uri_complete: authorize_url,
        expires_at_ms: now_ms() + config.default_expires_in_seconds * 1000,
        poll_interval_seconds: 1,
        nonce,
        manual_token_endpoint: Some(discovery.token_endpoint.clone()),
        manual_redirect_uri: Some(callback.redirect_uri.clone()),
        manual_code_verifier: Some(pkce.verifier.clone()),
    };
    Ok(XaiOAuthStart {
        pending,
        callback: callback.waiter,
        token_endpoint: discovery.token_endpoint,
        redirect_uri: callback.redirect_uri,
        code_verifier: pkce.verifier,
    })
}

async fn discover_xai_oauth(
    client: &Client,
    config: &SubscriptionProviderConfig,
) -> CommandResult<XaiDiscoveryResponse> {
    let discovery_url = config
        .discovery_endpoint
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            CommandError::SubscriptionFailed(
                "Grok Subscription OAuth config is missing discovery_endpoint".to_string(),
            )
        })?;
    let response = client
        .get(discovery_url)
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|error| {
            CommandError::SubscriptionFailed(format!("xAI OAuth discovery: {error}"))
        })?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        return Err(CommandError::SubscriptionFailed(format!(
            "xAI OAuth discovery failed: HTTP {status}: {}",
            detail.chars().take(240).collect::<String>()
        )));
    }
    let discovery = response
        .json::<XaiDiscoveryResponse>()
        .await
        .map_err(|error| {
            CommandError::SubscriptionFailed(format!("parse xAI OAuth discovery: {error}"))
        })?;
    validate_xai_endpoint(&discovery.authorization_endpoint)?;
    validate_xai_endpoint(&discovery.token_endpoint)?;
    Ok(discovery)
}

struct XaiCallbackServer {
    redirect_uri: String,
    waiter: XaiCallbackWaiter,
}

async fn start_xai_callback_server(expected_state: String) -> CommandResult<XaiCallbackServer> {
    let listener = match TcpListener::bind("127.0.0.1:56121").await {
        Ok(listener) => listener,
        Err(_) => TcpListener::bind("127.0.0.1:0").await.map_err(|error| {
            CommandError::SubscriptionFailed(format!("bind xAI OAuth callback: {error}"))
        })?,
    };
    let port = listener
        .local_addr()
        .map_err(|error| {
            CommandError::SubscriptionFailed(format!("read xAI OAuth callback address: {error}"))
        })?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let (sender, receiver) = oneshot::channel::<Result<XaiCallbackResult, String>>();
    async_runtime::spawn(async move {
        let result = wait_for_xai_callback(listener, expected_state).await;
        let _ = sender.send(result);
    });
    Ok(XaiCallbackServer {
        redirect_uri,
        waiter: XaiCallbackWaiter { receiver },
    })
}

async fn wait_for_xai_callback(
    listener: TcpListener,
    expected_state: String,
) -> Result<XaiCallbackResult, String> {
    let (mut stream, _) = listener
        .accept()
        .await
        .map_err(|error| format!("accept xAI OAuth callback: {error}"))?;
    let mut buffer = vec![0_u8; 8192];
    let read = stream
        .read(&mut buffer)
        .await
        .map_err(|error| format!("read xAI OAuth callback: {error}"))?;
    let request = String::from_utf8_lossy(&buffer[..read]);
    let first_line = request.lines().next().unwrap_or_default();
    let path = first_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| "invalid xAI OAuth callback request".to_string())?;
    let result = parse_xai_callback_path(path);
    let ok = result
        .as_ref()
        .ok()
        .and_then(|callback| callback.state.as_deref())
        .map(|state| state == expected_state)
        .unwrap_or(false);
    let response = if ok {
        "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\nconnection: close\r\n\r\n<html><body><h1>xAI authorization received.</h1>You can close this tab.</body></html>"
    } else {
        "HTTP/1.1 400 Bad Request\r\ncontent-type: text/html; charset=utf-8\r\nconnection: close\r\n\r\n<html><body><h1>xAI authorization failed.</h1>Please return to Code Dweller and try again.</body></html>"
    };
    let _ = stream.write_all(response.as_bytes()).await;
    let callback = result?;
    if callback.state.as_deref() != Some(expected_state.as_str()) {
        return Err("xAI authorization failed: state mismatch".to_string());
    }
    Ok(callback)
}

fn parse_xai_callback_path(path: &str) -> Result<XaiCallbackResult, String> {
    let url = reqwest::Url::parse(&format!("http://127.0.0.1{path}"))
        .map_err(|error| format!("parse xAI OAuth callback URL: {error}"))?;
    if url.path() != "/callback" {
        return Err("xAI OAuth callback used an unexpected path".to_string());
    }
    Ok(XaiCallbackResult {
        code: url
            .query_pairs()
            .find(|(key, _)| key == "code")
            .map(|(_, value)| value.into_owned()),
        state: url
            .query_pairs()
            .find(|(key, _)| key == "state")
            .map(|(_, value)| value.into_owned()),
        error: url
            .query_pairs()
            .find(|(key, _)| key == "error")
            .map(|(_, value)| value.into_owned()),
        error_description: url
            .query_pairs()
            .find(|(key, _)| key == "error_description")
            .map(|(_, value)| value.into_owned()),
    })
}

fn spawn_xai_oauth_callback(
    app: AppHandle,
    paths: CodeDwellerPaths,
    state: Arc<Mutex<SubscriptionInner>>,
    provider_id: String,
    config: SubscriptionProviderConfig,
    oauth: XaiOAuthStart,
) {
    async_runtime::spawn(async move {
        if let Err(error) = complete_xai_oauth_callback(
            &app,
            &paths,
            state.clone(),
            provider_id.clone(),
            config,
            oauth,
        )
        .await
        {
            clear_pending_xai_oauth(&paths);
            let _ = mark_reauth_required(&app, &paths, state, &provider_id, error);
        }
    });
}

async fn complete_xai_oauth_callback(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: Arc<Mutex<SubscriptionInner>>,
    provider_id: String,
    config: SubscriptionProviderConfig,
    oauth: XaiOAuthStart,
) -> Result<(), String> {
    let callback = tokio::time::timeout(
        Duration::from_secs(config.default_expires_in_seconds.max(60)),
        oauth.callback.receiver,
    )
    .await
    .map_err(|_| "Timed out waiting for xAI OAuth callback.".to_string())?
    .map_err(|_| {
        "xAI OAuth callback server stopped before authorization completed.".to_string()
    })??;
    if let Some(error) = callback.error {
        return Err(format!(
            "xAI authorization failed: {}",
            callback.error_description.unwrap_or(error)
        ));
    }
    let code = callback
        .code
        .ok_or_else(|| "xAI authorization failed: no authorization code returned".to_string())?;
    let client = subscription_client().map_err(|error| format!("{error:?}"))?;
    let tokens = exchange_xai_authorization_code(
        &client,
        &config,
        &oauth.token_endpoint,
        &oauth.redirect_uri,
        &oauth.code_verifier,
        &code,
    )
    .await
    .map_err(|error| format!("{error:?}"))?;
    persist_tokens(app, paths, state.clone(), &provider_id, tokens)?;
    clear_pending_xai_oauth(paths);
    emit_status_changed_for_inner(app, paths, &state, &provider_id)
        .map_err(|error| format!("{error:?}"))?;
    Ok(())
}

async fn exchange_xai_authorization_code(
    client: &Client,
    config: &SubscriptionProviderConfig,
    token_endpoint: &str,
    redirect_uri: &str,
    code_verifier: &str,
    code: &str,
) -> CommandResult<TokenResponse> {
    let response = client
        .post(token_endpoint)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", config.client_id.as_str()),
            ("code_verifier", code_verifier),
        ])
        .send()
        .await
        .map_err(|error| {
            CommandError::SubscriptionFailed(format!("xAI authorization code exchange: {error}"))
        })?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = redact_token_like_values(&response.text().await.unwrap_or_default());
        return Err(CommandError::SubscriptionFailed(format!(
            "xAI authorization code exchange failed: HTTP {status}: {}",
            detail.chars().take(240).collect::<String>()
        )));
    }
    response.json::<TokenResponse>().await.map_err(|error| {
        CommandError::SubscriptionFailed(format!("parse xAI token response: {error}"))
    })
}

async fn poll_for_authorization(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: Arc<Mutex<SubscriptionInner>>,
    provider_id: String,
    config: SubscriptionProviderConfig,
    pending: PendingAuthInternal,
) -> Result<(), String> {
    let client = subscription_client().map_err(|error| format!("{error:?}"))?;
    while now_ms() < pending.expires_at_ms {
        std::thread::sleep(Duration::from_secs(pending.poll_interval_seconds));
        if state
            .lock()
            .unwrap()
            .providers
            .get(&provider_id)
            .and_then(|provider| provider.pending.as_ref())
            .map(|current| current.nonce.as_str() != pending.nonce.as_str())
            .unwrap_or(true)
        {
            return Ok(());
        }
        let response = client
            .post(&config.token_poll_endpoint)
            .header("content-type", "application/json")
            .header("user-agent", SUBSCRIPTION_USER_AGENT)
            .header("accept", "application/json, text/plain, */*")
            .json(&json!({ "device_auth_id": pending.device_auth_id, "user_code": pending.user_code }))
            .send()
            .await
            .map_err(|error| format!("device token poll: {error}"))?;
        if response.status().as_u16() == 403 || response.status().as_u16() == 404 {
            continue;
        }
        if !response.status().is_success() {
            let status = response.status();
            let detail = response.text().await.unwrap_or_default();
            return Err(format!(
                "token poll failed: HTTP {status}: {}",
                detail.chars().take(240).collect::<String>()
            ));
        }
        let success = response
            .json::<DevicePollSuccessResponse>()
            .await
            .map_err(|error| format!("parse token poll: {error}"))?;
        let tokens = exchange_authorization_code(&client, &config, &success)
            .await
            .map_err(|error| format!("{error:?}"))?;
        persist_tokens(app, paths, state.clone(), &provider_id, tokens)?;
        emit_status_changed_for_inner(app, paths, &state, &provider_id)
            .map_err(|error| format!("{error:?}"))?;
        return Ok(());
    }
    Err("Device authorization timed out before sign-in completed.".to_string())
}

async fn exchange_authorization_code(
    client: &Client,
    config: &SubscriptionProviderConfig,
    success: &DevicePollSuccessResponse,
) -> CommandResult<TokenResponse> {
    let response = client
        .post(&config.token_endpoint)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("user-agent", SUBSCRIPTION_USER_AGENT)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", success.authorization_code.as_str()),
            ("redirect_uri", config.device_redirect_uri.as_str()),
            ("client_id", config.client_id.as_str()),
            ("code_verifier", success.code_verifier.as_str()),
        ])
        .send()
        .await
        .map_err(|error| {
            CommandError::SubscriptionFailed(format!("authorization code exchange: {error}"))
        })?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        return Err(CommandError::SubscriptionFailed(format!(
            "authorization code exchange failed: HTTP {status}: {}",
            detail.chars().take(240).collect::<String>()
        )));
    }
    response
        .json::<TokenResponse>()
        .await
        .map_err(|error| CommandError::SubscriptionFailed(format!("parse token response: {error}")))
}

fn persist_tokens(
    _app: &AppHandle,
    _paths: &CodeDwellerPaths,
    state: Arc<Mutex<SubscriptionInner>>,
    provider_id: &str,
    tokens: TokenResponse,
) -> Result<(), String> {
    let provider_id = normalize_provider_id(Some(provider_id));
    let expires_in = tokens.expires_in.unwrap_or(0);
    let ttl_ms = expires_in
        .saturating_mul(1000)
        .saturating_sub(ACCESS_TOKEN_SAFETY_WINDOW_MS);
    {
        let mut inner = state.lock().unwrap();
        let provider = inner.providers.entry(provider_id.clone()).or_default();
        provider.access_token = Some(CachedAccessToken {
            token: tokens.access_token,
            expires_at_ms: now_ms() + ttl_ms,
        });
        if let Some(refresh_token) = tokens.refresh_token.clone() {
            provider.volatile_refresh_token = Some(refresh_token);
        }
    }
    if let Some(refresh_token) = tokens.refresh_token {
        match secure_keyring::set(&credential_target(&provider_id), &refresh_token) {
            Ok(()) => {
                let mut inner = state.lock().unwrap();
                let provider = inner.providers.entry(provider_id.clone()).or_default();
                provider.volatile_refresh_token = None;
                provider.persistence_degraded = false;
            }
            Err(error) => {
                let mut inner = state.lock().unwrap();
                let provider = inner.providers.entry(provider_id.clone()).or_default();
                provider.persistence_degraded = true;
                provider.last_error = Some(format!("refresh token persistence failed: {error}"));
            }
        }
    }
    let mut inner = state.lock().unwrap();
    let provider = inner.providers.entry(provider_id).or_default();
    provider.connected = true;
    provider.needs_reauth = false;
    provider.pending = None;
    Ok(())
}

fn mark_reauth_required(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: Arc<Mutex<SubscriptionInner>>,
    provider_id: &str,
    message: impl Into<String>,
) -> CommandResult<()> {
    let provider_id = normalize_provider_id(Some(provider_id));
    let message = message.into();
    {
        let mut inner = state.lock().unwrap();
        let provider = inner.providers.entry(provider_id.clone()).or_default();
        provider.connected = false;
        provider.needs_reauth = true;
        provider.last_error = Some(message.clone());
        provider.access_token = None;
        provider.pending = None;
    }
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ErrorOccurred,
            payload: json!({
                "module": format!("{}Subscription", provider_id),
                "code": "subscription_reauth_required",
                "message": message,
                "stack": "",
                "reauth": {
                    "provider": provider_id,
                    "action": "startDeviceFlow"
                }
            }),
        },
    )?;
    emit_status_changed_for_inner(app, paths, &state, &provider_id)
}

fn emit_status_changed(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &SubscriptionState,
    provider_id: &str,
) -> CommandResult<()> {
    emit_status_changed_for_inner(app, paths, &state.inner, provider_id)
}

fn emit_status_changed_for_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &Arc<Mutex<SubscriptionInner>>,
    provider_id: &str,
) -> CommandResult<()> {
    let provider_id = normalize_provider_id(Some(provider_id));
    let config = load_subscription_config(paths).ok();
    let inner = state.lock().unwrap();
    let provider = inner
        .providers
        .get(&provider_id)
        .cloned()
        .unwrap_or_default();
    let status = status_from_inner(paths, &provider_id, &provider, config.as_ref());
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::SubscriptionStatusChanged,
            payload: serde_json::to_value(status).map_err(|error| {
                CommandError::SubscriptionFailed(format!("serialize status event: {error}"))
            })?,
        },
    )
}

fn status_from_inner(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    inner: &ProviderSubscriptionInner,
    config: Option<&SubscriptionConfigLoad>,
) -> SubscriptionStatus {
    let provider_config = config.and_then(|config| config.providers.get(provider_id));
    SubscriptionStatus {
        chunk: "T-19",
        data_root: paths.data_root.to_string_lossy().to_string(),
        provider_id: provider_id.to_string(),
        provider_label: provider_config
            .map(|config| config.label.clone())
            .unwrap_or_else(|| provider_id.to_string()),
        connected: inner.connected,
        pending_auth: inner.pending.is_some(),
        needs_reauth: inner.needs_reauth,
        last_error: inner.last_error.clone(),
        persistence_degraded: inner.persistence_degraded,
        access_token_cached: inner
            .access_token
            .as_ref()
            .is_some_and(|cached| !cached.token.is_empty() && cached.expires_at_ms > now_ms()),
        pending: inner
            .pending
            .as_ref()
            .map(|pending| SubscriptionPendingStatus {
                user_code: pending.user_code.clone(),
                verification_uri: pending.verification_uri.clone(),
                verification_uri_complete: pending.verification_uri_complete.clone(),
                expires_at: ms_to_rfc3339(pending.expires_at_ms),
                manual_exchange: match (
                    pending.manual_token_endpoint.clone(),
                    pending.manual_redirect_uri.clone(),
                    pending.manual_code_verifier.clone(),
                ) {
                    (Some(token_endpoint), Some(redirect_uri), Some(code_verifier)) => {
                        Some(ManualCodeExchange {
                            token_endpoint,
                            redirect_uri,
                            code_verifier,
                        })
                    }
                    _ => None,
                },
            }),
        config_source: config
            .map(|config| config.source.clone())
            .unwrap_or_else(|| "unavailable".to_string()),
        responses_endpoint: provider_config.map(|config| config.responses_endpoint.clone()),
        default_model: provider_config.map(|config| config.default_model.clone()),
        model_count: config
            .and_then(|config| config.providers.get(provider_id))
            .map(|config| config.available_models.len())
            .unwrap_or_default(),
        timestamp: now(),
    }
}

fn load_subscription_config(paths: &CodeDwellerPaths) -> CommandResult<SubscriptionConfigLoad> {
    ensure_subscription_oauth_cache(paths)?;
    let cached = paths.config.join(OAUTH_CONFIG_FILE);
    if let Ok(raw) = fs::read_to_string(&cached) {
        if let Ok(config) = parse_subscription_config(&raw, "data-root") {
            return Ok(config);
        }
    }
    parse_subscription_config(BUNDLED_OAUTH_PROVIDERS, "bundled")
}

fn ensure_subscription_oauth_cache(paths: &CodeDwellerPaths) -> CommandResult<()> {
    fs::create_dir_all(&paths.config).map_err(|error| {
        CommandError::SubscriptionFailed(format!("create oauth config cache dir: {error}"))
    })?;
    let cache_path = paths.config.join(OAUTH_CONFIG_FILE);
    if let Ok(raw) = fs::read_to_string(&cache_path) {
        if parse_subscription_config(&raw, "data-root").is_ok() {
            if let Some(merged) =
                merge_bundled_oauth_providers(&raw).map_err(CommandError::SubscriptionFailed)?
            {
                fs::write(&cache_path, merged).map_err(|error| {
                    CommandError::SubscriptionFailed(format!(
                        "update oauth config cache providers: {error}"
                    ))
                })?;
            }
            return Ok(());
        }
    }
    parse_subscription_config(BUNDLED_OAUTH_PROVIDERS, "bundled")?;
    fs::write(&cache_path, BUNDLED_OAUTH_PROVIDERS).map_err(|error| {
        CommandError::SubscriptionFailed(format!("write oauth config cache: {error}"))
    })
}

/// Reconcile a cached data-root oauth-providers.json with the repo-bundled
/// catalog. Shared by the subscription and frontier cache loaders (both read
/// the same file). A cached provider block is replaced when:
/// - it is missing entirely (a newly added provider), or
/// - its `catalog_version` is behind the bundled block's (CATALOG-VERSION-001:
///   without this, an existing cache kept a provider's stale model list
///   forever — user-visible as old ChatGPT models next to fresh Grok models),
///   or
/// - it is the xai provider and structurally broken (legacy repair heuristic
///   for caches written before the xai config stabilized).
/// Blocks whose bundled catalog_version is unchanged are left untouched, so
/// deliberate user edits survive until the bundled catalog is actually bumped.
pub(crate) fn merge_bundled_oauth_providers(raw: &str) -> Result<Option<String>, String> {
    let mut cached = serde_json::from_str::<Value>(raw)
        .map_err(|error| format!("parse oauth-providers.json: {error}"))?;
    let bundled = serde_json::from_str::<Value>(BUNDLED_OAUTH_PROVIDERS)
        .map_err(|error| format!("parse bundled oauth-providers.json: {error}"))?;
    let cached_providers = cached
        .get_mut("providers")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "oauth-providers.json missing providers object".to_string())?;
    let bundled_providers = bundled
        .get("providers")
        .and_then(Value::as_object)
        .ok_or_else(|| "bundled oauth-providers.json missing providers object".to_string())?;
    let mut changed = false;
    for (provider_id, provider) in bundled_providers {
        let supersedes = match cached_providers.get(provider_id) {
            None => true,
            Some(cached_provider) => {
                oauth_catalog_version(provider) > oauth_catalog_version(cached_provider)
                    || (provider_id == XAI_SUBSCRIPTION_PROVIDER
                        && is_incomplete_xai_oauth_provider(cached_provider))
            }
        };
        if supersedes {
            cached_providers.insert(provider_id.clone(), provider.clone());
            changed = true;
        }
    }
    if changed {
        serde_json::to_string_pretty(&cached)
            .map(Some)
            .map_err(|error| format!("serialize oauth-providers.json: {error}"))
    } else {
        Ok(None)
    }
}

/// Caches written before CATALOG-VERSION-001 have no `catalog_version` field;
/// they read as 0 so any versioned bundled block supersedes them once.
fn oauth_catalog_version(provider: &Value) -> u64 {
    provider
        .get("catalog_version")
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn is_incomplete_xai_oauth_provider(provider: &Value) -> bool {
    [
        "client_id",
        "scope",
        "discovery_endpoint",
        "responses_endpoint",
        "default_model",
    ]
    .iter()
    .any(|field| {
        provider
            .get(*field)
            .and_then(Value::as_str)
            .map(|value| value.trim().is_empty())
            .unwrap_or(true)
    }) || provider
        .get("available_models")
        .and_then(Value::as_array)
        .map(|models| models.is_empty())
        .unwrap_or(true)
        || provider
            .get("authorization_endpoint")
            .and_then(Value::as_str)
            .is_some_and(|value| value.ends_with("/oauth2/auth"))
        || provider
            .get("default_expires_in_seconds")
            .and_then(Value::as_u64)
            .is_some_and(|value| value < 900)
}

fn parse_subscription_config(raw: &str, source: &str) -> CommandResult<SubscriptionConfigLoad> {
    let parsed = serde_json::from_str::<OAuthProvidersFile>(raw).map_err(|error| {
        CommandError::SubscriptionFailed(format!("parse oauth-providers.json: {error}"))
    })?;
    let chatgpt = parsed
        .providers
        .get(DEFAULT_SUBSCRIPTION_PROVIDER)
        .ok_or_else(|| {
            CommandError::SubscriptionFailed(
                "oauth-providers.json missing chatgpt provider".to_string(),
            )
        })?;
    if chatgpt.available_models.is_empty() {
        return Err(CommandError::SubscriptionFailed(
            "oauth-providers.json chatgpt provider has no available models".to_string(),
        ));
    }
    Ok(SubscriptionConfigLoad {
        providers: parsed.providers,
        source: source.to_string(),
    })
}

fn subscription_provider_config(
    paths: &CodeDwellerPaths,
    provider_id: &str,
) -> CommandResult<SubscriptionProviderConfig> {
    let provider_id = normalize_provider_id(Some(provider_id));
    load_subscription_config(paths)?
        .providers
        .get(&provider_id)
        .cloned()
        .ok_or_else(|| {
            CommandError::SubscriptionFailed(format!(
                "oauth-providers.json missing {provider_id} provider"
            ))
        })
}

fn validate_device_flow_config(config: &SubscriptionProviderConfig) -> CommandResult<()> {
    let missing = [
        ("client_id", config.client_id.as_str()),
        (
            "device_authorization_endpoint",
            config.device_authorization_endpoint.as_str(),
        ),
        ("token_poll_endpoint", config.token_poll_endpoint.as_str()),
        ("token_endpoint", config.token_endpoint.as_str()),
        ("device_redirect_uri", config.device_redirect_uri.as_str()),
        ("verification_uri", config.verification_uri.as_str()),
    ]
    .iter()
    .filter_map(|(field, value)| value.trim().is_empty().then_some(*field))
    .collect::<Vec<_>>();
    if missing.is_empty() {
        return Ok(());
    }
    Err(CommandError::SubscriptionFailed(format!(
        "{} OAuth is not configured yet. Missing: {}",
        config.label,
        missing.join(", ")
    )))
}

fn validate_xai_oauth_config(config: &SubscriptionProviderConfig) -> CommandResult<()> {
    let missing = [
        ("client_id", config.client_id.as_str()),
        ("scope", config.scope.as_str()),
        (
            "discovery_endpoint",
            config.discovery_endpoint.as_deref().unwrap_or_default(),
        ),
        ("responses_endpoint", config.responses_endpoint.as_str()),
        ("default_model", config.default_model.as_str()),
    ]
    .iter()
    .filter_map(|(field, value)| value.trim().is_empty().then_some(*field))
    .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(CommandError::SubscriptionFailed(format!(
            "{} OAuth is not configured yet. Missing: {}",
            config.label,
            missing.join(", ")
        )));
    }
    if config.available_models.is_empty() {
        return Err(CommandError::SubscriptionFailed(format!(
            "{} OAuth config has no available models",
            config.label
        )));
    }
    Ok(())
}

fn validate_xai_endpoint(url: &str) -> CommandResult<()> {
    let parsed = reqwest::Url::parse(url).map_err(|error| {
        CommandError::SubscriptionFailed(format!("invalid xAI OAuth endpoint: {error}"))
    })?;
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if parsed.scheme() == "https" && (host == "x.ai" || host.ends_with(".x.ai")) {
        return Ok(());
    }
    Err(CommandError::SubscriptionFailed(format!(
        "xAI OAuth discovery returned an unexpected endpoint: {url}"
    )))
}

fn pkce_pair() -> PkcePair {
    let verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    PkcePair {
        verifier,
        challenge,
    }
}

fn build_xai_authorize_url(
    authorization_endpoint: &str,
    config: &SubscriptionProviderConfig,
    redirect_uri: &str,
    code_challenge: &str,
    state: &str,
    nonce: &str,
) -> String {
    let mut url = reqwest::Url::parse(authorization_endpoint)
        .unwrap_or_else(|_| reqwest::Url::parse("https://auth.x.ai/oauth2/auth").unwrap());
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", config.client_id.as_str())
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("scope", config.scope.as_str())
        .append_pair("code_challenge", code_challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", state)
        .append_pair("nonce", nonce);
    url.to_string()
}

fn redact_token_like_values(value: &str) -> String {
    value
        .replace("access_token", "access_token_redacted")
        .replace("refresh_token", "refresh_token_redacted")
        .replace("id_token", "id_token_redacted")
}

fn xai_code_already_used_error(error: &CommandError) -> bool {
    let message = format!("{error:?}").to_ascii_lowercase();
    message.contains("invalid_grant") && message.contains("already been used")
}

fn persist_pending_xai_oauth(
    paths: &CodeDwellerPaths,
    pending: &PendingAuthInternal,
) -> Result<(), String> {
    let Some(token_endpoint) = pending.manual_token_endpoint.clone() else {
        return Ok(());
    };
    let Some(redirect_uri) = pending.manual_redirect_uri.clone() else {
        return Ok(());
    };
    let Some(code_verifier) = pending.manual_code_verifier.clone() else {
        return Ok(());
    };
    let persisted = PersistedPendingAuth {
        expires_at_ms: pending.expires_at_ms,
        token_endpoint,
        redirect_uri,
        code_verifier,
    };
    let raw = serde_json::to_string(&persisted)
        .map_err(|error| format!("serialize pending xAI OAuth state: {error}"))?;
    let keyring_result =
        secure_keyring::set(&pending_credential_target(XAI_SUBSCRIPTION_PROVIDER), &raw)
            .map_err(|error| format!("persist pending xAI OAuth state: {error}"));
    fs::create_dir_all(&paths.config)
        .map_err(|error| format!("create pending xAI OAuth dir: {error}"))?;
    fs::write(paths.config.join(PENDING_XAI_OAUTH_FILE), &raw)
        .map_err(|error| format!("write pending xAI OAuth state: {error}"))?;
    keyring_result.or(Ok(()))
}

fn load_pending_xai_oauth(paths: &CodeDwellerPaths) -> Option<PendingAuthInternal> {
    let raw = secure_keyring::get(&pending_credential_target(XAI_SUBSCRIPTION_PROVIDER))
        .ok()
        .flatten()
        .or_else(|| fs::read_to_string(paths.config.join(PENDING_XAI_OAUTH_FILE)).ok())?;
    let pending = serde_json::from_str::<PersistedPendingAuth>(&raw).ok()?;
    if pending.expires_at_ms <= now_ms() {
        clear_pending_xai_oauth(paths);
        return None;
    }
    Some(PendingAuthInternal {
        device_auth_id: "persisted-xai-oauth".to_string(),
        user_code: "Browser OAuth".to_string(),
        verification_uri: "https://auth.x.ai".to_string(),
        verification_uri_complete: "https://auth.x.ai".to_string(),
        expires_at_ms: pending.expires_at_ms,
        poll_interval_seconds: 1,
        nonce: "persisted-xai-oauth".to_string(),
        manual_token_endpoint: Some(pending.token_endpoint),
        manual_redirect_uri: Some(pending.redirect_uri),
        manual_code_verifier: Some(pending.code_verifier),
    })
}

fn pending_from_manual_exchange(exchange: ManualCodeExchange) -> PendingAuthInternal {
    PendingAuthInternal {
        device_auth_id: "manual-xai-oauth".to_string(),
        user_code: "Browser OAuth".to_string(),
        verification_uri: "https://auth.x.ai".to_string(),
        verification_uri_complete: "https://auth.x.ai".to_string(),
        expires_at_ms: now_ms() + 15 * 60 * 1000,
        poll_interval_seconds: 1,
        nonce: "manual-xai-oauth".to_string(),
        manual_token_endpoint: Some(exchange.token_endpoint),
        manual_redirect_uri: Some(exchange.redirect_uri),
        manual_code_verifier: Some(exchange.code_verifier),
    }
}

fn clear_pending_xai_oauth(paths: &CodeDwellerPaths) {
    let _ = secure_keyring::delete(&pending_credential_target(XAI_SUBSCRIPTION_PROVIDER));
    let _ = fs::remove_file(paths.config.join(PENDING_XAI_OAUTH_FILE));
}

fn normalize_provider_id(provider_id: Option<&str>) -> String {
    let trimmed = provider_id.unwrap_or(DEFAULT_SUBSCRIPTION_PROVIDER).trim();
    if trimmed.is_empty() {
        DEFAULT_SUBSCRIPTION_PROVIDER.to_string()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn credential_target(provider_id: &str) -> String {
    match normalize_provider_id(Some(provider_id)).as_str() {
        "chatgpt" => "CodeDweller_Subscription_ChatGPT".to_string(),
        "xai" => "CodeDweller_Subscription_XAI".to_string(),
        other => format!("CodeDweller_Subscription_{other}"),
    }
}

fn pending_credential_target(provider_id: &str) -> String {
    format!("{}_Pending", credential_target(provider_id))
}

fn subscription_client() -> CommandResult<Client> {
    Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|error| {
            CommandError::SubscriptionFailed(format!("create subscription client: {error}"))
        })
}

fn json_number_or_string(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|raw| raw.parse::<u64>().ok()))
}

fn encode_query_component(value: &str) -> String {
    value
        .bytes()
        .flat_map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                vec![byte as char]
            }
            _ => format!("%{byte:02X}").chars().collect(),
        })
        .collect()
}

fn now() -> String {
    Local::now().to_rfc3339()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn ms_to_rfc3339(ms: u64) -> String {
    let seconds = (ms / 1000) as i64;
    let nanos = ((ms % 1000) * 1_000_000) as u32;
    chrono::DateTime::<chrono::Utc>::from_timestamp(seconds, nanos)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339()
}

// CATALOG-VERSION-001 contracts: the cached data-root oauth-providers.json
// self-heals against the bundled catalog for EVERY provider, keyed on the
// per-provider catalog_version, while unchanged versions preserve user edits.
#[cfg(test)]
mod tests {
    use super::*;

    fn bundled_value() -> Value {
        serde_json::from_str::<Value>(BUNDLED_OAUTH_PROVIDERS).unwrap()
    }

    fn cache_with_providers(mutate: impl FnOnce(&mut serde_json::Map<String, Value>)) -> String {
        let mut cached = bundled_value();
        mutate(
            cached
                .get_mut("providers")
                .unwrap()
                .as_object_mut()
                .unwrap(),
        );
        serde_json::to_string_pretty(&cached).unwrap()
    }

    #[test]
    fn bundled_providers_all_carry_a_catalog_version() {
        let bundled = bundled_value();
        for (provider_id, provider) in bundled.get("providers").unwrap().as_object().unwrap() {
            assert!(
                oauth_catalog_version(provider) >= 1,
                "bundled provider {provider_id} must declare catalog_version >= 1 so \
                 pre-versioning caches (version 0) self-heal"
            );
        }
    }

    #[test]
    fn missing_provider_is_added_from_bundled() {
        let raw = cache_with_providers(|providers| {
            providers.remove(XAI_SUBSCRIPTION_PROVIDER);
        });
        let merged = merge_bundled_oauth_providers(&raw)
            .unwrap()
            .expect("merge writes");
        let merged = serde_json::from_str::<Value>(&merged).unwrap();
        assert!(merged["providers"].get(XAI_SUBSCRIPTION_PROVIDER).is_some());
    }

    #[test]
    fn stale_versionless_provider_is_replaced_with_bundled_block() {
        // A cache written before CATALOG-VERSION-001: no catalog_version field
        // and an outdated model list. Every provider must heal, not just xai.
        let raw = cache_with_providers(|providers| {
            let chatgpt = providers
                .get_mut("chatgpt")
                .unwrap()
                .as_object_mut()
                .unwrap();
            chatgpt.remove("catalog_version");
            chatgpt.insert(
                "available_models".to_string(),
                serde_json::json!([
                    { "id": "gpt-4o", "label": "GPT-4o", "context_window": 128000 }
                ]),
            );
        });
        let merged = merge_bundled_oauth_providers(&raw)
            .unwrap()
            .expect("merge writes");
        let merged = serde_json::from_str::<Value>(&merged).unwrap();
        let models = merged["providers"]["chatgpt"]["available_models"]
            .as_array()
            .unwrap();
        assert!(models.iter().any(|model| model["id"] == "gpt-5.6-sol"));
        assert!(!models.iter().any(|model| model["id"] == "gpt-4o"));
        assert!(oauth_catalog_version(&merged["providers"]["chatgpt"]) >= 1);
    }

    #[test]
    fn current_version_preserves_user_edits() {
        // Same catalog_version as bundled: a deliberate user edit to the model
        // list must survive the merge (no rewrite at all).
        let raw = cache_with_providers(|providers| {
            let chatgpt = providers
                .get_mut("chatgpt")
                .unwrap()
                .as_object_mut()
                .unwrap();
            chatgpt.insert(
                "available_models".to_string(),
                serde_json::json!([
                    { "id": "my-custom-route", "label": "Custom", "context_window": 32000 }
                ]),
            );
        });
        assert_eq!(merge_bundled_oauth_providers(&raw).unwrap(), None);
    }

    #[test]
    fn structurally_broken_xai_is_repaired_even_at_current_version() {
        let raw = cache_with_providers(|providers| {
            let xai = providers
                .get_mut(XAI_SUBSCRIPTION_PROVIDER)
                .unwrap()
                .as_object_mut()
                .unwrap();
            xai.insert("client_id".to_string(), Value::String(String::new()));
        });
        let merged = merge_bundled_oauth_providers(&raw)
            .unwrap()
            .expect("merge writes");
        let merged = serde_json::from_str::<Value>(&merged).unwrap();
        assert_ne!(
            merged["providers"][XAI_SUBSCRIPTION_PROVIDER]["client_id"],
            ""
        );
    }
}
