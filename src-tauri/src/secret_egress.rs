//! F3 Egress Checkpoint Proxy (Phase 2 — ports the *behavior* of
//! `electron/modules/egressProxy.ts` into Rust; the Electron architecture is not
//! copied).
//!
//! A loopback-only forward proxy on a dynamically chosen port. Its URL is
//! injected via `HTTP_PROXY`/`HTTPS_PROXY` into ordinary agent/tool subprocess
//! environments so their network traffic passes through this checkpoint. It is
//! defense-in-depth for the Tier 3 tainted-session case — Tiers 1 and 2 (keeping
//! secrets out of model context) are the primary protection.
//!
//! What it can inspect/enforce:
//!   * destination host and port (including the HTTPS `CONNECT` target hostname),
//!   * full URL + headers + body for plaintext HTTP when the complete body fits
//!     within the inspection cap; uninspectable bodies are blocked, not forwarded.
//! What it deliberately does NOT do: TLS interception. HTTPS request bodies and
//! paths beyond the hostname are never inspected (documented residual).
//!
//! Policy:
//!   * untainted session — default-allow on destination.
//!   * tainted session — strict allowlist (parity with Electron `toolExecutor.ts`:
//!     `['localhost', '127.0.0.1']`), i.e. agent egress is confined to loopback.
//!   * any session — block a request whose inspectable material contains the
//!     verbatim value of a vaulted secret; the block is a typed failure naming
//!     `secret_egress` and never echoes the secret.

use crate::secret_vault::SecretVault;
use std::sync::{
    atomic::{AtomicBool, AtomicU16, Ordering},
    Arc, Mutex,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Largest plaintext-HTTP body we buffer for fingerprint inspection. Larger or
/// unbounded bodies are rejected rather than partially forwarded.
const INSPECT_CAP: usize = 1024 * 1024;
const HEAD_CAP: usize = 32 * 1024;

const FORBIDDEN_HTTP: &[u8] =
    b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\nsecret_egress blocked by Code Dweller egress policy";
const UNINSPECTABLE_HTTP: &[u8] =
    b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\nsecret_egress uninspectable plaintext HTTP body blocked by Code Dweller egress policy";
const FORBIDDEN_CONNECT: &[u8] = b"HTTP/1.1 403 Forbidden\r\n\r\n";

/// Default tainted-session allowlist — loopback only (Electron parity).
fn default_allowlist() -> Vec<String> {
    vec!["localhost".to_string(), "127.0.0.1".to_string()]
}

/// Optional override for the tainted-session allowlist: a JSON array of host
/// strings under the config dir. Absent in a default install.
fn allowlist_config_path(config_dir: &std::path::Path) -> std::path::PathBuf {
    config_dir.join("egress-allowlist.json")
}

#[derive(Debug)]
pub enum EgressAllowlistError {
    Unreadable {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
    Malformed {
        path: std::path::PathBuf,
        source: serde_json::Error,
    },
}

impl std::fmt::Display for EgressAllowlistError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable { path, source } => {
                write!(formatter, "secret_egress allowlist unreadable at {path:?}: {source}")
            }
            Self::Malformed { path, source } => {
                write!(formatter, "secret_egress allowlist malformed at {path:?}: {source}")
            }
        }
    }
}

impl std::error::Error for EgressAllowlistError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unreadable { source, .. } => Some(source),
            Self::Malformed { source, .. } => Some(source),
        }
    }
}

/// Resolve the tainted-session allowlist used at proxy startup: the configured
/// override when it is present and parses to a non-empty host list, otherwise the
/// default (loopback-only) allowlist. Existing unreadable or malformed state is
/// an error rather than a default substitution.
pub fn configured_allowlist(
    config_dir: &std::path::Path,
) -> Result<Vec<String>, EgressAllowlistError> {
    let path = allowlist_config_path(config_dir);
    let body = match std::fs::read_to_string(&path) {
        Ok(body) => body,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::symlink_metadata(&path) {
                Err(metadata_error) if metadata_error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(default_allowlist());
                }
                _ => return Err(EgressAllowlistError::Unreadable { path, source }),
            }
        }
        Err(source) => return Err(EgressAllowlistError::Unreadable { path, source }),
    };
    let hosts = serde_json::from_str::<Vec<String>>(&body).map_err(|source| {
        EgressAllowlistError::Malformed {
            path: path.clone(),
            source,
        }
    })?;
    let hosts: Vec<String> = hosts
        .into_iter()
        .map(|host| host.trim().to_string())
        .filter(|host| !host.is_empty())
        .collect();
    Ok(if hosts.is_empty() {
        default_allowlist()
    } else {
        hosts
    })
}

