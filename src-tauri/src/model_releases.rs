//! Declared model release dates.
//!
//! When the lab shipped each model. This is the sole source for release
//! ordering: a provider catalog's own date says when that provider began
//! listing the model, which is a different question (and the one OpenRouter's
//! list is sorted by, via `hosted_at`).
//!
//! These are ordering keys, not published claims: nothing renders them, and
//! the only question they answer is which row goes above which. A release date
//! is also a historical event, so unlike a context window or a price it cannot
//! drift out of date once written. A model released after this table was last
//! touched simply is not in it, and sorts with the undated rows.
//!
//! Sources are vendor announcements and release timelines. The initial table
//! covered releases through 2026-09-05; later verified entries are added as
//! models appear. It is not an exhaustive live release catalog.

/// `(id fragment, release date, rank)`, matched against a normalized model id.
///
/// Ordered longest-fragment-first so a specific variant is found before the
/// family it belongs to: `gpt56sol` must not be answered by `gpt5`.
///
/// `rank` breaks ties between models that shipped the same day. A whole family
/// released at once would otherwise fall back to alphabetical order and list
/// its smallest member first -- GPT-5.6 arrived as Sol, Terra and Luna
/// together, and Luna sorting above Sol reads as though the least capable one
/// were the newest. Higher ranks list first; 0 is the default and is correct
/// for anything that shipped alone.
const RELEASE_DATES: &[(&str, &str, i8)] = &[
    // OpenAI. Same-day family variants follow the lab's capability order.
    // GPT-6.2 Astra/Sol: Nov 17 model release notes:
    // https://help.openai.com/en/articles/9624314-model-release-notes
    ("gpt62astra", "2026-11-17", 2),
    ("gpt62sol", "2026-11-17", 1),
    // GPT-6.1 Terra: Oct 26 release notes (later than GPT-6.1 Sol):
    // https://help.openai.com/en/articles/9624314-model-release-notes
    ("gpt61terra", "2026-10-26", 0),
    ("gpt61sol", "2026-09-29", 0),
    ("gpt6sol", "2026-09-22", 2),
    ("gpt6luna", "2026-09-22", 1),
    ("gpt6astra", "2026-09-03", 0),
    ("gpt56sol", "2026-07-09", 3),
    ("gpt56terra", "2026-07-09", 2),
    ("gpt56luna", "2026-07-09", 1),
    ("gpt56", "2026-07-09", 0),
    ("gpt55", "2026-04-23", 0),
    ("gpt54mini", "2026-03-17", 0),
    ("gpt54nano", "2026-03-17", 0),
    ("gpt54", "2026-03-05", 0),
    // Anthropic
    ("fable51", "2026-09-01", 0),
    ("mythos51", "2026-09-01", 0),
    ("fable5", "2026-06-09", 0),
    ("mythos5", "2026-06-09", 0),
    ("opus45", "2025-11-24", 0),
    ("opus46", "2026-02-05", 0),
    ("opus47", "2026-04-16", 0),
    ("opus48", "2026-05-28", 0),
    ("opus55", "2026-09-22", 0),
    ("opus5", "2026-07-24", 0),
    ("sonnet45", "2025-09-29", 0),
    ("sonnet46", "2026-02-17", 0),
    ("sonnet55", "2026-09-28", 0),
    ("sonnet5", "2026-06-30", 0),
    ("haiku45", "2025-10-15", 0),
    // Google
    ("gemini38flash", "2026-09-02", 0),
    // xAI
    ("grok47", "2026-09-21", 0),
    ("grok46", "2026-08-12", 0),
    ("grok45", "2026-07-08", 0),
    ("grok43", "2026-04-17", 0),
    ("grok420", "2026-03-10", 0),
    ("grokbuild", "2026-05-19", 0),
    ("composer25", "2026-06-01", 0),
];

