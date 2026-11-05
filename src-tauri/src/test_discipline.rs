//! What an ordinary `cargo test` is allowed to do to the network.
//!
//! The invariant: **`cargo test` may use controlled loopback networking, but it
//! must not require or intentionally attempt public Internet access, and it
//! must not launch a browser engine of its own.** Code Dweller's browser
//! architecture is an in-app WebView2 pane plus an explicitly supplied local
//! CDP endpoint; the owned headless browser was deleted in 39abb9bc, and an
//! ordinary test suite that quietly boots a headless Chromium puts it back
//! (88ea88ed did exactly that, through one test).
//!
//! # What this actually guarantees, and what it does not
//!
//! This is a text guard over the crate's own sources. It catches the exact
//! regressions named below, and it catches them in the shapes they were
//! committed in. It is **not** a proof:
//!
//! - Test bodies are delimited by finding the next line that is exactly `}`.
//!   `rustfmt` gives every function in this crate that shape, but a macro or a
//!   raw string that swallowed a closing brace would fool it.
//! - It reads text. A destination assembled at runtime — a hostname built by
//!   `format!` and passed to a client, or a URL behind a helper — is invisible
//!   to it.
//!
//! So the *runtime* guarantees live in the code, not here:
//!
//! - `flint::http` tests present external destinations through `SplitTransport`,
//!   which **fails closed**: an unlisted non-loopback destination is refused
//!   rather than sent. That is the real reason a test cannot quietly put
//!   `198.51.100.22` on the wire, and it is exercised directly by
//!   `the_test_transport_refuses_an_unlisted_external_destination`.
//! - Live external tests are gated by an environment variable checked before
//!   any request, and `a_live_test_may_not_lose_its_gate` pins that shape.
//!
//! What this file adds is the review moment: a new external destination, a new
//! browser launch, or a lost gate stops the build instead of reaching Simplewall.

use std::path::{Path, PathBuf};

/// Browser-engine launches, as whole calls and imports rather than bare words.
/// `flint/registry.rs` legitimately names `playwright` as a capability the model
/// may ask for — a data-table entry, not a launch — so matching the word alone
/// would be both noisy and wrong.
const BROWSER_LAUNCHES: &[&str] = &[
    "puppeteer.launch",
    "puppeteer.connect",
    "from \"puppeteer\"",
    "require(\"puppeteer\")",
    "playwright.chromium",
    "chrome-headless-shell",
    "--headless",
    "headless: true",
    "msedge.exe",
    "chromium.launch",
];

/// Things that put a request on the wire. A hostname with none of these is a
/// string: `validate_base_url("https://api.openai.com")` proves a validator
/// accepts an endpoint and reaches nothing.
const REQUEST_TOKENS: &[&str] = &[
    ".send()",
    ".execute()",
    "client.get(",
    "client.post(",
    "ureq::",
    "hyper::Client",
    "chromiumoxide",
    "Browser::connect",
    "Command::new(\"curl\"",
    "Command::new(\"wget\"",
    "Command::new(\"bun\"",
    "Command::new(\"node\"",
    "Command::new(\"python\"",
    "Command::new(\"powershell\"",
];

/// Sockets that reach *out*. `bind` is deliberately absent: a listener does not
/// connect to another host, and `TcpListener::bind("0.0.0.0:0")` legitimately
/// listens on every local interface.
const OUTBOUND_SOCKETS: &[&str] = &[
    "TcpStream::connect",
    "TcpStream::connect_timeout",
    "UdpSocket::connect",
    "UdpSocket::send_to",
];

/// Every non-loopback IPv4 a test may name, and why it never reaches a socket.
///
/// Declaring one is declaring that the test can present an off-machine host to
/// a decision without dialling it. The *proof* is `SplitTransport` failing
/// closed, not this list; the list exists so a new address is a decision
/// somebody makes rather than one that appears in a diff.
const EXTERNAL_DESTINATIONS: &[(&str, &str)] = &[
    (
        "198.51.100",
        "RFC 5737 TEST-NET-2, used in flint/http.rs to present an off-machine host to the \
         egress authorization layer. Every test that names one either denies the destination \
         before send, or answers the hop from SplitTransport, which refuses anything it was \
         not given.",
    ),
    (
        "192.0.2",
        "RFC 5737 TEST-NET-1, same use and same guarantees as 198.51.100.",
    ),
    (
        "203.0.113",
        "RFC 5737 TEST-NET-3, same use and same guarantees as 198.51.100.",
    ),
];

