//! Strict v1 `[symbols]` configuration requests and authoritative trust
//! evaluation, per specification Section 13.1.
//!
//! A repository file can *request* Symbol Intelligence; only the host's
//! private trust record can make a project trusted and active. Unknown
//! language keys are preserved for a future runtime but never activate.

use crate::error::{SymbolError, SymbolErrorCode};
use crate::types::LanguageKey;
use serde::Serialize;
use std::collections::BTreeSet;

pub const SETTINGS_SCHEMA_VERSION: u32 = 1;

/// One requested language as written in the repository file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum LanguageSelection {
    Supported(LanguageKey),
    /// Preserved verbatim for a future runtime; ignored by v1 activation.
    Unknown(String),
}

impl LanguageSelection {
    pub fn parse(raw: &str) -> Self {
        match raw.to_ascii_lowercase().as_str() {
            "typescript" => Self::Supported(LanguageKey::TypeScript),
            "python" => Self::Supported(LanguageKey::Python),
            "rust" => Self::Supported(LanguageKey::Rust),
            "go" => Self::Supported(LanguageKey::Go),
            other => Self::Unknown(other.to_string()),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Supported(key) => match key {
                LanguageKey::Rust => "rust",
                LanguageKey::Python => "python",
                LanguageKey::TypeScript => "typescript",
                LanguageKey::Go => "go",
            },
            Self::Unknown(name) => name,
        }
    }
}

/// The strictly parsed `[symbols]` request table.
#[derive(Debug, Clone)]
pub struct SymbolSettingsRequest {
    pub schema_version: u32,
    pub enabled: bool,
    pub languages: Vec<LanguageSelection>,
}

impl SymbolSettingsRequest {
    /// The effective v1 selection: supported languages only, deduplicated.
    pub fn effective_languages(&self) -> BTreeSet<LanguageKey> {
        self.languages
            .iter()
            .filter_map(|selection| match selection {
                LanguageSelection::Supported(key) => Some(*key),
                LanguageSelection::Unknown(_) => None,
            })
            .collect()
    }

    /// Evaluate the request against the host's authoritative state.
    ///
    /// Missing settings, `enabled = false`, or an untrusted project all mean
    /// disabled. An enabled request whose effective v1 selection is empty is
    /// rejected rather than silently activated.
    pub fn evaluate(&self, trusted: bool) -> Result<EffectiveSymbols, SymbolError> {
        if self.schema_version != SETTINGS_SCHEMA_VERSION {
            return Err(SymbolError::new(
                SymbolErrorCode::RequestInvalid,
                format!(
                    "symbols schemaVersion must be {}; got {}",
                    SETTINGS_SCHEMA_VERSION, self.schema_version
                ),
            ));
        }
        if !self.enabled || !trusted {
            return Ok(EffectiveSymbols {
                active: false,
                languages: BTreeSet::new(),
            });
        }
        let languages = self.effective_languages();
        if languages.is_empty() {
            return Err(SymbolError::new(
                SymbolErrorCode::RequestInvalid,
                "enabled symbols require at least one supported v1 language",
            ));
        }
        Ok(EffectiveSymbols {
            active: true,
            languages,
        })
    }
}

/// The host-authoritative outcome: active languages for this project, if any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveSymbols {
    pub active: bool,
    pub languages: BTreeSet<LanguageKey>,
}

fn invalid(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::RequestInvalid, message)
}

/// Parse the `[symbols]` table of a `flint.toml` document strictly.
///
/// Other top-level tables belong to other Flint subsystems and are ignored
/// here. Unknown keys inside `[symbols]` are rejected; unknown language keys
/// are preserved but inert.
pub fn parse_settings(document: &str) -> Result<SymbolSettingsRequest, SymbolError> {
    let value: toml::Value =
        toml::from_str(document).map_err(|error| invalid(format!("invalid flint.toml: {error}")))?;
    let Some(symbols) = value.get("symbols").and_then(toml::Value::as_table) else {
        // Absent [symbols] means disabled, not malformed.
        return Ok(SymbolSettingsRequest {
            schema_version: SETTINGS_SCHEMA_VERSION,
            enabled: false,
            languages: Vec::new(),
        });
    };

    let mut schema_version = SETTINGS_SCHEMA_VERSION;
    let mut enabled = None;
    let mut languages: Vec<String> = Vec::new();
    for (key, entry) in symbols {
        match key.as_str() {
            "schemaVersion" => {
                schema_version = entry
                    .as_integer()
                    .and_then(|value| u32::try_from(value).ok())
                    .ok_or_else(|| invalid("symbols.schemaVersion must be an integer"))?;
            }
            "enabled" => {
                enabled = Some(
                    entry
                        .as_bool()
                        .ok_or_else(|| invalid("symbols.enabled must be a boolean"))?,
                );
            }
            "languages" => {
                let items = entry
                    .as_array()
                    .ok_or_else(|| invalid("symbols.languages must be an array of strings"))?;
                for item in items {
                    let raw = item
                        .as_str()
                        .ok_or_else(|| invalid("symbols.languages entries must be strings"))?;
                    languages.push(raw.to_string());
                }
            }
            other => return Err(invalid(format!("unknown symbols setting: {other}"))),
        }
    }
    if schema_version != SETTINGS_SCHEMA_VERSION {
        return Err(invalid(format!(
            "unsupported symbols schemaVersion {}; expected {}",
            schema_version, SETTINGS_SCHEMA_VERSION
        )));
    }

    // A missing `enabled` field means disabled.
    let enabled = enabled.unwrap_or(false);
    if enabled && languages.is_empty() {
        return Err(invalid(
            "enabled symbols require a non-empty languages list",
        ));
    }

    // Reject duplicates after normalization ("Rust" and "rust" collide).
    let mut seen = BTreeSet::new();
    let mut selections = Vec::new();
    for raw in &languages {
        let normalized = raw.to_ascii_lowercase();
        if !seen.insert(normalized) {
            return Err(invalid(format!("duplicate selected language: {raw}")));
        }
        selections.push(LanguageSelection::parse(raw));
    }

    Ok(SymbolSettingsRequest {
        schema_version,
        enabled,
        languages: selections,
    })
}
