//! Persisted source modes for the four supported language servers.
//!
//! Custom mode names a verified catalog identity, never an executable. The
//! caller still has to install every selected component before resolution can
//! start a server.

use super::{invalid, missing, native_symbol_target, validate_custom_catalog};
use flint_symbols::{parse_catalog, sha256_hex, LanguageKey, SymbolError, SymbolErrorCode};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{atomic::{AtomicU64, Ordering}, LazyLock, Mutex};

const SOURCE_MODE_SCHEMA_VERSION: u32 = 2;
const MAX_SOURCE_MODE_BYTES: usize = 16 * 1024;
const MAX_CATALOG_BYTES: u64 = 16 * 1024 * 1024;

static SOURCE_MODE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum LanguageSourceMode {
    Auto,
    /// Use only the Code Dweller/Flint-managed, catalog-verified component set.
    Managed,
    /// Use a catalog for another exact upstream version and its verified dependencies.
    Custom {
        version: String,
        catalog_path: PathBuf,
        #[serde(rename = "catalogSha256")]
        catalog_sha256: String,
    },
    /// Use this exact reviewed native Rust Analyzer/gopls executable.
    Explicit {
        executable: PathBuf,
        #[serde(rename = "expectedSha256")]
        expected_sha256: String,
    },
}

impl LanguageSourceMode {
    /// Return broker-published alternate catalog identities only. The v1
    /// embedded catalog currently contains the managed identity once per
    /// component/target, so Custom is unavailable until a separate trusted
    /// alternate catalog is shipped.
    pub fn custom_version_options(
        _state_root: &Path,
        language: LanguageKey,
    ) -> Result<Vec<Self>, SymbolError> {
        let target = super::native_symbol_target().ok_or_else(|| {
            missing("Custom versions are unavailable: this host has no reviewed component target")
        })?;
        let active = super::load_active_catalog(None)?;
        let component = super::component_for_language(language)
            .ok_or_else(|| invalid("Custom versions are unavailable for this language"))?;
        let pinned = active.catalog.select(component, target)?;
        let has_alternate = active
            .catalog
            .records_for(component)
            .into_iter()
            .any(|record| record.target == target && record.server_version != pinned.server_version);
        if has_alternate {
            return Err(invalid(
                "Custom versions are unavailable: the v1 catalog cannot safely select alternate identities",
            ));
        }
        Err(missing(format!(
            "Custom is unavailable for {language:?}: the trusted catalog only publishes the managed pinned version {} for {component}; no verified alternate catalog metadata is available, so the pinned version will not be reused",
            pinned.server_version
        )))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredSourceModes {
    schema_version: u32,
    rust: LanguageSourceMode,
    go: LanguageSourceMode,
    python: LanguageSourceMode,
    typescript: LanguageSourceMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    migrated_from_v1: Option<PreviousSourceModes>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PreviousSourceModes {
    rust: LanguageSourceMode,
    go: LanguageSourceMode,
    python: LanguageSourceMode,
    typescript: LanguageSourceMode,
}

impl Default for StoredSourceModes {
    fn default() -> Self {
        Self {
            schema_version: SOURCE_MODE_SCHEMA_VERSION,
            rust: LanguageSourceMode::Auto,
            go: LanguageSourceMode::Auto,
            python: LanguageSourceMode::Auto,
            typescript: LanguageSourceMode::Auto,
            migrated_from_v1: None,
        }
    }
}

impl StoredSourceModes {
    fn get(&self, language: LanguageKey) -> &LanguageSourceMode {
        match language {
            LanguageKey::Rust => &self.rust,
            LanguageKey::Go => &self.go,
            LanguageKey::Python => &self.python,
            LanguageKey::TypeScript => &self.typescript,
        }
    }

    fn get_mut(&mut self, language: LanguageKey) -> &mut LanguageSourceMode {
        match language {
            LanguageKey::Rust => &mut self.rust,
            LanguageKey::Go => &mut self.go,
            LanguageKey::Python => &mut self.python,
            LanguageKey::TypeScript => &mut self.typescript,
        }
    }
}

fn settings_path(state_root: &Path) -> PathBuf {
    state_root.join("symbols").join("language-source-selections-v2.json")
}

fn previous_settings_path(state_root: &Path) -> PathBuf {
    state_root.join("symbols").join("language-source-modes-v1.json")
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_literal_version(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let lowered = value.to_ascii_lowercase();
    if lowered == "latest" || lowered.ends_with("-latest") || lowered.ends_with("-snapshot") {
        return false;
    }
    if value
        .chars()
        .any(|character| matches!(character, '^' | '~' | '*' | ' ' | '<' | '>' | '|' | ',' | 'x' | 'X'))
    {
        return false;
    }
    value
        .strip_prefix('v')
        .unwrap_or(value)
        .chars()
        .next()
        .is_some_and(|character| character.is_ascii_digit())
}

fn validate_source_mode_syntax(
    mode: &LanguageSourceMode,
    language: LanguageKey,
) -> Result<(), SymbolError> {
    match mode {
        LanguageSourceMode::Custom { .. } => validate_custom_syntax(mode),
        LanguageSourceMode::Explicit { executable, expected_sha256 } => {
            if !matches!(language, LanguageKey::Rust | LanguageKey::Go) {
                return Err(invalid("explicit executable source is supported only for Rust and Go"));
            }
            if !executable.is_absolute() || !valid_sha256(expected_sha256) {
                return Err(invalid("explicit source requires an absolute executable path and lowercase SHA-256"));
            }
            Ok(())
        }
        LanguageSourceMode::Auto | LanguageSourceMode::Managed => Ok(()),
    }
}

fn validate_custom_mode(
    mode: &LanguageSourceMode,
    language: LanguageKey,
) -> Result<LanguageSourceMode, SymbolError> {
    validate_source_mode_syntax(mode, language)?;
    let LanguageSourceMode::Custom {
        version,
        catalog_path,
        catalog_sha256,
    } = mode
    else {
        return Ok(mode.clone());
    };
    validate_custom_syntax(mode)?;
    let metadata = fs::symlink_metadata(catalog_path).map_err(|error| {
        SymbolError::new(
            SymbolErrorCode::ComponentMissing,
            format!("custom source catalog is unavailable: {error}"),
        )
    })?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(SymbolError::new(
            SymbolErrorCode::ComponentDrift,
            "custom source catalog must be a regular non-symlink file",
        ));
    }
    if metadata.len() > MAX_CATALOG_BYTES {
        return Err(invalid("custom source catalog exceeds 16 MiB"));
    }
    let path = catalog_path.canonicalize().map_err(|error| {
        SymbolError::new(
            SymbolErrorCode::ComponentMissing,
            format!("custom source catalog is unavailable: {error}"),
        )
    })?;
    let bytes = fs::read(&path).map_err(|error| {
        SymbolError::new(
            SymbolErrorCode::ComponentMissing,
            format!("custom source catalog is unavailable: {error}"),
        )
    })?;
    if sha256_hex(&bytes) != *catalog_sha256 {
        return Err(SymbolError::new(
            SymbolErrorCode::ComponentDrift,
            "custom source catalog digest does not match the selected identity",
        ));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| invalid("custom source catalog is not UTF-8"))?;
    let catalog = parse_catalog(text).map_err(|error| invalid(error.message))?;
    let target = native_symbol_target()
        .ok_or_else(|| SymbolError::new(SymbolErrorCode::ComponentMissing, "no reviewed component target matches this host"))?;
    validate_custom_catalog(&catalog, language, target, version)?;
    Ok(LanguageSourceMode::Custom {
        version: version.clone(),
        catalog_path: path,
        catalog_sha256: catalog_sha256.clone(),
    })
}

fn validate_custom_syntax(mode: &LanguageSourceMode) -> Result<(), SymbolError> {
    let LanguageSourceMode::Custom {
        version,
        catalog_path,
        catalog_sha256,
    } = mode
    else {
        return Ok(());
    };
    if !valid_literal_version(version) {
        return Err(invalid("custom source requires a literal immutable server version"));
    }
    if !catalog_path.is_absolute() {
        return Err(invalid("custom source catalog path must be absolute"));
    }
    if !valid_sha256(catalog_sha256) {
        return Err(invalid("custom source requires a lowercase catalog SHA-256"));
    }
    Ok(())
}

fn read_settings_bytes(path: &Path) -> Result<Option<Vec<u8>>, SymbolError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(SymbolError::new(SymbolErrorCode::ComponentInstallFailed, format!("read language source modes: {error}"))),
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > MAX_SOURCE_MODE_BYTES as u64 {
        return Err(invalid("language source modes must be a regular bounded file"));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take((MAX_SOURCE_MODE_BYTES + 1) as u64).read_to_end(&mut bytes))
        .map_err(|error| SymbolError::new(SymbolErrorCode::ComponentInstallFailed, format!("read language source modes: {error}")))?;
    if bytes.len() > MAX_SOURCE_MODE_BYTES {
        return Err(invalid("language source modes exceed size limit"));
    }
    Ok(Some(bytes))
}

fn validate_stored_modes(settings: &StoredSourceModes) -> Result<(), SymbolError> {
    for language in [LanguageKey::Rust, LanguageKey::Go, LanguageKey::Python, LanguageKey::TypeScript] {
        validate_source_mode_syntax(settings.get(language), language)?;
    }
    Ok(())
}

fn merge_legacy_choice(mode: &mut LanguageSourceMode, choice: super::choice::ServerChoice) {
    *mode = match choice {
        super::choice::ServerChoice::Auto => return,
        super::choice::ServerChoice::Managed => LanguageSourceMode::Managed,
        super::choice::ServerChoice::Explicit { executable, expected_sha256 } => {
            LanguageSourceMode::Explicit { executable, expected_sha256 }
        }
    };
}

/// Load effective settings. Probes use `persist_migration = false` so reading
/// source readiness never writes preference or process-state files.
fn read_settings(state_root: &Path, persist_migration: bool) -> Result<StoredSourceModes, SymbolError> {
    let path = settings_path(state_root);
    let current = read_settings_bytes(&path)?;
    // Read the earlier v1 file only when v2 does not exist. Both historical
    // schema v1 and the interim schema v2 written at the old path migrate.
    let from_previous_path = current.is_none();
    let bytes = if from_previous_path {
        read_settings_bytes(&previous_settings_path(state_root))?
    } else {
        current
    };
    let mut needs_migration = from_previous_path && bytes.is_some();
    let mut settings = match bytes {
        Some(bytes) => {
            let settings: StoredSourceModes = serde_json::from_slice(&bytes)
                .map_err(|error| invalid(format!("invalid language source modes: {error}")))?;
            match settings.schema_version {
                SOURCE_MODE_SCHEMA_VERSION => {
                    validate_stored_modes(&settings)?;
                    if !from_previous_path { return Ok(settings); }
                    settings
                }
                1 => {
                    if [LanguageKey::Rust, LanguageKey::Go, LanguageKey::Python, LanguageKey::TypeScript]
                        .into_iter().any(|language| matches!(settings.get(language), LanguageSourceMode::Explicit { .. }))
                    {
                        return Err(invalid("schema v1 language source modes cannot contain explicit executable choices"));
                    }
                    validate_stored_modes(&settings)?;
                    let mut settings = settings;
                    settings.migrated_from_v1 = Some(PreviousSourceModes {
                        rust: settings.rust.clone(), go: settings.go.clone(),
                        python: settings.python.clone(), typescript: settings.typescript.clone(),
                    });
                    needs_migration = true;
                    settings
                }
                _ => return Err(invalid("unsupported language source modes schema version")),
            }
        }
        None => StoredSourceModes::default(),
    };

    if let Some((rust, go)) = super::choice::read_legacy_choices(state_root)? {
        // The legacy Rust/Go choice took precedence in the old resolver.
        merge_legacy_choice(settings.get_mut(LanguageKey::Rust), rust);
        merge_legacy_choice(settings.get_mut(LanguageKey::Go), go);
        needs_migration = true;
    }
    settings.schema_version = SOURCE_MODE_SCHEMA_VERSION;
    validate_stored_modes(&settings)?;
    if needs_migration && persist_migration {
        let bytes = serde_json::to_vec_pretty(&settings)
            .map_err(|error| invalid(format!("serialize language source modes: {error}")))?;
        if bytes.len() > MAX_SOURCE_MODE_BYTES {
            return Err(invalid("language source modes exceed size limit"));
        }
        atomic_replace(&path, &bytes)?;
    }
    Ok(settings)
}

fn atomic_replace(path: &Path, bytes: &[u8]) -> Result<(), SymbolError> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("language source modes have no parent"))?;
    fs::create_dir_all(parent).map_err(|error| SymbolError::new(SymbolErrorCode::ComponentInstallFailed, format!("create language source mode directory: {error}")))?;
    if fs::symlink_metadata(parent).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(invalid("language source mode directory may not be a symlink"));
    }
    let temporary = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        replace_rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|error| SymbolError::new(SymbolErrorCode::ComponentInstallFailed, format!("persist language source modes: {error}")))
}

