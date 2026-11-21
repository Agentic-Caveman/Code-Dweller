//! C57/C58: the owned `sed` and `awk` language subsets, pinned by Code
//! Dweller's executed receipt (62 rows, 57 MATCH / 5 observed-authoritative
//! deltas; receipt sha256 6a32c01f..., preserved ST-side at
//! the_cave/convergence_reference/c57_c58/).
//!
//! These are languages, not option sets: the accepted grammar is exactly the
//! executed boundary, and everything outside it refuses with the reference
//! wording. Plans are produced once, before authorization; execution consumes
//! them and touches only the declared effects.

use flint_core::{ErrorCode, FlintError};

fn unsupported(message: String) -> FlintError {
    FlintError::new(ErrorCode::UnsupportedConstruct, message)
}

// ---------------------------------------------------------------------------
// sed
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SedAtom {
    Line(usize),
    Last,
    Regex(String),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SedAddress {
    Atom(SedAtom),
    Range(SedAtom, SedAtom),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SedCommand {
    /// `s/PAT/REP/[flags]` with the delimiter already unescaped.
    Substitute { pattern: String, replacement: String, global: bool, ignore_case: bool },
    Print,
    Delete,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SedClause {
    pub address: Option<SedAddress>,
    pub command: SedCommand,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SedPlan {
    pub quiet: bool,
    pub in_place: bool,
    /// `-i.bak`-style backup suffix (empty when none).
    pub backup_suffix: String,
    pub clauses: Vec<SedClause>,
}

fn sed_error(detail: &str) -> FlintError {
    unsupported(format!("Flint does not support sed {detail}; rewrite using the supported batch-shell subset"))
}

fn parse_sed_atom(text: &str, pos: &mut usize) -> Result<SedAtom, FlintError> {
    let bytes = text.as_bytes();
    match bytes[*pos] {
        b'$' => {
            *pos += 1;
            Ok(SedAtom::Last)
        }
        b'0'..=b'9' => {
            let start = *pos;
            while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
                *pos += 1;
            }
            let value: usize = text[start..*pos].parse().map_err(|_| sed_error("line address"))?;
            if value == 0 {
                return Err(sed_error("line address 0"));
            }
            Ok(SedAtom::Line(value))
        }
        b'/' => {
            *pos += 1;
            let start = *pos;
            while *pos < bytes.len() && bytes[*pos] != b'/' {
                *pos += 1;
            }
            if *pos >= bytes.len() {
                return Err(sed_error("unterminated /regex/ address"));
            }
            let pattern = text[start..*pos].to_string();
            *pos += 1;
            Ok(SedAtom::Regex(pattern))
        }
        _ => Err(sed_error("address")),
    }
}

fn parse_sed_address(text: &str, pos: &mut usize) -> Result<Option<SedAddress>, FlintError> {
    let bytes = text.as_bytes();
    if *pos >= bytes.len() || !matches!(bytes[*pos], b'0'..=b'9' | b'$' | b'/') {
        return Ok(None);
    }
    let first = parse_sed_atom(text, pos)?;
    if *pos < bytes.len() && bytes[*pos] == b',' {
        *pos += 1;
        if *pos >= bytes.len() {
            return Err(sed_error("range address"));
        }
        let second = parse_sed_atom(text, pos)?;
        return Ok(Some(SedAddress::Range(first, second)));
    }
    Ok(Some(SedAddress::Atom(first)))
}

/// Parse an `s` command whose delimiter follows; unescape the delimiter
/// inside pattern and replacement.
fn parse_sed_substitute(text: &str, pos: &mut usize) -> Result<SedCommand, FlintError> {
    let bytes = text.as_bytes();
    let delim = bytes[*pos];
    *pos += 1;
    // Two delimiter-terminated parts (pattern, replacement); the flags then
    // run to `;` or end-of-program — the executed `s/one/1/;s/two/2/` row
    // separates two s commands with `;` after the closing delimiter.
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    while *pos < bytes.len() && parts.len() < 2 {
        let byte = bytes[*pos];
        if byte == b'\\' && *pos + 1 < bytes.len() {
            let next = bytes[*pos + 1];
            if next == delim {
                current.push(delim as char);
            } else {
                current.push(byte as char);
                current.push(next as char);
            }
            *pos += 2;
            continue;
        }
        if byte == delim {
            parts.push(std::mem::take(&mut current));
            *pos += 1;
            continue;
        }
        // Copy one full UTF-8 char.
        let ch = text[*pos..].chars().next().expect("non-empty remainder");
        current.push(ch);
        *pos += ch.len_utf8();
    }
    if parts.len() < 2 {
        return Err(sed_error("unterminated s/// command"));
    }
    let mut current = String::new();
    while *pos < bytes.len() && bytes[*pos] != b';' {
        let ch = text[*pos..].chars().next().expect("non-empty remainder");
        current.push(ch);
        *pos += ch.len_utf8();
    }
    let mut global = false;
    let mut ignore_case = false;
    for flag in current.chars() {
        match flag {
            'g' => global = true,
            'I' => ignore_case = true,
            other => {
                return Err(unsupported(format!(
                    "Flint does not support sed s/// flag '{other}'; rewrite using the supported batch-shell subset"
                )))
            }
        }
    }
    // Backreferences are refused with the offending sequence embedded.
    for part in [&parts[0], &parts[1]] {
        let bytes = part.as_bytes();
        for index in 0..bytes.len().saturating_sub(1) {
            if bytes[index] == b'\\' && bytes[index + 1].is_ascii_digit() {
                return Err(unsupported(format!(
                    "Flint does not support sed backreference (no backreference support): \\{}; rewrite using the supported batch-shell subset",
                    bytes[index + 1] as char
                )));
            }
        }
    }
    Ok(SedCommand::Substitute { pattern: parts[0].clone(), replacement: parts[1].clone(), global, ignore_case })
}

fn parse_sed_command(text: &str, pos: &mut usize) -> Result<SedCommand, FlintError> {
    match text.as_bytes()[*pos] {
        b's' => {
            *pos += 1;
            parse_sed_substitute(text, pos)
        }
        b'p' => {
            *pos += 1;
            Ok(SedCommand::Print)
        }
        b'd' => {
            *pos += 1;
            Ok(SedCommand::Delete)
        }
        _ => Err(unsupported(
            "Flint does not support this sed expression; rewrite using the supported batch-shell subset".to_string(),
        )),
    }
}

pub(crate) fn parse_sed_clauses(program: &str) -> Result<Vec<SedClause>, FlintError> {
    let mut clauses = Vec::new();
    let mut pos = 0usize;
    let bytes = program.as_bytes();
    while pos < bytes.len() {
        if bytes[pos] == b';' || bytes[pos] == b' ' {
            pos += 1;
            continue;
        }
        let address = parse_sed_address(program, &mut pos)?;
        let command = parse_sed_command(program, &mut pos)?;
        clauses.push(SedClause { address, command });
    }
    Ok(clauses)
}

/// The executed reference refuses a `p` clause without `-n` (auto-print
/// would emit matched lines twice) and refuses a command list that mixes
/// selection with substitution even under `-n`.
pub(crate) fn validate_sed_clauses(clauses: &[SedClause], quiet: bool) -> Result<(), FlintError> {
    let has_print = clauses.iter().any(|c| c.command == SedCommand::Print);
    let has_substitute = clauses.iter().any(|c| matches!(c.command, SedCommand::Substitute { .. }));
    if has_print && has_substitute {
        return Err(unsupported(
            "Flint does not support this sed expression; rewrite using the supported batch-shell subset".to_string(),
        ));
    }
    if has_print && !quiet {
        if clauses.len() > 1 {
            return Err(unsupported(
                "Flint does not support sed multi-clause selection without -n (the reference also auto-prints); rewrite using the supported batch-shell subset".to_string(),
            ));
        }
        return Err(unsupported(
            "Flint does not support sed N,Mp without -n (the reference prints matched lines twice); rewrite using the supported batch-shell subset".to_string(),
        ));
    }
    Ok(())
}

/// awk patterns compile as written (standard regex semantics).
fn regex_matches(pattern: &str, text: &str, ignore_case: bool) -> bool {
    let mut builder = regex::RegexBuilder::new(pattern);
    builder.case_insensitive(ignore_case);
    match builder.build() {
        Ok(re) => re.is_match(text),
        Err(_) => false,
    }
}

/// sed patterns are LITERAL: the executed `s|a\\|b|X|` row replaced the whole
/// `a|b` text and `/pub(crate)/` matched the literal parentheses, so the
/// pattern is escaped before it compiles.
fn sed_regex_matches(pattern: &str, text: &str, ignore_case: bool) -> bool {
    regex_matches(&regex::escape(pattern), text, ignore_case)
}

fn atom_matches(atom: &SedAtom, line_number: usize, total_lines: usize, line: &str) -> bool {
    match atom {
        SedAtom::Line(value) => *value == line_number,
        SedAtom::Last => line_number == total_lines,
        SedAtom::Regex(pattern) => sed_regex_matches(pattern, line, false),
    }
}

/// Whether a range address includes this line, given and updating the
/// clause's active state. GNU semantics: the range activates on the line
/// where the start matches and stays active through the line where the end
/// matches (inclusive). A numeric range whose end is smaller than its start
/// matches only its start line.
fn range_matches(
    start: &SedAtom,
    end: &SedAtom,
    state: &mut bool,
    line_number: usize,
    total_lines: usize,
    line: &str,
) -> bool {
    if let (SedAtom::Line(s), SedAtom::Line(e)) = (start, end) {
        if s > e {
            return *s == line_number;
        }
        return (*s..=*e).contains(&line_number);
    }
    let start_now = atom_matches(start, line_number, total_lines, line);
    let end_now = atom_matches(end, line_number, total_lines, line);
    if *state {
        if end_now {
            *state = false;
        }
        return true;
    }
    if start_now {
        *state = !end_now;
        return true;
    }
    false
}

/// Apply the substitution with the executed reference's flag semantics.
/// The replacement is literal (no backreference support — that form refuses
/// before execution).
fn sed_substitute(pattern: &str, replacement: &str, global: bool, ignore_case: bool, line: &str) -> String {
    let escaped = regex::escape(pattern);
    let mut builder = regex::RegexBuilder::new(escaped.as_ref());
    builder.case_insensitive(ignore_case);
    let Ok(re) = builder.build() else {
        return line.to_string();
    };
    if global {
        re.replace_all(line, regex::NoExpand(replacement)).into_owned()
    } else {
        re.replace(line, regex::NoExpand(replacement)).into_owned()
    }
}

/// Run the sed clauses over `input` (split on \n; a trailing empty segment
/// from a final newline is not a line).
pub(crate) fn run_sed(plan: &SedPlan, input: &str) -> String {
    let mut lines: Vec<&str> = input.split('\n').collect();
    if lines.last().is_some_and(|last| last.is_empty()) {
        lines.pop();
    }
    let total = lines.len();
    let mut output = String::new();
    let mut range_states: Vec<bool> = vec![false; plan.clauses.len()];
    for (index, line) in lines.iter().enumerate() {
        let line_number = index + 1;
        let mut text = (*line).to_string();
        let mut deleted = false;
        let mut printed_here = false;
        for (ci, clause) in plan.clauses.iter().enumerate() {
            let selected = match &clause.address {
                None => true,
                Some(SedAddress::Atom(atom)) => atom_matches(atom, line_number, total, &text),
                Some(SedAddress::Range(start, end)) => {
                    range_matches(start, end, &mut range_states[ci], line_number, total, &text)
                }
            };
            if !selected {
                continue;
            }
            match &clause.command {
                SedCommand::Delete => {
                    deleted = true;
                    break;
                }
                SedCommand::Print => {
                    // Only reachable under -n (validated); each matching p
                    // clause prints the line separately.
                    output.push_str(&text);
                    output.push('\n');
                    printed_here = true;
                }
                SedCommand::Substitute { pattern, replacement, global, ignore_case } => {
                    text = sed_substitute(pattern, replacement, *global, *ignore_case, &text);
                }
            }
        }
        if deleted {
            continue;
        }
        if !plan.quiet && !printed_here {
            output.push_str(&text);
            output.push('\n');
        }
    }
    output
}
// ---------------------------------------------------------------------------
// awk
// ---------------------------------------------------------------------------

/// A runtime value: numbers format without a decimal point when integral.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AwkValue {
    Num(f64),
    Str(String),
}

impl AwkValue {
    fn numeric(&self) -> f64 {
        match self {
            AwkValue::Num(value) => *value,
            AwkValue::Str(text) => text.trim().parse::<f64>().unwrap_or(0.0),
        }
    }

    fn text(&self) -> String {
        match self {
            AwkValue::Num(value) => format_number(*value),
            AwkValue::Str(text) => text.clone(),
        }
    }

    fn truthy(&self) -> bool {
        match self {
            AwkValue::Num(value) => *value != 0.0,
            AwkValue::Str(text) => !text.is_empty(),
        }
    }
}

fn format_number(value: f64) -> String {
    if value.fract() == 0.0 && value.is_finite() && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// One awk rule: BEGIN/END blocks or a per-record pattern with an optional
/// action (None means the default action: print the record).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AwkRule {
    Begin(Vec<AwkStmt>),
    End(Vec<AwkStmt>),
    PerRecord { pattern: Option<AwkExpr>, action: Option<Vec<AwkStmt>> },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AwkStmt {
    Print(Vec<AwkExpr>),
    AssignAdd(String, AwkExpr),
    Increment(String),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AwkExpr {
    Field(usize),
    Nr,
    Nf,
    Filename,
    Num(f64),
    Str(String),
    Var(String),
    Add(Box<AwkExpr>, Box<AwkExpr>),
    Sub(Box<AwkExpr>, Box<AwkExpr>),
    Mul(Box<AwkExpr>, Box<AwkExpr>),
    Div(Box<AwkExpr>, Box<AwkExpr>),
    Concat(Box<AwkExpr>, Box<AwkExpr>),
    Equal(Box<AwkExpr>, Box<AwkExpr>),
    NotEqual(Box<AwkExpr>, Box<AwkExpr>),
    Less(Box<AwkExpr>, Box<AwkExpr>),
    Greater(Box<AwkExpr>, Box<AwkExpr>),
    LessEqual(Box<AwkExpr>, Box<AwkExpr>),
    GreaterEqual(Box<AwkExpr>, Box<AwkExpr>),
    And(Box<AwkExpr>, Box<AwkExpr>),
    Or(Box<AwkExpr>, Box<AwkExpr>),
    Match(String),
    Negate(Box<AwkExpr>),
}

/// The record context an expression evaluates against.
pub(crate) struct AwkRecord<'a> {
    pub line: &'a str,
    pub fields: Vec<String>,
    pub nr: usize,
    pub filename: &'a str,
}

fn awk_unsupported(program: &str) -> FlintError {
    unsupported(format!(
        "Flint does not support awk program '{program}'; supported: numeric line ranges; per-record patterns and print actions; or stateful rule lists with BEGIN/END, scalar assignment, arithmetic, comparisons, concatenation, and printing; rewrite using the supported batch-shell subset"
    ))
}

fn contains_word(text: &str, word: &str) -> bool {
    let bytes = text.as_bytes();
    let pattern = word.as_bytes();
    if pattern.is_empty() {
        return false;
    }
    let mut start = 0usize;
    while let Some(found) = text[start..].find(word) {
        let at = start + found;
        let before_ok = at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_');
        let after = at + pattern.len();
        let after_ok = after >= bytes.len() || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_');
        if before_ok && after_ok {
            return true;
        }
        start = at + 1;
    }
    false
}

/// Tokenizer for the supported awk subset. Function words outside the subset
/// refuse outright; comparison operators tokenize and the parser decides
/// their meaning by context (a `>` inside a print argument list is
/// redirection and refuses there).
fn awk_tokens(program: &str) -> Result<Vec<String>, FlintError> {
    for word in [
        "printf", "substr", "getline", "split", "length", "index", "sprintf", "system", "exit",
        "next", "delete", "while", "for", "if", "else", "do", "match", "sub", "gsub", "tolower",
        "toupper",
    ] {
        if contains_word(program, word) {
            return Err(awk_unsupported(program));
        }
    }
    let mut tokens = Vec::new();
    let bytes = program.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let byte = bytes[pos];
        match byte {
            b' ' | b'\t' | b'\n' | b'\r' => pos += 1,
            b'{' | b'}' | b'(' | b')' | b',' | b';' | b'+' | b'-' | b'*' | b'>' | b'<' => {
                if byte == b'+' && pos + 1 < bytes.len() && bytes[pos + 1] == b'+' {
                    tokens.push("++".into());
                    pos += 2;
                } else if byte == b'+' && pos + 1 < bytes.len() && bytes[pos + 1] == b'=' {
                    tokens.push("+=".into());
                    pos += 2;
                } else if (byte == b'>' || byte == b'<' || byte == b'=' || byte == b'!')
                    && pos + 1 < bytes.len()
                    && bytes[pos + 1] == b'='
                {
                    tokens.push(format!("{}=", byte as char));
                    pos += 2;
                } else {
                    tokens.push((byte as char).to_string());
                    pos += 1;
                }
            }
            b'=' => {
                if pos + 1 < bytes.len() && bytes[pos + 1] == b'=' {
                    tokens.push("==".into());
                    pos += 2;
                } else {
                    // A bare assignment is not in the supported subset (only
                    // += and ++ are pinned).
                    return Err(awk_unsupported(program));
                }
            }
            b'!' => {
                if pos + 1 < bytes.len() && bytes[pos + 1] == b'=' {
                    tokens.push("!=".into());
                    pos += 2;
                } else {
                    tokens.push("!".into());
                    pos += 1;
                }
            }
            b'&' => {
                if pos + 1 < bytes.len() && bytes[pos + 1] == b'&' {
                    tokens.push("&&".into());
                    pos += 2;
                } else {
                    return Err(awk_unsupported(program));
                }
            }
            b'|' => return Err(awk_unsupported(program)),
            b'"' => {
                pos += 1;
                let start = pos;
                while pos < bytes.len() && bytes[pos] != b'"' {
                    pos += 1;
                }
                if pos >= bytes.len() {
                    return Err(awk_unsupported(program));
                }
                tokens.push(format!("\"{}\"", &program[start..pos]));
                pos += 1;
            }
            b'/' => {
                pos += 1;
                let start = pos;
                while pos < bytes.len() && bytes[pos] != b'/' {
                    pos += 1;
                }
                if pos >= bytes.len() {
                    return Err(awk_unsupported(program));
                }
                tokens.push(format!("/{}/", &program[start..pos]));
                pos += 1;
            }
            b'$' => {
                tokens.push("$".into());
                pos += 1;
            }
            b'0'..=b'9' => {
                let start = pos;
                while pos < bytes.len() && (bytes[pos].is_ascii_digit() || bytes[pos] == b'.') {
                    pos += 1;
                }
                tokens.push(program[start..pos].to_string());
            }
            _ => {
                if byte.is_ascii_alphabetic() || byte == b'_' {
                    let start = pos;
                    while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                        pos += 1;
                    }
                    tokens.push(program[start..pos].to_string());
                } else {
                    return Err(awk_unsupported(program));
                }
            }
        }
    }
    Ok(tokens)
}

struct AwkParser {
    tokens: Vec<String>,
    pos: usize,
    program: String,
}

impl AwkParser {
    fn peek(&self) -> Option<&String> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<String> {
        let token = self.tokens.get(self.pos).cloned();
        if token.is_some() {
            self.pos += 1;
        }
        token
    }

    fn expect(&mut self, token: &str) -> Result<(), FlintError> {
        if self.next().as_deref() == Some(token) {
            Ok(())
        } else {
            Err(awk_unsupported(&self.program))
        }
    }

    fn parse_program(&mut self) -> Result<Vec<AwkRule>, FlintError> {
        let mut rules = Vec::new();
        while self.pos < self.tokens.len() {
            // Rule separator tokens between rules.
            match self.peek().map(String::as_str) {
                Some(";") => {
                    self.pos += 1;
                    continue;
                }
                Some("BEGIN") => {
                    self.pos += 1;
                    let stmts = self.parse_block()?;
                    rules.push(AwkRule::Begin(stmts));
                }
                Some("END") => {
                    self.pos += 1;
                    let stmts = self.parse_block()?;
                    rules.push(AwkRule::End(stmts));
                }
                Some("{") => {
                    let stmts = self.parse_block()?;
                    rules.push(AwkRule::PerRecord { pattern: None, action: Some(stmts) });
                }
                _ => {
                    let pattern = self.parse_pattern()?;
                    // A comma at pattern level is a range pattern: refused.
                    if self.peek().map(String::as_str) == Some(",") {
                        return Err(awk_unsupported(&self.program));
                    }
                    let action = if self.peek().map(String::as_str) == Some("{") {
                        Some(self.parse_block()?)
                    } else {
                        None
                    };
                    rules.push(AwkRule::PerRecord { pattern: Some(pattern), action });
                }
            }
        }
        Ok(rules)
    }

    fn parse_block(&mut self) -> Result<Vec<AwkStmt>, FlintError> {
        self.expect("{")?;
        let mut stmts = Vec::new();
        loop {
            match self.peek().map(String::as_str) {
                Some("}") => {
                    self.pos += 1;
                    return Ok(stmts);
                }
                Some(";") => {
                    self.pos += 1;
                }
                _ => {
                    stmts.push(self.parse_stmt()?);
                }
            }
        }
    }

    fn parse_stmt(&mut self) -> Result<AwkStmt, FlintError> {
        match self.peek().map(String::as_str) {
            Some("print") => {
                self.pos += 1;
                let mut args = Vec::new();
                if self.peek().is_some() && !matches!(self.peek().map(String::as_str), Some(";") | Some("}")) {
                    args.push(self.parse_concat()?);
                    while self.peek().map(String::as_str) == Some(",") {
                        self.pos += 1;
                        // A `>` after a comma (or anywhere in print args) is
                        // output redirection: refused.
                        if self.peek().map(String::as_str) == Some(">") {
                            return Err(awk_unsupported(&self.program));
                        }
                        args.push(self.parse_concat()?);
                    }
                }
                // Redirection after the argument list.
                if self.peek().map(String::as_str) == Some(">") {
                    return Err(awk_unsupported(&self.program));
                }
                Ok(AwkStmt::Print(args))
            }
            _ => {
                // Scalar assignment forms: `var += expr` and `var ++`.
                let name = self.next().ok_or_else(|| awk_unsupported(&self.program))?;
                if name.contains('"') || name.starts_with('/') || name == "$" {
                    return Err(awk_unsupported(&self.program));
                }
                match self.next().as_deref() {
                    Some("+=") => {
                        let value = self.parse_concat()?;
                        Ok(AwkStmt::AssignAdd(name, value))
                    }
                    Some("++") => Ok(AwkStmt::Increment(name)),
                    _ => Err(awk_unsupported(&self.program)),
                }
            }
        }
    }

    fn parse_pattern(&mut self) -> Result<AwkExpr, FlintError> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<AwkExpr, FlintError> {
        let mut left = self.parse_and()?;
        while self.peek().map(String::as_str) == Some("||") {
            self.pos += 1;
            let right = self.parse_and()?;
            left = AwkExpr::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<AwkExpr, FlintError> {
        let mut left = self.parse_comparison()?;
        while self.peek().map(String::as_str) == Some("&&") {
            self.pos += 1;
            let right = self.parse_comparison()?;
            left = AwkExpr::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_comparison(&mut self) -> Result<AwkExpr, FlintError> {
        let left = self.parse_concat()?;
        let op = self.peek().map(String::as_str).unwrap_or("");
        let construct = match op {
            "==" => AwkExpr::Equal,
            "!=" => AwkExpr::NotEqual,
            "<" => AwkExpr::Less,
            ">" => AwkExpr::Greater,
            "<=" => AwkExpr::LessEqual,
            ">=" => AwkExpr::GreaterEqual,
            _ => return Ok(left),
        };
        self.pos += 1;
        let right = self.parse_concat()?;
        Ok(construct(Box::new(left), Box::new(right)))
    }

    /// Concatenation: juxtaposed primaries join. Binds tighter than
    /// comparisons, looser than arithmetic.
    fn parse_concat(&mut self) -> Result<AwkExpr, FlintError> {
        let mut left = self.parse_additive()?;
        loop {
            match self.peek().map(String::as_str) {
                Some(";") | Some("}") | Some(",") | Some(")") | None => break,
                Some("==") | Some("!=") | Some("<") | Some(">") | Some("<=") | Some(">=") | Some("&&") | Some("||") => break,
                _ => {
                    let right = self.parse_additive()?;
                    left = AwkExpr::Concat(Box::new(left), Box::new(right));
                }
            }
        }
        Ok(left)
    }

    fn parse_additive(&mut self) -> Result<AwkExpr, FlintError> {
        let mut left = self.parse_multiplicative()?;
        loop {
            match self.peek().map(String::as_str) {
                Some("+") => {
                    self.pos += 1;
                    let right = self.parse_multiplicative()?;
                    left = AwkExpr::Add(Box::new(left), Box::new(right));
                }
                Some("-") => {
                    self.pos += 1;
                    let right = self.parse_multiplicative()?;
                    left = AwkExpr::Sub(Box::new(left), Box::new(right));
                }
                _ => return Ok(left),
            }
        }
    }

    fn parse_multiplicative(&mut self) -> Result<AwkExpr, FlintError> {
        let mut left = self.parse_unary()?;
        loop {
            match self.peek().map(String::as_str) {
                Some("*") => {
                    self.pos += 1;
                    let right = self.parse_unary()?;
                    left = AwkExpr::Mul(Box::new(left), Box::new(right));
                }
                Some("/") => {
                    self.pos += 1;
                    let right = self.parse_unary()?;
                    left = AwkExpr::Div(Box::new(left), Box::new(right));
                }
                _ => return Ok(left),
            }
        }
    }

    fn parse_unary(&mut self) -> Result<AwkExpr, FlintError> {
        // Clone the peeked token so the match arms can mutate self.pos
        // without holding the borrow.
        let peeked = self.peek().cloned();
        match peeked.as_deref() {
            Some("!") => {
                self.pos += 1;
                let inner = self.parse_unary()?;
                Ok(AwkExpr::Negate(Box::new(inner)))
            }
            Some(token) if token.starts_with('/') && token.ends_with('/') && token.len() >= 2 => {
                self.pos += 1;
                let pattern = token[1..token.len() - 1].to_string();
                Ok(AwkExpr::Match(pattern))
            }
            Some("$") => {
                self.pos += 1;
                let token = self.next().ok_or_else(|| awk_unsupported(&self.program))?;
                let field: usize = token.parse().map_err(|_| awk_unsupported(&self.program))?;
                Ok(AwkExpr::Field(field))
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<AwkExpr, FlintError> {
        let token = self.next().ok_or_else(|| awk_unsupported(&self.program))?;
        match token.as_str() {
            "NR" => Ok(AwkExpr::Nr),
            "NF" => Ok(AwkExpr::Nf),
            "FILENAME" => Ok(AwkExpr::Filename),
            "(" => {
                let inner = self.parse_or()?;
                self.expect(")")?;
                Ok(inner)
            }
            _ => {
                if token.starts_with('"') && token.ends_with('"') && token.len() >= 2 {
                    return Ok(AwkExpr::Str(token[1..token.len() - 1].to_string()));
                }
                if let Ok(value) = token.parse::<f64>() {
                    return Ok(AwkExpr::Num(value));
                }
                if token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !token.is_empty() {
                    return Ok(AwkExpr::Var(token));
                }
                Err(awk_unsupported(&self.program))
            }
        }
    }
}

pub(crate) fn parse_awk_rules(program: &str) -> Result<Vec<AwkRule>, FlintError> {
    let tokens = awk_tokens(program)?;
    let mut parser = AwkParser { tokens, pos: 0, program: program.to_string() };
    let rules = parser.parse_program()?;
    if parser.pos != parser.tokens.len() {
        return Err(awk_unsupported(program));
    }
    Ok(rules)
}

fn field_value(record: &AwkRecord, index: usize) -> AwkValue {
    if index == 0 {
        return AwkValue::Str(record.line.to_string());
    }
    record
        .fields
        .get(index - 1)
        .map(|field| AwkValue::Str(field.clone()))
        .unwrap_or(AwkValue::Str(String::new()))
}

fn eval_expr(expr: &AwkExpr, record: Option<&AwkRecord>, vars: &mut std::collections::BTreeMap<String, AwkValue>) -> AwkValue {
    match expr {
        AwkExpr::Field(index) => {
            let Some(record) = record else {
                return AwkValue::Str(String::new());
            };
            field_value(record, *index)
        }
        AwkExpr::Nr => AwkValue::Num(record.map(|r| r.nr).unwrap_or(0) as f64),
        AwkExpr::Nf => AwkValue::Num(record.map(|r| r.fields.len()).unwrap_or(0) as f64),
        AwkExpr::Filename => AwkValue::Str(record.map(|r| r.filename.to_string()).unwrap_or_default()),
        AwkExpr::Num(value) => AwkValue::Num(*value),
        AwkExpr::Str(text) => AwkValue::Str(text.clone()),
        AwkExpr::Var(name) => vars.get(name).cloned().unwrap_or(AwkValue::Str(String::new())),
        AwkExpr::Add(left, right) => AwkValue::Num(eval_expr(left, record, vars).numeric() + eval_expr(right, record, vars).numeric()),
        AwkExpr::Sub(left, right) => AwkValue::Num(eval_expr(left, record, vars).numeric() - eval_expr(right, record, vars).numeric()),
        AwkExpr::Mul(left, right) => AwkValue::Num(eval_expr(left, record, vars).numeric() * eval_expr(right, record, vars).numeric()),
        AwkExpr::Div(left, right) => {
            let divisor = eval_expr(right, record, vars).numeric();
            if divisor == 0.0 {
                AwkValue::Num(0.0)
            } else {
                AwkValue::Num(eval_expr(left, record, vars).numeric() / divisor)
            }
        }
        AwkExpr::Concat(left, right) => {
            let text = format!("{}{}", eval_expr(left, record, vars).text(), eval_expr(right, record, vars).text());
            AwkValue::Str(text)
        }
        AwkExpr::Equal(left, right) => compare_values(left, right, record, vars, |ordering| ordering == std::cmp::Ordering::Equal),
        AwkExpr::NotEqual(left, right) => compare_values(left, right, record, vars, |ordering| ordering != std::cmp::Ordering::Equal),
        AwkExpr::Less(left, right) => compare_values(left, right, record, vars, |ordering| ordering == std::cmp::Ordering::Less),
        AwkExpr::Greater(left, right) => compare_values(left, right, record, vars, |ordering| ordering == std::cmp::Ordering::Greater),
        AwkExpr::LessEqual(left, right) => {
            compare_values(left, right, record, vars, |ordering| ordering != std::cmp::Ordering::Greater)
        }
        AwkExpr::GreaterEqual(left, right) => {
            compare_values(left, right, record, vars, |ordering| ordering != std::cmp::Ordering::Less)
        }
        AwkExpr::And(left, right) => {
            AwkValue::Num(if eval_expr(left, record, vars).truthy() && eval_expr(right, record, vars).truthy() { 1.0 } else { 0.0 })
        }
        AwkExpr::Or(left, right) => {
            AwkValue::Num(if eval_expr(left, record, vars).truthy() || eval_expr(right, record, vars).truthy() { 1.0 } else { 0.0 })
        }
        AwkExpr::Match(pattern) => {
            let Some(record) = record else {
                return AwkValue::Num(0.0);
            };
            AwkValue::Num(if regex_matches(pattern, record.line, false) { 1.0 } else { 0.0 })
        }
        AwkExpr::Negate(inner) => {
            AwkValue::Num(if eval_expr(inner, record, vars).truthy() { 0.0 } else { 1.0 })
        }
    }
}

fn compare_values(
    left: &AwkExpr,
    right: &AwkExpr,
    record: Option<&AwkRecord>,
    vars: &mut std::collections::BTreeMap<String, AwkValue>,
    accept: impl Fn(std::cmp::Ordering) -> bool,
) -> AwkValue {
    let left_value = eval_expr(left, record, vars);
    let right_value = eval_expr(right, record, vars);
    // Numeric comparison when both sides are numeric-looking; otherwise
    // string comparison (the executed `$2 > 10` and `$1 == "alpha"` rows).
    let ordering = if is_numeric_value(&left_value) && is_numeric_value(&right_value) {
        left_value
            .numeric()
            .partial_cmp(&right_value.numeric())
            .unwrap_or(std::cmp::Ordering::Equal)
    } else {
        left_value.text().cmp(&right_value.text())
    };
    AwkValue::Num(if accept(ordering) { 1.0 } else { 0.0 })
}

fn is_numeric_value(value: &AwkValue) -> bool {
    match value {
        AwkValue::Num(_) => true,
        AwkValue::Str(text) => !text.trim().is_empty() && text.trim().parse::<f64>().is_ok(),
    }
}

/// Split a record into fields: default whitespace splitting, or a single
/// custom separator character when `-F` was given.
pub(crate) fn split_awk_fields(line: &str, separator: Option<char>) -> Vec<String> {
    match separator {
        Some(sep) => line.split(sep).map(|field| field.to_string()).collect(),
        None => line
            .split_whitespace()
            .map(|field| field.to_string())
            .collect(),
    }
}

/// Execute the parsed rules over the input lines. `filename` is the operand
/// as written, or `-` when the input came from stdin (the executed
/// FILENAME-is-'-'-for-stdin contract).
pub(crate) fn run_awk(
    rules: &[AwkRule],
    input: &str,
    filename: &str,
    separator: Option<char>,
) -> String {
    let mut output = String::new();
    let mut vars = std::collections::BTreeMap::new();
    let mut lines: Vec<&str> = input.split('\n').collect();
    if lines.last().is_some_and(|last| last.is_empty()) {
        lines.pop();
    }
    // BEGIN blocks run before any record.
    for rule in rules {
        if let AwkRule::Begin(stmts) = rule {
            run_stmts(stmts, None, &mut vars, &mut output);
        }
    }
    let total = lines.len();
    for (index, line) in lines.iter().enumerate() {
        let nr = index + 1;
        let fields = split_awk_fields(line, separator);
        let record = AwkRecord { line, fields, nr, filename };
        for rule in rules {
            if let AwkRule::PerRecord { pattern, action } = rule {
                let matches = match pattern {
                    Some(expr) => eval_expr(expr, Some(&record), &mut vars).truthy(),
                    None => true,
                };
                if matches {
                    match action {
                        Some(stmts) => run_stmts(stmts, Some(&record), &mut vars, &mut output),
                        None => output.push_str(&format!("{}\n", record.line)),
                    }
                }
            }
        }
    }
    // END blocks run after all records; $0/NR/fields hold the LAST record.
    let last = lines.last().copied().unwrap_or("");
    let last_fields = split_awk_fields(last, separator);
    let end_record = AwkRecord { line: last, fields: last_fields, nr: total, filename };
    for rule in rules {
        if let AwkRule::End(stmts) = rule {
            run_stmts(stmts, Some(&end_record), &mut vars, &mut output);
        }
    }
    output
}

fn run_stmts(
    stmts: &[AwkStmt],
    record: Option<&AwkRecord>,
    vars: &mut std::collections::BTreeMap<String, AwkValue>,
    output: &mut String,
) {
    for stmt in stmts {
        match stmt {
            AwkStmt::Print(args) => {
                if args.is_empty() {
                    // Bare `print` prints $0 (or "" outside records).
                    let text = record.map(|r| r.line.to_string()).unwrap_or_default();
                    output.push_str(&text);
                } else {
                    // Comma-separated arguments join with a space; a single
                    // argument's concatenations join with nothing.
                    let mut rendered = String::new();
                    for (index, arg) in args.iter().enumerate() {
                        if index > 0 {
                            rendered.push(' ');
                        }
                        rendered.push_str(&eval_expr(arg, record, vars).text());
                    }
                    output.push_str(&rendered);
                }
                output.push('\n');
            }
            AwkStmt::AssignAdd(name, value) => {
                let current = vars.get(name).cloned().unwrap_or(AwkValue::Str(String::new()));
                let updated = AwkValue::Num(current.numeric() + eval_expr(value, record, vars).numeric());
                vars.insert(name.clone(), updated);
            }
            AwkStmt::Increment(name) => {
                let current = vars.get(name).cloned().unwrap_or(AwkValue::Str(String::new()));
                let updated = AwkValue::Num(current.numeric() + 1.0);
                vars.insert(name.clone(), updated);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// argv layer
// ---------------------------------------------------------------------------

/// A parsed `sed` command line: plan plus operand presence.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SedInvocation {
    pub plan: SedPlan,
    pub has_program: bool,
    pub file: Option<String>,
}

/// A parsed `awk` command line: rules plus operand presence.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AwkInvocation {
    pub rules: Vec<AwkRule>,
    pub has_program: bool,
    pub file: Option<String>,
    pub separator: Option<char>,
}

/// The executed flag guard: -n/--quiet/--silent and -i/--in-place (with
/// attached-suffix spellings normalized to a captured backup suffix); -e and
/// every other dash token refuses with the reference wording.
pub(crate) fn parse_sed_args(args: &[String]) -> Result<SedInvocation, FlintError> {
    let mut quiet = false;
    let mut in_place = false;
    let mut backup_suffix = String::new();
    let mut program: Option<String> = None;
    let mut file: Option<String> = None;
    for arg in args {
        if arg == "-n" || arg == "--quiet" || arg == "--silent" {
            quiet = true;
        } else if arg == "-i" || arg == "--in-place" {
            in_place = true;
        } else if let Some(suffix) = arg.strip_prefix("--in-place=") {
            in_place = true;
            backup_suffix = suffix.to_string();
        } else if arg == "-e" || arg.starts_with("-e") {
            return Err(unsupported(
                "Flint does not support sed flag -e (supported: -n --quiet --silent -i --in-place); rewrite using the supported batch-shell subset".to_string(),
            ));
        } else if let Some(suffix) = arg.strip_prefix("-i") {
            in_place = true;
            backup_suffix = suffix.to_string();
        } else if arg.starts_with('-') {
            return Err(unsupported(format!(
                "Flint does not support sed flag {arg} (supported: -n --quiet --silent -i --in-place); rewrite using the supported batch-shell subset"
            )));
        } else if program.is_none() {
            program = Some(arg.clone());
        } else if file.is_none() {
            file = Some(arg.clone());
        } else {
            return Err(unsupported(
                "Flint does not support sed with multiple files; rewrite using the supported batch-shell subset".to_string(),
            ));
        }
    }
    let mut plan = SedPlan { quiet, in_place, backup_suffix, clauses: Vec::new() };
    let has_program = program.is_some();
    if let Some(text) = program {
        plan.clauses = parse_sed_clauses(&text)?;
        validate_sed_clauses(&plan.clauses, plan.quiet)?;
    }
    Ok(SedInvocation { plan, has_program, file })
}

/// awk has NO flag guard: `-F` (attached or paired) sets the field
/// separator, every other leading-dash token is silently skipped, and the
/// remaining operands are PROGRAM then at most one FILE.
pub(crate) fn parse_awk_args(args: &[String]) -> Result<AwkInvocation, FlintError> {
    let mut separator: Option<char> = None;
    let mut program: Option<String> = None;
    let mut file: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "-F" {
            // Paired spelling: the next token is the separator value.
            index += 1;
            if index < args.len() {
                separator = args[index].chars().next();
            }
        } else if let Some(rest) = arg.strip_prefix("-F") {
            separator = rest.chars().next();
        } else if arg.starts_with('-') && arg.len() > 1 {
            // Silently skipped (the executed --quack and -v rows).
        } else if program.is_none() {
            program = Some(arg.clone());
        } else if file.is_none() {
            file = Some(arg.clone());
        } else {
            return Err(unsupported(
                "Flint does not support awk with multiple files; rewrite using the supported batch-shell subset".to_string(),
            ));
        }
        index += 1;
    }
    let mut rules = Vec::new();
    let has_program = program.is_some();
    if let Some(text) = program {
        rules = parse_awk_rules(&text)?;
    }
    Ok(AwkInvocation { rules, has_program, file, separator })
}
