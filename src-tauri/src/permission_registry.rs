//! User-facing permission vocabulary.
//!
//! This is the only registry of configurable permission and protected-boundary
//! metadata. Classifiers may retain finer telemetry, but settings and policy
//! decisions must use these keys.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::{fs, io};

pub const READ: &str = "read";
pub const SEARCH_LIST: &str = "search_list";
pub const WRITE: &str = "write";
pub const RUN: &str = "run";
pub const BROWSING: &str = "browsing";
pub const NETWORK_ACCESS: &str = "network_access";

pub const CODE_DWELLER_CONFIG: &str = "code_dweller_config";
pub const SOULS_BOOT: &str = "souls_boot";
pub const SESSIONS_AUDIT: &str = "sessions_audit";
pub const CREDENTIALS_SECRETS: &str = "credentials_secrets";

pub const HOST_PERSISTENCE: &str = "host_persistence";
pub const OS_DESTRUCTIVE: &str = "os_destructive";
pub const UNKNOWN_EXECUTION: &str = "unknown_execution";
pub const EXTERNAL_IRREVERSIBLE: &str = "external_irreversible";
pub const ARBITRARY_CODE_EVALUATION: &str = "arbitrary_code_evaluation";
pub const PERMISSION_CONTROL_MUTATION: &str = "permission_control_mutation";

/// Execution outside the configured containment boundary: running a command
/// under the normal signed-in Windows account instead of the dedicated
/// restricted-execution account.
///
/// This is a normal protected permission, not a one-off modal. It supports the
/// same authority sources as every other protected action — explicit user
/// approval, the configured permission boundary, allowlist/preapproval,
/// autonomous/FAFO semantics under the existing permission rules, and explicit
/// denial — precisely because containment bypass must never be reducible to
/// "a human has to click yes every time". See
/// [`crate::protected_boundary::is_hard_boundary_action_class`] for why it is
/// deliberately excluded from the never-pre-approvable hard boundaries.
pub const UNCONTAINED_EXECUTION: &str = "uncontained_execution";
/// FAFO-only executable gates. Neither grants permission to alter Code
/// Dweller's policy nor overrides the ordinary protected-path hard denies.
pub const FAFO_PROGRAM_APPROVAL: &str = "fafo_program_approval";
pub const FAFO_APPROVED_PROGRAM_RUN: &str = "fafo_approved_program_run";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionKind {
    Capability,
    ProtectedLocation,
    ProtectedAction,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionDefinition {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub kind: PermissionKind,
    pub valid_policies: &'static [&'static str],
}

const CAPABILITY_POLICIES: &[&str] = &[];
const LOCATION_POLICIES: &[&str] = &["always_allow", "read_only", "prompt", "always_deny"];
const ACTION_POLICIES: &[&str] = &["always_allow", "prompt", "always_deny"];

pub const CAPABILITIES: &[PermissionDefinition] = &[
    PermissionDefinition { key: READ, label: "Read local files", description: "Read local files, content, and state.", kind: PermissionKind::Capability, valid_policies: CAPABILITY_POLICIES },
    PermissionDefinition { key: SEARCH_LIST, label: "Search / list local files", description: "Search local content and list local files, indexes, and agents.", kind: PermissionKind::Capability, valid_policies: CAPABILITY_POLICIES },
    PermissionDefinition { key: WRITE, label: "Write local files", description: "Create, edit, move, delete, or otherwise change ordinary local state.", kind: PermissionKind::Capability, valid_policies: CAPABILITY_POLICIES },
    PermissionDefinition { key: RUN, label: "Run local tools", description: "Run recognized local programs and development tools. Protected or unresolved execution may still require review.", kind: PermissionKind::Capability, valid_policies: CAPABILITY_POLICIES },
    PermissionDefinition { key: BROWSING, label: "Browsing", description: "Search and interact with the web through browser tools.", kind: PermissionKind::Capability, valid_policies: CAPABILITY_POLICIES },
    PermissionDefinition { key: NETWORK_ACCESS, label: "Network access", description: "Use non-browser HTTP, APIs, git networking, and package downloads.", kind: PermissionKind::Capability, valid_policies: CAPABILITY_POLICIES },
];