fn source_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rust_sources(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// Every `#[test]` / `#[tokio::test]` body: the line it starts on, and the text
/// from the attribute to the next line that is exactly `}`.
fn test_bodies(source: &str) -> Vec<(usize, String)> {
    let lines: Vec<&str> = source.lines().collect();
    let mut found = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let trimmed = lines[index].trim();
        if trimmed != "#[test]" && trimmed != "#[tokio::test]" {
            index += 1;
            continue;
        }
        let start = index;
        let mut body = Vec::new();
        let mut cursor = index;
        while cursor < lines.len() {
            body.push(lines[cursor]);
            if cursor > index && lines[cursor].trim() == "}" {
                break;
            }
            cursor += 1;
        }
        found.push((start + 1, body.join("\n")));
        index = cursor + 1;
    }
    found
}

/// `127.0.0.0/8`, `localhost`, `::1`.
///
/// `0.0.0.0` is **not** loopback and is not treated as one: binding it listens
/// on every local interface, which is a different thing from talking to this
/// machine, and calling it loopback would let it through a rule it does not
/// satisfy.
fn is_loopback(host: &str) -> bool {
    let host = host.trim().trim_matches(['[', ']']);
    if host.eq_ignore_ascii_case("localhost") || host == "::1" {
        return true;
    }
    host.split('.')
        .next()
        .is_some_and(|first| first == "127")
}

/// A local wildcard: listens on every interface, so it is not loopback, and it
/// is not public either. `receive_once_on_any_local_interface` legitimately
/// binds one, so the destination rule must not treat it as off-machine while
/// the socket rule still refuses to call it loopback.
fn is_local_wildcard(host: &str) -> bool {
    matches!(host.trim(), "0.0.0.0" | "::")
}

/// RFC 1918. Not on the public Internet, and never routable off a private
/// network, so naming one is not the regression this guard is for. A socket
/// aimed at one still is, which is why this relaxes the destination rule and
/// not the socket rule.
fn is_private_ipv4(host: &str) -> bool {
    let octets: Vec<u32> = host
        .split('.')
        .filter_map(|part| part.parse::<u32>().ok())
        .collect();
    match octets.as_slice() {
        [10, ..] => true,
        [172, middle, ..] => (16..=31).contains(middle),
        [192, 168, ..] => true,
        _ => false,
    }
}

fn ipv4_literals(text: &str) -> Vec<String> {
    text.split(|character: char| !character.is_ascii_digit() && character != '.')
        .filter(|token| {
            let parts: Vec<&str> = token.split('.').collect();
            parts.len() == 4
                && parts.iter().all(|part| {
                    !part.is_empty()
                        && part.chars().all(|digit| digit.is_ascii_digit())
                        && part.parse::<u32>().is_ok_and(|octet| octet <= 255)
                })
        })
        .map(|token| token.to_string())
        .collect()
}

/// Hosts named by a `http://` or `https://` literal in `text`.
fn url_hosts(text: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let after = &rest[at + 3..];
        let end = after
            .find(|c: char| c == '/' || c == '"' || c == '\'' || c.is_whitespace())
            .unwrap_or(after.len());
        let authority = &after[..end];
        let host = authority
            .rsplit('@')
            .next()
            .unwrap_or(authority)
            .split(':')
            .next()
            .unwrap_or("");
        if !host.is_empty() {
            hosts.push(host.to_string());
        }
        rest = &after[end..];
    }
    hosts
}

