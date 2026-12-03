pub(crate) const STANDARD_REASONING_DELIMITERS: [(&str, &str); 4] = [
    ("<think>", "</think>"),
    ("<reasoning>", "</reasoning>"),
    ("<thought>", "</thought>"),
    ("<|channel>thought\n", "<channel|>"),
];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct AssistantOutputMarkupChunk {
    pub visible: String,
    pub reasoning: String,
    /// Tool-call markup the model emitted as text (a `<tool_*>`/`<function_*>`
    /// wrapper around a JSON object) instead of a native `tool_calls` entry.
    /// Suppressed from the visible stream and captured here so arbitration can
    /// lift it into the native transport and execute it.
    pub tool_markup: String,
}

#[derive(Debug)]
pub(crate) struct AssistantOutputMarkupParser {
    pending: String,
    in_think: bool,
    open_delimiter: String,
    close_delimiter: String,
    profile_reasoning_tags: Vec<(String, String)>,
    active_reasoning_close_delimiter: String,
    assumed_reasoning_prefix: bool,
    in_fence: bool,
    fence_marker: Option<&'static str>,
    line_prefix: String,
    fence_checked_this_line: bool,
    visible_non_whitespace: bool,
    suppress_leading_whitespace: bool,
    /// Inside the JSON object of a tag-wrapped tool call (captured, not shown).
    in_tool_call: bool,
    tool_depth: usize,
    tool_in_string: bool,
    tool_escaped: bool,
    /// Accumulated tool-call markup across all chunks, for the caller to lift into
    /// the native transport once the pass completes.
    captured_tool_markup: String,
    active_profile_pair: Option<(String, String)>,
    observed_profile_pairs: Vec<((String, String), bool)>,
    discovery_prefix: String,
}

impl Default for AssistantOutputMarkupParser {
    fn default() -> Self {
        Self::with_reasoning_delimiters("<think>".to_string(), "</think>".to_string(), false)
    }
}

impl AssistantOutputMarkupParser {
    pub(crate) fn with_profile_reasoning_tags(
        open_delimiter: String,
        close_delimiter: String,
        starts_in_reasoning: bool,
        profile_reasoning_tags: &[(String, String)],
    ) -> Self {
        let mut parser =
            Self::with_reasoning_delimiters(open_delimiter, close_delimiter, starts_in_reasoning);
        // Learned delimiters are additive; never replace the template's
        // authoritative pair, especially when generation begins in reasoning.
        parser.profile_reasoning_tags = profile_reasoning_tags.iter()
            .filter(|(open, close)| !open.is_empty() && !close.is_empty())
            .cloned().collect();
        parser
    }

    pub(crate) fn with_reasoning_delimiters(
        open_delimiter: String,
        close_delimiter: String,
        starts_in_reasoning: bool,
    ) -> Self {
        Self {
            pending: String::new(),
            in_think: starts_in_reasoning,
            open_delimiter,
            active_reasoning_close_delimiter: close_delimiter.clone(),
            close_delimiter,
            profile_reasoning_tags: Vec::new(),
            assumed_reasoning_prefix: starts_in_reasoning,
            in_fence: false,
            fence_marker: None,
            line_prefix: String::new(),
            fence_checked_this_line: false,
            visible_non_whitespace: false,
            suppress_leading_whitespace: false,
            in_tool_call: false,
            tool_depth: 0,
            tool_in_string: false,
            tool_escaped: false,
            captured_tool_markup: String::new(),
            active_profile_pair: None,
            observed_profile_pairs: Vec::new(),
            discovery_prefix: String::new(),
        }
    }

    /// Take the tool-call markup captured (and suppressed from the visible stream)
    /// across the pass, for the caller to lift into the native transport.
    pub(crate) fn take_tool_markup(&mut self) -> String {
        std::mem::take(&mut self.captured_tool_markup)
    }

    pub(crate) fn has_tool_markup(&self) -> bool {
        !self.captured_tool_markup.trim().is_empty()
    }

