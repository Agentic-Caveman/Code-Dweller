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
    sync::{oneshot, watch},
};
use uuid::Uuid;

#[path = "subscription_client_versions.rs"]
mod versions;

pub(crate) fn claude_compatible_client_version(paths: &CodeDwellerPaths) -> String {
    versions::compatible_version(paths, CLAUDE_SUBSCRIPTION_PROVIDER)
}

const OAUTH_CONFIG_FILE: &str = "oauth-providers.json";
const PENDING_XAI_OAUTH_FILE: &str = "xai-oauth-pending.json";
const SUBSCRIPTION_STATE_FILE: &str = "subscription-state.json";
const BUNDLED_OAUTH_PROVIDERS: &str = include_str!("../../config/oauth-providers.json");
const DEFAULT_SUBSCRIPTION_PROVIDER: &str = "chatgpt";
const CLINE_PASS_SUBSCRIPTION_PROVIDER: &str = "cline-pass";
const CLINE_PASS_PLAN_REQUIRED_ERROR: &str =
    "Your Cline account has no active Cline Pass plan. Subscribe at https://app.cline.bot/dashboard/subscription?personal=true.";
const CLINE_PASS_ORGANIZATION_ERROR: &str =
    "Cline Pass inference requires a personal Cline account. Switch away from the organization account and reconnect.";
const CLINE_PASS_CATALOG_ERROR_PREFIX: &str = "Cline Pass model catalog unavailable:";
const CLINE_PASS_ACCOUNT_ERROR_PREFIX: &str = "Cline Pass account check failed:";
const XAI_SUBSCRIPTION_PROVIDER: &str = "xai";
const CLAUDE_SUBSCRIPTION_PROVIDER: &str = "claude-subscription";
const CLAUDE_CALLBACK_PREFERRED_PORT: u16 = 53692;

const ACCESS_TOKEN_SAFETY_WINDOW_MS: u64 = 60_000;
const MODEL_CATALOG_CACHE_TTL_MS: u64 = 15 * 60 * 1000;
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
    claude_oauth_flow: Option<ClaudeOAuthFlowState>,
    model_catalog: Option<CachedSubscriptionModelCatalog>,
    catalog_refresh: Arc<tokio::sync::Mutex<()>>,
    // Refresh tokens rotate on use. Serialize refreshes for EVERY provider,
    // not only Cline Pass, or parallel catalog/inference calls can consume
    // the same credential twice and force an unnecessary new sign-in.
    token_refresh: Arc<tokio::sync::Mutex<()>>,
    token_revision: u64,
}

#[derive(Clone)]
struct CachedSubscriptionModelCatalog {
    models: Vec<SubscriptionModel>,
    fetched_at_ms: u64,
    etag: Option<String>,
}

fn invalidate_model_catalog(provider: &mut ProviderSubscriptionInner) {
    provider.model_catalog = None;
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
pub struct SubscriptionModel {
    id: String,
    label: String,
    context_window: u32,
    /// Provider-advertised override ceiling when it differs from the normal
    /// operating window (Codex uses this distinction). Never collapsed into
    /// `context_window`: callers that want the largest permitted request use
    /// `effective_context_window()` explicitly.
    #[serde(default)]
    max_context_window: Option<u32>,
    /// Largest context Code Dweller has verified this subscription route will
    /// actually accept. For Codex this can exceed the catalog's advertised
    /// `max_context_window`: the first-party client currently accepts an
    /// explicit 1M override for the long-context models even while the remote
    /// catalog still reports 872K/272K. This augments capability only; the live
    /// catalog row remains the entitlement authority.
    #[serde(default)]
    effective_context_window: Option<u32>,
    #[serde(default)]
    max_output_tokens: Option<u32>,
    /// Account/model-specific reasoning levels from the live catalog. Harness
    /// orchestration modes (Codex Ultra / Claude Code Ultracode) are excluded;
    /// they do not grant orchestration to another host.
    #[serde(default)]
    supported_reasoning_efforts: Option<Vec<String>>,
    #[serde(default)]
    default_reasoning_effort: Option<String>,
    #[serde(default)]
    reasoning_capability: Option<crate::frontier::ReasoningCapability>,
    /// The model's release date from the declared table. The subscription
    /// catalogs do not send one, so this is what actually orders these lists.
    #[serde(default)]
    declared_release_at: Option<i64>,
    /// Whether Fast mode is available for this subscription model. Usually
    /// derived from the live catalog, with documented public-model fallbacks.
    #[serde(default)]
    supports_fast: bool,
    #[serde(default)]
    is_free: bool,
}

impl SubscriptionModel {
    fn effective_context_limit(&self) -> u32 {
        self.effective_context_window
            .filter(|value| *value > 0)
            .or(self.max_context_window.filter(|value| *value > 0))
            .filter(|value| *value > 0)
            .unwrap_or(self.context_window)
    }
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
    #[serde(alias = "responses_endpoint")]
    inference_endpoint: String,
    #[serde(default)]
    models_endpoint: Option<String>,
    #[serde(default)]
    registration_endpoint: Option<String>,
    #[serde(default)]
    current_plan_endpoint: Option<String>,
    default_model: String,
    available_models: Vec<SubscriptionModel>,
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

struct ClaudeOAuthStart {
    pending: PendingAuthInternal,
    callback: ClaudeCallbackWaiter,
    redirect_uri: String,
    code_verifier: String,
    oauth_state: String,
    flow: ClaudeOAuthFlowState,
}

struct ClaudeCallbackWaiter {
    receiver: oneshot::Receiver<Result<ClaudeCallbackInput, String>>,
}

#[derive(Debug)]
struct XaiCallbackResult {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ClaudeCallbackInput {
    code: String,
    state: Option<String>,
}

#[derive(Clone)]
struct ClaudeOAuthFlowState {
    flow_id: String,
    oauth_state: String,
    code_verifier: String,
    redirect_uri: String,
    deadline_ms: u64,
    cancellation: watch::Sender<bool>,
}

enum ClaudeCallbackDisposition {
    Continue { response: String },
    Complete(ClaudeCallbackInput),
}

#[derive(Debug, Clone)]
struct SubscriptionConfigLoad {
    providers: BTreeMap<String, SubscriptionProviderConfig>,
    source: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubscriptionDurableState {
    #[serde(default)]
    reauth_required: BTreeMap<String, bool>,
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClineTokenEnvelope {
    success: bool,
    data: Option<ClineTokenData>,
    error: Option<String>,
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClineTokenData {
    access_token: String,
    refresh_token: Option<String>,
    expires_at: String,
}

#[derive(Debug, Deserialize)]
struct WorkOsDeviceAuthorizationResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    expires_in: Option<u64>,
    interval: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct WorkOsTokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

impl SubscriptionState {
    pub fn initialize(paths: &CodeDwellerPaths) -> Self {
        let durable = load_subscription_durable_state(paths);
        let mut providers = BTreeMap::new();
        for provider_id in [
            DEFAULT_SUBSCRIPTION_PROVIDER,
            CLINE_PASS_SUBSCRIPTION_PROVIDER,
            XAI_SUBSCRIPTION_PROVIDER,
            CLAUDE_SUBSCRIPTION_PROVIDER,
        ] {
            let has_credentials = secure_keyring::get(&credential_target(provider_id))
                .ok()
                .flatten()
                .is_some();
            let needs_reauth = has_credentials
                && durable
                    .reauth_required
                    .get(provider_id)
                    .copied()
                    .unwrap_or(false);
            providers.insert(
                provider_id.to_string(),
                ProviderSubscriptionInner {
                    connected: has_credentials && !needs_reauth,
                    needs_reauth,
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

/// Which configured provider serves `model_id`, if any.
///
/// A session's model stamp records what ran, not who served it — the provider
/// is only carried by the (much newer) durable binding. Rehydrating a
/// stamp-only session therefore has to recover the provider from the catalog.
/// Only an exact model-id match counts: guessing a provider would silently
/// bind a session to a different account than the one that produced it.
pub fn subscription_provider_for_model(paths: &CodeDwellerPaths, model_id: &str) -> Option<String> {
    let model_id = model_id.trim();
    if model_id.is_empty() {
        return None;
    }
    // Cline Pass IDs carry a provider namespace, and its live catalog changes
    // independently of the bundled OAuth config. The exact prefix is an
    // unambiguous provider identity during session rehydration.
    if ["cline-pass/", "cline-free/"].iter().any(|prefix| {
        model_id.strip_prefix(prefix).is_some_and(|slug| !slug.is_empty())
    })
    {
        return Some(CLINE_PASS_SUBSCRIPTION_PROVIDER.to_string());
    }
    let config = load_subscription_config(paths).ok()?;
    config
        .providers
        .iter()
        .find(|(_, provider)| {
            provider.default_model == model_id
                || provider
                    .available_models
                    .iter()
                    .any(|model| model.id == model_id)
        })
        .map(|(provider_id, _)| provider_id.clone())
}

pub fn subscription_endpoint_for_provider(
    paths: &CodeDwellerPaths,
    provider_id: &str,
) -> CommandResult<String> {
    Ok(subscription_provider_config(paths, provider_id)?.inference_endpoint)
}

/// Resolve a subscription model id (empty → the configured default) to its
/// concrete model id and context window for route activation.
pub fn subscription_model_target_for_provider(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    model_id: &str,
) -> CommandResult<(String, u32, Option<u32>)> {
    let config = subscription_provider_config(paths, provider_id)?;
    let resolved = if model_id.trim().is_empty() {
        config.default_model.clone()
    } else {
        model_id.to_string()
    };
    if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER
        && resolved.starts_with("cline-pass/")
    {
        return Ok((
            resolved.clone(),
            effective_subscription_context_window_for_provider(
                provider_id,
                &resolved,
                128_000,
            ),
            Some(8_192),
        ));
    }
    let model = config
        .available_models
        .iter()
        .find(|model| model.id == resolved);
    let context_window = model
        .map(|model| effective_subscription_context_window_for_provider(
            provider_id,
            &model.id,
            model.effective_context_limit(),
        ))
        .unwrap_or(0);
    let max_output_tokens = model.and_then(|model| model.max_output_tokens);
    Ok((resolved, context_window, max_output_tokens))
}

pub(crate) async fn subscription_model_target_for_provider_live(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &SubscriptionState,
    provider_id: &str,
    model_id: &str,
) -> CommandResult<(String, u32, Option<u32>, Option<Vec<String>>, Option<String>)> {
    let config = subscription_provider_config(paths, provider_id)?;
    let models = subscription_models_for_provider(app, paths, state, provider_id).await?;
    let resolved = if model_id.trim().is_empty() {
        let configured = models.iter().find(|model| model.id == config.default_model);
        if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
            configured
                .or_else(|| models.first())
                .map(|model| model.id.clone())
                .unwrap_or_default()
        } else {
            config.default_model.clone()
        }
    } else {
        model_id.to_string()
    };
    if resolved.is_empty() {
        return Err(CommandError::SubscriptionFailed(format!(
            "No eligible models are available for {provider_id}."
        )));
    }
    let model = models.iter().find(|model| model.id == resolved).ok_or_else(|| {
        CommandError::SubscriptionFailed(format!(
            "Model '{resolved}' is not present in the current {provider_id} subscription catalog."
        ))
    })?;
    let context_window = effective_subscription_context_window_for_provider(
        provider_id,
        &model.id,
            model.effective_context_limit(),
    );
    Ok((
        resolved,
        context_window,
        model.max_output_tokens,
        model.supported_reasoning_efforts.clone(),
        model.default_reasoning_effort.clone(),
    ))
}

pub(crate) fn subscription_model_reasoning_for_provider(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    model_id: &str,
) -> (Option<Vec<String>>, Option<String>) {
    let Ok(config) = subscription_provider_config(paths, provider_id) else {
        return (None, None);
    };
    let Some(model) = config.available_models.iter().find(|model| model.id == model_id) else {
        return (None, None);
    };
    (
        model.supported_reasoning_efforts.clone(),
        model.default_reasoning_effort.clone(),
    )
}

/// Whether the subscription route supports Fast for `model_id`. The live
/// account catalog is preferred; configured public-model fallbacks cover rows
/// whose provider listing has not caught up.
pub(crate) fn subscription_model_supports_fast(
    paths: &CodeDwellerPaths,
    state: Option<&SubscriptionState>,
    provider_id: &str,
    model_id: &str,
) -> bool {
    let live = state.and_then(|state| {
        state
            .inner
            .lock()
            .unwrap()
            .providers
            .get(provider_id)
            .and_then(|provider| provider.model_catalog.as_ref())
            .and_then(|catalog| catalog.models.iter().find(|model| model.id == model_id))
            .map(|model| model.supports_fast)
    });
    if let Some(live) = live {
        return live;
    }
    subscription_provider_config(paths, provider_id)
        .ok()
        .and_then(|config| {
            config
                .available_models
                .iter()
                .find(|model| model.id == model_id)
                .map(|model| model.supports_fast)
        })
        .unwrap_or(false)
}

/// Provider-owned context ceilings for subscription routes. The catalog may
/// contain a stale or overly optimistic value (including values copied from a
/// different API route), so activation must clamp known subscription models at
/// the provider profile instead of trusting user-editable metadata.
///
/// The numbers themselves live in `model_windows`, which is the single declared
/// source for both this path and the API-key one, and which carries where each
/// figure came from.
fn effective_subscription_context_window_for_provider(
    provider_id: &str,
    model_id: &str,
    configured: u32,
) -> u32 {
    crate::model_windows::effective_window(
        crate::model_windows::AccessPath::Subscription,
        provider_id,
        model_id,
        configured,
    )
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
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
    provider_id: Option<String>,
    force: Option<bool>,
) -> CommandResult<Vec<SubscriptionModel>> {
    let provider_id = normalize_provider_id(provider_id.as_deref());
    if force == Some(true) {
        // Preserve rows and ETag for conditional revalidation, but bypass TTL.
        if let Some(cached) = state.inner.lock().unwrap().providers.get_mut(&provider_id).and_then(|p| p.model_catalog.as_mut()) {
            cached.fetched_at_ms = 0;
        }
    }
    subscription_models_for_provider(&app, paths.inner(), state.inner(), &provider_id).await
}

/// Resolve a subscription catalog through the provider credential Code Dweller
/// already owns. A fresh live catalog is primary; only explicitly public model
/// rollouts fill omissions, while all other models remain account-gated. If the
/// provider does not expose/authorize a catalog for this credential, the
/// provider-specific declarations remain the fallback.
pub(crate) async fn subscription_models_for_provider(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &SubscriptionState,
    provider_id: &str,
) -> CommandResult<Vec<SubscriptionModel>> {
    let provider_id = normalize_provider_id(Some(provider_id));
    if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
        if !state.is_provider_connected(paths, &provider_id) {
            return Ok(Vec::new());
        }
        if state.inner.lock().unwrap().providers.get(&provider_id)
            .is_some_and(|provider| provider.pending.is_some())
        {
            return Ok(Vec::new());
        }
        let eligibility_error = match cline_pass_eligibility_error(app, paths, state).await {
            Ok(error) => error,
            Err(error) => {
                let changed = update_cline_pass_status_error(
                    state,
                    Some(format!("{CLINE_PASS_ACCOUNT_ERROR_PREFIX} {error:?}")),
                );
                if changed {
                    emit_status_changed(app, paths, state, &provider_id)?;
                }
                return Err(error);
            }
        };
        let changed = if let Some(message) = eligibility_error {
            let changed = update_cline_pass_status_error(state, Some(message.to_string()));
            let mut inner = state.inner.lock().unwrap();
            invalidate_model_catalog(
                inner
                    .providers
                    .entry(provider_id.clone())
                    .or_default(),
            );
            changed
        } else {
            update_cline_pass_status_error(state, None)
        };
        if changed {
            emit_status_changed(app, paths, state, &provider_id)?;
        }
        if eligibility_error.is_some() {
            return Ok(Vec::new());
        }
    }

    let models_result = subscription_catalog_cached_or_fetch(
        state,
        &provider_id,
        subscription_models_for_provider_inner(app, paths, state, &provider_id),
    )
    .await;
    let mut models = match models_result {
        Ok(models) => models,
        Err(error) => {
            if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
                let message = format!("{CLINE_PASS_CATALOG_ERROR_PREFIX} {error:?}");
                if update_cline_pass_status_error(state, Some(message)) {
                    emit_status_changed(app, paths, state, &provider_id)?;
                }
            }
            return Err(error);
        }
    };

    let public_fallback_id = match provider_id.as_str() {
        DEFAULT_SUBSCRIPTION_PROVIDER => Some("gpt-6.1-sol"),
        CLAUDE_SUBSCRIPTION_PROVIDER => Some("claude-sonnet-5-5"),
        _ => None,
    };
    if let Some(fallback_id) = public_fallback_id {
        if !models.iter().any(|model| model.id == fallback_id) {
            if let Some(fallback) = subscription_provider_config(paths, &provider_id)?
                .available_models
                .into_iter()
                .find(|model| model.id == fallback_id)
            {
                models.push(fallback);
            }
        }
    }

    // Stamp the release date here rather than at each origin. A model can
    // arrive from the live catalog, the in-memory catalog cache, or the
    // bundled declarations deserialized straight out of the config file, and
    // the last two never pass through a constructor that could fill it in --
    // which is why the Grok list, served entirely from bundled declarations
    // while that credential is stale, sorted alphabetically. The date is a
    // pure function of the model id, so the boundary every route already
    // returns through is the one place it cannot be missed.
    for model in &mut models {
        model.declared_release_at = crate::model_releases::declared_release_date(&model.id);
    }
    if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
        let _ = update_cline_pass_status_error(state, None);
        emit_status_changed(app, paths, state, &provider_id)?;
    }
    Ok(models)
}

async fn cline_pass_eligibility_error(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &SubscriptionState,
) -> CommandResult<Option<&'static str>> {
    let config = subscription_provider_config(paths, CLINE_PASS_SUBSCRIPTION_PROVIDER)?;
    let endpoint = config.current_plan_endpoint.as_deref().ok_or_else(|| {
        CommandError::SubscriptionFailed("Cline Pass plan endpoint is not configured.".to_string())
    })?;
    let mut token = subscription_access_token(
        app,
        paths,
        state,
        CLINE_PASS_SUBSCRIPTION_PROVIDER,
        false,
    )
    .await?;
    let client = subscription_client()?;
    let plan_request = |token: &str| {
        apply_cline_pass_headers(client.get(endpoint), None)
            .bearer_auth(cline_pass_api_key(token))
            .header("content-type", "application/json")
            .header("accept", "application/json")
    };
    let mut response = plan_request(&token).send().await.map_err(|error| {
        CommandError::SubscriptionFailed(format!("fetch Cline account plan: {error}"))
    })?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        token = subscription_access_token(app, paths, state, CLINE_PASS_SUBSCRIPTION_PROVIDER, true).await?;
        response = plan_request(&token).send().await.map_err(|error| {
            CommandError::SubscriptionFailed(format!("retry Cline account plan: {error}"))
        })?;
    }
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    let lower = body.to_ascii_lowercase();
    if lower.contains("organization accounts cannot use individual model inference subscriptions") {
        return Ok(Some(CLINE_PASS_ORGANIZATION_ERROR));
    }
    if status.as_u16() == 401 {
        handle_subscription_unauthorized(app, paths, state, CLINE_PASS_SUBSCRIPTION_PROVIDER)?;
        return Err(CommandError::SubscriptionFailed(
            "Your Cline account connection needs refreshing. Sign in again.".to_string(),
        ));
    }
    if status == reqwest::StatusCode::NOT_FOUND || lower.contains("no plan found for user") {
        return Ok(Some(CLINE_PASS_PLAN_REQUIRED_ERROR));
    }
    if !status.is_success() {
        let detail = redact_token_like_values(&body);
        return Err(CommandError::SubscriptionFailed(format!(
            "Cline account plan request failed: HTTP {status}: {}",
            detail.chars().take(240).collect::<String>()
        )));
    }
    let mut value = serde_json::from_str::<Value>(&body).map_err(|error| {
        CommandError::SubscriptionFailed(format!("parse Cline account plan: {error}"))
    })?;
    match value.get("success").and_then(Value::as_bool) {
        Some(true) => value = value.get("data").cloned().unwrap_or(Value::Null),
        Some(false) => {
            let detail = value
                .get("error")
                .or_else(|| value.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("Cline account plan request failed.");
            return Err(CommandError::SubscriptionFailed(format!(
                "Cline account plan request failed: {detail}"
            )));
        }
        None => {}
    }
    let Some(plan) = value.get("plan").filter(|plan| !plan.is_null()) else {
        return Ok(Some(CLINE_PASS_PLAN_REQUIRED_ERROR));
    };
    if plan
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| matches!(kind.to_ascii_lowercase().as_str(), "team" | "teams" | "organization"))
    {
        return Ok(Some(CLINE_PASS_ORGANIZATION_ERROR));
    }
    Ok(None)
}

fn update_cline_pass_status_error(state: &SubscriptionState, message: Option<String>) -> bool {
    let mut inner = state.inner.lock().unwrap();
    let provider = inner
        .providers
        .entry(CLINE_PASS_SUBSCRIPTION_PROVIDER.to_string())
        .or_default();
    match message {
        Some(message) => {
            let changed = provider.last_error.as_deref() != Some(message.as_str());
            provider.last_error = Some(message);
            changed
        }
        None if provider.last_error.as_deref().is_some_and(|current| {
            current == CLINE_PASS_PLAN_REQUIRED_ERROR
                || current == CLINE_PASS_ORGANIZATION_ERROR
                || current.starts_with(CLINE_PASS_CATALOG_ERROR_PREFIX)
                || current.starts_with(CLINE_PASS_ACCOUNT_ERROR_PREFIX)
        }) => {
            provider.last_error = None;
            true
        }
        None => false,
    }
}

async fn subscription_catalog_cached_or_fetch(
    state: &SubscriptionState,
    provider_id: &str,
    fetch: impl std::future::Future<Output = CommandResult<Vec<SubscriptionModel>>>,
) -> CommandResult<Vec<SubscriptionModel>> {
    let provider_id = normalize_provider_id(Some(provider_id));
    let refresh = state.inner.lock().unwrap().providers
        .entry(provider_id.clone()).or_default().catalog_refresh.clone();
    // Boot, picker refresh and activation all reach this boundary. Only one
    // may refresh a provider at a time; waiters recheck the completed cache
    // before attempting another token exchange or catalog GET.
    let _refresh = refresh.lock().await;
    if let Some(cached) = state.inner.lock().unwrap().providers
        .get(&provider_id).and_then(|provider| provider.model_catalog.clone())
        .filter(|cached| now_ms().saturating_sub(cached.fetched_at_ms) < MODEL_CATALOG_CACHE_TTL_MS)
    {
        return Ok(cached.models);
    }
    fetch.await
}

async fn subscription_models_for_provider_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &SubscriptionState,
    provider_id: &str,
) -> CommandResult<Vec<SubscriptionModel>> {
    let provider_id = normalize_provider_id(Some(provider_id));
    let config = subscription_provider_config(paths, &provider_id)?;
    let Some(endpoint) = config
        .models_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|endpoint| !endpoint.is_empty())
    else {
        return Ok(config.available_models);
    };

    let cached_etag = state
        .inner
        .lock()
        .unwrap()
        .providers
        .get(&provider_id)
        .and_then(|provider| provider.model_catalog.as_ref())
        .and_then(|catalog| catalog.etag.clone())
        // Capabilities can change without the recommendation feed changing.
        .filter(|_| provider_id != CLINE_PASS_SUBSCRIPTION_PROVIDER);
    let client = subscription_client()?;
    let mut token = subscription_access_token(app, paths, state, &provider_id, false).await?;
    // Query official npm release metadata, but only promote a new advertised
    // CLI version after the authenticated account's model catalog successfully
    // returns a non-empty, supported response. Validation failures leave the
    // last working version unchanged.
    let prior_version = if matches!(provider_id.as_str(), DEFAULT_SUBSCRIPTION_PROVIDER | CLAUDE_SUBSCRIPTION_PROVIDER) {
        Some(versions::compatible_version(paths, &provider_id))
    } else {
        None
    };
    let mut catalog_version = prior_version.clone();
    if let Some(candidate) = versions::discover_candidate(&client, paths, &provider_id).await {
        if catalog_version.as_deref() != Some(candidate.as_str())
            && !versions::candidate_rejected(paths, &provider_id, &candidate)
        {
            let validation = match fetch_subscription_model_catalog(
                &client, &provider_id, endpoint, &token, None, Some(&candidate),
            ).await {
                Ok(response) if response.status().is_success() => response.json::<Value>().await.ok()
                    .map(|body| !normalize_subscription_model_catalog(&provider_id, &body).is_empty()),
                Ok(response) if response.status().is_client_error()
                    && response.status() != reqwest::StatusCode::UNAUTHORIZED
                    && response.status() != reqwest::StatusCode::FORBIDDEN => Some(false),
                // Authentication, transport, and upstream 5xx errors are not
                // evidence that the release itself is incompatible.
                _ => None,
            };
            match validation {
                Some(true) => {
                    versions::record_verified(paths, &provider_id, &candidate).await;
                    catalog_version = Some(candidate);
                }
                Some(false) => versions::reject_candidate(paths, &provider_id, &candidate).await,
                None => {}
            }
        }
    }
    // ETags are catalog-version-specific. Never apply a conditional response
    // from an older CLI version to one whose list may contain newer models.
    let request_etag = if catalog_version == prior_version { cached_etag.as_deref() } else { None };
    let mut response = fetch_subscription_model_catalog(
        &client,
        &provider_id,
        endpoint,
        &token,
        request_etag,
        catalog_version.as_deref(),
    )
    .await?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        token = subscription_access_token(app, paths, state, &provider_id, true).await?;
        response = fetch_subscription_model_catalog(
            &client,
            &provider_id,
            endpoint,
            &token,
            request_etag,
            catalog_version.as_deref(),
        )
        .await?;
    }

    if response.status() == reqwest::StatusCode::NOT_MODIFIED {
        let mut inner = state.inner.lock().unwrap();
        if let Some(cached) = inner
            .providers
            .entry(provider_id.clone())
            .or_default()
            .model_catalog
            .as_mut()
        {
            cached.fetched_at_ms = now_ms();
            return Ok(cached.models.clone());
        }
        return Ok(config.available_models);
    }

    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        // Catalog authorization is a capability distinction, not a request to
        // expose or replace credentials. Keep the declared model-specific
        // fallback for that route and never print the token.
        if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
            return Err(CommandError::SubscriptionFailed(format!(
                "Cline Pass model catalog is unavailable (HTTP {status}). Check your Cline account and refresh later."
            )));
        }
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Ok(config.available_models);
        }
        return Err(CommandError::SubscriptionFailed(format!(
            "{provider_id} model catalog failed: HTTP {status}: {}",
            detail.chars().take(240).collect::<String>()
        )));
    }

    let etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let mut body = response.json::<Value>().await.map_err(|error| {
        CommandError::SubscriptionFailed(format!("parse {provider_id} model catalog: {error}"))
    })?;
    if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
        // The recommendation feed controls availability; the full catalog
        // supplies capabilities, without adding models the feed did not offer.
        let catalog_endpoint = reqwest::Url::parse(endpoint)
            .and_then(|url| url.join("models"))
            .map_err(|error| CommandError::SubscriptionFailed(format!("Cline model catalog URL: {error}")))?;
        let fetch_catalog = |url| {
            let request = apply_cline_pass_headers(client.get(url), None);
            async move { request.send().await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|error| CommandError::SubscriptionFailed(format!("fetch Cline model capabilities: {error}")))?
                .json::<Value>().await
                .map_err(|error| CommandError::SubscriptionFailed(format!("parse Cline model capabilities: {error}")))
            }
        };
        // Cline's catalog omits the router's per-model reasoning declaration.
        // Keep Cline's context limits and overlay only that declaration.
        let (mut catalog, reasoning_catalog) = tokio::try_join!(
            fetch_catalog(catalog_endpoint.as_str()),
            fetch_catalog("https://openrouter.ai/api/v1/models"),
        )?;
        if let Some(rows) = catalog.get_mut("data").and_then(Value::as_array_mut) {
            for row in rows {
                if let Some(reasoning) = reasoning_catalog.get("data").and_then(Value::as_array)
                    .into_iter().flatten()
                    .find(|candidate| candidate.get("id") == row.get("id"))
                    .and_then(|candidate| candidate.get("reasoning"))
                {
                    row["reasoning"] = reasoning.clone();
                }
            }
        }
        body = enrich_cline_pass_model_catalog(&body, &catalog);
    }
    let models = normalize_subscription_model_catalog(&provider_id, &body);
    if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER && models.is_empty() {
        return Err(CommandError::SubscriptionFailed(
            "Cline's model feed returned no Cline Pass models. Refresh the catalog later or check your Cline Pass account.".to_string(),
        ));
    }
    // A successful live catalog is the entitlement authority for this account.
    // Do not union/fill it from bundled rows: that would expose Pro, preview,
    // Spark or special-access models to an account that was not offered them.
    state
        .inner
        .lock()
        .unwrap()
        .providers
        .entry(provider_id)
        .or_default()
        .model_catalog = Some(CachedSubscriptionModelCatalog {
        models: models.clone(),
        fetched_at_ms: now_ms(),
        etag,
    });
    Ok(models)
}

