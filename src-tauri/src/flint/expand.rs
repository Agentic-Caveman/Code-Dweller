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
    backslash_separator: bool,
    empty: bool,
    pattern_active: bool,
}

/// The shell status as a word expansion sees it.
///
/// `$?` is not a constant during one command. A command substitution runs a
/// whole script, and bash updates `$?` as each one completes, left to right,
/// across every word of the command:
///
/// ```text
///   false; printf '%s|%s' "$(true)" "$?"   ->  |0    substitution ran first
///   false; printf '%s|%s' "$?" "$(true)"   ->  1|    $? read first
/// ```
///
/// A single snapshot taken before the command cannot produce both. One of these
/// is held per COMMAND — not per word — so the ordering carries across words.
pub struct ExpansionStatus {
    /// What `$?` expands to at this point in the expansion.
    pub current: i32,
    /// The status of the last command substitution that ran, if any. An
    /// assignment with no command of its own takes this as its own status:
    /// `x=$(false)` exits 1, `x=plain` exits 0.
    pub last_substitution: Option<i32>,
}

/// The end of a syntactic dollar substitution, exclusive. Shared by the
/// lexer and the expander so spaces, operators and nested braces in a
/// parameter word cannot be mistaken for top-level shell tokens.
pub(super) fn dollar_expansion_end(chars: &[char], start: usize) -> Result<usize, FlintError> {
    fn scan(chars: &[char], start: usize, depth: usize) -> Result<usize, FlintError> {
        if depth >= 128 {
            return Err(FlintError::runtime(FlintErrorCode::ExpansionFailed, "shell expansion nesting limit exceeded"));
        }
        let open = chars.get(start + 1).copied().ok_or_else(|| FlintError::parse("incomplete expansion", start))?;
        let close = if open == '{' { '}' } else { ')' };
        let mut nesting = 1usize;
        let mut quote = None;
        let mut i = start + 2;
        while i < chars.len() {
            let ch = chars[i];
            if quote == Some('\'') {
                if ch == '\'' { quote = None; }
                i += 1;
                continue;
            }
            if ch == '\\' {
                i = (i + 2).min(chars.len());
                continue;
            }
            if ch == '$' && quote.is_none() && chars.get(i + 1) == Some(&'\'') {
                // The recursive lexer/selected-word expander rejects this
                // construct if reached. Skip its quoted body for balancing,
                // without rejecting an unused parameter alternative.
                i += 2;
                let mut closed = false;
                while i < chars.len() {
                    if chars[i] == '\\' {
                        i = (i + 2).min(chars.len());
                    } else if chars[i] == '\'' {
                        i += 1;
                        closed = true;
                        break;
                    } else {
                        i += 1;
                    }
                }
                if !closed { return Err(FlintError::parse("unterminated ANSI-C quote", start)); }
                continue;
            }
            if ch == '$' && matches!(chars.get(i + 1), Some('{' | '(')) {
                i = scan(chars, i, depth + 1)?;
                continue;
            }
            if quote == Some('"') {
                if ch == '"' { quote = None; }
                i += 1;
                continue;
            }
            if matches!(ch, '\'' | '"') {
                quote = Some(ch);
            } else if ch == open && open == '(' {
                nesting += 1;
            } else if ch == close {
                nesting -= 1;
                if nesting == 0 { return Ok(i + 1); }
            }
            i += 1;
        }
        Err(FlintError::parse("unterminated substitution", start))
    }
    scan(chars, start, 0)
}

