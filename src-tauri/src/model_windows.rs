//! Declared context windows for frontier models.
//!
//! Three providers report their own limits and are read from the response:
//! OpenRouter (`context_length`), Anthropic (`max_input_tokens`) and Google
//! (`inputTokenLimit`). OpenAI does not — `/v1/models` carries no context field
//! on either the API-key or the subscription path — so its models need a value
//! declared here instead of guessed at the call site.
//!
//! Two rules this module exists to enforce:
//!
//! 1. **One declared value.** Before this, `subscription.rs` held a table for
//!    ChatGPT models and `frontier.rs` pinned every API-key OpenAI model at a
//!    flat 128,000. Both are here now, so "what do we think this model's window
//!    is" has exactly one answer.
//! 2. **Keyed by access as well as model.** The same model id can carry a
//!    different window over an API key than over a subscription, so the access
//!    path is part of the lookup rather than an assumption.
//!
//! Every number carries where it came from and when it was checked. Announced
//! windows move after launch, so an unattributed constant here is a future
//! wrong answer with no way to audit it. ChatGPT/Codex subscription ceilings
//! are deliberately absent: that account's live Codex catalog owns them.

use crate::paths::CodeDwellerPaths;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// How the model is being reached. Same model id, potentially different ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessPath {
    ApiKey,
    Subscription,
}

/// Where a declared number came from, so a stale one is answerable rather than
/// merely suspicious.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeclaredWindow {
    pub tokens: u32,
    pub source: &'static str,
    pub checked: &'static str,
}

/// API-key OpenAI. Replaces the blanket 128,000 that `normalize_openai_model`
/// applied to every model regardless of id. Anything absent falls through to
/// the caller's configured value rather than being pinned.
const OPENAI_API: &[(&str, DeclaredWindow)] = &[
    (
        "gpt-6.1-sol",
        DeclaredWindow {
            tokens: 1_050_000,
            source: "OpenAI GPT-6.1 Sol API model documentation",
            checked: "2026-09-29",
        },
    ),
    (
        "gpt-6-astra",
        DeclaredWindow {
            tokens: 1_050_000,
            source: "OpenAI GPT-6 Astra API model documentation",
            checked: "2026-09-05",
        },
    ),
    (
        "gpt-6-sol",
        DeclaredWindow {
            tokens: 1_050_000,
            source: "OpenAI GPT-6 Sol API model documentation",
            checked: "2026-09-23",
        },
    ),
    (
        "gpt-6-luna",
        DeclaredWindow {
            tokens: 1_050_000,
            source: "OpenAI GPT-6 Luna API model documentation",
            checked: "2026-09-23",
        },
    ),
    (
        "gpt-5.6-sol",
        DeclaredWindow {
            tokens: 1_050_000,
            source: "OpenAI GPT-5.6 Sol API model documentation",
            checked: "2026-09-05",
        },
    ),
    (
        "gpt-5.6-terra",
        DeclaredWindow {
            tokens: 1_050_000,
            source: "OpenAI GPT-5.6 Terra API model documentation",
            checked: "2026-09-05",
        },
    ),
    (
        "gpt-5.6-luna",
        DeclaredWindow {
            tokens: 1_050_000,
            source: "OpenAI GPT-5.6 Luna API model documentation",
            checked: "2026-09-05",
        },
    ),
    (
        "gpt-5.5",
        DeclaredWindow {
            tokens: 1_050_000,
            source: "OpenAI GPT-5.5 API model documentation",
            checked: "2026-09-05",
        },
    ),
];

/// OpenAI's `/v1/models` advertises ids but not per-model output ceilings.
/// Keep that capability separate from the context-window table so callers can
/// never accidentally reserve the entire context as generation output.
const OPENAI_API_MAX_OUTPUT: &[(&str, u32)] = &[
    ("gpt-6.1-sol", 128_000),
    ("gpt-6-astra", 128_000),
    ("gpt-6-sol", 128_000),
    ("gpt-6-luna", 128_000),
    ("gpt-5.6-sol", 128_000),
    ("gpt-5.6-terra", 128_000),
    ("gpt-5.6-luna", 128_000),
    ("gpt-5.5", 128_000),
];