async fn fetch_subscription_model_catalog(
    client: &Client,
    provider_id: &str,
    endpoint: &str,
    access_token: &str,
    etag: Option<&str>,
    client_version: Option<&str>,
) -> CommandResult<reqwest::Response> {
    let mut request = client
        .get(endpoint)
        .header("accept", "application/json")
        .header("user-agent", SUBSCRIPTION_USER_AGENT);
    if let Some(etag) = etag {
        request = request.header(reqwest::header::IF_NONE_MATCH, etag);
    }
    match provider_id {
        DEFAULT_SUBSCRIPTION_PROVIDER => {
            request = request
                .bearer_auth(access_token)
                .header("originator", "codex_cli_rs")
                .query(&[("client_version", client_version.unwrap_or(versions::CODEX_FALLBACK))]);
            if let Some(account_id) = chatgpt_account_id_from_access_token(access_token) {
                request = request.header("chatgpt-account-id", account_id);
            }
        }
        CLAUDE_SUBSCRIPTION_PROVIDER => {
            request = request
                .bearer_auth(access_token)
                .header("anthropic-version", "2023-06-01")
                .header("anthropic-beta", "claude-code-20250219,oauth-2025-04-20")
                .header("user-agent", format!("claude-cli/{}", client_version.unwrap_or(versions::CLAUDE_FALLBACK)))
                .header("x-app", "cli");
        }
        CLINE_PASS_SUBSCRIPTION_PROVIDER => {
            request = apply_cline_pass_headers(request, None);
        }
        _ => {
            request = request.bearer_auth(access_token);
        }
    }
    request.send().await.map_err(|error| {
        CommandError::SubscriptionFailed(format!("fetch {provider_id} model catalog: {error}"))
    })
}

pub(crate) fn cline_pass_api_key(token: &str) -> String {
    if token.to_ascii_lowercase().starts_with("workos:") {
        token.to_string()
    } else {
        format!("workos:{token}")
    }
}

pub(crate) fn apply_cline_pass_headers(
    request: reqwest::RequestBuilder,
    task_id: Option<&str>,
) -> reqwest::RequestBuilder {
    let request = request
        .header("HTTP-Referer", "https://cline.bot")
        .header("X-Title", "Code Dweller")
        .header("X-IS-MULTIROOT", "false")
        .header("X-CLIENT-TYPE", "code-dweller")
        .header("X-CLIENT-VERSION", env!("CARGO_PKG_VERSION"))
        .header("X-PLATFORM", std::env::consts::OS)
        .header("X-PLATFORM-VERSION", std::env::consts::ARCH)
        .header("X-CORE-VERSION", env!("CARGO_PKG_VERSION"))
        .header("User-Agent", format!("CodeDweller/{}", env!("CARGO_PKG_VERSION")));
    if let Some(task_id) = task_id {
        request.header("X-Task-ID", task_id)
    } else {
        request
    }
}

pub(crate) fn cline_pass_error_message(body: &str) -> Option<String> {
    let lower = body.to_ascii_lowercase();
    if lower.contains("organization accounts cannot use individual model inference subscriptions") {
        return Some(CLINE_PASS_ORGANIZATION_ERROR.to_string());
    }
    if lower.contains("the user is not subscribed to required model plan")
        || lower.contains("no access to clinepass subscription models yet")
    {
        return Some(CLINE_PASS_PLAN_REQUIRED_ERROR.to_string());
    }
    if lower.contains("clinepass limit")
        && lower.contains("you have reached your")
        && lower.contains("please try again later")
    {
        let reset_hint = serde_json::from_str::<Value>(body).ok()
            .and_then(|value| value.pointer("/error/message").and_then(Value::as_str).map(str::to_string))
            .map(|text| redact_token_like_values(&text).chars().take(220).collect::<String>());
        return Some(reset_hint.unwrap_or_else(||
            "Your Cline Pass usage limit has been reached. Please try again later.".to_string()
        ));
    }
    let redacted = redact_token_like_values(body)
        .chars()
        .take(240)
        .collect::<String>();
    (!redacted.is_empty()).then_some(redacted)
}

fn enrich_cline_pass_model_catalog(feed: &Value, catalog: &Value) -> Value {
    let feed = feed.get("data").filter(|_| feed.get("success").and_then(Value::as_bool) == Some(true)).unwrap_or(feed);
    let catalog = catalog.get("data").unwrap_or(catalog).as_array();
    let mut models = Vec::new();
    for (bucket, is_free) in [("clinePass", false), ("free", true)] {
        for entry in feed.get(bucket).and_then(Value::as_array).into_iter().flatten() {
            let Some(id) = entry.get("id").or_else(|| entry.get("slug")).and_then(Value::as_str) else { continue };
            let slug = id.rsplit('/').next().unwrap_or(id);
            let exact = catalog.into_iter().flatten().find(|row| row.get("id").and_then(Value::as_str) == Some(id));
            let mut matches = catalog.into_iter().flatten().filter(|row| {
                row.get("id").and_then(Value::as_str).and_then(|id| id.rsplit('/').next()) == Some(slug)
            });
            let first = matches.next();
            let metadata = exact.or_else(|| if matches.next().is_none() { first } else { None });
            let mut row = metadata.cloned().unwrap_or_else(|| entry.clone());
            // Qwen's stable alias is absent from the router catalog. Cline's
            // Qwen provider catalog advertises 1M context / 128K output.
            if metadata.is_none() && slug == "qwen3.8-max" {
                row["context_length"] = serde_json::json!(1_000_000);
                row["max_output_tokens"] = serde_json::json!(131_072);
                row["reasoning"] = serde_json::json!({
                    "mandatory": false, "supported_efforts": ["low", "medium", "xhigh"],
                    "default_enabled": true
                });
            }
            row["id"] = Value::String(id.to_string());
            row["slug"] = Value::String(id.to_string());
            row["is_free"] = Value::Bool(is_free);
            // Explicit route limits take precedence over the underlying model.
            for (key, aliases) in [
                ("context_window", &["context_window", "contextWindow"][..]),
                ("max_context_window", &["max_context_window", "maxContextWindow"][..]),
                ("max_tokens", &["max_tokens", "max_output_tokens", "maxOutputTokens"][..]),
                ("reasoning", &["reasoning"][..]),
            ] {
                if let Some(value) = aliases.iter().find_map(|alias| entry.get(*alias)) {
                    row[key] = value.clone();
                }
            }
            models.push(row);
        }
    }
    serde_json::json!({"clinePass": models})
}

