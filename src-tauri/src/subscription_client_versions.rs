//! Discover upstream CLI compatibility versions from their published stable
//! npm packages. Only model-catalog validation can promote a candidate to the
//! version used in requests. Never send OAuth credentials to the registry.
use super::CodeDwellerPaths;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, sync::OnceLock, time::{Duration, SystemTime, UNIX_EPOCH}};
use tokio::sync::Mutex;

pub(super) const CODEX_FALLBACK: &str = "0.155.1";
pub(super) const CLAUDE_FALLBACK: &str = "2.1.75";
const CHECK_INTERVAL_MS: u64 = 60 * 60 * 1000;
const STATE_FILE: &str = "subscription-client-versions.json";
static VERSION_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Default, Serialize, Deserialize, Clone)]
struct ProviderVersion {
    #[serde(default)]
    verified: Option<String>,
    #[serde(default)]
    candidate: Option<String>,
    #[serde(default)]
    rejected: Option<String>,
    #[serde(default)]
    checked_at_ms: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Versions {
    #[serde(default)]
    providers: BTreeMap<String, ProviderVersion>,
}

fn file(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.config.join(STATE_FILE)
}

fn load(paths: &CodeDwellerPaths) -> Versions {
    fs::read(file(paths)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save(paths: &CodeDwellerPaths, state: &Versions) {
    if fs::create_dir_all(&paths.config).is_err() { return; }
    let Ok(bytes) = serde_json::to_vec_pretty(state) else { return };
    let tmp = file(paths).with_extension("json.tmp");
    if fs::write(&tmp, bytes).is_ok() {
        if fs::rename(&tmp, file(paths)).is_err() {
            // Windows rename does not always replace existing destinations.
            // Best-effort fallback; failure only costs one rediscovery.
            let _ = fs::copy(&tmp, file(paths));
            let _ = fs::remove_file(&tmp);
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

fn registry_url(provider: &str) -> Option<&'static str> {
    match provider {
        "chatgpt" => Some("https://registry.npmjs.org/@openai%2fcodex/latest"),
        "claude-subscription" => Some("https://registry.npmjs.org/@anthropic-ai%2fclaude-code/latest"),
        _ => None,
    }
}

fn fallback(provider: &str) -> &'static str {
    if provider == "claude-subscription" { CLAUDE_FALLBACK } else { CODEX_FALLBACK }
}

fn valid_version(s: &str) -> bool {
    let parts: Vec<_> = s.split('.').collect();
    parts.len() == 3 && parts.iter().all(|part| {
        !part.is_empty() && part.len() <= 6 && part.bytes().all(|b| b.is_ascii_digit())
    })
}

pub(super) fn compatible_version(paths: &CodeDwellerPaths, provider: &str) -> String {
    load(paths).providers.get(provider)
        .and_then(|v| v.verified.as_deref())
        .filter(|v| valid_version(v))
        .unwrap_or_else(|| fallback(provider))
        .to_string()
}

pub(super) fn candidate_rejected(paths: &CodeDwellerPaths, provider: &str, candidate: &str) -> bool {
    load(paths).providers.get(provider).and_then(|row| row.rejected.as_deref()) == Some(candidate)
}

pub(super) async fn reject_candidate(paths: &CodeDwellerPaths, provider: &str, version: &str) {
    let _guard = VERSION_LOCK.get_or_init(|| Mutex::new(())).lock().await;
    let mut versions = load(paths);
    versions.providers.entry(provider.to_string()).or_default().rejected = Some(version.to_string());
    save(paths, &versions);
}

/// Checks at most once per hour (including failed checks), across restarts.
/// The candidate is not trusted until a live authenticated catalog validates.
pub(super) async fn discover_candidate(
    client: &Client, paths: &CodeDwellerPaths, provider: &str,
) -> Option<String> {
    let url = registry_url(provider)?;
    let _guard = VERSION_LOCK.get_or_init(|| Mutex::new(())).lock().await;
    let mut versions = load(paths);
    let row = versions.providers.entry(provider.to_string()).or_default();
    let now = now_ms();
    if row.checked_at_ms > 0 && now.saturating_sub(row.checked_at_ms) < CHECK_INTERVAL_MS {
        return row.candidate.clone().filter(|version| valid_version(version));
    }
    row.checked_at_ms = now;
    let discovered = match client.get(url).timeout(Duration::from_secs(5)).send().await {
        Ok(response) if response.status().is_success() => response.json::<serde_json::Value>().await.ok()
            .and_then(|value| value.get("version").and_then(|value| value.as_str()).map(str::to_owned))
            .filter(|version| valid_version(version)),
        _ => None,
    };
    // Preserve the last verified version, and do not silently replace a valid
    // candidate with something malformed from an upstream release feed.
    if let Some(version) = discovered { row.candidate = Some(version); }
    let candidate = row.candidate.clone();
    save(paths, &versions);
    candidate.filter(|version| valid_version(version))
}

pub(super) async fn record_verified(
    paths: &CodeDwellerPaths, provider: &str, version: &str,
) {
    if !valid_version(version) || registry_url(provider).is_none() { return; }
    let _guard = VERSION_LOCK.get_or_init(|| Mutex::new(())).lock().await;
    let mut versions = load(paths);
    let row = versions.providers.entry(provider.to_string()).or_default();
    row.verified = Some(version.to_string());
    row.rejected = None;
    save(paths, &versions);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_version_must_be_a_numeric_stable_release() {
        assert!(valid_version("0.164.0"));
        assert!(valid_version("2.1.310"));
        for invalid in ["", "latest", "1.2", "1.2.3-alpha.1", "1.2.3\r\nx-trace:evil", "18446744073709551616.0.1"] {
            assert!(!valid_version(invalid));
        }
    }

    #[test]
    fn registry_sources_are_explicit_and_provider_scoped() {
        assert!(registry_url("chatgpt").unwrap().contains("openai"));
        assert!(registry_url("claude-subscription").unwrap().contains("anthropic"));
        assert_eq!(registry_url("xai"), None);
    }
}