/// Last-resort ceiling for an OpenAI API-key model with no declared entry.
///
/// This is the old blanket constant, kept only as a floor for ids nobody has
/// declared yet. It is deliberately conservative: under-reading a window costs
/// an early compaction, over-reading costs a rejected request mid-turn.
pub const OPENAI_API_FALLBACK: u32 = 128_000;

fn lookup(table: &[(&str, DeclaredWindow)], model_id: &str) -> Option<DeclaredWindow> {
    let needle = model_id.trim().to_ascii_lowercase();
    table
        .iter()
        .find(|(id, _)| *id == needle)
        .map(|(_, window)| *window)
}

/// The declared window for a model on a given access path, with provenance.
/// `None` means nothing is declared and the caller's own value stands.
pub fn declared_window(
    access: AccessPath,
    provider_id: &str,
    model_id: &str,
) -> Option<DeclaredWindow> {
    let provider = provider_id.trim().to_ascii_lowercase();
    match (access, provider.as_str()) {
        (AccessPath::ApiKey, "openai") => lookup(OPENAI_API, model_id),
        // Anthropic, Google, OpenRouter report their own limits and are read
        // from the response. Claude and xAI subscription windows come from the
        // provider config file. Nothing is declared for them here on purpose.
        _ => None,
    }
}

pub fn declared_max_output_tokens(provider_id: &str, model_id: &str) -> Option<u32> {
    if !provider_id.trim().eq_ignore_ascii_case("openai") {
        return None;
    }
    let needle = model_id.trim().to_ascii_lowercase();
    OPENAI_API_MAX_OUTPUT
        .iter()
        .find(|(id, _)| *id == needle)
        .map(|(_, tokens)| *tokens)
}

/// Resolve a window from the declared tables only, ignoring anything learned
/// from a provider. Kept separate from [`resolved_window`] so a caller with no
/// paths (and every test of the tables themselves) has a pure function.
pub fn effective_window(
    access: AccessPath,
    provider_id: &str,
    model_id: &str,
    configured: u32,
) -> u32 {
    declared_window(access, provider_id, model_id)
        .map(|window| window.tokens)
        .unwrap_or(configured)
}

/// The window to actually use: an observed ceiling when the provider has stated
/// one, else the declared value, else the caller's own.
///
/// Observation wins because it came from the system doing the enforcing. A
/// declared number is our best guess about someone else's product; a rejection
/// is that product answering.
pub fn resolved_window(
    paths: &CodeDwellerPaths,
    access: AccessPath,
    provider_id: &str,
    model_id: &str,
    configured: u32,
) -> u32 {
    observed_window(paths, access, provider_id, model_id)
        .map(|observed| observed.tokens)
        .unwrap_or_else(|| effective_window(access, provider_id, model_id, configured))
}

