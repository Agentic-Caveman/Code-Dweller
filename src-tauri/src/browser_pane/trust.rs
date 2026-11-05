//! The browser's trust boundary and its address bar.
//!
//! Written for the `add_child` spike and kept when that was removed: these
//! rules were the part of it that was right, and they never depended on how the
//! browser was hosted.
//!
//! One boundary decides what a page in this app may become. Anything outside
//! http/https is refused; `*.localhost` is refused ahead of the loopback
//! allowance, because Windows serves Tauri's custom protocols from there and a
//! suffix test would hand a remote page a local origin; and Code Dweller's own
//! frontend origin is denied outright.

use tauri::{AppHandle, Url};

/// Hosts that are loopback for *network* purposes. Matched exactly — never by
/// suffix. On Windows, Tauri serves custom protocols from `<scheme>.localhost`
/// (`artifactpreview.localhost`, `tauri.localhost`), so a suffix test would
/// hand a remote page a local origin.
fn is_loopback_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]")
}

/// Scheme/host half of the trust boundary — everything decidable without an
/// app handle. Split out so it is directly unit-testable.
pub(crate) fn url_shape_allowed(url: &Url) -> bool {
    // The idle page. An opaque origin with no content, so it grants nothing;
    // allowed because the surface has to render something before its first
    // navigation and WebView2 paints raw `about:blank` white.
    if url.as_str() == "about:blank" {
        return true;
    }

    // Everything outside http/https — tauri:, file:, asset:,
    // artifactpreview:, javascript:, and any future custom protocol — is
    // refused outright.
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }

    let Some(host) = url.host_str() else {
        return false;
    };

    // `*.localhost` is Tauri's custom-protocol namespace on Windows
    // (artifactpreview.localhost, tauri.localhost). Rejected before the
    // loopback allowance, which matches bare hosts only — a suffix test here
    // would hand a remote page a local origin.
    if host.ends_with(".localhost") {
        return false;
    }

    // Ordinary web, plus bare loopback so local dev servers
    // (http://localhost:8080/solar_system.html) load as normal web content.
    is_loopback_host(host) || !host.is_empty()
}

/// The single trust boundary. Returns false for anything that could place the
/// document in Code Dweller's local execution context.
pub fn navigation_allowed(app: &AppHandle, url: &Url) -> bool {
    if !url_shape_allowed(url) {
        return false;
    }

    // Deny Code Dweller's own app origin. Derived at runtime rather than
    // hardcoding the dev port, so it stays correct if devUrl changes. In a dev
    // build this is devUrl (http://localhost:1420); in release the main window
    // sits on the tauri:// origin, which the scheme check already refuses.
    if let Some(base) = app_origin(app) {
        if base.make_relative(url).is_some() {
            return false;
        }
    }

    true
}

