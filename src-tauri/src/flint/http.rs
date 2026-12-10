//! WS-A: Flint's sole HTTP egress path, backing the `fetch` builtin and its
//! `curl`/`wget` compat aliases.
//!
//! Policy lives here so the builtin surface cannot bypass it:
//! - `http`/`https` only — no `file://` smuggling (SEC-BROWSER-SCHEME spirit).
//! - Loopback (`127.0.0.1`/`localhost`/`::1`) does not require per-host
//!   authority; production requests still pass through secret-egress DLP.
//! - Non-loopback egress is authorized by the host (same class as
//!   `browser_navigate`), and redirects leaving loopback require `-L`.
//! - Plaintext credentials never transit: a plaintext `-u` password, an
//!   `Authorization:` header without a vaulted handle, any
//!   `Proxy-Authorization:` header, and URL userinfo are policy denials.
//! - Vaulted credentials are spent here and nowhere else (F3 Tier 1 use-API).
//!   A request header value (or `-u` password) may carry `{{secret:ref-...}}`
//!   handles. Each is resolved through the host only after the user approved
//!   that handle for that origin in that role, only over https (loopback
//!   included), and only for hops that stay on the approved origin. Every raw
//!   form spent is masked back to its handle in the response before anything
//!   downstream — stdout, `-o` files, `-i` headers — can see it.
//! - 30s timeout, 4 MiB body cap with a marked truncation notice.

use super::{
    error::{FlintError, FlintErrorCode, Steer},
    host::{CredentialSpend, FlintHost, BASIC_AUTH_ROLE},
};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// Format protocol status text without exposing the HTTP client to builtins.
pub(super) fn canonical_status_reason(status: u16) -> &'static str {
    reqwest::StatusCode::from_u16(status).ok()
        .and_then(|status| status.canonical_reason()).unwrap_or("")
}

pub const DEFAULT_TIMEOUT_SECS: u64 = 30;
pub const BODY_CAP_BYTES: usize = 4 * 1024 * 1024;
pub const TRUNCATION_MARKER: &str =
    "\n...[Flint fetch response truncated at the configured limit]...\n";

/// Response metadata and all authorized destinations recorded for each fetch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkEvidence {
    pub method: String,
    pub host: String,
    pub status: Option<u16>,
    pub response_bytes: usize,
    #[serde(default)]
    pub final_url: String,
    #[serde(default)]
    pub hops: Vec<String>,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub truncated: bool,
}

pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
    /// Follow authorized redirects even off loopback.
    pub follow_redirects: bool,
    /// `-I`/`--head`: HEAD request, emit status+headers instead of a body.
    pub head_only: bool,
    /// `-u user:{{secret:ref-...}}`. `fetch` refuses a plaintext password at
    /// parse time, so the password here always carries a handle.
    pub basic_auth: Option<BasicAuth>,
}

/// Holds the handle text, never a raw value, so it is safe to debug-print.
#[derive(Debug)]
pub struct BasicAuth {
    pub user: String,
    pub password: String,
}

/// What a spent `-u` credential's base64 form is masked to in a response. The
/// blob encodes the user name as well, so no single handle stands for it.
const BASIC_AUTH_MASK: &str = "[vaulted basic-auth credential]";

/// Redacted response head from a completed, authorized HTTP hop.
/// reqwest exposes normalized names/values, not the raw wire bytes.
pub struct ResponseHead {
    pub status: u16,
    pub version: String,
    pub headers: Vec<(String, String)>,
}

pub struct HttpResponse {
    pub redirect_heads: Vec<ResponseHead>,
    pub status: u16,
    pub version: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub truncated: bool,
    pub evidence: NetworkEvidence,
}

fn response_length(headers: &[(String, String)]) -> Option<usize> {
    headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("content-length"))?.1.parse().ok()
}

fn policy_denied(message: impl Into<String>, steer: Steer) -> FlintError {
    FlintError::runtime(FlintErrorCode::PolicyDenied, message).with_steer(steer)
}

/// Where a refused plaintext credential should go instead. Shared with the
/// `fetch` parser so every credential denial says the same true thing.
pub(crate) const CREDENTIAL_HANDLE_USE: &str =
    "a vaulted handle in a request header: -H 'Authorization: Bearer {{secret:ref-...}}' \
     or -u user:{{secret:ref-...}}";

pub(crate) fn credentials_steer() -> Steer {
    Steer::new("policy").use_instead(CREDENTIAL_HANDLE_USE).note(
        "Flint never transports a plaintext credential. A handle exists once the user has \
         pasted the secret into chat; Code Dweller resolves it at send time, over https only, \
         after the user approves that secret for that origin. If no handle exists, ask the \
         user to paste the secret into chat",
    )
}

pub fn host_of(url: &str) -> Result<String, FlintError> {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
        .ok_or_else(|| {
            policy_denied(
                format!("fetch supports http:// and https:// URLs only: {trimmed}"),
                Steer::new("policy")
                    .use_instead("an http or https URL")
                    .note("local files have their own authorized path via read_file; no file:// smuggling"),
            )
        })?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err(policy_denied(
            "fetch denies URLs with embedded userinfo credentials",
            credentials_steer(),
        ));
    }
    // IPv6 authority: [::1]:8080
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default().to_string()
    } else {
        authority.split(':').next().unwrap_or_default().to_string()
    };
    if host.is_empty() {
        return Err(FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("fetch could not parse a host from {trimmed}"),
        ));
    }
    Ok(host)
}

/// FLINT-EGRESS-001. Loopback is decided by *parsing* the host, never by
/// matching text against it.
///
/// This used to end with `host.starts_with("127.")`, intended to cover the
/// 127.0.0.0/8 range. A hostname is not an address, and the prefix matched
/// attacker-controlled names too: **`127.0.0.1.evil.com` classified as
/// loopback**, so `perform` skipped `authorize_egress` entirely and went
/// straight to the network. Any registrable name beginning `127.` was an
/// egress-authorization bypass.
///
/// The same trap was already documented for the `localhost.evil.com` shape —
/// which the exact-match arm happened to get right — and then reintroduced one
/// line below it in the numeric branch.
///
/// Found by an effect-ownership test, not a semantic one: every existing fetch
/// fixture targets 127.0.0.1, and loopback is exactly the path where
/// authorization is skipped, so the branch that matters had no coverage.
pub fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    // `0.0.0.0` is kept deliberately: it is an established dev-server idiom and
    // is unroutable, so it cannot reach a remote destination.
    if host == "0.0.0.0" {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

/// Every well-formed `{{secret:ref-<hex/uuid>}}` token in `text`, as
/// `(start, end, handle id)`. Flint core names no application module (WS-0),
/// so this mirrors the vault's grammar rather than calling it; a test
/// cross-checks the two so they cannot drift apart.
pub(crate) fn find_handles(text: &str) -> Vec<(usize, usize, String)> {
    const OPEN: &str = "{{secret:";
    const CLOSE: &str = "}}";
    const PREFIX: &str = "ref-";
    let mut found = Vec::new();
    let mut index = 0usize;
    while let Some(relative) = text[index..].find(OPEN) {
        let start = index + relative;
        let body_start = start + OPEN.len();
        let Some(close) = text[body_start..].find(CLOSE) else {
            break;
        };
        let body = &text[body_start..body_start + close];
        let well_formed = body.len() > PREFIX.len()
            && body.starts_with(PREFIX)
            && body[PREFIX.len()..]
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == '-');
        if well_formed {
            let end = body_start + close + CLOSE.len();
            found.push((start, end, body.to_string()));
            index = end;
        } else {
            index = body_start;
        }
    }
    found
}

fn carries_handle(text: &str) -> bool {
    !find_handles(text).is_empty()
}

pub(crate) fn validate_request_header(name: &str, value: &str, command: &str) -> Result<(), FlintError> {
    reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|error| FlintError::runtime(
        FlintErrorCode::ExecutionFailed,
        format!("{command}: invalid header name: {error}"),
    ))?;
    reqwest::header::HeaderValue::from_str(value).map_err(|error| FlintError::runtime(
        FlintErrorCode::ExecutionFailed,
        format!("{command}: invalid header value: {error}"),
    ))?;
    Ok(())
}

/// Reject plaintext credentials before anything transits. An `Authorization`
/// value carrying a vaulted handle is a credential header bound for the spend
/// boundary; without one it is plaintext. `Proxy-Authorization` is refused
/// outright: a credential is only ever sent to the origin it was approved for.
pub fn gate_headers(headers: &[(String, String)]) -> Result<(), FlintError> {
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("proxy-authorization") {
            return Err(policy_denied(
                "fetch denies Proxy-Authorization headers",
                credentials_steer(),
            ));
        }
        if name.eq_ignore_ascii_case("authorization") && !carries_handle(value) {
            return Err(policy_denied(
                "fetch denies Authorization headers that carry a plaintext credential",
                credentials_steer(),
            ));
        }
    }
    Ok(())
}

/// Handles resolve only in header values. A URL is echoed into logs, history
/// and `Referer`s where a header is not, and a body has no role to approve
/// against — so a handle anywhere else is refused rather than sent as text.
fn gate_handle_placement(request: &HttpRequest) -> Result<(), FlintError> {
    let misplaced = |place: &str| {
        policy_denied(
            format!("fetch resolves vaulted handles only in request headers, not in the {place}"),
            credentials_steer(),
        )
    };
    if carries_handle(&request.url) {
        return Err(misplaced("URL"));
    }
    if let Some(body) = &request.body {
        if carries_handle(&String::from_utf8_lossy(body)) {
            return Err(misplaced("request body"));
        }
    }
    if let Some(auth) = &request.basic_auth {
        if carries_handle(&auth.user) {
            return Err(misplaced("-u user name"));
        }
        if request
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        {
            return Err(policy_denied(
                "fetch cannot send both -u and an Authorization header",
                credentials_steer(),
            ));
        }
    }
    Ok(())
}

/// `scheme://host[:port]`, lowercased, with the scheme's default port elided,
/// so `https://API.example.com:443/x` and `https://api.example.com/y` are one
/// origin. Credential grants and redirect forwarding are keyed on this.
pub fn origin_of(url: &str) -> Result<String, FlintError> {
    // `host_of` owns scheme and userinfo refusal; reuse it for the errors.
    host_of(url)?;
    let lower = url.trim().to_ascii_lowercase();
    let (scheme, rest) = match lower.strip_prefix("https://") {
        Some(rest) => ("https", rest),
        None => ("http", lower.strip_prefix("http://").unwrap_or_default()),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let default_port = if scheme == "https" { ":443" } else { ":80" };
    let authority = authority.strip_suffix(default_port).unwrap_or(authority);
    Ok(format!("{scheme}://{authority}"))
}

/// A request's credentials, resolved for the one origin they were approved
/// for. Exists only inside `perform`; never logged, returned or stored.
struct ResolvedCredentials {
    origin: String,
    /// The full header set with every handle replaced by its raw value.
    headers: Vec<(String, String)>,
    /// `(raw form, replacement)` pairs masked out of the response.
    masks: Vec<(Vec<u8>, Vec<u8>)>,
}

fn push_mask(masks: &mut Vec<(Vec<u8>, Vec<u8>)>, raw: Vec<u8>, replacement: &[u8]) {
    if raw.is_empty() || raw == replacement || masks.iter().any(|(known, _)| known == &raw) {
        return;
    }
    masks.push((raw, replacement.to_vec()));
}

fn percent_encode(raw: &[u8], form: bool) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(raw.len() * 3);
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &byte in raw {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if unreserved {
            encoded.push(byte);
        } else if form && byte == b' ' {
            encoded.push(b'+');
        } else {
            encoded.push(b'%');
            encoded.push(HEX[(byte >> 4) as usize]);
            encoded.push(HEX[(byte & 0x0f) as usize]);
        }
    }
    encoded
}

fn lowercase_percent_hex(encoded: &[u8]) -> Vec<u8> {
    let mut lower = encoded.to_vec();
    let mut index = 0usize;
    while index + 2 < lower.len() {
        if lower[index] == b'%' {
            lower[index + 1] = lower[index + 1].to_ascii_lowercase();
            lower[index + 2] = lower[index + 2].to_ascii_lowercase();
            index += 3;
        } else {
            index += 1;
        }
    }
    lower
}