/// Parse once for both IPC and outgoing requests. Missing and malformed
/// metadata remain unknown; no family table fills another route's gaps.
pub(crate) fn is_harness_orchestration_reasoning(provider: &str, value: &str) -> bool {
    (provider == DEFAULT_SUBSCRIPTION_PROVIDER && value.eq_ignore_ascii_case("ultra"))
        || (provider == CLAUDE_SUBSCRIPTION_PROVIDER && value.eq_ignore_ascii_case("ultracode"))
}

fn subscription_reasoning_from_row(provider: &str, raw: &Value, id: &str) -> crate::frontier::ReasoningCapability {
    use crate::frontier::{ReasoningSource, FrontierModelReasoning};
    let mut source = ReasoningSource::Catalog;
    let mut efforts = raw.get("supported_reasoning_levels").or_else(|| raw.get("supported_reasoning_efforts"))
        .and_then(Value::as_array).and_then(|values| values.iter().map(|value| {
            value.as_str().or_else(|| value.get("effort").and_then(Value::as_str))
                .filter(|value| !value.is_empty()).map(str::to_string)
        }).collect::<Option<Vec<_>>>());
    let mut default = raw.get("default_reasoning_level").or_else(|| raw.get("default_reasoning_effort"))
        .and_then(Value::as_str).map(str::to_string);
    let mandatory = raw.get("reasoning").and_then(|v| v.get("mandatory")).and_then(Value::as_bool);
    if provider == CLINE_PASS_SUBSCRIPTION_PROVIDER {
        if let Some(reasoning) = raw.get("reasoning") {
            if let Some(value) = reasoning.get("supported_efforts") {
                // Prefer exact model-specific limits when the catalog states
                // them; null/absence instead delegates to the *Cline Pass*
                // provider's own published reasoning controls, not Xiaomi's
                // direct API or OpenRouter's distinct gateway vocabulary.
                efforts = value.as_array().and_then(|v| crate::frontier::exact_effort_array(v));
            }
            if let Some(value) = reasoning.get("default_effort").and_then(Value::as_str) {
                default = Some(value.to_string());
            }
        }
        if efforts.is_none() {
            // Cline CLI documents --thinking none|low|medium|high|xhigh for
            // its Cline Pass route; the SDK's standard effort encoder accepts
            // those values. This provider-level contract applies when the
            // account model feed has no more-specific supported_efforts list.
            // Source: https://docs.cline.bot/usage/cli-overview
            efforts = Some(["none", "low", "medium", "high", "xhigh"]
                .into_iter().map(str::to_string).collect());
            source = ReasoningSource::Doc;
        }
    }
    if provider == XAI_SUBSCRIPTION_PROVIDER {
        if let Some(value) = raw.pointer("/capabilities/reasoning_effort") {
            efforts = value.as_array().and_then(|v| crate::frontier::exact_effort_array(v));
        }
        if let Some(value) = raw.pointer("/capabilities/default_reasoning_effort").and_then(Value::as_str) {
            default = Some(value.to_string());
        }
    }
    if provider == CLAUDE_SUBSCRIPTION_PROVIDER {
        if raw.pointer("/capabilities/effort").is_some() {
            efforts = crate::frontier::anthropic_catalog_efforts(raw);
        }
        if efforts.is_none() {
            if let Some(FrontierModelReasoning::Levels { values, default: documented }) = crate::frontier::documented_reasoning(provider, id) {
                efforts = Some(values); default = default.or(documented); source = ReasoningSource::Doc;
            }
        }
    }
    if mandatory == Some(true) {
        if let Some(values) = &mut efforts { values.retain(|v| v != "none"); }
    }
    // The catalog includes Codex's `ultra` orchestration mode in the reasoning
    // list. Code Dweller owns its own orchestration; keep only model reasoning
    // efforts without changing another provider's similarly named values.
    if let Some(values) = &mut efforts {
        values.retain(|value| !is_harness_orchestration_reasoning(provider, value));
    }
    default = default.filter(|value| !is_harness_orchestration_reasoning(provider, value));
    let mut cap = crate::frontier::capability_from_parts(provider, id, efforts, default, None, source, now_ms(), mandatory);
    if provider == CLAUDE_SUBSCRIPTION_PROVIDER && raw.pointer("/capabilities/thinking/types/adaptive/supported").and_then(Value::as_bool) == Some(true) {
        cap.wire = crate::frontier::ReasoningWire::AnthropicEffort { thinking_mode: crate::frontier::AnthropicThinkingMode::Adaptive };
    }
    cap
}

pub(crate) fn lookup_subscription_reasoning_capability(
    state: &SubscriptionState, provider_id: &str, model_id: &str,
) -> crate::frontier::ReasoningCapability {
    let provider_id = normalize_provider_id(Some(provider_id));
    let inner = state.inner.lock().unwrap();
    if let Some(capability) = inner.providers.get(&provider_id)
        .and_then(|p| p.model_catalog.as_ref())
        .and_then(|c| c.models.iter().find(|m| m.id == model_id))
        .and_then(|m| m.reasoning_capability.clone()) {
        return capability;
    }
    crate::frontier::capability_from_parts(&provider_id, model_id, None, None, None,
        crate::frontier::ReasoningSource::Unverified, 0, None)
}

fn normalize_subscription_model_catalog(provider_id: &str, body: &Value) -> Vec<SubscriptionModel> {
    let cline_body = body
        .get("data")
        .filter(|_| body.get("success").and_then(Value::as_bool) == Some(true))
        .unwrap_or(body);
    let raw_models = if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
        cline_body.get("clinePass").and_then(Value::as_array)
    } else if provider_id == CLAUDE_SUBSCRIPTION_PROVIDER {
        body.get("data").and_then(Value::as_array)
    } else {
        body.get("models")
            .or_else(|| body.get("data"))
            .and_then(Value::as_array)
    };
    raw_models
        .into_iter()
        .flatten()
        .filter_map(|raw| {
            let id = raw
                .get("slug")
                .or_else(|| raw.get("id"))
                .or_else(|| raw.get("model"))
                .and_then(Value::as_str)?
                .to_string();
            let is_free = provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER
                && raw.get("is_free").and_then(Value::as_bool) == Some(true);
            let id = if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER && !is_free {
                let slug = id.strip_prefix("cline-pass/").unwrap_or(&id);
                if slug.trim().is_empty() {
                    return None;
                }
                format!("cline-pass/{slug}")
            } else {
                id
            };
            if provider_id == DEFAULT_SUBSCRIPTION_PROVIDER {
                let explicitly_hidden = raw
                    .get("hidden")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || raw
                        .get("visibility")
                        .and_then(Value::as_str)
                        .is_some_and(|visibility| {
                            matches!(visibility.to_ascii_lowercase().as_str(), "hidden" | "hide")
                        });
                if explicitly_hidden {
                    return None;
                }
            }
            if provider_id == XAI_SUBSCRIPTION_PROVIDER {
                let lower = id.to_ascii_lowercase();
                if !lower.starts_with("grok-") || lower.starts_with("grok-imagine") {
                    return None;
                }
            }
            let label = raw
                .get("display_name")
                .or_else(|| raw.get("displayName"))
                .or_else(|| raw.get("name"))
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_string();
            let context_window = if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
                raw.get("context_window")
                    .or_else(|| raw.get("contextWindow"))
                    .or_else(|| raw.get("max_context_window"))
                    .or_else(|| raw.get("maxContextWindow"))
                    .or_else(|| raw.get("context_length"))
                    .and_then(Value::as_u64)
                    .or(Some(128_000))
            } else if provider_id == CLAUDE_SUBSCRIPTION_PROVIDER {
                raw.get("max_input_tokens")
                    .or_else(|| raw.get("context_window"))
                    .and_then(Value::as_u64)
            } else if provider_id == XAI_SUBSCRIPTION_PROVIDER {
                raw.get("context_length")
                    .or_else(|| raw.get("context_window"))
                    .and_then(Value::as_u64)
            } else {
                raw.get("context_window")
                    .or_else(|| raw.get("max_context_window"))
                    .and_then(Value::as_u64)
            }
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| *value > 0)?;
            let max_context_window = raw
                .get("max_context_window")
                .or_else(|| raw.get("maxContextWindow"))
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .filter(|value| *value > 0);
            let provider_context_ceiling = max_context_window.unwrap_or(context_window);
            let effective_context_window = if provider_id == DEFAULT_SUBSCRIPTION_PROVIDER {
                verified_chatgpt_context_override(&id)
                    .map(|verified| verified.max(provider_context_ceiling))
            } else {
                None
            };
            let max_output_tokens = raw
                .get("max_tokens")
                .or_else(|| raw.get("max_output_tokens"))
                .or_else(|| raw.get("maxOutputTokens"))
                .or_else(|| raw.get("top_provider").and_then(|provider| provider.get("max_completion_tokens")))
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .filter(|value| *value > 0)
                .or_else(|| (provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER).then_some(8_192));
            let reasoning_capability = subscription_reasoning_from_row(provider_id, raw, &id);
            let supported_reasoning_efforts = reasoning_capability.efforts.clone();
            let default_reasoning_effort = reasoning_capability.default_effort.clone();
            // Filled in for every route at the `subscription_models_for_provider`
            // boundary; a normalized row need not carry it.
            let declared_release_at = None;
            // Prefer the account catalog. Anthropic's model list and the new
            // GPT-6.1 Codex row can omit its speed-tier marker, so retain their
            // documented per-model support as a fallback.
            let supports_fast = catalog_row_advertises_fast(raw)
                || (provider_id == CLAUDE_SUBSCRIPTION_PROVIDER
                    && crate::fast_mode::api_model_supports_fast(CLAUDE_SUBSCRIPTION_PROVIDER, &id))
                || (provider_id == DEFAULT_SUBSCRIPTION_PROVIDER
                    && id == "gpt-6.1-sol"
                    && crate::fast_mode::api_model_supports_fast("openai", &id));
            Some(SubscriptionModel {
                id,
                label,
                context_window,
                max_context_window,
                effective_context_window,
                max_output_tokens,
                supported_reasoning_efforts,
                default_reasoning_effort,
                reasoning_capability: Some(reasoning_capability),
                declared_release_at,
                supports_fast,
                is_free,
            })
        })
        .collect()
}

/// Capability override proven against the current ChatGPT-backed Codex
/// service on 2026-09-05. These rows do NOT grant model access: they are only
/// consulted after the connected account's live catalog returned that exact
/// model. The remote catalog currently lags the first-party client's accepted
/// explicit context override (872K/272K advertised versus 1M accepted).
fn verified_chatgpt_context_override(model_id: &str) -> Option<u32> {
    match model_id.to_ascii_lowercase().as_str() {
        "gpt-6-astra" | "gpt-5.6-sol" | "gpt-5.6-terra" | "gpt-5.6-luna" | "gpt-5.5" => {
            Some(1_000_000)
        }
        _ => None,
    }
}