pub const CAPABILITY_KEYS: &[&str] = &[READ, SEARCH_LIST, WRITE, RUN, BROWSING, NETWORK_ACCESS];
pub const PROTECTED_ACTION_KEYS: &[&str] = &[
    HOST_PERSISTENCE,
    OS_DESTRUCTIVE,
    UNKNOWN_EXECUTION,
    EXTERNAL_IRREVERSIBLE,
    ARBITRARY_CODE_EVALUATION,
    UNCONTAINED_EXECUTION,
    FAFO_PROGRAM_APPROVAL,
    FAFO_APPROVED_PROGRAM_RUN,
];

pub const PROTECTED_LOCATIONS: &[PermissionDefinition] = &[
    PermissionDefinition { key: CODE_DWELLER_CONFIG, label: "Code Dweller configuration", description: "Code Dweller-owned configuration files and roots.", kind: PermissionKind::ProtectedLocation, valid_policies: LOCATION_POLICIES },
    PermissionDefinition { key: SOULS_BOOT, label: "Souls & boot files", description: "Soul definitions and Code Dweller boot files.", kind: PermissionKind::ProtectedLocation, valid_policies: LOCATION_POLICIES },
    PermissionDefinition { key: SESSIONS_AUDIT, label: "Sessions & audit history", description: "Sessions, action history, and tamper-evident logs.", kind: PermissionKind::ProtectedLocation, valid_policies: LOCATION_POLICIES },
    PermissionDefinition { key: CREDENTIALS_SECRETS, label: "Credentials & secrets", description: "Known credential stores, authentication material, vaults, and tokens.", kind: PermissionKind::ProtectedLocation, valid_policies: LOCATION_POLICIES },
];

pub const PROTECTED_ACTIONS: &[PermissionDefinition] = &[
    PermissionDefinition { key: HOST_PERSISTENCE, label: "Host persistence", description: "Scheduled tasks, services, startup entries, and similar persistence.", kind: PermissionKind::ProtectedAction, valid_policies: ACTION_POLICIES },
    PermissionDefinition { key: OS_DESTRUCTIVE, label: "OS-destructive operations", description: "Disk, machine, ownership, or ACL operations that can broadly damage the host.", kind: PermissionKind::ProtectedAction, valid_policies: ACTION_POLICIES },
    PermissionDefinition { key: UNKNOWN_EXECUTION, label: "Unknown / opaque execution", description: "Execution whose effects Code Dweller genuinely cannot determine.", kind: PermissionKind::ProtectedAction, valid_policies: ACTION_POLICIES },
    PermissionDefinition { key: EXTERNAL_IRREVERSIBLE, label: "External irreversible actions", description: "Submissions, messages, purchases, transfers, and other external commitments.", kind: PermissionKind::ProtectedAction, valid_policies: ACTION_POLICIES },
    PermissionDefinition { key: ARBITRARY_CODE_EVALUATION, label: "Arbitrary code evaluation", description: "Evaluate arbitrary code in a browser or debug target.", kind: PermissionKind::ProtectedAction, valid_policies: ACTION_POLICIES },
    PermissionDefinition { key: UNCONTAINED_EXECUTION, label: "Uncontained host execution", description: "Run a command under the normal signed-in Windows account when restricted execution (containment) is unavailable or off.", kind: PermissionKind::ProtectedAction, valid_policies: ACTION_POLICIES },
    PermissionDefinition { key: FAFO_PROGRAM_APPROVAL, label: "FAFO · Approve new programs", description: "In FAFO, approve a newly discovered executable or an on-demand verified Code Dweller language-server installation automatically, ask, or deny. This does not authorize unrelated software installs or bypass network permissions.", kind: PermissionKind::ProtectedAction, valid_policies: ACTION_POLICIES },
    PermissionDefinition { key: FAFO_APPROVED_PROGRAM_RUN, label: "FAFO · Run approved programs", description: "When an already approved executable was rebuilt or changed in FAFO: run the current verified bytes without a second approval, request reapproval, or deny. Launch still verifies exact bytes and all independent permission boundaries.", kind: PermissionKind::ProtectedAction, valid_policies: ACTION_POLICIES },
];

