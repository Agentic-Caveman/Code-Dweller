use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use serde::{Deserialize, Serialize};
use std::fs;
use tauri::State;

/// Legacy continuity-tier vocabulary retained for persisted-config
/// compatibility and the anchor engine's repair/finalization mechanics.
/// Active Local and Frontier scheduling is defined by explicit policy fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ContinuityTier {
    Aggressive,
    Balanced,
    Light,
    Off,
}

impl Default for ContinuityTier {
    fn default() -> Self {
        ContinuityTier::Balanced
    }
}

/// Legacy threshold shape retained by SegmentAnchorState. Active Local and
/// Frontier synthesis schedules no longer use these old call/percentage
/// values; the repair/finalization flags and enabled/disabled shape remain
/// useful to the anchor engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContinuityThresholds {
    /// Call-count gate trigger, or `None` when periodic gating is off.
    pub gate_call_interval: Option<u32>,
    pub gate_pressure_percent: Option<u32>,
    pub gate_pressure_min_calls: Option<u32>,
    pub gate_force_percent: Option<u32>,
    /// Whether synthesis-anchor repair retries are enabled.
    pub synthesis_repair_enabled: bool,
    /// Whether an anchored final-answer finalization pass runs when no anchors
    /// exist yet. `Off` disables this so normal tool-loop completion behavior
    /// is fully unaffected by continuity protection.
    pub anchored_finalization_enabled: bool,
}

impl ContinuityTier {
    pub fn thresholds(self) -> ContinuityThresholds {
        match self {
            ContinuityTier::Aggressive => ContinuityThresholds {
                gate_call_interval: Some(16),
                gate_pressure_percent: Some(55),
                gate_pressure_min_calls: Some(6),
                gate_force_percent: Some(68),
                synthesis_repair_enabled: true,
                anchored_finalization_enabled: true,
            },
            ContinuityTier::Balanced => ContinuityThresholds {
                gate_call_interval: Some(24),
                gate_pressure_percent: Some(60),
                gate_pressure_min_calls: Some(8),
                gate_force_percent: Some(72),
                synthesis_repair_enabled: true,
                anchored_finalization_enabled: true,
            },
            ContinuityTier::Light => ContinuityThresholds {
                gate_call_interval: Some(32),
                gate_pressure_percent: Some(68),
                gate_pressure_min_calls: Some(12),
                gate_force_percent: Some(80),
                synthesis_repair_enabled: true,
                anchored_finalization_enabled: true,
            },
            ContinuityTier::Off => ContinuityThresholds {
                gate_call_interval: None,
                gate_pressure_percent: None,
                gate_pressure_min_calls: None,
                gate_force_percent: None,
                synthesis_repair_enabled: false,
                anchored_finalization_enabled: false,
            },
        }
    }