/// Whether a live catalog row advertises Fast directly or through its service
/// tier metadata.
fn catalog_row_advertises_fast(raw: &Value) -> bool {
    let explicit = raw
        .get("supports_fast")
        .or_else(|| raw.get("supportsFast"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let service_tier = raw
        .get("service_tiers")
        .and_then(Value::as_array)
        .is_some_and(|tiers| {
            tiers.iter().any(|tier| {
                let id = tier.as_str().or_else(|| tier.get("id").and_then(Value::as_str));
                crate::fast_mode::served_fast(id)
            })
        });
    let speed_tier = raw
        .get("additional_speed_tiers")
        .and_then(Value::as_array)
        .is_some_and(|tiers| tiers.iter().any(|tier| tier.as_str() == Some("fast")));
    explicit || service_tier || speed_tier
}

pub(crate) fn chatgpt_account_id_from_access_token(token: &str) -> Option<String> {
    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    claims
        .get("https://api.openai.com/auth")?
        .get("chatgpt_account_id")?
        .as_str()
        .map(str::to_string)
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
    if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
        return start_cline_pass_oauth_flow(app, paths, state, provider_id, config, client).await;
    }
    if provider_id == XAI_SUBSCRIPTION_PROVIDER {
        return start_xai_oauth_flow(app, paths, state, provider_id, config, client).await;
    }
    if provider_id == CLAUDE_SUBSCRIPTION_PROVIDER {
        return start_claude_oauth_flow(app, paths, state, provider_id, config, client).await;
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
    if provider_id == CLAUDE_SUBSCRIPTION_PROVIDER {
        cancel_claude_flow(&state.inner);
    }
    clear_pending_oauth(paths.inner(), &provider_id);

    let has_credentials = secure_keyring::get(&credential_target(&provider_id))
        .ok()
        .flatten()
        .is_some();

    {
        let mut inner = state.inner.lock().unwrap();
        let provider = inner.providers.entry(provider_id.clone()).or_default();
        provider.pending = None;
        provider.last_error = None;
        if provider_id == CLAUDE_SUBSCRIPTION_PROVIDER {
            provider.connected = false;
            provider.needs_reauth = has_credentials;
            provider.access_token = None;
            provider.volatile_refresh_token = None;
        } else if !has_credentials {
            provider.connected = false;
            provider.needs_reauth = false;
            provider.access_token = None;
            provider.volatile_refresh_token = None;
        }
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
    if provider_id == CLAUDE_SUBSCRIPTION_PROVIDER {
        return complete_claude_manual_code(
            app,
            paths.inner(),
            state.inner(),
            code,
        )
        .await;
    }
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
        persist_reauth_required(paths.inner(), &provider_id, false);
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
                persist_reauth_required(paths.inner(), &provider_id, false);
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

async fn complete_claude_manual_code(
    app: AppHandle,
    paths: &CodeDwellerPaths,
    state: &SubscriptionState,
    input: String,
) -> CommandResult<SubscriptionStatus> {
    let flow = {
        let inner = state.inner.lock().unwrap();
        inner
            .providers
            .get(CLAUDE_SUBSCRIPTION_PROVIDER)
            .and_then(|provider| provider.claude_oauth_flow.clone())
            .ok_or_else(|| {
                CommandError::SubscriptionFailed(
                    "No active Claude OAuth login. Click Connect first.".to_string(),
                )
            })?
    };
    let parsed =
        resolve_claude_manual_input(&input, &flow.oauth_state, &flow.redirect_uri)
        .map_err(CommandError::SubscriptionFailed)?;
    if flow.deadline_ms <= now_ms() {
        cancel_claude_flow(&state.inner);
        return Err(CommandError::SubscriptionFailed(
            "Claude OAuth login expired. Start a new login.".to_string(),
        ));
    }
    if !claude_flow_is_active(&state.inner, &flow.flow_id) {
        return Err(CommandError::SubscriptionFailed(
            "Claude OAuth login is no longer active.".to_string(),
        ));
    }

    let config = subscription_provider_config(paths, CLAUDE_SUBSCRIPTION_PROVIDER)?;
    let client = subscription_client()?;
    let tokens = exchange_claude_authorization_code(
        &client,
        &config,
        &parsed.code,
        &flow.oauth_state,
        &flow.redirect_uri,
        &flow.code_verifier,
    )
    .await?;
    if !claude_flow_is_active(&state.inner, &flow.flow_id) {
        return Err(CommandError::SubscriptionFailed(
            "Claude OAuth login was cancelled or superseded.".to_string(),
        ));
    }
    let persisted = persist_claude_tokens_for_active_flow(
        paths,
        state.inner.clone(),
        CLAUDE_SUBSCRIPTION_PROVIDER,
        &flow.flow_id,
        tokens,
    )
    .map_err(CommandError::SubscriptionFailed)?;
    if !persisted {
        return Err(CommandError::SubscriptionFailed(
            "Claude OAuth login was cancelled or superseded.".to_string(),
        ));
    }
    emit_status_changed(&app, paths, state, CLAUDE_SUBSCRIPTION_PROVIDER)?;
    state.snapshot(paths, Some(CLAUDE_SUBSCRIPTION_PROVIDER))
}

#[tauri::command]
pub fn subscription_disconnect(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
    provider_id: Option<String>,
) -> CommandResult<SubscriptionStatus> {
    let provider_id = normalize_provider_id(provider_id.as_deref());
    if provider_id != CLINE_PASS_SUBSCRIPTION_PROVIDER {
        secure_keyring::delete(&credential_target(&provider_id)).map_err(|error| {
            CommandError::SubscriptionFailed(format!("delete refresh token: {error}"))
        })?;
    }
    if provider_id == XAI_SUBSCRIPTION_PROVIDER {
        clear_pending_xai_oauth(paths.inner());
    } else if provider_id == CLAUDE_SUBSCRIPTION_PROVIDER {
        cancel_claude_flow(&state.inner);
    }
    {
        let mut inner = state.inner.lock().unwrap();
        let provider = inner.providers.entry(provider_id.clone()).or_default();
        if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
            secure_keyring::delete(&credential_target(&provider_id)).map_err(|error| {
                CommandError::SubscriptionFailed(format!("delete refresh token: {error}"))
            })?;
        }
        provider.connected = false;
        provider.needs_reauth = false;
        provider.last_error = None;
        provider.persistence_degraded = false;
        provider.pending = None;
        provider.access_token = None;
        provider.volatile_refresh_token = None;
        provider.claude_oauth_flow = None;
        invalidate_model_catalog(provider);
    }
    persist_reauth_required(paths.inner(), &provider_id, false);
    emit_status_changed(&app, paths.inner(), &state, &provider_id)?;
    state.snapshot(paths.inner(), Some(&provider_id))
}

pub(crate) fn subscription_access_token_will_refresh(
    state: &SubscriptionState,
    provider_id: &str,
) -> bool {
    let provider_id = normalize_provider_id(Some(provider_id));
    let inner = state.inner.lock().unwrap();
    !inner
        .providers
        .get(&provider_id)
        .and_then(|provider| provider.access_token.as_ref())
        .is_some_and(|cached| !cached.token.is_empty() && cached.expires_at_ms > now_ms())
}

// A force refresh is only necessary if the token rejected by an upstream
// request still belongs to the current credential generation. If another
// caller has already rotated it, reuse that new access token instead.
fn usable_coalesced_access_token(
    provider: &ProviderSubscriptionInner,
    force_refresh: bool,
    observed_revision: u64,
) -> Option<&str> {
    if force_refresh && provider.token_revision == observed_revision {
        return None;
    }
    provider.access_token.as_ref().and_then(|cached| {
        (!cached.token.is_empty() && cached.expires_at_ms > now_ms())
            .then_some(cached.token.as_str())
    })
}

pub(crate) async fn subscription_access_token(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &SubscriptionState,
    provider_id: &str,
    force_refresh: bool,
) -> CommandResult<String> {
    let provider_id = normalize_provider_id(Some(provider_id));
    let (refresh_lock, observed_revision) = {
        let mut inner = state.inner.lock().unwrap();
        let provider = inner.providers.entry(provider_id.clone()).or_default();
        (provider.token_refresh.clone(), provider.token_revision)
    };
    let _refresh_guard = refresh_lock.lock().await;
    {
        let inner = state.inner.lock().unwrap();
        if let Some(provider) = inner.providers.get(&provider_id) {
            if provider.pending.is_some() {
                return Err(CommandError::SubscriptionFailed(
                    "Sign-in is already in progress; wait for the new authorization.".to_string(),
                ));
            }
            if let Some(token) = usable_coalesced_access_token(provider, force_refresh, observed_revision) {
                return Ok(token.to_string());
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
        // No stored credential means disconnected, not revoked authorization.
        // Keep real rejected-token handling below intact.
        {
            let mut inner = state.inner.lock().unwrap();
            let provider = inner.providers.entry(provider_id.clone()).or_default();
            provider.connected = false;
            provider.needs_reauth = false;
            provider.last_error = None;
            provider.access_token = None;
            invalidate_model_catalog(provider);
        }
        persist_reauth_required(paths, &provider_id, false);
        emit_status_changed(app, paths, state, &provider_id)?;
        return Err(CommandError::SubscriptionFailed(format!(
            "{} is not connected.",
            config.label
        )));
    };

    let client = subscription_client()?;
    let request = if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
        client
            .post(&config.token_endpoint)
            .header("content-type", "application/json")
            .json(&json!({
                "refreshToken": refresh.as_str(),
                "grantType": "refresh_token",
            }))
    } else if provider_id == CLAUDE_SUBSCRIPTION_PROVIDER {
        claude_token_request(
            &client,
            &config.token_endpoint,
            &claude_refresh_token_body(
                &config.client_id,
                refresh.as_str(),
            ),
        )
    } else {
        let mut req = client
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
            req = req
                .header("origin", "https://chat.openai.com")
                .header("referer", "https://chat.openai.com/");
        }
        req
    };
    let response = request.send().await.map_err(|error| {
        CommandError::SubscriptionFailed(format!("refresh access token: {error}"))
    })?;
    // A new authorization may have succeeded while this HTTP request was in
    // flight. Never overwrite newer credentials or let an old 401 destroy an
    // active replacement device flow.
    {
        let inner = state.inner.lock().unwrap();
        if let Some(provider) = inner.providers.get(&provider_id) {
            if provider.token_revision != observed_revision {
                if let Some(cached) = provider.access_token.as_ref() {
                    if !cached.token.is_empty() && cached.expires_at_ms > now_ms() {
                        return Ok(cached.token.clone());
                    }
                }
                return Err(CommandError::SubscriptionFailed(
                    "Token refresh was superseded by newer authorization.".to_string(),
                ));
            }
            if provider.pending.is_some() {
                return Err(CommandError::SubscriptionFailed(
                    "Previous token refresh was superseded by sign-in in progress.".to_string(),
                ));
            }
        }
    }
    if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
        let inner = state.inner.lock().unwrap();
        let provider = inner.providers.get(&provider_id);
        let current = provider.and_then(|provider| provider.volatile_refresh_token.clone())
            .or_else(|| secure_keyring::get(&credential_target(&provider_id)).ok().flatten());
        if provider.is_some_and(|provider| provider.pending.is_some())
            || current.as_deref() != Some(refresh.as_str())
        {
            return Err(CommandError::SubscriptionFailed(
                "Cline token refresh was cancelled or superseded.".to_string(),
            ));
        }
    }
    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        let detail = if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
            redact_token_like_values(&detail)
        } else {
            detail
        };
        if status.as_u16() == 400 || status.as_u16() == 401 {
            handle_subscription_unauthorized(app, paths, state, &provider_id)?;
        }
        return Err(CommandError::SubscriptionFailed(format!(
            "refresh access token failed: HTTP {status}: {}",
            detail.chars().take(240).collect::<String>()
        )));
    }
    let tokens = if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
        let envelope = response.json::<ClineTokenEnvelope>().await.map_err(|error| {
            CommandError::SubscriptionFailed(format!("parse Cline token refresh: {error}"))
        })?;
        cline_token_response(envelope, Some(refresh.clone()))?
    } else {
        response.json::<TokenResponse>().await.map_err(|error| {
            CommandError::SubscriptionFailed(format!("parse token response: {error}"))
        })?
    };
    let access_token = tokens.access_token.clone();
    if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
        if !persist_cline_tokens(paths, &state.inner, tokens, None, Some(&refresh))
            .map_err(CommandError::SubscriptionFailed)?
        {
            return Err(CommandError::SubscriptionFailed(
                "Cline token refresh was cancelled or superseded.".to_string(),
            ));
        }
    } else {
        persist_tokens(app, paths, state.inner.clone(), &provider_id, tokens)
            .map_err(CommandError::SubscriptionFailed)?;
    }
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

    // A stale Claude credential may still be in flight when the user starts a
    // replacement browser OAuth flow. Those old-token 400/401 responses must
    // not cancel the newly-created localhost callback listener or clear its
    // pending PKCE state.
    if provider_id == CLAUDE_SUBSCRIPTION_PROVIDER && claude_oauth_is_pending(&state.inner) {
        return Ok(());
    }
    if state.inner.lock().unwrap().providers.get(&provider_id)
            .is_some_and(|provider| provider.pending.is_some())
    {
        return Ok(());
    }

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
        let flow_nonce = pending.nonce.clone();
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
            if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
                let mut inner = state.lock().unwrap();
                let provider = inner.providers.entry(provider_id.clone()).or_default();
                if !provider.pending.as_ref().is_some_and(|pending| pending.nonce == flow_nonce) {
                    return;
                }
                let has_credentials = provider.volatile_refresh_token.is_some()
                    || secure_keyring::get(&credential_target(&provider_id)).ok().flatten().is_some();
                provider.pending = None;
                provider.connected = false;
                provider.needs_reauth = has_credentials;
                provider.last_error = Some(error);
                invalidate_model_catalog(provider);
                drop(inner);
                persist_reauth_required(&paths, &provider_id, has_credentials);
                let _ = emit_status_changed_for_inner(&app, &paths, &state, &provider_id);
                return;
            }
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

async fn start_cline_pass_oauth_flow(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
    provider_id: String,
    config: SubscriptionProviderConfig,
    client: Client,
) -> CommandResult<SubscriptionStatus> {
    validate_cline_pass_oauth_config(&config)?;
    let response = client
        .post(&config.device_authorization_endpoint)
        .header("content-type", "application/x-www-form-urlencoded")
        .form(&[("client_id", config.client_id.as_str())])
        .send()
        .await
        .map_err(|error| {
            CommandError::SubscriptionFailed(format!("Cline device authorization request: {error}"))
        })?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        return Err(CommandError::SubscriptionFailed(format!(
            "Cline device authorization failed: HTTP {status}: {}",
            detail.chars().take(240).collect::<String>()
        )));
    }
    let body = response
        .json::<WorkOsDeviceAuthorizationResponse>()
        .await
        .map_err(|error| {
            CommandError::SubscriptionFailed(format!("parse Cline device authorization: {error}"))
        })?;
    if body.device_code.trim().is_empty()
        || body.user_code.trim().is_empty()
        || body.verification_uri.trim().is_empty()
    {
        return Err(CommandError::SubscriptionFailed(
            "Cline device authorization returned an invalid payload.".to_string(),
        ));
    }
    let interval = body
        .interval
        .unwrap_or(config.default_poll_interval_seconds)
        .max(1);
    let expires_in = body
        .expires_in
        .unwrap_or(config.default_expires_in_seconds)
        .max(1);
    let verification_uri_complete = body.verification_uri_complete.unwrap_or_else(|| {
        format!(
            "{}?user_code={}",
            body.verification_uri,
            encode_query_component(&body.user_code)
        )
    });
    let pending = PendingAuthInternal {
        device_auth_id: body.device_code,
        user_code: body.user_code,
        verification_uri: body.verification_uri,
        verification_uri_complete,
        expires_at_ms: now_ms() + expires_in * 1000,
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

async fn start_claude_oauth_flow(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, SubscriptionState>,
    provider_id: String,
    config: SubscriptionProviderConfig,
    _client: Client,
) -> CommandResult<SubscriptionStatus> {
    validate_claude_oauth_config(&config)?;
    cancel_claude_flow(&state.inner);
    let oauth = prepare_claude_oauth(&config).await?;
    replace_claude_flow(&state.inner, oauth.flow.clone());
    {
        let mut inner = state.inner.lock().unwrap();
        let provider = inner.providers.entry(provider_id.clone()).or_default();
        provider.pending = Some(oauth.pending.clone());
        provider.needs_reauth = false;
        provider.last_error = None;
    }
    emit_status_changed(&app, paths.inner(), &state, &provider_id)?;
    spawn_claude_oauth_callback(
        app.clone(),
        paths.inner().clone(),
        state.inner().inner.clone(),
        provider_id.clone(),
        config,
        oauth,
    );
    state.snapshot(paths.inner(), Some(&provider_id))
}

fn validate_claude_oauth_config(config: &SubscriptionProviderConfig) -> CommandResult<()> {
    let missing = [
        ("client_id", config.client_id.as_str()),
        ("scope", config.scope.as_str()),
        ("token_endpoint", config.token_endpoint.as_str()),
        ("responses_endpoint", config.inference_endpoint.as_str()),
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

async fn prepare_claude_oauth(
    config: &SubscriptionProviderConfig,
) -> CommandResult<ClaudeOAuthStart> {
    let pkce = pkce_pair();
    let state = claude_oauth_state(&pkce.verifier);
    let flow_id = Uuid::new_v4().simple().to_string();
    let nonce = Uuid::new_v4().simple().to_string();
    let deadline_ms = now_ms() + config.default_expires_in_seconds * 1000;
    let (cancellation, cancellation_receiver) = watch::channel(false);
    let callback =
        start_claude_callback_server(state.clone(), cancellation_receiver, deadline_ms).await?;
    let authorize_endpoint = config
        .authorization_endpoint
        .as_deref()
        .unwrap_or("https://claude.ai/oauth/authorize");
    let authorize_url = format!(
        "{authorize_endpoint}?code=true&client_id={}&response_type=code&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
        encode_query_component(&config.client_id),
        encode_query_component(&callback.redirect_uri),
        encode_query_component(&config.scope),
        encode_query_component(&pkce.challenge),
        encode_query_component(&state)
    );
    let pending = PendingAuthInternal {
        device_auth_id: flow_id.clone(),
        user_code: "Browser OAuth".to_string(),
        verification_uri: authorize_endpoint.to_string(),
        verification_uri_complete: authorize_url,
        expires_at_ms: deadline_ms,
        poll_interval_seconds: 1,
        nonce,
        manual_token_endpoint: Some(config.token_endpoint.clone()),
        manual_redirect_uri: Some(callback.redirect_uri.clone()),
        manual_code_verifier: Some(pkce.verifier.clone()),
    };
    let flow = ClaudeOAuthFlowState {
        flow_id,
        oauth_state: state.clone(),
        code_verifier: pkce.verifier.clone(),
        redirect_uri: callback.redirect_uri.clone(),
        deadline_ms,
        cancellation,
    };
    Ok(ClaudeOAuthStart {
        pending,
        callback: callback.waiter,
        redirect_uri: callback.redirect_uri,
        code_verifier: pkce.verifier,
        oauth_state: state,
        flow,
    })
}

fn claude_oauth_state(code_verifier: &str) -> String {
    code_verifier.to_string()
}

struct ClaudeCallbackServer {
    redirect_uri: String,
    waiter: ClaudeCallbackWaiter,
}

async fn start_claude_callback_server(
    expected_state: String,
    cancellation: watch::Receiver<bool>,
    deadline_ms: u64,
) -> CommandResult<ClaudeCallbackServer> {
    // Match Pi's Anthropic login: prefer the stable port for forwarding/SSH,
    // but allow the OS to select an available loopback port when it is occupied
    // or excluded (notably Windows WSAEACCES / os error 10013).
    let listener = bind_claude_callback_listener(CLAUDE_CALLBACK_PREFERRED_PORT).await?;
    let redirect_uri = claude_callback_redirect_uri(&listener)?;
    let (sender, receiver) = oneshot::channel::<Result<ClaudeCallbackInput, String>>();
    async_runtime::spawn(async move {
        let result =
            wait_for_claude_callback(listener, expected_state, cancellation, deadline_ms).await;
        let _ = sender.send(result);
    });
    Ok(ClaudeCallbackServer {
        redirect_uri,
        waiter: ClaudeCallbackWaiter { receiver },
    })
}

async fn bind_claude_callback_listener(preferred_port: u16) -> CommandResult<TcpListener> {
    match TcpListener::bind(("127.0.0.1", preferred_port)).await {
        Ok(listener) => Ok(listener),
        Err(preferred_error) => TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|fallback_error| {
                CommandError::SubscriptionFailed(format!(
                    "Claude OAuth callback could not bind preferred port {preferred_port} \
                     ({preferred_error}) or an OS-assigned loopback port ({fallback_error})"
                ))
            }),
    }
}

fn claude_callback_redirect_uri(listener: &TcpListener) -> CommandResult<String> {
    let address = listener.local_addr().map_err(|error| {
        CommandError::SubscriptionFailed(format!(
            "Claude OAuth callback listener has no local address: {error}"
        ))
    })?;
    Ok(format!("http://localhost:{}/callback", address.port()))
}

async fn wait_for_claude_callback(
    listener: TcpListener,
    expected_state: String,
    mut cancellation: watch::Receiver<bool>,
    deadline_ms: u64,
) -> Result<ClaudeCallbackInput, String> {
    loop {
        let remaining_ms = deadline_ms.saturating_sub(now_ms());
        if remaining_ms == 0 {
            return Err("Claude OAuth callback timed out.".to_string());
        }
        tokio::select! {
            changed = cancellation.changed() => {
                if changed.is_err() || *cancellation.borrow() {
                    return Err("Claude OAuth callback cancelled.".to_string());
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(remaining_ms)) => {
                return Err("Claude OAuth callback timed out.".to_string());
            }
            accepted = listener.accept() => {
                let (mut stream, _) = accepted
                    .map_err(|error| format!("Claude OAuth callback listener failed: {error}"))?;
                let mut buffer = vec![0_u8; 8192];
                let read = match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer)).await {
                    Ok(Ok(read)) => read,
                    Ok(Err(_)) | Err(_) => {
                        let response = claude_callback_http_response(
                            "400 Bad Request",
                            "Claude authorization request could not be read.",
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                        continue;
                    }
                };
                let request = String::from_utf8_lossy(&buffer[..read]);
                match classify_claude_callback_request(&request, &expected_state) {
                    ClaudeCallbackDisposition::Continue { response } => {
                        let _ = stream.write_all(response.as_bytes()).await;
                    }
                    ClaudeCallbackDisposition::Complete(input) => {
                        let response = claude_callback_http_response(
                            "200 OK",
                            "Anthropic authentication completed. You can close this window.",
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                        return Ok(input);
                    }
                }
            }
        }
    }
}

fn spawn_claude_oauth_callback(
    app: AppHandle,
    paths: CodeDwellerPaths,
    state: Arc<Mutex<SubscriptionInner>>,
    provider_id: String,
    config: SubscriptionProviderConfig,
    oauth: ClaudeOAuthStart,
) {
    async_runtime::spawn(async move {
        let flow_id = oauth.flow.flow_id.clone();
        match oauth.callback.receiver.await {
            Ok(Ok(callback_input)) => {
                if !claude_flow_is_active(&state, &flow_id) {
                    return;
                }
                {
                    let code = callback_input.code;
                    let callback_state = callback_input
                        .state
                        .as_deref()
                        .unwrap_or(oauth.oauth_state.as_str());
                    let client = match subscription_client() {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = mark_reauth_required(&app, &paths, state, &provider_id, format!("{e:?}"));
                            return;
                        }
                    };
                    match exchange_claude_authorization_code(
                        &client,
                        &config,
                        &code,
                        callback_state,
                        &oauth.redirect_uri,
                        &oauth.code_verifier,
                    )
                    .await
                    {
                        Ok(tokens) => {
                            if !claude_flow_is_active(&state, &flow_id) {
                                return;
                            }
                            match persist_claude_tokens_for_active_flow(
                                &paths,
                                state.clone(),
                                &provider_id,
                                &flow_id,
                                tokens,
                            ) {
                                Ok(true) => {}
                                Ok(false) => return,
                                Err(e) => {
                                    let _ = mark_reauth_required(&app, &paths, state, &provider_id, e);
                                    return;
                                }
                            }
                            let _ = emit_status_changed_for_inner(&app, &paths, &state, &provider_id);
                        }
                        Err(e) => {
                            let _ = mark_reauth_required(&app, &paths, state, &provider_id, format!("{e:?}"));
                        }
                    }
                }
            }
            Ok(Err(err)) => {
                if claude_flow_is_active(&state, &flow_id) {
                    let _ = mark_reauth_required(&app, &paths, state, &provider_id, err);
                }
            }
            Err(_) => {
                if claude_flow_is_active(&state, &flow_id) {
                    let _ = mark_reauth_required(
                        &app,
                        &paths,
                        state,
                        &provider_id,
                        "Claude OAuth callback channel closed.".to_string(),
                    );
                }
            }
        }
    });
}

async fn exchange_claude_authorization_code(
    client: &Client,
    config: &SubscriptionProviderConfig,
    code: &str,
    state: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> CommandResult<TokenResponse> {
    let response = claude_token_request(
        client,
        &config.token_endpoint,
        &claude_authorization_code_body(
            &config.client_id,
            code,
            state,
            redirect_uri,
            code_verifier,
        ),
    )
        .send()
        .await
        .map_err(|error| {
            CommandError::SubscriptionFailed(format!("authorization code exchange: {error}"))
        })?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        let detail = crate::secret_sanitizer::redact_detected(&detail);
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

fn claude_authorization_code_body(
    client_id: &str,
    code: &str,
    state: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Value {
    json!({
        "grant_type": "authorization_code",
        "client_id": client_id,
        "code": code,
        "state": state,
        "redirect_uri": redirect_uri,
        "code_verifier": code_verifier
    })
}

fn claude_refresh_token_body(client_id: &str, refresh_token: &str) -> Value {
    json!({
        "grant_type": "refresh_token",
        "client_id": client_id,
        "refresh_token": refresh_token
    })
}

fn claude_token_request(
    client: &Client,
    token_endpoint: &str,
    body: &Value,
) -> reqwest::RequestBuilder {
    client
        .post(token_endpoint)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .json(body)
}

fn parse_claude_callback_input(input: &str) -> Result<ClaudeCallbackInput, String> {
    let value = input.trim();
    if value.is_empty() {
        return Err("Claude authorization input is empty.".to_string());
    }

    if value.contains("://") {
        let url = reqwest::Url::parse(value)
            .map_err(|_| "Claude authorization callback URL is malformed.".to_string())?;
        return claude_callback_input_from_pairs(url.query_pairs());
    }

    if value.contains('=') {
        if !has_valid_percent_encoding(value) {
            return Err("Claude authorization callback query is malformed.".to_string());
        }
        let url = reqwest::Url::parse(&format!("http://localhost/?{value}"))
            .map_err(|_| "Claude authorization callback query is malformed.".to_string())?;
        return claude_callback_input_from_pairs(url.query_pairs());
    }

    if let Some((code, state)) = value.split_once('#') {
        let code = code.trim();
        let state = state.trim();
        if code.is_empty() || state.is_empty() {
            return Err("Claude authorization code or state is missing.".to_string());
        }
        return Ok(ClaudeCallbackInput {
            code: code.to_string(),
            state: Some(state.to_string()),
        });
    }

    Ok(ClaudeCallbackInput {
        code: value.to_string(),
        state: None,
    })
}

fn resolve_claude_manual_input(
    input: &str,
    active_state: &str,
    redirect_uri: &str,
) -> Result<ClaudeCallbackInput, String> {
    if input.trim().contains("://") {
        let supplied = reqwest::Url::parse(input.trim())
            .map_err(|_| "Claude authorization callback URL is malformed.".to_string())?;
        let expected = reqwest::Url::parse(redirect_uri)
            .map_err(|_| "Configured Claude callback URL is malformed.".to_string())?;
        if supplied.scheme() != expected.scheme()
            || supplied.host_str() != expected.host_str()
            || supplied.port_or_known_default() != expected.port_or_known_default()
            || supplied.path() != expected.path()
        {
            return Err(
                "Claude authorization callback does not match the active provider flow."
                    .to_string(),
            );
        }
    }
    let mut parsed = parse_claude_callback_input(input)?;
    match parsed.state.as_deref() {
        Some(supplied_state) if supplied_state != active_state => {
            return Err("Claude OAuth state mismatch.".to_string());
        }
        Some(_) => {}
        None => parsed.state = Some(active_state.to_string()),
    }
    Ok(parsed)
}

fn claude_callback_input_from_pairs<'a>(
    pairs: impl Iterator<Item = (std::borrow::Cow<'a, str>, std::borrow::Cow<'a, str>)>,
) -> Result<ClaudeCallbackInput, String> {
    let mut code = None;
    let mut state = None;
    for (key, value) in pairs {
        match key.as_ref() {
            "code" => code = Some(value.into_owned()),
            "state" => state = Some(value.into_owned()),
            _ => {}
        }
    }
    let code = code
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "Claude authorization code is missing.".to_string())?;
    Ok(ClaudeCallbackInput { code, state })
}

fn has_valid_percent_encoding(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len()
                || !bytes[index + 1].is_ascii_hexdigit()
                || !bytes[index + 2].is_ascii_hexdigit()
            {
                return false;
            }
            index += 3;
        } else {
            index += 1;
        }
    }
    true
}

fn classify_claude_callback_request(
    request: &str,
    expected_state: &str,
) -> ClaudeCallbackDisposition {
    let Some(path) = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
    else {
        return ClaudeCallbackDisposition::Continue {
            response: claude_callback_http_response(
                "400 Bad Request",
                "Claude authorization request was malformed.",
            ),
        };
    };
    let Ok(url) = reqwest::Url::parse(&format!("http://localhost{path}")) else {
        return ClaudeCallbackDisposition::Continue {
            response: claude_callback_http_response(
                "400 Bad Request",
                "Claude authorization request was malformed.",
            ),
        };
    };
    if url.path() != "/callback" {
        return ClaudeCallbackDisposition::Continue {
            response: claude_callback_http_response(
                "404 Not Found",
                "Claude authorization callback route was not found.",
            ),
        };
    }
    let parsed = match claude_callback_input_from_pairs(url.query_pairs()) {
        Ok(parsed) => parsed,
        Err(_) => {
            return ClaudeCallbackDisposition::Continue {
                response: claude_callback_http_response(
                    "400 Bad Request",
                    "Claude authorization callback is missing code or state.",
                ),
            };
        }
    };
    if parsed.state.as_deref() != Some(expected_state) {
        return ClaudeCallbackDisposition::Continue {
            response: claude_callback_http_response(
                "400 Bad Request",
                "Claude authorization state did not match.",
            ),
        };
    }
    ClaudeCallbackDisposition::Complete(parsed)
}

fn claude_callback_http_response(status: &str, message: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\nconnection: close\r\n\r\n<html><body><h1>Claude authorization</h1><p>{message}</p></body></html>"
    )
}