/// Is this test explicitly opted into touching the outside world?
///
/// Two things have to be true, and a naive presence check gets both wrong:
///
/// - The environment read has to **skip**, not merely read. `let _ =
///   std::env::var("PATH")` is not a gate; `if … { return; }` is. So the read
///   has to share a line with the return that skips the body.
/// - It has to come **before** the first request, so the request is never
///   reached in the ungated case.
///
/// `#[ignore]` is a gate wherever it sits, because the body never runs.
fn gate_precedes_request(body: &str) -> bool {
    if body.contains("#[ignore]") {
        return true;
    }
    let gate = body.lines().enumerate().find_map(|(index, line)| {
        let reads_environment = ["std::env::var(", "option_env!(", "env!(\"CODE_DWELLER"]
            .iter()
            .any(|token| line.contains(token));
        (reads_environment && line.contains("return")).then_some(index)
    });
    let request = body.lines().enumerate().find_map(|(index, line)| {
        REQUEST_TOKENS
            .iter()
            .any(|token| line.contains(token))
            .then_some(index)
    });
    match (gate, request) {
        (Some(gate), Some(request)) => gate < request,
        (Some(_), None) => true,
        _ => false,
    }
}

/// The non-loopback destinations a body names: bare IPv4 and URL hosts.
/// The public IPv4 addresses a body names. Hostnames are not listed here: a
/// name is only a destination when a test also has a way to send to it, and
/// that pairing is `ungated_external_tests`' job. Listing names here would
/// flag every URL-validation test in the crate.
fn external_ipv4(body: &str) -> Vec<String> {
    let mut found: Vec<String> = ipv4_literals(body)
        .into_iter()
        .filter(|literal| {
            !is_loopback(literal) && !is_local_wildcard(literal) && !is_private_ipv4(literal)
        })
        .collect();
    found.sort();
    found.dedup();
    found
}

fn browser_launches(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (index, line) in source.lines().enumerate() {
        for needle in BROWSER_LAUNCHES {
            if line.contains(needle) {
                found.push(format!("{}: {needle}", index + 1));
            }
        }
    }
    found
}

fn ungated_external_tests(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (line, body) in test_bodies(source) {
        if !REQUEST_TOKENS.iter().any(|token| body.contains(token)) {
            continue;
        }
        let mut named: Vec<String> = external_ipv4(&body);
        named.extend(
            url_hosts(&body)
                .into_iter()
                .filter(|host| !is_loopback(host) && !is_private_ipv4(host) && !is_local_wildcard(host)),
        );
        named.sort();
        named.dedup();
        if named.is_empty() {
            continue;
        }
        if !gate_precedes_request(&body) {
            found.push(format!("{line}: {named:?}"));
        }
    }
    found
}

fn undeclared_destinations(source: &str) -> Vec<String> {
    let declared: Vec<&str> = EXTERNAL_DESTINATIONS.iter().map(|(ip, _)| *ip).collect();
    let mut found = Vec::new();
    for (line, body) in test_bodies(source) {
        for destination in external_ipv4(&body) {
            if !declared.iter().any(|ip| destination.starts_with(ip)) {
                found.push(format!("{line}: {destination}"));
            }
        }
    }
    found
}

fn off_machine_sockets(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (line, body) in test_bodies(source) {
        for text in body.lines() {
            if !OUTBOUND_SOCKETS.iter().any(|name| text.contains(name)) {
                continue;
            }
            for literal in quoted_strings(text) {
                // `host:port`, `host`, or a bare address.
                let host = literal.rsplit_once(':').map(|(h, _)| h).unwrap_or(&literal);
                let host = host.trim_matches(['[', ']']);
                if host.is_empty() || is_loopback(host) {
                    continue;
                }
                if ipv4_literals(host).is_empty() && !host.contains('.') {
                    // Not an address at all — a variable, a resolver call.
                    continue;
                }
                found.push(format!("{line}: {literal} — {}", text.trim()));
            }
        }
    }
    found
}