/// Strip a model id down to the characters that carry identity.
///
/// Ids for the same model differ by separator across routes and vendors --
/// `claude-opus-5`, `claude_opus_5`, `Claude Opus 5`, `gpt-5.6-sol` -- and none
/// of that punctuation distinguishes anything. Dropping it lets one fragment
/// match every spelling.
fn normalize(model_id: &str) -> String {
    model_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// The declared release date for a model id, as Unix seconds.
///
/// `None` means this table does not know the model, which sorts it with the
/// other undated rows rather than guessing a date for it.
pub fn declared_release_date(model_id: &str) -> Option<i64> {
    let normalized = normalize(model_id);
    let (_, date, rank) = RELEASE_DATES
        .iter()
        .filter(|(fragment, _, _)| normalized.contains(fragment))
        .max_by_key(|(fragment, _, _)| fragment.len())?;
    // Rank is folded into the timestamp as seconds rather than returned
    // separately: it only ever needs to order two models that share a date,
    // and every caller already sorts on this one number. Nothing renders it,
    // so the seconds are free.
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()?
        .and_hms_opt(0, 0, 0)
        .map(|date| date.and_utc().timestamp() + i64::from(*rank))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(model_id: &str) -> Option<String> {
        declared_release_date(model_id).map(|seconds| {
            chrono::DateTime::from_timestamp(seconds, 0)
                .expect("declared dates are representable")
                .format("%Y-%m-%d")
                .to_string()
        })
    }

    #[test]
    fn a_family_released_together_orders_by_capability_not_alphabetically() {
        let sol = declared_release_date("gpt-5.6-sol").expect("Sol is dated");
        let terra = declared_release_date("gpt-5.6-terra").expect("Terra is dated");
        let luna = declared_release_date("gpt-5.6-luna").expect("Luna is dated");
        // All three shipped the same day, so without a rank they fall back to
        // name order and list Luna -- the least capable -- above Sol.
        assert!(sol > terra && terra > luna);
        assert_eq!(date("gpt-5.6-luna").as_deref(), Some("2026-07-09"));
        assert_eq!(date("gpt-5.6-sol").as_deref(), Some("2026-07-09"));
    }

    #[test]
    fn a_variant_wins_over_the_family_it_belongs_to() {
        // Longest fragment, not first match: gpt-5.6-sol contains "gpt56" too.
        assert_eq!(date("gpt-5.6-sol").as_deref(), Some("2026-07-09"));
        assert_eq!(date("gpt-5.4-mini").as_deref(), Some("2026-03-17"));
        assert_eq!(date("gpt-5.4").as_deref(), Some("2026-03-05"));
        // Opus 5 must not be answered by the Opus 4.5 row or vice versa.
        assert_eq!(date("claude-opus-5").as_deref(), Some("2026-07-24"));
        assert_eq!(date("claude-opus-4-5").as_deref(), Some("2025-11-24"));
    }

    #[test]
    fn separators_and_case_do_not_change_the_answer() {
        for spelling in ["claude-fable-5-1", "claude_fable_5.1", "Claude Fable 5.1"] {
            assert_eq!(date(spelling).as_deref(), Some("2026-09-01"), "{spelling}");
        }
        for spelling in ["grok-4.6", "grok-4-6", "GROK 4.6"] {
            assert_eq!(date(spelling).as_deref(), Some("2026-08-12"), "{spelling}");
        }
    }

    #[test]
    fn every_grok_420_sku_shares_the_family_date() {
        for sku in [
            "grok-4.20-multi-agent-0309",
            "grok-4.20-0309-reasoning",
            "grok-4.20-0309-non-reasoning",
        ] {
            assert_eq!(date(sku).as_deref(), Some("2026-03-10"), "{sku}");
        }
    }

    #[test]
    fn an_unknown_model_is_undated_rather_than_guessed() {
        assert_eq!(declared_release_date("some-model-nobody-has-heard-of"), None);
        assert_eq!(declared_release_date(""), None);
    }

    #[test]
    fn newly_released_models_have_declared_dates_for_catalog_ordering() {
        for (model_id, expected) in [
            ("gpt-6-sol", "2026-09-22"),
            ("gpt-6-luna", "2026-09-22"),
            ("claude-opus-5-5", "2026-09-22"),
            ("grok-4.7", "2026-09-21"),
            ("gemini-3.8-flash", "2026-09-02"),
        ] {
            assert_eq!(date(model_id).as_deref(), Some(expected), "{model_id}");
        }
    }

    #[test]
    fn chatgpt_subscription_recent_models_sort_before_the_previous_generation() {
        // Regression: absent rows fell into the undated/alphabetical bucket
        // *after* GPT-5.6 even though GPT-6.2 and GPT-6.1 Terra are newer.
        let model_ids = [
            "gpt-6.1-sol",
            "gpt-6-sol",
            "gpt-6-luna",
            "gpt-6-astra",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
            "gpt-6.1-terra",
            "gpt-6.2-astra",
            "gpt-6.2-sol",
        ];
        let mut sorted = model_ids.to_vec();
        sorted.sort_by(|a, b| {
            declared_release_date(b).cmp(&declared_release_date(a)).then_with(|| a.cmp(b))
        });
        assert_eq!(sorted, [
            "gpt-6.2-astra",
            "gpt-6.2-sol",
            "gpt-6.1-terra",
            "gpt-6.1-sol",
            "gpt-6-sol",
            "gpt-6-luna",
            "gpt-6-astra",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
        ]);
        for (model, expected_date) in [
            ("gpt-6.2-astra", "2026-11-17"),
            ("gpt-6.2-sol", "2026-11-17"),
            ("gpt-6.1-terra", "2026-10-26"),
        ] {
            assert_eq!(self::date(model).as_deref(), Some(expected_date));
        }
    }
}
