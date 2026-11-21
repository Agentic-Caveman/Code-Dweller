use crate::ast::{Span, Word};
use crate::error::{ErrorCode, FlintError};
use crate::lexer::{double_quoted_backslash_consumes, unquoted_backslash_consumes};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The shell status as word expansion sees it, one per COMMAND.
///
/// `$?` is not constant during one command: a command substitution updates it
/// as each substitution completes, left to right, across every word of the
/// command:
///
/// ```text
///   false; printf '%s|%s' "$(true)" "$?"   ->  |0    substitution ran first
///   false; printf '%s|%s' "$?" "$(true)"   ->  1|    $? read first
/// ```
///
/// Seeded from the last completed pipeline. The substitution update is
/// applied when the substitution's output is SPLICED, so a `$?` appearing
/// earlier in the same word still sees the pre-substitution value — exactly
/// the proven embedded contract.
#[derive(Debug, Clone, Copy)]
pub struct ExpansionStatus {
    /// What `$?` expands to at this point in the expansion.
    pub current: i32,
    /// The status of the last completed substitution in this command. An
    /// assignment-only command reports it as its own status:
    /// `x=$(false)` exits 1, `x=plain` exits 0.
    pub last_substitution: Option<i32>,
}

/// A pre-executed `$(...)`: the captured stdout the expansion splices, and
/// the exit status of the body that produced it (which becomes `$?` for the
/// rest of the command, at splice time).
#[derive(Debug, Clone)]
pub struct SubstitutionResult {
    pub stdout: String,
    pub status: i32,
}

pub struct ExpansionContext<'a> {
    pub variables: &'a mut BTreeMap<String, String>,
    pub home: Option<&'a str>,
}

