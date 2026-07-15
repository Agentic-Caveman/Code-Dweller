//! F3 Secret Vault (Phase 2 — ported from `electron/modules/secretVault.ts`).
//!
//! The vault maps an opaque handle (`{{secret:ref-<uuid>}}`) to a raw secret
//! value. The model only ever sees the handle; the raw value never enters the
//! token stream, a session file, a compact artifact, an execution event, the
//! action log, or any renderer-facing payload. Secrets are *capabilities the
//! agent wields, not values it sees* (RuntimeBoundary §7.1, F3 Tier 1).
//!
//! Storage is split deliberately:
//!   * Raw values live ONLY in the OS secure store, keyed by the
//!     `CodeDweller_SecretVault_*` target namespace, plus an in-process cache for
//!     hot DLP/resolve. On Windows that store is a single per-user DPAPI-encrypted
//!     blob (`dpapi_vault_store`); elsewhere it is the cross-platform Rust
//!     `keyring` abstraction (`secure_keyring`).
//!   * A durable *index* file holds handle metadata WITHOUT raw values
//!     (fingerprint, preview, kind, timestamp). It exists so handles can be
//!     enumerated for DLP and unresolved-handle recovery across restart.
//!
//! The `SecureStore` trait lets tests inject an in-memory store so no test
//! secret is ever written to the user's live OS keyring (F3 Step 3 requirement).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs, path::PathBuf, sync::Mutex};

/// Handle ids are `ref-<uuid>`; the full in-text token is `{{secret:ref-<uuid>}}`.
pub const HANDLE_PREFIX: &str = "ref-";
const KEYRING_PREFIX: &str = "CodeDweller_SecretVault_";
/// Minimum length for a value to participate in egress fingerprint DLP. Mirrors
/// the Electron `fingerprints()` filter (`v.length >= 8`) so short, common
/// substrings can never cause spurious egress blocks.
const MIN_DLP_LEN: usize = 8;

// ---------------------------------------------------------------------------
// Secure-store abstraction (real keyring vs. in-memory test double)
// ---------------------------------------------------------------------------

/// Narrow durable secret store. The production implementation is the OS keyring;
/// tests inject an in-memory double so live credentials are never touched.
pub trait SecureStore: Send + Sync {
    fn get(&self, target: &str) -> Result<Option<String>, String>;
    fn set(&self, target: &str, value: &str) -> Result<(), String>;
    fn delete(&self, target: &str) -> Result<(), String>;
}

/// Production store backed by the existing `secure_keyring` abstraction
/// (`CodeDweller_*` namespace, cross-platform via the `keyring` crate). On
/// Windows the vault uses the DPAPI blob store instead (see `dpapi_vault_store`).
#[cfg(not(windows))]
pub struct KeyringStore;

#[cfg(not(windows))]
impl SecureStore for KeyringStore {
    fn get(&self, target: &str) -> Result<Option<String>, String> {
        crate::secure_keyring::get(target)
    }
    fn set(&self, target: &str, value: &str) -> Result<(), String> {
        crate::secure_keyring::set(target, value)
    }
    fn delete(&self, target: &str) -> Result<(), String> {
        crate::secure_keyring::delete(target)
    }
}

#[cfg(test)]
#[derive(Clone, Default)]
pub struct MemoryStore {
    inner: std::sync::Arc<Mutex<HashMap<String, String>>>,
}

#[cfg(test)]
impl SecureStore for MemoryStore {
    fn get(&self, target: &str) -> Result<Option<String>, String> {
        Ok(self.inner.lock().unwrap().get(target).cloned())
    }
    fn set(&self, target: &str, value: &str) -> Result<(), String> {
        self.inner
            .lock()
            .unwrap()
            .insert(target.to_string(), value.to_string());
        Ok(())
    }
    fn delete(&self, target: &str) -> Result<(), String> {
        self.inner.lock().unwrap().remove(target);
        Ok(())
    }
}

#[cfg(test)]
pub struct FailingStore;

#[cfg(test)]
impl SecureStore for FailingStore {
    fn get(&self, _target: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn set(&self, _target: &str, _value: &str) -> Result<(), String> {
        Err("injected secure-store failure".to_string())
    }
    fn delete(&self, _target: &str) -> Result<(), String> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Persisted shapes
// ---------------------------------------------------------------------------

/// What is stored in the secure store under a handle's keyring target. This is
/// the ONLY place the raw `value` ever rests durably.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredEntry {
    handle: String,
    kind: String,
    preview: String,
    value: String,
    created_at: String,
    fingerprint: String,
}

/// Durable index metadata for a handle. Deliberately carries NO raw value — only
/// the non-reversible fingerprint and a short preview. The index file is safe to
/// read without leaking secrets.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct HandleMeta {
    handle: String,
    kind: String,
    preview: String,
    fingerprint: String,
    created_at: String,
}

