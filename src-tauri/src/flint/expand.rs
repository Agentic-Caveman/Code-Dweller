use super::{
    error::{FlintError, FlintErrorCode},
    io::{resolve_path, EffectKind, FlintIo},
};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Copy)]
struct MarkedChar {
    ch: char,
    split: bool,
    glob: bool,
}

pub fn expand_word(
    raw: &str,
    cwd: &Path,
    env: &mut BTreeMap<String, String>,
    io: &FlintIo,
    mut command_substitute: impl FnMut(&str) -> Result<String, FlintError>,
) -> Result<Vec<String>, FlintError> {
    let chars = raw.chars().collect::<Vec<_>>();
    let mut out = Vec::<MarkedChar>::new();
    let mut index = 0usize;
    let mut quote: Option<char> = None;
    while index < chars.len() {
        let ch = chars[index];
        if quote == Some('\'') {
            if ch == '\'' {
                quote = None;
            } else {
                push_text(&mut out, &ch.to_string(), false, false);
            }
            index += 1;
            continue;
        }
        if ch == '\'' {
            quote = Some('\'');
            index += 1;
            continue;
        }
        if ch == '"' {
            quote = if quote == Some('"') { None } else { Some('"') };
            index += 1;
            continue;
        }
        let quoted = quote == Some('"');
        if ch == '\\' {
            if let Some(next) = chars.get(index + 1).copied() {
                push_text(&mut out, &next.to_string(), false, false);
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if ch == '$' {
            if chars.get(index + 1) == Some(&'(') {
                if chars.get(index + 2) == Some(&'(') {
                    let (body, end) = take_balanced(&chars, index + 3, '(', ')', true)?;
                    let value = eval_arithmetic(&body, env)?;
                    push_text(&mut out, &value.to_string(), !quoted, !quoted);
                    index = end;
                } else {
                    let (body, end) = take_balanced(&chars, index + 2, '(', ')', false)?;
                    let value = command_substitute(&body)?
                        .trim_end_matches(['\r', '\n'])
                        .to_string();
                    push_text(&mut out, &value, !quoted, !quoted);
                    index = end;
                }
                continue;
            }
            if chars.get(index + 1) == Some(&'{') {
                let end = chars[index + 2..]
                    .iter()
                    .position(|ch| *ch == '}')
                    .map(|position| position + index + 2)
                    .ok_or_else(|| FlintError::parse("unterminated parameter expansion", index))?;
                let expression = chars[index + 2..end].iter().collect::<String>();
                let value = expand_parameter(&expression, env)?;
                push_text(&mut out, &value, !quoted, !quoted);
                index = end + 1;
                continue;
            }
            let mut end = index + 1;
            while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') {
                end += 1;
            }
            if end > index + 1 {
                let name = chars[index + 1..end].iter().collect::<String>();
                let value = env.get(&name).cloned().unwrap_or_default();
                push_text(&mut out, &value, !quoted, !quoted);
                index = end;
                continue;
            }
        }
        push_text(&mut out, &ch.to_string(), false, !quoted);
        index += 1;
    }
    if quote.is_some() {
        return Err(FlintError::parse("unterminated quote", raw.len()));
    }

    let mut fields = split_fields(&out);
    if fields.is_empty() && raw.contains(['\'', '"']) {
        fields.push((String::new(), false));
    }
    let mut expanded = Vec::new();
    for (field, glob_allowed) in fields {
        let field = expand_tilde(&field, env);
        if glob_allowed && has_glob_meta(&field) {
            let absolute_pattern = Path::new(&field).is_absolute();
            let absolute = resolve_path(cwd, &field);
            let base = glob_base(&absolute);
            io.authorize_tree(EffectKind::Read, &base);
            let matches = io.glob(cwd, &field)?;
            if matches.is_empty() {
                expanded.push(field);
            } else {
                expanded.extend(matches.into_iter().map(|path| {
                    if absolute_pattern {
                        path.to_string_lossy().to_string()
                    } else {
                        let normalized_cwd = std::path::PathBuf::from(
                            crate::path_safety::normalize(&cwd.to_string_lossy()),
                        );
                        path.strip_prefix(&normalized_cwd)
                            .unwrap_or(&path)
                            .to_string_lossy()
                            .to_string()
                    }
                }));
            }
        } else {
            expanded.push(field);
        }
    }
    Ok(expanded)
}

fn push_text(out: &mut Vec<MarkedChar>, text: &str, split: bool, glob: bool) {
    out.extend(text.chars().map(|ch| MarkedChar { ch, split, glob }));
}

fn split_fields(chars: &[MarkedChar]) -> Vec<(String, bool)> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut glob = false;
    for marked in chars {
        if marked.split && marked.ch.is_whitespace() {
            if !current.is_empty() {
                fields.push((std::mem::take(&mut current), glob));
                glob = false;
            }
        } else {
            current.push(marked.ch);
            glob |= marked.glob && matches!(marked.ch, '*' | '?' | '[');
        }
    }
    if !current.is_empty() {
        fields.push((current, glob));
    }
    fields
}

