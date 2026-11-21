//! B6 — retrieval-redundancy detector. Faithful port of Electron
//! `inferenceModule.ts` `RetrievalRedundancyDetector` + `reduceRetrievalToolResult`
//! + the overlap helpers. Detects consecutive low-novelty search/read results and
//! returns a soft nudge so the model breaks out of a redundant retrieval loop
//! instead of re-searching/re-reading the same ground.
//!
//! This module is pure (no Tauri imports): the tool loop owns event emission and
//! message injection. Tokens are the right-trimmed source lines themselves rather
//! than a hash — behaviorally identical for set-overlap, and avoids a hash dep.

#![allow(dead_code)] // Wired into the local tool loop; some arms unused until all tools land.

use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;

// Electron parity (inferenceModule.ts:534-538). Starting values, not tuned.
pub const WINDOW_SIZE: usize = 4;
pub const OVERLAP_THRESHOLD: f64 = 0.5;
pub const STREAK_LIMIT: u32 = 3;
pub const COOLDOWN_RESULTS: u32 = 2;
pub const NUDGE_MESSAGE: &str = "These results seem redundant, is there something you're looking for that you may have missed in the results you already have, or do you need to continue this line of reasoning?";
// Preserve the user's original neutral nudge across all redundancy detectors.
// Detection details belong in telemetry, not in a rewritten model prompt.
pub const EVIDENCE_NUDGE_MESSAGE: &str = NUDGE_MESSAGE;
pub const REPEATED_TOOL_NUDGE_MESSAGE: &str = NUDGE_MESSAGE;

#[derive(Debug, Clone)]
struct Interval {
    file: String,
    start_line: i64,
    end_line: i64,
}