/// Code Dweller's own frontend origin, read from CONFIG rather than from the
/// live main-window URL.
///
/// Reading `main.url()` fails open: while the frontend is still loading, or if
/// the dev server is down, it returns `about:blank` and the deny below silently
/// stops denying. Config is static and correct from the first navigation.
fn app_origin(app: &AppHandle) -> Option<Url> {
    let config = app.config();
    if let Some(dev_url) = config.build.dev_url.as_ref() {
        return Some(dev_url.clone());
    }
    match config.build.frontend_dist.as_ref() {
        Some(tauri::utils::config::FrontendDist::Url(url)) => Some(url.clone()),
        // A bundled frontend is served from the tauri:// custom protocol, which
        // the scheme check already refuses outright.
        _ => None,
    }
}
/// Turn address-bar text into a URL.
///
/// Typing `hello` should search, not resolve `https://hello/` and fail with
/// ERR_NAME_NOT_RESOLVED. Only input that already looks like a web address is
/// treated as one; everything else becomes a query.
pub(crate) fn resolve_address(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty address".to_string());
    }

    // An explicit scheme wins, but only when it is really a scheme. Note
    // `localhost:8080/x.html` parses as scheme "localhost" with path
    // "8080/x.html", so require the `://` marker for anything non-web.
    if let Ok(parsed) = trimmed.parse::<Url>() {
        let web = matches!(parsed.scheme(), "http" | "https");
        if web || trimmed == "about:blank" {
            return Ok(parsed);
        }
        // A deliberate file:// or tauri:// is passed straight through so the
        // trust boundary refuses it out loud, rather than being quietly
        // turned into a web search.
        if trimmed.contains("://") {
            return Ok(parsed);
        }
    }

    // A bare host needs a dot (example.com) or an explicit port
    // (localhost:8080) before it is worth resolving. No spaces either.
    let host_part = trimmed.split(['/', '?', '#']).next().unwrap_or(trimmed);
    let looks_like_host = !trimmed.contains(char::is_whitespace)
        && (host_part.contains('.') || host_part.contains(':'));
    if looks_like_host {
        if let Ok(parsed) = format!("https://{trimmed}").parse::<Url>() {
            return Ok(parsed);
        }
    }

    let encoded = percent_encoding::utf8_percent_encode(
        trimmed,
        percent_encoding::NON_ALPHANUMERIC,
    )
    .to_string();
    format!("https://www.google.com/search?q={encoded}")
        .parse::<Url>()
        .map_err(|error| error.to_string())
}
#[cfg(test)]
mod tests {
    use super::*;

    fn shape(raw: &str) -> bool {
        url_shape_allowed(&raw.parse::<Url>().expect("parse"))
    }

    #[test]
    fn rejects_non_web_schemes() {
        assert!(!shape("file:///E:/project/report.html"));
        assert!(!shape("tauri://localhost/index.html"));
        assert!(!shape("asset://localhost/x.png"));
        assert!(!shape("artifactpreview://localhost/?path=x"));
    }

    #[test]
    fn rejects_tauri_custom_protocol_namespace() {
        // Windows serves custom protocols from `<scheme>.localhost`; these
        // resolve to a LOCAL execution context and must never load here.
        assert!(!shape("http://artifactpreview.localhost/?path=x"));
        assert!(!shape("https://tauri.localhost/index.html"));
        assert!(!shape("http://anything.localhost/"));
    }

    #[test]
    fn allows_bare_loopback_dev_servers() {
        // The "I built this, click here to see it" workflow.
        assert!(shape("http://localhost:8080/solar_system.html"));
        assert!(shape("http://127.0.0.1:3000/"));
        assert!(shape("http://[::1]:5173/"));
    }

    #[test]
    fn allows_ordinary_web() {
        assert!(shape("https://example.com/docs"));
        assert!(shape("http://neverssl.com/"));
    }

    #[test]
    fn bare_words_become_searches_not_hostnames() {
        // Typing "hello" used to resolve https://hello/ and fail DNS.
        let searched = resolve_address("hello").expect("resolve");
        assert_eq!(searched.host_str(), Some("www.google.com"));
        assert_eq!(searched.path(), "/search");
        let phrase = resolve_address("how tall is everest").expect("resolve");
        assert_eq!(phrase.host_str(), Some("www.google.com"));
    }

    #[test]
    fn real_addresses_stay_addresses() {
        assert_eq!(
            resolve_address("example.com").expect("resolve").host_str(),
            Some("example.com")
        );
        assert_eq!(
            resolve_address("https://google.com/").expect("resolve").host_str(),
            Some("google.com")
        );
        assert_eq!(
            resolve_address("localhost:8080/solar_system.html")
                .expect("resolve")
                .port(),
            Some(8080)
        );
    }

    #[test]
    fn about_blank_is_the_only_permitted_non_web_url() {
        assert!(shape("about:blank"));
        assert!(!shape("about:config"));
    }

    #[test]
    fn loopback_matching_is_exact_not_suffix() {
        assert!(is_loopback_host("localhost"));
        assert!(!is_loopback_host("evil-localhost"));
        assert!(!is_loopback_host("artifactpreview.localhost"));
    }
}