fn expand_parameter(expression: &str, env: &mut BTreeMap<String, String>) -> Result<String, FlintError> {
    if let Some(name) = expression.strip_prefix('#') {
        return Ok(env.get(name).map(|value| value.chars().count()).unwrap_or(0).to_string());
    }
    for operator in [":-", ":=", ":+"] {
        if let Some((name, value)) = expression.split_once(operator) {
            let current = env.get(name).cloned().unwrap_or_default();
            return match operator {
                ":-" => Ok(if current.is_empty() { value.to_string() } else { current }),
                ":=" => {
                    if current.is_empty() {
                        env.insert(name.to_string(), value.to_string());
                        Ok(value.to_string())
                    } else {
                        Ok(current)
                    }
                }
                ":+" => Ok(if current.is_empty() { String::new() } else { value.to_string() }),
                _ => unreachable!(),
            };
        }
    }
    if expression.contains(['%', '#', '/']) {
        return Err(FlintError::unsupported("advanced parameter pattern expansion", 0));
    }
    Ok(env.get(expression).cloned().unwrap_or_default())
}

fn take_balanced(
    chars: &[char],
    start: usize,
    open: char,
    close: char,
    arithmetic: bool,
) -> Result<(String, usize), FlintError> {
    let mut depth = 1usize;
    let mut quote = None;
    let mut index = start;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            }
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
        } else if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                let mut end = index + 1;
                if arithmetic {
                    if chars.get(end) != Some(&')') {
                        return Err(FlintError::parse("arithmetic expansion requires ))", end));
                    }
                    end += 1;
                }
                return Ok((chars[start..index].iter().collect(), end));
            }
        }
        index += 1;
    }
    Err(FlintError::parse("unterminated substitution", start))
}

fn eval_arithmetic(expression: &str, env: &BTreeMap<String, String>) -> Result<i64, FlintError> {
    let expression = expression.trim();
    if let Ok(value) = expression.parse::<i64>() {
        return Ok(value);
    }
    if let Some(value) = env.get(expression).and_then(|value| value.parse::<i64>().ok()) {
        return Ok(value);
    }
    for operator in ['+', '-', '*', '/', '%'] {
        if let Some((left, right)) = expression.split_once(operator) {
            let left = eval_arithmetic(left, env)?;
            let right = eval_arithmetic(right, env)?;
            return match operator {
                '+' => Ok(left + right),
                '-' => Ok(left - right),
                '*' => Ok(left * right),
                '/' if right != 0 => Ok(left / right),
                '%' if right != 0 => Ok(left % right),
                _ => Err(FlintError::runtime(FlintErrorCode::ExpansionFailed, "division by zero")),
            };
        }
    }
    Err(FlintError::runtime(
        FlintErrorCode::ExpansionFailed,
        format!("unsupported arithmetic expression: {expression}"),
    ))
}

fn expand_tilde(value: &str, env: &BTreeMap<String, String>) -> String {
    if value == "~" || value.starts_with("~/") || value.starts_with("~\\") {
        if let Some(home) = env.get("HOME").or_else(|| env.get("USERPROFILE")) {
            return format!("{}{}", home, &value[1..]);
        }
    }
    value.to_string()
}

fn has_glob_meta(value: &str) -> bool {
    value.contains('*') || value.contains('?') || value.contains('[')
}

fn glob_base(path: &Path) -> std::path::PathBuf {
    let mut base = std::path::PathBuf::new();
    for component in path.components() {
        let value = component.as_os_str().to_string_lossy();
        if has_glob_meta(&value) {
            break;
        }
        base.push(component.as_os_str());
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_and_variable_splitting_match_agent_subset() {
        let io = FlintIo::new();
        let mut env = BTreeMap::from([("X".to_string(), "a b".to_string())]);
        assert_eq!(
            expand_word("$X", Path::new("."), &mut env, &io, |_| unreachable!()).unwrap(),
            vec!["a", "b"]
        );
        assert_eq!(
            expand_word("\"$X\"", Path::new("."), &mut env, &io, |_| unreachable!()).unwrap(),
            vec!["a b"]
        );
        assert_eq!(
            expand_word("'${X}'", Path::new("."), &mut env, &io, |_| unreachable!()).unwrap(),
            vec!["${X}"]
        );
    }

    #[test]
    fn parameter_defaults_and_arithmetic_work() {
        let io = FlintIo::new();
        let mut env = BTreeMap::new();
        assert_eq!(
            expand_word("${X:=7}", Path::new("."), &mut env, &io, |_| unreachable!()).unwrap(),
            vec!["7"]
        );
        assert_eq!(
            expand_word("$((X+5))", Path::new("."), &mut env, &io, |_| unreachable!()).unwrap(),
            vec!["12"]
        );
    }
}
