//! Fast mode — the provider-side speed tier some frontier models offer at a
//! premium price.
//!
//! It is a property of the model on a given access path, not a model of its
//! own: the same id runs faster when the request asks for the tier, and costs
//! more per token. So it is modelled the way reasoning effort is — a
//! per-session choice resolved against what the route honors at send time —
//! never as extra catalog rows.
//!
//! Wire shapes (checked 2026-09-23):
//! - OpenAI API (Chat Completions and Responses): `service_tier: "priority"`.
//!   OpenAI renamed Priority processing to Fast mode on 2026-07-30 and accepts
//!   both `"priority"` and `"fast"`; the response's `service_tier` reports the
//!   tier that actually served the request (`"priority"`, or `"default"` when
//!   ramp limits pushed it back to standard).
//! - ChatGPT subscription (Codex backend): the same `service_tier: "priority"`.
//!   Which models accept it comes from the account's live catalog, whose rows
//!   carry `service_tiers: [{"id": "priority", "name": "Fast"}]`.
//! - Anthropic Messages API (API key and Claude subscription): top-level
//!   `speed: "fast"` plus the `fast-mode-2026-02-01` beta; `usage.speed`
//!   reports the speed that ran.
//!
//! Providers answer an unsupported tier with an opaque 400, so the table below
//! only lists models a provider documents. A model missing from it simply has
//! no fast mode here: the control hides and the field is never sent.

use std::collections::BTreeSet;
use std::sync::Mutex;

use tauri::State;

use crate::commands::{CommandError, CommandResult};
use crate::paths::CodeDwellerPaths;

/// The Anthropic beta that admits `speed: "fast"` on the Messages API.
pub(crate) const ANTHROPIC_FAST_MODE_BETA: &str = "fast-mode-2026-02-01";

// ── Which models run fast ────────────────────────────────────────────────────
//
// Fast mode is chosen per model, the way a favourite is: each row in the model
// picker carries its own ⚡, and a request runs fast when the model it is sent
// to is marked. The set lives with the backend rather than in the webview's
// storage because background and delegated runs send without any UI present.
//
// Entries use the catalog's canonical key, `<kind>:<provider>:<model>`, where
// kind is `frontier` for an API key and `subscription` for an account — the
// same model over the two paths is two rows and two choices.

const FAST_MODELS_FILE: &str = "fast-models.json";

/// Serializes read-modify-write of the file across concurrent toggles.
static FAST_MODELS_WRITE: Mutex<()> = Mutex::new(());

fn fast_models_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.config.join(FAST_MODELS_FILE)
}

/// The canonical catalog key for a model reached over `subscription` or not.
pub(crate) fn model_key(subscription: bool, provider_id: &str, model_id: &str) -> String {
    let kind = if subscription { "subscription" } else { "frontier" };
    format!("{kind}:{provider_id}:{model_id}")
}

/// The marked models. A missing or unreadable file is an empty set: nothing
/// runs fast unless someone chose it.
pub(crate) fn fast_models(paths: &CodeDwellerPaths) -> BTreeSet<String> {
    std::fs::read_to_string(fast_models_path(paths))
        .ok()
        .and_then(|content| serde_json::from_str::<Vec<String>>(&content).ok())
        .map(|keys| keys.into_iter().collect())
        .unwrap_or_default()
}

pub(crate) fn is_model_marked_fast(paths: &CodeDwellerPaths, key: &str) -> bool {
    fast_models(paths).contains(key)
}

pub(crate) fn set_model_fast(
    paths: &CodeDwellerPaths,
    key: &str,
    enabled: bool,
) -> CommandResult<BTreeSet<String>> {
    let _guard = FAST_MODELS_WRITE
        .lock()
        .map_err(|error| CommandError::PreferencesFailed(format!("lock fast models: {error}")))?;
    let mut keys = fast_models(paths);
    if enabled {
        keys.insert(key.to_string());
    } else {
        keys.remove(key);
    }
    let bytes = serde_json::to_vec_pretty(&keys.iter().collect::<Vec<_>>())
        .map_err(|error| CommandError::PreferencesFailed(format!("encode fast models: {error}")))?;
    crate::soul_defaults::atomic_write(&fast_models_path(paths), &bytes)?;
    Ok(keys)
}

/// The model keys marked fast, for the picker's ⚡ state.
#[tauri::command]
pub fn fast_mode_list_models(paths: State<'_, CodeDwellerPaths>) -> Vec<String> {
    fast_models(paths.inner()).into_iter().collect()
}

/// Mark or unmark one model; returns the whole set after the change.
#[tauri::command]
pub fn fast_mode_set_model(
    paths: State<'_, CodeDwellerPaths>,
    model_key: String,
    enabled: bool,
) -> CommandResult<Vec<String>> {
    Ok(set_model_fast(paths.inner(), &model_key, enabled)?.into_iter().collect())
}

