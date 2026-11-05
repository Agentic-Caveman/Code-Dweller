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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretVaultRecoveryStatus {
    pub index_untrusted: bool,
    pub index_fingerprint: Option<String>,
    pub encrypted_store_present: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretVaultRecoveryReceipt {
    pub recovered_handles: usize,
    pub verified_from_encrypted_store: bool,
    pub evidence_directory: String,
}

#[tauri::command]
pub fn secret_vault_recovery_status(
    vault: tauri::State<'_, std::sync::Arc<SecretVault>>,
) -> SecretVaultRecoveryStatus {
    vault.recovery_status()
}

#[cfg(windows)]
#[tauri::command]
pub fn secret_vault_recover_index(
    vault: tauri::State<'_, std::sync::Arc<SecretVault>>,
    expected_index_fingerprint: String,
    allow_unverified: bool,
) -> Result<SecretVaultRecoveryReceipt, String> {
    vault.recover_untrusted_index(&expected_index_fingerprint, allow_unverified)
}

#[cfg(not(windows))]
#[tauri::command]
pub fn secret_vault_recover_index(
    _vault: tauri::State<'_, std::sync::Arc<SecretVault>>,
    _expected_index_fingerprint: String,
    _allow_unverified: bool,
) -> Result<SecretVaultRecoveryReceipt, String> {
    Err("DPAPI-backed vault recovery is only supported on Windows".to_string())
}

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
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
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
/// could not verify (missing/unreadable/mismatch), or is a nonzero sentinel when
/// the index is untrusted and the number of lost handles is unknown. An empty
/// `hits` with `unverified > 0` means the filter is blind, not that the text is clean.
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

struct HandleState {
    meta: Option<HandleMeta>,
    value: Option<String>,
    by_fingerprint: HashMap<String, String>,
}

pub struct SecretVault {
    store: Box<dyn SecureStore>,
    index_path: Option<PathBuf>,
    /// Serializes the complete durable mutation transaction (secure store +
    /// in-memory index + index-file publish + rollback). `inner` only protects
    /// memory; without this outer lock two workers can share the fixed staging
    /// path and one rename/delete the other's temp file, or interleave rollback
    /// with a successful sibling mutation.
    mutation_lock: Mutex<()>,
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
            mutation_lock: Mutex::new(()),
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
            mutation_lock: Mutex::new(()),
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
        let _mutation = self
            .mutation_lock
            .lock()
            .map_err(|_| "secret vault mutation lock poisoned".to_string())?;
        self.require_trusted_index()?;
        let fingerprint = fingerprint_of(value);
        // Idempotent per value: reuse an existing handle for the same secret so
        // the model and the session file see one stable handle, and the keyring
        // does not grow once per turn.
        {
            let inner = self.inner.lock().unwrap();
            if let Some(existing) = inner.by_fingerprint.get(&fingerprint) {
                if let Some(meta) = inner.index.get(existing) {
                    let vaulted = VaultedHandle {
                        token: token_for(existing),
                        handle: existing.clone(),
                        kind: meta.kind.clone(),
                        preview: meta.preview.clone(),
                        fingerprint,
                    };
                    drop(inner);
                    // Retry persistence if a prior write cached the value but
                    // could not durably record its handle.
                    self.persist_index()?;
                    return Ok(vaulted);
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
        let previous = self.snapshot_handle_state(&handle);
        if let Err(error) = self.store.set(&target_for(&handle), &payload) {
            return Err(self.with_rollback_error(
                format!("failed to store vaulted secret: {error}"),
                self.restore_store_entry(&handle, None),
            ));
        }

        let meta = HandleMeta {
            handle: handle.clone(),
            kind: kind.to_string(),
            preview: preview.clone(),
            fingerprint: fingerprint.clone(),
            created_at,
        };
        {
            let mut inner = self.inner.lock().unwrap();
            inner.index.insert(handle.clone(), meta);
            inner.values.insert(handle.clone(), value.to_string());
            inner
                .by_fingerprint
                .insert(fingerprint.clone(), handle.clone());
        }
        if let Err(error) = self.persist_index() {
            self.restore_handle_state(&handle, previous);
            return Err(self.with_rollback_error(
                error,
                self.restore_store_entry(&handle, None),
            ));
        }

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

    /// Renderer-safe `(kind, masked preview)` for a handle this vault created —
    /// the same two facts the vaulted pill already shows. Never the raw value.
    pub fn describe(&self, handle_input: &str) -> Option<(String, String)> {
        let handle = normalize_handle(handle_input)?;
        let inner = self.inner.lock().unwrap();
        inner
            .index
            .get(&handle)
            .map(|meta| (meta.kind.clone(), meta.preview.clone()))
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
    /// the opaque fingerprint id, safe to log against `secret_egress`.
    ///
    /// `unverified > 0` means verification is incomplete (missing credential,
    /// unreadable store, fingerprint mismatch, or an untrusted index whose
    /// secret count is unknown). An empty `hits` with `unverified > 0` is NOT a
    /// clean result — the caller decides policy (F3-1): a tainted session must fail closed.
    pub fn scan_for_known_secrets(&self, text: &str) -> DlpScan {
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
        let _mutation = self
            .mutation_lock
            .lock()
            .map_err(|_| "secret vault mutation lock poisoned".to_string())?;
        self.require_trusted_index()?;
        let handle =
            normalize_handle(handle_input).ok_or_else(|| "malformed secret handle".to_string())?;
        let previous = self.snapshot_handle_state(&handle);
        let kind = previous
            .meta
            .as_ref()
            .map(|meta| meta.kind.clone())
            .ok_or_else(|| "unknown secret handle".to_string())?;
        let previous_store = self.snapshot_store_entry(&handle)?;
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
        if let Err(error) = self.store.set(&target_for(&handle), &payload) {
            return Err(self.with_rollback_error(
                format!("failed to store replacement secret: {error}"),
                self.restore_store_entry(&handle, previous_store.as_deref()),
            ));
        }
        {
            let mut inner = self.inner.lock().unwrap();
            inner.values.insert(handle.clone(), value.to_string());
            if let Some(meta) = inner.index.get_mut(&handle) {
                meta.preview = preview.clone();
                meta.fingerprint = fingerprint.clone();
                meta.created_at = created_at;
            }
            if let Some(old_fingerprint) = previous.meta.as_ref().map(|meta| &meta.fingerprint) {
                inner.by_fingerprint.remove(old_fingerprint);
            }
            inner
                .by_fingerprint
                .insert(fingerprint.clone(), handle.clone());
        }
        if let Err(error) = self.persist_index() {
            self.restore_handle_state(&handle, previous);
            return Err(self.with_rollback_error(
                error,
                self.restore_store_entry(&handle, previous_store.as_deref()),
            ));
        }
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
        let _mutation = self
            .mutation_lock
            .lock()
            .map_err(|_| "secret vault mutation lock poisoned".to_string())?;
        self.require_trusted_index()?;
        let handle =
            normalize_handle(handle_input).ok_or_else(|| "malformed secret handle".to_string())?;
        let previous = self.snapshot_handle_state(&handle);
        let previous_store = self.snapshot_store_entry(&handle)?;
        if let Err(error) = self.store.delete(&target_for(&handle)) {
            return Err(self.with_rollback_error(
                format!("failed to discard secret: {error}"),
                self.restore_store_entry(&handle, previous_store.as_deref()),
            ));
        }
        {
            let mut inner = self.inner.lock().unwrap();
            if let Some(meta) = inner.index.remove(&handle) {
                inner.by_fingerprint.remove(&meta.fingerprint);
            }
            inner.values.remove(&handle);
        }
        if let Err(error) = self.persist_index() {
            self.restore_handle_state(&handle, previous);
            return Err(self.with_rollback_error(
                error,
                self.restore_store_entry(&handle, previous_store.as_deref()),
            ));
        }
        Ok(())
    }

    fn require_trusted_index(&self) -> Result<(), String> {
        if self.inner.lock().unwrap().index_untrusted {
            return Err("secret vault index is untrusted; refusing mutation".to_string());
        }
        Ok(())
    }

    /// The secret-vault index is an independent security surface from sessions.
    /// An untrusted index cannot authorize writes, but need not block read-only
    /// access to a redacted copy of the user's existing conversation.
    pub fn index_is_untrusted(&self) -> bool {
        self.inner.lock().unwrap().index_untrusted
    }

    pub fn recovery_status(&self) -> SecretVaultRecoveryStatus {
        let index_fingerprint = self.index_path.as_ref().and_then(|path| {
            fs::read(path).ok().map(|bytes| format!("{:x}", Sha256::digest(bytes)))
        });
        let encrypted_store_present = self.index_path.as_ref().is_some_and(|path| {
            path.parent().is_some_and(|parent| parent.join("secret-vault-store.dpapi").is_file())
        });
        SecretVaultRecoveryStatus {
            index_untrusted: self.index_is_untrusted(),
            index_fingerprint,
            encrypted_store_present,
        }
    }

    /// Explicit, serialized recovery. The encrypted store carries a complete
    /// self-describing record for each handle, so on Windows we can rebuild
    /// the lost plaintext index without discarding old credentials. If DPAPI
    /// verification fails, only a separate user-approved fresh-index decision
    /// may proceed. All available original bytes are archived before mutation.
    #[cfg(windows)]
    pub fn recover_untrusted_index(
        &self,
        expected_index_fingerprint: &str,
        allow_unverified: bool,
    ) -> Result<SecretVaultRecoveryReceipt, String> {
        let _mutation = self.mutation_lock.lock()
            .map_err(|_| "secret vault recovery lock poisoned".to_string())?;
        self.require_untrusted_index_for_recovery()?;
        let path = self.index_path.as_ref()
            .ok_or_else(|| "secret vault recovery requires a durable index".to_string())?;
        let source = fs::read(path).map_err(|e| format!("read damaged secret index: {e}"))?;
        if format!("{:x}", Sha256::digest(&source)) != expected_index_fingerprint {
            return Err("secret vault index changed; reload recovery options".to_string());
        }
        let parent = path.parent().ok_or_else(|| "secret vault index has no parent".to_string())?;
        let store_path = parent.join("secret-vault-store.dpapi");
        let encrypted = match fs::read(&store_path) {
            Ok(value) => Some(value),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("read encrypted secret store: {e}")),
        };
        let mut recovered = Vec::new();
        if !allow_unverified {
            let entries = crate::dpapi_vault_store::DpapiVaultStore::recovery_snapshot(store_path.clone())?;
            if entries.is_empty() {
                return Err("encrypted store contains no recoverable records; verified recovery unavailable".to_string());
            }
            for (target, payload) in entries {
                let entry: StoredEntry = serde_json::from_str(&payload)
                    .map_err(|_| "encrypted store contains a malformed credential record".to_string())?;
                if normalize_handle(&entry.handle).as_deref() != Some(entry.handle.as_str())
                    || target_for(&entry.handle) != target
                    || fingerprint_of(&entry.value) != entry.fingerprint
                    || preview_of(&entry.value) != entry.preview
                {
                    return Err("encrypted store credential integrity validation failed".to_string());
                }
                recovered.push(HandleMeta {
                    handle: entry.handle,
                    kind: entry.kind,
                    preview: entry.preview,
                    fingerprint: entry.fingerprint,
                    created_at: entry.created_at,
                });
            }
            recovered.sort_by(|a, b| a.handle.cmp(&b.handle));
        }
        // Pin the inspected bytes; recovery cannot silently proceed after an
        // external actor races either protected file.
        if fs::read(path).map_err(|e| format!("recheck damaged index: {e}"))? != source
            || match (&encrypted, fs::read(&store_path)) {
                (Some(expected), Ok(actual)) => expected != &actual,
                (None, Err(e)) if e.kind() == std::io::ErrorKind::NotFound => false,
                _ => true,
            }
        {
            return Err("vault evidence changed during recovery; refusing mutation".to_string());
        }
        let evidence = parent.join("secret-vault-recovery-evidence")
            .join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&evidence).map_err(|e| format!("create vault evidence directory: {e}"))?;
        fs::write(evidence.join("index.original.bin"), &source)
            .map_err(|e| format!("preserve original vault index: {e}"))?;
        if let Some(bytes) = encrypted.as_deref() {
            fs::write(evidence.join("store.original.dpapi"), bytes)
                .map_err(|e| format!("preserve original encrypted store: {e}"))?;
        }
        let manifest = serde_json::json!({
            "recovery": if allow_unverified {"user-authorized-index-reset"} else {"verified-dpapi-metadata-reconstruction"},
            "indexSha256": format!("{:x}", Sha256::digest(&source)),
            "storeSha256": encrypted.as_ref().map(|bytes| format!("{:x}", Sha256::digest(bytes))),
            "recoveredHandles": recovered.len(),
            "warning": "Index reconstruction does not certify the completeness of unavailable historical records",
        });
        fs::write(evidence.join("receipt.json"), serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?)
            .map_err(|e| format!("write vault recovery evidence receipt: {e}"))?;
        if fs::read(evidence.join("index.original.bin")).map_err(|e| e.to_string())? != source
            || (encrypted.is_some() && fs::read(evidence.join("store.original.dpapi"))
                .map_err(|e| e.to_string())? != *encrypted.as_ref().unwrap())
        {
            return Err("vault recovery evidence backup verification failed".to_string());
        }
        // Recheck after evidence-copy as well. No original is removed.
        if fs::read(path).map_err(|e| e.to_string())? != source
            || match (&encrypted, fs::read(&store_path)) {
                (Some(expected), Ok(actual)) => expected != &actual,
                (None, Err(e)) if e.kind() == std::io::ErrorKind::NotFound => false,
                _ => true,
            }
        {
            return Err("vault files changed during evidence backup".to_string());
        }
        if allow_unverified {
            crate::dpapi_vault_store::DpapiVaultStore::initialize_empty_after_recovery(store_path)
                .map_err(|e| format!("initialize fresh encrypted vault store: {e}"))?;
        }
        let body = serde_json::to_vec_pretty(&recovered).map_err(|e| e.to_string())?;
        let tmp = parent.join(format!("secret-vault-index-recovery-{}.tmp", uuid::Uuid::new_v4()));
        fs::write(&tmp, body).map_err(|e| format!("write recovered vault index: {e}"))?;
        fs::rename(&tmp, path).map_err(|e| format!("publish recovered vault index: {e}"))?;
        let mut inner = self.inner.lock().unwrap();
        inner.index = recovered.iter().cloned().map(|meta| (meta.handle.clone(), meta)).collect();
        inner.by_fingerprint = fingerprint_map(&inner.index);
        inner.index_untrusted = false;
        Ok(SecretVaultRecoveryReceipt {
            recovered_handles: recovered.len(),
            verified_from_encrypted_store: !allow_unverified,
            evidence_directory: evidence.to_string_lossy().into_owned(),
        })
    }

    #[cfg(windows)]
    fn require_untrusted_index_for_recovery(&self) -> Result<(), String> {
        if !self.index_is_untrusted() {
            return Err("secret vault index is already trusted; recovery refused".to_string());
        }
        Ok(())
    }

    fn snapshot_handle_state(&self, handle: &str) -> HandleState {
        let inner = self.inner.lock().unwrap();
        HandleState {
            meta: inner.index.get(handle).cloned(),
            value: inner.values.get(handle).cloned(),
            by_fingerprint: inner.by_fingerprint.clone(),
        }
    }

    fn restore_handle_state(&self, handle: &str, previous: HandleState) {
        let mut inner = self.inner.lock().unwrap();
        match previous.meta {
            Some(meta) => {
                inner.index.insert(handle.to_string(), meta);
            }
            None => {
                inner.index.remove(handle);
            }
        }
        match previous.value {
            Some(value) => {
                inner.values.insert(handle.to_string(), value);
            }
            None => {
                inner.values.remove(handle);
            }
        }
        inner.by_fingerprint = previous.by_fingerprint;
    }

    fn snapshot_store_entry(&self, handle: &str) -> Result<Option<String>, String> {
        self.store
            .get(&target_for(handle))
            .map_err(|error| format!("failed to snapshot existing secret: {error}"))
    }

    fn restore_store_entry(&self, handle: &str, previous: Option<&str>) -> Result<(), String> {
        let target = target_for(handle);
        let result = match previous {
            Some(payload) => self.store.set(&target, payload),
            None => self.store.delete(&target),
        };
        result.map_err(|error| format!("secure-store restore failed: {error}"))
    }

    /// Attach a rollback failure to `primary` and, when the secure store could
    /// not be restored, poison the running vault.
    ///
    /// At this point the durable store and the index may disagree and nothing
    /// can say which one is authoritative. Cached plaintext must not be resolved
    /// and egress must not be certified against that uncertainty, so mark the
    /// index untrusted -- which `require_trusted_index` then refuses to mutate
    /// past -- and drop every cached value. Do not "simplify" this back into a
    /// message-only format: reporting the divergence without containing it lets
    /// a healthy-looking vault keep serving values the store may no longer hold.
    fn with_rollback_error(&self, primary: String, rollback: Result<(), String>) -> String {
        match rollback {
            Ok(()) => primary,
            Err(error) => {
                let mut inner = self.inner.lock().unwrap();
                inner.index_untrusted = true;
                inner.values.clear();
                format!(
                    "{primary}; rollback failed: {error}; secure store may differ from \
                     index; recovery required before restart"
                )
            }
        }
    }

    /// Cache any durably-stored values not already in memory. Returns the number
    /// of index handles that could NOT be verified into the cache: missing from
    /// the store, an unreadable store error, a handle mismatch, or a
    /// fingerprint mismatch (F3-7). The DLP path uses this count so an unhealthy
    /// vault is never silently treated as a clean scan (F3-1). An untrusted
    /// index returns a nonzero sentinel because the lost handle count is unknown.
    fn ensure_all_values_cached(&self) -> usize {
        // An untrusted index cannot enumerate all secrets, even if every loaded
        // handle is cached. Report incomplete verification without guessing a count.
        let missing: Vec<(String, String)> = {
            let inner = self.inner.lock().unwrap();
            if inner.index_untrusted {
                return 1;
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

    fn persist_index(&self) -> Result<(), String> {
        self.require_trusted_index()?;
        let Some(path) = self.index_path.as_ref() else {
            return Ok(());
        };
        let metas: Vec<HandleMeta> = {
            let inner = self.inner.lock().unwrap();
            inner.index.values().cloned().collect()
        };
        let body = serde_json::to_vec_pretty(&metas)
            .map_err(|error| format!("failed to serialize secret vault index: {error}"))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, &body)
            .map_err(|error| format!("failed to write secret vault index: {error}"))?;
        fs::rename(&tmp, path).map_err(|error| {
            // The replace failed, so the durable index is still the previous
            // version. Drop the staging file rather than leaving it behind: it
            // is orphaned, it carries handle metadata, and a later write must
            // not be able to mistake it for the live index.
            let _ = fs::remove_file(&tmp);
            format!("failed to replace secret vault index: {error}")
        })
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
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[cfg(windows)]
    #[test]
    fn recovery_rebuilds_zeroed_index_from_encrypted_store_and_preserves_evidence() {
        let dir = std::env::temp_dir().join(format!("cd-vault-recovery-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let index = dir.join("secret-vault-index.json");
        let original = SecretVault::new(index.clone());
        let raw = "AKIAIOSFODNN7EXAMPLE";
        let handle = original.vault(raw, "aws-access-key").unwrap().handle;
        drop(original);
        let original_store = fs::read(dir.join("secret-vault-store.dpapi")).unwrap();
        let damaged = vec![0; 2048];
        fs::write(&index, &damaged).unwrap();
        let vault = SecretVault::new(index.clone());
        assert!(vault.index_is_untrusted());
        let status = vault.recovery_status();
        assert!(vault.recover_untrusted_index("wrong-id", false).is_err());
        let receipt = vault.recover_untrusted_index(status.index_fingerprint.as_ref().unwrap(), false).unwrap();
        assert!(receipt.verified_from_encrypted_store);
        assert_eq!(receipt.recovered_handles, 1);
        assert!(!vault.index_is_untrusted());
        assert_eq!(vault.resolve(&handle), HandleResolution::Resolved(raw.to_string()));
        assert_eq!(fs::read(dir.join("secret-vault-store.dpapi")).unwrap(), original_store);
        let evidence = PathBuf::from(&receipt.evidence_directory);
        assert_eq!(fs::read(evidence.join("index.original.bin")).unwrap(), damaged);
        assert_eq!(fs::read(evidence.join("store.original.dpapi")).unwrap(), original_store);
        let restored = SecretVault::new(index.clone());
        assert_eq!(restored.resolve(&handle), HandleResolution::Resolved(raw.to_string()));
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn explicit_unverified_reset_preserves_corrupt_index_and_store_and_restores_writability() {
        let dir = std::env::temp_dir().join(format!("cd-vault-reset-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let index = dir.join("secret-vault-index.json");
        let original_index = vec![0; 512];
        let corrupt_ciphertext = vec![0xAA; 80];
        fs::write(&index, &original_index).unwrap();
        fs::write(dir.join("secret-vault-store.dpapi"), &corrupt_ciphertext).unwrap();
        let vault = SecretVault::new(index.clone());
        let status = vault.recovery_status();
        assert!(vault.recover_untrusted_index(status.index_fingerprint.as_ref().unwrap(), false).is_err());
        assert!(vault.index_is_untrusted());
        let receipt = vault.recover_untrusted_index(status.index_fingerprint.as_ref().unwrap(), true).unwrap();
        assert!(!receipt.verified_from_encrypted_store);
        assert_eq!(receipt.recovered_handles, 0);
        let evidence = PathBuf::from(&receipt.evidence_directory);
        assert_eq!(fs::read(evidence.join("index.original.bin")).unwrap(), original_index);
        assert_eq!(fs::read(evidence.join("store.original.dpapi")).unwrap(), corrupt_ciphertext);
        assert!(!vault.index_is_untrusted());
        let secret = vault.vault("AKIAIOSFODNN7EXAMPLE", "aws-access-key").unwrap();
        assert_eq!(vault.resolve(&secret.handle), HandleResolution::Resolved("AKIAIOSFODNN7EXAMPLE".to_string()));
        fs::remove_dir_all(dir).unwrap();
    }

    #[derive(Clone, Default)]
    struct FaultStore {
        memory: MemoryStore,
        fail_next_set: Arc<Mutex<bool>>,
    }

    impl FaultStore {
        fn fail_next_set(&self) {
            *self.fail_next_set.lock().unwrap() = true;
        }
    }

    impl SecureStore for FaultStore {
        fn get(&self, target: &str) -> Result<Option<String>, String> {
            self.memory.get(target)
        }

        fn set(&self, target: &str, value: &str) -> Result<(), String> {
            let mut fail = self.fail_next_set.lock().unwrap();
            if *fail {
                *fail = false;
                return Err("injected set failure".to_string());
            }
            drop(fail);
            self.memory.set(target, value)
        }

        fn delete(&self, target: &str) -> Result<(), String> {
            self.memory.delete(target)
        }
    }

    fn temp_index(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("cd-vault-{label}-{unique}.json"))
    }

    fn memory_state(
        vault: &SecretVault,
    ) -> (
        HashMap<String, HandleMeta>,
        HashMap<String, String>,
        HashMap<String, String>,
    ) {
        let inner = vault.inner.lock().unwrap();
        (
            inner.index.clone(),
            inner.values.clone(),
            inner.by_fingerprint.clone(),
        )
    }

    fn block_index(index: &PathBuf, fail_rename: bool) -> PathBuf {
        let blocker = if fail_rename {
            fs::remove_file(index).unwrap();
            index.clone()
        } else {
            index.with_extension("json.tmp")
        };
        fs::create_dir(&blocker).unwrap();
        blocker
    }

    fn unblock_index(index: &PathBuf, blocker: &PathBuf, before: &[u8], fail_rename: bool) {
        if fail_rename {
            fs::remove_dir(index).unwrap();
            fs::write(index, before).unwrap();
        } else {
            fs::remove_dir(blocker).unwrap();
        }
        let _ = fs::remove_file(index.with_extension("json.tmp"));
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
    fn untrusted_index_never_certifies_a_clean_scan() {
        for body in [b"not json".as_slice(), b"", b"{}", b"[{}]", b"\xff"] {
            let index = temp_index("untrusted-scan");
            fs::write(&index, body).unwrap();
            let vault = SecretVault::with_store_for_test(
                Box::new(MemoryStore::default()),
                Some(index.clone()),
            );
            for text in ["outbound text", ""] {
                let scan = vault.scan_for_known_secrets(text);
                assert!(scan.hits.is_empty());
                assert!(scan.unverified > 0, "untrusted index certified clean");
            }
            fs::remove_file(index).unwrap();
        }
    }

    #[test]
    fn unreadable_index_remains_unverified_and_untouched() {
        let index = temp_index("unreadable");
        fs::create_dir(&index).unwrap();
        let vault = SecretVault::with_store_for_test(
            Box::new(MemoryStore::default()),
            Some(index.clone()),
        );
        assert!(vault.scan_for_known_secrets("outbound text").unverified > 0);
        assert!(vault.vault("replacement-secret-123456", "test").is_err());
        assert!(index.is_dir());
        assert!(!index.with_extension("json.tmp").exists());
        fs::remove_dir(index).unwrap();
    }

    #[test]
    fn corrupt_index_mutations_preserve_evidence_store_and_restart_distrust() {
        let store = MemoryStore::default();
        let index = temp_index("preserve-corrupt");
        let handle = {
            let seed = SecretVault::with_store_for_test(
                Box::new(store.clone()),
                Some(index.clone()),
            );
            seed.vault("original-secret-123456", "test").unwrap().handle
        };
        let corrupt = b"suspect index evidence";
        fs::write(&index, corrupt).unwrap();
        let before = store.inner.lock().unwrap().clone();
        let vault = SecretVault::with_store_for_test(
            Box::new(store.clone()),
            Some(index.clone()),
        );
        assert!(vault.vault("replacement-secret-123456", "test").is_err());
        assert!(vault.revault(&handle, "replacement-secret-123456").is_err());
        assert!(vault.discard(&handle).is_err());
        // Even a future caller that skips the public mutation guards must not
        // replace the evidence with the incomplete in-memory index.
        assert!(vault.persist_index().is_err());
        assert_eq!(fs::read(&index).unwrap(), corrupt);
        assert_eq!(*store.inner.lock().unwrap(), before);
        let inner = vault.inner.lock().unwrap();
        assert!(inner.index.is_empty());
        assert!(inner.values.is_empty());
        assert!(inner.by_fingerprint.is_empty());
        assert!(inner.index_untrusted);
        drop(inner);
        assert!(!index.with_extension("json.tmp").exists());
        let restarted = SecretVault::with_store_for_test(Box::new(store), Some(index.clone()));
        assert!(restarted.scan_for_known_secrets("outbound text").unverified > 0);
        fs::remove_file(index).unwrap();
    }

    #[test]
    fn distrust_blocks_mutations_even_with_known_cached_handles() {
        let store = MemoryStore::default();
        let vault = SecretVault::with_store_for_test(Box::new(store.clone()), None);
        let original = "original-secret-123456";
        let handle = vault.vault(original, "test").unwrap().handle;
        vault.inner.lock().unwrap().index_untrusted = true;
        let before = store.inner.lock().unwrap().clone();
        assert!(vault.vault(original, "test").is_err());
        assert!(vault.revault(&handle, "replacement-secret-123456").is_err());
        assert!(vault.discard(&handle).is_err());
        assert_eq!(*store.inner.lock().unwrap(), before);
        let inner = vault.inner.lock().unwrap();
        assert_eq!(inner.index.len(), 1);
        assert_eq!(inner.values.get(&handle).map(String::as_str), Some(original));
        assert_eq!(
            inner.by_fingerprint.get(&fingerprint_of(original)),
            Some(&handle),
        );
        assert!(inner.index_untrusted);
        drop(inner);
        for text in ["outbound text", ""] {
            assert!(vault.scan_for_known_secrets(text).unverified > 0);
        }
    }

    #[test]
    fn index_write_and_rename_failures_reach_all_mutation_callers() {
        for fail_rename in [false, true] {
            let index = temp_index("persist-error");
            let vault = SecretVault::with_store_for_test(
                Box::new(MemoryStore::default()),
                Some(index.clone()),
            );
            let handle = vault.vault("original-secret-123456", "test").unwrap().handle;
            let blocked_path = if fail_rename {
                fs::remove_file(&index).unwrap();
                index.clone()
            } else {
                index.with_extension("json.tmp")
            };
            fs::create_dir(&blocked_path).unwrap();
            assert!(vault.vault("new-secret-123456", "test").is_err());
            assert!(
                vault.vault("new-secret-123456", "test").is_err(),
                "a cached retry must not hide failed persistence",
            );
            assert!(vault.revault(&handle, "replacement-secret-123456").is_err());
            assert!(vault.discard(&handle).is_err());
            fs::remove_dir(blocked_path).unwrap();
            let _ = fs::remove_file(index.with_extension("json.tmp"));
            let _ = fs::remove_file(index);
        }
    }

    #[test]
    fn parallel_vault_mutations_publish_one_complete_index_without_temp_races() {
        use std::sync::{Arc, Barrier};

        let store = MemoryStore::default();
        let index = temp_index("parallel-mutations");
        let vault = Arc::new(SecretVault::with_store_for_test(
            Box::new(store.clone()),
            Some(index.clone()),
        ));
        let workers = 24usize;
        let barrier = Arc::new(Barrier::new(workers));
        let mut joins = Vec::new();
        for worker in 0..workers {
            let vault = Arc::clone(&vault);
            let barrier = Arc::clone(&barrier);
            joins.push(std::thread::spawn(move || {
                barrier.wait();
                let value = format!("parallel-secret-{worker:02}-1234567890");
                (value.clone(), vault.vault(&value, "parallel-test"))
            }));
        }

        let mut expected = Vec::new();
        for join in joins {
            let (value, result) = join.join().expect("parallel vault thread joins");
            expected.push((value, result.expect("parallel vault mutation succeeds").handle));
        }
        assert!(!index.with_extension("json.tmp").exists());

        drop(vault);
        let restarted = SecretVault::with_store_for_test(Box::new(store), Some(index.clone()));
        for (value, handle) in expected {
            assert_eq!(
                restarted.resolve(&handle),
                HandleResolution::Resolved(value),
                "every concurrently vaulted value survives durable index reload"
            );
        }
        fs::remove_file(index).unwrap();
    }

    #[test]
    fn vault_persistence_failure_restores_store_memory_and_restart() {
        for fail_rename in [false, true] {
            let store = MemoryStore::default();
            let index = temp_index("vault-rollback");
            let vault = SecretVault::with_store_for_test(
                Box::new(store.clone()),
                Some(index.clone()),
            );
            let handle = vault.vault("original-secret-123456", "test").unwrap().handle;
            let before_index = fs::read(&index).unwrap();
            let before_store = store.inner.lock().unwrap().clone();
            let before_memory = memory_state(&vault);
            let blocker = block_index(&index, fail_rename);

            assert!(vault.vault("new-secret-123456", "test").is_err());
            assert_eq!(*store.inner.lock().unwrap(), before_store);
            assert_eq!(memory_state(&vault), before_memory);
            if !fail_rename {
                assert_eq!(fs::read(&index).unwrap(), before_index);
            }

            unblock_index(&index, &blocker, &before_index, fail_rename);
            let restarted = SecretVault::with_store_for_test(
                Box::new(store),
                Some(index.clone()),
            );
            assert_eq!(
                restarted.resolve(&handle),
                HandleResolution::Resolved("original-secret-123456".to_string())
            );
            fs::remove_file(index).unwrap();
        }
    }

    #[test]
    fn revault_persistence_failure_restores_durable_and_cached_state() {
        for fail_rename in [false, true] {
            let store = MemoryStore::default();
            let index = temp_index("revault-rollback");
            let vault = SecretVault::with_store_for_test(
                Box::new(store.clone()),
                Some(index.clone()),
            );
            let handle = vault.vault("original-secret-123456", "test").unwrap().handle;
            let before_index = fs::read(&index).unwrap();
            let before_store = store.inner.lock().unwrap().clone();
            let before_memory = memory_state(&vault);
            let blocker = block_index(&index, fail_rename);

            assert!(vault
                .revault(&handle, "replacement-secret-123456")
                .is_err());
            assert_eq!(*store.inner.lock().unwrap(), before_store);
            assert_eq!(memory_state(&vault), before_memory);
            assert_eq!(
                vault.resolve(&handle),
                HandleResolution::Resolved("original-secret-123456".to_string())
            );

            unblock_index(&index, &blocker, &before_index, fail_rename);
            let restarted = SecretVault::with_store_for_test(
                Box::new(store),
                Some(index.clone()),
            );
            assert_eq!(
                restarted.resolve(&handle),
                HandleResolution::Resolved("original-secret-123456".to_string())
            );
            fs::remove_file(index).unwrap();
        }
    }

    #[test]
    fn discard_persistence_failure_restores_original_handle() {
        for fail_rename in [false, true] {
            let store = MemoryStore::default();
            let index = temp_index("discard-rollback");
            let vault = SecretVault::with_store_for_test(
                Box::new(store.clone()),
                Some(index.clone()),
            );
            let handle = vault.vault("original-secret-123456", "test").unwrap().handle;
            let before_index = fs::read(&index).unwrap();
            let before_store = store.inner.lock().unwrap().clone();
            let before_memory = memory_state(&vault);
            let blocker = block_index(&index, fail_rename);

            assert!(vault.discard(&handle).is_err());
            assert_eq!(*store.inner.lock().unwrap(), before_store);
            assert_eq!(memory_state(&vault), before_memory);
            assert_eq!(
                vault.resolve(&handle),
                HandleResolution::Resolved("original-secret-123456".to_string())
            );

            unblock_index(&index, &blocker, &before_index, fail_rename);
            let restarted = SecretVault::with_store_for_test(
                Box::new(store),
                Some(index.clone()),
            );
            assert_eq!(
                restarted.resolve(&handle),
                HandleResolution::Resolved("original-secret-123456".to_string())
            );
            fs::remove_file(index).unwrap();
        }
    }

    #[test]
    fn rollback_failure_is_reported() {
        let store = FaultStore::default();
        let index = temp_index("rollback-failure");
        let vault = SecretVault::with_store_for_test(
            Box::new(store.clone()),
            Some(index.clone()),
        );
        let handle = vault.vault("original-secret-123456", "test").unwrap().handle;
        let before_index = fs::read(&index).unwrap();
        let blocker = block_index(&index, false);
        store.fail_next_set();

        let error = vault.discard(&handle).unwrap_err();
        assert!(error.contains("rollback failed"));

        unblock_index(&index, &blocker, &before_index, false);
        fs::remove_file(index).unwrap();
    }

    #[test]
    fn rollback_failure_poisons_vault_and_drops_cached_plaintext() {
        let store = FaultStore::default();
        let index = temp_index("rollback-poison");
        let vault =
            SecretVault::with_store_for_test(Box::new(store.clone()), Some(index.clone()));
        let handle = vault.vault("original-secret-123456", "test").unwrap().handle;
        // A second handle proves the whole cache is dropped, not only the one
        // whose rollback failed.
        let other = vault.vault("other-secret-abcdefgh", "test").unwrap().handle;
        let before_index = fs::read(&index).unwrap();
        let blocker = block_index(&index, false);
        store.fail_next_set();

        let error = vault.discard(&handle).unwrap_err();
        assert!(error.contains("rollback failed"), "{error}");
        assert!(
            error.contains("recovery required before restart"),
            "the security consequence must be explicit: {error}"
        );
        {
            let inner = vault.inner.lock().unwrap();
            assert!(
                inner.index_untrusted,
                "a store/index divergence we could not roll back must poison the vault"
            );
            assert!(
                inner.values.is_empty(),
                "cached plaintext must be dropped, not left certifiable"
            );
        }
        // DLP must not treat the now-uncertain vault as a clean scan.
        assert_eq!(vault.scan_for_known_secrets("outbound").unverified, 1);
        // Every mutation path stays refused for the life of this instance.
        assert!(vault.vault("another-secret-1234", "test").is_err());
        assert!(vault.revault(&other, "replacement-secret-12").is_err());
        assert!(vault.discard(&handle).is_err());
        assert!(vault.persist_index().is_err());

        unblock_index(&index, &blocker, &before_index, false);
        fs::remove_file(&index).unwrap();
    }

    #[test]
    fn index_rename_failure_leaves_no_staging_file_behind() {
        let store = FaultStore::default();
        let index = temp_index("index-rename-tmp");
        let vault =
            SecretVault::with_store_for_test(Box::new(store.clone()), Some(index.clone()));
        vault.vault("original-secret-123456", "test").unwrap();
        let before_index = fs::read(&index).unwrap();
        // fail_rename replaces the index path with a directory, so the staged
        // rename cannot land.
        let blocker = block_index(&index, true);
        let staging = index.with_extension("json.tmp");

        // The rename is what fails here; the staging file must not survive it.
        assert!(vault.vault("replacement-secret-12", "test").is_err());
        assert!(
            !staging.exists(),
            "a failed index replace must not leave {} behind",
            staging.display()
        );

        unblock_index(&index, &blocker, &before_index, true);
        fs::remove_file(&index).unwrap();
    }

    #[test]
    fn trusted_empty_indexes_support_mutation_and_restart() {
        for existing_empty in [false, true] {
            let store = MemoryStore::default();
            let index = temp_index("trusted-empty");
            if existing_empty {
                fs::write(&index, b"[]").unwrap();
            }
            let vault = SecretVault::with_store_for_test(
                Box::new(store.clone()),
                Some(index.clone()),
            );
            assert_eq!(vault.scan_for_known_secrets(""), DlpScan::default());
            assert_eq!(
                vault.scan_for_known_secrets("outbound text"),
                DlpScan::default(),
            );
            let handle = vault.vault("original-secret-123456", "test").unwrap().handle;
            assert_eq!(
                vault.vault("original-secret-123456", "test").unwrap().handle,
                handle,
            );
            vault.revault(&handle, "replacement-secret-123456").unwrap();
            let restarted = SecretVault::with_store_for_test(
                Box::new(store.clone()),
                Some(index.clone()),
            );
            assert_eq!(
                restarted.resolve(&handle),
                HandleResolution::Resolved("replacement-secret-123456".to_string()),
            );
            assert!(restarted.scan_for_known_secrets("original-secret-123456").hits.is_empty());
            assert_eq!(
                restarted.scan_for_known_secrets("replacement-secret-123456").hits.len(),
                1,
            );
            restarted.discard(&handle).unwrap();
            let empty = SecretVault::with_store_for_test(Box::new(store), Some(index.clone()));
            assert_eq!(empty.resolve(&handle), HandleResolution::Unknown);
            assert_eq!(empty.scan_for_known_secrets("outbound text"), DlpScan::default());
            fs::remove_file(index).unwrap();
        }
    }

    #[test]
    fn corrupt_index_blocks_tainted_egress_and_compact_cleanliness_proof() {
        use crate::secret_egress::{evaluate, EgressShared, EgressVerdict};
        use crate::secret_session::SecretSessionState;

        let index = temp_index("untrusted-consumers");
        fs::write(&index, b"not json").unwrap();
        let vault = SecretVault::with_store_for_test(
            Box::new(MemoryStore::default()),
            Some(index.clone()),
        );
        let allowlist = vec!["localhost".to_string()];
        let egress = std::sync::Arc::new(EgressShared::default());
        let sessions = SecretSessionState::for_test(egress.clone());
        sessions.note_active_session("vault-corruption");
        sessions.mark_tainted("vault-corruption", "test");
        for text in ["outbound text", ""] {
            assert!(matches!(
                evaluate("localhost", text, true, &allowlist, &vault),
                EgressVerdict::BlockUnverifiedVault { unverified } if unverified > 0,
            ));
            assert_eq!(
                evaluate("outside.test", text, false, &allowlist, &vault),
                EgressVerdict::Allow,
            );
            assert!(!sessions.clear_taint_if_proven("vault-corruption", text, &vault));
            assert!(sessions.is_tainted("vault-corruption"));
            assert!(egress.is_tainted());
        }
        fs::remove_file(index).unwrap();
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