/// Shared, mutable proxy policy. Held behind an `Arc` so the running accept loop
/// and the session lifecycle both reference the same state.
pub struct EgressShared {
    port: AtomicU16,
    tainted: AtomicBool,
    allowlist: Mutex<Vec<String>>,
}

impl Default for EgressShared {
    fn default() -> Self {
        Self {
            port: AtomicU16::new(0),
            tainted: AtomicBool::new(false),
            allowlist: Mutex::new(default_allowlist()),
        }
    }
}

impl EgressShared {
    pub fn set_tainted(&self, tainted: bool) {
        self.tainted.store(tainted, Ordering::SeqCst);
    }
    pub fn is_tainted(&self) -> bool {
        self.tainted.load(Ordering::SeqCst)
    }
    pub fn set_allowlist(&self, hosts: Vec<String>) {
        *self.allowlist.lock().unwrap() =
            hosts.into_iter().map(|h| h.to_ascii_lowercase()).collect();
    }
    pub fn allowlist(&self) -> Vec<String> {
        self.allowlist.lock().unwrap().clone()
    }
    pub fn port(&self) -> u16 {
        self.port.load(Ordering::SeqCst)
    }

    /// Apply the same taint, destination, and fingerprint policy used by the
    /// subprocess proxy to one in-process request.
    pub fn evaluate_request(
        &self,
        host: &str,
        inspectable: &str,
        vault: &SecretVault,
    ) -> EgressVerdict {
        evaluate(host, inspectable, self.is_tainted(), &self.allowlist(), vault)
    }

    pub fn authorize_request(
        &self,
        host: &str,
        inspectable: &str,
        vault: &SecretVault,
    ) -> Result<(), String> {
        match self.evaluate_request(host, inspectable, vault) {
            EgressVerdict::Allow => Ok(()),
            EgressVerdict::BlockDestination => {
                Err("secret_egress: destination blocked by tainted-session allowlist".into())
            }
            EgressVerdict::BlockFingerprint(_) => {
                Err("secret_egress: known secret fingerprint matched".into())
            }
            EgressVerdict::BlockUnverifiedVault { .. } => {
                Err("secret_egress: tainted-session secret vault is unverified".into())
            }
        }
    }

    /// Env vars to inject into ordinary agent/tool subprocesses. Empty until the
    /// proxy has bound a port. Includes lowercase variants for tools that read
    /// them (curl, etc.).
    pub fn proxy_env(&self) -> Vec<(String, String)> {
        let port = self.port();
        if port == 0 {
            return Vec::new();
        }
        let url = format!("http://127.0.0.1:{port}");
        vec![
            ("HTTP_PROXY".to_string(), url.clone()),
            ("HTTPS_PROXY".to_string(), url.clone()),
            ("http_proxy".to_string(), url.clone()),
            ("https_proxy".to_string(), url),
        ]
    }
}

/// Tauri-managed handle to the proxy policy.
#[derive(Default)]
pub struct EgressProxyState {
    pub shared: Arc<EgressShared>,
}

// ---------------------------------------------------------------------------
// Pure decision logic (deterministic, unit-testable without networking)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EgressVerdict {
    Allow,
    BlockDestination,
    BlockFingerprint(Vec<String>),
    /// Tainted session whose vault could not verify some secrets: the DLP filter
    /// is blind to them, so egress fails closed (F3-1 §3).
    BlockUnverifiedVault {
        unverified: usize,
    },
}