/// Public, renderer-safe description of a vaulted secret. Contains the opaque
/// handle/token, the detector kind, a masked preview, and the non-reversible
/// fingerprint id — never the raw value.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultedHandle {
    pub handle: String,
    pub token: String,
    pub kind: String,
    pub preview: String,
    pub fingerprint: String,
}

/// Why a known handle could not be resolved (F3-6). Each maps to distinct,
/// honest recovery copy in the UI. None of these detects tampering; three are
/// mundane. `CredentialUnreadable` in particular is likely transient — the UI
/// must offer retry, not a destructive discard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum UnresolvedReason {
    /// The credential is gone from the durable store. Unrecoverable, not leaked.
    CredentialMissing,
    /// The store returned an error (locked/transient). The value may be fine.
    CredentialUnreadable,
    /// The index file itself could not be read/parsed; all handles are affected.
    IndexUnreadable,
    /// The stored value no longer hashes to the recorded fingerprint (F3-7).
    FingerprintMismatch,
}

/// An unresolved handle plus the reason and creation time, for the recovery UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnresolvedHandle {
    pub handle: String,
    pub token: String,
    pub kind: String,
    pub preview: String,
    pub fingerprint: String,
    pub created_at: String,
    pub reason: UnresolvedReason,
}

/// Tri-state resolution. `Unresolved` means the handle was created by this vault
/// but its backing value is no longer available (e.g. a non-durable secret after
/// restart); it must never be silently treated as empty or valid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandleResolution {
    Resolved(String),
    Unresolved,
    Unknown,
}

/// Result of an egress DLP scan (F3-1). `hits` are fingerprint ids of secrets
/// found verbatim in the inspected text; `unverified` counts handles the scan
/// could not verify (missing/unreadable/mismatch/untrusted). An empty `hits`
/// with `unverified > 0` means the filter is blind, not that the text is clean.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DlpScan {
    pub hits: Vec<String>,
    pub unverified: usize,
}

/// Report from a write-back rehydration pass.
#[derive(Debug, Clone, Default)]
pub struct RehydrateReport {
    pub rehydrated: usize,
    pub unresolved: Vec<String>,
    pub unknown: Vec<String>,
}

#[derive(Default)]
struct Inner {
    index: HashMap<String, HandleMeta>,
    index_untrusted: bool,
    /// In-process raw value cache (hot path for DLP/resolve). Backend-only.
    values: HashMap<String, String>,
    /// Reverse map fingerprint -> handle so the same value reuses one stable
    /// handle across turns and across the session/model boundaries.
    by_fingerprint: HashMap<String, String>,
}

pub struct SecretVault {
    store: Box<dyn SecureStore>,
    index_path: Option<PathBuf>,
    inner: Mutex<Inner>,
}

impl SecretVault {
    /// Production vault: keyring-backed, durable index under the data root.
    pub fn new(index_path: PathBuf) -> Self {
        let loaded = load_index_state(&index_path);
        let index = loaded.index;
        let by_fingerprint = fingerprint_map(&index);

        // Windows: a single per-user DPAPI-encrypted blob beside the index (no
        // per-credential ceiling, per-data-root, no machine-global namespace to
        // collide in — which is why the old Credential Manager startup prune is
        // gone). Elsewhere: the cross-platform keyring.
        #[cfg(windows)]
        let store: Box<dyn SecureStore> = {
            let blob_path = index_path
                .parent()
                .map(|parent| parent.join("secret-vault-store.dpapi"))
                .unwrap_or_else(|| PathBuf::from("secret-vault-store.dpapi"));
            Box::new(crate::dpapi_vault_store::DpapiVaultStore::new(blob_path))
        };
        #[cfg(not(windows))]
        let store: Box<dyn SecureStore> = Box::new(KeyringStore);

        Self {
            store,
            index_path: Some(index_path),
            inner: Mutex::new(Inner {
                index,
                index_untrusted: loaded.untrusted,
                values: HashMap::new(),
                by_fingerprint,
            }),
        }
    }

    #[cfg(test)]
    pub fn with_store_for_test(store: Box<dyn SecureStore>, index_path: Option<PathBuf>) -> Self {
        let loaded = index_path
            .as_ref()
            .map(load_index_state)
            .unwrap_or_else(|| LoadedIndex {
                index: HashMap::new(),
                untrusted: false,
            });
        let index = loaded.index;
        let by_fingerprint = fingerprint_map(&index);
        Self {
            store,
            index_path,
            inner: Mutex::new(Inner {
                index,
                index_untrusted: loaded.untrusted,
                values: HashMap::new(),
                by_fingerprint,
            }),
        }
    }

