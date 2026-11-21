use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    secure_keyring,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, fs, path::Path, time::Duration};
use tauri::State;

const BRAVE_CONFIG_FILE: &str = "brave-web-search.json";
const BRAVE_CREDENTIAL_TARGET: &str = "CodeDweller_Brave_Web_Search";
const BRAVE_SEARCH_URL: &str = "https://api.search.brave.com/res/v1/web/search";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BraveIntegrationState {
    id: &'static str,
    connected: bool,
    account: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BraveConnectRequest {
    api_key: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedBraveConfig {
    connected: bool,
    account: Option<String>,
    validation_error: Option<String>,
}

#[tauri::command]
pub async fn brave_get_state(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<BraveIntegrationState> {
    refresh_brave_state(paths.inner()).await
}

#[tauri::command]
pub async fn brave_connect(
    paths: State<'_, CodeDwellerPaths>,
    request: BraveConnectRequest,
) -> CommandResult<BraveIntegrationState> {
    let api_key = request.api_key.trim().to_string();
    if api_key.is_empty() {
        return Err(CommandError::ToolFailed("API key is required.".to_string()));
    }
    validate_brave_api_key(&api_key).await?;
    secure_keyring::set(BRAVE_CREDENTIAL_TARGET, &api_key)
        .map_err(|error| CommandError::ToolFailed(format!("store Brave API key: {error}")))?;
    write_brave_config(
        paths.inner(),
        &PersistedBraveConfig {
            connected: true,
            account: Some("API key active".to_string()),
            validation_error: None,
        },
    )?;
    get_brave_state(paths.inner())
}

#[tauri::command]
pub fn brave_disconnect(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<BraveIntegrationState> {
    secure_keyring::delete(BRAVE_CREDENTIAL_TARGET)
        .map_err(|error| CommandError::ToolFailed(format!("delete Brave API key: {error}")))?;
    write_brave_config(paths.inner(), &PersistedBraveConfig::default())?;
    get_brave_state(paths.inner())
}

pub async fn execute_brave_search(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let api_key = get_brave_api_key().map_err(|error| error.to_string())?;
    let Some(api_key) = api_key else {
        return Err(
            "Brave Search API is not connected. Add a Brave API key in MCC Integrations > Brave API."
                .to_string(),
        );
    };
    let query = required_string(args, "query")?;
    let count = optional_bounded_u64(args, "count", 1, 20)
        .unwrap_or(10)
        .to_string();

    let client = Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("CodeDweller/0.1")
        .build()
        .map_err(|error| format!("build Brave client: {error}"))?;
    let response = client
        .get(BRAVE_SEARCH_URL)
        .header("Accept", "application/json")
        .header("X-Subscription-Token", api_key)
        .query(&[("q", query), ("count", count.as_str())])
        .send()
        .await
        .map_err(|error| format!("send Brave search request: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "Brave search failed: {}",
            read_search_error(response).await
        ));
    }
    response
        .json::<Value>()
        .await
        .map_err(|error| format!("parse Brave search response: {error}"))
}

fn get_brave_state(paths: &CodeDwellerPaths) -> CommandResult<BraveIntegrationState> {
    let config = read_brave_config(paths);
    Ok(BraveIntegrationState {
        id: "brave",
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

async fn refresh_brave_state(paths: &CodeDwellerPaths) -> CommandResult<BraveIntegrationState> {
    let config = read_brave_config(paths);
    let key = match get_brave_api_key() {
        Ok(key) => key,
        Err(error) => {
            write_brave_config(
                paths,
                &PersistedBraveConfig {
                    connected: config.connected,
                    account: config.account,
                    validation_error: Some(error.to_string()),
                },
            )?;
            return get_brave_state(paths);
        }
    };
    let Some(key) = key else {
        write_brave_config(paths, &PersistedBraveConfig::default())?;
        return get_brave_state(paths);
    };

    match validate_brave_api_key(&key).await {
        Ok(()) => write_brave_config(
            paths,
            &PersistedBraveConfig {
                connected: true,
                account: Some("API key active".to_string()),
                validation_error: None,
            },
        )?,
        Err(CommandError::ToolFailed(message)) => write_brave_config(
            paths,
            &PersistedBraveConfig {
                connected: true,
                account: Some(
                    config
                        .account
                        .unwrap_or_else(|| "API key active".to_string()),
                ),
                validation_error: Some(message),
            },
        )?,
        Err(other) => return Err(other),
    }
    get_brave_state(paths)
}

pub(crate) fn brave_search_available() -> bool {
    matches!(get_brave_api_key(), Ok(Some(key)) if !key.trim().is_empty())
}

fn get_brave_api_key() -> Result<Option<String>, String> {
    secure_keyring::get(BRAVE_CREDENTIAL_TARGET)
}

fn read_brave_config(paths: &CodeDwellerPaths) -> PersistedBraveConfig {
    fs::read_to_string(paths.config.join(BRAVE_CONFIG_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str::<PersistedBraveConfig>(&raw).ok())
        .unwrap_or_default()
}

fn write_brave_config(
    paths: &CodeDwellerPaths,
    config: &PersistedBraveConfig,
) -> CommandResult<()> {
    let path = paths.config.join(BRAVE_CONFIG_FILE);
    fs::create_dir_all(path.parent().unwrap_or_else(|| Path::new(".")))
        .map_err(|error| CommandError::ToolFailed(format!("create Brave config dir: {error}")))?;
    let body = serde_json::to_vec_pretty(config)
        .map_err(|error| CommandError::ToolFailed(format!("serialize Brave config: {error}")))?;
    fs::write(&path, body)
        .map_err(|error| CommandError::ToolFailed(format!("write {}: {error}", path.display())))
}

async fn validate_brave_api_key(api_key: &str) -> CommandResult<()> {
    let client = Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("CodeDweller/0.1")
        .build()
        .map_err(|error| CommandError::ToolFailed(format!("build Brave client: {error}")))?;
    let response = client
        .get(BRAVE_SEARCH_URL)
        .header("Accept", "application/json")
        .header("X-Subscription-Token", api_key)
        .query(&[("q", "Code Dweller Brave connection test"), ("count", "1")])
        .send()
        .await
        .map_err(|error| {
            CommandError::ToolFailed(format!("send Brave validation request: {error}"))
        })?;
    if !response.status().is_success() {
        return Err(CommandError::ToolFailed(format!(
            "Brave validation failed: {}",
            read_search_error(response).await
        )));
    }
    Ok(())
}

async fn read_search_error(response: reqwest::Response) -> String {
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if text.trim().is_empty() {
        return format!("HTTP {status}");
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
        if let Some(message) = parsed
            .get("error")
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
