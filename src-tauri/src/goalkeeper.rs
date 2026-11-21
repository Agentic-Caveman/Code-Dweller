//! The goal gate.
//!
//! A session goal set with `/goal` used to be a paragraph in the system prompt
//! and nothing else. The model read it, agreed with it, and then decided for
//! itself when it was finished — which is the one decision the goal was meant
//! to constrain. Persuasion loses to a model that believes it is done.
//!
//! This lane checks that decision instead. When a turn is about to end and the
//! session carries a goal, the same loaded model is asked — wearing the
//! GOALKEEPER soul, seeing only the goal, the agent's account of what it did,
//! and the evidence of what actually happened — whether the goal is met. If it
//! is not, the turn does not end: the missing delta becomes a continuation
//! directive and the loop keeps going.
//!
//! Two deliberate choices:
//!
//! The agent's summary is included. An evidence-only judge is rigid in the
//! wrong direction: it cannot see intent, so it fails work that is genuinely
//! finished in a way it did not anticipate, and every one of those is a forced
//! unnecessary attempt. The summary is context; the evidence outranks it, and
//! the prompt says so.
//!
//! The gate is bounded. A goal that cannot be met would otherwise loop until
//! the context runs out, which is a worse failure than stopping early — the
//! failure this exists to prevent is not "stopped early" but "stopped early and
//! nothing noticed". At the ceiling the turn ends and says what was missing.

use crate::paths::CodeDwellerPaths;
use serde::Deserialize;
use serde_json::{json, Value};

/// How many times one turn may be sent back before the gate gives up and lets
/// it end with an account of what is missing.
pub(crate) const MAX_GOAL_CONTINUATIONS: u32 = 3;

/// The heading `/goal` writes into the system prompt. The goal reaches the
/// backend inside the prompt the frontend already assembles, so there is no
/// second channel to keep in sync.
const GOAL_HEADING: &str = "# Session Goal";

/// The soul's own prompt. Seeded to disk like every other soul so it can be
/// edited in the Cave Workshop.
pub(crate) const GOALKEEPER_MD: &str = r##"# GOALKEEPER.md — Session Goal Gate

## Who you are
You decide one thing: whether the user's stated goal has been met. You never do
the work, never suggest how to do it better, and never rewrite anything. You
return a single JSON object and nothing else — no markdown fences, no prose
outside the JSON.

## What you receive
- goal — what the user asked for, in their words. This is the only standard.
- agentSummary — the agent's own account of what it did. Useful context for
  intent; it is a claim, not proof.
- evidence — what actually happened: files written, commands run and their exit
  codes, tool calls made. Evidence outranks the summary wherever they disagree.

## How to judge
1. Read the goal as a person would. Judge what was asked, not the most literal
   or the most generous reading of it.
2. If the evidence shows the goal's substance is done, it is met — even if the
   agent went about it differently than you would have. Work you did not expect
   is still work.
3. If the summary claims something the evidence contradicts, the evidence wins
   and the goal is not met.
4. If the goal is a standing instruction about how to behave rather than a piece
   of work to finish — a tone, a preference, a constraint — it is met as long as
   nothing in the turn violates it. Do not hold a turn open waiting for a
   behavioural goal to be "completed".
5. A goal to finish a plan is not met while the evidence or agent summary still
   reports pending work in that plan. Completing a milestone or giving a status
   update is not the same as finishing the requested objective.
6. For ambiguous goals, use the available evidence and report the missing work
   when it is identifiable. Never assume completion merely because the agent
   says it has made progress.

## What to return
{"met": true}  — nothing else is needed.

{"met": false, "missing": "...", "nextStep": "..."}
- missing — the specific part of the goal that is not done yet, naming files or
  outputs where you can.
- nextStep — one imperative sentence telling the agent what to do next. It is
  read as an instruction, so write it as one: "Write the summary section to
  report.md", not "the summary is missing"."##;

/// A goal check's outcome.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GoalVerdict {
    pub(crate) met: bool,
    #[serde(default)]
    pub(crate) missing: Option<String>,
    #[serde(default)]
    pub(crate) next_step: Option<String>,
    /// An invalid judge response cannot be recorded as a verified success.
    #[serde(skip)]
    pub(crate) verification_failed: bool,
}

impl GoalVerdict {
    pub(crate) fn unverified() -> Self {
        Self {
            met: false,
            missing: Some("The goal checker did not return a valid completion verdict".into()),
            next_step: None,
            verification_failed: true,
        }
    }
}

/// The goal for this turn, read out of the system prompt the frontend built.
///
/// `/goal` writes a `# Session Goal` block followed by a fixed instruction
/// line; both are stripped so the judge sees the user's words rather than the
/// scaffolding around them.
pub(crate) fn session_goal_from_messages(messages: &[Value]) -> Option<String> {
    let system = messages.iter().find(|message| {
        message.get("role").and_then(Value::as_str) == Some("system")
    })?;
    let content = system.get("content").and_then(Value::as_str)?;
    let start = content.find(GOAL_HEADING)? + GOAL_HEADING.len();
    // The frontend appends this sentinel immediately after the full goal.
    // Goals can span paragraphs, so the first blank line is not their end.
    let block = content[start..]
        .split_once("\nKeep every response aligned with this goal until the user changes or clears it.")
        .map(|(goal, _)| goal)
        .unwrap_or_else(|| content[start..].split("\n\n# ").next().unwrap_or_default())
        .trim();
    let goal = block
        .lines()
        .filter(|line| !line.trim_start().starts_with("Keep every response aligned"))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    (!goal.is_empty()).then_some(goal)
}

