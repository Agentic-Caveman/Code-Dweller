#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ReasoningTemplateCapabilities {
    pub suppression_kwarg: Option<String>,
    pub open_delimiter: Option<String>,
    pub close_delimiter: Option<String>,
    pub prefills_reasoning: bool,
}

pub(crate) fn analyze_reasoning_template(
    template: Option<&str>,
) -> ReasoningTemplateCapabilities {
    let Some(template) = template.filter(|template| !template.trim().is_empty()) else {
        return ReasoningTemplateCapabilities::default();
    };
    let reasoning_marker = template
        .find("reasoning_content")
        .or_else(|| template.find("reasoning"));
    let Some(reasoning_marker) = reasoning_marker else {
        return ReasoningTemplateCapabilities::default();
    };
    let Some((_, open_delimiter, close_delimiter)) =
        extract_tag_pairs(template, reasoning_marker).into_iter().next()
    else {
        return ReasoningTemplateCapabilities::default();
    };
    let suppression_kwarg =
        extract_false_guard_kwarg(template, &open_delimiter, &close_delimiter);
    let prefills_reasoning =
        prefills_open_reasoning(template, &open_delimiter, &close_delimiter);

    ReasoningTemplateCapabilities {
        suppression_kwarg,
        open_delimiter: Some(open_delimiter),
        close_delimiter: Some(close_delimiter),
        prefills_reasoning,
    }
}

fn extract_tag_pairs(
    template: &str,
    reasoning_marker: usize,
) -> Vec<(usize, String, String)> {
    let mut pairs = Vec::new();
    let mut search_from = 0;
    while let Some(relative_start) = template[search_from..].find('<') {
        let start = search_from + relative_start;
        let Some(relative_end) = template[start..].find('>') else {
            break;
        };
        let end = start + relative_end;
        let token = &template[start..=end];
        search_from = end + 1;
        if token.starts_with("</")
            || token.starts_with("<|")
            || token.starts_with("<!")
            || token.starts_with("<?")
        {
            continue;
        }
        let name = &token[1..token.len() - 1];
        if name.is_empty()
            || !name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        {
            continue;
        }
        let close = format!("</{name}>");
        if !template.contains(&close) {
            continue;
        }
        let distance = start.abs_diff(reasoning_marker);
        if !pairs
            .iter()
            .any(|(_, existing, _): &(usize, String, String)| existing == token)
        {
            pairs.push((distance, token.to_string(), close));
        }
    }
    pairs.sort_by_key(|(distance, _, _)| *distance);
    pairs
}

fn extract_false_guard_kwarg(template: &str, open: &str, close: &str) -> Option<String> {
    let mut line_start = 0;
    for line in template.split_inclusive('\n') {
        let guard = line.trim();
        let Some(expression_start) = guard.find("if ") else {
            line_start += line.len();
            continue;
        };
        let expression = &guard[expression_start + "if ".len()..];
        let Some(name) = expression.split_whitespace().next() else {
            line_start += line.len();
            continue;
        };
        if !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            || !expression.contains(&format!("{name} is defined"))
            || !expression.contains(&format!("{name} is false"))
        {
            line_start += line.len();
            continue;
        }
        let after_guard = &template[line_start + line.len()..];
        let branch_end = [after_guard.find("{% else"), after_guard.find("{%- else")]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(after_guard.len());
        let false_branch = &after_guard[..branch_end];
        if false_branch.contains(open) && false_branch.contains(close) {
            return Some(name.to_string());
        }
        line_start += line.len();
    }
    None
}

fn prefills_open_reasoning(template: &str, open: &str, close: &str) -> bool {
    let Some(marker) = template.rfind("add_generation_prompt") else {
        return false;
    };
    let block_start = template[..marker].rfind("{% ").or_else(|| template[..marker].rfind("{%-"));
    let Some(block_start) = block_start else {
        return false;
    };
    let Some(block) = matching_if_block(&template[block_start..]) else {
        return false;
    };
    match (block.rfind(open), block.rfind(close)) {
        (Some(open_index), Some(close_index)) => open_index > close_index,
        (Some(_), None) => true,
        _ => false,
    }
}

fn matching_if_block(input: &str) -> Option<&str> {
    let mut cursor = 0;
    let mut depth = 0usize;
    while let Some(relative_start) = input[cursor..].find("{%") {
        let start = cursor + relative_start;
        let relative_end = input[start..].find("%}")?;
        let end = start + relative_end + 2;
        let directive = input[start + 2..end - 2].trim_matches(|ch: char| {
            ch == '-' || ch.is_whitespace()
        });
        if directive.starts_with("if ") {
            depth += 1;
        } else if directive.starts_with("endif") {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(&input[..end]);
            }
        }
        cursor = end;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEX_TEMPLATE: &str = r#"
{% if message.reasoning_content is string %}
{{ '<think>\n' + message.reasoning_content + '\n</think>\n\n' + content }}
{% endif %}
{% if add_generation_prompt %}
{{ '<|im_start|>assistant\n' }}
{% if enable_thinking is defined and enable_thinking is false %}
{{ '<think>\n\n</think>\n\n' }}
{% else %}
{{ '<think>' }}
{% endif %}
{% endif %}
"#;

    #[test]
    fn detects_suppression_kwarg_delimiters_and_prefill() {
        assert_eq!(
            analyze_reasoning_template(Some(NEX_TEMPLATE)),
            ReasoningTemplateCapabilities {
                suppression_kwarg: Some("enable_thinking".to_string()),
                open_delimiter: Some("<think>".to_string()),
                close_delimiter: Some("</think>".to_string()),
                prefills_reasoning: true,
            }
        );
    }

    #[test]
    fn delimiters_without_false_guard_do_not_enable_suppression() {
        let template = "{% if add_generation_prompt %}{{ '<think>' }}{% endif %}\n\
                        {{ reasoning_content }}{{ '</think>' }}";
        let caps = analyze_reasoning_template(Some(template));
        assert_eq!(caps.suppression_kwarg, None);
        assert_eq!(caps.open_delimiter.as_deref(), Some("<think>"));
        assert_eq!(caps.close_delimiter.as_deref(), Some("</think>"));
        assert!(caps.prefills_reasoning);
    }

    #[test]
    fn missing_template_has_no_reasoning_capabilities() {
        assert_eq!(
            analyze_reasoning_template(None),
            ReasoningTemplateCapabilities::default()
        );
    }
}