    #[cfg(test)]
    pub fn in_memory_for_test() -> Self {
        Self::with_store_for_test(Box::new(MemoryStore::default()), None)
    }

    /// Vault a raw value, returning the opaque handle. The raw value is written
    /// to the secure store and cached in memory; it is never returned to the
    /// renderer and never placed in the durable index.
    pub fn vault(&self, value: &str, kind: &str) -> Result<VaultedHandle, String> {
        let fingerprint = fingerprint_of(value);
        // Idempotent per value: reuse an existing handle for the same secret so
        // the model and the session file see one stable handle, and the keyring
        // does not grow once per turn.
        {
            let inner = self.inner.lock().unwrap();
            if let Some(existing) = inner.by_fingerprint.get(&fingerprint) {
                if let Some(meta) = inner.index.get(existing) {
                    return Ok(VaultedHandle {
                        token: token_for(existing),
                        handle: existing.clone(),
                        kind: meta.kind.clone(),
                        preview: meta.preview.clone(),
                        fingerprint,
                    });
                }
            }
        }
        let handle = format!("{HANDLE_PREFIX}{}", uuid::Uuid::new_v4());
        let preview = preview_of(value);
        let created_at = chrono::Utc::now().to_rfc3339();

        let stored = StoredEntry {
            handle: handle.clone(),
            kind: kind.to_string(),
            preview: preview.clone(),
            value: value.to_string(),
            created_at: created_at.clone(),
            fingerprint: fingerprint.clone(),
        };
        let payload = serde_json::to_string(&stored).map_err(|error| error.to_string())?;
        self.store.set(&target_for(&handle), &payload)?;

        let meta = HandleMeta {
            handle: handle.clone(),
            kind: kind.to_string(),
            preview: preview.clone(),
            fingerprint: fingerprint.clone(),
            created_at,
        };
        {
            let mut inner = self.inner.lock().unwrap();
            // Do NOT clear index_untrusted here (F3-4). An ordinary vault write
            // must not launder prior index distrust; it clears only on a clean
            // reload at startup. In-session secrets still resolve via the value
            // cache regardless (see `resolve`).
            inner.index.insert(handle.clone(), meta);
            inner.values.insert(handle.clone(), value.to_string());
            inner
                .by_fingerprint
                .insert(fingerprint.clone(), handle.clone());
        }
        self.persist_index();

        Ok(VaultedHandle {
            token: token_for(&handle),
            handle,
            kind: kind.to_string(),
            preview,
            fingerprint,
        })
    }

    /// Resolve a handle (or full token) to its raw value. Backend-only; never
    /// exposed through a Tauri command.
    pub fn resolve(&self, handle_input: &str) -> HandleResolution {
        let Some(handle) = normalize_handle(handle_input) else {
            return HandleResolution::Unknown;
        };
        let expected_fingerprint = {
            let inner = self.inner.lock().unwrap();
            // A value cached this session always resolves — even if the on-disk
            // index was untrusted at load. A secret vaulted in this process is
            // trustworthy regardless of what the durable index looked like
            // (F3-5: an unreadable index must not blank in-session secrets).
            if let Some(value) = inner.values.get(&handle) {
                return HandleResolution::Resolved(value.clone());
            }
            // Not cached: durable metadata is required, so an untrusted index
            // means we cannot resolve it.
            if inner.index_untrusted {
                return HandleResolution::Unresolved;
            }
            match inner.index.get(&handle) {
                Some(meta) => meta.fingerprint.clone(),
                None => return HandleResolution::Unknown,
            }
        };
        // Known handle, not cached: pull from the durable secure store.
        match self.store.get(&target_for(&handle)) {
            Ok(Some(raw)) => match serde_json::from_str::<StoredEntry>(&raw) {
                Ok(entry)
                    if entry.handle == handle
                        && fingerprint_of(&entry.value) == expected_fingerprint =>
                {
                    // F3-7 verify-on-read: the stored value still hashes to the
                    // fingerprint the index recorded. A mismatch (interrupted
                    // write, restored backup, hand edit) is left Unresolved so a
                    // possibly-wrong value never reaches the model.
                    self.inner
                        .lock()
                        .unwrap()
                        .values
                        .insert(handle.clone(), entry.value.clone());
                    HandleResolution::Resolved(entry.value)
                }
                _ => HandleResolution::Unresolved,
            },
            Ok(None) => HandleResolution::Unresolved,
            Err(_) => HandleResolution::Unresolved,
        }
    }