pub(super) fn assignment_name(raw: &str) -> Option<&str> {
    let (name, _) = raw.split_once('=')?;
    let mut bytes = name.bytes();
    (bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_') &&
        bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')).then_some(name)
}

type Substitute<'a> = dyn FnMut(&str, &BTreeMap<String, String>, i32) -> Result<(String, i32), FlintError> + 'a;

#[cfg(test)]
pub fn expand_word(
    raw: &str, cwd: &Path, env: &mut BTreeMap<String, String>, io: &FlintIo,
    status: &mut ExpansionStatus, mut command_substitute: impl FnMut(&str) -> Result<(String, i32), FlintError>,
) -> Result<Vec<String>, FlintError> {
    expand_word_in_context(raw, false, cwd, env, io, status, |body, _, _| command_substitute(body))
}

/// Only syntactic assignment words use the assignment context. Expanded
/// values are never re-parsed as syntax. Redirection targets remain words.
pub(super) fn expand_word_in_context(
    raw: &str, assignment: bool, cwd: &Path, env: &mut BTreeMap<String, String>, io: &FlintIo,
    status: &mut ExpansionStatus,
    mut command_substitute: impl FnMut(&str, &BTreeMap<String, String>, i32) -> Result<(String, i32), FlintError>,
) -> Result<Vec<String>, FlintError> {
    let mut expanded = Vec::new();
    let alternatives = if assignment { vec![raw.to_string()] } else { brace_words(raw)? };
    for alternative in alternatives {
        io.assert_within_deadline_public()?;
        let bare = alternative.trim();
        if matches!(bare, "$@" | "\"$@\"" | "${@}" | "\"${@}\"") { continue; }
        let (prefix, word) = if assignment {
            let (name, rhs) = alternative.split_once('=').expect("syntactic assignment");
            (Some(name), rhs)
        } else { (None, alternative.as_str()) };
        let marked = expand_marked(word, env, io, status, &mut command_substitute, false, assignment, 0)?;
        if let Some(name) = prefix {
            let value: String = marked.iter().filter(|m| !m.empty).map(|m| m.ch).collect();
            expanded.push(format!("{name}={value}"));
            continue;
        }
        let ifs = env.get("IFS").map(String::as_str).unwrap_or(" \t\n");
        for (field, glob_mask, separator_mask) in split_fields(&marked, ifs) {
            let escaped_windows_separator = cfg!(windows) && field.chars().zip(&separator_mask)
                .any(|(c, separator)| c == '\\' && !separator);
            if has_active_glob(&field, &glob_mask) && !escaped_windows_separator {
                let absolute = resolve_path(cwd, &field);
                let base = glob_base(&absolute);
                io.authorize_tree(EffectKind::Read, &base);
                let matches = io.glob_with_mask(cwd, &field, &glob_mask)?;
                if matches.is_empty() { expanded.push(field); } else { expanded.extend(matches); }
            } else { expanded.push(field); }
        }
    }
    Ok(expanded)
}

/// Expand into marked characters without losing quote provenance. A selected
/// parameter word is evaluated through this same function, never through a
/// second shell or by reinterpreting a variable's resolved contents.
fn expand_marked(
    raw: &str, env: &mut BTreeMap<String, String>, io: &FlintIo, status: &mut ExpansionStatus,
    command_substitute: &mut Substitute<'_>, outer_quoted: bool, split_literals: bool, depth: usize,
) -> Result<Vec<MarkedChar>, FlintError> {
    if depth >= 128 {
        return Err(FlintError::runtime(FlintErrorCode::ExpansionFailed, "shell expansion nesting limit exceeded"));
    }
    let chars = raw.chars().collect::<Vec<_>>();
    let windows_drive_word = chars.len() >= 3 && chars[0].is_ascii_alphabetic() && chars[1] == ':' && chars[2] == '\\';
    let mut out = Vec::<MarkedChar>::new();
    let mut index = 0;
    let mut quote = None;
    let mut quote_start = 0;
    while index < chars.len() {
        let ch = chars[index];
        if quote == Some('\'') {
            if ch == '\'' {
                if out.len() == quote_start { out.push(MarkedChar::empty()); }
                quote = None;
            } else { push_text(&mut out, &ch.to_string(), false, false); }
            index += 1;
            continue;
        }
        if ch == '\'' && !outer_quoted && quote.is_none() {
            quote_start = out.len();
            quote = Some('\'');
            index += 1;
            continue;
        }
        if ch == '"' {
            if quote == Some('"') {
                if out.len() == quote_start { out.push(MarkedChar::empty()); }
                quote = None;
            } else {
                quote_start = out.len();
                quote = Some('"');
            }
            index += 1;
            continue;
        }
        let quoted = outer_quoted || quote == Some('"');
        if ch == '\\' {
            if !quoted && windows_drive_word {
                push_text(&mut out, "\\", false, false);
                index += 1;
                continue;
            }
            match chars.get(index + 1).copied() {
                Some(next) if quoted && !matches!(next, '$' | '`' | '"' | '\\' | '\n') && !(depth > 0 && next == '}') => {
                    push_text(&mut out, "\\", false, false);
                    push_text(&mut out, &next.to_string(), false, false);
                    index += 2;
                }
                Some('\n') => index += 2,
                Some(next) => {
                    push_text_with_separator(&mut out, &next.to_string(), false, false, next != '\\');
                    index += 2;
                }
                None => index += 1,
            }
            continue;
        }
        let tilde_boundary = matches!(chars.get(index + 1), None | Some('/' | '\\'));
        if ch == '~' && index == 0 && !quoted && tilde_boundary {
            let home = env.get("HOME").or_else(|| env.get("USERPROFILE")).map(String::as_str).unwrap_or("~");
            if home.is_empty() { out.push(MarkedChar::empty()); }
            push_text(&mut out, home, false, false);
            index += 1;
            continue;
        }
        if ch == '$' {
            if !quoted && chars.get(index + 1) == Some(&'\'') {
                return Err(super::compatibility::refusal_for_construct("ANSI-C quoted strings", index));
            }
            if matches!(chars.get(index + 1), Some('(' | '{')) {
                let end = dollar_expansion_end(&chars, index)?;
                if chars[index + 1] == '{' {
                    let expression = chars[index + 2..end - 1].iter().collect::<String>();
                    let values = expand_parameter_marked(&expression, env, io, status, command_substitute, quoted, depth + 1)?;
                    out.extend(values);
                } else if chars.get(index + 2) == Some(&'(') {
                    if chars.get(end - 2) != Some(&')') { return Err(FlintError::parse("arithmetic expansion requires ))", index)); }
                    let body = chars[index + 3..end - 2].iter().collect::<String>();
                    let value = eval_arithmetic_source(&body, env, io, status, command_substitute, depth + 1)?;
                    push_expansion(&mut out, &value.to_string(), quoted);
                } else {
                    let body = chars[index + 2..end - 1].iter().collect::<String>();
                    let (output, substitution_status) = command_substitute(&body, env, status.current)?;
                    status.current = substitution_status;
                    status.last_substitution = Some(substitution_status);
                    let value = output.trim_end_matches(['\r', '\n']);
                    push_expansion(&mut out, value, quoted);
                }
                index = end;
                continue;
            }
            if let Some(next) = chars.get(index + 1).copied() {
                if let Some(value) = special_parameter(next, status.current)? {
                    push_expansion(&mut out, &value, quoted);
                    index += 2;
                    continue;
                }
            }
            let mut end = index + 1;
            while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') { end += 1; }
            if end > index + 1 {
                let name = chars[index + 1..end].iter().collect::<String>();
                let value = env.get(&name).map(String::as_str).unwrap_or_default();
                push_expansion(&mut out, value, quoted);
                index = end;
                continue;
            }
        }
        push_text(&mut out, &ch.to_string(), split_literals && !quoted, !quoted);
        index += 1;
    }
    if quote.is_some() { return Err(FlintError::parse("unterminated quote", raw.len())); }
    Ok(out)
}

fn push_expansion(out: &mut Vec<MarkedChar>, text: &str, quoted: bool) {
    if text.is_empty() && quoted { out.push(MarkedChar::empty()); }
    push_text(out, text, !quoted, !quoted);
}

impl MarkedChar {
    fn empty() -> Self {
        Self { ch: '\0', split: false, glob: false, backslash_separator: false, empty: true, pattern_active: false }
    }
}

fn push_text(out: &mut Vec<MarkedChar>, text: &str, split: bool, glob: bool) {
    push_text_with_separator(out, text, split, glob, true);
}

fn push_text_with_separator(out: &mut Vec<MarkedChar>, text: &str, split: bool, glob: bool, backslash_is_separator: bool) {
    out.extend(text.chars().map(|ch| MarkedChar {
        ch, split, glob: glob && matches!(ch, '*' | '?' | '[' | ']' | '-' | '!' | '^'),
        backslash_separator: ch == '\\' && backslash_is_separator, empty: false, pattern_active: glob,
    }));
}

/// IFS whitespace is only space, tab and newline. A non-whitespace IFS
/// delimiter (plus adjacent IFS whitespace) can delimit an empty field.
/// Quoted null fragments mark a real field at their position.
fn split_fields(chars: &[MarkedChar], ifs: &str) -> Vec<(String, Vec<bool>, Vec<bool>)> {
    let delimiter = |m: &MarkedChar| !m.empty && m.split && ifs.contains(m.ch);
    let whitespace = |m: &MarkedChar| delimiter(m) && matches!(m.ch, ' ' | '\t' | '\n');
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut glob = Vec::new();
    let mut separators = Vec::new();
    let mut present = false;
    let mut i = 0;
    while i < chars.len() {
        let m = &chars[i];
        if delimiter(m) {
            let mut nonwhite = !whitespace(m);
            i += 1;
            if !nonwhite {
                while i < chars.len() && whitespace(&chars[i]) { i += 1; }
                if i < chars.len() && delimiter(&chars[i]) {
                    nonwhite = true;
                    i += 1;
                }
            }
            if nonwhite {
                while i < chars.len() && whitespace(&chars[i]) { i += 1; }
            }
            if present || nonwhite {
                fields.push((std::mem::take(&mut current), std::mem::take(&mut glob), std::mem::take(&mut separators)));
            }
            present = false;
            continue;
        }
        present = true;
        if !m.empty {
            current.push(m.ch);
            glob.push(m.glob);
            separators.push(m.backslash_separator);
        }
        i += 1;
    }
    if present { fields.push((current, glob, separators)); }
    fields
}

fn expand_parameter_marked(
    expression: &str, env: &mut BTreeMap<String, String>, io: &FlintIo, status: &mut ExpansionStatus,
    substitute: &mut Substitute<'_>, quoted: bool, depth: usize,
) -> Result<Vec<MarkedChar>, FlintError> {
    let mut out = Vec::new();
    let mut chars = expression.chars();
    if let (Some(only), None) = (chars.next(), chars.next()) {
        if let Some(value) = special_parameter(only, status.current)? {
            push_expansion(&mut out, &value, quoted);
            return Ok(out);
        }
    }
    if let Some(name) = expression.strip_prefix('#') {
        validate_variable_name(name)?;
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"].iter().find_map(|key| env.get(*key).filter(|v| !v.is_empty()));
        let byte_locale = locale.is_some_and(|v| matches!(v.as_str(), "C" | "POSIX"));
        let count = env.get(name).map(|v| if byte_locale { v.len() } else { v.chars().count() }).unwrap_or(0);
        push_expansion(&mut out, &count.to_string(), quoted);
        return Ok(out);
    }
    let name_end = expression.bytes().take_while(|b| b.is_ascii_alphanumeric() || *b == b'_').count();
    let (name, tail) = expression.split_at(name_end);
    validate_variable_name(name)?;
    if tail.is_empty() {
        push_expansion(&mut out, env.get(name).map(String::as_str).unwrap_or_default(), quoted);
        return Ok(out);
    }
    let (colon, operator_word) = if let Some(rest) = tail.strip_prefix(':') { (true, rest) } else { (false, tail) };
    if let Some(op) = operator_word.chars().next().filter(|c| matches!(c, '-' | '=' | '+' | '?')) {
        let current = env.get(name).cloned();
        let missing = current.is_none() || (colon && current.as_deref() == Some(""));
        let selected = if op == '+' { !missing } else { missing };
        if selected {
            if op == '?' {
                let word = &operator_word[1..];
                let message = if word.is_empty() {
                    if colon { "parameter null or not set".to_string() } else { "parameter not set".to_string() }
                } else {
                    let values = expand_marked(word, env, io, status, substitute, false, false, depth)?;
                    let ifs = env.get("IFS").map(String::as_str).unwrap_or(" \t\n");
                    split_fields(&values, ifs).into_iter().map(|(field, _, _)| field).collect::<Vec<_>>().join(" ")
                };
                let diagnostic = format!("{name}: {message}");
                let stderr = format!("flint: {diagnostic}\n").into_bytes();
                io.charge_observed_output(0, stderr.len())?;
                // Shell status is observable alongside the typed terminal
                // error. Only this designated shell-language failure can be
                // caught at a real subshell/pipeline boundary.
                return Err(FlintError::required_parameter(diagnostic, stderr));
            }
            let word = &operator_word[1..];
            let mut values = expand_marked(word, env, io, status, substitute, quoted, true, depth)?;
            if op == '=' {
                let value: String = values.iter().filter(|m| !m.empty).map(|m| m.ch).collect();
                io.authorize_env(name);
                io.mutate_env(name)?;
                env.insert(name.to_string(), value.clone());
                // := stores a scalar; the expansion of that scalar follows
                // the enclosing quote context, as in ordinary $NAME.
                values.clear();
                push_expansion(&mut values, &value, quoted);
            }
            if values.is_empty() && quoted { values.push(MarkedChar::empty()); }
            return Ok(values);
        }
        let value = if op == '+' { "" } else { current.as_deref().unwrap_or_default() };
        push_expansion(&mut out, value, quoted);
        return Ok(out);
    }
    if tail.starts_with(['%', '#', '/']) {
        return expand_pattern_parameter(name, tail, env, io, status, substitute, quoted, depth);
    }
    Err(FlintError::runtime(FlintErrorCode::ExpansionFailed, "invalid variable name"))
}

/// Split the pattern and replacement at a source slash, not one produced by
/// expanding a variable or by a nested substitution.
fn pattern_replacement_split(raw: &str) -> Result<(&str, &str), FlintError> {
    let chars = raw.chars().collect::<Vec<_>>();
    let offsets = raw.char_indices().map(|(i, _)| i).collect::<Vec<_>>();
    let mut quote = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if quote == Some('\'') {
            if c == '\'' { quote = None; }
            i += 1; continue;
        }
        if c == '\\' { i = (i + 2).min(chars.len()); continue; }
        if c == '$' && matches!(chars.get(i+1), Some('{' | '(')) {
            i = dollar_expansion_end(&chars, i)?; continue;
        }
        if quote == Some('"') {
            if c == '"' { quote = None; }
            i += 1; continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '/' => return Ok((&raw[..offsets[i]], &raw[offsets[i]+1..])),
            _ => {}
        }
        i += 1;
    }
    Ok((raw, ""))
}

