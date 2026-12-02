//! User-owned Hugging Face credentials. No token is returned to the renderer,
//! stored in preferences, or attached to arbitrary model/CDN URLs.
use crate::{
    commands::{CommandError, CommandResult},
    secure_keyring,
};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::Serialize;
use serde_json::Value;
use std::time::Duration;

const TARGET: &str = "CodeDweller_HuggingFace_Repository";
const HUB: &str = "https://huggingface.co";
static ACCOUNT_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn error(message: impl Into<String>) -> CommandError {
    CommandError::ModelControlFailed(message.into())
}

async fn token() -> CommandResult<Option<String>> {
    tokio::task::spawn_blocking(|| secure_keyring::get(TARGET))
        .await
        .map_err(|_| error("Hugging Face credential worker unavailable"))?
        .map_err(|_| error("Could not read Hugging Face credential from secure keyring"))
}

fn token_shape(value: &str) -> bool {
    value.starts_with("hf_")
        && value.len() > 3
        && value.len() <= 4096
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn hub_url(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("huggingface.co")
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
}

fn control_client() -> CommandResult<Client> {
    Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("CodeDweller/1.0")
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| error("Could not initialize Hugging Face connection"))
}

fn denied(status: StatusCode) -> bool {
    matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
}

async fn identity(value: &str) -> CommandResult<String> {
    let response = control_client()?
        .get(format!("{HUB}/api/whoami-v2"))
        .bearer_auth(value)
        .send()
        .await
        .map_err(|_| error("Could not reach Hugging Face"))?;
    if !response.status().is_success() {
        return Err(error(format!(
            "Hugging Face account validation failed (HTTP {}). Check the token.",
            response.status()
        )));
    }
    let body: Value = response
        .json()
        .await
        .map_err(|_| error("Invalid Hugging Face account response"))?;
    body.get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| error("Hugging Face did not return an account username"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountState {
    connected: bool,
    stored: bool,
    username: Option<String>,
    error: Option<String>,
}

#[tauri::command]
pub async fn huggingface_get_state() -> CommandResult<AccountState> {
    let _guard = ACCOUNT_GATE.lock().await;
    let Some(value) = token().await? else {
        return Ok(AccountState {
            connected: false,
            stored: false,
            username: None,
            error: None,
        });
    };
    match identity(&value).await {
        Ok(username) => Ok(AccountState { connected: true, stored: true, username: Some(username), error: None }),
        Err(_) => Ok(AccountState { connected: false, stored: true, username: None, error: Some("Could not validate saved Hugging Face token. Check the connection or replace the token.".into()) }),
    }
}

#[tauri::command]
pub async fn huggingface_connect(access_token: String) -> CommandResult<AccountState> {
    let _guard = ACCOUNT_GATE.lock().await;
    let value = access_token.trim().to_owned();
    if !token_shape(&value) {
        return Err(error("Enter a valid Hugging Face access token (hf_...)."));
    }
    let username = identity(&value).await?;
    tokio::task::spawn_blocking(move || secure_keyring::set(TARGET, &value))
        .await
        .map_err(|_| error("Hugging Face credential worker unavailable"))?
        .map_err(|_| error("Could not store Hugging Face credential in secure keyring"))?;
    Ok(AccountState {
        connected: true,
        stored: true,
        username: Some(username),
        error: None,
    })
}

#[tauri::command]
pub async fn huggingface_disconnect() -> CommandResult<AccountState> {
    let _guard = ACCOUNT_GATE.lock().await;
    tokio::task::spawn_blocking(|| secure_keyring::delete(TARGET))
        .await
        .map_err(|_| error("Hugging Face credential worker unavailable"))?
        .map_err(|_| error("Could not remove Hugging Face credential from secure keyring"))?;
    Ok(AccountState {
        connected: false,
        stored: false,
        username: None,
        error: None,
    })
}

/// Documented HfApi.auth_check read permission endpoint; a successful public
/// probe never reads a credential. Only HF itself can confirm access.
#[tauri::command]
pub async fn huggingface_repo_access(hf_repo: String) -> CommandResult<&'static str> {
    let repo = crate::model_control::safe_hf_repo(&hf_repo)?;
    let client = control_client()?;
    let url = format!("{HUB}/api/models/{repo}/auth-check");
    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|_| error("Could not check repository access"))?;
    if response.status().is_success() {
        return Ok("public");
    }
    if !denied(response.status()) {
        return Err(error(format!(
            "Repository access check: HTTP {}",
            response.status()
        )));
    }
    let Some(value) = token().await? else {
        return Ok("connect_required");
    };
    let response = client
        .get(&url)
        .bearer_auth(value)
        .send()
        .await
        .map_err(|_| error("Could not check authenticated repository access"))?;
    if response.status().is_success() {
        return Ok("authorized");
    }
    if denied(response.status()) {
        return Ok("approval_required");
    }
    Err(error(format!(
        "Repository access check: HTTP {}",
        response.status()
    )))
}

/// Public requests remain anonymous, even when a user has connected. A
/// replayable GET/HEAD that the Hub denied can retry with the saved token.
/// Reqwest strips Authorization on cross-origin redirects; callers use an
/// HTTPS-only client. Never use a default Authorization header on a client.
pub(crate) async fn send(request: RequestBuilder) -> CommandResult<Response> {
    let retry = request
        .try_clone()
        .ok_or_else(|| error("Hugging Face request cannot be replayed"))?;
    let probe = retry
        .try_clone()
        .ok_or_else(|| error("Invalid Hugging Face request"))?
        .build()
        .map_err(|_| error("Invalid Hugging Face request"))?;
    if !hub_url(probe.url())
        || !matches!(
            *probe.method(),
            reqwest::Method::GET | reqwest::Method::HEAD
        )
    {
        return Err(error(
            "Hugging Face credentials are restricted to Hub read requests",
        ));
    }
    let response = request
        .send()
        .await
        .map_err(|_| error("Hugging Face network request failed"))?;
    if !denied(response.status()) {
        return Ok(response);
    }
    // Do not retry an arbitrary CDN's 403 with a Hub token.
    if !hub_url(response.url()) {
        return Ok(response);
    }
    let Some(value) = token().await? else {
        return Ok(response);
    };
    retry
        .bearer_auth(value)
        .send()
        .await
        .map_err(|_| error("Authenticated Hugging Face request failed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credentials_are_restricted_to_exact_https_hub_origin() {
        for u in [
            "https://huggingface.co/api/whoami-v2",
            "https://huggingface.co:443/org/repo",
        ] {
            assert!(hub_url(&u.parse().unwrap()));
        }
        for u in [
            "http://huggingface.co/",
            "https://huggingface.co.evil.test/",
            "https://evil.test/",
            "https://huggingface.co:444/",
            "https://user@huggingface.co/",
        ] {
            assert!(!hub_url(&u.parse().unwrap()), "{u}");
        }
    }
    #[test]
    fn token_format_and_retry_statuses() {
        assert!(token_shape("hf_example123"));
        for value in ["", "hf_", "Bearer hf_example", "hf_x\r\nsecret", "hf_x x"] {
            assert!(!token_shape(value));
        }
        assert!(denied(StatusCode::UNAUTHORIZED));
        assert!(denied(StatusCode::FORBIDDEN));
        assert!(!denied(StatusCode::OK));
        assert!(!denied(StatusCode::TOO_MANY_REQUESTS));
    }
}
