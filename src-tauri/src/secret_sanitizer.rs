//! F3 Secret Sanitizer (Phase 2 — ported from `electron/modules/secretSanitizer.ts`).
//!
//! Two-pronged detection — targeted matchers for known secret formats plus a
//! Shannon-entropy threshold for high-entropy strings — operating in two modes:
//!
//!   * **detect-only** — pattern/entropy detection with NO durable side effects.
//!     Used for tokenize/count/context-guard/paste-preview/draft checks. Never
//!     vaults, never mutates session state. (F3 "detect-only mode".)
//!   * **commit/vault** — detection AND vaulting on hit; each raw span is replaced
//!     with an opaque `{{secret:ref-<uuid>}}` handle and the value pushed to the
//!     vault. Used before any durable write or model-facing payload assembly.
//!
//! Detection is hand-rolled (no `regex` dependency) but mirrors the Electron
//! patterns exactly for behavioral parity:
//!   AWS `AKIA[0-9A-Z]{16}`, Stripe `sk_live_[A-Za-z0-9]{16,}`, GitHub
//!   `gh[pousr]_[A-Za-z0-9]{36,}`, Slack `xox[baprs]-[A-Za-z0-9-]{10,}`, Google
//!   `AIza[0-9A-Za-z_-]{35}`, JWT `eyJ...\....\....`, PEM private-key blocks,
//!   authority-aware URL userinfo passwords (`scheme://user:pass@host`),
//!   explicit keyword assignments (`api_key = hunter2`, `password: hunter2`),
//!   and an entropy token `[A-Za-z0-9+/=_-]{32,}` with Shannon entropy >= 4.5.
//!
//! A detection result carries only spans + detector kind — NEVER the raw value —
//! so it is safe to place in logs, errors, and event payloads.

use crate::secret_vault::{find_handles, SecretVault, VaultedHandle};
use serde_json::Value;

const ENTROPY_THRESHOLD: f64 = 4.5;
const ENTROPY_MIN_LEN: usize = 32;

/// A detected secret span. Deliberately holds no value — only its position and
/// the detector that fired — so it never leaks the secret into logs or events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretMatch {
    pub start: usize,
    pub end: usize,
    pub kind: &'static str,
}

/// Result of a detect-only pass. `has_secret()` is the only thing most callers
/// need; `matches` is available for diagnostics and tests.
#[derive(Debug, Clone, Default)]
pub struct DetectionResult {
    pub matches: Vec<SecretMatch>,
}

impl DetectionResult {
    pub fn has_secret(&self) -> bool {
        !self.matches.is_empty()
    }
}

/// Outcome of a commit/vault pass over a single string.
#[derive(Debug, Clone, Default)]
pub struct SanitizeOutcome {
    pub text: String,
    pub had_secrets: bool,
    pub vaulted: Vec<VaultedHandle>,
}

// ---------------------------------------------------------------------------
// Detection (detect-only; pure; no side effects)
// ---------------------------------------------------------------------------

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn boundary_before(bytes: &[u8], i: usize) -> bool {
    i == 0 || !is_word_byte(bytes[i - 1])
}

fn boundary_after(bytes: &[u8], end: usize) -> bool {
    end >= bytes.len() || !is_word_byte(bytes[end])
}

