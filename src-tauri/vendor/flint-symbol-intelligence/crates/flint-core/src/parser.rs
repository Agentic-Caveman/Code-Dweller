use crate::ast::*;
use crate::error::{ErrorCode, FlintError};
use crate::lexer::{lex, RedirectToken, TokenKind};
use crate::steer::Steer;

#[derive(Debug, Clone)]
struct ParsedToken {
    kind: TokenKind,
    span: Span,
    offsets: Vec<usize>,
}

pub fn parse(source: &str) -> Result<Script, FlintError> {
    let normalized = normalize_backticks(source)?;
    let raw_tokens = lex(&normalized.text).map_err(|error| normalized.remap_error(error))?;
    let tokens = raw_tokens
        .into_iter()
        .map(|token| {
            let offsets = normalized.offsets_for_range(token.span.start, token.span.end);
            let span = normalized.remap_span(&token.span);
            ParsedToken {
                kind: token.kind,
                span,
                offsets,
            }
        })
        .collect();
    Parser {
        source,
        tokens,
        pos: 0,
        next_id: 1,
    }
    .parse_script()
}

pub fn check(source: &str) -> Result<Script, FlintError> {
    let script = parse(source)?;
    validate_foundation(&script)?;
    Ok(script)
}

pub fn validate_foundation(_script: &Script) -> Result<(), FlintError> {
    Ok(())
}

#[derive(Debug)]
struct NormalizedSource {
    text: String,
    /// Original-source byte boundary for each normalized byte boundary.
    offsets: Vec<usize>,
    source_len: usize,
}

impl NormalizedSource {
    fn remap_offset(&self, offset: usize) -> usize {
        self.offsets.get(offset).copied().unwrap_or(self.source_len)
    }

    fn remap_span(&self, span: &Span) -> Span {
        Span {
            start: self.remap_offset(span.start),
            end: self.remap_offset(span.end),
        }
    }

    fn offsets_for_range(&self, start: usize, end: usize) -> Vec<usize> {
        if start <= end && end < self.offsets.len() {
            self.offsets[start..=end].to_vec()
        } else {
            Vec::new()
        }
    }

    fn remap_error(&self, mut error: FlintError) -> FlintError {
        if let Some(span) = error.span.clone() {
            error.span = Some(self.remap_span(&span));
        }
        error
    }
}

fn push_mapped_char(text: &mut String, offsets: &mut Vec<usize>, ch: char, start: usize, end: usize) {
    text.push(ch);
    for _ in 1..ch.len_utf8() {
        offsets.push(start);
    }
    offsets.push(end);
}

