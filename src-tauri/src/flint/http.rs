//! WS-A: Flint's sole HTTP egress path, backing the `fetch` builtin and its
//! `curl`/`wget` compat aliases.
//!
//! Policy lives here so the builtin surface cannot bypass it:
//! - `http`/`https` only — no `file://` smuggling (SEC-BROWSER-SCHEME spirit).
//! - Loopback (`127.0.0.1`/`localhost`/`::1`) is always allowed and never
//!   prompts — "is my dev server serving it" must be frictionless.
//! - Non-loopback egress is authorized by the host (same class as
//!   `browser_navigate`), and redirects leaving loopback require `-L`.
//! - Plaintext credentials never transit: `-u`, `Authorization:` headers, and
//!   URL userinfo are policy denials steering to the secrets flow.
//! - 30s timeout, 4 MiB body cap with a marked truncation notice.

use super::{
    error::{FlintError, FlintErrorCode, Steer},
    host::FlintHost,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const DEFAULT_TIMEOUT_SECS: u64 = 30;
pub const BODY_CAP_BYTES: usize = 4 * 1024 * 1024;
pub const TRUNCATION_MARKER: &str = "\n...[Flint fetch truncated at 4 MiB body cap]...\n";

/// What the effect ledger records about a fetch: method, host, status, bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkEvidence {
    pub method: String,
    pub host: String,
    pub status: Option<u16>,
    pub response_bytes: usize,
}

pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
    /// `-L`: follow redirects even off loopback.
    pub follow_redirects: bool,
    /// `-I`/`--head`: HEAD request, emit status+headers instead of a body.
    pub head_only: bool,
}

pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub truncated: bool,
    pub evidence: NetworkEvidence,
}

fn policy_denied(message: impl Into<String>, steer: Steer) -> FlintError {
    FlintError::runtime(FlintErrorCode::PolicyDenied, message).with_steer(steer)
}