    /// Legacy route-aware threshold resolution retained by SegmentAnchorState.
    /// Inference now supplies an enabled repair-capable tier internally while
    /// Local/Frontier scheduling is handled by their explicit policy fields.
    pub fn thresholds_for_route(self, route_is_frontier: bool) -> ContinuityThresholds {
        let mut thresholds = self.thresholds();
        if route_is_frontier {
            thresholds.gate_call_interval = None;
        }
        thresholds
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationConfig {
    pub temperature: f64,
    /// 0 means "auto" — follow the context window length. Positive value is user-set.
    pub max_tokens: u32,
    pub top_k: u32,
    pub top_p: f64,
    pub min_p: f64,
    pub repeat_penalty: f64,
    pub presence_penalty: f64,
    #[serde(default)]
    pub stop: Vec<String>,
    /// Legacy persisted tier retained for generation-config compatibility.
    /// Local and Frontier now derive their active continuity policies from
    /// explicit fields below; inference no longer uses this tier to schedule
    /// synthesis.
    #[serde(default)]
    pub continuity_tier: ContinuityTier,
    /// Local "Keep full tool transcript" policy. This answers what the active
    /// history carries; synthesis cadence is configured independently below.
    ///
    /// Unchecked (the default) is **not** a discard: history carries the §6.1
    /// evidence index instead, and every output stays retrievable by
    /// `toolCallId` via `read_tool_output`. Checked retains the exact
    /// provider-native tool-call and tool-result messages captured at
    /// execution time, replayed in their original order while context policy
    /// permits.
    ///
    /// Off by default because cost here is genuinely unmeasured: §6.3.1's
    /// 20:1 creation-over-carry result is about anchors and does not transfer
    /// to a verbatim transcript, which is potentially orders of magnitude
    /// larger and also drives context consumption, cache writes, latency and
    /// compaction frequency.
    #[serde(default)]
    pub keep_full_tool_transcript: bool,
    /// Local same-turn tool-call compaction. A validated pressure synthesis
    /// may replace all complete tool pairs it covers in the current segment.
    /// New configs default to true as part of the Balanced Local preset;
    /// explicitly persisted legacy values are preserved.
    #[serde(default)]
    pub tool_call_compaction: bool,
    /// Local continuity mirrors Frontier structurally but uses two proactive
    /// synthesis cadences because local inference has no provider cache-write
    /// cost and often runs with much smaller context windows.
    ///
    /// The UI derives Aggressive/Balanced/Light/Off/Custom from these values
    /// plus the existing Local transcript/compaction fields:
    ///
    /// Aggressive = full transcript, periodic synthesis (25% or 24 calls),
    ///              no turn compaction
    /// Balanced   = indexed transcript, periodic synthesis (25% or 24 calls),
    ///              turn compaction
    /// Light      = indexed transcript, no periodic synthesis, turn compaction
    /// Off        = indexed transcript, no periodic synthesis, no turn compaction
    #[serde(default = "default_local_periodic_synthesis")]
    pub local_periodic_synthesis: bool,
    #[serde(default = "default_local_periodic_context_enabled")]
    pub local_periodic_context_enabled: bool,
    #[serde(default = "default_local_periodic_context_percent")]
    pub local_periodic_context_percent: u32,
    #[serde(default = "default_local_periodic_tool_calls_enabled")]
    pub local_periodic_tool_calls_enabled: bool,
    #[serde(default = "default_local_periodic_tool_calls")]
    pub local_periodic_tool_calls: u32,
    /// Frontier continuity is deliberately separate from Local. Frontier
    /// models pay provider/cache costs that local KV does not, so the Local
    /// tier must never silently decide Frontier transcript retention.
    ///
    /// These three fields are the editable Frontier policy. The UI derives
    /// Aggressive/Balanced/Light/Off/Custom from their combination:
    ///
    /// Aggressive = full transcript, no periodic synthesis, no turn compaction
    /// Balanced   = indexed transcript, quarter-window work synthesis, turn compaction
    /// Light      = indexed transcript, no periodic synthesis, turn compaction
    /// Off        = indexed transcript, no periodic synthesis, no turn compaction
    ///
    /// Auto-compaction is session-wide and remains an independent preference.
    #[serde(default)]
    pub frontier_keep_full_tool_transcript: bool,
    #[serde(default = "default_frontier_periodic_synthesis")]
    pub frontier_periodic_synthesis: bool,
    #[serde(default = "default_frontier_tool_call_compaction")]
    pub frontier_tool_call_compaction: bool,
    /// Per-request llama.cpp thinking-token ceiling (`thinking_budget_tokens`)
    /// for local models. `None` = Auto (no explicit per-request budget; the
    /// server's unrestricted default applies), a positive integer caps
    /// reasoning tokens for that request, and `-1` is llama.cpp's explicit
    /// unlimited. `0` is deliberately not a representable choice: turning
    /// reasoning off belongs to the composer's per-role reasoning control,
    /// not to a token budget. Missing on legacy settings files resolves to
    /// `None` (Auto), which is what those files always did.
    #[serde(default)]
    pub reasoning_budget: Option<i64>,
}

const fn default_frontier_periodic_synthesis() -> bool {
    true
}

const fn default_frontier_tool_call_compaction() -> bool {
    true
}

const fn default_local_periodic_synthesis() -> bool {
    true
}

const fn default_local_periodic_context_enabled() -> bool {
    true
}

const fn default_local_periodic_context_percent() -> u32 {
    25
}

const fn default_local_periodic_tool_calls_enabled() -> bool {
    true
}

const fn default_local_periodic_tool_calls() -> u32 {
    24
}

impl Default for GenerationConfig {
    fn default() -> Self {
        Self {
            temperature: 0.7,
            max_tokens: 0,
            top_k: 40,
            top_p: 0.95,
            min_p: 0.05,
            repeat_penalty: 1.1,
            presence_penalty: 0.0,
            stop: vec![],
            continuity_tier: ContinuityTier::default(),
            keep_full_tool_transcript: false,
            tool_call_compaction: true,
            local_periodic_synthesis: true,
            local_periodic_context_enabled: true,
            local_periodic_context_percent: 25,
            local_periodic_tool_calls_enabled: true,
            local_periodic_tool_calls: 24,
            frontier_keep_full_tool_transcript: false,
            frontier_periodic_synthesis: true,
            frontier_tool_call_compaction: true,
            reasoning_budget: None,
        }
    }
}

fn config_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.config.join("generation-config.json")
}

/// llama.cpp applies the repeat penalty as a *divisor*, so "disabled" is 1.0 —
/// unlike `min_p` and `presence_penalty`, whose disabled value really is 0.0.
/// A literal 0 therefore divides every logit in the `repeat_last_n` window by
/// zero: sampling collapses into whichever prompt tokens are in that window and
/// the model emits degenerate function-word fragments with no visible answer.
///
/// Model cards that say `repeat_penalty=disabled` mean 1.0, so a 0 typed into
/// the settings field is a plausible mistake with a catastrophic, silent, and
/// model-independent effect — it breaks every local model at once. The MCC
/// surfaces it as a validation error; this is the load-side net that also heals
/// a 0 already persisted by an earlier build, which no amount of UI validation
/// can reach.
pub(crate) fn is_valid_repeat_penalty(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

fn normalize(raw: serde_json::Value) -> GenerationConfig {
    let defaults = GenerationConfig::default();
    let temperature = raw
        .get("temperature")
        .and_then(|v| v.as_f64())
        .unwrap_or(defaults.temperature);
    let max_tokens = raw
        .get("maxTokens")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32)
        .unwrap_or(defaults.max_tokens);
    let top_k = raw
        .get("topK")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32)
        .unwrap_or(defaults.top_k);
    let top_p = raw
        .get("topP")
        .and_then(|v| v.as_f64())
        .unwrap_or(defaults.top_p);
    let min_p = raw
        .get("minP")
        .and_then(|v| v.as_f64())
        .unwrap_or(defaults.min_p);
    let repeat_penalty = raw
        .get("repeatPenalty")
        .and_then(|v| v.as_f64())
        .filter(|value| is_valid_repeat_penalty(*value))
        .unwrap_or(defaults.repeat_penalty);
    let presence_penalty = raw
        .get("presencePenalty")
        .and_then(|v| v.as_f64())
        .unwrap_or(defaults.presence_penalty);
    let stop = raw
        .get("stop")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    // Missing key, unrecognized string, or a legacy settings file written
    // before this field existed: all resolve to Balanced (defaults.continuity_tier).
    let continuity_tier = raw
        .get("continuityTier")
        .and_then(|v| v.as_str())
        .and_then(|s| match s {
            "aggressive" => Some(ContinuityTier::Aggressive),
            "balanced" => Some(ContinuityTier::Balanced),
            "light" => Some(ContinuityTier::Light),
            "off" => Some(ContinuityTier::Off),
            _ => None,
        })
        .unwrap_or(defaults.continuity_tier);
    // §6.4: absent on every settings file written before this control existed,
    // which resolves to `false` — the compact evidence index, i.e. exactly the
    // behaviour those files already had.
    let keep_full_tool_transcript = raw
        .get("keepFullToolTranscript")
        .and_then(|v| v.as_bool())
        .unwrap_or(defaults.keep_full_tool_transcript);
    let tool_call_compaction = raw
        .get("toolCallCompaction")
        .and_then(|v| v.as_bool())
        .unwrap_or(defaults.tool_call_compaction);
    let local_periodic_synthesis = raw
        .get("localPeriodicSynthesis")
        .and_then(|v| v.as_bool())
        .unwrap_or_else(|| {
            matches!(
                continuity_tier,
                ContinuityTier::Aggressive | ContinuityTier::Balanced
            )
        });
    let local_periodic_context_enabled = raw
        .get("localPeriodicContextEnabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(defaults.local_periodic_context_enabled);
    let local_periodic_context_percent = raw
        .get("localPeriodicContextPercent")
        .and_then(|v| v.as_u64())
        .map(|v| (v as u32).clamp(1, 100))
        .unwrap_or(defaults.local_periodic_context_percent);
    let local_periodic_tool_calls_enabled = raw
        .get("localPeriodicToolCallsEnabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(defaults.local_periodic_tool_calls_enabled);
    let local_periodic_tool_calls = raw
        .get("localPeriodicToolCalls")
        .and_then(|v| v.as_u64())
        .map(|v| (v as u32).clamp(1, 10_000))
        .unwrap_or(defaults.local_periodic_tool_calls);
    let frontier_keep_full_tool_transcript = raw
        .get("frontierKeepFullToolTranscript")
        .and_then(|v| v.as_bool())
        .unwrap_or(defaults.frontier_keep_full_tool_transcript);
    let frontier_periodic_synthesis = raw
        .get("frontierPeriodicSynthesis")
        .and_then(|v| v.as_bool())
        .unwrap_or(defaults.frontier_periodic_synthesis);
    let frontier_tool_call_compaction = raw
        .get("frontierToolCallCompaction")
        .and_then(|v| v.as_bool())
        .unwrap_or(defaults.frontier_tool_call_compaction);
    // Auto (absent/null) unless the value is a positive budget or llama.cpp's
    // explicit unlimited (-1). Anything else — 0, other negatives, non-numbers
    // — degrades to Auto rather than smuggling a disabled-reasoning meaning in.
    let reasoning_budget = raw
        .get("reasoningBudget")
        .and_then(|v| v.as_i64())
        .filter(|budget| *budget > 0 || *budget == -1);
    GenerationConfig {
        temperature,
        max_tokens,
        top_k,
        top_p,
        min_p,
        repeat_penalty,
        presence_penalty,
        stop,
        continuity_tier,
        keep_full_tool_transcript,
        tool_call_compaction,
        local_periodic_synthesis,
        local_periodic_context_enabled,
        local_periodic_context_percent,
        local_periodic_tool_calls_enabled,
        local_periodic_tool_calls,
        frontier_keep_full_tool_transcript,
        frontier_periodic_synthesis,
        frontier_tool_call_compaction,
        reasoning_budget,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_positive_repeat_penalty_falls_back_to_default() {
        // A settings file written while the field accepted 0 ("disabled" on the
        // model card) must not carry that 0 into the sampler on load.
        for bad in [0.0, -0.5] {
            let raw = serde_json::json!({ "repeatPenalty": bad });
            assert_eq!(
                normalize(raw).repeat_penalty,
                GenerationConfig::default().repeat_penalty,
            );
        }
    }

    #[test]
    fn positive_repeat_penalty_is_preserved() {
        let raw = serde_json::json!({ "repeatPenalty": 1.05 });
        assert_eq!(normalize(raw).repeat_penalty, 1.05);
    }

    #[test]
    fn missing_legacy_continuity_tier_resolves_to_balanced() {
        // Legacy settings blob with no continuityTier key at all.
        let legacy = serde_json::json!({
            "temperature": 0.5,
            "maxTokens": 100,
            "topK": 40,
            "topP": 0.9,
            "minP": 0.05,
            "repeatPenalty": 1.1,
            "presencePenalty": 0.0,
            "stop": []
        });
        let config = normalize(legacy);
        assert_eq!(config.continuity_tier, ContinuityTier::Balanced);
    }

    #[test]
    fn unrecognized_continuity_tier_value_resolves_to_balanced() {
        let malformed = serde_json::json!({ "continuityTier": "nonsense" });
        let config = normalize(malformed);
        assert_eq!(config.continuity_tier, ContinuityTier::Balanced);
    }

    #[test]
    fn recognized_continuity_tier_values_round_trip() {
        for (raw, expected) in [
            ("aggressive", ContinuityTier::Aggressive),
            ("balanced", ContinuityTier::Balanced),
            ("light", ContinuityTier::Light),
            ("off", ContinuityTier::Off),
        ] {
            let config = normalize(serde_json::json!({ "continuityTier": raw }));
            assert_eq!(config.continuity_tier, expected);
        }
    }

    /// The spec §6.4 table, asserted row by row. It is the settings surface's
    /// published contract — the help text and the tier labels mean these
    /// numbers — so drift here is a documentation lie, not just a tuning
    /// change.
    #[test]
    fn tier_thresholds_match_the_published_spec_table() {
        for (tier, cadence, pressure, forced) in [
            (ContinuityTier::Aggressive, 16, 55, 68),
            (ContinuityTier::Balanced, 24, 60, 72),
            (ContinuityTier::Light, 32, 68, 80),
        ] {
            let t = tier.thresholds();
            assert_eq!(t.gate_call_interval, Some(cadence), "cadence for {tier:?}");
            assert_eq!(
                t.gate_pressure_percent,
                Some(pressure),
                "pressure trigger for {tier:?}"
            );
            assert_eq!(t.gate_force_percent, Some(forced), "forced for {tier:?}");
            assert!(t.synthesis_repair_enabled);
            assert!(t.anchored_finalization_enabled);
        }
    }

    #[test]
    fn off_tier_disables_all_gating() {
        let t = ContinuityTier::Off.thresholds();
        assert!(t.gate_call_interval.is_none());
        assert!(t.gate_pressure_percent.is_none());
        assert!(t.gate_pressure_min_calls.is_none());
        assert!(t.gate_force_percent.is_none());
        assert!(!t.synthesis_repair_enabled);
        assert!(!t.anchored_finalization_enabled);
    }

    // §6.4: the two controls are independent. A settings file may carry any
    // combination, and neither one may be inferred from the other — "Off +
    // full transcript" (no synthesis at all, nothing discarded) is an
    // explicitly coherent choice, not a contradiction to normalize away.
    #[test]
    fn keep_full_tool_transcript_defaults_off_on_legacy_settings() {
        let legacy = serde_json::json!({ "temperature": 0.7 });
        assert!(!normalize(legacy).keep_full_tool_transcript);
    }

    #[test]
    fn keep_full_tool_transcript_is_independent_of_the_tier() {
        for (tier, keep) in [
            ("off", true),
            ("off", false),
            ("aggressive", true),
            ("light", false),
        ] {
            let config = normalize(serde_json::json!({
                "continuityTier": tier,
                "keepFullToolTranscript": keep,
            }));
            assert_eq!(config.keep_full_tool_transcript, keep);
        }
    }

    #[test]
    fn keep_full_tool_transcript_round_trips_through_serialization() {
        let mut config = GenerationConfig::default();
        config.keep_full_tool_transcript = true;
        let raw = serde_json::to_value(&config).unwrap();
        assert_eq!(raw.get("keepFullToolTranscript"), Some(&serde_json::json!(true)));
        assert!(normalize(raw).keep_full_tool_transcript);
    }

    #[test]
    fn tool_call_compaction_defaults_on_for_new_balanced_local_policy() {
        let legacy = serde_json::json!({ "temperature": 0.7 });
        assert!(normalize(legacy).tool_call_compaction);
    }

    #[test]
    fn tool_call_compaction_round_trips_through_serialization() {
        let mut config = GenerationConfig::default();
        config.tool_call_compaction = true;
        let raw = serde_json::to_value(&config).unwrap();
        assert_eq!(raw.get("toolCallCompaction"), Some(&serde_json::json!(true)));
        assert!(normalize(raw).tool_call_compaction);
    }

    #[test]
    fn frontier_legacy_defaults_resolve_to_balanced_preset() {
        let legacy = normalize(serde_json::json!({ "temperature": 0.7 }));
        assert!(!legacy.frontier_keep_full_tool_transcript);
        assert!(legacy.frontier_periodic_synthesis);
        assert!(legacy.frontier_tool_call_compaction);
    }

    #[test]
    fn frontier_continuity_controls_round_trip_independently() {
        let mut config = GenerationConfig::default();
        config.frontier_keep_full_tool_transcript = true;
        config.frontier_periodic_synthesis = false;
        config.frontier_tool_call_compaction = false;
        let raw = serde_json::to_value(&config).unwrap();
        assert_eq!(
            raw.get("frontierKeepFullToolTranscript"),
            Some(&serde_json::json!(true))
        );
        assert_eq!(
            raw.get("frontierPeriodicSynthesis"),
            Some(&serde_json::json!(false))
        );
        assert_eq!(
            raw.get("frontierToolCallCompaction"),
            Some(&serde_json::json!(false))
        );
        let normalized = normalize(raw);
        assert!(normalized.frontier_keep_full_tool_transcript);
        assert!(!normalized.frontier_periodic_synthesis);
        assert!(!normalized.frontier_tool_call_compaction);
    }

    #[test]
    fn local_legacy_defaults_resolve_to_balanced_preset() {
        let legacy = normalize(serde_json::json!({
            "temperature": 0.7,
            "continuityTier": "balanced"
        }));
        assert!(!legacy.keep_full_tool_transcript);
        assert!(legacy.local_periodic_synthesis);
        assert!(legacy.local_periodic_context_enabled);
        assert_eq!(legacy.local_periodic_context_percent, 25);
        assert!(legacy.local_periodic_tool_calls_enabled);
        assert_eq!(legacy.local_periodic_tool_calls, 24);
        assert!(legacy.tool_call_compaction);
    }

    #[test]
    fn local_continuity_controls_round_trip_independently() {
        let mut config = GenerationConfig::default();
        config.keep_full_tool_transcript = true;
        config.local_periodic_synthesis = true;
        config.local_periodic_context_enabled = false;
        config.local_periodic_context_percent = 40;
        config.local_periodic_tool_calls_enabled = true;
        config.local_periodic_tool_calls = 12;
        config.tool_call_compaction = false;
        let raw = serde_json::to_value(&config).unwrap();
        let normalized = normalize(raw);
        assert!(normalized.keep_full_tool_transcript);
        assert!(normalized.local_periodic_synthesis);
        assert!(!normalized.local_periodic_context_enabled);
        assert_eq!(normalized.local_periodic_context_percent, 40);
        assert!(normalized.local_periodic_tool_calls_enabled);
        assert_eq!(normalized.local_periodic_tool_calls, 12);
        assert!(!normalized.tool_call_compaction);
    }

    #[test]
    fn legacy_settings_without_reasoning_budget_load_as_auto() {
        // Every settings file written before the control existed: no key at
        // all must resolve to Auto (None), which is exactly what those
        // generations were doing — no explicit per-request budget.
        let legacy = serde_json::json!({ "temperature": 0.7, "maxTokens": 100 });
        assert_eq!(normalize(legacy).reasoning_budget, None);
        assert_eq!(
            normalize(serde_json::json!({ "reasoningBudget": null })).reasoning_budget,
            None
        );
    }

    #[test]
    fn reasoning_budget_positive_values_and_unlimited_round_trip() {
        for budget in [1024i64, 8192, 32_768, -1] {
            let raw = serde_json::to_value(GenerationConfig { reasoning_budget: Some(budget), ..GenerationConfig::default() }).unwrap();
            assert_eq!(raw.get("reasoningBudget"), Some(&serde_json::json!(budget)));
            assert_eq!(normalize(raw).reasoning_budget, Some(budget));
        }
    }

    #[test]
    fn reasoning_budget_zero_and_invalid_values_degrade_to_auto() {
        // 0 is deliberately not a choice: enable/disable lives in the composer
        // reasoning control, and 0 must never read as "no thinking".
        for bad in [0i64, -5, -1024] {
            assert_eq!(normalize(serde_json::json!({ "reasoningBudget": bad })).reasoning_budget, None);
        }
        assert_eq!(
            normalize(serde_json::json!({ "reasoningBudget": "8192" })).reasoning_budget,
            None
        );
    }
}

/// Plain (non-`tauri::command`) accessor so backend call sites that only have
/// `&CodeDwellerPaths` — not a `State<'_, CodeDwellerPaths>` — can read the
/// persisted config directly (e.g. to snapshot the continuity tier once at
/// inference-run start).
pub fn read_generation_config(paths: &CodeDwellerPaths) -> GenerationConfig {
    let path = config_path(paths);
    if !path.exists() {
        return GenerationConfig::default();
    }
    fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .map(normalize)
        .unwrap_or_default()
}

#[tauri::command]
pub fn load_generation_config(paths: State<'_, CodeDwellerPaths>) -> GenerationConfig {
    read_generation_config(paths.inner())
}

#[tauri::command]
pub fn save_generation_config(
    paths: State<'_, CodeDwellerPaths>,
    config: GenerationConfig,
) -> CommandResult<GenerationConfig> {
    fs::create_dir_all(&paths.config)
        .map_err(|e| CommandError::ModelProfileFailed(format!("create config dir: {e}")))?;
    let body = serde_json::to_vec_pretty(&config).map_err(|e| {
        CommandError::ModelProfileFailed(format!("serialize generation config: {e}"))
    })?;
    fs::write(config_path(paths.inner()), &body).map_err(|e| {
        CommandError::ModelProfileFailed(format!("write generation-config.json: {e}"))
    })?;
    Ok(config)
}