    pub(crate) fn unterminated_reasoning(&self) -> bool {
        self.in_think
    }

    pub(crate) fn profile_outcomes(&self) -> Vec<((String, String), bool)> {
        let mut outcomes = self.observed_profile_pairs.clone();
        if let Some(pair) = &self.active_profile_pair {
            outcomes.push((pair.clone(), false));
        }
        outcomes
    }

    /// Lexical discovery only. Matching tags are candidates, not ground truth.
    /// Keep a bounded transient prefix; never persist the response itself.
    pub(crate) fn discovered_prefix_pair(&self) -> Option<(String, String)> {
        let prefix = self.discovery_prefix.trim_start();
        let end = prefix.find('>')?;
        let open = prefix.get(..=end)?;
        let name = open.strip_prefix('<')?.strip_suffix('>')?;
        let close = format!("</{name}>");
        if !crate::parser_replay::valid_pair(open, &close) {
            return None;
        }
        let rest = &prefix[end + 1..];
        let close_at = rest.find(&close)?;
        if rest[..close_at].trim().is_empty() || rest[close_at + close.len()..].trim().is_empty() {
            return None;
        }
        Some((open.into(), close))
    }

    pub(crate) fn observe_structured_reasoning(&mut self) {
        if self.assumed_reasoning_prefix && self.pending.is_empty() {
            self.in_think = false;
        }
        self.assumed_reasoning_prefix = false;
    }

    pub(crate) fn consume(&mut self, chunk: &str) -> AssistantOutputMarkupChunk {
        if chunk.is_empty() {
            return AssistantOutputMarkupChunk::default();
        }
        let room = 8192usize.saturating_sub(self.discovery_prefix.len());
        if room > 0 {
            let mut n = room.min(chunk.len());
            while !chunk.is_char_boundary(n) { n -= 1; }
            self.discovery_prefix.push_str(&chunk[..n]);
        }
        self.pending.push_str(chunk);
        self.drain(false)
    }

    #[cfg(test)]
    pub(crate) fn finish(&mut self) -> AssistantOutputMarkupChunk {
        self.drain(true)
    }