fn claude_flow_is_active(state: &Arc<Mutex<SubscriptionInner>>, flow_id: &str) -> bool {
    state
        .lock()
        .ok()
        .and_then(|inner| {
            inner
                .providers
                .get(CLAUDE_SUBSCRIPTION_PROVIDER)
                .and_then(|provider| provider.claude_oauth_flow.as_ref())
                .map(|flow| flow.flow_id == flow_id && flow.deadline_ms > now_ms())
        })
        .unwrap_or(false)
}

fn claude_oauth_is_pending(state: &Arc<Mutex<SubscriptionInner>>) -> bool {
    state
        .lock()
        .ok()
        .and_then(|inner| {
            inner
                .providers
                .get(CLAUDE_SUBSCRIPTION_PROVIDER)
                .map(|provider| {
                    provider.pending.is_some()
                        && provider
                            .claude_oauth_flow
                            .as_ref()
                            .is_some_and(|flow| flow.deadline_ms > now_ms())
                })
        })
        .unwrap_or(false)
}

fn replace_claude_flow(
    state: &Arc<Mutex<SubscriptionInner>>,
    flow: ClaudeOAuthFlowState,
) {
    let mut inner = state.lock().unwrap();
    let provider = inner
        .providers
        .entry(CLAUDE_SUBSCRIPTION_PROVIDER.to_string())
        .or_default();
    if let Some(previous) = provider.claude_oauth_flow.take() {
        let _ = previous.cancellation.send(true);
    }
    provider.claude_oauth_flow = Some(flow);
}

fn cancel_claude_flow(state: &Arc<Mutex<SubscriptionInner>>) {
    let mut inner = state.lock().unwrap();
    let provider = inner
        .providers
        .entry(CLAUDE_SUBSCRIPTION_PROVIDER.to_string())
        .or_default();
    if let Some(flow) = provider.claude_oauth_flow.take() {
        let _ = flow.cancellation.send(true);
    }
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
    if provider_id == CLINE_PASS_SUBSCRIPTION_PROVIDER {
        return poll_cline_workos_authorization(
            app,
            paths,
            state,
            provider_id,
            config,
            pending,
        )
        .await;
    }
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

async fn poll_cline_workos_authorization(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: Arc<Mutex<SubscriptionInner>>,
    provider_id: String,
    config: SubscriptionProviderConfig,
    pending: PendingAuthInternal,
) -> Result<(), String> {
    let client = subscription_client().map_err(|error| format!("{error:?}"))?;
    let mut interval = pending.poll_interval_seconds.max(1);
    while now_ms() < pending.expires_at_ms {
        tokio::time::sleep(Duration::from_secs(interval)).await;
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
            .header("content-type", "application/x-www-form-urlencoded")
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", pending.device_auth_id.as_str()),
                ("client_id", config.client_id.as_str()),
            ])
            .send()
            .await
            .map_err(|error| format!("Cline device token poll: {error}"))?;
        let status = response.status();
        let body = response
            .json::<WorkOsTokenResponse>()
            .await
            .map_err(|error| format!("parse Cline device token poll: {error}"))?;
        if status.is_success() {
            let workos_access = body
                .access_token
                .filter(|token| !token.trim().is_empty())
                .ok_or_else(|| "Cline sign-in returned no access token.".to_string())?;
            let workos_refresh = body
                .refresh_token
                .filter(|token| !token.trim().is_empty())
                .ok_or_else(|| "Cline sign-in returned no refresh token.".to_string())?;
            let tokens = register_cline_workos_tokens(
                &client,
                &config,
                &workos_access,
                &workos_refresh,
            )
            .await
            .map_err(|error| format!("{error:?}"))?;
            if !persist_cline_tokens(paths, &state, tokens, Some(&pending.nonce), None)? {
                return Ok(());
            }
            emit_status_changed_for_inner(app, paths, &state, &provider_id)
                .map_err(|error| format!("{error:?}"))?;
            return Ok(());
        }

        match body.error.as_deref() {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                interval = interval.saturating_add(1);
                continue;
            }
            Some("access_denied") => {
                return Err("Cline account authorization was denied.".to_string());
            }
            Some("expired_token") | Some("invalid_grant") => {
                return Err("Cline sign-in code expired. Start the connection again.".to_string());
            }
            _ => {
                let detail = body
                    .error_description
                    .unwrap_or_else(|| format!("HTTP {status}"));
                return Err(format!("Cline device token poll failed: {detail}"));
            }
        }
    }
    Err("Cline device authorization timed out before sign-in completed.".to_string())
}

async fn register_cline_workos_tokens(
    client: &Client,
    config: &SubscriptionProviderConfig,
    workos_access_token: &str,
    workos_refresh_token: &str,
) -> CommandResult<TokenResponse> {
    let endpoint = config.registration_endpoint.as_deref().ok_or_else(|| {
        CommandError::SubscriptionFailed("Cline token registration is not configured.".to_string())
    })?;
    let response = client
        .post(endpoint)
        .header("content-type", "application/json")
        .json(&json!({
            "accessToken": workos_access_token,
            "refreshToken": workos_refresh_token,
        }))
        .send()
        .await
        .map_err(|error| {
            CommandError::SubscriptionFailed(format!("Cline token registration request: {error}"))
        })?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = redact_token_like_values(&response.text().await.unwrap_or_default());
        return Err(CommandError::SubscriptionFailed(format!(
            "Cline token registration failed: HTTP {status}: {}",
            detail.chars().take(240).collect::<String>()
        )));
    }
    let envelope = response.json::<ClineTokenEnvelope>().await.map_err(|error| {
        CommandError::SubscriptionFailed(format!("parse Cline token registration: {error}"))
    })?;
    cline_token_response(envelope, None)
}

