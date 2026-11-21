use regex::Regex;
use serde::Serialize;

/// Choice values for boolean-thinking local models. Deliberately outside the
/// frontier `ReasoningEffort` vocabulary so an On/Off selection can never be
/// mistaken for an effort level (or vice versa) when a session switches models.
pub(crate) const LOCAL_REASONING_ON: &str = "on";
pub(crate) const LOCAL_REASONING_OFF: &str = "off";

/// The effort-value vocabulary llama.cpp-era local reasoning models use. These
/// are probe candidates only: a value is exposed exactly when the loaded
/// runtime/template accepts it, never because Code Dweller knows the word.
pub(crate) const REASONING_EFFORT_VOCAB: [&str; 6] =
    ["minimal", "low", "medium", "high", "xhigh", "max"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ReasoningTemplateCapabilities {
    pub suppression_kwarg: Option<String>,
    pub open_delimiter: Option<String>,
    pub close_delimiter: Option<String>,
    pub prefills_reasoning: bool,
    /// Native effort control found by static template inspection, if any.
    pub effort_control: Option<EffortControl>,
}

/// A native effort control found in a chat template: one kwarg, the literal
/// values the template provably constrains it to, and (where the template
/// proves one) its default.
///
/// Boolean thinking and native effort are INDEPENDENT capabilities — modern
/// templates implement both (`enable_thinking` plus `reasoning_effort`) — so
/// this is never collapsed into an either/or enum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EffortControl {
    pub kwarg: String,
    pub values: Vec<String>,
    /// Proven template default (e.g. `reasoning_effort | default('xhigh')`).
    /// `None` = unknown — never guessed from the value list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
}

/// The reasoning control one loaded local model exposes. Derived from
/// llama.cpp's `/props` caps and validated against the live runtime via
/// `/apply-template` probes; static template inspection only supplements the
/// runtime and may never contradict a positive runtime capability.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalReasoningCapability {
    /// Boolean thinking control (e.g. Qwen's `enable_thinking`), when the
    /// template implements one. Independent of `effort`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_toggle: Option<ThinkingToggleCapability>,
    /// Native effort control with its runtime-validated values, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<EffortControl>,
}