    fn drain(&mut self, final_chunk: bool) -> AssistantOutputMarkupChunk {
        let mut visible = String::new();
        let mut reasoning = String::new();
        let mut tool_markup = String::new();
        let delimiters = reasoning_delimiters(&self.open_delimiter, &self.close_delimiter);
        while !self.pending.is_empty() {
            if self.in_think {
                let active_close = self.active_reasoning_close_delimiter.clone();
                let active_close_lower = active_close.to_ascii_lowercase();
                let lower = self.pending.to_ascii_lowercase();
                if let Some(close_index) = lower.find(&active_close_lower) {
                    reasoning.push_str(&self.pending[..close_index]);
                    self.pending = self.pending[close_index + active_close.len()..].to_string();
                    self.in_think = false;
                    if let Some(pair) = self.active_profile_pair.take() {
                        if !self.observed_profile_pairs.contains(&(pair.clone(), true)) {
                            self.observed_profile_pairs.push((pair, true));
                        }
                    }
                    self.assumed_reasoning_prefix = false;
                    self.suppress_leading_whitespace = !self.visible_non_whitespace;
                    continue;
                }
                let keep = if final_chunk {
                    0
                } else {
                    longest_suffix_prefix_len(&self.pending, &active_close)
                };
                let take_len = self.pending.len().saturating_sub(keep);
                reasoning.push_str(&self.pending[..take_len]);
                self.pending = self.pending[take_len..].to_string();
                if final_chunk {
                    self.pending.clear();
                    self.in_think = false;
                }
                break;
            }

            if self.in_tool_call {
                // Capture the JSON object of a tag-wrapped tool call into
                // tool_markup, tracking brace depth with string/escape awareness so
                // braces inside string values do not end the capture early.
                let mut consumed = 0usize;
                let mut done = false;
                for &byte in self.pending.as_bytes() {
                    consumed += 1;
                    if self.tool_in_string {
                        if self.tool_escaped {
                            self.tool_escaped = false;
                        } else if byte == b'\\' {
                            self.tool_escaped = true;
                        } else if byte == b'"' {
                            self.tool_in_string = false;
                        }
                    } else {
                        match byte {
                            b'"' => self.tool_in_string = true,
                            b'{' => self.tool_depth += 1,
                            b'}' => {
                                self.tool_depth = self.tool_depth.saturating_sub(1);
                                if self.tool_depth == 0 {
                                    done = true;
                                }
                            }
                            _ => {}
                        }
                    }
                    if done {
                        break;
                    }
                }
                tool_markup.push_str(&self.pending[..consumed]);
                self.pending = self.pending[consumed..].to_string();
                if done {
                    self.in_tool_call = false;
                    self.suppress_leading_whitespace = !self.visible_non_whitespace;
                    continue;
                }
                // Ran out of input mid-JSON: wait for the next chunk.
                break;
            }

            if self.in_fence {
                let ch = self.pending.remove(0);
                if let Some(ch) = self.emit_visible(ch) {
                    visible.push(ch);
                }
                continue;
            }

            // Earliest complete marker among think-open, stray think-close, and a
            // tag-wrapped tool-call open/close.
            let lower = self.pending.to_ascii_lowercase();
            // Learned tags are only eligible before visible prose. Never
            // reinterpret tags in an answer, code fence, or tool payload.
            let mut opens = delimiters.clone();
            if !self.visible_non_whitespace {
                for pair in &self.profile_reasoning_tags {
                    if !opens.iter().any(|(open, _)| open.eq_ignore_ascii_case(&pair.0))
                        && lower.trim_start().starts_with(&pair.0.to_ascii_lowercase()) {
                        opens.push(pair.clone());
                    }
                }
            }
            let reasoning_open = find_reasoning_open_marker(&lower, &opens);
            let reasoning_close = find_reasoning_close_marker(&lower, &delimiters);
            let tool = scan_tool_marker(&self.pending, final_chunk);
            let tool_idx = match tool {
                ToolScan::OpenJson { start, .. } | ToolScan::Close { start, .. } => Some(start),
                _ => None,
            };
            let chosen = [
                reasoning_open.as_ref().map(|m| m.start),
                tool_idx,
                reasoning_close.as_ref().map(|m| m.start),
            ]
            .into_iter()
            .flatten()
            .min();

            if let Some(pos) = chosen {
                let before = self.pending[..pos].to_string();
                visible.push_str(&self.emit_visible_text(&before));
                // Emitting `before` may have opened a code fence; tags inside a
                // fence are literal, so defer to the in_fence char path.
                if self.in_fence {
                    self.pending = self.pending[pos..].to_string();
                    continue;
                }
                if reasoning_open.as_ref().map(|m| m.start) == Some(pos) {
                    let marker = reasoning_open.expect("reasoning open marker present");
                    self.pending = self.pending[pos + marker.open.len()..].to_string();
                    self.in_think = true;
                    self.active_profile_pair = self.profile_reasoning_tags.iter().find(|pair|
                        pair.0.eq_ignore_ascii_case(&marker.open) && pair.1.eq_ignore_ascii_case(&marker.close)
                        && !delimiters.iter().any(|p| p.0.eq_ignore_ascii_case(&marker.open))
                    ).cloned();
                    self.active_reasoning_close_delimiter = marker.close.to_string();
                    continue;
                }
                if tool_idx == Some(pos) {
                    match tool {
                        ToolScan::OpenJson { start, brace_at } => {
                            tool_markup.push_str(&self.pending[start..brace_at]);
                            self.pending = self.pending[brace_at..].to_string();
                            self.in_tool_call = true;
                            self.tool_depth = 0;
                            self.tool_in_string = false;
                            self.tool_escaped = false;
                            continue;
                        }
                        ToolScan::Close { start, end } => {
                            tool_markup.push_str(&self.pending[start..end]);
                            self.pending = self.pending[end..].to_string();
                            self.suppress_leading_whitespace = !self.visible_non_whitespace;
                            continue;
                        }
                        _ => {}
                    }
                }
                // stray think-close
                let marker = reasoning_close.expect("reasoning close marker present");
                self.pending = self.pending[pos + marker.close.len()..].to_string();
                self.suppress_leading_whitespace = !self.visible_non_whitespace;
                continue;
            }

            // No complete marker: hold back any suffix that could still grow into a
            // think delimiter or a tool tag, then emit the safe prefix.
            let mut keep = 0usize;
            if !final_chunk {
                for (open, close) in &delimiters {
                    keep = keep.max(longest_suffix_prefix_len(&self.pending, open));
                    keep = keep.max(longest_suffix_prefix_len(&self.pending, close));
                }
                if !self.visible_non_whitespace {
                    for (open, _) in &self.profile_reasoning_tags {
                        if !self.pending.trim_start().is_empty() && self.pending.trim_start().len() <= open.len()
                            && open.to_ascii_lowercase().starts_with(&self.pending.trim_start().to_ascii_lowercase()) {
                            keep = keep.max(self.pending.len());
                        }
                    }
                }
                if let ToolScan::NeedMore { start } = tool {
                    keep = keep.max(self.pending.len() - start);
                }
            }
            let take_len = self.pending.len().saturating_sub(keep);
            let take = self.pending[..take_len].to_string();
            visible.push_str(&self.emit_visible_text(&take));
            self.pending = self.pending[take_len..].to_string();
            if final_chunk {
                let rest = self.pending.clone();
                visible.push_str(&self.emit_visible_text(&rest));
                self.pending.clear();
            }
            break;
        }
        self.captured_tool_markup.push_str(&tool_markup);
        AssistantOutputMarkupChunk {
            visible,
            reasoning,
            tool_markup,
        }
    }

