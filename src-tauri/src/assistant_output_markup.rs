#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AssistantOutputMarkupChunk {
    pub visible: String,
    pub reasoning: String,
}

#[derive(Debug)]
pub(crate) struct AssistantOutputMarkupParser {
    pending: String,
    in_think: bool,
    open_delimiter: String,
    close_delimiter: String,
    assumed_reasoning_prefix: bool,
    in_fence: bool,
    fence_marker: Option<&'static str>,
    line_prefix: String,
    fence_checked_this_line: bool,
    visible_non_whitespace: bool,
    suppress_leading_whitespace: bool,
}

impl Default for AssistantOutputMarkupParser {
    fn default() -> Self {
        Self::with_reasoning_delimiters("<think>".to_string(), "</think>".to_string(), false)
    }
}

impl AssistantOutputMarkupParser {
    pub(crate) fn with_reasoning_delimiters(
        open_delimiter: String,
        close_delimiter: String,
        starts_in_reasoning: bool,
    ) -> Self {
        Self {
            pending: String::new(),
            in_think: starts_in_reasoning,
            open_delimiter,
            close_delimiter,
            assumed_reasoning_prefix: starts_in_reasoning,
            in_fence: false,
            fence_marker: None,
            line_prefix: String::new(),
            fence_checked_this_line: false,
            visible_non_whitespace: false,
            suppress_leading_whitespace: false,
        }
    }

    pub(crate) fn observe_structured_reasoning(&mut self) {
        if self.assumed_reasoning_prefix && self.pending.is_empty() {
            self.in_think = false;
        }
        self.assumed_reasoning_prefix = false;
    }

    pub(crate) fn consume(&mut self, chunk: &str) -> AssistantOutputMarkupChunk {
        if chunk.is_empty() {
            return AssistantOutputMarkupChunk {
                visible: String::new(),
                reasoning: String::new(),
            };
        }
        self.pending.push_str(chunk);
        self.drain(false)
    }

    pub(crate) fn finish(&mut self) -> AssistantOutputMarkupChunk {
        self.drain(true)
    }

    fn drain(&mut self, final_chunk: bool) -> AssistantOutputMarkupChunk {
        let mut visible = String::new();
        let mut reasoning = String::new();
        let open_delimiter = self.open_delimiter.clone();
        let close_delimiter = self.close_delimiter.clone();
        let open_lower = open_delimiter.to_ascii_lowercase();
        let close_lower = close_delimiter.to_ascii_lowercase();
        while !self.pending.is_empty() {
            if self.in_think {
                let lower = self.pending.to_ascii_lowercase();
                if let Some(close_index) = lower.find(&close_lower) {
                    reasoning.push_str(&self.pending[..close_index]);
                    self.pending = self.pending[close_index + close_delimiter.len()..].to_string();
                    self.in_think = false;
                    self.assumed_reasoning_prefix = false;
                    self.suppress_leading_whitespace = !self.visible_non_whitespace;
                    continue;
                }
                let keep = if final_chunk {
                    0
                } else {
                    longest_suffix_prefix_len(&self.pending, &close_delimiter)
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

            if self.in_fence {
                let ch = self.pending.remove(0);
                if let Some(ch) = self.emit_visible(ch) {
                    visible.push(ch);
                }
                continue;
            }

            let lower = self.pending.to_ascii_lowercase();
            if let Some(open_index) = lower.find(&open_lower) {
                let before = self.pending[..open_index].to_string();
                visible.push_str(&self.emit_visible_text(&before));
                if self.in_fence {
                    self.pending = self.pending[open_index..].to_string();
                    continue;
                }
                self.pending = self.pending[open_index + open_delimiter.len()..].to_string();
                self.in_think = true;
                continue;
            }

            // Strip stray </think> that appears outside a think block (model emits it without
            // a matching open tag, e.g. some models start the visible response with </think>).
            if !self.in_fence {
                if let Some(close_index) = lower.find(&close_lower) {
                    let before = self.pending[..close_index].to_string();
                    visible.push_str(&self.emit_visible_text(&before));
                    self.pending = self.pending[close_index + close_delimiter.len()..].to_string();
                    self.suppress_leading_whitespace = !self.visible_non_whitespace;
                    continue;
                }
                // Hold back a partial </think> suffix so it can be matched on the next chunk.
                let close_keep = if final_chunk {
                    0
                } else {
                    longest_suffix_prefix_len(&self.pending, &close_delimiter)
                };
                if close_keep > 0 {
                    let take_len = self.pending.len().saturating_sub(close_keep);
                    let take = self.pending[..take_len].to_string();
                    visible.push_str(&self.emit_visible_text(&take));
                    self.pending = self.pending[take_len..].to_string();
                    break;
                }
            }

            let keep = if final_chunk {
                0
            } else {
                longest_suffix_prefix_len(&self.pending, &open_delimiter)
            };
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
        AssistantOutputMarkupChunk { visible, reasoning }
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
        for chunk in chunks {
            let parsed = parser.consume(chunk);
            visible.push_str(&parsed.visible.replace('\0', ""));
            reasoning.push_str(&parsed.reasoning);
        }
        let final_chunk = parser.finish();
        visible.push_str(&final_chunk.visible.replace('\0', ""));
        reasoning.push_str(&final_chunk.reasoning);
        AssistantOutputMarkupChunk { visible, reasoning }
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
                reasoning: String::new()
            }
        );
    }

    #[test]
    fn non_empty_think_block_routes_to_reasoning() {
        assert_eq!(
            run(&["<think>reasoning here</think>Hello"]),
            AssistantOutputMarkupChunk {
                visible: "Hello".to_string(),
                reasoning: "reasoning here".to_string()
            }
        );
    }

    #[test]
    fn split_stream_tags_are_handled() {
        assert_eq!(
            run(&["<thi", "nk>reason", "ing</thi", "nk>Hello"]),
            AssistantOutputMarkupChunk {
                visible: "Hello".to_string(),
                reasoning: "reasoning".to_string()
            }
        );
    }

    #[test]
    fn multiple_think_blocks_keep_order() {
        assert_eq!(
            run(&["<think>a</think>Hello<think>b</think> world"]),
            AssistantOutputMarkupChunk {
                visible: "Hello world".to_string(),
                reasoning: "ab".to_string()
            }
        );
    }

    #[test]
    fn unclosed_think_routes_remainder_to_reasoning() {
        assert_eq!(
            run(&["Hello<think>hidden reasoning"]),
            AssistantOutputMarkupChunk {
                visible: "Hello".to_string(),
                reasoning: "hidden reasoning".to_string()
            }
        );
    }

    #[test]
    fn stray_close_think_without_open_is_stripped() {
        assert_eq!(
            run(&["</think>\nHello"]),
            AssistantOutputMarkupChunk {
                visible: "Hello".to_string(),
                reasoning: String::new()
            }
        );
    }

    #[test]
    fn stray_close_think_split_across_chunks_is_stripped() {
        assert_eq!(
            run(&["</thi", "nk>\nHello"]),
            AssistantOutputMarkupChunk {
                visible: "Hello".to_string(),
                reasoning: String::new()
            }
        );
    }

    #[test]
    fn code_block_preserves_literal_think_tags() {
        assert_eq!(
            run(&["```html\n<think></think>\n```\nDone"]),
            AssistantOutputMarkupChunk {
                visible: "```html\n<think></think>\n```\nDone".to_string(),
                reasoning: String::new()
            }
        );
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
}
