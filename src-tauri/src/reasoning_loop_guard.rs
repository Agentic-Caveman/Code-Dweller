//! Model-output repetition guard, inspired by pi-loop-police (MIT).
//! Operates on model-authored text only; it does not try to adjudicate facts.
use std::collections::{HashMap, HashSet, VecDeque};

const THINKING_WINDOW: usize = 80;
const OUTPUT_WINDOW: usize = 100;
const MAX_WINDOW: usize = 4000;
const STRIDE: usize = 50;
const PARA_MIN: usize = 40;
const FINGERPRINT: usize = 60;
const PARAGRAPH_REPEATS: usize = 3;
const STAGNATION_TURNS: usize = 4;
const SIMILARITY: f64 = 0.85;
pub(crate) const RECOVERY_LIMIT: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoopKind {
    ThinkingRepeat,
    ThinkingParagraph,
    OutputRepeat,
    OutputParagraph,
    Stagnation,
    ReDerived,
}

impl LoopKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ThinkingRepeat => "thinking_repeat",
            Self::ThinkingParagraph => "thinking_paragraph",
            Self::OutputRepeat => "output_repeat",
            Self::OutputParagraph => "output_paragraph",
            Self::Stagnation => "cross_round_stagnation",
            Self::ReDerived => "rederived_reasoning",
        }
    }

    pub(crate) fn from_stream_finish_reason(reason: Option<&str>) -> Option<Self> {
        match reason?.strip_prefix("reasoning_loop_guard_stream:")? {
            "thinking_repeat" => Some(Self::ThinkingRepeat),
            "thinking_paragraph" => Some(Self::ThinkingParagraph),
            "output_repeat" => Some(Self::OutputRepeat),
            "output_paragraph" => Some(Self::OutputParagraph),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct ReasoningLoopGuard {
    last_rounds: VecDeque<HashSet<String>>,
    rejected_plan: Option<HashSet<String>>,
    interventions: u32,
}

/// Cheap per-stream detector: unlike `ReasoningLoopGuard`, partial deltas are
/// not separate turns and therefore must never contribute to stagnation.
#[derive(Default)]
pub(crate) struct StreamingLoopWatch {
    last_reasoning_bytes: usize,
    last_output_bytes: usize,
}

impl StreamingLoopWatch {
    pub(crate) fn observe(&mut self, reasoning: &str, output: &str) -> Option<LoopKind> {
        // SSE arrives in tiny deltas. Never count every character or rescan
        // the entire accumulated million-character stream on each token.
        let thinking_len = reasoning.len();
        if thinking_len >= self.last_reasoning_bytes.saturating_add(STRIDE) {
            self.last_reasoning_bytes = thinking_len;
            let sample = stream_scan_tail(reasoning);
            let chars: Vec<char> = sample.chars().collect();
            if chars.len() >= THINKING_WINDOW * 2 && repeat_at(&chars, THINKING_WINDOW) {
                return Some(LoopKind::ThinkingRepeat);
            }
            if has_repeated_paragraph(sample) {
                return Some(LoopKind::ThinkingParagraph);
            }
        }
        let output_len = output.len();
        if output_len >= self.last_output_bytes.saturating_add(STRIDE) {
            self.last_output_bytes = output_len;
            let sample = stream_scan_tail(output);
            let chars: Vec<char> = sample.chars().collect();
            if chars.len() >= OUTPUT_WINDOW * 2 && repeat_at(&chars, OUTPUT_WINDOW) {
                return Some(LoopKind::OutputRepeat);
            }
            if has_repeated_paragraph(sample) {
                return Some(LoopKind::OutputParagraph);
            }
        }
        None
    }
}

fn stream_scan_tail(text: &str) -> &str {
    const MAX_STREAM_SAMPLE_BYTES: usize = 32_000;
    if text.len() <= MAX_STREAM_SAMPLE_BYTES { return text; }
    let mut start = text.len() - MAX_STREAM_SAMPLE_BYTES;
    while !text.is_char_boundary(start) { start += 1; }
    &text[start..]
}

impl ReasoningLoopGuard {
    /// The retrieval nudge has already told the model to change course. Keep
    /// the reasoning that produced the tool loop as a fingerprint so the next
    /// pass cannot silently re-derive the exact rejected plan.
    pub(crate) fn arm_after_tool_nudge(&mut self, reasoning: &str) {
        let terms = words(reasoning);
        if !terms.is_empty() { self.rejected_plan = Some(terms); }
    }

    pub(crate) fn record_stream_detection(&mut self, reasoning: &str) {
        self.interventions = self.interventions.saturating_add(1);
        let terms = words(reasoning);
        if !terms.is_empty() { self.rejected_plan = Some(terms); }
        self.last_rounds.clear();
    }
    pub(crate) fn inspect(&mut self, reasoning: &str, output: &str) -> Option<LoopKind> {
        let terms = words(reasoning);
        let hit = if self.rejected_plan.as_ref().is_some_and(|prior| {
            !terms.is_empty() && jaccard(&terms, prior) >= SIMILARITY
        }) {
            Some(LoopKind::ReDerived)
        } else if has_adjacent_repeat(reasoning, THINKING_WINDOW) {
            Some(LoopKind::ThinkingRepeat)
        } else if has_repeated_paragraph(reasoning) {
            Some(LoopKind::ThinkingParagraph)
        } else if has_adjacent_repeat(output, OUTPUT_WINDOW) {
            Some(LoopKind::OutputRepeat)
        } else if has_repeated_paragraph(output) {
            Some(LoopKind::OutputParagraph)
        } else if !terms.is_empty() && self.last_rounds.len() >= STAGNATION_TURNS - 1
            && self.last_rounds.iter().all(|old| jaccard(old, &terms) >= SIMILARITY) {
            Some(LoopKind::Stagnation)
        } else {
            None
        };
        if hit.is_some() {
            self.interventions = self.interventions.saturating_add(1);
            // Only persist model-authored reasoning fingerprints, not the
            // contaminated reasoning text or opaque signatures.
            if !terms.is_empty() { self.rejected_plan = Some(terms); }
            self.last_rounds.clear();
        } else {
            if !terms.is_empty() {
                self.last_rounds.push_back(terms);
                if self.last_rounds.len() >= STAGNATION_TURNS {
                    self.last_rounds.pop_front();
                }
            }
            self.rejected_plan = None;
        }
        hit
    }

    pub(crate) fn exhausted(&self) -> bool { self.interventions >= RECOVERY_LIMIT }
    pub(crate) fn interventions(&self) -> u32 { self.interventions }
}

fn words(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|term| term.len() > 2)
        .map(str::to_ascii_lowercase)
        .collect()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    let union = a.union(b).count();
    if union == 0 { return 0.0; }
    a.intersection(b).count() as f64 / union as f64
}

/// Check every 50 newly generated characters, not only the final suffix:
/// repeated text might be followed by different words before the pass ends.
fn has_adjacent_repeat(text: &str, minimum: usize) -> bool {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < minimum * 2 { return false; }
    let mut end = (minimum * 2).max(STRIDE);
    while end <= chars.len() {
        if repeat_at(&chars[..end], minimum) { return true; }
        end = end.saturating_add(STRIDE);
    }
    repeat_at(&chars, minimum)
}

fn repeat_at(chars: &[char], minimum: usize) -> bool {
    let max = MAX_WINDOW.min(chars.len() / 2);
    (minimum..=max).any(|size| {
        let end = chars.len();
        chars[end - size * 2..end - size] == chars[end - size..end]
    })
}

fn has_repeated_paragraph(text: &str) -> bool {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut in_fence = false;
    let mut paragraph = String::new();
    let mut consider = |paragraph: &mut String| {
        let cleaned = paragraph.trim();
        if cleaned.chars().count() < PARA_MIN { paragraph.clear(); return false; }
        let cleaned = cleaned.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ')' || c == ' ');
        let key: String = cleaned.chars().take(FINGERPRINT).collect::<String>().to_lowercase();
        let entry = counts.entry(key).or_default();
        *entry += 1;
        paragraph.clear();
        *entry >= PARAGRAPH_REPEATS
    };
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            if !in_fence && consider(&mut paragraph) { return true; }
            in_fence = !in_fence;
            continue;
        }
        if in_fence { continue; }
        if line.trim().is_empty() {
            if consider(&mut paragraph) { return true; }
        } else {
            if !paragraph.is_empty() { paragraph.push(' '); }
            paragraph.push_str(line);
        }
    }
    consider(&mut paragraph)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catches_verbatim_thinking_and_output() {
        let repeated = "This thinking is going nowhere but it keeps describing the same unchanged plan again. ";
        assert_eq!(ReasoningLoopGuard::default().inspect(&(repeated.to_owned() + repeated), ""), Some(LoopKind::ThinkingRepeat));
        let answer = "A very long identical response paragraph that keeps repeating instead of answering the question in a useful way. ";
        assert_eq!(ReasoningLoopGuard::default().inspect("", &(answer.to_owned() + answer)), Some(LoopKind::OutputRepeat));
    }
    #[test]
    fn catches_semantic_paragraphs_not_fenced_code() {
        let para = "I should read the same tool output again because I have not found the information I need despite having looked already.";
        let text = format!("{para}\n\n{para}\n\n{para}");
        assert!(has_repeated_paragraph(&text));
        assert!(!has_repeated_paragraph(&format!("```rust\n{para}\n\n{para}\n\n{para}\n```")));
    }
    #[test]
    fn detects_stagnation_and_rederived_reasoning() {
        let mut guard = ReasoningLoopGuard::default();
        let phrase = "I will read the directory again and then repeat the same lookup, without changing anything about the approach.";
        for _ in 0..3 { assert_eq!(guard.inspect(phrase, ""), None); }
        assert_eq!(guard.inspect(phrase, ""), Some(LoopKind::Stagnation));
        assert_eq!(guard.inspect(phrase, ""), Some(LoopKind::ReDerived));
        assert!(guard.exhausted());
    }
    #[test]
    fn differences_and_short_text_do_not_trigger() {
        let mut guard = ReasoningLoopGuard::default();
        for thought in ["read source", "inspect output", "test changes", "verify result"] {
            assert_eq!(guard.inspect(thought, "ok"), None);
        }
    }

    #[test]
    fn stream_watch_catches_loop_without_waiting_for_end_of_pass() {
        let mut watch = StreamingLoopWatch::default();
        let phrase = "The model is still revisiting precisely the same plan without learning anything new from the results. ";
        assert_eq!(watch.observe(phrase, ""), None);
        assert_eq!(watch.observe(&(phrase.to_owned() + phrase), ""), Some(LoopKind::ThinkingRepeat));
    }
    #[test]
    fn tool_nudge_arms_rederived_plan_detector() {
        let mut guard = ReasoningLoopGuard::default();
        let plan = "I will read the previous tool output once more and keep trying that same evidence wrapper because I still cannot see the directory listing.";
        guard.arm_after_tool_nudge(plan);
        assert_eq!(guard.inspect(plan, ""), Some(LoopKind::ReDerived));
    }
}