impl LocalReasoningCapability {
    /// True when neither capability is usable, i.e. no reasoning selector
    /// should be offered at all.
    pub(crate) fn is_empty(&self) -> bool {
        self.thinking_toggle.is_none()
            && self.effort.as_ref().map_or(true, |effort| effort.values.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ThinkingToggleCapability {
    pub kwarg: String,
}

pub(crate) fn analyze_reasoning_template(template: Option<&str>) -> ReasoningTemplateCapabilities {
    let Some(template) = template.filter(|template| !template.trim().is_empty()) else {
        return ReasoningTemplateCapabilities::default();
    };
    let reasoning_marker = template
        .find("reasoning_content")
        .or_else(|| template.find("reasoning"))
        .or_else(|| template.find("enable_thinking"));
    let Some(reasoning_marker) = reasoning_marker else {
        return ReasoningTemplateCapabilities::default();
    };
    let pair = extract_tag_pairs(template, reasoning_marker)
        .into_iter()
        .next();
    let (suppression_kwarg, prefills_reasoning) = match &pair {
        Some((_, open, close)) => (
            extract_false_guard_kwarg(template, open, close),
            prefills_open_reasoning(template, open, close),
        ),
        None => (None, false),
    };
    // Static effort detection runs independently of delimiter extraction:
    // real templates express effort through defaults and membership checks
    // that have nothing to do with <think> tags.
    let effort_control = extract_effort_control(template);

    ReasoningTemplateCapabilities {
        suppression_kwarg,
        open_delimiter: pair.as_ref().map(|(_, open, _)| open.clone()),
        close_delimiter: pair.as_ref().map(|(_, _, close)| close.clone()),
        prefills_reasoning,
        effort_control,
    }
}

/// Extract static effort candidates from a template.
///
/// Conservative: only parameters whose name names reasoning (`effort`,
/// `reason`, `think`) qualify, and aliases are resolved back to the
/// caller-supplied parameter they were assigned from. At least two proven
/// values, or one value plus a proven default, are required to call a
/// parameter a control at all — nothing here is ever padded into a level list.
pub(crate) fn extract_effort_control(template: &str) -> Option<EffortControl> {
    let set_default = Regex::new(
        r#"\{%-?\s*set\s+(\w+)\s*=\s*(\w+)\s*\|\s*default\(\s*['"]([^'"]*)['"]\s*\)\s*(?:\([^)]*\))?\s*-?%?\}"#,
    )
    .expect("set_default regex");
    let inline_default =
        Regex::new(r#"(\w+)\s*\|\s*default\(\s*['"]([^'"]*)['"]\s*\)"#).expect("inline_default regex");
    let membership =
        Regex::new(r"(\w+)\s+(?:not\s+)?in\s*[\(\[\{]\s*([^\)\]\}]*)[\)\]\}]")
            .expect("membership regex");
    let comparison = Regex::new(r"(\w+)\s*==\s*'([^']*)'").expect("comparison regex");
    // Coercion detection: `if A == 'v' %}{% set A = 'w' %}` normalizes 'v'
    // into 'w' (the real Qwen3.8 template maps legacy 'high' onto 'xhigh').
    // A coerced value is an alias of its target, never its own level.
    let coercion = Regex::new(
        r"\{%-?\s*if\s+(\w+)\s*==\s*'([^']*)'\s*-?%?\}\s*\{%-?\s*set\s+(\w+)\s*=\s*'([^']*)'",
    )
    .expect("coercion regex");
    let mut coerced: Vec<(String, String)> = Vec::new();
    for captures in coercion.captures_iter(template) {
        // The assigned variable must be the one just compared (regex crate has
        // no backreferences, so this is checked here).
        if captures[1] == captures[3] {
            coerced.push((captures[2].to_string(), captures[4].to_string()));
        }
    }

    // alias -> (source parameter, default literal)
    let mut aliases: Vec<(String, String, Option<String>)> = Vec::new();
    for captures in set_default.captures_iter(template) {
        aliases.push((
            captures[1].to_string(),
            captures[2].to_string(),
            Some(captures[3].to_string()),
        ));
    }
    let resolve_param = |name: &str| -> (String, Option<String>) {
        aliases
            .iter()
            .find(|(alias, _, _)| alias == name)
            .map(|(_, param, default)| (param.clone(), default.clone()))
            .unwrap_or_else(|| (name.to_string(), None))
    };

    // parameter -> (ordered unique values, proven default)
    let mut params: Vec<(String, Vec<String>, Option<String>)> = Vec::new();
    for captures in inline_default.captures_iter(template) {
        let (param, _) = resolve_param(&captures[1]);
        if !names_reasoning(&param) {
            continue;
        }
        match params.iter_mut().find(|(name, _, _)| *name == param) {
            Some((_, _, default)) => {
                if default.is_none() {
                    *default = Some(captures[2].to_string());
                }
            }
            None => params.push((param, Vec::new(), Some(captures[2].to_string()))),
        }
    }
    for captures in set_default.captures_iter(template) {
        let param = captures[2].to_string();
        if !names_reasoning(&param) {
            continue;
        }
        match params.iter_mut().find(|(name, _, _)| *name == param) {
            Some((_, _, default)) => {
                if default.is_none() {
                    *default = Some(captures[3].to_string());
                }
            }
            None => params.push((param, Vec::new(), Some(captures[3].to_string()))),
        }
    }
    for captures in membership.captures_iter(template) {
        let raw_name = captures[1].to_string();
        let raw_list = captures[2].to_string();
        let literals = quoted_literals(&raw_list);
        if literals.is_empty() {
            continue;
        }
        let (param, alias_default) = resolve_param(&raw_name);
        if !names_reasoning(&param) {
            continue;
        }
        match params.iter_mut().find(|(name, _, _)| *name == param) {
            Some((_, values, default)) => {
                for literal in &literals {
                    if !values.contains(literal) {
                        values.push(literal.clone());
                    }
                }
                if default.is_none() {
                    *default = alias_default;
                }
            }
            None => params.push((param, literals, alias_default)),
        }
    }
    for captures in comparison.captures_iter(template) {
        let (param, _) = resolve_param(&captures[1]);
        if !names_reasoning(&param) {
            continue;
        }
        let value = captures[2].to_string();
        // A coerced value resolves to its target level, not its own choice.
        if coerced
            .iter()
            .any(|(source, _)| source == &value)
        {
            continue;
        }
        match params.iter_mut().find(|(name, _, _)| *name == param) {
            Some((_, values, _)) => {
                let value = captures[2].to_string();
                if !values.contains(&value) {
                    values.push(value);
                }
            }
            None => params.push((param, vec![captures[2].to_string()], None)),
        }
    }

    // A control needs evidence of a level set: two or more values, or one
    // value anchored by a proven default.
    params.retain(|(_, values, default)| values.len() >= 2 || (values.len() == 1 && default.is_some()));
    params.sort_by_key(|(name, values, _)| {
        (
            if name == "reasoning_effort" { 0 } else { 1 },
            std::cmp::Reverse(values.len()),
        )
    });
    params.into_iter().next().map(|(kwarg, values, default_value)| EffortControl {
        kwarg,
        values,
        default_value,
    })
}

fn names_reasoning(name: &str) -> bool {
    ["effort", "reason", "think"].iter().any(|marker| name.contains(marker))
}

fn quoted_literals(text: &str) -> Vec<String> {
    let literal = Regex::new(r#"'([^']*)'|"([^"]*)""#).expect("literal regex is valid");
    literal
        .captures_iter(text)
        .filter_map(|captures| {
            captures
                .get(1)
                .or_else(|| captures.get(2))
                .map(|matched| matched.as_str().to_string())
        })
        .collect()
}

/// Result of probing the loaded runtime with `/apply-template`. Produced by
/// the sidecar after model load; `None` fields mean "could not be probed".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ApplyTemplateProbeOutcome {
    /// The `/apply-template` endpoint answered requests at all.
    pub available: bool,
    /// Whether the template rejects a bogus effort value, i.e. actually
    /// validates membership. `None` = not probed.
    pub validates_effort: Option<bool>,
    /// Effort candidate values the runtime rendered successfully.
    pub accepted_values: Vec<String>,
    /// Whether the boolean toggle kwarg probed successfully. `None` = not probed.
    pub toggle_accepted: Option<bool>,
}

/// Combine every authority into the capability one loaded model exposes:
///
/// 1. `chat_template_caps.supports_reasoning_effort` (runtime `/props`) is the
///    existence authority for effort — a positive value is never downgraded to
///    "unsupported" because the static parser failed to recognize the shape.
/// 2. `/apply-template` probes decide which concrete values the loaded
///    template accepts. Acceptance is only trusted when the template provably
///    validates (the bogus sentinel was rejected); otherwise acceptance would
///    silently pass for templates that ignore the kwarg entirely.
/// 3. Static inspection supplies the kwarg name, candidate values, and the
///    proven default, and remains the sole source when probes are unavailable
///    (older runtimes).
pub(crate) fn resolve_local_reasoning_capability(
    template: Option<&str>,
    chat_template_caps: Option<&serde_json::Value>,
    probe: Option<&ApplyTemplateProbeOutcome>,
) -> LocalReasoningCapability {
    let caps_support_effort = chat_template_caps
        .and_then(|caps| caps.get("supports_reasoning_effort"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let static_caps = analyze_reasoning_template(template);

    // Boolean thinking: the false-guard detection is the kwarg authority;
    // a failed live probe (template errors when we pass it) is the only thing
    // that may retract it.
    let thinking_toggle = static_caps
        .suppression_kwarg
        .filter(|_| probe.map_or(true, |probe| probe.toggle_accepted.unwrap_or(true)))
        .map(|kwarg| ThinkingToggleCapability { kwarg });

    // Native effort existence: runtime cap first, static analysis second.
    let static_effort = static_caps.effort_control.as_ref();
    if !caps_support_effort && static_effort.is_none() {
        return LocalReasoningCapability { thinking_toggle, effort: None };
    }
    let kwarg = static_effort
        .map(|effort| effort.kwarg.clone())
        .unwrap_or_else(|| "reasoning_effort".to_string());
    let default_value = static_effort.and_then(|effort| effort.default_value.clone());

    let static_values = static_effort
        .map(|effort| effort.values.clone())
        .unwrap_or_default();
    // Provider-generic candidates are used only for runtime probes. They are
    // never exposed unless a validating template probe accepts them.
    let probe_candidates = if static_values.is_empty() && caps_support_effort {
        REASONING_EFFORT_VOCAB.iter().map(|value| value.to_string()).collect::<Vec<_>>()
    } else { static_values.clone() };
    let values = match probe {
        Some(probe) if probe.available => match probe.validates_effort {
            Some(true) => ordered_intersection(&probe_candidates, &probe.accepted_values),
            _ => static_values.clone(),
        },
        _ => static_values.clone(),
    };
    // A proven default that the runtime rejects is contradictory evidence —
    // keep "unknown" rather than expose a rejected default.
    let default_value = default_value.filter(|default| values.contains(default));
    let effort = (!values.is_empty() || default_value.is_some()).then(|| EffortControl {
        kwarg,
        values,
        default_value,
    });
    LocalReasoningCapability { thinking_toggle, effort }
}

/// Intersect runtime-accepted values without imposing Code Dweller's preferred
/// scale. The loaded template's order and exact strings remain authoritative.
fn ordered_intersection(candidates: &[String], accepted: &[String]) -> Vec<String> {
    let mut values = Vec::new();
    for value in candidates {
        if accepted.contains(value) && !values.contains(value) {
            values.push(value.clone());
        }
    }
    values
}

fn extract_tag_pairs(template: &str, reasoning_marker: usize) -> Vec<(usize, String, String)> {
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
    let block_start = template[..marker]
        .rfind("{% ")
        .or_else(|| template[..marker].rfind("{%-"));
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
        let directive =
            input[start + 2..end - 2].trim_matches(|ch: char| ch == '-' || ch.is_whitespace());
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
                effort_control: None,
            }
        );
    }

    /// gpt-oss-style harmony template shape: a caller-supplied `reasoning_effort`
    /// kwarg compared against literal levels.
    const GPT_OSS_STYLE_TEMPLATE: &str = r#"
{%- if reasoning_effort is defined %}
  {%- if reasoning_effort == 'low' %}Reasoning: low
  {%- elif reasoning_effort == 'medium' %}Reasoning: medium
  {%- elif reasoning_effort == 'high' %}Reasoning: high
  {%- endif %}
{%- endif %}
{{ '<think>' + reasoning_content + '</think>' }}
"#;

    #[test]
    fn native_effort_template_exposes_its_real_values() {
        let caps = analyze_reasoning_template(Some(GPT_OSS_STYLE_TEMPLATE));
        assert_eq!(caps.suppression_kwarg, None);
        assert_eq!(
            caps.effort_control,
            Some(EffortControl {
                kwarg: "reasoning_effort".to_string(),
                values: vec!["low".to_string(), "medium".to_string(), "high".to_string()],
                default_value: None,
            })
        );
    }

    #[test]
    fn single_comparison_does_not_invent_an_effort_level_set() {
        // One literal comparison proves one branch, not a level scale — no list
        // may be fabricated from it.
        let template = "{% if reasoning_effort is defined %}"
            .to_string()
            + "{% if reasoning_effort == 'high' %}Reasoning: high{% endif %}{% endif %}"
            + "{{ reasoning_content }}";
        let caps = analyze_reasoning_template(Some(&template));
        assert_eq!(caps.effort_control, None);
    }

    /// Realistic Qwen3.8-style shape: a boolean thinking guard AND a resolved
    /// effort parameter with a default filter plus membership validation —
    /// not direct `==` comparisons.
    const QWEN38_STYLE_TEMPLATE: &str = r#"
{%- if message.reasoning_content is string %}
{{ '<think>\n' + message.reasoning_content + '\n</think>\n\n' + content }}
{%- endif %}
{%- set resolved_reasoning_effort = reasoning_effort | default('xhigh') %}
{%- if resolved_reasoning_effort not in ('xhigh', 'medium', 'low') %}
{{ raise('Invalid reasoning effort: ' + resolved_reasoning_effort) }}
{%- endif %}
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
    fn qwen38_style_template_exposes_toggle_and_effort_simultaneously() {
        // Boolean thinking AND native effort are independent capabilities of
        // one model; neither may erase the other.
        let caps = analyze_reasoning_template(Some(QWEN38_STYLE_TEMPLATE));
        assert_eq!(caps.suppression_kwarg.as_deref(), Some("enable_thinking"));
        assert_eq!(
            caps.effort_control,
            Some(EffortControl {
                kwarg: "reasoning_effort".to_string(),
                values: vec![
                    "xhigh".to_string(),
                    "medium".to_string(),
                    "low".to_string(),
                ],
                default_value: Some("xhigh".to_string()),
            })
        );
    }

    /// The EXACT `tokenizer.chat_template` extracted from a real
    /// Qwen3.8-27B GGUF (metadata byte-scan, unmodified). This is the
    /// acceptance fixture: default filter without spaces, alias-based
    /// membership validation, a 'high'-coerced-to-'xhigh' branch, a boolean
    /// thinking guard, and vision/tool machinery around all of it.
    const QWEN38_REAL_GGUF_TEMPLATE: &str =
        include_str!("reasoning_template_qwen38_fixture.jinja");

    #[test]
    fn real_qwen38_gguf_template_yields_off_low_medium_xhigh_with_xhigh_default() {
        let caps = analyze_reasoning_template(Some(QWEN38_REAL_GGUF_TEMPLATE));
        assert_eq!(caps.suppression_kwarg.as_deref(), Some("enable_thinking"));
        assert_eq!(caps.open_delimiter.as_deref(), Some("<think>"));
        // 'high' is coerced to 'xhigh' by the template itself, so it must not
        // surface as its own level; membership validation proves the rest.
        assert_eq!(
            caps.effort_control,
            Some(EffortControl {
                kwarg: "reasoning_effort".to_string(),
                values: vec![
                    "xhigh".to_string(),
                    "medium".to_string(),
                    "low".to_string(),
                ],
                default_value: Some("xhigh".to_string()),
            })
        );

        // End to end with a validating runtime probe: exactly Off / Low /
        // Medium / XHigh, default xhigh — never an invented medium fallback.
        let capability = resolve_local_reasoning_capability(
            Some(QWEN38_REAL_GGUF_TEMPLATE),
            None,
            Some(&probe(true, Some(true), &["low", "medium", "xhigh"], Some(true))),
        );
        assert_eq!(
            capability.thinking_toggle.as_ref().map(|toggle| toggle.kwarg.as_str()),
            Some("enable_thinking")
        );
        let effort = capability.effort.as_ref().unwrap();
        assert_eq!(effort.values, vec!["xhigh", "medium", "low"]);
        assert_eq!(effort.default_value.as_deref(), Some("xhigh"));
    }

    #[test]
    fn default_filter_alone_with_membership_proves_the_control() {
        // Membership validation through an alias with a default filter is a
        // real control even without any `==` comparison or `is defined` guard
        // on the source parameter.
        let template = "{%- set resolved = thinking_effort | default(\"high\") %}"
            .to_string()
            + "{%- if resolved not in [\"high\", \"low\"] %}{{ raise('bad') }}{% endif %}"
            + "<think>{{ reasoning_content }}</think>";
        let caps = analyze_reasoning_template(Some(&template));
        assert_eq!(
            caps.effort_control,
            Some(EffortControl {
                kwarg: "thinking_effort".to_string(),
                values: vec!["high".to_string(), "low".to_string()],
                default_value: Some("high".to_string()),
            })
        );
    }

    #[test]
    fn unrelated_parameters_are_never_promoted_to_effort_controls() {
        let template = "{% if date_format == 'iso' %}A{% endif %}"
            .to_string()
            + "{% if date_format == 'local' %}B{% endif %}"
            + "{% if date_format is defined %}{% endif %}"
            + "<think>{{ reasoning_content }}</think>";
        assert_eq!(analyze_reasoning_template(Some(&template)).effort_control, None);
    }

    #[test]
    fn boolean_guard_and_effort_control_coexist() {
        // A template can implement BOTH capabilities; neither erases the other.
        let template = GPT_OSS_STYLE_TEMPLATE.to_string()
            + "{% if add_generation_prompt %}\n"
            + "{% if enable_thinking is defined and enable_thinking is false %}\n"
            + "{{ '<think>\\n\\n</think>\\n\\n' }}\n"
            + "{% else %}\n"
            + "{{ '<think>' }}\n"
            + "{% endif %}\n"
            + "{% endif %}\n";
        let caps = analyze_reasoning_template(Some(&template));
        assert_eq!(caps.suppression_kwarg.as_deref(), Some("enable_thinking"));
        assert!(caps.effort_control.is_some());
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

    fn probe(
        available: bool,
        validates: Option<bool>,
        accepted: &[&str],
        toggle: Option<bool>,
    ) -> ApplyTemplateProbeOutcome {
        ApplyTemplateProbeOutcome {
            available,
            validates_effort: validates,
            accepted_values: accepted.iter().map(|value| value.to_string()).collect(),
            toggle_accepted: toggle,
        }
    }

    #[test]
    fn runtime_probe_validates_qwen38_capability_and_default() {
        let capability = resolve_local_reasoning_capability(
            Some(QWEN38_STYLE_TEMPLATE),
            None,
            Some(&probe(true, Some(true), &["low", "medium", "xhigh"], Some(true))),
        );
        assert_eq!(
            capability,
            LocalReasoningCapability {
                thinking_toggle: Some(ThinkingToggleCapability {
                    kwarg: "enable_thinking".to_string(),
                }),
                effort: Some(EffortControl {
                    kwarg: "reasoning_effort".to_string(),
                    // Preserve the template tuple order even after a runtime probe.
                    values: vec!["xhigh".into(), "medium".into(), "low".into()],
                    default_value: Some("xhigh".into()),
                }),
            }
        );
        assert!(!capability.is_empty());
    }

    #[test]
    fn positive_caps_support_is_not_discarded_when_static_parsing_is_blind() {
        // A template shape the static parser cannot recognize must still yield
        // an effort control when llama.cpp's own caps assert support.
        let blind_template = "{{ message.content }}{# reasoning handled internally #}";
        let capability = resolve_local_reasoning_capability(
            Some(blind_template),
            Some(&serde_json::json!({ "supports_reasoning_effort": true })),
            Some(&probe(true, Some(true), &["low", "xhigh"], None)),
        );
        assert_eq!(
            capability.effort,
            Some(EffortControl {
                kwarg: "reasoning_effort".to_string(),
                values: vec!["low".into(), "xhigh".into()],
                default_value: None,
            })
        );
    }

    #[test]
    fn rejected_values_are_never_exposed() {
        let capability = resolve_local_reasoning_capability(
            Some(QWEN38_STYLE_TEMPLATE),
            None,
            Some(&probe(true, Some(true), &["low", "xhigh"], Some(true))),
        );
        let values = &capability.effort.as_ref().unwrap().values;
        assert_eq!(values, &vec!["xhigh".to_string(), "low".to_string()]);
        assert!(!values.iter().any(|value| value == "medium"));
        assert!(!values.iter().any(|value| value == "high" || value == "max"));
        // The proven default survives because the runtime accepts it.
        assert_eq!(capability.effort.as_ref().unwrap().default_value, Some("xhigh".into()));
    }

    #[test]
    fn non_validating_templates_fall_back_to_statically_proven_values() {
        // If even the bogus sentinel renders fine, acceptance proves nothing;
        // only static evidence may be exposed.
        let capability = resolve_local_reasoning_capability(
            Some(GPT_OSS_STYLE_TEMPLATE),
            None,
            Some(&probe(
                true,
                Some(false),
                &["minimal", "low", "medium", "high", "xhigh", "max"],
                None,
            )),
        );
        assert_eq!(
            capability.effort.as_ref().unwrap().values,
            vec!["low".to_string(), "medium".to_string(), "high".to_string()]
        );
    }

    #[test]
    fn unavailable_probes_keep_static_evidence_only() {
        // Older runtimes without /apply-template: nothing invented beyond what
        // static inspection proved.
        let capability = resolve_local_reasoning_capability(
            Some(QWEN38_STYLE_TEMPLATE),
            None,
            Some(&probe(false, None, &[], None)),
        );
        assert_eq!(
            capability.effort.as_ref().unwrap().values,
            vec!["xhigh".to_string(), "medium".to_string(), "low".to_string()]
        );
        assert!(capability.thinking_toggle.is_some());

        // No probe record at all behaves identically.
        let capability = resolve_local_reasoning_capability(Some(QWEN38_STYLE_TEMPLATE), None, None);
        assert_eq!(
            capability.effort.as_ref().unwrap().default_value,
            Some("xhigh".into())
        );
    }

    #[test]
    fn failed_toggle_probe_retracts_the_boolean_control() {
        let capability = resolve_local_reasoning_capability(
            Some(QWEN38_STYLE_TEMPLATE),
            None,
            Some(&probe(true, Some(true), &["low"], Some(false))),
        );
        assert!(capability.thinking_toggle.is_none());
        assert!(capability.effort.is_some());
    }

    #[test]
    fn boolean_support_and_nonvalidating_probes_never_invent_a_level_set() {
        let caps = serde_json::json!({ "supports_reasoning_effort": true });
        for outcome in [
            None,
            Some(probe(false, None, &[], None)),
            Some(probe(true, Some(false), &["low", "medium", "high", "max"], None)),
        ] {
            let capability = resolve_local_reasoning_capability(
                Some("{{ content }}"), Some(&caps), outcome.as_ref(),
            );
            assert!(capability.effort.is_none());
        }
    }

    #[test]
    fn runtime_intersection_keeps_template_order_and_opaque_values() {
        let candidates = ["Vendor-Exact", "max", "low", "xhigh"]
            .map(str::to_string);
        let accepted = ["low", "Vendor-Exact", "max"].map(str::to_string);
        assert_eq!(ordered_intersection(&candidates, &accepted),
            vec!["Vendor-Exact", "max", "low"]);
    }

    #[test]
    fn neither_capability_yields_an_empty_selector() {
        let plain = "<|user|>{{ content }}";
        assert!(resolve_local_reasoning_capability(Some(plain), None, None).is_empty());
        assert!(resolve_local_reasoning_capability(None, None, None).is_empty());
    }
}
