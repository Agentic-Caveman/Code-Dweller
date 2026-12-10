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
//!
//! ## issue10 — context-aware classification (three stages, not a flat list)
//!
//! Detection classifies every candidate span instead of vaulting on a single
//! signal:
//!
//!   1. **High-confidence credential shapes** — provider-specific prefixes
//!      (AWS, Stripe, Anthropic, GitHub, Slack, Google), JWTs, PEM private-key
//!      blocks, authority-aware URL userinfo passwords, and explicit keyword
//!      assignments (`api_key = …`). These vault on their own shape; no
//!      surrounding context is required.
//!   2. **Public structured data** — content digests that are published by
//!      design (SRI `sha512-…`, Go go.sum `h1:…`, poetry.lock-style
//!      `sha256:…`), ordinary workspace paths, and diagnostic exit/error
//!      codes. Never vaulted, whatever their entropy.
//!   3. **Ambiguous entropy** — a long opaque run with no provider shape and
//!      no structured exemption is vaulted only when its line carries
//!      credential vocabulary (a credential word, or an assignment key the
//!      run itself swallowed, as in `token=<opaque>`). Entropy alone is no
//!      longer sufficient: random-looking IDs, blobs, and digests stay
//!      readable instead of being vaulted into Tier-3 prompts.
//!
//! The filtering principles follow the established local practice in
//! `.gitleaksignore` (suppress by reviewed evidence, never blanket) and the
//! documented behavior of the established scanners, adopted as principles
//! rather than copied rules or dependencies: gitleaks gates generic rules on
//! keyword adjacency (stage 3); TruffleHog separates candidate detection from
//! verification and reports unverified candidates as such — that separation is
//! adopted here as corroborate-before-vault, while the verification calls
//! themselves are not, because this sanitizer is offline and performs no
//! remote checks; and detect-secrets filters known non-secret structures
//! (integrity hashes, hex digests, paths, placeholders) before its entropy
//! scoring ever runs (stage 2).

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
    let mut diagnostics = Vec::new();
    scan_keyword_assignment(text, &mut raw, &mut diagnostics);
    // Diagnostic context exempts only the exact recognized value from the
    // generic entropy heuristic. Provider-specific detectors remain independent.
    let mut entropy = Vec::new();
    scan_entropy(bytes, &mut entropy);
    raw.extend(entropy.into_iter().filter(|m| {
        let index = diagnostics.partition_point(|&(start, _)| start <= m.start);
        index == 0 || m.end > diagnostics[index - 1].1
    }));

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

/// Named gRPC status codes are public diagnostics only when explicitly
/// labelled as an error/status code. Bare `code` and credential-specific
/// assignments remain protected, even when their value is a status word.
fn has_diagnostic_label(prefix: &str) -> bool {
    prefix.trim_end().rsplit(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-').next().is_some_and(|word| {
            word.eq_ignore_ascii_case("error") || word.eq_ignore_ascii_case("status")
        })
}

fn is_named_status_diagnostic_code(prefix: &str, key: &str, value: &str) -> bool {
    if !key.eq_ignore_ascii_case("code") || !has_diagnostic_label(prefix) {
        return false;
    }
    let value = value.trim().trim_end_matches([')', ']', '.', ',']);
    matches!(
            value,
            "OK" | "CANCELLED" | "UNKNOWN" | "INVALID_ARGUMENT"
                | "DEADLINE_EXCEEDED" | "NOT_FOUND" | "ALREADY_EXISTS"
                | "PERMISSION_DENIED" | "RESOURCE_EXHAUSTED" | "FAILED_PRECONDITION"
                | "ABORTED" | "OUT_OF_RANGE" | "UNIMPLEMENTED" | "INTERNAL"
                | "UNAVAILABLE" | "DATA_LOSS" | "UNAUTHENTICATED"
        ) || is_namespaced_diagnostic_code(value)
}

