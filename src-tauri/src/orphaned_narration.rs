// ---------------------------------------------------------------------------
// orphaned_narration — detection of a tool-using turn that announced an action
// and then never took it.
//
// Spec: docs/specs/orphaned-narration-classifier.md
//
// The frontend timeline flushes prose into a `progress` item if and only if a
// tool call follows it in the same turn (src/lib/toolTimeline.ts). Prose with
// no following call therefore renders as the assistant's final answer. When the
// model meant to keep working, that stranded preamble IS the delivered reply
// and the run ends silently mid-task.
//
// Nothing structural separates that case from a genuine short answer, so this
// module supplies a deliberately cheap GATE and the prompt/grammar material for
// a forced binary CLASSIFIER. The gate never decides anything on its own: it
// only decides whether the question is worth one classification call.
// ---------------------------------------------------------------------------

/// Maximum `content` length for a turn still considered preamble-only.
///
/// Deliberately cautious — real orphans observed are far under it. This bounds
/// where the gate looks; it is not the discriminator. Shortness alone is
/// worthless, because terse final answers are ordinary (both from models that
/// answer tersely and from users who ask them to).
pub const MAX_ORPHAN_CHARS: usize = 300;

/// Cue families for an *announced action*, matched only at the end of the turn.
///
/// The distinction that matters is announced-action vs. advice, NOT grammatical
/// person. An orphan announces something the speaker is about to do and then
/// does not do it. A recommendation about what should happen next ("next step
/// should be checking the diffs") is a normal part of a finished answer and
/// cannot strand a run — the old cue list matched both, which is exactly how a
/// 16k answer containing a "Next steps" section got re-prompted four times.
/// First-person commitments. Matched anywhere in the trailing sentence, because
/// they carry their own subject and cannot be mistaken for something else
/// ("Good — now I'll find where this gets triggered").
const FIRST_PERSON_CUES: &[&str] = &[
    "let me ",
    "i'll ",
    "i will ",
    "i am going to ",
    "i'm going to ",
    "i need to ",
    "i should ",
    "let's ",
    "lets ",
    "we'll ",
    "we will ",
    "we need to ",
    "we should ",
];

/// Subjectless announcements and bare progressives. These MUST anchor to the
/// start of the trailing sentence: "checking" mid-sentence is ordinary prose
/// ("correct and checking the code proves that…"), while a sentence that opens
/// with it is an announcement ("Checking the config now.").
const ANNOUNCEMENT_CUES: &[&str] = &[
    "now to ",
    "time to ",
    "next: ",
    "next up: ",
    // Kept despite `next step` being rejected as advice: with a colon and a
    // following action it announces rather than recommends, and this is the
    // shape of a real regression case ("Next step: enumerate the handlers.").
    "next step: ",
    "checking ",
    "reading ",
    "searching ",
    "looking at ",
    "running ",
    "opening ",
    "inspecting ",
    "verifying ",
    "writing ",
    "starting ",
];

/// Deliberately removed from the cue set, and asserted on in tests so they
/// cannot drift back in: every one of these appears in ordinary finished prose.
#[cfg(test)]
const REJECTED_ADVICE_CUES: &[&str] = &[
    "next step",
    "before writing",
    "before i write",
    "proceeding with",
];

/// The final sentence-ish fragment of a turn, lowercased.
///
/// Cues are anchored to the end because orphan-ness is a property of how a turn
/// TERMINATES — the promise is the last thing said, with nothing after it. An
/// identical phrase mid-answer is prose.
fn trailing_fragment(content: &str) -> String {
    // Strip the turn's own terminal punctuation FIRST. Searching for a sentence
    // boundary before doing so finds that final period and yields an empty
    // tail, which silently defeats the whole check for any turn ending in a
    // full stop — i.e. nearly all of them.
    let trimmed = content.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '.' | '!' | '?' | '*' | '`' | '"' | '\'' | ')')
    });
    // `:` and `;` are deliberately NOT boundaries: "Next: read the file" is one
    // announcement, and splitting it discards the cue.
    let last_punct = trimmed.char_indices().filter_map(|(idx, c)| {
        if matches!(c, '\n' | '!' | '?') {
            Some(idx)
        } else if c == '.' {
            let after = &trimmed[idx + 1..];
            if after.is_empty() || after.starts_with(char::is_whitespace) {
                Some(idx)
            } else {
                None
            }
        } else {
            None
        }
    }).last();
    let tail_start = last_punct.map(|idx| idx + 1).unwrap_or(0);
    trimmed[tail_start..].trim().to_ascii_lowercase()
}

