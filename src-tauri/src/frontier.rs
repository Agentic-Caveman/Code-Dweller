use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    secure_keyring,
};
use chrono::Local;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, fs, path::Path, time::Duration};
use tauri::State;

const FRONTIER_CONFIG_FILE: &str = "frontier-providers.json";
const OAUTH_CONFIG_FILE: &str = "oauth-providers.json";
const BUNDLED_OAUTH_PROVIDERS: &str = include_str!("../../config/oauth-providers.json");

/// Bumped to 1 when `hosted_at` was added: OpenRouter's list sorts by its
/// catalog's `created`, which no pre-existing cache row carries.
///
/// Bumped to 2 when the cache-read rate began being read from the key
/// OpenRouter actually publishes it under. Every existing row cached a null
/// rate — the old key matched nothing — and a null is indistinguishable from
/// "this model has no cache pricing", so nothing would ever refetch it.
const FRONTIER_CACHE_VERSION: u32 = 2;

const CARD_ORDER: [FrontierProviderId; 7] = [
    FrontierProviderId::Openai,
    FrontierProviderId::Chatgpt,
    FrontierProviderId::Xai,
    FrontierProviderId::ClaudeSubscription,
    FrontierProviderId::Anthropic,
    FrontierProviderId::Google,
    FrontierProviderId::Openrouter,
];

#[derive(Debug, Clone, Copy, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrontierProviderId {
    Openai,
    Chatgpt,
    Xai,
    #[serde(rename = "claude-subscription")]
    ClaudeSubscription,
    Anthropic,
    Google,
    Openrouter,
}

