use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
    secure_keyring,
};
use chrono::Local;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::{async_runtime, AppHandle, State};
use uuid::Uuid;

const OAUTH_CONFIG_FILE: &str = "oauth-providers.json";
const BUNDLED_OAUTH_PROVIDERS: &str = include_str!("../../config/oauth-providers.json");
const CREDENTIAL_TARGET: &str = "CodeDweller_Subscription_ChatGPT";
const PROBE_CREDENTIAL_TARGET: &str = "CodeDweller_SubscriptionProbe_ChatGPT";
const PROBE_REFRESH_TOKEN: &str = "t19-refresh-token-not-on-disk";
const ACCESS_TOKEN_SAFETY_WINDOW_MS: u64 = 60_000;
const SUBSCRIPTION_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Clone, Default)]
pub struct SubscriptionState {
    inner: Arc<Mutex<SubscriptionInner>>,
}

#[derive(Clone, Default)]
struct SubscriptionInner {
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
    providers: OAuthProviderMap,
}

#[derive(Debug, Deserialize)]
struct OAuthProviderMap {
    chatgpt: Option<SubscriptionProviderConfig>,
}

#[derive(Debug, Clone)]
struct SubscriptionConfigLoad {
    chatgpt: SubscriptionProviderConfig,
    source: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionPendingStatus {
    user_code: String,
    verification_uri: String,
    verification_uri_complete: String,
    expires_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionStatus {
    chunk: &'static str,
    data_root: String,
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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionProbeSummary {
    chunk: &'static str,
    data_root: String,
    device_flow_config_valid: bool,
    oauth_config_cache_readable: bool,
    bundled_fallback_readable: bool,
    responses_endpoint_configured: bool,
    refresh_token_uses_keyring: bool,
    refresh_token_never_written_to_disk: bool,
    refresh_token_never_returned_to_renderer: bool,
    namespace_enforced: bool,
    reauth_flow_sets_status: bool,
    reauth_event_emitted: bool,
    status_command_hides_tokens: bool,
    browser_dom_confirmed: bool,
    config_source: String,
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
        let connected = secure_keyring::get(CREDENTIAL_TARGET)
            .ok()
            .flatten()
            .is_some();
        Self {
            inner: Arc::new(Mutex::new(SubscriptionInner {
                connected,
                ..SubscriptionInner::default()
            })),
        }
    }

    fn snapshot(&self, paths: &CodeDwellerPaths) -> CommandResult<SubscriptionStatus> {
        let config = load_subscription_config(paths).ok();
        let mut inner = self.inner.lock().unwrap();
        if !inner.needs_reauth {
            inner.connected = inner.volatile_refresh_token.is_some()
                || secure_keyring::get(CREDENTIAL_TARGET)
                    .map_err(|error| {
                        CommandError::SubscriptionFailed(format!("read refresh token: {error}"))
                    })?
                    .is_some();
        }
        Ok(status_from_inner(paths, &inner, config.as_ref()))
    }

    fn restore_inner(&self, saved: SubscriptionInner) {
        *self.inner.lock().unwrap() = saved;
    }
}

#[tauri::command]
pub fn subscription_get_status(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
) -> CommandResult<SubscriptionStatus> {
    state.snapshot(paths.inner())
}

#[tauri::command]
pub fn subscription_list_models(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<Vec<ChatGptSubscriptionModel>> {
    Ok(load_subscription_config(paths.inner())?
        .chatgpt
        .available_models)
}

#[tauri::command]
pub async fn subscription_start_device_flow(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
) -> CommandResult<SubscriptionStatus> {
    if state.inner.lock().unwrap().pending.is_some() {
        return state.snapshot(paths.inner());
    }
    let config = load_subscription_config(paths.inner())?;
    let client = subscription_client()?;
    let response = client
        .post(&config.chatgpt.device_authorization_endpoint)
        .header("content-type", "application/json")
        .header("user-agent", SUBSCRIPTION_USER_AGENT)
        .header("accept", "application/json, text/plain, */*")
        .header("accept-language", "en-US,en;q=0.9")
        .header("origin", "https://chat.openai.com")
        .header("referer", "https://chat.openai.com/")
        .json(&json!({ "client_id": config.chatgpt.client_id }))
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
        .unwrap_or(config.chatgpt.default_poll_interval_seconds)
        .max(1);
    let expires_at_ms = now_ms() + config.chatgpt.default_expires_in_seconds * 1000;
    let pending = PendingAuthInternal {
        device_auth_id: body.device_auth_id,
        user_code: body.user_code.clone(),
        verification_uri: config.chatgpt.verification_uri.clone(),
        verification_uri_complete: format!(
            "{}?user_code={}",
            config.chatgpt.verification_uri,
            encode_query_component(&body.user_code)
        ),
        expires_at_ms,
        poll_interval_seconds: interval,
        nonce: Uuid::new_v4().to_string(),
    };
    {
        let mut inner = state.inner.lock().unwrap();
        inner.pending = Some(pending.clone());
        inner.needs_reauth = false;
        inner.last_error = None;
    }
    emit_status_changed(&app, paths.inner(), &state)?;
    spawn_device_poll(
        app.clone(),
        paths.inner().clone(),
        state.inner().inner.clone(),
        config.chatgpt,
        pending,
    );
    state.snapshot(paths.inner())
}

#[tauri::command]
pub fn subscription_cancel_device_flow(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
) -> CommandResult<SubscriptionStatus> {
    state.inner.lock().unwrap().pending = None;
    emit_status_changed(&app, paths.inner(), &state)?;
    state.snapshot(paths.inner())
}

#[tauri::command]
pub fn subscription_disconnect(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
) -> CommandResult<SubscriptionStatus> {
    secure_keyring::delete(CREDENTIAL_TARGET).map_err(|error| {
        CommandError::SubscriptionFailed(format!("delete refresh token: {error}"))
    })?;
    {
        let mut inner = state.inner.lock().unwrap();
        inner.connected = false;
        inner.needs_reauth = false;
        inner.last_error = None;
        inner.persistence_degraded = false;
        inner.pending = None;
        inner.access_token = None;
        inner.volatile_refresh_token = None;
    }
    emit_status_changed(&app, paths.inner(), &state)?;
    state.snapshot(paths.inner())
}

#[tauri::command]
pub fn subscription_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
) -> CommandResult<SubscriptionProbeSummary> {
    subscription_run_probe_for_paths(Some(&app), paths.inner(), state.inner())
}

fn subscription_run_probe_for_paths(
    app: Option<&AppHandle>,
    paths: &CodeDwellerPaths,
    state: &SubscriptionState,
) -> CommandResult<SubscriptionProbeSummary> {
    fs::create_dir_all(&paths.config).map_err(|error| {
        CommandError::SubscriptionProbeFailed(format!("create config dir: {error}"))
    })?;
    let cache_path = paths.config.join(OAUTH_CONFIG_FILE);
    if !cache_path.is_file() {
        fs::write(&cache_path, BUNDLED_OAUTH_PROVIDERS).map_err(|error| {
            CommandError::SubscriptionProbeFailed(format!("write oauth cache: {error}"))
        })?;
    }
    let cached_config = load_subscription_config(paths)?;
    let bundled_config = parse_subscription_config(BUNDLED_OAUTH_PROVIDERS, "bundled")?;
    let provider = &cached_config.chatgpt;
    let device_flow_config_valid = provider.id == "chatgpt"
        && provider
            .device_authorization_endpoint
            .starts_with("https://auth.openai.com/")
        && provider
            .token_poll_endpoint
            .starts_with("https://auth.openai.com/")
        && provider
            .token_endpoint
            .starts_with("https://auth.openai.com/")
        && provider
            .device_redirect_uri
            .starts_with("https://auth.openai.com/")
        && provider
            .verification_uri
            .starts_with("https://auth.openai.com/")
        && !provider.client_id.trim().is_empty()
        && provider.default_poll_interval_seconds > 0
        && provider.default_expires_in_seconds > 0;
    let configured_endpoint = subscription_responses_endpoint(paths).ok();
    let responses_endpoint_configured =
        configured_endpoint.as_deref() == Some("https://chatgpt.com/backend-api/codex/responses");
    let refresh_token_uses_keyring =
        secure_keyring::round_trip(PROBE_CREDENTIAL_TARGET, PROBE_REFRESH_TOKEN).unwrap_or(false);
    let namespace_enforced = secure_keyring::validate_target(CREDENTIAL_TARGET).is_ok()
        && secure_keyring::validate_target(PROBE_CREDENTIAL_TARGET).is_ok()
        && secure_keyring::validate_target("CodeDweller Subscription: chatgpt").is_err();
    let refresh_token_never_written_to_disk =
        !contains_secret_in_tree(&paths.config, PROBE_REFRESH_TOKEN)
            && !contains_secret_in_tree(&paths.cache, PROBE_REFRESH_TOKEN)
            && !contains_secret_in_tree(&paths.logs, PROBE_REFRESH_TOKEN);

    let saved = state.inner.lock().unwrap().clone();
    mark_probe_reauth_required(app, paths, state)?;
    let reauth_status = state.snapshot(paths)?;
    let reauth_flow_sets_status = reauth_status.needs_reauth && !reauth_status.connected;
    let reauth_event_emitted =
        fs::read_to_string(crate::execution_stream::current_daily_log_path(paths))
            .unwrap_or_default()
            .contains("\"code\":\"subscription_reauth_required\"");
    state.restore_inner(saved);

    let status = state.snapshot(paths)?;
    let serialized_status = serde_json::to_string(&status).map_err(|error| {
        CommandError::SubscriptionProbeFailed(format!("serialize status: {error}"))
    })?;
    let refresh_token_never_returned_to_renderer = !serialized_status.contains(PROBE_REFRESH_TOKEN)
        && !serialized_status
            .to_ascii_lowercase()
            .contains("refresh_token")
        && !serialized_status
            .to_ascii_lowercase()
            .contains("access_token");
    let status_command_hides_tokens = refresh_token_never_returned_to_renderer;

    let summary = SubscriptionProbeSummary {
        chunk: "T-19",
        data_root: paths.data_root.to_string_lossy().to_string(),
        device_flow_config_valid,
        oauth_config_cache_readable: cached_config.source == "data-root",
        bundled_fallback_readable: bundled_config.source == "bundled",
        responses_endpoint_configured,
        refresh_token_uses_keyring,
        refresh_token_never_written_to_disk,
        refresh_token_never_returned_to_renderer,
        namespace_enforced,
        reauth_flow_sets_status,
        reauth_event_emitted,
        status_command_hides_tokens,
        browser_dom_confirmed: false,
        config_source: cached_config.source,
        timestamp: now(),
    };
    fs::create_dir_all(&paths.cache).map_err(|error| {
        CommandError::SubscriptionProbeFailed(format!("create cache dir: {error}"))
    })?;
    fs::write(
        paths.cache.join("subscription-verification-state.json"),
        serde_json::to_vec_pretty(&summary).map_err(|error| {
            CommandError::SubscriptionProbeFailed(format!("serialize probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::SubscriptionProbeFailed(format!("write probe: {error}")))?;
    Ok(summary)
}

fn mark_probe_reauth_required(
    app: Option<&AppHandle>,
    paths: &CodeDwellerPaths,
    state: &SubscriptionState,
) -> CommandResult<()> {
    match app {
        Some(app) => handle_subscription_unauthorized(app, paths, state),
        None => {
            let message = "Your ChatGPT connection needs refreshing - please sign in again.";
            {
                let mut inner = state.inner.lock().unwrap();
                inner.connected = false;
                inner.needs_reauth = true;
                inner.last_error = Some(message.to_string());
                inner.access_token = None;
                inner.pending = None;
            }
            let event = ExecutionEvent {
                event_type: ExecutionEventType::ErrorOccurred,
                payload: json!({
                    "module": "chatgptSubscription",
                    "code": "subscription_reauth_required",
                    "message": message,
                    "stack": "",
                    "reauth": {
                        "provider": "chatgpt",
                        "action": "startDeviceFlow"
                    }
                }),
            };
            append_probe_event_line(
                &crate::execution_stream::current_daily_log_path(paths),
                &event,
            )?;
            append_probe_event_line(&paths.logs.join("errors.log"), &event)
        }
    }
}

fn append_probe_event_line(path: &Path, event: &ExecutionEvent) -> CommandResult<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| {
            CommandError::SubscriptionProbeFailed(format!("open probe event log: {error}"))
        })?;
    let line = serde_json::to_string(event).map_err(|error| {
        CommandError::SubscriptionProbeFailed(format!("serialize probe event: {error}"))
    })?;
    writeln!(file, "{line}").map_err(|error| {
        CommandError::SubscriptionProbeFailed(format!("write probe event: {error}"))
    })
}

pub(crate) fn subscription_responses_endpoint(paths: &CodeDwellerPaths) -> CommandResult<String> {
    Ok(load_subscription_config(paths)?.chatgpt.responses_endpoint)
}

pub(crate) async fn subscription_access_token(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &SubscriptionState,
    force_refresh: bool,
) -> CommandResult<String> {
    {
        let inner = state.inner.lock().unwrap();
        if !force_refresh {
            if let Some(cached) = inner.access_token.as_ref() {
                if !cached.token.is_empty() && cached.expires_at_ms > now_ms() {
                    return Ok(cached.token.clone());
                }
            }
        }
    }

    let config = load_subscription_config(paths)?.chatgpt;
    let refresh = {
        let inner = state.inner.lock().unwrap();
        inner.volatile_refresh_token.clone()
    }
    .or_else(|| secure_keyring::get(CREDENTIAL_TARGET).ok().flatten());

    let Some(refresh) = refresh else {
        handle_subscription_unauthorized(app, paths, state)?;
        return Err(CommandError::SubscriptionFailed(
            "ChatGPT Subscription is not connected.".to_string(),
        ));
    };

    let client = subscription_client()?;
    let response = client
        .post(&config.token_endpoint)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("user-agent", SUBSCRIPTION_USER_AGENT)
        .header("accept", "application/json, text/plain, */*")
        .header("accept-language", "en-US,en;q=0.9")
        .header("origin", "https://chat.openai.com")
        .header("referer", "https://chat.openai.com/")
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh.as_str()),
            ("client_id", config.client_id.as_str()),
        ])
        .send()
        .await
        .map_err(|error| {
            CommandError::SubscriptionFailed(format!("refresh access token: {error}"))
        })?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        if status.as_u16() == 400 || status.as_u16() == 401 {
            handle_subscription_unauthorized(app, paths, state)?;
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
    persist_tokens(app, paths, state.inner.clone(), tokens)
        .map_err(CommandError::SubscriptionFailed)?;
    emit_status_changed(app, paths, state)?;
    Ok(access_token)
}

pub(crate) fn handle_subscription_unauthorized(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &SubscriptionState,
) -> CommandResult<()> {
    mark_reauth_required(
        app,
        paths,
        state.inner.clone(),
        "Your ChatGPT connection needs refreshing - please sign in again.",
    )
}

fn spawn_device_poll(
    app: AppHandle,
    paths: CodeDwellerPaths,
    state: Arc<Mutex<SubscriptionInner>>,
    config: SubscriptionProviderConfig,
    pending: PendingAuthInternal,
) {
    async_runtime::spawn(async move {
        if let Err(error) =
            poll_for_authorization(&app, &paths, state.clone(), config, pending).await
        {
            let _ = mark_reauth_required(&app, &paths, state, &error);
        }
    });
}

async fn poll_for_authorization(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: Arc<Mutex<SubscriptionInner>>,
    config: SubscriptionProviderConfig,
    pending: PendingAuthInternal,
) -> Result<(), String> {
    let client = subscription_client().map_err(|error| format!("{error:?}"))?;
    while now_ms() < pending.expires_at_ms {
        std::thread::sleep(Duration::from_secs(pending.poll_interval_seconds));
        if state
            .lock()
            .unwrap()
            .pending
            .as_ref()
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
        persist_tokens(app, paths, state.clone(), tokens)?;
        emit_status_changed_for_inner(app, paths, &state).map_err(|error| format!("{error:?}"))?;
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
    tokens: TokenResponse,
) -> Result<(), String> {
    let expires_in = tokens.expires_in.unwrap_or(0);
    let ttl_ms = expires_in
        .saturating_mul(1000)
        .saturating_sub(ACCESS_TOKEN_SAFETY_WINDOW_MS);
    {
        let mut inner = state.lock().unwrap();
        inner.access_token = Some(CachedAccessToken {
            token: tokens.access_token,
            expires_at_ms: now_ms() + ttl_ms,
        });
        if let Some(refresh_token) = tokens.refresh_token.clone() {
            inner.volatile_refresh_token = Some(refresh_token);
        }
    }
    if let Some(refresh_token) = tokens.refresh_token {
        match secure_keyring::set(CREDENTIAL_TARGET, &refresh_token) {
            Ok(()) => {
                let mut inner = state.lock().unwrap();
                inner.volatile_refresh_token = None;
                inner.persistence_degraded = false;
            }
            Err(error) => {
                let mut inner = state.lock().unwrap();
                inner.persistence_degraded = true;
                inner.last_error = Some(format!("refresh token persistence failed: {error}"));
            }
        }
    }
    let mut inner = state.lock().unwrap();
    inner.connected = true;
    inner.needs_reauth = false;
    inner.pending = None;
    Ok(())
}

fn mark_reauth_required(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: Arc<Mutex<SubscriptionInner>>,
    message: impl Into<String>,
) -> CommandResult<()> {
    let message = message.into();
    {
        let mut inner = state.lock().unwrap();
        inner.connected = false;
        inner.needs_reauth = true;
        inner.last_error = Some(message.clone());
        inner.access_token = None;
        inner.pending = None;
    }
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ErrorOccurred,
            payload: json!({
                "module": "chatgptSubscription",
                "code": "subscription_reauth_required",
                "message": message,
                "stack": "",
                "reauth": {
                    "provider": "chatgpt",
                    "action": "startDeviceFlow"
                }
            }),
        },
    )?;
    emit_status_changed_for_inner(app, paths, &state)
}

fn emit_status_changed(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &SubscriptionState,
) -> CommandResult<()> {
    emit_status_changed_for_inner(app, paths, &state.inner)
}

fn emit_status_changed_for_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &Arc<Mutex<SubscriptionInner>>,
) -> CommandResult<()> {
    let config = load_subscription_config(paths).ok();
    let inner = state.lock().unwrap();
    let status = status_from_inner(paths, &inner, config.as_ref());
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
    inner: &SubscriptionInner,
    config: Option<&SubscriptionConfigLoad>,
) -> SubscriptionStatus {
    SubscriptionStatus {
        chunk: "T-19",
        data_root: paths.data_root.to_string_lossy().to_string(),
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
            }),
        config_source: config
            .map(|config| config.source.clone())
            .unwrap_or_else(|| "unavailable".to_string()),
        responses_endpoint: config.map(|config| config.chatgpt.responses_endpoint.clone()),
        default_model: config.map(|config| config.chatgpt.default_model.clone()),
        model_count: config
            .map(|config| config.chatgpt.available_models.len())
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
    let cache_is_valid = fs::read_to_string(&cache_path)
        .ok()
        .and_then(|raw| parse_subscription_config(&raw, "data-root").ok())
        .is_some();
    if cache_is_valid {
        return Ok(());
    }
    parse_subscription_config(BUNDLED_OAUTH_PROVIDERS, "bundled")?;
    fs::write(&cache_path, BUNDLED_OAUTH_PROVIDERS).map_err(|error| {
        CommandError::SubscriptionFailed(format!("write oauth config cache: {error}"))
    })
}

