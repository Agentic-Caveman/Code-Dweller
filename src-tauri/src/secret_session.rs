//! F3 tainted-session lifecycle and Tier-3 plaintext-grant state machine
//! (Phase 2).
//!
//! Two backend-owned concerns live here:
//!
//!   * **Taint** — per-session security state set when the user grants a Tier-3
//!     plaintext exposure. It is durable (survives saves, reloads, and restart),
//!     is the authority for whether the egress proxy runs in strict mode, and is
//!     cleared ONLY by `/new` (for the new session) or by a successful sanitized
//!     compact that proves the plaintext is absent — never by dismissing a UI
//!     banner.
//!
//!   * **Plaintext grants** — the explicit "send anyway / reveal" override. A
//!     grant is bound to an exact `(session, request, handle-set, destination)`
//!     and to backend-recorded confirmations: one confirmation for a local model,
//!     two (the second naming the provider) for a frontier/subscription
//!     destination. The override is NEVER an arbitrary caller-supplied boolean —
//!     the model gate consults only this recorded state. The grant authorizes
//!     rehydrating the approved handles into the outgoing model payload for that
//!     one request; the durable session file always keeps the vaulted handles.
//!
//! The actual `chatPlaintextSecretApproved` execution-event emission is done by
//! the command wrapper (it has `AppHandle`/paths); this module owns only state.

use crate::commands::{CommandError, CommandResult};
use crate::execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType};
use crate::paths::CodeDwellerPaths;
use crate::secret_egress::EgressShared;
use crate::secret_vault::SecretVault;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tauri::{AppHandle, State};

/// First confirmation shown for any plaintext grant (F3 Tier 3).
pub const FIRST_WARNING: &str =
    "The model will see this raw secret. Context tainted until /compact or a new session.";