/// OpenAI API models with Fast-mode pricing, and the premium over each one's
/// Standard rate. From the API pricing page's Fast column; the premium is not
/// uniform (2x for most, 2.5x for gpt-5.5, less for the 4-series), so it is
/// recorded per model rather than assumed.
const OPENAI_FAST_MODELS: &[(&str, f64)] = &[
    ("gpt-6.1-sol", 2.0),
    ("gpt-6-astra", 2.0),
    ("gpt-6-sol", 2.0),
    ("gpt-6-luna", 2.0),
    ("gpt-5.6-sol", 2.0),
    ("gpt-5.6-terra", 2.0),
    ("gpt-5.6-luna", 2.0),
    ("gpt-5.5", 2.5),
    ("gpt-5.4", 2.0),
    ("gpt-5.4-mini", 2.0),
    ("gpt-5.3-codex", 2.0),
    ("gpt-5.2", 2.0),
    ("gpt-5.1", 2.0),
    ("gpt-5", 2.0),
    ("gpt-5-mini", 1.8),
    ("gpt-4.1", 1.75),
    ("gpt-4.1-mini", 1.75),
    ("gpt-4.1-nano", 2.0),
    ("gpt-4o", 1.7),
    ("gpt-4o-2024-05-13", 1.75),
    ("gpt-4o-mini", 5.0 / 3.0),
    ("o3", 1.75),
    ("o4-mini", 20.0 / 11.0),
];

/// Anthropic models that accept `speed: "fast"`. Fast mode is priced at 2x the
/// Standard rate on each of them ($10/$50 on Opus 5 and Opus 4.8, $8/$40 on
/// Opus 5.5). Opus 4.7's fast mode was withdrawn and now errors, which is why
/// this is an allow-list rather than an Opus family match.
const ANTHROPIC_FAST_MODEL_PREFIXES: &[&str] = &["claude-opus-5", "claude-opus-4-8"];
const ANTHROPIC_FAST_PRICE_MULTIPLIER: f64 = 2.0;

/// An OpenAI table row matches its id exactly or as a dated snapshot of it
/// (`gpt-4.1-2025-04-14`). Plain prefix matching would let `gpt-5` claim
/// `gpt-5.3-chat`, which has no fast tier.
fn openai_fast_row(model_id: &str) -> Option<f64> {
    let id = model_id.to_ascii_lowercase();
    OPENAI_FAST_MODELS
        .iter()
        .find(|(name, _)| {
            id == *name
                || id
                    .strip_prefix(name)
                    .and_then(|rest| rest.strip_prefix('-'))
                    .is_some_and(|date| date.len() == 10 && date.starts_with("20"))
        })
        .map(|(_, multiplier)| *multiplier)
}

fn is_anthropic_fast_model(model_id: &str) -> bool {
    let id = model_id.to_ascii_lowercase();
    ANTHROPIC_FAST_MODEL_PREFIXES
        .iter()
        .any(|prefix| id.starts_with(prefix))
}

/// Whether `model_id` offers fast mode over `provider_id`'s API. Covers the
/// providers whose support is documented per model; the ChatGPT subscription
/// is answered by its live catalog instead (see
/// `subscription::subscription_model_supports_fast`).
pub(crate) fn api_model_supports_fast(provider_id: &str, model_id: &str) -> bool {
    match provider_id {
        "openai" => openai_fast_row(model_id).is_some(),
        "anthropic" | "claude-subscription" => is_anthropic_fast_model(model_id),
        _ => false,
    }
}

/// How much more a fast-served token costs than a standard one, for pricing a
/// pass the provider reports as fast. `None` when the route has no priced fast
/// tier.
pub(crate) fn fast_price_multiplier(provider_id: &str, model_id: &str) -> Option<f64> {
    match provider_id {
        "openai" => openai_fast_row(model_id),
        "anthropic" | "claude-subscription" if is_anthropic_fast_model(model_id) => {
            Some(ANTHROPIC_FAST_PRICE_MULTIPLIER)
        }
        _ => None,
    }
}

/// Whether a provider-reported tier means the request ran fast. OpenAI reports
/// `service_tier` (`"priority"`, or `"fast"` on newer models); Anthropic
/// reports `usage.speed: "fast"`. Anything else — `"default"`, `"standard"`,
/// absent — is standard speed, however the request asked.
pub(crate) fn served_fast(tier: Option<&str>) -> bool {
    matches!(tier, Some("priority") | Some("fast"))
}

