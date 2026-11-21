//! Host-owned global native server source preferences. Preferences never grant
//! execution; the Flint capability airlock and RUN broker remain authoritative.

use super::{install_failed, invalid, managed_components_ready, system, SystemServerStatus};
use flint_core::CanonicalProjectIdentity;
use flint_symbols::{LanguageKey, SymbolError, SymbolErrorCode};
use serde::{Deserialize, Serialize};
use std::{fs::{self, File}, io::Read, path::{Path, PathBuf}};

const MAX_CHOICE_BYTES: usize = 8192;

/// Global choice for direct native Rust Analyzer and gopls servers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServerChoice {
    Auto,
    Managed,
    Explicit {
        executable: PathBuf,
        #[serde(rename = "expectedSha256")]
        expected_sha256: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LegacyStoredChoices {
    schema_version: u32,
    rust: ServerChoice,
    go: ServerChoice,
}

fn settings_path(state_root: &Path) -> PathBuf {
    state_root.join("symbols").join("native-server-choices-v1.json")
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn explicit_drift(message: impl Into<String>) -> SymbolError {
    // Managed-component repair is NOT the remedy for an operator-selected
    // system executable. Deliberately omit RepairSymbolComponent steering.
    SymbolError::new(SymbolErrorCode::ComponentDrift, message)
}

pub(super) fn read_legacy_choices(
    state_root: &Path,
) -> Result<Option<(ServerChoice, ServerChoice)>, SymbolError> {
    let path = settings_path(state_root);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(install_failed(format!("read native server choices: {error}"))),
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > MAX_CHOICE_BYTES as u64 {
        return Err(invalid("native server choices must be a regular bounded file"));
    }
    let mut bytes = Vec::new();
    File::open(&path)
        .and_then(|file| file.take((MAX_CHOICE_BYTES + 1) as u64).read_to_end(&mut bytes))
        .map_err(|error| install_failed(format!("read native server choices: {error}")))?;
    if bytes.len() > MAX_CHOICE_BYTES {
        return Err(invalid("native server choices exceed size limit"));
    }
    let settings: LegacyStoredChoices = serde_json::from_slice(&bytes)
        .map_err(|error| invalid(format!("invalid native server choices: {error}")))?;
    if settings.schema_version != 1 {
        return Err(invalid("unsupported native server choices schema version"));
    }
    for choice in [&settings.rust, &settings.go] {
        if let ServerChoice::Explicit { executable, expected_sha256 } = choice {
            if !executable.is_absolute() || !valid_sha256(expected_sha256) {
                return Err(invalid("native server choices contain an invalid executable or SHA-256"));
            }
        }
    }
    Ok(Some((settings.rust, settings.go)))
}

/// Return persisted UI-safe metadata; absent settings default to Auto.
pub fn server_choice(state_root: &Path, language: LanguageKey) -> Result<ServerChoice, SymbolError> {
    if !matches!(language, LanguageKey::Rust | LanguageKey::Go) {
        return Err(invalid("native server choice supports only Rust and Go"));
    }
    Ok(match super::source::read_language_source_mode(state_root, language)? {
        super::source::LanguageSourceMode::Auto | super::source::LanguageSourceMode::Custom { .. } => ServerChoice::Auto,
        super::source::LanguageSourceMode::Managed => ServerChoice::Managed,
        super::source::LanguageSourceMode::Explicit { executable, expected_sha256 } => {
            ServerChoice::Explicit { executable, expected_sha256 }
        }
    })
}

/// Read-only explicit path preview. The actual project boundary is checked
/// during resolution because this global preference has no project scope.
pub fn preview_explicit_server(
    state_root: &Path,
    language: LanguageKey,
    executable: &Path,
) -> Result<SystemServerStatus, SymbolError> {
    let server = system::verify_explicit(state_root, language, executable, None)
        .ok_or_else(|| invalid("explicit server must be a direct native Rust Analyzer/gopls executable outside the project, WindowsApps and managed component store, without symlinks or wrappers"))?;
    Ok(SystemServerStatus {
        executable: server.executable, sha256: server.sha256,
        version: None, source: "system-explicit",
    })
}

/// Validate and atomically save a global source selection. Explicit bytes must
/// match the reviewed SHA-256 before the preference is persisted.
pub fn set_server_choice(
    state_root: &Path, language: LanguageKey, choice: ServerChoice,
) -> Result<ServerChoice, SymbolError> {
    if !matches!(language, LanguageKey::Rust | LanguageKey::Go) {
        return Err(invalid("native server choice supports only Rust and Go"));
    }
    let mode = match choice {
        ServerChoice::Auto => super::source::LanguageSourceMode::Auto,
        ServerChoice::Managed => super::source::LanguageSourceMode::Managed,
        ServerChoice::Explicit { executable, expected_sha256 } => {
            super::source::LanguageSourceMode::Explicit { executable, expected_sha256 }
        }
    };
    match super::source::set_language_source_mode(state_root, language, mode)? {
        super::source::LanguageSourceMode::Auto => Ok(ServerChoice::Auto),
        super::source::LanguageSourceMode::Managed => Ok(ServerChoice::Managed),
        super::source::LanguageSourceMode::Explicit { executable, expected_sha256 } => {
            Ok(ServerChoice::Explicit { executable, expected_sha256 })
        }
        super::source::LanguageSourceMode::Custom { .. } => unreachable!("native choices cannot set Custom"),
    }
}

/// Some means use verified native system source; None means use/provision
/// managed. A drifted Explicit choice is an error, NEVER managed fallback.
pub fn system_server_status_for_state(
    state_root: &Path, project: &CanonicalProjectIdentity, language: LanguageKey,
) -> Result<Option<SystemServerStatus>, SymbolError> {
    if !matches!(language, LanguageKey::Rust | LanguageKey::Go) { return Ok(None); }
    match super::source::read_language_source_mode(state_root, language)? {
        super::source::LanguageSourceMode::Managed | super::source::LanguageSourceMode::Custom { .. } => Ok(None),
        super::source::LanguageSourceMode::Auto => {
            // This status is also consumed by provisioning callers. Hide
            // PATH candidates while the verified managed closure is ready.
            if managed_components_ready(state_root, language) {
                return Ok(None);
            }
            Ok(system::discover(project, language).map(|server| SystemServerStatus {
                executable: server.executable, sha256: server.sha256,
                version: None, source: "system-path",
            }))
        }
        super::source::LanguageSourceMode::Explicit { executable, expected_sha256 } => {
            let server = system::verify_explicit(state_root, language, &executable, Some(project))
                .ok_or_else(|| explicit_drift("explicit server missing, outside reviewed native-server class, or inside project"))?;
            if server.sha256 != expected_sha256 {
                return Err(explicit_drift("explicit server bytes changed after selection; re-review required"));
            }
            Ok(Some(SystemServerStatus {
                executable: server.executable, sha256: server.sha256,
                version: None, source: "system-explicit",
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flint_symbols::project::identity_for;

    fn fixture_bytes() -> Vec<u8> {
        let mut bytes = vec![0u8; 128];
        #[cfg(windows)]
        {
            bytes[..2].copy_from_slice(b"MZ");
            bytes[60..64].copy_from_slice(&64u32.to_le_bytes());
            bytes[64..68].copy_from_slice(b"PE\0\0");
            bytes[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
        }
        #[cfg(not(windows))]
        {
            bytes[..4].copy_from_slice(b"\x7fELF");
            bytes[4] = 2;
            bytes[5] = 1;
            bytes[18..20].copy_from_slice(
                &(if cfg!(target_arch = "aarch64") { 0xb7u16 } else { 0x3eu16 }).to_le_bytes()
            );
        }
        bytes
    }

    fn fixture(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, fixture_bytes()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn server_leaf(language: LanguageKey) -> &'static str {
        match language {
            LanguageKey::Rust => if cfg!(windows) { "rust-analyzer.exe" } else { "rust-analyzer" },
            _ => if cfg!(windows) { "gopls.exe" } else { "gopls" },
        }
    }

    fn write_legacy_choices(root: &Path, rust: serde_json::Value, go: serde_json::Value) {
        let path = settings_path(root);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::json!({
            "schemaVersion": 1,
            "rust": rust,
            "go": go,
        }).to_string()).unwrap();
    }

    fn legacy_explicit(path: &Path, digest: &str) -> serde_json::Value {
        serde_json::json!({
            "mode": "explicit",
            "executable": path,
            "expectedSha256": digest,
        })
    }

    fn write_v1_source_modes(root: &Path, rust: serde_json::Value, go: serde_json::Value) {
        let path = root.join("symbols/language-source-modes-v1.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::json!({
            "schemaVersion": 1,
            "rust": rust,
            "go": go,
            "python": { "mode": "auto" },
            "typescript": { "mode": "auto" },
        }).to_string()).unwrap();
    }

    #[test]
    fn global_choices_default_to_auto_and_roundtrip_independently() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(server_choice(root.path(), LanguageKey::Rust).unwrap(), ServerChoice::Auto);
        assert!(!settings_path(root.path()).exists());
        set_server_choice(root.path(), LanguageKey::Rust, ServerChoice::Managed).unwrap();
        assert_eq!(server_choice(root.path(), LanguageKey::Rust).unwrap(), ServerChoice::Managed);
        assert_eq!(server_choice(root.path(), LanguageKey::Go).unwrap(), ServerChoice::Auto);
        set_server_choice(root.path(), LanguageKey::Go, ServerChoice::Managed).unwrap();
        set_server_choice(root.path(), LanguageKey::Rust, ServerChoice::Auto).unwrap();
        assert_eq!(server_choice(root.path(), LanguageKey::Rust).unwrap(), ServerChoice::Auto);
        assert_eq!(server_choice(root.path(), LanguageKey::Go).unwrap(), ServerChoice::Managed);
        assert!(server_choice(root.path(), LanguageKey::Python).is_err());
        assert!(set_server_choice(root.path(), LanguageKey::TypeScript, ServerChoice::Managed).is_err());
    }

    #[test]
    fn exact_explicit_digest_and_project_containment_are_rechecked_on_resolve() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let identity = identity_for(&project.canonicalize().unwrap());
        let server = root.path().join("installed").join(server_leaf(LanguageKey::Go));
        fixture(&server);
        let preview = preview_explicit_server(root.path(), LanguageKey::Go, &server).unwrap();
        assert_eq!(preview.source, "system-explicit");
        assert!(set_server_choice(
            root.path(), LanguageKey::Go,
            ServerChoice::Explicit { executable: server.clone(), expected_sha256: "a".repeat(64) },
        ).is_err());
        assert_eq!(server_choice(root.path(), LanguageKey::Go).unwrap(), ServerChoice::Auto);
        let chosen = set_server_choice(
            root.path(), LanguageKey::Go,
            ServerChoice::Explicit {
                executable: server.clone(), expected_sha256: preview.sha256.clone(),
            },
        ).unwrap();
        let ServerChoice::Explicit { executable, expected_sha256 } = chosen else { panic!("not explicit"); };
        assert_eq!(executable.canonicalize().unwrap(), server.canonicalize().unwrap());
        assert_eq!(expected_sha256, preview.sha256);
        assert_eq!(
            system_server_status_for_state(root.path(), &identity, LanguageKey::Go)
                .unwrap().unwrap().sha256,
            preview.sha256
        );
        let mut altered = fixture_bytes();
        altered.push(b'X');
        fs::write(&server, altered).unwrap();
        assert!(system_server_status_for_state(root.path(), &identity, LanguageKey::Go).is_err());
        assert!(matches!(server_choice(root.path(), LanguageKey::Go).unwrap(), ServerChoice::Explicit { .. }));
        // No replacement managed or PATH executable is silently substituted.
    }

    #[test]
    fn explicit_source_cannot_relabel_a_managed_component_as_system() {
        let root = tempfile::tempdir().unwrap();
        let server = root.path().join("symbols/components/rust-analyzer/2026-08-10.1/windows-x86_64")
            .join(server_leaf(LanguageKey::Rust));
        fixture(&server);
        let result = super::super::source::set_language_source_mode(
            root.path(), LanguageKey::Rust,
            super::super::source::LanguageSourceMode::Explicit {
                executable: server,
                expected_sha256: flint_symbols::sha256_hex(&fixture_bytes()),
            },
        );
        assert!(result.is_err(), "a managed component cannot be selected as a system server");
        assert_eq!(server_choice(root.path(), LanguageKey::Rust).unwrap(), ServerChoice::Auto);
    }

    #[test]
    fn global_explicit_override_does_not_grant_project_owned_executable() {
        let root = tempfile::tempdir().unwrap();
        let server = root.path().join("project").join(server_leaf(LanguageKey::Rust));
        fixture(&server);
        let preview = preview_explicit_server(root.path(), LanguageKey::Rust, &server).unwrap();
        set_server_choice(root.path(), LanguageKey::Rust, ServerChoice::Explicit {
            executable: server, expected_sha256: preview.sha256,
        }).unwrap();
        let project = root.path().join("project");
        let identity = identity_for(&project.canonicalize().unwrap());
        assert!(system_server_status_for_state(root.path(), &identity, LanguageKey::Rust).is_err());
    }

    #[test]
    fn invalid_or_oversized_persisted_choices_fail_without_rewriting() {
        let root = tempfile::tempdir().unwrap();
        let path = settings_path(root.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{not json").unwrap();
        assert!(server_choice(root.path(), LanguageKey::Go).is_err());
        assert!(set_server_choice(root.path(), LanguageKey::Go, ServerChoice::Managed).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{not json");
        fs::write(&path, vec![b'x'; MAX_CHOICE_BYTES + 1]).unwrap();
        assert!(server_choice(root.path(), LanguageKey::Rust).is_err());
    }

    #[tokio::test]
    async fn session_resolution_uses_explicit_source_and_fails_closed_after_drift() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let identity = identity_for(&project.canonicalize().unwrap());
        let server = root.path().join("external").join(server_leaf(LanguageKey::Rust));
        fixture(&server);
        let preview = preview_explicit_server(root.path(), LanguageKey::Rust, &server).unwrap();
        set_server_choice(root.path(), LanguageKey::Rust, ServerChoice::Explicit {
            executable: server.clone(), expected_sha256: preview.sha256.clone(),
        }).unwrap();
        let config = super::super::resolve_session(root.path(), None, &identity, LanguageKey::Rust)
            .await.unwrap();
        assert_eq!(config.server_identity.component_id, "rust-analyzer");
        assert_eq!(config.server_identity.version, "unknown");
        assert_eq!(config.server_identity.entrypoint_sha256, preview.sha256);
        assert_eq!(config.catalog_version, format!("system-explicit-sha256:{}", preview.sha256));
        assert_eq!(config.process.executable.canonicalize().unwrap(), server.canonicalize().unwrap());
        assert!(config.initial_gaps.contains(&"system_server_version_unverified".into()));
        fs::write(&server, b"new unsupported executable").unwrap();
        let error = super::super::resolve_session(root.path(), None, &identity, LanguageKey::Rust)
            .await.unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
    }

    #[test]
    fn explicit_native_validation_rejects_role_mismatch_and_windowsapps() {
        let root = tempfile::tempdir().unwrap();
        let program = root.path().join("WindowsApps").join(server_leaf(LanguageKey::Go));
        fixture(&program);
        assert!(preview_explicit_server(root.path(), LanguageKey::Go, &program).is_err());
        let program = root.path().join("custom").join(server_leaf(LanguageKey::Go));
        fixture(&program);
        assert!(preview_explicit_server(root.path(), LanguageKey::Rust, &program).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let aliased = root.path().join(server_leaf(LanguageKey::Go));
            symlink(&program, &aliased).unwrap();
            assert!(preview_explicit_server(root.path(), LanguageKey::Go, &aliased).is_err());
        }
    }

    #[tokio::test]
    async fn migrates_legacy_explicit_identity_and_resolver_rejects_drift() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let identity = identity_for(&project.canonicalize().unwrap());
        let server = root.path().join("external").join(server_leaf(LanguageKey::Go));
        fixture(&server);
        let preview = preview_explicit_server(root.path(), LanguageKey::Go, &server).unwrap();
        write_legacy_choices(root.path(), serde_json::json!({ "mode": "auto" }), legacy_explicit(&preview.executable, &preview.sha256));

        let selected = super::super::source::language_source_mode(root.path(), LanguageKey::Go).unwrap();
        assert_eq!(serde_json::to_value(selected).unwrap(), serde_json::json!({
            "mode": "explicit",
            "executable": preview.executable,
            "expectedSha256": preview.sha256,
        }));

        fs::write(&server, b"changed after migration").unwrap();
        let error = super::super::resolve_session(root.path(), None, &identity, LanguageKey::Go)
            .await.unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ComponentDrift);
    }

    #[test]
    fn selected_source_verification_is_read_only_for_migrated_explicit() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let identity = identity_for(&project.canonicalize().unwrap());
        let state = root.path().join("state");
        let server = root.path().join("external").join(server_leaf(LanguageKey::Rust));
        fixture(&server);
        let preview = preview_explicit_server(&state, LanguageKey::Rust, &server).unwrap();
        write_legacy_choices(&state, legacy_explicit(&preview.executable, &preview.sha256), serde_json::json!({ "mode": "auto" }));

        let selected = super::super::verify_selected_source(&state, None, &identity, LanguageKey::Rust).unwrap();
        assert!(matches!(selected.mode, super::super::LanguageSourceMode::Explicit { .. }));
        assert!(matches!(selected.source, super::super::SelectedSourceKind::System(ref status)
            if status.source == "system-explicit" && status.sha256 == preview.sha256));
        assert!(!state.join("symbols/language-source-modes-v1.json").exists());
        assert!(!state.join("symbols/language-source-selections-v2.json").exists());
        assert!(!state.join("symbols/process-state").exists());
    }

    #[tokio::test]
    async fn v1_source_choice_merge_preserves_legacy_effective_selection() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let identity = identity_for(&project.canonicalize().unwrap());
        let rust_server = root.path().join("rust").join(server_leaf(LanguageKey::Rust));
        let go_server = root.path().join("go").join(server_leaf(LanguageKey::Go));
        fixture(&rust_server);
        fixture(&go_server);
        let rust = preview_explicit_server(root.path(), LanguageKey::Rust, &rust_server).unwrap();
        let go = preview_explicit_server(root.path(), LanguageKey::Go, &go_server).unwrap();
        write_legacy_choices(root.path(), legacy_explicit(&rust.executable, &rust.sha256), legacy_explicit(&go.executable, &go.sha256));
        write_v1_source_modes(root.path(), serde_json::json!({ "mode": "managed" }), serde_json::json!({ "mode": "auto" }));

        let selected = super::super::resolve_session(root.path(), None, &identity, LanguageKey::Rust)
            .await.unwrap();
        assert_eq!(selected.process.executable, rust.executable);
        assert_eq!(serde_json::to_value(super::super::source::language_source_mode(root.path(), LanguageKey::Go).unwrap()).unwrap(),
            serde_json::json!({ "mode": "explicit", "executable": go.executable, "expectedSha256": go.sha256 }));
        let original: serde_json::Value = serde_json::from_slice(&fs::read(root.path().join("symbols/language-source-modes-v1.json")).unwrap()).unwrap();
        assert_eq!(original["schemaVersion"], 1);
        let migrated: serde_json::Value = serde_json::from_slice(&fs::read(root.path().join("symbols/language-source-selections-v2.json")).unwrap()).unwrap();
        assert_eq!(migrated["schemaVersion"], 2);
        assert_eq!(migrated["migratedFromV1"]["rust"]["mode"], "managed");
    }

    #[test]
    fn writes_after_migration_ignore_stale_legacy_file() {
        let root = tempfile::tempdir().unwrap();
        write_legacy_choices(root.path(), serde_json::json!({ "mode": "auto" }), serde_json::json!({ "mode": "managed" }));
        super::super::source::set_language_source_mode(
            root.path(), LanguageKey::Go, super::super::source::LanguageSourceMode::Auto,
        ).unwrap();
        let stale = root.path().join("stale").join(server_leaf(LanguageKey::Go));
        write_legacy_choices(root.path(), serde_json::json!({ "mode": "auto" }), legacy_explicit(&stale, &"c".repeat(64)));

        assert_eq!(server_choice(root.path(), LanguageKey::Go).unwrap(), ServerChoice::Auto);
        assert_eq!(super::super::source::language_source_mode(root.path(), LanguageKey::Go).unwrap(),
            super::super::source::LanguageSourceMode::Auto);
    }
}