/// Second confirmation shown only when the destination is a remote provider.
pub fn second_warning(provider: &str) -> String {
    format!(
        "This raw secret will be sent to {provider} over HTTPS and processed on that provider's \
         infrastructure. It will leave your machine."
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaintRecord {
    pub tainted: bool,
    pub since: String,
    pub reason: String,
}

/// Where an inference request is bound. `Local` requires one confirmation;
/// remote destinations require the provider-named second confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "provider", rename_all = "snake_case")]
pub enum Destination {
    Local,
    /// A remote provider, named. `Frontier` and `Subscription` used to be
    /// separate variants that already resolved to the same provider string in
    /// every consumer — `provider_name` matched them in one arm, and nothing
    /// branched on which was which.
    ///
    /// The distinction was never a security boundary. What the second
    /// confirmation names, and what the user actually approves, is the provider
    /// that will receive the plaintext; the transport it rides does not change
    /// where it lands. A grant is bound to `(session, request, destination)` and
    /// a single request has exactly one route, so no grant can be widened by
    /// this: there is no request whose destination was ambiguous between the
    /// two.
    #[serde(alias = "subscription")]
    Frontier(String),
}

impl Destination {
    pub fn is_remote(&self) -> bool {
        !matches!(self, Destination::Local)
    }
    pub fn provider_name(&self) -> Option<&str> {
        match self {
            Destination::Local => None,
            Destination::Frontier(name) => Some(name.as_str()),
        }
    }
    /// Parse the (kind, provider) pair the renderer/gate supplies.
    pub fn from_parts(kind: &str, provider: Option<String>) -> Option<Self> {
        match kind {
            "local" => Some(Destination::Local),
            // The renderer still sends both spellings; they name the same
            // egress and are accepted as one.
            "frontier" | "subscription" => Some(Destination::Frontier(
                provider.unwrap_or_default().to_ascii_lowercase(),
            )),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct PlaintextGrant {
    /// Number of detected secrets the user is approving (for the audit log only;
    /// the raw values are never stored here).
    secret_count: usize,
    destination: Destination,
    first_confirmed: bool,
    second_confirmed: bool,
}

/// Explicitly reviewed detector false positive, bound to one request, one
/// destination and the exact original message. Stores a digest, not raw text.
/// This is not Tier-3 permission and must NEVER rehydrate vaulted handles.
#[derive(Debug, Clone)]
struct NonsecretReview {
    destination: Destination,
    text_digest: String,
    text_len: usize,
}

fn text_digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

impl PlaintextGrant {
    fn requires_second(&self) -> bool {
        self.destination.is_remote()
    }
    fn authorized(&self) -> bool {
        self.first_confirmed && (!self.requires_second() || self.second_confirmed)
    }
}

#[derive(Default)]
struct Inner {
    taint: HashMap<String, TaintRecord>,
    taint_state_untrusted: bool,
    // Clean overrides stay process-local; durable recovery needs a complete trusted reconstruction.
    trusted_clean_sessions: HashSet<String>,
    grants: HashMap<(String, String), PlaintextGrant>,
    nonsecret_reviews: HashMap<(String, String), NonsecretReview>,
    active_session: Option<String>,
}

pub struct SecretSessionState {
    inner: Mutex<Inner>,
    path: Option<PathBuf>,
    egress: Arc<EgressShared>,
}

impl SecretSessionState {
    pub fn new(path: PathBuf, egress: Arc<EgressShared>) -> Self {
        let loaded = load_taint_state(&path);
        // Make distrust durable before anything can act on this state. If the
        // latch cannot be written we still fail closed for this process and say
        // so, because a marker that only lives in memory would silently vanish
        // on the next restart and reopen egress.
        if loaded.untrusted && !loaded.marker_present {
            if let Err(error) = persist_distrust_marker(&path) {
                eprintln!(
                    "[SecretSession] could not persist taint distrust marker for {}: {error}; \
                     taint stays untrusted in memory but the latch is NOT durable",
                    path.display()
                );
            }
        }
        egress.set_tainted(loaded.untrusted);
        Self {
            inner: Mutex::new(Inner {
                taint: loaded.taint,
                taint_state_untrusted: loaded.untrusted,
                trusted_clean_sessions: HashSet::new(),
                grants: HashMap::new(),
                nonsecret_reviews: HashMap::new(),
                active_session: None,
            }),
            path: Some(path),
            egress,
        }
    }

    #[cfg(test)]
    pub fn for_test(egress: Arc<EgressShared>) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            path: None,
            egress,
        }
    }

    // --- taint ------------------------------------------------------------

    pub fn is_tainted(&self, session_id: &str) -> bool {
        let inner = self.inner.lock().unwrap();
        (inner.taint_state_untrusted && !inner.trusted_clean_sessions.contains(session_id))
            || inner
                .taint
                .get(session_id)
                .map(|record| record.tainted)
                .unwrap_or(false)
    }

    pub fn mark_tainted(&self, session_id: &str, reason: &str) {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.trusted_clean_sessions.remove(session_id);
            inner.taint.insert(
                session_id.to_string(),
                TaintRecord {
                    tainted: true,
                    since: chrono::Utc::now().to_rfc3339(),
                    reason: reason.to_string(),
                },
            );
        }
        self.persist();
        self.sync_egress(session_id);
    }

    /// Clear taint for a session, but only when `proof_text` (the compact
    /// replacement context) contains no known vaulted secret values. A failed or
    /// unproven compact must not clear taint.
    pub fn clear_taint_if_proven(
        &self,
        session_id: &str,
        proof_text: &str,
        vault: &SecretVault,
    ) -> bool {
        // Clearing taint certifies the replacement context is clean of known
        // secrets. A blind scan (unverified > 0) cannot certify that, so it is a
        // failed proof and must not clear taint (F3-1: never treat "couldn't
        // check" as "clean").
        let scan = vault.scan_for_known_secrets(proof_text);
        if !scan.hits.is_empty() || scan.unverified > 0 {
            return false;
        }
        {
            let mut inner = self.inner.lock().unwrap();
            inner.taint.remove(session_id);
            if inner.taint_state_untrusted {
                inner.trusted_clean_sessions.insert(session_id.to_string());
            }
        }
        self.persist();
        self.sync_egress(session_id);
        true
    }

    /// `/new`: the new session starts untainted. (Existing session state is
    /// untouched; this only governs the freshly created id.)
    pub fn note_new_session(&self, session_id: &str) {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.taint.remove(session_id);
            if inner.taint_state_untrusted {
                inner.trusted_clean_sessions.insert(session_id.to_string());
            }
            inner.active_session = Some(session_id.to_string());
        }
        self.persist();
        self.sync_egress(session_id);
    }

    /// Session switch: the active session changes; restore the egress mode that
    /// matches the selected session's stored taint.
    pub fn note_active_session(&self, session_id: &str) {
        self.inner.lock().unwrap().active_session = Some(session_id.to_string());
        self.sync_egress(session_id);
    }

    fn sync_egress(&self, session_id: &str) {
        let is_active = self.inner.lock().unwrap().active_session.as_deref() == Some(session_id);
        if is_active {
            self.egress.set_tainted(self.is_tainted(session_id));
        }
    }

    // --- plaintext grants -------------------------------------------------

    fn request_grant(
        &self,
        session_id: &str,
        request_id: &str,
        secret_count: usize,
        destination: Destination,
    ) {
        let grant = PlaintextGrant {
            secret_count,
            destination,
            first_confirmed: false,
            second_confirmed: false,
        };
        let mut inner = self.inner.lock().unwrap();
        let key = (session_id.to_string(), request_id.to_string());
        inner.nonsecret_reviews.remove(&key);
        inner.grants.insert(key, grant);
    }

    /// The human reviewed every detected match and explicitly declared this
    /// exact message nonsecret. Do not mark taint or authorize blanket raw
    /// history rehydration. The backend independently checks the same detector
    /// and requires every match to fit on the reviewable modal (max five).
    fn confirm_nonsecret_review(
        &self,
        session_id: &str,
        request_id: &str,
        text: &str,
    ) -> Result<(), String> {
        let scan = crate::secret_sanitizer::detect(text);
        if scan.matches.is_empty() || scan.matches.len() > 5 {
            return Err("not a reviewable possible-secret detection".to_string());
        }
        let mut inner = self.inner.lock().unwrap();
        let key = (session_id.to_string(), request_id.to_string());
        let grant = inner.grants.get(&key)
            .ok_or_else(|| "no pending plaintext grant for this request".to_string())?;
        if grant.first_confirmed || grant.second_confirmed || scan.matches.len() != grant.secret_count {
            return Err("detector results changed or the grant was already approved".to_string());
        }
        let destination = grant.destination.clone();
        inner.grants.remove(&key);
        inner.nonsecret_reviews.insert(key, NonsecretReview {
            destination, text_digest: text_digest(text), text_len: text.len(),
        });
        Ok(())
    }

    /// One-shot exception for the last matching *user content* only. Existing
    /// vaulted handles, older transcript, system context and tool outputs keep
    /// their normal protection; route mismatch never grants an exception.
    pub fn take_nonsecret_review(
        &self,
        session_id: &str,
        request_id: &str,
        destination: &Destination,
    ) -> Result<Option<(String, usize)>, String> {
        let mut inner = self.inner.lock().unwrap();
        let key = (session_id.to_string(), request_id.to_string());
        let Some(review) = inner.nonsecret_reviews.get(&key) else {
            return Ok(None);
        };
        if review.destination != *destination {
            return Err("verified nonsecret destination changed; review the message again".into());
        }
        Ok(inner.nonsecret_reviews.remove(&key).map(|review| (review.text_digest, review.text_len)))
    }

    /// Apply a confirmation step. Returns `(authorized, requires_second,
    /// provider)`. A denial removes the grant so the content stays vaulted.
    fn confirm_grant(
        &self,
        session_id: &str,
        request_id: &str,
        step: u8,
        confirmed: bool,
    ) -> Result<(bool, bool, Option<String>), String> {
        let mut inner = self.inner.lock().unwrap();
        let key = (session_id.to_string(), request_id.to_string());
        let grant = inner
            .grants
            .get_mut(&key)
            .ok_or_else(|| "no pending plaintext grant for this request".to_string())?;
        if !confirmed {
            inner.grants.remove(&key);
            inner.nonsecret_reviews.remove(&key);
            return Ok((false, false, None));
        }
        match step {
            1 => grant.first_confirmed = true,
            2 => grant.second_confirmed = true,
            _ => return Err("invalid confirmation step".to_string()),
        }
        Ok((
            grant.authorized(),
            grant.requires_second(),
            grant.destination.provider_name().map(str::to_string),
        ))
    }

    /// True only when an authorized plaintext grant exactly matches this
    /// `(session, request, destination)`. The model gate keeps secrets raw only
    /// when this returns true; otherwise it commit-vaults them (Tier 1). The
    /// override is therefore never an arbitrary caller-supplied boolean — it is
    /// this recorded, confirmed state.
    pub fn is_plaintext_authorized(
        &self,
        session_id: &str,
        request_id: &str,
        destination: &Destination,
    ) -> bool {
        let inner = self.inner.lock().unwrap();
        inner
            .grants
            .get(&(session_id.to_string(), request_id.to_string()))
            .map(|grant| grant.authorized() && &grant.destination == destination)
            .unwrap_or(false)
    }

    fn persist(&self) {
        let Some(path) = self.path.as_ref() else {
            return;
        };
        let snapshot: HashMap<String, TaintRecord> = {
            let inner = self.inner.lock().unwrap();
            if inner.taint_state_untrusted {
                return;
            }
            inner.taint.clone()
        };
        if let Ok(body) = serde_json::to_vec_pretty(&snapshot) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, &body).is_ok() {
                let _ = fs::rename(&tmp, path);
            }
        }
    }
}

