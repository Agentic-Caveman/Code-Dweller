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

pub fn expand_word(
    raw: &str,
    cwd: &Path,
    env: &mut BTreeMap<String, String>,
    io: &FlintIo,
    status: &mut ExpansionStatus,
    mut command_substitute: impl FnMut(&str) -> Result<(String, i32), FlintError>,
) -> Result<Vec<String>, FlintError> {
    // `"$@"` with no positional parameters expands to ZERO words, where `"$*"`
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
        return Ok(Vec::new());
    }
    let chars = raw.chars().collect::<Vec<_>>();
    // WS-E spec'd divergence: an unquoted word starting with a Windows drive
    // prefix (`E:\`) treats backslashes as literal path separators, not
    // escapes. Quoted words keep exact POSIX semantics.
    let windows_drive_word = chars.len() >= 3
        && chars[0].is_ascii_alphabetic()
        && chars[1] == ':'
        && chars[2] == '\\';
    let mut out = Vec::<MarkedChar>::new();
    let mut index = 0usize;
    let mut quote: Option<char> = None;
    let mut saw_quoted_fragment = false;
    let mut saw_empty_tilde = false;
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
            // POSIX: inside a double-quoted word a single quote is an ordinary
            // character. Opening a single quote here instead overwrote the open
            // double quote, so every `'` in a double-quoted payload flipped the
            // quote state — the closing `"` was then consumed as literal text
            // and the word ended with a quote still open, reported as
            // "unterminated quote". Any command carrying a quoted string inside
            // a quoted string was rejected: `python -c "print('x')"`,
            // `awk "{print \$1}"` with quoted fields, `sh -c "echo 'y'"`.
            if quote == Some('"') {
                push_text(&mut out, "'", false, false);
            } else {
                saw_quoted_fragment = true;
                quote = Some('\'');
            }
            index += 1;
            continue;
        }
        if ch == '"' {
            if quote.is_none() {
                saw_quoted_fragment = true;
            }
            quote = if quote == Some('"') { None } else { Some('"') };
            index += 1;
            continue;
        }
        let quoted = quote == Some('"');
        if ch == '\\' {
            if !quoted && windows_drive_word {
                push_text(&mut out, "\\", false, false);
                index += 1;
                continue;
            }
            match chars.get(index + 1).copied() {
                // POSIX double quotes: backslash is special only before these.
                Some(next) if quoted && !matches!(next, '$' | '`' | '"' | '\\') => {
                    push_text(&mut out, "\\", false, false);
                    push_text(&mut out, &next.to_string(), false, false);
                    index += 2;
                }
                Some(next) => {
                    push_text_with_separator(&mut out, &next.to_string(), false, false, next != '\\');
                    index += 2;
                }
                None => index += 1,
            }
            continue;
        }
        let tilde_boundary = match chars.get(index + 1) {
            None => true,
            Some(next) => matches!(*next, '/' | '\\'),
        };
        if ch == '~' && index == 0 && quote.is_none() && tilde_boundary {
            let home = env
                .get("HOME")
                .or_else(|| env.get("USERPROFILE"))
                .map(String::as_str)
                .unwrap_or("~");
            saw_empty_tilde |= home.is_empty();
            push_text(&mut out, home, false, false);
            index += 1;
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
                    let (output, substitution_status) = command_substitute(&body)?;
                    // The substitution has now completed, so `$?` after this
                    // point in the command reports ITS status.
                    status.current = substitution_status;
                    status.last_substitution = Some(substitution_status);
                    let value = output.trim_end_matches(['\r', '\n']).to_string();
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
                let value = expand_parameter(&expression, env, status.current)?;
                push_text(&mut out, &value, !quoted, !quoted);
                index = end + 1;
                continue;
            }
            // Special parameters, checked BEFORE the ordinary name scan.
            //
            // The scan accepts `[A-Za-z0-9_]`, so punctuation parameters fell
            // straight past it and reached the literal push below — `echo "$?"`
            // emitted the two characters `$?`. Digits went the other way: they
            // ARE alphanumeric, so `$1` became an environment lookup of a
            // variable named "1" and produced empty by accident.
            if let Some(next) = chars.get(index + 1).copied() {
                if let Some(value) = special_parameter(next, status.current)? {
                    push_text(&mut out, &value, !quoted, !quoted);
                    index += 2;
                    continue;
                }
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
        push_text(&mut out, &ch.to_string(), quote.is_none(), !quoted);
        index += 1;
    }
    if quote.is_some() {
        return Err(FlintError::parse("unterminated quote", raw.len()));
    }

    let mut fields = split_fields(&out);
    if fields.is_empty() && (saw_quoted_fragment || saw_empty_tilde) {
        fields.push((String::new(), Vec::new(), Vec::new()));
    }
    let mut expanded = Vec::new();
    for (field, glob_mask, backslash_separator_mask) in fields {
        let glob_allowed = has_active_glob(&field, &glob_mask);
        let escaped_windows_separator = cfg!(windows)
            && field
                .chars()
                .zip(&backslash_separator_mask)
                .any(|(character, is_separator)| character == '\\' && !is_separator);
        if glob_allowed && has_glob_meta(&field) && !escaped_windows_separator {
            let absolute_pattern = Path::new(&field).is_absolute();
            let absolute = resolve_path(cwd, &field);
            let base = glob_base(&absolute);
            io.authorize_tree(EffectKind::Read, &base);
            let matches = io.glob_with_mask(cwd, &field, &glob_mask)?;
            if matches.is_empty() {
                expanded.push(field);
            } else {
                expanded.extend(matches.into_iter().map(|path| {
                    shell_glob_result(&field, &glob_mask, cwd, &path, absolute_pattern)
                }));
            }
        } else {
            expanded.push(field);
        }
    }
    Ok(expanded)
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