/// The rate card a pass was actually billed at. A pass the provider served
/// fast is priced at the model's fast premium; everything else, including a
/// fast request the provider downgraded, keeps the standard card. The source
/// label changes with it, so the content-addressed pricing snapshot of a fast
/// pass is distinct from the standard one it was derived from.
pub(crate) fn served_rate_card(
    provider_id: &str,
    model_id: &str,
    rates: crate::frontier_usage::ProviderRateCard,
    served_tier: Option<&str>,
) -> crate::frontier_usage::ProviderRateCard {
    if !served_fast(served_tier) {
        return rates;
    }
    let Some(multiplier) = fast_price_multiplier(provider_id, model_id) else {
        return rates;
    };
    crate::frontier_usage::ProviderRateCard {
        input_per_million: rates.input_per_million * multiplier,
        cached_input_per_million: rates.cached_input_per_million.map(|rate| rate * multiplier),
        output_per_million: rates.output_per_million * multiplier,
        source: format!("{}+fast-x{multiplier}", rates.source),
        verified: rates.verified,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_rows_match_exact_ids_and_dated_snapshots_only() {
        assert!(api_model_supports_fast("openai", "gpt-5.5"));
        assert!(api_model_supports_fast("openai", "gpt-4.1-2025-04-14"));
        assert!(api_model_supports_fast("openai", "GPT-6-Sol"));
        // A sibling that merely shares a prefix has no fast tier.
        assert!(!api_model_supports_fast("openai", "gpt-5.3-chat-latest"));
        assert!(!api_model_supports_fast("openai", "gpt-5-nano"));
        assert!(!api_model_supports_fast("openai", "gpt-4.1-preview"));
    }

    #[test]
    fn anthropic_fast_models_exclude_withdrawn_and_unsupported_ones() {
        assert!(api_model_supports_fast("anthropic", "claude-opus-5"));
        assert!(api_model_supports_fast("anthropic", "claude-opus-5-5"));
        assert!(api_model_supports_fast("claude-subscription", "claude-opus-4-8"));
        assert!(!api_model_supports_fast("anthropic", "claude-opus-4-7"));
        assert!(!api_model_supports_fast("anthropic", "claude-sonnet-5"));
        assert!(!api_model_supports_fast("anthropic", "claude-fable-5-1"));
    }

    #[test]
    fn providers_without_a_documented_tier_never_claim_one() {
        for provider in ["google", "openrouter", "xai", "chatgpt"] {
            assert!(!api_model_supports_fast(provider, "gpt-5.5"));
            assert!(fast_price_multiplier(provider, "gpt-5.5").is_none());
        }
    }

    #[test]
    fn price_multiplier_follows_the_per_model_premium() {
        assert_eq!(fast_price_multiplier("openai", "gpt-5.5"), Some(2.5));
        assert_eq!(fast_price_multiplier("openai", "gpt-4.1"), Some(1.75));
        assert_eq!(fast_price_multiplier("anthropic", "claude-opus-5-5"), Some(2.0));
        assert_eq!(fast_price_multiplier("anthropic", "claude-opus-4-7"), None);
    }

    fn standard_card() -> crate::frontier_usage::ProviderRateCard {
        crate::frontier_usage::ProviderRateCard {
            input_per_million: 5.0,
            cached_input_per_million: Some(0.5),
            output_per_million: 30.0,
            source: "catalog".to_string(),
            verified: true,
        }
    }

    #[test]
    fn a_pass_served_fast_is_priced_at_the_model_premium() {
        let card = served_rate_card("openai", "gpt-5.5", standard_card(), Some("priority"));
        assert_eq!(card.input_per_million, 12.5);
        assert_eq!(card.cached_input_per_million, Some(1.25));
        assert_eq!(card.output_per_million, 75.0);
        assert_eq!(card.source, "catalog+fast-x2.5");
    }

    #[test]
    fn a_downgraded_or_standard_pass_keeps_the_standard_card() {
        // Asked for fast, served default: billed at the standard rate.
        let card = served_rate_card("openai", "gpt-5.5", standard_card(), Some("default"));
        assert_eq!(card.output_per_million, 30.0);
        assert_eq!(card.source, "catalog");
        let card = served_rate_card("anthropic", "claude-opus-5", standard_card(), Some("standard"));
        assert_eq!(card.output_per_million, 30.0);
        // A tier reported on a route with no priced fast tier changes nothing.
        let card = served_rate_card("openrouter", "gpt-5.5", standard_card(), Some("priority"));
        assert_eq!(card.output_per_million, 30.0);
    }

    #[test]
    fn each_model_is_marked_on_its_own_like_a_favourite() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(root.path().to_path_buf());
        let luna = model_key(true, "chatgpt", "gpt-6-luna");
        let sol = model_key(true, "chatgpt", "gpt-6-sol");
        let api_luna = model_key(false, "openai", "gpt-6-luna");
        assert_eq!(luna, "subscription:chatgpt:gpt-6-luna");
        assert!(fast_models(&paths).is_empty(), "nothing runs fast until chosen");

        set_model_fast(&paths, &luna, true).unwrap();
        assert!(is_model_marked_fast(&paths, &luna));
        assert!(!is_model_marked_fast(&paths, &sol), "marking one row leaves the others");
        assert!(!is_model_marked_fast(&paths, &api_luna), "the API-key row is its own choice");

        set_model_fast(&paths, &sol, true).unwrap();
        set_model_fast(&paths, &luna, false).unwrap();
        assert_eq!(fast_models(&paths).into_iter().collect::<Vec<_>>(), vec![sol]);
    }

    #[test]
    fn only_a_fast_tier_counts_as_served_fast() {
        assert!(served_fast(Some("priority")));
        assert!(served_fast(Some("fast")));
        assert!(!served_fast(Some("default")));
        assert!(!served_fast(Some("standard")));
        assert!(!served_fast(None));
    }
}