fn is_base62(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn is_google_body(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_slack_body(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

fn is_jwt_body(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_entropy_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-')
}

/// Run all detectors, dedup contained matches, and skip anything already inside
/// an existing `{{secret:ref-...}}` handle. Returns spans sorted by start.
pub fn detect(text: &str) -> DetectionResult {
    if text.is_empty() {
        return DetectionResult::default();
    }
    let bytes = text.as_bytes();
    let mut raw: Vec<SecretMatch> = Vec::new();

    scan_prefix_exact(
        bytes,
        b"AKIA",
        |b| b.is_ascii_digit() || b.is_ascii_uppercase(),
        16,
        "aws-access-key",
        &mut raw,
    );
    scan_prefix_min(
        bytes,
        b"sk_live_",
        is_base62,
        16,
        "stripe-secret-key",
        &mut raw,
    );
    scan_prefix_min(
        bytes,
        b"sk-ant-",
        |b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-',
        16,
        "anthropic-token",
        &mut raw,
    );
    scan_github(bytes, &mut raw);
    scan_slack(bytes, &mut raw);
    scan_prefix_exact(
        bytes,
        b"AIza",
        is_google_body,
        35,
        "google-api-key",
        &mut raw,
    );
    scan_jwt(bytes, &mut raw);
    scan_pem(text, &mut raw);
    scan_url_userinfo(bytes, &mut raw);
    scan_keyword_assignment(text, &mut raw);
    scan_entropy(bytes, &mut raw);

    dedup_and_filter(text, raw)
}

/// `AKIA`/`AIza`-style: literal prefix + exactly `n` body chars, both boundaries.
fn scan_prefix_exact(
    bytes: &[u8],
    prefix: &[u8],
    body: fn(u8) -> bool,
    n: usize,
    kind: &'static str,
    out: &mut Vec<SecretMatch>,
) {
    let mut i = 0usize;
    while i + prefix.len() + n <= bytes.len() {
        if &bytes[i..i + prefix.len()] == prefix && boundary_before(bytes, i) {
            let bs = i + prefix.len();
            let end = bs + n;
            if bytes[bs..end].iter().all(|&b| body(b)) && boundary_after(bytes, end) {
                out.push(SecretMatch {
                    start: i,
                    end,
                    kind,
                });
                i = end;
                continue;
            }
        }
        i += 1;
    }
}

/// `sk_live_`-style: literal prefix + a maximal run of `body` chars (>= `min`),
/// with leading/trailing word boundaries.
fn scan_prefix_min(
    bytes: &[u8],
    prefix: &[u8],
    body: fn(u8) -> bool,
    min: usize,
    kind: &'static str,
    out: &mut Vec<SecretMatch>,
) {
    let mut i = 0usize;
    while i + prefix.len() < bytes.len() {
        if bytes[i..].starts_with(prefix) && boundary_before(bytes, i) {
            let bs = i + prefix.len();
            let mut j = bs;
            while j < bytes.len() && body(bytes[j]) {
                j += 1;
            }
            if j - bs >= min && boundary_after(bytes, j) {
                out.push(SecretMatch {
                    start: i,
                    end: j,
                    kind,
                });
                i = j;
                continue;
            }
        }
        i += 1;
    }
}

/// `gh[pousr]_[A-Za-z0-9]{36,}`.
fn scan_github(bytes: &[u8], out: &mut Vec<SecretMatch>) {
    let mut i = 0usize;
    while i + 4 < bytes.len() {
        if bytes[i] == b'g'
            && bytes[i + 1] == b'h'
            && matches!(bytes[i + 2], b'p' | b'o' | b'u' | b's' | b'r')
            && bytes[i + 3] == b'_'
            && boundary_before(bytes, i)
        {
            let bs = i + 4;
            let mut j = bs;
            while j < bytes.len() && is_base62(bytes[j]) {
                j += 1;
            }
            if j - bs >= 36 && boundary_after(bytes, j) {
                out.push(SecretMatch {
                    start: i,
                    end: j,
                    kind: "github-token",
                });
                i = j;
                continue;
            }
        }
        i += 1;
    }
}

/// `xox[baprs]-[A-Za-z0-9-]{10,}`.
fn scan_slack(bytes: &[u8], out: &mut Vec<SecretMatch>) {
    let mut i = 0usize;
    while i + 5 < bytes.len() {
        if &bytes[i..i + 3] == b"xox"
            && matches!(bytes[i + 3], b'b' | b'a' | b'p' | b'r' | b's')
            && bytes[i + 4] == b'-'
            && boundary_before(bytes, i)
        {
            let bs = i + 5;
            let mut j = bs;
            while j < bytes.len() && is_slack_body(bytes[j]) {
                j += 1;
            }
            if j - bs >= 10 {
                out.push(SecretMatch {
                    start: i,
                    end: j,
                    kind: "slack-token",
                });
                i = j;
                continue;
            }
        }
        i += 1;
    }
}

/// `eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}`.
fn scan_jwt(bytes: &[u8], out: &mut Vec<SecretMatch>) {
    let mut i = 0usize;
    while i + 3 < bytes.len() {
        if &bytes[i..i + 3] == b"eyJ" && boundary_before(bytes, i) {
            if let Some(end) = jwt_from(bytes, i + 3) {
                out.push(SecretMatch {
                    start: i,
                    end,
                    kind: "jwt",
                });
                i = end;
                continue;
            }
        }
        i += 1;
    }
}

fn jwt_from(bytes: &[u8], start: usize) -> Option<usize> {
    // seg1 (>=10) . seg2 (>=10) . seg3 (>=10), trailing boundary.
    let mut j = start;
    let seg = |from: usize| -> usize {
        let mut k = from;
        while k < bytes.len() && is_jwt_body(bytes[k]) {
            k += 1;
        }
        k
    };
    let e1 = seg(j);
    if e1 - j < 10 || e1 >= bytes.len() || bytes[e1] != b'.' {
        return None;
    }
    j = e1 + 1;
    let e2 = seg(j);
    if e2 - j < 10 || e2 >= bytes.len() || bytes[e2] != b'.' {
        return None;
    }
    j = e2 + 1;
    let e3 = seg(j);
    if e3 - j < 10 || !boundary_after(bytes, e3) {
        return None;
    }
    Some(e3)
}

/// `scheme://user:password@host` — flags the password span of URL userinfo.
/// Authority-aware: the `@` must appear after `://` before any `/`, `?`, `#`,
/// or whitespace, otherwise the `@` is not userinfo (e.g. the Google Fonts
/// query `css2?family=Orbitron:wght@400` is plain syntax, not a credential).
fn scan_url_userinfo(bytes: &[u8], out: &mut Vec<SecretMatch>) {
    let mut i = 0usize;
    while i + 3 < bytes.len() {
        if &bytes[i..i + 3] != b"://" {
            i += 1;
            continue;
        }
        let auth_start = i + 3;
        let mut colon: Option<usize> = None;
        let mut at: Option<usize> = None;
        let mut j = auth_start;
        while j < bytes.len() {
            match bytes[j] {
                b'@' => {
                    at = Some(j);
                    break;
                }
                b'/' | b'?' | b'#' => break,
                b':' => {
                    if colon.is_none() {
                        colon = Some(j);
                    }
                }
                b if b.is_ascii_whitespace() => break,
                _ => {}
            }
            j += 1;
        }
        if let (Some(colon), Some(at)) = (colon, at) {
            // Non-empty user and non-empty password only.
            if colon > auth_start && at > colon + 1 {
                out.push(SecretMatch {
                    start: colon + 1,
                    end: at,
                    kind: "url-userinfo-password",
                });
            }
        }
        i = auth_start;
    }
}

/// Keys that mark an explicit secret assignment. Exact-token match only
/// (`client_secret`, `font-family`, `--accent` etc. do not match), so plain
/// CSS/code/prose never trips the detector.
const KEYWORD_ASSIGNMENT_KEYS: &[&str] = &[
    "api_key",
    "api-key",
    "apikey",
    "secret",
    "password",
    "passwd",
    "auth_key",
    "auth-key",
    "bearer_token",
    "access_token",
    "refresh_token",
    "connection_string",
    "code",
    "authorization_code",
    "code_verifier",
    "token",
    "x-api-key",
];

/// True when `token` (case-insensitive, exact) is a secret assignment key.
fn is_secret_assignment_key(token: &str) -> bool {
    KEYWORD_ASSIGNMENT_KEYS
        .iter()
        .any(|key| token.eq_ignore_ascii_case(key))
}

/// `code` is both an OAuth authorization code and the most common word in a
/// diagnostic line: `exit code: 101`, `status code: 404`, `error code: 0x80070005`.
/// Vaulting the diagnostic form is not a harmless false positive — it removes
/// the one value a failing agent needs, and it did: a build failure reached the
/// model as `Last exit code: {{secret:ref-…}}` and the run looped without ever
/// seeing why.
///
/// The two forms are cleanly separable by value. An exit/status code is a small
/// integer or an `0x` literal; a real authorization code is long and opaque.
/// Only the bare `code` key is ambiguous — `authorization_code` and
/// `code_verifier` are unconditional and unaffected.
fn is_diagnostic_code(key: &str, value: &str) -> bool {
    if !key.eq_ignore_ascii_case("code") {
        return false;
    }
    let value = value
        .trim()
        .trim_matches(|ch| matches!(ch, '"' | '\'' | ')' | ']' | '.' | ','));
    let digits = match value.strip_prefix("0x").or_else(|| value.strip_prefix("0X")) {
        Some(hex) => return !hex.is_empty() && hex.chars().all(|ch| ch.is_ascii_hexdigit()),
        None => value.strip_prefix('-').unwrap_or(value),
    };
    !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit())
}

/// `Debug` output from Flint uses named, non-secret error variants:
/// `FlintError { code: ExecutionFailed, message: ... }`. The bare `code`
/// assignment is also used for OAuth credentials, so never allowlist these
/// words outside this exact diagnostic structure.
fn is_flint_error_diagnostic_code(prefix: &str, key: &str, value: &str) -> bool {
    key.eq_ignore_ascii_case("code")
        && prefix.trim_end().ends_with("FlintError {")
        && matches!(
            value,
            "ParseFailed"
                | "UnsupportedConstruct"
                | "PreferenceRedirect"
                | "ExpansionFailed"
                | "PolicyDenied"
                | "IoDenied"
                | "CapabilityRequired"
                | "CapabilityUnknown"
                | "CapabilityDenied"
                | "ExecutionFailed"
                | "TimedOut"
        )
}

/// Key and value together decide a keyword assignment, so an ambiguous key can
/// be resolved by what it was assigned.
fn is_secret_assignment(key: &str, value: &str) -> bool {
    is_secret_assignment_key(key)
        && is_vaultable_assignment_value(value)
        && !is_diagnostic_code(key, value)
}

/// True when an assignment value is real material worth vaulting — filters
/// empties, placeholders (`<YOUR_API_KEY>`, `YOUR_PASSWORD_HERE`), literals
/// (`redacted`, `null`, booleans), lossy `[REDACTED_*]` markers, and existing
/// `{{secret:ref-*}}` handles / JSON object openers.
fn is_vaultable_assignment_value(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() || v == "\"\"" || v == "''" {
        return false;
    }
    if v.starts_with(['{', '<', '[', '=', ':', '$']) {
        return false;
    }
    if v.eq_ignore_ascii_case("redacted")
        || v.eq_ignore_ascii_case("null")
        || v.eq_ignore_ascii_case("none")
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("false")
    {
        return false;
    }
    // ALL_CAPS_WITH_UNDERSCORES reads as a placeholder, not a value.
    if v.contains('_')
        && v.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return false;
    }
    true
}

/// Explicit low-entropy keyword assignments: `api_key = hunter2`,
/// `password: hunter2`, `secret = "hunter2"`. Flags the VALUE span only (the
/// inside of the quotes for quoted values), never the key or operator, so
/// syntax survives the handle substitution. The key must be the exact token
/// immediately before `=`/`:` — `color: red`, `Orbitron:wght@400`, and prose
/// mentioning "password" never match.
fn scan_keyword_assignment(text: &str, out: &mut Vec<SecretMatch>) {
    let mut line_start = 0usize;
    for raw_line in text.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\n', '\r']);
        scan_keyword_assignment_line(line, line_start, out);
        line_start += raw_line.len();
    }
}