impl FrontierProviderId {
    fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::Chatgpt => "chatgpt",
            Self::Xai => "xai",
            Self::ClaudeSubscription => "claude-subscription",
            Self::Anthropic => "anthropic",
            Self::Google => "google",
            Self::Openrouter => "openrouter",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Openai => "OpenAI API",
            Self::Chatgpt => "ChatGPT Subscription",
            Self::Xai => "Grok Subscription",
            Self::ClaudeSubscription => "Claude Pro/Max",
            Self::Anthropic => "Anthropic",
            Self::Google => "Google",
            Self::Openrouter => "OpenRouter",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Openai => "GPT models through an OpenAI API key.",
            Self::Chatgpt => "Existing ChatGPT subscription through OAuth device flow.",
            Self::Xai => "Existing xAI/Grok subscription through configured OAuth session flow.",
            Self::ClaudeSubscription => "Model availability and usage treatment depend on your Anthropic plan and account settings.",
            Self::Anthropic => "Claude models through an Anthropic API key.",
            Self::Google => "Gemini models through a Google AI Studio API key.",
            Self::Openrouter => "Hosted frontier router with unified model access.",
        }
    }

    fn kind(self) -> FrontierProviderKind {
        match self {
            Self::Chatgpt | Self::Xai | Self::ClaudeSubscription => FrontierProviderKind::Subscription,
            _ => FrontierProviderKind::ApiKey,
        }
    }

    fn production_keyring_target(self) -> Option<String> {
        if self.kind() == FrontierProviderKind::ApiKey {
            Some(format!("CodeDweller_Frontier_{}", self.as_str()))
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrontierProviderKind {
    ApiKey,
    Subscription,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierPrice {
    input_per_million: f64,
    cached_input_per_million: Option<f64>,
    output_per_million: f64,
    pricing_source: String,
    pricing_fetched_at: String,
    pricing_verified: bool,
    pricing_provider: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierModel {
    id: String,
    name: String,
    provider: FrontierProviderId,
    context_window: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pricing: Option<FrontierPrice>,
    /// The reasoning-effort levels the provider told OpenRouter this model
    /// accepts (`reasoning.supported_efforts` on /api/v1/models). OpenRouter
    /// forwards `reasoning.effort` to the routed provider verbatim, and some
    /// providers answer an unsupported level with an opaque HTTP 400 instead
    /// of a negotiable message, so the wire path clamps against this set.
    /// `None` (older cache entries, providers without the field) means
    /// unknown — the effort passes through untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    supported_reasoning_efforts: Option<Vec<String>>,
    /// The date the lab released this model, as a Unix timestamp.
    ///
    /// Comes from `model_releases`, not from the provider's catalog: a catalog
    /// date says when that provider began listing the model, which is a
    /// different thing and is wrong for ordering by release. `None` means the
    /// table does not know the model, which sorts it after the dated rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    declared_release_at: Option<i64>,
    /// When this provider's own catalog began listing the model.
    ///
    /// OpenRouter's `created` is the useful one: it maintains itself. A model
    /// OpenRouter adds tomorrow arrives at the top of the list with no table
    /// to update, and one it drops leaves the list entirely. That is what the
    /// OpenRouter list sorts by; the declared release date is offered beside
    /// it for when the question is "when did the lab ship this".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hosted_at: Option<i64>,
}

/// One upstream host serving a model, from OpenRouter's per-model endpoint
/// listing.
///
/// `/api/v1/models` reports a single blended row per model, which hides that a
/// model is typically served by many companies at different prices, different
/// quantizations and different context ceilings. That difference is not
/// cosmetic: prompt caches are per-host, so a conversation spread across hosts
/// can never read its own cache, and a 4-bit host answers the same request as a
/// different model than an 8-bit one. Fetched per model on selection rather
/// than for the whole catalog — there is no bulk form of this endpoint, and a
/// user routes to a handful of models, not four hundred.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierModelEndpoint {
    /// The routing slug (`z-ai/fp8`, `cloudflare`). This is the value
    /// `provider.order` takes on a chat-completions request; the display name
    /// is not accepted there.
    tag: String,
    provider_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_length: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quantization: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_per_million: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cached_input_per_million: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_per_million: Option<f64>,
    /// Fraction off list, when the host is running a promotion (`0.5` = half
    /// price). The prices above are already discounted; this is what lets the
    /// row show that today's cheap host is cheap by promotion and not by rate.
    #[serde(skip_serializing_if = "Option::is_none")]
    discount: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    uptime_last_30m: Option<f64>,
    /// What the host claims about implicit caching. Reported as given and not
    /// used to filter or rank: it reads `false` on hosts that demonstrably do
    /// cache, so treating it as authoritative would hide working endpoints.
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_implicit_caching: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierProviderCard {
    id: FrontierProviderId,
    label: String,
    description: String,
    kind: FrontierProviderKind,
    enabled: bool,
    connected: bool,
    account: Option<String>,
    models: Vec<FrontierModel>,
    model_count: usize,
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    models_fetched_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierProviderList {
    chunk: &'static str,
    data_root: String,
    providers: Vec<FrontierProviderCard>,
    oauth_config_source: String,
    timestamp: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierConnectRequest {
    provider: FrontierProviderId,
    api_key: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedConnection {
    account: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedFrontierConfig {
    /// Shape of the cached model rows. Bumped whenever a field is added that
    /// only a provider fetch can populate, so the stale rows are dropped
    /// instead of persisting as silently-absent values.
    #[serde(default)]
    cache_version: u32,
    #[serde(default)]
    connected: BTreeMap<String, PersistedConnection>,
    #[serde(default)]
    model_cache: BTreeMap<String, Vec<FrontierModel>>,
    #[serde(default)]
    models_fetched_at: BTreeMap<String, String>,
    #[serde(default)]
    validation_errors: BTreeMap<String, Option<String>>,
    #[serde(default)]
    feature_flags: BTreeMap<String, bool>,
    /// Per-model upstream host preference, keyed `"<provider>/<model_id>"`.
    ///
    /// User configuration, not fetched data, so the cache-version migration
    /// above deliberately leaves it alone: a refetch replaces the catalog, and
    /// silently discarding a routing choice along with it would look like the
    /// setting had never been saved.
    #[serde(default)]
    model_routing: BTreeMap<String, PersistedModelRouting>,
}

/// Which upstream hosts a model should be routed to, in preference order.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedModelRouting {
    /// Routing slugs, most preferred first. The first entry is where a
    /// conversation should land; the rest are fallbacks tried in turn. Empty
    /// means no preference — the gateway load-balances, which is what leaves a
    /// conversation unable to read its own prompt cache.
    #[serde(default)]
    pub order: Vec<String>,
    /// Whether the gateway may route outside `order` when none of the ranked
    /// hosts can serve. On keeps the request alive at the cost of a cold
    /// cache; off fails the request rather than land somewhere unranked.
    #[serde(default = "default_allow_fallbacks")]
    pub allow_fallbacks: bool,
}

fn default_allow_fallbacks() -> bool {
    true
}

impl Default for PersistedModelRouting {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            allow_fallbacks: true,
        }
    }
}

fn model_routing_key(provider_id: &str, model_id: &str) -> String {
    format!("{provider_id}/{model_id}")
}

/// The saved host preference for one model, if the user set one.
pub(crate) fn lookup_model_routing(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    model_id: &str,
) -> Option<PersistedModelRouting> {
    read_frontier_config(paths)
        .model_routing
        .get(&model_routing_key(provider_id, model_id))
        .cloned()
        .filter(|routing| !routing.order.is_empty())
}

#[derive(Debug, Clone, Deserialize)]
struct OAuthProvidersFile {
    providers: OAuthProviderMap,
}

#[derive(Debug, Clone, Deserialize)]
struct OAuthProviderMap {
    chatgpt: Option<ChatGptProviderConfig>,
    xai: Option<ChatGptProviderConfig>,
    #[serde(rename = "claude-subscription")]
    claude_subscription: Option<ChatGptProviderConfig>,
}

#[derive(Debug, Clone, Deserialize)]
struct ChatGptProviderConfig {
    label: String,
    available_models: Vec<ChatGptSubscriptionModel>,
}

#[derive(Debug, Clone, Deserialize)]
struct ChatGptSubscriptionModel {
    id: String,
    label: String,
    context_window: u32,
    #[serde(default)]
    max_output_tokens: Option<u32>,
}

#[derive(Debug, Clone)]
struct OAuthConfigLoad {
    chatgpt: ChatGptProviderConfig,
    xai: Option<ChatGptProviderConfig>,
    claude_subscription: Option<ChatGptProviderConfig>,
    source: String,
}

// Async so the per-provider keyring + OAuth-config reads run on a worker thread
// instead of freezing the UI thread every time the Frontier tab is opened.
#[tauri::command]
pub async fn frontier_list_providers(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<FrontierProviderList> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || build_provider_list(&paths))
        .await
        .map_err(|error| {
            CommandError::FrontierProviderFailed(format!("list providers task: {error}"))
        })?
}

#[tauri::command]
pub async fn frontier_connect_provider(
    paths: State<'_, CodeDwellerPaths>,
    request: FrontierConnectRequest,
) -> CommandResult<FrontierProviderCard> {
    let paths = paths.inner().clone();
    let provider = request.provider;
    let target = provider.production_keyring_target().ok_or_else(|| {
        CommandError::FrontierProviderFailed(format!(
            "{} subscription uses OAuth, not API-key connect.",
            provider.label()
        ))
    })?;
    let api_key = request.api_key.trim().to_string();
    if api_key.is_empty() {
        return Err(CommandError::FrontierProviderFailed(
            "API key is required.".to_string(),
        ));
    }
    let models = validate_frontier_provider(provider, &api_key).await?;
    secure_keyring::set(&target, &api_key).map_err(|error| {
        CommandError::FrontierProviderFailed(format!(
            "store {} API key: {error}",
            provider.as_str()
        ))
    })?;

    let mut config = read_frontier_config(&paths);
    let key = provider.as_str().to_string();
    config.connected.insert(
        key.clone(),
        PersistedConnection {
            account: Some("API key active".to_string()),
        },
    );
    config.model_cache.insert(key.clone(), models);
    config.models_fetched_at.insert(key.clone(), now());
    config.validation_errors.insert(key, None);
    write_frontier_config(&paths, &config)?;
    provider_card(&paths, &config, provider)
}

/// Re-fetch the live model list for a connected API-key provider using the
/// stored key, replacing the connect-time cache so newly released models show
/// up without a disconnect/reconnect cycle.
#[tauri::command]
pub async fn frontier_refresh_provider_models(
    paths: State<'_, CodeDwellerPaths>,
    provider: FrontierProviderId,
) -> CommandResult<FrontierProviderCard> {
    let paths = paths.inner().clone();
    let target = provider.production_keyring_target().ok_or_else(|| {
        CommandError::FrontierProviderFailed(format!(
            "{} subscription models come from oauth-providers.json, not a live model list.",
            provider.label()
        ))
    })?;
    let api_key = secure_keyring::get(&target)
        .map_err(|error| {
            CommandError::FrontierProviderFailed(format!(
                "read {} API key: {error}",
                provider.as_str()
            ))
        })?
        .filter(|key| !key.trim().is_empty())
        .ok_or_else(|| {
            CommandError::FrontierProviderFailed(format!(
                "{} is not connected. Add an API key before refreshing models.",
                provider.label()
            ))
        })?;
    let models = validate_frontier_provider(provider, &api_key).await?;
    let mut config = read_frontier_config(&paths);
    let key = provider.as_str().to_string();
    config.model_cache.insert(key.clone(), models);
    config.models_fetched_at.insert(key.clone(), now());
    config.validation_errors.insert(key, None);
    write_frontier_config(&paths, &config)?;
    provider_card(&paths, &config, provider)
}

/// The hosts serving one model, plus the ranking the user saved for it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierModelRouting {
    endpoints: Vec<FrontierModelEndpoint>,
    /// Saved routing slugs, most preferred first. Empty means no preference.
    order: Vec<String>,
    allow_fallbacks: bool,
}

/// List the upstream hosts serving one OpenRouter model, with the saved
/// ranking for it.
///
/// Called when a model is selected, not during a catalog refresh: OpenRouter
/// publishes no bulk form of this, so covering all 430 models would be 430
/// requests for a list the user reads one row of.
#[tauri::command]
pub async fn frontier_list_model_endpoints(
    paths: State<'_, CodeDwellerPaths>,
    provider: FrontierProviderId,
    model_id: String,
) -> CommandResult<FrontierModelRouting> {
    let saved = read_frontier_config(paths.inner())
        .model_routing
        .get(&model_routing_key(provider.as_str(), &model_id))
        .cloned()
        .unwrap_or_default();
    if provider != FrontierProviderId::Openrouter {
        // Every other provider serves its own models, so "which host" is not a
        // question that has an answer there.
        return Ok(FrontierModelRouting {
            endpoints: Vec::new(),
            order: saved.order,
            allow_fallbacks: saved.allow_fallbacks,
        });
    }
    let slug = model_id.trim().trim_matches('/');
    if slug.is_empty() || slug.contains('?') || slug.contains('#') {
        return Err(CommandError::FrontierProviderFailed(format!(
            "'{model_id}' is not a routable OpenRouter model id."
        )));
    }
    let client = Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("CodeDweller/0.1")
        .build()
        .map_err(|error| {
            CommandError::FrontierProviderFailed(format!("build provider client: {error}"))
        })?;
    // Public listing — no key needed, and deliberately not sent: this is
    // catalog metadata, not account state.
    let response = client
        .get(format!(
            "https://openrouter.ai/api/v1/models/{slug}/endpoints"
        ))
        .header("HTTP-Referer", "https://codedweller.local")
        .header("X-Title", "Code Dweller")
        .send()
        .await
        .map_err(|error| {
            CommandError::FrontierProviderFailed(format!("list endpoints for {slug}: {error}"))
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(CommandError::FrontierProviderFailed(format!(
            "OpenRouter returned HTTP {} listing endpoints for {slug}.",
            status.as_u16()
        )));
    }
    let body: Value = response.json().await.map_err(|error| {
        CommandError::FrontierProviderFailed(format!("parse endpoints for {slug}: {error}"))
    })?;
    let endpoints: Vec<FrontierModelEndpoint> = body
        .get("data")
        .and_then(|data| data.get("endpoints"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(normalize_openrouter_endpoint)
        .collect();
    // A saved slug that no longer serves this model would be sent as a ranked
    // preference the gateway silently ignores, which reads as the ranking
    // being honoured when it is not. Drop it here rather than render it.
    let live: Vec<&str> = endpoints.iter().map(|e| e.tag.as_str()).collect();
    let order = saved
        .order
        .into_iter()
        .filter(|tag| live.contains(&tag.as_str()))
        .collect();
    Ok(FrontierModelRouting {
        endpoints,
        order,
        allow_fallbacks: saved.allow_fallbacks,
    })
}

/// Save (or clear) the ranked host preference for one model.
///
/// An empty `order` removes the preference, restoring gateway load-balancing.
#[tauri::command]
pub fn frontier_set_model_routing(
    paths: State<'_, CodeDwellerPaths>,
    provider: FrontierProviderId,
    model_id: String,
    order: Vec<String>,
    allow_fallbacks: bool,
) -> CommandResult<FrontierModelRouting> {
    let paths = paths.inner();
    let mut config = read_frontier_config(paths);
    let key = model_routing_key(provider.as_str(), &model_id);
    // Rank is the whole point of the list, so the order is preserved as given
    // and only exact repeats are dropped — a slug listed twice would push its
    // own fallbacks down the list for no reason.
    let mut seen = std::collections::BTreeSet::new();
    let order: Vec<String> = order
        .into_iter()
        .map(|tag| tag.trim().to_string())
        .filter(|tag| !tag.is_empty() && seen.insert(tag.clone()))
        .collect();
    if order.is_empty() {
        config.model_routing.remove(&key);
    } else {
        config.model_routing.insert(
            key,
            PersistedModelRouting {
                order: order.clone(),
                allow_fallbacks,
            },
        );
    }
    write_frontier_config(paths, &config)?;
    Ok(FrontierModelRouting {
        endpoints: Vec::new(),
        order,
        allow_fallbacks,
    })
}

fn normalize_openrouter_endpoint(raw: &Value) -> Option<FrontierModelEndpoint> {
    // No tag means nothing to route with, which is the only field this row
    // exists to carry — a row without one would render as an unselectable
    // entry claiming to be selectable.
    let tag = raw.get("tag").and_then(Value::as_str)?.to_string();
    let pricing = raw.get("pricing").unwrap_or(&Value::Null);
    let per_million = |key: &str| {
        pricing
            .get(key)
            .and_then(Value::as_str)
            .and_then(|value| value.parse::<f64>().ok())
            .map(|value| value * 1_000_000.0)
    };
    Some(FrontierModelEndpoint {
        provider_name: raw
            .get("provider_name")
            .and_then(Value::as_str)
            .unwrap_or(&tag)
            .to_string(),
        tag,
        context_length: raw
            .get("context_length")
            .and_then(Value::as_u64)
            .map(|value| value as u32),
        max_completion_tokens: raw
            .get("max_completion_tokens")
            .and_then(Value::as_u64)
            .map(|value| value as u32),
        quantization: raw
            .get("quantization")
            .and_then(Value::as_str)
            .map(str::to_string),
        input_per_million: per_million("prompt"),
        cached_input_per_million: per_million("input_cache_read"),
        output_per_million: per_million("completion"),
        discount: pricing
            .get("discount")
            .and_then(Value::as_f64)
            .filter(|value| *value > 0.0),
        uptime_last_30m: raw.get("uptime_last_30m").and_then(Value::as_f64),
        supports_implicit_caching: raw
            .get("supports_implicit_caching")
            .and_then(Value::as_bool),
    })
}

#[tauri::command]
pub fn frontier_disconnect_provider(
    paths: State<'_, CodeDwellerPaths>,
    provider: FrontierProviderId,
) -> CommandResult<FrontierProviderCard> {
    let target = provider.production_keyring_target().ok_or_else(|| {
        CommandError::FrontierProviderFailed(format!(
            "{} subscription disconnect is handled by subscription OAuth.",
            provider.label()
        ))
    })?;
    secure_keyring::delete(&target).map_err(|error| {
        CommandError::FrontierProviderFailed(format!(
            "delete {} API key: {error}",
            provider.as_str()
        ))
    })?;
    let mut config = read_frontier_config(paths.inner());
    let key = provider.as_str();
    config.connected.remove(key);
    config.model_cache.remove(key);
    config.models_fetched_at.remove(key);
    config.validation_errors.remove(key);
    write_frontier_config(paths.inner(), &config)?;
    provider_card(paths.inner(), &config, provider)
}

#[tauri::command]
pub fn frontier_set_provider_enabled(
    paths: State<'_, CodeDwellerPaths>,
    provider: FrontierProviderId,
    enabled: bool,
) -> CommandResult<FrontierProviderCard> {
    let mut config = read_frontier_config(paths.inner());
    config
        .feature_flags
        .insert(provider.as_str().to_string(), enabled);
    write_frontier_config(paths.inner(), &config)?;
    provider_card(paths.inner(), &config, provider)
}

fn build_provider_list(paths: &CodeDwellerPaths) -> CommandResult<FrontierProviderList> {
    let config = read_frontier_config(paths);
    let oauth = load_oauth_config(paths)?;
    let providers = CARD_ORDER
        .iter()
        .map(|provider| provider_card_with_oauth(paths, &config, Some(&oauth), *provider))
        .collect::<CommandResult<Vec<_>>>()?;
    Ok(FrontierProviderList {
        chunk: "T-18",
        data_root: paths.data_root.to_string_lossy().to_string(),
        providers,
        oauth_config_source: oauth.source,
        timestamp: now(),
    })
}

fn provider_card(
    paths: &CodeDwellerPaths,
    config: &PersistedFrontierConfig,
    provider: FrontierProviderId,
) -> CommandResult<FrontierProviderCard> {
    provider_card_with_oauth(paths, config, None, provider)
}

fn provider_card_with_oauth(
    paths: &CodeDwellerPaths,
    config: &PersistedFrontierConfig,
    oauth: Option<&OAuthConfigLoad>,
    provider: FrontierProviderId,
) -> CommandResult<FrontierProviderCard> {
    let key = provider.as_str();
    let enabled = provider_enabled(config, provider);
    if provider.kind() == FrontierProviderKind::Subscription {
        let loaded;
        let oauth = match oauth {
            Some(oauth) => oauth,
            None => {
                loaded = load_oauth_config(paths)?;
                &loaded
            }
        };
        let provider_config = match provider {
            FrontierProviderId::Chatgpt => Some(&oauth.chatgpt),
            FrontierProviderId::Xai => oauth.xai.as_ref(),
            FrontierProviderId::ClaudeSubscription => oauth.claude_subscription.as_ref(),
            _ => None,
        };
        let Some(provider_config) = provider_config else {
            return Ok(FrontierProviderCard {
                id: provider,
                label: provider.label().to_string(),
                description: provider.description().to_string(),
                kind: provider.kind(),
                enabled,
                connected: false,
                account: None,
                model_count: 0,
                models: Vec::new(),
                error: Some(format!(
                    "{} OAuth config is not configured yet.",
                    provider.label()
                )),
                models_fetched_at: None,
            });
        };
        let models = provider_config
            .available_models
            .iter()
            .map(|model| FrontierModel {
                id: model.id.clone(),
                name: model.label.clone(),
                provider,
                context_window: model.context_window,
                max_output_tokens: model.max_output_tokens,
                pricing: None,
                supported_reasoning_efforts: None,
                declared_release_at: crate::model_releases::declared_release_date(&model.id),
                hosted_at: None,
            })
            .collect::<Vec<_>>();
        return Ok(FrontierProviderCard {
            id: provider,
            label: provider_config.label.clone(),
            description: provider.description().to_string(),
            kind: provider.kind(),
            enabled,
            connected: false,
            account: Some("OAuth config ready".to_string()),
            model_count: models.len(),
            models,
            error: None,
            models_fetched_at: None,
        });
    }

    let connected = keyring_has_provider_key(provider)?;
    let mut models = if connected {
        config.model_cache.get(key).cloned().unwrap_or_default()
    } else {
        Vec::new()
    };
    // Cached rows were serialized before this field existed and deserialize as
    // `None`, so stamp it on the way out rather than only at normalization.
    // The date is derived from the model id, so a cache written by any earlier
    // version still sorts correctly without waiting for a refetch.
    for model in &mut models {
        model.declared_release_at = crate::model_releases::declared_release_date(&model.id);
    }
    Ok(FrontierProviderCard {
        id: provider,
        label: provider.label().to_string(),
        description: provider.description().to_string(),
        kind: provider.kind(),
        enabled,
        connected,
        account: if connected {
            config
                .connected
                .get(key)
                .and_then(|entry| entry.account.clone())
                .or_else(|| Some("API key active".to_string()))
        } else {
            None
        },
        model_count: models.len(),
        models,
        error: config.validation_errors.get(key).cloned().flatten(),
        models_fetched_at: if connected {
            config.models_fetched_at.get(key).cloned()
        } else {
            None
        },
    })
}

fn provider_enabled(config: &PersistedFrontierConfig, provider: FrontierProviderId) -> bool {
    config
        .feature_flags
        .get(provider.as_str())
        .copied()
        .unwrap_or(true)
}

fn keyring_has_provider_key(provider: FrontierProviderId) -> CommandResult<bool> {
    let Some(target) = provider.production_keyring_target() else {
        return Ok(false);
    };
    secure_keyring::get(&target)
        .map(|key| key.is_some())
        .map_err(|error| {
            CommandError::FrontierProviderFailed(format!(
                "read {} keyring state: {error}",
                provider.as_str()
            ))
        })
}

async fn validate_frontier_provider(
    provider: FrontierProviderId,
    api_key: &str,
) -> CommandResult<Vec<FrontierModel>> {
    let client = Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("CodeDweller/0.1")
        .build()
        .map_err(|error| {
            CommandError::FrontierProviderFailed(format!("build provider client: {error}"))
        })?;
    let response = match provider {
        FrontierProviderId::Openrouter => {
            client
                .get("https://openrouter.ai/api/v1/models")
                .bearer_auth(api_key)
                .header("HTTP-Referer", "https://codedweller.local")
                .header("X-Title", "Code Dweller")
                .send()
                .await
        }
        FrontierProviderId::Openai => {
            client
                .get("https://api.openai.com/v1/models")
                .bearer_auth(api_key)
                .send()
                .await
        }
        FrontierProviderId::Anthropic => {
            client
                .get("https://api.anthropic.com/v1/models")
                .header("x-api-key", api_key)
                .header("anthropic-version", "2023-06-01")
                .send()
                .await
        }
        FrontierProviderId::Google => {
            client
                .get("https://generativelanguage.googleapis.com/v1beta/models")
                .header("x-goog-api-key", api_key)
                .send()
                .await
        }
        FrontierProviderId::Chatgpt => {
            return Err(CommandError::FrontierProviderFailed(
                "ChatGPT subscription validation is handled by subscription OAuth.".to_string(),
            ));
        }
        FrontierProviderId::Xai => {
            return Err(CommandError::FrontierProviderFailed(
                "xAI/Grok subscription validation is handled by subscription OAuth.".to_string(),
            ));
        }
        FrontierProviderId::ClaudeSubscription => {
            return Err(CommandError::FrontierProviderFailed(
                "Claude subscription validation is handled by subscription OAuth.".to_string(),
            ));
        }
    }
    .map_err(|error| {
        CommandError::FrontierProviderFailed(format!(
            "send {} validation request: {error}",
            provider.as_str()
        ))
    })?;

    if !response.status().is_success() {
        let error = read_provider_error(response).await;
        return Err(CommandError::FrontierProviderFailed(format!(
            "{} validation failed: {error}",
            provider.label()
        )));
    }
    let body = response.json::<Value>().await.map_err(|error| {
        CommandError::FrontierProviderFailed(format!(
            "parse {} model list: {error}",
            provider.as_str()
        ))
    })?;
    Ok(normalize_provider_models(provider, &body))
}

async fn read_provider_error(response: reqwest::Response) -> String {
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if text.trim().is_empty() {
        return format!("HTTP {status}");
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
        if let Some(message) = parsed
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .or_else(|| parsed.get("message").and_then(Value::as_str))
            .or_else(|| parsed.get("detail").and_then(Value::as_str))
        {
            return format!("HTTP {status}: {message}");
        }
    }
    format!(
        "HTTP {status}: {}",
        text.chars().take(240).collect::<String>()
    )
}

fn normalize_provider_models(provider: FrontierProviderId, body: &Value) -> Vec<FrontierModel> {
    match provider {
        FrontierProviderId::Openrouter => body
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(normalize_openrouter_model)
            .collect(),
        FrontierProviderId::Openai => body
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(normalize_openai_model)
            .collect(),
        FrontierProviderId::Anthropic => body
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(normalize_anthropic_model)
            .collect(),
        FrontierProviderId::Google => body
            .get("models")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(normalize_google_model)
            .collect(),
        FrontierProviderId::Chatgpt | FrontierProviderId::Xai | FrontierProviderId::ClaudeSubscription => Vec::new(),
    }
}

fn normalize_openrouter_model(raw: &Value) -> Option<FrontierModel> {
    let id = raw.get("id").and_then(Value::as_str)?.to_string();
    let pricing = raw.get("pricing").unwrap_or(&Value::Null);
    let prompt = pricing
        .get("prompt")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<f64>().ok());
    let completion = pricing
        .get("completion")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<f64>().ok());
    // OpenRouter names this `input_cache_read`, not `prompt_cache_read`. The
    // wrong key matched nothing on any of the 430 catalog rows, so every model
    // cached a null cache-read rate — including the 261 that publish one — and
    // every cache hit was booked as an unpriced billing item instead of a
    // discount. The catalog is the only source for this rate: the usage ledger
    // reads it back through `lookup_model_pricing_full`.
    let prompt_cache_read = pricing
        .get("input_cache_read")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<f64>().ok());
    let pricing = prompt
        .zip(completion)
        .map(|(prompt, completion)| FrontierPrice {
            input_per_million: prompt * 1_000_000.0,
            cached_input_per_million: prompt_cache_read.map(|value| value * 1_000_000.0),
            output_per_million: completion * 1_000_000.0,
            pricing_source: "https://openrouter.ai/api/v1/models".to_string(),
            pricing_fetched_at: now(),
            pricing_verified: true,
            pricing_provider: "openrouter-api".to_string(),
        });
    let supported_reasoning_efforts = raw
        .get("reasoning")
        .and_then(|reasoning| reasoning.get("supported_efforts"))
        .and_then(Value::as_array)
        .map(|efforts| {
            efforts
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter(|efforts| !efforts.is_empty());
    Some(FrontierModel {
        id: id.clone(),
        name: raw
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_string(),
        provider: FrontierProviderId::Openrouter,
        context_window: raw
            .get("context_length")
            .and_then(Value::as_u64)
            .unwrap_or(128_000) as u32,
        max_output_tokens: raw
            .get("top_provider")
            .and_then(|provider| provider.get("max_completion_tokens"))
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok()),
        pricing,
        supported_reasoning_efforts,
        declared_release_at: crate::model_releases::declared_release_date(&id),
        // OpenRouter timestamps its own listings; this is what orders its list.
        hosted_at: raw
            .get("created")
            .and_then(Value::as_i64)
            .map(|seconds| if seconds > 100_000_000_000 { seconds / 1000 } else { seconds }),
    })
}

/// OpenAI is the one provider whose model list carries no context field —
/// `/v1/models` returns id/object/created/owned_by and nothing about limits —
/// so unlike OpenRouter, Anthropic and Google there is nothing here to read.
/// The window comes from the declared table instead of the flat 128,000 that
/// used to be applied to every model regardless of id.
fn normalize_openai_model(raw: &Value) -> Option<FrontierModel> {
    let id = raw.get("id").and_then(Value::as_str)?.to_string();
    let context_window = crate::model_windows::effective_window(
        crate::model_windows::AccessPath::ApiKey,
        "openai",
        &id,
        crate::model_windows::OPENAI_API_FALLBACK,
    );
    let declared_release_at = crate::model_releases::declared_release_date(&id);
    Some(FrontierModel {
        name: format_model_name(&id),
        max_output_tokens: crate::model_windows::declared_max_output_tokens("openai", &id),
        id,
        provider: FrontierProviderId::Openai,
        context_window,
        pricing: None,
        supported_reasoning_efforts: None,
        declared_release_at,
        // Only OpenRouter timestamps its listings; nothing else needs it.
        hosted_at: None,
    })
}

fn normalize_anthropic_model(raw: &Value) -> Option<FrontierModel> {
    let id = raw.get("id").and_then(Value::as_str)?.to_string();
    let declared_release_at = crate::model_releases::declared_release_date(&id);
    Some(FrontierModel {
        name: raw
            .get("display_name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format_model_name(&id)),
        id,
        provider: FrontierProviderId::Anthropic,
        context_window: raw
            .get("max_input_tokens")
            .or_else(|| raw.get("context_window"))
            .and_then(Value::as_u64)
            .unwrap_or(200_000) as u32,
        max_output_tokens: raw
            .get("max_tokens")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok()),
        pricing: None,
        supported_reasoning_efforts: None,
        declared_release_at,
        // Only OpenRouter timestamps its listings; nothing else needs it.
        hosted_at: None,
    })
}

fn normalize_google_model(raw: &Value) -> Option<FrontierModel> {
    let raw_name = raw.get("name").and_then(Value::as_str)?;
    let id = raw_name
        .strip_prefix("models/")
        .unwrap_or(raw_name)
        .to_string();
    let supports_generation = raw
        .get("supportedGenerationMethods")
        .and_then(Value::as_array)
        .map(|methods| {
            methods
                .iter()
                .any(|method| method.as_str() == Some("generateContent"))
        })
        .unwrap_or(false);
    if id.is_empty() || !supports_generation {
        return None;
    }
    let declared_release_at = crate::model_releases::declared_release_date(&id);
    Some(FrontierModel {
        name: raw
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format_model_name(&id)),
        id,
        provider: FrontierProviderId::Google,
        context_window: raw
            .get("inputTokenLimit")
            .and_then(Value::as_u64)
            .unwrap_or(1_000_000) as u32,
        max_output_tokens: raw
            .get("outputTokenLimit")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok()),
        pricing: None,
        supported_reasoning_efforts: None,
        declared_release_at,
        // Only OpenRouter timestamps its listings; nothing else needs it.
        hosted_at: None,
    })
}

fn format_model_name(model_id: &str) -> String {
    model_id
        .split('-')
        .map(|part| match part {
            "gpt" => "GPT".to_string(),
            "oss" => "OSS".to_string(),
            "api" => "API".to_string(),
            "vl" => "VL".to_string(),
            part if part
                .chars()
                .next()
                .map(|ch| ch.is_ascii_digit())
                .unwrap_or(false) =>
            {
                part.to_ascii_uppercase()
            }
            part => {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn load_oauth_config(paths: &CodeDwellerPaths) -> CommandResult<OAuthConfigLoad> {
    ensure_oauth_config_cache(paths)?;
    let cached = paths.config.join(OAUTH_CONFIG_FILE);
    if let Ok(raw) = fs::read_to_string(&cached) {
        if let Ok(config) = parse_oauth_config(&raw, "data-root") {
            return Ok(config);
        }
    }
    parse_oauth_config(BUNDLED_OAUTH_PROVIDERS, "bundled")
}

/// First-run bootstrap seeder for config/oauth-providers.json. Seeds the
/// repo-bundled config (which carries the ChatGPT subscription provider) only
/// when the file is missing â€” never overwrites an existing file, even if it is
/// invalid (data-loss rule). Returns whether a new file was written.
pub(crate) fn ensure_oauth_providers_file(paths: &CodeDwellerPaths) -> CommandResult<bool> {
    let path = paths.config.join(OAUTH_CONFIG_FILE);
    if path.exists() {
        return Ok(false);
    }
    // Validate the bundled config before writing it.
    parse_oauth_config(BUNDLED_OAUTH_PROVIDERS, "bundled")?;
    fs::create_dir_all(&paths.config).map_err(|error| {
        CommandError::FrontierProviderFailed(format!("create oauth config dir: {error}"))
    })?;
    fs::write(&path, BUNDLED_OAUTH_PROVIDERS).map_err(|error| {
        CommandError::FrontierProviderFailed(format!("seed oauth-providers.json: {error}"))
    })?;
    Ok(true)
}

fn ensure_oauth_config_cache(paths: &CodeDwellerPaths) -> CommandResult<()> {
    fs::create_dir_all(&paths.config).map_err(|error| {
        CommandError::FrontierProviderFailed(format!("create oauth config cache dir: {error}"))
    })?;
    let cache_path = paths.config.join(OAUTH_CONFIG_FILE);
    if let Ok(raw) = fs::read_to_string(&cache_path) {
        if parse_oauth_config(&raw, "data-root").is_ok() {
            // CATALOG-VERSION-001: shared with the subscription loader — both
            // reconcile the same data-root file against the bundled catalog.
            if let Some(merged) = crate::subscription::merge_bundled_oauth_providers(&raw)
                .map_err(CommandError::FrontierProviderFailed)?
            {
                fs::write(&cache_path, merged).map_err(|error| {
                    CommandError::FrontierProviderFailed(format!(
                        "update oauth config cache providers: {error}"
                    ))
                })?;
            }
            return Ok(());
        }
    }
    parse_oauth_config(BUNDLED_OAUTH_PROVIDERS, "bundled")?;
    fs::write(&cache_path, BUNDLED_OAUTH_PROVIDERS).map_err(|error| {
        CommandError::FrontierProviderFailed(format!("write oauth config cache: {error}"))
    })
}

fn parse_oauth_config(raw: &str, source: &str) -> CommandResult<OAuthConfigLoad> {
    let parsed = serde_json::from_str::<OAuthProvidersFile>(raw).map_err(|error| {
        CommandError::FrontierProviderFailed(format!("parse oauth-providers.json: {error}"))
    })?;
    let chatgpt = parsed.providers.chatgpt.ok_or_else(|| {
        CommandError::FrontierProviderFailed(
            "oauth-providers.json missing chatgpt provider".to_string(),
        )
    })?;
    if chatgpt.available_models.is_empty() {
        return Err(CommandError::FrontierProviderFailed(
            "oauth-providers.json chatgpt provider has no available models".to_string(),
        ));
    }
    Ok(OAuthConfigLoad {
        chatgpt,
        xai: parsed.providers.xai,
        claude_subscription: parsed.providers.claude_subscription,
        source: source.to_string(),
    })
}

fn read_frontier_config(paths: &CodeDwellerPaths) -> PersistedFrontierConfig {
    let mut config = fs::read_to_string(paths.config.join(FRONTIER_CONFIG_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str::<PersistedFrontierConfig>(&raw).ok())
        .unwrap_or_default();
    // A cache written before a field existed deserializes that field as absent
    // and looks perfectly valid, so nothing ever refetches it. Fields derived
    // from the model id can be recomputed on read; ones that only the provider
    // can answer -- OpenRouter's `created`, which is what its list sorts by --
    // cannot, and the rows stay silently unsorted until something forces a
    // fetch. Dropping a cache older than the current shape is that force.
    if config.cache_version < FRONTIER_CACHE_VERSION {
        config.model_cache.clear();
        config.models_fetched_at.clear();
        config.cache_version = FRONTIER_CACHE_VERSION;
    }
    config
}

/// (input_per_million, output_per_million) USD pricing for a cached frontier
/// model, if the provider's model cache recorded verified pricing. Used by the
/// inference layer to accumulate `frontier_cost_usd`.
pub(crate) fn lookup_model_pricing(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    model_id: &str,
) -> Option<(f64, f64)> {
    let config = read_frontier_config(paths);
    let models = config.model_cache.get(provider_id)?;
    let model = models.iter().find(|m| m.id == model_id)?;
    let pricing = model.pricing.as_ref()?;
    Some((pricing.input_per_million, pricing.output_per_million))
}

/// The reasoning-effort levels a cached frontier model told OpenRouter it
/// accepts, if the model cache recorded a set. Used by the inference layer to
/// clamp `reasoning.effort` onto something the routed provider actually
/// honors instead of shipping a value it rejects with an opaque HTTP 400.
pub(crate) fn lookup_model_reasoning_efforts(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    model_id: &str,
) -> Option<Vec<String>> {
    let config = read_frontier_config(paths);
    let models = config.model_cache.get(provider_id)?;
    let model = models.iter().find(|m| m.id == model_id)?;
    model.supported_reasoning_efforts.clone()
}

pub(crate) fn lookup_model_max_output_tokens(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    model_id: &str,
) -> Option<u32> {
    let config = read_frontier_config(paths);
    let models = config.model_cache.get(provider_id)?;
    models
        .iter()
        .find(|model| model.id == model_id)
        .and_then(|model| model.max_output_tokens)
}

/// Frontier Cache and Token Accounting Spec v0.2, gap §5.5 — the full
/// per-million rate set including cached-input, which the config already
/// stores but the legacy two-number `lookup_model_pricing` above discards.
pub(crate) fn lookup_model_pricing_full(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    model_id: &str,
) -> Option<crate::frontier_usage::ProviderRateCard> {
    let config = read_frontier_config(paths);
    let models = config.model_cache.get(provider_id)?;
    let model = models.iter().find(|m| m.id == model_id)?;
    let pricing = model.pricing.as_ref()?;
    Some(crate::frontier_usage::ProviderRateCard {
        input_per_million: pricing.input_per_million,
        cached_input_per_million: pricing.cached_input_per_million,
        output_per_million: pricing.output_per_million,
        source: pricing.pricing_source.clone(),
        verified: pricing.pricing_verified,
    })
}

fn write_frontier_config(
    paths: &CodeDwellerPaths,
    config: &PersistedFrontierConfig,
) -> CommandResult<()> {
    write_json(
        &paths.config.join(FRONTIER_CONFIG_FILE),
        config,
        CommandError::FrontierProviderFailed,
    )
}

fn write_json<T, F>(path: &Path, value: &T, error_builder: F) -> CommandResult<()>
where
    T: Serialize + ?Sized,
    F: Fn(String) -> CommandError,
{
    fs::create_dir_all(path.parent().unwrap_or_else(|| Path::new(".")))
        .map_err(|error| error_builder(format!("create {}: {error}", path.display())))?;
    let body = serde_json::to_vec_pretty(value)
        .map_err(|error| error_builder(format!("serialize {}: {error}", path.display())))?;
    fs::write(path, body)
        .map_err(|error| error_builder(format!("write {}: {error}", path.display())))
}

fn now() -> String {
    Local::now().to_rfc3339()
}

#[cfg(test)]
mod capability_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn release_dates_come_from_the_lab_not_from_the_catalog_row() {
        // The catalog's own `created` is when OpenRouter began listing the
        // model, which is not when the lab shipped it. It is ignored.
        let model = normalize_openrouter_model(&json!({
            "id": "anthropic/claude-opus-5",
            "name": "Anthropic: Claude Opus 5",
            "created": 1_735_689_600i64,
            "context_length": 128_000,
        }))
        .expect("OpenRouter row should normalize");
        assert_eq!(
            model.declared_release_at,
            crate::model_releases::declared_release_date("claude-opus-5"),
        );

        // A model the table does not know stays undated rather than borrowing
        // the listing date.
        let unknown = normalize_openrouter_model(&json!({
            "id": "vendor/unknown-model",
            "name": "Vendor: Unknown",
            "created": 1_735_689_600i64,
        }))
        .expect("OpenRouter row should normalize");
        assert_eq!(unknown.declared_release_at, None);
    }

    #[test]
    fn anthropic_catalog_keeps_input_and_output_capabilities_distinct() {
        let model = normalize_anthropic_model(&json!({
            "id": "claude-test",
            "display_name": "Claude Test",
            "max_input_tokens": 1_000_000,
            "max_tokens": 128_000,
        }))
        .expect("Anthropic catalog row should normalize");

        assert_eq!(model.context_window, 1_000_000);
        assert_eq!(model.max_output_tokens, Some(128_000));
    }

    #[test]
    fn google_catalog_keeps_input_and_output_capabilities_distinct() {
        let model = normalize_google_model(&json!({
            "name": "models/gemini-test",
            "displayName": "Gemini Test",
            "supportedGenerationMethods": ["generateContent"],
            "inputTokenLimit": 1_048_576,
            "outputTokenLimit": 65_536,
        }))
        .expect("Google catalog row should normalize");

        assert_eq!(model.context_window, 1_048_576);
        assert_eq!(model.max_output_tokens, Some(65_536));
    }

    #[test]
    fn openrouter_catalog_normalizes_top_provider_completion_ceiling() {
        let model = normalize_openrouter_model(&json!({
            "id": "vendor/model-test",
            "name": "Model Test",
            "context_length": 262_144,
            "top_provider": { "max_completion_tokens": 32_768 },
            "pricing": { "prompt": "0.000001", "completion": "0.000002" }
        }))
        .expect("OpenRouter catalog row should normalize");

        assert_eq!(model.context_window, 262_144);
        assert_eq!(model.max_output_tokens, Some(32_768));
    }

    #[test]
    fn openai_api_catalog_does_not_invent_an_output_ceiling() {
        let model = normalize_openai_model(&json!({ "id": "gpt-5.6-sol" }))
            .expect("OpenAI catalog row should normalize");

        assert_eq!(model.context_window, 1_050_000);
        assert_eq!(model.max_output_tokens, Some(128_000));
    }
}
