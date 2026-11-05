//! What survives a compaction, and what goes to the summarizer.
//!
//! The rebuilt prompt is always the same three parts:
//!
//! ```text
//! System Prompt + Checkpoint Summary + Recent Tail
//! ```
//!
//! This module decides the boundary between the last two: which anchors carry
//! forward, how far back the tail reaches, and therefore what is left for the
//! summary to cover. It is deliberately pure — no model call, no clock, no
//! filesystem — because every hard question here is arithmetic over sizes and
//! ordering, and arithmetic is worth testing directly.
//!
//! # The budget
//!
//! Everything that survives shares one budget expressed as a **share of the
//! model's window**, never a flat token count. A fixed figure means opposite
//! things at either end of the range: 60k tokens is most of a 16k model and a
//! rounding error on a 1M one.
//!
//! ```text
//! survivors  30% of the window   tail + anchor chain together
//! tail floor 20% of the window   the tail may never be thinned past this
//! chain cap  10% of the window   the remainder, so the floor always holds
//! ```
//!
//! The chain and the tail compete for the same space, and the tail wins. A
//! checkpoint is a lossy compression of history that is also still on disk;
//! the tail is the model's memory of what it was just doing. Thinning the tail
//! to make room for more checkpoints trades working memory for archive.
//!
//! # Why the tail keeps raw tool calls
//!
//! In every mode, including the one where anchors replace tool output further
//! back. At the end of a long loop the most recent calls carry where the model
//! got to, what it was part-way through, and what it was about to do next. An
//! anchor records what was *learned*; it does not put the model back where it
//! was standing.

/// Which continuity settings are in force. They change what the run-up to a
/// compaction looks like, not what the compaction itself does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContinuityMode {
    /// Periodic anchors fire during the tool loop.
    pub continuity: bool,
    /// Tool calls are retained in context rather than replaced by anchors.
    pub full_transcript: bool,
}

/// One indivisible piece of transcript.
///
/// A complete tool-call group is a single unit because it cannot be split: a
/// `role: "tool"` message whose `tool_call_id` no longer has its assistant
/// message is a request the provider rejects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptUnit {
    /// Index of the first underlying message this unit covers.
    pub start: usize,
    /// One past the last underlying message.
    pub end_exclusive: usize,
    pub tokens: u32,
    /// True when the unit is an assistant tool call plus its results.
    pub is_tool_group: bool,
}

/// An anchor already written during this session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorEntry {
    pub anchor_id: String,
    pub tokens: u32,
    /// Content fingerprint. Byte-identical syntheses collapse to one survivor —
    /// a model that repeats itself should not spend the chain budget twice.
    pub fingerprint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurvivorBudget {
    pub survivors: u32,
    pub tail_floor: u32,
    pub chain_cap: u32,
}

/// Shares of the window. Held as basis points so the arithmetic is exact and
/// the defaults are visible rather than buried in a float literal.
pub const SURVIVOR_SHARE_BP: u32 = 3_000;
pub const TAIL_FLOOR_SHARE_BP: u32 = 2_000;