/// Pull the real ceiling out of a provider's over-length rejection.
///
/// The provider states the true maximum in the error it returns, and that
/// number is worth more than anything declared above — it came from the system
/// enforcing it. Callers record it against the model so a declared value is
/// wrong at most once.
///
/// Recognizes the OpenAI/Azure phrasing ("maximum context length is N tokens")
/// and the bare "context window of N" form. Returns `None` rather than guessing
/// when no explicit figure is present.
pub fn parse_reported_context_limit(detail: &str) -> Option<u32> {
    let lower = detail.to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "maximum context length is",
        "maximum context length of",
        "context window of",
        "context length of",
        "context limit of",
    ];
    for marker in MARKERS {
        let Some(index) = lower.find(marker) else {
            continue;
        };
        let rest = &lower[index + marker.len()..];
        let digits: String = rest
            .chars()
            .skip_while(|c| c.is_whitespace())
            .take_while(|c| c.is_ascii_digit() || *c == ',' || *c == '_')
            .filter(|c| c.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            continue;
        }
        if let Ok(value) = digits.parse::<u32>() {
            if value > 0 {
                return Some(value);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Observed ceilings
//
// A declared number is a guess about someone else's product. A rejection is
// that product answering, so once a provider states its real limit that figure
// replaces the guess and survives restart — a declared value is wrong at most
// once per model rather than wrong until somebody notices.
//
// Deliberately best-effort at every step. Recording a number must never be able
// to fail a turn: a read error yields no observation, a write error is dropped,
// and the run continues on the declared value.
// ---------------------------------------------------------------------------

/// A ceiling the provider stated when it rejected a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservedWindow {
    pub tokens: u32,
    /// RFC3339, so a stale observation is answerable rather than merely old.
    pub observed_at: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ObservedWindowFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    windows: BTreeMap<String, ObservedWindow>,
}

const OBSERVED_FILE_VERSION: u32 = 1;

fn observed_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("observed-model-windows.json")
}

/// Access path is part of the key: the same id can carry a different ceiling
/// over an API key than over a subscription, so one observation must not answer
/// for the other.
fn observation_key(access: AccessPath, provider_id: &str, model_id: &str) -> String {
    let access = match access {
        AccessPath::ApiKey => "api",
        AccessPath::Subscription => "sub",
    };
    format!(
        "{access}:{}:{}",
        provider_id.trim().to_ascii_lowercase(),
        model_id.trim().to_ascii_lowercase()
    )
}

fn read_observed(paths: &CodeDwellerPaths) -> ObservedWindowFile {
    let path = observed_path(paths);
    if !path.exists() {
        return ObservedWindowFile::default();
    }
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<ObservedWindowFile>(&raw).ok())
        .unwrap_or_default()
}

/// The observed ceiling for a model, if a provider has ever stated one.
pub fn observed_window(
    paths: &CodeDwellerPaths,
    access: AccessPath,
    provider_id: &str,
    model_id: &str,
) -> Option<ObservedWindow> {
    read_observed(paths)
        .windows
        .get(&observation_key(access, provider_id, model_id))
        .cloned()
}

/// Record a ceiling a provider stated. Returns the stored value when this call
/// changed it, `None` when it was already known or could not be written.
///
/// Last observation wins rather than the smallest. A provider that raises a
/// limit is as real as one that lowers it, and pinning the minimum forever
/// would make the app permanently pessimistic about a model that grew.
pub fn record_observed_window(
    paths: &CodeDwellerPaths,
    access: AccessPath,
    provider_id: &str,
    model_id: &str,
    tokens: u32,
    observed_at: &str,
) -> Option<ObservedWindow> {
    if tokens == 0 || model_id.trim().is_empty() {
        return None;
    }
    let key = observation_key(access, provider_id, model_id);
    let mut file = read_observed(paths);
    if file.windows.get(&key).is_some_and(|prior| prior.tokens == tokens) {
        return None;
    }
    let record = ObservedWindow {
        tokens,
        observed_at: observed_at.to_string(),
    };
    file.version = OBSERVED_FILE_VERSION;
    file.windows.insert(key, record.clone());

    if std::fs::create_dir_all(&paths.config).is_err() {
        return None;
    }
    let body = serde_json::to_vec_pretty(&file).ok()?;
    // Best-effort by design: losing the record costs one more rejection later,
    // which is strictly better than failing the user's turn over bookkeeping.
    std::fs::write(observed_path(paths), &body).ok()?;
    Some(record)
}