/// Public diagnostic identifiers such as Wsl/Service/CreateInstance/MountDisk/
/// HCS/ERROR_SHARING_VIOLATION have a readable namespace and a symbolic error
/// leaf. Classify the structure, not individual error names. Do not treat an
/// arbitrary slash-delimited opaque token as a diagnostic, or exempt it under
/// a bare OAuth `code` or credential-specific key.
fn is_namespaced_diagnostic_code(value: &str) -> bool {
    let Some((namespace, symbol)) = value.rsplit_once('/') else {
        return false;
    };
    let mut components = namespace.split('/');
    let Some(first) = components.next() else { return false; };
    // Require a known diagnostic family and at least one service component.
    // Other families must establish their own public namespace, not merely
    // contain a slash or an ERROR_ suffix.
    if !matches!(first, "Wsl" | "WSL" | "HCS" | "Hcn" | "HCN") {
        return false;
    }
    let mut count = 0;
    for component in components {
        if component.is_empty() || component.len() > 32
            || !component.as_bytes()[0].is_ascii_uppercase()
            || !component.bytes().all(|b| b.is_ascii_alphabetic())
            || (component.len() >= 16 && shannon_entropy(component.as_bytes()) >= ENTROPY_THRESHOLD)
        {
            return false;
        }
        count += 1;
    }
    if count == 0 {
        return false;
    }
    if let Some(hex) = symbol.strip_prefix("0x").or_else(|| symbol.strip_prefix("0X")) {
        return !hex.is_empty() && hex.len() <= 8 && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    let body = ["ERROR_", "STATUS_", "E_"]
        .iter().find_map(|prefix| symbol.strip_prefix(*prefix))
        .or_else(|| {
            let (family, suffix) = symbol.split_once("_E_")?;
            (!family.is_empty() && family.len() <= 12 && family.bytes().all(|b| b.is_ascii_uppercase())).then_some(suffix)
        });
    body.is_some_and(|body| !body.is_empty() && body.len() <= 128 && body.split('_').all(|word| {
        !word.is_empty() && word.len() <= 24 && word.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    }))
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
fn is_diagnostic_assignment(prefix: &str, key: &str, value: &str) -> bool {
    is_diagnostic_code(key, value)
        || is_named_status_diagnostic_code(prefix, key, value)
        || is_flint_error_diagnostic_code(prefix, key, value)
}

fn is_secret_assignment(prefix: &str, key: &str, value: &str) -> bool {
    is_secret_assignment_key(key)
        && is_vaultable_assignment_value(value)
        && !is_diagnostic_assignment(prefix, key, value)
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
    // Redaction/masking markers such as password = ** or api_key: ****
    // contain no credential value. Never turn them into Tier-3 prompts.
    // Only applies to this heuristic assignment detector, not real key
    // patterns, URL credentials, private keys or the entropy detector.
    if v.chars().all(|c| !c.is_alphanumeric() && !c.is_whitespace()) {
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
fn scan_keyword_assignment(text: &str, out: &mut Vec<SecretMatch>, diagnostics: &mut Vec<(usize, usize)>) {
    let mut line_start = 0usize;
    for raw_line in text.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\n', '\r']);
        scan_keyword_assignment_line(line, line_start, out, diagnostics);
        line_start += raw_line.len();
    }
}

fn scan_keyword_assignment_line(line: &str, line_start: usize, out: &mut Vec<SecretMatch>, diagnostics: &mut Vec<(usize, usize)>) {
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
        // A JSON-escaped newline is a logical token boundary. Without this,
        // `\\napi_key=hunter2` is parsed as the unknown key `napi_key`, so
        // skipping a numeric exit code would miss the next real credential.
        if bytes.get(k.wrapping_sub(1)) == Some(&b'\\')
            && line[k..token_end].starts_with('n')
            && is_secret_assignment_key(&line[k + 1..token_end])
        {
            k += 1;
        }
        let assignment_key = &line[k..token_end];
        if !is_secret_assignment_key(assignment_key) {
            i += 1;
            continue;
        }
        // Tool results frequently embed JSON-escaped line breaks inside a
        // single log line: `exit code: 101)\nerror: ...`. A numeric exit code
        // is diagnostic, but treating the whole escaped tail as its value
        // makes `is_diagnostic_code` misclassify it as a credential. Advance
        // only past the diagnostic line break, then keep scanning the tail:
        // a real `api_key=...` immediately after `\n` must still be detected.
        if assignment_key.eq_ignore_ascii_case("code") {
            let value_start = (i + 1..bytes.len())
                .find(|&offset| !matches!(bytes[offset], b' ' | b'\t'));
            if let Some(start) = value_start {
                if let Some(escaped_break) = line[start..].find("\\n") {
                    let prefix = &line[start..start + escaped_break];
                    let prefix = prefix.strip_suffix("\\r").unwrap_or(prefix);
                    if is_diagnostic_assignment(&line[..k], assignment_key, prefix) {
                        if is_namespaced_diagnostic_code(prefix.trim().trim_end_matches([')', ']', '.', ','])) {
                            diagnostics.push((line_start + start, line_start + start + prefix.len()));
                        }
                        i = start + escaped_break + 2;
                        continue;
                    }
                }
            }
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
        let value = &line[value_start..value_end];
        if is_diagnostic_assignment(&line[..k], assignment_key, value) {
            if is_namespaced_diagnostic_code(value.trim().trim_end_matches([')', ']', '.', ','])) {
                diagnostics.push((line_start + value_start, line_start + value_end));
            }
        } else if value_end > value_start && is_secret_assignment(&line[..k], assignment_key, value) {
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

/// An ordinary absolute or relative workspace path can falsely look random
/// when its slash-separated names are concatenated. The entropy alphabet
/// includes '/' for Base64, so paths such as
/// `the_cave/convergence_resume/STATUS_REPORT_2026-10-10` become one supposed
/// secret even though no component is opaque. Require at least two readable
/// directories and reject individually high-entropy segments. Recognizable
/// credential formats still run through their separate detectors. Under the
/// issue10 pipeline, rejecting the exemption here no longer flags the run by
/// itself — it routes the run to the stage-3 credential-context gate, which
/// decides on the surrounding line.
fn is_structured_workspace_path(run: &[u8]) -> bool {
    let components: Vec<&[u8]> = run.split(|c| *c == b'/').filter(|s| !s.is_empty()).collect();
    if components.len() < 3 {
        return false;
    }
    // An opaque, long path component may itself be a secret. Never excuse it
    // just because it appears under ordinary-looking directory names.
    if components.iter().any(|part| {
        part.len() >= ENTROPY_MIN_LEN && shannon_entropy(part) >= ENTROPY_THRESHOLD
    }) {
        return false;
    }
    components[..components.len() - 1]
        .iter()
        .filter(|part| {
            part.len() >= 3
                && part.len() <= 48
                && part.iter().filter(|byte| byte.is_ascii_lowercase()).count() >= 3
                && part.iter().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
                })
        })
        .take(2)
        .count() == 2
}

/// Entropy: maximal `[A-Za-z0-9+/=_-]{32,}` runs whose Shannon entropy >= 4.5.
///
/// issue10 classification: a qualifying run is vaulted only when it is not
/// public structured data (stage 2) AND its line carries credential context
/// (stage 3). Entropy alone is explicitly insufficient.
fn scan_entropy(bytes: &[u8], out: &mut Vec<SecretMatch>) {
    let mut i = 0usize;
    while i < bytes.len() {
        if is_entropy_char(bytes[i]) {
            let start = i;
            while i < bytes.len() && is_entropy_char(bytes[i]) {
                i += 1;
            }
            let run = &bytes[start..i];
            if i - start >= ENTROPY_MIN_LEN
                && shannon_entropy(run) >= ENTROPY_THRESHOLD
                && !is_public_structured_data(bytes, start, run)
                && entropy_has_credential_context(bytes, start, i)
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

/// Stage 2 — public structured data that must never be vaulted regardless of
/// entropy: published content digests and ordinary workspace paths.
fn is_public_structured_data(bytes: &[u8], run_start: usize, run: &[u8]) -> bool {
    is_integrity_hash(run)
        || is_colon_prefixed_digest(bytes, run_start, run)
        || is_structured_workspace_path(run)
}

/// Subresource-Integrity / package-lockfile integrity digests
/// (`sha256-<base64>`, `sha512-<base64>`, …). These are *public* content
/// digests, not secrets: reading a single `bun.lock` / `package-lock.json`
/// through a tool result would otherwise vault hundreds of them (the confirmed
/// F3 flood — see CodeDweller_SecurityFindings_F3_VaultAuthority.md).
///
/// The prefix alone is not enough: the body must decode to the algorithm's
/// digest size in the standard base64 alphabet, so `sha512-` followed by an
/// arbitrary opaque secret is NOT exempted — it falls through to the stage-3
/// context gate like any other candidate. The run begins at the prefix (its
/// first character is an entropy character), so a word character immediately
/// before it would have extended the run; matching at offset 0 is therefore
/// already token-boundary safe. Provider detectors never exempt on prefixes
/// and are unaffected: a provider-shaped token inside an exempted run is
/// still matched by its own detector.
fn is_integrity_hash(run: &[u8]) -> bool {
    const ALGOS: &[(&[u8], usize)] = &[
        (b"sha1-", 20),
        (b"sha256-", 32),
        (b"sha384-", 48),
        (b"sha512-", 64),
    ];
    ALGOS.iter().any(|(prefix, decoded)| {
        run.len() > prefix.len()
            && run[..prefix.len()].eq_ignore_ascii_case(prefix)
            && is_base64_digest_body(&run[prefix.len()..], *decoded)
    })
}

/// Colon-form digest bodies. `:` is not an entropy character, so the body of
/// `algo:<digest>` starts a fresh run and the algorithm prefix sits
/// immediately *before* it — invisible to `is_integrity_hash`, which only
/// sees the run itself. Covers Go `go.sum` module checksums (`h1:…`, base64
/// of a 32-byte SHA-256) and poetry.lock-style `sha256:…` hex hashes: the
/// same published-digest class as the SRI forms.
///
/// Strictness mirrors `is_integrity_hash`: the byte before the prefix must
/// not be a word character (`noth1:` is not a go.sum digest) and the body
/// must decode to the algorithm's digest size in the expected alphabet, so a
/// malformed digest never exempts a real candidate.
fn is_colon_prefixed_digest(bytes: &[u8], run_start: usize, run: &[u8]) -> bool {
    // (prefix, decoded byte length, body is base64 rather than hex)
    const ALGOS: &[(&[u8], usize, bool)] = &[
        (b"h1:", 32, true),
        (b"sha1:", 20, false),
        (b"sha256:", 32, false),
        (b"sha384:", 48, false),
        (b"sha512:", 64, false),
    ];
    ALGOS.iter().any(|(prefix, decoded, base64)| {
        if run_start < prefix.len()
            || !bytes[run_start - prefix.len()..run_start].eq_ignore_ascii_case(prefix)
            || (run_start > prefix.len() && is_word_byte(bytes[run_start - prefix.len() - 1]))
        {
            return false;
        }
        if *base64 {
            is_base64_digest_body(run, *decoded)
        } else {
            is_hex_digest_body(run, *decoded)
        }
    })
}

/// True when `body` is a standard-base64 encoding of exactly `decoded` bytes:
/// alphabet `[A-Za-z0-9+/]` (never the URL-safe `-`/`_`), with 0–2 trailing
/// `=` padding, and a bit length that decodes to `decoded * 8` (the raw,
/// unpadded form may leave up to five unused bits in the final symbol).
fn is_base64_digest_body(body: &[u8], decoded: usize) -> bool {
    let pad = body.iter().rev().take_while(|&&b| b == b'=').count();
    if pad > 2 {
        return false;
    }
    let data = &body[..body.len() - pad];
    if data.is_empty()
        || data
            .iter()
            .any(|&b| !(b.is_ascii_alphanumeric() || b == b'+' || b == b'/'))
    {
        return false;
    }
    let bits = data.len() * 6 - pad * 2;
    let target = decoded * 8;
    bits >= target && bits < target + 6
}

/// True when `body` is exactly `decoded` bytes of hex.
fn is_hex_digest_body(body: &[u8], decoded: usize) -> bool {
    body.len() == decoded * 2 && body.iter().all(|&b| b.is_ascii_hexdigit())
}

/// Stage 3 — credential vocabulary that turns an otherwise ambiguous
/// high-entropy run into a vaultable candidate. Deliberately wider than
/// `KEYWORD_ASSIGNMENT_KEYS`: the assignment detector needs an exact
/// `key=value` shape, while context also covers headers and prose such as
/// `Authorization: Bearer <opaque>`. Matching is case-insensitive with
/// non-alphanumeric boundaries, so `monkey`/`keyboard` never match `key`
/// while `API_TOKEN` and `x-api-key` do.
const ENTROPY_CONTEXT_KEYWORDS: &[&str] = &[
    "token", "tokens", "secret", "secrets", "password", "passwords", "passwd",
    "passphrase", "credential", "credentials", "api_key", "api-key", "apikey",
    "api_secret", "apisecret", "access_token", "accesstoken", "access_key",
    "access-key", "refresh_token", "refreshtoken", "client_secret",
    "clientsecret", "private_key", "private-key", "privatekey", "privkey",
    "signing_key", "signingkey", "secret_key", "secretkey", "auth_key",
    "auth-key", "authkey", "auth_token", "authtoken", "shared_secret",
    "sharedsecret", "session_token", "sessiontoken", "authorization",
    "bearer", "oauth", "jwt", "auth", "key", "keys",
];

/// True when `haystack` contains `keyword` as a whole word: case-insensitive,
/// with non-alphanumeric characters (or the string edges) on both sides.
fn contains_context_keyword(haystack: &[u8], keyword: &[u8]) -> bool {
    if haystack.len() < keyword.len() {
        return false;
    }
    for i in 0..=haystack.len() - keyword.len() {
        if haystack[i..i + keyword.len()].eq_ignore_ascii_case(keyword)
            && (i == 0 || !haystack[i - 1].is_ascii_alphanumeric())
            && (i + keyword.len() == haystack.len()
                || !haystack[i + keyword.len()].is_ascii_alphanumeric())
        {
            return true;
        }
    }
    false
}

/// How many bytes on each side of a run may carry the credential vocabulary
/// that promotes it. Bounded on purpose: a whole-line scan is quadratic on
/// long single-line payloads (minified JSON) and lets an unrelated distant
/// word such as `tokens` flag every opaque run on the line. 64 bytes covers
/// `Authorization: Bearer `, `export API_TOKEN=`, and short prose, while
/// keeping the decision local to the candidate.
const ENTROPY_CONTEXT_WINDOW: usize = 64;

/// How many leading bytes of a run may hold an assignment key the run
/// swallowed (`token=<opaque>` — `=` is an entropy character). Every keyword
/// is shorter than this, and a key further into the run is not a leading
/// assignment.
const ENTROPY_RUN_KEY_WINDOW: usize = 24;

/// The entropy alphabet includes `=`, so `token=<opaque>` is one run and the
/// assignment key sits at its head. A credential key directly followed by
/// `=`/`:` within the run's leading window counts as context.
fn run_has_leading_assignment_key(key_zone: &[u8], keyword: &[u8]) -> bool {
    if key_zone.len() <= keyword.len() {
        return false;
    }
    for i in 0..=key_zone.len() - keyword.len() - 1 {
        let followed_by_operator =
            key_zone[i + keyword.len()] == b'=' || key_zone[i + keyword.len()] == b':';
        if followed_by_operator
            && key_zone[i..i + keyword.len()].eq_ignore_ascii_case(keyword)
            && (i == 0 || !key_zone[i - 1].is_ascii_alphanumeric())
        {
            return true;
        }
    }
    false
}

/// Stage 3 gate: the candidate's immediate surroundings must carry credential
/// vocabulary — beside the run (`Authorization: Bearer <opaque>`) or as an
/// assignment key the run swallowed (`token=<opaque>`). The window is bounded
/// and never crosses a line break, so a distant unrelated word (`tokens` in a
/// long diagnostic) cannot decide a run it does not describe, and the check
/// stays O(window) per run with no line copy instead of O(line).
fn entropy_has_credential_context(bytes: &[u8], start: usize, end: usize) -> bool {
    let before = &bytes[start.saturating_sub(ENTROPY_CONTEXT_WINDOW)..start];
    let before = match before.iter().rposition(|&b| b == b'\n') {
        Some(pos) => &before[pos + 1..],
        None => before,
    };
    let after = &bytes[end..(end + ENTROPY_CONTEXT_WINDOW).min(bytes.len())];
    let after = match after.iter().position(|&b| b == b'\n') {
        Some(pos) => &after[..pos],
        None => after,
    };
    if ENTROPY_CONTEXT_KEYWORDS.iter().any(|kw| {
        contains_context_keyword(before, kw.as_bytes())
            || contains_context_keyword(after, kw.as_bytes())
    }) {
        return true;
    }
    let run = &bytes[start..end];
    let key_zone = &run[..run.len().min(ENTROPY_RUN_KEY_WINDOW)];
    ENTROPY_CONTEXT_KEYWORDS
        .iter()
        .any(|kw| run_has_leading_assignment_key(key_zone, kw.as_bytes()))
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
    commit_json_inner(value, vault, &mut vaulted, "")?;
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
    context: &str,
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
                commit_json_inner(item, vault, vaulted, "")?;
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
                    if is_secret_assignment(context, key, s) {
                        let handle = vault.vault(s, "keyword-assignment")?;
                        *s = handle.token.clone();
                        vaulted.push(handle);
                        continue;
                    }
                }
                commit_json_inner(child, vault, vaulted, json_diagnostic_context(key))?;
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
    detect_json_inner(value, "")
}

// Only the immediate, explicitly labelled error/status object supplies
// diagnostic context. A bare JSON `code` remains credential-sensitive.
fn json_diagnostic_context(key: &str) -> &str {
    if key.eq_ignore_ascii_case("error") || key.eq_ignore_ascii_case("status") {
        key
    } else {
        ""
    }
}

fn detect_json_inner(value: &Value, context: &str) -> bool {
    match value {
        Value::String(s) => !is_image_data_url(s) && detect(s).has_secret(),
        Value::Array(arr) => arr.iter().any(detect_json_value),
        Value::Object(obj) => obj.iter().any(|(key, child)| {
            if is_image_payload_key(key) && child.is_string() {
                false
            } else if let Value::String(s) = child {
                // Mirror the commit path's object-key rule so the fail-closed
                // re-check flags exactly what the committer would vault.
                is_secret_assignment(context, key, s) || detect_json_inner(child, "")
            } else {
                detect_json_inner(child, json_diagnostic_context(key))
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
    redact_detected_json_inner(value, "");
}

fn redact_detected_json_inner(value: &mut Value, context: &str) {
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
                    if is_secret_assignment(context, key, s) {
                        *s = "[REDACTED SECRET]".to_string();
                        continue;
                    }
                }
                redact_detected_json_inner(child, json_diagnostic_context(key));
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
    fn punctuation_only_redaction_markers_are_not_credentials() {
        for line in ["**", "password = **", "api_key: ****", "secret = \"***\"",
            "token: ********", "password = ••••"] {
            assert!(detect(line).matches.is_empty(), "false positive: {line}");
        }
        assert!(kinds("password = hunter2").contains(&"keyword-assignment"));
        assert!(kinds("api_key: sk_test_value").contains(&"keyword-assignment"));
    }

    #[test]
    fn ordinary_forward_slash_workspace_paths_are_not_credentials() {
        // Reproduces the convergence peer handoff from the live plaintext
        // warning: the entropy alphabet includes '/' and '_', so it used to
        // swallow an entire directory path as one supposed secret.
        let file = "E:/flint_standalone/the_cave/convergence_resume/CD_C54_AB_RECEIPT_ADDENDUM.md";
        let message = format!("Verified receipt. Copy: {file}. Updated the report.");
        let result = detect(&message);
        assert!(result.matches.is_empty(), "ordinary file path flagged: {:?}", result.matches);
        let vault = SecretVault::in_memory_for_test();
        let committed = commit(&message, &vault).unwrap();
        assert_eq!(committed.text, message, "normal project path must remain usable by agents");
        assert!(!committed.had_secrets);
    }

    #[test]
    fn relative_convergence_report_paths_remain_usable() {
        let path = "the_cave/convergence_resume/STATUS_REPORT_2026-10-10.md";
        let message = format!("Created [{path}]({path})");
        let vault = SecretVault::in_memory_for_test();
        let outcome = commit(&message, &vault).unwrap();
        assert_eq!(outcome.text, message, "created report link was vaulted");
        assert!(!outcome.had_secrets);

        let secret = "Zk9pX2hQ3rT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2pQ";
        let suspicious = format!("the_cave/convergence_resume/{secret}.md");
        // issue10: an opaque path component is ambiguous — entropy alone no
        // longer vaults it. A bare path mention stays usable...
        assert!(
            !kinds(&suspicious).contains(&"high-entropy"),
            "context-free opaque path component flagged: {suspicious}"
        );
        // ...while the same path beside credential vocabulary still vaults.
        let with_context = format!("token file: the_cave/convergence_resume/{secret}.md");
        assert!(
            kinds(&with_context).contains(&"high-entropy"),
            "credential-context path token missed: {with_context}"
        );
    }

    #[test]
    fn slash_separated_credentials_still_trigger_the_secret_detectors() {
        // A real random token with slashes is not a directory path.
        let opaque = "/Zk9pX2hQ3r/T8vYbN2cM5d/W7eK1aL4sJ6gH0fU9iO2pQ";
        assert!(kinds(&format!("token={opaque}")).contains(&"high-entropy"));

        // A named credential inside a legitimate directory must still be
        // vaulted, not exempted alongside its enclosing path.
        let git_token = format!("ghp_{}", "a".repeat(36));
        let message = format!("path=/flint_standalone/the_cave/convergence_resume/{git_token}.txt");
        assert!(kinds(&message).contains(&"github-token"));

        // issue10: an opaque segment under ordinary directories is ambiguous —
        // entropy alone no longer vaults it; credential context on the same
        // line decides (asserted below).
        let opaque_file = "Zk9pX2hQ3rT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2pQ";
        let nested = format!("path=/flint_standalone/the_cave/convergence_resume/{opaque_file}.txt");
        assert!(
            !kinds(&nested).contains(&"high-entropy"),
            "context-free opaque path segment flagged: {nested}"
        );
        // The identical run beside credential vocabulary still vaults.
        let nested_keyed = format!(
            "the token is at path=/flint_standalone/the_cave/convergence_resume/{opaque_file}.txt"
        );
        assert!(
            kinds(&nested_keyed).contains(&"high-entropy"),
            "credential context must still vault an opaque path segment"
        );
    }

    #[test]
    fn skips_lockfile_integrity_hashes() {
        // A `bun.lock` / `package-lock.json` integrity line: public content
        // digest, not a secret. Must not trip the entropy prong (F3 flood).
        let line =
            "\"integrity\": \"sha512-Zk9pX2hQ3rT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2pQZk9pX2hQ3rT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2pQ==\"";
        assert!(
            !kinds(line).contains(&"high-entropy"),
            "SRI/integrity digest must not be vaulted"
        );
        // sha1- variant likewise (28 base64 chars = 20 decoded bytes).
        let sha1 = "resolved sha1-Zk9pX2hQ3rT8vYbN2cM5dW7eK1a=";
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
            r#"didn't exit successfully: `target\\debug\\code-dweller.exe` (exit code: 101)\nerror: script \"tauri\" exited with code 101\n"#,
            r#"stderrTail: process failed (exit code: 101)\r\nerror: build failed"#,
        ] {
            let out = commit(line, &vault).unwrap();
            assert_eq!(out.text, line, "diagnostic redacted: {line}");
            assert!(!out.had_secrets);
        }
        // Escaped newlines are still boundaries between independent values;
        // ignoring an exit code must not suppress an adjacent real secret.
        assert!(kinds(r#"exit code: 101)\napi_key=hunter2"#).contains(&"keyword-assignment"));
    }

    #[test]
    fn named_grpc_error_codes_survive_without_exempting_credentials() {
        let vault = SecretVault::in_memory_for_test();
        for line in [
            "UNAVAILABLE: Error code: UNAVAILABLE; Error: McpServerError: MCP SSE probe returned 501 from example.invalid",
            "status code: INTERNAL",
            "Error code: UNKNOWN",
            "error code: \"UNAVAILABLE\"",
            "(error code: UNAVAILABLE)",
            r"Error code: UNAVAILABLE\nError: MCP probe failed",
        ] {
            assert!(!detect(line).has_secret(), "false positive: {line}");
            assert_eq!(redact_detected(line), line);
            assert_eq!(commit(line, &vault).unwrap().text, line);
            let mut structured = serde_json::json!({"message": line});
            assert!(!detect_json_value(&structured));
            redact_detected_json_value(&mut structured);
            assert_eq!(structured["message"], line);
        }
        for secret in [
            "code: UNAVAILABLE", "authorization_code: UNAVAILABLE", "password: INTERNAL",
            "error code: realOpaqueAuthCode123", "status code: UNAVAILABLE123",
        ] {
            assert!(detect(secret).has_secret(), "credential escaped: {secret}");
        }
        assert!(detect_json_value(&serde_json::json!({"code":"UNAVAILABLE"})));
        for line in [
            "Error code: UNAVAILABLE; password=hunter2",
            r"Error code: UNAVAILABLE\napi_key=hunter2",
            r"Error code: UNAVAILABLE\r\napi_key=hunter2",
        ] {
            let matches = detect(line).matches;
            assert_eq!(matches.len(), 1, "wrong detection count: {line}");
            assert_eq!(&line[matches[0].start..matches[0].end], "hunter2");
        }
    }

    #[test]
    fn namespaced_diagnostics_survive_all_sanitizer_paths_without_hiding_credentials() {
        let vault = SecretVault::in_memory_for_test();
        let wsl = "Wsl/Service/CreateInstance/MountDisk/HCS/ERROR_SHARING_VIOLATION";
        for code in [wsl, "Wsl/Service/RegisterDistro/ERROR_FILE_NOT_FOUND", "Wsl/Service/CreateInstance/HCS/HCS_E_SERVICE_NOT_AVAILABLE", "Wsl/Service/WSL_E_VM_MODE_INVALID", "Wsl/InstallDistro/Service/RegisterDistro/0x80070005"] {
            for line in [format!("Error code: {code}"), format!("Status code: \"{code}\""), format!("Error code: {code}\\r\\nThe operation failed")] {
                assert!(!detect(&line).has_secret(), "false positive: {line}");
                assert_eq!(redact_detected(&line), line);
                let out = commit(&line, &vault).unwrap();
                assert!(!out.had_secrets);
                assert_eq!(out.text, line);
            }
            let original = serde_json::json!({"error": {"code": code}, "message": format!("Error code: {code}")});
            assert!(!detect_json_value(&original));
            let mut vaulted = original.clone();
            assert!(commit_json_value(&mut vaulted, &vault).unwrap().is_empty());
            assert_eq!(vaulted, original);
            redact_detected_json_value(&mut vaulted);
            assert_eq!(vaulted, original);
        }
        for line in [format!("Error code: {wsl}; password=hunter2"), format!("Error code: {wsl}\\napi_key=hunter2")] {
            let matches = detect(&line).matches;
            assert_eq!(matches.len(), 1, "wrong detection count: {line}");
            assert_eq!(&line[matches[0].start..matches[0].end], "hunter2");
            let out = commit(&line, &vault).unwrap();
            assert!(out.text.contains(wsl));
            assert!(!out.text.contains("hunter2"));
        }
        for line in [format!("code: {wsl}"), format!("authorization_code: {wsl}"), format!("password: {wsl}"), "Error code: Wsl/Service/4wA0xRfQ7bTn2LmZ9pKd/ERROR_SHARING_VIOLATION".into(), "Error code: Wsl/Service/AKIAIOSFODNN7EXAMPLE/ERROR_SHARING_VIOLATION".into(), "Error code: arbitrary/opaque/ERROR_SHARING_VIOLATION".into()] {
            assert!(detect(&line).has_secret(), "credential escaped: {line}");
        }
        for original in [serde_json::json!({"code": wsl}), serde_json::json!({"error": {"code": "realOpaqueAuthCode123"}}), serde_json::json!({"error": {"authorization_code": wsl}})] {
            assert!(detect_json_value(&original));
            let mut vaulted = original.clone();
            assert!(!commit_json_value(&mut vaulted, &vault).unwrap().is_empty());
            assert_ne!(vaulted, original);
            let mut redacted = original.clone();
            redact_detected_json_value(&mut redacted);
            assert_ne!(redacted, original);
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
        // Sanity: the payload is entropy-qualifying material. issue10 moved
        // the bare-entropy decision behind the credential-context gate, so
        // the check carries context; the field skip below is what actually
        // protects the payload inside JSON.
        assert!(detect(&format!("token {blob}")).has_secret());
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
    fn go_sum_h1_checksums_are_preserved_exactly() {
        // issue10: go.sum module checksums are published content digests. A
        // `go mod` transcript must survive the sanitizer byte-for-byte — the
        // h1: body is base64 and tripped the entropy prong exactly like the
        // SRI flood before it.
        let go_sum = "\
github.com/aymanbagabas/go-udiff v1.0.0 h1:uEMXKnLJcaJuyF5xQ1l8Y7U5Dxr3/2p9XKz5yJmHbG0=
github.com/aymanbagabas/go-udiff v1.0.0/go.mod h1:KJnVvL2WnY3ZT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2=
golang.org/x/mod v0.17.0 h1:N0ZNAv3YkLmV7fLqYFJG9xR2T8vYbN2cM5dW7eK1aL4=
";
        assert!(
            detect(go_sum).matches.is_empty(),
            "go.sum digests flagged: {:?}",
            detect(go_sum).matches
        );
        let vault = SecretVault::in_memory_for_test();
        let outcome = commit(go_sum, &vault).unwrap();
        assert_eq!(
            outcome.text, go_sum,
            "go.sum content must be preserved byte-for-byte"
        );
        assert!(!outcome.had_secrets);
    }

    #[test]
    fn colon_form_and_hex_digests_are_not_vaulted() {
        // poetry.lock-style `sha256:<base64>`: the colon breaks the entropy
        // run, so the SRI prefix check alone never saw the digest body
        // (issue10).
        let poetry = "hash = \"sha256:KJnVvL2WnY3ZT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2=\"";
        assert!(
            !kinds(poetry).contains(&"high-entropy"),
            "poetry digest flagged: {poetry}"
        );
        // Cargo.lock checksums and git SHAs are pure hex — entropy <= 4.0 can
        // never trip the 4.5 prong; pinned here so an alphabet or threshold
        // change cannot silently start vaulting them.
        let cargo =
            "checksum = \"d73a4a8b0f1e2a3c4d5e6f708192a3b4c5d6e7f8a9b0c1d2e3f4a5b6c7d8e9f0\"";
        assert!(!detect(cargo).has_secret(), "cargo checksum flagged");
        let git = "Merge commit d73a4a8b0f1e2a3c4d5e6f708192a3b4c5d6e7f8 into main";
        assert!(!detect(git).has_secret(), "git SHA flagged");
    }

    #[test]
    fn well_formed_public_digests_are_exempt_even_beside_credential_wording() {
        // Stage 2 outranks stage 3: a body that validates as a published
        // digest (right alphabet, right decoded size) stays public even when
        // credential vocabulary sits directly beside it.
        let h1 = "token h1:Zk9pX2hQ3rT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2pQ=";
        assert!(
            !kinds(h1).contains(&"high-entropy"),
            "valid go.sum digest vaulted beside credential wording"
        );
        let sri = "token sha512-Zk9pX2hQ3rT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2pQZk9pX2hQ3rT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2pQ==";
        assert!(
            !kinds(sri).contains(&"high-entropy"),
            "valid SRI digest vaulted beside credential wording"
        );
        // Token boundary: `noth1:` is not a go.sum digest — the word character
        // before the prefix defeats the exemption, so the candidate vaults.
        let smuggler = "token noth1:Zk9pX2hQ3rT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2pQ=";
        assert!(
            kinds(smuggler).contains(&"high-entropy"),
            "prefix smuggled inside a word exempted a candidate"
        );
    }

    #[test]
    fn malformed_digest_prefixes_do_not_exempt_a_real_candidate() {
        // A digest prefix is only an exemption when the body decodes to the
        // algorithm's digest size in the expected alphabet. Anything else is
        // an ordinary candidate: with credential context it vaults.
        // Wrong decoded size: 32 chars is neither 43 nor 44.
        let short = "token h1:qZ7xK2mP9vB4nR6tW1yC3fH5jL8dG0sA";
        assert!(
            kinds(short).contains(&"high-entropy"),
            "wrong-length h1 body exempted a candidate"
        );
        // Wrong alphabet: `-` is URL-safe base64, not the standard alphabet
        // SRI and go.sum use; the length alone would fit.
        let urlsafe = "token h1:Zk9pX2hQ3rT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2p-";
        assert!(
            kinds(urlsafe).contains(&"high-entropy"),
            "URL-safe alphabet exempted a candidate"
        );
        // Wrong length on the dash form: a 63-char body is not a sha512
        // digest (86 or 88 chars).
        let short_sri = "token sha512-Zk9pX2hQ3rT8vYbN2cM5dW7eK1aL4sJ6gH0fU9iO2pQZk9pX2hQ3rT8vYbN2c==";
        assert!(
            kinds(short_sri).contains(&"high-entropy"),
            "wrong-length SRI body exempted a candidate"
        );
    }

    #[test]
    fn distant_credential_words_do_not_vault_context_free_runs() {
        // The context window is bounded: a credential word far to the left of
        // an opaque run must not turn that run into a secret (and the check
        // must not copy the whole line per run).
        let blob = "qZ7xK2mP9vB4nR6tW1yC3fH5jL8dG0sA";
        let line = format!("tokens noted {}; emitted {blob} then stopped", "x".repeat(80));
        assert!(
            !detect(&line).has_secret(),
            "distant keyword flagged a context-free run: {:?}",
            detect(&line).matches
        );
        // The identical run with the word inside the window still vaults.
        let near = format!("tokens noted {}; emitted {blob} then stopped", "x".repeat(40));
        assert!(
            detect(&near).has_secret(),
            "nearby keyword failed to promote the run"
        );
    }

    #[test]
    fn ambiguous_entropy_without_credential_context_is_not_vaulted() {
        // issue10: entropy alone is insufficient. A bare opaque blob — no
        // provider shape, no assignment, no credential vocabulary on the
        // line — stays readable. Deliberate trade: context-free randomness
        // (IDs, blobs, digests) is no longer vaulted; provider shapes,
        // assignments, and credential vocabulary still are.
        let blob = "qZ4x8Vb2mK7sW9pR3nJ6fH1dL5gT0cYeAuM2NvXk7Pq=";
        assert!(
            kinds(blob).is_empty(),
            "context-free blob flagged: {:?}",
            detect(blob).matches
        );
        let noted = format!("the build emitted {blob} before failing");
        assert!(
            !detect(&noted).has_secret(),
            "prose blob flagged: {:?}",
            detect(&noted).matches
        );
        let vault = SecretVault::in_memory_for_test();
        let outcome = commit(&noted, &vault).unwrap();
        assert_eq!(outcome.text, noted, "context-free blob was vaulted");
        assert!(!outcome.had_secrets);
    }

    #[test]
    fn credential_context_still_vaults_ambiguous_entropy() {
        // issue10 balance: with credential vocabulary on the line, the same
        // class of opaque run is vaulted — header, assignment, and prose
        // forms. `apiKey = "…"` vaults through the stage-1 assignment
        // detector (keyword-assignment kind); the rest through stage 3.
        let blob = "qZ4x8Vb2mK7sW9pR3nJ6fH1dL5gT0cYeAuM2NvXk7Pq=";
        let lines = [
            format!("Authorization: Bearer {blob}"),
            format!("token={blob}"),
            format!("apiKey = \"{blob}\""),
            format!("export API_TOKEN={blob}"),
            format!("the deploy used token {blob} for registry push"),
        ];
        for line in &lines {
            assert!(
                detect(line).has_secret(),
                "credential-context blob missed: {line}"
            );
            let vault = SecretVault::in_memory_for_test();
            let outcome = commit(line, &vault).unwrap();
            assert!(outcome.had_secrets, "not vaulted: {line}");
            assert!(!outcome.text.contains(blob), "raw blob survived: {line}");
        }
        // Kind spot-checks where the classification is unambiguous.
        assert!(kinds(&lines[0]).contains(&"high-entropy"));
        assert!(kinds(&lines[1]).contains(&"high-entropy"));
        assert!(kinds(&lines[3]).contains(&"high-entropy"));
        assert!(kinds(&lines[4]).contains(&"high-entropy"));
        assert!(kinds(&lines[2]).contains(&"keyword-assignment"));
    }

    #[test]
    fn json_ambiguous_blobs_follow_the_same_context_rule() {
        let vault = SecretVault::in_memory_for_test();
        let blob = "qZ4x8Vb2mK7sW9pR3nJ6fH1dL5gT0cYeAuM2NvXk7Pq=";
        // No credential key and no credential vocabulary: an opaque blob in a
        // note stays readable (entropy alone is insufficient, issue10).
        let mut value = serde_json::json!({ "note": format!("emitted {blob} mid-run") });
        let outcome = commit_json_value(&mut value, &vault).unwrap();
        // commit_json_value returns the Vec<VaultedHandle> it created.
        assert!(outcome.is_empty(), "context-free blob was vaulted");
        assert_eq!(
            value["note"].as_str().unwrap(),
            format!("emitted {blob} mid-run")
        );
        // The same blob under a credential key is vaulted whole — the
        // object-key rule is stage 1, independent of the stage-3 gate.
        let mut keyed = serde_json::json!({ "token": blob });
        let vaulted = commit_json_value(&mut keyed, &vault).unwrap();
        assert_eq!(vaulted.len(), 1);
        let stored = keyed["token"].as_str().unwrap();
        assert_ne!(stored, blob, "raw blob survived in JSON");
        assert!(!stored.contains(blob), "raw blob survived in JSON");
        assert!(stored.starts_with("{{secret:"));
        assert!(!detect_json_value(&keyed));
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
