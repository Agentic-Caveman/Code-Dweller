//! Independent, operator-reviewed markup replay. This module never executes
//! tools, contacts a model, or infers expected output from the candidate.
use crate::assistant_output_markup::{AssistantOutputMarkupParser, STANDARD_REASONING_DELIMITERS};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub(crate) const REPLAY_VERSION: u32 = 1;
const MAX_CASES: usize = 128;
const MAX_CASE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReplayCase {
    pub request_id: String,
    pub chunks: Vec<String>,
    pub template_pair: Option<(String, String)>,
    #[serde(default)]
    pub starts_in_reasoning: bool,
    pub expected_visible: String,
    pub expected_reasoning: String,
    pub expected_tool_markup: String,
    pub expected_unterminated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReplayCorpus {
    pub profile_key: String,
    pub pairs: Vec<(String, String)>,
    pub cases: Vec<ReplayCase>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReplayReport {
    pub version: u32,
    pub profile_key: String,
    pub corpus_sha256: String,
    pub pairs: Vec<(String, String)>,
    pub case_count: usize,
    pub baseline_passed: usize,
    pub candidate_passed: usize,
    pub improvements: usize,
    pub regressions: usize,
    pub tool_changes: usize,
    pub failed_cases: Vec<String>,
    pub qualified: bool,
    pub active: bool,
    pub reason: String,
    #[serde(default)]
    pub live_applications: u64,
}

// Only a simple, matching non-tool tag can be considered. Never let learned
// patterns redefine an authoritative delimiter or a tool-control marker.
pub(crate) fn valid_pair(open: &str, close: &str) -> bool {
    let Some(name) = open.strip_prefix('<').and_then(|s| s.strip_suffix('>')) else { return false; };
    !name.is_empty() && name.len() <= 40
        && name.as_bytes()[0].is_ascii_alphabetic()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && close == format!("</{name}>")
        && !name.to_ascii_lowercase().split(['_', '-']).any(|p| matches!(p, "tool" | "tools" | "function" | "functions" | "invoke" | "call" | "code" | "use"))
        && !STANDARD_REASONING_DELIMITERS.iter().any(|(o, c)| o.eq_ignore_ascii_case(open) || c.eq_ignore_ascii_case(close))
}

#[derive(Default, PartialEq, Eq)]
struct Output {
    visible: String,
    reasoning: String,
    tool: String,
    unterminated: bool,
}

fn replay(case: &ReplayCase, pairs: &[(String, String)], fragmented: bool) -> (Output, Vec<((String, String), bool)>) {
    let (open, close) = case.template_pair.clone().unwrap_or_else(|| ("<think>".into(), "</think>".into()));
    let mut parser = AssistantOutputMarkupParser::with_profile_reasoning_tags(open, close, case.starts_in_reasoning, pairs);
    let mut out = Output::default();
    let mut consume = |s: &str| {
        let part = parser.consume(s);
        out.visible.push_str(&part.visible);
        out.reasoning.push_str(&part.reasoning);
        out.tool.push_str(&part.tool_markup);
    };
    for chunk in &case.chunks {
        if fragmented {
            for c in chunk.chars() {
                let mut buf = [0u8; 4];
                consume(c.encode_utf8(&mut buf));
            }
        } else {
            consume(chunk);
        }
    }
    // Mirror the actual streaming consumer: no hypothetical post-hoc rewrite.
    out.unterminated = parser.unterminated_reasoning();
    (out, parser.profile_outcomes())
}

pub(crate) fn qualify(corpus: &ReplayCorpus) -> Result<ReplayReport, String> {
    if corpus.pairs.is_empty() || corpus.pairs.len() > 8
        || corpus.pairs.iter().any(|(o, c)| !valid_pair(o, c))
        || corpus.pairs.iter().map(|(o, _)| o.to_ascii_lowercase()).collect::<BTreeSet<_>>().len() != corpus.pairs.len()
        || !(4..=MAX_CASES).contains(&corpus.cases.len()) {
        return Err("Replay requires 1–8 safe candidate pairs and 4–128 independently labeled requests.".into());
    }
    let mut ids = BTreeSet::new();
    let mut inputs = BTreeSet::new();
    for c in &corpus.cases {
        let bytes = c.chunks.iter().map(String::len).sum::<usize>();
        if c.request_id.trim().is_empty() || c.request_id.len() > 256 || !ids.insert(&c.request_id)
            || bytes == 0 || bytes > MAX_CASE_BYTES || c.chunks.len() > MAX_CASE_BYTES
            || !inputs.insert(c.chunks.concat())
            || c.expected_visible.len() + c.expected_reasoning.len() + c.expected_tool_markup.len() > MAX_CASE_BYTES
            || c.template_pair.as_ref().is_some_and(|(o, cl)| o.is_empty() || cl.is_empty() || o.len() > 128 || cl.len() > 128) {
            return Err("Replay inputs must be bounded, unique, and have distinct request IDs.".into());
        }
    }
    let mut report = ReplayReport {
        version: REPLAY_VERSION, profile_key: corpus.profile_key.clone(),
        corpus_sha256: format!("{:x}", Sha256::digest(serde_json::to_vec(corpus).map_err(|e| e.to_string())?)),
        pairs: corpus.pairs.clone(), case_count: corpus.cases.len(), baseline_passed: 0,
        candidate_passed: 0, improvements: 0, regressions: 0, tool_changes: 0,
        failed_cases: vec![], qualified: false, active: false, reason: String::new(), live_applications: 0,
    };
    let mut improved_pairs = BTreeSet::new();
    let mut control_count = 0;
    for case in &corpus.cases {
        let expected = Output {
            visible: case.expected_visible.clone(), reasoning: case.expected_reasoning.clone(),
            tool: case.expected_tool_markup.clone(), unterminated: case.expected_unterminated,
        };
        let (baseline, _) = replay(case, &[], false);
        let (baseline_fragmented, _) = replay(case, &[], true);
        let (candidate, outcomes) = replay(case, &corpus.pairs, false);
        let (fragmented, fragment_outcomes) = replay(case, &corpus.pairs, true);
        let base_ok = baseline == expected && baseline_fragmented == expected;
        let candidate_ok = candidate == expected && fragmented == expected;
        let tool_changed = baseline.tool != candidate.tool || baseline_fragmented.tool != fragmented.tool;
        report.baseline_passed += usize::from(base_ok);
        report.candidate_passed += usize::from(candidate_ok);
        report.regressions += usize::from(base_ok && !candidate_ok);
        report.tool_changes += usize::from(tool_changed);
        if !candidate_ok || tool_changed { report.failed_cases.push(case.request_id.clone()); }
        if base_ok && outcomes.is_empty() && fragment_outcomes.is_empty() { control_count += 1; }
        if !base_ok && candidate_ok && !tool_changed {
            report.improvements += 1;
            for (pair, closed) in outcomes {
                if closed && fragment_outcomes.contains(&(pair.clone(), true)) {
                    improved_pairs.insert(pair);
                }
            }
        }
    }
    report.qualified = report.candidate_passed == report.case_count
        && report.regressions == 0 && report.tool_changes == 0 && report.improvements >= 2
        && control_count >= 2 && improved_pairs.len() == corpus.pairs.len();
    report.active = report.qualified;
    report.reason = if report.qualified { "Reviewed replay passed; all candidate pairs demonstrated benefit.".into() }
        else { "Rejected: require two independent improvements, two unaffected controls, every pair improved, all expected outputs matched, and unchanged tool markup.".into() };
    Ok(report)
}

#[cfg(test)]
pub(crate) fn fixture_corpus(profile_key: String) -> ReplayCorpus {
    let case = |id: &str, text: &str, visible: &str, reasoning: &str, tool: &str| ReplayCase {
        request_id: id.into(), chunks: vec![text.into()], template_pair: None, starts_in_reasoning: false,
        expected_visible: visible.into(), expected_reasoning: reasoning.into(),
        expected_tool_markup: tool.into(), expected_unterminated: false,
    };
    let tool = "<tool_call>{\"name\":\"read_file\",\"arguments\":{}}</tool_call>";
    ReplayCorpus { profile_key, pairs: vec![("<analysis>".into(), "</analysis>".into())], cases: vec![
        case("heldout-1", "<analysis>one</analysis>answer", "answer", "one", ""),
        case("heldout-2", "<analysis>two</analysis>result", "result", "two", ""),
        case("control-1", "Explain <analysis>literal</analysis> tags.", "Explain <analysis>literal</analysis> tags.", "", ""),
        case("control-2", tool, "", "", tool),
        case("control-3", "<think>standard</think>visible", "visible", "standard", ""),
        case("control-4", "~~~xml\n<analysis>literal</analysis>\n~~~\n", "~~~xml\n<analysis>literal</analysis>\n~~~\n", "", ""),
    ] }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independently_labeled_replay_improves_without_regression() {
        let result = qualify(&fixture_corpus("fixture".into())).unwrap();
        assert!(result.qualified, "{result:?}");
        assert_eq!((result.baseline_passed, result.candidate_passed, result.improvements, result.regressions), (4, 6, 2, 0));
    }
    #[test]
    fn literal_prefix_regression_blocks_promotion() {
        let mut corpus = fixture_corpus("fixture".into());
        corpus.cases[0].expected_visible = corpus.cases[0].chunks.concat();
        corpus.cases[0].expected_reasoning.clear();
        let result = qualify(&corpus).unwrap();
        assert!(!result.active);
        assert_eq!(result.regressions, 1);
    }
    #[test]
    fn duplicates_and_tool_tags_are_rejected() {
        let mut corpus = fixture_corpus("fixture".into());
        corpus.cases[1].chunks = corpus.cases[0].chunks.clone();
        assert!(qualify(&corpus).is_err());
        assert!(!valid_pair("<tool_call>", "</tool_call>"));
        assert!(!valid_pair("<think>", "</think>"));
    }
}