#[derive(Debug, Clone, Copy)]
struct MarkedChar {
    ch: char,
    split: bool,
    glob: bool,
    backslash_separator: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExpandedWord {
    pub fields: Vec<String>,
    pub glob_masks: Vec<Vec<bool>>,
    #[serde(default)]
    pub backslash_separator_masks: Vec<Vec<bool>>,
    pub requests_glob: bool,
}

/// The `$(...)` bodies in a raw word, in source order.
///
/// Scanning is quoting-aware: single quotes suppress, double quotes carry,
/// and a body is matched to its balanced closing `)` so nested substitutions
/// and inner quotes stay inside one body. `$((` is arithmetic and is not a
/// substitution. An unclosed `$(` is refused here rather than silently
/// producing a truncated word.
pub fn command_substitutions(raw: &str) -> Result<Vec<String>, FlintError> {
    let mut bodies = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    let mut single = false;
    let mut double = false;
    while i < bytes.len() {
        let c = bytes[i];
        if single {
            if c == b'\'' {
                single = false;
            }
            i += 1;
            continue;
        }
        if double {
            if c == b'\\'
                && bytes
                    .get(i + 1)
                    .copied()
                    .is_some_and(double_quoted_backslash_consumes)
            {
                i += 2;
                continue;
            }
            if c == b'"' {
                double = false;
                i += 1;
                continue;
            }
            if c == b'$' && bytes.get(i + 1) == Some(&b'{') {
                // The replacement word of a braced parameter is literal in
                // the embedded contract, even inside double quotes.
                i += 2;
                while i < bytes.len() && bytes[i] != b'}' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
                continue;
            }
            if c == b'$' && raw[i..].starts_with("$(") && !raw[i..].starts_with("$((") {
                let (body_start, body_end, after) = substitution_span(raw, i + 2)?;
                bodies.push(raw[body_start..body_end].to_string());
                i = after;
                continue;
            }
            i += 1;
            continue;
        }
        match c {
            b'\\'
                if bytes
                    .get(i + 1)
                    .copied()
                    .is_some_and(unquoted_backslash_consumes) =>
            {
                i += 2;
            }
            b'\'' => {
                single = true;
                i += 1;
            }
            b'"' => {
                double = true;
                i += 1;
            }
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                // Braced parameter words are opaque to this pre-execution
                // scanner. The embedded expander handles `${...}` as one
                // parameter operation and does not recursively expand a
                // `$()` appearing in its replacement word.
                i += 2;
                while i < bytes.len() && bytes[i] != b'}' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
            b'$' if raw[i..].starts_with("$(") && !raw[i..].starts_with("$((") => {
                let (body_start, body_end, after) = substitution_span(raw, i + 2)?;
                bodies.push(raw[body_start..body_end].to_string());
                i = after;
            }
            _ => i += 1,
        }
    }
    Ok(bodies)
}

/// Given the offset just after a `$(`, find the balanced closing `)`.
/// Returns `(body_start, body_end, index_after_close)`.
fn substitution_span(raw: &str, open: usize) -> Result<(usize, usize, usize), FlintError> {
    let bytes = raw.as_bytes();
    let mut depth = 1usize;
    let mut single = false;
    let mut double = false;
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        if single {
            if c == b'\'' {
                single = false;
            }
            i += 1;
            continue;
        }
        if double {
            if c == b'\\'
                && bytes
                    .get(i + 1)
                    .copied()
                    .is_some_and(double_quoted_backslash_consumes)
            {
                i += 2;
                continue;
            }
            if c == b'"' {
                double = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'\\'
                if bytes
                    .get(i + 1)
                    .copied()
                    .is_some_and(unquoted_backslash_consumes) =>
            {
                i += 2;
            }
            b'\'' => {
                single = true;
                i += 1;
            }
            b'"' => {
                double = true;
                i += 1;
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Ok((open, i, i + 1));
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    Err(FlintError::new(
        ErrorCode::InvalidExpansion,
        "unterminated command substitution",
    )
    .at(Span {
        start: open.saturating_sub(2),
        end: open,
    }))
}

pub fn expand_word(
    word: &Word,
    context: &mut ExpansionContext<'_>,
    substitutions: &[SubstitutionResult],
    status: &mut ExpansionStatus,
) -> Result<ExpandedWord, FlintError> {
    let raw = word.raw.as_str();
    // `$@` with no positional parameters expands to ZERO words, where `$*`
    // expands to one empty word. The difference is only visible in argv
    // cardinality:
    //
    //   printf '[%s]' a "$@" b   ->  [a][b]
    //   printf '[%s]' a "$*" b   ->  [a][][b]
    //
    // Flint never has positional parameters, so this holds unconditionally
    // rather than depending on state. Only the standalone word is dropped:
    // `x"$@"y` still yields `xy`, which the empty-string expansion below
    // already produces.
    let bare = raw.trim();
    if matches!(bare, "$@" | "\"$@\"" | "${@}" | "\"${@}\"") {
        return Ok(ExpandedWord {
            fields: Vec::new(),
            glob_masks: Vec::new(),
            backslash_separator_masks: Vec::new(),
            requests_glob: false,
        });
    }
    let mut out = Vec::<MarkedChar>::new();
    let mut i = 0;
    let b = raw.as_bytes();
    let windows_drive_word = b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && b[2] == b'\\';
    let mut quote: Option<u8> = None;
    let mut saw_quoted_fragment = false;
    let mut saw_empty_tilde = false;
    // The n-th `$(...)` in scan order pairs with the n-th pre-executed output.
    let mut next_substitution = 0usize;
    while i < b.len() {
        match b[i] {
            b'\'' if quote == Some(b'\'') => {
                quote = None;
                i += 1;
            }
            b'\'' if quote.is_none() => {
                saw_quoted_fragment = true;
                quote = Some(b'\'');
                i += 1;
            }
            b'"' if quote == Some(b'"') => {
                quote = None;
                i += 1;
            }
            b'"' if quote.is_none() => {
                saw_quoted_fragment = true;
                quote = Some(b'"');
                i += 1;
            }
            b'\\'
                if quote == Some(b'"')
                    && b.get(i + 1)
                        .copied()
                        .is_some_and(double_quoted_backslash_consumes) =>
            {
                push_text_with_separator(
                    &mut out,
                    &(b[i + 1] as char).to_string(),
                    false,
                    false,
                    b[i + 1] != b'\\',
                );
                i += 2;
            }
            b'\\' if quote == Some(b'"') => {
                if let Some(next) = b.get(i + 1).copied() {
                    push_text(&mut out, "\\", false, false);
                    push_text(&mut out, &(next as char).to_string(), false, false);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            b'\\' if quote.is_none() && windows_drive_word => {
                push_text(&mut out, "\\", false, false);
                i += 1;
            }
            b'\\' if quote.is_none() => {
                if let Some(next) = b.get(i + 1).copied() {
                    push_text_with_separator(
                        &mut out,
                        &(next as char).to_string(),
                        false,
                        false,
                        next != b'\\',
                    );
                    i += 2;
                } else {
                    i += 1;
                }
            }
            b'\\' => {
                push_text(&mut out, "\\", false, false);
                i += 1;
            }
            b'~'
                if i == 0
                    && quote.is_none()
                    && matches!(b.get(i + 1), None | Some(b'/') | Some(b'\\')) =>
            {
                let home = context.home.unwrap_or("~");
                saw_empty_tilde |= home.is_empty();
                push_text(&mut out, home, false, false);
                i += 1;
            }
            b'*' | b'?' | b'[' if quote.is_none() => {
                push_text(&mut out, &(b[i] as char).to_string(), false, true);
                i += 1;
            }
            b'$' => {
                // POSIX: inside single quotes nothing expands. The `$` arm
                // previously fired here too, so `'$HOME'` expanded — keep it
                // literal, exactly as embedded Flint does.
                if quote == Some(b'\'') {
                    push_text(&mut out, "$", false, false);
                    i += 1;
                    continue;
                }
                if raw[i..].starts_with("$(") && !raw[i..].starts_with("$((") {
                    let (_body_start, _body_end, after) = substitution_span(raw, i + 2)?;
                    let output = substitutions.get(next_substitution).ok_or_else(|| {
                        FlintError::new(
                            ErrorCode::InvalidExpansion,
                            "command substitution has no host execution result",
                        )
                        .at(word.span.clone())
                    })?;
                    next_substitution += 1;
                    // Bash strips ALL trailing newlines (and Flint's embedded
                    // proven behavior also strips a trailing `\r`) from the
                    // captured stdout before splicing.
                    push_text(
                        &mut out,
                        output.stdout.trim_end_matches(['\r', '\n']),
                        quote.is_none(),
                        quote.is_none(),
                    );
                    // The substitution has now completed, so `$?` after this
                    // point in the command reports ITS status. Applied at
                    // splice time: a `$?` earlier in the word keeps the
                    // pre-substitution value.
                    status.current = output.status;
                    status.last_substitution = Some(output.status);
                    // Unquoted output is subject to field splitting and
                    // globbing like any other unquoted expansion; quoted
                    // output stays one literal field.
                    i = after;
                    continue;
                }
                // Special parameters, checked BEFORE the ordinary name scan.
                if let Some((value, consumed)) = special_parameter(raw, i, status, word)? {
                    push_text(&mut out, &value, quote.is_none(), quote.is_none());
                    i += consumed;
                    continue;
                }
                let (value, consumed) = variable_or_arithmetic(raw, i, context, status)?;
                push_text(&mut out, &value, quote.is_none(), quote.is_none());
                i += consumed;
            }
            _ => {
                let ch = raw[i..]
                    .chars()
                    .next()
                    .expect("byte index must point into valid UTF-8");
                push_text(&mut out, &ch.to_string(), quote.is_none(), quote.is_none());
                i += ch.len_utf8();
            }
        }
    }
    if quote.is_some() {
        return Err(
            FlintError::new(ErrorCode::InvalidExpansion, "unterminated quote")
                .at(word.span.clone()),
        );
    }
    let mut expanded = split_fields(&out);
    if expanded.is_empty() && (saw_quoted_fragment || saw_empty_tilde) {
        expanded.push((String::new(), Vec::new(), Vec::new()));
    }
    let requests_glob = expanded
        .iter()
        .any(|(field, mask, _)| has_active_glob(field, mask));
    let mut fields = Vec::with_capacity(expanded.len());
    let mut glob_masks = Vec::with_capacity(expanded.len());
    let mut backslash_separator_masks = Vec::with_capacity(expanded.len());
    for (field, glob_mask, separator_mask) in expanded {
        fields.push(field);
        glob_masks.push(glob_mask);
        backslash_separator_masks.push(separator_mask);
    }
    Ok(ExpandedWord {
        fields,
        glob_masks,
        backslash_separator_masks,
        requests_glob,
    })
}

fn push_text(out: &mut Vec<MarkedChar>, text: &str, split: bool, glob: bool) {
    push_text_with_separator(out, text, split, glob, true);
}

fn push_text_with_separator(
    out: &mut Vec<MarkedChar>,
    text: &str,
    split: bool,
    glob: bool,
    backslash_is_separator: bool,
) {
    out.extend(text.chars().map(|ch| MarkedChar {
        ch,
        split,
        glob: glob && matches!(ch, '*' | '?' | '[' | ']' | '-' | '!' | '^'),
        backslash_separator: ch == '\\' && backslash_is_separator,
    }));
}

fn split_fields(chars: &[MarkedChar]) -> Vec<(String, Vec<bool>, Vec<bool>)> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut glob = Vec::new();
    let mut backslash_separator = Vec::new();
    for marked in chars {
        if marked.split && marked.ch.is_whitespace() {
            if !current.is_empty() {
                fields.push((
                    std::mem::take(&mut current),
                    std::mem::take(&mut glob),
                    std::mem::take(&mut backslash_separator),
                ));
            }
        } else {
            current.push(marked.ch);
            glob.push(marked.glob);
            backslash_separator.push(marked.backslash_separator);
        }
    }
    if !current.is_empty() {
        fields.push((current, glob, backslash_separator));
    }
    fields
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

/// Single-character special parameters, checked BEFORE the ordinary name
/// scan. This is the proven embedded contract, not the full Bash set:
///
/// - `$?` — the status of the most recent foreground pipeline.
/// - `$#` — `"0"`: no positional parameters can be passed to a Flint script.
/// - `$@` / `$*` — empty; the bare-word `$@` zero-argument form is handled
///   at the top of `expand_word`.
/// - `$1`..`$9` — empty, for the same reason.
/// - `$0`, `$$`, `$!`, `$-` — REFUSED: the shell's own name, process id,
///   last background job, and option flags model things Flint does not have.
/// - `$_` is deliberately NOT special here — it stays an ordinary variable
///   lookup, exactly as embedded treats it.
fn special_parameter(
    raw: &str,
    at: usize,
    status: &ExpansionStatus,
    word: &Word,
) -> Result<Option<(String, usize)>, FlintError> {
    let bytes = raw.as_bytes();
    let Some(&name) = bytes.get(at + 1) else {
        return Ok(None);
    };
    let value = special_parameter_value(name, status, || {
        FlintError::new(
            ErrorCode::UnsupportedConstruct,
            format!(
                "special parameter ${} (...); Flint does not model it",
                name as char
            ),
        )
        .at(word.span_at(at, 2))
    })?;
    Ok(value.map(|value| (value, 2)))
}

fn special_parameter_value(
    name: u8,
    status: &ExpansionStatus,
    refuse: impl FnOnce() -> FlintError,
) -> Result<Option<String>, FlintError> {
    Ok(match name {
        b'?' => Some(status.current.to_string()),
        b'#' => Some(String::from("0")),
        b'@' | b'*' => Some(String::new()),
        b'1'..=b'9' => Some(String::new()),
        b'0' => return Err(refuse()),
        b'$' => return Err(refuse()),
        b'!' => return Err(refuse()),
        b'-' => return Err(refuse()),
        _ => None,
    })
}

fn variable_or_arithmetic(
    raw: &str,
    start: usize,
    context: &mut ExpansionContext<'_>,
    status: &ExpansionStatus,
) -> Result<(String, usize), FlintError> {
    let b = raw.as_bytes();
    if raw[start..].starts_with("$((") {
        let (end, after) = arithmetic_span(raw, start)?;
        let value = Arithmetic::new(&raw[start + 3..end], context.variables)
            .eval()
            .map_err(|m| FlintError::new(ErrorCode::ArithmeticError, m))?;
        return Ok((value.to_string(), after - start));
    }
    if start + 1 >= b.len() {
        return Ok(("$".into(), 1));
    }
    if b[start + 1] == b'{' {
        let close = raw[start + 2..].find('}').ok_or_else(|| {
            FlintError::new(
                ErrorCode::InvalidExpansion,
                "unterminated parameter expansion",
            )
        })? + start
            + 2;
        let body = &raw[start + 2..close];
        // `${?}` is the same parameter as `$?` and must not reach the plain
        // name validation below. Single-character bodies route through the
        // special map, exactly as embedded's expand_parameter does.
        let mut body_chars = body.chars();
        if let (Some(only), None) = (body_chars.next(), body_chars.next()) {
            if only.is_ascii() {
                let value = special_parameter_value(
                    only as u8,
                    status,
                    || {
                        FlintError::new(
                            ErrorCode::UnsupportedConstruct,
                            format!(
                                "special parameter ${{{only}}} (...); Flint does not model it"
                            ),
                        )
                        .at(Span {
                            start,
                            end: close + 1,
                        })
                    },
                )?;
                if let Some(value) = value {
                    return Ok((value, close + 1 - start));
                }
            }
        }
        if let Some(name) = body.strip_prefix('#') {
            validate_name(name)?;
            let length = context
                .variables
                .get(name)
                .map(|value| value.chars().count())
                .unwrap_or(0);
            return Ok((length.to_string(), close + 1 - start));
        }
        let (name, operator, word) = if let Some((n, d)) = body.split_once(":-") {
            (n, Some(":-"), Some(d))
        } else if let Some((n, d)) = body.split_once(":=") {
            (n, Some(":="), Some(d))
        } else if let Some((n, d)) = body.split_once(":+") {
            (n, Some(":+"), Some(d))
        } else {
            (body, None, None)
        };
        if body.contains(['%', '#', '/']) {
            return Err(
                FlintError::new(
                    ErrorCode::UnsupportedConstruct,
                    "advanced parameter pattern expansion",
                )
                .construct("braced-affix"),
            );
        }
        validate_name(name)?;
        let current = context.variables.get(name).cloned().unwrap_or_default();
        let value = match operator {
            Some(":-") => {
                if current.is_empty() {
                    word.unwrap_or("").to_string()
                } else {
                    current
                }
            }
            Some(":=") => {
                if current.is_empty() {
                    let value = word.unwrap_or("").to_string();
                    context.variables.insert(name.to_string(), value.clone());
                    value
                } else {
                    current
                }
            }
            Some(":+") => {
                if current.is_empty() {
                    String::new()
                } else {
                    word.unwrap_or("").to_string()
                }
            }
            None => current,
            _ => unreachable!(),
        };
        return Ok((value, close + 1 - start));
    }
    let mut end = start + 1;
    while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
        end += 1;
    }
    if end == start + 1 {
        return Ok(("$".into(), 1));
    }
    let name = &raw[start + 1..end];
    validate_name(name)?;
    Ok((
        context.variables.get(name).cloned().unwrap_or_default(),
        end - start,
    ))
}

fn arithmetic_span(raw: &str, start: usize) -> Result<(usize, usize), FlintError> {
    let bytes = raw.as_bytes();
    let mut depth = 0usize;
    let mut index = start + 3;
    while index < bytes.len() {
        match bytes[index] {
            b'(' => {
                depth += 1;
                index += 1;
            }
            b')' if depth > 0 => {
                depth -= 1;
                index += 1;
            }
            b')' if bytes.get(index + 1) == Some(&b')') => {
                return Ok((index, index + 2));
            }
            _ => index += 1,
        }
    }
    Err(FlintError::new(
        ErrorCode::InvalidExpansion,
        "unterminated arithmetic expansion",
    ))
}

fn validate_name(name: &str) -> Result<(), FlintError> {
    if name.is_empty()
        || name.as_bytes()[0].is_ascii_digit()
        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        Err(FlintError::new(
            ErrorCode::InvalidExpansion,
            "invalid variable name",
        ))
    } else {
        Ok(())
    }
}

struct Arithmetic<'a> {
    input: &'a [u8],
    pos: usize,
    variables: &'a BTreeMap<String, String>,
}
impl<'a> Arithmetic<'a> {
    fn new(input: &'a str, variables: &'a BTreeMap<String, String>) -> Self {
        Self {
            input: input.as_bytes(),
            pos: 0,
            variables,
        }
    }
    fn eval(mut self) -> Result<i64, String> {
        let v = self.expr()?;
        self.ws();
        if self.pos == self.input.len() {
            Ok(v)
        } else {
            Err("invalid arithmetic expression".into())
        }
    }
    fn ws(&mut self) {
        while self.pos < self.input.len() && self.input[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }
    fn expr(&mut self) -> Result<i64, String> {
        let mut v = self.term()?;
        loop {
            self.ws();
            if self.take(b'+') {
                v = v.checked_add(self.term()?).ok_or("arithmetic overflow")?;
            } else if self.take(b'-') {
                v = v.checked_sub(self.term()?).ok_or("arithmetic overflow")?;
            } else {
                return Ok(v);
            }
        }
    }
    fn term(&mut self) -> Result<i64, String> {
        let mut v = self.factor()?;
        loop {
            self.ws();
            if self.take(b'*') {
                v = v.checked_mul(self.factor()?).ok_or("arithmetic overflow")?;
            } else if self.take(b'/') {
                let d = self.factor()?;
                if d == 0 {
                    return Err("division by zero".into());
                }
                v = v.checked_div(d).ok_or("arithmetic overflow")?;
            } else if self.take(b'%') {
                let d = self.factor()?;
                if d == 0 {
                    return Err("division by zero".into());
                }
                v = v.checked_rem(d).ok_or("arithmetic overflow")?;
            } else {
                return Ok(v);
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
                .ok_or("arithmetic overflow".into());
        }
        if self.take(b'(') {
            let v = self.expr()?;
            self.ws();
            if !self.take(b')') {
                return Err("missing closing parenthesis".into());
            }
            return Ok(v);
        }
        let start = self.pos;
        while self.pos < self.input.len() && self.input[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if start != self.pos {
            return std::str::from_utf8(&self.input[start..self.pos])
                .unwrap()
                .parse()
                .map_err(|_| "arithmetic overflow".into());
        }
        if self
            .input
            .get(self.pos)
            .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
        {
            let start = self.pos;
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
                .variables
                .get(name)
                .and_then(|value| value.parse::<i64>().ok())
                .ok_or_else(|| format!("unsupported arithmetic expression: {name}"));
        }
        Err("expected integer".into())
    }
    fn take(&mut self, c: u8) -> bool {
        if self.pos < self.input.len() && self.input[self.pos] == c {
            self.pos += 1;
            true
        } else {
            false
        }
    }
}