    fn emit_visible_text(&mut self, text: &str) -> String {
        text.chars()
            .filter_map(|ch| self.emit_visible(ch))
            .collect()
    }

    fn emit_visible(&mut self, ch: char) -> Option<char> {
        if self.suppress_leading_whitespace && !self.visible_non_whitespace && ch.is_whitespace() {
            self.update_fence_state(ch);
            return None;
        }
        self.suppress_leading_whitespace = false;
        self.update_fence_state(ch);
        if !ch.is_whitespace() {
            self.visible_non_whitespace = true;
        }
        Some(ch)
    }

    fn update_fence_state(&mut self, ch: char) {
        self.line_prefix.push(ch);
        let trimmed = self.line_prefix.trim_start();
        if !self.fence_checked_this_line
            && (trimmed.starts_with("```") || trimmed.starts_with("~~~"))
        {
            let marker = if trimmed.starts_with("```") {
                "```"
            } else {
                "~~~"
            };
            if !self.in_fence {
                self.in_fence = true;
                self.fence_marker = Some(marker);
            } else if self.fence_marker == Some(marker) {
                self.in_fence = false;
                self.fence_marker = None;
            }
            self.fence_checked_this_line = true;
        }
        if ch == '\n' {
            self.line_prefix.clear();
            self.fence_checked_this_line = false;
        }
    }
}

/// Tokens that compose a tool-call tag name across model families
/// (`<tool_call>`, `<tool_code>`, `<function_call>`, `<tool_use>`, `<invoke>`, ...).
const TOOL_TAG_VOCAB: [&str; 8] = [
    "tool",
    "tools",
    "function",
    "functions",
    "invoke",
    "call",
    "code",
    "use",
];
/// At least one of these "nouns" must be present so `<code>` or `<call>` alone
/// (common in prose/markdown) do not get treated as a tool call.
const TOOL_TAG_NOUNS: [&str; 5] = ["tool", "tools", "function", "functions", "invoke"];