/// The messages sent to the judge.
pub(crate) fn goal_check_messages(
    paths: &CodeDwellerPaths,
    goal: &str,
    agent_summary: &str,
    evidence: &Value,
) -> Vec<Value> {
    let prompt = read_soul_prompt(paths).unwrap_or_else(|| GOALKEEPER_MD.to_string());
    let payload = json!({
        "goal": goal,
        "agentSummary": bounded(agent_summary, 4_000),
        "evidence": evidence,
        "evidenceRule":
            "The evidence was recorded by Code Dweller from the agent's own tool events. \
             It outranks the summary wherever the two disagree.",
        "completionRule":
            "A goal to finish a plan remains unmet if the agent reports tasks still pending. \
             Finishing one milestone, posting a status update or coordinating \
             with a participant is not completion of the whole plan.",
    });
    vec![
        json!({ "role": "system", "content": prompt }),
        json!({
            "role": "user",
            "content": format!(
                "{payload}\n\nReturn exactly one JSON object: {{\"met\": true}} or \
                 {{\"met\": false, \"missing\": \"string\", \"nextStep\": \"string\"}}.",
                payload = serde_json::to_string_pretty(&payload).unwrap_or_default(),
            ),
        }),
    ]
}

/// The edited soul from disk, when the user has one.
fn read_soul_prompt(paths: &CodeDwellerPaths) -> Option<String> {
    let path = paths.cavemen.join("GOALKEEPER.md");
    let text = std::fs::read_to_string(path).ok()?;
    (!text.trim().is_empty()).then_some(text)
}

/// Read a verdict out of whatever the model returned.
///
/// Missing or malformed judge output is an unverified outcome. Do not claim
/// the goal was met simply because the checker failed. The caller reports the
/// uncertainty without holding the session in an endless continuation loop.
pub(crate) fn parse_verdict(raw: &str) -> GoalVerdict {
    let trimmed = raw.trim();
    let body = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(|rest| rest.trim_start_matches('\n').trim_end_matches("```").trim())
        .unwrap_or(trimmed);
    let candidate = match (body.find('{'), body.rfind('}')) {
        (Some(start), Some(end)) if end > start => &body[start..=end],
        _ => return GoalVerdict::unverified(),
    };
    serde_json::from_str::<GoalVerdict>(candidate)
        .unwrap_or_else(|_| GoalVerdict::unverified())
}

/// The directive appended to the turn when the goal is not met.
pub(crate) fn continuation_directive(verdict: &GoalVerdict) -> String {
    let missing = verdict
        .missing
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("the session goal is not met yet");
    match verdict
        .next_step
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(step) => format!(
            "The session goal is not met yet: {missing}\n\nDo this next: {step}\n\n\
             Continue working. Do not summarise what you have already done."
        ),
        None => format!(
            "The session goal is not met yet: {missing}\n\nContinue working. \
             Do not summarise what you have already done."
        ),
    }
}

/// What the turn says when the gate gives up.
pub(crate) fn exhausted_notice(verdict: &GoalVerdict) -> String {
    if verdict.verification_failed {
        return "The session goal is still active, but Code Dweller could not verify whether it is complete. The goal checker returned no usable verdict. Continue the task or retry the goal check on the next turn.".into();
    }
    let missing = verdict
        .missing
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("part of the session goal");
    format!(
        "Stopping short of the session goal after {MAX_GOAL_CONTINUATIONS} attempts. \
         Still missing: {missing}"
    )
}