fn scan_keyword_assignment_line(line: &str, line_start: usize, out: &mut Vec<SecretMatch>) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let op = bytes[i];
        if op != b'=' && op != b':' {
            i += 1;
            continue;
        }
        // Not an assignment: comparison (`==`, `!=`, `<=`, `>=`), arrow (`=>`),
        // or path/walrus (`::`, `:=`) operators.
        if i > 0 && matches!(bytes[i - 1], b'=' | b'!' | b'<' | b'>' | b':') {
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() && matches!(bytes[i + 1], b'=' | b'>' | b':') {
            i += 2;
            continue;
        }
        // The key is the exact identifier token immediately before the operator.
        let mut k = i;
        while k > 0 && matches!(bytes[k - 1], b' ' | b'\t') {
            k -= 1;
        }
        let token_end = k;
        while k > 0
            && (bytes[k - 1].is_ascii_alphanumeric()
                || bytes[k - 1] == b'_'
                || bytes[k - 1] == b'-')
        {
            k -= 1;
        }
        let assignment_key = &line[k..token_end];
        if !is_secret_assignment_key(assignment_key) {
            i += 1;
            continue;
        }
        // Value: quoted → the span inside the quotes; bare → up to whitespace,
        // `;`, or `,`.
        let mut v = i + 1;
        while v < bytes.len() && matches!(bytes[v], b' ' | b'\t') {
            v += 1;
        }
        if v >= bytes.len() {
            break;
        }
        let (value_start, value_end) = if bytes[v] == b'"' || bytes[v] == b'\'' {
            let quote = bytes[v] as char;
            let start = v + 1;
            match line[start..].find(quote) {
                Some(rel) => (start, start + rel),
                None => {
                    i = v + 1;
                    continue;
                }
            }
        } else {
            let mut end = v;
            while end < bytes.len() && !matches!(bytes[end], b' ' | b'\t' | b';' | b',') {
                end += 1;
            }
            (v, end)
        };
        if value_end > value_start
            && is_vaultable_assignment_value(&line[value_start..value_end])
            && !is_diagnostic_code(assignment_key, &line[value_start..value_end])
            && !is_flint_error_diagnostic_code(
                &line[..k],
                assignment_key,
                &line[value_start..value_end],
            )
        {
            out.push(SecretMatch {
                start: line_start + value_start,
                end: line_start + value_end,
                kind: "keyword-assignment",
            });
        }
        i = value_end.max(i + 1);
    }
}