/// Is `name` (the text inside `<...>`, without brackets or a leading `/`) a
/// tool-call tag? Smart by construction: any tag whose underscore/hyphen tokens
/// all come from the tool-call vocabulary and include at least one noun — not a
/// hardcoded list — so new wrappers like `<function_call>` work without changes.
fn is_tool_call_tag_name(name: &str) -> bool {
    if name.is_empty()
        || name
            .chars()
            .any(|c| c.is_whitespace() || c == '<' || c == '/')
    {
        return false;
    }
    let tokens: Vec<String> = name
        .split(['_', '-'])
        .filter(|token| !token.is_empty())
        .map(|token| token.to_ascii_lowercase())
        .collect();
    !tokens.is_empty()
        && tokens
            .iter()
            .all(|token| TOOL_TAG_VOCAB.contains(&token.as_str()))
        && tokens
            .iter()
            .any(|token| TOOL_TAG_NOUNS.contains(&token.as_str()))
}

#[derive(Clone)]
struct ReasoningMarker {
    start: usize,
    open: String,
    close: String,
}

fn reasoning_delimiters(open: &str, close: &str) -> Vec<(String, String)> {
    let mut delimiters = vec![(open.to_string(), close.to_string())];
    delimiters.extend(STANDARD_REASONING_DELIMITERS.iter().map(|(open, close)| (open.to_string(), close.to_string())));
    delimiters.dedup();
    delimiters
}

fn find_reasoning_open_marker(
    lower_pending: &str,
    delimiters: &[(String, String)],
) -> Option<ReasoningMarker> {
    delimiters.iter().cloned()
        .filter_map(|(open, close)| {
            lower_pending
                .find(&open.to_ascii_lowercase())
                .map(|start| ReasoningMarker { start, open, close })
        })
        .min_by_key(|marker| marker.start)
}

fn find_reasoning_close_marker(
    lower_pending: &str,
    delimiters: &[(String, String)],
) -> Option<ReasoningMarker> {
    delimiters.iter().cloned()
        .filter_map(|(open, close)| {
            lower_pending
                .find(&close.to_ascii_lowercase())
                .map(|start| ReasoningMarker { start, open, close })
        })
        .min_by_key(|marker| marker.start)
}

enum ToolScan {
    /// A tool-call open tag whose JSON object begins at byte `brace_at`.
    OpenJson {
        start: usize,
        brace_at: usize,
    },
    /// A tool-call close tag spanning `start..end`.
    Close {
        start: usize,
        end: usize,
    },
    /// A tag/JSON-guard is still forming at `start`; hold back from there.
    NeedMore {
        start: usize,
    },
    None,
}

/// Find the earliest tag-wrapped tool call in `pending`. Open tags only count
/// when a JSON object follows (so a bare mention in prose is not captured); a
/// partially streamed tag returns `NeedMore` so it can be matched next chunk.
fn scan_tool_marker(pending: &str, final_chunk: bool) -> ToolScan {
    let bytes = pending.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = pending[search_from..].find('<') {
        let lt = search_from + rel;
        let is_close = pending[lt..].starts_with("</");
        let name_start = lt + if is_close { 2 } else { 1 };
        match pending[name_start..].find('>') {
            Some(gt_rel) => {
                let gt = name_start + gt_rel;
                if !is_tool_call_tag_name(&pending[name_start..gt]) {
                    search_from = lt + 1;
                    continue;
                }
                if is_close {
                    return ToolScan::Close {
                        start: lt,
                        end: gt + 1,
                    };
                }
                // Open tag: require a JSON object to follow.
                let mut k = gt + 1;
                while k < pending.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k >= pending.len() {
                    return if final_chunk {
                        ToolScan::None
                    } else {
                        ToolScan::NeedMore { start: lt }
                    };
                }
                if bytes[k] == b'{' {
                    return ToolScan::OpenJson {
                        start: lt,
                        brace_at: k,
                    };
                }
                search_from = lt + 1;
            }
            None => {
                // No '>' yet: a fragment with embedded whitespace can never be a
                // simple tag; otherwise it may still be forming.
                if pending[name_start..].chars().any(char::is_whitespace) || final_chunk {
                    search_from = lt + 1;
                } else {
                    return ToolScan::NeedMore { start: lt };
                }
            }
        }
    }
    ToolScan::None
}