#[cfg(not(windows))]
fn replace_rename(source: &Path, target: &Path) -> std::io::Result<()> {
    fs::rename(source, target)
}

#[cfg(windows)]
fn replace_rename(source: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let from: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn language_source_mode(
    state_root: &Path,
    language: LanguageKey,
) -> Result<LanguageSourceMode, SymbolError> {
    let _lock = SOURCE_MODE_LOCK
        .lock()
        .map_err(|_| SymbolError::new(SymbolErrorCode::ComponentInstallFailed, "language source mode lock poisoned"))?;
    let mode = read_settings(state_root, true)?.get(language).clone();
    validate_custom_mode(&mode, language)
}

pub(super) fn read_language_source_mode(
    state_root: &Path,
    language: LanguageKey,
) -> Result<LanguageSourceMode, SymbolError> {
    let mode = read_settings(state_root, false)?.get(language).clone();
    validate_custom_mode(&mode, language)
}

pub fn set_language_source_mode(
    state_root: &Path,
    language: LanguageKey,
    mode: LanguageSourceMode,
) -> Result<LanguageSourceMode, SymbolError> {
    let normalized = validate_custom_mode(&mode, language)?;
    let normalized = match normalized {
        LanguageSourceMode::Explicit { executable, expected_sha256 } => {
            let preview = super::choice::preview_explicit_server(state_root, language, &executable)?;
            if preview.sha256 != expected_sha256 {
                return Err(SymbolError::new(
                    SymbolErrorCode::ComponentDrift,
                    "explicit server bytes differ from reviewed SHA-256",
                ));
            }
            LanguageSourceMode::Explicit {
                executable: preview.executable,
                expected_sha256,
            }
        }
        other => other,
    };
    let _lock = SOURCE_MODE_LOCK
        .lock()
        .map_err(|_| SymbolError::new(SymbolErrorCode::ComponentInstallFailed, "language source mode lock poisoned"))?;
    let mut settings = read_settings(state_root, true)?;
    *settings.get_mut(language) = normalized.clone();
    let bytes = serde_json::to_vec_pretty(&settings)
        .map_err(|error| invalid(format!("serialize language source modes: {error}")))?;
    if bytes.len() > MAX_SOURCE_MODE_BYTES {
        return Err(invalid("language source modes exceed size limit"));
    }
    atomic_replace(&settings_path(state_root), &bytes)?;
    Ok(normalized)
}

#[cfg(all(test, feature = "embedded-symbol-catalog"))]
mod tests {
    use super::*;

    #[test]
    fn custom_versions_fail_closed_without_trusted_alternate_metadata() {
        let error = LanguageSourceMode::custom_version_options(
            Path::new("C:/unused-state-root"),
            LanguageKey::Python,
        )
        .unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ComponentMissing);
        assert!(error.message.contains("no verified alternate catalog metadata"));
        assert!(error.message.contains("will not be reused"));
    }
}
