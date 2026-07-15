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

const CARD_ORDER: [FrontierProviderId; 6] = [
    FrontierProviderId::Openai,
    FrontierProviderId::Chatgpt,
    FrontierProviderId::Xai,
    FrontierProviderId::Anthropic,
    FrontierProviderId::Google,
    FrontierProviderId::Openrouter,
];

#[derive(Debug, Clone, Copy, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FrontierProviderId {
    Openai,
    Chatgpt,
    Xai,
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
            Self::Anthropic => "Claude models through an Anthropic API key.",
            Self::Google => "Gemini models through a Google AI Studio API key.",
            Self::Openrouter => "Hosted frontier router with unified model access.",
        }
    }

    fn kind(self) -> FrontierProviderKind {
        match self {
            Self::Chatgpt | Self::Xai => FrontierProviderKind::Subscription,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pricing: Option<FrontierPrice>,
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
    #[serde(default)]
    connected: BTreeMap<String, PersistedConnection>,
    #[serde(default)]
    model_cache: BTreeMap<String, Vec<FrontierModel>>,
    #[serde(default)]
    validation_errors: BTreeMap<String, Option<String>>,
    #[serde(default)]
    feature_flags: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, Deserialize)]
struct OAuthProvidersFile {
    providers: OAuthProviderMap,
}

#[derive(Debug, Clone, Deserialize)]
struct OAuthProviderMap {
    chatgpt: Option<ChatGptProviderConfig>,
    xai: Option<ChatGptProviderConfig>,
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
}

#[derive(Debug, Clone)]
struct OAuthConfigLoad {
    chatgpt: ChatGptProviderConfig,
    xai: Option<ChatGptProviderConfig>,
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
    config.validation_errors.insert(key, None);
    write_frontier_config(&paths, &config)?;
    provider_card(&paths, &config, provider)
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
                pricing: None,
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
        });
    }

    let connected = keyring_has_provider_key(provider)?;
    let models = if connected {
        config.model_cache.get(key).cloned().unwrap_or_default()
    } else {
        Vec::new()
    };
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
        FrontierProviderId::Chatgpt | FrontierProviderId::Xai => Vec::new(),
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
    let prompt_cache_read = pricing
        .get("prompt_cache_read")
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
        pricing,
    })
}

fn normalize_openai_model(raw: &Value) -> Option<FrontierModel> {
    let id = raw.get("id").and_then(Value::as_str)?.to_string();
    Some(FrontierModel {
        name: format_model_name(&id),
        id,
        provider: FrontierProviderId::Openai,
        context_window: 128_000,
        pricing: None,
    })
}

fn normalize_anthropic_model(raw: &Value) -> Option<FrontierModel> {
    let id = raw.get("id").and_then(Value::as_str)?.to_string();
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
        pricing: None,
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
        pricing: None,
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
        source: source.to_string(),
    })
}

fn read_frontier_config(paths: &CodeDwellerPaths) -> PersistedFrontierConfig {
    fs::read_to_string(paths.config.join(FRONTIER_CONFIG_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str::<PersistedFrontierConfig>(&raw).ok())
        .unwrap_or_default()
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