/// Does this turn consist of nothing but a promise to act?
///
/// Tuned for RECALL, not precision. The two error costs are asymmetric by the
/// margin this whole design is about: a miss is the original bug (a silently
/// stranded run the user must notice unaided), while a false positive is one
/// grammar-constrained classifier call that returns `Final` and produces no
/// user-visible effect. When a cue form is arguable, admit it and let the
/// classifier resolve it.
pub fn looks_like_orphaned_narration(content: &str) -> bool {
    let trimmed = content.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_ORPHAN_CHARS {
        return false;
    }
    let tail = trailing_fragment(trimmed);
    if tail.is_empty() {
        return false;
    }
    FIRST_PERSON_CUES.iter().any(|cue| tail.contains(cue))
        || ANNOUNCEMENT_CUES.iter().any(|cue| tail.starts_with(cue))
}

/// The classifier's verdict. Only these two outcomes exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrphanVerdict {
    /// The turn is a delivered reply. Submit the content already generated.
    Final,
    /// The turn is a preamble to an action never taken. Resume the work.
    Continue,
}

impl OrphanVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            OrphanVerdict::Final => "final",
            OrphanVerdict::Continue => "continue",
        }
    }
}

/// Summary of a tool executed earlier in the current tool-loop turn.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OrphanExecutedToolSummary {
    pub tool_name: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_summary: Option<String>,
}

/// Summary of a delegated child AgentRun known to the parent session.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OrphanDelegatedRunSummary {
    pub run_id: String,
    pub name: String,
    pub status: String,
}

/// Compact structured workflow snapshot supplied to the classifier.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OrphanWorkflowFacts {
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub executed_tools: Vec<OrphanExecutedToolSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub delegated_runs: Vec<OrphanDelegatedRunSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub pending_report_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub review_blocked_report_ids: Vec<String>,
}

/// Shared framing for both transports.
const CLASSIFIER_SYSTEM: &str = concat!(
    "You are reviewing the final prose of an assistant tool-loop turn.\n",
    "The assistant may already have executed tools earlier in this turn.\n",
    "\n",
    "Choose \"continue\" if the final prose announces an immediate additional action the assistant ",
    "was supposed to perform now, but that action was not actually performed (a stranded preamble ",
    "or unperformed immediate promise).\n",
    "\n",
    "Choose \"final\" if the final prose delivers a valid reply to the user: an answer, a finding, ",
    "a summary of completed work, an accurate description of work that is still pending or deferred ",
    "because of current workflow state (such as waiting on delegated subagents or background tasks), ",
    "a question back to the user, or advice about future steps.\n",
    "\n",
    "The structured workflow facts provide evidence about what tools executed and what background ",
    "tasks/runs exist. Use them semantically. Do not assume the existence of an active run excuses ",
    "an unrelated unperformed action. When genuinely uncertain, answer \"final\".",
);

/// Local-route GBNF. The leading `[^\x00]*` is load-bearing: a local model asked
/// to choose in prose will prose its way out of choosing, so the grammar leaves
/// reasoning unconstrained and makes the verdict the only legal ending.
pub const CLASSIFIER_GRAMMAR: &str = r#"root ::= [^\x00]* "FINAL: " ("final" | "continue")"#;

/// System prompt for the GBNF transport. Prose is harmless here, so reasoning is
/// explicitly permitted — the grammar handles containment.
pub fn classifier_gbnf_system() -> String {
    [
        CLASSIFIER_SYSTEM,
        "",
        "Reason briefly. Do not attempt the task yourself.",
        "",
        "End your response with exactly \"FINAL: final\" or \"FINAL: continue\" on the last line.",
    ]
    .join("\n")
}

