use serde::de::DeserializeOwned;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StructuredOutputChannel {
    Visible,
    Reasoning,
}

impl fmt::Display for StructuredOutputChannel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Visible => "visible output",
            Self::Reasoning => "reasoning output",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StructuredOutputError {
    NoSchemaValidCandidate,
    Ambiguous { channel: StructuredOutputChannel, count: usize },
}

impl fmt::Display for StructuredOutputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSchemaValidCandidate => formatter.write_str("no schema-valid JSON object found"),
            Self::Ambiguous { channel, count } => {
                write!(formatter, "{channel} contains {count} schema-valid JSON objects")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectedStructuredOutput<T> {
    pub(crate) value: T,
    pub(crate) raw: String,
    pub(crate) channel: StructuredOutputChannel,
}

pub(crate) fn select_structured_output<T: DeserializeOwned>(
    visible: &str,
    reasoning: &str,
) -> Result<SelectedStructuredOutput<T>, StructuredOutputError> {
    select_structured_output_matching(visible, reasoning, |_| true)
}

pub(crate) fn select_structured_output_matching<T: DeserializeOwned>(
    visible: &str,
    reasoning: &str,
    is_schema_valid: impl Fn(&T) -> bool,
) -> Result<SelectedStructuredOutput<T>, StructuredOutputError> {
    if let Some(selected) = select_from_channel(visible, StructuredOutputChannel::Visible, &is_schema_valid)? {
        return Ok(selected);
    }

    select_from_channel(reasoning, StructuredOutputChannel::Reasoning, &is_schema_valid)?
        .ok_or(StructuredOutputError::NoSchemaValidCandidate)
}

fn select_from_channel<T: DeserializeOwned>(
    input: &str,
    channel: StructuredOutputChannel,
    is_schema_valid: &impl Fn(&T) -> bool,
) -> Result<Option<SelectedStructuredOutput<T>>, StructuredOutputError> {
    let candidates: Vec<(T, String)> = balanced_json_objects(input)
        .into_iter()
        .filter_map(|raw| {
            serde_json::from_str::<T>(&raw)
                .ok()
                .filter(|value| is_schema_valid(value))
                .map(|value| (value, raw))
        })
        .collect();

    match candidates.len() {
        0 => Ok(None),
        1 => {
            let (value, raw) = candidates.into_iter().next().expect("one candidate exists");
            Ok(Some(SelectedStructuredOutput { value, raw, channel }))
        }
        count => Err(StructuredOutputError::Ambiguous { channel, count }),
    }
}

fn balanced_json_objects(input: &str) -> Vec<String> {
    let bytes = input.as_bytes();
    let mut candidates = Vec::new();
    let mut start = None;
    let mut depth = 0_usize;
    let mut in_string = false;
    let mut escaped = false;

    for (index, byte) in bytes.iter().copied().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }

        match byte {
            b'"' if start.is_some() => in_string = true,
            b'{' if start.is_none() => {
                start = Some(index);
                depth = 1;
            }
            b'{' => depth += 1,
            b'}' if start.is_some() => {
                depth -= 1;
                if depth == 0 {
                    let begin = start.take().expect("start is set while depth is nonzero");
                    candidates.push(input[begin..=index].to_string());
                }
            }
            _ => {}
        }
    }

    candidates
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Fixture {
        kind: String,
        value: u32,
    }

    #[test]
    fn visible_valid_json_wins_over_reasoning() {
        let selected = select_structured_output::<Fixture>(
            r#"prefix {"kind":"answer","value":1} suffix"#,
            r#"{"kind":"answer","value":2}"#,
        )
        .unwrap();

        assert_eq!(selected.value.value, 1);
        assert_eq!(selected.channel, StructuredOutputChannel::Visible);
    }

    #[test]
    fn reasoning_is_used_when_visible_has_no_valid_candidate() {
        let selected = select_structured_output::<Fixture>(
            "",
            r#"analysis before {"kind":"answer","value":2} after"#,
        )
        .unwrap();

        assert_eq!(selected.value.value, 2);
        assert_eq!(selected.channel, StructuredOutputChannel::Reasoning);
    }

    #[test]
    fn multiple_schema_valid_reasoning_objects_are_ambiguous() {
        let error = select_structured_output::<Fixture>(
            "",
            r#"{"kind":"answer","value":1} {"kind":"answer","value":2}"#,
        )
        .unwrap_err();

        assert_eq!(
            error,
            StructuredOutputError::Ambiguous {
                channel: StructuredOutputChannel::Reasoning,
                count: 2,
            }
        );
    }

    #[test]
    fn unrelated_reasoning_json_is_not_selected() {
        let error = select_structured_output::<Fixture>("", r#"notes {"phases":[]}"#)
            .unwrap_err();

        assert_eq!(error, StructuredOutputError::NoSchemaValidCandidate);
    }
}