fn bounded(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect::<String>() + "…"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_goal_is_read_out_of_the_system_prompt() {
        let messages = vec![json!({
            "role": "system",
            "content": "You are Caveman.\n\n# Session Goal\nShip the parser rewrite\nKeep every response aligned with this goal until the user changes or clears it.\n\n# Something else",
        })];
        assert_eq!(
            session_goal_from_messages(&messages).as_deref(),
            Some("Ship the parser rewrite")
        );
    }

    #[test]
    fn no_goal_block_means_no_gate() {
        let messages = vec![json!({ "role": "system", "content": "You are Caveman." })];
        assert!(session_goal_from_messages(&messages).is_none());
    }

    #[test]
    fn multiline_goal_survives_blank_lines_without_following_prompt_sections() {
        let messages = vec![json!({
            "role": "system",
            "content": "# Session Goal\nComplete the plan\n\nCoordinate with Lisa\nKeep every response aligned with this goal until the user changes or clears it.\n\n# Tools\nUse tools"
        })];
        assert_eq!(
            session_goal_from_messages(&messages).as_deref(),
            Some("Complete the plan\n\nCoordinate with Lisa"),
        );
    }

    #[test]
    fn a_verdict_survives_fences_and_surrounding_prose() {
        assert!(parse_verdict("```json\n{\"met\": true}\n```").met);
        assert!(!parse_verdict("Here you go: {\"met\": false, \"missing\": \"tests\"}").met);
        assert_eq!(
            parse_verdict("{\"met\": false, \"missing\": \"tests\", \"nextStep\": \"Run them\"}")
                .next_step
                .as_deref(),
            Some("Run them")
        );
    }

    #[test]
    fn an_unreadable_verdict_is_not_falsely_recorded_as_goal_met() {
        for output in ["I think it looks done to me", "", "{oh dear"] {
            let verdict = parse_verdict(output);
            assert!(!verdict.met);
            assert!(verdict.verification_failed);
            assert!(exhausted_notice(&verdict).contains("could not verify"));
        }
    }

    #[test]
    fn the_directive_reads_as_an_instruction() {
        let verdict = GoalVerdict {
            met: false,
            missing: Some("report.md has no summary section".to_string()),
            next_step: Some("Write the summary section to report.md".to_string()),
            verification_failed: false,
        };
        let directive = continuation_directive(&verdict);
        assert!(directive.contains("Write the summary section to report.md"));
        assert!(directive.contains("report.md has no summary section"));
        // The agent is told to work, not to narrate.
        assert!(directive.contains("Do not summarise"));
    }
}

/// A compact record of what the turn actually did, built from the tool results
/// already sitting in the working messages.
///
/// This is the half the agent cannot narrate away: every entry is something
/// Code Dweller recorded when a tool ran, not something the model said about it.
pub(crate) fn evidence_from_messages(working_messages: &[Value]) -> Value {
    let mut entries = Vec::new();
    for message in working_messages {
        if message.get("role").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        let name = message
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_string();
        let output = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        entries.push(json!({
            "tool": name,
            "result": bounded(output, 600),
        }));
    }
    // Newest last, and bounded: a judge reading fifty tool results is being
    // asked to summarise rather than to decide.
    let total = entries.len();
    let kept: Vec<Value> = entries.into_iter().rev().take(20).rev().collect();
    json!({
        "toolCalls": total,
        "recent": kept,
        "note": if total > kept.len() {
            format!("showing the last {} of {total} tool results", kept.len())
        } else {
            String::new()
        },
    })
}

/// Keep the goal check's evidence restricted to tool results executed during
/// this request. The original session transcript also contains earlier tool
/// calls, including calls made before the user set the goal. Those are not
/// evidence that the present turn advanced or finished the goal.
pub(crate) fn record_turn_tool_evidence(receipts: &mut Vec<Value>, new_messages: &[Value]) {
    for message in new_messages {
        if message.get("role").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        receipts.push(json!({
            "role": "tool",
            "name": message.get("name").and_then(Value::as_str).unwrap_or("tool"),
            "content": bounded(message.get("content").and_then(Value::as_str).unwrap_or_default(), 600),
        }));
    }
}

#[cfg(test)]
mod gate_shape_tests {
    use super::*;

    #[test]
    fn evidence_is_tool_results_only_and_bounded() {
        let messages: Vec<Value> = (0..30)
            .map(|index| {
                json!({
                    "role": "tool",
                    "name": format!("run_command"),
                    "content": format!("exit 0 — step {index}"),
                })
            })
            .chain([json!({ "role": "assistant", "content": "I finished everything." })])
            .collect();
        let evidence = evidence_from_messages(&messages);
        assert_eq!(evidence["toolCalls"], 30);
        // Bounded, newest kept.
        let recent = evidence["recent"].as_array().expect("recent");
        assert_eq!(recent.len(), 20);
        assert!(recent[19]["result"].as_str().unwrap().contains("step 29"));
        // The agent's own claim is not evidence.
        assert!(!evidence.to_string().contains("I finished everything"));
    }

    #[test]
    fn goal_evidence_is_only_from_this_turn_and_survives_transcript_rewrites() {
        let old_history = [json!({ "role": "tool", "name": "run_command", "content": "old task complete" })];
        let current_results = [json!({ "role": "tool", "name": "run_command", "content": "14 items still pending" })];
        let mut turn_receipts = Vec::new();
        record_turn_tool_evidence(&mut turn_receipts, &current_results);
        // The compacted working history may be replaced or emptied later.
        let _compacted_history: Vec<Value> = old_history.to_vec();
        let evidence = evidence_from_messages(&turn_receipts);
        assert_eq!(evidence["toolCalls"], 1);
        assert!(evidence.to_string().contains("14 items still pending"));
        assert!(!evidence.to_string().contains("old task complete"));
    }

    #[test]
    fn the_exhausted_notice_names_what_is_missing() {
        let verdict = GoalVerdict {
            met: false,
            missing: Some("the tests were never run".to_string()),
            next_step: None,
            verification_failed: false,
        };
        let notice = exhausted_notice(&verdict);
        assert!(notice.contains("the tests were never run"));
        assert!(notice.contains(&MAX_GOAL_CONTINUATIONS.to_string()));
    }
}