/// System prompt for the forced-tool transport. Prose is forbidden under
/// `tool_choice`, so the instruction is the opposite of the GBNF one.
pub fn classifier_tool_system() -> String {
    [
        CLASSIFIER_SYSTEM,
        "",
        "Respond only by calling select_completion with verdict set to \"final\" or \"continue\" and agentIntent set to one short sentence explaining that you are classifying whether the turn answered or left an immediate action undone.",
        "",
        "Do not write prose. Do not attempt the task yourself.",
    ]
    .join("\n")
}

/// The turn under judgement, plus reasoning and structured workflow facts.
///
/// Reasoning is supporting context only, never a gate condition: the run that
/// motivated this spec logged `reasoningLength: 0` on every pass, so requiring
/// it would silently disable the guard for exactly the class of model that
/// produced the bug.
pub fn classifier_user_message(content: &str, reasoning: &str, facts: &OrphanWorkflowFacts) -> String {
    let mut message = String::from("Assistant turn final prose under review:\n\n---\n");
    message.push_str(content.trim());
    message.push_str("\n---\n");
    let reasoning = reasoning.trim();
    if !reasoning.is_empty() {
        let truncated: String = reasoning.chars().take(1200).collect();
        message.push_str("\nThe assistant's private reasoning for that turn:\n\n---\n");
        message.push_str(&truncated);
        message.push_str("\n---\n");
    }
    message.push_str("\nStructured workflow facts from this turn and parent session:\n\n");
    if !facts.executed_tools.is_empty() {
        message.push_str("- Tools executed in this turn:\n");
        for t in &facts.executed_tools {
            if let Some(target) = &t.target_summary {
                message.push_str(&format!("  * {} ({}) — {}\n", t.tool_name, t.status, target));
            } else {
                message.push_str(&format!("  * {} ({})\n", t.tool_name, t.status));
            }
        }
    } else {
        message.push_str("- Tools executed in this turn: none\n");
    }
    if !facts.delegated_runs.is_empty() {
        message.push_str("- Delegated AgentRuns for this session:\n");
        for r in &facts.delegated_runs {
            message.push_str(&format!("  * run_id: {}, name: \"{}\", status: {}\n", r.run_id, r.name, r.status));
        }
    }
    if !facts.pending_report_ids.is_empty() {
        message.push_str(&format!("- Pending delivery report IDs: {}\n", facts.pending_report_ids.join(", ")));
    }
    if !facts.review_blocked_report_ids.is_empty() {
        message.push_str(&format!("- Review-blocked report IDs: {}\n", facts.review_blocked_report_ids.join(", ")));
    }
    message.push_str("\nDid this turn deliver a reply, summary, or legitimate deferred/pending status, OR did it announce an immediate action that was never taken?");
    message
}

/// Parse a GBNF-constrained response.
///
/// The verdict is read from the TERMINAL token only. Scanning the body would
/// reintroduce the original defect in miniature — a model whose reasoning says
/// "this looks final, but actually the read never happened" must resolve to
/// `Continue`.
pub fn parse_grammar_verdict(text: &str) -> Option<OrphanVerdict> {
    let tail = text.trim_end();
    let marker = tail.rfind("FINAL:")?;
    match tail[marker + "FINAL:".len()..].trim() {
        "continue" => Some(OrphanVerdict::Continue),
        "final" => Some(OrphanVerdict::Final),
        _ => None,
    }
}

/// Parse the forced-tool response's arguments, which arrive as a JSON string.
///
/// Unparseable arguments yield `None`, which the caller resolves to `Final` —
/// the same fail-safe direction as every other classifier failure.
pub fn parse_tool_verdict(arguments: &str) -> Option<OrphanVerdict> {
    let parsed: serde_json::Value = serde_json::from_str(arguments).ok()?;
    match parsed.get("verdict").and_then(serde_json::Value::as_str) {
        Some("continue") => Some(OrphanVerdict::Continue),
        Some("final") => Some(OrphanVerdict::Final),
        _ => None,
    }
}