/// Normalize the Code Dweller backtick contract into the existing `$()` path.
///
/// An active backtick pair is a command substitution, including inside double
/// quotes. Single-quoted and escaped backticks remain literal. C01 comment
/// starts consume the rest of the line before normalization, so backticks in
/// comments cannot open or close a substitution. The scanner deliberately
/// follows Code Dweller's established one-level backtick boundary; nested
/// command substitutions use `$()` inside the body.
fn normalize_backticks(input: &str) -> Result<NormalizedSource, FlintError> {
    let chars = input.char_indices().collect::<Vec<_>>();
    let bytes = input.as_bytes();
    let mut text = String::with_capacity(input.len());
    let mut offsets = vec![0];
    let mut quote = None;
    let mut backtick_offset = None;
    let mut index = 0usize;

    while index < chars.len() {
        let (offset, ch) = chars[index];
        if backtick_offset.is_some() {
            if ch == '\\' {
                push_mapped_char(&mut text, &mut offsets, ch, offset, offset + ch.len_utf8());
                if let Some((next_offset, escaped)) = chars.get(index + 1) {
                    push_mapped_char(
                        &mut text,
                        &mut offsets,
                        *escaped,
                        *next_offset,
                        *next_offset + escaped.len_utf8(),
                    );
                    index += 2;
                } else {
                    index += 1;
                }
                continue;
            }
            if ch == '`' {
                push_mapped_char(&mut text, &mut offsets, ')', offset, offset + ch.len_utf8());
                backtick_offset = None;
            } else {
                push_mapped_char(&mut text, &mut offsets, ch, offset, offset + ch.len_utf8());
            }
            index += 1;
            continue;
        }

        if quote.is_none() && ch == '#' && is_comment_start(bytes, offset) {
            push_mapped_char(&mut text, &mut offsets, ch, offset, offset + ch.len_utf8());
            index += 1;
            while let Some((comment_offset, comment_char)) = chars.get(index) {
                push_mapped_char(
                    &mut text,
                    &mut offsets,
                    *comment_char,
                    *comment_offset,
                    *comment_offset + comment_char.len_utf8(),
                );
                index += 1;
                if *comment_char == '\n' {
                    break;
                }
            }
            continue;
        }

        if ch == '\\' && quote != Some('\'') {
            push_mapped_char(&mut text, &mut offsets, ch, offset, offset + ch.len_utf8());
            if let Some((next_offset, escaped)) = chars.get(index + 1) {
                push_mapped_char(
                    &mut text,
                    &mut offsets,
                    *escaped,
                    *next_offset,
                    *next_offset + escaped.len_utf8(),
                );
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if ch == '\'' {
            if quote == Some('\'') {
                quote = None;
            } else if quote.is_none() {
                quote = Some('\'');
            }
            push_mapped_char(&mut text, &mut offsets, ch, offset, offset + ch.len_utf8());
            index += 1;
            continue;
        }
        if ch == '"' {
            if quote == Some('"') {
                quote = None;
            } else if quote.is_none() {
                quote = Some('"');
            }
            push_mapped_char(&mut text, &mut offsets, ch, offset, offset + ch.len_utf8());
            index += 1;
            continue;
        }
        if ch == '`' && quote != Some('\'') {
            push_mapped_char(&mut text, &mut offsets, '$', offset, offset);
            push_mapped_char(&mut text, &mut offsets, '(', offset, offset + ch.len_utf8());
            backtick_offset = Some(offset);
            index += 1;
            continue;
        }
        push_mapped_char(&mut text, &mut offsets, ch, offset, offset + ch.len_utf8());
        index += 1;
    }

    if let Some(offset) = backtick_offset {
        return Err(FlintError::new(
            ErrorCode::ParseError,
            "unterminated backtick command substitution",
        )
        .at(Span {
            start: offset,
            end: offset + 1,
        }));
    }
    debug_assert_eq!(offsets.len(), text.len() + 1);
    Ok(NormalizedSource {
        text,
        offsets,
        source_len: input.len(),
    })
}

fn is_comment_start(bytes: &[u8], offset: usize) -> bool {
    offset == 0
        || bytes
            .get(offset.saturating_sub(1))
            .is_some_and(|previous| {
                matches!(
                    previous,
                    b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'<' | b'>'
                )
            })
}

struct Parser<'a> {
    source: &'a str,
    tokens: Vec<ParsedToken>,
    pos: usize,
    next_id: NodeId,
}

impl Parser<'_> {
    fn id(&mut self) -> NodeId {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn parse_script(mut self) -> Result<Script, FlintError> {
        let id = self.id();
        let mut lists = Vec::new();
        while self.pos < self.tokens.len() {
            while self.consume_separator() {}
            if self.pos >= self.tokens.len() {
                break;
            }
            lists.push(self.parse_and_or()?);
            if self.pos < self.tokens.len()
                && !matches!(
                    &self.tokens[self.pos].kind,
                    TokenKind::Semicolon | TokenKind::Newline
                )
            {
                return Err(self.error_here("expected list separator", "list"));
            }
        }
        Ok(Script {
            id,
            lists,
            span: Span {
                start: 0,
                end: self.source.len(),
            },
        })
    }

    fn consume_separator(&mut self) -> bool {
        if self.pos < self.tokens.len()
            && matches!(
                &self.tokens[self.pos].kind,
                TokenKind::Semicolon | TokenKind::Newline
            )
        {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_and_or(&mut self) -> Result<AndOrList, FlintError> {
        let id = self.id();
        let first = self.parse_pipeline()?;
        let start = first.span.start;
        let mut rest = Vec::new();
        while self.pos < self.tokens.len() {
            let op = match &self.tokens[self.pos].kind {
                TokenKind::AndAnd => AndOrOp::And,
                TokenKind::OrOr => AndOrOp::Or,
                _ => break,
            };
            self.pos += 1;
            rest.push((op, self.parse_pipeline()?));
        }
        let end = rest
            .last()
            .map(|(_, p)| p.span.end)
            .unwrap_or(first.span.end);
        Ok(AndOrList {
            id,
            first,
            rest,
            span: Span { start, end },
        })
    }

    fn parse_pipeline(&mut self) -> Result<Pipeline, FlintError> {
        let negated = matches!(
            self.tokens.get(self.pos).map(|token| &token.kind),
            Some(TokenKind::Word(word)) if word == "!"
        );
        if negated {
            self.pos += 1;
        }
        let id = self.id();
        let first = self.parse_command()?;
        let start = first.span.start;
        let mut commands = vec![first];
        while self.pos < self.tokens.len() && matches!(&self.tokens[self.pos].kind, TokenKind::Pipe)
        {
            self.pos += 1;
            commands.push(self.parse_command()?);
        }
        let end = commands.last().map(|c| c.span.end).unwrap_or(start);
        Ok(Pipeline {
            id,
            negated,
            commands,
            span: Span { start, end },
        })
    }

    fn parse_command(&mut self) -> Result<SimpleCommand, FlintError> {
        let id = self.id();
        let start = self
            .tokens
            .get(self.pos)
            .map(|t| t.span.start)
            .unwrap_or(self.source.len());
        let mut words = Vec::new();
        let mut redirections = Vec::new();
        while self.pos < self.tokens.len() {
            let token = self.tokens[self.pos].clone();
            match token.kind.clone() {
                TokenKind::Word(raw) => {
                    self.pos += 1;
                    words.push(Word {
                        raw,
                        span: token.span,
                        offsets: token.offsets,
                    });
                }
                TokenKind::Redirect { fd, op } => {
                    self.pos += 1;
                    let target = match self.tokens.get(self.pos).cloned() {
                        Some(ParsedToken {
                            kind: TokenKind::Word(raw),
                            span,
                            offsets,
                        }) => {
                            self.pos += 1;
                            Word { raw, span, offsets }
                        }
                        _ => {
                            return Err(
                                self.error_here("redirection requires a target", "redirection")
                            )
                        }
                    };
                    if matches!(
                        op,
                        RedirectToken::DuplicateInput | RedirectToken::DuplicateOutput
                    ) {
                        let fd = fd.unwrap_or(match op {
                            RedirectToken::DuplicateInput => 0,
                            RedirectToken::DuplicateOutput => 1,
                            _ => unreachable!(),
                        });
                        let valid = match op {
                            RedirectToken::DuplicateInput => {
                                fd == 0 && matches!(target.raw.as_str(), "0" | "-")
                            }
                            RedirectToken::DuplicateOutput => {
                                matches!(fd, 1 | 2)
                                    && matches!(target.raw.as_str(), "1" | "2" | "-")
                            }
                            _ => unreachable!(),
                        };
                        if !valid {
                            return Err(
                                FlintError::new(
                                    ErrorCode::UnsupportedConstruct,
                                    "descriptor duplication outside Flint's 0/1/2 subset",
                                )
                                .at(target.span.clone())
                                .construct("redirection"),
                            );
                        }
                    }
                    let kind = match op {
                        RedirectToken::Read => RedirectionKind::Read,
                        RedirectToken::Write => RedirectionKind::Write,
                        RedirectToken::Append => RedirectionKind::Append,
                        RedirectToken::WriteBoth => RedirectionKind::WriteBoth,
                        RedirectToken::DuplicateInput => RedirectionKind::DuplicateInput,
                        RedirectToken::DuplicateOutput => RedirectionKind::DuplicateOutput,
                    };
                    redirections.push(Redirection {
                        fd,
                        kind,
                        span: Span {
                            start: token.span.start,
                            end: target.span.end,
                        },
                        target,
                    });
                }
                _ => break,
            }
        }
        if words.is_empty() && redirections.is_empty() {
            return Err(self.error_here("expected command", "command"));
        }
        if let Some(word) = words.first() {
            let name = word.raw.trim_matches(|c| c == '\'' || c == '"');
            if matches!(
                name,
                "if" | "then"
                    | "elif"
                    | "else"
                    | "fi"
                    | "for"
                    | "select"
                    | "while"
                    | "until"
                    | "case"
                    | "esac"
                    | "function"
                    | "do"
                    | "done"
                    | "{"
                    | "}"
            ) {
                let construct = match name {
                    "if" | "elif" | "else" | "fi" => "if/elif control flow",
                    "for" | "select" => "for/select control flow",
                    "while" | "until" | "do" | "done" => "while/until control flow",
                    "case" | "esac" => "case control flow",
                    "function" => "shell functions",
                    _ => name,
                };
                return Err(FlintError::new(
                    ErrorCode::UnsupportedConstruct,
                    format!(
                        "Flint does not support {construct}; rewrite using the supported batch-shell subset"
                    ),
                )
                .at(word.span.clone())
                .construct(construct)
                .with_steer(Steer::new("rewrite_syntax")));
            }
        }
        let end = redirections
            .last()
            .map(|r| r.span.end)
            .or_else(|| words.last().map(|w| w.span.end))
            .unwrap_or(start);
        Ok(SimpleCommand {
            id,
            words,
            redirections,
            span: Span { start, end },
        })
    }

    fn error_here(&self, message: &str, construct: &str) -> FlintError {
        let span = self
            .tokens
            .get(self.pos)
            .map(|t| t.span.clone())
            .unwrap_or(Span {
                start: self.source.len(),
                end: self.source.len(),
            });
        FlintError::new(ErrorCode::ParseError, message)
            .at(span)
            .construct(construct)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_lists_and_ids() {
        let script = parse("echo hi | cat && printf ok; true").unwrap();
        assert_eq!(script.lists.len(), 2);
        assert_eq!(script.id, 1);
        assert_eq!(script.lists[0].id, 2);
        assert_eq!(script.lists[0].first.id, 3);
        assert_eq!(script.lists[0].first.commands[0].id, 4);
        assert_eq!(script.lists[0].first.commands[0].words[0].raw, "echo");
    }
    #[test]
    fn comments_and_quotes() {
        let script = parse("echo 'a b' # comment\ntrue").unwrap();
        assert_eq!(script.lists.len(), 2);
        assert_eq!(script.lists[0].first.commands[0].words.len(), 2);
    }
    #[test]
    fn comments_and_empty_scripts_follow_flint_contract() {
        for source in ["", "   ", "\t\r\n", "# comment", "  # comment\n"] {
            let script = parse(source)
                .unwrap_or_else(|error| panic!("{source:?} must be a no-op: {}", error.message));
            assert!(script.lists.is_empty(), "{source:?} must execute no commands");
        }
        let cases = [
            ("echo foo#bar", vec!["echo", "foo#bar"]),
            ("echo foo #bar", vec!["echo", "foo"]),
            ("echo '#x'", vec!["echo", "'#x'"]),
            ("echo \"#x\"", vec!["echo", "\"#x\""]),
            (r"echo \#x", vec!["echo", r"\#x"]),
            ("# leading\necho x", vec!["echo", "x"]),
            ("echo x; # trailing", vec!["echo", "x"]),
            ("echo x;# adjacent", vec!["echo", "x"]),
        ];
        for (source, expected) in cases {
            let script = parse(source)
                .unwrap_or_else(|error| panic!("{source:?} must parse: {}", error.message));
            let first = &script.lists[0].first.commands[0];
            let actual = first.words.iter().map(|word| word.raw.as_str()).collect::<Vec<_>>();
            assert_eq!(actual, expected, "source={source:?}");
        }
        for source in [
            "true &&# adjacent\n",
            "false ||# adjacent\n",
            "echo x |# adjacent\n",
        ] {
            assert!(parse(source).is_err(), "{source:?} must remain incomplete after its comment");
        }
    }
    #[test]
    fn rejects_unclosed_quote() {
        assert!(parse("echo 'x").is_err());
    }
}