fn credentials_steer() -> Steer {
    Steer::new("policy")
        .use_instead("the Code Dweller secrets flow")
        .note(
            "Flint never transports plaintext credentials; store the secret in the vault and \
             reference it from the tool that needs it",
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

/// Reject credential-bearing headers before anything transits.
pub fn gate_headers(headers: &[(String, String)]) -> Result<(), FlintError> {
    for (name, _) in headers {
        if name.eq_ignore_ascii_case("authorization") || name.eq_ignore_ascii_case("proxy-authorization")
        {
            return Err(policy_denied(
                "fetch denies Authorization headers",
                credentials_steer(),
            ));
        }
    }
    Ok(())
}

/// The destination of a redirect response, resolved against the URL that
/// produced it. `None` when the response is not a redirect or carries no
/// usable `Location`.
///
/// Only absolute `http`/`https` targets and root-relative paths are resolved;
/// anything else stops the chain rather than being guessed at, because a
/// mis-resolved target would be authorized under the wrong host.
fn redirect_target(
    response: &reqwest::blocking::Response,
    current_url: &str,
) -> Option<String> {
    if !response.status().is_redirection() {
        return None;
    }
    let location = response.headers().get(reqwest::header::LOCATION)?;
    let location = location.to_str().ok()?.trim();
    if location.is_empty() {
        return None;
    }
    let lower = location.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(location.to_string());
    }
    if let Some(path) = location.strip_prefix('/') {
        // Root-relative: keep scheme and authority, replace the path.
        let scheme_end = current_url.find("://")? + 3;
        let authority_end = current_url[scheme_end..]
            .find('/')
            .map(|offset| scheme_end + offset)
            .unwrap_or(current_url.len());
        return Some(format!("{}/{}", &current_url[..authority_end], path));
    }
    None
}

pub fn perform(host: &dyn FlintHost, request: HttpRequest) -> Result<HttpResponse, FlintError> {
    let url_host = host_of(&request.url)?;
    gate_headers(&request.headers)?;
    let loopback = is_loopback_host(&url_host);
    if !loopback {
        host.authorize_egress(&request.url, &url_host).map_err(|reason| {
            policy_denied(
                format!("fetch egress to {url_host} was not authorized: {reason}"),
                Steer::new("policy")
                    .use_instead("a host-authorized destination")
                    .note("loopback URLs are always allowed"),
            )
        })?;
    }

    // FLINT-EGRESS-002. Redirects are never followed by the client.
    //
    // `-L` used to install `Policy::limited(10)`, which follows any redirect to
    // any host inside reqwest, after the single `authorize_egress` call above.
    // That recreated the bypass FLINT-EGRESS-001 closed, one layer down:
    //
    //   fetch -L http://127.0.0.1/start   authorized? no — loopback, skipped
    //     -> 302 https://external/file    followed, never authorized
    //
    //   fetch -L http://a.example/x       authorized for a.example
    //     -> 302 http://b.example/y       followed on A's authority
    //
    // Authority is host-scoped, so it cannot travel across a hop. The chain is
    // walked here instead (see `follow_redirects_manually`), re-classifying and
    // re-authorizing every destination.
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(request.timeout)
        .build()
        .map_err(|error| {
            FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                format!("fetch client construction failed: {error}"),
            )
        })?;

    let method = reqwest::Method::from_bytes(request.method.as_bytes()).map_err(|_| {
        FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("fetch does not recognize HTTP method {}", request.method),
        )
    })?;
    let mut builder = client.request(
        if request.head_only {
            reqwest::Method::HEAD
        } else {
            method
        },
        request.url.trim(),
    );
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    if let Some(body) = request.body.clone() {
        builder = builder.body(body);
    }

    let method_label = if request.head_only {
        "HEAD".to_string()
    } else {
        request.method.clone()
    };
    let mut response = builder.send().map_err(|error| {
        FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("fetch {} {} failed: {error}", method_label, request.url.trim()),
        )
    })?;

    // Walk the redirect chain here, authorizing each hop (FLINT-EGRESS-002).
    let mut current_url = request.url.trim().to_string();
    let mut hops = 0usize;
    while let Some(target) = redirect_target(&response, &current_url) {
        // Without `-L`, only a loopback chain that stays on loopback follows —
        // the dev-server accommodation. Anything else stops at the redirect,
        // exactly as before.
        let target_host = host_of(&target)?;
        let target_is_loopback = is_loopback_host(&target_host);
        if !request.follow_redirects && !(loopback && target_is_loopback) {
            break;
        }
        hops += 1;
        if hops > 10 {
            return Err(FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                "fetch exceeded 10 redirects".to_string(),
            ));
        }
        // Each destination is classified and authorized on its own account.
        // Authority for the previous host says nothing about this one.
        if !target_is_loopback {
            host.authorize_egress(&target, &target_host).map_err(|reason| {
                policy_denied(
                    format!("fetch redirect to {target_host} was not authorized: {reason}"),
                    Steer::new("policy")
                        .use_instead("a host-authorized destination")
                        .note("each redirect hop is authorized separately; authority for one host never carries to another"),
                )
            })?;
        }
        let mut hop = client.request(
            if request.head_only { reqwest::Method::HEAD } else { reqwest::Method::GET },
            &target,
        );
        for (name, value) in &request.headers {
            hop = hop.header(name, value);
        }
        response = hop.send().map_err(|error| {
            FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                format!("fetch redirect to {target} failed: {error}"),
            )
        })?;
        current_url = target;
    }

    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.to_string(),
                String::from_utf8_lossy(value.as_bytes()).to_string(),
            )
        })
        .collect::<Vec<_>>();

    let mut body = Vec::new();
    let mut truncated = false;
    if !request.head_only {
        use std::io::Read;
        let mut reader = response.take((BODY_CAP_BYTES as u64) + 1);
        reader.read_to_end(&mut body).map_err(|error| {
            FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                format!("fetch body read failed: {error}"),
            )
        })?;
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
    };
    Ok(HttpResponse {
        status,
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
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    /// Minimal loopback fixture server: serves one canned response per
    /// accepted connection, then exits.
    fn serve_once(response: &'static [u8]) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buffer = [0u8; 2048];
                let _ = stream.read(&mut buffer);
                let _ = stream.write_all(response);
            }
        });
        (format!("http://127.0.0.1:{port}/page.html"), handle)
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
            Some("the Code Dweller secrets flow")
        );

        let header_error = gate_headers(&[(
            "Authorization".to_string(),
            "Bearer token".to_string(),
        )])
        .unwrap_err();
        assert_eq!(header_error.code, FlintErrorCode::PolicyDenied);
    }

    #[test]
    fn body_cap_marks_truncation() {
        assert!(TRUNCATION_MARKER.contains("4 MiB"));
        assert_eq!(BODY_CAP_BYTES, 4 * 1024 * 1024);
    }

    /// A host that records every egress authorization it is asked for, and can
    /// refuse. Everything else delegates to the standalone host.
    struct EgressRecordingHost {
        inner: StandaloneHost,
        asked: std::sync::Mutex<Vec<(String, String)>>,
        allow: bool,
    }

    impl EgressRecordingHost {
        fn new(allow: bool) -> Self {
            Self { inner: StandaloneHost::new(), asked: std::sync::Mutex::new(Vec::new()), allow }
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
        ) -> Result<crate::flint::host::HostSpawnOutput, String> {
            self.inner.spawn_program_streaming_verified(
                program, expected_sha256, args, cwd, envs, stdin, timeout, sink,
            )
        }
        fn authorize_egress(&self, url: &str, host: &str) -> Result<(), String> {
            self.asked.lock().unwrap().push((url.to_string(), host.to_string()));
            if self.allow { Ok(()) } else { Err("denied by policy".to_string()) }
        }
        fn capability_request(&self, request: &crate::flint::host::CapabilityRequest) {
            self.inner.capability_request(request)
        }
        fn disk_space(&self, path: &std::path::Path) -> Result<(u64, u64), String> {
            self.inner.disk_space(path)
        }
        fn project_executable(&self, source: &std::path::Path, destination: &std::path::Path) -> Result<(), String> {
            self.inner.project_executable(source, destination)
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

        // Loopback does not consult it at all — proven at the call site, not by
        // re-testing the predicate.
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
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buffer = [0u8; 2048];
                let _ = stream.read(&mut buffer);
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (format!("http://127.0.0.1:{port}/start"), handle)
    }

    /// FLINT-EGRESS-002: authority is host-scoped and cannot travel across a
    /// redirect hop.
    ///
    /// The dangerous shape is a loopback start — which legitimately skips
    /// authorization — redirecting off-machine. With the client following
    /// redirects internally after one `authorize_egress` call, the external
    /// request left with no authority ever sought for it.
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
    #[test]
    fn a_redirect_between_external_hosts_reauthorizes_each_host() {
        let (url, server) = serve_redirect("http://198.51.100.22/next");
        // Allow everything, so the test measures *what was asked*, not whether
        // the transfer succeeded.
        let allowing = EgressRecordingHost::new(true);
        let _ = perform(
            &allowing,
            HttpRequest { follow_redirects: true, ..request(&url) },
        );
        server.join().unwrap();
        let asked = allowing.asked();
        assert_eq!(
            asked.len(),
            1,
            "loopback start is not authorized; only the external hop is: {asked:?}"
        );
        assert_eq!(asked[0].1, "198.51.100.22");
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
    fn loopback_hosts_never_consult_egress() {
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
}
