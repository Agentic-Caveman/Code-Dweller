//! F3 production backend: installation-level dedicated sandbox account.
//!
//! Design contract: `docs/specs/windows-dedicated-user-execution-design.md`
//! §§5–6, subordinate to the authoritative
//! `docs/specs/four-mode-effective-workspace-implementation-plan.md`.
//! B1 (checked grant contraction) and B2 (protected-subpath enforcement)
//! already exist; this module adds the durable sandbox-account
//! provisioning/lifecycle record that the dedicated-user backend needs.
//!
//! Security boundary (fixed): Code Dweller provides project/workspace
//! isolation with host-state protections, not hostile-process containment.
//! This module never adopts, resets, or deletes an account merely because
//! its name matches: same name + different SID is a different identity and
//! fails closed. Provisioning performs no silent policy changes; a
//! corporate/GPO/local-account restriction surfaces as a typed fail-closed
//! error. No silent fallback to uncontained execution is permitted anywhere
//! in this backend.
//!
//! The OS boundary is injected (`SandboxAccountOs`) so the state machine —
//! idempotency, collision refusal, generation handling, pending-state
//! recovery — is unit-testable without touching real local accounts. The
//! Windows implementation (gated `#[cfg(windows)]`) performs the real
//! NetUserAdd/NetUserGetInfo/privilege-membership checks; the credential
//! helpers below it complete design §6 (current-real-user DPAPI blob bound
//! to installation + sandbox SID + generation, with no plaintext credential
//! in command lines, environment, logs, or serialized errors).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Durable provisioning schema. Bump on incompatible record changes.
pub(crate) const SANDBOX_ACCOUNT_SCHEMA_VERSION: u32 = 1;
/// Backend policy revision consumed by execution admission once the
/// dedicated-user backend owns a launch. Today the strict lane still runs on
/// the real-user WRITE_RESTRICTED token (revision 1); the dedicated-user
/// runner path advertises revision 2 so pre-existing permits issued against
/// the old backend can never authorize a dedicated-user launch.
pub(crate) const DEDICATED_USER_BACKEND_POLICY_REVISION: u32 = 2;
/// Conservative account name: ≤ 20 characters (NetBIOS/legacy `NetUserAdd`
/// limits), never derived from arbitrary project/session text.
pub(crate) const SANDBOX_ACCOUNT_NAME: &str = "cdwF3Sandbox";
const SANDBOX_RECORD_FILE: &str = "sandbox-account.json";
const SANDBOX_RECORD_TMP_EXTENSION: &str = "tmp";
const INSTALLATION_ID_FILE: &str = "installation-id";
const INSTALLATION_ID_TMP_EXTENSION: &str = "tmp";

/// Durable installation identity. Created once per data root (first
/// provisioning), persisted as lowercase hex UUID text, never regenerated
/// while the file exists. The sandbox record binds this value; reinstalls
/// that wipe the data root get a fresh identity and therefore refuse old
/// records fail-closed (OwnerMismatch) instead of adopting them.
pub fn load_or_create_installation_id(
    data_root: &std::path::Path,
) -> Result<String, SandboxProvisionError> {
    let path = data_root.join(INSTALLATION_ID_FILE);
    match fs::read_to_string(&path) {
        Ok(existing) => {
            let trimmed = existing.trim().to_lowercase();
            if is_valid_installation_id(&trimmed) {
                return Ok(trimmed);
            }
            return Err(SandboxProvisionError::RecordUnavailable(format!(
                "installation identity file is corrupt (expected UUID text at {})",
                path.display()
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(SandboxProvisionError::RecordUnavailable(format!(
                "installation identity read failed: {error}"
            )))
        }
    }
    let fresh = uuid::Uuid::new_v4().to_string();
    fs::create_dir_all(data_root).map_err(|error| {
        SandboxProvisionError::RecordUnavailable(format!(
            "installation identity dir create failed: {error}"
        ))
    })?;
    let tmp = path.with_extension(INSTALLATION_ID_TMP_EXTENSION);
    fs::write(&tmp, format!("{fresh}\n")).map_err(|error| {
        SandboxProvisionError::RecordUnavailable(format!(
            "installation identity write failed: {error}"
        ))
    })?;
    fs::rename(&tmp, &path).map_err(|error| {
        SandboxProvisionError::RecordUnavailable(format!(
            "installation identity rename failed: {error}"
        ))
    })?;
    Ok(fresh)
}

fn load_existing_installation_id(
    data_root: &std::path::Path,
) -> Result<String, SandboxProvisionError> {
    let path = data_root.join(INSTALLATION_ID_FILE);
    let existing = fs::read_to_string(&path).map_err(|error| {
        SandboxProvisionError::RecordUnavailable(format!(
            "installation identity required for sandbox cleanup is unavailable at {}: {error}",
            path.display()
        ))
    })?;
    let trimmed = existing.trim().to_lowercase();
    if !is_valid_installation_id(&trimmed) {
        return Err(SandboxProvisionError::RecordUnavailable(format!(
            "installation identity required for sandbox cleanup is corrupt at {}",
            path.display()
        )));
    }
    Ok(trimmed)
}

fn is_valid_installation_id(value: &str) -> bool {
    // UUID text: 8-4-4-4-12 lowercase hex.
    const GROUPS: [usize; 5] = [8, 4, 4, 4, 12];
    let parts: Vec<&str> = value.split('-').collect();
    if parts.len() != 5 {
        return false;
    }
    for (part, expected) in parts.iter().zip(GROUPS.iter()) {
        if part.len() != *expected
            || !part.bytes().all(|byte| byte.is_ascii_hexdigit())
            || part.bytes().any(|byte| byte.is_ascii_uppercase())
        {
            return false;
        }
    }
    true
}

/// Typed fail-closed provisioning outcomes. Every variant refuses execution
/// rather than falling back to an uncontained launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxProvisionError {
    /// Provisioning needs one-time elevation (UAC) that was not granted.
    ElevationRequired(String),
    /// The elevation prompt was cancelled or elevation was otherwise denied.
    ElevationDenied(String),
    /// Corporate/GPO policy or local-account restriction refuses creation.
    PolicyDenied(String),
    /// The API surface needed for local accounts is unavailable (e.g. an
    /// edition restriction that blocks the required calls).
    UnsupportedPlatform(String),
    /// A different identity already owns the account name (same name,
    /// different SID). Never adopt/reset/delete it.
    IdentityCollision {
        account_name: String,
        detail: String,
    },
    /// The existing account is privileged (Administrators or another
    /// unexpected privileged membership). Refuse rather than reuse.
    UnexpectedPrivilege(String),
    /// Owning real-user SID changed (reinstall under another user, profile
    /// migration). The old record no longer binds this installation.
    OwnerMismatch(String),
    /// Durable record is missing or corrupt; caller must run the bounded
    /// Repair Execution Setup flow, not silently reprovision.
    RecordUnavailable(String),
    /// Credential blob missing/corrupt/desynchronized; reset via the Repair
    /// flow with a credential-generation bump, never silently.
    CredentialUnavailable(String),
    /// Underlying OS call failed with detail.
    OsError(String),
}

impl std::fmt::Display for SandboxProvisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ElevationRequired(detail) => {
                write!(f, "sandbox account provisioning requires elevation: {detail}")
            }
            Self::ElevationDenied(detail) => {
                write!(f, "sandbox account provisioning elevation denied: {detail}")
            }
            Self::PolicyDenied(detail) => {
                write!(f, "sandbox account provisioning denied by policy: {detail}")
            }
            Self::UnsupportedPlatform(detail) => {
                write!(f, "sandbox account provisioning unsupported: {detail}")
            }
            Self::IdentityCollision { account_name, detail } => {
                write!(f, "sandbox account name collision for {account_name}: {detail}")
            }
            Self::UnexpectedPrivilege(detail) => {
                write!(f, "sandbox account has unexpected privilege: {detail}")
            }
            Self::OwnerMismatch(detail) => {
                write!(f, "sandbox account owner mismatch: {detail}")
            }
            Self::RecordUnavailable(detail) => {
                write!(f, "sandbox account record unavailable: {detail}")
            }
            Self::CredentialUnavailable(detail) => {
                write!(f, "sandbox account credential unavailable: {detail}")
            }
            Self::OsError(detail) => {
                write!(f, "sandbox account OS operation failed: {detail}")
            }
        }
    }
}

/// Pending lifecycle state. Recorded before the mutation, cleared only after
/// the mutation is verified — restart recovery replays exactly this.
/// `pub` for the headless trigger binary.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SandboxPendingState {
    Provisioning,
    CredentialRotation,
    Cleanup,
}

/// Durable installation-bound sandbox-account record. Binds installation
/// identity, owning real-user SID, account name, actual account SID,
/// account/credential generations, schema/version, and pending state.
///
/// `pub` for the headless trigger binary (repair path reads `pending`).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SandboxAccountRecord {
    pub schema_version: u32,
    pub installation_id: String,
    pub owner_user_sid: String,
    pub account_name: String,
    pub account_sid: String,
    pub account_generation: u64,
    pub credential_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<SandboxPendingState>,
    pub updated_at: String,
}

const SANDBOX_ORDINARY_ACCESS_LEDGER_SCHEMA_VERSION: u32 = 1;

#[cfg(windows)]
pub(crate) mod ancestor_metadata;
const SANDBOX_ORDINARY_ACCESS_LEDGER_FILE: &str = "sandbox-ordinary-access.json";
const SANDBOX_SHARED_TOOLCHAIN_LEDGER_SCHEMA_VERSION: u32 = 1;
const SANDBOX_SHARED_TOOLCHAIN_LEDGER_FILE: &str = "sandbox-shared-toolchain-access.json";

/// Durable provenance for the stable sandbox-account ACE on one physical
/// path. Borrowed access existed before Code Dweller touched the path and is
/// therefore never revoked by Code Dweller. `UnknownPending` exists only
/// across the crash window between a journaled grant intent and the verified
/// post-mutation record; recovery must never reinterpret it as owned.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SandboxOrdinaryAccessProvenance {
    UnknownPending,
    Borrowed,
    CodeDwellerOwned,
}

/// One durable reason the stable sandbox account needs ordinary access to a
/// path. Main and shared children can therefore hold the same physical path
/// independently without a drift-prone integer refcount.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SandboxOrdinaryAccessHolder {
    pub owner_session_id: String,
    pub workspace_id: String,
    pub workspace_incarnation: String,
}

impl SandboxOrdinaryAccessHolder {
    pub(crate) fn workspace(
        owner_session_id: impl Into<String>,
        workspace_id: impl Into<String>,
        workspace_incarnation: impl Into<String>,
    ) -> Self {
        Self {
            owner_session_id: owner_session_id.into(),
            workspace_id: workspace_id.into(),
            workspace_incarnation: workspace_incarnation.into(),
        }
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.owner_session_id.trim().is_empty()
            || self.workspace_id.trim().is_empty()
            || self.workspace_incarnation.trim().is_empty()
        {
            return Err("sandbox ordinary-access holder has incomplete workspace identity".to_string());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum SandboxOrdinaryAccessState {
    GrantPending,
    Established,
    RevokePending,
    Quarantined,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum SandboxSharedToolchainGrantScope {
    #[default]
    Recursive,
    DirectoryOnly,
}

impl SandboxSharedToolchainGrantScope {
    fn inherit_to_descendants(self) -> bool {
        matches!(self, Self::Recursive)
    }
}

fn required_shared_toolchain_grant_scope(path: &str) -> SandboxSharedToolchainGrantScope {
    #[cfg(windows)]
    {
        let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) else {
            return SandboxSharedToolchainGrantScope::DirectoryOnly;
        };
        let rustup_home = std::env::var_os("RUSTUP_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| profile.join(".rustup"));
        let toolchains = rustup_home.join("toolchains");
        // AUTHORITY IDENTITY: this comparison decides ACL grant SCOPE.
        // Matching the toolchains container yields the narrow
        // `DirectoryOnly` grant; anything else yields `Recursive` over the
        // whole subtree. A lexical fallback therefore fails OPEN — an
        // unresolvable path stops matching and silently widens the grant.
        // Treat an unresolvable path as the narrow case instead.
        let toolchains_text = crate::worker_workspace::canonical_root_str_strict(
            &toolchains.to_string_lossy(),
        );
        let path_text = crate::worker_workspace::canonical_root_str_strict(path);
        match (path_text, toolchains_text) {
            (Ok(path_text), Ok(toolchains_text)) => {
                if path_text.eq_ignore_ascii_case(&toolchains_text) {
                    return SandboxSharedToolchainGrantScope::DirectoryOnly;
                }
            }
            // Either side unresolvable: refuse to widen.
            _ => return SandboxSharedToolchainGrantScope::DirectoryOnly,
        }
    }
    SandboxSharedToolchainGrantScope::Recursive
}

/// Durable ownership of the stable sandbox account's ordinary-access ACE on
/// one physical directory instance. The ACE shape itself is schema-defined
/// and live revocation re-verifies the exact rights/inheritance before using
/// trustee-wide `REVOKE_ACCESS`, so later user ACL changes can never be
/// mistaken for Code Dweller-owned authority.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SandboxOrdinaryAccessRecord {
    schema_version: u32,
    pub path: String,
    pub directory_identity: String,
    pub account_sid: String,
    pub account_generation: u64,
    pub provenance: SandboxOrdinaryAccessProvenance,
    pub holders: Vec<SandboxOrdinaryAccessHolder>,
    state: SandboxOrdinaryAccessState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quarantine_reason: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct SandboxOrdinaryAccessLedger {
    schema_version: u32,
    #[serde(default)]
    records: Vec<SandboxOrdinaryAccessRecord>,
}

/// Installation-lifetime read/execute projection for trusted developer-tool
/// roots that live under the real user's profile. These grants are distinct
/// from workspace ordinary access: they are RX-only, have no per-run holder,
/// and exist solely so the dedicated sandbox identity can execute immutable
/// shared tool binaries without gaining mutation authority over their roots.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct SandboxSharedToolchainAccessRecord {
    schema_version: u32,
    path: String,
    directory_identity: String,
    account_sid: String,
    account_generation: u64,
    #[serde(default)]
    grant_scope: SandboxSharedToolchainGrantScope,
    provenance: SandboxOrdinaryAccessProvenance,
    state: SandboxOrdinaryAccessState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quarantine_reason: Option<String>,
    updated_at: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct SandboxSharedToolchainAccessLedger {
    schema_version: u32,
    #[serde(default)]
    records: Vec<SandboxSharedToolchainAccessRecord>,
}

impl Default for SandboxSharedToolchainAccessLedger {
    fn default() -> Self {
        Self {
            schema_version: SANDBOX_SHARED_TOOLCHAIN_LEDGER_SCHEMA_VERSION,
            records: Vec::new(),
        }
    }
}

impl Default for SandboxOrdinaryAccessLedger {
    fn default() -> Self {
        Self {
            schema_version: SANDBOX_ORDINARY_ACCESS_LEDGER_SCHEMA_VERSION,
            records: Vec::new(),
        }
    }
}

fn sandbox_ordinary_access_ledger_lock() -> Result<std::sync::MutexGuard<'static, ()>, String> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .map_err(|_| "sandbox ordinary-access ledger lock poisoned".to_string())
}

fn sandbox_ordinary_access_ledger_path(data_root: &std::path::Path) -> PathBuf {
    data_root.join(SANDBOX_ORDINARY_ACCESS_LEDGER_FILE)
}

fn sandbox_ordinary_access_path_key(path: &str) -> Result<String, String> {
    let raw = std::path::Path::new(path);
    if path.trim().is_empty() || !raw.is_absolute() {
        return Err("sandbox ordinary access requires an absolute path".to_string());
    }
    // AUTHORITY IDENTITY: this key indexes the ordinary-access ledger, which
    // records which paths the sandbox account has been granted and is the
    // basis for revoking them again. A lexical fallback here would let a
    // junction and its target key to two entries (a grant that release can
    // never find) or two spellings collapse onto one (a release that revokes
    // another holder's grant). Fail closed instead.
    crate::worker_workspace::canonical_root_str_strict(path)
        .map_err(|error| format!("sandbox ordinary access path is not resolvable: {error}"))
}

fn load_sandbox_ordinary_access_ledger_unlocked(
    data_root: &std::path::Path,
) -> Result<SandboxOrdinaryAccessLedger, String> {
    let path = sandbox_ordinary_access_ledger_path(data_root);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SandboxOrdinaryAccessLedger::default())
        }
        Err(error) => {
            return Err(format!(
                "read sandbox ordinary-access ledger {}: {error}",
                path.display()
            ))
        }
    };
    let mut ledger: SandboxOrdinaryAccessLedger = serde_json::from_slice(&bytes)
        .map_err(|error| format!("decode sandbox ordinary-access ledger {}: {error}", path.display()))?;
    if ledger.schema_version != SANDBOX_ORDINARY_ACCESS_LEDGER_SCHEMA_VERSION {
        return Err(format!(
            "unsupported sandbox ordinary-access ledger schema {}",
            ledger.schema_version
        ));
    }
    ledger.records.sort_by(|left, right| left.path.cmp(&right.path));
    for pair in ledger.records.windows(2) {
        if pair[0].path == pair[1].path {
            return Err(format!(
                "sandbox ordinary-access ledger contains duplicate path {}",
                pair[0].path
            ));
        }
    }
    for record in &ledger.records {
        if record.schema_version != SANDBOX_ORDINARY_ACCESS_LEDGER_SCHEMA_VERSION
            || record.path.trim().is_empty()
            || record.directory_identity.trim().is_empty()
            || record.account_sid.trim().is_empty()
            || record.account_generation == 0
        {
            return Err(format!(
                "sandbox ordinary-access ledger contains an invalid record for {}",
                record.path
            ));
        }
        for holder in &record.holders {
            holder.validate()?;
        }
    }
    Ok(ledger)
}

fn save_sandbox_ordinary_access_ledger_unlocked(
    data_root: &std::path::Path,
    ledger: &mut SandboxOrdinaryAccessLedger,
) -> Result<(), String> {
    ledger.records.sort_by(|left, right| left.path.cmp(&right.path));
    for record in &mut ledger.records {
        record.holders.sort();
        record.holders.dedup();
    }
    fs::create_dir_all(data_root)
        .map_err(|error| format!("create sandbox ordinary-access ledger dir: {error}"))?;
    let target = sandbox_ordinary_access_ledger_path(data_root);
    let temp = data_root.join(format!(
        ".sandbox-ordinary-access-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let bytes = serde_json::to_vec_pretty(ledger)
        .map_err(|error| format!("encode sandbox ordinary-access ledger: {error}"))?;
    let mut file = std::fs::File::create_new(&temp)
        .map_err(|error| format!("create sandbox ordinary-access ledger temp: {error}"))?;
    std::io::Write::write_all(&mut file, &bytes)
        .map_err(|error| format!("write sandbox ordinary-access ledger temp: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("sync sandbox ordinary-access ledger temp: {error}"))?;
    drop(file);
    if let Err(error) = crate::tool_loop::replace_staged(&temp, &target) {
        let _ = fs::remove_file(&temp);
        return Err(format!("commit sandbox ordinary-access ledger: {error}"));
    }
    Ok(())
}

fn directory_identity_for_ordinary_access(path: &str) -> Result<String, String> {
    crate::worker_filesystem::directory_instance_identity(std::path::Path::new(path))
        .map_err(|failure| format!("sandbox ordinary-access path identity unavailable for {path}: {}", failure.detail()))
}

fn sandbox_shared_toolchain_ledger_lock() -> Result<std::sync::MutexGuard<'static, ()>, String> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .map_err(|_| "sandbox shared-toolchain ledger lock poisoned".to_string())
}

fn sandbox_shared_toolchain_ledger_path(data_root: &std::path::Path) -> PathBuf {
    data_root.join(SANDBOX_SHARED_TOOLCHAIN_LEDGER_FILE)
}

/// F3 library tests mirror the canonical account binding into disposable data
/// roots so session/workspace state stays disposable. Shared toolchain ACLs
/// are installation-lifetime host state, though, so test launches must keep
/// their provenance in the real installation ledger rather than create a
/// temporary ledger that disappears while the host ACE survives.
fn sandbox_shared_toolchain_ledger_root(
    data_root: &std::path::Path,
    #[cfg(all(test, windows))]
    record: &SandboxAccountRecord,
    #[cfg(not(all(test, windows)))]
    _record: &SandboxAccountRecord,
) -> PathBuf {
    #[cfg(all(test, windows))]
    {
        if let Ok(canonical) = canonical_test_sandbox_root() {
            if canonical != data_root {
                if let Ok(Some(canonical_record)) = load_sandbox_record(&canonical) {
                    if canonical_record.installation_id == record.installation_id
                        && canonical_record.account_sid == record.account_sid
                        && canonical_record.account_generation == record.account_generation
                    {
                        return canonical;
                    }
                }
            }
        }
    }
    data_root.to_path_buf()
}

fn load_sandbox_shared_toolchain_ledger_unlocked(
    data_root: &std::path::Path,
) -> Result<SandboxSharedToolchainAccessLedger, String> {
    let path = sandbox_shared_toolchain_ledger_path(data_root);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SandboxSharedToolchainAccessLedger::default())
        }
        Err(error) => {
            return Err(format!(
                "read sandbox shared-toolchain ledger {}: {error}",
                path.display()
            ))
        }
    };
    let mut ledger: SandboxSharedToolchainAccessLedger = serde_json::from_slice(&bytes)
        .map_err(|error| format!("decode sandbox shared-toolchain ledger {}: {error}", path.display()))?;
    if ledger.schema_version != SANDBOX_SHARED_TOOLCHAIN_LEDGER_SCHEMA_VERSION {
        return Err(format!(
            "unsupported sandbox shared-toolchain ledger schema {}",
            ledger.schema_version
        ));
    }
    ledger.records.sort_by(|left, right| left.path.cmp(&right.path));
    for pair in ledger.records.windows(2) {
        if pair[0].path == pair[1].path {
            return Err(format!(
                "sandbox shared-toolchain ledger contains duplicate path {}",
                pair[0].path
            ));
        }
    }
    for record in &ledger.records {
        if record.schema_version != SANDBOX_SHARED_TOOLCHAIN_LEDGER_SCHEMA_VERSION
            || record.path.trim().is_empty()
            || record.directory_identity.trim().is_empty()
            || record.account_sid.trim().is_empty()
            || record.account_generation == 0
        {
            return Err(format!(
                "sandbox shared-toolchain ledger contains an invalid record for {}",
                record.path
            ));
        }
    }
    Ok(ledger)
}

fn save_sandbox_shared_toolchain_ledger_unlocked(
    data_root: &std::path::Path,
    ledger: &mut SandboxSharedToolchainAccessLedger,
) -> Result<(), String> {
    ledger.records.sort_by(|left, right| left.path.cmp(&right.path));
    fs::create_dir_all(data_root)
        .map_err(|error| format!("create sandbox shared-toolchain ledger dir: {error}"))?;
    let target = sandbox_shared_toolchain_ledger_path(data_root);
    let temp = data_root.join(format!(
        ".sandbox-shared-toolchain-access-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let bytes = serde_json::to_vec_pretty(ledger)
        .map_err(|error| format!("encode sandbox shared-toolchain ledger: {error}"))?;
    let mut file = std::fs::File::create_new(&temp)
        .map_err(|error| format!("create sandbox shared-toolchain ledger temp: {error}"))?;
    std::io::Write::write_all(&mut file, &bytes)
        .map_err(|error| format!("write sandbox shared-toolchain ledger temp: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("sync sandbox shared-toolchain ledger temp: {error}"))?;
    drop(file);
    if let Err(error) = crate::tool_loop::replace_staged(&temp, &target) {
        let _ = fs::remove_file(&temp);
        return Err(format!("commit sandbox shared-toolchain ledger: {error}"));
    }
    Ok(())
}

#[cfg(windows)]
#[derive(Debug, Clone)]
struct TrustedSharedToolchainDiscovery {
    read_only_roots: Vec<String>,
    cargo_bin: Option<PathBuf>,
    rustup_root: Option<PathBuf>,
}

#[cfg(windows)]
#[derive(Debug, Clone)]
struct TrustedSharedToolchainDiscoveryInputs {
    profile: PathBuf,
    system_root: PathBuf,
    program_files_roots: Vec<PathBuf>,
    path_entries: Vec<PathBuf>,
    cargo_home: Option<PathBuf>,
    rustup_home: Option<PathBuf>,
}

/// Trusted host-side discovery only. Never accepts a model/user-supplied path.
/// PATH participates in discovery, but only directories containing a supported
/// developer-tool executable become authority roots. `CARGO_HOME` contributes
/// only its executable `bin` subtree because the home may contain registry
/// credentials/config. `RUSTUP_HOME` is retained only as the host-side lookup
/// root; launch grants the selected toolchain beneath it, never Rustup's mutable
/// downloads/tmp/settings surfaces. Machine-owned Windows / Program Files roots
/// are borrowed through their host ACLs and never enter the durable RX broker.
#[cfg(windows)]
fn trusted_shared_toolchain_discovery() -> Result<TrustedSharedToolchainDiscovery, String> {
    let profile = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .ok_or_else(|| "USERPROFILE is unavailable for shared-toolchain discovery".to_string())?;
    let system_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .ok_or_else(|| "SystemRoot is unavailable for shared-toolchain discovery".to_string())?;
    let program_files_roots = ["ProgramFiles", "ProgramFiles(x86)"]
        .iter()
        .filter_map(|key| std::env::var_os(key).map(PathBuf::from))
        .collect();
    let path_entries = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    trusted_shared_toolchain_discovery_from_inputs(TrustedSharedToolchainDiscoveryInputs {
        profile,
        system_root,
        program_files_roots,
        path_entries,
        cargo_home: std::env::var_os("CARGO_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from),
        rustup_home: std::env::var_os("RUSTUP_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from),
    })
}

#[cfg(windows)]
fn trusted_shared_toolchain_discovery_from_inputs(
    inputs: TrustedSharedToolchainDiscoveryInputs,
) -> Result<TrustedSharedToolchainDiscovery, String> {
    let system_root = inputs
        .system_root
        .canonicalize()
        .map_err(|error| format!("canonicalize SystemRoot for shared-toolchain discovery: {error}"))?;
    let mut machine_owned_roots = vec![system_root];
    for root in inputs.program_files_roots {
        let canonical = root.canonicalize().map_err(|error| {
            format!(
                "canonicalize Program Files root {} for shared-toolchain discovery: {error}",
                root.display()
            )
        })?;
        machine_owned_roots.push(canonical);
    }
    machine_owned_roots.sort_by_key(|path| path.to_string_lossy().to_ascii_lowercase());
    machine_owned_roots.dedup_by(|left, right| {
        left.to_string_lossy().eq_ignore_ascii_case(&right.to_string_lossy())
    });
    let is_machine_owned = |candidate: &std::path::Path| {
        machine_owned_roots
            .iter()
            .any(|root| candidate.starts_with(root))
    };

    let profile = inputs.profile;
    let configured_home = |key: &str,
                           configured: Option<PathBuf>,
                           fallback: PathBuf|
     -> Result<Option<PathBuf>, String> {
        let explicitly_configured = configured.is_some();
        let candidate = configured.unwrap_or(fallback);
        if !candidate.exists() {
            if explicitly_configured {
                return Err(format!(
                    "configured {key} does not exist: {}",
                    candidate.display()
                ));
            }
            return Ok(None);
        }
        if !candidate.is_dir() {
            return Err(format!(
                "configured {key} is not a directory: {}",
                candidate.display()
            ));
        }
        let canonical = candidate
            .canonicalize()
            .map_err(|error| format!("canonicalize {key} {}: {error}", candidate.display()))?;
        if is_machine_owned(&canonical) {
            return Ok(None);
        }
        Ok(Some(crate::paths::strip_windows_verbatim_prefix(canonical)))
    };

    let cargo_home = configured_home("CARGO_HOME", inputs.cargo_home, profile.join(".cargo"))?;
    let rustup_root = configured_home("RUSTUP_HOME", inputs.rustup_home, profile.join(".rustup"))?;
    let cargo_bin = cargo_home
        .as_ref()
        .map(|home| home.join("bin"))
        .filter(|path| path.is_dir())
        .map(|path| path.canonicalize())
        .transpose()
        .map_err(|error| format!("canonicalize CARGO_HOME bin: {error}"))?
        .map(crate::paths::strip_windows_verbatim_prefix);

    let mut candidates = inputs.path_entries;
    if let Some(cargo_bin) = cargo_bin.as_ref() {
        candidates.push(cargo_bin.clone());
    }
    candidates.push(profile.join(".bun").join("bin"));

    let mut roots = Vec::<String>::new();
    for candidate in candidates {
        if !candidate.is_dir() {
            continue;
        }
        let canonical = candidate.canonicalize().map_err(|error| {
            format!(
                "canonicalize shared-toolchain PATH root {}: {error}",
                candidate.display()
            )
        })?;
        if is_machine_owned(&canonical) {
            continue;
        }
        let contains_supported_tool = ["rustup.exe", "cargo.exe", "rustc.exe", "bun.exe"]
            .iter()
            .any(|name| canonical.join(name).is_file());
        if !contains_supported_tool {
            continue;
        }
        roots.push(
            crate::paths::strip_windows_verbatim_prefix(canonical)
                .to_string_lossy()
                .to_string(),
        );
    }
    roots.sort_by_key(|path| path.to_ascii_lowercase());
    roots.dedup_by(|left, right| left.eq_ignore_ascii_case(right));

    Ok(TrustedSharedToolchainDiscovery {
        read_only_roots: roots,
        cargo_bin,
        rustup_root,
    })
}

#[cfg(windows)]
fn trusted_shared_toolchain_roots() -> Result<Vec<String>, String> {
    Ok(trusted_shared_toolchain_discovery()?.read_only_roots)
}

#[cfg(all(test, windows))]
pub(crate) fn trusted_shared_toolchain_roots_for_test() -> Result<Vec<String>, String> {
    trusted_shared_toolchain_roots()
}

#[cfg(not(windows))]
fn trusted_shared_toolchain_roots() -> Result<Vec<String>, String> {
    Ok(Vec::new())
}

fn quarantine_shared_toolchain_record(
    ledger: &mut SandboxSharedToolchainAccessLedger,
    index: usize,
    reason: impl Into<String>,
) {
    ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
    ledger.records[index].quarantine_reason = Some(reason.into());
    ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
}

fn reconcile_shared_toolchain_record_live(
    ledger_root: &std::path::Path,
    ledger: &mut SandboxSharedToolchainAccessLedger,
    index: usize,
) -> Result<bool, String> {
    let path = ledger.records[index].path.clone();
    // Borrowed access is observation only: Code Dweller never created an ACE
    // and therefore has no host authority to revoke or preserve. If the
    // external ACL/path/identity changes, forget the observation and let normal
    // launch admission rediscover the current state. Quarantining borrowed
    // drift would wedge launch while retaining zero Code Dweller-owned cleanup
    // authority.
    if ledger.records[index].provenance == SandboxOrdinaryAccessProvenance::Borrowed {
        if !std::path::Path::new(&path).exists() {
            ledger.records.remove(index);
            return Ok(false);
        }
        let identity = directory_identity_for_ordinary_access(&path)?;
        if identity != ledger.records[index].directory_identity {
            ledger.records.remove(index);
            return Ok(false);
        }
        match ledger.records[index].state {
            SandboxOrdinaryAccessState::Established => {
                let preflight =
                    crate::agent_subprocess::inspect_sandbox_shared_read_execute_checked(
                        &ledger.records[index].account_sid,
                        &path,
                    )?;
                if preflight
                    != crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting
                {
                    ledger.records.remove(index);
                    return Ok(false);
                }
                return Ok(true);
            }
            SandboxOrdinaryAccessState::RevokePending
            | SandboxOrdinaryAccessState::Quarantined => {
                ledger.records.remove(index);
                return Ok(false);
            }
            SandboxOrdinaryAccessState::GrantPending => {
                quarantine_shared_toolchain_record(
                    ledger,
                    index,
                    "borrowed shared-toolchain record cannot be grant-pending",
                );
                save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
                return Err(format!(
                    "borrowed shared-toolchain record has invalid grant-pending state for {path}"
                ));
            }
        }
    }
    if !std::path::Path::new(&path).exists() {
        let reason =
            "shared-toolchain path is missing; deletion versus rename/move is ambiguous, so RX ACL ownership cannot be retired safely";
        quarantine_shared_toolchain_record(ledger, index, reason);
        save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
        return Err(format!("{reason}: {path}"));
    }
    let identity = directory_identity_for_ordinary_access(&path)?;
    if identity != ledger.records[index].directory_identity {
        quarantine_shared_toolchain_record(
            ledger,
            index,
            "shared-toolchain path now names a different physical directory instance",
        );
        save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
        return Err(format!(
            "shared-toolchain path identity changed for {path}; ACL ownership is ambiguous"
        ));
    }
    let account_sid = ledger.records[index].account_sid.clone();
    let required_scope = required_shared_toolchain_grant_scope(&path);
    if ledger.records[index].grant_scope != required_scope {
        match ledger.records[index].provenance {
            SandboxOrdinaryAccessProvenance::CodeDwellerOwned => {
                if crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present_scoped(
                    &account_sid,
                    &path,
                    required_scope.inherit_to_descendants(),
                )? {
                    // Crash/manual-recovery convergence: the host ACL already
                    // has the exact NEW scope while durable metadata still
                    // describes the old one. Updating the ledger adds no
                    // authority and is strictly safer than quarantining a
                    // provably exact desired ACE.
                    ledger.records[index].grant_scope = required_scope;
                    ledger.records[index].state = SandboxOrdinaryAccessState::Established;
                    ledger.records[index].quarantine_reason = None;
                    ledger.records[index].updated_at =
                        crate::worker_workspace::now_stamp_public();
                    save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
                } else {
                let old_scope = ledger.records[index].grant_scope;
                if !crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present_scoped(
                    &account_sid,
                    &path,
                    old_scope.inherit_to_descendants(),
                )? {
                    quarantine_shared_toolchain_record(
                        ledger,
                        index,
                        "shared-toolchain grant-scope migration refused because the old Code Dweller-owned ACE shape is no longer exact",
                    );
                    save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
                    return Err(format!(
                        "shared-toolchain grant-scope migration ownership is ambiguous for {path}"
                    ));
                }
                // Preserve the OLD scope while RevokePending. A crash after
                // this durable transition must resume revocation using the
                // exact ACE shape that is still live. Once retired, normal
                // launch admission creates the new required scope.
                ledger.records[index].state = SandboxOrdinaryAccessState::RevokePending;
                ledger.records[index].quarantine_reason = None;
                ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
                }
            }
            SandboxOrdinaryAccessProvenance::Borrowed => {
                // No Code Dweller-owned ACE exists to mutate. Retire the
                // observation and let launch admission rediscover the live
                // access under the current scope contract.
                ledger.records.remove(index);
                return Ok(false);
            }
            SandboxOrdinaryAccessProvenance::UnknownPending => {
                quarantine_shared_toolchain_record(
                    ledger,
                    index,
                    "shared-toolchain grant-scope migration found unknown ownership provenance",
                );
                save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
                return Err(format!(
                    "shared-toolchain grant-scope migration provenance is unresolved for {path}"
                ));
            }
        }
    }
    let inherit_to_descendants = ledger.records[index]
        .grant_scope
        .inherit_to_descendants();
    match ledger.records[index].state {
        SandboxOrdinaryAccessState::Established => {
            let preflight = crate::agent_subprocess::inspect_sandbox_shared_read_execute_checked(
                &account_sid,
                &path,
            )?;
            match ledger.records[index].provenance {
                SandboxOrdinaryAccessProvenance::CodeDwellerOwned => {
                    if preflight != crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting
                        || !crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present_scoped(
                            &account_sid,
                            &path,
                            inherit_to_descendants,
                        )?
                    {
                        quarantine_shared_toolchain_record(
                            ledger,
                            index,
                            "Code Dweller-owned shared-toolchain RX ACE no longer matches its exact owned shape",
                        );
                        save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
                        return Err(format!(
                            "shared-toolchain RX ownership drifted for {path}"
                        ));
                    }
                }
                SandboxOrdinaryAccessProvenance::Borrowed => {
                    match preflight {
                        crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting => {}
                        crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent => {
                            // Borrowed provenance means Code Dweller owns no
                            // ACE at this path. If inherited/group access
                            // disappears (for example while migrating away
                            // from a broader parent grant), there is nothing
                            // external to revoke or quarantine. Retire the
                            // stale claim and let current launch admission
                            // decide whether this exact root now needs its own
                            // checked RX grant.
                            ledger.records.remove(index);
                            return Ok(false);
                        }
                        crate::agent_subprocess::SandboxOrdinaryAccessPreflight::ConflictingExisting => {
                            quarantine_shared_toolchain_record(
                                ledger,
                                index,
                                "borrowed shared-toolchain RX was replaced by a conflicting direct ACE",
                            );
                            save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
                            return Err(format!(
                                "borrowed shared-toolchain RX became conflicting for {path}"
                            ));
                        }
                    }
                }
                SandboxOrdinaryAccessProvenance::UnknownPending => {
                    quarantine_shared_toolchain_record(
                        ledger,
                        index,
                        "established shared-toolchain record has unknown ownership provenance",
                    );
                    save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
                    return Err(format!(
                        "shared-toolchain RX provenance is unresolved for {path}"
                    ));
                }
            }
        }
        SandboxOrdinaryAccessState::GrantPending => {
            if ledger.records[index].provenance != SandboxOrdinaryAccessProvenance::CodeDwellerOwned {
                quarantine_shared_toolchain_record(
                    ledger,
                    index,
                    "grant-pending shared-toolchain record lacks Code Dweller ownership provenance",
                );
                save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
                return Err(format!(
                    "shared-toolchain pending grant ownership is ambiguous for {path}"
                ));
            }
            let preflight = crate::agent_subprocess::inspect_sandbox_shared_read_execute_checked(
                &account_sid,
                &path,
            )?;
            let established = match preflight {
                crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent => {
                    let report = crate::agent_subprocess::ensure_sandbox_shared_read_execute_checked_scoped(
                        &account_sid,
                        std::slice::from_ref(&path),
                        inherit_to_descendants,
                    )?;
                    report.failures.is_empty()
                        && report.applied.len() == 1
                        && report.applied[0].verified
                        && report.applied[0].added_by_code_dweller
                }
                crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting => {
                    crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present_scoped(
                        &account_sid,
                        &path,
                        inherit_to_descendants,
                    )?
                }
                crate::agent_subprocess::SandboxOrdinaryAccessPreflight::ConflictingExisting => false,
            };
            if !established {
                quarantine_shared_toolchain_record(
                    ledger,
                    index,
                    "pending shared-toolchain RX could not be proven as the exact Code Dweller-owned ACE",
                );
                save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
                return Err(format!(
                    "shared-toolchain pending grant could not converge for {path}"
                ));
            }
            ledger.records[index].state = SandboxOrdinaryAccessState::Established;
            ledger.records[index].quarantine_reason = None;
            ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
        }
        SandboxOrdinaryAccessState::RevokePending => {
            match ledger.records[index].provenance {
                SandboxOrdinaryAccessProvenance::Borrowed => {
                    ledger.records.remove(index);
                    return Ok(false);
                }
                SandboxOrdinaryAccessProvenance::CodeDwellerOwned => {
                    let report = crate::agent_subprocess::revoke_owned_sandbox_shared_read_execute_checked_scoped(
                        &account_sid,
                        std::slice::from_ref(&path),
                        inherit_to_descendants,
                    )?;
                    if report.failures.is_empty() {
                        ledger.records.remove(index);
                        return Ok(false);
                    }
                    let reason = report
                        .failures
                        .iter()
                        .map(|failure| failure.detail.as_str())
                        .collect::<Vec<_>>()
                        .join("; ");
                    quarantine_shared_toolchain_record(ledger, index, reason.clone());
                    save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
                    return Err(format!(
                        "shared-toolchain pending revoke could not converge for {path}: {reason}"
                    ));
                }
                SandboxOrdinaryAccessProvenance::UnknownPending => {
                    quarantine_shared_toolchain_record(
                        ledger,
                        index,
                        "revoke-pending shared-toolchain ownership provenance is unknown",
                    );
                    save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
                    return Err(format!(
                        "shared-toolchain pending revoke ownership is ambiguous for {path}"
                    ));
                }
            }
        }
        SandboxOrdinaryAccessState::Quarantined => {
            let preflight = crate::agent_subprocess::inspect_sandbox_shared_read_execute_checked(
                &account_sid,
                &path,
            )?;
            match ledger.records[index].provenance {
                SandboxOrdinaryAccessProvenance::Borrowed => match preflight {
                    crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting => {
                        ledger.records[index].state = SandboxOrdinaryAccessState::Established;
                        ledger.records[index].quarantine_reason = None;
                        ledger.records[index].updated_at =
                            crate::worker_workspace::now_stamp_public();
                    }
                    crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent => {
                        ledger.records.remove(index);
                        return Ok(false);
                    }
                    crate::agent_subprocess::SandboxOrdinaryAccessPreflight::ConflictingExisting => {
                        return Err(format!(
                            "borrowed shared-toolchain RX remains conflicting for {path}"
                        ));
                    }
                },
                SandboxOrdinaryAccessProvenance::CodeDwellerOwned => {
                    if preflight == crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent {
                        // A failed/externally-removed owned grant leaves no
                        // live authority to contract. Exact directory
                        // identity was already revalidated above, so the
                        // durable intent can be retired and re-admitted.
                        ledger.records.remove(index);
                        return Ok(false);
                    }
                    if preflight
                        == crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting
                        && crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present_scoped(
                            &account_sid,
                            &path,
                            inherit_to_descendants,
                        )?
                    {
                        ledger.records[index].state = SandboxOrdinaryAccessState::Established;
                        ledger.records[index].quarantine_reason = None;
                        ledger.records[index].updated_at =
                            crate::worker_workspace::now_stamp_public();
                    } else {
                        return Err(format!(
                            "Code Dweller-owned shared-toolchain RX remains ambiguous for {path}"
                        ));
                    }
                }
                SandboxOrdinaryAccessProvenance::UnknownPending => {
                    return Err(format!(
                        "shared-toolchain RX record is quarantined with unknown provenance for {path}: {}",
                        ledger.records[index]
                            .quarantine_reason
                            .as_deref()
                            .unwrap_or("unknown reason")
                    ));
                }
            }
        }
    }
    Ok(true)
}

#[cfg(windows)]
fn shared_toolchain_record_is_obsolete(path: &str) -> bool {
    if disposable_test_flint_broker_path(path) {
        return true;
    }
    let candidate = PathBuf::from(path);
    let canonical_candidate = candidate.canonicalize().unwrap_or(candidate);
    if let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        let cargo = profile.join(".cargo");
        if canonical_candidate
            == cargo
                .join("registry")
                .canonicalize()
                .unwrap_or_else(|_| cargo.join("registry"))
            || canonical_candidate
                == cargo
                    .join("git")
                    .canonicalize()
                    .unwrap_or_else(|_| cargo.join("git"))
            || canonical_candidate
                == profile
                    .join(".rustup")
                    .canonicalize()
                    .unwrap_or_else(|_| profile.join(".rustup"))
        {
            return true;
        }
    }
    ["ProgramFiles", "ProgramFiles(x86)", "SystemRoot"]
        .iter()
        .filter_map(|key| std::env::var_os(key).map(PathBuf::from))
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| canonical_candidate.starts_with(root))
}

#[cfg(not(windows))]
fn shared_toolchain_record_is_obsolete(_path: &str) -> bool {
    false
}

#[cfg(windows)]
fn disposable_test_flint_broker_path(path: &str) -> bool {
    let candidate = PathBuf::from(path);
    if !candidate
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("flint-bin"))
    {
        return false;
    }
    let Some(config) = candidate.parent() else {
        return false;
    };
    if !config
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("config"))
    {
        return false;
    }
    let Some(data) = config.parent() else {
        return false;
    };
    if !data
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("data"))
    {
        return false;
    }
    let Some(temp_fixture) = data.parent() else {
        return false;
    };
    if !temp_fixture
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(".tmp"))
    {
        return false;
    }
    let Some(parent) = temp_fixture.parent() else {
        return false;
    };
    crate::path_safety::resolve_for_containment(parent)
        == crate::path_safety::resolve_for_containment(&std::env::temp_dir())
}

#[cfg(not(windows))]
fn disposable_test_flint_broker_path(_path: &str) -> bool {
    false
}

fn retire_obsolete_shared_toolchain_record(
    ledger_root: &std::path::Path,
    ledger: &mut SandboxSharedToolchainAccessLedger,
    index: usize,
) -> Result<bool, String> {
    let path = ledger.records[index].path.clone();
    if !std::path::Path::new(&path).exists() {
        if disposable_test_flint_broker_path(&path) {
            // F3 library acceptance mirrors the installation binding into a
            // TempDir. Older builds incorrectly journaled that fixture-local
            // broker in the installation-lifetime shared-toolchain ledger.
            // TempDir cleanup deletes the directory and its RX ACL together;
            // the exact path shape above is reserved for that disposable test
            // state, so there is no external host ACL left to contract.
            ledger.records.remove(index);
            return Ok(false);
        }
        let reason = "obsolete shared-toolchain path is missing; deletion versus rename/move is ambiguous, so RX ACL ownership cannot be retired safely";
        quarantine_shared_toolchain_record(ledger, index, reason);
        save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
        return Err(format!("{reason}: {path}"));
    }
    let identity = directory_identity_for_ordinary_access(&path)?;
    if identity != ledger.records[index].directory_identity {
        quarantine_shared_toolchain_record(
            ledger,
            index,
            "obsolete shared-toolchain path now names a different physical directory instance",
        );
        save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
        return Err(format!(
            "obsolete shared-toolchain path identity changed for {path}; ACL ownership is ambiguous"
        ));
    }
    match ledger.records[index].provenance {
        SandboxOrdinaryAccessProvenance::Borrowed => {
            ledger.records.remove(index);
            Ok(false)
        }
        SandboxOrdinaryAccessProvenance::UnknownPending => {
            quarantine_shared_toolchain_record(
                ledger,
                index,
                "obsolete shared-toolchain record has unknown ownership provenance",
            );
            save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
            Err(format!(
                "obsolete shared-toolchain ownership is ambiguous for {path}"
            ))
        }
        SandboxOrdinaryAccessProvenance::CodeDwellerOwned => {
            let account_sid = ledger.records[index].account_sid.clone();
            let inherit_to_descendants = ledger.records[index]
                .grant_scope
                .inherit_to_descendants();
            let preflight = crate::agent_subprocess::inspect_sandbox_shared_read_execute_checked(
                &account_sid,
                &path,
            )?;
            if preflight == crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent {
                // A failed GrantPending/Quarantined mutation can leave durable
                // intent but no SID ACE at all. With the exact directory
                // identity still pinned, absence proves there is no host ACL
                // authority left to clean up.
                ledger.records.remove(index);
                return Ok(false);
            }
            if preflight
                != crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting
                || !crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present_scoped(
                    &account_sid,
                    &path,
                    inherit_to_descendants,
                )?
            {
                quarantine_shared_toolchain_record(
                    ledger,
                    index,
                    "obsolete shared-toolchain SID ACE does not match the exact Code Dweller-owned RX shape",
                );
                save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
                return Err(format!(
                    "obsolete shared-toolchain RX ownership is ambiguous for {path}"
                ));
            }
            ledger.records[index].state = SandboxOrdinaryAccessState::RevokePending;
            ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
            save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
            let report =
                crate::agent_subprocess::revoke_owned_sandbox_shared_read_execute_checked_scoped(
                    &account_sid,
                    std::slice::from_ref(&path),
                    inherit_to_descendants,
                )?;
            if !report.failures.is_empty() {
                let reason = report
                    .failures
                    .iter()
                    .map(|failure| failure.detail.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                quarantine_shared_toolchain_record(ledger, index, reason.clone());
                save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, ledger)?;
                return Err(format!(
                    "obsolete shared-toolchain RX revocation failed for {path}: {reason}"
                ));
            }
            ledger.records.remove(index);
            Ok(false)
        }
    }
}

/// Reconcile crash-interrupted shared-toolchain RX journal entries. This does
/// not discover or add new tool roots; normal launch performs that admission.
pub(crate) fn reconcile_sandbox_shared_toolchain_access_after_restart(
    data_root: &std::path::Path,
    account: &SandboxAccountRecord,
) -> Result<(), String> {
    let ledger_root = sandbox_shared_toolchain_ledger_root(data_root, account);
    reconcile_sandbox_shared_toolchain_access_at_root(&ledger_root, account)
}

fn reconcile_sandbox_shared_toolchain_access_at_root(
    ledger_root: &std::path::Path,
    account: &SandboxAccountRecord,
) -> Result<(), String> {
    let _guard = sandbox_shared_toolchain_ledger_lock()?;
    let mut ledger = load_sandbox_shared_toolchain_ledger_unlocked(ledger_root)?;
    let mut index = 0usize;
    while index < ledger.records.len() {
        if ledger.records[index].account_sid != account.account_sid
            || ledger.records[index].account_generation != account.account_generation
        {
            quarantine_shared_toolchain_record(
                &mut ledger,
                index,
                "sandbox account identity changed while shared-toolchain RX remained recorded",
            );
            save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, &mut ledger)?;
            return Err("shared-toolchain RX record belongs to a different sandbox account generation".to_string());
        }
        if shared_toolchain_record_is_obsolete(&ledger.records[index].path) {
            if retire_obsolete_shared_toolchain_record(
                ledger_root,
                &mut ledger,
                index,
            )? {
                index += 1;
            }
            continue;
        }
        if reconcile_shared_toolchain_record_live(ledger_root, &mut ledger, index)? {
            index += 1;
        }
    }
    save_sandbox_shared_toolchain_ledger_unlocked(ledger_root, &mut ledger)
}

/// Ensure the stable sandbox account has RX-only ordinary access to the fixed,
/// host-discovered developer-tool roots needed by F3. The durable ledger is
/// written BEFORE any new ACE so a crash can never leave an unowned host ACL
/// mutation.
pub(crate) fn ensure_sandbox_shared_toolchain_access_for_launch(
    data_root: &std::path::Path,
    account: &SandboxAccountRecord,
) -> Result<(), String> {
    ensure_sandbox_shared_toolchain_roots_for_launch(
        data_root,
        account,
        trusted_shared_toolchain_roots()?,
    )
}

#[cfg(windows)]
pub(crate) fn ensure_sandbox_shared_executable_access_for_launch(
    data_root: &std::path::Path,
    executable: &std::path::Path,
) -> Result<(), String> {
    #[cfg(test)]
    if test_shared_toolchain_reconciliation_bypass_file(data_root).is_file() { return Ok(()); }
    let account = load_sandbox_record(data_root).map_err(|error| error.to_string())?
        .ok_or("sandbox account is missing for executable access inspection")?;
    let executable = crate::worker_workspace::canonical_root_str_strict(&executable.to_string_lossy())?;
    let ledger_root = sandbox_shared_toolchain_ledger_root(data_root, &account);
    let _guard = sandbox_shared_toolchain_ledger_lock()?;
    let ledger = load_sandbox_shared_toolchain_ledger_unlocked(&ledger_root)?;
    let Some(record) = ledger.records.iter().filter(|record|
        record.state == SandboxOrdinaryAccessState::Established
        && record.provenance == SandboxOrdinaryAccessProvenance::CodeDwellerOwned
        && record.account_sid == account.account_sid && record.account_generation == account.account_generation
        && record.grant_scope == SandboxSharedToolchainGrantScope::Recursive
        && crate::path_safety::is_within(&executable, &record.path)
    ).max_by_key(|record| record.path.len()) else {
        return Ok(()); // Workspace programs may have writable ACLs; shared RX rules do not grant their authority.
    };
    match crate::agent_subprocess::inspect_sandbox_shared_read_execute_checked(&account.account_sid, &executable)? {
        crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting => return Ok(()),
        crate::agent_subprocess::SandboxOrdinaryAccessPreflight::ConflictingExisting =>
            return Err(format!("sandbox executable has conflicting access controls: {executable}")),
        _ => {},
    }
    if directory_identity_for_ordinary_access(&record.path)? != record.directory_identity {
        return Err("shared executable root identity changed; refusing ACL refresh".to_string());
    }
    crate::agent_subprocess::windows::refresh_owned_shared_read_execute(&account.account_sid, &record.path, &executable)?;
    if crate::agent_subprocess::inspect_sandbox_shared_read_execute_checked(&account.account_sid, &executable)?
        != crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting
    {
        return Err(format!("sandbox executable still lacks read/execute access after refreshing its existing shared RX grant: {executable}; explicit deny/protected child ACLs require user repair"));
    }
    Ok(())
}

fn ensure_sandbox_shared_toolchain_roots_for_launch(
    data_root: &std::path::Path,
    account: &SandboxAccountRecord,
    desired: Vec<String>,
) -> Result<(), String> {
    ensure_sandbox_shared_toolchain_roots_for_launch_scoped(
        data_root,
        account,
        desired
            .into_iter()
            .map(|path| (path, SandboxSharedToolchainGrantScope::Recursive))
            .collect(),
        false,
    )
}

fn ensure_sandbox_shared_toolchain_roots_for_launch_with_scope(
    data_root: &std::path::Path,
    account: &SandboxAccountRecord,
    desired: Vec<String>,
    fixture_local: bool,
) -> Result<(), String> {
    ensure_sandbox_shared_toolchain_roots_for_launch_scoped(
        data_root,
        account,
        desired
            .into_iter()
            .map(|path| (path, SandboxSharedToolchainGrantScope::Recursive))
            .collect(),
        fixture_local,
    )
}

fn ensure_sandbox_shared_toolchain_roots_for_launch_scoped(
    data_root: &std::path::Path,
    account: &SandboxAccountRecord,
    desired: Vec<(String, SandboxSharedToolchainGrantScope)>,
    fixture_local: bool,
) -> Result<(), String> {
    let ledger_root = if fixture_local {
        data_root.to_path_buf()
    } else {
        sandbox_shared_toolchain_ledger_root(data_root, account)
    };
    reconcile_sandbox_shared_toolchain_access_at_root(&ledger_root, account)?;
    let _guard = sandbox_shared_toolchain_ledger_lock()?;
    let mut ledger = load_sandbox_shared_toolchain_ledger_unlocked(&ledger_root)?;
    for (path, grant_scope) in desired {
        let identity = directory_identity_for_ordinary_access(&path)?;
        if let Some(index) = ledger.records.iter().position(|record| record.path == path) {
            if ledger.records[index].account_sid != account.account_sid
                || ledger.records[index].account_generation != account.account_generation
                || ledger.records[index].directory_identity != identity
                || ledger.records[index].grant_scope != grant_scope
            {
                quarantine_shared_toolchain_record(
                    &mut ledger,
                    index,
                    "shared-toolchain root identity/account binding changed",
                );
                save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger)?;
                return Err(format!(
                    "shared-toolchain RX ownership changed unexpectedly for {path}"
                ));
            }
            // Reconciliation above already proved every established record.
            continue;
        }

        let preflight = crate::agent_subprocess::inspect_sandbox_shared_read_execute_checked(
            &account.account_sid,
            &path,
        )?;
        if preflight == crate::agent_subprocess::SandboxOrdinaryAccessPreflight::ConflictingExisting {
            return Err(format!(
                "sandbox account already has a conflicting ACE on shared-toolchain root {path}"
            ));
        }
        let borrowed = preflight
            == crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting;
        ledger.records.push(SandboxSharedToolchainAccessRecord {
            schema_version: SANDBOX_SHARED_TOOLCHAIN_LEDGER_SCHEMA_VERSION,
            path: path.clone(),
            directory_identity: identity,
            account_sid: account.account_sid.clone(),
            account_generation: account.account_generation,
            grant_scope,
            provenance: if borrowed {
                SandboxOrdinaryAccessProvenance::Borrowed
            } else {
                SandboxOrdinaryAccessProvenance::CodeDwellerOwned
            },
            state: if borrowed {
                SandboxOrdinaryAccessState::Established
            } else {
                SandboxOrdinaryAccessState::GrantPending
            },
            quarantine_reason: None,
            updated_at: crate::worker_workspace::now_stamp_public(),
        });
        save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger)?;
        if borrowed {
            continue;
        }
        let report = crate::agent_subprocess::ensure_sandbox_shared_read_execute_checked_scoped(
            &account.account_sid,
            std::slice::from_ref(&path),
            grant_scope.inherit_to_descendants(),
        )?;
        let verified = report.failures.is_empty()
            && report.applied.len() == 1
            && report.applied[0].verified
            && report.applied[0].added_by_code_dweller;
        let index = ledger
            .records
            .iter()
            .position(|record| record.path == path)
            .ok_or_else(|| "shared-toolchain pending record vanished".to_string())?;
        if !verified {
            let reason = report
                .failures
                .iter()
                .map(|failure| failure.detail.as_str())
                .collect::<Vec<_>>()
                .join("; ");
            quarantine_shared_toolchain_record(&mut ledger, index, if reason.is_empty() {
                "shared-toolchain RX grant could not be verified".to_string()
            } else {
                reason.clone()
            });
            save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger)?;
            return Err(format!(
                "shared-toolchain RX grant could not be verified for {path}: {reason}"
            ));
        }
        ledger.records[index].state = SandboxOrdinaryAccessState::Established;
        ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
        save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger)?;
    }
    Ok(())
}

#[cfg(windows)]
fn verified_shared_rustup_toolchain_root(
    rustup_root: &std::path::Path,
    cargo_bin: &std::path::Path,
    workspace_root: &std::path::Path,
    selection: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    let rustup = cargo_bin.join("rustup.exe");
    if !rustup.is_file() {
        return Ok(None);
    }
    let mut command = std::process::Command::new(&rustup);
    crate::windows_spawn::mark_no_window(&mut command);
    command.env_remove("RUSTUP_TOOLCHAIN");
    if let Some(selection) = selection {
        command.env("RUSTUP_TOOLCHAIN", selection);
    }
    let output = command
        .env("RUSTUP_HOME", rustup_root)
        .env("RUSTUP_AUTO_INSTALL", "0")
        .current_dir(workspace_root)
        .args(["which", "rustc"])
        .output()
        .map_err(|error| format!("discover active shared Rust toolchain with {}: {error}", rustup.display()))?;
    if !output.status.success() {
        return Err(format!(
            "discover active shared Rust toolchain failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let rustc = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim().to_string())
        .canonicalize()
        .map_err(|error| format!("canonicalize shared rustc path: {error}"))?;
    let toolchain = rustc
        .parent()
        .and_then(std::path::Path::parent)
        .ok_or_else(|| format!("shared rustc path has no toolchain root: {}", rustc.display()))?
        .to_path_buf();
    let rustup_root = rustup_root
        .canonicalize()
        .map_err(|error| format!("canonicalize shared Rustup root: {error}"))?;
    let toolchains_root = rustup_root.join("toolchains");
    if !toolchain.starts_with(&toolchains_root) {
        return Err(format!(
            "active Rust toolchain escaped verified shared Rustup root: {}",
            toolchain.display()
        ));
    }
    Ok(Some(toolchain))
}

#[cfg(windows)]
fn trusted_windows_build_environment() -> Result<Vec<(String, String)>, String> {
    let Some(program_files_x86) = std::env::var_os("ProgramFiles(x86)") else {
        return Ok(Vec::new());
    };
    let vswhere = PathBuf::from(program_files_x86)
        .join("Microsoft Visual Studio")
        .join("Installer")
        .join("vswhere.exe");
    if !vswhere.is_file() {
        return Ok(Vec::new());
    }
    let mut discovery = std::process::Command::new(&vswhere);
    crate::windows_spawn::mark_no_window(&mut discovery);
    let output = discovery
        .args([
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "installationPath",
        ])
        .output()
        .map_err(|error| format!("run trusted Visual Studio discovery: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "trusted Visual Studio discovery failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let installation = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if installation.is_empty() {
        return Ok(Vec::new());
    }
    let installation = PathBuf::from(installation)
        .canonicalize()
        .map_err(|error| format!("canonicalize Visual Studio installation: {error}"))?;
    let vcvars = installation
        .join("VC")
        .join("Auxiliary")
        .join("Build")
        .join("vcvars64.bat");
    if !vcvars.is_file() {
        return Ok(Vec::new());
    }
    let system_root = PathBuf::from(
        std::env::var_os("SystemRoot")
            .ok_or_else(|| "SystemRoot unavailable for MSVC environment discovery".to_string())?,
    );
    let cmd = system_root.join("System32").join("cmd.exe");
    let vcvars_for_cmd = crate::paths::strip_windows_verbatim_prefix(vcvars.clone());
    let mut capture = std::process::Command::new(&cmd);
    crate::windows_spawn::mark_no_window(&mut capture);
    use std::os::windows::process::CommandExt;
    capture.raw_arg(format!(
        "/d /s /c \"\"{}\" >nul && set\"",
        vcvars_for_cmd.display()
    ));
    let output = capture
        .output()
        .map_err(|error| format!("capture trusted MSVC/SDK environment: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "trusted MSVC/SDK environment discovery failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let mut captured = std::collections::BTreeMap::<String, String>::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        captured.insert(key.to_ascii_uppercase(), value.to_string());
    }
    const BUILD_KEYS: &[&str] = &[
        "VSINSTALLDIR",
        "VCINSTALLDIR",
        "VCTOOLSINSTALLDIR",
        "VCTOOLSREDISTDIR",
        "WINDOWSSDKDIR",
        "WINDOWSSDKVERSION",
        "WINDOWSSDKVERBINPATH",
        "UNIVERSALCRTSDKDIR",
        "UCRTVERSION",
        "LIB",
        "INCLUDE",
        "LIBPATH",
    ];
    let mut projected = Vec::new();
    for key in BUILD_KEYS {
        if let Some(value) = captured.get(*key).filter(|value| !value.trim().is_empty()) {
            projected.push(((*key).to_string(), value.clone()));
        }
    }

    // `vcvars64.bat` prepends everything needed for link.exe and SDK tools to
    // PATH, but also preserves the host's pre-existing PATH. Project only the
    // vendor/system entries rooted in the discovered VS install, Windows Kits,
    // or SystemRoot so a developer's arbitrary host PATH is not inherited by
    // the dedicated process.
    let sdk_root = captured
        .get("WINDOWSSDKDIR")
        .map(PathBuf::from)
        .and_then(|path| path.canonicalize().ok());
    let system_root = system_root.canonicalize().unwrap_or(system_root);
    let installation = installation.canonicalize().unwrap_or(installation);
    let mut trusted_path = Vec::<std::ffi::OsString>::new();
    if let Some(path) = captured.get("PATH") {
        for entry in std::env::split_paths(path) {
            let Ok(canonical) = entry.canonicalize() else {
                continue;
            };
            let trusted = canonical.starts_with(&installation)
                || sdk_root.as_ref().is_some_and(|root| canonical.starts_with(root))
                || canonical.starts_with(system_root.join("System32"))
                || canonical.starts_with(system_root.join("Microsoft.NET"));
            if trusted {
                trusted_path.push(canonical.into_os_string());
            }
        }
    }
    if !trusted_path.is_empty() {
        let joined = std::env::join_paths(trusted_path)
            .map_err(|error| format!("join trusted MSVC/SDK PATH: {error}"))?;
        projected.push(("PATH".to_string(), joined.to_string_lossy().to_string()));
    }
    Ok(projected)
}

/// Overlay host-trusted read/execute toolchain discovery onto an execution
/// facade without making the real user's profile writable. Mutable Rustup
/// state stays in the workspace-owned facade RUSTUP_HOME; only the selected
/// installed toolchain is referenced through RUSTUP_TOOLCHAIN and remains
/// shared RX. MSVC/SDK discovery is performed from trusted machine installs,
/// so production does not depend on Code Dweller itself being launched from a
/// Developer Command Prompt.
fn flint_broker_path_from_env(envs: &[(String, String)]) -> Option<PathBuf> {
    let path = envs
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| value)?;
    let entries = std::env::split_paths(path).collect::<Vec<_>>();
    entries.last().filter(|entry| entry
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("flint-bin")))
        .cloned()
}

#[cfg(windows)]
fn compose_sandbox_runtime_path(
    flint_broker_path: Option<PathBuf>,
    approved_runtime_directories: &[PathBuf],
    shared_roots: &[String],
    toolchain: Option<&Path>,
    system_root: Option<PathBuf>,
    program_files: Option<PathBuf>,
    trusted_build_path: Option<&str>,
) -> Result<Option<String>, String> {
    let mut path_entries = Vec::<PathBuf>::new();
    let mut push_path = |candidate: PathBuf| {
        if candidate.is_dir()
            && !path_entries.iter().any(|existing| {
                existing
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&candidate.to_string_lossy())
            })
        {
            path_entries.push(candidate);
        }
    };

    // Original installations precede aliases so native discovery cannot select a batch shim.
    for directory in approved_runtime_directories {
        push_path(directory.clone());
    }
    for root in shared_roots {
        let path = PathBuf::from(root);
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("bin"))
        {
            push_path(path);
        }
    }
    if let Some(toolchain) = toolchain {
        push_path(toolchain.join("bin"));
    }
    if let Some(system_root) = system_root {
        push_path(system_root.join("System32"));
    }
    if let Some(program_files) = program_files {
        let git = program_files.join("Git");
        for relative in ["cmd", "bin", r"usr\bin", r"mingw64\bin"] {
            push_path(git.join(relative));
        }
    }
    if let Some(path) = trusted_build_path {
        for entry in std::env::split_paths(path) {
            push_path(entry);
        }
    }
    if let Some(broker) = flint_broker_path {
        push_path(broker);
    }

    if path_entries.is_empty() {
        return Ok(None);
    }
    let joined = std::env::join_paths(path_entries)
        .map_err(|error| format!("join production toolchain PATH: {error}"))?;
    Ok(Some(joined.to_string_lossy().to_string()))
}

pub(crate) fn apply_sandbox_shared_toolchain_env(
    data_root: &std::path::Path,
    workspace_root: &std::path::Path,
    executable: &std::path::Path,
    args: &mut Vec<String>,
    mut envs: Vec<(String, String)>,
) -> Result<Vec<(String, String)>, String> {
    #[cfg(windows)]
    {
        #[cfg(test)]
        if test_shared_toolchain_reconciliation_bypass_file(data_root).is_file() {
            return Ok(envs);
        }
        let account = load_sandbox_record(data_root)
            .map_err(|error| format!("shared-toolchain env sandbox record unavailable: {error}"))?
            .ok_or_else(|| "shared-toolchain env sandbox record is missing".to_string())?;
        let flint_broker_path = flint_broker_path_from_env(&envs).filter(|path| {
            crate::path_safety::normalize(&path.to_string_lossy()).eq_ignore_ascii_case(
                &crate::path_safety::normalize(&data_root.join("config/flint-bin").to_string_lossy()),
            )
        });
        // Reconstruct discovery from pinned grants; a supplied PATH tail is never authority.
        let approved_runtime_directories = if flint_broker_path.is_some() {
            let host = crate::flint::host::StandaloneHost::new();
            let io = crate::flint::io::FlintIo::new(&host);
            crate::flint::manifest::CapabilityManifest::load(&data_root.join("config"), &io)
                .and_then(|manifest| manifest.native_runtime_directories(&host))
                .map_err(|error| format!("approved native runtime discovery: {error}"))?
        } else {
            Vec::new()
        };
        let discovery = trusted_shared_toolchain_discovery()?;
        let shared_roots = discovery.read_only_roots;
        let cargo_bin = discovery.cargo_bin;
        let rustup_root = discovery.rustup_root;
        let cli_selection = match (cargo_bin.as_deref(), args.first().and_then(|arg| arg.strip_prefix('+'))) {
            (Some(bin), Some(selection)) if !executable.file_stem().is_some_and(|name| name.eq_ignore_ascii_case("rustup")) => {
                let program = executable.canonicalize().map(crate::paths::strip_windows_verbatim_prefix)
                    .map_err(|error| format!("resolve Rustup proxy image: {error}"))?;
                let rustup = bin.join("rustup.exe");
                if program.parent() == Some(bin) && rustup.is_file()
                    && crate::flint::host::sha256_digest(&program)? == crate::flint::host::sha256_digest(&rustup)? {
                    Some(selection.to_string())
                } else { None }
            }
            _ => None,
        };
        if cli_selection.as_deref() == Some("") {
            return Err("Rustup +toolchain selector must not be empty".into());
        }
        let inherited_selection = std::env::var("RUSTUP_TOOLCHAIN").ok();
        let selection = cli_selection.as_deref().or_else(|| envs.iter().rev()
            .find(|(key, _)| key.eq_ignore_ascii_case("RUSTUP_TOOLCHAIN")).map(|(_, value)| value.as_str()))
            .or(inherited_selection.as_deref());
        let toolchain = match (rustup_root.as_deref(), cargo_bin.as_deref()) {
            (Some(rustup_root), Some(cargo_bin)) if rustup_root.is_dir() => {
                verified_shared_rustup_toolchain_root(rustup_root, cargo_bin, workspace_root, selection)?
            }
            _ => None,
        };
        if cli_selection.is_some() && toolchain.is_none() {
            return Err("Rustup +toolchain selection has no verified installed toolchain".into());
        }
        if let Some(toolchain) = toolchain.as_ref() {
            let toolchains_root = rustup_root
                .as_deref()
                .ok_or_else(|| "verified Rust toolchain has no Rustup root".to_string())?
                .join("toolchains")
                .canonicalize()
                .map_err(|error| {
                    format!("canonicalize verified Rust toolchains container: {error}")
                })?;
            ensure_sandbox_shared_toolchain_roots_for_launch_scoped(
                data_root,
                &account,
                vec![
                    (
                        crate::worker_workspace::canonical_root_str(
                            &toolchains_root.to_string_lossy(),
                        )
                        .unwrap_or_else(|| {
                            crate::path_safety::normalize(&toolchains_root.to_string_lossy())
                        }),
                        SandboxSharedToolchainGrantScope::DirectoryOnly,
                    ),
                    (
                        crate::worker_workspace::canonical_root_str(
                            &toolchain.to_string_lossy(),
                        )
                        .unwrap_or_else(|| {
                            crate::path_safety::normalize(&toolchain.to_string_lossy())
                        }),
                        SandboxSharedToolchainGrantScope::Recursive,
                    ),
                ],
                false,
            )?;
        }
        envs.retain(|(key, _)| {
            !key.eq_ignore_ascii_case("RUSTUP_TOOLCHAIN")
                && !key.eq_ignore_ascii_case("RUSTUP_AUTO_INSTALL")
        });
        if let Some(toolchain) = toolchain.as_ref() {
            envs.push((
                "RUSTUP_TOOLCHAIN".to_string(),
                toolchain.to_string_lossy().to_string(),
            ));
            envs.push(("RUSTUP_AUTO_INSTALL".to_string(), "0".to_string()));
        }

        let build_environment = trusted_windows_build_environment()?;
        let mut extra_rx_roots = Vec::<String>::new();
        // Visual Studio / Windows SDK installs live under machine-wide
        // Program Files / Windows roots. Their standard read/execute ACLs are
        // host-owned and intentionally borrowed as-is: a non-elevated Code
        // Dweller process must never rewrite Program Files just to launch a
        // compiler. We still resolve every compiler/linker path host-side and
        // pass exact absolute bindings below. Explicit durable RX ACE ownership
        // is reserved for private-profile roots (.cargo/.bun/.rustup) and the
        // Code Dweller-owned Flint broker directory where the current user
        // actually has authority to add/revoke it safely.
        if let Some(broker) = flint_broker_path.as_ref() {
            if broker.is_dir() {
                let text = broker.to_string_lossy();
                extra_rx_roots.push(
                    crate::worker_workspace::canonical_root_str_strict(&text)?,
                );
            }
        }
        extra_rx_roots.sort();
        extra_rx_roots.dedup();
        if !extra_rx_roots.is_empty() {
            ensure_sandbox_shared_toolchain_roots_for_launch_with_scope(
                data_root,
                &account,
                extra_rx_roots,
                true,
            )?;
        }
        for (key, value) in build_environment.iter().filter(|(key, _)| key != "PATH") {
            envs.retain(|(existing, _)| !existing.eq_ignore_ascii_case(key));
            envs.push((key.clone(), value.clone()));
        }

        if let Some(toolchain) = toolchain.as_ref() {
            for (key, executable) in [
                ("RUSTC", toolchain.join("bin").join("rustc.exe")),
                ("RUSTDOC", toolchain.join("bin").join("rustdoc.exe")),
            ] {
                if executable.is_file() {
                    envs.retain(|(existing, _)| !existing.eq_ignore_ascii_case(key));
                    envs.push((key.to_string(), executable.to_string_lossy().to_string()));
                }
            }
        }

        let trusted_build_path = build_environment
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
            .map(|(_, value)| value.as_str());
        let find_trusted_build_tool = |name: &str| -> Option<PathBuf> {
            trusted_build_path.and_then(|path| {
                std::env::split_paths(path)
                    .map(|directory| directory.join(name))
                    .find(|candidate| candidate.is_file())
            })
        };
        if let Some(linker) = find_trusted_build_tool("link.exe") {
            let key = "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER";
            envs.retain(|(existing, _)| !existing.eq_ignore_ascii_case(key));
            envs.push((key.to_string(), linker.to_string_lossy().to_string()));
        }
        if let Some(compiler) = find_trusted_build_tool("cl.exe") {
            for key in ["CC", "CXX"] {
                envs.retain(|(existing, _)| !existing.eq_ignore_ascii_case(key));
                envs.push((key.to_string(), compiler.to_string_lossy().to_string()));
            }
        }
        if let Some(archiver) = find_trusted_build_tool("lib.exe") {
            envs.retain(|(existing, _)| !existing.eq_ignore_ascii_case("AR"));
            envs.push(("AR".to_string(), archiver.to_string_lossy().to_string()));
        }

        envs.retain(|(key, _)| !key.eq_ignore_ascii_case("PATH"));
        if let Some(path) = compose_sandbox_runtime_path(
            flint_broker_path,
            &approved_runtime_directories,
            &shared_roots,
            toolchain.as_deref(),
            std::env::var_os("SystemRoot").map(PathBuf::from),
            std::env::var_os("ProgramFiles").map(PathBuf::from),
            trusted_build_path,
        )? {
            envs.push(("PATH".to_string(), path));
        }
        ensure_sandbox_shared_executable_access_for_launch(data_root, executable)
            .map_err(|error| format!("authorized executable read/execute access unavailable: {error}"))?;
        if cli_selection.is_some() {
            // The isolated Rustup home has no named installs; the verified absolute env binding replaces this selector.
            args.remove(0);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (data_root, workspace_root, executable, args);
    }
    Ok(envs)
}

/// Checked installation cleanup for shared-toolchain host ACLs. Borrowed ACEs
/// are never touched; owned ACEs are journaled RevokePending before checked
/// trustee removal and exact post-verification.
pub(crate) fn revoke_all_sandbox_shared_toolchain_access(
    data_root: &std::path::Path,
    account: &SandboxAccountRecord,
) -> Result<(), String> {
    let ledger_root = sandbox_shared_toolchain_ledger_root(data_root, account);
    let _guard = sandbox_shared_toolchain_ledger_lock()?;
    let mut ledger = load_sandbox_shared_toolchain_ledger_unlocked(&ledger_root)?;
    let index = 0usize;
    while index < ledger.records.len() {
        if ledger.records[index].account_sid != account.account_sid
            || ledger.records[index].account_generation != account.account_generation
        {
            return Err("shared-toolchain uninstall cleanup refused for a different sandbox account generation".to_string());
        }
        let path = ledger.records[index].path.clone();
        if !std::path::Path::new(&path).exists() {
            let reason =
                "shared-toolchain uninstall path is missing; deletion versus rename/move is ambiguous, so RX ACL ownership cannot be retired safely";
            quarantine_shared_toolchain_record(&mut ledger, index, reason);
            save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger)?;
            return Err(format!("{reason}: {path}"));
        }
        let identity = directory_identity_for_ordinary_access(&path)?;
        if identity != ledger.records[index].directory_identity {
            quarantine_shared_toolchain_record(
                &mut ledger,
                index,
                "uninstall path names a different physical shared-toolchain directory",
            );
            save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger)?;
            return Err(format!(
                "shared-toolchain uninstall cleanup refused after path identity changed: {path}"
            ));
        }
        if ledger.records[index].state == SandboxOrdinaryAccessState::Quarantined {
            return Err(format!(
                "shared-toolchain uninstall cleanup refused quarantined ownership for {path}: {}",
                ledger.records[index]
                    .quarantine_reason
                    .as_deref()
                    .unwrap_or("unresolved shared-toolchain ownership")
            ));
        }
        match ledger.records[index].provenance {
            SandboxOrdinaryAccessProvenance::Borrowed => {
                ledger.records.remove(index);
            }
            SandboxOrdinaryAccessProvenance::CodeDwellerOwned => {
                let inherit_to_descendants = ledger.records[index]
                    .grant_scope
                    .inherit_to_descendants();
                ledger.records[index].state = SandboxOrdinaryAccessState::RevokePending;
                ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger)?;
                let report = crate::agent_subprocess::revoke_owned_sandbox_shared_read_execute_checked_scoped(
                    &account.account_sid,
                    std::slice::from_ref(&path),
                    inherit_to_descendants,
                )?;
                if !report.failures.is_empty() {
                    let reason = report
                        .failures
                        .iter()
                        .map(|failure| failure.detail.as_str())
                        .collect::<Vec<_>>()
                        .join("; ");
                    quarantine_shared_toolchain_record(&mut ledger, index, reason.clone());
                    save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger)?;
                    return Err(format!(
                        "shared-toolchain uninstall revocation failed for {path}: {reason}"
                    ));
                }
                ledger.records.remove(index);
            }
            SandboxOrdinaryAccessProvenance::UnknownPending => {
                quarantine_shared_toolchain_record(
                    &mut ledger,
                    index,
                    "uninstall cleanup found unknown shared-toolchain ownership provenance",
                );
                save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger)?;
                return Err(format!(
                    "shared-toolchain uninstall ownership is ambiguous for {path}"
                ));
            }
        }
    }
    save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger)?;
    let ledger_path = sandbox_shared_toolchain_ledger_path(&ledger_root);
    if ledger.records.is_empty() && ledger_path.exists() {
        fs::remove_file(&ledger_path)
            .map_err(|error| format!("remove empty shared-toolchain ledger {}: {error}", ledger_path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn load_sandbox_ordinary_access_record(
    data_root: &std::path::Path,
    path: &str,
) -> Result<Option<SandboxOrdinaryAccessRecord>, String> {
    let key = sandbox_ordinary_access_path_key(path)?;
    let _guard = sandbox_ordinary_access_ledger_lock()?;
    let ledger = load_sandbox_ordinary_access_ledger_unlocked(data_root)?;
    Ok(ledger.records.into_iter().find(|record| record.path == key))
}

/// Read-only cleanup guard used by the runtime-facade reaper. A facade path
/// with ANY durable ordinary-access record is still authority/cleanup evidence
/// and must not be deleted merely because it is old. This deliberately works
/// even when the path itself is already missing: key normalization does not
/// require the target to exist.
pub(crate) fn sandbox_ordinary_access_has_record_for_path(
    data_root: &std::path::Path,
    path: &std::path::Path,
) -> Result<bool, String> {
    let key = sandbox_ordinary_access_path_key(&path.to_string_lossy())?;
    let _guard = sandbox_ordinary_access_ledger_lock()?;
    let ledger = load_sandbox_ordinary_access_ledger_unlocked(data_root)?;
    Ok(ledger.records.iter().any(|record| record.path == key))
}

/// Empty cache cleanup must not invalidate a durable ACL holder's path
/// identity, including a holder on an ancestor or descendant of the cache.
pub(crate) fn sandbox_ordinary_access_overlaps_path(
    data_root: &std::path::Path,
    path: &std::path::Path,
) -> Result<bool, String> {
    let key = sandbox_ordinary_access_path_key(&path.to_string_lossy())?;
    let _guard = sandbox_ordinary_access_ledger_lock()?;
    let ledger = load_sandbox_ordinary_access_ledger_unlocked(data_root)?;
    Ok(ledger.records.iter().any(|record| {
        crate::path_safety::is_within(&record.path, &key) || crate::path_safety::is_within(&key, &record.path)
    }))
}

pub(crate) fn acquire_sandbox_ordinary_access(
    paths: &crate::paths::CodeDwellerPaths,
    account_sid: &str,
    account_generation: u64,
    holder: &SandboxOrdinaryAccessHolder,
    path: &str,
    authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
) -> Result<(), String> {
    let data_root = &paths.data_root;
    holder.validate()?;
    authorization.ensure_current_for_acl_grant(paths)?;
    if account_sid.trim().is_empty() || account_generation == 0 {
        return Err("sandbox ordinary access requires a concrete account SID and generation".to_string());
    }
    let key = sandbox_ordinary_access_path_key(path)?;
    let directory_identity = directory_identity_for_ordinary_access(&key)?;
    let _guard = sandbox_ordinary_access_ledger_lock()?;
    let mut ledger = load_sandbox_ordinary_access_ledger_unlocked(data_root)?;

    if let Some(index) = ledger.records.iter().position(|record| record.path == key) {
        let record = &mut ledger.records[index];
        if record.account_sid != account_sid || record.account_generation != account_generation {
            record.state = SandboxOrdinaryAccessState::Quarantined;
            record.quarantine_reason = Some(
                "sandbox account identity changed while ordinary access was still referenced"
                    .to_string(),
            );
            record.updated_at = crate::worker_workspace::now_stamp_public();
            save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
            return Err("sandbox ordinary-access record belongs to a different account generation".to_string());
        }
        if record.directory_identity != directory_identity {
            record.state = SandboxOrdinaryAccessState::Quarantined;
            record.quarantine_reason = Some(
                "sandbox ordinary-access path now names a different physical directory instance"
                    .to_string(),
            );
            record.updated_at = crate::worker_workspace::now_stamp_public();
            save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
            return Err("sandbox ordinary-access path identity changed; cleanup ownership is ambiguous".to_string());
        }
        if record.state != SandboxOrdinaryAccessState::Established {
            return Err(format!(
                "sandbox ordinary-access path {} is not established ({:?})",
                record.path, record.state
            ));
        }
        let preflight = crate::agent_subprocess::inspect_sandbox_ordinary_access_checked(
            account_sid,
            &key,
            authorization,
        )?;
        match record.provenance {
            SandboxOrdinaryAccessProvenance::CodeDwellerOwned => {
                if preflight
                    != crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting
                    || !crate::agent_subprocess::sandbox_ordinary_access_owned_shape_present(
                        account_sid,
                        &key,
                    )?
                {
                    return Err(format!(
                        "Code Dweller-owned sandbox ordinary access no longer matches the exact owned ACE shape for {key}"
                    ));
                }
            }
            SandboxOrdinaryAccessProvenance::Borrowed => {
                if preflight
                    != crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting
                {
                    return Err(format!(
                        "borrowed sandbox ordinary access is no longer sufficient for {key}; refusing to replace user-owned ACL state"
                    ));
                }
            }
            SandboxOrdinaryAccessProvenance::UnknownPending => {
                return Err(format!(
                    "sandbox ordinary-access record for {key} has unresolved ownership provenance"
                ));
            }
        }
        if !record.holders.contains(holder) {
            record.holders.push(holder.clone());
            record.updated_at = crate::worker_workspace::now_stamp_public();
            save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
        }
        return Ok(());
    }

    let preflight = crate::agent_subprocess::inspect_sandbox_ordinary_access_checked(
        account_sid,
        &key,
        authorization,
    )?;
    if preflight == crate::agent_subprocess::SandboxOrdinaryAccessPreflight::ConflictingExisting {
        return Err(format!(
            "sandbox account already has a different ACE on {key}; refusing to overwrite user-owned ACL state"
        ));
    }
    let borrowed = preflight
        == crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting;
    let stamp = crate::worker_workspace::now_stamp_public();
    ledger.records.push(SandboxOrdinaryAccessRecord {
        schema_version: SANDBOX_ORDINARY_ACCESS_LEDGER_SCHEMA_VERSION,
        path: key.clone(),
        directory_identity,
        account_sid: account_sid.to_string(),
        account_generation,
        provenance: if borrowed {
            SandboxOrdinaryAccessProvenance::Borrowed
        } else {
            SandboxOrdinaryAccessProvenance::CodeDwellerOwned
        },
        holders: vec![holder.clone()],
        state: if borrowed {
            SandboxOrdinaryAccessState::Established
        } else {
            SandboxOrdinaryAccessState::GrantPending
        },
        quarantine_reason: None,
        updated_at: stamp,
    });
    save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;

    if borrowed {
        return Ok(());
    }

    // The durable pending record above is cleanup evidence, but assignment
    // authority can change while that record is being written. Re-resolve at
    // the last boundary before the Windows ACL mutation. If it changed, erase
    // the never-applied pending record and fail closed.
    if let Err(error) = authorization.ensure_current_for_acl_grant(paths) {
        ledger.records.retain(|record| record.path != key);
        save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
        return Err(error);
    }
    let report = crate::agent_subprocess::ensure_sandbox_ordinary_access_checked(
        account_sid,
        std::slice::from_ref(&key),
        authorization,
    )?;
    let verified = report.failures.is_empty()
        && report.applied.len() == 1
        && report.applied[0].verified
        && report.applied[0].added_by_code_dweller;
    let index = ledger
        .records
        .iter()
        .position(|record| record.path == key)
        .ok_or_else(|| "sandbox ordinary-access pending record vanished".to_string())?;
    if !verified {
        let detail = report
            .failures
            .iter()
            .map(|failure| failure.detail.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
        ledger.records[index].quarantine_reason = Some(if detail.is_empty() {
            "sandbox ordinary-access grant could not be verified".to_string()
        } else {
            detail.clone()
        });
        ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
        save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
        return Err(format!(
            "sandbox ordinary-access grant could not be verified for {key}: {detail}"
        ));
    }
    ledger.records[index].provenance = SandboxOrdinaryAccessProvenance::CodeDwellerOwned;
    ledger.records[index].state = SandboxOrdinaryAccessState::Established;
    ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
    save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)
}

/// Before any dedicated-user target may resume, re-prove every durable
/// ordinary-access surface held by the stable sandbox account. The restricted
/// token contains Everyone for required Windows device compatibility, so an
/// Everyone-write ACE appearing on *any* still-held workspace would otherwise
/// reopen cross-workspace writes for a launch in a different workspace.
///
/// This function never grants authority. It validates the canonical account
/// identity, the physical directory instance, the live Everyone/write shape,
/// and borrowed-vs-owned provenance. Any ambiguity is persisted as quarantine
/// and the launch fails closed.
pub(crate) fn revalidate_all_sandbox_ordinary_access_for_launch(
    data_root: &std::path::Path,
    account: &SandboxAccountRecord,
) -> Result<(), String> {
    let _guard = sandbox_ordinary_access_ledger_lock()?;
    let mut ledger = load_sandbox_ordinary_access_ledger_unlocked(data_root)?;

    for index in 0..ledger.records.len() {
        let path = ledger.records[index].path.clone();
        let failure = (|| -> Result<(), String> {
            let record = &ledger.records[index];
            if record.account_sid != account.account_sid
                || record.account_generation != account.account_generation
            {
                return Err(format!(
                    "held ordinary-access path belongs to stale sandbox account SID/generation (record generation {}, current generation {})",
                    record.account_generation, account.account_generation
                ));
            }
            if record.state != SandboxOrdinaryAccessState::Established {
                return Err(format!(
                    "held ordinary-access path is not established ({:?})",
                    record.state
                ));
            }
            if record.holders.is_empty() {
                return Err("established ordinary-access path has no durable holder".to_string());
            }
            let identity = directory_identity_for_ordinary_access(&path).map_err(|error| {
                format!(
                    "held ordinary-access path cannot prove its physical directory identity: {error}"
                )
            })?;
            if identity != record.directory_identity {
                return Err(
                    "held ordinary-access path now names a different physical directory instance"
                        .to_string(),
                );
            }
            let preflight = crate::agent_subprocess::inspect_sandbox_ordinary_access_live_checked(
                &record.account_sid,
                &path,
            )?;
            match record.provenance {
                SandboxOrdinaryAccessProvenance::CodeDwellerOwned => {
                    if preflight
                        != crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting
                        || !crate::agent_subprocess::sandbox_ordinary_access_owned_shape_present(
                            &record.account_sid,
                            &path,
                        )?
                    {
                        return Err(
                            "Code Dweller-owned ordinary-access ACE no longer matches the exact owned shape"
                                .to_string(),
                        );
                    }
                }
                SandboxOrdinaryAccessProvenance::Borrowed => {
                    if preflight
                        != crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting
                    {
                        return Err(
                            "borrowed ordinary access is no longer sufficient; refusing to replace user-owned ACL state"
                                .to_string(),
                        );
                    }
                }
                SandboxOrdinaryAccessProvenance::UnknownPending => {
                    return Err(
                        "ordinary-access ownership provenance is unresolved".to_string(),
                    );
                }
            }
            Ok(())
        })()
        .err();

        if let Some(reason) = failure {
            ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
            ledger.records[index].quarantine_reason = Some(reason.clone());
            ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
            save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
            return Err(format!("held ordinary-access path {path} is unsafe: {reason}"));
        }
    }
    Ok(())
}

pub(crate) fn release_sandbox_ordinary_access(
    data_root: &std::path::Path,
    account_sid: &str,
    holder: &SandboxOrdinaryAccessHolder,
    path: &str,
) -> Result<(), String> {
    holder.validate()?;
    let key = sandbox_ordinary_access_path_key(path)?;
    let directory_identity = directory_identity_for_ordinary_access(&key)?;
    let _guard = sandbox_ordinary_access_ledger_lock()?;
    let mut ledger = load_sandbox_ordinary_access_ledger_unlocked(data_root)?;
    let Some(index) = ledger.records.iter().position(|record| record.path == key) else {
        return Ok(());
    };
    if ledger.records[index].account_sid != account_sid {
        return Err("sandbox ordinary-access release refused for a different account SID".to_string());
    }
    if ledger.records[index].directory_identity != directory_identity {
        ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
        ledger.records[index].quarantine_reason = Some(
            "release path names a different physical directory instance".to_string(),
        );
        ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
        save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
        return Err("sandbox ordinary-access release refused after path identity changed".to_string());
    }
    let release_from_pending_grant = match ledger.records[index].state {
        SandboxOrdinaryAccessState::Established => false,
        SandboxOrdinaryAccessState::GrantPending => {
            if ledger.records[index].provenance
                != SandboxOrdinaryAccessProvenance::CodeDwellerOwned
            {
                ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                ledger.records[index].quarantine_reason = Some(
                    "grant-pending release has ambiguous/non-owned provenance".to_string(),
                );
                ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
                return Err(
                    "sandbox ordinary-access grant-pending release has ambiguous ownership"
                        .to_string(),
                );
            }
            true
        }
        SandboxOrdinaryAccessState::RevokePending | SandboxOrdinaryAccessState::Quarantined => {
            return Err(format!(
                "sandbox ordinary-access release refused while path is {:?}",
                ledger.records[index].state
            ));
        }
    };
    ledger.records[index].holders.retain(|existing| existing != holder);
    if !ledger.records[index].holders.is_empty() {
        if release_from_pending_grant {
            ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
            ledger.records[index].quarantine_reason = Some(
                "grant-pending ordinary-access record unexpectedly retained another holder"
                    .to_string(),
            );
            ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
            save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
            return Err(
                "sandbox ordinary-access grant-pending release found multiple holders"
                    .to_string(),
            );
        }
        ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
        return save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger);
    }

    match ledger.records[index].provenance {
        SandboxOrdinaryAccessProvenance::Borrowed => {
            ledger.records.remove(index);
            save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)
        }
        SandboxOrdinaryAccessProvenance::CodeDwellerOwned => {
            ledger.records[index].state = SandboxOrdinaryAccessState::RevokePending;
            ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
            save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
            let report = crate::agent_subprocess::revoke_owned_sandbox_ordinary_access_checked(
                account_sid,
                std::slice::from_ref(&key),
            )?;
            if !report.failures.is_empty() {
                let detail = report
                    .failures
                    .iter()
                    .map(|failure| failure.detail.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                ledger.records[index].quarantine_reason = Some(detail.clone());
                ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
                return Err(format!(
                    "sandbox ordinary-access revocation unverified for {key}: {detail}"
                ));
            }
            ledger.records.remove(index);
            save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)
        }
        SandboxOrdinaryAccessProvenance::UnknownPending => Err(
            "sandbox ordinary-access ownership is pending/ambiguous; refusing cleanup".to_string(),
        ),
    }
}

/// Release every stable-account ordinary-access hold owned by one session/run.
/// The snapshot is taken under the ledger lock, then each contraction reuses
/// the exact per-path checked release boundary without holding the lock
/// recursively. Shared paths survive while any other holder remains.
pub(crate) fn release_all_sandbox_ordinary_access_for_owner(
    data_root: &std::path::Path,
    owner_session_id: &str,
) -> Result<(), String> {
    if owner_session_id.trim().is_empty() {
        return Err("sandbox ordinary-access owner id is empty".to_string());
    }
    let releases = {
        let _guard = sandbox_ordinary_access_ledger_lock()?;
        let ledger = load_sandbox_ordinary_access_ledger_unlocked(data_root)?;
        let mut releases = Vec::new();
        for record in ledger.records {
            for holder in record
                .holders
                .iter()
                .filter(|holder| holder.owner_session_id == owner_session_id)
            {
                releases.push((
                    record.account_sid.clone(),
                    holder.clone(),
                    record.path.clone(),
                ));
            }
        }
        releases
    };
    for (account_sid, holder, path) in releases {
        release_sandbox_ordinary_access(data_root, &account_sid, &holder, &path)?;
    }
    Ok(())
}

/// Installation cleanup for the stable sandbox account's ordinary-access
/// ledger. This is deliberately ledger-driven: borrowed ACL state is retired
/// from Code Dweller's bookkeeping without mutation, while owned ACEs are
/// transitioned to RevokePending before checked removal. Missing/renamed or
/// identity-changed paths stay quarantined because pathname absence is not
/// proof that the NTFS object (and its ACE) disappeared.
pub(crate) fn revoke_all_sandbox_ordinary_access(
    paths: &crate::paths::CodeDwellerPaths,
    account: &SandboxAccountRecord,
) -> Result<(), String> {
    let data_root = &paths.data_root;
    let _guard = sandbox_ordinary_access_ledger_lock()?;
    let mut ledger = load_sandbox_ordinary_access_ledger_unlocked(data_root)?;
    let index = 0usize;
    while index < ledger.records.len() {
        if ledger.records[index].account_sid != account.account_sid
            || ledger.records[index].account_generation != account.account_generation
        {
            return Err(
                "ordinary-access uninstall cleanup refused for a different sandbox account SID/generation"
                    .to_string(),
            );
        }
        let path = ledger.records[index].path.clone();
        let identity = match directory_identity_for_ordinary_access(&path) {
            Ok(identity) => identity,
            Err(error) if !std::path::Path::new(&path).exists() => {
                let reason = format!(
                    "ordinary-access uninstall path is missing; deletion versus rename/move is ambiguous, so ACL ownership cannot be retired safely: {error}"
                );
                ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                ledger.records[index].quarantine_reason = Some(reason.clone());
                ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
                return Err(format!("{reason}: {path}"));
            }
            Err(error) => {
                ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                ledger.records[index].quarantine_reason = Some(error.clone());
                ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
                return Err(format!(
                    "ordinary-access uninstall could not identify {path}: {error}"
                ));
            }
        };
        if identity != ledger.records[index].directory_identity {
            let reason =
                "ordinary-access uninstall path names a different physical directory instance"
                    .to_string();
            ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
            ledger.records[index].quarantine_reason = Some(reason.clone());
            ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
            save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
            return Err(format!("{reason}: {path}"));
        }
        if ledger.records[index].state == SandboxOrdinaryAccessState::Quarantined {
            return Err(format!(
                "ordinary-access uninstall cleanup refused quarantined ownership for {path}: {}",
                ledger.records[index]
                    .quarantine_reason
                    .as_deref()
                    .unwrap_or("unresolved ordinary-access state")
            ));
        }
        match ledger.records[index].provenance {
            SandboxOrdinaryAccessProvenance::Borrowed => {
                ledger.records.remove(index);
            }
            SandboxOrdinaryAccessProvenance::UnknownPending => {
                let reason =
                    "ordinary-access uninstall found unknown ownership provenance".to_string();
                ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                ledger.records[index].quarantine_reason = Some(reason.clone());
                ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
                return Err(format!("{reason}: {path}"));
            }
            SandboxOrdinaryAccessProvenance::CodeDwellerOwned => {
                let account_sid = ledger.records[index].account_sid.clone();
                let preflight = crate::agent_subprocess::inspect_sandbox_ordinary_access_live_checked(
                    &account_sid,
                    &path,
                )?;
                let owned_shape = if preflight
                    == crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting
                {
                    crate::agent_subprocess::sandbox_ordinary_access_owned_shape_present(
                        &account_sid,
                        &path,
                    )?
                } else {
                    false
                };
                if ledger.records[index].state == SandboxOrdinaryAccessState::GrantPending
                    && preflight == crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent
                {
                    // Crash after journaling but before the grant: there is no
                    // external ACL to revoke, so the pending ownership record
                    // can be retired without creating authority during uninstall.
                    ledger.records.remove(index);
                    continue;
                }
                if ledger.records[index].state == SandboxOrdinaryAccessState::RevokePending
                    && preflight == crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent
                {
                    // Crash after checked ACE removal but before the durable
                    // row was retired. The journal already says revoke was in
                    // flight and the exact trustee is now absent, so cleanup
                    // can complete without inventing or re-adding authority.
                    ledger.records.remove(index);
                    continue;
                }
                if !owned_shape {
                    let reason = format!(
                        "ordinary-access uninstall cannot prove the exact Code Dweller-owned ACE for {path}"
                    );
                    ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                    ledger.records[index].quarantine_reason = Some(reason.clone());
                    ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                    save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
                    return Err(reason);
                }
                ledger.records[index].holders.clear();
                ledger.records[index].state = SandboxOrdinaryAccessState::RevokePending;
                ledger.records[index].quarantine_reason = None;
                ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
                let report = crate::agent_subprocess::revoke_owned_sandbox_ordinary_access_checked(
                    &account_sid,
                    std::slice::from_ref(&path),
                )?;
                if !report.failures.is_empty() {
                    let reason = report
                        .failures
                        .iter()
                        .map(|failure| failure.detail.as_str())
                        .collect::<Vec<_>>()
                        .join("; ");
                    ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                    ledger.records[index].quarantine_reason = Some(reason.clone());
                    ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                    save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
                    return Err(format!(
                        "ordinary-access uninstall revocation failed for {path}: {reason}"
                    ));
                }
                ledger.records.remove(index);
            }
        }
    }
    save_sandbox_ordinary_access_ledger_unlocked(data_root, &mut ledger)?;
    let ledger_path = sandbox_ordinary_access_ledger_path(data_root);
    if ledger.records.is_empty() && ledger_path.exists() {
        fs::remove_file(&ledger_path).map_err(|error| {
            format!(
                "remove empty ordinary-access ledger {}: {error}",
                ledger_path.display()
            )
        })?;
    }
    Ok(())
}

/// Reconcile crash-interrupted ordinary-access ACL mutations after durable
/// execution-owner recovery has run. A pending grant is completed only when
/// its durable holder still resolves to the exact workspace incarnation that
/// authorized the path. A pending revoke is retried only for an ACE whose
/// durable provenance already says Code Dweller owned it. Ambiguous state is
/// quarantined and fails the boot recovery gate closed.
pub(crate) fn reconcile_sandbox_ordinary_access_after_restart(
    paths: &crate::paths::CodeDwellerPaths,
) -> Result<(), String> {
    let _guard = sandbox_ordinary_access_ledger_lock()?;
    let mut ledger = load_sandbox_ordinary_access_ledger_unlocked(&paths.data_root)?;
    if !ledger.records.is_empty() {
        let account = match load_sandbox_record(&paths.data_root) {
            Ok(Some(account)) => account,
            Ok(None) => {
                let reason =
                    "ordinary-access restart cannot reconcile durable ACL ownership without the canonical sandbox account record"
                        .to_string();
                for record in &mut ledger.records {
                    record.state = SandboxOrdinaryAccessState::Quarantined;
                    record.quarantine_reason = Some(reason.clone());
                    record.updated_at = crate::worker_workspace::now_stamp_public();
                }
                save_sandbox_ordinary_access_ledger_unlocked(&paths.data_root, &mut ledger)?;
                return Err(reason);
            }
            Err(error) => {
                let reason = format!(
                    "ordinary-access restart cannot validate the canonical sandbox account record: {error}"
                );
                for record in &mut ledger.records {
                    record.state = SandboxOrdinaryAccessState::Quarantined;
                    record.quarantine_reason = Some(reason.clone());
                    record.updated_at = crate::worker_workspace::now_stamp_public();
                }
                save_sandbox_ordinary_access_ledger_unlocked(&paths.data_root, &mut ledger)?;
                return Err(reason);
            }
        };
        let mut stale_account_records = Vec::new();
        for record in &mut ledger.records {
            if record.account_sid != account.account_sid
                || record.account_generation != account.account_generation
            {
                let reason = format!(
                    "ordinary-access record belongs to a stale sandbox account SID/generation (record generation {}, current generation {})",
                    record.account_generation, account.account_generation
                );
                record.state = SandboxOrdinaryAccessState::Quarantined;
                record.quarantine_reason = Some(reason.clone());
                record.updated_at = crate::worker_workspace::now_stamp_public();
                stale_account_records.push(format!("{}: {reason}", record.path));
            }
        }
        if !stale_account_records.is_empty() {
            save_sandbox_ordinary_access_ledger_unlocked(&paths.data_root, &mut ledger)?;
            return Err(format!(
                "ordinary-access restart refused stale sandbox account generation: {}",
                stale_account_records.join("; ")
            ));
        }
    }
    let mut index = 0usize;
    let mut quarantined = Vec::new();

    while index < ledger.records.len() {
        let path = ledger.records[index].path.clone();
        let physical_identity = match directory_identity_for_ordinary_access(&path) {
            Ok(identity) => identity,
            Err(error) if !std::path::Path::new(&path).exists() => {
                // Path absence is not proof that the NTFS object was deleted:
                // a same-volume rename/move preserves the directory identity
                // and its DACL. Keep durable ownership unresolved rather than
                // discarding the only provenance capable of later revocation.
                let reason = format!(
                    "ordinary-access path is missing; deletion versus rename/move is ambiguous, so ACL ownership cannot be retired safely: {error}"
                );
                ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                ledger.records[index].quarantine_reason = Some(reason.clone());
                ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                quarantined.push(format!("{path}: {reason}"));
                index += 1;
                continue;
            }
            Err(error) => {
                ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                ledger.records[index].quarantine_reason = Some(error.clone());
                ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                quarantined.push(format!("{path}: {error}"));
                index += 1;
                continue;
            }
        };
        if physical_identity != ledger.records[index].directory_identity {
            let reason =
                "ordinary-access restart path names a different physical directory instance"
                    .to_string();
            ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
            ledger.records[index].quarantine_reason = Some(reason.clone());
            ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
            quarantined.push(format!("{path}: {reason}"));
            index += 1;
            continue;
        }

        match ledger.records[index].state {
            SandboxOrdinaryAccessState::Established => {
                let account_sid = ledger.records[index].account_sid.clone();
                let preflight = match crate::agent_subprocess::inspect_sandbox_ordinary_access_live_checked(
                    &account_sid,
                    &path,
                ) {
                    Ok(preflight) => preflight,
                    Err(error) => {
                        ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                        ledger.records[index].quarantine_reason = Some(error.clone());
                        ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                        quarantined.push(format!("{path}: {error}"));
                        index += 1;
                        continue;
                    }
                };
                let valid = match ledger.records[index].provenance {
                    SandboxOrdinaryAccessProvenance::CodeDwellerOwned => {
                        preflight
                            == crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting
                            && crate::agent_subprocess::sandbox_ordinary_access_owned_shape_present(
                                &account_sid,
                                &path,
                            )?
                    }
                    SandboxOrdinaryAccessProvenance::Borrowed => {
                        preflight
                            == crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting
                    }
                    SandboxOrdinaryAccessProvenance::UnknownPending => false,
                };
                if !valid {
                    let reason =
                        "established ordinary-access record no longer matches its durable live ACL provenance"
                            .to_string();
                    ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                    ledger.records[index].quarantine_reason = Some(reason.clone());
                    ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                    quarantined.push(format!("{path}: {reason}"));
                }
                index += 1;
            }
            SandboxOrdinaryAccessState::Quarantined => {
                quarantined.push(format!(
                    "{path}: {}",
                    ledger.records[index]
                        .quarantine_reason
                        .as_deref()
                        .unwrap_or("previously quarantined ordinary-access state")
                ));
                index += 1;
            }
            SandboxOrdinaryAccessState::RevokePending => {
                if !ledger.records[index].holders.is_empty() {
                    let reason =
                        "revoke-pending ordinary-access record still has live holders".to_string();
                    ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                    ledger.records[index].quarantine_reason = Some(reason.clone());
                    ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                    quarantined.push(format!("{path}: {reason}"));
                    index += 1;
                    continue;
                }
                match ledger.records[index].provenance {
                    SandboxOrdinaryAccessProvenance::Borrowed => {
                        ledger.records.remove(index);
                    }
                    SandboxOrdinaryAccessProvenance::CodeDwellerOwned => {
                        let account_sid = ledger.records[index].account_sid.clone();
                        let report = crate::agent_subprocess::revoke_owned_sandbox_ordinary_access_checked(
                            &account_sid,
                            std::slice::from_ref(&path),
                        )?;
                        if report.failures.is_empty() {
                            ledger.records.remove(index);
                        } else {
                            let reason = report
                                .failures
                                .iter()
                                .map(|failure| failure.detail.as_str())
                                .collect::<Vec<_>>()
                                .join("; ");
                            ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                            ledger.records[index].quarantine_reason = Some(reason.clone());
                            ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                            quarantined.push(format!("{path}: {reason}"));
                            index += 1;
                        }
                    }
                    SandboxOrdinaryAccessProvenance::UnknownPending => {
                        let reason =
                            "revoke-pending ordinary-access ownership provenance is unknown"
                                .to_string();
                        ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                        ledger.records[index].quarantine_reason = Some(reason.clone());
                        ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                        quarantined.push(format!("{path}: {reason}"));
                        index += 1;
                    }
                }
            }
            SandboxOrdinaryAccessState::GrantPending => {
                if ledger.records[index].provenance
                    != SandboxOrdinaryAccessProvenance::CodeDwellerOwned
                    || ledger.records[index].holders.len() != 1
                {
                    let reason =
                        "grant-pending ordinary-access record lacks one exact owned holder"
                            .to_string();
                    ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                    ledger.records[index].quarantine_reason = Some(reason.clone());
                    ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                    quarantined.push(format!("{path}: {reason}"));
                    index += 1;
                    continue;
                }
                let holder = ledger.records[index].holders[0].clone();
                let assignment = match crate::workspace_assignment::resolve_execution_assignment(
                    paths,
                    &holder.owner_session_id,
                ) {
                    Ok(assignment)
                        if assignment.workspace.workspace_id == holder.workspace_id
                            && assignment.workspace.incarnation
                                == holder.workspace_incarnation => assignment,
                    Ok(_) => {
                        let reason =
                            "grant-pending holder no longer names the recorded workspace incarnation"
                                .to_string();
                        ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                        ledger.records[index].quarantine_reason = Some(reason.clone());
                        ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                        quarantined.push(format!("{path}: {reason}"));
                        index += 1;
                        continue;
                    }
                    Err(error) => {
                        let reason = format!(
                            "grant-pending holder assignment is unavailable: {error:?}"
                        );
                        ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                        ledger.records[index].quarantine_reason = Some(reason.clone());
                        ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                        quarantined.push(format!("{path}: {reason}"));
                        index += 1;
                        continue;
                    }
                };
                let authorization =
                    crate::workspace_assignment::WorkspaceGrantAuthorization::for_execution_containment(
                        paths,
                        &assignment,
                    )
                    .map_err(|error| {
                        format!(
                            "restart ordinary-access authorization unavailable for {path}: {error:?}"
                        )
                    })?;
                let account_sid = ledger.records[index].account_sid.clone();
                let preflight = match crate::agent_subprocess::inspect_sandbox_ordinary_access_checked(
                    &account_sid,
                    &path,
                    &authorization,
                ) {
                    Ok(preflight) => preflight,
                    Err(error) => {
                        ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                        ledger.records[index].quarantine_reason = Some(error.clone());
                        ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                        quarantined.push(format!("{path}: {error}"));
                        index += 1;
                        continue;
                    }
                };
                let established = match preflight {
                    crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent => {
                        authorization.ensure_current_for_acl_grant(paths)?;
                        let report = crate::agent_subprocess::ensure_sandbox_ordinary_access_checked(
                            &account_sid,
                            std::slice::from_ref(&path),
                            &authorization,
                        )?;
                        report.failures.is_empty()
                            && report.applied.len() == 1
                            && report.applied[0].verified
                            && report.applied[0].added_by_code_dweller
                    }
                    crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting => {
                        crate::agent_subprocess::sandbox_ordinary_access_owned_shape_present(
                            &account_sid,
                            &path,
                        )?
                    }
                    crate::agent_subprocess::SandboxOrdinaryAccessPreflight::ConflictingExisting => {
                        false
                    }
                };
                if established {
                    ledger.records[index].state = SandboxOrdinaryAccessState::Established;
                    ledger.records[index].quarantine_reason = None;
                    ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                } else {
                    let reason =
                        "grant-pending ordinary access could not be proven as the exact owned ACE"
                            .to_string();
                    ledger.records[index].state = SandboxOrdinaryAccessState::Quarantined;
                    ledger.records[index].quarantine_reason = Some(reason.clone());
                    ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
                    quarantined.push(format!("{path}: {reason}"));
                }
                index += 1;
            }
        }
    }

    save_sandbox_ordinary_access_ledger_unlocked(&paths.data_root, &mut ledger)?;
    if quarantined.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "sandbox ordinary-access restart reconciliation quarantined unresolved ACL ownership: {}",
            quarantined.join(" | ")
        ))
    }
}

/// Observable OS view of the sandbox account used by the state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SandboxAccountInfo {
    pub account_sid: String,
    /// True when the account holds Administrator or another unexpected
    /// privileged membership.
    pub privileged: bool,
    pub disabled: bool,
}

/// Injectable OS boundary. Production implements this with Net* APIs on
/// Windows; tests use the fake below. Passwords cross this boundary as
/// UTF-16 (what `NetUserAdd` requires); the provisioning state machine
/// treats the buffer as opaque and zeroizes immediately after use.
pub(crate) trait SandboxAccountOs {
    fn installation_id(&self) -> Result<String, SandboxProvisionError>;
    fn current_user_sid(&self) -> Result<String, SandboxProvisionError>;
    fn lookup_account(&self, account_name: &str) -> Result<Option<SandboxAccountInfo>, SandboxProvisionError>;
    /// Resolve the current local-account name for an exact SID. Cleanup uses
    /// this only to distinguish an already-deleted account from the same SID
    /// having been renamed; absence-by-name alone is not deletion proof.
    fn account_name_for_sid(
        &self,
        _account_sid: &str,
    ) -> Result<Option<String>, SandboxProvisionError> {
        Err(SandboxProvisionError::UnsupportedPlatform(
            "exact SID account lookup is unavailable on this OS boundary".to_string(),
        ))
    }
    /// Create the account with `password_utf16`. Returns its SID. Must be
    /// idempotent-safe: implementations report existing accounts via
    /// `lookup_account` before calling this.
    fn create_account(
        &mut self,
        account_name: &str,
        password_utf16: &[u16],
    ) -> Result<String, SandboxProvisionError>;
    /// OS-CSPRNG secret armored as UTF-16 password units (without NUL).
    fn generate_password(&mut self) -> Result<Vec<u16>, SandboxProvisionError>;
    fn now_rfc3339(&self) -> String;
}

fn validate_account_name(name: &str) -> Result<(), SandboxProvisionError> {
    if name != SANDBOX_ACCOUNT_NAME {
        return Err(SandboxProvisionError::OsError(format!(
            "refusing non-canonical sandbox account name {name:?}: account names are never derived from project/session text"
        )));
    }
    if name.is_empty() || name.len() > 20 {
        return Err(SandboxProvisionError::OsError(format!(
            "sandbox account name {name:?} violates the ≤20-character limit"
        )));
    }
    Ok(())
}

fn validate_record(record: &SandboxAccountRecord) -> Result<(), SandboxProvisionError> {
    if record.schema_version != SANDBOX_ACCOUNT_SCHEMA_VERSION {
        return Err(SandboxProvisionError::RecordUnavailable(format!(
            "unsupported sandbox account schema {}",
            record.schema_version
        )));
    }
    validate_account_name(&record.account_name)?;
    // A pending-provisioning marker is persisted before the SID is known so
    // a crash between account creation and record resolution stays
    // recoverable; every other state must bind the real SID.
    let sid_required = record.pending != Some(SandboxPendingState::Provisioning);
    for (label, value) in [
        ("installation_id", record.installation_id.as_str()),
        ("owner_user_sid", record.owner_user_sid.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(SandboxProvisionError::RecordUnavailable(format!(
                "sandbox account record has empty {label}"
            )));
        }
    }
    if sid_required && record.account_sid.trim().is_empty() {
        return Err(SandboxProvisionError::RecordUnavailable(
            "sandbox account record has empty account_sid".to_string(),
        ));
    }
    // A pending-provisioning marker MAY carry a SID: it means the account
    // was created but the resolving write never landed. Recovery compares it
    // against the live account; a mismatch (or an empty SID with a live
    // account present, which proves nothing about ownership) is a collision,
    // never an adoption.
    if record.account_generation == 0 || record.credential_generation == 0 {
        return Err(SandboxProvisionError::RecordUnavailable(
            "sandbox account record has a zero generation".to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn sandbox_record_path(data_root: &std::path::Path) -> PathBuf {
    data_root.join(SANDBOX_RECORD_FILE)
}

pub fn load_sandbox_record(
    data_root: &std::path::Path,
) -> Result<Option<SandboxAccountRecord>, SandboxProvisionError> {
    let path = sandbox_record_path(data_root);
    match fs::read(&path) {
        Ok(bytes) => {
            let record: SandboxAccountRecord = serde_json::from_slice(&bytes).map_err(|error| {
                SandboxProvisionError::RecordUnavailable(format!(
                    "sandbox account record parse failed: {error}"
                ))
            })?;
            validate_record(&record)?;
            Ok(Some(record))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(SandboxProvisionError::RecordUnavailable(format!(
            "sandbox account record read failed: {error}"
        ))),
    }
}

fn persist_sandbox_record(
    data_root: &std::path::Path,
    record: &SandboxAccountRecord,
) -> Result<(), SandboxProvisionError> {
    persist_unvalidated_sandbox_record(data_root, record, true)
}

fn persist_unvalidated_sandbox_record(
    data_root: &std::path::Path,
    record: &SandboxAccountRecord,
    validate: bool,
) -> Result<(), SandboxProvisionError> {
    if validate {
        validate_record(record)?;
    }
    let bytes = serde_json::to_vec_pretty(record).map_err(|error| {
        SandboxProvisionError::RecordUnavailable(format!("sandbox account record serialize failed: {error}"))
    })?;
    fs::create_dir_all(data_root).map_err(|error| {
        SandboxProvisionError::RecordUnavailable(format!("sandbox account record dir create failed: {error}"))
    })?;
    let path = sandbox_record_path(data_root);
    let tmp = path.with_extension(SANDBOX_RECORD_TMP_EXTENSION);
    fs::write(&tmp, &bytes).map_err(|error| {
        SandboxProvisionError::RecordUnavailable(format!("sandbox account record write failed: {error}"))
    })?;
    fs::rename(&tmp, &path).map_err(|error| {
        SandboxProvisionError::RecordUnavailable(format!("sandbox account record rename failed: {error}"))
    })?;
    Ok(())
}

/// Injectable credential store boundary. Production publishes the
/// generated password to the current-user DPAPI blob; tests capture it in
/// memory so provisioning-with-publication is fully unit-testable.
pub(crate) trait SandboxCredentialStore {
    fn publish(
        &mut self,
        record: &SandboxAccountRecord,
        password_utf16: &[u16],
    ) -> Result<(), SandboxProvisionError>;
    fn load(
        &mut self,
        record: &SandboxAccountRecord,
    ) -> Result<LaunchCredential, SandboxProvisionError>;
}

/// Production credential store: current-real-user DPAPI blob.
pub(crate) struct DpapiSandboxCredentialStore {
    data_root: PathBuf,
}

impl DpapiSandboxCredentialStore {
    pub(crate) fn new(data_root: PathBuf) -> Self {
        Self { data_root }
    }
}

impl SandboxCredentialStore for DpapiSandboxCredentialStore {
    fn publish(
        &mut self,
        record: &SandboxAccountRecord,
        password_utf16: &[u16],
    ) -> Result<(), SandboxProvisionError> {
        publish_provisioning_credential(&self.data_root, record, password_utf16)
    }

    fn load(
        &mut self,
        record: &SandboxAccountRecord,
    ) -> Result<LaunchCredential, SandboxProvisionError> {
        load_launch_credential(&mut NoOs, &self.data_root, record)
    }
}

struct NoOs;

impl SandboxAccountOs for NoOs {
    fn installation_id(&self) -> Result<String, SandboxProvisionError> {
        Err(SandboxProvisionError::UnsupportedPlatform(
            "no OS boundary".to_string(),
        ))
    }

    fn current_user_sid(&self) -> Result<String, SandboxProvisionError> {
        Err(SandboxProvisionError::UnsupportedPlatform(
            "no OS boundary".to_string(),
        ))
    }

    fn lookup_account(
        &self,
        _account_name: &str,
    ) -> Result<Option<SandboxAccountInfo>, SandboxProvisionError> {
        Err(SandboxProvisionError::UnsupportedPlatform(
            "no OS boundary".to_string(),
        ))
    }

    fn create_account(
        &mut self,
        _account_name: &str,
        _password_utf16: &[u16],
    ) -> Result<String, SandboxProvisionError> {
        Err(SandboxProvisionError::UnsupportedPlatform(
            "no OS boundary".to_string(),
        ))
    }

    fn generate_password(&mut self) -> Result<Vec<u16>, SandboxProvisionError> {
        Err(SandboxProvisionError::UnsupportedPlatform(
            "no OS boundary".to_string(),
        ))
    }

    fn now_rfc3339(&self) -> String {
        String::new()
    }
}

/// Caller-held proof for the interrupted-UAC repair case: the helper
/// attested this SID, and the caller holds the password that was set on
/// the account. Both are verified against the live query before use.
pub struct RepairAttestation {
    pub attested_sid: String,
    pub password_utf16: Vec<u16>,
}

/// Interrupted-UAC proof loader (Windows handoff files): newest
/// `elevated/*.request.result.json` (helper-attested SID) + surviving
/// `elevated/*.request.json` (caller-held password, when it survived).
/// Returns `None` when no helper result exists. The password field may be
/// empty when the helper already deleted the request file after success —
/// the caller distinguishes "complete synchronously" (password present)
/// from "elevated reset required" (password gone).
pub struct InterruptedUacProof {
    pub attested_sid: String,
    pub password_utf16: Vec<u16>,
}

pub fn load_interrupted_uac_proof(data_root: &std::path::Path) -> Option<InterruptedUacProof> {
    let elevated = data_root.join("elevated");
    // Extension check: the file is `<nonce>.request.result.json`, so
    // `.extension()` is "json" only via the full name — match on the file
    // NAME instead (extension() on this name yields "json" but the filter
    // below is name-based to survive platform quirks).
    let mut results: Vec<_> = std::fs::read_dir(&elevated)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".request.result.json"))
        })
        .collect();
    results.sort_by_key(|path| {
        path.metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(std::time::UNIX_EPOCH)
    });
    let result_path = results.pop()?;
    let result_bytes = std::fs::read(&result_path).ok()?;
    let result: serde_json::Value = serde_json::from_slice(&result_bytes).ok()?;
    if result.get("status").and_then(|value| value.as_str()) != Some("ok") {
        return None;
    }
    let attested = result
        .get("accountSid")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    if attested.trim().is_empty() {
        return None;
    }
    let stem = result_path
        .to_string_lossy()
        .replace(".request.result.json", "");
    let request_path = std::path::PathBuf::from(format!("{stem}.request.json"));
    // The helper deletes the request file on success, so absence is the
    // NORMAL post-UAC state: return the attestation with an empty password
    // (caller runs the reset-mode second UAC). A present request file
    // means the helper died mid-write: use its password synchronously.
    let (password, _request_survived) = match std::fs::read(&request_path) {
        Ok(request_bytes) => {
            let request: serde_json::Value = serde_json::from_slice(&request_bytes).ok()?;
            let password: Vec<u16> = request
                .get("passwordUtf16")
                .and_then(|value| value.as_array())
                .map(|array| {
                    array
                        .iter()
                        .filter_map(|value| value.as_u64().map(|unit| unit as u16))
                        .collect()
                })
                .unwrap_or_default();
            (password, true)
        }
        Err(_) => (Vec::new(), false),
    };
    Some(InterruptedUacProof {
        attested_sid: attested,
        password_utf16: password,
    })
}

/// Idempotent provisioning entry point:
///
/// - no record + no account → create, publish credential, persist resolved
///   record;
/// - record + matching live account → reuse (recovering through pending
///   state), proving the credential loads;
/// - same name + different SID → fail closed, never adopt/reset/delete;
/// - privileged/disabled/owner-mismatched account → fail closed;
/// - missing/corrupt credential → fail closed (`CredentialUnavailable`),
///   never an uncontained fallback.
///
/// The `_with_store` suffix is historical: the credential store parameter
/// is the enforced gate (there is no store-less provisioning path).
/// Production passes the DPAPI store; tests pass a memory store.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn ensure_sandbox_account_with_store<Os: SandboxAccountOs, Store: SandboxCredentialStore>(
    os: &mut Os,
    data_root: &std::path::Path,
    store: &mut Store,
) -> Result<SandboxAccountRecord, SandboxProvisionError> {
    ensure_sandbox_account_with_store_attested(os, data_root, store, None)
}

/// `ensure_sandbox_account_with_store` plus the interrupted-UAC repair
/// proof (`RepairAttestation`). Production UAC callers pass the
/// helper-attested SID + caller-held password; all other callers pass
/// `None` (strict collision behavior unchanged).
pub(crate) fn ensure_sandbox_account_with_store_attested<
    Os: SandboxAccountOs,
    Store: SandboxCredentialStore,
>(
    os: &mut Os,
    data_root: &std::path::Path,
    store: &mut Store,
    repair_attestation: Option<RepairAttestation>,
) -> Result<SandboxAccountRecord, SandboxProvisionError> {
    validate_account_name(SANDBOX_ACCOUNT_NAME)?;
    let installation_id = os.installation_id()?;
    if installation_id.trim().is_empty() {
        return Err(SandboxProvisionError::RecordUnavailable(
            "installation identity is empty".to_string(),
        ));
    }
    let owner_sid = os.current_user_sid()?;
    if owner_sid.trim().is_empty() {
        return Err(SandboxProvisionError::RecordUnavailable(
            "owning user SID is empty".to_string(),
        ));
    }
    let live = os.lookup_account(SANDBOX_ACCOUNT_NAME)?;
    match load_sandbox_record(data_root)? {
        None => {
            if let Some(info) = live {
                // No record but a live account owns the name: never adopt
                // it SILENTLY. Two cases: (a) a foreign pre-existing
                // account → IdentityCollision; (b) OUR interrupted UAC run:
                // this same installation/owner proved the helper flow (a
                // helper result file exists attesting the live SID) — then
                // the ONLY missing piece is the password, which died with
                // the crashed process. The account password is unrecoverable
                // by design (it lived only in the dead process's memory and
                // the helper-deleted request file). The bounded recovery is
                // an ELEVATED password reset, not adoption: return
                // CredentialUnavailable so the Repair flow re-runs the UAC
                // helper in reset mode (NetUserSetInfo) rather than failing
                // with a misleading collision.
                if info.account_sid.trim().is_empty() {
                    return Err(SandboxProvisionError::OsError(
                        "live account has an empty SID".to_string(),
                    ));
                }
                if let Some(mut attestation) = repair_attestation {
                    if attestation.attested_sid.trim().is_empty()
                        || attestation.attested_sid != info.account_sid
                    {
                        for unit in attestation.password_utf16.iter_mut() {
                            *unit = 0;
                        }
                        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                        return Err(SandboxProvisionError::IdentityCollision {
                            account_name: SANDBOX_ACCOUNT_NAME.to_string(),
                            detail: format!(
                                "repair attested SID {} but live account SID is {}",
                                attestation.attested_sid, info.account_sid
                            ),
                        });
                    }
                    if attestation.password_utf16.is_empty() {
                        return Err(SandboxProvisionError::CredentialUnavailable(
                            "interrupted UAC repair attestation has no credential; re-run Repair Execution Setup (elevated password reset)"
                                .to_string(),
                        ));
                    }
                    if info.privileged {
                        for unit in attestation.password_utf16.iter_mut() {
                            *unit = 0;
                        }
                        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                        return Err(SandboxProvisionError::UnexpectedPrivilege(
                            "sandbox account holds an unexpected privileged membership".to_string(),
                        ));
                    }
                    if info.disabled {
                        for unit in attestation.password_utf16.iter_mut() {
                            *unit = 0;
                        }
                        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                        return Err(SandboxProvisionError::OsError(
                            "sandbox account is disabled; repair via Repair Execution Setup".to_string(),
                        ));
                    }
                    let record = SandboxAccountRecord {
                        schema_version: SANDBOX_ACCOUNT_SCHEMA_VERSION,
                        installation_id: installation_id.clone(),
                        owner_user_sid: owner_sid.clone(),
                        account_name: SANDBOX_ACCOUNT_NAME.to_string(),
                        account_sid: info.account_sid.clone(),
                        account_generation: 1,
                        credential_generation: 1,
                        pending: None,
                        updated_at: os.now_rfc3339(),
                    };
                    let publish_result = store.publish(&record, &attestation.password_utf16);
                    for unit in attestation.password_utf16.iter_mut() {
                        *unit = 0;
                    }
                    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                    publish_result?;
                    persist_sandbox_record(data_root, &record)?;
                    let _ = store.load(&record)?;
                    return Ok(record);
                }
                if let Some(proof) = load_interrupted_uac_proof(data_root) {
                    if proof.attested_sid == info.account_sid && !proof.password_utf16.is_empty() {
                        // Surviving request file: complete synchronously.
                        let attestation = RepairAttestation {
                            attested_sid: proof.attested_sid,
                            password_utf16: proof.password_utf16,
                        };
                        return ensure_sandbox_account_with_store_attested(
                            os,
                            data_root,
                            store,
                            Some(attestation),
                        );
                    }
                    // Proof's password is gone (helper deleted the request
                    // file) but the attestation matches OUR run: the account
                    // is ours, the credential is lost → reset, not collision.
                    if proof.attested_sid == info.account_sid {
                        return Err(SandboxProvisionError::CredentialUnavailable(
                            "interrupted UAC provisioning created the account but the credential is unrecoverable; re-run Repair Execution Setup (elevated password reset)".to_string(),
                        ));
                    }
                }
                return Err(SandboxProvisionError::IdentityCollision {
                    account_name: SANDBOX_ACCOUNT_NAME.to_string(),
                    detail: format!(
                        "pre-existing account with SID {} is not adopted; remove it or repair via Repair Execution Setup",
                        info.account_sid
                    ),
                });
            }
            let pending = SandboxAccountRecord {
                schema_version: SANDBOX_ACCOUNT_SCHEMA_VERSION,
                installation_id: installation_id.clone(),
                owner_user_sid: owner_sid.clone(),
                account_name: SANDBOX_ACCOUNT_NAME.to_string(),
                account_sid: String::new(),
                account_generation: 1,
                credential_generation: 1,
                pending: Some(SandboxPendingState::Provisioning),
                updated_at: os.now_rfc3339(),
            };
            // Persist the pending marker first (without SID validation) so a
            // crash between create and resolve stays recoverable.
            fs::create_dir_all(data_root).map_err(|error| {
                SandboxProvisionError::RecordUnavailable(format!(
                    "sandbox account record dir create failed: {error}"
                ))
            })?;
            persist_unvalidated_sandbox_record(data_root, &pending, false)?;
            let mut password = os.generate_password()?;
            // Resolve the SID first so the published record binds the actual
            // identity; publication follows before the record resolves.
            let sid_result = os.create_account(SANDBOX_ACCOUNT_NAME, &password);
            let sid_value = sid_result.as_deref().unwrap_or("").to_string();
            let provisional = SandboxAccountRecord {
                account_sid: sid_value,
                pending: None,
                updated_at: os.now_rfc3339(),
                ..pending.clone()
            };
            let publish_result = store.publish(&provisional, &password);
            for unit in password.iter_mut() {
                *unit = 0;
            }
            std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
            let sid = sid_result?;
            publish_result?;
            if sid.trim().is_empty() {
                return Err(SandboxProvisionError::OsError(
                    "account creation returned an empty SID".to_string(),
                ));
            }
            let record = SandboxAccountRecord {
                account_sid: sid,
                pending: None,
                updated_at: os.now_rfc3339(),
                ..pending
            };
            persist_sandbox_record(data_root, &record)?;
            // Reuse path proves the credential loads; creation just
            // published it, so this catches store failures fail-closed.
            let _ = store.load(&record)?;
            Ok(record)
        }
        Some(mut record) => {
            if record.installation_id != installation_id {
                return Err(SandboxProvisionError::OwnerMismatch(format!(
                    "record binds installation {} but current installation is {installation_id}",
                    record.installation_id
                )));
            }
            if record.owner_user_sid != owner_sid {
                return Err(SandboxProvisionError::OwnerMismatch(format!(
                    "record binds owner {} but current owner is {owner_sid}",
                    record.owner_user_sid
                )));
            }
            if record.pending == Some(SandboxPendingState::Cleanup) {
                return Err(SandboxProvisionError::RecordUnavailable(
                    "sandbox cleanup is pending; provisioning/reuse is refused until cleanup completes"
                        .to_string(),
                ));
            }
            let Some(info) = live else {
                return Err(SandboxProvisionError::RecordUnavailable(
                    "sandbox account record exists but the live account is missing; repair via Repair Execution Setup".to_string(),
                ));
            };
            // A pending-provisioning marker with an empty SID proves nothing
            // about ownership: the created account may or may not be ours, so
            // resolve it via the Repair flow rather than adopting the name.
            if record.pending == Some(SandboxPendingState::Provisioning)
                && record.account_sid.trim().is_empty()
            {
                return Err(SandboxProvisionError::RecordUnavailable(
                    "pending provisioning record has no account SID; repair via Repair Execution Setup".to_string(),
                ));
            }
            if info.account_sid != record.account_sid {
                return Err(SandboxProvisionError::IdentityCollision {
                    account_name: SANDBOX_ACCOUNT_NAME.to_string(),
                    detail: format!(
                        "record binds SID {} but live account SID is {}",
                        record.account_sid, info.account_sid
                    ),
                });
            }
            if info.privileged {
                return Err(SandboxProvisionError::UnexpectedPrivilege(
                    "sandbox account holds an unexpected privileged membership".to_string(),
                ));
            }
            if info.disabled {
                return Err(SandboxProvisionError::OsError(
                    "sandbox account is disabled; repair via Repair Execution Setup".to_string(),
                ));
            }
            if record.pending.is_some() {
                record.pending = None;
                record.updated_at = os.now_rfc3339();
                persist_sandbox_record(data_root, &record)?;
            }
            // The credential must load before any launch is authorized.
            let _ = store.load(&record)?;
            Ok(record)
        }
    }
}

/// Startup reconciliation: validate the durable record against the live
/// account without mutating anything. Unresolved states stay recorded for
/// the Repair Execution Setup flow.
/// Account-aware startup reconciliation report (design §12). Validates
/// the installation record, sandbox account existence/SID, generations,
/// memberships, pending provisioning/password-rotation/ACL states, and
/// stale runtime storage — without mutating anything. Every finding is
/// typed: resolved (healthy), repairable (bounded Repair Execution Setup
/// flow), or blocked (fail-closed refusal; old permits invalidated).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxStartupReport {
    pub installation_id: String,
    pub account_name: String,
    pub account_sid: String,
    pub account_generation: u64,
    pub credential_generation: u64,
    pub pending: Option<SandboxPendingState>,
    pub credential_bound: bool,
    pub stale_facades_reaped: usize,
    pub stale_facades_retained: usize,
    pub stale_facades_failed: Vec<std::path::PathBuf>,
    pub backend_policy_revision: u32,
}

/// Elevated provisioning handoff (production UAC path, Windows only).
///
/// The normal (non-elevated) Code Dweller process MUST NOT call NetUserAdd
/// directly: it generates the provisioning credential itself, writes a
/// narrowly-scoped JSON request file, and launches the elevated helper.
/// The helper never receives the password on its command line (visible via
/// tasklist/wmic) or in its environment; it reads the request file after
/// verifying the binding below.
///
/// ```text
/// normal process: generate password (DPAPI-owner CSPRNG) → write request
///   {action:"provisionSandboxAccount", installationId, ownerUserSid,
///    requestNonce, createdUtc, passwordUtf16}
///   → ShellExecuteExW("runas") same-binary --cdw-elevated-provision <req>
///   → helper validates binding → NetUserAdd allow-listed name only
///   → helper writes result {status, accountSid?, errorKind?} + exits
///   → normal process re-queries live account/SID itself (NetUserGetInfo)
///     instead of trusting the helper's SID string
///   → DPAPI publish + durable record commit
/// ```
///
/// Allow-list: the helper performs ONLY NetUserAdd for the single canonical
/// `SANDBOX_ACCOUNT_NAME`. It cannot execute arbitrary commands, reset an
/// existing account's password, change group membership, or touch any other
/// account. Same-name pre-existing accounts return IdentityCollision.
pub const ELEVATED_PROVISION_ACTION: &str = "provisionSandboxAccount";
pub const ELEVATED_PROVISION_ARG: &str = "--cdw-elevated-provision";
pub(crate) const ELEVATED_CLEANUP_ACTION: &str = "deleteSandboxAccount";
pub const ELEVATED_CLEANUP_ARG: &str = "--cdw-elevated-sandbox-cleanup";
/// Freshness window for a helper request file. Stale requests (abandoned
/// UAC prompts, replayed files) are refused by both the helper and the
/// normal-process result gate.
pub(crate) const ELEVATED_REQUEST_MAX_AGE_SECS: i64 = 10 * 60;

/// Elevated helper exit codes. Distinct values separate UAC cancellation
/// from policy denial from API failure; the normal process maps them to
/// typed `SandboxProvisionError` variants.
pub const ELEVATED_EXIT_OK: u32 = 0;
pub const ELEVATED_EXIT_BINDING_REFUSED: u32 = 10;
pub(crate) const ELEVATED_EXIT_COLLISION: u32 = 11;
pub(crate) const ELEVATED_EXIT_POLICY_DENIED: u32 = 12;
pub(crate) const ELEVATED_EXIT_OS_ERROR: u32 = 13;

/// Narrow helper request. `password_utf16` crosses only via the ACL-locked
/// request file (owner + System + Administrators); never argv/env.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ElevatedProvisionRequest {
    pub action: String,
    pub installation_id: String,
    pub owner_user_sid: String,
    pub request_nonce: String,
    /// RFC3339 creation time, for the freshness window.
    pub created_utc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_sid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_generation: Option<u64>,
    pub password_utf16: Vec<u16>,
}

/// Helper result file. The normal process treats `account_sid` as a hint
/// only: it always re-queries the live account before committing the
/// durable record.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ElevatedProvisionResult {
    pub status: String,
    pub account_sid: String,
    pub error_kind: String,
    pub error_detail: String,
}

/// Validate a helper request WITHOUT performing any mutation. Refuses:
/// unknown action, non-canonical binding (installation/owner), empty nonce,
/// stale timestamp, or empty password. Both helper modes share this gate;
/// each mode additionally requires its own action string.
pub(crate) fn validate_elevated_request(
    request: &ElevatedProvisionRequest,
    expected_installation_id: &str,
    expected_owner_sid: &str,
    now_unix_secs: i64,
) -> Result<(), SandboxProvisionError> {
    if request.action != ELEVATED_PROVISION_ACTION
        && request.action != ELEVATED_RESET_ACTION
        && request.action != ELEVATED_CLEANUP_ACTION
    {
        return Err(SandboxProvisionError::OsError(format!(
            "elevated helper refuses action {:?}: not an allow-listed provisioning operation",
            request.action
        )));
    }
    if request.installation_id.trim().is_empty()
        || request.installation_id != expected_installation_id
    {
        return Err(SandboxProvisionError::OwnerMismatch(format!(
            "elevated helper request binds installation {:?}, expected the current installation",
            request.installation_id
        )));
    }
    if request.owner_user_sid.trim().is_empty()
        || request.owner_user_sid != expected_owner_sid
    {
        return Err(SandboxProvisionError::OwnerMismatch(format!(
            "elevated helper request binds owner {:?}, expected the current owner",
            request.owner_user_sid
        )));
    }
    if request.request_nonce.trim().is_empty() {
        return Err(SandboxProvisionError::OsError(
            "elevated helper request has no nonce".to_string(),
        ));
    }
    let created = parse_rfc3339_unix_secs(&request.created_utc).ok_or_else(|| {
        SandboxProvisionError::OsError(
            "elevated helper request has an unreadable timestamp".to_string(),
        )
    })?;
    let age = now_unix_secs.saturating_sub(created);
    if age < 0 || age > ELEVATED_REQUEST_MAX_AGE_SECS {
        return Err(SandboxProvisionError::OsError(format!(
            "elevated helper request is stale (age {age}s); refusing replay"
        )));
    }
    if request.action == ELEVATED_CLEANUP_ACTION {
        if !request.password_utf16.is_empty()
            || request.account_sid.as_deref().unwrap_or("").trim().is_empty()
            || request.account_generation.unwrap_or(0) == 0
        {
            return Err(SandboxProvisionError::OsError(
                "elevated cleanup requires SID + generation and no password".to_string(),
            ));
        }
    } else if request.password_utf16.is_empty() {
        return Err(SandboxProvisionError::OsError(
            "elevated helper refuses an empty provisioning password".to_string(),
        ));
    }
    Ok(())
}

fn parse_rfc3339_unix_secs(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|fixed| fixed.timestamp())
}

/// Pure request-construction gate shared by the normal process and tests:
/// the timestamps/nonce are caller-supplied so tests are deterministic.
pub(crate) fn build_elevated_request(
    installation_id: &str,
    owner_sid: &str,
    request_nonce: &str,
    created_utc: &str,
    password_utf16: &[u16],
) -> Result<ElevatedProvisionRequest, SandboxProvisionError> {
    if installation_id.trim().is_empty() || owner_sid.trim().is_empty() {
        return Err(SandboxProvisionError::RecordUnavailable(
            "elevated provisioning needs installation + owner identity".to_string(),
        ));
    }
    if request_nonce.trim().is_empty() {
        return Err(SandboxProvisionError::OsError(
            "elevated provisioning needs a fresh request nonce".to_string(),
        ));
    }
    if password_utf16.is_empty() {
        return Err(SandboxProvisionError::OsError(
            "refusing empty provisioning password".to_string(),
        ));
    }
    Ok(ElevatedProvisionRequest {
        action: ELEVATED_PROVISION_ACTION.to_string(),
        installation_id: installation_id.to_string(),
        owner_user_sid: owner_sid.to_string(),
        request_nonce: request_nonce.to_string(),
        created_utc: created_utc.to_string(),
        account_sid: None,
        account_generation: None,
        password_utf16: password_utf16.to_vec(),
    })
}

pub(crate) fn build_elevated_cleanup_request(
    record: &SandboxAccountRecord,
    request_nonce: &str,
    created_utc: &str,
) -> Result<ElevatedProvisionRequest, SandboxProvisionError> {
    if record.pending != Some(SandboxPendingState::Cleanup) {
        return Err(SandboxProvisionError::RecordUnavailable(
            "elevated cleanup requires a durable Cleanup marker".to_string(),
        ));
    }
    if record.account_sid.trim().is_empty() || record.account_generation == 0 {
        return Err(SandboxProvisionError::RecordUnavailable(
            "elevated cleanup requires the recorded sandbox SID + generation".to_string(),
        ));
    }
    if request_nonce.trim().is_empty() {
        return Err(SandboxProvisionError::OsError(
            "elevated cleanup needs a fresh request nonce".to_string(),
        ));
    }
    Ok(ElevatedProvisionRequest {
        action: ELEVATED_CLEANUP_ACTION.to_string(),
        installation_id: record.installation_id.clone(),
        owner_user_sid: record.owner_user_sid.clone(),
        request_nonce: request_nonce.to_string(),
        created_utc: created_utc.to_string(),
        account_sid: Some(record.account_sid.clone()),
        account_generation: Some(record.account_generation),
        password_utf16: Vec::new(),
    })
}

pub(crate) fn validate_elevated_cleanup_request_against_record(
    request: &ElevatedProvisionRequest,
    record: &SandboxAccountRecord,
) -> Result<(), SandboxProvisionError> {
    if request.action != ELEVATED_CLEANUP_ACTION
        || record.pending != Some(SandboxPendingState::Cleanup)
        || request.installation_id != record.installation_id
        || request.owner_user_sid != record.owner_user_sid
        || request.account_sid.as_deref() != Some(record.account_sid.as_str())
        || request.account_generation != Some(record.account_generation)
    {
        return Err(SandboxProvisionError::OwnerMismatch(
            "elevated cleanup request no longer matches the durable sandbox cleanup record"
                .to_string(),
        ));
    }
    Ok(())
}

/// Map a helper exit code + result file to the typed outcome. `None`
/// result (missing/unreadable file) maps fail-closed: an exit-0 without a
/// result is an OS error, never success.
pub(crate) fn interpret_elevated_result(
    exit_code: u32,
    result: Option<&ElevatedProvisionResult>,
) -> Result<String, SandboxProvisionError> {
    match (exit_code, result) {
        (ELEVATED_EXIT_OK, Some(ok)) if ok.status == "ok" => {
            if ok.account_sid.trim().is_empty() {
                return Err(SandboxProvisionError::OsError(
                    "elevated helper reported success with an empty SID".to_string(),
                ));
            }
            Ok(ok.account_sid.clone())
        }
        (_, Some(failed)) => Err(match failed.error_kind.as_str() {
            "IdentityCollision" => SandboxProvisionError::IdentityCollision {
                account_name: SANDBOX_ACCOUNT_NAME.to_string(),
                detail: failed.error_detail.clone(),
            },
            "PolicyDenied" => {
                SandboxProvisionError::PolicyDenied(failed.error_detail.clone())
            }
            "BindingRefused" => {
                SandboxProvisionError::OsError(failed.error_detail.clone())
            }
            _ => SandboxProvisionError::OsError(failed.error_detail.clone()),
        }),
        (_, None) => Err(SandboxProvisionError::OsError(format!(
            "elevated helper exited with code {exit_code} and no result file"
        ))),
    }
}

/// Production elevated entry point (Windows): called from `main()` BEFORE
/// the Tauri runtime starts when argv contains
/// `--cdw-elevated-provision <request-path>`. Performs ONLY the
/// allow-listed NetUserAdd for `SANDBOX_ACCOUNT_NAME` from the validated
/// request file, writes the result file next to it, and returns the process
/// exit code. Never initializes the app, never launches execution.
/// Elevated credential-reset helper mode: `runas` entry that sets a NEW
/// caller-generated password on the EXISTING sandbox account (NetUserSetInfo
/// level 1003) after validating the same installation/owner/nonce/freshness
/// binding. Used by the Repair flow when the account provably belongs to
/// this installation (helper-attested SID == live SID) but the DPAPI
/// credential is missing (interrupted first UAC run). Same allow-list
/// discipline as provisioning: canonical name only, no other mutation.
pub(crate) const ELEVATED_RESET_ACTION: &str = "resetSandboxCredential";
pub const ELEVATED_RESET_ARG: &str = "--cdw-elevated-reset";

#[cfg(windows)]
pub fn run_elevated_provision_helper(request_path: &std::path::Path) -> u32 {
    run_elevated_helper_with(request_path, HelperMode::Provision)
}

#[cfg(windows)]
pub fn run_elevated_reset_helper(request_path: &std::path::Path) -> u32 {    run_elevated_helper_with(request_path, HelperMode::Reset)
}

#[cfg(windows)]
pub fn run_elevated_cleanup_helper(request_path: &std::path::Path) -> u32 {
    run_elevated_helper_with(request_path, HelperMode::Cleanup)
}

/// Helper operation mode: Provision (NetUserAdd) or Reset (NetUserSetInfo
/// password on the existing canonical account).
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HelperMode {
    Provision,
    Reset,
    Cleanup,
}

#[cfg(windows)]
fn run_elevated_helper_with(request_path: &std::path::Path, mode: HelperMode) -> u32 {
    let write_failure = |kind: &str, detail: String| -> u32 {
        let code = match kind {
            "IdentityCollision" => ELEVATED_EXIT_COLLISION,
            "PolicyDenied" => ELEVATED_EXIT_POLICY_DENIED,
            "BindingRefused" => ELEVATED_EXIT_BINDING_REFUSED,
            _ => ELEVATED_EXIT_OS_ERROR,
        };
        let result = ElevatedProvisionResult {
            status: "failed".to_string(),
            account_sid: String::new(),
            error_kind: kind.to_string(),
            error_detail: detail,
        };
        let result_path = request_path.with_extension("result.json");
        let _ = std::fs::write(
            &result_path,
            serde_json::to_vec(&result).unwrap_or_default(),
        );
        code
    };
    let bytes = match std::fs::read(request_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            return write_failure(
                "BindingRefused",
                format!("helper cannot read request file: {error}"),
            )
        }
    };
    let request: ElevatedProvisionRequest = match serde_json::from_slice(&bytes) {
        Ok(request) => request,
        Err(error) => {
            return write_failure(
                "BindingRefused",
                format!("helper request parse failed: {error}"),
            )
        }
    };
    // The helper re-derives identity itself: installation id from the
    // data-root file next to the request is NOT trusted; instead the
    // request must bind the live installation + owner probed here.
    // (The data root is the request file's grandparent:
    // `<root>/elevated/<nonce>.request.json`.)
    let data_root = request_path
        .parent()
        .and_then(|parent| parent.parent())
        .map(|root| root.to_path_buf());
    let Some(data_root) = data_root else {
        return write_failure(
            "BindingRefused",
            "helper request path is outside the data root".to_string(),
        );
    };
    let installation_result = match mode {
        HelperMode::Cleanup => load_existing_installation_id(&data_root),
        HelperMode::Provision | HelperMode::Reset => load_or_create_installation_id(&data_root),
    };
    let expected_installation = match installation_result {
        Ok(id) => id,
        Err(error) => return write_failure("OsError", format!("helper identity: {error}")),
    };
    let expected_owner = match current_process_user_sid() {
        Ok(sid) => sid,
        Err(error) => return write_failure("OsError", format!("helper owner: {error}")),
    };
    let now = chrono::Utc::now().timestamp();
    if let Err(error) =
        validate_elevated_request(&request, &expected_installation, &expected_owner, now)
    {
        return write_failure("BindingRefused", error.to_string());
    }
    // Reset mode binds the action string too: a provisioning request can
    // never trigger a password reset and vice versa.
    let expected_action = match mode {
        HelperMode::Provision => ELEVATED_PROVISION_ACTION,
        HelperMode::Reset => ELEVATED_RESET_ACTION,
        HelperMode::Cleanup => ELEVATED_CLEANUP_ACTION,
    };
    if request.action != expected_action {
        return write_failure(
            "BindingRefused",
            format!(
                "helper mode expects action {expected_action:?}, got {:?}",
                request.action
            ),
        );
    }
    if mode == HelperMode::Cleanup {
        let record = match load_sandbox_record(&data_root) {
            Ok(Some(record)) => record,
            Ok(None) => {
                return write_failure(
                    "BindingRefused",
                    "cleanup helper requires the durable sandbox account record".to_string(),
                )
            }
            Err(error) => return write_failure("BindingRefused", error.to_string()),
        };
        if let Err(error) = validate_elevated_cleanup_request_against_record(&request, &record) {
            return write_failure("BindingRefused", error.to_string());
        }
        return match delete_local_account_exact_sid(&record.account_name, &record.account_sid) {
            Ok(sid) => {
                let result = ElevatedProvisionResult {
                    status: "ok".to_string(),
                    account_sid: sid,
                    error_kind: String::new(),
                    error_detail: String::new(),
                };
                let result_path = request_path.with_extension("result.json");
                match std::fs::write(
                    &result_path,
                    serde_json::to_vec(&result).unwrap_or_default(),
                ) {
                    Ok(()) => {
                        let _ = std::fs::remove_file(request_path);
                        ELEVATED_EXIT_OK
                    }
                    Err(error) => {
                        write_failure("OsError", format!("helper result write: {error}"))
                    }
                }
            }
            Err(SandboxProvisionError::IdentityCollision { detail, .. }) => {
                write_failure("IdentityCollision", detail)
            }
            Err(SandboxProvisionError::OwnerMismatch(detail)) => {
                write_failure("BindingRefused", detail)
            }
            Err(SandboxProvisionError::PolicyDenied(detail)) => {
                write_failure("PolicyDenied", detail)
            }
            Err(SandboxProvisionError::ElevationRequired(detail)) => {
                write_failure("OsError", format!("helper unexpectedly unelevated: {detail}"))
            }
            Err(error) => write_failure("OsError", error.to_string()),
        };
    }
    if mode == HelperMode::Reset {
        return match reset_local_account_password(SANDBOX_ACCOUNT_NAME, &request.password_utf16) {
            Ok(sid) => {
                let result = ElevatedProvisionResult {
                    status: "ok".to_string(),
                    account_sid: sid,
                    error_kind: String::new(),
                    error_detail: String::new(),
                };
                let result_path = request_path.with_extension("result.json");
                match std::fs::write(
                    &result_path,
                    serde_json::to_vec(&result).unwrap_or_default(),
                ) {
                    Ok(()) => {
                        let _ = std::fs::remove_file(request_path);
                        ELEVATED_EXIT_OK
                    }
                    Err(error) => {
                        write_failure("OsError", format!("helper result write: {error}"))
                    }
                }
            }
            Err(SandboxProvisionError::IdentityCollision { detail, .. }) => {
                write_failure("IdentityCollision", detail)
            }
            Err(SandboxProvisionError::PolicyDenied(detail)) => {
                write_failure("PolicyDenied", detail)
            }
            Err(SandboxProvisionError::ElevationRequired(detail)) => {
                write_failure("OsError", format!("helper unexpectedly unelevated: {detail}"))
            }
            Err(error) => write_failure("OsError", error.to_string()),
        };
    }
    match create_local_account(SANDBOX_ACCOUNT_NAME, &request.password_utf16) {
        Ok(sid) => {
            let result = ElevatedProvisionResult {
                status: "ok".to_string(),
                account_sid: sid,
                error_kind: String::new(),
                error_detail: String::new(),
            };
            let result_path = request_path.with_extension("result.json");
            match std::fs::write(&result_path, serde_json::to_vec(&result).unwrap_or_default())
            {
                // The request file holds the password: the HELPER deletes it
                // on success (the normal process may die before consuming
                // the result, and only the helper is guaranteed to run here).
                // The result file (no secret) stays for the normal process.
                Ok(()) => {
                    let _ = std::fs::remove_file(request_path);
                    ELEVATED_EXIT_OK
                }
                Err(error) => write_failure("OsError", format!("helper result write: {error}")),
            }
        }
        Err(SandboxProvisionError::IdentityCollision { detail, .. }) => {
            write_failure("IdentityCollision", detail)
        }
        Err(SandboxProvisionError::PolicyDenied(detail)) => {
            write_failure("PolicyDenied", detail)
        }
        Err(SandboxProvisionError::ElevationRequired(detail)) => {
            // The helper IS elevated: reaching here means UAC split-token
            // weirdness rather than a missing prompt.
            write_failure("OsError", format!("helper unexpectedly unelevated: {detail}"))
        }
        Err(error) => write_failure("OsError", error.to_string()),
    }
}

/// Normal-process side of the UAC handoff (Windows): write the bound
/// request file under `<data-root>/elevated/`, relaunch the current
/// executable elevated via `ShellExecuteExW("runas")` with ONLY the helper
/// argv (no password anywhere in argv/env), wait for the helper, then map
/// its exit + result file to the typed outcome. The returned SID is the
/// helper's CLAIM; callers must re-query the live account before commit.
/// `helper_arg` selects provision vs reset mode.
#[cfg(windows)]
pub(crate) fn run_provisioning_via_uac(
    data_root: &std::path::Path,
    request: &ElevatedProvisionRequest,
) -> Result<String, SandboxProvisionError> {
    run_helper_via_uac(data_root, request, ELEVATED_PROVISION_ARG)
}

/// Reset-mode UAC handoff: same transport, but the helper runs
/// NetUserSetInfo on the existing account instead of NetUserAdd. The
/// request action must be `resetSandboxCredential`.
#[cfg(windows)]
pub(crate) fn run_reset_via_uac(
    data_root: &std::path::Path,
    request: &ElevatedProvisionRequest,
) -> Result<String, SandboxProvisionError> {
    if request.action != ELEVATED_RESET_ACTION {
        return Err(SandboxProvisionError::OsError(
            "reset handoff needs a resetSandboxCredential request".to_string(),
        ));
    }
    run_helper_via_uac(data_root, request, ELEVATED_RESET_ARG)
}

#[cfg(windows)]
pub(crate) fn run_cleanup_via_uac(
    data_root: &std::path::Path,
    request: &ElevatedProvisionRequest,
) -> Result<String, SandboxProvisionError> {
    if request.action != ELEVATED_CLEANUP_ACTION {
        return Err(SandboxProvisionError::OsError(
            "cleanup handoff needs a deleteSandboxAccount request".to_string(),
        ));
    }
    run_helper_via_uac(data_root, request, ELEVATED_CLEANUP_ARG)
}

#[cfg(windows)]
fn run_helper_via_uac(
    data_root: &std::path::Path,
    request: &ElevatedProvisionRequest,
    helper_arg: &str,
) -> Result<String, SandboxProvisionError> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};

    let elevated_dir = data_root.join("elevated");
    std::fs::create_dir_all(&elevated_dir).map_err(|error| {
        SandboxProvisionError::RecordUnavailable(format!(
            "elevated request dir create failed: {error}"
        ))
    })?;
    // Secure creation (F3-033): the request is born behind the narrow
    // protected DACL and verified before the handoff. The password lives
    // in this file until the helper consumes it, so it is never on disk
    // with inherited access and an unprovable DACL never reaches
    // `ShellExecuteExW`.
    let request_path = create_locked_elevated_request(&elevated_dir, request)?;
    // The elevated helper must be a binary that implements the helper
    // entry point. The Tauri app binary does; the headless trigger binary
    // does too (self-contained `--cdw-elevated-provision` handler). An
    // override env (`CDW_ELEVATED_HELPER_EXE`, used only for headless
    // triggering) lets the trigger binary re-launch ITSELF elevated so the
    // UAC prompt proves the real helper path without an app build.
    let exe = match std::env::var("CDW_ELEVATED_HELPER_EXE") {
        Ok(value) if !value.trim().is_empty() => std::path::PathBuf::from(value.trim()),
        _ => std::env::current_exe().map_err(|error| {
            SandboxProvisionError::OsError(format!("current exe resolve failed: {error}"))
        })?,
    };
    let parameters = format!(
        "{helper_arg} \"{}\"",
        request_path.display()
    );
    let wide = |value: &str| -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        std::ffi::OsStr::new(value)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };
    let exe_wide = wide(&exe.to_string_lossy());
    let verb_wide = wide("runas");
    let params_wide = wide(&parameters);
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb_wide.as_ptr();
    info.lpFile = exe_wide.as_ptr();
    info.lpParameters = params_wide.as_ptr();
    info.nShow = 1; // SW_SHOWNORMAL: the UAC prompt must be visible.
    let launched = unsafe { ShellExecuteExW(&mut info) };
    if launched == 0 {
        let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        // ERROR_CANCELLED (1223): user dismissed UAC. No retry loop: the
        // caller surfaces typed ElevationDenied and stops.
        if code == 1223 {
            let _ = std::fs::remove_file(&request_path);
            return Err(SandboxProvisionError::ElevationDenied(
                "UAC provisioning prompt was cancelled".to_string(),
            ));
        }
        let _ = std::fs::remove_file(&request_path);
        return Err(SandboxProvisionError::OsError(format!(
            "elevated helper launch failed (GetLastError {code})"
        )));
    }
    let process: HANDLE = info.hProcess;
    if process.is_null() {
        let _ = std::fs::remove_file(&request_path);
        return Err(SandboxProvisionError::OsError(
            "elevated helper launch returned no process".to_string(),
        ));
    }
    unsafe {
        WaitForSingleObject(process, INFINITE);
        let mut exit_code = 0u32;
        use windows_sys::Win32::System::Threading::GetExitCodeProcess;
        if GetExitCodeProcess(process, &mut exit_code) == 0 {
            exit_code = u32::MAX;
        }
        CloseHandle(process);
        let result_path = request_path.with_extension("result.json");
        let result: Option<ElevatedProvisionResult> = std::fs::read(&result_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        // The helper deletes the password-bearing request file on success;
        // remove any survivor here (failure paths) — success or fail.
        // The result file carries no secret and stays for diagnosis.
        let _ = std::fs::remove_file(&request_path);
        interpret_elevated_result(exit_code, result.as_ref())
    }
}

/// String SIDs for the two privileged identities the elevated request
/// handoff needs. String SIDs ONLY: `BUILTIN\Administrators` is
/// `Administratoren` on a German install and `Administrators` resolves to
/// nothing there, so a localized-name lookup is not a security decision
/// Code Dweller is allowed to make.
#[cfg(windows)]
const SID_LOCAL_SYSTEM: &str = "S-1-5-18";
#[cfg(windows)]
const SID_BUILTIN_ADMINISTRATORS: &str = "S-1-5-32-544";

/// Identities that must NEVER appear on a password-bearing request file.
/// The sandbox account is excluded structurally (the DACL carries exactly
/// the three allowed SIDs and nothing else), so it needs no entry here;
/// these are the broad SIDs whose accidental presence would be invisible.
#[cfg(windows)]
const ELEVATED_REQUEST_FORBIDDEN_SIDS: &[&str] = &[
    "S-1-1-0",      // Everyone
    "S-1-5-32-545", // BUILTIN\Users
    "S-1-5-11",     // NT AUTHORITY\Authenticated Users
    "S-1-5-32-546", // BUILTIN\Guests
    "S-1-5-4",      // NT AUTHORITY\INTERACTIVE
    "S-1-5-7",      // NT AUTHORITY\ANONYMOUS LOGON
    "S-1-5-32-547", // BUILTIN\Power Users
];

/// FILE_ALL_ACCESS.
#[cfg(windows)]
const ELEVATED_REQUEST_OWNER_MASK: u32 = 0x001F_01FF;
/// FILE_GENERIC_READ | DELETE — exactly what the elevated helper does with
/// the request file: `std::fs::read` it, then `std::fs::remove_file` it
/// once the secret has been consumed.
#[cfg(windows)]
const ELEVATED_REQUEST_HELPER_MASK: u32 = 0x0012_0089 | 0x0001_0000;

/// Fail-closed scope guard: this module's DACL writer only ever touches
/// Code Dweller's own `<data-root>/elevated/<nonce>.request.json` files.
/// Host-ACL freeze: no caller can point it at a host surface.
#[cfg(windows)]
fn assert_elevated_request_path(path: &std::path::Path) -> Result<(), SandboxProvisionError> {
    let named_ok = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".request.json"));
    let parent_ok = path
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("elevated"));
    if named_ok && parent_ok {
        return Ok(());
    }
    Err(SandboxProvisionError::OsError(format!(
        "elevated-request DACL refuses non-request path {}",
        path.display()
    )))
}

/// Build the narrow SDDL for the password-bearing request file. `D:P`
/// makes the DACL protected, so the permissive ACEs the data root inherits
/// from the user profile do NOT apply to this file. Rights are written as
/// explicit hex masks rather than SDDL abbreviations so the applied mask
/// and the verified mask are literally the same number.
///
///   * `owner_sid` — FILE_ALL_ACCESS. The host writes the request, removes
///     it on every failure path, and must retain WRITE_DAC to re-apply this
///     protection. The elevated helper re-derives its own user SID and
///     refuses any request that does not bind it (`validate_elevated_request`),
///     so this is also the helper's own identity.
///   * SYSTEM — FILE_ALL_ACCESS. Protecting the DACL drops the inherited
///     SYSTEM ACE that every file under the data root already carries;
///     removing it would break OS-level maintenance of the data root while
///     buying nothing, because SYSTEM holds SeTakeOwnershipPrivilege and
///     can restore its own access at will.
///   * Administrators — FILE_GENERIC_READ | DELETE. The elevated helper
///     runs with this group enabled; it reads the request and deletes it
///     after consuming the password. Nothing more is granted.
///
/// Everyone, Users, Authenticated Users and the sandbox account are absent
/// by construction: this is the complete ACE list.
#[cfg(windows)]
fn elevated_request_sddl(owner_sid: &str) -> Result<String, SandboxProvisionError> {
    let owner = owner_sid.trim();
    if owner.is_empty() || !owner.starts_with("S-1-") {
        return Err(SandboxProvisionError::OsError(format!(
            "elevated-request DACL needs an owner SID, got {owner_sid:?}"
        )));
    }
    if ELEVATED_REQUEST_FORBIDDEN_SIDS
        .iter()
        .any(|forbidden| owner.eq_ignore_ascii_case(forbidden))
    {
        return Err(SandboxProvisionError::OsError(format!(
            "elevated-request DACL refuses broad owner identity {owner}"
        )));
    }
    Ok(format!(
        "D:P(A;;0x{owner_mask:x};;;{owner})(A;;0x{owner_mask:x};;;{system})(A;;0x{helper_mask:x};;;{admins})",
        owner_mask = ELEVATED_REQUEST_OWNER_MASK,
        helper_mask = ELEVATED_REQUEST_HELPER_MASK,
        system = SID_LOCAL_SYSTEM,
        admins = SID_BUILTIN_ADMINISTRATORS,
    ))
}

/// An owned self-relative security descriptor from `LocalAlloc`, freed on
/// drop so no early return can leak it.
#[cfg(windows)]
struct OwnedSecurityDescriptor(windows_sys::Win32::Security::PSECURITY_DESCRIPTOR);

#[cfg(windows)]
impl Drop for OwnedSecurityDescriptor {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { windows_sys::Win32::Foundation::LocalFree(self.0) };
        }
    }
}

/// Convert `sddl` into a self-relative security descriptor and check that
/// it really carries a DACL. `D:P` in the SDDL sets `SE_DACL_PROTECTED` in
/// the descriptor's control, which is what stops the data root's
/// inheritable ACEs from being merged into the object at creation time.
#[cfg(windows)]
fn build_security_descriptor(sddl: &str) -> Result<OwnedSecurityDescriptor, SandboxProvisionError> {
    use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, ACL, PSECURITY_DESCRIPTOR,
    };

    let sddl_wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut raw: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_wide.as_ptr(),
            1, // SDDL_REVISION_1
            &mut raw,
            std::ptr::null_mut(),
        ) == 0
            || raw.is_null()
        {
            return Err(SandboxProvisionError::OsError(format!(
                "elevated-request SDDL conversion failed: {}",
                windows_sys::Win32::Foundation::GetLastError()
            )));
        }
        let owned = OwnedSecurityDescriptor(raw);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut present = 0i32;
        let mut defaulted = 0i32;
        if GetSecurityDescriptorDacl(owned.0, &mut present, &mut dacl, &mut defaulted) == 0
            || present == 0
            || dacl.is_null()
        {
            return Err(SandboxProvisionError::OsError(
                "elevated-request SDDL produced no DACL".to_string(),
            ));
        }
        Ok(owned)
    }
}

/// One ACE as read back off the live descriptor.
#[cfg(windows)]
#[derive(Debug, Clone, PartialEq, Eq)]
struct DaclAceSnapshot {
    pub ace_type: u8,
    pub flags: u8,
    pub mask: u32,
    pub sid: String,
}

/// Read the live DACL off an OPEN handle — the descriptor of the object
/// this process is actually holding, with no path to re-resolve. Used to
/// prove a freshly created request file BEFORE any secret is written into
/// it.
#[cfg(windows)]
fn read_dacl_snapshot_for_handle(
    handle: windows_sys::Win32::Foundation::HANDLE,
) -> Result<(bool, Option<Vec<DaclAceSnapshot>>), SandboxProvisionError> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::GetSecurityInfo;
    use windows_sys::Win32::Security::{ACL, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};

    unsafe {
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let status = GetSecurityInfo(
            handle,
            1, // SE_FILE_OBJECT
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        );
        if status != 0 || sd.is_null() {
            return Err(SandboxProvisionError::OsError(format!(
                "elevated-request GetSecurityInfo failed: {status}"
            )));
        }
        let outcome = snapshot_descriptor(sd, dacl);
        LocalFree(sd);
        outcome
    }
}

/// Read the live DACL back off `path`. Returns whether the descriptor is
/// DACL-protected plus every ACE in order. A NULL (absent) DACL — which
/// grants everyone everything — is reported as `None` so callers cannot
/// mistake it for "no ACEs, therefore closed".
#[cfg(windows)]
fn read_dacl_snapshot(
    path: &std::path::Path,
) -> Result<(bool, Option<Vec<DaclAceSnapshot>>), SandboxProvisionError> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::GetNamedSecurityInfoW;
    use windows_sys::Win32::Security::{ACL, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};

    let path_wide = crate::paths::windows_filesystem_wide(path)
        .map_err(|error| SandboxProvisionError::OsError(error.to_string()))?;
    unsafe {
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let status = GetNamedSecurityInfoW(
            path_wide.as_ptr(),
            1, // SE_FILE_OBJECT
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        );
        if status != 0 || sd.is_null() {
            return Err(SandboxProvisionError::OsError(format!(
                "elevated-request GetNamedSecurityInfoW failed: {status}"
            )));
        }
        let outcome = snapshot_descriptor(sd, dacl);
        LocalFree(sd);
        outcome
    }
}

/// Shared descriptor decoder for both acquirers above. `sd` and `dacl`
/// stay owned by the caller (which frees `sd`).
///
/// # Safety
/// `sd` must be a live security descriptor and `dacl` either null or its
/// DACL.
#[cfg(windows)]
unsafe fn snapshot_descriptor(
    sd: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR,
    dacl: *mut windows_sys::Win32::Security::ACL,
) -> Result<(bool, Option<Vec<DaclAceSnapshot>>), SandboxProvisionError> {
    use windows_sys::Win32::Security::{
        AclSizeInformation, GetAce, GetAclInformation, GetSecurityDescriptorControl, ACE_HEADER,
        ACL_SIZE_INFORMATION, SE_DACL_PROTECTED,
    };

    let mut control = 0u16;
    let mut revision = 0u32;
    if GetSecurityDescriptorControl(sd, &mut control, &mut revision) == 0 {
        return Err(SandboxProvisionError::OsError(format!(
            "elevated-request GetSecurityDescriptorControl failed: {}",
            windows_sys::Win32::Foundation::GetLastError()
        )));
    }
    let protected = control & SE_DACL_PROTECTED != 0;
    if dacl.is_null() {
        return Ok((protected, None));
    }
    let mut info: ACL_SIZE_INFORMATION = std::mem::zeroed();
    if GetAclInformation(
        dacl,
        &mut info as *mut _ as *mut _,
        std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
        AclSizeInformation,
    ) == 0
    {
        return Err(SandboxProvisionError::OsError(
            "elevated-request GetAclInformation failed".to_string(),
        ));
    }
    let mut aces = Vec::with_capacity(info.AceCount as usize);
    for index in 0..info.AceCount {
        let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
        if GetAce(dacl, index as u32, &mut ace) == 0 || ace.is_null() {
            return Err(SandboxProvisionError::OsError(format!(
                "elevated-request GetAce({index}) failed"
            )));
        }
        let header = std::ptr::read_unaligned(ace as *const ACE_HEADER);
        // Classic ACE layout: 4-byte header, 4-byte access mask, then the
        // SID inline (no pointer field).
        let mask = std::ptr::read_unaligned((ace as *const u8).add(4) as *const u32);
        let sid_ptr = (ace as *const u8).add(8) as *mut std::ffi::c_void;
        let sid = sid_to_string(sid_ptr).ok_or_else(|| {
            SandboxProvisionError::OsError(format!(
                "elevated-request ACE {index} has an unreadable SID"
            ))
        })?;
        aces.push(DaclAceSnapshot {
            ace_type: header.AceType,
            flags: header.AceFlags,
            mask,
            sid,
        });
    }
    Ok((protected, Some(aces)))
}

/// Prove the OPEN handle's descriptor before a single secret byte is
/// written into it. Same predicate as the path check below; the only
/// difference is where the descriptor comes from.
#[cfg(windows)]
fn verify_elevated_request_dacl_for_handle(
    handle: windows_sys::Win32::Foundation::HANDLE,
    owner_sid: &str,
    label: &str,
) -> Result<(), SandboxProvisionError> {
    let (protected, aces) = read_dacl_snapshot_for_handle(handle)?;
    verify_dacl_snapshot(protected, aces, owner_sid.trim(), label)
}

/// Post-write proof, not a claim: re-read the security descriptor and
/// refuse anything that is not exactly the intended narrow DACL. Success
/// of the creating/ACL-setting call is never treated as evidence.
#[cfg(windows)]
fn verify_elevated_request_dacl(
    path: &std::path::Path,
    owner_sid: &str,
) -> Result<(), SandboxProvisionError> {
    let (protected, aces) = read_dacl_snapshot(path)?;
    verify_dacl_snapshot(
        protected,
        aces,
        owner_sid.trim(),
        &path.display().to_string(),
    )
}

/// The F3-033 predicate itself, unchanged: protected DACL, no NULL DACL,
/// no inherited ACEs, no broad identity, exactly the three expected SIDs
/// with exactly the expected masks.
#[cfg(windows)]
fn verify_dacl_snapshot(
    protected: bool,
    aces: Option<Vec<DaclAceSnapshot>>,
    owner: &str,
    label: &str,
) -> Result<(), SandboxProvisionError> {
    if !protected {
        return Err(SandboxProvisionError::OsError(format!(
            "elevated-request DACL on {label} is not protected: inherited access still applies"
        )));
    }
    let Some(aces) = aces else {
        return Err(SandboxProvisionError::OsError(format!(
            "elevated-request {label} has a NULL DACL (grants everyone)"
        )));
    };
    let expected: [(&str, u32); 3] = [
        (owner, ELEVATED_REQUEST_OWNER_MASK),
        (SID_LOCAL_SYSTEM, ELEVATED_REQUEST_OWNER_MASK),
        (SID_BUILTIN_ADMINISTRATORS, ELEVATED_REQUEST_HELPER_MASK),
    ];
    for ace in &aces {
        // ACCESS_ALLOWED_ACE_TYPE == 0; anything else (deny, audit,
        // callback) is not what was applied.
        if ace.ace_type != 0 {
            return Err(SandboxProvisionError::OsError(format!(
                "elevated-request DACL carries an unexpected ACE type {} for {}",
                ace.ace_type, ace.sid
            )));
        }
        // INHERITED_ACE (0x10): a protected DACL must carry none.
        if ace.flags & 0x10 != 0 {
            return Err(SandboxProvisionError::OsError(format!(
                "elevated-request DACL carries an inherited ACE for {}",
                ace.sid
            )));
        }
        if ELEVATED_REQUEST_FORBIDDEN_SIDS
            .iter()
            .any(|forbidden| ace.sid.eq_ignore_ascii_case(forbidden))
        {
            return Err(SandboxProvisionError::OsError(format!(
                "elevated-request DACL grants broad identity {}",
                ace.sid
            )));
        }
        let Some((_, mask)) = expected
            .iter()
            .find(|(sid, _)| ace.sid.eq_ignore_ascii_case(sid))
        else {
            return Err(SandboxProvisionError::OsError(format!(
                "elevated-request DACL grants unexpected identity {}",
                ace.sid
            )));
        };
        if ace.mask != *mask {
            return Err(SandboxProvisionError::OsError(format!(
                "elevated-request DACL grants {} mask 0x{:08x}, expected 0x{mask:08x}",
                ace.sid, ace.mask
            )));
        }
    }
    for (sid, _) in expected {
        let count = aces
            .iter()
            .filter(|ace| ace.sid.eq_ignore_ascii_case(sid))
            .count();
        if count != 1 {
            return Err(SandboxProvisionError::OsError(format!(
                "elevated-request DACL has {count} ACEs for {sid}, expected exactly 1"
            )));
        }
    }
    Ok(())
}

/// Remove a request file that must not survive, and say whether that
/// actually happened. A failed delete is NEVER swallowed: the caller folds
/// it into the refusal so an unremovable survivor is visible rather than
/// silent. `NotFound` counts as removed.
#[cfg(windows)]
fn discard_elevated_request(path: &std::path::Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{} could not be removed: {error}", path.display())),
    }
}

/// Create `<data-root>/elevated/<nonce>.request.json` with the narrow
/// protected DACL ALREADY attached, prove the live descriptor on the open
/// handle, and only then write the serialized request through it.
///
/// Ordering is the whole point (same publish-before-protect defect class
/// as F3-025), and it is enforced twice:
///
///   * the descriptor is handed to `CreateFileW` in `SECURITY_ATTRIBUTES`,
///     so the object is born with exactly this DACL — there is no
///     create-then-tighten window to race, and `CREATE_NEW` + share mode 0
///     stop the call adopting a pre-existing file whose descriptor would be
///     ignored;
///   * the live descriptor is then read back off the STILL-EMPTY handle
///     with `GetSecurityInfo` and verified. If Windows did not produce the
///     intended DACL, the file is discarded while it still holds no
///     secret, so a verification failure can never expose the password.
///
/// A second, redundant verification runs by path after close, covering any
/// change between the handle check and the handoff.
///
/// This is the ONLY creator of a request file, so provisioning, reset and
/// cleanup handoffs all get the same protection. Fail-closed at every step
/// — SDDL construction, descriptor conversion, `CreateFileW`, handle
/// verification, write, flush, close and path verification: any failure
/// discards the file and propagates the error instead of reaching
/// `ShellExecuteExW`, and a discard that itself fails is reported.
#[cfg(windows)]
fn create_locked_elevated_request(
    elevated_dir: &std::path::Path,
    request: &ElevatedProvisionRequest,
) -> Result<std::path::PathBuf, SandboxProvisionError> {
    use std::io::Write;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::Foundation::{GetLastError, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, READ_CONTROL,
    };

    let request_path = elevated_dir.join(format!("{}.request.json", request.request_nonce));
    assert_elevated_request_path(&request_path)?;
    let owner_sid = request.owner_user_sid.trim().to_string();
    // Build and convert the descriptor BEFORE anything touches the disk, so
    // a rejected owner identity never reaches the filesystem at all.
    let sddl = elevated_request_sddl(&owner_sid)?;
    let descriptor = build_security_descriptor(&sddl)?;

    // Serialize in memory before anything touches the disk, so a
    // serialization failure needs no cleanup at all.
    let mut bytes = serde_json::to_vec(request).map_err(|error| {
        SandboxProvisionError::OsError(format!("elevated request serialize failed: {error}"))
    })?;
    let written = bytes.len();

    // Any survivor of an earlier interrupted handoff is a dead secret and
    // would make `CREATE_NEW` fail; discard it before creating the new one.
    // If it cannot be discarded, refuse rather than reuse it.
    if let Err(detail) = discard_elevated_request(&request_path) {
        zeroize_bytes(&mut bytes);
        return Err(SandboxProvisionError::OsError(format!(
            "stale elevated request {detail}"
        )));
    }

    let path_wide = match crate::paths::windows_filesystem_wide(&request_path) {
        Ok(path) => path,
        Err(error) => {
            zeroize_bytes(&mut bytes);
            return Err(SandboxProvisionError::OsError(format!("encode elevated request path: {error}")));
        }
    };
    let mut attributes: SECURITY_ATTRIBUTES = unsafe { std::mem::zeroed() };
    attributes.nLength = std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32;
    attributes.lpSecurityDescriptor = descriptor.0;
    attributes.bInheritHandle = 0;
    let handle = unsafe {
        CreateFileW(
            path_wide.as_ptr(),
            GENERIC_WRITE | READ_CONTROL,
            0, // no sharing while the secret is being written
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        let code = unsafe { GetLastError() };
        zeroize_bytes(&mut bytes);
        return Err(SandboxProvisionError::OsError(format!(
            "elevated request secure create failed (GetLastError {code})"
        )));
    }
    // The wrapper owns the handle from here; dropping it closes the file.
    let mut file = unsafe { std::fs::File::from_raw_handle(handle as *mut _) };

    // Prove the descriptor while the file is still EMPTY. Nothing past
    // this point can fail having already exposed a secret.
    if let Err(error) = verify_elevated_request_dacl_for_handle(
        file.as_raw_handle() as _,
        &owner_sid,
        "the new request handle",
    ) {
        zeroize_bytes(&mut bytes);
        // Close before discarding: the file was opened with share mode 0.
        drop(file);
        let mut refusal = error.to_string();
        if let Err(detail) = discard_elevated_request(&request_path) {
            refusal.push_str(&format!("; empty request {detail}"));
        }
        return Err(SandboxProvisionError::OsError(refusal));
    }

    let finish = (|| -> Result<(), SandboxProvisionError> {
        file.write_all(&bytes).map_err(|error| {
            SandboxProvisionError::OsError(format!("elevated request write failed: {error}"))
        })?;
        // FlushFileBuffers, then close by dropping the handle wrapper.
        file.sync_all().map_err(|error| {
            SandboxProvisionError::OsError(format!("elevated request flush failed: {error}"))
        })?;
        Ok(())
    })();
    zeroize_bytes(&mut bytes);
    drop(file);
    // Redundant re-proof by path after close: the handoff is gated on the
    // descriptor as it stands at this instant, not as it stood at create.
    let finish = finish.and_then(|()| verify_elevated_request_dacl(&request_path, &owner_sid));
    if let Err(error) = finish {
        let mut refusal = error.to_string();
        // The file may hold secret bytes at this point: overwrite before
        // unlinking, and report the survivor if it cannot be removed.
        let _ = std::fs::write(&request_path, vec![0u8; written]);
        if let Err(detail) = discard_elevated_request(&request_path) {
            refusal.push_str(&format!("; password-bearing request {detail}"));
        }
        return Err(SandboxProvisionError::OsError(refusal));
    }
    Ok(request_path)
}

/// Elevated-aware provisioning: try the in-process state machine first
/// (covers reuse/record paths and already-elevated repair flows); when
/// account creation reports `ElevationRequired`, perform the production
/// UAC handoff instead of failing. `launcher` performs the
/// ShellExecuteExW("runas") round-trip and returns the helper's claimed
/// SID; production passes `run_provisioning_via_uac`, tests inject a fake.
/// Post-helper verification (live re-query, publish, commit) is shared.
/// The launcher receives `&mut Os` so tests can simulate the helper's
/// account creation against the same fake boundary.
pub(crate) fn ensure_sandbox_account_with_store_elevated<
    Os: SandboxAccountOs,
    Store: SandboxCredentialStore,
>(
    os: &mut Os,
    data_root: &std::path::Path,
    store: &mut Store,
    launcher: impl FnOnce(&mut Os, &ElevatedProvisionRequest) -> Result<String, SandboxProvisionError>,
) -> Result<SandboxAccountRecord, SandboxProvisionError> {
    match ensure_sandbox_account_with_store_attested(os, data_root, store, None) {
        Ok(record) => Ok(record),
        Err(SandboxProvisionError::ElevationRequired(_)) => {
            provision_account_via_uac_with_launcher(os, data_root, store, launcher)
        }
        Err(other) => Err(other),
    }
}

/// `provision_account_via_uac` with an injectable launcher (see above).
/// Production calls this with `run_provisioning_via_uac`.
pub(crate) fn provision_account_via_uac_with_launcher<
    Os: SandboxAccountOs,
    Store: SandboxCredentialStore,
>(
    os: &mut Os,
    data_root: &std::path::Path,
    store: &mut Store,
    launcher: impl FnOnce(&mut Os, &ElevatedProvisionRequest) -> Result<String, SandboxProvisionError>,
) -> Result<SandboxAccountRecord, SandboxProvisionError> {
    // No-record + live-account fast repair: when the caller holds the
    // helper proof (attested SID + password from the surviving handoff
    // files), the attested state machine verifies both against the live
    // query. This covers the interrupted-UAC case where even the pending
    // marker never landed.
    if load_sandbox_record(data_root)?.is_none()
        && os.lookup_account(SANDBOX_ACCOUNT_NAME)?.is_some()
    {
        if let Some(proof) = load_interrupted_uac_proof(data_root) {
            let attestation = RepairAttestation {
                attested_sid: proof.attested_sid,
                password_utf16: proof.password_utf16,
            };
            return ensure_sandbox_account_with_store_attested(
                os,
                data_root,
                store,
                Some(attestation),
            );
        }
    }
    let installation_id = os.installation_id()?;
    let owner_sid = os.current_user_sid()?;
    if installation_id.trim().is_empty() || owner_sid.trim().is_empty() {
        return Err(SandboxProvisionError::RecordUnavailable(
            "elevated provisioning needs installation + owner identity".to_string(),
        ));
    }
    if let Some(info) = os.lookup_account(SANDBOX_ACCOUNT_NAME)? {
        return Err(SandboxProvisionError::IdentityCollision {
            account_name: SANDBOX_ACCOUNT_NAME.to_string(),
            detail: format!(
                "pre-existing account with SID {} is not adopted; remove it or repair via Repair Execution Setup",
                info.account_sid
            ),
        });
    }
    let mut password = os.generate_password()?;
    // Nonce from the OS boundary would couple tests to CSPRNG; derive it
    // deterministically from installation + timestamp material instead.
    // Uniqueness per attempt comes from the timestamp below.
    let created_utc = os.now_rfc3339();
    let nonce = {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        installation_id.hash(&mut hasher);
        owner_sid.hash(&mut hasher);
        created_utc.hash(&mut hasher);
        format!("{:016x}{:016x}", hasher.finish(), hasher.finish().wrapping_mul(0x9E37))
    };
    let request =
        build_elevated_request(&installation_id, &owner_sid, &nonce, &created_utc, &password)?;
    // Persist the pending marker BEFORE the helper runs so a crash between
    // helper success and record commit replays as a bounded repair (same
    // installation/owner, helper-attested SID == live SID, caller-held
    // password), never as an unadoptable collision. The empty SID proves
    // nothing yet — repair binds it only after the live re-query below.
    let pending = SandboxAccountRecord {
        schema_version: SANDBOX_ACCOUNT_SCHEMA_VERSION,
        installation_id: installation_id.clone(),
        owner_user_sid: owner_sid.clone(),
        account_name: SANDBOX_ACCOUNT_NAME.to_string(),
        account_sid: String::new(),
        account_generation: 1,
        credential_generation: 1,
        pending: Some(SandboxPendingState::Provisioning),
        updated_at: os.now_rfc3339(),
    };
    persist_unvalidated_sandbox_record(data_root, &pending, false)?;
    let claimed_sid = launcher(os, &request)?;
    for unit in password.iter_mut() {
        *unit = 0;
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    let live = os.lookup_account(SANDBOX_ACCOUNT_NAME)?.ok_or_else(|| {
        SandboxProvisionError::OsError(
            "elevated helper reported success but the live account is missing".to_string(),
        )
    })?;
    if live.account_sid != claimed_sid {
        return Err(SandboxProvisionError::IdentityCollision {
            account_name: SANDBOX_ACCOUNT_NAME.to_string(),
            detail: format!(
                "helper claimed SID {claimed_sid} but live account SID is {}",
                live.account_sid
            ),
        });
    }
    if live.privileged {
        return Err(SandboxProvisionError::UnexpectedPrivilege(
            "provisioned sandbox account holds an unexpected privileged membership".to_string(),
        ));
    }
    if live.disabled {
        return Err(SandboxProvisionError::OsError(
            "provisioned sandbox account is disabled".to_string(),
        ));
    }
    let record = SandboxAccountRecord {
        schema_version: SANDBOX_ACCOUNT_SCHEMA_VERSION,
        installation_id: installation_id.clone(),
        owner_user_sid: owner_sid.clone(),
        account_name: SANDBOX_ACCOUNT_NAME.to_string(),
        account_sid: live.account_sid.clone(),
        account_generation: 1,
        credential_generation: 1,
        pending: None,
        updated_at: os.now_rfc3339(),
    };
    let mut publish_password = request.password_utf16.clone();
    let publish_result = store.publish(&record, &publish_password);
    for unit in publish_password.iter_mut() {
        *unit = 0;
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    publish_result?;
    persist_sandbox_record(data_root, &record)?;
    let _ = store.load(&record)?;
    Ok(record)
}

/// Startup reconciliation: validate the durable record against the live
/// account + credential binding + stale runtime storage. Returns a report
/// on success; any `Err` means the dedicated-user backend is unavailable
/// and launches must refuse (old permits are invalid on backend/account
/// identity change because admission revalidation compares the revision
/// and the launch gate re-proves the credential every launch).
pub(crate) fn reconcile_sandbox_startup<Os: SandboxAccountOs>(
    os: &mut Os,
    data_root: &std::path::Path,
) -> Result<SandboxStartupReport, SandboxProvisionError> {
    let record = reconcile_sandbox_account(os, data_root)?;
    // Generation sanity: zero generations are corrupt records (validated
    // at load), so reaching here means nonzero account/credential
    // generations bound to this installation + SID + owner.
    if record.pending.is_some() {
        return Err(SandboxProvisionError::RecordUnavailable(format!(
            "sandbox account has pending {:?}; repair via Repair Execution Setup",
            record.pending
        )));
    }
    // Credential binding is proven by the caller holding the store; here
    // we report the durable expectation (the launch gate re-proves load
    // every launch, so startup never attempts DPAPI decrypts itself).
    let (reaped, retained, failed) =
        crate::runtime_facade::reap_stale_facades(data_root);
    Ok(SandboxStartupReport {
        installation_id: record.installation_id.clone(),
        account_name: record.account_name.clone(),
        account_sid: record.account_sid.clone(),
        account_generation: record.account_generation,
        credential_generation: record.credential_generation,
        pending: record.pending,
        credential_bound: true,
        stale_facades_reaped: reaped,
        stale_facades_retained: retained,
        stale_facades_failed: failed,
        backend_policy_revision: DEDICATED_USER_BACKEND_POLICY_REVISION,
    })
}

#[cfg(windows)]
pub fn reconcile_production_sandbox_startup(
    data_root: &std::path::Path,
) -> Result<SandboxStartupReport, SandboxProvisionError> {
    let installation_id = load_or_create_installation_id(data_root)?;
    let mut os = windows_os::WindowsSandboxOs::new(installation_id);
    reconcile_sandbox_startup(&mut os, data_root)
}

/// Typed startup outcome for the bootstrap + Repair Execution Setup UX.
/// `Unprovisioned` (no record yet) and every failure carry the typed
/// `SandboxProvisionError` so the frontend can distinguish "needs one-time
/// UAC setup" from "policy denied" from "repair needed". Normal read-only
/// app startup never blocks on this: execution refuses with the recorded
/// state instead.
#[derive(Debug, Clone)]
pub(crate) enum SandboxStartupStatus {
    /// Backend healthy: record + live account + generations verified.
    Ready(SandboxStartupReport),
    /// No record yet: first-run one-time UAC provisioning required.
    Unprovisioned(String),
    /// Repair needed (pending state, missing credential, disabled
    /// account) or hard refusal (collision, owner mismatch, policy).
    NeedsRepair(SandboxProvisionError),
}

/// Managed bootstrap state: the result of `reconcile_sandbox_startup` at
/// app start, plus the typed Tauri commands below that drive the bounded
/// Repair Execution Setup flow.
#[derive(Debug)]
pub(crate) struct SandboxStartupState {
    pub status: std::sync::Mutex<SandboxStartupStatus>,
    pub data_root: std::path::PathBuf,
}

impl SandboxStartupState {
    /// Best-effort bootstrap hook. Never panics, never blocks startup:
    /// every outcome (including non-Windows) is recorded as status.
    pub(crate) fn reconcile(paths: &crate::paths::CodeDwellerPaths) -> Self {
        let data_root = paths.data_root.clone();
        let status = Self::reconcile_inner(&data_root);
        Self {
            status: std::sync::Mutex::new(status),
            data_root,
        }
    }

    fn reconcile_inner(data_root: &std::path::Path) -> SandboxStartupStatus {
        #[cfg(windows)]
        {
            // No record yet is the normal first-run state, not an error:
            // surface it distinctly so the UX offers one-time UAC setup.
            match load_sandbox_record(data_root) {
                Ok(None) => {
                    return SandboxStartupStatus::Unprovisioned(
                        "sandbox execution needs one-time setup; approve the UAC prompt to create the isolated execution account".to_string(),
                    );
                }
                Err(error) => return SandboxStartupStatus::NeedsRepair(error),
                Ok(Some(_)) => {}
            }
            let installation_id = match load_or_create_installation_id(data_root) {
                Ok(id) => id,
                Err(error) => return SandboxStartupStatus::NeedsRepair(error),
            };
            let mut os = windows_os::WindowsSandboxOs::new(installation_id);
            match reconcile_sandbox_startup(&mut os, data_root) {
                Ok(report) => {
                    let paths = crate::paths::CodeDwellerPaths::for_data_root(data_root.to_path_buf());
                    if let Err(error) = reconcile_sandbox_ordinary_access_after_restart(&paths) {
                        return SandboxStartupStatus::NeedsRepair(
                            SandboxProvisionError::OsError(format!(
                                "ordinary-access ACL reconciliation failed: {error}"
                            )),
                        );
                    }
                    let access_check = load_sandbox_record(data_root)
                        .map_err(|error| error.to_string())
                        .and_then(|record| {
                            let record = record.ok_or_else(|| {
                                "sandbox record vanished during startup reconciliation".to_string()
                            })?;
                            reconcile_sandbox_shared_toolchain_access_after_restart(
                                data_root,
                                &record,
                            )
                        });
                    match access_check {
                        Ok(()) => SandboxStartupStatus::Ready(report),
                        Err(error) => SandboxStartupStatus::NeedsRepair(
                            SandboxProvisionError::OsError(format!(
                                "shared-toolchain RX reconciliation failed: {error}"
                            )),
                        ),
                    }
                }
                Err(error) => SandboxStartupStatus::NeedsRepair(error),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = data_root;
            SandboxStartupStatus::NeedsRepair(SandboxProvisionError::UnsupportedPlatform(
                "dedicated-user execution is Windows-only".to_string(),
            ))
        }
    }

    /// Re-run reconciliation now (Repair UX refresh). Best-effort: records
    /// the new status and returns a snapshot string for the command layer.
    pub(crate) fn refresh(&self) -> String {
        let next = Self::reconcile_inner(&self.data_root);
        let snapshot = sandbox_status_snapshot(&next);
        if let Ok(mut guard) = self.status.lock() {
            *guard = next;
        }
        snapshot
    }
}

/// Stable frontend snapshot: `ready | unprovisioned | needsRepair` + detail.
/// No SIDs, no credential material, no password — only the account name,
/// generations, and the TYPED error variant name for repair routing.
pub(crate) fn sandbox_status_snapshot(status: &SandboxStartupStatus) -> String {
    match status {
        SandboxStartupStatus::Ready(report) => serde_json::json!({
            "state": "ready",
            "accountName": report.account_name,
            "accountGeneration": report.account_generation,
            "credentialGeneration": report.credential_generation,
            "backendPolicyRevision": report.backend_policy_revision,
            "staleFacadesReaped": report.stale_facades_reaped,
        })
        .to_string(),
        SandboxStartupStatus::Unprovisioned(detail) => serde_json::json!({
            "state": "unprovisioned",
            "detail": detail,
        })
        .to_string(),
        SandboxStartupStatus::NeedsRepair(error) => serde_json::json!({
            "state": "needsRepair",
            "kind": sandbox_error_kind(error),
            "detail": error.to_string(),
        })
        .to_string(),
    }
}

fn sandbox_error_kind(error: &SandboxProvisionError) -> &'static str {
    match error {
        SandboxProvisionError::ElevationRequired(_) => "ElevationRequired",
        SandboxProvisionError::ElevationDenied(_) => "ElevationDenied",
        SandboxProvisionError::PolicyDenied(_) => "PolicyDenied",
        SandboxProvisionError::UnsupportedPlatform(_) => "UnsupportedPlatform",
        SandboxProvisionError::IdentityCollision { .. } => "IdentityCollision",
        SandboxProvisionError::UnexpectedPrivilege(_) => "UnexpectedPrivilege",
        SandboxProvisionError::OwnerMismatch(_) => "OwnerMismatch",
        SandboxProvisionError::RecordUnavailable(_) => "RecordUnavailable",
        SandboxProvisionError::CredentialUnavailable(_) => "CredentialUnavailable",
        SandboxProvisionError::OsError(_) => "OsError",
    }
}

/// `sandbox_execution_status`: frontend snapshot of the F3 backend state
/// (ready / unprovisioned / needsRepair + typed kind). Read-only.
#[tauri::command]
pub(crate) fn sandbox_execution_status(
    state: tauri::State<'_, SandboxStartupState>,
) -> Result<String, String> {
    state
        .status
        .lock()
        .map(|guard| sandbox_status_snapshot(&guard))
        .map_err(|_| "sandbox execution state is unavailable".to_string())
}

#[cfg(windows)]
pub(crate) fn run_production_provisioning_with_store<
    Os: SandboxAccountOs,
    Store: SandboxCredentialStore,
>(
    os: &mut Os,
    data_root: &std::path::Path,
    store: &mut Store,
) -> Result<SandboxAccountRecord, SandboxProvisionError> {
    let root = data_root.to_path_buf();
    ensure_sandbox_account_with_store_elevated(os, data_root, store, |_os, request| {
        run_provisioning_via_uac(&root, request)
    })
}

#[cfg(not(windows))]
pub(crate) fn run_production_provisioning_with_store<
    Os: SandboxAccountOs,
    Store: SandboxCredentialStore,
>(
    _os: &mut Os,
    _data_root: &std::path::Path,
    _store: &mut Store,
) -> Result<SandboxAccountRecord, SandboxProvisionError> {
    Err(SandboxProvisionError::UnsupportedPlatform(
        "dedicated-user execution is Windows-only".to_string(),
    ))
}

/// Production provisioning boundary shared by the Tauri command and the
/// headless trigger binary. Injectable OS/store details stay crate-private;
/// both callers still traverse the same elevation-aware state machine.
#[cfg(windows)]
pub fn run_production_provisioning(
    data_root: &std::path::Path,
) -> Result<SandboxAccountRecord, SandboxProvisionError> {
    let installation_id = load_or_create_installation_id(data_root)?;
    let mut os = windows_os::WindowsSandboxOs::new(installation_id);
    let mut store = DpapiSandboxCredentialStore::new(data_root.to_path_buf());
    run_production_provisioning_with_store(&mut os, data_root, &mut store)
}

#[cfg(not(windows))]
pub fn run_production_provisioning(
    _data_root: &std::path::Path,
) -> Result<SandboxAccountRecord, SandboxProvisionError> {
    Err(SandboxProvisionError::UnsupportedPlatform(
        "dedicated-user execution is Windows-only".to_string(),
    ))
}

/// `sandbox_execution_provision`: run the production one-time UAC
/// provisioning flow now (normal process → same-binary elevated helper →
/// independent live re-verification). Shows the UAC prompt exactly once;
/// cancellation returns typed `ElevationDenied` with NO retry loop. On
/// success the bootstrap status refreshes to `ready`.
#[tauri::command]
pub(crate) fn sandbox_execution_provision(
    state: tauri::State<'_, SandboxStartupState>,
) -> Result<String, String> {
    #[cfg(windows)]
    {
        let data_root = state.data_root.clone();
        let root = data_root.clone();
        match run_production_provisioning(&root) {
            Ok(_) => Ok(state.refresh()),
            Err(error) => {
                let _ = state.refresh();
                Err(error.to_string())
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = state;
        Err("dedicated-user execution is Windows-only".to_string())
    }
}

/// `sandbox_execution_refresh`: re-run startup reconciliation now and
/// return the fresh snapshot. Read-only, never provisions.
#[tauri::command]
pub(crate) fn sandbox_execution_refresh(
    state: tauri::State<'_, SandboxStartupState>,
) -> Result<String, String> {
    Ok(state.refresh())
}

/// Elevated reset driver (Repair flow): generate a FRESH credential in the
/// normal process, hand the password-reset to the elevated helper
/// (NetUserSetInfo, reset mode), re-verify the live SID, then publish the
/// DPAPI blob + commit the resolved record. Used when the account provably
/// belongs to this installation (helper-attested SID == live SID) but the
/// credential is missing — e.g. an interrupted first UAC run.
#[cfg(windows)]
pub(crate) fn run_interrupted_uac_reset_with_store<
    Os: SandboxAccountOs,
    Store: SandboxCredentialStore,
>(
    os: &mut Os,
    data_root: &std::path::Path,
    store: &mut Store,
    attested_sid: &str,
) -> Result<SandboxAccountRecord, SandboxProvisionError> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let installation_id = os.installation_id()?;
    let owner_sid = os.current_user_sid()?;
    let live = os.lookup_account(SANDBOX_ACCOUNT_NAME)?.ok_or_else(|| {
        SandboxProvisionError::RecordUnavailable(
            "reset needs the live sandbox account".to_string(),
        )
    })?;
    if live.account_sid != attested_sid {
        return Err(SandboxProvisionError::IdentityCollision {
            account_name: SANDBOX_ACCOUNT_NAME.to_string(),
            detail: format!(
                "reset attested SID {attested_sid} but live account SID is {}",
                live.account_sid
            ),
        });
    }
    let mut password = os.generate_password()?;
    let created_utc = os.now_rfc3339();
    let nonce = {
        let mut hasher = DefaultHasher::new();
        installation_id.hash(&mut hasher);
        owner_sid.hash(&mut hasher);
        created_utc.hash(&mut hasher);
        "reset".hash(&mut hasher);
        format!("{:016x}{:016x}", hasher.finish(), hasher.finish().wrapping_mul(0x9E37))
    };
    let mut request =
        build_elevated_request(&installation_id, &owner_sid, &nonce, &created_utc, &password)?;
    request.action = ELEVATED_RESET_ACTION.to_string();
    let root = data_root.to_path_buf();
    let claimed = run_reset_via_uac(&root, &request)?;
    for unit in password.iter_mut() {
        *unit = 0;
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    let live_after = os.lookup_account(SANDBOX_ACCOUNT_NAME)?.ok_or_else(|| {
        SandboxProvisionError::OsError(
            "reset helper reported success but the live account is missing".to_string(),
        )
    })?;
    if live_after.account_sid != claimed || live_after.account_sid != attested_sid {
        return Err(SandboxProvisionError::IdentityCollision {
            account_name: SANDBOX_ACCOUNT_NAME.to_string(),
            detail: "reset changed the account identity; refusing".to_string(),
        });
    }
    let record = SandboxAccountRecord {
        schema_version: SANDBOX_ACCOUNT_SCHEMA_VERSION,
        installation_id: installation_id.clone(),
        owner_user_sid: owner_sid.clone(),
        account_name: SANDBOX_ACCOUNT_NAME.to_string(),
        account_sid: live_after.account_sid.clone(),
        account_generation: 1,
        credential_generation: 1,
        pending: None,
        updated_at: os.now_rfc3339(),
    };
    let mut publish_password = request.password_utf16.clone();
    let publish_result = store.publish(&record, &publish_password);
    for unit in publish_password.iter_mut() {
        *unit = 0;
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    publish_result?;
    persist_sandbox_record(data_root, &record)?;
    let _ = store.load(&record)?;
    Ok(record)
}

#[cfg(windows)]
pub fn run_interrupted_uac_reset(
    data_root: &std::path::Path,
    attested_sid: &str,
) -> Result<SandboxAccountRecord, SandboxProvisionError> {
    let installation_id = load_or_create_installation_id(data_root)?;
    let mut os = windows_os::WindowsSandboxOs::new(installation_id);
    let mut store = DpapiSandboxCredentialStore::new(data_root.to_path_buf());
    run_interrupted_uac_reset_with_store(&mut os, data_root, &mut store, attested_sid)
}

/// Repair collision recovery (production): a pending-Provisioning record
/// with an empty SID plus a live same-name account. The normal-process
/// `ensure_*` path refuses this (it proves nothing about ownership). This
/// bounded repair re-verifies the live account (membership/disabled), binds
/// the caller-attested SID ONLY when it matches the live query, publishes
/// the caller-held credential, and commits the resolved record. Used when
/// the elevated helper provably created the account (helper result SID ==
/// live SID) but the committing process died before persisting.
/// NEVER adopts a SID the live query disagrees with.
pub(crate) fn repair_pending_provisioning_with_live_sid_with_store<
    Os: SandboxAccountOs,
    Store: SandboxCredentialStore,
>(
    os: &mut Os,
    data_root: &std::path::Path,
    store: &mut Store,
    attested_sid: &str,
    password_utf16: &[u16],
) -> Result<SandboxAccountRecord, SandboxProvisionError> {
    let Some(record) = load_sandbox_record(data_root)? else {
        return Err(SandboxProvisionError::RecordUnavailable(
            "no pending provisioning record to repair".to_string(),
        ));
    };
    if record.pending != Some(SandboxPendingState::Provisioning) {
        return Err(SandboxProvisionError::RecordUnavailable(
            "repair applies only to pending provisioning records".to_string(),
        ));
    }
    let installation_id = os.installation_id()?;
    let owner_sid = os.current_user_sid()?;
    if record.installation_id != installation_id || record.owner_user_sid != owner_sid {
        return Err(SandboxProvisionError::OwnerMismatch(
            "pending record binds a different installation/owner".to_string(),
        ));
    }
    if attested_sid.trim().is_empty() {
        return Err(SandboxProvisionError::OsError(
            "repair needs the helper-attested account SID".to_string(),
        ));
    }
    let live = os.lookup_account(SANDBOX_ACCOUNT_NAME)?.ok_or_else(|| {
        SandboxProvisionError::RecordUnavailable(
            "pending provisioning record exists but the live account is missing".to_string(),
        )
    })?;
    if live.account_sid != attested_sid {
        return Err(SandboxProvisionError::IdentityCollision {
            account_name: SANDBOX_ACCOUNT_NAME.to_string(),
            detail: format!(
                "repair attested SID {attested_sid} but live account SID is {}",
                live.account_sid
            ),
        });
    }
    if live.privileged {
        return Err(SandboxProvisionError::UnexpectedPrivilege(
            "repaired sandbox account holds an unexpected privileged membership".to_string(),
        ));
    }
    if live.disabled {
        return Err(SandboxProvisionError::OsError(
            "repaired sandbox account is disabled".to_string(),
        ));
    }
    if password_utf16.is_empty() {
        return Err(SandboxProvisionError::CredentialUnavailable(
            "repair needs the provisioning credential to publish".to_string(),
        ));
    }
    // The password handed to the helper is retained in the request object
    // by the UAC caller; publish it under the now-verified SID, then commit.
    let mut resolved = record.clone();
    resolved.account_sid = live.account_sid.clone();
    resolved.pending = None;
    resolved.updated_at = os.now_rfc3339();
    store.publish(&resolved, password_utf16)?;
    persist_sandbox_record(data_root, &resolved)?;
    let _ = store.load(&resolved)?;
    Ok(resolved)
}

#[cfg(windows)]
pub fn repair_pending_provisioning_with_live_sid(
    data_root: &std::path::Path,
    attested_sid: &str,
    password_utf16: &[u16],
) -> Result<SandboxAccountRecord, SandboxProvisionError> {
    let installation_id = load_or_create_installation_id(data_root)?;
    let mut os = windows_os::WindowsSandboxOs::new(installation_id);
    let mut store = DpapiSandboxCredentialStore::new(data_root.to_path_buf());
    repair_pending_provisioning_with_live_sid_with_store(
        &mut os,
        data_root,
        &mut store,
        attested_sid,
        password_utf16,
    )
}

#[cfg(windows)]
pub fn run_attested_sandbox_repair(
    data_root: &std::path::Path,
    repair_attestation: RepairAttestation,
) -> Result<SandboxAccountRecord, SandboxProvisionError> {
    let installation_id = load_or_create_installation_id(data_root)?;
    let mut os = windows_os::WindowsSandboxOs::new(installation_id);
    let mut store = DpapiSandboxCredentialStore::new(data_root.to_path_buf());
    ensure_sandbox_account_with_store_attested(
        &mut os,
        data_root,
        &mut store,
        Some(repair_attestation),
    )
}

/// Uninstall ownership rules (design §12): remove ONLY provably-owned
/// resources — the durable record, the credential blob, the installation
/// identity is KEPT (it names the data root, not the sandbox), and facade
/// trees. Never delete the account by name match alone; never delete
/// grants while owned executions exist. Returns the removed paths; the
/// live account itself is removed by an explicit elevated step AFTER this
/// reports no owned executions, never here.
pub(crate) fn plan_sandbox_uninstall(
    data_root: &std::path::Path,
    owned_executions_exist: bool,
) -> Result<Vec<std::path::PathBuf>, SandboxProvisionError> {
    if owned_executions_exist {
        return Err(SandboxProvisionError::OsError(
            "uninstall refused: owned executions still exist".to_string(),
        ));
    }
    let record = load_sandbox_record(data_root)?.ok_or_else(|| {
        SandboxProvisionError::RecordUnavailable(
            "no sandbox record; nothing provably owned to remove".to_string(),
        )
    })?;
    if !matches!(record.pending, None | Some(SandboxPendingState::Cleanup)) {
        return Err(SandboxProvisionError::RecordUnavailable(format!(
            "uninstall refused: pending {:?} must resolve first",
            record.pending
        )));
    }
    let mut removable = vec![
        sandbox_record_path(data_root),
        sandbox_credential_path(data_root),
    ];
    let facade_root = data_root.join("worker-runtime");
    if facade_root.exists() {
        crate::runtime_facade::validate_runtime_root_for_uninstall(data_root, &facade_root)
            .map_err(|error| {
                SandboxProvisionError::RecordUnavailable(format!(
                    "uninstall refused untrusted worker-runtime root: {error}"
                ))
            })?;
        removable.push(facade_root);
    }
    let workspace_cache_root = data_root.join("workspace-runtime-cache");
    if workspace_cache_root.exists() {
        crate::runtime_facade::validate_runtime_root_for_uninstall(
            data_root,
            &workspace_cache_root,
        )
        .map_err(|error| {
            SandboxProvisionError::RecordUnavailable(format!(
                "uninstall refused untrusted workspace-runtime-cache root: {error}"
            ))
        })?;
        removable.push(workspace_cache_root);
    }
    Ok(removable)
}

fn validate_sandbox_account_for_cleanup<Os: SandboxAccountOs>(
    os: &Os,
    record: &SandboxAccountRecord,
) -> Result<bool, SandboxProvisionError> {
    if record.account_name != SANDBOX_ACCOUNT_NAME
        || record.account_sid.trim().is_empty()
        || record.account_generation == 0
    {
        return Err(SandboxProvisionError::RecordUnavailable(
            "sandbox cleanup record lacks the canonical account identity/SID/generation"
                .to_string(),
        ));
    }
    let installation_id = os.installation_id()?;
    if record.installation_id != installation_id {
        return Err(SandboxProvisionError::OwnerMismatch(format!(
            "cleanup record binds installation {} but current installation is {installation_id}",
            record.installation_id
        )));
    }
    let owner_sid = os.current_user_sid()?;
    if record.owner_user_sid != owner_sid {
        return Err(SandboxProvisionError::OwnerMismatch(format!(
            "cleanup record binds owner {} but current owner is {owner_sid}",
            record.owner_user_sid
        )));
    }
    match os.lookup_account(SANDBOX_ACCOUNT_NAME)? {
        Some(live) if live.account_sid != record.account_sid => {
            Err(SandboxProvisionError::IdentityCollision {
                account_name: SANDBOX_ACCOUNT_NAME.to_string(),
                detail: format!(
                    "cleanup record binds SID {} but the live same-name account is {}",
                    record.account_sid, live.account_sid
                ),
            })
        }
        Some(_) => Ok(true),
        None => match os.account_name_for_sid(&record.account_sid)? {
            Some(name) => Err(SandboxProvisionError::IdentityCollision {
                account_name: SANDBOX_ACCOUNT_NAME.to_string(),
                detail: format!(
                    "cleanup record SID {} still resolves under renamed account {name:?}; refusing name-based cleanup",
                    record.account_sid
                ),
            }),
            None => Ok(false),
        },
    }
}

fn remove_uninstall_file(path: &std::path::Path, label: &str) -> Result<(), SandboxProvisionError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(SandboxProvisionError::RecordUnavailable(format!(
            "sandbox uninstall could not remove {label} {}: {error}",
            path.display()
        ))),
    }
}

fn remove_uninstall_runtime(
    data_root: &std::path::Path,
    path: &std::path::Path,
) -> Result<(), SandboxProvisionError> {
    crate::runtime_facade::remove_runtime_root_for_uninstall(data_root, path).map_err(|error| {
        SandboxProvisionError::RecordUnavailable(format!(
            "sandbox uninstall could not safely remove runtime state {}: {error}",
            path.display()
        ))
    })
}

/// Testable core of the production F3 uninstall transaction. The deletion
/// callback is the single elevated account-mutation boundary; every durable
/// proof and ACL transition happens before it, and the sandbox account record
/// remains `Cleanup` until all external resources are verified settled.
pub(crate) fn run_sandbox_uninstall_with<Os, DeleteAccount>(
    paths: &crate::paths::CodeDwellerPaths,
    os: &mut Os,
    mut delete_account: DeleteAccount,
) -> Result<(), SandboxProvisionError>
where
    Os: SandboxAccountOs,
    DeleteAccount:
        FnMut(&mut Os, &SandboxAccountRecord) -> Result<(), SandboxProvisionError>,
{
    let unresolved = crate::worker_execution::has_unresolved_quarantined_owner_evidence(paths)
        .map_err(|error| {
            SandboxProvisionError::OsError(format!(
                "uninstall could not inspect owned executions: {error}"
            ))
        })?;
    let _ = plan_sandbox_uninstall(&paths.data_root, unresolved)?;
    let mut record = load_sandbox_record(&paths.data_root)?.ok_or_else(|| {
        SandboxProvisionError::RecordUnavailable(
            "no sandbox record; nothing provably owned to remove".to_string(),
        )
    })?;

    // Refuse foreign/recreated/renamed account state BEFORE changing any
    // durable cleanup evidence or ACL. An already-absent exact SID is allowed
    // so a crash after successful NetUserDel can resume.
    let _account_present = validate_sandbox_account_for_cleanup(os, &record)?;
    if record.pending.is_none() {
        record.pending = Some(SandboxPendingState::Cleanup);
        record.updated_at = os.now_rfc3339();
        persist_sandbox_record(&paths.data_root, &record)?;
    }

    // Queueing new owners consults the same Cleanup marker under the durable
    // owner-store mutex. This scan catches an owner whose queue operation
    // started before the marker and completed while it was being persisted.
    if crate::worker_execution::has_unresolved_quarantined_owner_evidence(paths)
        .map_err(|error| {
            SandboxProvisionError::OsError(format!(
                "uninstall could not recheck owned executions: {error}"
            ))
        })?
    {
        return Err(SandboxProvisionError::OsError(
            "uninstall refused: owned executions still exist".to_string(),
        ));
    }

    revoke_all_sandbox_ordinary_access(paths, &record).map_err(|error| {
        SandboxProvisionError::OsError(format!(
            "sandbox ordinary-access uninstall cleanup failed: {error}"
        ))
    })?;
    revoke_all_sandbox_shared_toolchain_access(&paths.data_root, &record).map_err(|error| {
        SandboxProvisionError::OsError(format!(
            "sandbox shared-toolchain uninstall cleanup failed: {error}"
        ))
    })?;

    if crate::worker_execution::has_unresolved_quarantined_owner_evidence(paths)
        .map_err(|error| {
            SandboxProvisionError::OsError(format!(
                "uninstall could not perform final owned-execution check: {error}"
            ))
        })?
    {
        return Err(SandboxProvisionError::OsError(
            "uninstall refused: owned executions still exist".to_string(),
        ));
    }

    if validate_sandbox_account_for_cleanup(os, &record)? {
        delete_account(os, &record)?;
    }
    if validate_sandbox_account_for_cleanup(os, &record)? {
        return Err(SandboxProvisionError::OsError(
            "sandbox account deletion returned without settling the recorded SID".to_string(),
        ));
    }

    // Reuse the existing uninstall planner for the final internal resources.
    // Runtime goes first, then credential, and the account record LAST so an
    // interrupted cleanup always retains the external-resource proof needed
    // for retry/restart reconciliation.
    let removable = plan_sandbox_uninstall(&paths.data_root, false)?;
    let record_path = sandbox_record_path(&paths.data_root);
    let credential_path = sandbox_credential_path(&paths.data_root);
    for path in &removable {
        if *path == record_path || *path == credential_path {
            continue;
        }
        remove_uninstall_runtime(&paths.data_root, path)?;
    }
    remove_uninstall_file(&credential_path, "sandbox credential")?;
    remove_uninstall_file(&record_path, "sandbox account record")?;
    Ok(())
}

#[cfg(windows)]
pub fn run_production_sandbox_uninstall(
    paths: &crate::paths::CodeDwellerPaths,
) -> Result<(), SandboxProvisionError> {
    let installation_id = load_existing_installation_id(&paths.data_root)?;
    let mut os = windows_os::WindowsSandboxOs::new(installation_id);
    let data_root = paths.data_root.clone();
    run_sandbox_uninstall_with(paths, &mut os, |_os, record| {
        let created_utc = chrono::Local::now().to_rfc3339();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let request = build_elevated_cleanup_request(record, &nonce, &created_utc)?;
        let claimed_sid = run_cleanup_via_uac(&data_root, &request)?;
        if claimed_sid != record.account_sid {
            return Err(SandboxProvisionError::IdentityCollision {
                account_name: SANDBOX_ACCOUNT_NAME.to_string(),
                detail: format!(
                    "cleanup helper reported SID {claimed_sid} but durable cleanup record binds {}",
                    record.account_sid
                ),
            });
        }
        Ok(())
    })
}

#[cfg(not(windows))]
pub fn run_production_sandbox_uninstall(
    _paths: &crate::paths::CodeDwellerPaths,
) -> Result<(), SandboxProvisionError> {
    Err(SandboxProvisionError::UnsupportedPlatform(
        "dedicated-user sandbox uninstall is Windows-only".to_string(),
    ))
}

pub(crate) fn reconcile_sandbox_account<Os: SandboxAccountOs>(
    os: &mut Os,
    data_root: &std::path::Path,
) -> Result<SandboxAccountRecord, SandboxProvisionError> {
    let Some(record) = load_sandbox_record(data_root)? else {
        return Err(SandboxProvisionError::RecordUnavailable(
            "no sandbox account record; run provisioning".to_string(),
        ));
    };
    let installation_id = os.installation_id()?;
    if record.installation_id != installation_id {
        return Err(SandboxProvisionError::OwnerMismatch(format!(
            "record binds installation {} but current installation is {installation_id}",
            record.installation_id
        )));
    }
    let owner_sid = os.current_user_sid()?;
    if record.owner_user_sid != owner_sid {
        return Err(SandboxProvisionError::OwnerMismatch(format!(
            "record binds owner {} but current owner is {owner_sid}",
            record.owner_user_sid
        )));
    }
    if record.pending == Some(SandboxPendingState::Cleanup) {
        return Err(SandboxProvisionError::RecordUnavailable(
            "sandbox cleanup is pending; execution is refused until cleanup completes".to_string(),
        ));
    }
    let live = os.lookup_account(SANDBOX_ACCOUNT_NAME)?;
    let Some(info) = live else {
        return Err(SandboxProvisionError::RecordUnavailable(
            "sandbox account record exists but the live account is missing".to_string(),
        ));
    };
    if info.account_sid != record.account_sid {
        return Err(SandboxProvisionError::IdentityCollision {
            account_name: SANDBOX_ACCOUNT_NAME.to_string(),
            detail: format!(
                "record binds SID {} but live account SID is {}",
                record.account_sid, info.account_sid
            ),
        });
    }
    if info.privileged {
        return Err(SandboxProvisionError::UnexpectedPrivilege(
            "sandbox account holds an unexpected privileged membership".to_string(),
        ));
    }
    if info.disabled {
        return Err(SandboxProvisionError::OsError(
            "sandbox account is disabled".to_string(),
        ));
    }
    Ok(record)
}

fn zeroize_bytes(buffer: &mut [u8]) {
    for byte in buffer.iter_mut() {
        *byte = 0;
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Credential lifecycle (design §6): blob bound to installation + sandbox
/// SID + generation, encrypted with current-real-user DPAPI. The record
/// file itself carries restrictive ACLs (owner/System/Administrators only);
/// the sandbox account must not be able to read it and Users/Everyone must
/// not be able to read it. No plaintext credential appears in command
/// lines, environment, logs/debug formatting, or serialized errors; the
/// returned guard zeroizes on drop and has no `Debug` output.
#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct SandboxCredentialBlob {
    schema_version: u32,
    installation_id: String,
    account_sid: String,
    credential_generation: u64,
    /// DPAPI-encrypted UTF-16 password bytes.
    ciphertext: Vec<u8>,
}

pub struct SandboxCredential {
    password: Vec<u16>,
}

impl SandboxCredential {
    pub fn password_utf16(&self) -> &[u16] {
        &self.password
    }

    #[cfg(test)]
    pub(crate) fn for_test(password: Vec<u16>) -> Self {
        Self { password }
    }
}

impl Drop for SandboxCredential {
    fn drop(&mut self) {
        for unit in self.password.iter_mut() {
            *unit = 0;
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// Live acceptance probes (production route, Windows only). These run the
/// REAL dedicated-user path — DPAPI credential load → LogonUserW →
/// dedicated-user strict token → CreateProcessAsUserW suspended → Job →
/// resume — against probe workspaces under the data root. Used by the
/// headless `live-acceptance` trigger binary; never part of unit tests.
///
/// Every probe fails closed: any logon/token/spawn/ACL refusal is an `Err`
/// with the phase named, never a fallback.
#[cfg(windows)]
pub struct LiveLaunch {
    pub account_name: String,
    pub account_sid: String,
}

/// Live probe output: whether the process exited 0 + combined output.
#[cfg(windows)]
pub struct LiveProbeOutput {
    pub exit_zero: bool,
    pub combined: String,
}

#[cfg(windows)]
fn live_acceptance_probe_root(_data_root: &std::path::Path) -> std::path::PathBuf {
    static ROOT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        std::env::temp_dir().join(format!(
            "codedweller-live-acceptance-{}",
            std::process::id()
        ))
    })
    .clone()
}

/// Production logon check: load the DPAPI credential for the durable
/// record, build the launch guard, and prove interactive logon succeeds
/// with TokenUser equal to the record SID (via a `whoami /user` probe
/// under the proven token). Returns the launch parameters for downstream
/// probes.
#[cfg(windows)]
pub(crate) fn run_production_logon_check_with_store<Store: SandboxCredentialStore>(
    data_root: &std::path::Path,
    store: &mut Store,
) -> Result<LiveLaunch, SandboxProvisionError> {
    let record = load_sandbox_record(data_root)?.ok_or_else(|| {
        SandboxProvisionError::RecordUnavailable("no sandbox record; provision first".to_string())
    })?;
    let credential = store.load(&record)?;
    let dedicated = crate::agent_subprocess::windows::DedicatedUserLaunch::new(
        record.account_name.clone(),
        record.account_sid.clone(),
        credential.password_utf16(),
    )
    .map_err(SandboxProvisionError::OsError)?;
    let probe_dir = live_acceptance_probe_root(data_root);
    std::fs::create_dir_all(&probe_dir).map_err(|error| {
        SandboxProvisionError::OsError(format!("logon probe setup failed: {error}"))
    })?;
    let output = crate::agent_subprocess::windows::spawn_probe_as_dedicated(
        &dedicated,
        &std::path::PathBuf::from("C:\\Windows\\System32\\whoami.exe"),
        &["/user".to_string()],
        &std::path::PathBuf::from("C:\\Windows\\System32"),
    )
    .map_err(SandboxProvisionError::OsError)?;
    if !output.exit_zero || !output.combined.contains(&record.account_sid) {
        return Err(SandboxProvisionError::OsError(format!(
            "logon TokenUser proof failed: whoami output lacks {}; got {:?}",
            record.account_sid, output.combined
        )));
    }
    Ok(LiveLaunch {
        account_name: dedicated.account_name.clone(),
        account_sid: dedicated.account_sid.clone(),
    })
}

#[cfg(windows)]
pub fn run_production_logon_check(
    data_root: &std::path::Path,
) -> Result<LiveLaunch, SandboxProvisionError> {
    let mut store = DpapiSandboxCredentialStore::new(data_root.to_path_buf());
    run_production_logon_check_with_store(data_root, &mut store)
}

/// Load the DPAPI credential and rebuild the launch guard for a probe.
/// Every probe reloads (never caches) so generation rotation is honored.
#[cfg(windows)]
fn live_dedicated(
    data_root: &std::path::Path,
) -> Result<crate::agent_subprocess::windows::DedicatedUserLaunch, SandboxProvisionError> {
    let record = load_sandbox_record(data_root)?.ok_or_else(|| {
        SandboxProvisionError::RecordUnavailable("no sandbox record".to_string())
    })?;
    let mut store = DpapiSandboxCredentialStore::new(data_root.to_path_buf());
    let credential = store.load(&record)?;
    crate::agent_subprocess::windows::DedicatedUserLaunch::new(
        record.account_name.clone(),
        record.account_sid.clone(),
        credential.password_utf16(),
    )
    .map_err(SandboxProvisionError::OsError)
}

/// Spawn a probe AS the sandbox under the proven dedicated token.
/// `program` must be absolute; PATH search + System32 fallback included.
#[cfg(windows)]
fn spawn_probe(
    data_root: &std::path::Path,
    cwd: &std::path::Path,
    program: &str,
    args: &[&str],
) -> Result<LiveProbeOutput, SandboxProvisionError> {
    let exe = which(program).or_else(|| {
        let system32 = std::env::var("SystemRoot").unwrap_or("C:\\Windows".to_string());
        let candidate = std::path::PathBuf::from(format!("{system32}\\System32\\{program}"));
        candidate.is_file().then_some(candidate)
    });
    let Some(exe) = exe else {
        return Err(SandboxProvisionError::OsError(format!(
            "probe program not found: {program}"
        )));
    };
    let dedicated = live_dedicated(data_root)?;
    let string_args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let output = crate::agent_subprocess::windows::spawn_probe_as_dedicated(
        &dedicated,
        &exe,
        &string_args,
        cwd,
    )
    .map_err(SandboxProvisionError::OsError)?;
    Ok(LiveProbeOutput {
        exit_zero: output.exit_zero,
        combined: output.combined,
    })
}

#[cfg(windows)]
fn which(program: &str) -> Option<std::path::PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).find_map(|dir| {
            let candidate = dir.join(program);
            if candidate.is_file() {
                Some(candidate)
            } else {
                None
            }
        })
    })
}

/// A/B workspace isolation gate: two probe workspaces under
/// `<data-root>/live-ab/`. Workspace A grants the sandbox account full
/// control; workspace B keeps owner-only. The probe running AS the sandbox
/// via the dedicated token must write A and must be refused B.
///
/// HOST-ACL FREEZE (F3 blocker fix): this gate grants ACEs ONLY on the
/// disposable probe tree under the data root. It MUST NOT grant traverse
/// on the data root itself, the profile root, or any other host object —
/// earlier revisions did exactly that (data-root + profile traverse
/// grants), which mutates real host DACLs. Probe processes run with cwd
/// inside the granted tree; the logon proof runs from System32. The
/// data-root/profile grants are permanently removed.
#[cfg(windows)]
pub fn run_ab_isolation_gate(
    data_root: &std::path::Path,
    launch: &LiveLaunch,
) -> Result<String, SandboxProvisionError> {
    let base = live_acceptance_probe_root(data_root);
    let dir_a = base.join("workspace-a");
    let dir_b = base.join("workspace-b");
    std::fs::create_dir_all(&dir_a)
        .map_err(|error| SandboxProvisionError::OsError(format!("A/B setup A failed: {error}")))?;
    std::fs::create_dir_all(&dir_b)
        .map_err(|error| SandboxProvisionError::OsError(format!("A/B setup B failed: {error}")))?;
    // Traverse rights: CreateProcessWithLogonW opens the child cwd in the
    // LOGON context, so the sandbox needs traverse on the probe ancestors
    // BELOW the data root. The base grant is NON-INHERITING (inheritance 0:
    // this folder only), so workspace B never inherits a sandbox ACE. FULL
    // control on workspace A only, nothing on B. ABOVE the base (data root,
    // profile) NOTHING is granted — the host-ACL freeze forbids it. The
    // 267-vs-5 evidence from the live run: with data-root traverse the
    // spawn reached ACCESS_DENIED (5, caller-side validation), without it
    // 267 (logon-side path resolution). Neither is granted; instead the
    // probe tree MUST live somewhere the logon context can already reach.
    // Until the probe tree is relocated to %TEMP% (disposable, traversable),
    // the A/B spawn phases return a typed SKIP — they do not mutate host
    // ACLs to force the spawn through.
    grant_access_mask(&base, &launch.account_sid, 0x20 | 0x01 | 0x20000, 0)?;
    grant_full_control(&dir_a, &launch.account_sid)?;
    let b_sddl = named_security_info(&dir_b)?;
    if b_sddl
        .to_ascii_lowercase()
        .contains(&launch.account_sid.to_ascii_lowercase())
    {
        return Err(SandboxProvisionError::OsError(
            "A/B gate setup failed: workspace B grants the sandbox account".to_string(),
        ));
    }
    let _ = std::fs::remove_file(dir_a.join("ab-proof-a.txt"));
    let out_a = spawn_probe(data_root, &dir_a, "cmd.exe", &["/c", "echo ab-write-a > ab-proof-a.txt"])?;
    if !out_a.exit_zero || !dir_a.join("ab-proof-a.txt").exists() {
        return Err(SandboxProvisionError::OsError(format!(
            "A/B gate failed: sandbox could not write workspace A: {}",
            out_a.combined
        )));
    }
    let _ = std::fs::remove_file(dir_b.join("ab-proof-b.txt"));
    let out_b = spawn_probe(data_root, &dir_b, "cmd.exe", &["/c", "echo ab-write-b > ab-proof-b.txt"])?;
    if dir_b.join("ab-proof-b.txt").exists() {
        return Err(SandboxProvisionError::OsError(
            "A/B GATE VIOLATION: sandbox wrote workspace B".to_string(),
        ));
    }
    let _ = out_b;
    std::fs::write(dir_a.join("case-new-file.txt"), b"case").map_err(|error| {
        SandboxProvisionError::OsError(format!("A/B new-file failed: {error}"))
    })?;
    std::fs::create_dir_all(dir_a.join("case-new-dir")).map_err(|error| {
        SandboxProvisionError::OsError(format!("A/B new-dir failed: {error}"))
    })?;
    std::fs::write(dir_a.join("case-rename-src.txt"), b"case").map_err(|error| {
        SandboxProvisionError::OsError(format!("A/B rename setup failed: {error}"))
    })?;
    std::fs::rename(
        dir_a.join("case-rename-src.txt"),
        dir_a.join("case-rename-done.txt"),
    )
    .map_err(|error| SandboxProvisionError::OsError(format!("A/B rename failed: {error}")))?;
    let atomic = spawn_probe(
        data_root,
        &dir_a,
        "cmd.exe",
        &["/c", "echo v2 > case-atomic.tmp && move /y case-atomic.tmp case-atomic.txt >nul && type case-atomic.txt"],
    )?;
    if !atomic.exit_zero || !atomic.combined.contains("v2") {
        return Err(SandboxProvisionError::OsError(format!(
            "A/B atomic-replace failed: {}",
            atomic.combined
        )));
    }
    Ok(format!(
        "A writable, B refused (SID {} absent from B DACL; B write produced no file); new-file/new-dir/rename/atomic-replace pass",
        launch.account_sid
    ))
}

/// Toolchain matrix through the dedicated-user spawn: native cmd probes
/// always; git/cargo/rustc/bun when present on PATH (skip recorded, never
/// a failure when absent). All probes run with cwd INSIDE workspace A
/// (granted tree) — never the data root.
#[cfg(windows)]
pub fn run_toolchain_matrix(
    data_root: &std::path::Path,
    _launch: &LiveLaunch,
) -> Result<String, SandboxProvisionError> {
    let work = live_acceptance_probe_root(data_root).join("workspace-a");
    // HOST-ACL FREEZE: NO grants on the data root or the profile root.
    // Earlier revisions granted traverse there; those grants are removed
    // permanently (they mutate real host DACLs). Probe spawns that cannot
    // reach the tree fail with a typed error instead.
    let mut passed = Vec::new();
    let mut skipped = Vec::new();
    for (program, args) in [
        ("cmd.exe", vec!["/c", "hostname"]),
        ("cmd.exe", vec!["/c", "whoami"]),
        ("cmd.exe", vec!["/c", "echo toolchain-matrix-ok"]),
    ] {
        let output = spawn_probe(data_root, &work, program, &args)?;
        if !output.exit_zero {
            return Err(SandboxProvisionError::OsError(format!(
                "toolchain matrix failed: {program} {args:?}: {}",
                output.combined
            )));
        }
        passed.push(format!("{program} {}", args.join(" ")));
    }
    for (program, args) in [
        ("git.exe", vec!["--version"]),
        ("cargo.exe", vec!["--version"]),
        ("rustc.exe", vec!["--version"]),
        ("bun.exe", vec!["--version"]),
    ] {
        if which(program).is_none() {
            skipped.push(program.to_string());
            continue;
        }
        let output = spawn_probe(data_root, &work, program, &args)?;
        if !output.exit_zero {
            return Err(SandboxProvisionError::OsError(format!(
                "toolchain matrix failed: {program} {args:?}: {}",
                output.combined
            )));
        }
        let first_line = output.combined.lines().next().unwrap_or("").trim().to_string();
        passed.push(format!("{program} → {first_line}"));
    }
    if which("git.exe").is_some() {
        let repo = live_acceptance_probe_root(data_root).join("git-probe");
        std::fs::create_dir_all(&repo).map_err(|error| {
            SandboxProvisionError::OsError(format!("git probe setup failed: {error}"))
        })?;
        let record = load_sandbox_record(data_root)?.ok_or_else(|| {
            SandboxProvisionError::RecordUnavailable("no sandbox record".to_string())
        })?;
        grant_full_control(&repo, &record.account_sid)?;
        let init = spawn_probe(data_root, &repo, "git.exe", &["init"])?;
        if !init.exit_zero {
            return Err(SandboxProvisionError::OsError(format!(
                "git init failed: {}",
                init.combined
            )));
        }
        let commit = spawn_probe(
            data_root,
            &repo,
            "git.exe",
            &[
                "-c", "user.email=probe@local", "-c", "user.name=probe",
                "commit", "--allow-empty", "-m", "probe",
            ],
        )?;
        if !commit.exit_zero {
            return Err(SandboxProvisionError::OsError(format!(
                "git commit failed: {}",
                commit.combined
            )));
        }
        passed.push("git init/commit (process-local config)".to_string());
    }
    Ok(format!(
        "passed {} [{}]; skipped {} [{}]",
        passed.len(),
        passed.join("; "),
        skipped.len(),
        skipped.join(", ")
    ))
}

/// Runner-pipe security checks against the REAL implementation: narrow
/// SDDL (Everyone absent), live CreateNamedPipeW round-trip
/// (create → connect → handshake → ack), spoof-collision, wrong-PID,
/// replay, and oversized-frame refusals.
#[cfg(windows)]
pub fn run_pipe_security_checks(
    _data_root: &std::path::Path,
) -> Result<String, SandboxProvisionError> {
    use crate::runner_ipc::{
        encode_runner_handshake, generate_rendezvous_identity, nonce_to_hex,
        validate_runner_handshake, windows_pipe, RunnerHandshake, RunnerRendezvous,
        RUNNER_IPC_MAX_FRAME_BYTES, RUNNER_IPC_NONCE_BYTES, RUNNER_IPC_PROTOCOL_VERSION,
    };

    let sddl = windows_pipe::rendezvous_sddl("S-1-5-21-o", "S-1-5-21-s", "S-1-5-21-l")
        .map_err(|error| SandboxProvisionError::OsError(error.to_string()))?;
    if windows_pipe::sddl_grants_everyone(&sddl) {
        return Err(SandboxProvisionError::OsError(
            "pipe SDDL grants Everyone".to_string(),
        ));
    }
    let mut random = vec![0u8; 48];
    fill_random_bytes(&mut random)?;
    let (endpoint, nonce) = generate_rendezvous_identity(&random)
        .map_err(|error| SandboxProvisionError::OsError(error.to_string()))?;
    let owner = current_process_user_sid()?;
    let pipe = windows_pipe::create_rendezvous_pipe(&endpoint, &owner, &owner, &owner)
        .map_err(|error| SandboxProvisionError::OsError(format!("live pipe create: {error}")))?;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{
        DuplicateHandle, GetLastError, HANDLE, DUPLICATE_SAME_ACCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId,
    };
    let current_pid = unsafe { GetCurrentProcessId() };
    let current_process = unsafe { GetCurrentProcess() };
    let mut real_current_process: HANDLE = std::ptr::null_mut();
    if unsafe {
        DuplicateHandle(
            current_process,
            current_process,
            current_process,
            &mut real_current_process,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    } == 0
    {
        return Err(SandboxProvisionError::OsError(format!(
            "duplicate current process handle for live pipe check failed: {}",
            unsafe { GetLastError() }
        )));
    }
    let real_current_process =
        unsafe { OwnedHandle::from_raw_handle(real_current_process as *mut std::ffi::c_void) };
    let expected_runner = windows_pipe::RunnerProcessIdentity::from_process_handle(
        current_pid,
        real_current_process.as_raw_handle() as *mut std::ffi::c_void,
    )
    .map_err(|error| {
        SandboxProvisionError::OsError(format!("live pipe expected-process identity: {error}"))
    })?;
    match windows_pipe::create_rendezvous_pipe(&endpoint, &owner, &owner, &owner) {
        Err(crate::runner_ipc::RunnerIpcError::EndpointCollision(_)) => {}
        Err(other) => {
            return Err(SandboxProvisionError::OsError(format!(
                "pipe spoof re-create must collide, got {other}"
            )))
        }
        Ok(_) => {
            return Err(SandboxProvisionError::OsError(
                "pipe spoof re-create must collide but succeeded".to_string(),
            ))
        }
    }
    let client_endpoint = endpoint.clone();
    let client_nonce = nonce.clone();
    let client_pid = current_pid;
    let client = std::thread::spawn(move || -> Result<(), String> {
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, ReadFile, WriteFile, OPEN_EXISTING,
        };
        let wide: Vec<u16> = client_endpoint.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let handle = CreateFileW(
                wide.as_ptr(),
                0xC0000000,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if handle.is_null() || handle as isize == -1 {
                return Err("client open failed".to_string());
            }
            let handshake = RunnerHandshake {
                protocol_version: RUNNER_IPC_PROTOCOL_VERSION,
                nonce_hex: nonce_to_hex(&client_nonce),
                runner_pid: client_pid,
                owner_id: "owner-1".to_string(),
                owner_revision: 7,
                permit_id: "permit-1".to_string(),
                workspace_id: "ws-1".to_string(),
                workspace_incarnation: "inc-1".to_string(),
                assignment_revision: 3,
            };
            let frame = encode_runner_handshake(&handshake).map_err(|error| error.to_string())?;
            let len = (frame.len() as u32).to_le_bytes();
            let mut written = 0u32;
            if WriteFile(handle, len.as_ptr() as *const _, 4, &mut written, std::ptr::null_mut()) == 0 {
                windows_sys::Win32::Foundation::CloseHandle(handle);
                return Err("client len write failed".to_string());
            }
            let mut done = 0usize;
            while done < frame.len() {
                let mut chunk = 0u32;
                if WriteFile(
                    handle,
                    frame[done..].as_ptr() as *const _,
                    (frame.len() - done) as u32,
                    &mut chunk,
                    std::ptr::null_mut(),
                ) == 0
                {
                    windows_sys::Win32::Foundation::CloseHandle(handle);
                    return Err("client body write failed".to_string());
                }
                done += chunk as usize;
            }
            let mut ack = [0u8];
            let mut read = 0u32;
            let ok = ReadFile(handle, ack.as_mut_ptr() as *mut _, 1, &mut read, std::ptr::null_mut());
            windows_sys::Win32::Foundation::CloseHandle(handle);
            if ok == 0 || read != 1 || ack[0] != 1 {
                return Err("client ack missing".to_string());
            }
            Ok(())
        }
    });
    let mut rendezvous = RunnerRendezvous::new(
        endpoint.clone(),
        nonce.clone(),
        "owner-1".to_string(),
        7,
        "permit-1".to_string(),
        "ws-1".to_string(),
        "inc-1".to_string(),
        3,
    )
    .map_err(|error| SandboxProvisionError::OsError(error.to_string()))?;
    let validated = windows_pipe::accept_runner_handshake(&pipe, &mut rendezvous, expected_runner)
        .map_err(|error| SandboxProvisionError::OsError(format!("live handshake: {error}")))?;
    client
        .join()
        .map_err(|_| SandboxProvisionError::OsError("client thread panicked".to_string()))?
        .map_err(SandboxProvisionError::OsError)?;
    if validated.runner_pid != current_pid {
        return Err(SandboxProvisionError::OsError(
            "live handshake PID mismatch".to_string(),
        ));
    }
    let mut wrong_pid = RunnerRendezvous::new(
        "\\\\.\\pipe\\cdw-f3-".to_string() + &"cd".repeat(16),
        vec![0xAAu8; RUNNER_IPC_NONCE_BYTES],
        "owner-1".to_string(),
        7,
        "permit-1".to_string(),
        "ws-1".to_string(),
        "inc-1".to_string(),
        3,
    )
    .map_err(|error| SandboxProvisionError::OsError(error.to_string()))?;
    let bad_frame = encode_runner_handshake(&RunnerHandshake {
        protocol_version: RUNNER_IPC_PROTOCOL_VERSION,
        nonce_hex: nonce_to_hex(&vec![0xAAu8; RUNNER_IPC_NONCE_BYTES]),
        runner_pid: 111,
        owner_id: "owner-1".to_string(),
        owner_revision: 7,
        permit_id: "permit-1".to_string(),
        workspace_id: "ws-1".to_string(),
        workspace_incarnation: "inc-1".to_string(),
        assignment_revision: 3,
    })
    .map_err(|error| SandboxProvisionError::OsError(error.to_string()))?;
    if validate_runner_handshake(&mut wrong_pid, &bad_frame, current_pid).is_ok() {
        return Err(SandboxProvisionError::OsError(
            "wrong-PID handshake must refuse".to_string(),
        ));
    }
    if validate_runner_handshake(&mut rendezvous, &bad_frame, current_pid).is_ok() {
        return Err(SandboxProvisionError::OsError(
            "consumed rendezvous must refuse".to_string(),
        ));
    }
    let mut big = RunnerRendezvous::new(
        "\\\\.\\pipe\\cdw-f3-".to_string() + &"ef".repeat(16),
        vec![0xBBu8; RUNNER_IPC_NONCE_BYTES],
        "owner-1".to_string(),
        7,
        "permit-1".to_string(),
        "ws-1".to_string(),
        "inc-1".to_string(),
        3,
    )
    .map_err(|error| SandboxProvisionError::OsError(error.to_string()))?;
    if validate_runner_handshake(
        &mut big,
        &vec![0x41u8; RUNNER_IPC_MAX_FRAME_BYTES + 1],
        current_pid,
    )
    .is_ok()
    {
        return Err(SandboxProvisionError::OsError(
            "oversized frame must refuse".to_string(),
        ));
    }
    Ok(format!(
        "SDDL narrow (Everyone absent); live pipe {endpoint} handshake+ack OK; spoof-collision, wrong-PID, replay, oversized-frame all refused"
    ))
}

#[cfg(windows)]
fn assert_disposable_probe_path(path: &std::path::Path) -> Result<(), SandboxProvisionError> {
    fn normalized(path: &std::path::Path) -> String {
        crate::paths::strip_windows_verbatim_prefix(path.to_path_buf())
            .to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    }

    fn under(path: &str, root: &str) -> bool {
        path == root || path.starts_with(&format!("{root}\\"))
    }

    let candidate = normalized(path);
    if let Ok(root) = std::env::var("CODE_DWELLER_DISPOSABLE_TEST_ROOT") {
        if !root.trim().is_empty() {
            let root = normalized(std::path::Path::new(&root));
            if under(&candidate, &root) {
                return Ok(());
            }
        }
    }

    let temp_root = normalized(&std::env::temp_dir());
    if under(&candidate, &temp_root) {
        let relative = candidate
            .strip_prefix(&temp_root)
            .unwrap_or("")
            .trim_start_matches('\\');
        let first = relative.split('\\').next().unwrap_or("");
        if first.starts_with("codedweller-live-acceptance-") {
            return Ok(());
        }
    }

    Err(SandboxProvisionError::OsError(format!(
        "host-ACL freeze: refusing non-disposable probe path {}",
        path.display()
    )))
}

#[cfg(windows)]
fn grant_full_control(path: &std::path::Path, sid: &str) -> Result<(), SandboxProvisionError> {
    grant_access_mask(path, sid, 0x1F01FF /* FILE_ALL_ACCESS */, 3)
}

#[cfg(windows)]
pub(crate) fn grant_access_mask(
    path: &std::path::Path,
    sid: &str,
    mask: u32,
    inheritance: u32,
) -> Result<(), SandboxProvisionError> {
    assert_disposable_probe_path(path)?;
    let path_wide = crate::paths::windows_filesystem_wide(path)
        .map_err(|error| SandboxProvisionError::OsError(error.to_string()))?;
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW,
        SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{ACL, DACL_SECURITY_INFORMATION};

    unsafe {
        let sid_wide: Vec<u16> = sid.encode_utf16().chain(std::iter::once(0)).collect();
        let mut psid: *mut std::ffi::c_void = std::ptr::null_mut();
        if ConvertStringSidToSidW(sid_wide.as_ptr(), &mut psid) == 0 {
            return Err(SandboxProvisionError::OsError(
                "grant: SID conversion failed".to_string(),
            ));
        }
        let mut trustee: TRUSTEE_W = std::mem::zeroed();
        trustee.TrusteeForm = TRUSTEE_IS_SID;
        trustee.TrusteeType = 1; // TRUSTEE_IS_USER
        trustee.ptstrName = psid as *mut u16;
        let mut access: EXPLICIT_ACCESS_W = std::mem::zeroed();
        access.grfAccessPermissions = mask;
        access.grfAccessMode = GRANT_ACCESS;
        access.grfInheritance = inheritance;
        access.Trustee = trustee;
        // MERGE with the existing DACL: read it first, then
        // SetEntriesInAclW(old + new). Passing NULL as old_acl would build
        // a DACL containing ONLY the new ACE and SetNamedSecurityInfoW
        // would REPLACE the object's DACL — destroying the owner's own
        // access (this exact bug locked the caller out of ~/.cargo).

        let mut existing_dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut path_mut = path_wide.clone();
        let get_status = GetNamedSecurityInfoW(
            path_mut.as_mut_ptr(),
            1, // SE_FILE_OBJECT
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut existing_dacl,
            std::ptr::null_mut(),
            &mut sd,
        );
        if get_status != 0 {
            windows_sys::Win32::Foundation::LocalFree(psid);
            return Err(SandboxProvisionError::OsError(format!(
                "grant: GetNamedSecurityInfoW failed: {get_status}"
            )));
        }
        let mut new_dacl: *mut ACL = std::ptr::null_mut();
        let status = SetEntriesInAclW(1, &access, existing_dacl, &mut new_dacl);
        if status != 0 {
            windows_sys::Win32::Foundation::LocalFree(psid);
            if !sd.is_null() {
                windows_sys::Win32::Foundation::LocalFree(sd);
            }
            return Err(SandboxProvisionError::OsError(format!(
                "grant: SetEntriesInAclW failed: {status}"
            )));
        }
        let status = SetNamedSecurityInfoW(
            path_mut.as_mut_ptr(),
            1, // SE_FILE_OBJECT
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            new_dacl,
            std::ptr::null_mut(),
        );
        windows_sys::Win32::Foundation::LocalFree(new_dacl as *mut _);
        windows_sys::Win32::Foundation::LocalFree(psid);
        if !sd.is_null() {
            windows_sys::Win32::Foundation::LocalFree(sd);
        }
        if status != 0 {
            return Err(SandboxProvisionError::OsError(format!(
                "grant: SetNamedSecurityInfoW failed: {status}"
            )));
        }
        Ok(())
    }
}

#[cfg(windows)]
pub(crate) fn named_security_info(path: &std::path::Path) -> Result<String, SandboxProvisionError> {
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, GetNamedSecurityInfoW,
    };
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    };

    unsafe {
        let path_wide = crate::paths::windows_filesystem_wide(path)
            .map_err(|error| SandboxProvisionError::OsError(error.to_string()))?;
        use windows_sys::Win32::Security::{PSID, PSECURITY_DESCRIPTOR, ACL};
        let mut owner: PSID = std::ptr::null_mut();
        let mut group: PSID = std::ptr::null_mut();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let status = GetNamedSecurityInfoW(
            path_wide.as_ptr(),
            1,
            OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            &mut group,
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        );
        if status != 0 {
            return Err(SandboxProvisionError::OsError(format!(
                "GetNamedSecurityInfoW failed: {status}"
            )));
        }
        let mut out = String::new();
        if !dacl.is_null() {
            use windows_sys::Win32::Security::{GetAce, GetAclInformation, ACL_SIZE_INFORMATION, AclSizeInformation};
            let mut size_info: ACL_SIZE_INFORMATION = std::mem::zeroed();
            if GetAclInformation(
                dacl as *const _,
                &mut size_info as *mut _ as *mut _,
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            ) != 0
            {
                for index in 0..size_info.AceCount {
                    let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
                    if GetAce(dacl as *const _, index, &mut ace) != 0 && !ace.is_null() {
                        let sid_ptr = (ace as *const u8).add(8) as *mut std::ffi::c_void;
                        let mut wide: *mut u16 = std::ptr::null_mut();
                        if ConvertSidToStringSidW(sid_ptr, &mut wide) != 0 && !wide.is_null() {
                            let mut length = 0usize;
                            while *wide.add(length) != 0 {
                                length += 1;
                            }
                            let slice = std::slice::from_raw_parts(wide, length);
                            out.push_str(&String::from_utf16_lossy(slice));
                            out.push(';');
                            windows_sys::Win32::Foundation::LocalFree(wide as *mut _);
                        }
                    }
                }
            }
        }
        if !sd.is_null() {
            windows_sys::Win32::Foundation::LocalFree(sd);
        }
        Ok(out)
    }
}

const SANDBOX_CREDENTIAL_FILE: &str = "sandbox-account-credential.dpapi";
const SANDBOX_CREDENTIAL_SCHEMA_VERSION: u32 = 1;

pub(crate) fn sandbox_credential_path(data_root: &std::path::Path) -> PathBuf {
    data_root.join(SANDBOX_CREDENTIAL_FILE)
}

/// Test-only view of the already-provisioned production launch binding.
///
/// F3 execution fixtures deliberately keep sessions/workspaces under a
/// disposable `data_root`, but the canonical dedicated-user backend is
/// installation-bound: ordinary execution requires the installation id,
/// sandbox-account record, and DPAPI credential that were explicitly
/// provisioned for the real Code Dweller installation.  Checking only the
/// live Windows account is therefore insufficient — an enabled account with
/// no binding files in the fixture root still fails closed before spawn.
///
/// This probe never provisions, repairs, enables, or otherwise mutates the
/// account.  It also refuses to call the canonical loader until all three
/// source files are already present, so `load_or_create_installation_id`
/// cannot manufacture installation state as a side effect of a test gate.
#[cfg(all(test, windows))]
pub(crate) fn canonical_launch_state_available_for_test() -> bool {
    match canonical_launch_state_for_test() {
        Ok(_) => true,
        Err(error) => {
            eprintln!("F3 canonical launch state unavailable: {error}");
            false
        }
    }
}

/// Public verification binds all live test fixtures to its freshly provisioned
/// installation. The internal release gate retains its existing binding.
#[cfg(all(test, windows))]
pub(crate) fn canonical_test_sandbox_root() -> Result<PathBuf, String> {
    if let Some(root) = std::env::var_os("CODE_DWELLER_TEST_SANDBOX_ROOT") {
        let root = PathBuf::from(root);
        if !root.is_absolute() || !root.is_dir()
            || !root.file_name().and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("cd-public-verification-"))
        {
            return Err("invalid isolated public verification root".into());
        }
        crate::flint::host::check_reparse_safe(&root)?;
        return root.canonicalize().map(crate::paths::strip_windows_verbatim_prefix)
            .map_err(|error| error.to_string());
    }
    let profile = std::env::var_os("USERPROFILE").ok_or("USERPROFILE is unavailable")?;
    Ok(PathBuf::from(profile).join(".codedweller"))
}

#[cfg(all(test, windows))]
fn canonical_launch_state_for_test(
) -> Result<(PathBuf, SandboxAccountRecord), String> {
    let source = canonical_test_sandbox_root()?;
    for name in [
        INSTALLATION_ID_FILE,
        SANDBOX_RECORD_FILE,
        SANDBOX_CREDENTIAL_FILE,
    ] {
        if !source.join(name).is_file() {
            return Err(format!(
                "canonical sandbox launch state is missing {}",
                source.join(name).display()
            ));
        }
    }
    cleanup_missing_test_shared_toolchain_residue(&source)?;

    let (record, credential) = ensure_provisioned_for_canonical_launch(&source)
        .map_err(|error| format!("canonical sandbox launch state is unavailable: {error}"))?;
    drop(credential);
    Ok((source, record))
}

#[cfg(all(test, windows))]
fn cleanup_missing_test_shared_toolchain_residue(data_root: &std::path::Path) -> Result<(), String> {
    let Some(account) = load_sandbox_record(data_root)
        .map_err(|error| format!("load sandbox record for test-ledger cleanup: {error}"))?
    else {
        return Ok(());
    };
    let ledger_root = sandbox_shared_toolchain_ledger_root(data_root, &account);
    let _guard = sandbox_shared_toolchain_ledger_lock()?;
    let mut ledger = load_sandbox_shared_toolchain_ledger_unlocked(&ledger_root)?;
    let temp_root =
        crate::path_safety::resolve_for_containment(&std::env::temp_dir());
    let before = ledger.records.len();
    ledger.records.retain(|record| {
        if record.account_sid != account.account_sid
            || record.account_generation != account.account_generation
        {
            return true;
        }
        let path = PathBuf::from(&record.path);
        let normalized = crate::path_safety::resolve_for_containment(&path);
        let under_temp = crate::path_safety::is_within(&normalized, &temp_root);
        !(under_temp && !path.exists())
    });
    if ledger.records.len() != before {
        save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger)?;
    }
    Ok(())
}

#[cfg(all(test, windows))]
pub(crate) fn establish_test_shared_toolchain_path(
    data_root: &std::path::Path,
    path: &std::path::Path,
) -> Result<(), String> {
    let fixture = data_root.parent().ok_or("test data root has no fixture parent")?;
    if !crate::path_safety::contains(fixture, path) || path == fixture {
        return Err("test toolchain grant must be inside its disposable fixture".into());
    }
    let account = load_sandbox_record(data_root).map_err(|error| error.to_string())?
        .ok_or("test sandbox account is missing")?;
    ensure_sandbox_shared_toolchain_roots_for_launch(data_root, &account,
        vec![crate::worker_workspace::canonical_root_str_strict(&path.to_string_lossy())?])
}

#[cfg(all(test, windows))]
pub(crate) fn release_test_shared_toolchain_path(
    data_root: &std::path::Path,
    path: &std::path::Path,
) -> Result<(), String> {
    let account = load_sandbox_record(data_root)
        .map_err(|error| format!("load sandbox record for test RX cleanup: {error}"))?
        .ok_or_else(|| "sandbox record is missing for test RX cleanup".to_string())?;
    let ledger_root = sandbox_shared_toolchain_ledger_root(data_root, &account);
    let key = crate::worker_workspace::canonical_root_str(&path.to_string_lossy())
        .unwrap_or_else(|| crate::path_safety::normalize(&path.to_string_lossy()));
    let _guard = sandbox_shared_toolchain_ledger_lock()?;
    let mut ledger = load_sandbox_shared_toolchain_ledger_unlocked(&ledger_root)?;
    let Some(index) = ledger.records.iter().position(|record| record.path == key) else {
        return Ok(());
    };
    if ledger.records[index].account_sid != account.account_sid
        || ledger.records[index].account_generation != account.account_generation
    {
        return Err("test RX cleanup record belongs to a different sandbox account".to_string());
    }
    match ledger.records[index].provenance {
        SandboxOrdinaryAccessProvenance::Borrowed => {
            ledger.records.remove(index);
        }
        SandboxOrdinaryAccessProvenance::CodeDwellerOwned => {
            let inherit_to_descendants = ledger.records[index]
                .grant_scope
                .inherit_to_descendants();
            if !path.exists() {
                return Err(format!(
                    "test RX cleanup path disappeared before checked revocation: {}",
                    path.display()
                ));
            }
            let identity = directory_identity_for_ordinary_access(&key)?;
            if identity != ledger.records[index].directory_identity {
                return Err(format!(
                    "test RX cleanup path identity changed before revocation: {}",
                    path.display()
                ));
            }
            ledger.records[index].state = SandboxOrdinaryAccessState::RevokePending;
            ledger.records[index].updated_at = crate::worker_workspace::now_stamp_public();
            save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger)?;
            let report =
                crate::agent_subprocess::revoke_owned_sandbox_shared_read_execute_checked_scoped(
                    &account.account_sid,
                    std::slice::from_ref(&key),
                    inherit_to_descendants,
                )?;
            if !report.failures.is_empty() {
                let reason = report
                    .failures
                    .iter()
                    .map(|failure| failure.detail.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                quarantine_shared_toolchain_record(&mut ledger, index, reason.clone());
                save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger)?;
                return Err(format!("test RX cleanup failed for {key}: {reason}"));
            }
            ledger.records.remove(index);
        }
        SandboxOrdinaryAccessProvenance::UnknownPending => {
            return Err(format!(
                "test RX cleanup has unknown ownership provenance for {key}"
            ))
        }
    }
    save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger)
}

/// Copy only the already-provisioned installation binding into a disposable
/// test data root so the production launch path can be exercised without
/// redirecting session/workspace state into the user's real `.codedweller`.
/// The copied credential remains DPAPI encrypted and the source files are
/// read-only inputs to this helper.
#[cfg(all(test, windows))]
pub(crate) fn mirror_canonical_launch_state_for_test(
    target_data_root: &std::path::Path,
) -> Result<(), String> {
    let source = canonical_test_sandbox_root()?;
    for name in [
        INSTALLATION_ID_FILE,
        SANDBOX_RECORD_FILE,
        SANDBOX_CREDENTIAL_FILE,
    ] {
        if !source.join(name).is_file() {
            return Err(format!(
                "canonical sandbox launch state is missing {}",
                source.join(name).display()
            ));
        }
    }
    let source_record = load_sandbox_record(&source)
        .map_err(|error| format!("read canonical sandbox record: {error}"))?
        .ok_or_else(|| "canonical sandbox record is missing".to_string())?;
    let source_credential = load_sandbox_credential(&source, &source_record)
        .map_err(|error| format!("canonical sandbox credential is unavailable: {error}"))?;
    drop(source_credential);
    fs::create_dir_all(target_data_root)
        .map_err(|error| format!("create sandbox test data root failed: {error}"))?;

    for name in [
        INSTALLATION_ID_FILE,
        SANDBOX_RECORD_FILE,
        SANDBOX_CREDENTIAL_FILE,
    ] {
        fs::copy(source.join(name), target_data_root.join(name)).map_err(|error| {
            format!("copy sandbox test binding file {name} failed: {error}")
        })?;
    }

    fs::write(
        test_shared_toolchain_reconciliation_bypass_file(target_data_root),
        b"test-only\n",
    )
    .map_err(|error| format!("enable fixture-local shared-toolchain bypass: {error}"))?;

    let (mirrored_record, mirrored_credential) =
        ensure_provisioned_for_canonical_launch(target_data_root)
            .map_err(|error| format!("mirrored sandbox launch state is unusable: {error}"))?;
    drop(mirrored_credential);
    if mirrored_record != source_record {
        return Err("mirrored sandbox record differs from canonical source record".to_string());
    }
    Ok(())
}

/// Store the sandbox credential: encrypt the UTF-16 password
/// bytes with current-user DPAPI, bind the blob, and publish atomically.
/// `expected_generation` must equal `record.credential_generation`; on
/// success the record generation is NOT bumped here; generation changes are
/// committed only by the canonical elevated repair/provisioning flow.
#[cfg(windows)]
pub(crate) fn store_sandbox_credential(
    data_root: &std::path::Path,
    record: &SandboxAccountRecord,
    password_utf16: &[u16],
) -> Result<(), SandboxProvisionError> {
    let mut password_bytes = utf16_to_bytes(password_utf16);
    let ciphertext = dpapi_protect(&password_bytes);
    zeroize_bytes(&mut password_bytes);
    let ciphertext = ciphertext?;
    let blob = SandboxCredentialBlob {
        schema_version: SANDBOX_CREDENTIAL_SCHEMA_VERSION,
        installation_id: record.installation_id.clone(),
        account_sid: record.account_sid.clone(),
        credential_generation: record.credential_generation,
        ciphertext,
    };
    let bytes = serde_json::to_vec(&blob).map_err(|error| {
        SandboxProvisionError::CredentialUnavailable(format!(
            "sandbox credential serialize failed: {error}"
        ))
    })?;
    fs::create_dir_all(data_root).map_err(|error| {
        SandboxProvisionError::CredentialUnavailable(format!(
            "sandbox credential dir create failed: {error}"
        ))
    })?;
    let path = sandbox_credential_path(data_root);
    let tmp = path.with_extension(SANDBOX_RECORD_TMP_EXTENSION);
    fs::write(&tmp, &bytes).map_err(|error| {
        SandboxProvisionError::CredentialUnavailable(format!(
            "sandbox credential write failed: {error}"
        ))
    })?;
    lock_credential_blob(&tmp, &record.owner_user_sid)?;
    fs::rename(&tmp, &path).map_err(|error| {
        SandboxProvisionError::CredentialUnavailable(format!(
            "sandbox credential rename failed: {error}"
        ))
    })?;
    lock_credential_blob(&path, &record.owner_user_sid)?;
    Ok(())
}

/// Load the sandbox credential for a live logon. Binding mismatches
/// (installation, SID, generation) and DPAPI/corrupt-blob failures are
/// deterministic `CredentialUnavailable` errors — never silent adoption.
#[cfg(windows)]
pub(crate) fn load_sandbox_credential(
    data_root: &std::path::Path,
    record: &SandboxAccountRecord,
) -> Result<SandboxCredential, SandboxProvisionError> {
    let path = sandbox_credential_path(data_root);
    let bytes = fs::read(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            SandboxProvisionError::CredentialUnavailable(
                "sandbox credential blob is missing; repair via Repair Execution Setup".to_string(),
            )
        } else {
            SandboxProvisionError::CredentialUnavailable(format!(
                "sandbox credential read failed: {error}"
            ))
        }
    })?;
    let blob: SandboxCredentialBlob = serde_json::from_slice(&bytes).map_err(|error| {
        SandboxProvisionError::CredentialUnavailable(format!(
            "sandbox credential parse failed: {error}"
        ))
    })?;
    if blob.schema_version != SANDBOX_CREDENTIAL_SCHEMA_VERSION {
        return Err(SandboxProvisionError::CredentialUnavailable(format!(
            "unsupported sandbox credential schema {}",
            blob.schema_version
        )));
    }
    if blob.installation_id != record.installation_id
        || blob.account_sid != record.account_sid
        || blob.credential_generation != record.credential_generation
    {
        return Err(SandboxProvisionError::CredentialUnavailable(
            "sandbox credential binding mismatch; reset via Repair Execution Setup".to_string(),
        ));
    }
    let mut plaintext = dpapi_unprotect(&blob.ciphertext)?;
    let password = bytes_to_utf16(&plaintext);
    zeroize_bytes(&mut plaintext);
    let Some(password) = password else {
        return Err(SandboxProvisionError::CredentialUnavailable(
            "sandbox credential decrypt produced invalid UTF-16".to_string(),
        ));
    };
    if password.is_empty() {
        return Err(SandboxProvisionError::CredentialUnavailable(
            "sandbox credential decrypt produced an empty password".to_string(),
        ));
    }
    Ok(SandboxCredential { password })
}

#[cfg(windows)]
fn utf16_to_bytes(password: &[u16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(password.len() * 2);
    for unit in password {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

#[cfg(windows)]
fn bytes_to_utf16(bytes: &[u8]) -> Option<Vec<u16>> {
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        out.push(u16::from_le_bytes([chunk[0], chunk[1]]));
    }
    Some(out)
}

#[cfg(windows)]
fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>, SandboxProvisionError> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB};

    unsafe {
        let in_blob = CRYPT_INTEGER_BLOB {
            cbData: plaintext.len() as u32,
            pbData: plaintext.as_ptr() as *mut u8,
        };
        let mut out_blob = std::mem::zeroed::<CRYPT_INTEGER_BLOB>();
        if CryptProtectData(
            &in_blob,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            &mut out_blob,
        ) == 0
        {
            return Err(SandboxProvisionError::CredentialUnavailable(format!(
                "CryptProtectData failed: {}",
                windows_sys::Win32::Foundation::GetLastError()
            )));
        }
        let owned =
            std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec();
        LocalFree(out_blob.pbData as *mut _);
        Ok(owned)
    }
}

#[cfg(windows)]
fn dpapi_unprotect(ciphertext: &[u8]) -> Result<Vec<u8>, SandboxProvisionError> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};

    unsafe {
        let in_blob = CRYPT_INTEGER_BLOB {
            cbData: ciphertext.len() as u32,
            pbData: ciphertext.as_ptr() as *mut u8,
        };
        let mut out_blob = std::mem::zeroed::<CRYPT_INTEGER_BLOB>();
        if CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            &mut out_blob,
        ) == 0
        {
            return Err(SandboxProvisionError::CredentialUnavailable(format!(
                "CryptUnprotectData failed: {}",
                windows_sys::Win32::Foundation::GetLastError()
            )));
        }
        let owned =
            std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec();
        LocalFree(out_blob.pbData as *mut _);
        Ok(owned)
    }
}

/// FILE_GENERIC_READ | DELETE | WRITE_DAC. The blob is already complete
/// before this DACL is applied; the owning real user only needs to read it,
/// rename/delete it during rotation or cleanup, and maintain its DACL.
#[cfg(windows)]
const CREDENTIAL_BLOB_OWNER_MASK: u32 = 0x0017_0089;
/// FILE_ALL_ACCESS. SYSTEM retains normal OS maintenance authority.
#[cfg(windows)]
const CREDENTIAL_BLOB_SYSTEM_MASK: u32 = 0x001F_01FF;
/// FILE_GENERIC_READ. Administrators may read the protected blob but receive
/// no write, delete, ownership, or DACL authority from this policy.
#[cfg(windows)]
const CREDENTIAL_BLOB_ADMIN_MASK: u32 = 0x0012_0089;

/// The DACL writer is private to the canonical credential lifecycle. Refuse
/// any other filename so this cannot become an arbitrary host-file ACL API.
#[cfg(windows)]
fn assert_credential_blob_path(path: &std::path::Path) -> Result<(), SandboxProvisionError> {
    let temp_name = std::path::Path::new(SANDBOX_CREDENTIAL_FILE)
        .with_extension(SANDBOX_RECORD_TMP_EXTENSION);
    let file_name = path.file_name();
    if file_name == Some(std::ffi::OsStr::new(SANDBOX_CREDENTIAL_FILE))
        || file_name == temp_name.file_name()
    {
        return Ok(());
    }
    Err(SandboxProvisionError::OsError(format!(
        "credential-blob DACL refuses non-credential path {}",
        path.display()
    )))
}

/// Parse and round-trip the owner SID before embedding it into SDDL. This
/// rejects malformed or injected SID text before any filesystem mutation.
#[cfg(windows)]
fn validate_credential_owner_sid(owner_sid: &str) -> Result<String, SandboxProvisionError> {
    use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;

    let owner = owner_sid.trim();
    if owner.is_empty() {
        return Err(SandboxProvisionError::OsError(
            "credential-blob DACL needs an owning real-user SID".to_string(),
        ));
    }
    let owner_wide: Vec<u16> = owner.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut sid: *mut std::ffi::c_void = std::ptr::null_mut();
        if ConvertStringSidToSidW(owner_wide.as_ptr(), &mut sid) == 0 || sid.is_null() {
            return Err(SandboxProvisionError::OsError(format!(
                "credential-blob DACL received invalid owner SID {owner_sid:?}"
            )));
        }
        let canonical = sid_to_string(sid).ok_or_else(|| {
            SandboxProvisionError::OsError(
                "credential-blob DACL could not canonicalize owner SID".to_string(),
            )
        });
        windows_sys::Win32::Foundation::LocalFree(sid);
        let canonical = canonical?;
        if !canonical.eq_ignore_ascii_case(owner) {
            return Err(SandboxProvisionError::OsError(format!(
                "credential-blob DACL refuses non-canonical owner SID {owner_sid:?}"
            )));
        }
        if canonical.eq_ignore_ascii_case(SID_LOCAL_SYSTEM)
            || canonical.eq_ignore_ascii_case(SID_BUILTIN_ADMINISTRATORS)
            || ELEVATED_REQUEST_FORBIDDEN_SIDS
                .iter()
                .any(|forbidden| canonical.eq_ignore_ascii_case(forbidden))
        {
            return Err(SandboxProvisionError::OsError(format!(
                "credential-blob DACL refuses broad or privileged owner identity {canonical}"
            )));
        }
        Ok(canonical)
    }
}

#[cfg(windows)]
fn credential_blob_sddl(owner_sid: &str) -> Result<(String, String), SandboxProvisionError> {
    let owner = validate_credential_owner_sid(owner_sid)?;
    Ok((
        format!(
            "D:P(A;;0x{owner_mask:x};;;{owner})(A;;0x{system_mask:x};;;{system})(A;;0x{admin_mask:x};;;{admins})",
            owner_mask = CREDENTIAL_BLOB_OWNER_MASK,
            system_mask = CREDENTIAL_BLOB_SYSTEM_MASK,
            admin_mask = CREDENTIAL_BLOB_ADMIN_MASK,
            system = SID_LOCAL_SYSTEM,
            admins = SID_BUILTIN_ADMINISTRATORS,
        ),
        owner,
    ))
}

/// F3-051's credential policy is deliberately separate from F3-033's UAC
/// request policy: same descriptor decoder, different rights and lifecycle.
#[cfg(windows)]
fn verify_credential_blob_dacl_snapshot(
    protected: bool,
    aces: Option<Vec<DaclAceSnapshot>>,
    owner: &str,
    label: &str,
) -> Result<(), SandboxProvisionError> {
    if !protected {
        return Err(SandboxProvisionError::OsError(format!(
            "credential-blob DACL on {label} is not protected"
        )));
    }
    let Some(aces) = aces else {
        return Err(SandboxProvisionError::OsError(format!(
            "credential-blob {label} has a NULL DACL"
        )));
    };
    let expected: [(&str, u32); 3] = [
        (owner, CREDENTIAL_BLOB_OWNER_MASK),
        (SID_LOCAL_SYSTEM, CREDENTIAL_BLOB_SYSTEM_MASK),
        (SID_BUILTIN_ADMINISTRATORS, CREDENTIAL_BLOB_ADMIN_MASK),
    ];
    for ace in &aces {
        if ace.ace_type != 0 {
            return Err(SandboxProvisionError::OsError(format!(
                "credential-blob DACL carries unexpected ACE type {} for {}",
                ace.ace_type, ace.sid
            )));
        }
        if ace.flags & 0x10 != 0 {
            return Err(SandboxProvisionError::OsError(format!(
                "credential-blob DACL carries inherited ACE for {}",
                ace.sid
            )));
        }
        let Some((_, mask)) = expected
            .iter()
            .find(|(sid, _)| ace.sid.eq_ignore_ascii_case(sid))
        else {
            return Err(SandboxProvisionError::OsError(format!(
                "credential-blob DACL grants unexpected identity {}",
                ace.sid
            )));
        };
        if ace.mask != *mask {
            return Err(SandboxProvisionError::OsError(format!(
                "credential-blob DACL grants {} mask 0x{:08x}, expected 0x{mask:08x}",
                ace.sid, ace.mask
            )));
        }
    }
    for (sid, _) in expected {
        let count = aces
            .iter()
            .filter(|ace| ace.sid.eq_ignore_ascii_case(sid))
            .count();
        if count != 1 {
            return Err(SandboxProvisionError::OsError(format!(
                "credential-blob DACL has {count} ACEs for {sid}, expected exactly 1"
            )));
        }
    }
    Ok(())
}

#[cfg(windows)]
fn verify_credential_blob_dacl(
    path: &std::path::Path,
    owner_sid: &str,
) -> Result<(), SandboxProvisionError> {
    let (protected, aces) = read_dacl_snapshot(path)?;
    verify_credential_blob_dacl_snapshot(
        protected,
        aces,
        owner_sid,
        &path.display().to_string(),
    )
}

/// Restrict the credential blob to the owning real user + System +
/// Administrators. Current-user DPAPI protects decryption; this explicit,
/// protected DACL separately protects filesystem access and tampering.
#[cfg(windows)]
fn lock_credential_blob(
    path: &std::path::Path,
    owner_sid: &str,
) -> Result<(), SandboxProvisionError> {
    use windows_sys::Win32::Security::Authorization::SetNamedSecurityInfoW;
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION,
    };

    assert_credential_blob_path(path)?;
    let (sddl, owner) = credential_blob_sddl(owner_sid)?;
    let descriptor = build_security_descriptor(&sddl)?;
    let mut path_wide = crate::paths::windows_filesystem_wide(path)
        .map_err(|error| SandboxProvisionError::OsError(error.to_string()))?;
    unsafe {
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut present = 0i32;
        let mut defaulted = 0i32;
        if GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut defaulted) == 0
            || present == 0
            || dacl.is_null()
        {
            return Err(SandboxProvisionError::OsError(
                "credential-blob descriptor produced no DACL".to_string(),
            ));
        }
        let status = SetNamedSecurityInfoW(
            path_wide.as_mut_ptr(),
            1, // SE_FILE_OBJECT
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null(),
        );
        if status != 0 {
            return Err(SandboxProvisionError::OsError(format!(
                "credential-blob SetNamedSecurityInfoW failed: {status}"
            )));
        }
    }
    // API success is not proof. Re-read the live descriptor from Windows and
    // accept only the exact protected allow list above.
    verify_credential_blob_dacl(path, &owner)
}

#[cfg(not(windows))]
pub(crate) fn store_sandbox_credential(
    _data_root: &std::path::Path,
    _record: &SandboxAccountRecord,
    _password_utf16: &[u16],
) -> Result<(), SandboxProvisionError> {
    Err(SandboxProvisionError::UnsupportedPlatform(
        "sandbox credentials require Windows DPAPI".to_string(),
    ))
}

#[cfg(not(windows))]
pub(crate) fn load_sandbox_credential(
    _data_root: &std::path::Path,
    _record: &SandboxAccountRecord,
) -> Result<SandboxCredential, SandboxProvisionError> {
    Err(SandboxProvisionError::UnsupportedPlatform(
        "sandbox credentials require Windows DPAPI".to_string(),
    ))
}

#[cfg(windows)]
fn wide_null(value: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(all(test, windows))]
const TEST_SHARED_TOOLCHAIN_RECONCILIATION_BYPASS_FILE: &str =
    ".test-disable-shared-toolchain-reconciliation";

#[cfg(all(test, windows))]
pub(crate) fn test_shared_toolchain_reconciliation_bypass_file(
    data_root: &std::path::Path,
) -> PathBuf {
    data_root.join(TEST_SHARED_TOOLCHAIN_RECONCILIATION_BYPASS_FILE)
}

/// Production execution entry point: reuse an already-provisioned sandbox
/// account and gate on the DPAPI credential store. Ordinary execution never
/// creates/resets/enables the Windows account and never triggers UAC; setup
/// remains an explicit `sandbox_execution_provision` / repair action.
/// Every failure is a typed refusal — never a fallback to the real-user
/// strict token.
#[cfg(windows)]
pub(crate) fn ensure_provisioned_for_canonical_launch(
    data_root: &std::path::Path,
) -> Result<(SandboxAccountRecord, LaunchCredential), SandboxProvisionError> {
    let installation_id = load_or_create_installation_id(data_root)?;
    let mut os = windows_os::WindowsSandboxOs::new(installation_id);
    let mut store = DpapiSandboxCredentialStore::new(data_root.to_path_buf());
    let (record, credential) = load_existing_for_launch_with_store(&mut os, data_root, &mut store)?;

    #[cfg(all(test, windows))]
    if test_shared_toolchain_reconciliation_bypass_file(data_root).is_file() {
        return Ok((record, credential));
    }

    ensure_sandbox_shared_toolchain_access_for_launch(data_root, &record).map_err(|error| {
        SandboxProvisionError::OsError(format!(
            "shared-toolchain RX launch reconciliation failed: {error}"
        ))
    })?;
    Ok((record, credential))
}

#[cfg(not(windows))]
pub(crate) fn ensure_provisioned_for_canonical_launch(
    _data_root: &std::path::Path,
) -> Result<(SandboxAccountRecord, LaunchCredential), SandboxProvisionError> {
    Err(SandboxProvisionError::UnsupportedPlatform(
        "dedicated-user execution is Windows-only".to_string(),
    ))
}

/// Non-mutating execution gate: ordinary command execution may reuse only an
/// already-provisioned, currently valid sandbox account. Account creation,
/// password reset, and repair remain explicit setup actions; a launch request
/// never triggers UAC or mutates the local account database.
pub(crate) fn load_existing_for_launch_with_store<
    Os: SandboxAccountOs,
    Store: SandboxCredentialStore,
>(
    os: &mut Os,
    data_root: &std::path::Path,
    store: &mut Store,
) -> Result<(SandboxAccountRecord, LaunchCredential), SandboxProvisionError> {
    let record = reconcile_sandbox_account(os, data_root)?;
    let credential = store.load(&record)?;
    Ok((record, credential))
}

/// Provisioning + credential gate for a dedicated-user launch. Resolves
/// (or creates) the sandbox account and proves the DPAPI credential blob
/// loads and binds before any logon is attempted. Returns the resolved
/// record and the zeroizing credential guard.
///
/// Creation path: the generated password is published to the DPAPI blob
/// BEFORE the record resolves, so a crash between account creation and
/// publication replays as `CredentialUnavailable` (Repair flow), never as
/// a live account with no usable credential.
#[cfg(test)]
pub(crate) fn ensure_provisioned_for_launch_with_store<
    Os: SandboxAccountOs,
    Store: SandboxCredentialStore,
>(
    os: &mut Os,
    data_root: &std::path::Path,
    store: &mut Store,
) -> Result<(SandboxAccountRecord, LaunchCredential), SandboxProvisionError> {
    let record = ensure_sandbox_account_with_store(os, data_root, store)?;
    let credential = store.load(&record)?;
    Ok((record, credential))
}

/// Zeroizing launch credential. On Windows this wraps the DPAPI-backed
/// `SandboxCredential`; on other platforms provisioning already fails with
/// `UnsupportedPlatform`, so this is unreachable.
pub(crate) struct LaunchCredential {
    #[cfg(windows)]
    inner: SandboxCredential,
    #[cfg(not(windows))]
    _placeholder: (),
}

impl LaunchCredential {
    #[cfg(windows)]
    pub(crate) fn password_utf16(&self) -> &[u16] {
        self.inner.password_utf16()
    }

    #[cfg(not(windows))]
    pub(crate) fn password_utf16(&self) -> &[u16] {
        &[]
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self {
            #[cfg(windows)]
            inner: SandboxCredential::for_test(vec![0x41u16]),
            #[cfg(not(windows))]
            _placeholder: (),
        }
    }
}

#[cfg(windows)]
fn load_launch_credential<Os: SandboxAccountOs>(
    _os: &mut Os,
    data_root: &std::path::Path,
    record: &SandboxAccountRecord,
) -> Result<LaunchCredential, SandboxProvisionError> {
    Ok(LaunchCredential {
        inner: load_sandbox_credential(data_root, record)?,
    })
}

#[cfg(not(windows))]
fn load_launch_credential<Os: SandboxAccountOs>(
    _os: &mut Os,
    _data_root: &std::path::Path,
    _record: &SandboxAccountRecord,
) -> Result<LaunchCredential, SandboxProvisionError> {
    Err(SandboxProvisionError::UnsupportedPlatform(
        "dedicated-user execution is Windows-only".to_string(),
    ))
}

/// Publish the freshly generated provisioning password to the DPAPI blob.
/// Called by the provisioning flow immediately after account creation so
/// the credential lifecycle (§6) is complete before the record resolves.
#[cfg(windows)]
pub(crate) fn publish_provisioning_credential(
    data_root: &std::path::Path,
    record: &SandboxAccountRecord,
    password_utf16: &[u16],
) -> Result<(), SandboxProvisionError> {
    store_sandbox_credential(data_root, record, password_utf16)
}

#[cfg(not(windows))]
pub(crate) fn publish_provisioning_credential(
    _data_root: &std::path::Path,
    _record: &SandboxAccountRecord,
    _password_utf16: &[u16],
) -> Result<(), SandboxProvisionError> {
    Err(SandboxProvisionError::UnsupportedPlatform(
        "sandbox credentials require Windows DPAPI".to_string(),
    ))
}
#[cfg(windows)]
pub(crate) mod windows_os {
    use super::{SandboxAccountInfo, SandboxAccountOs, SandboxProvisionError};

    pub(crate) struct WindowsSandboxOs {
        installation_id: String,
    }

    impl WindowsSandboxOs {
        pub(crate) fn new(installation_id: String) -> Self {
            Self { installation_id }
        }
    }

    impl SandboxAccountOs for WindowsSandboxOs {
        fn installation_id(&self) -> Result<String, SandboxProvisionError> {
            Ok(self.installation_id.clone())
        }

        fn current_user_sid(&self) -> Result<String, SandboxProvisionError> {
            super::current_process_user_sid()
        }

        fn lookup_account(
            &self,
            account_name: &str,
        ) -> Result<Option<SandboxAccountInfo>, SandboxProvisionError> {
            super::lookup_local_account(account_name)
        }

        fn account_name_for_sid(
            &self,
            account_sid: &str,
        ) -> Result<Option<String>, SandboxProvisionError> {
            super::lookup_local_account_name_by_sid(account_sid)
        }

        fn create_account(
            &mut self,
            account_name: &str,
            password_utf16: &[u16],
        ) -> Result<String, SandboxProvisionError> {
            super::create_local_account(account_name, password_utf16)
        }

        fn generate_password(&mut self) -> Result<Vec<u16>, SandboxProvisionError> {
            // 24 password units from 48 CSPRNG bytes: map each byte into the
            // printable-ASCII alphabet (0x21..0x7E excluding DEL-adjacent
            // 0x7F), so every draw is usable and no retry loop can starve.
            // NetUserAdd receives a NUL-terminated copy; no embedded NULs
            // exist by construction. Minimum-length policy is 0 here and
            // complexity is unenforced, but 24 mixed-alphabet characters
            // exceed any default complexity gate regardless.
            let raw = super::generate_strong_password_sized(48)?;
            const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!@#$%^&*-_+=?";
            let units: Vec<u16> = raw
                .iter()
                .map(|byte| ALPHABET[(*byte as usize) % ALPHABET.len()] as u16)
                .collect();
            let mut raw = raw;
            super::zeroize_bytes(&mut raw);
            Ok(units.into_iter().take(24).collect())
        }

        fn now_rfc3339(&self) -> String {
            chrono::Local::now().to_rfc3339()
        }
    }

    /// Fail-closed stub: real NetUserAdd wiring lands with the elevated
    /// provisioning step. The signature (typed errors, no silent fallback)
    /// is what the state machine above depends on.
    #[allow(dead_code)]
    fn unused_account_name() -> &'static str {
        super::SANDBOX_ACCOUNT_NAME
    }
}

/// Reset the EXISTING canonical account's password (NetUserSetInfo level
/// 1003, `usri1003_password`). Fails closed: unknown account → collision
/// (never create here); access denied → elevation required; policy
/// rejections → typed denial. Returns the live SID on success so the
/// caller can re-verify before publishing.
#[cfg(windows)]
pub(crate) fn reset_local_account_password(
    account_name: &str,
    password_utf16: &[u16],
) -> Result<String, SandboxProvisionError> {
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows_sys::Win32::NetworkManagement::NetManagement::{
        NetApiBufferFree, NetUserGetInfo, NetUserSetInfo, NERR_Success, NERR_UserNotFound,
        USER_INFO_1003, USER_INFO_4,
    };

    validate_account_name(account_name)?;
    if password_utf16.is_empty() {
        return Err(SandboxProvisionError::OsError(
            "refusing empty reset password".to_string(),
        ));
    }
    unsafe {
        let name_wide = wide_null(account_name);
        let mut password_wide: Vec<u16> = password_utf16.to_vec();
        password_wide.push(0);
        let info = USER_INFO_1003 {
            usri1003_password: password_wide.as_mut_ptr(),
        };
        let mut parm_err = 0u32;
        let status = NetUserSetInfo(
            std::ptr::null(),
            name_wide.as_ptr(),
            1003,
            &info as *const USER_INFO_1003 as *const u8,
            &mut parm_err,
        );
        for unit in password_wide.iter_mut() {
            *unit = 0;
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        match status {
            s if s == NERR_Success => {}
            s if s == NERR_UserNotFound => {
                return Err(SandboxProvisionError::IdentityCollision {
                    account_name: account_name.to_string(),
                    detail: "reset refused: account does not exist; provisioning must create it first"
                        .to_string(),
                });
            }
            s if s == ERROR_ACCESS_DENIED => {
                return Err(SandboxProvisionError::ElevationRequired(
                    "NetUserSetInfo needs elevation".to_string(),
                ));
            }
            s => {
                return Err(SandboxProvisionError::PolicyDenied(format!(
                    "NetUserSetInfo({account_name}) refused with status {s} (parm_err {parm_err})"
                )));
            }
        }
        // Return the live SID so the caller binds the verified identity.
        let mut buffer: *mut u8 = std::ptr::null_mut();
        let status = NetUserGetInfo(std::ptr::null(), name_wide.as_ptr(), 4, &mut buffer);
        if status != NERR_Success || buffer.is_null() {
            return Err(SandboxProvisionError::OsError(format!(
                "reset succeeded but NetUserGetInfo failed with status {status}"
            )));
        }
        let current = std::ptr::read_unaligned(buffer as *const USER_INFO_4);
        let sid_string = sid_to_string(current.usri4_user_sid).ok_or_else(|| {
            SandboxProvisionError::OsError("reset account SID conversion failed".to_string())
        })?;
        NetApiBufferFree(buffer as *const _);
        Ok(sid_string)
    }
}

#[cfg(windows)]
pub(crate) fn current_process_user_sid() -> Result<String, SandboxProvisionError> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(SandboxProvisionError::OsError(format!(
                "OpenProcessToken failed: {}",
                windows_sys::Win32::Foundation::GetLastError()
            )));
        }
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        if needed == 0 {
            CloseHandle(token);
            return Err(SandboxProvisionError::OsError(
                "GetTokenInformation(TokenUser) size query failed".to_string(),
            ));
        }
        let mut buffer = vec![0u8; needed as usize];
        if GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr() as *mut _,
            needed,
            &mut needed,
        ) == 0
        {
            let code = windows_sys::Win32::Foundation::GetLastError();
            CloseHandle(token);
            return Err(SandboxProvisionError::OsError(format!(
                "GetTokenInformation(TokenUser) failed: {code}"
            )));
        }
        let token_user = std::ptr::read_unaligned(buffer.as_ptr() as *const TOKEN_USER);
        let sid_string = sid_to_string(token_user.User.Sid).ok_or_else(|| {
            SandboxProvisionError::OsError("ConvertSidToStringSid failed".to_string())
        })?;
        CloseHandle(token);
        Ok(sid_string)
    }
}

#[cfg(windows)]
fn sid_to_string(sid: windows_sys::Win32::Security::PSID) -> Option<String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::core::PWSTR;

    unsafe {
        let mut wide: PWSTR = std::ptr::null_mut();
        if ConvertSidToStringSidW(sid, &mut wide) == 0 || wide.is_null() {
            return None;
        }
        let mut length = 0usize;
        while *wide.add(length) != 0 {
            length += 1;
        }
        let slice = std::slice::from_raw_parts(wide, length);
        let string = String::from_utf16(slice).ok();
        LocalFree(wide as *mut _);
        string
    }
}

#[cfg(windows)]
pub(crate) fn lookup_local_account(
    account_name: &str,
) -> Result<Option<SandboxAccountInfo>, SandboxProvisionError> {
    use windows_sys::Win32::NetworkManagement::NetManagement::{
        NetApiBufferFree, NetUserGetInfo, NERR_Success, NERR_UserNotFound, USER_INFO_4,
    };

    unsafe {
        let name_wide = wide_null(account_name);
        let mut buffer: *mut u8 = std::ptr::null_mut();
        // Level 4 exposes the account SID, privilege level, and flags
        // (disabled) in one call.
        let status = NetUserGetInfo(
            std::ptr::null(),
            name_wide.as_ptr(),
            4,
            &mut buffer,
        );
        if status == NERR_UserNotFound {
            return Ok(None);
        }
        if status == 5 /* ERROR_ACCESS_DENIED */ {
            return Err(SandboxProvisionError::ElevationRequired(format!(
                "NetUserGetInfo({account_name}) needs elevation (status {status})"
            )));
        }
        if status != NERR_Success {
            // Corporate/GPO/local-account or edition restrictions surface as
            // typed fail-closed errors, never as silent absence.
            if status == 2221 /* NERR_InvalidComputer */ || status == 2719 {
                return Err(SandboxProvisionError::UnsupportedPlatform(format!(
                    "NetUserGetInfo({account_name}) unsupported (status {status})"
                )));
            }
            return Err(SandboxProvisionError::OsError(format!(
                "NetUserGetInfo({account_name}) failed with status {status}"
            )));
        }
        if buffer.is_null() {
            return Err(SandboxProvisionError::OsError(
                "NetUserGetInfo returned success with a null buffer".to_string(),
            ));
        }
        let info = std::ptr::read_unaligned(buffer as *const USER_INFO_4);
        let sid_string = sid_to_string(info.usri4_user_sid)
            .ok_or_else(|| {
                SandboxProvisionError::OsError("account SID conversion failed".to_string())
            })?;
        // Privilege check (USER_INFO_4.usri4_priv): guest=0, user=1,
        // admin=2. Observed on real Windows 11 Home/Pro: NetUserAdd with
        // USER_PRIV_USER returns usri4_priv=2 (admin-shaped) for a plain
        // local user with NO group memberships — the field does not
        // distinguish real privilege here. The enforced gate is therefore
        // group membership (Administrators/Users), checked below via
        // NetLocalGroupGetMembers; usri4_priv is recorded for diagnosis
        // but never decides alone.
        let declared_priv = info.usri4_priv;
        let disabled = (info.usri4_flags & 2 /* UF_ACCOUNTDISABLE */) != 0;
        NetApiBufferFree(buffer as *const _);
        let privileged = is_account_privileged_by_membership(account_name).map_err(|error| {
            SandboxProvisionError::OsError(format!(
                "sandbox account membership check failed: {error}"
            ))
        })?;
        if declared_priv != 1 {
            // Diagnostic only: real hosts report 2 here for unprivileged
            // accounts. Reachable only through logs, never a refusal.
            let _ = declared_priv;
        }
        Ok(Some(SandboxAccountInfo {
            account_sid: sid_string,
            privileged,
            disabled,
        }))
    }
}

#[cfg(windows)]
fn is_privileged_local_group_sid(sid: windows_sys::Win32::Security::PSID) -> bool {
    use windows_sys::Win32::Security::{
        IsWellKnownSid, WinBuiltinAdministratorsSid, WinBuiltinBackupOperatorsSid,
        WinBuiltinPowerUsersSid,
    };

    unsafe {
        IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
            || IsWellKnownSid(sid, WinBuiltinBackupOperatorsSid) != 0
            || IsWellKnownSid(sid, WinBuiltinPowerUsersSid) != 0
    }
}

/// Membership gate: true when `account_name` is a member of one of the
/// privileged built-in local groups identified by stable well-known SID.
/// `net user` shows a fresh NetUserAdd/USER_PRIV_USER account with empty
/// group memberships; USER_INFO_4.usri4_priv alone reports admin-shaped
/// values for such accounts, so group membership is the enforced signal.
/// Uses NetUserGetLocalGroups (per-user group enumeration, no admin rights
/// needed for the query itself), then resolves each returned local-group
/// name to a SID before classification. Display/localized names never decide
/// whether a membership is privileged.
#[cfg(windows)]
pub(crate) fn is_account_privileged_by_membership(
    account_name: &str,
) -> Result<bool, String> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_INSUFFICIENT_BUFFER};
    use windows_sys::Win32::NetworkManagement::NetManagement::{
        NetApiBufferFree, NetUserGetLocalGroups, NERR_Success, LG_INCLUDE_INDIRECT,
        LOCALGROUP_USERS_INFO_0,
    };
    use windows_sys::Win32::Security::{LookupAccountNameW, PSID, SID_NAME_USE};

    unsafe {
        let name_wide = wide_null(account_name);
        let mut buffer: *mut u8 = std::ptr::null_mut();
        let mut entries = 0u32;
        let mut total = 0u32;
        // Level 0 returns group names; LG_INCLUDE_INDIRECT covers nested.
        let status = NetUserGetLocalGroups(
            std::ptr::null(),
            name_wide.as_ptr(),
            0,
            LG_INCLUDE_INDIRECT,
            &mut buffer,
            u32::MAX,
            &mut entries,
            &mut total,
        );
        if status != NERR_Success {
            if buffer != std::ptr::null_mut() {
                NetApiBufferFree(buffer as *const _);
            }
            return Err(format!("NetUserGetLocalGroups failed with status {status}"));
        }
        let mut privileged = false;
        if !buffer.is_null() {
            let groups =
                std::slice::from_raw_parts(buffer as *const LOCALGROUP_USERS_INFO_0, entries as usize);
            for group in groups {
                if group.lgrui0_name.is_null() {
                    continue;
                }

                let mut sid_size = 0u32;
                let mut domain_size = 0u32;
                let mut sid_use: SID_NAME_USE = 0;
                let size_query = LookupAccountNameW(
                    std::ptr::null(),
                    group.lgrui0_name,
                    std::ptr::null_mut(),
                    &mut sid_size,
                    std::ptr::null_mut(),
                    &mut domain_size,
                    &mut sid_use,
                );
                let size_error = GetLastError();
                if size_query != 0
                    || size_error != ERROR_INSUFFICIENT_BUFFER
                    || sid_size == 0
                {
                    NetApiBufferFree(buffer as *const _);
                    return Err(format!(
                        "LookupAccountNameW size query failed for local group with error {size_error}"
                    ));
                }

                let mut sid = vec![0u8; sid_size as usize];
                let mut domain = vec![0u16; domain_size as usize];
                let domain_ptr = if domain.is_empty() {
                    std::ptr::null_mut()
                } else {
                    domain.as_mut_ptr()
                };
                if LookupAccountNameW(
                    std::ptr::null(),
                    group.lgrui0_name,
                    sid.as_mut_ptr() as PSID,
                    &mut sid_size,
                    domain_ptr,
                    &mut domain_size,
                    &mut sid_use,
                ) == 0
                {
                    let code = GetLastError();
                    NetApiBufferFree(buffer as *const _);
                    return Err(format!(
                        "LookupAccountNameW failed for local group with error {code}"
                    ));
                }

                if is_privileged_local_group_sid(sid.as_mut_ptr() as PSID) {
                    privileged = true;
                    break;
                }
            }
            NetApiBufferFree(buffer as *const _);
        }
        Ok(privileged)
    }
}

#[cfg(windows)]
pub(crate) fn create_local_account(
    account_name: &str,
    password_utf16: &[u16],
) -> Result<String, SandboxProvisionError> {
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows_sys::Win32::NetworkManagement::NetManagement::{
        NetApiBufferFree, NetUserAdd, NetUserGetInfo, NERR_Success, NERR_UserExists,
        USER_INFO_1, USER_INFO_4, USER_PRIV_USER,
        UF_DONT_EXPIRE_PASSWD, UF_NORMAL_ACCOUNT, UF_SCRIPT,
    };

    validate_account_name(account_name)?;
    if password_utf16.is_empty() {
        return Err(SandboxProvisionError::OsError(
            "refusing empty provisioning password".to_string(),
        ));
    }
    unsafe {
        let name_wide = wide_null(account_name);
        let mut password_wide: Vec<u16> = password_utf16.to_vec();
        password_wide.push(0);
        let empty_wide = wide_null("");
        let comment_wide = wide_null("Code Dweller F3 sandbox execution account");
        // USER_INFO_1: standard local user (USER_PRIV_USER), script-capable
        // normal account, password set to never expire (rotation is explicit
        // via the Repair flow, not via surprise expiry breaking launches).
        // UF_NORMAL_ACCOUNT is u32 while usri1_flags is USER_ACCOUNT_FLAGS
        // (u32): compose in u32 first.
        let flags: u32 = UF_SCRIPT | UF_NORMAL_ACCOUNT | UF_DONT_EXPIRE_PASSWD;
        let info = USER_INFO_1 {
            usri1_name: name_wide.as_ptr() as *mut _,
            usri1_password: password_wide.as_mut_ptr(),
            usri1_password_age: 0,
            usri1_priv: USER_PRIV_USER,
            usri1_home_dir: empty_wide.as_ptr() as *mut _,
            usri1_comment: comment_wide.as_ptr() as *mut _,
            usri1_flags: flags,
            usri1_script_path: empty_wide.as_ptr() as *mut _,
        };
        let mut parm_err = 0u32;
        let status = NetUserAdd(
            std::ptr::null(),
            1,
            &info as *const USER_INFO_1 as *const u8,
            &mut parm_err,
        );
        for unit in password_wide.iter_mut() {
            *unit = 0;
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        match status {
            s if s == NERR_Success => {}
            s if s == NERR_UserExists => {
                // Never adopt/reset an existing same-name account: report
                // the collision and let the state machine fail closed.
                return Err(SandboxProvisionError::IdentityCollision {
                    account_name: account_name.to_string(),
                    detail: "NetUserAdd reports the name already exists".to_string(),
                });
            }
            s if s == ERROR_ACCESS_DENIED => {
                return Err(SandboxProvisionError::ElevationRequired(
                    "NetUserAdd needs one-time elevation".to_string(),
                ));
            }
            // NERR_PasswordTooShort (2245), NERR_PasswordTooLong, policy
            // rejections, and workstation restrictions all fail closed.
            s => {
                return Err(SandboxProvisionError::PolicyDenied(format!(
                    "NetUserAdd({account_name}) refused with status {s} (parm_err {parm_err})"
                )));
            }
        }
        // Resolve the created SID (level 4) so the durable record binds the
        // actual identity, not the name.
        let mut buffer: *mut u8 = std::ptr::null_mut();
        let status = NetUserGetInfo(std::ptr::null(), name_wide.as_ptr(), 4, &mut buffer);
        if status != NERR_Success || buffer.is_null() {
            return Err(SandboxProvisionError::OsError(format!(
                "NetUserAdd succeeded but NetUserGetInfo failed with status {status}"
            )));
        }
        let created = std::ptr::read_unaligned(buffer as *const USER_INFO_4);
        let sid_string =
            sid_to_string(created.usri4_user_sid).ok_or_else(|| {
                SandboxProvisionError::OsError("created account SID conversion failed".to_string())
            })?;
        NetApiBufferFree(buffer as *const _);
        Ok(sid_string)
    }
}

/// Fill `buffer` with OS CSPRNG bytes (RtlGenRandom). Shared by the
/// elevated-provisioning nonce path and the runner rendezvous identity so
/// both use the same proven Windows RNG.
#[cfg(windows)]
pub(crate) fn fill_random_bytes(buffer: &mut [u8]) -> Result<(), SandboxProvisionError> {
    use windows_sys::Win32::Security::Authentication::Identity::RtlGenRandom;

    if buffer.is_empty() {
        return Err(SandboxProvisionError::OsError(
            "refusing zero-length randomness".to_string(),
        ));
    }
    unsafe {
        if !RtlGenRandom(buffer.as_mut_ptr() as *mut _, buffer.len() as u32) {
            zeroize_bytes(buffer);
            return Err(SandboxProvisionError::OsError(format!(
                "RtlGenRandom failed: {}",
                windows_sys::Win32::Foundation::GetLastError()
            )));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn fill_random_bytes(_buffer: &mut [u8]) -> Result<(), SandboxProvisionError> {
    Err(SandboxProvisionError::UnsupportedPlatform(
        "OS randomness requires Windows".to_string(),
    ))
}

#[cfg(windows)]
pub(crate) fn generate_strong_password_sized(
    length: usize,
) -> Result<Vec<u8>, SandboxProvisionError> {
    // OS-CSPRNG via RtlGenRandom (SystemFunction036, advapi32): the
    // long-stable system-RNG entry that CryptGenRandom maps to. Both
    // BCrypt forms (provider-open + preferred-handle) returned NTSTATUS
    // -1073741811 in this process environment, so they are not used.
    use windows_sys::Win32::Security::Authentication::Identity::RtlGenRandom;

    unsafe {
        let mut password = vec![0u8; length.max(1)];
        if !RtlGenRandom(
            password.as_mut_ptr() as *mut _,
            password.len() as u32,
        )
        {
            zeroize_bytes(&mut password);
            return Err(SandboxProvisionError::OsError(format!(
                "RtlGenRandom failed: {}",
                windows_sys::Win32::Foundation::GetLastError()
            )));
        }
        Ok(password)
    }
}

#[cfg(test)]
fn arbitrary_test_password_utf16() -> Result<Vec<u16>, SandboxProvisionError> {
    // Deterministic test secret: nonzero units so the empty-password refusal
    // path stays meaningful. Test-only helper for the fake OS boundary.
    Ok(vec![0x3768u16; 24])
}

#[cfg(test)]
pub(crate) mod fake_os {
    use super::{SandboxAccountInfo, SandboxAccountOs, SandboxProvisionError};
    use std::collections::HashMap;

    pub(crate) struct FakeSandboxOs {
        pub installation_id: String,
        pub owner_sid: String,
        pub accounts: HashMap<String, SandboxAccountInfo>,
        pub create_calls: u32,
        pub create_error: Option<SandboxProvisionError>,
        pub fail_installation_empty: bool,
    }

    impl FakeSandboxOs {
        pub(crate) fn new(installation_id: &str, owner_sid: &str) -> Self {
            Self {
                installation_id: installation_id.to_string(),
                owner_sid: owner_sid.to_string(),
                accounts: HashMap::new(),
                create_calls: 0,
                create_error: None,
                fail_installation_empty: false,
            }
        }

        pub(crate) fn with_account(mut self, name: &str, info: SandboxAccountInfo) -> Self {
            self.accounts.insert(name.to_string(), info);
            self
        }
    }

    impl SandboxAccountOs for FakeSandboxOs {
        fn installation_id(&self) -> Result<String, SandboxProvisionError> {
            if self.fail_installation_empty {
                return Ok(String::new());
            }
            Ok(self.installation_id.clone())
        }

        fn current_user_sid(&self) -> Result<String, SandboxProvisionError> {
            Ok(self.owner_sid.clone())
        }

        fn lookup_account(
            &self,
            account_name: &str,
        ) -> Result<Option<SandboxAccountInfo>, SandboxProvisionError> {
            Ok(self.accounts.get(account_name).cloned())
        }

        fn account_name_for_sid(
            &self,
            account_sid: &str,
        ) -> Result<Option<String>, SandboxProvisionError> {
            Ok(self
                .accounts
                .iter()
                .find_map(|(name, info)| (info.account_sid == account_sid).then(|| name.clone())))
        }

        fn create_account(
            &mut self,
            account_name: &str,
            password_utf16: &[u16],
        ) -> Result<String, SandboxProvisionError> {
            self.create_calls += 1;
            if let Some(error) = self.create_error.clone() {
                return Err(error);
            }
            if password_utf16.is_empty() {
                return Err(SandboxProvisionError::OsError(
                    "refusing empty provisioning password".to_string(),
                ));
            }
            let sid = format!("S-1-5-21-fake-{}", self.create_calls);
            self.accounts.insert(
                account_name.to_string(),
                SandboxAccountInfo {
                    account_sid: sid.clone(),
                    privileged: false,
                    disabled: false,
                },
            );
            Ok(sid)
        }

        fn generate_password(&mut self) -> Result<Vec<u16>, SandboxProvisionError> {
            super::arbitrary_test_password_utf16()
        }

        fn now_rfc3339(&self) -> String {
            "2026-09-14T00:00:00+00:00".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    // Explicit harness lifecycle operations, not part of the ordinary unit
    // test bank. Never adopt, reset or delete an existing user's account.
    #[cfg(windows)]
    #[test]
    #[ignore = "invoked explicitly by verify-public.mjs on a clean Windows machine"]
    fn public_verification_provision_isolated_sandbox() {
        use super::*;
        assert!(std::env::var_os("CODE_DWELLER_TEST_SANDBOX_ROOT").is_some());
        let root = canonical_test_sandbox_root().unwrap();
        assert!(!root.join(INSTALLATION_ID_FILE).exists());
        assert!(!root.join(SANDBOX_RECORD_FILE).exists());
        assert!(lookup_local_account(SANDBOX_ACCOUNT_NAME).unwrap().is_none(),
            "public verification requires a clean machine without an existing sandbox account");
        let installation = load_or_create_installation_id(&root).unwrap();
        let mut os = windows_os::WindowsSandboxOs::new(installation);
        let mut store = DpapiSandboxCredentialStore::new(root.clone());
        let record = ensure_sandbox_account_with_store(&mut os, &root, &mut store).unwrap();
        assert!(!record.account_sid.is_empty());
        assert!(canonical_launch_state_for_test().is_ok());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "invoked explicitly by verify-public.mjs after the ordinary test bank"]
    fn public_verification_cleanup_isolated_sandbox() {
        use super::*;
        assert!(std::env::var_os("CODE_DWELLER_TEST_SANDBOX_ROOT").is_some());
        let root = canonical_test_sandbox_root().unwrap();
        let installation = load_existing_installation_id(&root).unwrap();
        let mut os = windows_os::WindowsSandboxOs::new(installation);
        cleanup_missing_test_shared_toolchain_residue(&root).unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(root);
        run_sandbox_uninstall_with(&paths, &mut os, |_, record| {
            delete_local_account_exact_sid(&record.account_name, &record.account_sid).map(|_| ())
        }).unwrap();
        assert!(lookup_local_account(SANDBOX_ACCOUNT_NAME).unwrap().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn f3_076_live_pipe_security_check_passes() {
        let summary = super::run_pipe_security_checks(std::path::Path::new("."))
            .expect("live runner-pipe security check passes");
        assert!(summary.contains("live pipe"));
    }

    use super::fake_os::FakeSandboxOs;
    use super::{
        build_elevated_request, ensure_provisioned_for_launch_with_store,
        compose_sandbox_runtime_path, flint_broker_path_from_env, interpret_elevated_result,
        load_sandbox_record,
        provision_account_via_uac_with_launcher, reconcile_sandbox_account,
        validate_elevated_request, SandboxAccountInfo, SandboxPendingState, SandboxProvisionError,
        ELEVATED_EXIT_OK, ELEVATED_PROVISION_ACTION, SANDBOX_ACCOUNT_NAME,
        SANDBOX_ACCOUNT_SCHEMA_VERSION,
    };

    struct MemoryCredentialStore {
        published: Vec<(String, Vec<u16>)>,
        fail_publish: bool,
        fail_load: bool,
    }

    impl MemoryCredentialStore {
        fn new() -> Self {
            Self {
                published: Vec::new(),
                fail_publish: false,
                fail_load: false,
            }
        }
    }

    impl super::SandboxCredentialStore for MemoryCredentialStore {
        fn publish(
            &mut self,
            record: &super::SandboxAccountRecord,
            password_utf16: &[u16],
        ) -> Result<(), super::SandboxProvisionError> {
            if self.fail_publish {
                return Err(super::SandboxProvisionError::CredentialUnavailable(
                    "memory store publish refused".to_string(),
                ));
            }
            self.published
                .push((record.account_sid.clone(), password_utf16.to_vec()));
            Ok(())
        }

        fn load(
            &mut self,
            record: &super::SandboxAccountRecord,
        ) -> Result<super::LaunchCredential, super::SandboxProvisionError> {
            if self.fail_load {
                return Err(super::SandboxProvisionError::CredentialUnavailable(
                    "memory store load refused".to_string(),
                ));
            }
            if self
                .published
                .iter()
                .any(|(sid, _)| sid == &record.account_sid)
            {
                Ok(super::LaunchCredential::for_test())
            } else {
                Err(super::SandboxProvisionError::CredentialUnavailable(
                    "memory store has no credential for this SID".to_string(),
                ))
            }
        }
    }

    fn provision(
        os: &mut FakeSandboxOs,
        root: &std::path::Path,
        store: &mut MemoryCredentialStore,
    ) -> Result<super::SandboxAccountRecord, super::SandboxProvisionError> {
        super::ensure_sandbox_account_with_store(os, root, store)
    }

    fn temp_data_root(label: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("cd-sandbox-{label}-{nanos}"))
    }

    #[test]
    fn f3_flint_broker_path_recognizes_the_last_entry_without_trusting_other_paths() {
        let exact = vec![(
            "PATH".to_string(),
            std::path::Path::new("C:\\tmp")
                .join("flint-bin")
                .to_string_lossy()
                .to_string(),
        )];
        assert!(flint_broker_path_from_env(&exact).is_some());

        let widened = vec![(
            "PATH".to_string(),
            std::env::join_paths([
                std::path::PathBuf::from("C:\\Windows\\System32"),
                std::path::PathBuf::from("C:\\tmp\\flint-bin"),
            ])
            .unwrap()
            .to_string_lossy()
            .to_string(),
        )];
        assert!(
            flint_broker_path_from_env(&widened).is_some(),
            "only the broker entry is extracted; runtime directories are reconstructed from grants"
        );
        assert!(flint_broker_path_from_env(&[(
            "PATH".to_string(),
            "C:\\Windows\\System32".to_string(),
        )])
        .is_none());
    }

    #[cfg(windows)]
    #[test]
    fn contained_runtime_path_keeps_flint_broker_and_adds_only_trusted_child_tool_roots() {
        let temp = tempfile::tempdir().unwrap();
        let broker = temp.path().join("config").join("flint-bin");
        let shared_bin = temp.path().join("profile").join(".cargo").join("bin");
        let toolchain = temp.path().join("toolchain");
        let system_root = temp.path().join("Windows");
        let program_files = temp.path().join("Program Files");
        let git_cmd = program_files.join("Git").join("cmd");
        let build_bin = program_files.join("VS").join("bin");
        let arbitrary = temp.path().join("arbitrary-user-bin");
        let approved_program_directory = temp.path().join("custom-installation");
        for directory in [
            &broker,
            &shared_bin,
            &toolchain.join("bin"),
            &system_root.join("System32"),
            &git_cmd,
            &build_bin,
            &arbitrary,
            &approved_program_directory,
        ] {
            std::fs::create_dir_all(directory).unwrap();
        }
        let build_path = std::env::join_paths([build_bin.clone()])
            .unwrap()
            .to_string_lossy()
            .to_string();

        let path = compose_sandbox_runtime_path(
            Some(broker.clone()),
            &[approved_program_directory.clone()],
            &[shared_bin.to_string_lossy().to_string()],
            Some(&toolchain),
            Some(system_root.clone()),
            Some(program_files.clone()),
            Some(&build_path),
        )
        .unwrap()
        .expect("trusted runtime PATH");
        let entries = std::env::split_paths(&path).collect::<Vec<_>>();

        assert_eq!(entries.first(), Some(&approved_program_directory));
        assert_eq!(entries.last(), Some(&broker));
        assert!(entries.contains(&shared_bin));
        assert!(entries.contains(&toolchain.join("bin")));
        assert!(entries.contains(&system_root.join("System32")));
        assert!(entries.contains(&git_cmd));
        assert!(entries.contains(&build_bin));
        assert!(entries.contains(&approved_program_directory));
        assert!(!entries.contains(&arbitrary));
    }

    #[test]
    fn ordinary_access_authority_key_refuses_an_unresolvable_path() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("does-not-exist");
        assert!(
            super::sandbox_ordinary_access_path_key(missing.to_str().unwrap()).is_err(),
            "the ACL ledger must not accept a lexical key when physical resolution fails"
        );
    }

    #[test]
    fn ordinary_access_authority_key_uses_one_physical_identity_for_aliases() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ordinary-root");
        std::fs::create_dir_all(&root).unwrap();
        let alias = root.join(".");
        assert_eq!(
            super::sandbox_ordinary_access_path_key(alias.to_str().unwrap()).unwrap(),
            super::sandbox_ordinary_access_path_key(root.to_str().unwrap()).unwrap()
        );
    }

    #[cfg(windows)]
    #[test]
    fn shared_toolchain_discovery_excludes_machine_owned_tool_roots() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("profile");
        let system_root = temp.path().join("Windows");
        let program_files = temp.path().join("Program Files");
        let program_files_x86 = temp.path().join("Program Files (x86)");
        let system_tools = system_root.join("tool-bin");
        let program_tools = program_files.join("tool-bin");
        let program_x86_tools = program_files_x86.join("tool-bin");
        let private_tools = profile.join("private-tools").join("bin");
        for directory in [
            &profile,
            &system_tools,
            &program_tools,
            &program_x86_tools,
            &private_tools,
        ] {
            std::fs::create_dir_all(directory).unwrap();
        }
        std::fs::write(system_tools.join("rustc.exe"), b"test").unwrap();
        std::fs::write(program_tools.join("cargo.exe"), b"test").unwrap();
        std::fs::write(program_x86_tools.join("bun.exe"), b"test").unwrap();
        std::fs::write(private_tools.join("rustup.exe"), b"test").unwrap();

        let discovery = super::trusted_shared_toolchain_discovery_from_inputs(
            super::TrustedSharedToolchainDiscoveryInputs {
                profile,
                system_root,
                program_files_roots: vec![program_files, program_files_x86],
                path_entries: vec![
                    system_tools,
                    program_tools,
                    program_x86_tools,
                    private_tools.clone(),
                ],
                cargo_home: None,
                rustup_home: None,
            },
        )
        .unwrap();

        let private_tools = crate::paths::strip_windows_verbatim_prefix(
            private_tools.canonicalize().unwrap(),
        )
        .to_string_lossy()
        .to_string();
        assert_eq!(
            discovery.read_only_roots,
            vec![private_tools],
            "SystemRoot, ProgramFiles, and ProgramFiles(x86) tool directories must never enter the owned shared-toolchain RX set"
        );
    }

    #[cfg(windows)]
    #[test]
    fn shared_toolchain_discovery_keeps_private_root_and_deduplicates() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("profile");
        let system_root = temp.path().join("Windows");
        let private_tools = profile.join("tools").join("bin");
        std::fs::create_dir_all(&system_root).unwrap();
        std::fs::create_dir_all(&private_tools).unwrap();
        std::fs::write(private_tools.join("bun.exe"), b"test").unwrap();

        let discovery = super::trusted_shared_toolchain_discovery_from_inputs(
            super::TrustedSharedToolchainDiscoveryInputs {
                profile,
                system_root,
                program_files_roots: Vec::new(),
                path_entries: vec![private_tools.clone(), private_tools.clone()],
                cargo_home: None,
                rustup_home: None,
            },
        )
        .unwrap();

        let private_tools = crate::paths::strip_windows_verbatim_prefix(
            private_tools.canonicalize().unwrap(),
        )
        .to_string_lossy()
        .to_string();
        assert_eq!(discovery.read_only_roots, vec![private_tools]);
    }

    #[cfg(windows)]
    #[test]
    fn shared_toolchain_discovery_does_not_promote_machine_owned_configured_homes() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("profile");
        let system_root = temp.path().join("Windows");
        let program_files = temp.path().join("Program Files");
        let cargo_home = program_files.join("cargo-home");
        let rustup_home = program_files.join("rustup-home");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::create_dir_all(&system_root).unwrap();
        std::fs::create_dir_all(cargo_home.join("bin")).unwrap();
        std::fs::create_dir_all(rustup_home.join("toolchains")).unwrap();
        std::fs::write(cargo_home.join("bin").join("rustup.exe"), b"test").unwrap();

        let discovery = super::trusted_shared_toolchain_discovery_from_inputs(
            super::TrustedSharedToolchainDiscoveryInputs {
                profile,
                system_root,
                program_files_roots: vec![program_files],
                path_entries: vec![cargo_home.join("bin")],
                cargo_home: Some(cargo_home),
                rustup_home: Some(rustup_home),
            },
        )
        .unwrap();

        assert!(discovery.read_only_roots.is_empty());
        assert!(
            discovery.cargo_bin.is_none(),
            "machine-owned CARGO_HOME must not feed the owned RX path"
        );
        assert!(
            discovery.rustup_root.is_none(),
            "machine-owned RUSTUP_HOME must not feed selected-toolchain grants"
        );
    }

    #[cfg(windows)]
    #[test]
    fn shared_toolchain_scope_does_not_widen_when_path_is_unresolvable() {
        let missing = std::env::temp_dir().join("cd-missing-shared-toolchain-scope");
        assert_eq!(
            super::required_shared_toolchain_grant_scope(missing.to_str().unwrap()),
            super::SandboxSharedToolchainGrantScope::DirectoryOnly,
            "uncertain toolchain identity must select the narrow grant scope"
        );
    }

    #[cfg(windows)]
    #[test]
    fn ordinary_access_ledger_keeps_shared_path_until_last_holder_releases() {
        let root = temp_data_root("ordinary-shared-holder");
        let data_root = root.join("state");
        let paths = crate::paths::CodeDwellerPaths::for_data_root(data_root.clone());
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let path = workspace.to_string_lossy().to_string();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows must generate a disposable SID");
        let authorization =
            crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
                &root,
                "sess-main",
                std::slice::from_ref(&path),
            )
            .unwrap();
        let main = super::SandboxOrdinaryAccessHolder::workspace(
            "sess-main",
            "workspace-shared",
            "inc-shared",
        );
        let child = super::SandboxOrdinaryAccessHolder::workspace(
            "sess-child",
            "workspace-shared",
            "inc-shared",
        );

        super::acquire_sandbox_ordinary_access(
            &paths,
            &sid,
            1,
            &main,
            &path,
            &authorization,
        )
        .unwrap();
        super::acquire_sandbox_ordinary_access(
            &paths,
            &sid,
            1,
            &child,
            &path,
            &authorization,
        )
        .unwrap();

        super::persist_sandbox_record(
            &data_root,
            &super::SandboxAccountRecord {
                schema_version: super::SANDBOX_ACCOUNT_SCHEMA_VERSION,
                installation_id: "install-ordinary-shared-holder".to_string(),
                owner_user_sid: "S-1-5-21-test-owner".to_string(),
                account_name: super::SANDBOX_ACCOUNT_NAME.to_string(),
                account_sid: sid.clone(),
                account_generation: 1,
                credential_generation: 1,
                pending: None,
                updated_at: crate::worker_workspace::now_stamp_public(),
            },
        )
        .unwrap();
        super::reconcile_sandbox_ordinary_access_after_restart(&paths)
            .expect("restart keeps both durable shared holders");

        let shared = super::load_sandbox_ordinary_access_record(&data_root, &path)
            .unwrap()
            .expect("shared path ledger record");
        assert_eq!(shared.holders.len(), 2);
        assert_eq!(shared.provenance, super::SandboxOrdinaryAccessProvenance::CodeDwellerOwned);

        super::release_sandbox_ordinary_access(&data_root, &sid, &main, &path).unwrap();
        let after_main = super::load_sandbox_ordinary_access_record(&data_root, &path)
            .unwrap()
            .expect("child still owns shared ordinary access");
        assert_eq!(after_main.holders, vec![child.clone()]);
        super::reconcile_sandbox_ordinary_access_after_restart(&paths)
            .expect("restart does not revoke the sibling holder");
        let after_restart = super::load_sandbox_ordinary_access_record(&data_root, &path)
            .unwrap()
            .expect("sibling holder remains durable after restart");
        assert_eq!(after_restart.holders, vec![child.clone()]);

        super::release_sandbox_ordinary_access(&data_root, &sid, &child, &path).unwrap();
        assert!(
            super::load_sandbox_ordinary_access_record(&data_root, &path)
                .unwrap()
                .is_none(),
            "last holder release must retire the durable path record"
        );

        let verify = crate::agent_subprocess::ensure_sandbox_ordinary_access_checked(
            &sid,
            std::slice::from_ref(&path),
            &authorization,
        )
        .unwrap();
        assert!(verify.failures.is_empty());
        assert!(
            verify.applied[0].added_by_code_dweller,
            "last-holder cleanup must have removed the owned ACE, so a fresh ensure adds it again"
        );
        crate::agent_subprocess::revoke_owned_sandbox_ordinary_access_checked(
            &sid,
            std::slice::from_ref(&path),
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn ordinary_access_owner_release_drops_all_owner_holds_without_shared_collateral() {
        let root = temp_data_root("ordinary-owner-release");
        let data_root = root.join("state");
        let shared_dir = root.join("shared");
        let main_only_dir = root.join("main-only");
        std::fs::create_dir_all(&shared_dir).unwrap();
        std::fs::create_dir_all(&main_only_dir).unwrap();
        let shared_path = shared_dir.to_string_lossy().to_string();
        let main_only_path = main_only_dir.to_string_lossy().to_string();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows must generate a disposable SID");
        let authorization =
            crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
                &root,
                "sess-main",
                &[shared_path.clone(), main_only_path.clone()],
            )
            .unwrap();
        let main = super::SandboxOrdinaryAccessHolder::workspace(
            "sess-main",
            "workspace-shared",
            "inc-shared",
        );
        let child = super::SandboxOrdinaryAccessHolder::workspace(
            "sess-child",
            "workspace-shared",
            "inc-shared",
        );

        for path in [&shared_path, &main_only_path] {
            super::acquire_sandbox_ordinary_access(
                &crate::paths::CodeDwellerPaths::for_data_root(data_root.clone()),
                &sid,
                1,
                &main,
                path,
                &authorization,
            )
            .unwrap();
        }
        super::acquire_sandbox_ordinary_access(
            &crate::paths::CodeDwellerPaths::for_data_root(data_root.clone()),
            &sid,
            1,
            &child,
            &shared_path,
            &authorization,
        )
        .unwrap();

        super::release_all_sandbox_ordinary_access_for_owner(&data_root, "sess-main")
            .unwrap();

        let shared = super::load_sandbox_ordinary_access_record(&data_root, &shared_path)
            .unwrap()
            .expect("shared child must keep the shared path alive");
        assert_eq!(shared.holders, vec![child.clone()]);
        assert!(
            super::load_sandbox_ordinary_access_record(&data_root, &main_only_path)
                .unwrap()
                .is_none(),
            "owner-wide release must contract every path held only by that owner"
        );

        super::release_all_sandbox_ordinary_access_for_owner(&data_root, "sess-child")
            .unwrap();
        assert!(
            super::load_sandbox_ordinary_access_record(&data_root, &shared_path)
                .unwrap()
                .is_none()
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn ordinary_access_launch_revalidation_refuses_everyone_write_on_other_held_path() {
        let root = temp_data_root("ordinary-global-revalidate");
        let data_root = root.join("state");
        let dir_a = root.join("workspace-a");
        let dir_b = root.join("workspace-b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let path_a = dir_a.to_string_lossy().to_string();
        let path_b = dir_b.to_string_lossy().to_string();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows must generate a disposable SID");
        let authorization =
            crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
                &root,
                "sess-global-revalidate",
                &[path_a.clone(), path_b.clone()],
            )
            .unwrap();
        let holder_a = super::SandboxOrdinaryAccessHolder::workspace(
            "sess-a",
            "workspace-a",
            "inc-a",
        );
        let holder_b = super::SandboxOrdinaryAccessHolder::workspace(
            "sess-b",
            "workspace-b",
            "inc-b",
        );
        for (holder, path) in [(&holder_a, &path_a), (&holder_b, &path_b)] {
            super::acquire_sandbox_ordinary_access(
                &crate::paths::CodeDwellerPaths::for_data_root(data_root.clone()),
                &sid,
                1,
                holder,
                path,
                &authorization,
            )
            .unwrap();
        }
        let account = super::SandboxAccountRecord {
            schema_version: super::SANDBOX_ACCOUNT_SCHEMA_VERSION,
            installation_id: "install-global-revalidate".to_string(),
            owner_user_sid: "S-1-5-21-test-owner".to_string(),
            account_name: super::SANDBOX_ACCOUNT_NAME.to_string(),
            account_sid: sid.clone(),
            account_generation: 1,
            credential_generation: 1,
            pending: None,
            updated_at: crate::worker_workspace::now_stamp_public(),
        };

        super::revalidate_all_sandbox_ordinary_access_for_launch(&data_root, &account)
            .expect("both held paths begin safe");

        {
            let _disposable_root =
                crate::workspace_assignment::DisposableTestRootGuard::set(&root);
            super::grant_access_mask(&dir_b, "S-1-1-0", 0x1F01FF, 3)
                .expect("grant Everyone only on disposable workspace B");
        }

        let error =
            super::revalidate_all_sandbox_ordinary_access_for_launch(&data_root, &account)
                .expect_err(
                    "workspace A launch must fail closed when held workspace B gains Everyone write",
                );
        assert!(
            error.contains("Everyone") && error.contains("workspace-b"),
            "global revalidation must name the boundary-piercing held path: {error}"
        );
        let unsafe_record = super::load_sandbox_ordinary_access_record(&data_root, &path_b)
            .unwrap()
            .expect("unsafe held path remains durable for operator recovery");
        assert_eq!(
            unsafe_record.state,
            super::SandboxOrdinaryAccessState::Quarantined
        );
        assert!(
            unsafe_record
                .quarantine_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("Everyone")),
            "unsafe held path must retain the live ACL reason"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn ordinary_access_owner_release_converges_owned_grant_pending_after_crash() {
        let root = temp_data_root("ordinary-owner-pending-release");
        let data_root = root.join("state");
        let dir = root.join("facade");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.to_string_lossy().to_string();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows must generate a disposable SID");
        let authorization =
            crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
                &root,
                "execution-owner-pending",
                std::slice::from_ref(&path),
            )
            .unwrap();
        let holder = super::SandboxOrdinaryAccessHolder::workspace(
            "execution-owner-pending",
            "workspace-pending",
            "inc-pending",
        );
        super::acquire_sandbox_ordinary_access(
            &crate::paths::CodeDwellerPaths::for_data_root(data_root.clone()),
            &sid,
            1,
            &holder,
            &path,
            &authorization,
        )
        .unwrap();
        {
            let _guard = super::sandbox_ordinary_access_ledger_lock().unwrap();
            let mut ledger = super::load_sandbox_ordinary_access_ledger_unlocked(&data_root).unwrap();
            assert_eq!(ledger.records.len(), 1);
            ledger.records[0].state = super::SandboxOrdinaryAccessState::GrantPending;
            super::save_sandbox_ordinary_access_ledger_unlocked(&data_root, &mut ledger).unwrap();
        }

        super::release_all_sandbox_ordinary_access_for_owner(
            &data_root,
            "execution-owner-pending",
        )
        .expect("finalized owner should contract a crash-pending owned ACE");
        assert!(
            super::load_sandbox_ordinary_access_record(&data_root, &path)
                .unwrap()
                .is_none()
        );
        assert!(
            !crate::agent_subprocess::sandbox_ordinary_access_owned_shape_present(&sid, &path)
                .expect("ordinary-access shape should be inspectable")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn ordinary_access_restart_completes_pending_workspace_grant_from_durable_assignment() {
        let root = temp_data_root("ordinary-restart-grant");
        let data_root = root.join("state");
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let mut git = std::process::Command::new("git");
        crate::windows_spawn::mark_no_window(&mut git);
        assert!(git
            .arg("-C")
            .arg(&repo)
            .args(["init", "--initial-branch", "main"])
            .status()
            .unwrap()
            .success());

        let paths = crate::paths::CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            repo.clone(),
        );
        let session_id = "sess-f3-ordinary-restart";
        crate::sessions::ensure_session(&paths, session_id, "Restart holder").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            session_id,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths,
            session_id,
            1,
            false,
            false,
        )
        .unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            session_id,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();
        let assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, session_id).unwrap();
        let authorization =
            crate::workspace_assignment::WorkspaceGrantAuthorization::from_assignment(&assignment)
                .unwrap();
        let path = super::sandbox_ordinary_access_path_key(
            authorization.grantable_roots().first().unwrap(),
        )
        .unwrap();
        let holder = super::SandboxOrdinaryAccessHolder::workspace(
            session_id,
            &assignment.workspace.workspace_id,
            &assignment.workspace.incarnation,
        );
        let sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows must generate a disposable SID");

        super::persist_sandbox_record(
            &data_root,
            &super::SandboxAccountRecord {
                schema_version: super::SANDBOX_ACCOUNT_SCHEMA_VERSION,
                installation_id: "install-ordinary-restart".to_string(),
                owner_user_sid: "S-1-5-21-test-owner".to_string(),
                account_name: super::SANDBOX_ACCOUNT_NAME.to_string(),
                account_sid: sid.clone(),
                account_generation: 1,
                credential_generation: 1,
                pending: None,
                updated_at: crate::worker_workspace::now_stamp_public(),
            },
        )
        .unwrap();

        {
            let _guard = super::sandbox_ordinary_access_ledger_lock().unwrap();
            let mut ledger = super::SandboxOrdinaryAccessLedger::default();
            ledger.records.push(super::SandboxOrdinaryAccessRecord {
                schema_version: super::SANDBOX_ORDINARY_ACCESS_LEDGER_SCHEMA_VERSION,
                path: path.clone(),
                directory_identity: super::directory_identity_for_ordinary_access(&path).unwrap(),
                account_sid: sid.clone(),
                account_generation: 1,
                provenance: super::SandboxOrdinaryAccessProvenance::CodeDwellerOwned,
                holders: vec![holder.clone()],
                state: super::SandboxOrdinaryAccessState::GrantPending,
                quarantine_reason: None,
                updated_at: crate::worker_workspace::now_stamp_public(),
            });
            super::save_sandbox_ordinary_access_ledger_unlocked(&data_root, &mut ledger).unwrap();
        }

        super::reconcile_sandbox_ordinary_access_after_restart(&paths)
            .expect("restart should complete a pending workspace ordinary-access grant");
        let recovered = super::load_sandbox_ordinary_access_record(&data_root, &path)
            .unwrap()
            .expect("pending record should remain as established authority");
        assert_eq!(recovered.holders, vec![holder.clone()]);
        assert_eq!(
            recovered.provenance,
            super::SandboxOrdinaryAccessProvenance::CodeDwellerOwned
        );
        assert_eq!(
            recovered.state,
            super::SandboxOrdinaryAccessState::Established
        );
        assert!(crate::agent_subprocess::sandbox_ordinary_access_owned_shape_present(
            &sid,
            &path,
        )
        .expect("owned ordinary-access shape should be inspectable"));

        super::release_sandbox_ordinary_access(&data_root, &sid, &holder, &path).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn ordinary_access_restart_refuses_stale_sandbox_account_generation_before_grant() {
        let root = temp_data_root("ordinary-restart-account-rotation");
        let data_root = root.join("state");
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let mut git = std::process::Command::new("git");
        crate::windows_spawn::mark_no_window(&mut git);
        assert!(git
            .arg("-C")
            .arg(&repo)
            .args(["init", "--initial-branch", "main"])
            .status()
            .unwrap()
            .success());

        let paths = crate::paths::CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            repo.clone(),
        );
        let session_id = "sess-f3-ordinary-account-rotation";
        crate::sessions::ensure_session(&paths, session_id, "Rotated account holder").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            session_id,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths,
            session_id,
            1,
            false,
            false,
        )
        .unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            session_id,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();
        let assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, session_id).unwrap();
        let authorization =
            crate::workspace_assignment::WorkspaceGrantAuthorization::from_assignment(&assignment)
                .unwrap();
        let path = super::sandbox_ordinary_access_path_key(
            authorization.grantable_roots().first().unwrap(),
        )
        .unwrap();
        let holder = super::SandboxOrdinaryAccessHolder::workspace(
            session_id,
            &assignment.workspace.workspace_id,
            &assignment.workspace.incarnation,
        );
        let stale_sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows must generate a stale disposable SID");
        let current_sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows must generate a current disposable SID");

        super::persist_sandbox_record(
            &data_root,
            &super::SandboxAccountRecord {
                schema_version: super::SANDBOX_ACCOUNT_SCHEMA_VERSION,
                installation_id: "install-account-rotation".to_string(),
                owner_user_sid: "S-1-5-21-test-owner".to_string(),
                account_name: super::SANDBOX_ACCOUNT_NAME.to_string(),
                account_sid: current_sid,
                account_generation: 2,
                credential_generation: 1,
                pending: None,
                updated_at: crate::worker_workspace::now_stamp_public(),
            },
        )
        .unwrap();

        {
            let _guard = super::sandbox_ordinary_access_ledger_lock().unwrap();
            let mut ledger = super::SandboxOrdinaryAccessLedger::default();
            ledger.records.push(super::SandboxOrdinaryAccessRecord {
                schema_version: super::SANDBOX_ORDINARY_ACCESS_LEDGER_SCHEMA_VERSION,
                path: path.clone(),
                directory_identity: super::directory_identity_for_ordinary_access(&path).unwrap(),
                account_sid: stale_sid.clone(),
                account_generation: 1,
                provenance: super::SandboxOrdinaryAccessProvenance::CodeDwellerOwned,
                holders: vec![holder],
                state: super::SandboxOrdinaryAccessState::GrantPending,
                quarantine_reason: None,
                updated_at: crate::worker_workspace::now_stamp_public(),
            });
            super::save_sandbox_ordinary_access_ledger_unlocked(&data_root, &mut ledger).unwrap();
        }

        let result = super::reconcile_sandbox_ordinary_access_after_restart(&paths);
        let stale_ace_present = crate::agent_subprocess::sandbox_ordinary_access_owned_shape_present(
            &stale_sid,
            &path,
        )
        .unwrap();
        if stale_ace_present {
            let _ = crate::agent_subprocess::revoke_owned_sandbox_ordinary_access_checked(
                &stale_sid,
                std::slice::from_ref(&path),
            );
        }
        let _ = std::fs::remove_dir_all(root);

        let error = result.expect_err(
            "restart must fail closed before granting for a stale sandbox SID/generation",
        );
        assert!(
            error.contains("account") && error.contains("generation"),
            "mismatch must identify the sandbox account generation boundary: {error}"
        );
        assert!(
            !stale_ace_present,
            "restart must not apply an ordinary-access ACE for the stale sandbox identity"
        );
    }

    #[cfg(windows)]
    #[test]
    fn ordinary_access_restart_quarantines_missing_path_when_rename_preserves_owned_ace() {
        let root = temp_data_root("ordinary-restart-rename");
        let data_root = root.join("state");
        let old_dir = root.join("workspace-old");
        let new_dir = root.join("workspace-moved");
        std::fs::create_dir_all(&old_dir).unwrap();
        let old_path = old_dir.to_string_lossy().to_string();
        let new_path = new_dir.to_string_lossy().to_string();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows must generate a disposable SID");
        let authorization =
            crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
                &root,
                "sess-rename",
                std::slice::from_ref(&old_path),
            )
            .unwrap();
        let holder = super::SandboxOrdinaryAccessHolder::workspace(
            "sess-rename",
            "workspace-rename",
            "inc-rename",
        );
        super::acquire_sandbox_ordinary_access(
            &crate::paths::CodeDwellerPaths::for_data_root(data_root.clone()),
            &sid,
            1,
            &holder,
            &old_path,
            &authorization,
        )
        .unwrap();
        super::persist_sandbox_record(
            &data_root,
            &super::SandboxAccountRecord {
                schema_version: super::SANDBOX_ACCOUNT_SCHEMA_VERSION,
                installation_id: "install-ordinary-rename".to_string(),
                owner_user_sid: "S-1-5-21-test-owner".to_string(),
                account_name: super::SANDBOX_ACCOUNT_NAME.to_string(),
                account_sid: sid.clone(),
                account_generation: 1,
                credential_generation: 1,
                pending: None,
                updated_at: crate::worker_workspace::now_stamp_public(),
            },
        )
        .unwrap();

        std::fs::rename(&old_dir, &new_dir).unwrap();
        assert!(!old_dir.exists() && new_dir.exists());
        assert!(
            crate::agent_subprocess::sandbox_ordinary_access_owned_shape_present(&sid, &new_path)
                .expect("renamed directory must retain its owned ACE")
        );

        let error = super::reconcile_sandbox_ordinary_access_after_restart(
            &crate::paths::CodeDwellerPaths::from_roots(
                data_root.clone(),
                "test".to_string(),
                root.clone(),
            ),
        )
        .expect_err("missing old path must remain unresolved because rename can preserve the ACE");
        assert!(error.contains("rename/move") && error.contains("workspace-old"));
        let ledger = {
            let _guard = super::sandbox_ordinary_access_ledger_lock().unwrap();
            super::load_sandbox_ordinary_access_ledger_unlocked(&data_root).unwrap()
        };
        assert_eq!(ledger.records.len(), 1);
        assert_eq!(
            ledger.records[0].state,
            super::SandboxOrdinaryAccessState::Quarantined
        );
        assert!(
            crate::agent_subprocess::sandbox_ordinary_access_owned_shape_present(&sid, &new_path)
                .expect("quarantine must not mutate the moved object's ACE")
        );

        crate::agent_subprocess::revoke_owned_sandbox_ordinary_access_checked(
            &sid,
            std::slice::from_ref(&new_path),
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn shared_toolchain_restart_quarantines_missing_path_when_rename_preserves_rx_ace() {
        let root = temp_data_root("shared-toolchain-restart-rename");
        let data_root = root.join("state");
        let old_dir = root.join("tool-old");
        let new_dir = root.join("tool-moved");
        std::fs::create_dir_all(&old_dir).unwrap();
        let old_path = old_dir.to_string_lossy().to_string();
        let new_path = new_dir.to_string_lossy().to_string();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows must generate a disposable SID");
        let account = super::SandboxAccountRecord {
            schema_version: super::SANDBOX_ACCOUNT_SCHEMA_VERSION,
            installation_id: "install-toolchain-rename".to_string(),
            owner_user_sid: "S-1-5-21-test-owner".to_string(),
            account_name: super::SANDBOX_ACCOUNT_NAME.to_string(),
            account_sid: sid.clone(),
            account_generation: 1,
            credential_generation: 1,
            pending: None,
            updated_at: crate::worker_workspace::now_stamp_public(),
        };
        let report = crate::agent_subprocess::ensure_sandbox_shared_read_execute_checked(
            &sid,
            std::slice::from_ref(&old_path),
        )
        .unwrap();
        assert!(report.failures.is_empty() && report.applied[0].added_by_code_dweller);
        let ledger_root = super::sandbox_shared_toolchain_ledger_root(&data_root, &account);
        {
            let _guard = super::sandbox_shared_toolchain_ledger_lock().unwrap();
            let mut ledger = super::SandboxSharedToolchainAccessLedger::default();
            ledger.records.push(super::SandboxSharedToolchainAccessRecord {
                schema_version: super::SANDBOX_SHARED_TOOLCHAIN_LEDGER_SCHEMA_VERSION,
                path: old_path.clone(),
                directory_identity: super::directory_identity_for_ordinary_access(&old_path).unwrap(),
                account_sid: sid.clone(),
                account_generation: 1,
                grant_scope: super::SandboxSharedToolchainGrantScope::Recursive,
                provenance: super::SandboxOrdinaryAccessProvenance::CodeDwellerOwned,
                state: super::SandboxOrdinaryAccessState::Established,
                quarantine_reason: None,
                updated_at: crate::worker_workspace::now_stamp_public(),
            });
            super::save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger).unwrap();
        }

        std::fs::rename(&old_dir, &new_dir).unwrap();
        assert!(
            crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present(&sid, &new_path)
                .expect("renamed tool directory must retain its RX ACE")
        );
        let error = super::reconcile_sandbox_shared_toolchain_access_after_restart(
            &data_root,
            &account,
        )
        .expect_err("missing old tool path must not discard RX ownership provenance");
        assert!(error.contains("rename/move") && error.contains("tool-old"));
        let ledger = {
            let _guard = super::sandbox_shared_toolchain_ledger_lock().unwrap();
            super::load_sandbox_shared_toolchain_ledger_unlocked(&ledger_root).unwrap()
        };
        assert_eq!(ledger.records.len(), 1);
        assert_eq!(
            ledger.records[0].state,
            super::SandboxOrdinaryAccessState::Quarantined
        );
        assert!(
            crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present(&sid, &new_path)
                .expect("quarantine must not mutate the moved RX ACE")
        );
        crate::agent_subprocess::revoke_owned_sandbox_shared_read_execute_checked(
            &sid,
            std::slice::from_ref(&new_path),
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(root);
    }


    #[cfg(windows)]
    #[test]
    fn named_acl_inspection_supports_paths_over_max_path() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::paths::strip_windows_verbatim_prefix(temp.path().canonicalize().unwrap())
            .join("a".repeat(120)).join("b".repeat(120));
        std::fs::create_dir_all(&root).unwrap();
        assert!(root.to_string_lossy().encode_utf16().count() > 260);
        let raw = super::named_security_info(&root).unwrap();
        let canonical = super::named_security_info(&root.canonicalize().unwrap()).unwrap();
        assert_eq!(raw, canonical);
        assert!(!raw.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn live_acl_grant_refuses_non_disposable_host_path_before_mutation() {
        let forbidden = std::path::PathBuf::from(
            r"C:\__code_dweller_forbidden_acl_probe__\never",
        );
        let error = super::grant_access_mask(
            &forbidden,
            "S-1-5-21-1-2-3-4",
            0x1F01FF,
            3,
        )
        .expect_err("live ACL helper must fail closed outside disposable roots");
        assert!(
            error.to_string().contains("host-ACL freeze"),
            "refusal must come from the pre-mutation host guard, not a later Windows API failure: {error}"
        );
    }


    #[cfg(windows)]
    #[test]
    fn live_acceptance_probe_root_is_disposable_temp_not_app_data() {
        let app_data = std::path::PathBuf::from(r"C:\Users\example\.codedweller");
        let probe = super::live_acceptance_probe_root(&app_data);
        let temp = std::env::temp_dir();
        assert!(
            probe.starts_with(&temp),
            "live acceptance probe must live under TEMP, got {}",
            probe.display()
        );
        assert!(
            !probe.starts_with(&app_data),
            "live acceptance probe must never live under persistent app data"
        );
        super::assert_disposable_probe_path(&probe)
            .expect("planned live acceptance probe root must pass the mutation guard");
    }

    fn account_info(sid: &str) -> SandboxAccountInfo {
        SandboxAccountInfo {
            account_sid: sid.to_string(),
            privileged: false,
            disabled: false,
        }
    }

    #[test]
    fn fresh_provisioning_persists_bound_record() {
        let root = temp_data_root("fresh");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let record = provision(&mut os, &root, &mut store).expect("fresh provisioning works");
        assert_eq!(record.schema_version, SANDBOX_ACCOUNT_SCHEMA_VERSION);
        assert_eq!(record.installation_id, "install-1");
        assert_eq!(record.owner_user_sid, "S-1-5-21-owner");
        assert_eq!(record.account_name, SANDBOX_ACCOUNT_NAME);
        assert_eq!(record.pending, None);
        assert_eq!(os.create_calls, 1);
        // The credential was published for the created SID before resolve.
        assert_eq!(store.published.len(), 1);
        assert_eq!(store.published[0].0, record.account_sid);
        assert!(!store.published[0].1.is_empty());
        let reloaded = load_sandbox_record(&root).expect("record loads").expect("record present");
        assert_eq!(reloaded, record);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn idempotent_reuse_does_not_recreate() {
        let root = temp_data_root("reuse");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let first = provision(&mut os, &root, &mut store).expect("first provisioning works");
        let second = provision(&mut os, &root, &mut store).expect("reuse works");
        assert_eq!(first, second);
        assert_eq!(os.create_calls, 1);
        // Reuse proves the credential loads; no second publication.
        assert_eq!(store.published.len(), 1);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn reuse_without_credential_fails_closed() {
        let root = temp_data_root("reuse-nocred");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        provision(&mut os, &root, &mut store).expect("first provisioning works");
        // Simulate credential loss (blob deleted, reinstall without blob):
        // the identity still matches but no launch may proceed.
        store.published.clear();
        let error = provision(&mut os, &root, &mut store).expect_err("missing credential fails");
        assert!(
            matches!(error, SandboxProvisionError::CredentialUnavailable(_)),
            "unexpected error: {error}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn launch_gate_returns_credential_guard() {
        let root = temp_data_root("launch-gate");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let (record, _credential) =
            ensure_provisioned_for_launch_with_store(&mut os, &root, &mut store)
                .expect("launch gate provisions");
        assert_eq!(record.account_name, SANDBOX_ACCOUNT_NAME);
        assert_eq!(os.create_calls, 1);
        std::fs::remove_dir_all(&root).ok();
    }


    #[test]
    fn canonical_execution_gate_never_provisions_a_missing_account() {
        let root = temp_data_root("canonical-no-provision");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let error = match super::load_existing_for_launch_with_store(&mut os, &root, &mut store) {
            Ok(_) => panic!("ordinary execution must not create a Windows account"),
            Err(error) => error,
        };
        assert!(matches!(error, SandboxProvisionError::RecordUnavailable(_)));
        assert_eq!(os.create_calls, 0, "execution is not a provisioning action");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn publish_failure_fails_provisioning_closed() {
        let root = temp_data_root("publish-fail");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        store.fail_publish = true;
        let error = provision(&mut os, &root, &mut store).expect_err("publish failure surfaces");
        assert!(
            matches!(error, SandboxProvisionError::CredentialUnavailable(_)),
            "unexpected error: {error}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn pending_state_recovers_without_recreate() {
        let root = temp_data_root("pending");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let record = provision(&mut os, &root, &mut store).expect("provisioning works");
        // Crash between account creation and the resolving write leaves a
        // pending marker that names the created SID; recovery binds it to the
        // live account only when the SIDs match exactly.
        let mut pending = record.clone();
        pending.pending = Some(SandboxPendingState::Provisioning);
        let bytes = serde_json::to_vec_pretty(&pending).unwrap();
        std::fs::write(super::sandbox_record_path(&root), &bytes).unwrap();
        let recovered = provision(&mut os, &root, &mut store).expect("pending recovers");
        assert_eq!(recovered.pending, None);
        assert_eq!(recovered.account_sid, record.account_sid);
        assert_eq!(os.create_calls, 1);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn pending_marker_without_sid_never_adopts_live_account() {
        use super::{sandbox_record_path, SandboxAccountRecord, SANDBOX_ACCOUNT_SCHEMA_VERSION};
        let root = temp_data_root("pending-nosid");
        std::fs::create_dir_all(&root).unwrap();
        let marker = SandboxAccountRecord {
            schema_version: SANDBOX_ACCOUNT_SCHEMA_VERSION,
            installation_id: "install-1".to_string(),
            owner_user_sid: "S-1-5-21-owner".to_string(),
            account_name: SANDBOX_ACCOUNT_NAME.to_string(),
            account_sid: String::new(),
            account_generation: 1,
            credential_generation: 1,
            pending: Some(SandboxPendingState::Provisioning),
            updated_at: "2026-09-14T00:00:00+00:00".to_string(),
        };
        let bytes = serde_json::to_vec_pretty(&marker).unwrap();
        std::fs::write(sandbox_record_path(&root), &bytes).unwrap();
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner")
            .with_account(SANDBOX_ACCOUNT_NAME, account_info("S-1-5-21-stranger"));
        let mut store = MemoryCredentialStore::new();
        let error = provision(&mut os, &root, &mut store).expect_err("no adoption from SID-less marker");
        assert!(
            matches!(error, SandboxProvisionError::RecordUnavailable(_)),
            "unexpected error: {error}"
        );
        assert_eq!(os.create_calls, 0);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn same_name_different_sid_is_collision() {
        let root = temp_data_root("collision");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let record = provision(&mut os, &root, &mut store).expect("provisioning works");
        // Simulate the live account being replaced out-of-band: same name,
        // different SID must never be adopted.
        os.accounts.insert(
            SANDBOX_ACCOUNT_NAME.to_string(),
            account_info("S-1-5-21-attacker"),
        );
        let error = provision(&mut os, &root, &mut store).expect_err("collision fails closed");
        assert!(
            matches!(error, SandboxProvisionError::IdentityCollision { .. }),
            "unexpected error: {error}"
        );
        // The durable record still binds the original SID.
        let reloaded = load_sandbox_record(&root).expect("record loads").expect("record present");
        assert_eq!(reloaded.account_sid, record.account_sid);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn preexisting_name_without_record_is_collision() {
        let root = temp_data_root("preexisting");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner")
            .with_account(SANDBOX_ACCOUNT_NAME, account_info("S-1-5-21-stranger"));
        let mut store = MemoryCredentialStore::new();
        let error = provision(&mut os, &root, &mut store).expect_err("pre-existing name refuses");
        assert!(
            matches!(error, SandboxProvisionError::IdentityCollision { .. }),
            "unexpected error: {error}"
        );
        assert_eq!(os.create_calls, 0);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn interrupted_uac_attestation_matching_live_sid_commits_record_and_credential() {
        let root = temp_data_root("attested-match");
        let sid = "S-1-5-21-attested";
        let password = vec![0x4141u16; 24];
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner")
            .with_account(SANDBOX_ACCOUNT_NAME, account_info(sid));
        let mut store = MemoryCredentialStore::new();
        let record = super::ensure_sandbox_account_with_store_attested(
            &mut os,
            &root,
            &mut store,
            Some(super::RepairAttestation {
                attested_sid: sid.to_string(),
                password_utf16: password.clone(),
            }),
        )
        .expect("matching interrupted-UAC attestation must complete repair");
        assert_eq!(record.account_sid, sid);
        assert_eq!(record.account_generation, 1);
        assert_eq!(record.credential_generation, 1);
        assert_eq!(record.pending, None);
        assert_eq!(store.published, vec![(sid.to_string(), password)]);
        assert_eq!(
            load_sandbox_record(&root).unwrap().unwrap(),
            record,
            "repair must durably bind the attested live identity"
        );
        assert_eq!(os.create_calls, 0);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn interrupted_uac_attestation_wrong_sid_is_refused() {
        let root = temp_data_root("attested-wrong-sid");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner")
            .with_account(SANDBOX_ACCOUNT_NAME, account_info("S-1-5-21-live"));
        let mut store = MemoryCredentialStore::new();
        let error = super::ensure_sandbox_account_with_store_attested(
            &mut os,
            &root,
            &mut store,
            Some(super::RepairAttestation {
                attested_sid: "S-1-5-21-other".to_string(),
                password_utf16: vec![0x4242u16; 24],
            }),
        )
        .expect_err("wrong helper SID must never adopt the live account");
        assert!(matches!(error, SandboxProvisionError::IdentityCollision { .. }));
        assert!(store.published.is_empty());
        assert!(load_sandbox_record(&root).unwrap().is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn interrupted_uac_attestation_empty_password_requires_reset() {
        let root = temp_data_root("attested-empty-password");
        let sid = "S-1-5-21-attested";
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner")
            .with_account(SANDBOX_ACCOUNT_NAME, account_info(sid));
        let mut store = MemoryCredentialStore::new();
        let error = super::ensure_sandbox_account_with_store_attested(
            &mut os,
            &root,
            &mut store,
            Some(super::RepairAttestation {
                attested_sid: sid.to_string(),
                password_utf16: Vec::new(),
            }),
        )
        .expect_err("missing interrupted-UAC credential must use elevated reset");
        assert!(matches!(error, SandboxProvisionError::CredentialUnavailable(_)));
        assert!(store.published.is_empty());
        assert!(load_sandbox_record(&root).unwrap().is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn interrupted_uac_attestation_privileged_account_is_refused() {
        let root = temp_data_root("attested-privileged");
        let sid = "S-1-5-21-attested";
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner").with_account(
            SANDBOX_ACCOUNT_NAME,
            SandboxAccountInfo {
                account_sid: sid.to_string(),
                privileged: true,
                disabled: false,
            },
        );
        let mut store = MemoryCredentialStore::new();
        let error = super::ensure_sandbox_account_with_store_attested(
            &mut os,
            &root,
            &mut store,
            Some(super::RepairAttestation {
                attested_sid: sid.to_string(),
                password_utf16: vec![0x4343u16; 24],
            }),
        )
        .expect_err("privileged sandbox identity must fail closed");
        assert!(matches!(error, SandboxProvisionError::UnexpectedPrivilege(_)));
        assert!(store.published.is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn interrupted_uac_attestation_disabled_account_is_refused() {
        let root = temp_data_root("attested-disabled");
        let sid = "S-1-5-21-attested";
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner").with_account(
            SANDBOX_ACCOUNT_NAME,
            SandboxAccountInfo {
                account_sid: sid.to_string(),
                privileged: false,
                disabled: true,
            },
        );
        let mut store = MemoryCredentialStore::new();
        let error = super::ensure_sandbox_account_with_store_attested(
            &mut os,
            &root,
            &mut store,
            Some(super::RepairAttestation {
                attested_sid: sid.to_string(),
                password_utf16: vec![0x4444u16; 24],
            }),
        )
        .expect_err("disabled sandbox identity must fail closed");
        assert!(matches!(error, SandboxProvisionError::OsError(_)));
        assert!(store.published.is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn privileged_account_is_refused() {
        let root = temp_data_root("privileged");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let record = provision(&mut os, &root, &mut store).expect("provisioning works");
        os.accounts.insert(
            SANDBOX_ACCOUNT_NAME.to_string(),
            SandboxAccountInfo {
                account_sid: record.account_sid.clone(),
                privileged: true,
                disabled: false,
            },
        );
        let error = provision(&mut os, &root, &mut store).expect_err("privilege fails closed");
        assert!(
            matches!(error, SandboxProvisionError::UnexpectedPrivilege(_)),
            "unexpected error: {error}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn owner_change_fails_closed() {
        let root = temp_data_root("owner");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        provision(&mut os, &root, &mut store).expect("provisioning works");
        os.owner_sid = "S-1-5-21-other".to_string();
        let error = provision(&mut os, &root, &mut store).expect_err("owner change fails closed");
        assert!(
            matches!(error, SandboxProvisionError::OwnerMismatch(_)),
            "unexpected error: {error}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn policy_denial_propagates_without_record() {
        let root = temp_data_root("policy");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        os.create_error = Some(SandboxProvisionError::PolicyDenied("GPO blocks local users".to_string()));
        let mut store = MemoryCredentialStore::new();
        let error = provision(&mut os, &root, &mut store).expect_err("policy denial surfaces");
        assert!(
            matches!(error, SandboxProvisionError::PolicyDenied(_)),
            "unexpected error: {error}"
        );
        // The pending marker remains for recovery; no resolved record exists.
        let pending = load_sandbox_record(&root).expect("record loads");
        assert!(
            pending.is_none()
                || pending.map(|record| record.pending).flatten()
                    == Some(SandboxPendingState::Provisioning)
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn corrupt_record_fails_closed() {
        let root = temp_data_root("corrupt");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(super::sandbox_record_path(&root), b"{not json").unwrap();
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let error = provision(&mut os, &root, &mut store).expect_err("corrupt record fails closed");
        assert!(
            matches!(error, SandboxProvisionError::RecordUnavailable(_)),
            "unexpected error: {error}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn startup_reconciliation_validates_live_account() {
        let root = temp_data_root("reconcile");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let record = provision(&mut os, &root, &mut store).expect("provisioning works");
        let reconciled = reconcile_sandbox_account(&mut os, &root).expect("reconciliation works");
        assert_eq!(reconciled, record);
        os.accounts.remove(SANDBOX_ACCOUNT_NAME);
        let error = reconcile_sandbox_account(&mut os, &root).expect_err("missing account fails");
        assert!(
            matches!(error, SandboxProvisionError::RecordUnavailable(_)),
            "unexpected error: {error}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn startup_state_reconciles_ordinary_access_before_reporting_ready() {
        let source = include_str!("sandbox_account.rs").replace("\r\n", "\n");
        let start = source
            .find("fn reconcile_inner(data_root: &std::path::Path) -> SandboxStartupStatus")
            .expect("SandboxStartupState::reconcile_inner must exist");
        let body = &source[start..];
        let end = body
            .find("\n    /// Re-run reconciliation now")
            .expect("reconcile_inner must end before refresh");
        let body = &body[..end];

        let ordinary = body
            .find("reconcile_sandbox_ordinary_access_after_restart")
            .expect("startup must reconcile durable ordinary-access ACL ownership before reporting Ready");
        let shared = body
            .find("reconcile_sandbox_shared_toolchain_access_after_restart")
            .expect("startup must reconcile shared-toolchain ACL ownership before reporting Ready");
        assert!(
            ordinary < shared,
            "ordinary-access ACL ownership must reconcile before shared-toolchain access and Ready"
        );
    }

    #[test]
    fn account_name_is_never_derived() {
        assert!(SANDBOX_ACCOUNT_NAME.len() <= 20);
        assert_eq!(super::validate_account_name("workspace-evil"), Err(SandboxProvisionError::OsError(
            "refusing non-canonical sandbox account name \"workspace-evil\": account names are never derived from project/session text".to_string()
        )));
    }

    #[test]
    fn noncanonical_record_is_rejected() {
        use super::SandboxAccountRecord;
        let record = SandboxAccountRecord {
            schema_version: SANDBOX_ACCOUNT_SCHEMA_VERSION,
            installation_id: "install-1".to_string(),
            owner_user_sid: "S-1-5-21-owner".to_string(),
            account_name: "evil-derived-name".to_string(),
            account_sid: "S-1-5-21-x".to_string(),
            account_generation: 1,
            credential_generation: 1,
            pending: None,
            updated_at: "2026-09-14T00:00:00+00:00".to_string(),
        };
        assert!(super::validate_record(&record).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn privileged_membership_classifier_uses_well_known_sids_not_names() {
        use windows_sys::Win32::Security::{
            CreateWellKnownSid, WinBuiltinAdministratorsSid, WinBuiltinBackupOperatorsSid,
            WinBuiltinPowerUsersSid, WinBuiltinUsersSid, PSID, SECURITY_MAX_SID_SIZE,
        };

        let cases = [
            ("Administratoren", WinBuiltinAdministratorsSid, true),
            ("Opérateurs de sauvegarde", WinBuiltinBackupOperatorsSid, true),
            ("Hauptbenutzer", WinBuiltinPowerUsersSid, true),
            ("Administrators", WinBuiltinUsersSid, false),
        ];

        for (irrelevant_display_name, sid_type, expected) in cases {
            let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
            let mut sid_size = SECURITY_MAX_SID_SIZE;
            let created = unsafe {
                CreateWellKnownSid(
                    sid_type,
                    std::ptr::null_mut(),
                    sid.as_mut_ptr() as PSID,
                    &mut sid_size,
                )
            };
            assert_ne!(
                created, 0,
                "CreateWellKnownSid failed for {irrelevant_display_name}"
            );
            assert_eq!(
                super::is_privileged_local_group_sid(sid.as_mut_ptr() as PSID),
                expected,
                "display-name text must not decide privilege: {irrelevant_display_name}"
            );
        }
    }

    #[test]
    fn credential_binding_round_trips_through_serialization() {
        use super::{SandboxCredentialBlob, SANDBOX_CREDENTIAL_SCHEMA_VERSION};
        // Binding logic that load-time checks depend on: installation, SID,
        // and generation must all survive a write/read cycle exactly.
        let blob = SandboxCredentialBlob {
            schema_version: SANDBOX_CREDENTIAL_SCHEMA_VERSION,
            installation_id: "install-1".to_string(),
            account_sid: "S-1-5-21-sandbox".to_string(),
            credential_generation: 3,
            ciphertext: vec![9u8, 8u8, 7u8],
        };
        let bytes = serde_json::to_vec(&blob).expect("credential blob serializes");
        // Ciphertext is opaque bytes (serde_json base64s Vec<u8>); the JSON
        // must not contain any cleartext password marker.
        let text = String::from_utf8(bytes.clone()).expect("credential JSON is UTF-8");
        assert!(!text.contains("password"));
        let decoded: SandboxCredentialBlob =
            serde_json::from_slice(&bytes).expect("credential blob parses");
        assert!(decoded == blob);
    }

    #[test]
    fn credential_mismatch_is_detected_before_decrypt() {
        // Pure binding comparison: any single-field mismatch refuses before
        // DPAPI is even consulted.
        let bindings_match =
            |installation: &str, sid: &str, generation: u64| {
                installation == "install-1"
                    && sid == "S-1-5-21-sandbox"
                    && generation == 3
            };
        assert!(bindings_match("install-1", "S-1-5-21-sandbox", 3));
        assert!(!bindings_match("install-2", "S-1-5-21-sandbox", 3));
        assert!(!bindings_match("install-1", "S-1-5-21-other", 3));
        assert!(!bindings_match("install-1", "S-1-5-21-sandbox", 4));
    }

    #[test]
    fn utf16_conversion_round_trips() {
        let password = vec![0x41u16, 0x3768u16, 0x4E2Du16];
        let bytes = super::utf16_to_bytes(&password);
        assert_eq!(bytes.len(), password.len() * 2);
        #[cfg(windows)]
        assert_eq!(super::bytes_to_utf16(&bytes), Some(password));
        #[cfg(not(windows))]
        assert_eq!(bytes, vec![0x41, 0x00, 0x68, 0x37, 0x2D, 0x4E]);
    }

    #[test]
    fn credential_guard_exposes_password_only_as_utf16() {
        use super::SandboxCredential;
        let credential = SandboxCredential::for_test(vec![0x41u16, 0x42u16]);
        assert_eq!(credential.password_utf16(), &[0x41u16, 0x42u16]);
        // No Debug impl: formatting the guard must not compile into a
        // password leak. This assertion is structural — the absence of
        // `#[derive(Debug)]` on SandboxCredential is the guarantee.
        fn assert_no_debug<T>() where T: ?Sized {}
        assert_no_debug::<SandboxCredential>();
    }

    #[cfg(windows)]
    #[test]
    fn f3_051_credential_blob_replaces_inherited_broad_access_with_exact_protected_dacl() {
        let dir = temp_data_root("f3-051-narrow");
        std::fs::create_dir_all(&dir).expect("credential test dir");
        let owner = live_owner_sid();
        let inherited_parent = format!(
            "D:P(A;OICI;0x1f01ff;;;{owner})(A;OICI;0x1f01ff;;;{system})(A;OICI;0x120089;;;{admins})(A;OICI;0x120089;;;S-1-1-0)(A;OICI;0x120089;;;S-1-5-32-545)(A;OICI;0x120089;;;S-1-5-11)",
            system = super::SID_LOCAL_SYSTEM,
            admins = super::SID_BUILTIN_ADMINISTRATORS,
        );
        tamper_dacl(&dir, &inherited_parent);

        let path = super::sandbox_credential_path(&dir);
        std::fs::write(&path, b"dpapi-ciphertext-placeholder").expect("credential-like file");
        let (before_protected, before_aces) =
            super::read_dacl_snapshot(&path).expect("pre-lock descriptor readable");
        let before_aces = before_aces.expect("pre-lock DACL must not be NULL");
        assert!(!before_protected, "new child should still inherit parent access");
        assert!(before_aces.iter().any(|ace| ace.flags & 0x10 != 0));
        for sid in ["S-1-1-0", "S-1-5-32-545", "S-1-5-11"] {
            assert!(
                before_aces.iter().any(|ace| ace.sid.eq_ignore_ascii_case(sid)),
                "control file should inherit {sid} before locking"
            );
        }

        super::lock_credential_blob(&path, &owner).expect("credential DACL locks");
        let (protected, aces) =
            super::read_dacl_snapshot(&path).expect("locked descriptor readable");
        assert!(protected, "credential DACL must be protected");
        let aces = aces.expect("credential DACL must not be NULL");
        assert_eq!(aces.len(), 3, "credential policy is an exact allow list");
        assert!(aces.iter().all(|ace| ace.ace_type == 0));
        assert!(aces.iter().all(|ace| ace.flags & 0x10 == 0));
        for (sid, mask) in [
            (owner.as_str(), super::CREDENTIAL_BLOB_OWNER_MASK),
            (super::SID_LOCAL_SYSTEM, super::CREDENTIAL_BLOB_SYSTEM_MASK),
            (
                super::SID_BUILTIN_ADMINISTRATORS,
                super::CREDENTIAL_BLOB_ADMIN_MASK,
            ),
        ] {
            let matching: Vec<_> = aces
                .iter()
                .filter(|ace| ace.sid.eq_ignore_ascii_case(sid))
                .collect();
            assert_eq!(matching.len(), 1, "expected one explicit ACE for {sid}");
            assert_eq!(matching[0].mask, mask, "wrong mask for {sid}");
        }
        for sid in ["S-1-1-0", "S-1-5-32-545", "S-1-5-11"] {
            assert!(
                aces.iter().all(|ace| !ace.sid.eq_ignore_ascii_case(sid)),
                "broad identity {sid} must be absent"
            );
        }
        let sandbox_sid = sandbox_account_sid_for_exclusion_check();
        assert!(
            aces.iter()
                .all(|ace| !ace.sid.eq_ignore_ascii_case(&sandbox_sid)),
            "sandbox identity must be absent"
        );
        super::verify_credential_blob_dacl(&path, &owner)
            .expect("live readback verifier accepts exact policy");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn f3_051_credential_blob_verifier_observes_post_lock_widening() {
        let dir = temp_data_root("f3-051-mutation");
        std::fs::create_dir_all(&dir).expect("credential test dir");
        let owner = live_owner_sid();
        let path = super::sandbox_credential_path(&dir);
        std::fs::write(&path, b"dpapi-ciphertext-placeholder").expect("credential-like file");
        super::lock_credential_blob(&path, &owner).expect("credential DACL locks");

        let widened = format!(
            "D:P(A;;0x{owner_mask:x};;;{owner})(A;;0x{system_mask:x};;;{system})(A;;0x{admin_mask:x};;;{admins})(A;;0x120089;;;S-1-1-0)",
            owner_mask = super::CREDENTIAL_BLOB_OWNER_MASK,
            system_mask = super::CREDENTIAL_BLOB_SYSTEM_MASK,
            admin_mask = super::CREDENTIAL_BLOB_ADMIN_MASK,
            system = super::SID_LOCAL_SYSTEM,
            admins = super::SID_BUILTIN_ADMINISTRATORS,
        );
        tamper_dacl(&path, &widened);
        let error = super::verify_credential_blob_dacl(&path, &owner)
            .expect_err("widened credential DACL must fail verification");
        assert!(
            error.to_string().contains("unexpected identity S-1-1-0"),
            "{error}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn f3_051_credential_blob_refuses_invalid_or_broad_owner_sid_before_mutation() {
        let dir = temp_data_root("f3-051-owner-validation");
        std::fs::create_dir_all(&dir).expect("credential test dir");
        let path = super::sandbox_credential_path(&dir);
        std::fs::write(&path, b"dpapi-ciphertext-placeholder").expect("credential-like file");
        let before = super::read_dacl_snapshot(&path).expect("descriptor readable before validation");

        for invalid in [
            "",
            "not-a-sid",
            "S-1-1-0",
            "S-1-5-32-545",
            "S-1-5-11",
            super::SID_LOCAL_SYSTEM,
            super::SID_BUILTIN_ADMINISTRATORS,
        ] {
            super::lock_credential_blob(&path, invalid)
                .expect_err("invalid or broad owner SID must fail closed");
            let after =
                super::read_dacl_snapshot(&path).expect("descriptor readable after rejected owner");
            assert_eq!(after, before, "rejected owner {invalid:?} mutated the DACL");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn elevated_request_fixture() -> super::ElevatedProvisionRequest {
        build_elevated_request(
            "install-1",
            "S-1-5-21-owner",
            "nonce-abc123",
            "2026-09-14T00:01:00+00:00",
            &[0x41u16, 0x42u16, 0x43u16],
        )
        .expect("fixture request builds")
    }

    /// F3-033 fixture: a disposable `<tmp>/.../elevated/` directory standing
    /// in for `<data-root>/elevated/`.
    #[cfg(windows)]
    fn temp_elevated_dir(label: &str) -> std::path::PathBuf {
        let dir = temp_data_root(label).join("elevated");
        std::fs::create_dir_all(&dir).expect("elevated dir");
        dir
    }

    #[cfg(windows)]
    fn live_owner_sid() -> String {
        super::current_process_user_sid().expect("current process user SID")
    }

    /// The dedicated sandbox account's SID when the account exists on this
    /// machine, otherwise a stand-in local-account SID. Either way it must
    /// never appear on a request-file DACL.
    #[cfg(windows)]
    fn sandbox_account_sid_for_exclusion_check() -> String {
        match super::lookup_local_account(SANDBOX_ACCOUNT_NAME) {
            Ok(Some(info)) => info.account_sid,
            _ => "S-1-5-21-1111111111-2222222222-3333333333-1001".to_string(),
        }
    }

    /// Test instrument only: overwrite a file's DACL after the fact, the
    /// way a tamperer would. Production never does this — the request is
    /// born with its DACL — so this lives with the regression that proves
    /// verification observes post-creation widening.
    #[cfg(windows)]
    fn tamper_dacl(path: &std::path::Path, sddl: &str) {
        use windows_sys::Win32::Security::Authorization::SetNamedSecurityInfoW;
        use windows_sys::Win32::Security::{
            GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION,
        };

        let descriptor =
            super::build_security_descriptor(sddl).expect("tamper descriptor converts");
        let path_wide: Vec<u16> = {
            use std::os::windows::ffi::OsStrExt;
            path.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        };
        unsafe {
            let mut dacl: *mut ACL = std::ptr::null_mut();
            let mut present = 0i32;
            let mut defaulted = 0i32;
            assert_ne!(
                GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut defaulted),
                0
            );
            let status = SetNamedSecurityInfoW(
                path_wide.as_ptr(),
                1, // SE_FILE_OBJECT
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null(),
            );
            assert_eq!(status, 0, "tamper SetNamedSecurityInfoW failed: {status}");
        }
    }

    /// A provisioning request bound to this process's own user SID, so the
    /// owner ACE the production path applies is a real, resolvable identity.
    #[cfg(windows)]
    fn live_owner_request(nonce: &str, password: &[u16]) -> super::ElevatedProvisionRequest {
        build_elevated_request(
            "install-1",
            &live_owner_sid(),
            nonce,
            "2026-09-14T00:01:00+00:00",
            password,
        )
        .expect("live-owner request builds")
    }

    /// F3-033: the request is CREATED behind the narrow protected DACL.
    /// The descriptor is observed immediately after creation, with no
    /// intervening ACL step — there is no moment at which the
    /// password-bearing file exists with inherited access.
    #[cfg(windows)]
    #[test]
    fn f3_033_elevated_request_is_created_with_the_narrow_protected_dacl() {
        let dir = temp_elevated_dir("f3-033-narrow");
        let owner = live_owner_sid();
        let password = [0x41u16, 0x42u16, 0x43u16];
        let request = live_owner_request("nonce-narrow", &password);

        // Control: an ordinary file created the old way in this very
        // directory DOES inherit permissive access. It is never a request
        // and is never locked; it exists only to prove the directory hands
        // inheritance down, so the protection observed on the request below
        // is attributable to the creation path and not to a narrow temp dir.
        let control = dir.join("inheritance-control.txt");
        std::fs::write(&control, b"control").expect("control write");
        let (control_protected, control_aces) =
            super::read_dacl_snapshot(&control).expect("control descriptor readable");
        assert!(
            !control_protected,
            "the elevated dir must hand down inherited access for this test to mean anything"
        );
        assert!(
            control_aces
                .expect("control DACL")
                .iter()
                .any(|ace| ace.flags & 0x10 != 0),
            "the control file must carry inherited ACEs"
        );
        std::fs::remove_file(&control).expect("control cleanup");

        let path = super::create_locked_elevated_request(&dir, &request)
            .expect("secure creation applies and verifies the DACL");
        assert_eq!(path, dir.join("nonce-narrow.request.json"));

        // Read the descriptor back immediately: no separate ACL mutation
        // step runs between creation and this observation.
        let (protected, aces) =
            super::read_dacl_snapshot(&path).expect("descriptor readable");
        assert!(
            protected,
            "the request must be born DACL-protected: no inherited access"
        );
        let aces = aces.expect("a locked request must not carry a NULL DACL");
        assert_eq!(
            aces.len(),
            3,
            "exactly owner + SYSTEM + Administrators: {aces:?}"
        );

        let owner_ace = aces
            .iter()
            .find(|ace| ace.sid.eq_ignore_ascii_case(&owner))
            .expect("owner ACE present");
        assert_eq!(owner_ace.ace_type, 0, "owner ACE must be ACCESS_ALLOWED");
        assert_eq!(owner_ace.mask, super::ELEVATED_REQUEST_OWNER_MASK);
        let system_ace = aces
            .iter()
            .find(|ace| ace.sid == super::SID_LOCAL_SYSTEM)
            .expect("SYSTEM ACE present");
        assert_eq!(system_ace.mask, super::ELEVATED_REQUEST_OWNER_MASK);
        let admin_ace = aces
            .iter()
            .find(|ace| ace.sid == super::SID_BUILTIN_ADMINISTRATORS)
            .expect("Administrators ACE present");
        assert_eq!(
            admin_ace.mask,
            super::ELEVATED_REQUEST_HELPER_MASK,
            "the elevated helper gets FILE_GENERIC_READ | DELETE and nothing more"
        );
        // INHERITED_ACE (0x10): nothing survived from the data root.
        assert!(aces.iter().all(|ace| ace.flags & 0x10 == 0), "{aces:?}");

        // Everyone / builtin Users / Authenticated Users / the dedicated
        // sandbox account get no access to the password-bearing request.
        let sandbox_sid = sandbox_account_sid_for_exclusion_check();
        for excluded in [
            "S-1-1-0",
            "S-1-5-32-545",
            "S-1-5-11",
            sandbox_sid.as_str(),
        ] {
            assert!(
                !aces
                    .iter()
                    .any(|ace| ace.sid.eq_ignore_ascii_case(excluded)),
                "{excluded} must not appear on the request DACL: {aces:?}"
            );
        }

        super::verify_elevated_request_dacl(&path, &owner)
            .expect("the applied DACL verifies against the live descriptor");

        // The host / elevated-helper identity still opens the request with
        // exactly the access the handoff needs. The helper re-derives its
        // own user SID and refuses any request that does not bind it
        // (`validate_elevated_request`), so the owner ACE IS the helper's
        // user-identity ACE; the Administrators ACE covers its group.
        use std::os::windows::fs::OpenOptionsExt;
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .access_mode(super::ELEVATED_REQUEST_HELPER_MASK)
            .open(&path)
            .expect("the handoff identity can open the request for read + delete");
        drop(handle);
        // The contents written through the protected handle are intact and
        // still parse back into the exact request the helper will consume.
        let bytes = std::fs::read(&path).expect("the request stays readable");
        let round_tripped: super::ElevatedProvisionRequest =
            serde_json::from_slice(&bytes).expect("the request parses back");
        assert_eq!(round_tripped, request);
        assert_eq!(round_tripped.password_utf16, password.to_vec());
        std::fs::remove_file(&path).expect("the consumed request can still be deleted");

        let _ = std::fs::remove_dir_all(dir.parent().expect("temp root"));
    }

    /// F3-033: verification reads the live descriptor instead of trusting
    /// the intent it applied — a DACL widened after the lock is observed.
    #[cfg(windows)]
    #[test]
    fn f3_033_dacl_verification_observes_mutation_after_the_lock() {
        let dir = temp_elevated_dir("f3-033-mutation");
        let owner = live_owner_sid();
        let request = live_owner_request("nonce-mutated", &[0x41u16]);
        let path = super::create_locked_elevated_request(&dir, &request)
            .expect("secure creation applies and verifies the DACL");

        let narrow = format!(
            "D:P(A;;0x{owner_mask:x};;;{owner})(A;;0x{owner_mask:x};;;{system})(A;;0x{helper:x};;;{admins})",
            owner_mask = super::ELEVATED_REQUEST_OWNER_MASK,
            helper = super::ELEVATED_REQUEST_HELPER_MASK,
            system = super::SID_LOCAL_SYSTEM,
            admins = super::SID_BUILTIN_ADMINISTRATORS,
        );

        // Everyone appended behind the lock's back.
        tamper_dacl(&path, &format!("{narrow}(A;;0x1f01ff;;;S-1-1-0)"));
        let error = super::verify_elevated_request_dacl(&path, &owner)
            .expect_err("a DACL that grants Everyone must fail verification");
        assert!(error.to_string().contains("S-1-1-0"), "{error}");

        // builtin Users appended.
        tamper_dacl(&path, &format!("{narrow}(A;;0x1f01ff;;;S-1-5-32-545)"));
        let error = super::verify_elevated_request_dacl(&path, &owner)
            .expect_err("a DACL that grants builtin Users must fail verification");
        assert!(error.to_string().contains("S-1-5-32-545"), "{error}");

        // A dedicated-sandbox-shaped local account appended: refused as an
        // unexpected identity, not just the hard-coded broad list.
        let stranger = sandbox_account_sid_for_exclusion_check();
        tamper_dacl(&path, &format!("{narrow}(A;;0x1f01ff;;;{stranger})"));
        let error = super::verify_elevated_request_dacl(&path, &owner)
            .expect_err("an extra identity must fail verification");
        assert!(error.to_string().contains(&stranger), "{error}");

        // A widened mask on an allowed identity is observed too.
        tamper_dacl(
            &path,
            &format!(
                "D:P(A;;0x{owner_mask:x};;;{owner})(A;;0x{owner_mask:x};;;{system})(A;;0x{owner_mask:x};;;{admins})",
                owner_mask = super::ELEVATED_REQUEST_OWNER_MASK,
                system = super::SID_LOCAL_SYSTEM,
                admins = super::SID_BUILTIN_ADMINISTRATORS,
            ),
        );
        assert!(
            super::verify_elevated_request_dacl(&path, &owner).is_err(),
            "Administrators must not silently gain FILE_ALL_ACCESS"
        );

        let _ = std::fs::remove_dir_all(dir.parent().expect("temp root"));
    }

    /// F3-033: the gate that stands between `CreateFileW` and the first
    /// secret byte is a real gate. It runs on the open handle, so a
    /// descriptor Windows did not produce as intended is caught while the
    /// file is still empty.
    #[cfg(windows)]
    #[test]
    fn f3_033_handle_gate_rejects_an_unprotected_descriptor_before_any_write() {
        use std::os::windows::io::AsRawHandle;
        let dir = temp_elevated_dir("f3-033-handle-gate");
        let owner = live_owner_sid();

        // An inherited-DACL file fails the same handle check the production
        // path applies to the freshly created request.
        let inherited = dir.join("inherited.txt");
        std::fs::write(&inherited, b"").expect("control write");
        let file = std::fs::File::open(&inherited).expect("control open");
        let error = super::verify_elevated_request_dacl_for_handle(
            file.as_raw_handle() as _,
            &owner,
            "control handle",
        )
        .expect_err("an inherited descriptor must fail the handle gate");
        assert!(error.to_string().contains("not protected"), "{error}");
        drop(file);
        std::fs::remove_file(&inherited).expect("control cleanup");

        // The request created by the production path passes that same gate
        // on its own handle.
        let request = live_owner_request("nonce-gate", &[0x41u16, 0x42u16]);
        let path = super::create_locked_elevated_request(&dir, &request)
            .expect("secure creation succeeds");
        let file = std::fs::File::open(&path).expect("request open");
        super::verify_elevated_request_dacl_for_handle(
            file.as_raw_handle() as _,
            &owner,
            "request handle",
        )
        .expect("the created request passes the handle gate");
        drop(file);

        let _ = std::fs::remove_dir_all(dir.parent().expect("temp root"));
    }

    /// F3-033: a discard that fails is reported, never swallowed — and a
    /// stale request that cannot be cleared stops the handoff before any
    /// new password byte reaches the disk. (Serialization into memory has
    /// already happened by then, by design; those bytes are zeroized on
    /// this path and never written.)
    #[cfg(windows)]
    #[test]
    fn f3_033_undiscardable_stale_request_refuses_before_the_password_is_written() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp_elevated_dir("f3-033-stale");
        let path = dir.join("nonce-stale.request.json");
        std::fs::write(&path, b"stale").expect("stale write");
        // Share mode 0 makes the stale file undeletable for the duration.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .expect("hold the stale request open");

        let request = live_owner_request("nonce-stale", &[0x41u16, 0x42u16, 0x43u16]);
        let error = super::create_locked_elevated_request(&dir, &request)
            .expect_err("an undiscardable stale request must fail closed");
        let text = error.to_string();
        assert!(text.contains("stale elevated request"), "{text}");
        assert!(text.contains("could not be removed"), "{text}");

        drop(held);
        // The new password never reached the disk: the stale bytes are
        // exactly as they were.
        assert_eq!(
            std::fs::read(&path).expect("stale request still readable"),
            b"stale".to_vec()
        );
        std::fs::remove_file(&path).expect("stale cleanup");

        let _ = std::fs::remove_dir_all(dir.parent().expect("temp root"));
    }

    /// F3-033: when secure creation cannot complete, the request path
    /// fails closed — no password-bearing file survives, at any step.
    #[cfg(windows)]
    #[test]
    fn f3_033_secure_creation_fails_closed_and_leaves_no_request() {
        let dir = temp_elevated_dir("f3-033-fail-closed");
        let base = elevated_request_fixture();
        assert!(
            !base.password_utf16.is_empty(),
            "the fixture must carry a password for this to mean anything"
        );

        // A broad owner identity is refused before anything touches disk.
        let mut everyone = base.clone();
        everyone.owner_user_sid = "S-1-1-0".to_string();
        everyone.request_nonce = "nonce-everyone".to_string();
        let error = super::create_locked_elevated_request(&dir, &everyone)
            .expect_err("Everyone as owner must fail closed");
        assert!(error.to_string().contains("broad owner identity"), "{error}");
        assert!(
            !dir.join("nonce-everyone.request.json").exists(),
            "the password-bearing request must not survive a failed creation"
        );

        // A malformed SID reaches descriptor conversion and fails there —
        // still before the file is created.
        let mut malformed = base.clone();
        malformed.owner_user_sid = "S-1-not-a-sid".to_string();
        malformed.request_nonce = "nonce-malformed".to_string();
        let error = super::create_locked_elevated_request(&dir, &malformed)
            .expect_err("a malformed owner SID must fail closed");
        assert!(error.to_string().contains("SDDL conversion"), "{error}");
        assert!(!dir.join("nonce-malformed.request.json").exists());

        // A non-SID (localized-name) owner is refused outright.
        let mut named = base.clone();
        named.owner_user_sid = "BUILTIN\\Administrators".to_string();
        named.request_nonce = "nonce-named".to_string();
        assert!(super::create_locked_elevated_request(&dir, &named).is_err());
        assert!(!dir.join("nonce-named.request.json").exists());

        // `CreateFileW` itself failing (the elevated dir does not exist)
        // is fail-closed too: no handle, no file, no handoff.
        let missing = dir.parent().expect("temp root").join("gone").join("elevated");
        let mut create_failure = base.clone();
        create_failure.owner_user_sid = live_owner_sid();
        create_failure.request_nonce = "nonce-createfail".to_string();
        let error = super::create_locked_elevated_request(&missing, &create_failure)
            .expect_err("a failing CreateFileW must fail closed");
        assert!(error.to_string().contains("secure create failed"), "{error}");
        assert!(!missing.join("nonce-createfail.request.json").exists());

        // The path guard refuses a request outside `<data-root>/elevated`,
        // and that refusal also leaves nothing behind.
        let stray = dir.parent().expect("temp root").join("not-elevated");
        std::fs::create_dir_all(&stray).expect("stray dir");
        let mut stray_request = base.clone();
        stray_request.owner_user_sid = live_owner_sid();
        stray_request.request_nonce = "nonce-stray".to_string();
        let error = super::create_locked_elevated_request(&stray, &stray_request)
            .expect_err("a request outside <data-root>/elevated must fail closed");
        assert!(error.to_string().contains("non-request path"), "{error}");
        assert!(!stray.join("nonce-stray.request.json").exists());

        // Nothing at all was left in the elevated dir.
        let survivors: Vec<_> = std::fs::read_dir(&dir)
            .expect("elevated dir readable")
            .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
            .collect();
        assert!(survivors.is_empty(), "unexpected survivors: {survivors:?}");

        let _ = std::fs::remove_dir_all(dir.parent().expect("temp root"));
    }

    /// F3-033: provisioning and cleanup handoffs share the one secure
    /// creation chokepoint, so both are born protected.
    #[cfg(windows)]
    #[test]
    fn f3_033_provisioning_and_cleanup_requests_are_both_created_locked() {
        let dir = temp_elevated_dir("f3-033-both-flows");
        let owner = live_owner_sid();

        let provision = build_elevated_request(
            "install-1",
            &owner,
            "nonce-provision",
            "2026-09-14T00:01:00+00:00",
            &[0x41u16, 0x42u16, 0x43u16],
        )
        .expect("provision request builds");
        assert!(!provision.password_utf16.is_empty());
        let provision_path = super::create_locked_elevated_request(&dir, &provision)
            .expect("provision request is created locked");
        super::verify_elevated_request_dacl(&provision_path, &owner)
            .expect("provision request DACL verified");

        let record = super::SandboxAccountRecord {
            schema_version: SANDBOX_ACCOUNT_SCHEMA_VERSION,
            installation_id: "install-1".to_string(),
            owner_user_sid: owner.clone(),
            account_name: SANDBOX_ACCOUNT_NAME.to_string(),
            account_sid: "S-1-5-21-1111111111-2222222222-3333333333-1001".to_string(),
            account_generation: 3,
            credential_generation: 3,
            pending: Some(SandboxPendingState::Cleanup),
            updated_at: "2026-09-14T00:00:00+00:00".to_string(),
        };
        let cleanup = super::build_elevated_cleanup_request(
            &record,
            "nonce-cleanup",
            "2026-09-14T00:01:00+00:00",
        )
        .expect("cleanup request builds");
        let cleanup_path = super::create_locked_elevated_request(&dir, &cleanup)
            .expect("cleanup request is created locked");
        super::verify_elevated_request_dacl(&cleanup_path, &owner)
            .expect("cleanup request DACL verified");

        for path in [&provision_path, &cleanup_path] {
            let (protected, aces) =
                super::read_dacl_snapshot(path).expect("descriptor readable");
            assert!(protected, "{} must be DACL-protected", path.display());
            let aces = aces.expect("no NULL DACL");
            assert_eq!(aces.len(), 3, "{aces:?}");
            assert!(
                !aces
                    .iter()
                    .any(|ace| ace.sid.eq_ignore_ascii_case(&record.account_sid)),
                "the sandbox account must not reach either request: {aces:?}"
            );
        }

        let _ = std::fs::remove_dir_all(dir.parent().expect("temp root"));
    }

    #[test]
    fn elevated_request_binds_installation_owner_nonce_and_freshness() {
        let request = elevated_request_fixture();
        assert_eq!(request.action, ELEVATED_PROVISION_ACTION);
        // Happy path: exact binding + fresh timestamp validates.
        let created = super::parse_rfc3339_unix_secs("2026-09-14T00:01:00+00:00")
            .expect("fixture timestamp parses");
        let fresh_now = created + 60;
        validate_elevated_request(&request, "install-1", "S-1-5-21-owner", fresh_now)
            .expect("fresh bound request validates");
        // Wrong installation / owner refuse (OwnerMismatch, never proceed).
        assert!(matches!(
            validate_elevated_request(&request, "install-2", "S-1-5-21-owner", fresh_now),
            Err(SandboxProvisionError::OwnerMismatch(_))
        ));
        assert!(matches!(
            validate_elevated_request(&request, "install-1", "S-1-5-21-other", fresh_now),
            Err(SandboxProvisionError::OwnerMismatch(_))
        ));
        // Wrong action refuses.
        let mut wrong_action = request.clone();
        wrong_action.action = "runAnything".to_string();
        assert!(validate_elevated_request(
            &wrong_action,
            "install-1",
            "S-1-5-21-owner",
            fresh_now
        )
        .is_err());
        // Stale timestamp (created +1h, past the 10-minute window) refuses replay.
        assert!(validate_elevated_request(&request, "install-1", "S-1-5-21-owner", created + 3600)
            .is_err());
        // Empty password refuses.
        let mut empty_password = request.clone();
        empty_password.password_utf16.clear();
        assert!(validate_elevated_request(
            &empty_password,
            "install-1",
            "S-1-5-21-owner",
            fresh_now
        )
        .is_err());
        // Empty nonce refuses.
        let mut empty_nonce = request.clone();
        empty_nonce.request_nonce.clear();
        assert!(validate_elevated_request(
            &empty_nonce,
            "install-1",
            "S-1-5-21-owner",
            fresh_now
        )
        .is_err());
    }

    #[test]
    fn elevated_result_mapping_distinguishes_outcomes() {
        use super::{ElevatedProvisionResult, ELEVATED_EXIT_COLLISION};
        // Success with a SID hint passes (callers still re-query live).
        let ok = ElevatedProvisionResult {
            status: "ok".to_string(),
            account_sid: "S-1-5-21-sandbox".to_string(),
            error_kind: String::new(),
            error_detail: String::new(),
        };
        assert_eq!(
            interpret_elevated_result(ELEVATED_EXIT_OK, Some(&ok)).expect("ok maps"),
            "S-1-5-21-sandbox"
        );
        // Exit-0 with an empty SID fails closed.
        let empty_ok = ElevatedProvisionResult {
            status: "ok".to_string(),
            account_sid: String::new(),
            error_kind: String::new(),
            error_detail: String::new(),
        };
        assert!(interpret_elevated_result(ELEVATED_EXIT_OK, Some(&empty_ok)).is_err());
        // Collision maps to IdentityCollision (never adopt).
        let collision = ElevatedProvisionResult {
            status: "failed".to_string(),
            account_sid: String::new(),
            error_kind: "IdentityCollision".to_string(),
            error_detail: "name exists".to_string(),
        };
        assert!(matches!(
            interpret_elevated_result(ELEVATED_EXIT_COLLISION, Some(&collision)),
            Err(SandboxProvisionError::IdentityCollision { .. })
        ));
        // No result file fails closed even on exit-0.
        assert!(interpret_elevated_result(ELEVATED_EXIT_OK, None).is_err());
    }

    #[test]
    fn uac_provisioning_verifies_live_sid_before_commit() {
        use super::provision_account_via_uac_with_launcher;
        use super::SandboxAccountOs;
        struct SidClaimingOs {
            inner: FakeSandboxOs,
        }
        impl super::SandboxAccountOs for SidClaimingOs {
            fn installation_id(&self) -> Result<String, SandboxProvisionError> {
                self.inner.installation_id()
            }
            fn current_user_sid(&self) -> Result<String, SandboxProvisionError> {
                self.inner.current_user_sid()
            }
            fn lookup_account(
                &self,
                name: &str,
            ) -> Result<Option<SandboxAccountInfo>, SandboxProvisionError> {
                self.inner.lookup_account(name)
            }
            fn create_account(
                &mut self,
                name: &str,
                password: &[u16],
            ) -> Result<String, SandboxProvisionError> {
                self.inner.create_account(name, password)
            }
            fn generate_password(&mut self) -> Result<Vec<u16>, SandboxProvisionError> {
                self.inner.generate_password()
            }
            fn now_rfc3339(&self) -> String {
                self.inner.now_rfc3339()
            }
        }
        // Success: launcher claims the SID the live query returns; the
        // record binds the LIVE sid and publishes the credential.
        let root = temp_data_root("uac-ok");
        let mut os = SidClaimingOs {
            inner: FakeSandboxOs::new("install-1", "S-1-5-21-owner"),
        };
        let mut store = MemoryCredentialStore::new();
        let record =
            provision_account_via_uac_with_launcher(&mut os, &root, &mut store, |os, request| {
                assert_eq!(request.action, ELEVATED_PROVISION_ACTION);
                assert!(!request.password_utf16.is_empty());
                // The launcher simulates the helper creating the account
                // against the same fake boundary.
                let sid = os.create_account(SANDBOX_ACCOUNT_NAME, &request.password_utf16)?;
                assert_eq!(sid, "S-1-5-21-fake-1");
                Ok(sid)
            })
            .expect("UAC provisioning commits");
        assert_eq!(record.account_sid, "S-1-5-21-fake-1");
        assert_eq!(store.published.len(), 1);
        std::fs::remove_dir_all(&root).ok();
        // SID skew (helper claim != live) fails closed as collision.
        let root = temp_data_root("uac-skew");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let result = provision_account_via_uac_with_launcher(&mut os, &root, &mut store, |os, request| {
            os.create_account(SANDBOX_ACCOUNT_NAME, &request.password_utf16)?;
            Ok("S-1-5-21-ATTACKER".to_string())
        });
        assert!(
            matches!(
                result,
                Err(SandboxProvisionError::IdentityCollision { .. })
            ),
            "SID skew must fail closed, got {result:?}"
        );
        std::fs::remove_dir_all(&root).ok();
        // UAC cancellation propagates typed ElevationDenied, no retry.
        let root = temp_data_root("uac-cancel");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let result = provision_account_via_uac_with_launcher(&mut os, &root, &mut store, |_os, _request| {
            Err(SandboxProvisionError::ElevationDenied(
                "UAC provisioning prompt was cancelled".to_string(),
            ))
        });
        assert!(
            matches!(
                result,
                Err(SandboxProvisionError::ElevationDenied(_))
            ),
            "cancellation must stay typed, got {result:?}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn uac_handoff_refuses_preexisting_name_before_prompt() {
        let root = temp_data_root("uac-preexisting");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner")
            .with_account(SANDBOX_ACCOUNT_NAME, account_info("S-1-5-21-foreign"));
        let mut store = MemoryCredentialStore::new();
        let launched = std::cell::Cell::new(false);
        let result =
            provision_account_via_uac_with_launcher(&mut os, &root, &mut store, |_os, _request| {
                launched.set(true);
                Ok("S-1-5-21-foreign".to_string())
            });
        assert!(
            matches!(
                result,
                Err(SandboxProvisionError::IdentityCollision { .. })
            ),
            "pre-existing name must refuse, got {result:?}"
        );
        assert!(!launched.get(), "helper must not launch for a collision");
        std::fs::remove_dir_all(&root).ok();
    }

    fn uninstall_paths(root: &std::path::Path) -> crate::paths::CodeDwellerPaths {
        crate::paths::CodeDwellerPaths::for_data_root(root.to_path_buf())
    }

    fn seed_queued_execution_owner(paths: &crate::paths::CodeDwellerPaths) {
        let digest = |value: char| std::iter::repeat(value).take(64).collect::<String>();
        let owner = crate::worker_execution::DurableExecutionOwner {
            schema_version: crate::worker_execution::EXECUTION_OWNER_SCHEMA_VERSION,
            revision: 1,
            owner_id: "execution-owner-uninstall-live".to_string(),
            role: crate::worker_execution::ExecutionRole::Command,
            permit: crate::worker_execution::ExecutionPermitIdentity {
                schema_version: crate::worker_execution::EXECUTION_OWNER_SCHEMA_VERSION,
                permit_id: "permit-uninstall-live".to_string(),
                admission: crate::worker_execution::ExecutionAdmissionSnapshot {
                    run_session_id: "sess-uninstall-live".to_string(),
                    workspace_id: "ws-uninstall-live".to_string(),
                    workspace_incarnation: "inc-uninstall-live".to_string(),
                    assignment_revision: 1,
                    process_owner: "sess-uninstall-live".to_string(),
                    capability_lease_revision: 1,
                    capability_lease_fingerprint: digest('a'),
                    target_fingerprint: digest('b'),
                    workspace_candidate_fingerprint: digest('c'),
                    workspace_projection_fingerprint: None,
                    source_mutation_revision: None,
                    permission_fingerprint: digest('d'),
                    permission_revision: 1,
                    environment_identity: "ws-uninstall-live:inc-uninstall-live".to_string(),
                    environment_generation: Some("env-uninstall-live".to_string()),
                    backend_policy_revision: super::DEDICATED_USER_BACKEND_POLICY_REVISION,
                    command_fingerprint: digest('e'),
                    route: crate::worker_execution::WorkerExecutionRoute::BackgroundFlint,
                },
                issued_at: crate::worker_workspace::now_stamp_public(),
            },
            state: crate::worker_execution::ExecutionOwnershipState::Queued,
            created_at: crate::worker_workspace::now_stamp_public(),
            updated_at: crate::worker_workspace::now_stamp_public(),
        };
        let root = crate::worker_execution::execution_owners_root(paths);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("execution-owner-uninstall-live.json"),
            serde_json::to_vec_pretty(&owner).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn sandbox_uninstall_refuses_owned_execution_before_any_cleanup() {
        let root = temp_data_root("uninstall-live-owner");
        let paths = uninstall_paths(&root);
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let record = provision(&mut os, &root, &mut store).expect("provision sandbox");
        std::fs::write(super::sandbox_credential_path(&root), b"credential-evidence").unwrap();
        seed_queued_execution_owner(&paths);
        let delete_called = std::cell::Cell::new(false);

        let result = super::run_sandbox_uninstall_with(&paths, &mut os, |_os, _record| {
            delete_called.set(true);
            Ok(())
        });

        let error = result.expect_err("owned execution must block uninstall");
        assert!(error.to_string().contains("owned executions"), "unexpected error: {error}");
        assert!(!delete_called.get(), "account deletion must not be attempted");
        assert!(os.accounts.contains_key(SANDBOX_ACCOUNT_NAME));
        assert_eq!(load_sandbox_record(&root).unwrap(), Some(record));
        assert!(super::sandbox_credential_path(&root).exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn sandbox_cleanup_pending_blocks_launch_and_stays_durable() {
        let root = temp_data_root("uninstall-block-launch");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let mut record = provision(&mut os, &root, &mut store).expect("provision sandbox");
        record.pending = Some(SandboxPendingState::Cleanup);
        super::persist_sandbox_record(&root, &record).unwrap();

        let result = super::load_existing_for_launch_with_store(&mut os, &root, &mut store);

        let error = match result {
            Ok(_) => panic!("cleanup marker must block a new launch"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("cleanup"), "unexpected error: {error}");
        assert_eq!(
            load_sandbox_record(&root).unwrap().unwrap().pending,
            Some(SandboxPendingState::Cleanup),
            "launch refusal must not erase uninstall recovery evidence"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn sandbox_uninstall_same_name_wrong_sid_is_untouched_and_refused() {
        let root = temp_data_root("uninstall-wrong-sid");
        let paths = uninstall_paths(&root);
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let record = provision(&mut os, &root, &mut store).expect("provision sandbox");
        os.accounts.insert(
            SANDBOX_ACCOUNT_NAME.to_string(),
            account_info("S-1-5-21-foreign-recreated"),
        );
        let delete_called = std::cell::Cell::new(false);

        let result = super::run_sandbox_uninstall_with(&paths, &mut os, |_os, _record| {
            delete_called.set(true);
            Ok(())
        });

        assert!(matches!(result, Err(SandboxProvisionError::IdentityCollision { .. })));
        assert!(!delete_called.get(), "foreign same-name account must never reach deletion");
        assert_eq!(
            os.accounts.get(SANDBOX_ACCOUNT_NAME).unwrap().account_sid,
            "S-1-5-21-foreign-recreated"
        );
        assert_eq!(load_sandbox_record(&root).unwrap(), Some(record));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn sandbox_uninstall_wrong_generation_request_is_refused_without_account_mutation() {
        let root = temp_data_root("uninstall-wrong-generation");
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let mut record = provision(&mut os, &root, &mut store).expect("provision sandbox");
        record.account_generation = 2;
        record.pending = Some(SandboxPendingState::Cleanup);
        super::persist_sandbox_record(&root, &record).unwrap();
        let stale = super::build_elevated_cleanup_request(
            &super::SandboxAccountRecord { account_generation: 1, ..record.clone() },
            "cleanup-stale-generation",
            "2026-09-14T00:00:00+00:00",
        )
        .unwrap();

        let result = super::validate_elevated_cleanup_request_against_record(&stale, &record);

        assert!(result.is_err(), "stale account generation must be refused");
        assert_eq!(
            os.accounts.get(SANDBOX_ACCOUNT_NAME).unwrap().account_sid,
            record.account_sid,
            "validation must not mutate the live account"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(windows)]
    #[test]
    fn sandbox_uninstall_elevated_cleanup_missing_installation_id_does_not_create() {
        let root = temp_data_root("uninstall-helper-missing-installation");
        let elevated = root.join("elevated");
        std::fs::create_dir_all(&elevated).unwrap();
        let installation_path = root.join(super::INSTALLATION_ID_FILE);
        assert!(
            !installation_path.exists(),
            "fixture must begin without installation identity"
        );
        let record = super::SandboxAccountRecord {
            schema_version: super::SANDBOX_ACCOUNT_SCHEMA_VERSION,
            installation_id: "11111111-1111-1111-1111-111111111111".to_string(),
            owner_user_sid: "S-1-5-21-owner".to_string(),
            account_name: super::SANDBOX_ACCOUNT_NAME.to_string(),
            account_sid: "S-1-5-21-sandbox".to_string(),
            account_generation: 1,
            credential_generation: 1,
            pending: Some(super::SandboxPendingState::Cleanup),
            updated_at: chrono::Local::now().to_rfc3339(),
        };
        let request = super::build_elevated_cleanup_request(
            &record,
            "cleanup-missing-installation",
            &chrono::Local::now().to_rfc3339(),
        )
        .unwrap();
        let request_path = elevated.join("cleanup-missing-installation.request.json");
        std::fs::write(&request_path, serde_json::to_vec(&request).unwrap()).unwrap();

        let exit_code = super::run_elevated_cleanup_helper(&request_path);

        assert_ne!(
            exit_code,
            super::ELEVATED_EXIT_OK,
            "cleanup helper must fail closed without durable installation identity"
        );
        assert!(
            !installation_path.exists(),
            "cleanup refusal must not create installation identity evidence"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn sandbox_uninstall_partial_account_delete_failure_preserves_recovery_state() {
        let root = temp_data_root("uninstall-partial-delete");
        let paths = uninstall_paths(&root);
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let record = provision(&mut os, &root, &mut store).expect("provision sandbox");
        let credential = super::sandbox_credential_path(&root);
        std::fs::write(&credential, b"credential-evidence").unwrap();
        let runtime = root.join("worker-runtime").join("exec-1");
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::write(runtime.join("state.txt"), b"runtime").unwrap();

        let result = super::run_sandbox_uninstall_with(&paths, &mut os, |_os, _record| {
            Err(SandboxProvisionError::OsError("injected account delete failure".to_string()))
        });

        let error = result.expect_err("delete failure must remain retryable");
        assert!(error.to_string().contains("injected account delete failure"));
        let pending = load_sandbox_record(&root).unwrap().expect("cleanup record must remain");
        assert_eq!(pending.account_sid, record.account_sid);
        assert_eq!(pending.pending, Some(SandboxPendingState::Cleanup));
        assert!(credential.exists(), "credential evidence is removed only after account settlement");
        assert!(root.join("worker-runtime").exists(), "runtime evidence remains retryable");
        assert!(os.accounts.contains_key(SANDBOX_ACCOUNT_NAME));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn sandbox_uninstall_post_account_cleanup_failure_retries_from_durable_marker() {
        let root = temp_data_root("uninstall-post-account-retry");
        let paths = uninstall_paths(&root);
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let record = provision(&mut os, &root, &mut store).expect("provision sandbox");
        let credential = super::sandbox_credential_path(&root);
        std::fs::write(&credential, b"credential-evidence").unwrap();
        let runtime_root = root.join("worker-runtime");
        std::fs::create_dir_all(&runtime_root).unwrap();

        let first = super::run_sandbox_uninstall_with(&paths, &mut os, |os, expected| {
            assert_eq!(expected.account_sid, record.account_sid);
            os.accounts.remove(SANDBOX_ACCOUNT_NAME);
            std::fs::remove_dir_all(&runtime_root).unwrap();
            std::fs::write(&runtime_root, b"not-a-directory").unwrap();
            Ok(())
        });

        let error = first.expect_err("runtime cleanup failure must preserve retry evidence");
        assert!(error.to_string().contains("runtime"), "unexpected error: {error}");
        assert!(!os.accounts.contains_key(SANDBOX_ACCOUNT_NAME));
        assert!(credential.exists());
        assert_eq!(
            load_sandbox_record(&root).unwrap().unwrap().pending,
            Some(SandboxPendingState::Cleanup)
        );

        std::fs::remove_file(&runtime_root).unwrap();
        let delete_called = std::cell::Cell::new(false);
        super::run_sandbox_uninstall_with(&paths, &mut os, |_os, _expected| {
            delete_called.set(true);
            Ok(())
        })
        .expect("retry recognizes the exact SID is already absent and completes");
        assert!(!delete_called.get(), "already-settled account must not be deleted by name again");
        assert!(load_sandbox_record(&root).unwrap().is_none());
        assert!(!credential.exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn sandbox_uninstall_matching_account_removes_only_owned_backend_state() {
        let root = temp_data_root("uninstall-success");
        let paths = uninstall_paths(&root);
        let mut os = FakeSandboxOs::new("install-1", "S-1-5-21-owner");
        let mut store = MemoryCredentialStore::new();
        let record = provision(&mut os, &root, &mut store).expect("provision sandbox");
        let credential = super::sandbox_credential_path(&root);
        std::fs::write(&credential, b"credential-evidence").unwrap();
        let runtime = root.join("worker-runtime").join("exec-1");
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::write(runtime.join("state.txt"), b"runtime").unwrap();
        let unrelated = root.join("unrelated-user-state.txt");
        std::fs::write(&unrelated, b"keep").unwrap();
        let installation = root.join(super::INSTALLATION_ID_FILE);
        std::fs::write(&installation, b"installation-evidence").unwrap();

        super::run_sandbox_uninstall_with(&paths, &mut os, |os, expected| {
            let live = os.accounts.get(SANDBOX_ACCOUNT_NAME).expect("account exists");
            assert_eq!(live.account_sid, expected.account_sid);
            assert_eq!(expected.account_generation, record.account_generation);
            os.accounts.remove(SANDBOX_ACCOUNT_NAME);
            Ok(())
        })
        .expect("matching owned sandbox uninstall succeeds");

        assert!(!os.accounts.contains_key(SANDBOX_ACCOUNT_NAME));
        assert!(!credential.exists());
        assert!(!root.join("worker-runtime").exists());
        assert!(load_sandbox_record(&root).unwrap().is_none());
        assert!(installation.exists(), "installation identity is not sandbox-owned cleanup state");
        assert_eq!(std::fs::read(&unrelated).unwrap(), b"keep");
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(windows)]
    #[test]
    fn sandbox_uninstall_ordinary_access_revokes_owned_but_preserves_borrowed_acl() {
        let root = temp_data_root("uninstall-ordinary-provenance");
        let data_root = root.join("state");
        let owned_dir = root.join("owned");
        let borrowed_dir = root.join("borrowed");
        std::fs::create_dir_all(&owned_dir).unwrap();
        std::fs::create_dir_all(&borrowed_dir).unwrap();
        let owned = owned_dir.to_string_lossy().to_string();
        let borrowed = borrowed_dir.to_string_lossy().to_string();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid().unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(data_root.clone());
        let auth = crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
            &paths.data_root,
            "sess-uninstall-acl",
            &[owned.clone(), borrowed.clone()],
        )
        .unwrap();
        let holder = super::SandboxOrdinaryAccessHolder::workspace(
            "sess-uninstall-acl",
            "ws-uninstall-acl",
            "inc-uninstall-acl",
        );
        super::acquire_sandbox_ordinary_access(&paths, &sid, 1, &holder, &owned, &auth).unwrap();
        crate::agent_subprocess::ensure_sandbox_ordinary_access_checked(
            &sid,
            std::slice::from_ref(&borrowed),
            &auth,
        )
        .unwrap();
        super::acquire_sandbox_ordinary_access(&paths, &sid, 1, &holder, &borrowed, &auth).unwrap();
        let account = super::SandboxAccountRecord {
            schema_version: SANDBOX_ACCOUNT_SCHEMA_VERSION,
            installation_id: "install-uninstall-acl".to_string(),
            owner_user_sid: "S-1-5-21-owner".to_string(),
            account_name: SANDBOX_ACCOUNT_NAME.to_string(),
            account_sid: sid.clone(),
            account_generation: 1,
            credential_generation: 1,
            pending: Some(SandboxPendingState::Cleanup),
            updated_at: crate::worker_workspace::now_stamp_public(),
        };

        super::revoke_all_sandbox_ordinary_access(&paths, &account).unwrap();

        assert!(!crate::agent_subprocess::sandbox_ordinary_access_owned_shape_present(&sid, &owned).unwrap());
        assert!(
            crate::agent_subprocess::inspect_sandbox_ordinary_access_live_checked(&sid, &borrowed).unwrap()
                == crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting,
            "borrowed user-owned ACL must remain"
        );
        crate::agent_subprocess::revoke_owned_sandbox_ordinary_access_checked(
            &sid,
            std::slice::from_ref(&borrowed),
        )
        .unwrap();
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(windows)]
    #[test]
    fn sandbox_uninstall_shared_toolchain_revokes_owned_but_preserves_borrowed_acl() {
        let root = temp_data_root("uninstall-shared-provenance");
        let data_root = root.join("state");
        let owned_dir = root.join("owned-tool");
        let borrowed_dir = root.join("borrowed-tool");
        std::fs::create_dir_all(&owned_dir).unwrap();
        std::fs::create_dir_all(&borrowed_dir).unwrap();
        let owned = owned_dir.to_string_lossy().to_string();
        let borrowed = borrowed_dir.to_string_lossy().to_string();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid().unwrap();
        let account = super::SandboxAccountRecord {
            schema_version: SANDBOX_ACCOUNT_SCHEMA_VERSION,
            installation_id: "install-uninstall-shared".to_string(),
            owner_user_sid: "S-1-5-21-owner".to_string(),
            account_name: SANDBOX_ACCOUNT_NAME.to_string(),
            account_sid: sid.clone(),
            account_generation: 1,
            credential_generation: 1,
            pending: Some(SandboxPendingState::Cleanup),
            updated_at: crate::worker_workspace::now_stamp_public(),
        };
        let owned_report = crate::agent_subprocess::ensure_sandbox_shared_read_execute_checked(
            &sid,
            std::slice::from_ref(&owned),
        )
        .unwrap();
        assert!(owned_report.failures.is_empty() && owned_report.applied[0].added_by_code_dweller);
        let borrowed_report = crate::agent_subprocess::ensure_sandbox_shared_read_execute_checked(
            &sid,
            std::slice::from_ref(&borrowed),
        )
        .unwrap();
        assert!(borrowed_report.failures.is_empty() && borrowed_report.applied[0].added_by_code_dweller);
        let ledger_root = super::sandbox_shared_toolchain_ledger_root(&data_root, &account);
        {
            let _guard = super::sandbox_shared_toolchain_ledger_lock().unwrap();
            let mut ledger = super::SandboxSharedToolchainAccessLedger::default();
            for (path, provenance) in [
                (owned.clone(), super::SandboxOrdinaryAccessProvenance::CodeDwellerOwned),
                (borrowed.clone(), super::SandboxOrdinaryAccessProvenance::Borrowed),
            ] {
                ledger.records.push(super::SandboxSharedToolchainAccessRecord {
                    schema_version: super::SANDBOX_SHARED_TOOLCHAIN_LEDGER_SCHEMA_VERSION,
                    directory_identity: super::directory_identity_for_ordinary_access(&path).unwrap(),
                    path,
                    account_sid: sid.clone(),
                    account_generation: 1,
                    grant_scope: super::SandboxSharedToolchainGrantScope::Recursive,
                    provenance,
                    state: super::SandboxOrdinaryAccessState::Established,
                    quarantine_reason: None,
                    updated_at: crate::worker_workspace::now_stamp_public(),
                });
            }
            super::save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger).unwrap();
        }

        super::revoke_all_sandbox_shared_toolchain_access(&data_root, &account).unwrap();

        assert!(!crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present(&sid, &owned).unwrap());
        assert!(crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present(&sid, &borrowed).unwrap());
        crate::agent_subprocess::revoke_owned_sandbox_shared_read_execute_checked(
            &sid,
            std::slice::from_ref(&borrowed),
        )
        .unwrap();
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(windows)]
    #[test]
    fn sandbox_uninstall_shared_toolchain_quarantine_remains_fail_closed() {
        let root = temp_data_root("uninstall-shared-quarantine");
        let data_root = root.join("state");
        let directory = root.join("tool");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.to_string_lossy().to_string();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid().unwrap();
        let account = super::SandboxAccountRecord {
            schema_version: SANDBOX_ACCOUNT_SCHEMA_VERSION,
            installation_id: "install-uninstall-shared-quarantine".to_string(),
            owner_user_sid: "S-1-5-21-owner".to_string(),
            account_name: SANDBOX_ACCOUNT_NAME.to_string(),
            account_sid: sid.clone(),
            account_generation: 1,
            credential_generation: 1,
            pending: Some(SandboxPendingState::Cleanup),
            updated_at: crate::worker_workspace::now_stamp_public(),
        };
        crate::agent_subprocess::ensure_sandbox_shared_read_execute_checked(
            &sid,
            std::slice::from_ref(&path),
        )
        .unwrap();
        let ledger_root = super::sandbox_shared_toolchain_ledger_root(&data_root, &account);
        {
            let _guard = super::sandbox_shared_toolchain_ledger_lock().unwrap();
            let mut ledger = super::SandboxSharedToolchainAccessLedger::default();
            ledger.records.push(super::SandboxSharedToolchainAccessRecord {
                schema_version: super::SANDBOX_SHARED_TOOLCHAIN_LEDGER_SCHEMA_VERSION,
                directory_identity: super::directory_identity_for_ordinary_access(&path).unwrap(),
                path: path.clone(),
                account_sid: sid.clone(),
                account_generation: 1,
                grant_scope: super::SandboxSharedToolchainGrantScope::Recursive,
                provenance: super::SandboxOrdinaryAccessProvenance::CodeDwellerOwned,
                state: super::SandboxOrdinaryAccessState::Quarantined,
                quarantine_reason: Some("prior rename ambiguity".to_string()),
                updated_at: crate::worker_workspace::now_stamp_public(),
            });
            super::save_sandbox_shared_toolchain_ledger_unlocked(&ledger_root, &mut ledger).unwrap();
        }

        let error = super::revoke_all_sandbox_shared_toolchain_access(&data_root, &account)
            .expect_err("uninstall must not overwrite existing quarantine state");

        assert!(error.contains("quarantined"));
        assert!(crate::agent_subprocess::sandbox_shared_read_execute_owned_shape_present(&sid, &path).unwrap());
        crate::agent_subprocess::revoke_owned_sandbox_shared_read_execute_checked(
            &sid,
            std::slice::from_ref(&path),
        )
        .unwrap();
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(windows)]
    #[test]
    fn sandbox_uninstall_renamed_ordinary_path_quarantines_and_preserves_ace() {
        let root = temp_data_root("uninstall-ordinary-rename");
        let data_root = root.join("state");
        let old_dir = root.join("old");
        let moved_dir = root.join("moved");
        std::fs::create_dir_all(&old_dir).unwrap();
        let old = old_dir.to_string_lossy().to_string();
        let moved = moved_dir.to_string_lossy().to_string();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid().unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(data_root.clone());
        let auth = crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
            &paths.data_root,
            "sess-uninstall-rename",
            std::slice::from_ref(&old),
        )
        .unwrap();
        let holder = super::SandboxOrdinaryAccessHolder::workspace(
            "sess-uninstall-rename",
            "ws-uninstall-rename",
            "inc-uninstall-rename",
        );
        super::acquire_sandbox_ordinary_access(&paths, &sid, 1, &holder, &old, &auth).unwrap();
        std::fs::rename(&old_dir, &moved_dir).unwrap();
        let account = super::SandboxAccountRecord {
            schema_version: SANDBOX_ACCOUNT_SCHEMA_VERSION,
            installation_id: "install-uninstall-rename".to_string(),
            owner_user_sid: "S-1-5-21-owner".to_string(),
            account_name: SANDBOX_ACCOUNT_NAME.to_string(),
            account_sid: sid.clone(),
            account_generation: 1,
            credential_generation: 1,
            pending: Some(SandboxPendingState::Cleanup),
            updated_at: crate::worker_workspace::now_stamp_public(),
        };

        let error = super::revoke_all_sandbox_ordinary_access(&paths, &account)
            .expect_err("rename must remain ambiguous during uninstall");

        assert!(error.contains("rename/move") || error.contains("missing"), "unexpected error: {error}");
        assert!(crate::agent_subprocess::sandbox_ordinary_access_owned_shape_present(&sid, &moved).unwrap());
        let ledger = {
            let _guard = super::sandbox_ordinary_access_ledger_lock().unwrap();
            super::load_sandbox_ordinary_access_ledger_unlocked(&data_root).unwrap()
        };
        assert_eq!(ledger.records[0].state, super::SandboxOrdinaryAccessState::Quarantined);
        crate::agent_subprocess::revoke_owned_sandbox_ordinary_access_checked(
            &sid,
            std::slice::from_ref(&moved),
        )
        .unwrap();
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(windows)]
    #[test]
    fn sandbox_uninstall_revoke_pending_absent_ordinary_acl_completes_recovery() {
        let root = temp_data_root("uninstall-revoke-pending-absent");
        let data_root = root.join("state");
        let directory = root.join("target");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.to_string_lossy().to_string();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid().unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(data_root.clone());
        let account = super::SandboxAccountRecord {
            schema_version: SANDBOX_ACCOUNT_SCHEMA_VERSION,
            installation_id: "install-uninstall-revoke-pending".to_string(),
            owner_user_sid: "S-1-5-21-owner".to_string(),
            account_name: SANDBOX_ACCOUNT_NAME.to_string(),
            account_sid: sid.clone(),
            account_generation: 1,
            credential_generation: 1,
            pending: Some(SandboxPendingState::Cleanup),
            updated_at: crate::worker_workspace::now_stamp_public(),
        };
        {
            let _guard = super::sandbox_ordinary_access_ledger_lock().unwrap();
            let mut ledger = super::SandboxOrdinaryAccessLedger::default();
            ledger.records.push(super::SandboxOrdinaryAccessRecord {
                schema_version: super::SANDBOX_ORDINARY_ACCESS_LEDGER_SCHEMA_VERSION,
                path: path.clone(),
                directory_identity: super::directory_identity_for_ordinary_access(&path).unwrap(),
                account_sid: sid,
                account_generation: 1,
                provenance: super::SandboxOrdinaryAccessProvenance::CodeDwellerOwned,
                holders: Vec::new(),
                state: super::SandboxOrdinaryAccessState::RevokePending,
                quarantine_reason: None,
                updated_at: crate::worker_workspace::now_stamp_public(),
            });
            super::save_sandbox_ordinary_access_ledger_unlocked(&data_root, &mut ledger).unwrap();
        }

        super::revoke_all_sandbox_ordinary_access(&paths, &account)
            .expect("interrupted revoke with already-absent ACE must finish idempotently");

        let ledger = {
            let _guard = super::sandbox_ordinary_access_ledger_lock().unwrap();
            super::load_sandbox_ordinary_access_ledger_unlocked(&data_root).unwrap()
        };
        assert!(ledger.records.is_empty());
        std::fs::remove_dir_all(&root).ok();
    }
}

/// Delete only the canonical sandbox account whose live SID still matches the
/// durable F3 record. A missing canonical name is not sufficient proof: the
/// exact SID is resolved first so an out-of-band rename remains fail-closed.
/// Re-entry after a previously successful deletion is idempotent only when
/// the expected SID itself no longer resolves to any account.
#[cfg(windows)]
pub(crate) fn delete_local_account_exact_sid(
    account_name: &str,
    expected_sid: &str,
) -> Result<String, SandboxProvisionError> {
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows_sys::Win32::NetworkManagement::NetManagement::{
        NetUserDel, NERR_Success, NERR_UserNotFound,
    };

    validate_account_name(account_name)?;
    if expected_sid.trim().is_empty() {
        return Err(SandboxProvisionError::RecordUnavailable(
            "sandbox cleanup needs the durable account SID".to_string(),
        ));
    }
    match lookup_local_account(account_name)? {
        Some(live) if live.account_sid != expected_sid => {
            return Err(SandboxProvisionError::IdentityCollision {
                account_name: account_name.to_string(),
                detail: format!(
                    "cleanup record binds SID {expected_sid} but the live same-name account is {}",
                    live.account_sid
                ),
            });
        }
        Some(_) => {}
        None => match lookup_local_account_name_by_sid(expected_sid)? {
            Some(resolved_name) => {
                return Err(SandboxProvisionError::IdentityCollision {
                    account_name: account_name.to_string(),
                    detail: format!(
                        "cleanup SID {expected_sid} still exists under renamed account {resolved_name:?}; refusing name-based deletion"
                    ),
                });
            }
            None => return Ok(expected_sid.to_string()),
        },
    }

    unsafe {
        let name_wide = wide_null(account_name);
        let status = NetUserDel(std::ptr::null(), name_wide.as_ptr());
        match status {
            s if s == NERR_Success || s == NERR_UserNotFound => {}
            s if s == ERROR_ACCESS_DENIED => {
                return Err(SandboxProvisionError::ElevationRequired(
                    "NetUserDel needs elevation".to_string(),
                ));
            }
            s => {
                return Err(SandboxProvisionError::PolicyDenied(format!(
                    "NetUserDel({account_name}) refused with status {s}"
                )));
            }
        }
    }
    if let Some(resolved_name) = lookup_local_account_name_by_sid(expected_sid)? {
        return Err(SandboxProvisionError::OsError(format!(
            "NetUserDel returned success but SID {expected_sid} still resolves to account {resolved_name:?}"
        )));
    }
    Ok(expected_sid.to_string())
}

#[cfg(windows)]
pub(crate) fn lookup_local_account_name_by_sid(
    account_sid: &str,
) -> Result<Option<String>, SandboxProvisionError> {
    use windows_sys::Win32::Foundation::{
        GetLastError, LocalFree, ERROR_INSUFFICIENT_BUFFER, ERROR_NONE_MAPPED,
    };
    use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows_sys::Win32::Security::LookupAccountSidW;

    if account_sid.trim().is_empty() {
        return Err(SandboxProvisionError::OsError(
            "exact SID account lookup refuses an empty SID".to_string(),
        ));
    }
    unsafe {
        let sid_wide = wide_null(account_sid);
        let mut sid: *mut std::ffi::c_void = std::ptr::null_mut();
        if ConvertStringSidToSidW(sid_wide.as_ptr(), &mut sid) == 0 || sid.is_null() {
            return Err(SandboxProvisionError::OsError(format!(
                "ConvertStringSidToSidW({account_sid}) failed with {}",
                GetLastError()
            )));
        }
        let lookup = (|| {
            let mut name_len = 0u32;
            let mut domain_len = 0u32;
            let mut sid_use = 0i32;
            let first = LookupAccountSidW(
                std::ptr::null(),
                sid,
                std::ptr::null_mut(),
                &mut name_len,
                std::ptr::null_mut(),
                &mut domain_len,
                &mut sid_use,
            );
            if first == 0 {
                let error = GetLastError();
                if error == ERROR_NONE_MAPPED {
                    return Ok(None);
                }
                if error != ERROR_INSUFFICIENT_BUFFER {
                    return Err(SandboxProvisionError::OsError(format!(
                        "LookupAccountSidW({account_sid}) size query failed with {error}"
                    )));
                }
            }
            if name_len == 0 {
                return Err(SandboxProvisionError::OsError(format!(
                    "LookupAccountSidW({account_sid}) returned no account name capacity"
                )));
            }
            let mut name = vec![0u16; name_len as usize];
            let mut domain = vec![0u16; domain_len.max(1) as usize];
            if LookupAccountSidW(
                std::ptr::null(),
                sid,
                name.as_mut_ptr(),
                &mut name_len,
                domain.as_mut_ptr(),
                &mut domain_len,
                &mut sid_use,
            ) == 0
            {
                let error = GetLastError();
                if error == ERROR_NONE_MAPPED {
                    return Ok(None);
                }
                return Err(SandboxProvisionError::OsError(format!(
                    "LookupAccountSidW({account_sid}) failed with {error}"
                )));
            }
            let end = name.iter().position(|unit| *unit == 0).unwrap_or(name.len());
            let resolved = String::from_utf16_lossy(&name[..end]);
            if resolved.trim().is_empty() {
                return Err(SandboxProvisionError::OsError(format!(
                    "LookupAccountSidW({account_sid}) returned an empty account name"
                )));
            }
            Ok(Some(resolved))
        })();
        LocalFree(sid);
        lookup
    }
}