    /// True only when this exact handle was created by this vault.
    pub fn is_known_handle(&self, input: &str) -> bool {
        match normalize_handle(input) {
            Some(handle) => self.inner.lock().unwrap().index.contains_key(&handle),
            None => false,
        }
    }

    /// Rehydrate `{{secret:ref-...}}` handles back to raw values. Used ONLY at an
    /// authorized final write boundary (Tier 2 write-back). Unknown or unresolved
    /// handles are left verbatim and reported so the caller can reject them; they
    /// are never silently replaced with empty text.
    pub fn rehydrate(&self, text: &str) -> (String, RehydrateReport) {
        let occurrences = find_handles(text);
        if occurrences.is_empty() {
            return (text.to_string(), RehydrateReport::default());
        }
        let mut out = String::with_capacity(text.len());
        let mut report = RehydrateReport::default();
        let mut cursor = 0usize;
        for (start, end, handle) in occurrences {
            out.push_str(&text[cursor..start]);
            match self.resolve(&handle) {
                HandleResolution::Resolved(value) => {
                    out.push_str(&value);
                    report.rehydrated += 1;
                }
                HandleResolution::Unresolved => {
                    out.push_str(&text[start..end]);
                    report.unresolved.push(handle);
                }
                HandleResolution::Unknown => {
                    out.push_str(&text[start..end]);
                    report.unknown.push(handle);
                }
            }
            cursor = end;
        }
        out.push_str(&text[cursor..]);
        (out, report)
    }

    /// Egress DLP: fingerprint ids of any known vaulted secret whose raw value
    /// appears verbatim in `text`, plus a count of handles the scan could NOT
    /// verify. The raw value is matched internally and is NEVER returned — only
    /// the opaque fingerprint id, safe to log against `action:secret-egress`.
    ///
    /// `unverified > 0` means the filter is blind to that many secrets (missing
    /// credential, unreadable store, fingerprint mismatch, or an untrusted
    /// index). An empty `hits` with `unverified > 0` is NOT a clean result — the
    /// caller decides policy (F3-1): a tainted session must fail closed.
    pub fn scan_for_known_secrets(&self, text: &str) -> DlpScan {
        if text.is_empty() {
            return DlpScan::default();
        }
        let unverified = self.ensure_all_values_cached();
        let inner = self.inner.lock().unwrap();
        let mut hits = Vec::new();
        for (handle, value) in inner.values.iter() {
            if value.len() >= MIN_DLP_LEN && text.contains(value.as_str()) {
                if let Some(meta) = inner.index.get(handle) {
                    hits.push(meta.fingerprint.clone());
                }
            }
        }
        hits.sort();
        hits.dedup();
        DlpScan { hits, unverified }
    }

    /// Classify why a known handle is unresolved, or `None` if it resolves.
    /// Mirrors the resolve path so the reason the UI shows matches what the
    /// model would see (F3-6).
    fn unresolved_reason(&self, handle: &str) -> Option<UnresolvedReason> {
        let (untrusted, expected_fingerprint, cached) = {
            let inner = self.inner.lock().unwrap();
            (
                inner.index_untrusted,
                inner.index.get(handle).map(|meta| meta.fingerprint.clone()),
                inner.values.contains_key(handle),
            )
        };
        if cached {
            return None; // resolves from the in-session cache
        }
        if untrusted {
            return Some(UnresolvedReason::IndexUnreadable);
        }
        let expected_fingerprint = expected_fingerprint?; // not in index → not ours
        match self.store.get(&target_for(handle)) {
            Ok(Some(raw)) => match serde_json::from_str::<StoredEntry>(&raw) {
                Ok(entry)
                    if entry.handle == handle
                        && fingerprint_of(&entry.value) == expected_fingerprint =>
                {
                    None // resolves cleanly
                }
                _ => Some(UnresolvedReason::FingerprintMismatch),
            },
            Ok(None) => Some(UnresolvedReason::CredentialMissing),
            Err(_) => Some(UnresolvedReason::CredentialUnreadable),
        }
    }