pub fn capability(key: &str) -> Option<&'static PermissionDefinition> {
    CAPABILITIES.iter().find(|definition| definition.key == key)
}

pub fn protected(key: &str) -> Option<&'static PermissionDefinition> {
    PROTECTED_LOCATIONS
        .iter()
        .chain(PROTECTED_ACTIONS)
        .find(|definition| definition.key == key)
}

pub fn is_protected_action(key: &str) -> bool {
    PROTECTED_ACTIONS.iter().any(|definition| definition.key == key)
}

/// Conservative migration from the former duplicated action taxonomy.
pub fn migrate_legacy_capability(key: &str) -> Option<&'static str> {
    match key {
        READ | SEARCH_LIST | WRITE | RUN | BROWSING | NETWORK_ACCESS => Some(match key {
            READ => READ, SEARCH_LIST => SEARCH_LIST, WRITE => WRITE, RUN => RUN,
            BROWSING => BROWSING, _ => NETWORK_ACCESS,
        }),
        "action:read-file" | "action:read-agent" => Some(READ),
        "action:knowledge-query" => Some(SEARCH_LIST),
        "action:write-file" | "action:knowledge-write" | "action:reversible-local"
        | "action:destructive-local" => Some(WRITE),
        "action:browser-read" | "action:browser-act" | "action:debug-read" | "action:debug-act" => Some(BROWSING),
        "action:network-access" => Some(NETWORK_ACCESS),
        _ => None,
    }
}

pub fn migrate_legacy_protected_action(key: &str) -> Option<&'static str> {
    match key {
        "action:host-destructive" => Some(OS_DESTRUCTIVE),
        "action:host-persistence" => Some(HOST_PERSISTENCE),
        "action:unknown-effect" => Some(UNKNOWN_EXECUTION),
        "action:browser-submit" | "action:external-irreversible" => Some(EXTERNAL_IRREVERSIBLE),
        "action:debug-eval" => Some(ARBITRARY_CODE_EVALUATION),
        _ => None,
    }
}

/// Standing grants are authority, so only one-to-one legacy classes migrate.
/// Browser/debug classes are intentionally omitted because each old split
/// class would expand to the combined Browsing capability.
pub fn migrate_legacy_standing(key: &str) -> Option<&'static str> {
    match key {
        READ => Some(READ),
        SEARCH_LIST => Some(SEARCH_LIST),
        WRITE => Some(WRITE),
        NETWORK_ACCESS => Some(NETWORK_ACCESS),
        "action:read-file" | "action:read-agent" => Some(READ),
        "action:knowledge-query" => Some(SEARCH_LIST),
        "action:write-file" | "action:knowledge-write" | "action:reversible-local"
        | "action:destructive-local" => Some(WRITE),
        "action:network-access" => Some(NETWORK_ACCESS),
        _ => None,
    }
}