struct LoadedTaint {
    taint: HashMap<String, TaintRecord>,
    untrusted: bool,
    /// Whether the durable sidecar latch was already present on disk. Lets the
    /// caller avoid rewriting a marker it did not need to create.
    marker_present: bool,
}

/// Path of the durable distrust sidecar for a primary taint-state file.
fn distrust_marker_path(path: &PathBuf) -> PathBuf {
    path.with_extension("json.untrusted")
}

/// Record that the primary taint state was once unreadable or corrupt.
///
/// The latch is what makes distrust survive a restart. Without it, damaged bytes
/// that are later replaced with plausible-looking JSON make the next load report
/// "trusted" again, silently reopening egress even though historical taint
/// records may have been lost. Do not "simplify" this away.
fn persist_distrust_marker(path: &PathBuf) -> std::io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(distrust_marker_path(path))?
        .sync_all()
}

/// Load taint state, honouring the durable distrust latch first.
///
/// A present marker outranks whatever the primary file currently says. So does a
/// marker we cannot even inspect: absence cannot be proven, so we fail closed.
fn load_taint_state(path: &PathBuf) -> LoadedTaint {
    match fs::metadata(distrust_marker_path(path)) {
        Ok(_) => {
            return LoadedTaint {
                taint: HashMap::new(),
                untrusted: true,
                marker_present: true,
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            return LoadedTaint {
                taint: HashMap::new(),
                untrusted: true,
                marker_present: false,
            }
        }
    }
    match fs::read_to_string(path) {
        Ok(body) => match serde_json::from_str::<HashMap<String, TaintRecord>>(&body) {
            Ok(taint) => LoadedTaint {
                taint,
                untrusted: false,
                marker_present: false,
            },
            Err(_) => LoadedTaint {
                taint: HashMap::new(),
                untrusted: true,
                marker_present: false,
            },
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => LoadedTaint {
            taint: HashMap::new(),
            untrusted: false,
            marker_present: false,
        },
        Err(_) => LoadedTaint {
            taint: HashMap::new(),
            untrusted: true,
            marker_present: false,
        },
    }
}

// ---------------------------------------------------------------------------
// View types + commands
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSecurityView {
    pub session_id: String,
    pub tainted: bool,
    pub taint_reason: Option<String>,
    pub unresolved_handles: Vec<crate::secret_vault::UnresolvedHandle>,
}

/// Detect-only scan summary for the renderer's pre-send warning. Carries counts
/// and detector kinds only — never the raw value, and never any side effect.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanSummary {
    pub had_secrets: bool,
    pub count: usize,
    pub kinds: Vec<String>,
    /// Bounded, value-free hints to let a person identify which part of their
    /// outgoing text triggered the plaintext request. Positions are Unicode
    /// character columns, not Rust byte offsets; never return the match text.
    pub locations: Vec<SecretScanLocation>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretScanLocation {
    pub kind: String,
    pub line: usize,
    pub column: usize,
    /// Renderer already owns the outgoing string. UTF-16 positions permit an
    /// *explicit local-only reveal* without transporting detected bytes back
    /// through the Rust diagnostic reply or persistent grant state.
    pub start_utf16: usize,
    pub end_utf16: usize,
    /// Short surrounding text with *every detected span on this line* hidden.
    /// We do not send any detected value back through diagnostic IPC.
    pub redacted_context: String,
}

fn redacted_secret_context(
    text: &str,
    matches: &[crate::secret_sanitizer::SecretMatch],
    selected: &crate::secret_sanitizer::SecretMatch,
) -> String {
    let line_start = text[..selected.start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[selected.end..].find('\n').map_or(text.len(), |i| selected.end + i);
    let mut redacted = String::new();
    let mut cursor = line_start;
    let mut selected_anchor = 0;
    for item in matches {
        if item.end <= line_start || item.start >= line_end {
            continue;
        }
        let start = item.start.max(line_start);
        let end = item.end.min(line_end);
        if start >= cursor {
            redacted.push_str(&text[cursor..start]);
        }
        if item.start == selected.start && item.end == selected.end {
            selected_anchor = redacted.chars().count();
        }
        if end > cursor {
            redacted.push_str("[hidden]");
            cursor = end;
        }
    }
    redacted.push_str(&text[cursor..line_end]);

    // Keep the preview short even if an automated handoff puts thousands of
    // characters on one line. Slice by Unicode characters, not byte offsets.
    let chars: Vec<char> = redacted.chars().collect();
    let from = selected_anchor.saturating_sub(72);
    let to = (selected_anchor + "[hidden]".len() + 50).min(chars.len());
    let excerpt = chars[from..to]
        .iter()
        .map(|ch| if ch.is_control() { ' ' } else { *ch })
        .collect::<String>();
    format!("{}{}{}", if from > 0 { "…" } else { "" }, excerpt, if to < chars.len() { "…" } else { "" })
}

fn secret_scan_locations(text: &str, matches: &[crate::secret_sanitizer::SecretMatch]) -> Vec<SecretScanLocation> {
    matches.iter().take(5).map(|item| {
        let prefix = &text[..item.start];
        let start_of_line = prefix.rfind('\n').map_or(0, |i| i + 1);
        SecretScanLocation {
            kind: item.kind.to_string(),
            line: prefix.bytes().filter(|byte| *byte == b'\n').count() + 1,
            column: prefix[start_of_line..].chars().count() + 1,
            start_utf16: text[..item.start].encode_utf16().count(),
            end_utf16: text[..item.end].encode_utf16().count(),
            redacted_context: redacted_secret_context(text, matches, item),
        }
    }).collect()
}

#[tauri::command]
pub fn secret_detect_text(text: String) -> ScanSummary {
    let detection = crate::secret_sanitizer::detect(&text);
    ScanSummary {
        had_secrets: detection.has_secret(),
        count: detection.matches.len(),
        kinds: detection
            .matches
            .iter()
            .map(|m| m.kind.to_string())
            .collect(),
        locations: secret_scan_locations(&text, &detection.matches),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantRequirements {
    pub request_id: String,
    pub requires_second_confirmation: bool,
    pub provider: Option<String>,
    pub first_warning: String,
    pub second_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantStateView {
    pub authorized: bool,
    pub requires_second_confirmation: bool,
    pub provider: Option<String>,
    pub tainted: bool,
}

#[tauri::command]
pub fn secret_session_get_state(
    session_id: String,
    session_state: State<'_, SecretSessionState>,
    vault: State<'_, Arc<SecretVault>>,
) -> CommandResult<SessionSecurityView> {
    let tainted = session_state.is_tainted(&session_id);
    let taint_reason = session_state
        .inner
        .lock()
        .unwrap()
        .taint
        .get(&session_id)
        .map(|record| record.reason.clone());
    Ok(SessionSecurityView {
        session_id,
        tainted,
        taint_reason,
        unresolved_handles: vault.list_unresolved(),
    })
}

#[tauri::command]
pub fn secret_request_plaintext_grant(
    session_id: String,
    request_id: String,
    secret_count: usize,
    destination_kind: String,
    provider: Option<String>,
    session_state: State<'_, SecretSessionState>,
) -> CommandResult<GrantRequirements> {
    let destination = Destination::from_parts(&destination_kind, provider.clone())
        .ok_or_else(|| CommandError::SecretSessionFailed("unknown destination kind".into()))?;
    let requires_second = destination.is_remote();
    let provider_name = destination.provider_name().map(str::to_string);
    session_state.request_grant(&session_id, &request_id, secret_count, destination);
    Ok(GrantRequirements {
        request_id,
        requires_second_confirmation: requires_second,
        provider: provider_name.clone(),
        first_warning: FIRST_WARNING.to_string(),
        second_warning: provider_name.map(|name| second_warning(&name)),
    })
}

#[tauri::command]
pub fn secret_confirm_plaintext_grant(
    app: AppHandle,
    session_id: String,
    request_id: String,
    step: u8,
    confirmed: bool,
    session_state: State<'_, SecretSessionState>,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<GrantStateView> {
    let (authorized, requires_second, provider) = session_state
        .confirm_grant(&session_id, &request_id, step, confirmed)
        .map_err(CommandError::SecretSessionFailed)?;

    if authorized {
        // Mark taint (also flips the egress proxy to strict mode for the active
        // session) and log the grant WITHOUT the secret value.
        session_state.mark_tainted(&session_id, "tier3-plaintext-grant");
        let handle_count = session_state
            .inner
            .lock()
            .unwrap()
            .grants
            .get(&(session_id.clone(), request_id.clone()))
            .map(|grant| grant.secret_count)
            .unwrap_or(0);
        let event = ExecutionEvent {
            event_type: ExecutionEventType::ChatPlaintextSecretApproved,
            payload: json!({
                "sessionId": session_id,
                "requestId": request_id,
                "provider": provider,
                "secretCount": handle_count,
                "confirmationResult": "approved",
                "timestamp": chrono::Utc::now().to_rfc3339(),
            }),
        };
        emit_execution_event(&app, paths.inner(), &event)?;
    } else if !confirmed {
        let event = ExecutionEvent {
            event_type: ExecutionEventType::ChatPlaintextSecretApproved,
            payload: json!({
                "sessionId": session_id,
                "requestId": request_id,
                "provider": provider,
                "confirmationResult": "denied",
                "timestamp": chrono::Utc::now().to_rfc3339(),
            }),
        };
        emit_execution_event(&app, paths.inner(), &event)?;
    }

    Ok(GrantStateView {
        authorized,
        requires_second_confirmation: requires_second,
        provider,
        tainted: session_state.is_tainted(&session_id),
    })
}

/// Human-selected "This is not a secret". Unlike the Tier-3 share-original
/// path, this does not taint the session and never rehydrates old vault data.
/// The exact text and destination are bound to the one pending request.
#[tauri::command]
pub fn secret_confirm_nonsecret_review(
    app: AppHandle,
    session_id: String,
    request_id: String,
    text: String,
    session_state: State<'_, SecretSessionState>,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<()> {
    let count = crate::secret_sanitizer::detect(&text).matches.len();
    session_state.confirm_nonsecret_review(&session_id, &request_id, &text)
        .map_err(CommandError::SecretSessionFailed)?;
    emit_execution_event(&app, paths.inner(), &ExecutionEvent {
        event_type: ExecutionEventType::ChatSecretFalsePositiveReviewed,
        payload: json!({
            "sessionId": session_id,
            "requestId": request_id,
            "detectorMatchesReviewed": count,
            "timestamp": chrono::Utc::now().to_rfc3339(),
        }),
    })?;
    Ok(())
}

#[tauri::command]
pub fn secret_revault_handle(
    handle: String,
    value: String,
    vault: State<'_, Arc<SecretVault>>,
) -> CommandResult<crate::secret_vault::VaultedHandle> {
    vault
        .revault(&handle, &value)
        .map_err(CommandError::SecretVaultFailed)
}

#[tauri::command]
pub fn secret_discard_handle(
    handle: String,
    vault: State<'_, Arc<SecretVault>>,
) -> CommandResult<()> {
    // Only act on a handle this vault actually minted. A malformed or foreign
    // handle is rejected rather than silently treated as a discardable secret.
    if !vault.is_known_handle(&handle) {
        return Err(CommandError::SecretVaultFailed(
            "unknown secret handle".into(),
        ));
    }
    vault
        .discard(&handle)
        .map_err(CommandError::SecretVaultFailed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret_egress::EgressShared;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn detect_only_prompt_reports_pattern_and_position_without_secret_content() {
        let sample = "Peer status\n🧪 password = dummyvalue\n";
        let scan = secret_detect_text(sample.to_owned());
        assert!(scan.had_secrets);
        assert_eq!(scan.count, 1);
        assert_eq!(scan.locations[0].kind, "keyword-assignment");
        assert_eq!(scan.locations[0].line, 2);
        assert_eq!(scan.locations[0].column, 14);
        assert_eq!(scan.locations[0].start_utf16, "Peer status\n🧪 password = ".encode_utf16().count());
        assert_eq!(scan.locations[0].end_utf16 - scan.locations[0].start_utf16, "dummyvalue".len());
        assert!(scan.locations[0].redacted_context.contains("password = [hidden]"));
        let public = serde_json::to_string(&scan).unwrap();
        assert!(!public.contains("dummyvalue"));
        assert!(public.contains("password = [hidden]"));
    }

    #[test]
    fn diagnostic_preview_masks_every_detected_value_on_the_same_line() {
        let sample = "Result: password = firstprivate; api_key = secondprivate; review: done";
        let scan = secret_detect_text(sample.to_owned());
        assert_eq!(scan.count, 2, "both assignments must be detected");
        for location in &scan.locations {
            assert!(location.redacted_context.contains("[hidden]"));
            assert!(!location.redacted_context.contains("firstprivate"));
            assert!(!location.redacted_context.contains("secondprivate"));
            assert!(location.redacted_context.len() < 300);
        }
    }

    fn state() -> SecretSessionState {
        SecretSessionState::for_test(Arc::new(EgressShared::default()))
    }

    fn temp_taint_path(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("cd-taint-{label}-{unique}.json"))
    }

    /// Both renderer spellings name the same egress, so a grant approved for a
    /// provider matches the request that reaches that provider — and neither
    /// spelling can be mistaken for local, which is the boundary that carries
    /// the confirmation count.
    #[test]
    fn both_remote_spellings_are_one_destination_and_local_is_still_separate() {
        let by_frontier = Destination::from_parts("frontier", Some("OpenAI".into())).unwrap();
        let by_subscription =
            Destination::from_parts("subscription", Some("OpenAI".into())).unwrap();
        assert_eq!(by_frontier, by_subscription);
        assert_eq!(by_frontier.provider_name(), Some("openai"));
        assert!(by_frontier.is_remote() && by_subscription.is_remote());

        let local = Destination::from_parts("local", None).unwrap();
        assert!(!local.is_remote());
        assert_ne!(local, by_frontier);
        assert_eq!(local.provider_name(), None);

        // A different provider is still a different destination — the collapse
        // merges transports, never providers.
        let other = Destination::from_parts("subscription", Some("anthropic".into())).unwrap();
        assert_ne!(other, by_subscription);
    }

    #[test]
    fn local_grant_requires_one_confirmation_and_sets_taint() {
        let s = state();
        s.note_active_session("sess-1");
        s.request_grant("sess-1", "req-1", 1, Destination::Local);
        assert!(!s.is_plaintext_authorized("sess-1", "req-1", &Destination::Local));
        let (authorized, requires_second, _) = s.confirm_grant("sess-1", "req-1", 1, true).unwrap();
        assert!(authorized);
        assert!(!requires_second);
        s.mark_tainted("sess-1", "tier3");
        assert!(s.is_tainted("sess-1"));
        assert!(
            s.egress.is_tainted(),
            "active tainted session flips egress to strict"
        );
        assert!(s.is_plaintext_authorized("sess-1", "req-1", &Destination::Local));
    }

    #[test]
    fn corrupt_taint_state_assumes_session_tainted() {
        let path = temp_taint_path("corrupt");
        fs::write(&path, b"{not-valid-json").unwrap();
        let egress = Arc::new(EgressShared::default());
        let state = SecretSessionState::new(path.clone(), egress.clone());
        state.note_active_session("sess-corrupt");
        assert!(state.is_tainted("sess-corrupt"));
        assert!(egress.is_tainted());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn missing_taint_file_is_trusted_empty() {
        let path = temp_taint_path("missing");
        let _ = fs::remove_file(&path);
        let egress = Arc::new(EgressShared::default());
        let state = SecretSessionState::new(path.clone(), egress.clone());

        assert!(!state.is_tainted("sess-A"));
        assert!(!state.inner.lock().unwrap().taint_state_untrusted);
        assert!(!egress.is_tainted());
        assert!(!path.exists());
    }

    #[test]
    fn valid_taint_file_loads_and_persists_normally() {
        let path = temp_taint_path("valid");
        fs::write(
            &path,
            br#"{"sess-A":{"tainted":true,"since":"then","reason":"tier3"}}"#,
        )
        .unwrap();
        let state = SecretSessionState::new(path.clone(), Arc::new(EgressShared::default()));

        assert!(!state.inner.lock().unwrap().taint_state_untrusted);
        assert!(state.is_tainted("sess-A"));
        assert!(!state.is_tainted("sess-B"));
        state.mark_tainted("sess-B", "tier3");
        let restarted = SecretSessionState::new(path.clone(), Arc::new(EgressShared::default()));
        assert!(restarted.is_tainted("sess-A"));
        assert!(restarted.is_tainted("sess-B"));
        assert!(restarted.clear_taint_if_proven(
            "sess-B",
            "clean",
            &SecretVault::in_memory_for_test()
        ));
        let restarted = SecretSessionState::new(path.clone(), Arc::new(EgressShared::default()));
        assert!(restarted.is_tainted("sess-A"));
        assert!(!restarted.is_tainted("sess-B"));
        let _ = fs::remove_file(path);
    }

    /// Remove a taint-state primary and its durable distrust sidecar. Test
    /// convenience only -- never a production recovery path.
    fn remove_taint_artifacts(path: &PathBuf) {
        for candidate in [path.clone(), distrust_marker_path(path)] {
            match fs::remove_file(&candidate) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("remove {}: {error}", candidate.display()),
            }
        }
    }

    #[test]
    fn corrupt_taint_state_stays_untrusted_after_the_bytes_look_valid_again() {
        let path = temp_taint_path("latch");
        fs::write(&path, b"{corrupt").unwrap();

        let egress = Arc::new(EgressShared::default());
        let state = SecretSessionState::new(path.clone(), egress.clone());
        assert!(state.inner.lock().unwrap().taint_state_untrusted);
        assert!(egress.is_tainted(), "a corrupt taint file must deny egress");
        assert!(
            distrust_marker_path(&path).exists(),
            "distrust must be latched durably, not just for this process"
        );

        // The damage is "repaired" -- exactly what used to silently reopen egress.
        fs::write(&path, b"{}").unwrap();

        let egress = Arc::new(EgressShared::default());
        let restarted = SecretSessionState::new(path.clone(), egress.clone());
        assert!(
            restarted.inner.lock().unwrap().taint_state_untrusted,
            "a marker outranks whatever the primary file currently says"
        );
        assert!(egress.is_tainted());
        assert!(restarted.is_tainted("sess-anything"));

        remove_taint_artifacts(&path);
    }

    #[test]
    fn distrust_marker_outranks_a_missing_primary_file() {
        let path = temp_taint_path("latch-missing-primary");
        fs::write(distrust_marker_path(&path), b"").unwrap();
        // No primary file at all: absence proves nothing about lost history.
        let egress = Arc::new(EgressShared::default());
        let state = SecretSessionState::new(path.clone(), egress.clone());
        assert!(state.inner.lock().unwrap().taint_state_untrusted);
        assert!(egress.is_tainted());
        remove_taint_artifacts(&path);
    }

    #[test]
    fn a_clean_first_run_stays_trusted_and_writes_no_marker() {
        let path = temp_taint_path("clean");
        let egress = Arc::new(EgressShared::default());
        let state = SecretSessionState::new(path.clone(), egress.clone());
        assert!(!state.inner.lock().unwrap().taint_state_untrusted);
        assert!(!egress.is_tainted());
        assert!(
            !distrust_marker_path(&path).exists(),
            "a healthy vault must not latch distrust"
        );
        // Ordinary per-session tainting is not distrust: it must not latch.
        state.mark_tainted("sess-A", "tier3");
        assert!(state.is_tainted("sess-A"));
        assert!(
            !distrust_marker_path(&path).exists(),
            "ordinary tainting is not distrust and must not write a marker"
        );
        remove_taint_artifacts(&path);
    }

    #[test]
    fn process_local_clean_proof_does_not_retire_the_durable_latch() {
        let path = temp_taint_path("latch-vs-clean-proof");
        fs::write(&path, b"{corrupt").unwrap();
        let egress = Arc::new(EgressShared::default());
        let state = SecretSessionState::new(path.clone(), egress.clone());

        // A specific session may still be proven clean in-process...
        assert!(state.clear_taint_if_proven(
            "sess-A",
            "clean compact",
            &SecretVault::in_memory_for_test()
        ));
        assert!(!state.is_tainted("sess-A"));
        assert!(
            distrust_marker_path(&path).exists(),
            "a per-session clean proof must not clear global distrust"
        );

        // ...but the latch, and the distrust it implies, survive a restart.
        let egress = Arc::new(EgressShared::default());
        let restarted = SecretSessionState::new(path.clone(), egress.clone());
        assert!(restarted.is_tainted("sess-A"), "process-local proof expired");
        assert!(egress.is_tainted());
        remove_taint_artifacts(&path);
    }

    #[test]
    fn malformed_taint_file_is_global_distrust_for_arbitrary_sessions() {
        let path = temp_taint_path("malformed");
        fs::write(&path, b"{not-valid-json").unwrap();
        let egress = Arc::new(EgressShared::default());
        let state = SecretSessionState::new(path.clone(), egress.clone());

        assert!(state.inner.lock().unwrap().taint_state_untrusted);
        assert!(state.is_tainted("sess-A"));
        assert!(state.is_tainted("never-seen-before"));
        assert!(egress.is_tainted());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn unreadable_taint_file_fails_closed() {
        let path = temp_taint_path("unreadable");
        let _ = fs::remove_file(&path);
        fs::create_dir(&path).unwrap();
        let egress = Arc::new(EgressShared::default());
        let state = SecretSessionState::new(path.clone(), egress.clone());

        assert!(state.inner.lock().unwrap().taint_state_untrusted);
        assert!(state.is_tainted("sess-A"));
        assert!(egress.is_tainted());
        let _ = fs::remove_dir(path);
    }

    #[test]
    fn new_session_after_corruption_only_cleans_that_session() {
        let path = temp_taint_path("new-after-corrupt");
        fs::write(&path, b"{lost historical taint records").unwrap();
        let egress = Arc::new(EgressShared::default());
        let state = SecretSessionState::new(path.clone(), egress.clone());

        state.note_new_session("sess-B");
        assert!(!state.is_tainted("sess-B"));
        assert!(state.is_tainted("sess-A"));
        assert!(state.inner.lock().unwrap().taint_state_untrusted);
        assert!(!egress.is_tainted());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn mark_tainted_after_corruption_does_not_clean_old_sessions() {
        let path = temp_taint_path("mark-after-corrupt");
        fs::write(&path, b"{lost historical taint records").unwrap();
        let egress = Arc::new(EgressShared::default());
        let state = SecretSessionState::new(path.clone(), egress.clone());
        state.note_active_session("sess-A");

        state.mark_tainted("sess-B", "tier3");
        assert!(state.is_tainted("sess-A"));
        assert!(state.is_tainted("sess-B"));
        assert!(state.inner.lock().unwrap().taint_state_untrusted);
        assert!(egress.is_tainted());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn successful_proof_after_corruption_cleans_only_one_session() {
        let path = temp_taint_path("proof-after-corrupt");
        fs::write(&path, b"{lost historical taint records").unwrap();
        let egress = Arc::new(EgressShared::default());
        let state = SecretSessionState::new(path.clone(), egress.clone());
        let vault = SecretVault::in_memory_for_test();
        let vaulted = vault
            .vault("super-secret-value-123456", "high-entropy")
            .unwrap();
        state.note_active_session("sess-B");

        assert!(state.clear_taint_if_proven("sess-B", &vaulted.token, &vault));
        assert!(!state.is_tainted("sess-B"));
        assert!(state.is_tainted("sess-A"));
        assert!(state.inner.lock().unwrap().taint_state_untrusted);
        assert!(!egress.is_tainted());

        state.mark_tainted("sess-B", "tier3");
        assert!(state.is_tainted("sess-B"));
        assert!(state.clear_taint_if_proven("sess-B", &vaulted.token, &vault));
        assert!(!state.is_tainted("sess-B"));
        assert!(state.is_tainted("sess-A"));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn switching_sessions_restores_corruption_posture_per_session() {
        let path = temp_taint_path("switch-after-corrupt");
        fs::write(&path, b"{lost historical taint records").unwrap();
        let egress = Arc::new(EgressShared::default());
        let state = SecretSessionState::new(path.clone(), egress.clone());

        state.note_new_session("sess-B");
        assert!(!egress.is_tainted());
        state.note_active_session("sess-A");
        assert!(egress.is_tainted());
        state.note_active_session("sess-B");
        assert!(!egress.is_tainted());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn ordinary_operations_preserve_corrupt_taint_bytes() {
        let vault = SecretVault::in_memory_for_test();
        for operation in ["new", "mark", "proof", "switch"] {
            let path = temp_taint_path(operation);
            let corrupt = b"{lost historical taint records";
            fs::write(&path, corrupt).unwrap();
            let state = SecretSessionState::new(path.clone(), Arc::new(EgressShared::default()));

            match operation {
                "new" => state.note_new_session("sess-B"),
                "mark" => state.mark_tainted("sess-B", "tier3"),
                "proof" => assert!(state.clear_taint_if_proven("sess-B", "clean", &vault)),
                "switch" => state.note_active_session("sess-B"),
                _ => unreachable!(),
            }

            assert_eq!(fs::read(&path).unwrap(), corrupt, "{operation} overwrote evidence");
            assert!(!path.with_extension("json.tmp").exists());
            assert!(state.is_tainted("sess-A"));
            let _ = fs::remove_file(path);
        }
    }

    #[test]
    fn restart_reloads_corruption_and_expires_volatile_clean_override() {
        let path = temp_taint_path("restart-after-corrupt");
        let corrupt = b"{lost historical taint records";
        fs::write(&path, corrupt).unwrap();
        let state = SecretSessionState::new(path.clone(), Arc::new(EgressShared::default()));
        state.note_new_session("sess-B");
        assert!(!state.is_tainted("sess-B"));
        drop(state);

        let restarted = SecretSessionState::new(path.clone(), Arc::new(EgressShared::default()));
        assert!(restarted.inner.lock().unwrap().taint_state_untrusted);
        assert!(restarted.is_tainted("sess-A"));
        assert!(restarted.is_tainted("sess-B"));
        assert_eq!(fs::read(&path).unwrap(), corrupt);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn remote_grant_requires_second_confirmation() {
        let s = state();
        let dest = Destination::Frontier("OpenAI".into());
        s.request_grant("sess-1", "req-2", 1, dest.clone());
        // First confirmation alone is not enough for a remote destination.
        let (authorized, requires_second, provider) =
            s.confirm_grant("sess-1", "req-2", 1, true).unwrap();
        assert!(!authorized);
        assert!(requires_second);
        assert_eq!(provider.as_deref(), Some("OpenAI"));
        assert!(!s.is_plaintext_authorized("sess-1", "req-2", &dest));
        // Second confirmation authorizes.
        let (authorized, _, _) = s.confirm_grant("sess-1", "req-2", 2, true).unwrap();
        assert!(authorized);
        assert!(s.is_plaintext_authorized("sess-1", "req-2", &dest));
        // The same grant does NOT authorize a different destination.
        assert!(!s.is_plaintext_authorized("sess-1", "req-2", &Destination::Local));
    }

    #[test]
    fn arbitrary_override_without_confirmation_is_not_authorized() {
        let s = state();
        // A grant exists but was never confirmed: not authorized.
        s.request_grant("sess-1", "req-3", 1, Destination::Local);
        assert!(!s.is_plaintext_authorized("sess-1", "req-3", &Destination::Local));
        // A request with no grant at all is likewise not authorized.
        assert!(!s.is_plaintext_authorized("sess-1", "no-grant", &Destination::Local));
    }

    #[test]
    fn denied_confirmation_leaves_content_uncommitted() {
        let s = state();
        s.request_grant("sess-1", "req-4", 1, Destination::Local);
        let (authorized, _, _) = s.confirm_grant("sess-1", "req-4", 1, false).unwrap();
        assert!(!authorized);
        // The grant was removed; nothing can be revealed.
        assert!(!s.is_plaintext_authorized("sess-1", "req-4", &Destination::Local));
        assert!(!s.is_tainted("sess-1"));
    }

    #[test]
    fn reviewed_false_positive_is_exact_route_bound_one_shot_and_does_not_taint() {
        let state = state();
        let text = "password = placeholder_value";
        let dest = Destination::Frontier("openai".to_owned());
        state.note_active_session("sess-reviewed");
        state.request_grant("sess-reviewed", "req-reviewed", 1, dest.clone());
        state.confirm_nonsecret_review("sess-reviewed", "req-reviewed", text).unwrap();
        assert!(!state.is_tainted("sess-reviewed"));
        assert!(!state.egress.is_tainted());
        assert!(!state.is_plaintext_authorized("sess-reviewed", "req-reviewed", &dest));
        assert!(state.take_nonsecret_review("sess-reviewed", "req-reviewed", &Destination::Local).is_err());
        let (digest, length) = state.take_nonsecret_review("sess-reviewed", "req-reviewed", &dest).unwrap().unwrap();
        assert_eq!(digest, text_digest(text));
        assert_eq!(length, text.len());
        assert!(state.take_nonsecret_review("sess-reviewed", "req-reviewed", &dest).unwrap().is_none());
        assert!(!state.is_tainted("sess-reviewed"));
    }

    #[test]
    fn false_positive_confirmation_refuses_changed_or_unreviewable_text() {
        let state = state();
        state.request_grant("sess-A", "req-A", 1, Destination::Local);
        assert!(state.confirm_nonsecret_review("sess-A", "req-A", "hello").is_err());
        assert!(state.confirm_nonsecret_review("sess-A", "req-A", "password = **").is_err());
        assert!(state.confirm_nonsecret_review(
            "sess-A", "req-A", "password = hunter2; api_key = anothervalue"
        ).is_err(), "the number of detected matches changed");
        assert!(!state.is_tainted("sess-A"));
        assert!(state.take_nonsecret_review("sess-A", "req-A", &Destination::Local).unwrap().is_none());
        // The failed attempt did not replace or authorize a grant.
        assert!(!state.is_plaintext_authorized("sess-A", "req-A", &Destination::Local));
    }

    #[test]
    fn new_session_clears_taint_and_switch_restores_per_session() {
        let s = state();
        s.note_active_session("sess-A");
        s.mark_tainted("sess-A", "tier3");
        assert!(s.is_tainted("sess-A"));
        assert!(s.egress.is_tainted());

        // /new starts a fresh, untainted session and flips egress back.
        s.note_new_session("sess-B");
        assert!(!s.is_tainted("sess-B"));
        assert!(!s.egress.is_tainted());

        // Switching back to the still-tainted session restores strict egress.
        s.note_active_session("sess-A");
        assert!(s.is_tainted("sess-A"));
        assert!(s.egress.is_tainted());
    }

    #[test]
    fn failed_compact_preserves_taint_successful_clears() {
        let vault = SecretVault::in_memory_for_test();
        let vaulted = vault
            .vault("super-secret-value-123456", "high-entropy")
            .unwrap();
        let s = state();
        s.note_active_session("sess-1");
        s.mark_tainted("sess-1", "tier3");

        // A replacement context that still contains the raw secret does NOT clear.
        let dirty = format!("summary still has super-secret-value-123456 in it");
        assert!(!s.clear_taint_if_proven("sess-1", &dirty, &vault));
        assert!(s.is_tainted("sess-1"));

        // A clean (vaulted) replacement context clears taint.
        let clean = format!("summary references {} only", vaulted.token);
        assert!(s.clear_taint_if_proven("sess-1", &clean, &vault));
        assert!(!s.is_tainted("sess-1"));
        assert!(!s.egress.is_tainted());
    }
}