/// PEM `-----BEGIN [algo ]PRIVATE KEY----- ... -----END [algo ]PRIVATE KEY-----`.
fn scan_pem(text: &str, out: &mut Vec<SecretMatch>) {
    const ALGOS: &[&str] = &["", "RSA ", "EC ", "OPENSSH ", "DSA ", "PGP "];
    let begins: Vec<String> = ALGOS
        .iter()
        .map(|a| format!("-----BEGIN {a}PRIVATE KEY-----"))
        .collect();
    let ends: Vec<String> = ALGOS
        .iter()
        .map(|a| format!("-----END {a}PRIVATE KEY-----"))
        .collect();
    let mut search_from = 0usize;
    while search_from < text.len() {
        let Some((bstart, blen)) = first_marker(text, search_from, &begins) else {
            break;
        };
        let after_begin = bstart + blen;
        if let Some((estart, elen)) = first_marker(text, after_begin, &ends) {
            let end = estart + elen;
            out.push(SecretMatch {
                start: bstart,
                end,
                kind: "private-key-block",
            });
            search_from = end;
        } else {
            break;
        }
    }
}

/// First occurrence at or after `from` of any of `markers`; returns (start, len).
fn first_marker(text: &str, from: usize, markers: &[String]) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    for marker in markers {
        if let Some(rel) = text[from..].find(marker.as_str()) {
            let start = from + rel;
            match best {
                // Prefer the earliest start, then the longest marker at that start.
                Some((bs, bl)) if start > bs || (start == bs && marker.len() <= bl) => {}
                _ => best = Some((start, marker.len())),
            }
        }
    }
    best
}

/// Entropy: maximal `[A-Za-z0-9+/=_-]{32,}` runs whose Shannon entropy >= 4.5.
fn scan_entropy(bytes: &[u8], out: &mut Vec<SecretMatch>) {
    let mut i = 0usize;
    while i < bytes.len() {
        if is_entropy_char(bytes[i]) {
            let start = i;
            while i < bytes.len() && is_entropy_char(bytes[i]) {
                i += 1;
            }
            if i - start >= ENTROPY_MIN_LEN
                && shannon_entropy(&bytes[start..i]) >= ENTROPY_THRESHOLD
                && !is_integrity_hash(&bytes[start..i])
            {
                out.push(SecretMatch {
                    start,
                    end: i,
                    kind: "high-entropy",
                });
            }
        } else {
            i += 1;
        }
    }
}

/// Subresource-Integrity / package-lockfile integrity digests
/// (`sha256-<base64>`, `sha512-<base64>`, …). These are *public* content
/// digests, not secrets: reading a single `bun.lock` / `package-lock.json`
/// through a tool result would otherwise vault hundreds of them (the confirmed
/// F3 flood — see CodeDweller_SecurityFindings_F3_VaultAuthority.md). Matched by
/// algorithm prefix only, so a genuine unknown secret — which carries no such
/// prefix — still trips the entropy prong.
fn is_integrity_hash(run: &[u8]) -> bool {
    const PREFIXES: [&[u8]; 4] = [b"sha1-", b"sha256-", b"sha384-", b"sha512-"];
    PREFIXES
        .iter()
        .any(|p| run.len() > p.len() && run[..p.len()].eq_ignore_ascii_case(p))
}

fn shannon_entropy(bytes: &[u8]) -> f64 {
    let mut counts = [0u32; 256];
    for &b in bytes {
        counts[b as usize] += 1;
    }
    let len = bytes.len() as f64;
    let mut entropy = 0.0;
    for &count in counts.iter() {
        if count > 0 {
            let p = count as f64 / len;
            entropy -= p * p.log2();
        }
    }
    entropy
}