fn longest_suffix_prefix_len(value: &str, prefix: &str) -> usize {
    let lower = value.to_ascii_lowercase();
    let target = prefix.to_ascii_lowercase();
    let max = lower.len().min(target.len().saturating_sub(1));
    for len in (1..=max).rev() {
        let start = lower.len() - len;
        // Streamed chunks can end inside a multibyte character (e.g. `…`, `’`,
        // emoji). Slicing on a non-char-boundary panics, so skip those offsets.
        // `to_ascii_lowercase` only rewrites ASCII bytes, so boundaries in
        // `lower` line up with the original `value`.
        if !lower.is_char_boundary(start) {
            continue;
        }
        if target.starts_with(&lower[start..]) {
            return len;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(chunks: &[&str]) -> AssistantOutputMarkupChunk {
        let mut parser = AssistantOutputMarkupParser::default();
        let mut visible = String::new();
        let mut reasoning = String::new();
        let mut tool_markup = String::new();
        for chunk in chunks {
            let parsed = parser.consume(chunk);
            visible.push_str(&parsed.visible.replace('\0', ""));
            reasoning.push_str(&parsed.reasoning);
            tool_markup.push_str(&parsed.tool_markup);
        }
        let final_chunk = parser.finish();
        visible.push_str(&final_chunk.visible.replace('\0', ""));
        reasoning.push_str(&final_chunk.reasoning);
        tool_markup.push_str(&final_chunk.tool_markup);
        AssistantOutputMarkupChunk {
            visible,
            reasoning,
            tool_markup,
        }
    }

    fn visible(chunk: &[&str]) -> String {
        run(chunk).visible
    }

    #[test]
    fn suppressed_leading_whitespace_after_hidden_block_is_dropped_not_sentinel() {
        let mut parser = AssistantOutputMarkupParser::default();
        let first = parser.consume("<think>hidden</think>\n");
        let second = parser.consume("\ntext");
        let final_chunk = parser.finish();

        let visible = format!("{}{}{}", first.visible, second.visible, final_chunk.visible);
        assert_eq!(visible, "text");
        assert!(!visible.contains('\0'));
    }

    #[test]
    fn empty_think_block_is_suppressed() {
        assert_eq!(
            run(&["<think></think>\nHello"]),
            AssistantOutputMarkupChunk {
                visible: "Hello".to_string(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn non_empty_think_block_routes_to_reasoning() {
        assert_eq!(
            run(&["<think>reasoning here</think>Hello"]),
            AssistantOutputMarkupChunk {
                visible: "Hello".to_string(),
                reasoning: "reasoning here".to_string(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn split_stream_tags_are_handled() {
        assert_eq!(
            run(&["<thi", "nk>reason", "ing</thi", "nk>Hello"]),
            AssistantOutputMarkupChunk {
                visible: "Hello".to_string(),
                reasoning: "reasoning".to_string(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn reasoning_and_thought_tags_route_to_reasoning() {
        assert_eq!(
            run(&["<reasoning>a</reasoning><thought>b</thought>c"]),
            AssistantOutputMarkupChunk {
                visible: "c".to_string(),
                reasoning: "ab".to_string(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn gemma_thought_channel_is_split_safe_and_preserves_the_answer() {
        for (text, expected_reasoning) in [
            ("<|channel>thought\n<channel|>Answer", ""),
            ("<|channel>thought\nhidden μ reasoning<channel|>Answer", "hidden μ reasoning"),
        ] {
            for split in text.char_indices().map(|(index, _)| index).chain(std::iter::once(text.len())) {
                let parsed = run(&[&text[..split], &text[split..]]);
                assert_eq!(parsed.visible, "Answer", "split {split}");
                assert_eq!(parsed.reasoning, expected_reasoning, "split {split}");
            }
        }
        assert_eq!(visible(&["```text\n<|channel>thought\n<channel|>\n```"]), "```text\n<|channel>thought\n<channel|>\n```");
    }

    #[test]
    fn reasoning_tag_split_across_chunks_is_handled() {
        assert_eq!(
            run(&["<reas", "oning>hidden</reas", "oning>Answer"]),
            AssistantOutputMarkupChunk {
                visible: "Answer".to_string(),
                reasoning: "hidden".to_string(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn multiple_think_blocks_keep_order() {
        assert_eq!(
            run(&["<think>a</think>Hello<think>b</think> world"]),
            AssistantOutputMarkupChunk {
                visible: "Hello world".to_string(),
                reasoning: "ab".to_string(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn unclosed_think_routes_remainder_to_reasoning() {
        assert_eq!(
            run(&["Hello<think>hidden reasoning"]),
            AssistantOutputMarkupChunk {
                visible: "Hello".to_string(),
                reasoning: "hidden reasoning".to_string(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn stray_close_think_without_open_is_stripped() {
        assert_eq!(
            run(&["</think>\nHello"]),
            AssistantOutputMarkupChunk {
                visible: "Hello".to_string(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn stray_close_think_split_across_chunks_is_stripped() {
        assert_eq!(
            run(&["</thi", "nk>\nHello"]),
            AssistantOutputMarkupChunk {
                visible: "Hello".to_string(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn code_block_preserves_literal_think_tags() {
        assert_eq!(
            run(&["```html\n<think></think>\n```\nDone"]),
            AssistantOutputMarkupChunk {
                visible: "```html\n<think></think>\n```\nDone".to_string(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn tag_wrapped_tool_call_is_suppressed_and_captured() {
        // The Gemma-style open tag with a Qwen-style mismatched close, exactly as
        // observed. Visible holds only the narration; the wrapper is captured.
        let parsed = run(&[
            "Let me check.\n<tool_code>\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"Cargo.toml\"}}\n</tool_call>",
        ]);
        assert_eq!(parsed.visible.trim(), "Let me check.");
        assert!(parsed.tool_markup.contains("read_file"));
        assert!(parsed.tool_markup.contains("Cargo.toml"));
        // The raw wrapper never reaches the visible channel.
        assert!(!parsed.visible.contains("tool_code"));
        assert!(!parsed.visible.contains('{'));
    }

    #[test]
    fn tool_call_split_across_chunks_is_suppressed_live() {
        // Streamed in fragments: the forming `<tool` tag and the partial JSON must
        // be held back so the raw wrapper never flashes into the visible stream.
        let parsed = run(&[
            "Working on it ",
            "<tool",
            "_call>{\"name\":\"read",
            "_file\",\"path\":\"a.txt\"}",
        ]);
        assert_eq!(parsed.visible, "Working on it ");
        assert!(parsed.tool_markup.contains("read_file"));
    }

    #[test]
    fn generic_function_call_tag_is_recognized() {
        // Not a hardcoded tag: <function_call> is recognized by the vocabulary.
        let parsed = run(&["<function_call>{\"name\":\"x\",\"args\":1}"]);
        assert!(parsed.visible.is_empty());
        assert!(parsed.tool_markup.contains("function_call"));
    }

    #[test]
    fn non_tool_angle_tags_stay_visible() {
        // <code>, <div>, and a bare tool tag without following JSON are ordinary
        // text and must not be suppressed.
        assert_eq!(
            visible(&["Use `<code>` and <div> here."]),
            "Use `<code>` and <div> here."
        );
        assert_eq!(
            visible(&["The <tool_call> tag is how you call tools."]),
            "The <tool_call> tag is how you call tools."
        );
    }

    #[test]
    fn tool_tag_inside_code_fence_is_literal() {
        let parsed = run(&["```json\n<tool_call>{\"name\":\"x\"}\n```\nDone"]);
        assert_eq!(
            parsed.visible,
            "```json\n<tool_call>{\"name\":\"x\"}\n```\nDone"
        );
        assert!(parsed.tool_markup.is_empty());
    }

    #[test]
    fn json_brace_in_string_does_not_end_capture_early() {
        let parsed = run(&["<tool_call>{\"name\":\"write_file\",\"content\":\"a } b { c\"}after"]);
        assert_eq!(parsed.visible, "after");
        assert!(parsed.tool_markup.ends_with('}'));
        assert!(parsed.tool_markup.contains("a } b { c"));
    }

    #[test]
    fn is_tool_call_tag_name_classifies_by_vocabulary() {
        assert!(is_tool_call_tag_name("tool_call"));
        assert!(is_tool_call_tag_name("tool_code"));
        assert!(is_tool_call_tag_name("function_call"));
        assert!(is_tool_call_tag_name("tool_use"));
        assert!(is_tool_call_tag_name("invoke"));
        assert!(is_tool_call_tag_name("function"));
        // Vocabulary words without a noun, or unrelated tags, do not match.
        assert!(!is_tool_call_tag_name("code"));
        assert!(!is_tool_call_tag_name("call"));
        assert!(!is_tool_call_tag_name("think"));
        assert!(!is_tool_call_tag_name("div"));
        assert!(!is_tool_call_tag_name(""));
    }

    #[test]
    fn prefilled_open_routes_prefix_to_reasoning() {
        let mut parser = AssistantOutputMarkupParser::with_reasoning_delimiters(
            "<think>".to_string(),
            "</think>".to_string(),
            true,
        );
        let first = parser.consume("reasoning before close</thi");
        let second = parser.consume("nk>\n\nVisible answer");
        let final_chunk = parser.finish();
        assert_eq!(first.reasoning, "reasoning before close");
        assert_eq!(second.visible.replace('\0', ""), "Visible answer");
        assert!(final_chunk.visible.replace('\0', "").is_empty());
    }

    #[test]
    fn structured_reasoning_cancels_assumed_prefix() {
        let mut parser = AssistantOutputMarkupParser::with_reasoning_delimiters(
            "<think>".to_string(),
            "</think>".to_string(),
            true,
        );
        parser.observe_structured_reasoning();
        let parsed = parser.consume("Visible answer");
        assert_eq!(parsed.visible, "Visible answer");
        assert!(parsed.reasoning.is_empty());
    }

    #[test]
    fn learned_delimiters_preserve_prefilled_template_and_all_qualified_pairs() {
        let mut parser = AssistantOutputMarkupParser::with_profile_reasoning_tags(
            "<template>".into(),
            "</template>".into(),
            true,
            &[
                ("<analysis>".into(), "</analysis>".into()),
                ("<reflection>".into(), "</reflection>".into()),
            ],
        );
        let prefix = parser.consume("template thought</template>");
        assert_eq!(prefix.reasoning, "template thought");
        assert_eq!(prefix.visible, "");
        let second = parser.consume("<analysis>first</analysis><reflection>second</reflection>done");
        assert_eq!(second.reasoning, "firstsecond");
        assert_eq!(second.visible, "done");
    }

    #[test]
    fn promoted_profile_reasoning_tag_routes_to_reasoning() {
        let mut parser = AssistantOutputMarkupParser::with_profile_reasoning_tags(
            "<think>".to_string(),
            "</think>".to_string(),
            false,
            &[("<analysis>".to_string(), "</analysis>".to_string())],
        );
        let mut parsed = parser.consume("<analysis>hidden</analysis>Visible");
        let final_chunk = parser.finish();
        parsed.visible.push_str(&final_chunk.visible);
        parsed.reasoning.push_str(&final_chunk.reasoning);

        assert_eq!(parsed.reasoning, "hidden");
        assert_eq!(parsed.visible, "Visible");
    }
}