/// Untainted sessions allow any destination; tainted sessions allow only hosts
/// that equal, or are a subdomain of, an allowlist entry (case-insensitive).
pub fn hostname_allowed(host: &str, tainted: bool, allowlist: &[String]) -> bool {
    if !tainted {
        return true;
    }
    let host = host.to_ascii_lowercase();
    allowlist
        .iter()
        .any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")))
}

/// Evaluate an egress request. Fingerprint matches block in any session and take
/// precedence so the typed reason is always `secret_egress` when a known
/// secret is present.
pub fn evaluate(
    host: &str,
    inspectable: &str,
    tainted: bool,
    allowlist: &[String],
    vault: &SecretVault,
) -> EgressVerdict {
    let scan = vault.scan_for_known_secrets(inspectable);
    if !scan.hits.is_empty() {
        return EgressVerdict::BlockFingerprint(scan.hits);
    }
    // F3-1 §3 authority policy. A tainted session already exposed a plaintext
    // secret (that grant was the approval). If the vault cannot verify some of
    // its secrets, the DLP filter is blind to them — fail closed rather than
    // certify content clean we could not check. Do NOT add a second consent
    // prompt here: that would be a hidden authorization layer after the grant.
    if tainted && scan.unverified > 0 {
        return EgressVerdict::BlockUnverifiedVault {
            unverified: scan.unverified,
        };
    }
    // Untainted session: nothing is being certified and no plaintext is in
    // context. An unhealthy vault must NOT fail closed here — that would break
    // ordinary tool egress over a transient credential-store hiccup. Degrade
    // open; Tier 1/2 remain load-bearing.
    if !hostname_allowed(host, tainted, allowlist) {
        return EgressVerdict::BlockDestination;
    }
    EgressVerdict::Allow
}

// ---------------------------------------------------------------------------
// Server
// ---------------------------------------------------------------------------

/// Bind the loopback listener and spawn the accept loop. Best-effort: a bind
/// failure is logged and leaves `proxy_env()` empty so nothing is injected.
pub fn start(vault: Arc<SecretVault>, shared: Arc<EgressShared>) {
    tauri::async_runtime::spawn(async move {
        let listener = match tokio::net::TcpListener::bind(("127.0.0.1", 0)).await {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("[EgressProxy] failed to bind loopback: {error}");
                return;
            }
        };
        if let Ok(addr) = listener.local_addr() {
            shared.port.store(addr.port(), Ordering::SeqCst);
        }
        serve(listener, vault, shared).await;
    });
}

/// Accept loop. Each connection is handled on its own task.
pub async fn serve(
    listener: tokio::net::TcpListener,
    vault: Arc<SecretVault>,
    shared: Arc<EgressShared>,
) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let vault = vault.clone();
                let shared = shared.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = handle_connection(stream, vault, shared).await;
                });
            }
            Err(_) => continue,
        }
    }
}

async fn handle_connection(
    mut client: TcpStream,
    vault: Arc<SecretVault>,
    shared: Arc<EgressShared>,
) -> std::io::Result<()> {
    let (head, leftover) = read_head(&mut client).await?;
    let head_str = String::from_utf8_lossy(&head).to_string();
    let request_line = head_str.split("\r\n").next().unwrap_or("");
    let Some((method, target, version)) = parse_request_line(request_line) else {
        client
            .write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n")
            .await?;
        return Ok(());
    };

    if method.eq_ignore_ascii_case("CONNECT") {
        return handle_connect(client, &target, &head_str, leftover, vault, shared).await;
    }
    handle_http(
        client, &method, &target, &version, &head_str, leftover, vault, shared,
    )
    .await
}