fn parameter_pattern_values(marked: &[MarkedChar]) -> (String, Vec<bool>) {
    let mut pattern = String::new();
    let mut mask = Vec::new();
    let mut iter = marked.iter().filter(|m| !m.empty).peekable();
    while let Some(m) = iter.next() {
        if m.ch == '\\' && m.pattern_active {
            if let Some(next) = iter.next() {
                pattern.push(next.ch); mask.push(false); continue;
            }
        }
        pattern.push(m.ch); mask.push(m.pattern_active);
    }
    (pattern, mask)
}

fn append_parameter_replacement(result: &mut String, replacement: &[MarkedChar], matched: &str) {
    let mut iter = replacement.iter().filter(|m| !m.empty).peekable();
    while let Some(m) = iter.next() {
        if m.ch == '\\' && m.pattern_active && iter.peek().is_some_and(|n| matches!(n.ch, '&' | '\\')) {
            result.push(iter.next().unwrap().ch);
        } else if m.ch == '&' && m.pattern_active {
            result.push_str(matched);
        } else {
            result.push(m.ch);
        }
    }
}

fn expand_pattern_parameter(
    name: &str, tail: &str, env: &mut BTreeMap<String, String>, io: &FlintIo,
    status: &mut ExpansionStatus, substitute: &mut Substitute<'_>, quoted: bool, depth: usize,
) -> Result<Vec<MarkedChar>, FlintError> {
    let mut out = Vec::new();
    let op = tail.as_bytes()[0];
    let rest = &tail[1..];
    let longest = op != b'/' && rest.as_bytes().first() == Some(&op);
    let (all, anchor, pattern_raw, replacement_raw) = if op == b'/' {
        let (all, raw) = if let Some(raw) = rest.strip_prefix('/') { (true, raw) } else { (false, rest) };
        let (anchor, raw) = if !all && raw.starts_with(['#','%']) { (raw.as_bytes()[0], &raw[1..]) } else { (0, raw) };
        let (pattern, replacement) = pattern_replacement_split(raw)?;
        (all, anchor, pattern, replacement)
    } else { (false, op, if longest { &rest[1..] } else { rest }, "") };
    // The outer quotes protect the result, not the pattern. Explicit quotes
    // inside the operator word protect wildcard syntax and replacement '&'.
    let marked = expand_marked(pattern_raw, env, io, status, substitute, false, false, depth)?;
    let (pattern, mask) = parameter_pattern_values(&marked);
    let replacement = if op == b'/' {
        expand_marked(replacement_raw, env, io, status, substitute, false, false, depth)?
    } else { Vec::new() };
    let Some(value) = env.get(name) else {
        push_expansion(&mut out, "", quoted);
        return Ok(out);
    };
    let value = value.clone();
    let offsets = value.char_indices().map(|(i,_)| i).chain(std::iter::once(value.len())).collect::<Vec<_>>();
    let n = offsets.len() - 1;
    let bounds = super::io::string_glob_match_bounds(&pattern, &mask, &value, io)?;
    let result = match op {
        b'#' => {
            let end = bounds[0].map(|(lo, hi)| if longest { hi } else { lo }).unwrap_or(0);
            value[offsets[end]..].to_string()
        }
        b'%' => {
            let mut starts = (0..=n).filter(|&i| bounds[i].is_some_and(|(_,hi)| hi == n));
            let start = if longest { starts.next() } else { starts.next_back() }.unwrap_or(n);
            value[..offsets[start]].to_string()
        }
        _ => {
            let mut rendered = String::new();
            if anchor == b'#' || anchor == b'%' {
                let matched = if anchor == b'#' {
                    bounds[0].map(|(_,hi)| (0,hi))
                } else {
                    (0..=n).find(|&i| bounds[i].is_some_and(|(_,hi)| hi == n)).map(|i|(i,n))
                };
                if let Some((start,end)) = matched {
                    rendered.push_str(&value[..offsets[start]]);
                    append_parameter_replacement(&mut rendered, &replacement, &value[offsets[start]..offsets[end]]);
                    rendered.push_str(&value[offsets[end]..]);
                } else { rendered = value; }
            } else if pattern.is_empty() {
                rendered = value;
            } else {
                let mut pos = 0usize;
                let mut matched_any = false;
                while pos <= n {
                    io.assert_within_deadline_public()?;
                    let found = (pos..=n).find_map(|i| {
                        bounds[i].and_then(|(_,hi)| (hi > i || (n == 0 && !matched_any)).then_some((i,hi)))
                    });
                    let Some((start,end)) = found else {
                        rendered.push_str(&value[offsets[pos]..]); break;
                    };
                    rendered.push_str(&value[offsets[pos]..offsets[start]]);
                    append_parameter_replacement(&mut rendered, &replacement, &value[offsets[start]..offsets[end]]);
                    matched_any = true;
                    pos = end;
                    if !all || end == n {
                        rendered.push_str(&value[offsets[end]..]); break;
                    }
                }
            }
            rendered
        }
    };
    push_expansion(&mut out, &result, quoted);
    Ok(out)
}

/// Brace expansion is performed on source text, before parameters, never on
/// values obtained from the environment or command substitution. Quoted and
/// escaped delimiters are literal; malformed/non-expanding braces remain
/// literal. Bound expansion work before allocating a Cartesian product.
const MAX_BRACE_WORDS: usize = 32768;
const MAX_BRACE_BYTES: usize = 64 * 1024 * 1024;