/// Translate old autonomous grants without broadening authority when several
/// old switches collapse into one. A merged capability is granted only when
/// every old authority it subsumes was granted.
pub fn migrate_preapprovals(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let old: HashSet<String> = values.into_iter().collect();
    let mut next = Vec::new();
    for key in CAPABILITY_KEYS {
        if old.contains(*key) {
            next.push((*key).to_string());
        }
    }
    let all = |keys: &[&str]| keys.iter().all(|key| old.contains(*key));
    if !next.iter().any(|key| key == READ)
        && all(&["action:read-file", "action:read-agent"])
    { next.push(READ.to_string()); }
    if !next.iter().any(|key| key == SEARCH_LIST)
        && all(&["action:read-file", "action:knowledge-query"])
    { next.push(SEARCH_LIST.to_string()); }
    if !next.iter().any(|key| key == WRITE)
        && all(&[
            "action:reversible-local", "action:destructive-local", "action:write-file",
            "action:knowledge-write",
        ])
    { next.push(WRITE.to_string()); }
    if !next.iter().any(|key| key == BROWSING)
        && all(&[
            "action:browser-read", "action:browser-act", "action:debug-read", "action:debug-act",
        ])
    { next.push(BROWSING.to_string()); }
    if !next.iter().any(|key| key == NETWORK_ACCESS) && old.contains("action:network-access") {
        next.push(NETWORK_ACCESS.to_string());
    }
    next.sort();
    next.dedup();
    next
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PreApprovalFile {
    pre_approved: Vec<String>,
}

fn read_preapprovals(path: &Path) -> Result<Vec<String>, String> {
    let body = match fs::read_to_string(path) {
        Ok(body) => body,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && matches!(
                    fs::symlink_metadata(path),
                    Err(missing) if missing.kind() == io::ErrorKind::NotFound
                ) =>
        {
            return Ok(Vec::new());
        }
        Err(error) => return Err(format!("read preapproval: {error}")),
    };
    serde_json::from_str::<PreApprovalFile>(&body)
        .map(|file| file.pre_approved)
        .map_err(|error| format!("parse preapproval: {error}"))
}

pub fn load_preapprovals(path: &Path) -> Result<Vec<String>, String> {
    let original = read_preapprovals(path)?;
    let migrated = migrate_preapprovals(original.clone());
    if migrated != original {
        save_preapprovals(path, &migrated)?;
    }
    Ok(migrated)
}

pub fn save_preapprovals(path: &Path, pre_approved: &[String]) -> Result<(), String> {
    // Validate before creating temp output so setters and migrations cannot
    // overwrite corrupt or unreadable persisted state.
    read_preapprovals(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("create preapproval dir: {error}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(
        &tmp,
        serde_json::to_vec_pretty(&PreApprovalFile { pre_approved: pre_approved.to_vec() })
            .map_err(|error| format!("serialize preapproval: {error}"))?,
    ).map_err(|error| format!("write preapproval: {error}"))?;
    fs::rename(&tmp, path).map_err(|error| format!("commit preapproval: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preapproval_missing_file_is_empty_without_creating_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("autonomous-preapproval.json");
        assert_eq!(load_preapprovals(&path).unwrap(), Vec::<String>::new());
        assert!(!path.exists());
        assert!(!path.with_extension("json.tmp").exists());
    }

    #[test]
    fn preapproval_current_file_loads_without_rewriting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("autonomous-preapproval.json");
        let bytes = br#"{ "preApproved": ["read", "run", "write"] }"#;
        fs::write(&path, bytes).unwrap();
        assert_eq!(load_preapprovals(&path).unwrap(), vec!["read", "run", "write"]);
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn preapproval_valid_legacy_file_migrates_after_parsing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("autonomous-preapproval.json");
        fs::write(
            &path,
            br#"{"preApproved":["action:browser-read","action:browser-act","action:debug-read","action:debug-act","action:network-access"]}"#,
        )
        .unwrap();
        assert_eq!(
            load_preapprovals(&path).unwrap(),
            vec!["browsing", "network_access"]
        );
        let bytes = fs::read(&path).unwrap();
        let stored: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            stored,
            serde_json::json!({"preApproved": ["browsing", "network_access"]})
        );
        assert_eq!(load_preapprovals(&path).unwrap(), vec!["browsing", "network_access"]);
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn preapproval_malformed_files_error_without_migration_or_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("autonomous-preapproval.json");
        for bytes in [
            b"".as_slice(),
            b"{",
            b"{}",
            br#"{"preApproved":null}"#,
            br#"{"preApproved":[true]}"#,
            br#"{"preApproved":["action:network-access"]} trailing-corruption"#,
        ] {
            fs::write(&path, bytes).unwrap();
            assert!(load_preapprovals(&path)
                .unwrap_err()
                .starts_with("parse preapproval:"));
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert!(!path.with_extension("json.tmp").exists());
        }
    }

    #[test]
    fn preapproval_unreadable_path_errors_instead_of_becoming_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("autonomous-preapproval.json");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("evidence"), b"preserve").unwrap();
        assert!(load_preapprovals(&path)
            .unwrap_err()
            .starts_with("read preapproval:"));
        assert!(save_preapprovals(&path, &["read".to_string()])
            .unwrap_err()
            .starts_with("read preapproval:"));
        assert_eq!(fs::read(path.join("evidence")).unwrap(), b"preserve");
        assert!(!path.with_extension("json.tmp").exists());
    }

    #[test]
    fn preapproval_invalid_utf8_errors_and_cannot_be_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("autonomous-preapproval.json");
        let bytes = [0xff, 0xfe];
        fs::write(&path, bytes).unwrap();
        assert!(load_preapprovals(&path)
            .unwrap_err()
            .starts_with("read preapproval:"));
        assert!(save_preapprovals(&path, &["read".to_string()])
            .unwrap_err()
            .starts_with("read preapproval:"));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(!path.with_extension("json.tmp").exists());
    }

    #[test]
    fn preapproval_save_refuses_corruption_before_touching_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("autonomous-preapproval.json");
        let bytes = br#"{"preApproved":["action:network-access"]"#;
        fs::write(&path, bytes).unwrap();
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, b"existing temp evidence").unwrap();
        assert!(save_preapprovals(&path, &["run".to_string()])
            .unwrap_err()
            .starts_with("parse preapproval:"));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read(&tmp).unwrap(), b"existing temp evidence");
    }

    #[test]
    fn preapproval_ordinary_save_creates_and_updates_valid_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config/autonomous-preapproval.json");
        save_preapprovals(&path, &["read".to_string()]).unwrap();
        assert_eq!(load_preapprovals(&path).unwrap(), vec!["read"]);
        save_preapprovals(&path, &["run".to_string(), "write".to_string()]).unwrap();
        assert_eq!(load_preapprovals(&path).unwrap(), vec!["run", "write"]);
    }

    #[test]
    fn registry_keys_are_unique_and_action_policies_have_no_read_only() {
        let definitions = CAPABILITIES.iter().chain(PROTECTED_LOCATIONS).chain(PROTECTED_ACTIONS);
        let mut keys = HashSet::new();
        for definition in definitions {
            assert!(keys.insert(definition.key), "duplicate permission key {}", definition.key);
            if definition.kind == PermissionKind::ProtectedAction {
                assert!(!definition.valid_policies.contains(&"read_only"));
            }
        }
    }

    #[test]
    fn capability_registry_exposes_run_once_in_required_order() {
        let keys = CAPABILITIES.iter().map(|definition| definition.key).collect::<Vec<_>>();
        let labels = CAPABILITIES.iter().map(|definition| definition.label).collect::<Vec<_>>();
        assert_eq!(keys, vec![READ, SEARCH_LIST, WRITE, RUN, BROWSING, NETWORK_ACCESS]);
        assert_eq!(CAPABILITY_KEYS, &[READ, SEARCH_LIST, WRITE, RUN, BROWSING, NETWORK_ACCESS]);
        assert_eq!(labels, vec![
            "Read local files",
            "Search / list local files",
            "Write local files",
            "Run local tools",
            "Browsing",
            "Network access",
        ]);
        assert_eq!(keys.iter().filter(|key| **key == RUN).count(), 1);
    }

    #[test]
    fn write_authority_never_migrates_into_run() {
        assert_eq!(migrate_legacy_capability(WRITE), Some(WRITE));
        assert_eq!(migrate_legacy_standing(WRITE), Some(WRITE));

        let current_write = migrate_preapprovals(vec![WRITE.to_string()]);
        assert!(current_write.contains(&WRITE.to_string()));
        assert!(!current_write.contains(&RUN.to_string()));

        let legacy_write = migrate_preapprovals([
            "action:reversible-local",
            "action:destructive-local",
            "action:write-file",
            "action:knowledge-write",
        ].into_iter().map(str::to_string));
        assert!(legacy_write.contains(&WRITE.to_string()));
        assert!(!legacy_write.contains(&RUN.to_string()));
        assert_ne!(migrate_legacy_standing("action:write-file"), Some(RUN));
    }
    #[test]
    fn merged_preapproval_migration_never_uses_a_partial_old_allow() {
        assert!(migrate_preapprovals(vec!["action:browser-read".to_string()]).is_empty());
        let browsing = migrate_preapprovals([
            "action:browser-read", "action:browser-act", "action:debug-read", "action:debug-act",
        ].into_iter().map(str::to_string));
        assert_eq!(browsing, vec![BROWSING.to_string()]);
        assert_eq!(migrate_legacy_standing("action:write-file"), Some(WRITE));
        assert_eq!(migrate_legacy_standing("action:browser-read"), None);
    }
}