/// The `continue` directive.
///
/// One-directional by design. The superseded implementation offered "if it is
/// complete, state the final answer" as an alternative branch, which a model
/// that had already answered could satisfy only by regenerating the same text —
/// which re-tripped the guard. That branch was the loop's fuel and is gone: by
/// the time this is injected, the classifier has already ruled the turn
/// incomplete.
pub fn continuation_directive() -> String {
    "You announced an action but did not call a tool, so the action never happened. \
     Emit the tool call now."
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    // The exact turn that spun sess-1785243307149287400: a delivered answer
    // whose "Next steps" section tripped the old substring scan.
    #[test]
    fn long_answer_with_next_steps_section_is_not_an_orphan() {
        let mut answer = String::from(
            "I found the answer by tracing through the code in src/ — specifically \
             chatHistoryStore.ts (the receiveSmartPaste function at line 3219). \
             Two conditions must both be true for the modal to appear. ",
        );
        while answer.chars().count() < 2_000 {
            answer.push_str("The threshold is 1500 characters and the text must not be code. ");
        }
        answer.push_str("Next steps: check the diffs.");
        assert!(!looks_like_orphaned_narration(&answer));
    }

    #[test]
    fn short_advice_shaped_answer_is_not_an_orphan() {
        assert!(!looks_like_orphaned_narration(
            "correct and checking the code proves that, next step should be checking the diffs."
        ));
    }

    #[test]
    fn first_person_preamble_is_an_orphan() {
        assert!(looks_like_orphaned_narration(
            "Now let me read the isCodePaste function."
        ));
        assert!(looks_like_orphaned_narration(
            "Good — now I'll find where this modal gets triggered."
        ));
    }

    #[test]
    fn non_first_person_preambles_are_orphans() {
        for content in [
            "Let's check the diffs.",
            "Checking the config now.",
            "Next: read isCodePaste.",
            "Now to read the isCodePaste function.",
            "We'll need to read that file.",
            "Time to check the trigger.",
        ] {
            assert!(
                looks_like_orphaned_narration(content),
                "expected orphan: {content}"
            );
        }
    }

    #[test]
    fn length_boundary_is_three_hundred_characters() {
        let cue = "Let me read the file.";
        let filler = "x".repeat(MAX_ORPHAN_CHARS - cue.chars().count() - 1);
        let at_limit = format!("{filler} {cue}");
        assert_eq!(at_limit.chars().count(), MAX_ORPHAN_CHARS);
        assert!(looks_like_orphaned_narration(&at_limit));

        let over_limit = format!("{filler}y {cue}");
        assert_eq!(over_limit.chars().count(), MAX_ORPHAN_CHARS + 1);
        assert!(!looks_like_orphaned_narration(&over_limit));
    }

    #[test]
    fn cue_must_terminate_the_turn() {
        // The promise is honoured mid-turn, then the turn moves on and answers.
        assert!(!looks_like_orphaned_narration(
            "Let me check the threshold. It is 1500, defined in chatHistoryStore.ts at line 586."
        ));
    }

    #[test]
    fn advice_fragments_are_not_cues() {
        for rejected in REJECTED_ADVICE_CUES {
            assert!(
                !FIRST_PERSON_CUES.contains(rejected) && !ANNOUNCEMENT_CUES.contains(rejected),
                "advice fragment must not be a cue: {rejected}"
            );
        }
    }

    // Regression cases carried over from the superseded SEC-LOOP-001/002 tests.
    // These are real orphans observed in production and must keep firing.
    #[test]
    fn superseded_regression_orphans_still_fire() {
        for content in [
            "Step 1 complete. I'll continue with the next mandated sequence.",
            "Let me check the config next.",
            "Next step: enumerate the handlers.",
            "Now let me plan this properly before writing — it's a significant expansion.",
            "Let me start writing this now.",
            "I'll build the state machine first.",
            "Let me design the layout, then implement it.",
            "I'll create the new panel component.",
        ] {
            assert!(
                looks_like_orphaned_narration(content),
                "expected orphan: {content}"
            );
        }
    }

    #[test]
    fn superseded_regression_final_answers_still_finalize() {
        for content in [
            "The audit is complete. No findings; here is the summary.",
            "Done. The function returns the active user count.",
            "The file was written and all tests pass.",
            "Everything is built and verified. Summary follows.",
        ] {
            assert!(
                !looks_like_orphaned_narration(content),
                "expected final answer: {content}"
            );
        }
    }

    // A bare progressive is an announcement only when it OPENS the sentence.
    #[test]
    fn progressive_cue_must_open_the_trailing_sentence() {
        assert!(looks_like_orphaned_narration("Checking the config now."));
        assert!(!looks_like_orphaned_narration(
            "correct and checking the code proves that."
        ));
    }

    #[test]
    fn empty_content_is_not_an_orphan() {
        assert!(!looks_like_orphaned_narration(""));
        assert!(!looks_like_orphaned_narration("   \n  "));
    }

    #[test]
    fn grammar_verdict_reads_the_terminal_token_only() {
        assert_eq!(
            parse_grammar_verdict("The turn looks complete to me.\nFINAL: continue"),
            Some(OrphanVerdict::Continue)
        );
        // Body text mentioning the other verdict must not win.
        assert_eq!(
            parse_grammar_verdict("This could be final, but the read never happened.\nFINAL: continue"),
            Some(OrphanVerdict::Continue)
        );
        assert_eq!(
            parse_grammar_verdict("Reasoning about continuing.\nFINAL: final"),
            Some(OrphanVerdict::Final)
        );
        assert_eq!(parse_grammar_verdict("no verdict here"), None);
    }

    #[test]
    fn tool_verdict_parses_the_argument_object() {
        assert_eq!(
            parse_tool_verdict(r#"{"verdict":"continue"}"#),
            Some(OrphanVerdict::Continue)
        );
        assert_eq!(
            parse_tool_verdict(r#"{"verdict":"final"}"#),
            Some(OrphanVerdict::Final)
        );
        assert_eq!(parse_tool_verdict("{}"), None);
        assert_eq!(parse_tool_verdict("not json"), None);
    }

    #[test]
    fn continuation_directive_offers_no_completion_branch() {
        let directive = continuation_directive().to_ascii_lowercase();
        assert!(directive.contains("tool call"));
        assert!(
            !directive.contains("final answer"),
            "the completion branch is what made the old directive self-feeding"
        );
    }

    #[test]
    fn transport_prompts_disagree_about_prose_on_purpose() {
        assert!(classifier_gbnf_system().contains("Reason briefly"));
        assert!(classifier_tool_system().contains("Do not write prose"));
    }

    #[test]
    fn user_message_includes_reasoning_only_when_present() {
        let facts = OrphanWorkflowFacts::default();
        let without = classifier_user_message("Let me read the file.", "", &facts);
        assert!(!without.contains("private reasoning"));
        let with = classifier_user_message("Let me read the file.", "I should open config.toml", &facts);
        assert!(with.contains("private reasoning"));
        assert!(with.contains("config.toml"));
    }

    #[test]
    fn user_message_includes_structured_workflow_facts() {
        let facts = OrphanWorkflowFacts {
            executed_tools: vec![OrphanExecutedToolSummary {
                tool_name: "delegate_agent".to_string(),
                status: "success".to_string(),
                target_summary: Some("objective: WWI report".to_string()),
            }],
            delegated_runs: vec![OrphanDelegatedRunSummary {
                run_id: "sess-child-1".to_string(),
                name: "GENERALIST 1".to_string(),
                status: "working".to_string(),
            }],
            pending_report_ids: vec!["rep-1".to_string()],
            review_blocked_report_ids: vec![],
        };
        let msg = classifier_user_message(
            "The WWI sub-agent is still working — I'll verify its output when it finishes.",
            "Sub-agent is dispatched",
            &facts,
        );
        assert!(msg.contains("delegate_agent (success) — objective: WWI report"));
        assert!(msg.contains("run_id: sess-child-1, name: \"GENERALIST 1\", status: working"));
        assert!(msg.contains("Pending delivery report IDs: rep-1"));
        assert!(msg.contains("The WWI sub-agent is still working"));
    }
}
