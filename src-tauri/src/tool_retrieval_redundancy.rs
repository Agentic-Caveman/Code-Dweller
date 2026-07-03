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
use std::collections::{HashMap, HashSet};

// Electron parity (inferenceModule.ts:534-538). Starting values, not tuned.
pub const WINDOW_SIZE: usize = 4;
pub const OVERLAP_THRESHOLD: f64 = 0.5;
pub const STREAK_LIMIT: u32 = 3;
pub const COOLDOWN_RESULTS: u32 = 2;
pub const NUDGE_MESSAGE: &str = "These results seem redundant, is there something you're looking for that you may have missed in the results you already have, or do you need to continue this line of reasoning?";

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
        let reduced = reduce_retrieval_tool_result(tool_name, arguments, result)?;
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
            return None;
        }

        if overlap < OVERLAP_THRESHOLD {
            self.streak = 0;
            self.streak_tool_names.clear();
            return None;
        }

        self.streak += 1;
        self.streak_tool_names.push(reduced_tool);
        if self.streak < STREAK_LIMIT {
            return None;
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