/// Sort by start (then longer first), drop matches fully contained in an earlier
/// match, and skip anything inside an existing secret handle.
/// The body of a `{{secret:` handle whose closing braces are missing.
///
/// `find_handles` only reports well-formed handles, so a handle cut mid-token —
/// which happens whenever vaulted text is length-capped, as carried WS8 anchors
/// are — is invisible to the containment guard above. Its `ref-<uuid>` body is
/// then a 36-character high-entropy token, so the entropy detector vaults it and
/// emits `{{secret:{{secret:ref-…}}`. Carried forward, that compounds once per
/// turn.
///
/// Deliberately narrow. It matches only a `ref-` body of hex digits and dashes
/// sitting immediately after the opener — the shape this vault itself mints, and
/// one no credential takes. A broader "skip anything after a stray `{{secret:`"
/// rule would let `{{secret:AKIA…` carry a live key straight to the model, which
/// is the Tier-1 invariant this module exists to hold.
fn is_orphaned_handle_body(text: &str, m: &SecretMatch) -> bool {
    const OPEN: &str = "{{secret:";
    if !text[..m.start].ends_with(OPEN) {
        return false;
    }
    let body = &text[m.start..m.end];
    body.starts_with(HANDLE_REF_PREFIX)
        && body.len() > HANDLE_REF_PREFIX.len()
        && body[HANDLE_REF_PREFIX.len()..]
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// Mirrors `secret_vault`'s handle prefix; kept local so this guard cannot drift
/// into accepting a shape the vault never mints.
const HANDLE_REF_PREFIX: &str = "ref-";

fn dedup_and_filter(text: &str, mut raw: Vec<SecretMatch>) -> DetectionResult {
    raw.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    let handles = find_handles(text);
    let inside_handle =
        |start: usize, end: usize| handles.iter().any(|(hs, he, _)| start >= *hs && end <= *he);
    let mut kept: Vec<SecretMatch> = Vec::new();
    for m in raw {
        if inside_handle(m.start, m.end) {
            continue;
        }
        if is_orphaned_handle_body(text, &m) {
            continue;
        }
        if kept.iter().any(|p| m.start >= p.start && m.end <= p.end) {
            continue;
        }
        kept.push(m);
    }
    DetectionResult { matches: kept }
}

// ---------------------------------------------------------------------------
// Commit/vault
// ---------------------------------------------------------------------------

/// Detect and vault secrets in `text`, replacing each raw span with an opaque
/// handle. Requires a vault; this is the only path that creates durable vault
/// entries.
pub fn commit(text: &str, vault: &SecretVault) -> Result<SanitizeOutcome, String> {
    let detection = detect(text);
    if detection.matches.is_empty() {
        return Ok(SanitizeOutcome {
            text: text.to_string(),
            had_secrets: false,
            vaulted: Vec::new(),
        });
    }
    // Replace from the end so earlier byte offsets stay valid.
    let mut result = text.to_string();
    let mut vaulted = Vec::new();
    for m in detection.matches.iter().rev() {
        let raw_value = &text[m.start..m.end];
        let handle = vault.vault(raw_value, m.kind)?;
        result.replace_range(m.start..m.end, &handle.token);
        vaulted.push(handle);
    }
    vaulted.reverse();
    Ok(SanitizeOutcome {
        text: result,
        had_secrets: true,
        vaulted,
    })
}

/// Image payload fields are binary transport encoding, never secrets. A PNG
/// base64 blob is indistinguishable from a high-entropy token to the scanner,
/// and vaulting one blows the OS keyring value limit (Windows: 2560 chars) and
/// destroys the image. Skip exactly these fields — manifest text, notes, and
/// every other string still get scanned.
fn is_image_payload_key(key: &str) -> bool {
    matches!(
        key,
        "imageBase64"
            | "image_base64"
            | "pngBase64"
            | "png_base64"
            | "frameBase64"
            | "thumbnailBase64"
    )
}

/// `data:image/...;base64,` URLs (multimodal `image_url` parts) are image
/// transport, not secret material.
fn is_image_data_url(s: &str) -> bool {
    s.starts_with("data:image/")
}

/// Recursively commit-vault every string inside a JSON value (tool output, a
/// message array, etc). Returns the set of vaulted handles discovered.
pub fn commit_json_value(
    value: &mut Value,
    vault: &SecretVault,
) -> Result<Vec<VaultedHandle>, String> {
    let mut vaulted = Vec::new();
    commit_json_inner(value, vault, &mut vaulted)?;
    Ok(vaulted)
}

/// Rewrite an object's KEYS that carry secret spans, preserving every value.
///
/// Tool-call `arguments` are model-authored JSON, so a key is model-controlled
/// and a secret hides in a key as easily as in a value; value-only recursion
/// would leave it on disk. Rewriting keys can make two distinct keys collide
/// (two keys differing only by the secret), so a collision is disambiguated
/// with a deterministic suffix instead of silently dropping a field.
///
/// Returns an error so the vault path fails closed rather than leaving a raw
/// key behind; the redaction path is infallible and returns `Ok`.
fn map_object_keys(
    obj: &mut serde_json::Map<String, Value>,
    mut sanitize_key: impl FnMut(&str) -> Result<Option<String>, String>,
) -> Result<(), String> {
    let mut replacements: Vec<(String, String)> = Vec::new();
    for key in obj.keys() {
        if let Some(sanitized) = sanitize_key(key)? {
            replacements.push((key.clone(), sanitized));
        }
    }
    if replacements.is_empty() {
        return Ok(());
    }
    // Keys that are not being rewritten already own their name.
    let rewritten: Vec<&String> = replacements.iter().map(|(original, _)| original).collect();
    let mut taken: Vec<String> = obj
        .keys()
        .filter(|key| !rewritten.contains(&key))
        .cloned()
        .collect();
    for (original, sanitized) in replacements {
        let mut candidate = sanitized.clone();
        let mut suffix = 1usize;
        while taken.contains(&candidate) {
            candidate = format!("{sanitized}#{suffix}");
            suffix += 1;
        }
        taken.push(candidate.clone());
        if let Some(value) = obj.remove(&original) {
            obj.insert(candidate, value);
        }
    }
    Ok(())
}

fn commit_json_inner(
    value: &mut Value,
    vault: &SecretVault,
    vaulted: &mut Vec<VaultedHandle>,
) -> Result<(), String> {
    match value {
        Value::String(s) => {
            if is_image_data_url(s) {
                return Ok(());
            }
            let outcome = commit(s, vault)?;
            if outcome.had_secrets {
                *s = outcome.text;
                vaulted.extend(outcome.vaulted);
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                commit_json_inner(item, vault, vaulted)?;
            }
        }
        Value::Object(obj) => {
            // Model-authored argument keys are sanitized too, fail-closed.
            map_object_keys(obj, |key| {
                let outcome = commit(key, vault)?;
                Ok(outcome.had_secrets.then_some(outcome.text))
            })?;
            for (key, child) in obj.iter_mut() {
                if is_image_payload_key(key) && child.is_string() {
                    continue;
                }
                // Object-key aware: a string value under an exact secret
                // keyword key is vaulted whole (low entropy or not), so the
                // model only ever sees a reversible handle.
                if let Value::String(s) = child {
                    if is_secret_assignment(key, s) {
                        let handle = vault.vault(s, "keyword-assignment")?;
                        *s = handle.token.clone();
                        vaulted.push(handle);
                        continue;
                    }
                }
                commit_json_inner(child, vault, vaulted)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Detect-only over a JSON value (no side effects). True if any string holds a
/// secret. Applies the same image-payload skips as `commit_json_value` so the
/// fail-closed re-check never flags a payload the committer deliberately kept.
pub fn detect_json_value(value: &Value) -> bool {
    match value {
        Value::String(s) => !is_image_data_url(s) && detect(s).has_secret(),
        Value::Array(arr) => arr.iter().any(detect_json_value),
        Value::Object(obj) => obj.iter().any(|(key, child)| {
            if is_image_payload_key(key) && child.is_string() {
                false
            } else if let Value::String(s) = child {
                // Mirror the commit path's object-key rule so the fail-closed
                // re-check flags exactly what the committer would vault.
                is_secret_assignment(key, s) || detect_json_value(child)
            } else {
                detect_json_value(child)
            }
        }) || obj.keys().any(|key| detect(key).has_secret()),
        _ => false,
    }
}

/// Irreversibly replace detected raw secret spans with a fixed marker. This is
/// used only as a fail-closed fallback for renderer/log/tool/compact paths when
/// vault storage is unavailable and preserving the raw value is not required.
pub fn redact_detected(text: &str) -> String {
    let detection = detect(text);
    if detection.matches.is_empty() {
        return text.to_string();
    }
    let mut result = text.to_string();
    for m in detection.matches.iter().rev() {
        result.replace_range(m.start..m.end, "[REDACTED SECRET]");
    }
    result
}

pub fn redact_detected_json_value(value: &mut Value) {
    match value {
        Value::String(s) => {
            if is_image_data_url(s) {
                return;
            }
            let redacted = redact_detected(s);
            if redacted != *s {
                *s = redacted;
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                redact_detected_json_value(item);
            }
        }
        Value::Object(obj) => {
            // Mirror the commit path: a model-authored key can carry a secret.
            map_object_keys(obj, |key| {
                Ok(Some(redact_detected(key)).filter(|redacted| redacted != key))
            })
            .expect("key redaction is infallible");
            for (key, child) in obj.iter_mut() {
                if is_image_payload_key(key) && child.is_string() {
                    continue;
                }
                // Fail-closed fallback mirrors the commit path's object-key rule.
                if let Value::String(s) = child {
                    if is_secret_assignment(key, s) {
                        *s = "[REDACTED SECRET]".to_string();
                        continue;
                    }
                }
                redact_detected_json_value(child);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret_vault::SecretVault;

    fn kinds(text: &str) -> Vec<&'static str> {
        detect(text).matches.into_iter().map(|m| m.kind).collect()
    }

    #[test]
    fn detects_known_token_formats() {
        assert!(kinds("key AKIAIOSFODNN7EXAMPLE end").contains(&"aws-access-key"));
        assert!(kinds("sk_live_abcdef0123456789ABCD ok").contains(&"stripe-secret-key"));
        assert!(kinds(&format!("t ghp_{} z", "a".repeat(36))).contains(&"github-token"));
        // A Google API key is `AIza` + exactly 35 chars (39 total).
        let google = format!("AIza{} x", "b".repeat(35));
        assert!(kinds(&google).contains(&"google-api-key"));
        assert!(kinds("xoxb-1234567890-abcdefABCDEF ok").contains(&"slack-token"));
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36";
        assert!(kinds(jwt).contains(&"jwt"));
    }

    #[test]
    fn detects_pem_private_key_block() {
        let pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIBOwIBAAJBAKj34\nabc\n-----END RSA PRIVATE KEY-----";
        let result = detect(pem);
        assert!(result.matches.iter().any(|m| m.kind == "private-key-block"));
        // The whole block is one span.
        let m = result
            .matches
            .iter()
            .find(|m| m.kind == "private-key-block")
            .unwrap();
        assert_eq!(&pem[m.start..m.end], pem);
    }

    #[test]
    fn detects_high_entropy_token() {
        // 43-char random-looking base64 string.
        let token = "Zk9pX2hQ3rT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2pQ";
        assert!(kinds(&format!("token={token}")).contains(&"high-entropy"));
    }

    #[test]
    fn skips_lockfile_integrity_hashes() {
        // A `bun.lock` / `package-lock.json` integrity line: public content
        // digest, not a secret. Must not trip the entropy prong (F3 flood).
        let line =
            "\"integrity\": \"sha512-Zk9pX2hQ3rT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2pQZk9pX2hQ3rT8vYbN2c==\"";
        assert!(
            !kinds(line).contains(&"high-entropy"),
            "SRI/integrity digest must not be vaulted"
        );
        // sha1- variant likewise.
        let sha1 = "resolved sha1-Zk9pX2hQ3rT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2pQ2cM5dW7e=";
        assert!(!kinds(sha1).contains(&"high-entropy"));
        // A genuine unknown token with no algorithm prefix still fires.
        let token = "Zk9pX2hQ3rT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2pQ";
        assert!(kinds(&format!("token={token}")).contains(&"high-entropy"));
    }

    #[test]
    fn detects_url_userinfo_password_authority_only() {
        // Real userinfo in the authority: the password span is flagged.
        let result = detect("db url postgres://user:hunter2@example.com/prod");
        let m = result
            .matches
            .iter()
            .find(|m| m.kind == "url-userinfo-password")
            .expect("userinfo password should be detected");
        assert_eq!(
            &"db url postgres://user:hunter2@example.com/prod"[m.start..m.end],
            "hunter2"
        );
        // An `@` past `/`, `?`, or `#` is not userinfo — plain URL syntax.
        assert!(kinds(
            "https://fonts.googleapis.com/css2?family=Orbitron:wght@400;700&display=swap"
        )
        .is_empty());
    }

    #[test]
    fn committing_already_vaulted_text_does_not_nest_handles() {
        // WS8 anchors are vaulted, persisted, then replayed through the same
        // payload sanitizer on every later turn. A second commit that re-vaulted
        // its own handle would produce `{{secret:{{secret:ref-…}}` and compound
        // once per turn for as long as the anchor is carried, so idempotency is
        // a durability property here, not just tidiness.
        let vault = SecretVault::in_memory_for_test();
        let first = commit("aws key AKIAIOSFODNN7EXAMPLE in use", &vault).unwrap();
        assert!(first.had_secrets, "fixture must actually vault something");
        assert!(first.text.contains("{{secret:ref-"));

        let second = commit(&first.text, &vault).unwrap();
        assert_eq!(second.text, first.text, "re-commit rewrote a vaulted handle");
        assert!(!second.text.contains("{{secret:{{secret:"));

        // And again, since the reported shape only appears after repeated carry.
        let third = commit(&second.text, &vault).unwrap();
        assert_eq!(third.text, first.text);
    }

    #[test]
    fn a_truncated_handle_is_not_re_vaulted_into_a_nested_one() {
        // Anchors are length-capped, so a carried one can be cut mid-handle.
        // `find_handles` only accepts a closed `{{secret:ref-…}}`, so a cut one
        // is invisible to the skip guard and its body is a high-entropy token —
        // exactly the shape that would nest.
        let vault = SecretVault::in_memory_for_test();
        let full = commit("token AKIAIOSFODNN7EXAMPLE", &vault).unwrap();
        let truncated = &full.text[..full.text.len() - 2];

        let out = commit(truncated, &vault).unwrap();
        assert!(
            !out.text.contains("{{secret:{{secret:"),
            "truncated handle nested: {}",
            out.text,
        );
    }

    #[test]
    fn a_stray_handle_opener_cannot_smuggle_a_real_secret_past_the_vault() {
        // The orphaned-body guard must stay narrow: text can arrive containing a
        // literal `{{secret:` from anywhere, and if that were enough to suppress
        // detection, prefixing a key with it would hand the raw value to the
        // model. Only the vault's own `ref-<hex>` shape is exempt.
        let vault = SecretVault::in_memory_for_test();
        for line in [
            "{{secret:AKIAIOSFODNN7EXAMPLE",
            "{{secret:sk-ant-0123456789abcdefghij",
            "{{secret:refAKIAIOSFODNN7EXAMPLE",
        ] {
            let out = commit(line, &vault).unwrap();
            assert!(out.had_secrets, "secret survived behind a stray opener: {line}");
            assert!(
                !out.text.contains("AKIAIOSFODNN7EXAMPLE") && !out.text.contains("sk-ant-0123"),
                "raw secret reached the output: {}",
                out.text,
            );
        }
    }

    #[test]
    fn diagnostic_exit_codes_survive_the_keyword_pass() {
        // Regression: `code` is a keyword assignment key, so `exit code: 101`
        // was vaulted and a failing build reached the model as
        // `Last exit code: {{secret:ref-…}}` — the one value it needed to
        // recover, removed. Numeric and 0x codes are never credentials.
        let vault = SecretVault::in_memory_for_test();
        for line in [
            "process didn't exit successfully (exit code: 101)",
            "status code: 404",
            "error code: 0x80070005",
            "code: -1",
        ] {
            let out = commit(line, &vault).unwrap();
            assert_eq!(out.text, line, "diagnostic redacted: {line}");
            assert!(!out.had_secrets);
        }
    }

    #[test]
    fn flint_error_diagnostic_codes_survive_without_exposing_oauth_codes() {
        let vault = SecretVault::in_memory_for_test();
        for code in [
            "ParseFailed", "UnsupportedConstruct", "PreferenceRedirect",
            "ExpansionFailed", "PolicyDenied", "IoDenied",
            "CapabilityRequired", "CapabilityUnknown", "CapabilityDenied",
            "ExecutionFailed", "TimedOut",
        ] {
            let diagnostic = format!(
                "FlintError {{ code: {code}, message: \"execution permit became stale while queued; changed fields: workspaceCandidateFingerprint\", retryable: true }}"
            );
            let out = commit(&diagnostic, &vault).unwrap();
            assert_eq!(out.text, diagnostic, "Flint code was wrongly vaulted: {code}");
            assert!(!out.had_secrets);
        }
        // The same word outside Flint's error structure remains a potentially
        // sensitive authorization code, as does an unknown value inside it.
        for secret in [
            "code: ExecutionFailed",
            "FlintError { code: realOpaqueAuthCode123, message: denied }",
        ] {
            let out = commit(secret, &vault).unwrap();
            assert!(out.had_secrets, "unexpected secret exception: {secret}");
            assert!(!out.text.contains("realOpaqueAuthCode123"));
        }
    }

    #[test]
    fn opaque_authorization_codes_are_still_vaulted() {
        // The narrowing is by value shape, not by dropping the key: a real
        // OAuth code is opaque, and the dedicated keys stay unconditional.
        let vault = SecretVault::in_memory_for_test();
        let out = commit("code=4wA0xRfQ7bTn2LmZ9pKd", &vault).unwrap();
        assert!(out.text.starts_with("code={{secret:ref-"), "got: {}", out.text);
        let out = commit("authorization_code: 0451", &vault).unwrap();
        assert!(out.text.starts_with("authorization_code: {{secret:ref-"));
        let out = commit("code_verifier: 12345", &vault).unwrap();
        assert!(out.text.starts_with("code_verifier: {{secret:ref-"));
    }

    #[test]
    fn vaults_low_entropy_keyword_assignment_values() {
        let vault = SecretVault::in_memory_for_test();
        let out = commit("api_key = hunter2", &vault).unwrap();
        assert!(
            out.text.starts_with("api_key = {{secret:ref-"),
            "got: {}",
            out.text
        );
        let out = commit("password: hunter2", &vault).unwrap();
        assert!(out.text.starts_with("password: {{secret:ref-"));
        // Quoted value: only the inside of the quotes is vaulted.
        let out = commit("const secret = \"hunter2\";", &vault).unwrap();
        assert!(out.text.starts_with("const secret = \"{{secret:ref-"));
        assert!(out.text.ends_with("\";"));
        assert!(!out.text.contains("hunter2"));
    }

    #[test]
    fn keyword_assignment_skips_css_fonts_prose_and_placeholders() {
        for text in [
            "color: red",
            "font-family: Orbitron",
            "background: linear-gradient(90deg, #000, #fff)",
            "--accent: #ff6600",
            "Orbitron:wght@400",
            "https://fonts.googleapis.com/css2?family=Orbitron:wght@400;700&display=swap",
            "The password field is required.",
            "Do not hardcode an api_key.",
            "api_key = \"\"",
            "password: ''",
            "api_key = <YOUR_API_KEY>",
            "password = YOUR_PASSWORD_HERE",
            "secret = redacted",
            "password = [REDACTED_SECRET]",
            "password = {{secret:ref-11111111-1111-1111-1111-111111111111}}",
        ] {
            assert!(
                !detect(text).has_secret(),
                "false positive on: {text} → {:?}",
                detect(text).matches
            );
        }
    }

    #[test]
    fn commit_json_vaults_secret_keyword_object_values() {
        let vault = SecretVault::in_memory_for_test();
        let mut value = serde_json::json!({
            "api_key": "hunter2",
            "normal": "hello world",
            "password": "",
        });
        let vaulted = commit_json_value(&mut value, &vault).unwrap();
        assert!(value["api_key"]
            .as_str()
            .unwrap()
            .starts_with("{{secret:ref-"));
        assert_eq!(value["normal"], "hello world");
        assert_eq!(value["password"], "");
        assert_eq!(vaulted.len(), 1);
        // Committed output passes the fail-closed re-check.
        assert!(!detect_json_value(&value));
    }

    #[test]
    fn ordinary_prose_has_no_false_positives() {
        let prose = "The quick brown fox jumps over the lazy dog near the riverbank at dawn.";
        assert!(
            !detect(prose).has_secret(),
            "prose flagged: {:?}",
            detect(prose).matches
        );
        let codey = "let total = items.length + offset; return formatCurrency(total);";
        assert!(
            !detect(codey).has_secret(),
            "code flagged: {:?}",
            detect(codey).matches
        );
    }

    #[test]
    fn detect_only_has_no_side_effects() {
        // detect() never touches a vault; an isolated vault stays empty.
        let vault = SecretVault::in_memory_for_test();
        let _ = detect("AKIAIOSFODNN7EXAMPLE");
        assert!(vault.list_unresolved().is_empty());
        assert!(!vault.is_known_handle("{{secret:ref-anything}}"));
    }

    #[test]
    fn commit_creates_handle_and_removes_raw_value() {
        let vault = SecretVault::in_memory_for_test();
        let outcome = commit("here is AKIAIOSFODNN7EXAMPLE in text", &vault).unwrap();
        assert!(outcome.had_secrets);
        assert_eq!(outcome.vaulted.len(), 1);
        assert!(!outcome.text.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(outcome.text.contains("{{secret:ref-"));
        // The vaulted handle resolves back to the raw value (backend-only).
        let handle = &outcome.vaulted[0];
        assert!(vault.is_known_handle(&handle.token));
    }

    #[test]
    fn detection_result_carries_no_raw_value() {
        // SecretMatch has only span + kind; its Debug output cannot leak the value.
        let dbg = format!("{:?}", detect("AKIAIOSFODNN7EXAMPLE").matches);
        assert!(!dbg.contains("AKIAIOSFODNN7EXAMPLE"));
    }

    #[test]
    fn commit_is_idempotent_over_existing_handles() {
        let vault = SecretVault::in_memory_for_test();
        let first = commit("AKIAIOSFODNN7EXAMPLE", &vault).unwrap();
        // Running commit again on already-sanitized text vaults nothing new.
        let second = commit(&first.text, &vault).unwrap();
        assert!(!second.had_secrets);
        assert_eq!(second.text, first.text);
    }

    /// A base64 image payload stand-in: long and high-entropy enough that the
    /// scanner WOULD flag it — exactly what tripped the keyring 2560-char
    /// limit before the image skips landed.
    fn fake_png_base64() -> String {
        "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".repeat(50)
    }

    #[test]
    fn image_base64_fields_are_never_vaulted() {
        let vault = SecretVault::in_memory_for_test();
        let blob = fake_png_base64();
        // Sanity: without the field skip, this payload reads as a secret.
        assert!(detect(&blob).has_secret());
        let mut value = serde_json::json!({
            "kind": "painting",
            "imageBase64": blob,
            "text": "manifest with AKIAIOSFODNN7EXAMPLE inside",
        });
        let vaulted = commit_json_value(&mut value, &vault).unwrap();
        // The image payload is untouched; the manifest secret is still vaulted.
        assert_eq!(value["imageBase64"].as_str().unwrap(), blob);
        assert!(!value["text"]
            .as_str()
            .unwrap()
            .contains("AKIAIOSFODNN7EXAMPLE"));
        assert_eq!(vaulted.len(), 1);
    }

    #[test]
    fn data_image_urls_are_never_vaulted_or_redacted() {
        let vault = SecretVault::in_memory_for_test();
        let url = format!("data:image/png;base64,{}", fake_png_base64());
        let mut value = serde_json::json!({
            "role": "user",
            "content": [
                { "type": "text", "text": "look at this" },
                { "type": "image_url", "image_url": { "url": url } },
            ],
        });
        commit_json_value(&mut value, &vault).unwrap();
        assert_eq!(
            value["content"][1]["image_url"]["url"].as_str().unwrap(),
            url
        );
        // The fail-closed re-check must not flag the payload the committer kept.
        assert!(!detect_json_value(&value));
        let mut redacted = value.clone();
        redact_detected_json_value(&mut redacted);
        assert_eq!(redacted, value);
    }

    #[test]
    fn detect_json_still_flags_secrets_next_to_image_payloads() {
        let value = serde_json::json!({
            "imageBase64": fake_png_base64(),
            "note": "key AKIAIOSFODNN7EXAMPLE",
        });
        assert!(detect_json_value(&value));
    }

    #[test]
    fn claude_oauth_secret_redaction_and_vaulting_pass_verifies_removal() {
        let access_token = "sk-ant-oat-test-access-token-secret-12345678";
        let refresh_token = "sk-ant-oat-test-refresh-token-secret-87654321";
        let code = "auth_code_secret_abc12345678901234567890";
        let verifier = "verifier_secret_xyz789012345678901234567890";
        let callback_url = format!("http://localhost:53692/callback?code={code}&state=state123");
        let header = format!("x-api-key: {access_token}");
        let code_assignment = format!("authorization_code = {code}");
        let verifier_assignment = format!("code_verifier = {verifier}");
        let error_body = format!(r#"{{"error":"invalid_grant","access_token":"{access_token}","refresh_token":"{refresh_token}"}}"#);

        let inputs = vec![
            access_token.to_string(),
            refresh_token.to_string(),
            callback_url,
            header,
            code_assignment,
            verifier_assignment,
            error_body,
        ];

        let vault = SecretVault::in_memory_for_test();
        for input in &inputs {
            assert!(detect(input).has_secret(), "Expected detection for: {input}");
            let outcome = commit(input, &vault).unwrap();
            assert!(outcome.had_secrets);
            assert!(!outcome.text.contains(access_token));
            assert!(!outcome.text.contains(refresh_token));
            assert!(!outcome.text.contains(code));
            assert!(!outcome.text.contains(verifier));
            assert!(outcome.text.contains("{{secret:ref-"));
        }
    }
}