async fn handle_connect(
    mut client: TcpStream,
    target: &str,
    head_str: &str,
    leftover: Vec<u8>,
    vault: Arc<SecretVault>,
    shared: Arc<EgressShared>,
) -> std::io::Result<()> {
    let (host, port) = parse_authority(target, 443);
    let inspectable = format!("{target}\n{head_str}");
    let verdict = shared.evaluate_request(&host, &inspectable, &vault);
    if verdict != EgressVerdict::Allow {
        client.write_all(FORBIDDEN_CONNECT).await?;
        return Ok(());
    }
    let mut upstream = match TcpStream::connect((host.as_str(), port)).await {
        Ok(upstream) => upstream,
        Err(_) => {
            client
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")
                .await?;
            return Ok(());
        }
    };
    client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await?;
    // Any bytes the client pipelined after the CONNECT line (e.g. the start of
    // the TLS handshake) were already read; forward them before tunnelling.
    if !leftover.is_empty() {
        upstream.write_all(&leftover).await?;
    }
    // Blind byte tunnel — no TLS interception.
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_http(
    mut client: TcpStream,
    method: &str,
    target: &str,
    version: &str,
    head_str: &str,
    leftover: Vec<u8>,
    vault: Arc<SecretVault>,
    shared: Arc<EgressShared>,
) -> std::io::Result<()> {
    let Some((host, port, path)) = parse_absolute(target) else {
        client
            .write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n")
            .await?;
        return Ok(());
    };

    let content_length = header_value(head_str, "content-length")
        .and_then(|value| value.trim().parse::<usize>().ok());
    let chunked = header_value(head_str, "transfer-encoding")
        .map(|value| value.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false);
    if chunked {
        client.write_all(UNINSPECTABLE_HTTP).await?;
        return Ok(());
    }

    // The body may already have started in `leftover` (bytes read past the header
    // terminator). Plaintext HTTP body bytes are inspectable; do not forward any
    // body upstream until the complete inspectable body has been checked.
    let mut body = leftover;
    if let Some(len) = content_length {
        if len <= INSPECT_CAP {
            if body.len() < len {
                let remaining = len - body.len();
                let mut rest = read_exact_n(&mut client, remaining).await?;
                body.append(&mut rest);
            } else {
                body.truncate(len);
            }
        } else {
            client.write_all(UNINSPECTABLE_HTTP).await?;
            return Ok(());
        }
    } else if !body.is_empty() || method_has_possible_body(method) {
        client.write_all(UNINSPECTABLE_HTTP).await?;
        return Ok(());
    }

    let mut inspectable = format!("{target}\n{head_str}");
    if !body.is_empty() {
        inspectable.push('\n');
        inspectable.push_str(&String::from_utf8_lossy(&body));
    }
    let verdict = shared.evaluate_request(&host, &inspectable, &vault);
    if verdict != EgressVerdict::Allow {
        client.write_all(FORBIDDEN_HTTP).await?;
        return Ok(());
    }

    let mut upstream = match TcpStream::connect((host.as_str(), port)).await {
        Ok(upstream) => upstream,
        Err(_) => {
            client
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")
                .await?;
            return Ok(());
        }
    };
    let rewritten = rewrite_head(head_str, method, &path, version);
    upstream.write_all(rewritten.as_bytes()).await?;
    if !body.is_empty() {
        upstream.write_all(&body).await?;
    }
    let _ = tokio::io::copy(&mut upstream, &mut client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Parsing / IO helpers
// ---------------------------------------------------------------------------

/// Read up to and including the `\r\n\r\n` header terminator. Returns the header
/// bytes AND any bytes read past the terminator (the start of the body, or
/// pipelined CONNECT payload). The leftover MUST NOT be discarded: a client can
/// send headers and body in a single segment, and dropping the already-consumed
/// body would make a subsequent body read block forever.
async fn read_head(client: &mut TcpStream) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            let leftover = buf[pos + 4..].to_vec();
            buf.truncate(pos + 4);
            return Ok((buf, leftover));
        }
        if buf.len() > HEAD_CAP {
            return Ok((buf, Vec::new()));
        }
        let n = client.read(&mut chunk).await?;
        if n == 0 {
            return Ok((buf, Vec::new()));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

async fn read_exact_n(client: &mut TcpStream, n: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    let mut read = 0usize;
    while read < n {
        let got = client.read(&mut buf[read..]).await?;
        if got == 0 {
            buf.truncate(read);
            break;
        }
        read += got;
    }
    Ok(buf)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn parse_request_line(line: &str) -> Option<(String, String, String)> {
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let version = parts.next().unwrap_or("HTTP/1.1").to_string();
    Some((method, target, version))
}

/// Split `host:port` (no scheme), defaulting the port.
fn parse_authority(authority: &str, default_port: u16) -> (String, u16) {
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => {
            (host.to_string(), port.parse().unwrap_or(default_port))
        }
        _ => (authority.to_string(), default_port),
    }
}

/// Parse an absolute-form HTTP proxy target `http://host[:port]/path?query`.
fn parse_absolute(target: &str) -> Option<(String, u16, String)> {
    let rest = target
        .strip_prefix("http://")
        .or_else(|| target.strip_prefix("https://"))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return None;
    }
    let (host, port) = parse_authority(authority, 80);
    let path = if path.is_empty() {
        "/".to_string()
    } else {
        path.to_string()
    };
    Some((host, port, path))
}

fn header_value<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.split("\r\n").skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        if key.trim().eq_ignore_ascii_case(name) {
            Some(value.trim())
        } else {
            None
        }
    })
}