/// Capture the ceiling out of a provider rejection, if it stated one.
///
/// The single entry point for the learn-on-rejection path: parses the figure,
/// stores it under the exact model and access path, and reports what changed so
/// the caller can surface it.
pub fn observe_rejection(
    paths: &CodeDwellerPaths,
    access: AccessPath,
    provider_id: &str,
    model_id: &str,
    detail: &str,
    observed_at: &str,
) -> Option<ObservedWindow> {
    let tokens = parse_reported_context_limit(detail)?;
    record_observed_window(paths, access, provider_id, model_id, tokens, observed_at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_and_api_key_are_looked_up_separately() {
        assert_eq!(
            effective_window(AccessPath::Subscription, "chatgpt", "gpt-5.6-sol", 1_000_000),
            1_000_000,
            "ChatGPT subscription now trusts its live catalog instead of the compiled OpenAI table"
        );
        assert_eq!(
            effective_window(AccessPath::ApiKey, "openai", "gpt-5.6-sol", 128_000),
            1_050_000
        );
        // A ChatGPT id asked for on the API-key path of another provider is not
        // silently answered from the subscription table.
        assert_eq!(
            effective_window(AccessPath::ApiKey, "openrouter", "gpt-5.6-sol", 999),
            999
        );
    }

    #[test]
    fn providers_that_report_their_own_limits_declare_nothing() {
        for provider in ["anthropic", "google", "openrouter", "xai", "claude-subscription"] {
            assert_eq!(
                declared_window(AccessPath::ApiKey, provider, "claude-opus-5"),
                None,
                "{provider} reports its own limit and must not be overridden"
            );
            assert_eq!(
                declared_window(AccessPath::Subscription, provider, "claude-opus-5"),
                None
            );
        }
    }

    #[test]
    fn an_undeclared_openai_model_keeps_the_caller_value() {
        assert_eq!(
            effective_window(AccessPath::ApiKey, "openai", "gpt-6-unreleased", 64_000),
            64_000
        );
    }

    #[test]
    fn every_declared_window_carries_provenance() {
        for (id, window) in OPENAI_API {
            assert!(window.tokens > 0, "{id} has no window");
            assert!(!window.source.trim().is_empty(), "{id} has no source");
            assert!(!window.checked.trim().is_empty(), "{id} has no checked date");
        }
    }

    #[test]
    fn model_ids_are_matched_case_and_whitespace_insensitively() {
        assert_eq!(
            effective_window(AccessPath::ApiKey, "OpenAI", "  GPT-5.6-Sol ", 1),
            1_050_000
        );
    }

    #[test]
    fn current_openai_api_models_have_distinct_context_and_output_declarations() {
        for model_id in [
            "gpt-6-astra",
            "gpt-6-sol",
            "gpt-6-luna",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
            "gpt-5.5",
        ] {
            assert_eq!(
                effective_window(AccessPath::ApiKey, "openai", model_id, 1),
                1_050_000,
                "{model_id} API context capability"
            );
            assert_eq!(declared_max_output_tokens("openai", model_id), Some(128_000));
        }
    }

    #[test]
    fn chatgpt_subscription_is_not_clamped_by_compiled_openai_rows() {
        assert_eq!(
            effective_window(AccessPath::Subscription, "ChatGPT", "gpt-5.6-sol", 1_047_576),
            1_047_576
        );
    }

    #[test]
    fn the_reported_limit_is_recovered_from_provider_rejections() {
        assert_eq!(
            parse_reported_context_limit(
                "This model's maximum context length is 272000 tokens, however you requested 300000"
            ),
            Some(272_000)
        );
        assert_eq!(
            parse_reported_context_limit("maximum context length is 128,000 tokens"),
            Some(128_000)
        );
        assert_eq!(
            parse_reported_context_limit("exceeds the context window of 1000000 tokens"),
            Some(1_000_000)
        );
    }

    fn temp_paths(tag: &str) -> CodeDwellerPaths {
        let root = std::env::temp_dir().join(format!(
            "cd-model-windows-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let paths = CodeDwellerPaths::from_roots(
            root.clone(),
            format!("model-windows-{tag}"),
            root,
        );
        paths.ensure_directories().expect("test dirs");
        paths
    }

    #[test]
    fn a_stated_ceiling_overrides_the_declared_one_and_survives_reload() {
        let paths = temp_paths("override");
        // ChatGPT subscription has no compiled declaration anymore; before a
        // rejection, the live/configured value stands.
        assert_eq!(
            resolved_window(&paths, AccessPath::Subscription, "chatgpt", "gpt-5.6-sol", 1),
            1
        );

        let recorded = observe_rejection(
            &paths,
            AccessPath::Subscription,
            "chatgpt",
            "gpt-5.6-sol",
            "This model's maximum context length is 190000 tokens, however you requested 300000",
            "2026-08-10T00:00:00-04:00",
        )
        .expect("a stated ceiling is recorded");
        assert_eq!(recorded.tokens, 190_000);

        // Every later read prefers what the provider said, including through a
        // completely fresh read of the file.
        assert_eq!(
            resolved_window(&paths, AccessPath::Subscription, "chatgpt", "gpt-5.6-sol", 1),
            190_000
        );
        let reloaded = observed_window(&paths, AccessPath::Subscription, "chatgpt", "gpt-5.6-sol")
            .expect("observation persisted");
        assert_eq!(reloaded.tokens, 190_000);
        assert_eq!(reloaded.observed_at, "2026-08-10T00:00:00-04:00");

        // There is still no compiled ChatGPT-subscription declaration; the
        // observed ceiling only affects resolved reads.
        assert_eq!(
            effective_window(AccessPath::Subscription, "chatgpt", "gpt-5.6-sol", 1),
            1
        );
    }

    #[test]
    fn an_observation_does_not_answer_for_the_other_access_path() {
        let paths = temp_paths("access-scope");
        observe_rejection(
            &paths,
            AccessPath::Subscription,
            "chatgpt",
            "gpt-5.6-sol",
            "maximum context length is 190000 tokens",
            "2026-08-10T00:00:00-04:00",
        )
        .expect("recorded");

        // Same model id, different access path: still the declared value.
        assert_eq!(
            resolved_window(&paths, AccessPath::ApiKey, "openai", "gpt-5.6-sol", 1),
            1_050_000
        );
    }

    #[test]
    fn re_observing_the_same_ceiling_is_not_a_change() {
        let paths = temp_paths("idempotent");
        let detail = "maximum context length is 190000 tokens";
        assert!(observe_rejection(
            &paths,
            AccessPath::ApiKey,
            "openai",
            "gpt-5.5",
            detail,
            "2026-08-10T00:00:00-04:00"
        )
        .is_some());
        assert!(
            observe_rejection(
                &paths,
                AccessPath::ApiKey,
                "openai",
                "gpt-5.5",
                detail,
                "2026-08-10T01:00:00-04:00"
            )
            .is_none(),
            "an unchanged ceiling must not be rewritten"
        );
        // A different ceiling is a real change and does replace it.
        let raised = observe_rejection(
            &paths,
            AccessPath::ApiKey,
            "openai",
            "gpt-5.5",
            "maximum context length is 400000 tokens",
            "2026-08-10T02:00:00-04:00",
        )
        .expect("a changed ceiling is recorded");
        assert_eq!(raised.tokens, 400_000);
    }

    #[test]
    fn a_rejection_with_no_figure_records_nothing() {
        let paths = temp_paths("no-figure");
        assert!(observe_rejection(
            &paths,
            AccessPath::ApiKey,
            "openai",
            "gpt-5.5",
            "context_length_exceeded",
            "2026-08-10T00:00:00-04:00"
        )
        .is_none());
        assert_eq!(
            observed_window(&paths, AccessPath::ApiKey, "openai", "gpt-5.5"),
            None
        );
    }

    #[test]
    fn an_overflow_error_with_no_stated_figure_yields_nothing() {
        assert_eq!(parse_reported_context_limit("context_length_exceeded"), None);
        assert_eq!(
            parse_reported_context_limit("too many tokens in request"),
            None
        );
        assert_eq!(
            parse_reported_context_limit("maximum context length is unknown"),
            None
        );
    }
}