pub fn survivor_budget(window: u32) -> SurvivorBudget {
    let survivors = window / 10_000 * (SURVIVOR_SHARE_BP / 100);
    // Recomputed without the intermediate truncation for small windows, where
    // dividing first would round a real budget down to nothing.
    let survivors = survivors.max(window.saturating_mul(SURVIVOR_SHARE_BP) / 10_000);
    let tail_floor = window.saturating_mul(TAIL_FLOOR_SHARE_BP) / 10_000;
    SurvivorBudget {
        survivors,
        tail_floor,
        chain_cap: survivors.saturating_sub(tail_floor),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionPlan {
    /// Anchors carried into the rebuilt prompt, oldest first.
    pub kept_anchors: Vec<AnchorEntry>,
    /// Anchors dropped for the chain cap, oldest first. Still on disk.
    pub dropped_anchors: Vec<AnchorEntry>,
    /// Anchors dropped as byte-identical repeats of one already kept.
    pub duplicate_anchors: Vec<AnchorEntry>,
    /// Index into the unit list where the retained tail begins.
    pub tail_start_unit: usize,
    /// Underlying message index where the tail begins; everything before this
    /// is what the checkpoint summary must cover.
    pub tail_start_message: usize,
    pub tail_tokens: u32,
    pub chain_tokens: u32,
    /// True when a single unit was larger than the whole tail budget and was
    /// kept anyway.
    pub tail_exceeded_budget: bool,
}

/// Decide what survives.
///
/// `units` are oldest-first. `anchors` are oldest-first. `window` is the
/// model's context window; a zero window means "unknown", and everything is
/// kept rather than guessing a budget from nothing.
pub fn plan_compaction(
    units: &[TranscriptUnit],
    anchors: &[AnchorEntry],
    window: u32,
    _mode: ContinuityMode,
) -> CompactionPlan {
    if window == 0 {
        return CompactionPlan {
            kept_anchors: anchors.to_vec(),
            dropped_anchors: Vec::new(),
            duplicate_anchors: Vec::new(),
            tail_start_unit: 0,
            tail_start_message: units.first().map(|unit| unit.start).unwrap_or(0),
            tail_tokens: units.iter().map(|unit| unit.tokens).sum(),
            chain_tokens: anchors.iter().map(|anchor| anchor.tokens).sum(),
            tail_exceeded_budget: false,
        };
    }

    let budget = survivor_budget(window);

    // 1. Collapse repeats. The earliest occurrence is the survivor: a later
    //    identical synthesis says nothing the chain does not already carry.
    let mut seen = std::collections::HashSet::new();
    let mut unique = Vec::new();
    let mut duplicate_anchors = Vec::new();
    for anchor in anchors {
        if seen.insert(anchor.fingerprint.clone()) {
            unique.push(anchor.clone());
        } else {
            duplicate_anchors.push(anchor.clone());
        }
    }

    // 2. Trim the chain to its cap, oldest first. The oldest checkpoint covers
    //    the work furthest from what the model is doing now.
    let mut chain_tokens: u32 = unique.iter().map(|anchor| anchor.tokens).sum();
    let mut dropped_anchors = Vec::new();
    let mut kept_anchors: std::collections::VecDeque<AnchorEntry> = unique.into();
    while chain_tokens > budget.chain_cap && !kept_anchors.is_empty() {
        let dropped = kept_anchors.pop_front().expect("non-empty");
        chain_tokens = chain_tokens.saturating_sub(dropped.tokens);
        dropped_anchors.push(dropped);
    }
    let kept_anchors: Vec<AnchorEntry> = kept_anchors.into();

    // 3. Whatever the chain did not use belongs to the tail, and never less
    //    than the floor.
    let tail_budget = budget
        .survivors
        .saturating_sub(chain_tokens)
        .max(budget.tail_floor);

    // 4. Walk backwards taking whole units. The newest unit is always kept
    //    even when it alone exceeds the budget — an empty tail leaves the model
    //    with a summary of work it cannot resume.
    let mut tail_tokens = 0u32;
    let mut tail_start_unit = units.len();
    let mut tail_exceeded_budget = false;
    for (index, unit) in units.iter().enumerate().rev() {
        let next = tail_tokens.saturating_add(unit.tokens);
        if next > tail_budget && tail_start_unit != units.len() {
            break;
        }
        if next > tail_budget {
            tail_exceeded_budget = true;
        }
        tail_tokens = next;
        tail_start_unit = index;
    }

    let tail_start_message = units
        .get(tail_start_unit)
        .map(|unit| unit.start)
        .unwrap_or_else(|| units.last().map(|unit| unit.end_exclusive).unwrap_or(0));

    CompactionPlan {
        kept_anchors,
        dropped_anchors,
        duplicate_anchors,
        tail_start_unit,
        tail_start_message,
        tail_tokens,
        chain_tokens,
        tail_exceeded_budget,
    }
}

/// Group a provider-native message list into indivisible units.
///
/// An assistant message carrying `tool_calls` opens a group; the `role: "tool"`
/// messages answering those ids belong to it. Everything else stands alone.
///
/// The grouping is what makes the tail safe to cut anywhere: dropping a tool
/// result while its assistant message survives leaves a `tool_call_id` the
/// provider will reject, and dropping the assistant message while its results
/// survive is the same failure from the other side.
pub fn units_from_messages(
    messages: &[serde_json::Value],
    estimate: impl Fn(&serde_json::Value) -> u32,
) -> Vec<TranscriptUnit> {
    let mut units: Vec<TranscriptUnit> = Vec::new();
    let mut index = 0usize;
    while index < messages.len() {
        let message = &messages[index];
        let role = message.get("role").and_then(serde_json::Value::as_str).unwrap_or("");
        let call_ids: Vec<&str> = message
            .get("tool_calls")
            .and_then(serde_json::Value::as_array)
            .map(|calls| {
                calls
                    .iter()
                    .filter_map(|call| call.get("id").and_then(serde_json::Value::as_str))
                    .collect()
            })
            .unwrap_or_default();

        if role == "assistant" && !call_ids.is_empty() {
            let mut end = index + 1;
            let mut tokens = estimate(message);
            // Answers may arrive in any order and interleave with nothing else;
            // stop at the first message that is not one of this group's results.
            while end < messages.len() {
                let candidate = &messages[end];
                let is_answer = candidate
                    .get("role")
                    .and_then(serde_json::Value::as_str)
                    == Some("tool")
                    && candidate
                        .get("tool_call_id")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|id| call_ids.contains(&id));
                if !is_answer {
                    break;
                }
                tokens = tokens.saturating_add(estimate(candidate));
                end += 1;
            }
            units.push(TranscriptUnit {
                start: index,
                end_exclusive: end,
                tokens,
                is_tool_group: true,
            });
            index = end;
            continue;
        }

        units.push(TranscriptUnit {
            start: index,
            end_exclusive: index + 1,
            tokens: estimate(message),
            is_tool_group: false,
        });
        index += 1;
    }
    units
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(start: usize, tokens: u32) -> TranscriptUnit {
        TranscriptUnit {
            start,
            end_exclusive: start + 1,
            tokens,
            is_tool_group: false,
        }
    }

    fn tool_group(start: usize, span: usize, tokens: u32) -> TranscriptUnit {
        TranscriptUnit {
            start,
            end_exclusive: start + span,
            tokens,
            is_tool_group: true,
        }
    }

    fn anchor(id: &str, tokens: u32, fingerprint: &str) -> AnchorEntry {
        AnchorEntry {
            anchor_id: id.to_string(),
            tokens,
            fingerprint: fingerprint.to_string(),
        }
    }

    const MODE: ContinuityMode = ContinuityMode {
        continuity: true,
        full_transcript: false,
    };

    fn msg(role: &str) -> serde_json::Value {
        serde_json::json!({ "role": role, "content": "x" })
    }

    fn assistant_with_calls(ids: &[&str]) -> serde_json::Value {
        serde_json::json!({
            "role": "assistant",
            "content": "",
            "tool_calls": ids.iter().map(|id| serde_json::json!({ "id": id })).collect::<Vec<_>>(),
        })
    }

    fn tool_result(id: &str) -> serde_json::Value {
        serde_json::json!({ "role": "tool", "tool_call_id": id, "content": "result" })
    }

    #[test]
    fn a_tool_call_and_its_results_become_one_unit() {
        let messages = vec![
            msg("user"),
            assistant_with_calls(&["call-1", "call-2"]),
            tool_result("call-1"),
            tool_result("call-2"),
            msg("assistant"),
        ];
        let units = units_from_messages(&messages, |_| 100);

        assert_eq!(units.len(), 3);
        assert!(!units[0].is_tool_group);
        assert!(units[1].is_tool_group);
        assert_eq!((units[1].start, units[1].end_exclusive), (1, 4));
        assert_eq!(units[1].tokens, 300, "the group carries its whole cost");
        assert!(!units[2].is_tool_group);
    }

    #[test]
    fn a_result_belonging_to_another_call_ends_the_group() {
        // Otherwise a stray tool message would be swallowed into a group whose
        // assistant never asked for it, and cutting there would strand it.
        let messages = vec![
            assistant_with_calls(&["call-1"]),
            tool_result("call-1"),
            tool_result("call-other"),
        ];
        let units = units_from_messages(&messages, |_| 10);
        assert_eq!(units.len(), 2);
        assert_eq!((units[0].start, units[0].end_exclusive), (0, 2));
        assert!(!units[1].is_tool_group);
    }

    #[test]
    fn an_assistant_message_without_calls_is_its_own_unit() {
        let messages = vec![msg("system"), msg("user"), msg("assistant")];
        let units = units_from_messages(&messages, |_| 10);
        assert_eq!(units.len(), 3);
        assert!(units.iter().all(|unit| !unit.is_tool_group));
    }

    #[test]
    fn grouping_and_planning_together_never_cut_inside_a_group() {
        let messages = vec![
            msg("user"),
            assistant_with_calls(&["call-1"]),
            tool_result("call-1"),
            msg("user"),
        ];
        let units = units_from_messages(&messages, |value| {
            if value.get("role").and_then(serde_json::Value::as_str) == Some("tool") {
                9_000
            } else {
                500
            }
        });
        let plan = plan_compaction(&units, &[], 16_000, MODE);
        // The boundary must land on a unit start, never mid-group.
        assert!(units.iter().any(|unit| unit.start == plan.tail_start_message));
    }

    #[test]
    fn the_budget_is_a_share_of_the_window_at_every_size() {
        // The whole point of the share: the same rule, proportional, with no
        // clamp reintroducing flat behaviour at either end.
        for (window, survivors, floor, cap) in [
            (16_000u32, 4_800u32, 3_200u32, 1_600u32),
            (200_000, 60_000, 40_000, 20_000),
            (1_000_000, 300_000, 200_000, 100_000),
        ] {
            let budget = survivor_budget(window);
            assert_eq!(budget.survivors, survivors, "survivors at {window}");
            assert_eq!(budget.tail_floor, floor, "floor at {window}");
            assert_eq!(budget.chain_cap, cap, "cap at {window}");
        }
    }

    #[test]
    fn the_tail_takes_whole_units_newest_first() {
        let units = vec![unit(0, 5_000), unit(1, 5_000), unit(2, 5_000), unit(3, 5_000)];
        // 200k window: survivors 60k, no anchors, so the tail may take 60k.
        let plan = plan_compaction(&units, &[], 200_000, MODE);
        assert_eq!(plan.tail_start_unit, 0, "everything fits");
        assert_eq!(plan.tail_tokens, 20_000);
        assert!(!plan.tail_exceeded_budget);
    }

    #[test]
    fn an_oversized_tail_stops_at_a_unit_boundary() {
        // 16k window: survivors 4,800, floor 3,200, no anchors → tail 4,800.
        let units = vec![unit(0, 2_000), unit(1, 2_000), unit(2, 2_000)];
        let plan = plan_compaction(&units, &[], 16_000, MODE);
        // Two newest fit (4,000); a third would reach 6,000.
        assert_eq!(plan.tail_start_unit, 1);
        assert_eq!(plan.tail_tokens, 4_000);
        assert_eq!(plan.tail_start_message, 1);
    }

    #[test]
    fn a_tool_group_is_never_split() {
        // The group spans messages 1..4 and is taken whole or not at all —
        // a tool result without its assistant message is a rejected request.
        let units = vec![unit(0, 1_000), tool_group(1, 3, 3_000), unit(4, 500)];
        let plan = plan_compaction(&units, &[], 16_000, MODE);
        assert_eq!(plan.tail_start_unit, 0);
        assert_eq!(plan.tail_start_message, 0);

        // Tighten the budget until the group cannot fit: the tail starts after
        // it rather than part-way through.
        let big = vec![unit(0, 1_000), tool_group(1, 3, 9_000), unit(4, 500)];
        let plan = plan_compaction(&big, &[], 16_000, MODE);
        assert_eq!(plan.tail_start_unit, 2, "the group is excluded whole");
        assert_eq!(plan.tail_start_message, 4);
    }

    #[test]
    fn the_newest_unit_is_kept_even_when_it_alone_is_too_large() {
        // An empty tail would leave the model a summary of work it cannot
        // resume, which is worse than one oversized turn.
        let units = vec![unit(0, 1_000), unit(1, 99_000)];
        let plan = plan_compaction(&units, &[], 16_000, MODE);
        assert_eq!(plan.tail_start_unit, 1);
        assert_eq!(plan.tail_tokens, 99_000);
        assert!(plan.tail_exceeded_budget, "the overrun is reported, not hidden");
    }

    #[test]
    fn byte_identical_anchors_collapse_to_one() {
        let anchors = vec![
            anchor("a1", 500, "same"),
            anchor("a2", 500, "same"),
            anchor("a3", 500, "different"),
        ];
        let plan = plan_compaction(&[unit(0, 100)], &anchors, 200_000, MODE);
        assert_eq!(
            plan.kept_anchors.iter().map(|a| a.anchor_id.as_str()).collect::<Vec<_>>(),
            vec!["a1", "a3"],
        );
        assert_eq!(plan.duplicate_anchors.len(), 1);
        assert_eq!(plan.duplicate_anchors[0].anchor_id, "a2");
    }

    #[test]
    fn the_chain_drops_its_oldest_when_it_reaches_the_cap() {
        // 200k window → chain cap 20k. Five 6k anchors is 30k.
        let anchors: Vec<AnchorEntry> = (1..=5)
            .map(|index| anchor(&format!("a{index}"), 6_000, &format!("f{index}")))
            .collect();
        let plan = plan_compaction(&[unit(0, 100)], &anchors, 200_000, MODE);

        assert_eq!(
            plan.dropped_anchors.iter().map(|a| a.anchor_id.as_str()).collect::<Vec<_>>(),
            vec!["a1", "a2"],
            "oldest go first",
        );
        assert_eq!(
            plan.kept_anchors.iter().map(|a| a.anchor_id.as_str()).collect::<Vec<_>>(),
            vec!["a3", "a4", "a5"],
        );
        assert!(plan.chain_tokens <= survivor_budget(200_000).chain_cap);
    }

    #[test]
    fn the_tail_floor_holds_however_long_the_chain_gets() {
        // The failure this prevents: a chain that grows every compaction until
        // the tail is squeezed to nothing and the model works from summaries.
        let anchors: Vec<AnchorEntry> = (1..=40)
            .map(|index| anchor(&format!("a{index}"), 6_000, &format!("f{index}")))
            .collect();
        let units: Vec<TranscriptUnit> = (0..30).map(|index| unit(index, 2_000)).collect();
        let plan = plan_compaction(&units, &anchors, 200_000, MODE);

        let budget = survivor_budget(200_000);
        assert!(plan.chain_tokens <= budget.chain_cap);
        assert!(
            plan.tail_tokens >= budget.tail_floor,
            "tail {} fell below the floor {}",
            plan.tail_tokens,
            budget.tail_floor,
        );
    }

    #[test]
    fn an_unknown_window_keeps_everything_rather_than_guessing() {
        let units = vec![unit(0, 1_000), unit(1, 1_000)];
        let anchors = vec![anchor("a1", 500, "f1")];
        let plan = plan_compaction(&units, &anchors, 0, MODE);
        assert_eq!(plan.tail_start_unit, 0);
        assert_eq!(plan.kept_anchors.len(), 1);
        assert!(plan.dropped_anchors.is_empty());
    }

    #[test]
    fn the_mode_does_not_change_the_compaction_itself() {
        // continuity and fullTranscript decide what the run-up looks like —
        // whether periodic anchors reclaim or accumulate — not what survives
        // once a compaction actually runs.
        let units = vec![unit(0, 2_000), unit(1, 2_000), unit(2, 2_000)];
        let anchors = vec![anchor("a1", 500, "f1")];
        let baseline = plan_compaction(&units, &anchors, 16_000, MODE);
        for continuity in [true, false] {
            for full_transcript in [true, false] {
                let plan = plan_compaction(
                    &units,
                    &anchors,
                    16_000,
                    ContinuityMode { continuity, full_transcript },
                );
                assert_eq!(plan, baseline, "continuity={continuity} full={full_transcript}");
            }
        }
    }
}