#[derive(Debug, Clone)]
enum ReducedKind {
    Tokens(HashSet<String>),
    Intervals(Vec<Interval>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EvidenceUnit {
    Chars,
    Bytes,
}

struct EvidenceReadCoverage {
    unit: EvidenceUnit,
    total: u64,
    range: Range<u64>,
}

struct EvidenceCoverageState {
    unit: EvidenceUnit,
    total: u64,
    ranges: Vec<Range<u64>>,
}

#[derive(Debug, Clone)]
struct Reduced {
    tool_name: String,
    kind: ReducedKind,
}

#[derive(Debug, Clone)]
pub struct RetrievalNudge {
    pub streak_length: u32,
    pub overlap: f64,
    pub tool_names: Vec<String>,
    pub message: &'static str,
}

#[derive(Default)]
pub struct RetrievalRedundancyDetector {
    window: Vec<Reduced>,
    streak: u32,
    streak_tool_names: Vec<String>,
    cooldown_remaining: u32,
    evidence_sources: HashMap<String, String>,
    evidence_coverage: HashMap<String, EvidenceCoverageState>,
    last_evidence_source: Option<String>,
    evidence_streak: u32,
    tool_history: VecDeque<String>,
}

impl RetrievalRedundancyDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Observe one executed tool call + its (already model-facing) result value.
    /// Returns a nudge when STREAK_LIMIT consecutive results each overlap a prior
    /// window by >= OVERLAP_THRESHOLD. Failed/effectful/non-retrieval results are
    /// neutral (no window/streak mutation).
    pub fn observe(
        &mut self,
        tool_name: &str,
        arguments: &Value,
        result: &Value,
    ) -> Option<RetrievalNudge> {
        // Mutations and non-GET HTTP calls can legitimately repeat and must
        // not be treated as retrieval loops based on their output alone.
        let repeat_eligible = matches!(tool_name,
            "read_file" | "read_file_range" | "read_json" | "list_directory"
            | "search_files" | "read_around_match" | "context_search" | "grep"
            | "knowledge_search" | "knowledge_query" | "tavily_search"
            | "mcp_server_list" | "cave_tools_search"
            | "brave_search" | "tracked_folder_read_file"
            | "tracked_folder_search" | "tracked_folder_list_directory")
            || (tool_name == "http_request" && arguments.get("method")
                .and_then(Value::as_str).is_some_and(|m| m.eq_ignore_ascii_case("GET")));
        let repeated_sequence = if repeat_eligible {
            self.observe_repeated_sequence(tool_name, arguments, result)
        } else {
            self.tool_history.clear();
            false
        };
        if tool_name == "read_tool_output" {
            let target = arguments.get("toolCallId")
                .or_else(|| arguments.get("tool_call_id"))
                .and_then(Value::as_str)?;
            let source = self.evidence_sources.get(target).cloned()
                .unwrap_or_else(|| target.to_string());
            if let Some(id) = result.get("toolCallId").and_then(Value::as_str) {
                self.evidence_sources.insert(id.to_string(), source.clone());
            }
            // A repeated source can mean legitimate pagination, a larger
            // retrieval of previously truncated output, or an actual reread.
            // Only successful results with *known returned coverage*
            // are eligible. Never infer redundancy from tool name, ID, or
            // requested limit/offset without checking what was delivered.
            let Some(range) = evidence_read_coverage(result) else {
                self.last_evidence_source = None;
                self.evidence_streak = 0;
                return None;
            };
            let new_evidence = match self.evidence_coverage.get_mut(&source) {
                Some(previous) if previous.unit == range.unit && previous.total == range.total =>
                    merge_evidence_coverage(&mut previous.ranges, range.range),
                _ => {
                    // A source revised between reads, or a legacy byte-only
                    // response following a character-based response, cannot
                    // be compared safely. Treat it as new evidence.
                    self.evidence_coverage.insert(source.clone(), EvidenceCoverageState {
                        unit: range.unit,
                        total: range.total,
                        ranges: vec![range.range],
                    });
                    true
                }
            };
            if new_evidence {
                self.evidence_streak = 0;
            } else {
                self.evidence_streak = if self.last_evidence_source.as_deref() == Some(&source) {
                    self.evidence_streak.saturating_add(1)
                } else { 1 };
            }
            self.last_evidence_source = Some(source);
            if self.evidence_streak >= STREAK_LIMIT {
                let streak = self.evidence_streak;
                self.evidence_streak = 0;
                return Some(RetrievalNudge {
                    streak_length: streak,
                    overlap: 1.0,
                    tool_names: vec![tool_name.to_string()],
                    message: EVIDENCE_NUDGE_MESSAGE,
                });
            }
            return None;
        }
        // A different operation breaks the consecutive evidence-read streak.
        self.last_evidence_source = None;
        self.evidence_streak = 0;
        let generic_nudge = repeated_sequence.then(|| RetrievalNudge {
            streak_length: 3,
            overlap: 1.0,
            tool_names: vec![tool_name.to_string()],
            message: REPEATED_TOOL_NUDGE_MESSAGE,
        });
        let Some(reduced) = reduce_retrieval_tool_result(tool_name, arguments, result) else {
            return generic_nudge;
        };
        let overlap = overlap_against_window(&reduced, &self.window);
        let reduced_tool = reduced.tool_name.clone();
        self.window.push(reduced);
        if self.window.len() > WINDOW_SIZE {
            self.window.remove(0);
        }

        if self.cooldown_remaining > 0 {
            self.cooldown_remaining -= 1;
            self.streak = 0;
            self.streak_tool_names.clear();
            return generic_nudge;
        }

        if overlap < OVERLAP_THRESHOLD {
            self.streak = 0;
            self.streak_tool_names.clear();
            return generic_nudge;
        }

        self.streak += 1;
        self.streak_tool_names.push(reduced_tool);
        if self.streak < STREAK_LIMIT {
            return generic_nudge;
        }

        let nudge = RetrievalNudge {
            streak_length: self.streak,
            overlap,
            tool_names: self.streak_tool_names.clone(),
            message: NUDGE_MESSAGE,
        };
        self.streak = 0;
        self.streak_tool_names.clear();
        self.cooldown_remaining = COOLDOWN_RESULTS;
        Some(nudge)
    }

    fn observe_repeated_sequence(&mut self, tool: &str, arguments: &Value, result: &Value) -> bool {
        // Only model-visible outcome, not changing attempt IDs, durations or
        // timestamps. Distinct methods or arguments remain distinct actions.
        let outcome = serde_json::json!({
            "ok":result.get("ok"), "error":result.get("error"),
            "output":result.get("output"), "executionStatus":result.get("executionStatus"),
        });
        let mut semantic_arguments = arguments.clone();
        if let Value::Object(object) = &mut semantic_arguments {
            object.remove("agentIntent");
        }
        let key = serde_json::to_string(&(tool, semantic_arguments, outcome)).unwrap_or_default();
        self.tool_history.push_back(key);
        if self.tool_history.len() > 24 { self.tool_history.pop_front(); }
        let entries: Vec<&String> = self.tool_history.iter().collect();
        let n = entries.len();
        // Three identical calls; or two adjacent repetitions of a sequence of
        // 2..8 calls (A-B-A-B, A-B-C-A-B-C, ...). Compare outcomes as well as
        // the requested action so changed state is not mistaken for a loop.
        let repeated = (n >= 3 && entries[n-1] == entries[n-2] && entries[n-2] == entries[n-3])
            || (2..=8).any(|size| n >= size * 2
                && entries[n-size*2..n-size] == entries[n-size..n]);
        if repeated { self.tool_history.clear(); }
        repeated
    }
}

/// Returns the *delivered* half-open range, not the requested range. The
/// tool-result wrapper places the read_tool_output response in `output`; the
/// direct response shape is also accepted by unit tests and legacy callers.
/// Character offsets and evidence byte offsets must never be mixed.
fn evidence_read_coverage(result: &Value) -> Option<EvidenceReadCoverage> {
    if result.get("ok") == Some(&Value::Bool(false)) {
        return None;
    }
    let response = result.get("output").filter(|value| value.is_object()).unwrap_or(result);
    if response.get("found").and_then(Value::as_bool) != Some(true) ||
        response.get("reason").and_then(Value::as_str).is_some()
    {
        return None;
    }
    if let (Some(start), Some(returned), Some(total)) = (
        response.get("offset").and_then(Value::as_u64),
        response.get("returnedChars").and_then(Value::as_u64),
        response.get("totalChars").and_then(Value::as_u64),
    ) {
        let end = start.checked_add(returned)?;
        return (returned > 0 && end <= total).then_some(EvidenceReadCoverage {
            unit: EvidenceUnit::Chars,
            total,
            range: start..end,
        });
    }
    // Older evidence views may only expose byte coverage. These represent
    // exactly the bytes actually supplied to the model, not a requested page.
    let coverage = response.get("evidenceCoverage")?;
    let start = coverage.get("startByte").and_then(Value::as_u64)?;
    let end = coverage.get("endByteExclusive").and_then(Value::as_u64)?;
    let total = coverage.get("sourceBytes").and_then(Value::as_u64)?;
    (start < end && end <= total).then_some(EvidenceReadCoverage {
        unit: EvidenceUnit::Bytes,
        total,
        range: start..end,
    })
}

/// Record the union of observed ranges for one immutable tool-call result.
/// Returns true only when the union expands; repeated or overlapping pages
/// that are already completely covered do not count as new evidence.
fn merge_evidence_coverage(covered: &mut Vec<Range<u64>>, incoming: Range<u64>) -> bool {
    let before: u64 = covered.iter().map(|range| range.end - range.start).sum();
    covered.push(incoming);
    covered.sort_unstable_by_key(|range| range.start);
    let mut merged: Vec<Range<u64>> = Vec::with_capacity(covered.len());
    for range in covered.drain(..) {
        if let Some(last) = merged.last_mut() {
            if range.start <= last.end {
                last.end = last.end.max(range.end);
                continue;
            }
        }
        merged.push(range);
    }
    let after: u64 = merged.iter().map(|range| range.end - range.start).sum();
    *covered = merged;
    after > before
}

fn reduce_retrieval_tool_result(
    tool_name: &str,
    arguments: &Value,
    result: &Value,
) -> Option<Reduced> {
    if result.get("ok") == Some(&Value::Bool(false)) {
        return None;
    }
    let kind = match tool_name {
        "search_files" => ReducedKind::Tokens(search_file_hit_tokens(result)),
        "tavily_search" => ReducedKind::Tokens(tavily_result_tokens(result)),
        "read_around_match" | "read_file_range" => {
            ReducedKind::Intervals(ranged_read_intervals(result))
        }
        "read_file" | "read_json" | "list_directory" => ReducedKind::Tokens(line_hash_tokens(
            &model_facing_output_text(result, tool_name),
        )),
        "http_request" => {
            let method = arguments
                .get("method")
                .and_then(Value::as_str)
                .map(|m| m.to_ascii_uppercase())
                .unwrap_or_default();
            if method == "GET" {
                ReducedKind::Tokens(line_hash_tokens(&model_facing_output_text(
                    result, tool_name,
                )))
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(Reduced {
        tool_name: tool_name.to_string(),
        kind,
    })
}

fn overlap_against_window(reduced: &Reduced, window: &[Reduced]) -> f64 {
    match &reduced.kind {
        ReducedKind::Tokens(tokens) => token_set_overlap(tokens, window),
        ReducedKind::Intervals(intervals) => interval_overlap(intervals, window),
    }
}

fn token_set_overlap(new_tokens: &HashSet<String>, window: &[Reduced]) -> f64 {
    if new_tokens.is_empty() {
        return 0.0;
    }
    let mut union: HashSet<&String> = HashSet::new();
    for entry in window {
        if let ReducedKind::Tokens(tokens) = &entry.kind {
            for token in tokens {
                union.insert(token);
            }
        }
    }
    if union.is_empty() {
        return 0.0;
    }
    let overlap = new_tokens
        .iter()
        .filter(|token| union.contains(*token))
        .count();
    overlap as f64 / new_tokens.len() as f64
}

fn interval_overlap(new_intervals: &[Interval], window: &[Reduced]) -> f64 {
    let normalized_new: Vec<Interval> = new_intervals
        .iter()
        .filter_map(normalize_interval)
        .collect();
    if normalized_new.is_empty() {
        return 0.0;
    }
    let mut by_file: HashMap<String, Vec<Interval>> = HashMap::new();
    for entry in window {
        if let ReducedKind::Intervals(intervals) = &entry.kind {
            for interval in intervals {
                if let Some(normalized) = normalize_interval(interval) {
                    by_file
                        .entry(normalized.file.clone())
                        .or_default()
                        .push(normalized);
                }
            }
        }
    }

    let mut overlapped_lines: i64 = 0;
    let mut total_lines: i64 = 0;
    for interval in &normalized_new {
        total_lines += interval_line_count(interval);
        let merged = merge_intervals(by_file.get(&interval.file).cloned().unwrap_or_default());
        for candidate in &merged {
            let start = interval.start_line.max(candidate.start_line);
            let end = interval.end_line.min(candidate.end_line);
            if end >= start {
                overlapped_lines += end - start + 1;
            }
        }
    }
    if total_lines > 0 {
        overlapped_lines as f64 / total_lines as f64
    } else {
        0.0
    }
}

fn search_file_hit_tokens(result: &Value) -> HashSet<String> {
    let mut tokens = HashSet::new();
    let Some(output) = model_facing_output(result) else {
        return tokens;
    };
    let Some(matches) = output.get("matches").and_then(Value::as_array) else {
        return tokens;
    };
    for entry in matches {
        let file = entry
            .get("path")
            .and_then(Value::as_str)
            .map(normalize_file)
            .unwrap_or_default();
        let line = entry
            .get("line")
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite())
            .map(|n| n.trunc() as i64);
        if !file.is_empty() {
            if let Some(line) = line {
                tokens.insert(format!("{file}:{line}"));
            }
        }
    }
    tokens
}

fn tavily_result_tokens(result: &Value) -> HashSet<String> {
    let mut tokens = HashSet::new();
    let Some(output) = model_facing_output(result) else {
        return tokens;
    };
    let Some(results) = output.get("results").and_then(Value::as_array) else {
        return tokens;
    };
    for entry in results {
        let id = entry
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                entry
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        if let Some(id) = id {
            tokens.insert(id.to_string());
        }
    }
    tokens
}

fn ranged_read_intervals(result: &Value) -> Vec<Interval> {
    let Some(output) = model_facing_output(result) else {
        return vec![];
    };
    if !output.is_object() {
        return vec![];
    }
    let file = output
        .get("path")
        .and_then(Value::as_str)
        .map(normalize_file)
        .unwrap_or_default();
    let start = output
        .get("startLine")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .map(|n| n.trunc() as i64);
    let end = output
        .get("endLine")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .map(|n| n.trunc() as i64);
    match (file.is_empty(), start, end) {
        (false, Some(start_line), Some(end_line)) => normalize_interval(&Interval {
            file,
            start_line,
            end_line,
        })
        .into_iter()
        .collect(),
        _ => vec![],
    }
}

/// Right-trim each line and drop blank lines; the line text is the token.
fn line_hash_tokens(content: &str) -> HashSet<String> {
    let mut tokens = HashSet::new();
    for line in content.split('\n') {
        let normalized = line.trim_end();
        if normalized.is_empty() {
            continue;
        }
        tokens.insert(normalized.to_string());
    }
    tokens
}

fn model_facing_output(result: &Value) -> Option<&Value> {
    if let Some(output) = result.get("output") {
        return Some(output);
    }
    result.get("outputPreview")
}

fn model_facing_output_text(result: &Value, tool_name: &str) -> String {
    let Some(output) = model_facing_output(result) else {
        return String::new();
    };
    if let Value::String(text) = output {
        return text.clone();
    }
    let Some(record) = output.as_object() else {
        return if output.is_null() {
            String::new()
        } else {
            serde_json::to_string(output).unwrap_or_default()
        };
    };
    if tool_name == "read_file" {
        if let Some(Value::String(content)) = record.get("content") {
            return content.clone();
        }
    }
    if tool_name == "http_request" {
        if let Some(Value::String(body)) = record.get("body") {
            return body.clone();
        }
    }
    if tool_name == "read_json" {
        if let Some(value) = record.get("value").or_else(|| record.get("data")) {
            return serde_json::to_string(value).unwrap_or_default();
        }
    }
    if tool_name == "list_directory" {
        if let Some(entries) = record.get("entries") {
            return serde_json::to_string(entries).unwrap_or_default();
        }
    }
    serde_json::to_string(output).unwrap_or_default()
}

fn normalize_interval(interval: &Interval) -> Option<Interval> {
    if interval.file.is_empty() || interval.end_line < interval.start_line {
        return None;
    }
    Some(Interval {
        file: normalize_file(&interval.file),
        start_line: interval.start_line,
        end_line: interval.end_line,
    })
}

fn normalize_file(path: &str) -> String {
    path.trim().replace('\\', "/").to_ascii_lowercase()
}

fn interval_line_count(interval: &Interval) -> i64 {
    interval.end_line - interval.start_line + 1
}

fn merge_intervals(intervals: Vec<Interval>) -> Vec<Interval> {
    let mut sorted: Vec<Interval> = intervals.iter().filter_map(normalize_interval).collect();
    sorted.sort_by(|left, right| {
        left.start_line
            .cmp(&right.start_line)
            .then(left.end_line.cmp(&right.end_line))
    });
    let mut merged: Vec<Interval> = Vec::new();
    for interval in sorted {
        match merged.last_mut() {
            Some(last) if interval.start_line <= last.end_line + 1 => {
                last.end_line = last.end_line.max(interval.end_line);
            }
            _ => merged.push(interval),
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn evidence_result(call_id: &str, original: &str, start: u64, count: u64, total: u64) -> Value {
        json!({
            "ok": true,
            "toolCallId": call_id,
            "output": {
                "found": true,
                "toolCallId": original,
                "offset": start,
                "returnedChars": count,
                "totalChars": total,
                "truncated": start + count < total,
            },
        })
    }

    #[test]
    fn session_replay_expanding_a_truncated_read_is_progress_not_redundancy() {
        let mut d = RetrievalRedundancyDetector::new();
        // Real sess-1793158233951955000 pattern: all three reads use the
        // same source, but the second expands 5k to the entire 19,698-char
        // result. The third repeats that full range.
        for (id, limit, count) in [
            ("read-1", Some(5000), 5000),
            ("read-2", None, 19698),
            ("read-3", Some(20000), 19698),
        ] {
            let mut args = json!({"toolCallId":"release-response"});
            if let Some(limit) = limit { args["limit"] = json!(limit); }
            assert!(d.observe("read_tool_output", &args,
                &evidence_result(id, "release-response", 0, count, 19698)).is_none());
        }
        assert_eq!(d.evidence_streak, 1, "only the third read repeated existing coverage");
        // A sustained sequence of *no-new-evidence* reads still deserves a
        // nudge; differing argument spelling alone does not make them novel.
        for id in ["read-4", "read-5"] {
            let hit = d.observe("read_tool_output", &json!({"toolCallId":"release-response"}),
                &evidence_result(id, "release-response", 0, 19698, 19698));
            if id == "read-4" { assert!(hit.is_none()); }
            else { assert_eq!(hit.unwrap().message, EVIDENCE_NUDGE_MESSAGE); }
        }
    }

    #[test]
    fn different_pages_and_partial_overlaps_always_reset_evidence_streak() {
        let mut d = RetrievalRedundancyDetector::new();
        for (id, start, count) in [
            ("page-1", 0, 5000),
            ("page-2", 5000, 5000),
            ("page-3", 7500, 5000),
            ("page-4", 12500, 5000),
            ("page-5", 17500, 2500),
        ] {
            let hit = d.observe("read_tool_output",
                &json!({"toolCallId":"source","offset":start,"limit":count}),
                &evidence_result(id, "source", start, count, 20000));
            assert!(hit.is_none(), "{id} extends the delivered source coverage");
        }
        assert_eq!(d.evidence_streak, 0);
        assert_eq!(d.evidence_coverage["source"].ranges, vec![0..20000]);
        // A repeat of an entirely covered subrange is not new evidence.
        assert!(d.observe("read_tool_output", &json!({"toolCallId":"source","offset":7500}),
            &evidence_result("repeat", "source", 7500, 5000, 20000)).is_none());
        assert_eq!(d.evidence_streak, 1);
    }

    #[test]
    fn recursive_evidence_wrappers_are_one_source_but_only_nudge_on_repeated_coverage() {
        let mut d = RetrievalRedundancyDetector::new();
        for (id, target) in [
            ("read-1","original"),("read-2","read-1"),("read-3","read-2"),("read-4","read-3"),
        ] {
            let hit = d.observe("read_tool_output", &json!({"toolCallId":target}),
                &evidence_result(id, target, 0, 100, 100));
            if id == "read-4" { assert!(hit.is_some()); }
            else { assert!(hit.is_none()); }
        }
        // A different task breaks the evidence streak, not a ban on reads.
        assert!(d.observe("knowledge_query", &json!({}), &json!({"ok":true})).is_none());
        assert!(d.observe("read_tool_output", &json!({"toolCallId":"different"}),
            &evidence_result("other", "different", 0, 100, 100)).is_none());
    }

    #[test]
    fn unknown_failed_and_incomplete_reads_cannot_trigger_false_redundancy() {
        let mut d = RetrievalRedundancyDetector::new();
        let args = json!({"toolCallId":"source"});
        assert!(d.observe("read_tool_output", &args,
            &evidence_result("first", "source", 0, 30, 30)).is_none());
        assert!(d.observe("read_tool_output", &args,
            &evidence_result("second", "source", 0, 30, 30)).is_none());
        for result in [
            json!({"ok":false,"error":"timeout"}),
            json!({"ok":true,"output":{"found":false,"reason":"incomplete"}}),
            json!({"ok":true,"output":{"found":true,"reason":"out_of_range","totalChars":30}}),
            json!({"ok":true,"output":{"found":true}}),
            json!({"ok":true,"output":{"found":true,"offset":0,"returnedChars":100,"totalChars":30}}),
        ] {
            assert!(d.observe("read_tool_output", &args, &result).is_none());
            assert_eq!(d.evidence_streak, 0);
        }
        assert!(d.observe("read_tool_output", &args,
            &evidence_result("third", "source", 0, 30, 30)).is_none());
        assert_eq!(d.evidence_streak, 1);
    }

    #[test]
    fn changed_source_length_and_byte_only_legacy_coverage_cannot_be_mixed() {
        let mut d = RetrievalRedundancyDetector::new();
        let args = json!({"toolCallId":"source"});
        assert!(d.observe("read_tool_output", &args,
            &evidence_result("a", "source", 0, 100, 100)).is_none());
        assert!(d.observe("read_tool_output", &args,
            &evidence_result("b", "source", 0, 100, 100)).is_none());
        assert_eq!(d.evidence_streak, 1);
        assert!(d.observe("read_tool_output", &args,
            &evidence_result("c", "source", 0, 100, 120)).is_none());
        assert_eq!(d.evidence_streak, 0, "revised evidence cannot count as redundant");
        let legacy = json!({"ok":true,"output":{"found":true,"evidenceCoverage":{
            "startByte":0,"endByteExclusive":160,"sourceBytes":160
        }}});
        assert!(d.observe("read_tool_output", &args, &legacy).is_none());
        assert_eq!(d.evidence_streak, 0, "character and byte intervals are distinct units");
        assert!(d.observe("read_tool_output", &args,
            &evidence_result("d", "source", 0, 120, 120)).is_none());
        assert_eq!(d.evidence_streak, 0);
    }

    #[test]
    fn repeated_failed_tool_call_nudges_but_different_method_does_not() {
        let mut d = RetrievalRedundancyDetector::new();
        let failure = json!({"ok":false,"error":"read_authority_denied"});
        assert!(d.observe("read_file",&json!({"path":"fact-user-identity.json"}),&failure).is_none());
        assert!(d.observe("grep",&json!({"pattern":"fact-user-identity"}),&failure).is_none());
        assert!(d.observe("read_file",&json!({"path":"fact-user-identity.json"}),&failure).is_none());
        assert!(d.observe("read_file",&json!({"path":"fact-user-identity.json"}),&failure).is_none());
        let hit = d.observe("read_file",&json!({"path":"fact-user-identity.json"}),&failure);
        assert_eq!(hit.unwrap().message, REPEATED_TOOL_NUDGE_MESSAGE);
    }

    #[test]
    fn repeated_tool_sequence_with_identical_results_nudges() {
        let mut d = RetrievalRedundancyDetector::new();
        let failure = json!({"ok":false,"error":"same failure"});
        for (idx, name) in ["read_file", "grep", "read_file", "grep"].into_iter().enumerate() {
            let hit = d.observe(name,&json!({"target":"same"}),&failure);
            if idx == 3 { assert_eq!(hit.unwrap().message, REPEATED_TOOL_NUDGE_MESSAGE); }
            else { assert!(hit.is_none()); }
        }
    }

    #[test]
    fn dev_mcp_server_status_loop_nudges_despite_new_agent_intent_every_call() {
        let mut d = RetrievalRedundancyDetector::new();
        let unchanged = json!({
            "ok": true,
            "output": {"servers": [{"id": "parallel-search", "enabled": true, "status": "idle", "toolCount": 2}]}
        });
        for i in 0..3 {
            let nudge = d.observe("mcp_server_list", &json!({
                "agentIntent": format!("Verify the same server, reworded {i}"),
            }), &unchanged);
            if i == 2 {
                assert_eq!(nudge.unwrap().message, REPEATED_TOOL_NUDGE_MESSAGE);
            } else {
                assert!(nudge.is_none());
            }
        }
    }

    #[test]
    fn discovery_same_result_nudges_but_new_query_or_changed_catalog_does_not() {
        let mut d = RetrievalRedundancyDetector::new();
        let first = json!({"ok":true, "output":{"toolNames":["web_search"]}});
        let changed = json!({"ok":true, "output":{"toolNames":["web_search","web_fetch"]}});
        assert!(d.observe("cave_tools_search", &json!({"family":"web_search","agentIntent":"A"}), &first).is_none());
        assert!(d.observe("cave_tools_search", &json!({"family":"web_search","agentIntent":"B"}), &changed).is_none());
        assert!(d.observe("cave_tools_search", &json!({"family":"mcp_tools","agentIntent":"C"}), &changed).is_none());
        assert!(d.observe("cave_tools_search", &json!({"family":"web_search","agentIntent":"D"}), &changed).is_none());
    }

    fn tracked(
        detector: &mut RetrievalRedundancyDetector,
        tool: &str,
        args: Value,
        output: Value,
    ) -> Option<RetrievalNudge> {
        let result =
            json!({ "ok": true, "toolName": tool, "permission": "allowed", "output": output });
        detector.observe(tool, &args, &result)
    }

    fn failed(
        detector: &mut RetrievalRedundancyDetector,
        tool: &str,
        args: Value,
    ) -> Option<RetrievalNudge> {
        let result =
            json!({ "ok": false, "toolName": tool, "permission": "allowed", "error": "boom" });
        detector.observe(tool, &args, &result)
    }

    // Ported from electron/test/retrievalRedundancyDetectorTest.ts.

    #[test]
    fn fires_one_nudge_after_three_consecutive_redundant_tracked_results() {
        let mut d = RetrievalRedundancyDetector::new();
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "a.txt" }),
            json!({ "content": "alpha\nbeta\ngamma\ndelta" })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "b.txt" }),
            json!({ "content": "alpha\nbeta\nepsilon\nzeta" })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "c.txt" }),
            json!({ "content": "alpha\ngamma\neta\ntheta" })
        )
        .is_none());
        let nudge = tracked(
            &mut d,
            "read_file",
            json!({ "path": "d.txt" }),
            json!({ "content": "beta\ngamma\niota\nkappa" }),
        )
        .expect("third consecutive >=50% overlap fires");
        assert_eq!(nudge.streak_length, 3);
        assert!((nudge.overlap - 0.5).abs() < 1e-9);
        assert_eq!(
            nudge.tool_names,
            vec!["read_file", "read_file", "read_file"]
        );
        assert_eq!(nudge.message, NUDGE_MESSAGE);

        // Cooldown suppresses immediate re-fire.
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "e.txt" }),
            json!({ "content": "alpha\nbeta\nlambda\nmu" })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "f.txt" }),
            json!({ "content": "alpha\ngamma\nnu\nxi" })
        )
        .is_none());
    }

    #[test]
    fn ignores_effectful_tools_and_non_get_http_request() {
        let mut d = RetrievalRedundancyDetector::new();
        for _ in 0..5 {
            assert!(tracked(
                &mut d,
                "write_file",
                json!({ "path": "out.txt", "content": "same" }),
                json!({ "path": "out.txt", "bytes": 4 })
            )
            .is_none());
            assert!(tracked(
                &mut d,
                "http_request",
                json!({ "url": "http://localhost:3000", "method": "POST", "body": "same" }),
                json!({ "status": 200, "body": "same" })
            )
            .is_none());
            assert!(tracked(
                &mut d,
                "http_request",
                json!({ "url": "http://localhost:3000", "method": "PUT", "body": "same" }),
                json!({ "status": 200, "body": "same" })
            )
            .is_none());
        }
    }

    #[test]
    fn tracks_get_http_request_responses() {
        let mut d = RetrievalRedundancyDetector::new();
        let args = json!({ "url": "http://localhost:3000/status", "method": "GET" });
        assert!(tracked(
            &mut d,
            "http_request",
            args.clone(),
            json!({ "status": 200, "body": "alpha\nbeta\ngamma\ndelta" })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "http_request",
            args.clone(),
            json!({ "status": 200, "body": "alpha\nbeta\nepsilon\nzeta" })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "http_request",
            args.clone(),
            json!({ "status": 200, "body": "alpha\ngamma\neta\ntheta" })
        )
        .is_none());
        let nudge = tracked(
            &mut d,
            "http_request",
            args,
            json!({ "status": 200, "body": "beta\ngamma\niota\nkappa" }),
        )
        .expect("GET http_request bodies are tracked");
        assert!((nudge.overlap - 0.5).abs() < 1e-9);
        assert_eq!(
            nudge.tool_names,
            vec!["http_request", "http_request", "http_request"]
        );
    }

    #[test]
    fn stays_silent_when_tracked_results_are_genuinely_novel() {
        let mut d = RetrievalRedundancyDetector::new();
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "p1.txt" }),
            json!({ "content": "alpha\nbeta\ngamma\ndelta" })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "p2.txt" }),
            json!({ "content": "alpha\nepsilon\nzeta\neta" })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "p3.txt" }),
            json!({ "content": "beta\ntheta\niota\nkappa" })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "p4.txt" }),
            json!({ "content": "gamma\nlambda\nmu\nnu" })
        )
        .is_none());
    }

    #[test]
    fn failed_results_are_neutral_to_window_and_streak() {
        let mut d = RetrievalRedundancyDetector::new();
        assert!(failed(
            &mut d,
            "read_file_range",
            json!({ "path": "a.txt", "startLine": 1, "endLine": 5 })
        )
        .is_none());
        assert!(failed(
            &mut d,
            "read_around_match",
            json!({ "path": "a.txt", "line": 999 })
        )
        .is_none());
        assert!(failed(&mut d, "read_file", json!({ "path": "a.txt" })).is_none());
        // Window/streak untouched: a following lone result cannot be redundant.
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "b.txt" }),
            json!({ "content": "alpha\nbeta\ngamma\ndelta" })
        )
        .is_none());
    }

    #[test]
    fn success_failure_success_preserves_the_redundancy_streak() {
        let mut d = RetrievalRedundancyDetector::new();
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "seed.txt" }),
            json!({ "content": "alpha\nbeta\ngamma\ndelta" })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "second.txt" }),
            json!({ "content": "alpha\nbeta\nepsilon\nzeta" })
        )
        .is_none());
        // Failure in the middle is neutral.
        assert!(failed(
            &mut d,
            "read_file_range",
            json!({ "path": "missing.txt", "startLine": 1, "endLine": 5 })
        )
        .is_none());
        assert!(tracked(
            &mut d,
            "read_file",
            json!({ "path": "third.txt" }),
            json!({ "content": "alpha\ngamma\neta\ntheta" })
        )
        .is_none());
        let nudge = tracked(
            &mut d,
            "read_file",
            json!({ "path": "fourth.txt" }),
            json!({ "content": "beta\ngamma\niota\nkappa" }),
        )
        .expect("streak survives an intervening failure");
        assert_eq!(nudge.streak_length, 3);
        assert_eq!(
            nudge.tool_names,
            vec!["read_file", "read_file", "read_file"]
        );
    }
}
