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
//!   `AIza[0-9A-Za-z_-]{35}`, JWT `eyJ...\....\....`, PEM private-key blocks, and
//!   an entropy token `[A-Za-z0-9+/=_-]{32,}` with Shannon entropy >= 4.5.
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
        "imageBase64" | "image_base64" | "pngBase64" | "png_base64" | "frameBase64" | "thumbnailBase64"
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
            for (key, child) in obj.iter_mut() {
                if is_image_payload_key(key) && child.is_string() {
                    continue;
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
            } else {
                detect_json_value(child)
            }
        }),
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
            for (key, child) in obj.iter_mut() {
                if is_image_payload_key(key) && child.is_string() {
                    continue;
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
        assert!(!value["text"].as_str().unwrap().contains("AKIAIOSFODNN7EXAMPLE"));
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
        assert_eq!(value["content"][1]["image_url"]["url"].as_str().unwrap(), url);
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
}