fn expand_parameter(
    expression: &str,
    env: &mut BTreeMap<String, String>,
    status: i32,
) -> Result<String, FlintError> {
    // `${?}` is the same parameter as `$?` and must not reach the plain
    // environment lookup at the bottom of this function, which was returning
    // empty for it.
    let mut chars = expression.chars();
    if let (Some(only), None) = (chars.next(), chars.next()) {
        if let Some(value) = special_parameter(only, status)? {
            return Ok(value);
        }
    }
    if let Some(name) = expression.strip_prefix('#') {
        validate_variable_name(name)?;
        return Ok(env.get(name).map(|value| value.chars().count()).unwrap_or(0).to_string());
    }
    for operator in [":-", ":=", ":+"] {
        if let Some((name, value)) = expression.split_once(operator) {
            validate_variable_name(name)?;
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
    validate_variable_name(expression)?;
    Ok(env.get(expression).cloned().unwrap_or_default())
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

fn shell_glob_result(
    pattern: &str,
    mask: &[bool],
    cwd: &Path,
    path: &Path,
    absolute_pattern: bool,
) -> String {
    let prefix_end = if cfg!(windows) {
        pattern.rfind(['/', '\\'])
    } else {
        pattern.rfind('/')
    }
    .map_or(0, |index| index + 1);
    let prefix = &pattern[..prefix_end];
    let has_wildcard_parent = prefix
        .chars()
        .zip(mask)
        .any(|(character, active)| *active && matches!(character, '*' | '?' | '['));
    if has_wildcard_parent {
        return if absolute_pattern {
            shell_pathname(path)
        } else {
            shell_pathname(path.strip_prefix(cwd).unwrap_or(path))
        };
    }
    let prefix = if cfg!(windows) {
        prefix.replace('\\', "/")
    } else {
        prefix.to_string()
    };
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    format!("{prefix}{name}")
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
            assert_eq!(expand("$X", value), vec!["a", "b"], "Unicode whitespace value: {value:?}");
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
        for raw in ["${0}", "${-}", "${X/Y}"] {
            assert_eq!(
                expand(raw, &mut env).unwrap_err().code,
                FlintErrorCode::UnsupportedConstruct,
                "raw={raw}"
            );
        }

        for raw in [
            "${1X}",
            "${X-Y}",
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

        for raw in ["${1X:=value}", "${X-Y:=value}", "${:=value}"] {
            let before = env.clone();
            let error = expand(raw, &mut env).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::ExpansionFailed, "raw={raw}");
            assert_eq!(env, before, "invalid := mutated state: {raw}");
        }

        assert_eq!(expand("'${1X}'", &mut env).unwrap(), vec!["${1X}"]);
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