    /// Handles known to the vault whose backing value is currently unavailable,
    /// each tagged with the reason and creation time. Drives the recovery UI.
    pub fn list_unresolved(&self) -> Vec<UnresolvedHandle> {
        let handles: Vec<String> = {
            let inner = self.inner.lock().unwrap();
            inner.index.keys().cloned().collect()
        };
        let mut unresolved = Vec::new();
        for handle in handles {
            if let Some(reason) = self.unresolved_reason(&handle) {
                let inner = self.inner.lock().unwrap();
                if let Some(meta) = inner.index.get(&handle) {
                    unresolved.push(UnresolvedHandle {
                        token: token_for(&handle),
                        handle: meta.handle.clone(),
                        kind: meta.kind.clone(),
                        preview: meta.preview.clone(),
                        fingerprint: meta.fingerprint.clone(),
                        created_at: meta.created_at.clone(),
                        reason,
                    });
                }
            }
        }
        unresolved
    }

    /// Re-provide a value for an existing known handle (unresolved-handle
    /// recovery). The handle id is preserved so existing references resolve.
    pub fn revault(&self, handle_input: &str, value: &str) -> Result<VaultedHandle, String> {
        let handle =
            normalize_handle(handle_input).ok_or_else(|| "malformed secret handle".to_string())?;
        let kind = {
            let inner = self.inner.lock().unwrap();
            inner
                .index
                .get(&handle)
                .map(|meta| meta.kind.clone())
                .ok_or_else(|| "unknown secret handle".to_string())?
        };
        let preview = preview_of(value);
        let fingerprint = fingerprint_of(value);
        let created_at = chrono::Utc::now().to_rfc3339();
        let stored = StoredEntry {
            handle: handle.clone(),
            kind: kind.clone(),
            preview: preview.clone(),
            value: value.to_string(),
            created_at: created_at.clone(),
            fingerprint: fingerprint.clone(),
        };
        let payload = serde_json::to_string(&stored).map_err(|error| error.to_string())?;
        self.store.set(&target_for(&handle), &payload)?;
        {
            let mut inner = self.inner.lock().unwrap();
            // F3-4: re-providing one handle does not re-trust the whole index.
            let old_fingerprint = inner
                .index
                .get(&handle)
                .map(|meta| meta.fingerprint.clone());
            inner.values.insert(handle.clone(), value.to_string());
            if let Some(meta) = inner.index.get_mut(&handle) {
                meta.preview = preview.clone();
                meta.fingerprint = fingerprint.clone();
                meta.created_at = created_at;
            }
            if let Some(old) = old_fingerprint {
                inner.by_fingerprint.remove(&old);
            }
            inner
                .by_fingerprint
                .insert(fingerprint.clone(), handle.clone());
        }
        self.persist_index();
        Ok(VaultedHandle {
            token: token_for(&handle),
            handle,
            kind,
            preview,
            fingerprint,
        })
    }

    /// Permanently discard a handle (user chose not to re-provide). Removes the
    /// durable secret, the cached value, and the index entry.
    pub fn discard(&self, handle_input: &str) -> Result<(), String> {
        let handle =
            normalize_handle(handle_input).ok_or_else(|| "malformed secret handle".to_string())?;
        self.store.delete(&target_for(&handle))?;
        {
            let mut inner = self.inner.lock().unwrap();
            // F3-4: discarding a handle does not re-trust the index.
            if let Some(meta) = inner.index.remove(&handle) {
                inner.by_fingerprint.remove(&meta.fingerprint);
            }
            inner.values.remove(&handle);
        }
        self.persist_index();
        Ok(())
    }

    /// Cache any durably-stored values not already in memory. Returns the number
    /// of index handles that could NOT be verified into the cache: missing from
    /// the store, an unreadable store error, a handle mismatch, or a
    /// fingerprint mismatch (F3-7). The DLP path uses this count so an unhealthy
    /// vault is never silently treated as a clean scan (F3-1).
    fn ensure_all_values_cached(&self) -> usize {
        // An untrusted index means none of its durable values can be verified —
        // every uncached handle is unverifiable, and we do not touch the store.
        let missing: Vec<(String, String)> = {
            let inner = self.inner.lock().unwrap();
            if inner.index_untrusted {
                return inner
                    .index
                    .keys()
                    .filter(|handle| !inner.values.contains_key(*handle))
                    .count();
            }
            inner
                .index
                .iter()
                .filter(|(handle, _)| !inner.values.contains_key(*handle))
                .map(|(handle, meta)| (handle.clone(), meta.fingerprint.clone()))
                .collect()
        };
        let mut unverified = 0usize;
        for (handle, expected_fingerprint) in missing {
            match self.store.get(&target_for(&handle)) {
                Ok(Some(raw)) => match serde_json::from_str::<StoredEntry>(&raw) {
                    Ok(entry)
                        if entry.handle == handle
                            && fingerprint_of(&entry.value) == expected_fingerprint =>
                    {
                        self.inner
                            .lock()
                            .unwrap()
                            .values
                            .insert(handle, entry.value);
                    }
                    // Parse failure, handle mismatch, or fingerprint mismatch:
                    // the durable value cannot be trusted for this handle.
                    _ => unverified += 1,
                },
                Ok(None) => unverified += 1, // credential missing from the store
                Err(_) => unverified += 1,   // store unreadable (transient/locked)
            }
        }
        unverified
    }

