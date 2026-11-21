use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    secure_keyring,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::Path, time::Duration};
use tauri::State;

const TAVILY_CONFIG_FILE: &str = "tavily-web-search.json";
const TAVILY_CREDENTIAL_TARGET: &str = "CodeDweller_Tavily_Web_Search";
const TAVILY_SEARCH_URL: &str = "https://api.tavily.com/search";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TavilyIntegrationState {
    id: &'static str,
    connected: bool,
    account: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TavilyConnectRequest {
    api_key: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedTavilyConfig {
    connected: bool,
    account: Option<String>,
    validation_error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TavilySearchResult {
    query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    answer: Option<String>,
    results: Vec<TavilySearchItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_time: Option<f64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TavilySearchItem {
    title: String,
    url: String,
    content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    raw_content: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TavilySearchResponse {
    query: Option<String>,
    answer: Option<String>,
    results: Option<Vec<TavilySearchResponseItem>>,
    response_time: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TavilySearchResponseItem {
    title: Option<String>,
    url: Option<String>,
    content: Option<String>,
    score: Option<f64>,
    raw_content: Option<String>,
}

#[tauri::command]
pub async fn tavily_get_state(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TavilyIntegrationState> {
    refresh_tavily_state(paths.inner()).await
}

#[tauri::command]
pub async fn tavily_connect(
    paths: State<'_, CodeDwellerPaths>,
    request: TavilyConnectRequest,
) -> CommandResult<TavilyIntegrationState> {
    let api_key = request.api_key.trim().to_string();
    if api_key.is_empty() {
        return Err(CommandError::ToolFailed("API key is required.".to_string()));
    }
    validate_tavily_api_key(&api_key).await?;
    secure_keyring::set(TAVILY_CREDENTIAL_TARGET, &api_key)
        .map_err(|error| CommandError::ToolFailed(format!("store Tavily API key: {error}")))?;
    write_tavily_config(
        paths.inner(),
        &PersistedTavilyConfig {
            connected: true,
            account: Some("API key active".to_string()),
            validation_error: None,
        },
    )?;
    get_tavily_state(paths.inner())
}

#[tauri::command]
pub fn tavily_disconnect(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TavilyIntegrationState> {
    secure_keyring::delete(TAVILY_CREDENTIAL_TARGET)
        .map_err(|error| CommandError::ToolFailed(format!("delete Tavily API key: {error}")))?;
    write_tavily_config(paths.inner(), &PersistedTavilyConfig::default())?;
    get_tavily_state(paths.inner())
}

pub async fn execute_tavily_search(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let api_key = get_tavily_api_key().map_err(|error| error.to_string())?;
    let Some(api_key) = api_key else {
        return Err(
            "Tavily web search is not connected. Add a Tavily API key in MCC Integrations > Web Search API."
                .to_string(),
        );
    };

    let query = required_string(args, "query")?;
    let max_results = optional_bounded_u64(args, "max_results", 1, 10).unwrap_or(5);
    let search_depth = optional_enum(args, "search_depth", &["basic", "advanced"])
        .unwrap_or("basic")
        .to_string();
    let include_answer = args
        .get("include_answer")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_raw_content = args
        .get("include_raw_content")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let client = Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("CodeDweller/0.1")
        .build()
        .map_err(|error| format!("build Tavily client: {error}"))?;
    let response = client
        .post(TAVILY_SEARCH_URL)
        .bearer_auth(&api_key)
        .json(&json!({
            "query": query,
            "max_results": max_results,
            "search_depth": search_depth,
            "include_answer": include_answer,
            "include_raw_content": include_raw_content,
        }))
        .send()
        .await
        .map_err(|error| format!("send Tavily search request: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "Tavily search failed: {}",
            read_tavily_error(response).await
        ));
    }
    let body = response
        .json::<TavilySearchResponse>()
        .await
        .map_err(|error| format!("parse Tavily search response: {error}"))?;
    serde_json::to_value(TavilySearchResult {
        query: body.query.unwrap_or_else(|| query.to_string()),
        answer: body.answer.filter(|value| !value.trim().is_empty()),
        results: body
            .results
            .unwrap_or_default()
            .into_iter()
            .map(|item| TavilySearchItem {
                title: item.title.unwrap_or_default(),
                url: item.url.unwrap_or_default(),
                content: item.content.unwrap_or_default(),
                score: item.score,
                raw_content: item.raw_content.filter(|value| !value.trim().is_empty()),
            })
            .collect(),
        response_time: body.response_time,
    })
    .map_err(|error| format!("serialize Tavily result: {error}"))
}

fn get_tavily_state(paths: &CodeDwellerPaths) -> CommandResult<TavilyIntegrationState> {
    let config = read_tavily_config(paths);
    Ok(TavilyIntegrationState {
        id: "tavily",
        connected: config.connected,
        account: if config.connected {
            Some(
                config
                    .account
                    .unwrap_or_else(|| "API key active".to_string()),
            )
        } else {
            None
        },
        error: config.validation_error,
    })
}

async fn refresh_tavily_state(paths: &CodeDwellerPaths) -> CommandResult<TavilyIntegrationState> {
    let config = read_tavily_config(paths);
    let key = match get_tavily_api_key() {
        Ok(key) => key,
        Err(error) => {
            write_tavily_config(
                paths,
                &PersistedTavilyConfig {
                    connected: config.connected,
                    account: config.account,
                    validation_error: Some(error.to_string()),
                },
            )?;
            return get_tavily_state(paths);
        }
    };
    let Some(key) = key else {
        write_tavily_config(paths, &PersistedTavilyConfig::default())?;
        return get_tavily_state(paths);
    };

    match validate_tavily_api_key(&key).await {
        Ok(()) => write_tavily_config(
            paths,
            &PersistedTavilyConfig {
                connected: true,
                account: Some("API key active".to_string()),
                validation_error: None,
            },
        )?,
        Err(CommandError::ToolFailed(message)) => write_tavily_config(
            paths,
            &PersistedTavilyConfig {
                connected: true,
                account: Some(
                    config
                        .account
                        .unwrap_or_else(|| "API key active".to_string()),
                ),
                validation_error: Some(message),
            },
        )?,
        Err(other) => {
            return Err(other);
        }
    }
    get_tavily_state(paths)
}

pub(crate) fn tavily_search_available() -> bool {
    matches!(get_tavily_api_key(), Ok(Some(key)) if !key.trim().is_empty())
}

fn get_tavily_api_key() -> Result<Option<String>, String> {
    secure_keyring::get(TAVILY_CREDENTIAL_TARGET)
}

fn read_tavily_config(paths: &CodeDwellerPaths) -> PersistedTavilyConfig {
    fs::read_to_string(paths.config.join(TAVILY_CONFIG_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str::<PersistedTavilyConfig>(&raw).ok())
        .unwrap_or_default()
}

fn write_tavily_config(
    paths: &CodeDwellerPaths,
    config: &PersistedTavilyConfig,
) -> CommandResult<()> {
    let path = paths.config.join(TAVILY_CONFIG_FILE);
    fs::create_dir_all(path.parent().unwrap_or_else(|| Path::new(".")))
        .map_err(|error| CommandError::ToolFailed(format!("create Tavily config dir: {error}")))?;
    let body = serde_json::to_vec_pretty(config)
        .map_err(|error| CommandError::ToolFailed(format!("serialize Tavily config: {error}")))?;
    fs::write(&path, body)
        .map_err(|error| CommandError::ToolFailed(format!("write {}: {error}", path.display())))
}

async fn validate_tavily_api_key(api_key: &str) -> CommandResult<()> {
    let client = Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("CodeDweller/0.1")
        .build()
        .map_err(|error| CommandError::ToolFailed(format!("build Tavily client: {error}")))?;
    let response = client
        .post(TAVILY_SEARCH_URL)
        .bearer_auth(api_key)
        .json(&json!({
            "query": "Code Dweller Tavily connection test",
            "max_results": 1,
            "include_answer": false,
            "include_raw_content": false,
        }))
        .send()
        .await
        .map_err(|error| {
            CommandError::ToolFailed(format!("send Tavily validation request: {error}"))
        })?;
    if !response.status().is_success() {
        return Err(CommandError::ToolFailed(format!(
            "Tavily validation failed: {}",
            read_tavily_error(response).await
        )));
    }
    Ok(())
}

async fn read_tavily_error(response: reqwest::Response) -> String {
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

fn required_string<'a>(args: &'a BTreeMap<String, Value>, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("'{key}' is required."))
}

fn optional_bounded_u64(
    args: &BTreeMap<String, Value>,
    key: &str,
    min: u64,
    max: u64,
) -> Option<u64> {
    let value = args.get(key)?.as_u64()?;
    Some(value.clamp(min, max))
}

fn optional_enum<'a>(
    args: &'a BTreeMap<String, Value>,
    key: &str,
    allowed: &[&'a str],
) -> Option<&'a str> {
    let value = args.get(key)?.as_str()?;
    allowed
        .iter()
        .copied()
        .find(|candidate| *candidate == value)
}