fn brace_sequence(body: &str) -> Result<Option<Vec<String>>, FlintError> {
    let parts = body.split("..").collect::<Vec<_>>();
    if !(2..=3).contains(&parts.len()) { return Ok(None); }
    let stride = if parts.len() == 3 {
        match parts[2].parse::<i64>() { Ok(n) => n.unsigned_abs().max(1), Err(_) => return Ok(None) }
    } else { 1 };
    let numeric = parts[0].parse::<i64>().ok().zip(parts[1].parse::<i64>().ok());
    let alpha = |s: &str| {
        let mut c = s.chars();
        let ch = c.next()?;
        (ch.is_ascii_alphabetic() && c.next().is_none()).then_some(ch as i64)
    };
    let (start, end, letters) = if let Some((a,b)) = numeric { (a,b,false) }
        else if let Some((a,b)) = alpha(parts[0]).zip(alpha(parts[1])) { (a,b,true) }
        else { return Ok(None); };
    let padded = |s: &str| s.trim_start_matches('-').starts_with('0') && s.trim_start_matches('-').len() > 1;
    let width = if !letters && (padded(parts[0]) || padded(parts[1])) { parts[0].len().max(parts[1].len()) } else { 0 };
    let count = start.abs_diff(end) / stride;
    if count >= MAX_BRACE_WORDS as u64 {
        return Err(FlintError::runtime(FlintErrorCode::ExpansionFailed, "brace expansion exceeds bounded word budget"));
    }
    let direction: i128 = if end >= start { 1 } else { -1 };
    let mut values = Vec::with_capacity(count as usize + 1);
    for i in 0..=count {
        let n = (start as i128 + direction * stride as i128 * i as i128) as i64;
        let value = if letters {
            // A backslash generated by a letter range is data, not an
            // escape that may consume the next character in the source.
            let c = char::from_u32(n as u32).unwrap_or_default();
            if c == '\\' { "\\\\".to_string() } else { c.to_string() }
        } else { format!("{n:0width$}") };
        values.push(value);
    }
    Ok(Some(values))
}
fn first_brace_group(raw: &str) -> Result<Option<(usize, usize, Vec<String>)>, FlintError> {
    let chars = raw.chars().collect::<Vec<_>>();
    let mut stack: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut groups = Vec::new();
    let mut quote = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if quote == Some('\'') {
            if c == '\'' { quote = None; }
            i += 1; continue;
        }
        if c == '\\' { i = (i + 2).min(chars.len()); continue; }
        if c == '$' && matches!(chars.get(i+1), Some('{' | '(')) {
            i = dollar_expansion_end(&chars, i)?; continue;
        }
        if quote == Some('"') {
            if c == '"' { quote = None; }
            i += 1; continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '{' => stack.push((i, Vec::new())),
            ',' => if let Some((_, commas)) = stack.last_mut() { commas.push(i); },
            '}' => if let Some((start, commas)) = stack.pop() {
                let body = chars[start+1..i].iter().collect::<String>();
                let alternatives = if !commas.is_empty() {
                    let mut start = start+1;
                    let mut alternatives = Vec::new();
                    for end in commas.into_iter().chain(std::iter::once(i)) {
                        alternatives.push(chars[start..end].iter().collect());
                        start = end+1;
                    }
                    Some(alternatives)
                } else { brace_sequence(&body)? };
                if let Some(alternatives) = alternatives {
                    groups.push((start,i+1,alternatives));
                }
            },
            _ => {}
        }
        i += 1;
    }
    Ok(groups.into_iter().min_by_key(|(start,_,_)| *start))
}
/// A conservative source-only query. Raw argv supplied by a native caller
/// is already expanded and must not be classified as new shell syntax.
pub(super) fn source_has_brace_expansion(raw: &str) -> bool {
    if !raw.contains('{') || !raw.contains('}') || !(raw.contains(',') || raw.contains("..")) { return false; }
    match first_brace_group(raw) {
        Ok(group) => group.is_some(),
        Err(_) => true,
    }
}

fn brace_words(raw: &str) -> Result<Vec<String>, FlintError> {
    let mut pending = vec![raw.to_string()];
    let mut finished = Vec::new();
    let mut bytes = raw.len();
    while let Some(word) = pending.pop() {
        if let Some((start,end,alternatives)) = first_brace_group(&word)? {
            let chars = word.chars().collect::<Vec<_>>();
            let prefix = chars[..start].iter().collect::<String>();
            let suffix = chars[end..].iter().collect::<String>();
            if pending.len().saturating_add(finished.len()).saturating_add(alternatives.len()) > MAX_BRACE_WORDS {
                return Err(FlintError::runtime(FlintErrorCode::ExpansionFailed, "brace expansion exceeds bounded word budget"));
            }
            bytes = bytes.saturating_sub(word.len());
            for value in alternatives.into_iter().rev() {
                bytes = bytes.saturating_add(prefix.len()).saturating_add(value.len()).saturating_add(suffix.len());
                if bytes > MAX_BRACE_BYTES {
                    return Err(FlintError::runtime(FlintErrorCode::ExpansionFailed, "brace expansion exceeds bounded byte budget"));
                }
                pending.push(format!("{prefix}{value}{suffix}"));
            }
        } else {
            finished.push(word);
        }
    }
    Ok(finished)
}

fn has_active_glob(value: &str, mask: &[bool]) -> bool {
    value
        .chars()
        .enumerate()
        .any(|(index, character)| {
            mask.get(index).copied().unwrap_or(false)
                && matches!(character, '*' | '?' | '[')
        })
}

fn validate_variable_name(name: &str) -> Result<(), FlintError> {
    let mut bytes = name.bytes();
    let valid_start = bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_');
    if valid_start && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
        Ok(())
    } else {
        Err(FlintError::runtime(
            FlintErrorCode::ExpansionFailed,
            "invalid variable name",
        ))
    }
}

/// Expand source-written nested substitutions before checked arithmetic.
/// Resolved text is never scanned again for shell syntax or commands.
fn eval_arithmetic_source(
    expression: &str, env: &BTreeMap<String, String>, io: &FlintIo,
    status: &mut ExpansionStatus, substitute: &mut Substitute<'_>, depth: usize,
) -> Result<i64, FlintError> {
    if depth >= 128 {
        return Err(FlintError::runtime(FlintErrorCode::ExpansionFailed, "shell expansion nesting limit exceeded"));
    }
    if !expression.contains("$(") {
        return eval_arithmetic(expression, env);
    }
    let chars: Vec<char> = expression.chars().collect();
    let mut expanded = String::with_capacity(expression.len());
    let mut i = 0;
    while i < chars.len() {
        if matches!(chars[i], '\'' | '"' | '\\') {
            // Quotes and escapes are outside the existing arithmetic grammar;
            // never reinterpret a quoted/escaped substitution as executable.
            return Err(FlintError::runtime(FlintErrorCode::ExpansionFailed, "invalid arithmetic expression"));
        }
        if chars[i] == '$' && chars.get(i + 1) == Some(&'(') {
            io.assert_within_deadline_public()?;
            let end = dollar_expansion_end(&chars, i)?;
            if chars.get(i + 2) == Some(&'(') {
                if chars.get(end - 2) != Some(&')') {
                    return Err(FlintError::parse("arithmetic expansion requires ))", i));
                }
                let body: String = chars[i + 3..end - 2].iter().collect();
                let value = eval_arithmetic_source(&body, env, io, status, substitute, depth + 1)?;
                expanded.push_str(&value.to_string());
            } else {
                let body: String = chars[i + 2..end - 1].iter().collect();
                let (output, code) = substitute(&body, env, status.current)?;
                status.current = code;
                status.last_substitution = Some(code);
                expanded.push_str(output.trim_end_matches(['\r', '\n']));
            }
            i = end;
        } else {
            expanded.push(chars[i]);
            i += 1;
        }
    }
    eval_arithmetic(&expanded, env)
}

fn eval_arithmetic(expression: &str, env: &BTreeMap<String, String>) -> Result<i64, FlintError> {
    Arithmetic::new(expression, env)
        .eval()
        .map_err(|message| FlintError::runtime(FlintErrorCode::ExpansionFailed, message))
}

struct Arithmetic<'a> {
    input: &'a [u8],
    pos: usize,
    env: &'a BTreeMap<String, String>,
}

impl<'a> Arithmetic<'a> {
    fn new(input: &'a str, env: &'a BTreeMap<String, String>) -> Self {
        Self {
            input: input.as_bytes(),
            pos: 0,
            env,
        }
    }

    fn eval(mut self) -> Result<i64, String> {
        let value = self.expr()?;
        self.ws();
        if self.pos == self.input.len() {
            Ok(value)
        } else {
            Err(String::from("invalid arithmetic expression"))
        }
    }