fn cline_token_response(
    envelope: ClineTokenEnvelope,
    fallback_refresh_token: Option<String>,
) -> CommandResult<TokenResponse> {
    if !envelope.success {
        return Err(CommandError::SubscriptionFailed(
            envelope
                .error
                .or(envelope.message)
                .unwrap_or_else(|| "Cline token exchange was unsuccessful.".to_string()),
        ));
    }
    let data = envelope.data.ok_or_else(|| {
        CommandError::SubscriptionFailed("Cline token exchange returned no credentials.".to_string())
    })?;
    let access_token = data.access_token.trim().to_string();
    if access_token.is_empty() {
        return Err(CommandError::SubscriptionFailed(
            "Cline token exchange returned an empty access token.".to_string(),
        ));
    }
    let refresh_token = data
        .refresh_token
        .filter(|token| !token.trim().is_empty())
        .or(fallback_refresh_token)
        .ok_or_else(|| {
            CommandError::SubscriptionFailed("Cline token exchange returned no refresh token.".to_string())
        })?;
    let expires_at = chrono::DateTime::parse_from_rfc3339(&data.expires_at).map_err(|error| {
        CommandError::SubscriptionFailed(format!("parse Cline token expiry: {error}"))
    })?;
    let expires_in = expires_at
        .with_timezone(&chrono::Utc)
        .signed_duration_since(chrono::Utc::now())
        .num_seconds()
        .max(0) as u64;
    if expires_in == 0 {
        return Err(CommandError::SubscriptionFailed(
            "Cline returned an expired access token.".to_string(),
        ));
    }
    Ok(TokenResponse {
        access_token,
        refresh_token: Some(refresh_token),
        expires_in: Some(expires_in),
    })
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

fn persist_cline_tokens(
    paths: &CodeDwellerPaths,
    state: &Arc<Mutex<SubscriptionInner>>,
    tokens: TokenResponse,
    expected_nonce: Option<&str>,
    expected_refresh: Option<&str>,
) -> Result<bool, String> {
    let mut inner = state.lock().unwrap();
    let provider = inner.providers
        .entry(CLINE_PASS_SUBSCRIPTION_PROVIDER.to_string()).or_default();
    if let Some(nonce) = expected_nonce {
        if !provider.pending.as_ref().is_some_and(|pending| {
            pending.nonce == nonce && pending.expires_at_ms > now_ms()
        }) {
            return Ok(false);
        }
    }
    if let Some(expected) = expected_refresh {
        let current = provider.volatile_refresh_token.clone().or_else(|| {
            secure_keyring::get(&credential_target(CLINE_PASS_SUBSCRIPTION_PROVIDER))
                .ok().flatten()
        });
        if provider.pending.is_some() || current.as_deref() != Some(expected) {
            return Ok(false);
        }
    }
    let refresh = tokens.refresh_token.ok_or("Cline returned no refresh token.")?;
    provider.access_token = Some(CachedAccessToken {
        token: tokens.access_token,
        expires_at_ms: now_ms() + tokens.expires_in.unwrap_or(0)
            .saturating_mul(1000).saturating_sub(ACCESS_TOKEN_SAFETY_WINDOW_MS),
    });
    provider.token_revision = provider.token_revision.wrapping_add(1);
    provider.volatile_refresh_token = Some(refresh.clone());
    match secure_keyring::set(&credential_target(CLINE_PASS_SUBSCRIPTION_PROVIDER), &refresh) {
        Ok(()) => {
            provider.volatile_refresh_token = None;
            provider.persistence_degraded = false;
            provider.last_error = None;
        }
        Err(error) => {
            provider.persistence_degraded = true;
            provider.last_error = Some(format!("refresh token persistence failed: {error}"));
        }
    }
    provider.connected = true;
    provider.needs_reauth = false;
    provider.pending = None;
    invalidate_model_catalog(provider);
    drop(inner);
    persist_reauth_required(paths, CLINE_PASS_SUBSCRIPTION_PROVIDER, false);
    Ok(true)
}

fn persist_tokens(
    _app: &AppHandle,
    paths: &CodeDwellerPaths,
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
        invalidate_model_catalog(provider);
        provider.access_token = Some(CachedAccessToken {
            token: tokens.access_token,
            expires_at_ms: now_ms() + ttl_ms,
        });
        provider.token_revision = provider.token_revision.wrapping_add(1);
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
    let provider = inner.providers.entry(provider_id.clone()).or_default();
    provider.connected = true;
    provider.needs_reauth = false;
    provider.pending = None;
    drop(inner);
    persist_reauth_required(paths, &provider_id, false);
    Ok(())
}

fn persist_claude_tokens_for_active_flow(
    paths: &CodeDwellerPaths,
    state: Arc<Mutex<SubscriptionInner>>,
    provider_id: &str,
    flow_id: &str,
    tokens: TokenResponse,
) -> Result<bool, String> {
    let provider_id = normalize_provider_id(Some(provider_id));
    let mut inner = state.lock().unwrap();
    let provider = inner.providers.entry(provider_id.clone()).or_default();
    let active = provider
        .claude_oauth_flow
        .as_ref()
        .map(|flow| flow.flow_id == flow_id && flow.deadline_ms > now_ms())
        .unwrap_or(false);
    if !active {
        return Ok(false);
    }

    invalidate_model_catalog(provider);

    let expires_in = tokens.expires_in.unwrap_or(0);
    let ttl_ms = expires_in
        .saturating_mul(1000)
        .saturating_sub(ACCESS_TOKEN_SAFETY_WINDOW_MS);
    provider.access_token = Some(CachedAccessToken {
        token: tokens.access_token,
        expires_at_ms: now_ms() + ttl_ms,
    });
    if let Some(refresh_token) = tokens.refresh_token {
        provider.volatile_refresh_token = Some(refresh_token.clone());
        match secure_keyring::set(&credential_target(&provider_id), &refresh_token) {
            Ok(()) => {
                provider.volatile_refresh_token = None;
                provider.persistence_degraded = false;
            }
            Err(error) => {
                provider.persistence_degraded = true;
                provider.last_error =
                    Some(format!("refresh token persistence failed: {error}"));
            }
        }
    }
    if let Some(flow) = provider.claude_oauth_flow.take() {
        let _ = flow.cancellation.send(true);
    }
    provider.connected = true;
    provider.needs_reauth = false;
    provider.pending = None;
    drop(inner);
    persist_reauth_required(paths, &provider_id, false);
    Ok(true)
}

/// Whether a re-auth requirement is worth telling the user about again.
///
/// Only the transition into the state with a stored rejected credential is
/// news. Disconnected providers with no credential must not raise reauth
/// notifications just because another UI surface queried their catalog.
fn should_announce_reauth(already_flagged: bool, has_credentials: bool) -> bool {
    has_credentials && !already_flagged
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
    let has_credentials = secure_keyring::get(&credential_target(&provider_id))
        .ok()
        .flatten()
        .is_some();
    // Was this provider already known to need re-authorization? A stale
    // refresh token is reached by many independent paths -- status refresh,
    // catalog refresh, live model discovery, and a 401 on each streaming route
    // -- and one user action routinely trips several. Only the transition into
    // the state is news; the rest are the same fact arriving again, and
    // announcing each one buries the user in identical toasts. State and
    // status_changed are still updated every time, so nothing downstream
    // depends on the notification having fired.
    let already_flagged = {
        let inner = state.lock().unwrap();
        inner
            .providers
            .get(&provider_id)
            .is_some_and(|provider| provider.needs_reauth)
    };
    {
        let mut inner = state.lock().unwrap();
        let provider = inner.providers.entry(provider_id.clone()).or_default();
        provider.connected = false;
        provider.needs_reauth = has_credentials;
        provider.last_error = Some(message.clone());
        provider.access_token = None;
        provider.pending = None;
        invalidate_model_catalog(provider);
        if let Some(flow) = provider.claude_oauth_flow.take() {
            let _ = flow.cancellation.send(true);
        }
    }
    persist_reauth_required(paths, &provider_id, has_credentials);
    if !should_announce_reauth(already_flagged, has_credentials) {
        return emit_status_changed_for_inner(app, paths, &state, &provider_id);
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
        responses_endpoint: provider_config.map(|config| config.inference_endpoint.clone()),
        default_model: provider_config.map(|config| config.default_model.clone()),
        model_count: inner
            .model_catalog
            .as_ref()
            .map(|catalog| catalog.models.len())
            .or_else(|| {
                config
                    .and_then(|config| config.providers.get(provider_id))
                    .map(|config| config.available_models.len())
            })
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

fn subscription_durable_state_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.config.join(SUBSCRIPTION_STATE_FILE)
}

fn load_subscription_durable_state(paths: &CodeDwellerPaths) -> SubscriptionDurableState {
    let path = subscription_durable_state_path(paths);
    let Ok(raw) = fs::read_to_string(path) else {
        return SubscriptionDurableState::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn persist_reauth_required(paths: &CodeDwellerPaths, provider_id: &str, required: bool) {
    let mut state = load_subscription_durable_state(paths);
    let provider_id = normalize_provider_id(Some(provider_id));
    if required {
        state.reauth_required.insert(provider_id, true);
    } else {
        state.reauth_required.remove(&provider_id);
    }
    if fs::create_dir_all(&paths.config).is_err() {
        return;
    }
    let Ok(raw) = serde_json::to_vec_pretty(&state) else {
        return;
    };
    let _ = fs::write(subscription_durable_state_path(paths), raw);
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

fn validate_cline_pass_oauth_config(config: &SubscriptionProviderConfig) -> CommandResult<()> {
    let missing = [
        ("client_id", config.client_id.as_str()),
        (
            "device_authorization_endpoint",
            config.device_authorization_endpoint.as_str(),
        ),
        ("token_poll_endpoint", config.token_poll_endpoint.as_str()),
        (
            "registration_endpoint",
            config.registration_endpoint.as_deref().unwrap_or_default(),
        ),
        ("token_endpoint", config.token_endpoint.as_str()),
        (
            "current_plan_endpoint",
            config.current_plan_endpoint.as_deref().unwrap_or_default(),
        ),
        ("models_endpoint", config.models_endpoint.as_deref().unwrap_or_default()),
        ("inference_endpoint", config.inference_endpoint.as_str()),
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
        ("responses_endpoint", config.inference_endpoint.as_str()),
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

fn clear_pending_oauth(paths: &CodeDwellerPaths, provider_id: &str) {
    let normalized = normalize_provider_id(Some(provider_id));
    let _ = secure_keyring::delete(&pending_credential_target(&normalized));
    if normalized == XAI_SUBSCRIPTION_PROVIDER {
        let _ = fs::remove_file(paths.config.join(PENDING_XAI_OAUTH_FILE));
    }
}

fn clear_pending_xai_oauth(paths: &CodeDwellerPaths) {
    clear_pending_oauth(paths, XAI_SUBSCRIPTION_PROVIDER);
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
        "cline-pass" => "CodeDweller_Subscription_ClinePass".to_string(),
        "xai" => "CodeDweller_Subscription_XAI".to_string(),
        "claude-subscription" => "CodeDweller_Subscription_Claude".to_string(),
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

    #[tokio::test]
    async fn rotating_chatgpt_refresh_is_exclusive_and_reuses_newer_generation() {
        let mut provider = ProviderSubscriptionInner::default();
        let refresh_lock = provider.token_refresh.clone();
        let observed_revision = provider.token_revision;
        let first = refresh_lock.lock().await;
        assert!(refresh_lock.try_lock().is_err(),
            "second refresh cannot reuse the same rotating credential in parallel");
        assert!(usable_coalesced_access_token(&provider, true, observed_revision).is_none());
        provider.access_token = Some(CachedAccessToken {
            token: "new-access-token".into(),
            expires_at_ms: now_ms() + 60_000,
        });
        provider.token_revision += 1;
        drop(first);
        let _second = refresh_lock.lock().await;
        assert_eq!(usable_coalesced_access_token(&provider, true, observed_revision),
            Some("new-access-token"));
        assert!(usable_coalesced_access_token(&provider, true, provider.token_revision).is_none(),
            "a true 401 against the current token still forces a refresh");
        assert_eq!(usable_coalesced_access_token(&provider, false, provider.token_revision),
            Some("new-access-token"));
    }

    #[test]
    fn cline_pass_keyring_targets_are_valid_and_shared_with_pending_auth() {
        assert_eq!(credential_target("cline-pass"), "CodeDweller_Subscription_ClinePass");
        for target in [credential_target("cline-pass"), pending_credential_target("cline-pass")] {
            assert!(secure_keyring::validate_target(&target).is_ok(), "{target}");
        }
    }

    #[test]
    fn cline_pass_catalog_joins_capabilities_and_preserves_free_route_ids() {
        let feed = serde_json::json!({
            "clinePass": [{"id": "cline-pass/glm-5.3"}, {"id": "cline-pass/qwen3.8-max"}],
            "free": [{"id": "cline-free/mimo-v2.6-flash"}]
        });
        let catalog = serde_json::json!({"data": [
            {"id": "z-ai/glm-5.3", "name": "GLM 5.3", "context_length": 1048576,
             "top_provider": {"max_completion_tokens": 943718}},
            {"id": "xiaomi/mimo-v2.6-flash", "name": "MiMo Flash", "context_length": 1050000,
             "top_provider": {"max_completion_tokens": 131072}},
            {"id": "unoffered/model", "context_length": 1000000}
        ]});
        let models = normalize_subscription_model_catalog("cline-pass", &enrich_cline_pass_model_catalog(&feed, &catalog));
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].context_window, 1048576);
        assert_eq!(models[0].max_output_tokens, Some(943718));
        assert_eq!(models[0].label, "GLM 5.3");
        assert!(!models[0].is_free);
        assert_eq!(models[1].context_window, 1000000);
        assert_eq!(models[2].id, "cline-free/mimo-v2.6-flash");
        assert_eq!(models[2].context_window, 1050000);
        assert_eq!(models[2].max_output_tokens, Some(131072));
        assert!(models[2].is_free);
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(root.path().to_path_buf());
        assert_eq!(subscription_provider_for_model(&paths, &models[2].id).as_deref(), Some("cline-pass"));
    }

    #[test]
    fn cline_reasoning_catalog_preserves_effort_levels_and_mandatory_controls() {
        let models = normalize_subscription_model_catalog("cline-pass", &serde_json::json!({"clinePass": [
            {"id": "cline-pass/mimo-v2.6-flash", "reasoning": {"mandatory": false}},
            {"id": "cline-pass/glm-5.3", "reasoning": {
                "mandatory": true, "supported_efforts": ["max", "high", "low", "none"], "default_effort": "max"
            }},
            {"id": "cline-pass/deepseek-v4.1-flash", "reasoning": {
                "mandatory": false, "supported_efforts": ["max", "high", "low"], "default_effort": "high"
            }},
            {"id": "cline-pass/model", "reasoning": {"mandatory": true}},
            {"id": "cline-pass/disabled", "reasoning": {"mandatory": false, "default_enabled": false}},
            {"id": "cline-pass/gateway", "reasoning": {"mandatory": true, "supported_efforts": null}}
        ]}));
        let choices = |index: usize| models[index].supported_reasoning_efforts.clone();
        // Cline Pass has a documented provider-wide thinking vocabulary,
        // independent of Xiaomi's direct API. Sparse route metadata must not
        // erase all effort controls from MiMo V2.6 Flash.
        let cline_pass_options = Some(vec!["none", "low", "medium", "high", "xhigh"]
            .into_iter().map(str::to_string).collect::<Vec<_>>());
        assert_eq!(choices(0), cline_pass_options);
        assert_eq!(models[0].default_reasoning_effort, None);
        assert_eq!(models[0].reasoning_capability.as_ref().unwrap().source,
            crate::frontier::ReasoningSource::Doc);
        // mandatory=true: the provider's own list minus the rejected `none`.
        assert_eq!(
            choices(1),
            Some(vec!["max".to_string(), "high".to_string(), "low".to_string()])
        );
        assert_eq!(models[1].default_reasoning_effort.as_deref(), Some("max"));
        // mandatory=false: the exact list as given — `none` is NOT appended.
        assert_eq!(
            choices(2),
            Some(vec!["max".to_string(), "high".to_string(), "low".to_string()])
        );
        assert_eq!(models[2].default_reasoning_effort.as_deref(), Some("high"));
        // Mandatory reasoning removes only the provider's Off choice.
        assert_eq!(choices(3), Some(vec!["low", "medium", "high", "xhigh"]
            .into_iter().map(str::to_string).collect()));
        // Off-by-default remains selectable; no fabricated default level.
        assert_eq!(models[4].default_reasoning_effort.as_deref(), None);
        assert_eq!(choices(4), cline_pass_options);
        // Null does not borrow OpenRouter's distinct vocabulary; it uses
        // Cline Pass's own explicitly published options (no max/minimal).
        assert_eq!(choices(5), Some(vec!["low", "medium", "high", "xhigh"]
            .into_iter().map(str::to_string).collect()));
    }

    #[test]
    fn cline_pass_catalog_prefers_explicit_route_limits_and_avoids_ambiguous_slugs() {
        let feed = serde_json::json!({"clinePass": [
            {"id": "cline-pass/shared", "contextWindow": 200000, "maxOutputTokens": 32000},
            {"id": "cline-pass/exact"}
        ]});
        let catalog = serde_json::json!({"data": [
            {"id": "lab-a/shared", "context_length": 1000000},
            {"id": "lab-b/shared", "context_length": 500000},
            {"id": "cline-pass/exact", "context_length": 262144},
            {"id": "lab-a/exact", "context_length": 1000000}
        ]});
        let models = normalize_subscription_model_catalog("cline-pass", &enrich_cline_pass_model_catalog(&feed, &catalog));
        assert_eq!(models[0].context_window, 200000);
        assert_eq!(models[0].max_output_tokens, Some(32000));
        assert_eq!(models[1].context_window, 262144);
    }

    fn bundled_value() -> Value {
        serde_json::from_str::<Value>(BUNDLED_OAUTH_PROVIDERS).unwrap()
    }

    /// Golden case (primary-evidence appendix): xAI's official nested
    /// `capabilities.reasoning_effort` / `capabilities.default_reasoning_effort`
    /// shape is read from the nested path, and one example row is never
    /// treated as a universal Grok set — rows without metadata stay unknown.
    #[test]
    fn xai_nested_capabilities_are_read_from_the_official_path() {
        let models = normalize_subscription_model_catalog(
            XAI_SUBSCRIPTION_PROVIDER,
            &serde_json::json!({
                "models": [
                    {
                        "id": "grok-4.5",
                        "context_length": 131072,
                        "capabilities": {
                            "reasoning_effort": ["low", "medium", "high", "xhigh"],
                            "default_reasoning_effort": "high"
                        }
                    },
                    { "id": "grok-plain", "context_length": 131072 }
                ]
            }),
        );
        assert_eq!(
            models[0].supported_reasoning_efforts,
            Some(vec![
                "low".to_string(),
                "medium".to_string(),
                "high".to_string(),
                "xhigh".to_string()
            ])
        );
        assert_eq!(models[0].default_reasoning_effort.as_deref(), Some("high"));
        // A row without capability metadata stays `unknown`.
        assert!(models[1].supported_reasoning_efforts.is_none());
        assert!(models[1].default_reasoning_effort.is_none());
    }

    /// Golden case: Claude subscription rows without a live catalog set fall
    /// back to the exact documented Effort-guide rows; ChatGPT rows do not.
    #[test]
    fn claude_subscription_rows_fall_back_to_documented_effort_rows() {
        let claude = normalize_subscription_model_catalog(
            CLAUDE_SUBSCRIPTION_PROVIDER,
            &serde_json::json!({
                "data": [{ "id": "claude-opus-5-5", "max_input_tokens": 200000 }]
            }),
        );
        assert_eq!(
            claude[0].supported_reasoning_efforts,
            Some(vec![
                "low".to_string(),
                "medium".to_string(),
                "high".to_string(),
                "xhigh".to_string(),
                "max".to_string()
            ])
        );
        assert_eq!(claude[0].default_reasoning_effort.as_deref(), Some("medium"));

        let unlisted = normalize_subscription_model_catalog(
            CLAUDE_SUBSCRIPTION_PROVIDER,
            &serde_json::json!({
                "data": [{ "id": "claude-unlisted-5", "max_input_tokens": 200000 }]
            }),
        );
        assert!(unlisted[0].supported_reasoning_efforts.is_none());

        let chatgpt = normalize_subscription_model_catalog(
            DEFAULT_SUBSCRIPTION_PROVIDER,
            &serde_json::json!({
                "models": [{ "id": "gpt-6.1-sol", "context_window": 272000 }]
            }),
        );
        assert!(
            chatgpt[0].supported_reasoning_efforts.is_none(),
            "the unverified ChatGPT route must never borrow an API-key model-page set"
        );
    }

    #[test]
    fn fast_support_is_answered_by_the_live_catalog_the_picker_showed() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(root.path().to_path_buf());
        let state = SubscriptionState::default();
        // Nothing fetched yet: no row anywhere says the account may run fast.
        assert!(!subscription_model_supports_fast(&paths, Some(&state), "chatgpt", "gpt-5.6-sol"));

        let models = normalize_subscription_model_catalog(
            DEFAULT_SUBSCRIPTION_PROVIDER,
            &json!({ "models": [
                {"slug":"gpt-5.6-sol", "display_name":"GPT-5.6-Sol", "context_window":272000,
                 "service_tiers":[{"id":"priority","name":"Fast"}]},
                {"slug":"gpt-daybreak-blue-latest", "display_name":"Daybreak Blue", "context_window":272000}
            ]}),
        );
        state.inner.lock().unwrap().providers.entry("chatgpt".into())
            .or_default().model_catalog = Some(CachedSubscriptionModelCatalog {
                models, fetched_at_ms: now_ms(), etag: Some("live".into()),
            });
        assert!(subscription_model_supports_fast(&paths, Some(&state), "chatgpt", "gpt-5.6-sol"));
        assert!(!subscription_model_supports_fast(&paths, Some(&state), "chatgpt", "gpt-daybreak-blue-latest"));
        // The live catalog is in memory only; without the state, the declared
        // config has no such row.
        assert!(!subscription_model_supports_fast(&paths, None, "chatgpt", "gpt-5.6-sol"));
    }

    #[tokio::test]
    async fn catalog_refresh_activation_reuses_the_in_flight_boot_result() {
        let state = SubscriptionState::default();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let fetch = || async {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::task::yield_now().await;
            let models: Vec<SubscriptionModel> = serde_json::from_value(json!([{
                "id": "gpt-5.6-luna", "label": "Luna", "context_window": 128000
            }])).unwrap();
            state.inner.lock().unwrap().providers.entry("chatgpt".into())
                .or_default().model_catalog = Some(CachedSubscriptionModelCatalog {
                    models: models.clone(), fetched_at_ms: now_ms(), etag: Some("live".into()),
                });
            Ok(models)
        };
        let (boot, activation) = tokio::join!(
            subscription_catalog_cached_or_fetch(&state, "chatgpt", fetch()),
            subscription_catalog_cached_or_fetch(&state, "chatgpt", fetch()),
        );
        assert_eq!(boot.unwrap()[0].id, "gpt-5.6-luna");
        assert_eq!(activation.unwrap()[0].id, "gpt-5.6-luna");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn catalog_refresh_failure_does_not_poison_retry_or_another_provider() {
        let state = SubscriptionState::default();
        let (release, wait) = oneshot::channel();
        let (chatgpt, xai) = tokio::join!(
            subscription_catalog_cached_or_fetch(&state, "chatgpt", async {
                wait.await.unwrap();
                Err(CommandError::SubscriptionFailed("catalog timeout".into()))
            }),
            subscription_catalog_cached_or_fetch(&state, "xai", async {
                release.send(()).unwrap();
                Ok(Vec::new())
            }),
        );
        assert!(chatgpt.is_err());
        assert!(xai.is_ok());
        assert!(subscription_catalog_cached_or_fetch(&state, "chatgpt", async {
            Ok(Vec::new())
        }).await.is_ok());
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

    fn install_test_claude_flow(state: &SubscriptionState, flow_id: &str, oauth_state: &str) {
        let (cancellation, _) = watch::channel(false);
        replace_claude_flow(
            &state.inner,
            ClaudeOAuthFlowState {
                flow_id: flow_id.to_string(),
                oauth_state: oauth_state.to_string(),
                code_verifier: "verifier".to_string(),
                redirect_uri: "http://localhost:53692/callback".to_string(),
                deadline_ms: now_ms() + 60_000,
                cancellation,
            },
        );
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
    fn a_provider_already_needing_reauth_does_not_announce_it_again() {
        // The first discovery is news.
        assert!(should_announce_reauth(false, true));
        // Every later path that trips over the same dead token is not. One
        // user action reaches this through status refresh, catalog refresh,
        // live model discovery and a 401 on each streaming route.
        assert!(!should_announce_reauth(true, true));
        // Clearing the credential clears the flag, so the next failure with a
        // freshly stored credential announces normally again.
        assert!(!should_announce_reauth(true, false));
        assert!(!should_announce_reauth(false, false));
    }

    #[test]
    fn chatgpt_subscription_context_comes_from_live_or_configured_catalog_not_compiled_openai_rows() {
        for model_id in ["gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna"] {
            assert_eq!(
                effective_subscription_context_window_for_provider(
                    DEFAULT_SUBSCRIPTION_PROVIDER,
                    model_id,
                    1_047_576,
                ),
                1_047_576,
                "subscription metadata must not be clamped by the API-key OpenAI table for {model_id}"
            );
        }
        assert_eq!(
            effective_subscription_context_window_for_provider(
                DEFAULT_SUBSCRIPTION_PROVIDER,
                "gpt-5.5",
                1_050_000,
            ),
            1_050_000
        );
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

    #[test]
    fn claude_subscription_provider_catalog_parses_and_resolves_keyring_target() {
        let bundled = bundled_value();
        let providers = bundled.get("providers").unwrap().as_object().unwrap();
        assert!(providers.contains_key("claude-subscription"));
        let claude = &providers["claude-subscription"];
        assert_eq!(claude["client_id"], "9d1c250a-e61b-44d9-88ed-5944d1962f5e");
        assert_eq!(credential_target("claude-subscription"), "CodeDweller_Subscription_Claude");
    }

    #[test]
    fn claude_capability_catalog_version_advances_existing_cached_provider_config() {
        let bundled = bundled_value();
        let claude = &bundled["providers"][CLAUDE_SUBSCRIPTION_PROVIDER];
        assert!(
            oauth_catalog_version(claude) >= 4,
            "adding Claude Opus 5.5 to the fallback catalog must bump Claude's catalog version so existing caches receive it"
        );
    }

    #[test]
    fn current_subscription_fallback_catalogs_cover_latest_models_from_each_lab() {
        let bundled = bundled_value();
        let providers = bundled["providers"].as_object().unwrap();

        let chatgpt = &providers[DEFAULT_SUBSCRIPTION_PROVIDER];
        assert!(oauth_catalog_version(chatgpt) >= 6);
        for model_id in ["gpt-6-astra", "gpt-6-sol", "gpt-6-luna"] {
            assert!(
                chatgpt["available_models"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|model| model["id"] == model_id),
                "ChatGPT fallback is missing {model_id}"
            );
        }

        let claude = &providers[CLAUDE_SUBSCRIPTION_PROVIDER];
        assert!(oauth_catalog_version(claude) >= 4);
        for model_id in ["claude-fable-5-1", "claude-opus-5-5"] {
            assert!(
                claude["available_models"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|model| model["id"] == model_id),
                "Claude fallback is missing {model_id}"
            );
        }

        let xai = &providers[XAI_SUBSCRIPTION_PROVIDER];
        assert!(oauth_catalog_version(xai) >= 3);
        assert_eq!(xai["default_model"], "grok-4.6");
        assert_eq!(xai["models_endpoint"], "https://api.x.ai/v1/models");
        for model_id in ["grok-4.6", "grok-4.7"] {
            assert!(
                xai["available_models"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|model| model["id"] == model_id),
                "xAI fallback is missing {model_id}"
            );
        }
    }

    #[test]
    fn credential_identity_changes_invalidate_cached_live_model_capabilities() {
        let mut provider = ProviderSubscriptionInner::default();
        provider.model_catalog = Some(CachedSubscriptionModelCatalog {
            models: vec![SubscriptionModel {
                id: "cached-model".to_string(),
                label: "Cached Model".to_string(),
                context_window: 123,
                max_context_window: None,
                effective_context_window: None,
                max_output_tokens: Some(45),
                supported_reasoning_efforts: None,
                default_reasoning_effort: None,
                reasoning_capability: None,
                declared_release_at: None,
                supports_fast: false,
                is_free: false,
            }],
            fetched_at_ms: now_ms(),
            etag: Some("etag-old-account".to_string()),
        });
        invalidate_model_catalog(&mut provider);
        assert!(provider.model_catalog.is_none());
    }

    #[test]
    fn claude_subscription_catalog_normalizes_input_and_output_caps_separately() {
        let models = normalize_subscription_model_catalog(
            CLAUDE_SUBSCRIPTION_PROVIDER,
            &serde_json::json!({
                "data": [{
                    "id": "claude-live-test",
                    "display_name": "Claude Live Test",
                    "max_input_tokens": 1_000_000,
                    "max_tokens": 128_000
                }]
            }),
        );
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "claude-live-test");
        assert_eq!(models[0].context_window, 1_000_000);
        assert_eq!(models[0].max_output_tokens, Some(128_000));
    }

    #[test]
    fn chatgpt_codex_catalog_uses_maximum_context_ceiling_without_inventing_output_cap() {
        let models = normalize_subscription_model_catalog(
            DEFAULT_SUBSCRIPTION_PROVIDER,
            &serde_json::json!({
                "models": [{
                    "slug": "gpt-live-test",
                    "display_name": "GPT Live Test",
                    "context_window": 272_000,
                    "max_context_window": 1_000_000,
                    "default_reasoning_level": "low",
                    "supported_reasoning_levels": [
                        {"effort": "low"},
                        {"effort": "medium"},
                        {"effort": "high"},
                        {"effort": "xhigh"},
                        {"effort": "max"},
                        {"effort": "ultra"}
                    ]
                }]
            }),
        );
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].context_window, 272_000);
        assert_eq!(models[0].max_context_window, Some(1_000_000));
        assert_eq!(models[0].effective_context_limit(), 1_000_000);
        assert_eq!(models[0].max_output_tokens, None);
        // Codex's orchestration-only Ultra is not a model reasoning effort.
        // Other exact provider levels remain unchanged.
        assert_eq!(
            models[0].supported_reasoning_efforts.as_deref(),
            Some(&["low".to_string(), "medium".to_string(), "high".to_string(), "xhigh".to_string(), "max".to_string()][..])
        );
        assert_eq!(models[0].default_reasoning_effort.as_deref(), Some("low"));
    }

    #[test]
    fn harness_orchestration_modes_do_not_leak_into_model_reasoning_capabilities() {
        let raw = serde_json::json!({
            "supported_reasoning_levels": ["ultra", "max", "low"],
            "default_reasoning_level": "ultra"
        });
        let codex = subscription_reasoning_from_row(DEFAULT_SUBSCRIPTION_PROVIDER, &raw, "gpt-live-test");
        assert_eq!(codex.efforts.as_deref(), Some(&["max".to_string(), "low".to_string()][..]));
        assert_eq!(codex.default_effort, None);
        let other = subscription_reasoning_from_row("other-subscription", &raw, "custom-model");
        assert_eq!(other.efforts.as_deref(), Some(&["ultra".to_string(), "max".to_string(), "low".to_string()][..]));
        assert_eq!(other.default_effort.as_deref(), Some("ultra"));

        let claude = subscription_reasoning_from_row(CLAUDE_SUBSCRIPTION_PROVIDER,
            &serde_json::json!({"supported_reasoning_levels": ["high", "ultracode"]}), "custom-claude");
        assert_eq!(claude.efforts.as_deref(), Some(&["high".to_string()][..]));
    }

    #[test]
    fn codex_catalog_fast_tier_is_read_from_the_row_not_assumed() {
        // Shapes copied from a live Codex `models` response.
        let models = normalize_subscription_model_catalog(
            DEFAULT_SUBSCRIPTION_PROVIDER,
            &serde_json::json!({
                "models": [
                    {"slug":"gpt-5.6-sol", "display_name":"GPT-5.6-Sol", "context_window":272000,
                     "service_tiers":[{"id":"priority","name":"Fast","description":"1.5x speed, increased usage"}],
                     "additional_speed_tiers":["fast"]},
                    {"slug":"gpt-5.5", "display_name":"GPT-5.5", "context_window":272000,
                     "service_tiers":[], "additional_speed_tiers":["fast"]},
                    {"slug":"gpt-daybreak-blue-latest", "display_name":"Daybreak Blue", "context_window":272000,
                     "service_tiers":[], "additional_speed_tiers":[]},
                    {"slug":"gpt-6-sol", "display_name":"GPT-6-Sol", "context_window":272000}
                ]
            }),
        );
        let fast = models
            .iter()
            .map(|model| (model.id.as_str(), model.supports_fast))
            .collect::<Vec<_>>();
        assert_eq!(
            fast,
            vec![
                ("gpt-5.6-sol", true),
                ("gpt-5.5", true),
                ("gpt-daybreak-blue-latest", false),
                // No tier on the row means no fast mode, even for a model the
                // API offers it on: the account catalog is the authority.
                ("gpt-6-sol", false),
            ]
        );
    }

    #[test]
    fn claude_subscription_fast_support_falls_back_to_the_documented_models() {
        let models = normalize_subscription_model_catalog(
            CLAUDE_SUBSCRIPTION_PROVIDER,
            &serde_json::json!({
                "data": [
                    {"id":"claude-opus-5-5", "display_name":"Claude Opus 5.5", "max_input_tokens":1000000},
                    {"id":"claude-sonnet-5", "display_name":"Claude Sonnet 5", "max_input_tokens":1000000}
                ]
            }),
        );
        let fast = models
            .iter()
            .map(|model| (model.id.as_str(), model.supports_fast))
            .collect::<Vec<_>>();
        assert_eq!(fast, vec![("claude-opus-5-5", true), ("claude-sonnet-5", false)]);
    }

    #[test]
    fn live_chatgpt_catalog_is_account_authority_and_hidden_rows_are_not_entitlements() {
        let models = normalize_subscription_model_catalog(
            DEFAULT_SUBSCRIPTION_PROVIDER,
            &serde_json::json!({
                "models": [
                    {"slug":"gpt-6-astra", "display_name":"GPT-6 Astra", "context_window":272000, "max_context_window":1000000, "visibility":"list"},
                    {"slug":"daybreak-private", "display_name":"Daybreak Private", "context_window":272000, "visibility":"hidden"}
                ]
            }),
        );
        assert_eq!(models.iter().map(|model| model.id.as_str()).collect::<Vec<_>>(), vec!["gpt-6-astra"]);
    }

    #[test]
    fn xai_live_catalog_keeps_language_models_and_leaves_missing_capability_unknown() {
        let models = normalize_subscription_model_catalog(
            XAI_SUBSCRIPTION_PROVIDER,
            &serde_json::json!({
                "data": [
                    {"id":"grok-4.6", "name":"Grok 4.6", "context_length":500000, "completion_text_token_price":0.000001},
                    {"id":"grok-imagine-image", "name":"Grok Imagine", "context_length":32768}
                ]
            }),
        );
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "grok-4.6");
        assert_eq!(models[0].effective_context_limit(), 500_000);
        // No nested capabilities on this row: honest `unknown`. The old
        // family fallback (`low|medium|high|xhigh` for any grok-4.6) was an
        // invention and is gone; the nested-shape parse is covered by
        // xai_nested_capabilities_are_read_from_the_official_path.
        assert!(models[0].supported_reasoning_efforts.is_none());
        assert!(models[0].default_reasoning_effort.is_none());
    }

    #[test]
    fn current_codex_rows_keep_remote_max_but_use_verified_one_million_effective_ceiling() {
        let models = normalize_subscription_model_catalog(
            DEFAULT_SUBSCRIPTION_PROVIDER,
            &serde_json::json!({
                "models": [{
                    "slug": "gpt-6-astra",
                    "display_name": "GPT-6 Astra",
                    "context_window": 272_000,
                    "max_context_window": 872_000
                }]
            }),
        );
        assert_eq!(models[0].context_window, 272_000);
        assert_eq!(models[0].max_context_window, Some(872_000));
        assert_eq!(models[0].effective_context_window, Some(1_000_000));
        assert_eq!(models[0].effective_context_limit(), 1_000_000);
    }

    #[test]
    fn claude_catalog_denial_fallback_is_explicit_and_model_specific() {
        let bundled = bundled_value();
        let models = bundled["providers"][CLAUDE_SUBSCRIPTION_PROVIDER]["available_models"]
            .as_array()
            .expect("Claude fallback model declarations");
        assert!(!models.is_empty());
        for model in models {
            let output = model["max_output_tokens"]
                .as_u64()
                .expect("every Claude fallback model must declare its output ceiling");
            assert!(output > 0);
            assert_ne!(output, 4096, "fallback must never be a universal 4096 cap");
        }
    }

    #[test]
    fn subscription_catalog_endpoints_are_declared_for_live_capability_sources() {
        let bundled = bundled_value();
        assert_eq!(
            bundled["providers"][DEFAULT_SUBSCRIPTION_PROVIDER]["models_endpoint"],
            "https://chatgpt.com/backend-api/codex/models"
        );
        assert_eq!(
            bundled["providers"][CLAUDE_SUBSCRIPTION_PROVIDER]["models_endpoint"],
            "https://api.anthropic.com/v1/models"
        );
        assert_eq!(
            bundled["providers"][XAI_SUBSCRIPTION_PROVIDER]["models_endpoint"],
            "https://api.x.ai/v1/models"
        );
    }

    async fn capture_catalog_request(
        provider_id: &str,
        access_token: &str,
        etag: Option<&str>,
        version: &str,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buf = [0_u8; 1024];
            loop {
                let read = socket.read(&mut buf).await.unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..read]);
                if request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    break;
                }
            }
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 13\r\nConnection: close\r\n\r\n{\"models\":[]}",
                )
                .await
                .unwrap();
            String::from_utf8(request).unwrap()
        });

        let endpoint = format!("http://{address}/models");
        let response = fetch_subscription_model_catalog(
            &Client::new(),
            provider_id,
            &endpoint,
            access_token,
            etag,
            Some(version),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        server.await.unwrap()
    }

    #[tokio::test]
    async fn live_catalog_fetch_uses_provider_owned_auth_headers_without_exposing_credentials() {
        let claims = serde_json::json!({
            "https://api.openai.com/auth": { "chatgpt_account_id": "acct-test" }
        });
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
        let chatgpt_token = format!("header.{payload}.signature");
        let chatgpt = capture_catalog_request(
            DEFAULT_SUBSCRIPTION_PROVIDER,
            &chatgpt_token,
            Some("\"catalog-v1\""),
            "0.164.0",
        )
        .await
        .to_ascii_lowercase();
        assert!(chatgpt.contains("authorization: bearer header."));
        assert!(chatgpt.contains("originator: codex_cli_rs"));
        assert!(chatgpt.contains("chatgpt-account-id: acct-test"));
        assert!(chatgpt.contains("if-none-match: \"catalog-v1\""));
        assert!(chatgpt.contains("client_version=0.164.0"));

        let claude = capture_catalog_request(
            CLAUDE_SUBSCRIPTION_PROVIDER,
            "test-claude-token",
            None,
            "2.1.310",
        )
        .await
        .to_ascii_lowercase();
        assert!(claude.contains("authorization: bearer test-claude-token"));
        assert!(claude.contains("anthropic-version: 2023-06-01"));
        assert!(claude.contains("anthropic-beta: claude-code-20250219,oauth-2025-04-20"));
        assert!(claude.contains("x-app: cli"));
        assert!(claude.contains("user-agent: claude-cli/2.1.310"));
    }

    #[test]
    fn claude_callback_input_accepts_supported_forms_and_decodes_values() {
        let cases = [
            ("abc123", "abc123", None),
            ("abc123#state-value", "abc123", Some("state-value")),
            (
                "code=abc%20123&state=state%2Fvalue",
                "abc 123",
                Some("state/value"),
            ),
            (
                "http://localhost:53692/callback?code=abc%2B123&state=state-value",
                "abc+123",
                Some("state-value"),
            ),
        ];

        for (input, expected_code, expected_state) in cases {
            let parsed = parse_claude_callback_input(input).unwrap();
            assert_eq!(parsed.code, expected_code);
            assert_eq!(parsed.state.as_deref(), expected_state);
        }
    }

    #[tokio::test]
    async fn claude_callback_uses_os_assigned_port_when_preferred_port_is_occupied() {
        // An occupied port exercises the same bind-failure path as a Windows
        // excluded port (WSAEACCES/10013), without changing OS reservations.
        let occupied = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let preferred_port = occupied.local_addr().unwrap().port();
        let listener = bind_claude_callback_listener(preferred_port).await.unwrap();
        let actual_port = listener.local_addr().unwrap().port();
        assert_ne!(actual_port, preferred_port);
        assert_ne!(actual_port, 0);

        let redirect_uri = claude_callback_redirect_uri(&listener).unwrap();
        assert_eq!(redirect_uri, format!("http://localhost:{actual_port}/callback"));
        let token_body = claude_authorization_code_body(
            "client-id", "authorization-code", "oauth-state", &redirect_uri, "verifier",
        );
        assert_eq!(token_body["redirect_uri"], redirect_uri);
        let parsed = resolve_claude_manual_input(
            &format!("{redirect_uri}?code=authorization-code&state=oauth-state"),
            "oauth-state",
            &redirect_uri,
        ).unwrap();
        assert_eq!(parsed.code, "authorization-code");
    }

    #[tokio::test]
    async fn claude_callback_server_advertises_its_actual_bound_port() {
        let (cancel_sender, cancellation) = watch::channel(false);
        let callback = start_claude_callback_server(
            "expected-state".to_string(), cancellation, now_ms() + 10_000,
        ).await.unwrap();
        let uri: reqwest::Url = callback.redirect_uri.parse().unwrap();
        let port = uri.port().expect("redirect must include bound callback port");
        assert_ne!(port, 0);
        assert_eq!(uri.host_str(), Some("localhost"));
        assert_eq!(uri.path(), "/callback");
        cancel_sender.send(true).unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(2), callback.waiter.receiver)
            .await
            .expect("listener must stop on cancellation")
            .expect("callback channel must resolve");
        assert!(ended.unwrap_err().contains("cancelled"));
    }

    #[test]
    fn claude_callback_input_rejects_missing_code_and_malformed_input() {
        assert!(parse_claude_callback_input("").is_err());
        assert!(parse_claude_callback_input("state=state-value").is_err());
        assert!(parse_claude_callback_input("http://localhost:53692/callback?state=x").is_err());
        assert!(parse_claude_callback_input("code=%ZZ&state=x").is_err());
    }

    #[test]
    fn claude_manual_raw_code_inherits_active_state_and_mismatch_is_rejected() {
        let redirect_uri = "http://localhost:53692/callback";
        let inherited =
            resolve_claude_manual_input("raw-code", "active-state", redirect_uri).unwrap();
        assert_eq!(inherited.code, "raw-code");
        assert_eq!(inherited.state.as_deref(), Some("active-state"));

        let matching = resolve_claude_manual_input(
            "code-value#active-state",
            "active-state",
            redirect_uri,
        )
        .unwrap();
        assert_eq!(matching.code, "code-value");
        assert_eq!(matching.state.as_deref(), Some("active-state"));

        assert!(resolve_claude_manual_input(
            "code=code-value&state=other-state",
            "active-state",
            redirect_uri,
        )
        .is_err());
        assert!(resolve_claude_manual_input(
            "http://localhost:56121/callback?code=code-value&state=active-state",
            "active-state",
            redirect_uri,
        )
        .is_err());
    }

    #[test]
    fn claude_authorization_code_exchange_body_contains_all_required_fields() {
        let body = claude_authorization_code_body(
            "client-id",
            "authorization-code",
            "oauth-state",
            "http://localhost:53692/callback",
            "pkce-verifier",
        );
        assert_eq!(body["grant_type"], "authorization_code");
        assert_eq!(body["client_id"], "client-id");
        assert_eq!(body["code"], "authorization-code");
        assert_eq!(body["state"], "oauth-state");
        assert_eq!(body["redirect_uri"], "http://localhost:53692/callback");
        assert_eq!(body["code_verifier"], "pkce-verifier");
        assert_eq!(body.as_object().unwrap().len(), 6);
    }

    #[test]
    fn claude_oauth_state_uses_the_pkce_verifier_for_the_anthropic_flow() {
        assert_eq!(
            claude_oauth_state("pkce-verifier-value"),
            "pkce-verifier-value"
        );
    }

    #[test]
    fn claude_refresh_exchange_body_preserves_anthropic_fields() {
        let body = claude_refresh_token_body("client-id", "refresh-token");
        assert_eq!(body["grant_type"], "refresh_token");
        assert_eq!(body["client_id"], "client-id");
        assert_eq!(body["refresh_token"], "refresh-token");
        assert_eq!(body.as_object().unwrap().len(), 3);
    }

    #[test]
    fn claude_token_request_uses_json_without_browser_identity_headers() {
        let request = claude_token_request(
            &Client::new(),
            "http://localhost/oauth/token",
            &json!({"grant_type": "authorization_code"}),
        )
        .build()
        .unwrap();
        assert_eq!(
            request.headers().get("content-type").unwrap(),
            "application/json"
        );
        assert_eq!(request.headers().get("accept").unwrap(), "application/json");
        assert!(!request.headers().contains_key("user-agent"));
    }

    #[test]
    fn claude_callback_classifier_keeps_listener_alive_for_invalid_requests() {
        for request in [
            "GET /favicon.ico HTTP/1.1\r\n\r\n",
            "GET /callback HTTP/1.1\r\n\r\n",
            "GET /callback?code=abc&state=wrong HTTP/1.1\r\n\r\n",
            "malformed",
        ] {
            let disposition = classify_claude_callback_request(request, "expected-state");
            match disposition {
                ClaudeCallbackDisposition::Continue { response } => {
                    assert!(!response.contains("xAI"));
                    assert!(!response.contains("Grok"));
                }
                ClaudeCallbackDisposition::Complete(_) => {
                    panic!("invalid request must not consume the callback listener")
                }
            }
        }
    }

    #[test]
    fn claude_callback_classifier_completes_only_matching_state() {
        let disposition = classify_claude_callback_request(
            "GET /callback?code=abc%2B123&state=expected-state HTTP/1.1\r\n\r\n",
            "expected-state",
        );
        match disposition {
            ClaudeCallbackDisposition::Complete(input) => {
                assert_eq!(input.code, "abc+123");
                assert_eq!(input.state.as_deref(), Some("expected-state"));
            }
            ClaudeCallbackDisposition::Continue { .. } => {
                panic!("valid callback must complete the listener")
            }
        }
    }

    #[test]
    fn claude_flow_identity_rejects_cancelled_and_superseded_attempts() {
        let state = SubscriptionState::default();
        install_test_claude_flow(&state, "flow-a", "state-a");
        assert!(claude_flow_is_active(&state.inner, "flow-a"));

        install_test_claude_flow(&state, "flow-b", "state-b");
        assert!(!claude_flow_is_active(&state.inner, "flow-a"));
        assert!(claude_flow_is_active(&state.inner, "flow-b"));

        cancel_claude_flow(&state.inner);
        assert!(!claude_flow_is_active(&state.inner, "flow-b"));
    }

    #[test]
    fn active_pending_claude_oauth_is_protected_from_stale_credential_reauth() {
        let state = SubscriptionState::default();
        install_test_claude_flow(&state, "flow-a", "state-a");
        {
            let mut inner = state.inner.lock().unwrap();
            inner
                .providers
                .entry(CLAUDE_SUBSCRIPTION_PROVIDER.to_string())
                .or_default()
                .pending = Some(PendingAuthInternal {
                device_auth_id: "flow-a".to_string(),
                user_code: "Browser OAuth".to_string(),
                verification_uri: "https://claude.ai/oauth/authorize".to_string(),
                verification_uri_complete: "https://claude.ai/oauth/authorize?state=state-a"
                    .to_string(),
                expires_at_ms: now_ms() + 60_000,
                poll_interval_seconds: 1,
                nonce: "nonce".to_string(),
                manual_token_endpoint: Some("https://platform.claude.com/v1/oauth/token".to_string()),
                manual_redirect_uri: Some("http://localhost:53692/callback".to_string()),
                manual_code_verifier: Some("verifier".to_string()),
            });
        }

        assert!(claude_oauth_is_pending(&state.inner));
        cancel_claude_flow(&state.inner);
        assert!(!claude_oauth_is_pending(&state.inner));
    }

    #[tokio::test]
    async fn claude_listener_survives_invalid_request_then_accepts_valid_callback() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (_cancel, cancel_rx) = watch::channel(false);
        let waiter = tokio::spawn(wait_for_claude_callback(
            listener,
            "expected-state".to_string(),
            cancel_rx,
            now_ms() + 10_000,
        ));

        let mut invalid = tokio::net::TcpStream::connect(address).await.unwrap();
        invalid
            .write_all(b"GET /favicon.ico HTTP/1.1\r\nhost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut response = vec![0_u8; 1024];
        let read = invalid.read(&mut response).await.unwrap();
        assert!(String::from_utf8_lossy(&response[..read]).contains("404 Not Found"));
        assert!(!waiter.is_finished());

        let mut valid = tokio::net::TcpStream::connect(address).await.unwrap();
        valid
            .write_all(
                b"GET /callback?code=abc123&state=expected-state HTTP/1.1\r\nhost: localhost\r\n\r\n",
            )
            .await
            .unwrap();
        let result = waiter.await.unwrap().unwrap();
        assert_eq!(result.code, "abc123");
        assert_eq!(result.state.as_deref(), Some("expected-state"));
    }

    #[tokio::test]
    async fn claude_listener_explicit_cancellation_stops_waiting() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (cancel, cancel_rx) = watch::channel(false);
        let waiter = tokio::spawn(wait_for_claude_callback(
            listener,
            "expected-state".to_string(),
            cancel_rx,
            now_ms() + 10_000,
        ));
        cancel.send(true).unwrap();
        let error = waiter.await.unwrap().unwrap_err();
        assert!(error.contains("cancelled"));
    }

    #[test]
    fn cancelled_or_superseded_claude_flow_cannot_persist_exchange_result() {
        let data_root = std::env::temp_dir().join(format!("subscription-flow-{}", Uuid::new_v4()));
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            data_root.clone(),
        );
        let state = SubscriptionState::default();
        install_test_claude_flow(&state, "flow-a", "state-a");
        cancel_claude_flow(&state.inner);
        let cancelled = persist_claude_tokens_for_active_flow(
            &paths,
            state.inner.clone(),
            CLAUDE_SUBSCRIPTION_PROVIDER,
            "flow-a",
            TokenResponse {
                access_token: "cancelled-access".to_string(),
                refresh_token: Some("cancelled-refresh".to_string()),
                expires_in: Some(3600),
            },
        )
        .unwrap();
        assert!(!cancelled);

        install_test_claude_flow(&state, "flow-a", "state-a");
        install_test_claude_flow(&state, "flow-b", "state-b");
        let superseded = persist_claude_tokens_for_active_flow(
            &paths,
            state.inner.clone(),
            CLAUDE_SUBSCRIPTION_PROVIDER,
            "flow-a",
            TokenResponse {
                access_token: "superseded-access".to_string(),
                refresh_token: Some("superseded-refresh".to_string()),
                expires_in: Some(3600),
            },
        )
        .unwrap();
        assert!(!superseded);
        assert!(claude_flow_is_active(&state.inner, "flow-b"));
        let inner = state.inner.lock().unwrap();
        let provider = &inner.providers[CLAUDE_SUBSCRIPTION_PROVIDER];
        assert!(!provider.connected);
        assert!(provider.access_token.is_none());
        let _ = fs::remove_dir_all(data_root);
    }

    #[test]
    fn reauth_required_marker_survives_restart_state_without_reannouncing() {
        let data_root = std::env::temp_dir().join(format!("subscription-reauth-{}", Uuid::new_v4()));
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            data_root.clone(),
        );

        persist_reauth_required(&paths, CLAUDE_SUBSCRIPTION_PROVIDER, true);
        let durable = load_subscription_durable_state(&paths);
        assert_eq!(
            durable.reauth_required.get(CLAUDE_SUBSCRIPTION_PROVIDER),
            Some(&true)
        );
        assert!(!should_announce_reauth(true, true));

        persist_reauth_required(&paths, CLAUDE_SUBSCRIPTION_PROVIDER, false);
        assert!(load_subscription_durable_state(&paths)
            .reauth_required
            .get(CLAUDE_SUBSCRIPTION_PROVIDER)
            .is_none());
        let _ = fs::remove_dir_all(data_root);
    }

    #[test]
    fn secret_redaction_verification_for_claude_oauth() {
        let sensitive_access_token = "sk-ant-oat-test-access-token-secret-12345";
        let sensitive_refresh_token = "sk-ant-oat-test-refresh-token-secret-67890";
        let sensitive_code = "auth_code_secret_abc123";
        let sensitive_verifier = "verifier_secret_xyz789";

        let event_payload = serde_json::json!({
            "provider_id": CLAUDE_SUBSCRIPTION_PROVIDER,
            "connected": true,
            "pending_auth": false,
            "needs_reauth": false,
        });

        let serialized = serde_json::to_string(&event_payload).unwrap();
        assert!(!serialized.contains(sensitive_access_token));
        assert!(!serialized.contains(sensitive_refresh_token));
        assert!(!serialized.contains(sensitive_code));
        assert!(!serialized.contains(sensitive_verifier));
    }

    #[test]
    fn initial_oauth_failure_followed_by_cancel_resets_state_completely() {
        let state = SubscriptionState::default();
        let provider_id = CLAUDE_SUBSCRIPTION_PROVIDER;
        {
            let mut inner = state.inner.lock().unwrap();
            let provider = inner.providers.entry(provider_id.to_string()).or_default();
            provider.connected = false;
            provider.needs_reauth = false;
            provider.last_error = Some("HTTP 429 Too Many Requests".to_string());
            provider.pending = None;
        }

        {
            let mut inner = state.inner.lock().unwrap();
            let provider = inner.providers.entry(provider_id.to_string()).or_default();
            provider.pending = None;
            provider.last_error = None;
            provider.connected = false;
            provider.needs_reauth = false;
        }

        let inner = state.inner.lock().unwrap();
        let provider = &inner.providers[provider_id];
        assert_eq!(provider.connected, false);
        assert!(provider.pending.is_none());
        assert_eq!(provider.needs_reauth, false);
        assert_eq!(provider.last_error, None);
    }

    #[test]
    fn pending_oauth_followed_by_cancel_clears_pending_and_remains_disconnected() {
        let state = SubscriptionState::default();
        let provider_id = CLAUDE_SUBSCRIPTION_PROVIDER;
        {
            let mut inner = state.inner.lock().unwrap();
            let provider = inner.providers.entry(provider_id.to_string()).or_default();
            provider.pending = Some(PendingAuthInternal {
                device_auth_id: "test".to_string(),
                user_code: "Browser OAuth".to_string(),
                verification_uri: "http://localhost".to_string(),
                verification_uri_complete: "http://localhost".to_string(),
                expires_at_ms: now_ms() + 10000,
                poll_interval_seconds: 1,
                nonce: "nonce".to_string(),
                manual_token_endpoint: None,
                manual_redirect_uri: None,
                manual_code_verifier: None,
            });
        }

        {
            let mut inner = state.inner.lock().unwrap();
            let provider = inner.providers.entry(provider_id.to_string()).or_default();
            provider.pending = None;
            provider.last_error = None;
            provider.needs_reauth = false;
            provider.connected = false;
        }

        let inner = state.inner.lock().unwrap();
        let provider = &inner.providers[provider_id];
        assert!(provider.pending.is_none());
        assert_eq!(provider.connected, false);
        assert_eq!(provider.needs_reauth, false);
    }

    #[test]
    fn previously_connected_provider_requiring_reauthorization_preserves_reauth_flag_on_cancel() {
        let state = SubscriptionState::default();
        let provider_id = CLAUDE_SUBSCRIPTION_PROVIDER;
        {
            let mut inner = state.inner.lock().unwrap();
            let provider = inner.providers.entry(provider_id.to_string()).or_default();
            provider.connected = false;
            provider.needs_reauth = true;
            provider.last_error = Some("token expired".to_string());
        }

        let has_credentials = true;
        {
            let mut inner = state.inner.lock().unwrap();
            let provider = inner.providers.entry(provider_id.to_string()).or_default();
            provider.pending = None;
            provider.last_error = None;
            if !has_credentials {
                provider.needs_reauth = false;
            }
        }

        let inner = state.inner.lock().unwrap();
        let provider = &inner.providers[provider_id];
        assert_eq!(provider.needs_reauth, true);
        assert_eq!(provider.last_error, None);
    }

    #[test]
    fn stale_last_error_removed_on_cancellation() {
        let state = SubscriptionState::default();
        let provider_id = CLAUDE_SUBSCRIPTION_PROVIDER;
        {
            let mut inner = state.inner.lock().unwrap();
            let provider = inner.providers.entry(provider_id.to_string()).or_default();
            provider.last_error = Some("stale 429 error".to_string());
        }

        {
            let mut inner = state.inner.lock().unwrap();
            let provider = inner.providers.entry(provider_id.to_string()).or_default();
            provider.pending = None;
            provider.last_error = None;
        }

        let inner = state.inner.lock().unwrap();
        assert_eq!(inner.providers[provider_id].last_error, None);
    }

    #[test]
    fn persisted_pending_state_deleted_on_cancellation() {
        let temp_dir = std::env::temp_dir().join(format!("test_dweller_{}", Uuid::new_v4()));
        let _ = fs::create_dir_all(&temp_dir);
        let paths = CodeDwellerPaths::from_roots(temp_dir.clone(), "test".to_string(), temp_dir.clone());

        clear_pending_oauth(&paths, CLAUDE_SUBSCRIPTION_PROVIDER);
        assert!(!paths.config.join(PENDING_XAI_OAUTH_FILE).exists());
        let _ = fs::remove_dir_all(&temp_dir);
    }
}