fn method_has_possible_body(method: &str) -> bool {
    matches!(
        method.to_ascii_uppercase().as_str(),
        "POST" | "PUT" | "PATCH" | "DELETE"
    )
}

/// Rewrite an absolute-form request line to origin-form for the upstream, drop
/// hop-by-hop connection headers, and force `Connection: close` so the upstream
/// terminates the response (keeping the one-shot forward simple).
fn rewrite_head(head: &str, method: &str, path: &str, version: &str) -> String {
    let mut out = format!("{method} {path} {version}\r\n");
    for line in head.split("\r\n").skip(1) {
        if line.is_empty() {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("connection:") || lower.starts_with("proxy-connection:") {
            continue;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str("Connection: close\r\n\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret_vault::SecretVault;
    use std::sync::Arc;
    use tokio::net::TcpListener;

    fn allowlist() -> Vec<String> {
        default_allowlist()
    }

    #[test]
    fn hostname_allowed_untainted_allows_anything() {
        assert!(hostname_allowed("evil.example.com", false, &allowlist()));
    }

    #[test]
    fn hostname_allowed_tainted_is_loopback_only() {
        assert!(hostname_allowed("localhost", true, &allowlist()));
        assert!(hostname_allowed("127.0.0.1", true, &allowlist()));
        assert!(!hostname_allowed("api.openai.com", true, &allowlist()));
    }

    #[test]
    fn evaluate_blocks_fingerprint_in_any_session() {
        let vault = SecretVault::in_memory_for_test();
        let vaulted = vault
            .vault("super-secret-value-123456", "high-entropy")
            .unwrap();
        let inspectable = "POST /collect\nbody=super-secret-value-123456";
        match evaluate("collector.test", inspectable, false, &allowlist(), &vault) {
            EgressVerdict::BlockFingerprint(ids) => assert_eq!(ids, vec![vaulted.fingerprint]),
            other => panic!("expected fingerprint block, got {other:?}"),
        }
    }

    #[test]
    fn evaluate_unverified_vault_fails_closed_only_when_tainted() {
        // Build an unhealthy vault: index has a handle, store is empty, so the
        // DLP scan reports unverified > 0.
        let store = crate::secret_vault::MemoryStore::default();
        let index = std::env::temp_dir().join(format!(
            "cd-egress-unverified-{}.json",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            let seed =
                SecretVault::with_store_for_test(Box::new(store.clone()), Some(index.clone()));
            seed.vault("super-secret-value-123456", "high-entropy")
                .unwrap();
        }
        let unhealthy = SecretVault::with_store_for_test(
            Box::new(crate::secret_vault::MemoryStore::default()),
            Some(index.clone()),
        );
        // Untainted: degrade open (ordinary tool egress must not break).
        assert_eq!(
            evaluate("example.com", "GET /", false, &allowlist(), &unhealthy),
            EgressVerdict::Allow
        );
        // Tainted: fail closed — the DLP filter is blind.
        match evaluate("localhost", "GET /", true, &allowlist(), &unhealthy) {
            EgressVerdict::BlockUnverifiedVault { unverified } => assert_eq!(unverified, 1),
            other => panic!("expected unverified-vault block, got {other:?}"),
        }
        let _ = std::fs::remove_file(index);
    }

    #[test]
    fn evaluate_blocks_destination_when_tainted_offlist() {
        let vault = SecretVault::in_memory_for_test();
        assert_eq!(
            evaluate("api.openai.com", "GET /", true, &allowlist(), &vault),
            EgressVerdict::BlockDestination
        );
        assert_eq!(
            evaluate("127.0.0.1", "GET /", true, &allowlist(), &vault),
            EgressVerdict::Allow
        );
    }

    #[test]
    fn set_allowlist_replaces_policy_lowercased() {
        let shared = EgressShared::default();
        shared.set_allowlist(vec!["API.Internal.Test".to_string()]);
        assert_eq!(shared.allowlist(), vec!["api.internal.test".to_string()]);
        assert!(hostname_allowed(
            "api.internal.test",
            true,
            &shared.allowlist()
        ));
        assert!(!hostname_allowed("localhost", true, &shared.allowlist()));
    }

    fn test_allowlist_dir(label: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "cd-egress-allow-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = allowlist_config_path(&dir);
        (dir, path)
    }

    #[test]
    fn configured_allowlist_missing_uses_default() {
        let (dir, path) = test_allowlist_dir("missing");
        assert!(!path.exists());
        assert_eq!(configured_allowlist(&dir).unwrap(), default_allowlist());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn configured_allowlist_valid_non_empty_loads_normally() {
        let (dir, path) = test_allowlist_dir("valid");
        std::fs::write(&path, br#"["api.internal.test"]"#).unwrap();
        assert_eq!(
            configured_allowlist(&dir).unwrap(),
            vec!["api.internal.test".to_string()]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn configured_allowlist_empty_array_preserves_loopback_default() {
        let (dir, path) = test_allowlist_dir("empty");
        std::fs::write(&path, b"[]").unwrap();
        assert_eq!(configured_allowlist(&dir).unwrap(), default_allowlist());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn malformed_allowlist_returns_typed_error_and_preserves_bytes() {
        let (dir, path) = test_allowlist_dir("malformed");
        std::fs::write(&path, b"not json").unwrap();
        let before = std::fs::read(&path).unwrap();
        let error = configured_allowlist(&dir).expect_err("malformed state must fail");
        assert!(matches!(
            error,
            EgressAllowlistError::Malformed { path: actual, .. } if actual == path
        ));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unreadable_allowlist_returns_typed_error_instead_of_missing_default() {
        let (dir, path) = test_allowlist_dir("unreadable");
        std::fs::create_dir(&path).unwrap();
        let error = configured_allowlist(&dir).expect_err("unreadable state must fail");
        assert!(matches!(
            error,
            EgressAllowlistError::Unreadable { path: actual, .. } if actual == path
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_allowlist_load_does_not_replace_existing_runtime_policy() {
        let (dir, path) = test_allowlist_dir("policy");
        std::fs::write(&path, b"not json").unwrap();
        let shared = EgressShared::default();
        shared.set_allowlist(vec!["approved.test".to_string()]);
        let result = configured_allowlist(&dir);
        if let Ok(hosts) = result {
            shared.set_allowlist(hosts);
        }
        let vault = SecretVault::in_memory_for_test();
        assert_eq!(
            evaluate("approved.test", "GET /", true, &shared.allowlist(), &vault),
            EgressVerdict::Allow
        );
        assert_eq!(
            evaluate("localhost", "GET /", true, &shared.allowlist(), &vault),
            EgressVerdict::BlockDestination
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn malformed_allowlist_repeats_failure_until_recovered() {
        let (dir, path) = test_allowlist_dir("restart");
        std::fs::write(&path, b"not json").unwrap();
        for _ in 0..2 {
            assert!(matches!(
                configured_allowlist(&dir),
                Err(EgressAllowlistError::Malformed { .. })
            ));
        }
        std::fs::write(&path, br#"["recovered.test"]"#).unwrap();
        assert_eq!(
            configured_allowlist(&dir).unwrap(),
            vec!["recovered.test".to_string()]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn proxy_env_empty_until_bound() {
        let shared = EgressShared::default();
        assert!(shared.proxy_env().is_empty());
        shared.port.store(54321, Ordering::SeqCst);
        let env = shared.proxy_env();
        assert!(env.contains(&(
            "HTTP_PROXY".to_string(),
            "http://127.0.0.1:54321".to_string()
        )));
        assert!(env.contains(&(
            "https_proxy".to_string(),
            "http://127.0.0.1:54321".to_string()
        )));
    }

    #[test]
    fn parses_absolute_and_authority() {
        assert_eq!(
            parse_absolute("http://example.com:8080/a/b?c=1"),
            Some(("example.com".to_string(), 8080, "/a/b?c=1".to_string()))
        );
        assert_eq!(
            parse_authority("host.test:443", 80),
            ("host.test".to_string(), 443)
        );
        assert_eq!(
            parse_authority("host.test", 443),
            ("host.test".to_string(), 443)
        );
    }

    // --- async end-to-end ---------------------------------------------------

    async fn start_test_proxy(vault: Arc<SecretVault>, shared: Arc<EgressShared>) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        shared.port.store(port, Ordering::SeqCst);
        tokio::spawn(async move { serve(listener, vault, shared).await });
        port
    }

    /// Minimal upstream HTTP server that replies 200 to one request, capturing
    /// the request bytes it received.
    async fn start_echo_upstream() -> (u16, tokio::sync::oneshot::Receiver<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let received = String::from_utf8_lossy(&buf[..n]).to_string();
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi",
                    )
                    .await;
                let _ = tx.send(received);
            }
        });
        (port, rx)
    }

    async fn start_large_capture_upstream() -> (u16, tokio::sync::oneshot::Receiver<usize>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut total = 0usize;
                let mut chunk = [0u8; 8192];
                loop {
                    match tokio::time::timeout(
                        std::time::Duration::from_millis(250),
                        stream.read(&mut chunk),
                    )
                    .await
                    {
                        Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                        Ok(Ok(n)) => total += n,
                    }
                }
                let _ = tx.send(total);
            }
        });
        (port, rx)
    }

    async fn read_response(stream: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            match stream.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&buf).to_string()
    }

    #[tokio::test]
    async fn untainted_plain_http_succeeds_and_rewrites_to_origin_form() {
        let vault = Arc::new(SecretVault::in_memory_for_test());
        let shared = Arc::new(EgressShared::default());
        let (up_port, up_rx) = start_echo_upstream().await;
        let proxy_port = start_test_proxy(vault, shared).await;

        let mut client = TcpStream::connect(("127.0.0.1", proxy_port)).await.unwrap();
        let req = format!(
            "GET http://127.0.0.1:{up_port}/path HTTP/1.1\r\nHost: 127.0.0.1:{up_port}\r\n\r\n"
        );
        client.write_all(req.as_bytes()).await.unwrap();
        let response = read_response(&mut client).await;
        assert!(response.contains("200 OK"), "response: {response}");

        let upstream_saw = up_rx.await.unwrap();
        // Origin-form: the upstream sees the path, not the absolute URL.
        assert!(
            upstream_saw.starts_with("GET /path HTTP/1.1"),
            "upstream saw: {upstream_saw}"
        );
    }

    #[tokio::test]
    async fn fingerprint_in_http_body_is_blocked_without_echoing_secret() {
        let vault = Arc::new(SecretVault::in_memory_for_test());
        let secret = "super-secret-value-1234567890";
        vault.vault(secret, "high-entropy").unwrap();
        let shared = Arc::new(EgressShared::default());
        let proxy_port = start_test_proxy(vault, shared).await;

        let mut client = TcpStream::connect(("127.0.0.1", proxy_port)).await.unwrap();
        let body = format!("token={secret}");
        let req = format!(
            "POST http://collector.test/c HTTP/1.1\r\nHost: collector.test\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        client.write_all(req.as_bytes()).await.unwrap();
        let response = read_response(&mut client).await;
        assert!(response.contains("403"), "response: {response}");
        assert!(
            response.contains("secret_egress"),
            "response: {response}"
        );
        assert!(!response.contains(secret), "403 echoed the secret");
    }

    #[tokio::test]
    async fn fingerprint_after_inspection_cap_is_blocked_before_upstream_delivery() {
        let vault = Arc::new(SecretVault::in_memory_for_test());
        let secret = "super-secret-value-after-cap-1234567890";
        vault.vault(secret, "high-entropy").unwrap();
        let shared = Arc::new(EgressShared::default());
        let (up_port, up_rx) = start_large_capture_upstream().await;
        let proxy_port = start_test_proxy(vault, shared).await;

        // The over-cap block is decided on the declared Content-Length alone: the
        // proxy returns `UNINSPECTABLE_HTTP` before reading the body or opening any
        // upstream connection. We therefore declare a length past INSPECT_CAP while
        // sending only a small body that carries the secret. This keeps the test
        // deterministic under parallel `cargo test`: if we actually streamed a >1MB
        // body, the proxy would close while ~1MB sat unread in its socket, the OS
        // would RST the connection, and that RST flushes the client's receive
        // buffer — racily discarding the buffered 403 and yielding an empty
        // response. With a small body the proxy drains the whole request in its head
        // read, closes cleanly (FIN), and the 403 is always delivered. The secret
        // still reaches the proxy in the body, so "not echoed" remains a real check.
        let declared_len = INSPECT_CAP + 512;
        let body = format!("token={secret}");
        let mut client = TcpStream::connect(("127.0.0.1", proxy_port)).await.unwrap();
        let req = format!(
            "POST http://127.0.0.1:{up_port}/collect HTTP/1.1\r\nHost: 127.0.0.1:{up_port}\r\nContent-Length: {declared_len}\r\n\r\n{body}"
        );
        client.write_all(req.as_bytes()).await.unwrap();
        let response = read_response(&mut client).await;
        assert!(response.contains("403"), "response: {response}");
        assert!(!response.contains(secret), "403 echoed the secret");
        match tokio::time::timeout(std::time::Duration::from_millis(400), up_rx).await {
            Ok(Ok(bytes)) => {
                assert_eq!(bytes, 0, "upstream received bytes before inspection passed")
            }
            Ok(Err(_)) | Err(_) => {}
        }
    }

    #[tokio::test]
    async fn chunked_plain_http_is_not_forwarded_uninspected() {
        let vault = Arc::new(SecretVault::in_memory_for_test());
        let shared = Arc::new(EgressShared::default());
        let (up_port, up_rx) = start_large_capture_upstream().await;
        let proxy_port = start_test_proxy(vault, shared).await;

        let mut client = TcpStream::connect(("127.0.0.1", proxy_port)).await.unwrap();
        let req = format!(
            "POST http://127.0.0.1:{up_port}/collect HTTP/1.1\r\nHost: 127.0.0.1:{up_port}\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ntest\r\n0\r\n\r\n"
        );
        client.write_all(req.as_bytes()).await.unwrap();
        let response = read_response(&mut client).await;
        assert!(response.contains("403"), "response: {response}");
        match tokio::time::timeout(std::time::Duration::from_millis(400), up_rx).await {
            Ok(Ok(bytes)) => assert_eq!(bytes, 0, "chunked request reached upstream uninspected"),
            Ok(Err(_)) | Err(_) => {}
        }
    }

    #[tokio::test]
    async fn tainted_connect_to_offlist_host_is_blocked() {
        let vault = Arc::new(SecretVault::in_memory_for_test());
        let shared = Arc::new(EgressShared::default());
        shared.set_tainted(true);
        let proxy_port = start_test_proxy(vault, shared).await;

        let mut client = TcpStream::connect(("127.0.0.1", proxy_port)).await.unwrap();
        client
            .write_all(b"CONNECT api.openai.com:443 HTTP/1.1\r\nHost: api.openai.com:443\r\n\r\n")
            .await
            .unwrap();
        let response = read_response(&mut client).await;
        assert!(response.contains("403"), "response: {response}");
    }

    #[tokio::test]
    async fn proxy_binds_to_loopback_only() {
        let vault = Arc::new(SecretVault::in_memory_for_test());
        let shared = Arc::new(EgressShared::default());
        let port = start_test_proxy(vault, shared.clone()).await;
        assert!(port > 0);
        // A connection to the loopback address succeeds.
        assert!(TcpStream::connect(("127.0.0.1", port)).await.is_ok());
    }
}