    fn ws(&mut self) {
        while self.pos < self.input.len() && self.input[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn expr(&mut self) -> Result<i64, String> {
        let mut value = self.term()?;
        loop {
            self.ws();
            if self.take(b'+') {
                value = value
                    .checked_add(self.term()?)
                    .ok_or_else(|| String::from("arithmetic overflow"))?;
            } else if self.take(b'-') {
                value = value
                    .checked_sub(self.term()?)
                    .ok_or_else(|| String::from("arithmetic overflow"))?;
            } else {
                return Ok(value);
            }
        }
    }

    fn term(&mut self) -> Result<i64, String> {
        let mut value = self.factor()?;
        loop {
            self.ws();
            if self.take(b'*') {
                value = value
                    .checked_mul(self.factor()?)
                    .ok_or_else(|| String::from("arithmetic overflow"))?;
            } else if self.take(b'/') {
                let divisor = self.factor()?;
                if divisor == 0 {
                    return Err(String::from("division by zero"));
                }
                value = value
                    .checked_div(divisor)
                    .ok_or_else(|| String::from("arithmetic overflow"))?;
            } else if self.take(b'%') {
                let divisor = self.factor()?;
                if divisor == 0 {
                    return Err(String::from("division by zero"));
                }
                value = value
                    .checked_rem(divisor)
                    .ok_or_else(|| String::from("arithmetic overflow"))?;
            } else {
                return Ok(value);
            }
        }
    }

    fn factor(&mut self) -> Result<i64, String> {
        self.ws();
        if self.take(b'+') {
            return self.factor();
        }
        if self.take(b'-') {
            return self
                .factor()?
                .checked_neg()
                .ok_or_else(|| String::from("arithmetic overflow"));
        }
        if self.take(b'(') {
            let value = self.expr()?;
            self.ws();
            if !self.take(b')') {
                return Err(String::from("missing closing parenthesis"));
            }
            return Ok(value);
        }

        let start = self.pos;
        while self.pos < self.input.len() && self.input[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if start != self.pos {
            return std::str::from_utf8(&self.input[start..self.pos])
                .unwrap()
                .parse()
                .map_err(|_| String::from("arithmetic overflow"));
        }

        if self
            .input
            .get(self.pos)
            .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
        {
            self.pos += 1;
            while self
                .input
                .get(self.pos)
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            {
                self.pos += 1;
            }
            let name = std::str::from_utf8(&self.input[start..self.pos]).unwrap();
            return self
                .env
                .get(name)
                .and_then(|value| value.parse::<i64>().ok())
                .ok_or_else(|| format!("unsupported arithmetic expression: {name}"));
        }

        Err(String::from("expected integer"))
    }

    fn take(&mut self, token: u8) -> bool {
        if self.input.get(self.pos) == Some(&token) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
}

/// One table for every special parameter, shared by `$x` and `${x}`.
///
/// `Ok(None)` means "not a special parameter" — the caller falls through to the
/// ordinary variable path.
///
/// Flint executes a command string with no positional arguments, which is the
/// same situation as `bash -c 'script'`. In that situation the reference is
/// unambiguous, so `$#`, `$@`, `$*` and `$1`-`$9` are *implemented* rather than
/// guessed: their values follow from Flint's own execution model.
///
/// The parameters Flint refuses are the ones that would require state it does
/// not model. Each would need a convenient substitute — a host PID, the string
/// "bash", an invented flag set — and every one of those is a plausible wrong
/// answer, which is worse than an honest refusal because nothing downstream can
/// tell it apart from a right one.
fn special_parameter(name: char, status: i32) -> Result<Option<String>, FlintError> {
    let refuse = |what: &str| {
        Err(FlintError::unsupported(
            format!("special parameter ${name} ({what}); Flint does not model it"),
            0,
        ))
    };
    Ok(match name {
        // The exit status of the most recent foreground pipeline.
        '?' => Some(status.to_string()),
        // No positional parameters: none can be passed to a Flint script.
        '#' => Some("0".to_string()),
        '@' | '*' => Some(String::new()),
        '0' => return refuse("the shell's own name"),
        digit if digit.is_ascii_digit() => Some(String::new()),
        // A process identity Flint does not have. The host PID belongs to a
        // different process than the shell being emulated, and is not
        // reproducible either.
        '$' => return refuse("shell process id"),
        // Job control: Flint has no background jobs to report.
        '!' => return refuse("last background job id"),
        // Shell option flags: Flint has no option model to report.
        '-' => return refuse("shell option flags"),
        _ => None,
    })
}

fn has_glob_meta(value: &str) -> bool {
    value.contains('*') || value.contains('?') || value.contains('[')
}

/// Render a host-native matched path as a **shell-visible pathname**.
///
/// FLINT-GLOB-002. The host filesystem representation and the shell-visible
/// pathname are different things, and glob expansion is exactly where one turns
/// into the other. `PathBuf::to_string_lossy` answers the first question:
///
/// ```text
///   sub/*.rs   ->  enumerate  ->  PathBuf("…\sub\x.rs")  ->  "sub\x.rs"
///                                                    correct host path
///                                                    wrong shell word
/// ```
///
/// Bash-visible argv uses `/`, so every consumer downstream — another builtin,
/// an external command, a diagnostic that echoes the name back — received a
/// separator the shell grammar does not use.
///
/// Built by joining path COMPONENTS with `/`, never by replacing backslashes in
/// the rendered string. In shell syntax a backslash is quoting syntax, so a
/// blind `replace('\', "/")` would rewrite any word where one legitimately
/// appears rather than only the separators the filesystem produced.
///
/// Only the separator changes. Component spelling, a `..` component and an
/// absolute path's prefix are preserved exactly as the filesystem returned them.
#[cfg(test)]
fn shell_pathname(path: &Path) -> String {
    use std::path::Component;
    let mut rendered = String::new();
    let push_part = |rendered: &mut String, part: &str| {
        if !rendered.is_empty() && !rendered.ends_with('/') {
            rendered.push('/');
        }
        rendered.push_str(part);
    };
    for component in path.components() {
        match component {
            // `E:` on Windows, a UNC share elsewhere. Kept verbatim: rewriting
            // a drive prefix is a different question from separator rendering,
            // and not one this fix is answering.
            Component::Prefix(prefix) => rendered.push_str(&prefix.as_os_str().to_string_lossy()),
            Component::RootDir => {
                if !rendered.ends_with('/') {
                    rendered.push('/');
                }
            }
            // A leading `./` survives in bash's expansion, so it is preserved
            // rather than normalised away.
            Component::CurDir => push_part(&mut rendered, "."),
            Component::ParentDir => push_part(&mut rendered, ".."),
            Component::Normal(part) => push_part(&mut rendered, &part.to_string_lossy()),
        }
    }
    rendered
}

fn glob_base(path: &Path) -> std::path::PathBuf {
    let mut base = std::path::PathBuf::new();
    for component in path.components() {
        // Windows bound handles return \\?\-prefixed paths. The '?' belongs
        // to the structural prefix, not the shell pattern. A wildcard can
        // occur only in a normal pathname component.
        if matches!(component, std::path::Component::Normal(value) if has_glob_meta(&value.to_string_lossy())) {
            break;
        }
        base.push(component.as_os_str());
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flint::host::StandaloneHost;

    #[cfg(windows)]
    #[test]
    fn glob_base_ignores_windows_device_prefix_question_mark() {
        let pattern = Path::new(r"\\?\E:\flint_LSP\adapters\flint-mcp\src\*.rs");
        assert_eq!(
            glob_base(pattern),
            Path::new(r"\\?\E:\flint_LSP\adapters\flint-mcp\src")
        );
    }

    /// `shell_pathname` renders a host path as a shell-visible pathname.
    ///
    /// A CONTRACT test, not a differential: an absolute glob cannot be compared
    /// against the reference here, because the two shells run in different
    /// temporary directories and can never agree on an absolute prefix — the
    /// same limitation that made the `cd` certificate observe the cwd through
    /// where a file lands rather than through `pwd`.
    ///
    /// The relative forms below ARE differentially proven, by the glob-nested,
    /// glob-deeper and glob-wildcard-component fixtures. This test exists for
    /// the absolute branch, which carries 68 weighted of observed demand and
    /// has no other way to be checked here.
    /// Special parameters Flint does not model are REFUSED, never substituted.
    ///
    /// These cannot be differential fixtures: the reference answers them and
    /// Flint declines, so a fixture would be a permanent divergence. They are
    /// asserted directly instead, and the point is to stop a convenient value
    /// creeping back in — a host PID for `$$`, the string "bash" for `$0`, an
    /// invented flag set for `$-`. Each of those is a plausible wrong answer,
    /// and nothing downstream can tell a plausible wrong answer from a right
    /// one. The literal `$?` this work replaced was at least visibly wrong.
    #[test]
    fn unmodelled_special_parameters_are_refused_not_substituted() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut env = BTreeMap::new();
        let expand = |raw: &str, env: &mut BTreeMap<String, String>| {
            let mut status = ExpansionStatus { current: 0, last_substitution: None };
            expand_word(raw, Path::new("."), env, &io, &mut status, |_| unreachable!())
        };

        for (raw, why) in [
            ("$$", "shell process id"),
            ("$!", "last background job id"),
            ("$-", "shell option flags"),
            ("$0", "the shell's own name"),
        ] {
            let error = expand(raw, &mut env).expect_err(&format!("{raw} must be refused"));
            assert_eq!(
                error.code,
                FlintErrorCode::UnsupportedConstruct,
                "{raw} must be an honest refusal, not some other failure"
            );
            assert!(
                error.message.contains(why),
                "{raw} should say what it does not model, got: {}",
                error.message
            );
        }

        // The braced spelling is the same parameter and must not slip past.
        assert!(expand("${$}", &mut env).is_err());
        assert!(expand("${0}", &mut env).is_err());

        // Single-quoted text is inert, so a refused parameter inside it stays
        // literal exactly as the reference leaves it.
        assert_eq!(expand("'$$'", &mut env).unwrap(), vec!["$$".to_string()]);
    }

    /// The parameters Flint DOES model, and why each value is Flint's own
    /// rather than a guess.
    #[test]
    fn modelled_special_parameters_follow_flints_execution_model() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut env = BTreeMap::new();
        let expand = |raw: &str, current: i32, env: &mut BTreeMap<String, String>| {
            let mut status = ExpansionStatus { current, last_substitution: None };
            expand_word(raw, Path::new("."), env, &io, &mut status, |_| unreachable!()).unwrap()
        };

        // `$?` is the status the caller snapshot, in both spellings.
        assert_eq!(expand("\"$?\"", 0, &mut env), vec!["0".to_string()]);
        assert_eq!(expand("\"$?\"", 1, &mut env), vec!["1".to_string()]);
        assert_eq!(expand("\"$?\"", 127, &mut env), vec!["127".to_string()]);
        assert_eq!(expand("\"${?}\"", 2, &mut env), vec!["2".to_string()]);

        // Flint runs a command string with no positional arguments — the same
        // situation as `bash -c 'script'`, where the reference gives 0 and
        // empty. These are implemented, not substituted.
        assert_eq!(expand("\"[$#]\"", 0, &mut env), vec!["[0]".to_string()]);
        assert_eq!(expand("\"[$@]\"", 0, &mut env), vec!["[]".to_string()]);
        assert_eq!(expand("\"[$*]\"", 0, &mut env), vec!["[]".to_string()]);
        assert_eq!(expand("\"[$1]\"", 0, &mut env), vec!["[]".to_string()]);

        // A digit must not reach the ordinary variable path: an environment
        // variable literally named "1" must not answer for `$1`.
        env.insert("1".to_string(), "leaked".to_string());
        assert_eq!(expand("\"[$1]\"", 0, &mut env), vec!["[]".to_string()]);
    }

    #[test]
    fn shell_pathname_renders_separators_not_backslashes() {
        use std::path::PathBuf;
        let render = |value: &str| shell_pathname(&PathBuf::from(value));
        let sep = std::path::MAIN_SEPARATOR_STR;
        let native = |parts: &[&str]| parts.join(sep);

        // The defect itself: a multi-component relative match.
        assert_eq!(render(&native(&["sub", "x.rs"])), "sub/x.rs");
        assert_eq!(render(&native(&["sub", "deeper", "y.rs"])), "sub/deeper/y.rs");
        // A single component has no separator to get wrong, which is exactly
        // why `echo *.rs` never exhibited the defect.
        assert_eq!(render("x.rs"), "x.rs");
        // Already-forward separators are untouched.
        assert_eq!(render("sub/x.rs"), "sub/x.rs");
        // Component spelling survives verbatim; only separators change.
        assert_eq!(render(&native(&["two words", "a.rs"])), "two words/a.rs");
        assert_eq!(render(&native(&["..", "x.rs"])), "../x.rs");

        // The absolute branch. The drive prefix is kept as the filesystem gave
        // it, because rewriting a drive prefix is a different question from
        // separator rendering and is not what this fix answers.
        #[cfg(windows)]
        assert_eq!(
            render(&format!("E:{sep}cd-runtime-backups{sep}x")),
            "E:/cd-runtime-backups/x"
        );
        #[cfg(not(windows))]
        assert_eq!(render("/var/tmp/x"), "/var/tmp/x");
    }

    #[test]
    fn quote_and_variable_splitting_match_agent_subset() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut env = BTreeMap::from([("X".to_string(), "a b".to_string())]);
        assert_eq!(
            expand_word("$X", Path::new("."), &mut env, &io, &mut ExpansionStatus { current: 0, last_substitution: None }, |_| unreachable!()).unwrap(),
            vec!["a", "b"]
        );
        assert_eq!(
            expand_word("\"$X\"", Path::new("."), &mut env, &io, &mut ExpansionStatus { current: 0, last_substitution: None }, |_| unreachable!()).unwrap(),
            vec!["a b"]
        );
        assert_eq!(
            expand_word("'${X}'", Path::new("."), &mut env, &io, &mut ExpansionStatus { current: 0, last_substitution: None }, |_| unreachable!()).unwrap(),
            vec!["${X}"]
        );
    }

    // Byte-exact from the 2026-08-03 observation log. The app rejected it with
    // "unterminated quote (at byte 265)" — 265 being the word length, not a real
    // offset — because every `'` inside the double-quoted python source
    // overwrote the open `"`. Three worker attempts were spent rewriting a
    // command POSIX accepts.
    const NESTED_QUOTE_PAYLOAD: &str = r##""from pathlib import Path; p=Path('E:/task_board_test/task_board_test.txt'); b=p.read_bytes(); print('created='+str(p.exists())); print('exact_content='+str(b==b'Hello, world'))""##;

    #[test]
    fn a_single_quote_inside_double_quotes_is_a_literal_character() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut env = BTreeMap::new();
        let expanded = expand_word(NESTED_QUOTE_PAYLOAD, Path::new("."), &mut env, &io, &mut ExpansionStatus { current: 0, last_substitution: None }, |_| unreachable!())
            .expect("POSIX treats ' inside \"...\" as ordinary text");
        // One argument, single quotes preserved verbatim for python to parse.
        assert_eq!(expanded.len(), 1, "{expanded:?}");
        assert!(expanded[0].starts_with("from pathlib import Path;"), "{}", expanded[0]);
        assert!(expanded[0].contains("p=Path('E:/task_board_test/task_board_test.txt')"), "{}", expanded[0]);
        assert!(expanded[0].ends_with("str(b==b'Hello, world'))"), "{}", expanded[0]);
    }

    #[test]
    fn quoted_strings_nest_both_ways_without_ending_the_word() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut env = BTreeMap::new();
        let expand = |raw: &str| {
            let mut env = env.clone();
            expand_word(raw, Path::new("."), &mut env, &io, &mut ExpansionStatus { current: 0, last_substitution: None }, |_| unreachable!()).unwrap()
        };
        // ' inside " — the reported break.
        assert_eq!(expand(r#""echo 'y'""#), vec!["echo 'y'"]);
        // " inside ' — the mirror case, already correct; pinned so it stays.
        assert_eq!(expand(r#"'echo "y"'"#), vec![r#"echo "y""#]);
        // A real single-quoted word still quotes: no field splitting inside.
        assert_eq!(expand("'a b'"), vec!["a b"]);
        // And an actually unterminated quote is still an error.
        let mut env2 = env.clone();
        assert!(expand_word("\"unclosed", Path::new("."), &mut env2, &io, &mut ExpansionStatus { current: 0, last_substitution: None }, |_| unreachable!()).is_err());
        let mut env3 = env.clone();
        assert!(expand_word("'unclosed", Path::new("."), &mut env3, &io, &mut ExpansionStatus { current: 0, last_substitution: None }, |_| unreachable!()).is_err());
        let _ = &mut env;
    }

    #[test]
    fn windows_drive_words_keep_literal_backslashes_when_unquoted() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut env = BTreeMap::new();
        assert_eq!(
            expand_word(
                r"E:\code_dweller\the_cave\orbital.html",
                Path::new("."),
                &mut env,
                &io,
                &mut ExpansionStatus { current: 0, last_substitution: None },
                |_| unreachable!()
            )
            .unwrap(),
            vec![r"E:\code_dweller\the_cave\orbital.html"]
        );
        // Quoted words keep exact POSIX semantics: in double quotes a
        // backslash before an ordinary character stays literal too.
        assert_eq!(
            expand_word(r#""E:\cave\x $X""#, Path::new("."), &mut env, &io, &mut ExpansionStatus { current: 0, last_substitution: None }, |_| unreachable!())
                .unwrap(),
            vec![r"E:\cave\x "]
        );
        // A non-drive unquoted word still escapes per POSIX.
        assert_eq!(
            expand_word(r"a\ b", Path::new("."), &mut env, &io, &mut ExpansionStatus { current: 0, last_substitution: None }, |_| unreachable!()).unwrap(),
            vec!["a b"]
        );
    }

    #[test]
    fn c03_backslash_and_windows_path_contract() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut env = BTreeMap::new();
        let expand = |raw: &str, env: &mut BTreeMap<String, String>| {
            expand_word(
                raw,
                Path::new("."),
                env,
                &io,
                &mut ExpansionStatus { current: 0, last_substitution: None },
                |_| unreachable!(),
            )
            .unwrap()
        };
        let cases = [
            ("\\(", "("),
            ("\\)", ")"),
            ("\\!", "!"),
            ("\\#", "#"),
            ("\\$", "$"),
            ("\\*", "*"),
            ("\\?", "?"),
            ("\\[", "["),
            ("\\]", "]"),
            ("\\{", "{"),
            ("\\}", "}"),
            ("\\ ", " "),
            ("\\\"", "\""),
            ("\\'", "'"),
            ("\\\\", "\\"),
            ("\\a", "a"),
            (r#"'a\b'"#, r"a\b"),
            (r#""a\b""#, r"a\b"),
            (r#""a\$b""#, "a$b"),
            (r#""a\"b""#, "a\"b"),
            (r#""a\\b""#, r"a\b"),
            (r"C:\foo\bar", r"C:\foo\bar"),
            (r"C:\\foo", r"C:\\foo"),
            (r".\foo", ".foo"),
            (r"..\foo", "..foo"),
            (r"path\with\spaces", "pathwithspaces"),
            (r"foo\ bar", "foo bar"),
            (r"foo\*bar", "foo*bar"),
            (r"foo\(bar\)", "foo(bar)"),
            (r"a\|b", "a|b"),
            (r"a\&b", "a&b"),
            (r"a\;b", "a;b"),
        ];
        for (raw, expected) in cases {
            assert_eq!(expand(raw, &mut env), vec![expected.to_string()], "input: {raw}");
        }
    }

    #[test]
    fn c04_field_splitting_preserves_mixed_quote_provenance() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let expand = |raw: &str, value: &str| {
            let mut env = BTreeMap::from([(String::from("X"), value.to_string())]);
            expand_word(raw, Path::new("."), &mut env, &io, &mut ExpansionStatus { current: 0, last_substitution: None }, |_| unreachable!()).unwrap()
        };
        for (raw, value, expected) in [
            ("\"pre \"$X", "a b", vec!["pre a", "b"]),
            ("$X\" post\"", "a b", vec!["a", "b post"]),
            ("\"pre \"$X\" post\"", "a b", vec!["pre a", "b post"]),
            ("$X", "", Vec::<&str>::new()),
            ("\"$X\"", "", vec![""]),
            ("$X", " ", Vec::<&str>::new()),
            ("\"$X\"", " ", vec![" "]),
            ("pre$X", " ", vec!["pre"]),
            ("$X\"post\"", " ", vec!["post"]),
        ] {
            assert_eq!(expand(raw, value), expected, "input: {raw}, X={value:?}");
        }
        for value in ["a\u{00a0}b", "a\u{2003}b", "a\u{3000}b"] {
            assert_eq!(expand("$X", value), vec![value], "non-IFS Unicode whitespace is data: {value:?}");
        }
        let mut env = BTreeMap::new();
        let mixed = expand_word(
            "\"pre \"$(printf 'a b')",
            Path::new("."),
            &mut env,
            &io,
            &mut ExpansionStatus { current: 0, last_substitution: None },
            |_| Ok((String::from("a b\n"), 0)),
        )
        .unwrap();
        assert_eq!(mixed, vec!["pre a", "b"]);
    }

    #[test]
    fn c05_tilde_contract_uses_controlled_home_state_and_boundaries() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let expand = |raw: &str, mut env: BTreeMap<String, String>| {
            expand_word(
                raw,
                Path::new("."),
                &mut env,
                &io,
                &mut ExpansionStatus { current: 0, last_substitution: None },
                |_| unreachable!(),
            )
            .unwrap()
        };
        let home = BTreeMap::from([
            (String::from("HOME"), String::from("C:/home-a")),
            (String::from("USERPROFILE"), String::from("C:/home-b")),
        ]);
        for (raw, expected) in [
            ("~", vec!["C:/home-a"]),
            ("~/file", vec!["C:/home-a/file"]),
            ("~/dir/file", vec!["C:/home-a/dir/file"]),
            ("pre~", vec!["pre~"]),
            ("x/~", vec!["x/~"]),
            ("\"~\"", vec!["~"]),
            ("'~'", vec!["~"]),
            (r"\~", vec!["~"]),
            ("~user", vec!["~user"]),
            ("~+", vec!["~+"]),
            ("~-", vec!["~-"]),
            (r"~/a\ b", vec!["C:/home-a/a b"]),
            ("\"~/a b\"", vec!["~/a b"]),
        ] {
            assert_eq!(expand(raw, home.clone()), expected, "raw={raw}");
        }

        assert_eq!(
            expand(
                "~",
                BTreeMap::from([(String::from("USERPROFILE"), String::from("C:/home-b"))]),
            ),
            vec!["C:/home-b"]
        );
        assert_eq!(
            expand(
                "~",
                BTreeMap::from([
                    (String::from("HOME"), String::new()),
                    (String::from("USERPROFILE"), String::from("C:/home-b")),
                ]),
            ),
            vec![""]
        );
        assert_eq!(expand("~", BTreeMap::new()), vec!["~"]);
        assert_eq!(
            expand(
                "~",
                BTreeMap::from([(String::from("HOME"), String::from("C:/Users/Test Home"))]),
            ),
            vec!["C:/Users/Test Home"]
        );
        assert_eq!(
            expand(
                "~",
                BTreeMap::from([(String::from("HOME"), String::from(r"C:\Users\Test Home"))]),
            ),
            vec![r"C:\Users\Test Home"]
        );
        assert_eq!(
            expand(
                "~/file",
                BTreeMap::from([(String::from("HOME"), String::from("C:/home-a/"))]),
            ),
            vec!["C:/home-a//file"]
        );
    }

    #[test]
    fn c06_braced_variable_names_are_ascii_identifiers() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let expand = |raw: &str, variables: &mut BTreeMap<String, String>| {
            expand_word(
                raw,
                Path::new("."),
                variables,
                &io,
                &mut ExpansionStatus {
                    current: 7,
                    last_substitution: None,
                },
                |_| unreachable!(),
            )
        };
        let mut env = BTreeMap::from([
            (String::from("X"), String::from("upper")),
            (String::from("x"), String::from("lower")),
            (String::from("_"), String::from("underscore")),
            (String::from("_X"), String::from("prefixed")),
            (String::from("X1"), String::from("numbered")),
            (String::from("abc_123"), String::from("mixed")),
            (String::from("1X"), String::from("must-not-leak")),
            (String::from("é"), String::from("must-not-leak")),
        ]);

        for (raw, expected) in [
            ("${X}", "upper"),
            ("${x}", "lower"),
            ("${_}", "underscore"),
            ("${_X}", "prefixed"),
            ("${X1}", "numbered"),
            ("${abc_123}", "mixed"),
            ("${#X}", "5"),
            ("${MISSING:-word}", "word"),
            ("${X:+present}", "present"),
        ] {
            assert_eq!(expand(raw, &mut env).unwrap(), vec![expected], "raw={raw}");
        }

        assert_eq!(expand("${?}", &mut env).unwrap(), vec!["7"]);
        assert_eq!(expand("${#}", &mut env).unwrap(), vec!["0"]);
        for raw in ["${@}", "${*}", "${1}", "${9}"] {
            assert!(expand(raw, &mut env).unwrap().is_empty(), "raw={raw}");
        }
        assert_eq!(expand("${X/Y}", &mut env).unwrap(), vec!["upper"]);
        for raw in ["${0}", "${-}"] {
            assert_eq!(
                expand(raw, &mut env).unwrap_err().code,
                FlintErrorCode::UnsupportedConstruct,
                "raw={raw}"
            );
        }

        for raw in [
            "${1X}",
            "${X.Y}",
            "${X Y}",
            "${X:}",
            "${X!}",
            "${10}",
            "${}",
            "${ }",
            "${::}",
            "${foo bar}",
            "${é}",
            "${变量}",
            "\"${1X}\"",
        ] {
            let before = env.clone();
            let error = expand(raw, &mut env).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::ExpansionFailed, "raw={raw}");
            assert_eq!(error.message, "invalid variable name", "raw={raw}");
            assert_eq!(env, before, "invalid expansion mutated state: {raw}");
        }

        for raw in ["${1X:=value}", "${:=value}"] {
            let before = env.clone();
            let error = expand(raw, &mut env).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::ExpansionFailed, "raw={raw}");
            assert_eq!(env, before, "invalid := mutated state: {raw}");
        }

        assert_eq!(expand("'${1X}'", &mut env).unwrap(), vec!["${1X}"]);
        assert_eq!(expand("${X-Y}", &mut env).unwrap(), vec!["upper"]);
        assert_eq!(expand("${MISSING-Y:=value}", &mut env).unwrap(), vec!["Y:=value"]);
        assert!(!env.contains_key("MISSING"));
        assert_eq!(expand("${VALID:=value}", &mut env).unwrap(), vec!["value"]);
        assert_eq!(env.get("VALID").map(String::as_str), Some("value"));
    }

    #[test]
    fn c07_arithmetic_contract_is_checked_i64() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let expand = |raw: &str, variables: &mut BTreeMap<String, String>| {
            expand_word(
                raw,
                Path::new("."),
                variables,
                &io,
                &mut ExpansionStatus {
                    current: 0,
                    last_substitution: None,
                },
                |_| unreachable!(),
            )
        };
        let mut env = BTreeMap::new();
        for (expression, expected) in [
            ("1 + 2", "3"),
            ("5 - 2", "3"),
            ("3 * 4", "12"),
            ("8 / 2", "4"),
            ("7 % 3", "1"),
            ("1 + 2 * 3", "7"),
            ("8 / 4 + 1", "3"),
            ("10 - 2 * 3", "4"),
            ("8 / 4 / 2", "1"),
            ("16 / 4 / 2", "2"),
            ("10 - 3 - 2", "5"),
            ("20 % 7 % 3", "0"),
            ("(1 + 2) * 3", "9"),
            ("8 / (4 / 2)", "4"),
            ("((2 + 3) * 4)", "20"),
            ("-1", "-1"),
            ("+1", "1"),
            ("-(1 + 2)", "-3"),
            ("1 * -2", "-2"),
            ("--1", "1"),
            ("+-1", "-1"),
            ("010 + 2", "12"),
            ("  1\t+\n2  ", "3"),
            ("9223372036854775807", "9223372036854775807"),
            ("-9223372036854775807 - 1", "-9223372036854775808"),
        ] {
            let raw = format!("$(({expression}))");
            assert_eq!(expand(&raw, &mut env).unwrap(), vec![expected], "expression={expression}");
        }

        assert_eq!(expand("\"$((1 + 2))\"", &mut env).unwrap(), vec!["3"]);
        assert_eq!(
            expand("pre$((1 + 2))post", &mut env).unwrap(),
            vec!["pre3post"]
        );

        for (expression, message) in [
            ("1 / 0", "division by zero"),
            ("1 % 0", "division by zero"),
            ("9223372036854775807 + 1", "arithmetic overflow"),
            ("-9223372036854775807 - 2", "arithmetic overflow"),
            ("9223372036854775808", "arithmetic overflow"),
            ("(-9223372036854775807 - 1) / -1", "arithmetic overflow"),
            ("1 +", "expected integer"),
            ("* 2", "expected integer"),
            ("1 2", "invalid arithmetic expression"),
            ("1 & 2", "invalid arithmetic expression"),
        ] {
            let raw = format!("$(({expression}))");
            let error = expand(&raw, &mut env).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::ExpansionFailed, "expression={expression}");
            assert_eq!(error.message, message, "expression={expression}");
        }

        assert!(expand("$(((1 + 2))", &mut env).is_err());

        env.insert(String::from("X"), String::from("3"));
        assert_eq!(expand("$((X + 1))", &mut env).unwrap(), vec!["4"]);
    }

    #[test]
    fn c07_arithmetic_variable_references_follow_the_existing_contract() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let expand = |raw: &str, variables: &mut BTreeMap<String, String>| {
            expand_word(
                raw,
                Path::new("."),
                variables,
                &io,
                &mut ExpansionStatus {
                    current: 0,
                    last_substitution: None,
                },
                |_| unreachable!(),
            )
        };
        let mut env = BTreeMap::from([
            (String::from("X"), String::from("3")),
            (String::from("Y"), String::from("2")),
            (String::from("NEGATIVE"), String::from("-4")),
            (String::from("LEADING_ZERO"), String::from("08")),
            (String::from("MAX"), String::from("9223372036854775807")),
            (String::from("EXPRESSION"), String::from("1 + 2")),
            (String::from("WHITESPACE"), String::from(" 3 ")),
            (String::from("BAD"), String::from("abc")),
            (String::from("EMPTY"), String::new()),
        ]);
        for (raw, expected) in [
            ("$((X + 1))", "4"),
            ("$((X * 2))", "6"),
            ("$((X + Y))", "5"),
            ("$((NEGATIVE + 1))", "-3"),
            ("$((LEADING_ZERO + 1))", "9"),
        ] {
            assert_eq!(expand(raw, &mut env).unwrap(), vec![expected], "raw={raw}");
        }
        for name in ["EXPRESSION", "WHITESPACE", "BAD", "EMPTY", "MISSING"] {
            let raw = format!("$(({name} + 1))");
            let error = expand(&raw, &mut env).unwrap_err();
            assert_eq!(
                error.code,
                FlintErrorCode::ExpansionFailed,
                "raw={raw}"
            );
            assert_eq!(
                error.message,
                format!("unsupported arithmetic expression: {name}"),
                "raw={raw}"
            );
        }
        let overflow = expand("$((MAX + 1))", &mut env).unwrap_err();
        assert_eq!(overflow.code, FlintErrorCode::ExpansionFailed);
        assert_eq!(overflow.message, "arithmetic overflow");
        for raw in ["$(( $X + 1 ))", "$(( ${X} + 1 ))"] {
            assert_eq!(
                expand(raw, &mut env).unwrap_err().code,
                FlintErrorCode::ExpansionFailed,
                "raw={raw}"
            );
        }
    }

    #[test]
    fn parameter_defaults_and_arithmetic_work() {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut env = BTreeMap::new();
        assert_eq!(
            expand_word("${X:=7}", Path::new("."), &mut env, &io, &mut ExpansionStatus { current: 0, last_substitution: None }, |_| unreachable!()).unwrap(),
            vec!["7"]
        );
        assert_eq!(
            expand_word("$((X+5))", Path::new("."), &mut env, &io, &mut ExpansionStatus { current: 0, last_substitution: None }, |_| unreachable!()).unwrap(),
            vec!["12"]
        );
    }
}