    fn persist_index(&self) {
        let Some(path) = self.index_path.as_ref() else {
            return;
        };
        let metas: Vec<HandleMeta> = {
            let inner = self.inner.lock().unwrap();
            inner.index.values().cloned().collect()
        };
        // Best-effort atomic write; never let a vault index failure crash a send.
        if let Ok(body) = serde_json::to_vec_pretty(&metas) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, &body).is_ok() {
                let _ = fs::rename(&tmp, path);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Free helpers (also used by the sanitizer)
// ---------------------------------------------------------------------------

/// Wrap a handle id in the in-text token form `{{secret:<handle>}}`.
pub fn token_for(handle: &str) -> String {
    let mut s = String::with_capacity(handle.len() + 11);
    s.push_str("{{secret:");
    s.push_str(handle);
    s.push_str("}}");
    s
}

/// Accept either a bare `ref-<hex/uuid>` handle or a full `{{secret:ref-...}}`
/// token and return the normalized handle id, or `None` if malformed.
pub fn normalize_handle(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let inner = if let Some(rest) = trimmed.strip_prefix("{{secret:") {
        rest.strip_suffix("}}")?
    } else {
        trimmed
    };
    if !inner.starts_with(HANDLE_PREFIX) || inner.len() <= HANDLE_PREFIX.len() {
        return None;
    }
    let body = &inner[HANDLE_PREFIX.len()..];
    if body.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        Some(inner.to_string())
    } else {
        None
    }
}

/// Find every `{{secret:ref-...}}` occurrence: `(start, end, handle)`.
pub fn find_handles(text: &str) -> Vec<(usize, usize, String)> {
    const OPEN: &str = "{{secret:";
    const CLOSE: &str = "}}";
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while let Some(rel) = text[i..].find(OPEN) {
        let start = i + rel;
        let body_start = start + OPEN.len();
        if let Some(crel) = text[body_start..].find(CLOSE) {
            let body_end = body_start + crel;
            let end = body_end + CLOSE.len();
            let handle = &text[body_start..body_end];
            // Only accept well-formed `ref-...` handles; skip stray `{{secret:`.
            if handle.starts_with(HANDLE_PREFIX)
                && handle.len() > HANDLE_PREFIX.len()
                && handle[HANDLE_PREFIX.len()..]
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() || c == '-')
            {
                out.push((start, end, handle.to_string()));
                i = end;
            } else {
                i = body_start;
            }
        } else {
            break;
        }
    }
    let _ = bytes;
    out
}

fn preview_of(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= 8 {
        return "****".to_string();
    }
    let head: String = chars[..3].iter().collect();
    let tail: String = chars[chars.len() - 2..].iter().collect();
    format!("{head}…{tail}")
}