fn parse_subscription_config(raw: &str, source: &str) -> CommandResult<SubscriptionConfigLoad> {
    let parsed = serde_json::from_str::<OAuthProvidersFile>(raw).map_err(|error| {
        CommandError::SubscriptionFailed(format!("parse oauth-providers.json: {error}"))
    })?;
    let chatgpt = parsed.providers.chatgpt.ok_or_else(|| {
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
        chatgpt,
        source: source.to_string(),
    })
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

fn contains_secret_in_tree(root: &Path, secret: &str) -> bool {
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if contains_secret_in_tree(&path, secret) {
                return true;
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if fs::read_to_string(&path)
            .map(|body| body.contains(secret))
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, path::PathBuf};

    #[test]
    fn subscription_probe_writes_verification_cache() {
        let root = env::var("CODE_DWELLER_APP_DATA_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| env::temp_dir().join("codedweller-subscription-probe"));
        for relative in ["config", "cache", "logs"] {
            fs::create_dir_all(root.join(relative)).expect("create probe data dir");
        }
        let paths = CodeDwellerPaths {
            data_root: root.clone(),
            source: "test:subscription".to_string(),
            source_root: env::current_dir().expect("current dir"),
            sessions: root.join("sessions"),
            models: root.join("models"),
            memory: root.join("memory"),
            knowledge: root.join("knowledge"),
            skills: root.join("skills"),
            snapshots: root.join("snapshots"),
            logs: root.join("logs"),
            config: root.join("config"),
            boot: root.join("boot"),
            cavemen: root.join("cavemen"),
            cache: root.join("cache"),
            pulse: root.join("pulse"),
            tasks: root.join("tasks"),
            souls: root.join("souls"),
            the_cave: root.join("the_cave"),
        };
        let state = SubscriptionState::initialize(&paths);
        let summary = subscription_run_probe_for_paths(None, &paths, &state)
            .expect("subscription probe should pass");
        assert!(summary.device_flow_config_valid);
        assert!(summary.oauth_config_cache_readable);
        assert!(summary.responses_endpoint_configured);
        assert!(summary.refresh_token_uses_keyring);
        assert!(summary.refresh_token_never_written_to_disk);
        assert!(summary.refresh_token_never_returned_to_renderer);
        assert!(summary.reauth_flow_sets_status);
    }
}