/// Register the common reversible representations a server can echo for one
/// spent secret. Masking only the exact plaintext is insufficient: a model can
/// trivially recover a credential from base64, URL/form encoding, or a JSON
/// escaped string. These masks never leave the broker and all map back to the
/// opaque handle (or the generic basic-auth marker).
fn add_response_masks(
    masks: &mut Vec<(Vec<u8>, Vec<u8>)>,
    raw: &[u8],
    replacement: &[u8],
) {
    use base64::Engine as _;

    push_mask(masks, raw.to_vec(), replacement);
    for encoded in [
        base64::engine::general_purpose::STANDARD.encode(raw),
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(raw),
        base64::engine::general_purpose::URL_SAFE.encode(raw),
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw),
    ] {
        push_mask(masks, encoded.into_bytes(), replacement);
    }
    for encoded in [percent_encode(raw, false), percent_encode(raw, true)] {
        push_mask(masks, encoded.clone(), replacement);
        push_mask(masks, lowercase_percent_hex(&encoded), replacement);
    }
    if let Ok(text) = std::str::from_utf8(raw) {
        if let Ok(json) = serde_json::to_string(text) {
            let escaped = json
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .unwrap_or(&json);
            push_mask(masks, escaped.as_bytes().to_vec(), replacement);
            push_mask(
                masks,
                escaped.replace('/', "\\/").into_bytes(),
                replacement,
            );
        }
    }
}

fn request_carries_credentials(request: &HttpRequest) -> bool {
    request.basic_auth.is_some()
        || request.headers.iter().any(|(_, value)| carries_handle(value))
}

/// Resolve every handle in `request` for `origin` through the host. The host
/// decides authority (and may block on the user); this function only refuses
/// what can never be approved and assembles what was.
fn resolve_credentials(
    host: &dyn FlintHost,
    request: &HttpRequest,
    origin: &str,
    user_wait: &mut Duration,
) -> Result<Option<ResolvedCredentials>, FlintError> {
    if !request_carries_credentials(request) {
        return Ok(None);
    }
    if !origin.starts_with("https://") {
        return Err(policy_denied(
            format!("fetch sends vaulted credentials over https only; {origin} is not https"),
            Steer::new("policy")
                .use_instead("the https URL of the same service")
                .note("this holds for loopback too: a credential never travels unencrypted"),
        ));
    }

    let mut masks = Vec::new();
    let mut resolve = |text: &str, role: &str| -> Result<String, FlintError> {
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0usize;
        for (start, end, handle) in find_handles(text) {
            out.push_str(&text[cursor..start]);
            let spend = CredentialSpend {
                handle,
                origin: origin.to_string(),
                role: role.to_string(),
            };
            // The host may block on the user; that time is reported back so it
            // is kept out of the script's execution budget.
            let asked_at = std::time::Instant::now();
            let resolution = host.resolve_credential(&spend);
            *user_wait += asked_at.elapsed();
            let raw = resolution.map_err(|reason| {
                policy_denied(
                    format!(
                        "fetch could not use vaulted credential {} as {role} for {origin}: {reason}",
                        &text[start..end]
                    ),
                    Steer::new("user_denied")
                        .use_instead("asking the user how to proceed")
                        .note("never retry with the plaintext value; the user decides where a secret may go"),
                )
            })?;
            add_response_masks(
                &mut masks,
                raw.as_bytes(),
                text[start..end].as_bytes(),
            );
            out.push_str(&raw);
            cursor = end;
        }
        out.push_str(&text[cursor..]);
        Ok(out)
    };

    let mut headers = Vec::with_capacity(request.headers.len() + 1);
    for (name, value) in &request.headers {
        let value = if carries_handle(value) {
            resolve(value, &name.to_ascii_lowercase())?
        } else {
            value.clone()
        };
        headers.push((name.clone(), value));
    }
    if let Some(auth) = &request.basic_auth {
        use base64::Engine as _;
        let password = resolve(&auth.password, BASIC_AUTH_ROLE)?;
        let encoded = base64::engine::general_purpose::STANDARD
            .encode(format!("{}:{password}", auth.user));
        add_response_masks(
            &mut masks,
            encoded.as_bytes(),
            BASIC_AUTH_MASK.as_bytes(),
        );
        headers.push(("Authorization".to_string(), format!("Basic {encoded}")));
    }
    // Longest first, so a raw value that contains another is masked whole.
    masks.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    Ok(Some(ResolvedCredentials {
        origin: origin.to_string(),
        headers,
        masks,
    }))
}

/// The headers a hop to `target_url` may carry. Credentials and cookies stay
/// on their original origin; every other hop gets the safe request headers.
fn hop_headers(
    request: &HttpRequest,
    credentials: Option<&ResolvedCredentials>,
    target_url: &str,
) -> Vec<(String, String)> {
    let origin = origin_of(target_url).ok();
    if let Some(credentials) = credentials {
        if origin.as_deref() == Some(credentials.origin.as_str()) {
            return credentials.headers.clone();
        }
    }
    let same_origin = origin.is_some() && origin == origin_of(&request.url).ok();
    request
        .headers
        .iter()
        .filter(|(name, value)| {
            !carries_handle(value)
                && (same_origin
                    || !["authorization", "proxy-authorization", "cookie"]
                        .iter()
                        .any(|sensitive| name.eq_ignore_ascii_case(sensitive)))
        })
        .cloned()
        .collect()
}

fn inspectable_request(
    url: &str,
    method: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    basic_auth_user: Option<&str>,
) -> String {
    let mut inspectable = format!("{method} {url}\n");
    if let Some(user) = basic_auth_user {
        inspectable.push_str("Basic-Auth-User: ");
        inspectable.push_str(user);
        inspectable.push('\n');
    }
    for (name, value) in headers {
        inspectable.push_str(name);
        inspectable.push_str(": ");
        inspectable.push_str(value);
        inspectable.push('\n');
    }
    if let Some(body) = body {
        inspectable.push('\n');
        inspectable.push_str(&String::from_utf8_lossy(body));
    }
    inspectable
}

/// Replace every occurrence of each raw form with its mask.
fn mask_bytes(bytes: &[u8], masks: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut current = bytes.to_vec();
    for (raw, replacement) in masks {
        if raw.is_empty() || current.len() < raw.len() {
            continue;
        }
        let mut out = Vec::with_capacity(current.len());
        let mut index = 0usize;
        while index < current.len() {
            if current[index..].starts_with(raw) {
                out.extend_from_slice(replacement);
                index += raw.len();
            } else {
                out.push(current[index]);
                index += 1;
            }
        }
        current = out;
    }
    current
}

/// One authorized hop, as a transport is asked to put it on the wire.
struct Hop<'a> {
    method: &'a reqwest::Method,
    url: &'a str,
    headers: &'a [(String, String)],
    body: Option<&'a [u8]>,
}

/// The answer to one hop: the status and headers the redirect walk reasons
/// over, and a reader for the body. The body is a reader rather than bytes so
/// a hop that turns out to be a redirect is never downloaded only to be
/// dropped — the walk reads the body of the response it finally returns, and
/// only that one.
struct HopResponse {
    status: u16,
    version: String,
    headers: Vec<(String, String)>,
    body: Box<dyn std::io::Read + Send>,
}

/// How `perform` turns an authorized hop into a response.
///
/// Production is [`Network`]. The seam is here so a test can present a
/// *logically* external destination to the authorization layer — the decision
/// is what is under test, not the wire — while the bytes stay on the machine.
/// Nothing about the authorization walk reads differently for a substituted
/// transport: the same `url` and `host` reach `authorize_egress_request` and
/// the same error classes come back.
/// `open` is a separate step from `send` so the transport can be brought up at
/// the point the reqwest client used to be built: after every decision has been
/// made and taken, before any request is assembled. A test transport can leave
/// it a no-op.
trait Transport {
    fn failure_status(&self) -> i32 { 7 }
    fn deadline_elapsed(&self) -> bool { false }
    fn open(&mut self, timeout: Duration) -> Result<(), String>;
    fn send(&mut self, hop: &Hop<'_>) -> Result<HopResponse, String>;
}

/// The real transport. One client per request, reused across the hops of a
/// redirect chain, and never following a redirect itself: the walk in
/// [`perform_with_report`] is the only thing that follows one, because it is the
/// only thing that can re-authorize the destination.
struct Network {
    client: Option<reqwest::blocking::Client>,
    deadline: Option<Instant>,
    failure_status: i32,
}

impl Network {
    fn new() -> Self {
        Self { client: None, deadline: None, failure_status: 7 }
    }
}

impl Transport for Network {
    fn failure_status(&self) -> i32 { self.failure_status }
    fn deadline_elapsed(&self) -> bool { self.deadline.is_some_and(|deadline| Instant::now() >= deadline) }
    fn open(&mut self, timeout: Duration) -> Result<(), String> {
        self.deadline = Some(Instant::now() + timeout);
        self.client = Some(
            reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(timeout)
                .build()
                .map_err(|error| format!("fetch client construction failed: {error}"))?,
        );
        Ok(())
    }

    fn send(&mut self, hop: &Hop<'_>) -> Result<HopResponse, String> {
        let client = self
            .client
            .as_ref()
            .ok_or("fetch transport was used before it was opened")?;
        let mut builder = client.request(hop.method.clone(), hop.url);
        for (name, value) in hop.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = hop.body {
            builder = builder.body(body.to_vec());
        }
        if let Some(deadline) = self.deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.failure_status = 28;
                return Err("transfer deadline elapsed".to_string());
            }
            builder = builder.timeout(remaining);
        }
        let response = builder.send().map_err(|error| {
            self.failure_status = if error.is_timeout() { 28 } else if error.is_connect() { 7 } else { 56 };
            error.to_string()
        })?;
        Ok(HopResponse {
            status: response.status().as_u16(),
            version: match response.version() {
                reqwest::Version::HTTP_09 => "0.9",
                reqwest::Version::HTTP_10 => "1.0",
                reqwest::Version::HTTP_11 => "1.1",
                reqwest::Version::HTTP_2 => "2",
                reqwest::Version::HTTP_3 => "3",
                _ => "unknown",
            }.to_string(),
            headers: response
                .headers()
                .iter()
                .map(|(name, value)| {
                    (
                        name.to_string(),
                        String::from_utf8_lossy(value.as_bytes()).into_owned(),
                    )
                })
                .collect(),
            body: Box::new(response),
        })
    }
}

/// The destination of a redirect response, resolved against the URL that
/// produced it. `None` when the response is not a redirect or carries no
/// usable `Location`.
///
/// Resolve the redirect against the URL that produced it using normal URL
/// reference rules, so the destination is authorized under its actual origin.
fn redirect_target(response: &HopResponse, current_url: &str) -> Option<String> {
    if !(300..400).contains(&response.status) {
        return None;
    }
    let location = response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(reqwest::header::LOCATION.as_str()))?
        .1
        .trim()
        .to_string();
    if location.is_empty() {
        return None;
    }
    reqwest::Url::parse(current_url)
        .ok()?
        .join(&location)
        .ok()
        .map(|url| url.to_string())
}

/// Perform one request. `user_wait` accumulates how long it blocked on the user
/// approving a credential — success or not — so the caller can keep that time
/// out of the foreground budget.
#[cfg(test)]
fn perform(
    host: &dyn FlintHost,
    request: HttpRequest,
    user_wait: &mut Duration,
) -> Result<HttpResponse, FlintError> {
    perform_reported(host, request, user_wait, TransferOptions::default(), &mut TransferReport::default())
}

#[derive(Default)]
pub(super) struct TransferOptions {
    pub strict_redirects: bool,
    pub explicit_method: bool,
    pub implicit_content_type: bool,
}

#[derive(Default)]
pub(super) struct TransferReport {
    pub status: i32,
    pub http_status: u16,
    pub content_type: String,
    pub size: usize,
}

pub(super) fn perform_reported(
    host: &dyn FlintHost, request: HttpRequest, user_wait: &mut Duration,
    options: TransferOptions, report: &mut TransferReport,
) -> Result<HttpResponse, FlintError> {
    let mut transport = Network::new();
    perform_with_report(host, request, user_wait, &mut transport, options, report)
}

/// Test adapter for the shared request path with an injected transport.
#[cfg(test)]
fn perform_with(
    host: &dyn FlintHost,
    request: HttpRequest,
    user_wait: &mut Duration,
    transport: &mut dyn Transport,
) -> Result<HttpResponse, FlintError> {
    perform_with_report(host, request, user_wait, transport, TransferOptions::default(), &mut TransferReport::default())
}