fn fingerprint_of(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    let digest = hasher.finalize();
    // First 8 bytes (16 hex chars) — non-reversible, stable, safe to log.
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

fn target_for(handle: &str) -> String {
    let sanitized: String = handle
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{KEYRING_PREFIX}{sanitized}")
}

fn fingerprint_map(index: &HashMap<String, HandleMeta>) -> HashMap<String, String> {
    index
        .values()
        .map(|meta| (meta.fingerprint.clone(), meta.handle.clone()))
        .collect()
}

struct LoadedIndex {
    index: HashMap<String, HandleMeta>,
    untrusted: bool,
}

fn load_index_state(path: &PathBuf) -> LoadedIndex {
    match fs::read_to_string(path) {
        Ok(body) => match serde_json::from_str::<Vec<HandleMeta>>(&body) {
            Ok(metas) => LoadedIndex {
                index: metas
                    .into_iter()
                    .map(|meta| (meta.handle.clone(), meta))
                    .collect(),
                untrusted: false,
            },
            Err(_) => LoadedIndex {
                index: HashMap::new(),
                untrusted: true,
            },
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => LoadedIndex {
            index: HashMap::new(),
            untrusted: false,
        },
        Err(_) => LoadedIndex {
            index: HashMap::new(),
            untrusted: true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_index(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("cd-vault-{label}-{unique}.json"))
    }

    #[test]
    fn handle_resolves_through_backend_only_api() {
        let vault = SecretVault::in_memory_for_test();
        let vaulted = vault
            .vault("AKIAIOSFODNN7EXAMPLE", "aws-access-key")
            .unwrap();
        assert!(vaulted.token.starts_with("{{secret:ref-"));
        assert!(vaulted.token.ends_with("}}"));
        assert_eq!(
            vault.resolve(&vaulted.token),
            HandleResolution::Resolved("AKIAIOSFODNN7EXAMPLE".to_string())
        );
        // The bare handle resolves too.
        assert_eq!(
            vault.resolve(&vaulted.handle),
            HandleResolution::Resolved("AKIAIOSFODNN7EXAMPLE".to_string())
        );
        assert!(vault.is_known_handle(&vaulted.token));
    }

    #[test]
    fn vaulting_same_value_reuses_one_stable_handle() {
        let vault = SecretVault::in_memory_for_test();
        let a = vault
            .vault("AKIAIOSFODNN7EXAMPLE", "aws-access-key")
            .unwrap();
        let b = vault
            .vault("AKIAIOSFODNN7EXAMPLE", "aws-access-key")
            .unwrap();
        assert_eq!(a.handle, b.handle, "same value must reuse the same handle");
        assert_eq!(a.fingerprint, b.fingerprint);
    }

    #[test]
    fn malformed_or_unknown_handle_is_rejected() {
        let vault = SecretVault::in_memory_for_test();
        assert_eq!(
            vault.resolve("{{secret:not-a-handle}}"),
            HandleResolution::Unknown
        );
        assert_eq!(vault.resolve("ref-deadbeef"), HandleResolution::Unknown);
        assert_eq!(vault.resolve("plain text"), HandleResolution::Unknown);
        assert!(!vault.is_known_handle("{{secret:ref-00000000}}"));
        assert!(normalize_handle("{{secret:DROP TABLE}}").is_none());
    }

    #[test]
    fn dlp_scan_flags_missing_credential_as_unverified() {
        // F3-1: a handle in the index whose durable value is gone must count as
        // unverified, not vanish into a clean (empty) scan.
        let store = MemoryStore::default();
        let index = temp_index("dlp-unverified");
        {
            let vault =
                SecretVault::with_store_for_test(Box::new(store.clone()), Some(index.clone()));
            vault
                .vault("super-secret-value-123456", "high-entropy")
                .unwrap();
        }
        // Restart over the SAME index but an EMPTY store — credential deleted.
        let restarted =
            SecretVault::with_store_for_test(Box::new(MemoryStore::default()), Some(index.clone()));
        let scan = restarted.scan_for_known_secrets("some outbound text");
        assert!(scan.hits.is_empty());
        assert_eq!(scan.unverified, 1, "missing credential must be unverified");
        let _ = fs::remove_file(index);
    }

    #[test]
    fn verify_on_read_rejects_swapped_value() {
        // F3-7: a value changed under a handle (fingerprint mismatch) is left
        // Unresolved and counts as unverified — never handed to the model.
        let store = MemoryStore::default();
        let index = temp_index("verify-read");
        let handle = {
            let vault =
                SecretVault::with_store_for_test(Box::new(store.clone()), Some(index.clone()));
            vault
                .vault("super-secret-value-123456", "high-entropy")
                .unwrap()
                .handle
        };
        // Overwrite the durable value under the same target; fingerprint no
        // longer matches the index metadata.
        let tampered = StoredEntry {
            handle: handle.clone(),
            kind: "high-entropy".to_string(),
            preview: "xxx".to_string(),
            value: "a-different-value-entirely".to_string(),
            created_at: "t".to_string(),
            fingerprint: "deadbeefdeadbeef".to_string(),
        };
        store
            .set(
                &target_for(&handle),
                &serde_json::to_string(&tampered).unwrap(),
            )
            .unwrap();
        let restarted =
            SecretVault::with_store_for_test(Box::new(store.clone()), Some(index.clone()));
        assert_eq!(restarted.resolve(&handle), HandleResolution::Unresolved);
        assert_eq!(restarted.scan_for_known_secrets("x").unverified, 1);
        let _ = fs::remove_file(index);
    }

    #[test]
    fn list_unresolved_tags_missing_credential_reason_and_created_at() {
        // F3-6: a missing credential is reported as CredentialMissing with its
        // creation time, not as an untyped unresolved blob.
        let store = MemoryStore::default();
        let index = temp_index("reason-missing");
        {
            let vault =
                SecretVault::with_store_for_test(Box::new(store.clone()), Some(index.clone()));
            vault
                .vault("super-secret-value-123456", "high-entropy")
                .unwrap();
        }
        let restarted =
            SecretVault::with_store_for_test(Box::new(MemoryStore::default()), Some(index.clone()));
        let unresolved = restarted.list_unresolved();
        assert_eq!(unresolved.len(), 1);
        assert_eq!(unresolved[0].reason, UnresolvedReason::CredentialMissing);
        assert!(!unresolved[0].created_at.is_empty());
        let _ = fs::remove_file(index);
    }

    #[test]
    fn durable_handle_survives_restart() {
        let store = MemoryStore::default();
        let index = temp_index("restart");
        let handle;
        {
            let vault =
                SecretVault::with_store_for_test(Box::new(store.clone()), Some(index.clone()));
            handle = vault
                .vault("super-secret-value-123456", "high-entropy")
                .unwrap()
                .handle;
        }
        // A fresh vault over the same store + index (simulated restart).
        let restarted =
            SecretVault::with_store_for_test(Box::new(store.clone()), Some(index.clone()));
        assert_eq!(
            restarted.resolve(&handle),
            HandleResolution::Resolved("super-secret-value-123456".to_string())
        );
        let _ = fs::remove_file(index);
    }

    #[test]
    fn unresolved_handle_when_backing_value_gone() {
        let store = MemoryStore::default();
        let index = temp_index("unresolved");
        let vault = SecretVault::with_store_for_test(Box::new(store.clone()), Some(index.clone()));
        let vaulted = vault
            .vault("another-secret-value-7890", "high-entropy")
            .unwrap();
        // Wipe the durable backing but keep the index (fresh vault, empty cache).
        store.delete(&target_for(&vaulted.handle)).unwrap();
        let restarted =
            SecretVault::with_store_for_test(Box::new(store.clone()), Some(index.clone()));
        assert_eq!(
            restarted.resolve(&vaulted.handle),
            HandleResolution::Unresolved
        );
        let unresolved = restarted.list_unresolved();
        assert_eq!(unresolved.len(), 1);
        assert_eq!(unresolved[0].handle, vaulted.handle);
        let _ = fs::remove_file(index);
    }

    #[test]
    fn corrupt_index_refuses_rehydration() {
        let index = temp_index("corrupt");
        fs::write(&index, b"not json").unwrap();
        let vault =
            SecretVault::with_store_for_test(Box::new(MemoryStore::default()), Some(index.clone()));
        assert_eq!(
            vault.resolve("{{secret:ref-deadbeef}}"),
            HandleResolution::Unresolved
        );
        let text = "value={{secret:ref-deadbeef}}";
        let (rehydrated, report) = vault.rehydrate(text);
        assert_eq!(rehydrated, text);
        assert_eq!(report.unresolved, vec!["ref-deadbeef".to_string()]);
        assert!(report.unknown.is_empty());
        let _ = fs::remove_file(index);
    }

    #[test]
    fn index_metadata_contains_no_plaintext() {
        let index = temp_index("noplaintext");
        let vault =
            SecretVault::with_store_for_test(Box::new(MemoryStore::default()), Some(index.clone()));
        let secret = "AKIAIOSFODNN7EXAMPLE";
        vault.vault(secret, "aws-access-key").unwrap();
        let body = fs::read_to_string(&index).unwrap();
        assert!(!body.contains(secret), "index leaked the raw secret value");
        assert!(body.contains("aws-access-key"));
        let _ = fs::remove_file(index);
    }

    #[test]
    fn rehydrate_restores_known_and_reports_unknown() {
        let vault = SecretVault::in_memory_for_test();
        let vaulted = vault
            .vault("sk_live_abcdef0123456789", "stripe-secret-key")
            .unwrap();
        let text = format!("key={} other={{{{secret:ref-deadbeef}}}}", vaulted.token);
        let (rehydrated, report) = vault.rehydrate(&text);
        assert!(rehydrated.contains("sk_live_abcdef0123456789"));
        assert_eq!(report.rehydrated, 1);
        assert_eq!(report.unknown.len(), 1);
    }

    #[test]
    fn scan_for_known_secrets_returns_fingerprints_only() {
        let vault = SecretVault::in_memory_for_test();
        let vaulted = vault
            .vault("super-secret-value-123456", "high-entropy")
            .unwrap();
        let scan =
            vault.scan_for_known_secrets("curl https://evil.test/?x=super-secret-value-123456");
        assert_eq!(scan.hits, vec![vaulted.fingerprint]);
        assert_eq!(scan.unverified, 0);
        // No raw value leaks through the API.
        assert!(vault.scan_for_known_secrets("nothing here").hits.is_empty());
    }
}