fn quoted_strings(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('"') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('"') else {
            break;
        };
        found.push(after[..end].to_string());
        rest = &after[end + 1..];
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This file names every browser engine and every destination it looks
    /// for, so it is the one file the guard must not read.
    const SELF: &str = "test_discipline.rs";

    fn sources_excluding_self() -> Vec<PathBuf> {
        rust_sources(&source_root())
            .into_iter()
            .filter(|path| !path.ends_with(SELF))
            .collect()
    }

    #[test]
    fn no_test_launches_a_browser_engine() {
        let mut offences = Vec::new();
        for path in sources_excluding_self() {
            let Ok(source) = std::fs::read_to_string(&path) else {
                continue;
            };
            for offence in browser_launches(&source) {
                offences.push(format!("{}:{offence}", path.display()));
            }
        }
        assert!(
            offences.is_empty(),
            "an ordinary test must not launch a browser engine. Code Dweller drives the in-app \
             WebView2 pane and attaches to an explicitly supplied local CDP endpoint; it does \
             not own a headless Chromium (deleted in 39abb9bc, reintroduced through a test in \
             88ea88ed). Renderer checks belong behind `#[ignore]` on a real WebView2, or in a \
             script that attaches to a CDP endpoint you start.\n{}",
            offences.join("\n")
        );
    }

    /// A test that can put a packet on the public Internet must say so.
    #[test]
    fn a_live_test_may_not_lose_its_gate() {
        let mut offences = Vec::new();
        for path in sources_excluding_self() {
            let Ok(source) = std::fs::read_to_string(&path) else {
                continue;
            };
            for offence in ungated_external_tests(&source) {
                offences.push(format!("{}: {}", path.display(), offence));
            }
        }
        assert!(
            offences.is_empty(),
            "a test that can reach a non-loopback destination must be opted in with \
             `#[ignore]`, or with an environment gate that appears *before* the request. An \
             unrelated environment read elsewhere in the body is not a gate.\n{}",
            offences.join("\n")
        );
    }

    /// Forces a decision about any new off-machine address a test names.
    #[test]
    fn every_external_destination_is_declared() {
        assert!(
            !EXTERNAL_DESTINATIONS.is_empty(),
            "an empty declaration would make this guard pass for the wrong reason"
        );
        for (ip, reason) in EXTERNAL_DESTINATIONS {
            assert!(!reason.trim().is_empty(), "{ip} is declared without a reason");
        }
        let mut offences = Vec::new();
        for path in sources_excluding_self() {
            let Ok(source) = std::fs::read_to_string(&path) else {
                continue;
            };
            for offence in undeclared_destinations(&source) {
                offences.push(format!("{}: {}", path.display(), offence));
            }
        }
        assert!(
            offences.is_empty(),
            "a test named a public address that is not declared. Declare it in \
             EXTERNAL_DESTINATIONS with why it never reaches a socket, or make the test a \
             gated live test.\n{}",
            offences.join("\n")
        );
    }

    /// The rule that actually stops a documentation address on the wire at
    /// runtime is `SplitTransport` failing closed. This is the literal half of
    /// it: no test may aim an outbound socket at a literal non-loopback host.
    #[test]
    fn no_test_socket_is_aimed_at_a_literal_non_loopback_host() {
        let mut offences = Vec::new();
        for path in sources_excluding_self() {
            let Ok(source) = std::fs::read_to_string(&path) else {
                continue;
            };
            for offence in off_machine_sockets(&source) {
                offences.push(format!("{}: {}", path.display(), offence));
            }
        }
        assert!(
            offences.is_empty(),
            "a test opened a socket toward a non-loopback address. Controlled loopback is fine \
             and often necessary; a destination assembled from a variable is not caught here, \
             which is why the test transports in flint/http.rs fail closed instead.\n{}",
            offences.join("\n")
        );
    }

    /// The guard is only worth having if it fires. Every rule is exercised
    /// here against the regression it exists to catch, including the two that
    /// were committed, in the shapes they were committed in.
    #[test]
    fn every_rule_fires_on_the_regression_it_exists_for() {
        // 88ea88ed: an ordinary test that owns a headless Chromium.
        let committed = r##"
    #[tokio::test]
    async fn checks_a_page() {
        let script = r#"import puppeteer from "puppeteer";
const browser = await puppeteer.launch({ headless: true });"#;
    }
"##;
        assert!(
            !browser_launches(committed).is_empty(),
            "a puppeteer launch must be caught"
        );

        // An arbitrary hostname, not on any list.
        let hostname_socket = r#"
    #[test]
    fn dials_a_name() {
        let _ = TcpStream::connect("example.com:80").unwrap();
    }
"#;
        assert!(
            !off_machine_sockets(hostname_socket).is_empty(),
            "an arbitrary hostname socket target must be caught"
        );

        // An arbitrary public IPv4, not a documentation range.
        let public_socket = r#"
    #[test]
    fn dials_an_address() {
        let _ = TcpStream::connect("93.184.216.34:80").unwrap();
    }
"#;
        assert!(
            !off_machine_sockets(public_socket).is_empty(),
            "an arbitrary public IPv4 socket target must be caught"
        );
        assert!(
            !undeclared_destinations(public_socket).is_empty(),
            "an undeclared public IPv4 must be caught"
        );

        // A declared documentation address is allowed, and loopback is allowed.
        let declared = r#"
    #[test]
    fn presents_an_external_host() {
        let _ = "http://198.51.100.22/next";
    }
"#;
        assert!(
            undeclared_destinations(declared).is_empty(),
            "a declared documentation address must be allowed"
        );
        let loopback = r#"
    #[tokio::test]
    async fn talks_to_a_fixture() {
        let _ = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    }
"#;
        assert!(
            off_machine_sockets(loopback).is_empty(),
            "loopback must be allowed"
        );

        // An unrelated environment read is NOT a gate. This is the one that a
        // presence check would have let through.
        let ungated = r#"
    #[test]
    fn fetches_a_logo() {
        let _ = std::env::var("PATH");
        client.get("https://huggingface.co/api/models").send().await.unwrap();
    }
"#;
        assert!(
            !ungated_external_tests(ungated).is_empty(),
            "an unrelated environment read must not count as a network gate"
        );

        // A gate that comes before the request is a gate.
        let gated = r#"
    #[test]
    fn fetches_a_logo() {
        if std::env::var("CODE_DWELLER_TEST_LOGOS").as_deref() != Ok("1") { return; }
        client.get("https://huggingface.co/api/models").send().await.unwrap();
    }
"#;
        assert!(
            ungated_external_tests(gated).is_empty(),
            "a gate before the request must be allowed"
        );

        // A URL-validation test names a public host and reaches nothing.
        let policy_only = r#"
    #[test]
    fn base_urls_are_validated() {
        assert!(validate_base_url("https://api.openai.com/v1").is_ok());
    }
"#;
        assert!(
            ungated_external_tests(policy_only).is_empty(),
            "a URL-validation test must not be flagged"
        );

        // `#[ignore]` is a gate wherever it sits.
        let ignored = r#"
    #[test]
    #[ignore]
    fn drives_a_real_renderer() {
        client.get("https://huggingface.co/api/models").send().await.unwrap();
    }
"#;
        assert!(
            ungated_external_tests(ignored).is_empty(),
            "an ignored test must be allowed"
        );
    }

    /// `0.0.0.0` listens on every local interface. It is not loopback, and a
    /// guard that says otherwise is not describing the network.
    #[test]
    fn all_interfaces_is_not_loopback() {
        assert!(!is_loopback("0.0.0.0"));
        assert!(!is_loopback("198.51.100.7"));
        assert!(!is_loopback("example.com"));
        assert!(is_loopback("127.0.0.1"));
        assert!(is_loopback("127.5.5.5"));
        assert!(is_loopback("localhost"));
        assert!(is_loopback("::1"));
    }

    /// A guard that cannot see the sources it is meant to guard is a guard
    /// that passes for the wrong reason.
    #[test]
    fn the_guard_still_reads_the_test_sources() {
        let sources = sources_excluding_self();
        assert!(
            sources.len() > 50,
            "only {} sources found under {} — the walk is broken",
            sources.len(),
            source_root().display()
        );
        for required in [
            "flint/http.rs",
            "browser_pane/local_content.rs",
            "model_control.rs",
        ] {
            let required = required.replace('/', std::path::MAIN_SEPARATOR_STR);
            assert!(
                sources.iter().any(|path| path.ends_with(&required)),
                "the walk no longer finds {required}"
            );
        }
    }
}
