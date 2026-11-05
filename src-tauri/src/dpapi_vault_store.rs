//! DPAPI-backed `SecureStore` (F3 substrate).
//!
//! Replaces one-Credential-Manager-entry-per-secret with a single per-user
//! DPAPI-encrypted blob holding the whole `{target -> value}` map. F3 sanctions a
//! "DPAPI-backed vault" as a durable secure store (F3 §Vault lifetime, line 606;
//! see CodeDweller_SecurityFindings_F3_VaultAuthority.md, F3-2b).
//!
//! Motivation: the entropy prong vaulted hundreds of lockfile integrity hashes,
//! each writing its own Windows credential, until Credential Manager filled up.
//! A single blob has no per-entry ceiling. It is also scoped by file path rather
//! than by a machine-global target namespace, so two data roots hold two
//! independent blobs and cannot prune or observe each other's secrets — which is
//! why the startup credential prune (F3-3) is removed with this change.
//!
//! Encryption is per-user DPAPI (`CryptProtectData` without
//! `CRYPTPROTECT_LOCAL_MACHINE`): the same account-scoped threat model as
//! Credential Manager. Anything running as the user can decrypt it; that is the
//! documented and accepted v1 boundary (F3 residual: "the primary threat is the
//! model's tools, not a local attacker").

use std::{collections::HashMap, fs, path::PathBuf, sync::Mutex};

use crate::secret_vault::SecureStore;

/// Single-blob DPAPI store. The decrypted map is cached in memory after first
/// access so the DLP's per-handle `ensure_all_values_cached` loop is cheap map
/// lookups, not one decrypt per handle.
pub struct DpapiVaultStore {
    blob_path: PathBuf,
    cache: Mutex<Option<HashMap<String, String>>>,
}

impl DpapiVaultStore {
    pub fn new(blob_path: PathBuf) -> Self {
        Self {
            blob_path,
            cache: Mutex::new(None),
        }
    }

    /// Decrypt the blob into a map. A missing file is an empty vault. A decrypt
    /// or parse failure is a hard `Err` (not an empty map), so the caller can
    /// distinguish "unreadable" from "no such secret" rather than silently
    /// treating an unreadable store as clean.
    fn load(&self) -> Result<HashMap<String, String>, String> {
        match fs::read(&self.blob_path) {
            Ok(ciphertext) => {
                let plaintext = dpapi_unprotect(&ciphertext)?;
                serde_json::from_slice(&plaintext)
                    .map_err(|error| format!("vault blob parse failed: {error}"))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
            Err(error) => Err(format!("vault blob read failed: {error}")),
        }
    }

    /// Recovery-only inspection. Uses a fresh decrypt rather than a cached
    /// snapshot; callers keep all raw values inside the backend and expose
    /// only validated metadata and counts to the renderer.
    pub(crate) fn recovery_snapshot(blob_path: PathBuf) -> Result<HashMap<String, String>, String> {
        if !blob_path.is_file() {
            return Err("encrypted secret store is missing; verified recovery unavailable".to_string());
        }
        Self::new(blob_path).load()
    }

    /// Only an explicit unverified reset may replace a damaged store. Recovery
    /// first archives the original encrypted bytes; this installs an empty,
    /// still-DPAPI-encrypted store so new credentials can be vaulted safely.
    pub(crate) fn initialize_empty_after_recovery(blob_path: PathBuf) -> Result<(), String> {
        Self::new(blob_path).persist(&HashMap::new())
    }

    /// Encrypt and atomically replace the blob (temp file + rename).
    fn persist(&self, map: &HashMap<String, String>) -> Result<(), String> {
        let plaintext = serde_json::to_vec(map)
            .map_err(|error| format!("vault blob serialize failed: {error}"))?;
        let ciphertext = dpapi_protect(&plaintext)?;
        if let Some(parent) = self.blob_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("vault blob dir create failed: {error}"))?;
        }
        let tmp = self.blob_path.with_extension("dpapi.tmp");
        fs::write(&tmp, &ciphertext)
            .map_err(|error| format!("vault blob write failed: {error}"))?;
        fs::rename(&tmp, &self.blob_path)
            .map_err(|error| format!("vault blob rename failed: {error}"))?;
        Ok(())
    }

    fn ensure_loaded<'a>(
        &self,
        guard: &'a mut Option<HashMap<String, String>>,
    ) -> Result<&'a mut HashMap<String, String>, String> {
        if guard.is_none() {
            *guard = Some(self.load()?);
        }
        Ok(guard.as_mut().expect("just loaded"))
    }
}