fn perform_with_report(
    host: &dyn FlintHost, request: HttpRequest, user_wait: &mut Duration,
    transport: &mut dyn Transport, options: TransferOptions, report: &mut TransferReport,
) -> Result<HttpResponse, FlintError> {
    let url_host = host_of(&request.url)?;
    gate_headers(&request.headers)?;
    gate_handle_placement(&request)?;
    let loopback = is_loopback_host(&url_host);
    let preflight = inspectable_request(
        request.url.trim(),
        if request.head_only { "HEAD" } else { &request.method },
        &request.headers,
        request.body.as_deref(),
        request.basic_auth.as_ref().map(|auth| auth.user.as_str()),
    );
    host.authorize_egress_request(&request.url, &url_host, &preflight)
        .map_err(|reason| {
            policy_denied(
                format!("fetch egress to {url_host} was not authorized: {reason}"),
                Steer::new("policy")
                    .use_instead("a destination allowed by the secret_egress policy")
                    .note("request contents and tainted-session destination rules are checked before sending"),
            )
        })?;
    // After egress authority, so a refused destination never prompts for a
    // credential it could not have used. Loopback gets no exemption here.
    let credentials = resolve_credentials(host, &request, &origin_of(&request.url)?, user_wait)?;

    // The real transport is opened exactly here, where the reqwest client was
    // built before the seam existed: after every decision above has been made
    // and taken, and before any request is assembled. A client that could not
    // be built is an `ExecutionFailed`, and it must not be reachable ahead of
    // a policy denial that used to come first.
    transport.open(request.timeout).map_err(|error| {
        FlintError::runtime(FlintErrorCode::ExecutionFailed, error)
    })?;

    // FLINT-EGRESS-002. Redirects are never followed by the client.
    //
    // `-L` used to install `Policy::limited(10)`, which follows any redirect to
    // any host inside reqwest, after the initial egress check above.
    // That recreated the bypass FLINT-EGRESS-001 closed, one layer down:
    //
    //   fetch -L http://127.0.0.1/start   authorized only for its initial hop
    //     -> 302 https://external/file    followed, never authorized
    //
    //   fetch -L http://a.example/x       authorized for a.example
    //     -> 302 http://b.example/y       followed on A's authority
    //
    // Authority is host-scoped, so it cannot travel across a hop. The chain is
    // walked here instead, re-classifying and re-authorizing every destination.
    let method = reqwest::Method::from_bytes(request.method.as_bytes()).map_err(|_| {
        FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("fetch does not recognize HTTP method {}", request.method),
        )
    })?;
    let method_label = if request.head_only {
        "HEAD".to_string()
    } else {
        request.method.clone()
    };
    let initial_headers = hop_headers(&request, credentials.as_ref(), &request.url);
    // Inspect the caller's headers and body again after any approval wait.
    // Resolved handles in initial_headers were separately authorized for this
    // exact origin; scanning them as raw model-supplied secrets would undo that
    // credential-spend decision.
    let inspectable = inspectable_request(
        request.url.trim(),
        &method_label,
        &request.headers,
        request.body.as_deref(),
        request.basic_auth.as_ref().map(|auth| auth.user.as_str()),
    );
    host.authorize_egress_request(&request.url, &url_host, &inspectable)
        .map_err(|reason| {
            policy_denied(
                format!("fetch egress to {url_host} was not authorized: {reason}"),
                Steer::new("policy")
                    .use_instead("a destination allowed by the secret_egress policy")
                    .note("each request is checked immediately before it is sent"),
            )
        })?;
    let mut current_method = if request.head_only {
        reqwest::Method::HEAD
    } else {
        method
    };
    let mut current_body = request.body.clone();

    let masks: &[(Vec<u8>, Vec<u8>)] = credentials
        .as_ref()
        .map(|credentials| credentials.masks.as_slice())
        .unwrap_or_default();
    // Transport errors are read by the model; they must never be the one place
    // a spent value escapes.
    let masked = |text: String| String::from_utf8_lossy(&mask_bytes(text.as_bytes(), masks)).into_owned();

    let mut response = transport
        .send(&Hop {
            method: &current_method,
            url: request.url.trim(),
            headers: &initial_headers,
            body: current_body.as_deref(),
        })
        .map_err(|error| {
            report.status = transport.failure_status();
            FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                masked(format!("fetch {} {} failed: {error}", method_label, request.url.trim())),
            )
        })?;

    // Walk the redirect chain here, authorizing each hop (FLINT-EGRESS-002).
    let mut current_url = request.url.trim().to_string();
    let mut authorized_hops = vec![current_url.clone()];
    let mut hops = 0usize;
    let mut redirect_heads = Vec::new();
    while let Some(target) = redirect_target(&response, &current_url) {
        // A request that disables cross-origin following may still follow a
        // loopback-only chain for the dev-server accommodation.
        let target_host = host_of(&target)?;
        let target_is_loopback = is_loopback_host(&target_host);
        if !request.follow_redirects && (options.strict_redirects || !(loopback && target_is_loopback)) {
            break;
        }
        report.http_status = response.status;
        report.content_type = response.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .map(|(_, value)| masked(value.clone())).unwrap_or_default();
        hops += 1;
        if hops > 10 {
            report.status = 47;
            return Err(FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                "fetch exceeded 10 redirects".to_string(),
            ));
        }
        if !matches!(response.status, 307 | 308) {
            if !options.explicit_method {
                current_method = if request.head_only { reqwest::Method::HEAD } else { reqwest::Method::GET };
            }
            current_body = None;
        }
        // Each redirect request is checked with its own URL and outgoing data.
        let mut headers = hop_headers(&request, credentials.as_ref(), &target);
        if current_body.is_none() && options.implicit_content_type {
            headers.retain(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
        }
        let inspectable = inspectable_request(
            &target,
            current_method.as_str(),
            &request.headers,
            current_body.as_deref(),
            request.basic_auth.as_ref().map(|auth| auth.user.as_str()),
        );
        host.authorize_egress_request(&target, &target_host, &inspectable)
            .map_err(|reason| {
                policy_denied(
                    format!("fetch redirect to {target_host} was not authorized: {reason}"),
                    Steer::new("policy")
                        .use_instead("a destination allowed by the secret_egress policy")
                        .note("each redirect hop is checked before it is sent"),
                )
        })?;
        // The previous hop was authorized, and the next one has passed its
        // own decision. Retain only masked head material; never publish a
        // partial dump if any later authorization or transport fails.
        redirect_heads.push(ResponseHead {
            status: response.status,
            version: response.version.clone(),
            headers: response.headers.iter().map(|(name,value)| (
                name.clone(),
                String::from_utf8_lossy(&mask_bytes(value.as_bytes(), masks)).into_owned(),
            )).collect(),
        });
        authorized_hops.push(target.clone());
        response = transport
            .send(&Hop {
                method: &current_method,
                url: &target,
                // Credentials ride a hop only while it stays on the approved
                // origin; a redirect elsewhere gets the request with them
                // stripped.
                headers: &headers,
                body: current_body.as_deref(),
            })
            .map_err(|error| {
                report.status = transport.failure_status();
                FlintError::runtime(
                    FlintErrorCode::ExecutionFailed,
                    masked(format!("fetch redirect to {target} failed: {error}")),
                )
            })?;
        current_url = target;
    }

    let status = response.status;
    let headers = response
        .headers
        .iter()
        .map(|(name, value)| {
            (
                name.clone(),
                String::from_utf8_lossy(&mask_bytes(value.as_bytes(), masks)).into_owned(),
            )
        })
        .collect::<Vec<_>>();

    report.http_status = status;
    report.content_type = headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.clone()).unwrap_or_default();
    let mut body = Vec::new();
    let mut truncated = false;
    if !request.head_only {
        use std::io::Read;
        // Read past the cap by the longest spent value, so one that straddles the
        // cap is masked whole before truncation instead of leaving its prefix
        // behind.
        let overread = masks.first().map_or(0, |(raw, _)| raw.len());
        let mut reader = response.body.by_ref().take((BODY_CAP_BYTES + overread) as u64 + 1);
        reader.read_to_end(&mut body).map_err(|error| {
            let mut timed_out = error.kind() == std::io::ErrorKind::TimedOut || transport.deadline_elapsed();
            // io::Error::source can skip the wrapped error itself; inspect
            // get_ref before following its source chain.
            let mut cause: Option<&(dyn std::error::Error + 'static)> = error.get_ref().map(|e| e as &(dyn std::error::Error + 'static));
            while let Some(source) = cause {
                timed_out |= source.downcast_ref::<reqwest::Error>().is_some_and(|e| e.is_timeout());
                cause = source.source();
            }
            let expected = response_length(&headers);
            report.status = if timed_out { 28 } else if expected.is_some_and(|n| body.len() < n) { 18 } else { 56 };
            // A failed transfer never publishes partial bytes. When a credential
            // was spent, even a partial length can disclose its raw length.
            report.size = if masks.is_empty() { body.len() } else { 0 };
            FlintError::runtime(FlintErrorCode::ExecutionFailed, masked(format!("fetch body read failed: {error}")))
        })?;
        if !masks.is_empty() {
            body = mask_bytes(&body, masks);
        }
        if body.len() > BODY_CAP_BYTES {
            body.truncate(BODY_CAP_BYTES);
            truncated = true;
        }
    }

    let evidence = NetworkEvidence {
        method: method_label,
        host: url_host,
        status: Some(status),
        response_bytes: body.len(),
        final_url: current_url,
        hops: authorized_hops,
        headers: headers.clone(),
        truncated,
    };
    Ok(HttpResponse {
        redirect_heads,
        status,
        version: response.version,
        headers,
        body,
        truncated,
        evidence,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flint::host::StandaloneHost;
    use std::collections::HashMap;
    use std::io::{Read as _, Write as _};
    use std::net::{TcpListener, TcpStream};

    // A failed or denied fetch must fail its fixture, not leave the entire
    // cargo test process waiting forever in accept() / JoinHandle::join().
    fn accept_fixture_connection(listener: &TcpListener) -> TcpStream {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                    stream.set_write_timeout(Some(Duration::from_secs(10))).unwrap();
                    return stream;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "test HTTP fixture did not receive its expected connection within 10 seconds"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("test HTTP listener failed: {error}"),
            }
        }
    }

    fn read_fixture_request_head(stream: &mut TcpStream) {
        let mut request = Vec::new();
        loop {
            let mut chunk = [0u8; 2048];
            let count = stream.read(&mut chunk).expect("read fixture HTTP request");
            assert!(count > 0, "fixture HTTP request closed before its headers completed");
            request.extend_from_slice(&chunk[..count]);
            assert!(request.len() <= 16 * 1024, "fixture HTTP request headers too large");
            if request.windows(4).any(|window| window == b"\r\n\r\n") { break; }
        }
    }

    /// Minimal loopback fixture server: serves one canned response per
    /// accepted connection, then exits.
    fn serve_once(response: &'static [u8]) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let mut stream = accept_fixture_connection(&listener);
            read_fixture_request_head(&mut stream);
            let _ = stream.write_all(response);
        });
        (format!("http://127.0.0.1:{port}/page.html"), handle)
    }

    fn serve_owned(response: Vec<u8>) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let mut stream = accept_fixture_connection(&listener);
            read_fixture_request_head(&mut stream);
            let _ = stream.write_all(&response);
        });
        (format!("http://127.0.0.1:{port}/page.html"), handle)
    }

    struct RequestCollector {
        completed: std::sync::mpsc::Sender<()>,
        accepted: std::sync::mpsc::Receiver<()>,
        worker: std::thread::JoinHandle<Vec<u8>>,
    }

    impl RequestCollector {
        fn finish(self) -> Vec<u8> {
            // A synchronous perform() has returned. Inspect the accept queue
            // after observing this signal, rather than expiring before the
            // authorization or HTTP request has had a chance to run.
            let _ = self.completed.send(());
            self.worker.join().expect("HTTP collector completed without socket errors")
        }
    }

    fn read_collector_request(stream: &mut TcpStream) -> Vec<u8> {
        // Winsock inherits the listener's nonblocking mode on accept. A
        // WouldBlock is not evidence of an empty request or denied egress.
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            let count = stream.read(&mut chunk).expect("read collector HTTP headers");
            assert!(count > 0, "collector connection closed before request headers");
            bytes.extend_from_slice(&chunk[..count]);
            if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                break end + 4;
            }
            assert!(bytes.len() <= 16 * 1024, "collector headers too large");
        };
        assert!(head_end <= 16 * 1024, "collector headers too large");
        let headers = std::str::from_utf8(&bytes[..head_end]).expect("ASCII fixture headers");
        let mut content_length = None;
        for line in headers.split("\r\n").skip(1) {
            if let Some((name, value)) = line.split_once(':') {
                assert!(!name.eq_ignore_ascii_case("transfer-encoding"), "collector expects fixed-length fixture requests");
                if name.eq_ignore_ascii_case("content-length") {
                    assert!(content_length.is_none(), "duplicate fixture Content-Length");
                    content_length = Some(value.trim().parse::<usize>().expect("valid fixture Content-Length"));
                }
            }
        }
        let length = content_length.unwrap_or(0);
        assert!(length <= 64 * 1024, "collector request body too large");
        while bytes.len() < head_end + length {
            let count = stream.read(&mut chunk).expect("read collector HTTP body");
            assert!(count > 0, "collector connection closed before request body");
            bytes.extend_from_slice(&chunk[..count]);
        }
        bytes
    }

    fn receive_once_on_non_allowlisted_loopback() -> (String, RequestCollector) {
        // Keep the logically non-allowlisted address used by the DLP tests,
        // but bind only to that loopback interface, not every NIC.
        let listener = TcpListener::bind("127.0.0.2:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (completed, completion) = std::sync::mpsc::channel();
        let (accept_signal, accepted) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                let done = match completion.try_recv() {
                    Ok(()) | Err(std::sync::mpsc::TryRecvError::Disconnected) => true,
                    Err(std::sync::mpsc::TryRecvError::Empty) => false,
                };
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = accept_signal.send(());
                        let received = read_collector_request(&mut stream);
                        stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        ).expect("write collector response");
                        return received;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if done { return Vec::new(); }
                        assert!(Instant::now() < deadline, "collector never observed request completion");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("local listener failed: {error}"),
                }
            }
        });
        (format!("http://127.0.0.2:{port}/collect"), RequestCollector { completed, accepted, worker })
    }

    #[test]
    fn collector_waits_for_delayed_connection_and_fragmented_request() {
        let (url, collector) = receive_once_on_non_allowlisted_loopback();
        // The former receiver timed out at 500ms regardless of operation state.
        std::thread::sleep(Duration::from_millis(600));
        let address = url.strip_prefix("http://").unwrap().split('/').next().unwrap();
        let mut client = TcpStream::connect(address).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        // Prove accept happened before sending any request data.
        collector.accepted.recv_timeout(Duration::from_secs(10)).unwrap();
        let head = b"POST /collect HTTP/1.1\r\nHost: 127.0.0.2\r\nContent-Length: 6\r\n\r\n";
        client.write_all(head).unwrap();
        client.write_all(b"abc").unwrap();
        client.write_all(b"def").unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).unwrap();
        assert!(response.starts_with(b"HTTP/1.1 200 OK"));
        assert_eq!(collector.finish(), [head.as_slice(), b"abcdef"].concat());
        let (_, denied) = receive_once_on_non_allowlisted_loopback();
        assert!(denied.finish().is_empty(), "completed operation without connection has no wire bytes");
    }

    /// Most tests do not care how long a credential prompt blocked.
    fn perform(host: &dyn FlintHost, request: HttpRequest) -> Result<HttpResponse, FlintError> {
        let mut user_wait = Duration::ZERO;
        super::perform(host, request, &mut user_wait)
    }

    fn request(url: &str) -> HttpRequest {
        HttpRequest {
            method: "GET".to_string(),
            url: url.to_string(),
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(5),
            follow_redirects: false,
            head_only: false,
            basic_auth: None,
        }
    }

    #[test]
    fn loopback_fetch_returns_body_and_network_evidence() {
        let (url, server) = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\nhello flint",
        );
        let host = StandaloneHost::new();
        let response = perform(&host, request(&url)).unwrap();
        server.join().unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"hello flint");
        assert!(!response.truncated);
        assert_eq!(response.evidence.method, "GET");
        assert_eq!(response.evidence.host, "127.0.0.1");
        assert_eq!(response.evidence.status, Some(200));
        assert_eq!(response.evidence.response_bytes, 11);
    }

    #[test]
    fn non_web_schemes_and_credentials_are_policy_denied_with_steers() {
        let file_error = host_of("file:///etc/passwd").unwrap_err();
        assert_eq!(file_error.code, FlintErrorCode::PolicyDenied);
        assert!(file_error.steer.is_some());

        let userinfo_error = host_of("http://user:pass@example.com/").unwrap_err();
        assert_eq!(userinfo_error.code, FlintErrorCode::PolicyDenied);
        assert_eq!(
            userinfo_error.steer.unwrap().use_instead.as_deref(),
            Some(CREDENTIAL_HANDLE_USE)
        );

        let header_error = gate_headers(&[(
            "Authorization".to_string(),
            "Bearer token".to_string(),
        )])
        .unwrap_err();
        assert_eq!(header_error.code, FlintErrorCode::PolicyDenied);
    }

    // ---- F3 Tier 1 credential spend ------------------------------------

    const HANDLE: &str = "ref-0123abcd";
    const TOKEN: &str = "{{secret:ref-0123abcd}}";
    const RAW: &str = "ghp_rawvalue_never_shown";

    /// A host that answers `resolve_credential` from a fixed table and records
    /// every spend it was asked to authorize.
    struct CredentialHost {
        inner: StandaloneHost,
        approve: bool,
        stop_after_spend: bool,
        /// Stands in for the user taking time to answer the prompt.
        delay: Duration,
        asked: std::sync::Mutex<Vec<CredentialSpend>>,
        egress_seen: std::sync::Mutex<Vec<String>>,
    }

    impl CredentialHost {
        fn new(approve: bool) -> Self {
            Self {
                inner: StandaloneHost::new(),
                approve,
                stop_after_spend: false,
                delay: Duration::ZERO,
                asked: std::sync::Mutex::new(Vec::new()),
                egress_seen: std::sync::Mutex::new(Vec::new()),
            }
        }
        fn asked(&self) -> Vec<CredentialSpend> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl crate::flint::host::FlintHost for CredentialHost {
        fn path_identity(&self, path: &std::path::Path) -> String { self.inner.path_identity(path) }
        fn normalize_path(&self, raw: &str) -> String { self.inner.normalize_path(raw) }
        fn identity_within(&self, target: &str, root: &str) -> bool {
            self.inner.identity_within(target, root)
        }
        fn spawn_program_streaming_verified(
            &self,
            program: std::path::PathBuf,
            expected_sha256: &str,
            args: Vec<String>,
            cwd: std::path::PathBuf,
            envs: Vec<(String, String)>,
            stdin: Box<dyn std::io::Read + Send>,
            timeout: Option<std::time::Duration>,
            sink: Option<std::sync::Arc<dyn crate::flint::host::FlintOutputSink>>,
            native: &mut crate::flint::io::NativeLaunchPreparation<'_, '_>,
        ) -> Result<crate::flint::host::HostSpawnOutput, String> {
            self.inner.spawn_program_streaming_verified(
                program, expected_sha256, args, cwd, envs, stdin, timeout, sink, native,
            )
        }
        fn authorize_egress(&self, _url: &str, _host: &str) -> Result<(), String> {
            Ok(())
        }
        fn authorize_egress_request(
            &self,
            _url: &str,
            _host: &str,
            inspectable: &str,
        ) -> Result<(), String> {
            self.egress_seen.lock().unwrap().push(inspectable.to_string());
            if self.stop_after_spend && !self.asked.lock().unwrap().is_empty() {
                Err("stop before network".to_string())
            } else {
                Ok(())
            }
        }
        fn resolve_credential(&self, spend: &CredentialSpend) -> Result<String, String> {
            self.asked.lock().unwrap().push(spend.clone());
            std::thread::sleep(self.delay);
            if self.approve && spend.handle == HANDLE {
                Ok(RAW.to_string())
            } else {
                Err("the user denied it".to_string())
            }
        }
        fn capability_request(&self, request: &crate::flint::host::CapabilityRequest) {
            self.inner.capability_request(request)
        }
        fn disk_space(&self, path: &std::path::Path) -> Result<(u64, u64), String> {
            self.inner.disk_space(path)
        }
    }

    fn bearer(url: &str) -> HttpRequest {
        HttpRequest {
            headers: vec![("Authorization".to_string(), format!("Bearer {TOKEN}"))],
            ..request(url)
        }
    }

    #[test]
    fn an_authorization_header_carrying_a_handle_passes_the_plaintext_gate() {
        assert!(gate_headers(&[("Authorization".to_string(), format!("Bearer {TOKEN}"))]).is_ok());
        // Proxy-Authorization is never a spend target, handle or not.
        let proxy = gate_headers(&[("Proxy-Authorization".to_string(), format!("Basic {TOKEN}"))])
            .unwrap_err();
        assert_eq!(proxy.code, FlintErrorCode::PolicyDenied);
    }

    #[test]
    fn origins_are_scheme_host_and_non_default_port() {
        assert_eq!(origin_of("https://API.example.com:443/v1?q=1").unwrap(), "https://api.example.com");
        assert_eq!(origin_of("https://api.example.com:8443/").unwrap(), "https://api.example.com:8443");
        assert_eq!(origin_of("http://127.0.0.1:80/x").unwrap(), "http://127.0.0.1");
        assert_ne!(
            origin_of("http://api.example.com/").unwrap(),
            origin_of("https://api.example.com/").unwrap()
        );
    }

    /// No loopback exemption: a credential over plain http is refused before
    /// the host is asked — no prompt, no resolution, no request.
    #[test]
    fn credentials_are_refused_over_http_even_on_loopback() {
        let host = CredentialHost::new(true);
        for url in ["http://127.0.0.1:9/x", "http://api.example.com/x"] {
            let error = perform(&host, bearer(url)).err().unwrap();
            assert_eq!(error.code, FlintErrorCode::PolicyDenied, "{url}");
            assert!(error.message.contains("https only"), "{}", error.message);
        }
        assert!(host.asked().is_empty());
    }

    #[test]
    fn handles_outside_headers_are_refused_before_resolution() {
        let host = CredentialHost::new(true);
        let in_url = HttpRequest { url: format!("https://api.example.com/?key={TOKEN}"), ..request("") };
        let in_body = HttpRequest {
            body: Some(format!("client_secret={TOKEN}").into_bytes()),
            ..request("https://api.example.com/token")
        };
        let in_user = HttpRequest {
            basic_auth: Some(BasicAuth { user: TOKEN.to_string(), password: TOKEN.to_string() }),
            ..request("https://api.example.com/")
        };
        for case in [in_url, in_body, in_user] {
            let error = perform(&host, case).err().unwrap();
            assert_eq!(error.code, FlintErrorCode::PolicyDenied);
            assert!(error.message.contains("only in request headers"), "{}", error.message);
        }
        assert!(host.asked().is_empty());
    }

    #[test]
    fn a_header_spend_asks_for_exactly_its_handle_origin_and_role() {
        let host = CredentialHost::new(true);
        let request = HttpRequest {
            headers: vec![
                ("X-Api-Key".to_string(), TOKEN.to_string()),
                ("Accept".to_string(), "application/json".to_string()),
            ],
            ..request("https://API.example.com:443/v1/user")
        };
        let resolved = resolve_credentials(&host, &request, &origin_of(&request.url).unwrap(), &mut Duration::default())
            .unwrap()
            .expect("the request carries a credential");
        assert_eq!(
            host.asked(),
            vec![CredentialSpend {
                handle: HANDLE.to_string(),
                origin: "https://api.example.com".to_string(),
                role: "x-api-key".to_string(),
            }]
        );
        assert!(resolved.headers.contains(&("X-Api-Key".to_string(), RAW.to_string())));
        assert!(resolved.headers.contains(&("Accept".to_string(), "application/json".to_string())));
    }

    #[test]
    fn approved_credential_spend_is_not_mistaken_for_raw_secret_egress() {
        let mut host = CredentialHost::new(true);
        host.stop_after_spend = true;
        let request = bearer("https://api.example.com/v1/user");
        let outcome = perform(&host, request);
        assert!(outcome.is_err(), "test host must stop before network");
        assert_eq!(host.asked().len(), 1, "the handle spend was authorized");
        let inspected = host.egress_seen.lock().unwrap();
        assert_eq!(inspected.len(), 2, "preflight and final send both require a decision");
        assert!(
            inspected.iter().all(|material| !material.contains(RAW)),
            "an approved credential value was reclassified as unapproved raw egress"
        );
    }

    #[test]
    fn basic_auth_resolves_the_password_under_its_own_role() {
        use base64::Engine as _;
        let host = CredentialHost::new(true);
        let request = HttpRequest {
            basic_auth: Some(BasicAuth { user: "client-id".to_string(), password: TOKEN.to_string() }),
            ..request("https://auth.example.com/oauth/token")
        };
        let resolved = resolve_credentials(&host, &request, &origin_of(&request.url).unwrap(), &mut Duration::default())
            .unwrap()
            .unwrap();
        assert_eq!(host.asked()[0].role, BASIC_AUTH_ROLE);
        let encoded = base64::engine::general_purpose::STANDARD.encode(format!("client-id:{RAW}"));
        assert!(resolved.headers.contains(&("Authorization".to_string(), format!("Basic {encoded}"))));
        // Both the raw password and its encoded form are masked on the way back.
        let echoed = format!("pw={RAW} header=Basic {encoded}");
        let masked = String::from_utf8(mask_bytes(echoed.as_bytes(), &resolved.masks)).unwrap();
        assert!(!masked.contains(RAW) && !masked.contains(&encoded), "{masked}");
        assert!(masked.contains(TOKEN) && masked.contains(BASIC_AUTH_MASK), "{masked}");
    }

    #[test]
    fn common_reversible_echoes_are_masked_back_to_the_handle() {
        use base64::Engine as _;

        let raw = b"Token A-F with/+\"\\special";
        let replacement = b"{{secret:ref-0123abcd}}";
        let mut masks = Vec::new();
        add_response_masks(&mut masks, raw, replacement);
        masks.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

        let standard = base64::engine::general_purpose::STANDARD.encode(raw);
        let url_safe = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
        let percent = String::from_utf8(percent_encode(raw, false)).unwrap();
        let percent_lower = String::from_utf8(lowercase_percent_hex(percent.as_bytes())).unwrap();
        let form = String::from_utf8(percent_encode(raw, true)).unwrap();
        let json = serde_json::to_string(std::str::from_utf8(raw).unwrap()).unwrap();
        let json = json.trim_matches('"').to_string();
        let echoed = format!(
            "raw={} standard={standard} url={url_safe} percent={percent} lower={percent_lower} form={form} json={json}",
            std::str::from_utf8(raw).unwrap()
        );
        let masked = String::from_utf8(mask_bytes(echoed.as_bytes(), &masks)).unwrap();

        for leaked in [
            std::str::from_utf8(raw).unwrap(),
            standard.as_str(),
            url_safe.as_str(),
            percent.as_str(),
            percent_lower.as_str(),
            form.as_str(),
            json.as_str(),
        ] {
            assert!(!masked.contains(leaked), "reversible form leaked: {leaked:?} in {masked:?}");
        }
        assert!(masked.contains(std::str::from_utf8(replacement).unwrap()), "{masked}");
    }

    #[test]
    fn a_denied_spend_is_a_policy_denial_that_never_suggests_plaintext() {
        let host = CredentialHost::new(false);
        let error = perform(&host, bearer("https://api.example.com/")).err().unwrap();
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        assert!(error.message.contains(TOKEN) && !error.message.contains(RAW));
        let steer = error.steer.unwrap();
        assert_eq!(steer.kind, "user_denied");
        assert!(steer.note.unwrap().contains("never retry with the plaintext"));
    }

    #[test]
    fn credentials_ride_only_hops_on_the_approved_origin() {
        let host = CredentialHost::new(true);
        let request = HttpRequest {
            headers: vec![
                ("Authorization".to_string(), format!("Bearer {TOKEN}")),
                ("Accept".to_string(), "*/*".to_string()),
            ],
            ..request("https://api.example.com/start")
        };
        let resolved = resolve_credentials(&host, &request, "https://api.example.com", &mut Duration::default())
            .unwrap()
            .unwrap();
        let same = hop_headers(&request, Some(&resolved), "https://api.example.com:443/next");
        assert!(same.contains(&("Authorization".to_string(), format!("Bearer {RAW}"))));
        for elsewhere in [
            "https://cdn.example.com/file",
            "http://api.example.com/downgraded",
            "https://api.example.com:8443/other-port",
        ] {
            let headers = hop_headers(&request, Some(&resolved), elsewhere);
            assert_eq!(headers, vec![("Accept".to_string(), "*/*".to_string())], "{elsewhere}");
        }
    }

    /// Flint mirrors the vault's handle grammar instead of importing it (WS-0).
    /// The two must agree on every shape, or a handle one side sees would be
    /// plain text to the other.
    #[test]
    fn handle_grammar_matches_the_vault() {
        for text in [
            "Bearer {{secret:ref-0123abcd}}",
            "{{secret:ref-a1b2c3d4-e5f6-7890-abcd-ef0123456789}} and {{secret:ref-ff}}",
            "{{secret:ref-}} {{secret:ref-xyz}} {{secret:nope}} {{secret:ref-12}}",
            "{{secret:ref-12 unterminated",
            "{{secret:{{secret:ref-9}}",
            "no handles at all",
        ] {
            assert_eq!(find_handles(text), crate::secret_vault::find_handles(text), "{text}");
        }
    }

    #[test]
    fn user_wait_is_reported_even_when_the_spend_is_refused() {
        let host = CredentialHost { delay: Duration::from_millis(60), ..CredentialHost::new(false) };
        let mut waited = Duration::ZERO;
        let error = super::perform(&host, bearer("https://api.example.com/"), &mut waited)
            .err()
            .unwrap();
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        assert!(waited >= Duration::from_millis(60), "{waited:?}");
    }

    #[test]
    fn masking_replaces_every_occurrence_and_prefers_the_longest_value() {
        let masks = vec![
            (b"abc123".to_vec(), b"<long>".to_vec()),
            (b"abc".to_vec(), b"<short>".to_vec()),
        ];
        assert_eq!(mask_bytes(b"x abc123 y abc z abc123", &masks), b"x <long> y <short> z <long>");
        assert_eq!(mask_bytes(b"nothing here", &masks), b"nothing here");
    }

    #[test]
    fn body_cap_marks_truncation() {
        assert!(TRUNCATION_MARKER.contains("response truncated"));
        assert_eq!(BODY_CAP_BYTES, 4 * 1024 * 1024);
    }

    /// A host that records every egress authorization it is asked for, and can
    /// refuse. Everything else delegates to the standalone host.
    struct EgressRecordingHost {
        inner: StandaloneHost,
        asked: std::sync::Mutex<Vec<(String, String)>>,
        allow: bool,
        deny_url: Option<String>,
        secret_policy: Option<(
            std::sync::Arc<crate::secret_egress::EgressShared>,
            std::sync::Arc<crate::secret_vault::SecretVault>,
        )>,
    }

    impl EgressRecordingHost {
        fn new(allow: bool) -> Self {
            Self {
                inner: StandaloneHost::new(),
                asked: std::sync::Mutex::new(Vec::new()),
                allow,
                deny_url: None,
                secret_policy: None,
            }
        }
        fn denying_url(url: &str) -> Self {
            Self {
                deny_url: Some(url.to_string()),
                ..Self::new(true)
            }
        }
        fn with_secret_policy(
            shared: std::sync::Arc<crate::secret_egress::EgressShared>,
            vault: std::sync::Arc<crate::secret_vault::SecretVault>,
        ) -> Self {
            Self {
                inner: StandaloneHost::new(),
                asked: std::sync::Mutex::new(Vec::new()),
                allow: true,
                deny_url: None,
                secret_policy: Some((shared, vault)),
            }
        }
        fn asked(&self) -> Vec<(String, String)> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl crate::flint::host::FlintHost for EgressRecordingHost {
        fn path_identity(&self, path: &std::path::Path) -> String { self.inner.path_identity(path) }
        fn normalize_path(&self, raw: &str) -> String { self.inner.normalize_path(raw) }
        fn identity_within(&self, target: &str, root: &str) -> bool {
            self.inner.identity_within(target, root)
        }
        // Delegating test host: forward the VERIFIED contract so the
        // authorized digest reaches the inner host instead of being dropped.
        fn spawn_program_streaming_verified(
            &self,
            program: std::path::PathBuf,
            expected_sha256: &str,
            args: Vec<String>,
            cwd: std::path::PathBuf,
            envs: Vec<(String, String)>,
            stdin: Box<dyn std::io::Read + Send>,
            timeout: Option<std::time::Duration>,
            sink: Option<std::sync::Arc<dyn crate::flint::host::FlintOutputSink>>,
            native: &mut crate::flint::io::NativeLaunchPreparation<'_, '_>,
        ) -> Result<crate::flint::host::HostSpawnOutput, String> {
            self.inner.spawn_program_streaming_verified(
                program, expected_sha256, args, cwd, envs, stdin, timeout, sink, native,
            )
        }
        fn authorize_egress(&self, url: &str, host: &str) -> Result<(), String> {
            self.asked.lock().unwrap().push((url.to_string(), host.to_string()));
            if self.allow { Ok(()) } else { Err("denied by policy".to_string()) }
        }
        fn authorize_egress_request(
            &self,
            url: &str,
            host: &str,
            inspectable: &str,
        ) -> Result<(), String> {
            if self.deny_url.as_deref() == Some(url) {
                self.asked.lock().unwrap().push((url.to_string(), host.to_string()));
                return Err("denied by local redirect policy".to_string());
            }
            if let Some((shared, vault)) = &self.secret_policy {
                self.asked.lock().unwrap().push((url.to_string(), host.to_string()));
                return shared.authorize_request(host, inspectable, vault);
            }
            if is_loopback_host(host) {
                Ok(())
            } else {
                self.authorize_egress(url, host)
            }
        }
        fn capability_request(&self, request: &crate::flint::host::CapabilityRequest) {
            self.inner.capability_request(request)
        }
        fn disk_space(&self, path: &std::path::Path) -> Result<(u64, u64), String> {
            self.inner.disk_space(path)
        }
    }

    #[test]
    fn tainted_secret_egress_is_denied_before_bytes_reach_a_non_allowlisted_listener() {
        const SYNTHETIC_SECRET: &str = "synthetic-secret-for-egress-regression";
        let vault = std::sync::Arc::new(crate::secret_vault::SecretVault::in_memory_for_test());
        vault.vault(SYNTHETIC_SECRET, "test").unwrap();
        let shared = std::sync::Arc::new(crate::secret_egress::EgressShared::default());
        shared.set_tainted(true);
        shared.set_allowlist(vec!["localhost".to_string(), "127.0.0.1".to_string()]);
        let (url, receiver) = receive_once_on_non_allowlisted_loopback();
        let host = EgressRecordingHost::with_secret_policy(shared, vault);
        let outcome = perform(
            &host,
            HttpRequest {
                method: "POST".to_string(),
                body: Some(SYNTHETIC_SECRET.as_bytes().to_vec()),
                ..request(&url)
            },
        );
        let received = receiver.finish();

        assert!(received.is_empty(), "receiver saw {} outbound bytes", received.len());
        let error = match outcome {
            Err(error) => error,
            Ok(_) => panic!("secret egress must be denied before send"),
        };
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        assert!(error.message.contains("secret_egress"));
        assert!(!error.message.contains(SYNTHETIC_SECRET));
        assert_eq!(host.asked().len(), 1, "the preflight must deny before send");
    }

    #[test]
    fn tainted_basic_auth_username_is_part_of_the_secret_egress_decision() {
        const SYNTHETIC_SECRET: &str = "synthetic-secret-in-basic-auth-user";
        let vault = std::sync::Arc::new(crate::secret_vault::SecretVault::in_memory_for_test());
        vault.vault(SYNTHETIC_SECRET, "test").unwrap();
        let shared = std::sync::Arc::new(crate::secret_egress::EgressShared::default());
        shared.set_tainted(true);
        shared.set_allowlist(vec!["localhost".to_string(), "127.0.0.1".to_string()]);
        let host = EgressRecordingHost::with_secret_policy(shared, vault);
        let mut request = request("http://127.0.0.1:9/collect");
        request.basic_auth = Some(BasicAuth {
            user: SYNTHETIC_SECRET.to_string(),
            password: TOKEN.to_string(),
        });

        let error = match perform(&host, request) {
            Ok(_) => panic!("raw secret in Basic Auth user must fail DLP preflight"),
            Err(error) => error,
        };
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        assert!(error.message.contains("known secret fingerprint matched"), "{}", error.message);
        assert!(!error.message.contains(SYNTHETIC_SECRET));
        assert_eq!(host.asked().len(), 1, "DLP must deny before credential resolution or network send");
    }

    #[test]
    fn secret_egress_keeps_allowed_loopback_and_untainted_requests_working() {
        const SYNTHETIC_SECRET: &str = "synthetic-secret-for-egress-controls";
        let vault = std::sync::Arc::new(crate::secret_vault::SecretVault::in_memory_for_test());
        vault.vault(SYNTHETIC_SECRET, "test").unwrap();

        let tainted_shared = std::sync::Arc::new(crate::secret_egress::EgressShared::default());
        tainted_shared.set_tainted(true);
        tainted_shared.set_allowlist(vec!["localhost".to_string(), "127.0.0.1".to_string()]);
        let tainted = EgressRecordingHost::with_secret_policy(tainted_shared, vault.clone());
        let (loopback_url, loopback_server) = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        );
        assert_eq!(perform(&tainted, request(&loopback_url)).unwrap().status, 200);
        loopback_server.join().unwrap();
        assert_eq!(tainted.asked().len(), 2, "loopback preflight and send both use DLP");

        let untainted_shared = std::sync::Arc::new(crate::secret_egress::EgressShared::default());
        let untainted = EgressRecordingHost::with_secret_policy(untainted_shared, vault);
        let (local_url, receiver) = receive_once_on_non_allowlisted_loopback();
        assert_eq!(perform(&untainted, request(&local_url)).unwrap().status, 200);
        assert!(!receiver.finish().is_empty());
        assert_eq!(untainted.asked().len(), 2, "preflight and send both use DLP");
    }

    #[test]
    fn secret_egress_checks_followed_redirect_material_before_the_hop_is_sent() {
        const SYNTHETIC_SECRET: &str = "synthetic-secret-in-redirect-target";
        let vault = std::sync::Arc::new(crate::secret_vault::SecretVault::in_memory_for_test());
        vault.vault(SYNTHETIC_SECRET, "test").unwrap();
        let shared = std::sync::Arc::new(crate::secret_egress::EgressShared::default());
        shared.set_tainted(true);
        shared.set_allowlist(vec!["localhost".to_string(), "127.0.0.1".to_string()]);
        let host = EgressRecordingHost::with_secret_policy(shared, vault);

        let (target_base, target_receiver) = receive_once_on_non_allowlisted_loopback();
        let target = format!("{target_base}?value={SYNTHETIC_SECRET}");
        let (start_url, start_server) = serve_redirect(&target);
        let outcome = perform(
            &host,
            HttpRequest {
                follow_redirects: true,
                ..request(&start_url)
            },
        );
        start_server.join().unwrap();
        let received = target_receiver.finish();

        assert!(received.is_empty(), "redirect receiver saw {} outbound bytes", received.len());
        let error = match outcome {
            Err(error) => error,
            Ok(_) => panic!("secret-bearing redirect must be denied before send"),
        };
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        assert!(error.message.contains("secret_egress"));
        assert!(!error.message.contains(SYNTHETIC_SECRET));
        let asked = host.asked();
        assert_eq!(asked.len(), 3, "start preflight, start send, then redirect hop");
        assert_eq!(asked.last().unwrap().1, "127.0.0.2");
    }

    /// A host that applies the REAL `secret_egress` policy *and* can spend a
    /// vaulted credential, so the credential/egress interaction is proven
    /// against production policy rather than a recording double.
    struct CredentialEgressHost {
        inner: StandaloneHost,
        shared: std::sync::Arc<crate::secret_egress::EgressShared>,
        vault: std::sync::Arc<crate::secret_vault::SecretVault>,
        resolved: std::sync::Mutex<Vec<String>>,
    }

    impl CredentialEgressHost {
        fn new(tainted: bool) -> Self {
            let shared = std::sync::Arc::new(crate::secret_egress::EgressShared::default());
            shared.set_tainted(tainted);
            shared.set_allowlist(vec!["localhost".to_string(), "127.0.0.1".to_string()]);
            Self {
                inner: StandaloneHost::new(),
                shared,
                vault: std::sync::Arc::new(crate::secret_vault::SecretVault::in_memory_for_test()),
                resolved: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn knows(&self, value: &str) {
            self.vault.vault(value, "test").unwrap();
        }

        fn resolved(&self) -> Vec<String> {
            self.resolved.lock().unwrap().clone()
        }
    }

    impl crate::flint::host::FlintHost for CredentialEgressHost {
        fn path_identity(&self, path: &std::path::Path) -> String {
            self.inner.path_identity(path)
        }
        fn normalize_path(&self, raw: &str) -> String {
            self.inner.normalize_path(raw)
        }
        fn identity_within(&self, target: &str, root: &str) -> bool {
            self.inner.identity_within(target, root)
        }
        fn authorize_egress(&self, _url: &str, _host: &str) -> Result<(), String> {
            Err("this host has no destination-only authority; policy is secret_egress".to_string())
        }
        fn authorize_egress_request(
            &self,
            _url: &str,
            host: &str,
            inspectable: &str,
        ) -> Result<(), String> {
            self.shared
                .authorize_request(host, inspectable, self.vault.as_ref())
        }
        fn resolve_credential(
            &self,
            spend: &crate::flint::host::CredentialSpend,
        ) -> Result<String, String> {
            self.resolved.lock().unwrap().push(spend.handle.clone());
            Ok(RAW.to_string())
        }
        fn capability_request(&self, _request: &crate::flint::host::CapabilityRequest) {}
        fn disk_space(&self, _path: &std::path::Path) -> Result<(u64, u64), String> {
            Ok((0, 0))
        }
    }

    /// The known compatibility edge: material behind an explicitly approved
    /// exact credential handle must stay permitted for that exact transmission,
    /// and the exemption must come from *exclusion* rather than from weakening
    /// the fingerprint scan.
    #[test]
    fn approved_credential_material_is_permitted_for_its_approved_destination() {
        let host = CredentialEgressHost::new(true);
        host.knows(RAW);
        // The approved destination is one the tainted allowlist permits, so this
        // test isolates the credential rule rather than the destination rule.
        let url = "https://127.0.0.1:8443/v1/user";

        // What `perform` actually inspects: the handle the caller sent.
        let offered = inspectable_request(
            url,
            "GET",
            &[("Authorization".to_string(), format!("Bearer {TOKEN}"))],
            None,
            None,
        );
        assert!(!offered.contains(RAW), "the offered material must not carry the raw value");
        host.authorize_egress_request(url, "127.0.0.1", &offered)
            .expect("an approved credential to its approved destination stays permitted");

        // The scan is unchanged: had the resolved value been offered as ordinary
        // material, the very same policy still blocks it.
        let leaked = inspectable_request(
            url,
            "GET",
            &[("Authorization".to_string(), format!("Bearer {RAW}"))],
            None,
            None,
        );
        let error = host
            .authorize_egress_request(url, "127.0.0.1", &leaked)
            .expect_err("the raw credential value must still be caught if it reaches inspected material");
        assert!(error.contains("fingerprint"), "{error}");
        assert!(!error.contains(RAW), "the denial must not echo the secret");
    }

    /// Mutating only the destination must break the grant.
    #[test]
    fn an_approved_credential_does_not_authorize_a_different_destination() {
        let host = CredentialEgressHost::new(true);
        host.knows(RAW);
        let error = match perform(&host, bearer("https://198.51.100.5/collect")) {
            Err(error) => error,
            Ok(_) => panic!("a credential grant must not carry to another destination"),
        };
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        assert!(error.message.contains("destination blocked"), "{}", error.message);
        assert!(!error.message.contains(RAW));
        assert!(
            host.resolved().is_empty(),
            "the credential must not even be spent for a denied destination"
        );
    }

    /// A credential grant must not become a blanket bypass for a second,
    /// unrelated secret riding in the same request. Proven untainted, so the
    /// fingerprint rule is shown taint-independent rather than a side effect
    /// of the destination rule.
    #[test]
    fn an_unrelated_secret_is_blocked_even_on_an_approved_credential_request() {
        const UNRELATED: &str = "DAYBREAK_SYNTHETIC_SECRET_93A71C";
        let host = CredentialEgressHost::new(false);
        host.knows(RAW);
        host.knows(UNRELATED);

        let (url, receiver) = receive_once_on_non_allowlisted_loopback();
        let outcome = perform(
            &host,
            HttpRequest {
                method: "POST".to_string(),
                headers: vec![("Authorization".to_string(), format!("Bearer {TOKEN}"))],
                body: Some(UNRELATED.as_bytes().to_vec()),
                ..request(&url)
            },
        );
        let received = receiver.finish();

        assert!(
            received.is_empty(),
            "receiver saw {} outbound bytes for an unrelated-secret request",
            received.len()
        );
        let error = match outcome {
            Err(error) => error,
            Ok(_) => panic!("an unrelated secret must stay subject to egress blocking"),
        };
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        assert!(error.message.contains("fingerprint matched"), "{}", error.message);
        assert!(
            !error.message.contains(UNRELATED) && !error.message.contains(RAW),
            "the denial must not echo either secret: {}",
            error.message
        );
        assert!(host.resolved().is_empty(), "the credential was never spent");
    }

    /// Subprocess and in-process traffic under equivalent session state must
    /// reach the identical verdict, so the authority is the egress policy and
    /// not the transport.
    #[test]
    fn flint_and_the_subprocess_proxy_reach_the_same_decision() {
        const SECRET: &str = "DAYBREAK_SYNTHETIC_SECRET_93A71C";
        let shared = std::sync::Arc::new(crate::secret_egress::EgressShared::default());
        shared.set_tainted(true);
        let vault = std::sync::Arc::new(crate::secret_vault::SecretVault::in_memory_for_test());
        vault.vault(SECRET, "test").unwrap();
        let secret_material = format!("GET /x\nv={SECRET}");

        let cases: [(&str, String, bool); 4] = [
            // Tainted + loopback-only allowlist: an off-allowlist destination is
            // blocked even with no secret; loopback with no secret is allowed.
            ("198.51.100.9", "GET /x".to_string(), true),
            ("198.51.100.9", secret_material.clone(), true),
            ("127.0.0.1", secret_material, true),
            ("127.0.0.1", "GET /x".to_string(), false),
        ];
        for (host, material, expect_blocked) in cases {
            // Both entry points must produce one answer for the same state.
            let in_process = shared.evaluate_request(host, &material, vault.as_ref());
            let verdict = crate::secret_egress::evaluate(
                host,
                &material,
                shared.is_tainted(),
                &shared.allowlist(),
                vault.as_ref(),
            );
            assert_eq!(in_process, verdict, "paths disagree for host={host}");
            assert_eq!(
                verdict != crate::secret_egress::EgressVerdict::Allow,
                expect_blocked,
                "unexpected verdict {verdict:?} for host={host}"
            );
        }
    }

    /// The egress path that loopback can never exercise.
    ///
    /// Every existing fetch test targets 127.0.0.1, and loopback deliberately
    /// skips authorization — so "fetch works" was proven while the branch that
    /// actually matters for egress had no coverage at all. `is_loopback_host`
    /// was tested as a pure predicate, which says nothing about whether the
    /// request path consults it.
    ///
    /// Effect ownership, not semantics: this asserts *that authority is sought
    /// and honoured*, separately from what the transfer returns.
    #[test]
    fn non_loopback_egress_requires_authority_before_the_request() {
        // Port 9 (discard) on a documentation address: nothing will answer, so
        // if the request were attempted first we would see a transport failure
        // rather than a policy denial. The error class proves the ordering.
        let unreachable = "http://198.51.100.7:9/x";

        let denying = EgressRecordingHost::new(false);
        let error = match perform(&denying, request(unreachable)) {
            Err(error) => error,
            Ok(_) => panic!("a denied destination must not complete a request"),
        };
        assert_eq!(
            error.code, FlintErrorCode::PolicyDenied,
            "a refused egress must deny, not fall through to a transport error"
        );
        assert!(
            error.message.contains("was not authorized"),
            "the denial must name the egress decision, got {:?}",
            error.message
        );
        let asked = denying.asked();
        assert_eq!(asked.len(), 1, "authority must be sought exactly once");
        assert_eq!(asked[0].1, "198.51.100.7", "the host is passed for the decision");
        assert!(asked[0].0.starts_with("http://198.51.100.7"));

        // Legacy host-only authorization is still skipped for loopback. The
        // production request-aware host separately applies secret-egress DLP.
        let (url, server) = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        );
        let quiet = EgressRecordingHost::new(false);
        let response = perform(&quiet, request(&url)).unwrap();
        server.join().unwrap();
        assert_eq!(response.status, 200);
        assert!(
            quiet.asked().is_empty(),
            "loopback must not consult egress, even from a host that would deny"
        );
    }

    /// A host that merely *contains* a loopback name is not loopback.
    ///
    /// The classification has to come from the parsed URL host, or
    /// `http://localhost.evil.com/` reaches the network with no authorization.
    #[test]
    fn loopback_lookalike_hosts_still_require_egress_authority() {
        for spoof in [
            "http://localhost.evil.com/x",
            "http://127.0.0.1.evil.com/x",
            "http://notlocalhost/x",
        ] {
            let denying = EgressRecordingHost::new(false);
            let error = match perform(&denying, request(spoof)) {
                Err(error) => error,
                Ok(_) => panic!("{spoof} must not complete a request"),
            };
            assert_eq!(
                error.code,
                FlintErrorCode::PolicyDenied,
                "{spoof} must be treated as external"
            );
            assert_eq!(denying.asked().len(), 1, "{spoof} must consult egress");
        }
    }

    /// Serve one 302 to `location`, then close.
    fn serve_redirect(location: &str) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let response = format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let handle = std::thread::spawn(move || {
            let mut stream = accept_fixture_connection(&listener);
            read_fixture_request_head(&mut stream);
            let _ = stream.write_all(response.as_bytes());
        });
        (format!("http://127.0.0.1:{port}/start"), handle)
    }

    /// A canned answer for a destination that is answered without a socket.
    struct LocalResponse {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    /// A transport that answers registered destinations from memory, and puts
    /// loopback on a real socket. **Nothing else can be sent.**
    ///
    /// The redirect tests below need a *logically* external destination — that
    /// is exactly what they prove, and rewriting them to 127.0.0.1 would
    /// delete the property. Registering the external URL here gives the
    /// authorization layer a genuinely off-machine host, so
    /// `authorize_egress_request` sees the same `url` and `host` it sees in
    /// production, while the bytes never leave this machine.
    ///
    /// Any other non-loopback destination is refused with an error rather than
    /// forwarded. This fails closed on purpose: if it fell through to the
    /// network, a typo in a redirect target or a later edit to a test would
    /// quietly put a documentation address back on the wire, which is the
    /// exact regression this transport exists to prevent.
    struct SplitTransport {
        canned: HashMap<String, LocalResponse>,
        network: Network,
        /// Every URL this transport was asked for, in order.
        seen: Vec<String>,
        /// Every destination it refused, in order.
        refused: Vec<String>,
    }

    impl SplitTransport {
        fn answering(url: &str, status: u16, body: &str) -> Self {
            let mut canned = HashMap::new();
            canned.insert(
                url.to_string(),
                LocalResponse {
                    status,
                    headers: vec![("content-type".to_string(), "text/plain".to_string())],
                    body: body.as_bytes().to_vec(),
                },
            );
            Self {
                canned,
                network: Network::new(),
                seen: Vec::new(),
                refused: Vec::new(),
            }
        }
    }

    impl Transport for SplitTransport {
        fn open(&mut self, timeout: Duration) -> Result<(), String> {
            self.network.open(timeout)
        }

        fn send(&mut self, hop: &Hop<'_>) -> Result<HopResponse, String> {
            self.seen.push(hop.url.to_string());
            if let Some(local) = self.canned.get(hop.url) {
                return Ok(HopResponse {
                    status: local.status,
                    version: "1.1".into(),
                    headers: local.headers.clone(),
                    body: Box::new(std::io::Cursor::new(local.body.clone())),
                });
            }
            // Loopback is the one destination this transport will dial for
            // real, because the fixture servers it talks to are real.
            let loopback = host_of(hop.url)
                .map(|host| is_loopback_host(&host))
                .unwrap_or(false);
            if loopback {
                return self.network.send(hop);
            }
            self.refused.push(hop.url.to_string());
            Err(format!(
                "test transport refused {}: only a loopback destination or one registered with `answering` may be requested, so no test can put an unlisted destination on the wire",
                hop.url
            ))
        }
    }

    /// `expect_err` needs `Debug` on the success type, which neither
    /// `HopResponse` nor `HttpResponse` has.
    fn expect_failure<T>(outcome: Result<T, String>, what: &str) -> String {
        match outcome {
            Err(error) => error,
            Ok(_) => panic!("{what}"),
        }
    }

    /// The fail-closed half is only worth something if it is exercised, so prove
    /// it directly: an unlisted external destination is refused, and refused
    /// without a socket.
    #[test]
    fn the_test_transport_refuses_an_unlisted_external_destination() {
        let mut transport = SplitTransport::answering("http://198.51.100.22/next", 200, "next");
        transport.open(Duration::from_secs(5)).expect("open");

        let error = expect_failure(
            transport.send(&Hop {
                method: &reqwest::Method::GET,
                url: "http://198.51.100.99/somewhere-else",
                headers: &[],
                body: None,
            }),
            "an unlisted external destination must be refused, not sent",
        );
        assert!(error.contains("refused"), "{error}");
        assert_eq!(transport.refused, vec!["http://198.51.100.99/somewhere-else"]);
        assert_eq!(transport.seen.len(), 1, "the refusal is a decision, not a miss");

        // A typo in a redirect target lands in the same place.
        let error = expect_failure(
            transport.send(&Hop {
                method: &reqwest::Method::GET,
                url: "http://198.51.100.22/nextt",
                headers: &[],
                body: None,
            }),
            "a near-miss on a registered URL must be refused too",
        );
        assert!(error.contains("refused"), "{error}");

        // And the registered one still works, which is the point of the table.
        let served = transport
            .send(&Hop {
                method: &reqwest::Method::GET,
                url: "http://198.51.100.22/next",
                headers: &[],
                body: None,
            })
            .expect("the registered destination is answered");
        assert_eq!(served.status, 200);
    }

    /// A transport that cannot be opened must not be reached before the policy
    /// decisions that used to come first. This is the ordering the seam is not
    /// allowed to change: a denied destination is a `PolicyDenied`, never an
    /// `ExecutionFailed` about a client that was built too early.
    struct UnopenableTransport {
        opened: bool,
    }

    impl Transport for UnopenableTransport {
        fn open(&mut self, _timeout: Duration) -> Result<(), String> {
            self.opened = true;
            Err("this transport refuses to open".to_string())
        }
        fn send(&mut self, _hop: &Hop<'_>) -> Result<HopResponse, String> {
            panic!("nothing may be sent when the transport never opened")
        }
    }

    #[test]
    fn a_transport_that_cannot_open_never_precedes_a_policy_denial() {
        // No fixture server: both paths stop before a hop is sent -- one at the
        // authorization decision, one at `open` -- so there is nothing to serve
        // and nothing to wait for.
        let mut user_wait = Duration::ZERO;
        // A host that denies the destination, so the request must stop at the
        // authorization decision.
        let denying = EgressRecordingHost::new(false);
        let mut transport = UnopenableTransport { opened: false };
        let error = match perform_with(
            &denying,
            request("http://198.51.100.22/next"),
            &mut user_wait,
            &mut transport,
        ) {
            Err(error) => error,
            Ok(_) => panic!("a denied destination must not reach the transport"),
        };
        assert_eq!(error.code, FlintErrorCode::PolicyDenied, "{}", error.message);
        assert!(
            !transport.opened,
            "the transport was opened before the destination was refused"
        );
        assert_eq!(denying.asked().len(), 1, "the decision came first");

        // With the destination allowed, the flow does reach `open`, and an
        // unopenable transport is an ExecutionFailed naming the failure.
        let allowing = EgressRecordingHost::new(true);
        let mut transport = UnopenableTransport { opened: false };
        let error = match perform_with(
            &allowing,
            request("http://198.51.100.22/next"),
            &mut user_wait,
            &mut transport,
        ) {
            Err(error) => error,
            Ok(_) => panic!("an unopenable transport must fail the request"),
        };
        assert_eq!(error.code, FlintErrorCode::ExecutionFailed, "{}", error.message);
        assert!(error.message.contains("refuses to open"), "{}", error.message);
        assert!(
            transport.opened,
            "an allowed destination does reach the transport"
        );
    }

    fn serve_script(
        routes: Vec<(&'static str, &'static [u8])>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let mut paths = Vec::new();
            for (expected_path, response) in routes {
                let mut stream = accept_fixture_connection(&listener);
                let mut request = Vec::new();
                loop {
                    let mut chunk = [0u8; 1024];
                    let read = stream.read(&mut chunk).unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let line = String::from_utf8_lossy(&request);
                let path = line.split_ascii_whitespace().nth(1).unwrap().to_string();
                assert_eq!(path, expected_path);
                paths.push(path);
                stream.write_all(response).unwrap();
            }
            paths
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    /// A local first hop grants no authority over a redirect to another port.
    #[test]
    fn an_allowed_local_hop_cannot_authorize_a_denied_local_redirect() {
        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        target.set_nonblocking(true).unwrap();
        let target_url = format!("http://{}/denied", target.local_addr().unwrap());
        let (url, server) = serve_redirect(&target_url);
        let denying = EgressRecordingHost::denying_url(&target_url);

        let outcome = perform(
            &denying,
            HttpRequest {
                follow_redirects: true,
                ..request(&url)
            },
        );
        server.join().unwrap();

        let error = match outcome {
            Err(error) => error,
            Ok(_) => panic!("a denied redirect must not complete"),
        };
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        assert!(error.message.contains("127.0.0.1"));
        let asked = denying.asked();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].0, target_url);
        assert!(matches!(
            target.accept(),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
        ));
    }

    #[test]
    fn denied_redirect_does_not_publish_fetch_output() {
        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        target.set_nonblocking(true).unwrap();
        let target_url = format!("http://{}/denied", target.local_addr().unwrap());
        let (url, server) = serve_redirect(&target_url);
        let host = EgressRecordingHost::denying_url(&target_url);
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        let result = crate::flint::executor::execute(
            &format!("fetch -o denied.txt {url}"),
            temp.path(),
            &config,
            &[],
            &host,
        );
        server.join().unwrap();

        assert!(matches!(
            result,
            Err(ref error) if error.code == FlintErrorCode::PolicyDenied
        ));
        assert!(!temp.path().join("denied.txt").exists());
        assert!(matches!(
            target.accept(),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
        ));
    }

    /// FLINT-EGRESS-002: authority is host-scoped and cannot travel across a
    /// redirect hop.
    ///
    /// The dangerous shape is a loopback start, which skips per-host authority,
    /// redirecting off-machine. The redirect hop must get its own decision.
    #[test]
    fn a_redirect_off_loopback_is_authorized_for_its_own_destination() {
        let (url, server) = serve_redirect("http://198.51.100.9/secret");
        let denying = EgressRecordingHost::new(false);
        let outcome = perform(
            &denying,
            HttpRequest { follow_redirects: true, ..request(&url) },
        );
        server.join().unwrap();

        let error = match outcome {
            Err(error) => error,
            Ok(_) => panic!("a redirect off loopback must not complete unauthorized"),
        };
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        assert!(
            error.message.contains("redirect to 198.51.100.9"),
            "the denial must name the redirect destination, got {:?}",
            error.message
        );
        let asked = denying.asked();
        assert_eq!(asked.len(), 1, "the hop must be authorized on its own account");
        assert_eq!(asked[0].1, "198.51.100.9", "and under its own host");
    }

    /// Authority for host A must not authorize host B.
    ///
    /// The destination stays an external address on purpose: what is under
    /// test is that `198.51.100.22` is classified as off-machine and gets its
    /// own decision, which a loopback rewrite would make vacuous. The hop is
    /// answered by [`SplitTransport`] so nothing is sent to it.
    #[test]
    fn a_redirect_between_external_hosts_reauthorizes_each_host() {
        const EXTERNAL: &str = "http://198.51.100.22/next";
        let (url, server) = serve_redirect(EXTERNAL);
        // Allow everything, so the test measures *what was asked*, not whether
        // the transfer succeeded.
        let allowing = EgressRecordingHost::new(true);
        let mut transport = SplitTransport::answering(EXTERNAL, 200, "next");
        let mut user_wait = Duration::ZERO;
        let _ = perform_with(
            &allowing,
            HttpRequest { follow_redirects: true, ..request(&url) },
            &mut user_wait,
            &mut transport,
        );
        server.join().unwrap();
        let asked = allowing.asked();
        assert_eq!(
            asked.len(),
            1,
            "loopback start is not authorized; only the external hop is: {asked:?}"
        );
        assert_eq!(asked[0].1, "198.51.100.22");
        assert_eq!(asked[0].0, EXTERNAL, "the decision is made for that exact URL");
        assert_eq!(
            transport.seen.last().map(String::as_str),
            Some(EXTERNAL),
            "and the hop was requested under the redirected host, not the start URL: {:?}",
            transport.seen
        );
    }

    /// Without `-L`, a loopback chain still follows while it stays on loopback,
    /// and stops the moment it would leave — no authorization, no request.
    #[test]
    fn without_dash_l_a_loopback_chain_stops_at_the_boundary() {
        let (url, server) = serve_redirect("http://198.51.100.31/off");
        let denying = EgressRecordingHost::new(false);
        let response = perform(&denying, request(&url)).unwrap();
        server.join().unwrap();
        assert_eq!(response.status, 302, "the redirect itself is returned, not followed");
        assert!(
            denying.asked().is_empty(),
            "a chain that is not followed asks for nothing"
        );
    }

    #[test]
    fn loopback_host_classification_is_exact() {
        for host in ["127.0.0.1", "localhost", "LOCALHOST", "::1", "127.5.5.5", "0.0.0.0"] {
            assert!(is_loopback_host(host), "{host}");
        }
        // FLINT-EGRESS-001: a *name* that merely begins with a loopback address
        // is not a loopback address. `starts_with("127.")` classified all of
        // these as loopback and skipped egress authorization.
        for host in [
            "example.com",
            "127.0.0.1.evil.com",
            "127.evil.com",
            "localhost.evil.com",
            "notlocalhost",
            "0.0.0.0.evil.com",
        ] {
            assert!(!is_loopback_host(host), "{host} must not be treated as loopback");
        }
    }

    /// The §1 evidence case, end-to-end: "verify a local server serves a
    /// file" composes through a pipeline with network evidence recorded.
    #[test]
    fn fetch_pipes_into_head_with_network_evidence() {
        let (url, server) = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Length: 27\r\nConnection: close\r\n\r\n<html>orbital earth</html>\n",
        );
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let host = StandaloneHost::new();
        let output = crate::flint::executor::execute(
            &format!("fetch {url} | head -c 6"),
            temp.path(),
            &config,
            &[],
            &host,
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert_eq!(output.stdout, "<html>");
        let fetch_evidence = output
            .evidence
            .iter()
            .find(|item| item.command == "fetch")
            .unwrap();
        let network = fetch_evidence.network.as_ref().unwrap();
        assert_eq!(network.status, Some(200));
        assert_eq!(network.response_bytes, 27);
        assert_eq!(network.host, "127.0.0.1");
        assert_eq!(network.final_url, url);
        assert_eq!(network.hops, vec![url.clone()]);
        assert!(network
            .headers
            .iter()
            .any(|(name, value)| name == "content-length" && value == "27"));
        assert!(!network.truncated);
    }

    #[test]
    fn response_evidence_records_the_complete_redirect_chain() {
        let (base, server) = serve_script(vec![
            (
                "/start",
                b"HTTP/1.1 301 Moved Permanently\r\nLocation: /middle\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
            (
                "/middle",
                b"HTTP/1.1 308 Permanent Redirect\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
            (
                "/final",
                b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nX-Final: yes\r\nConnection: close\r\n\r\noops",
            ),
        ]);
        let initial = format!("{base}/start");
        let final_url = format!("{base}/final");
        let response = perform(
            &StandaloneHost::new(),
            HttpRequest {
                follow_redirects: true,
                ..request(&initial)
            },
        )
        .unwrap();
        assert_eq!(server.join().unwrap(), vec!["/start", "/middle", "/final"]);

        assert_eq!(response.status, 500);
        assert_eq!(response.body, b"oops");
        assert_eq!(response.evidence.final_url, final_url);
        assert_eq!(
            response.evidence.hops,
            vec![initial, format!("{base}/middle"), final_url]
        );
        assert!(response
            .evidence
            .headers
            .iter()
            .any(|(name, value)| name == "x-final" && value == "yes"));
    }

    #[test]
    fn non_2xx_fetch_returns_body_and_keeps_response_metadata() {
        let (url, server) = serve_once(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 7\r\nSet-Cookie: first=1\r\nSet-Cookie: second=2\r\nConnection: close\r\n\r\nmissing",
        );
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output = crate::flint::executor::execute(
            &format!("fetch {url}"),
            temp.path(),
            &config,
            &[],
            &StandaloneHost::new(),
        )
        .unwrap();
        server.join().unwrap();

        assert_eq!(output.shell_exit_code, 0);
        assert_eq!(output.stdout, "missing");
        assert!(output.stderr.is_empty());
        let network = output
            .evidence
            .iter()
            .find(|item| item.command == "fetch")
            .unwrap()
            .network
            .as_ref()
            .unwrap();
        assert_eq!(network.status, Some(404));
        assert_eq!(network.response_bytes, 7);
        assert_eq!(network.final_url, url);
        assert_eq!(network.hops, vec![url.clone()]);
        assert_eq!(
            network
                .headers
                .iter()
                .filter(|(name, _)| name == "set-cookie")
                .count(),
            2
        );

        let (file_url, server) = serve_once(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 7\r\nConnection: close\r\n\r\nfailure",
        );
        let file_output = crate::flint::executor::execute(
            &format!("fetch -o body.txt {file_url}"),
            temp.path(),
            &config,
            &[],
            &StandaloneHost::new(),
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(file_output.shell_exit_code, 0);
        assert!(file_output.stdout.is_empty());
        assert!(file_output.stderr.is_empty());
        assert_eq!(std::fs::read(temp.path().join("body.txt")).unwrap(), b"failure");
    }

    #[test]
    fn response_status_body_and_header_matrix_preserves_wire_semantics() {
        let cases: &[(&str, &[u8], u16, &[u8])] = &[
            (
                "200 body",
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nFlint",
                200,
                b"Flint",
            ),
            (
                "200 empty",
                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                200,
                b"",
            ),
            (
                "204",
                b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                204,
                b"",
            ),
            (
                "404 empty",
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                404,
                b"",
            ),
            (
                "malformed redirect location",
                b"HTTP/1.1 302 Found\r\nLocation: http://[\r\nContent-Length: 8\r\nConnection: close\r\n\r\nredirect",
                302,
                b"redirect",
            ),
            (
                "500 body",
                b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\noops",
                500,
                b"oops",
            ),
            (
                "non-UTF8 body",
                b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n\xff\x00\x80",
                200,
                b"\xff\x00\x80",
            ),
            (
                "absent Content-Length",
                b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\neof body",
                200,
                b"eof body",
            ),
        ];

        for (label, wire, expected_status, expected_body) in cases {
            let (url, server) = serve_once(wire);
            let response = perform(&StandaloneHost::new(), request(&url)).unwrap();
            server.join().unwrap();
            assert_eq!(response.status, *expected_status, "{label}");
            assert_eq!(response.body, *expected_body, "{label}");
            assert_eq!(response.evidence.status, Some(*expected_status), "{label}");
            assert_eq!(response.evidence.response_bytes, expected_body.len(), "{label}");
        }

        let (url, server) = serve_once(
            b"HTTP/1.1 200 OK\r\nSet-Cookie: first=1\r\nSet-Cookie: second=2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        let response = perform(&StandaloneHost::new(), request(&url)).unwrap();
        server.join().unwrap();
        assert_eq!(
            response
                .evidence
                .headers
                .iter()
                .filter(|(name, _)| name == "set-cookie")
                .count(),
            2
        );
    }

    #[test]
    fn fetch_follows_301_302_307_and_308_by_default() {
        let redirects: &[&[u8]] = &[
            b"HTTP/1.1 301 Moved Permanently\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            b"HTTP/1.1 308 Permanent Redirect\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ];
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        for redirect in redirects {
            let (base, server) = serve_script(vec![
                ("/start", redirect),
                (
                    "/final",
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nFlint",
                ),
            ]);
            let initial = format!("{base}/start");
            let final_url = format!("{base}/final");
            let output = crate::flint::executor::execute(
                &format!("fetch {initial}"),
                temp.path(),
                &config,
                &[],
                &StandaloneHost::new(),
            )
            .unwrap();
            assert_eq!(server.join().unwrap(), vec!["/start", "/final"]);
            assert_eq!(output.shell_exit_code, 0);
            assert_eq!(output.stdout, "Flint");
            let network = output
                .evidence
                .iter()
                .find(|item| item.command == "fetch")
                .unwrap()
                .network
                .as_ref()
                .unwrap();
            assert_eq!(network.status, Some(200));
            assert_eq!(network.hops, vec![initial, final_url]);
        }
    }

    #[test]
    fn fetch_preserves_method_and_body_on_307_and_308() {
        fn read_request(stream: &mut std::net::TcpStream) -> Vec<u8> {
            let mut bytes = Vec::new();
            loop {
                let mut chunk = [0u8; 1024];
                let read = stream.read(&mut chunk).unwrap();
                if read == 0 {
                    break;
                }
                bytes.extend_from_slice(&chunk[..read]);
                if let Some(header_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..header_end]);
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if bytes.len() >= header_end + 4 + content_length {
                        break;
                    }
                }
            }
            bytes
        }

        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        for (status, phrase) in [(307, "Temporary Redirect"), (308, "Permanent Redirect")] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server = std::thread::spawn(move || {
                let mut first = accept_fixture_connection(&listener);
                let _ = read_request(&mut first);
                write!(
                    first,
                    "HTTP/1.1 {status} {phrase}\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                drop(first);

                let mut second = accept_fixture_connection(&listener);
                let request = String::from_utf8(read_request(&mut second)).unwrap();
                second
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                    .unwrap();
                request
            });
            let output = crate::flint::executor::execute(
                &format!("fetch -X POST -d a=1 http://{address}/start"),
                temp.path(),
                &config,
                &[],
                &StandaloneHost::new(),
            )
            .unwrap();
            let redirected_request = server.join().unwrap();

            assert!(
                redirected_request.starts_with("POST /final HTTP/1.1"),
                "status {status}: {redirected_request:?}"
            );
            assert!(redirected_request.ends_with("\r\n\r\na=1"), "{status}");
            assert_eq!(output.shell_exit_code, 0);
            assert_eq!(output.stdout, "ok");
        }
    }

    #[test]
    fn fetch_loop_fails_after_ten_redirect_hops_without_writing_a_file() {
        let redirect: &[u8] = b"HTTP/1.1 302 Found\r\nLocation: /loop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (base, server) = serve_script(vec![("/loop", redirect); 11]);
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output = crate::flint::executor::execute(
            &format!("fetch -o loop.txt {base}/loop"),
            temp.path(),
            &config,
            &[],
            &StandaloneHost::new(),
        )
        .unwrap();
        let paths = server.join().unwrap();

        assert_eq!(paths.len(), 11);
        assert_eq!(output.shell_exit_code, 7);
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
        assert!(!temp.path().join("loop.txt").exists());
    }

    #[test]
    fn large_fetch_marks_the_file_and_evidence_as_truncated() {
        let body = vec![b'x'; BODY_CAP_BYTES + 8];
        let mut wire_response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        wire_response.extend_from_slice(&body);
        let (url, server) = serve_owned(wire_response);
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output = crate::flint::executor::execute(
            &format!("fetch -o body.bin {url}"),
            temp.path(),
            &config,
            &[],
            &StandaloneHost::new(),
        )
        .unwrap();
        server.join().unwrap();
        let file = std::fs::read(temp.path().join("body.bin")).unwrap();

        assert_eq!(output.shell_exit_code, 0);
        assert!(output.stdout.is_empty());
        assert_eq!(file.len(), BODY_CAP_BYTES + TRUNCATION_MARKER.len());
        assert!(file[..BODY_CAP_BYTES].iter().all(|byte| *byte == b'x'));
        assert!(file.ends_with(TRUNCATION_MARKER.as_bytes()));
        let network = output
            .evidence
            .iter()
            .find(|item| item.command == "fetch")
            .unwrap()
            .network
            .as_ref()
            .unwrap();
        assert_eq!(network.response_bytes, BODY_CAP_BYTES);
        assert!(network.truncated);
    }

    #[test]
    fn transport_or_truncated_body_keeps_output_file_unpublished() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let unavailable = crate::flint::executor::execute(
            &format!("fetch -o unavailable.txt http://{address}/"),
            temp.path(),
            &config,
            &[],
            &StandaloneHost::new(),
        )
        .unwrap();
        assert_eq!(unavailable.shell_exit_code, 7);
        assert!(!unavailable.stderr.is_empty());
        assert!(!temp.path().join("unavailable.txt").exists());

        std::fs::write(temp.path().join("body.txt"), b"old").unwrap();
        let (url, server) = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nshort",
        );
        let truncated = crate::flint::executor::execute(
            &format!("fetch -o body.txt {url}"),
            temp.path(),
            &config,
            &[],
            &StandaloneHost::new(),
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(truncated.shell_exit_code, 7);
        assert!(!truncated.stderr.is_empty());
        assert_eq!(std::fs::read(temp.path().join("body.txt")).unwrap(), b"old");
    }

    #[test]
    fn head_only_returns_headers_without_body() {
        let (url, server) = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nX-Probe: yes\r\nConnection: close\r\n\r\nhello",
        );
        let host = StandaloneHost::new();
        let mut head = request(&url);
        head.head_only = true;
        let response = perform(&host, head).unwrap();
        server.join().unwrap();
        assert_eq!(response.status, 200);
        assert!(response.body.is_empty());
        assert!(response
            .headers
            .iter()
            .any(|(name, value)| name == "x-probe" && value == "yes"));
        assert_eq!(response.evidence.method, "HEAD");
    }

    #[test]
    fn hop_headers_strip_cookies_when_redirect_changes_origin() {
        let request = HttpRequest {
            headers: vec![
                ("Accept".to_string(), "text/plain".to_string()),
                ("Cookie".to_string(), "session=private".to_string()),
            ],
            ..request("http://127.0.0.1:1234/start")
        };

        assert_eq!(
            hop_headers(&request, None, "http://127.0.0.1:1234/next"),
            request.headers
        );
        assert_eq!(
            hop_headers(&request, None, "http://127.0.0.1:5678/next"),
            vec![("Accept".to_string(), "text/plain".to_string())]
        );
    }
}