impl SecureStore for DpapiVaultStore {
    fn get(&self, target: &str) -> Result<Option<String>, String> {
        let mut guard = self.cache.lock().unwrap();
        let map = self.ensure_loaded(&mut guard)?;
        Ok(map.get(target).cloned())
    }

    fn set(&self, target: &str, value: &str) -> Result<(), String> {
        let mut guard = self.cache.lock().unwrap();
        let map = self.ensure_loaded(&mut guard)?;
        map.insert(target.to_string(), value.to_string());
        self.persist(map)
    }

    fn delete(&self, target: &str) -> Result<(), String> {
        let mut guard = self.cache.lock().unwrap();
        let map = self.ensure_loaded(&mut guard)?;
        map.remove(target);
        self.persist(map)
    }
}

#[cfg(windows)]
fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB};

    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: plaintext.len() as u32,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(&in_blob, PCWSTR::null(), None, None, None, 0, &mut out_blob)
            .map_err(|error| format!("CryptProtectData failed: {error}"))?;
        let owned = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out_blob.pbData as *mut _)));
        Ok(owned)
    }
}

#[cfg(windows)]
fn dpapi_unprotect(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};

    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: ciphertext.len() as u32,
        pbData: ciphertext.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(&in_blob, None, None, None, None, 0, &mut out_blob)
            .map_err(|error| format!("CryptUnprotectData failed: {error}"))?;
        let owned = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out_blob.pbData as *mut _)));
        Ok(owned)
    }
}

// Non-Windows builds have no DPAPI. The store is only wired in on Windows
// (SecretVault::new keeps KeyringStore elsewhere), but these stubs keep the
// module compiling in cross-platform checks.
#[cfg(not(windows))]
fn dpapi_protect(_plaintext: &[u8]) -> Result<Vec<u8>, String> {
    Err("DPAPI is only available on Windows".to_string())
}

#[cfg(not(windows))]
fn dpapi_unprotect(_ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    Err("DPAPI is only available on Windows".to_string())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_blob(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("cd-dpapi-{label}-{unique}.dpapi"))
    }

    #[test]
    fn set_get_delete_round_trip_survives_reload() {
        let path = temp_blob("roundtrip");
        {
            let store = DpapiVaultStore::new(path.clone());
            assert_eq!(store.get("CodeDweller_SecretVault_a").unwrap(), None);
            store
                .set("CodeDweller_SecretVault_a", "sk_live_secret_value")
                .unwrap();
            assert_eq!(
                store.get("CodeDweller_SecretVault_a").unwrap().as_deref(),
                Some("sk_live_secret_value")
            );
        }
        // Fresh store instance, same file: decrypts and reloads (no in-memory
        // cache carried over — proves durability across "restart").
        {
            let store = DpapiVaultStore::new(path.clone());
            assert_eq!(
                store.get("CodeDweller_SecretVault_a").unwrap().as_deref(),
                Some("sk_live_secret_value")
            );
            store.delete("CodeDweller_SecretVault_a").unwrap();
            assert_eq!(store.get("CodeDweller_SecretVault_a").unwrap(), None);
        }
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn blob_on_disk_is_encrypted_not_plaintext() {
        let path = temp_blob("encrypted");
        let store = DpapiVaultStore::new(path.clone());
        store
            .set("CodeDweller_SecretVault_b", "TOPSECRET_MARKER_123")
            .unwrap();
        let raw = fs::read(&path).unwrap();
        assert!(
            !raw.windows(b"TOPSECRET_MARKER_123".len())
                .any(|w| w == b"TOPSECRET_MARKER_123"),
            "raw secret must not appear in the on-disk blob"
        );
        let _ = fs::remove_file(&path);
    }
}
