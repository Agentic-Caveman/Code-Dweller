use super::{
    ast::{AndOrList, AndOrOp, Pipeline, Redirection, RedirectionKind, Script, SimpleCommand, Word},
    compatibility,
    error::FlintError,
    lexer::{lex, Token, TokenKind},
};

pub fn parse(input: &str) -> Result<Script, FlintError> {
    let normalized = normalize_backticks(input)?;
    let mut parser = Parser {
        tokens: lex(&normalized)?,
        cursor: 0,
        next_node_id: 1,
    };
    parser.script()
}

#[cfg(test)]
mod tests {
    use super::super::ast::RedirectionKind;
    use super::{normalize_backticks, parse};

    #[test]
    fn backticks_normalize_without_touching_literals_or_escapes() {
        assert_eq!(
            normalize_backticks("echo `printf nested`").unwrap(),
            "echo $(printf nested)"
        );
        assert_eq!(
            normalize_backticks("printf '%s\\n' '`literal`'").unwrap(),
            "printf '%s\\n' '`literal`'"
        );
        assert_eq!(
            normalize_backticks(r"echo \`literal\`").unwrap(),
            r"echo \`literal\`"
        );
        assert_eq!(
            normalize_backticks("# `unterminated").unwrap(),
            "# `unterminated"
        );
        assert_eq!(
            normalize_backticks("# `unterminated\necho `printf nested`").unwrap(),
            "# `unterminated\necho $(printf nested)"
        );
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
    fn c02_parses_negation_and_owned_redirect_forms() {
        let script = parse("! true 2>err 2>>append &>both 2>&1").unwrap();
        let pipeline = &script.lists[0].first;
        assert!(pipeline.negated);
        let redirections = &pipeline.commands[0].redirections;
        assert_eq!(redirections.len(), 4);
        assert_eq!(redirections[0].fd, Some(2));
        assert_eq!(redirections[0].kind, RedirectionKind::Write);
        assert_eq!(redirections[1].fd, Some(2));
        assert_eq!(redirections[1].kind, RedirectionKind::Append);
        assert_eq!(redirections[2].fd, None);
        assert_eq!(redirections[2].kind, RedirectionKind::WriteBoth);
        assert_eq!(redirections[3].fd, Some(2));
        assert_eq!(redirections[3].kind, RedirectionKind::StderrToStdout);
        assert!(parse("echo x 3>&1").is_err());
        assert!(parse("cat 0<&1").is_err());
    }

    #[test]
    fn c03_escaped_shell_tokens_remain_argv_text() {
        let script = parse(r"echo \| \& \; \( \) \#").unwrap();
        let command = &script.lists[0].first.commands[0];
        let words: Vec<&str> = command.words.iter().map(|word| word.raw.as_str()).collect();
        assert_eq!(words, vec!["echo", r"\|", r"\&", r"\;", r"\(", r"\)", r"\#"]);

        let find = parse(r"find . \( -name '*.rs' \)").unwrap();
        let words: Vec<&str> = find.lists[0].first.commands[0]
            .words
            .iter()
            .map(|word| word.raw.as_str())
            .collect();
        assert_eq!(words, vec!["find", ".", r"\(", "-name", "'*.rs'", r"\)"]);

        let windows = parse(r"echo C:\Program Files\x").unwrap();
        let words: Vec<&str> = windows.lists[0].first.commands[0]
            .words
            .iter()
            .map(|word| word.raw.as_str())
            .collect();
        assert_eq!(words, vec!["echo", r"C:\Program", r"Files\x"]);
        assert_eq!(parse("echo # comment").unwrap().lists[0].first.commands[0].words.len(), 1);
    }
}

fn normalize_backticks(input: &str) -> Result<String, FlintError> {
    let chars = input.char_indices().collect::<Vec<_>>();
    let mut normalized = String::with_capacity(input.len());
    let mut quote = None;
    let mut backtick_offset = None;
    let mut index = 0usize;

    while index < chars.len() {
        let (offset, ch) = chars[index];
        if backtick_offset.is_some() {
            if ch == '\\' {
                normalized.push(ch);
                if let Some((_, escaped)) = chars.get(index + 1) {
                    normalized.push(*escaped);
                    index += 2;
                } else {
                    index += 1;
                }
                continue;
            }
            if ch == '`' {
                normalized.push(')');
                backtick_offset = None;
            } else {
                normalized.push(ch);
            }
            index += 1;
            continue;
        }

        if quote.is_none() && ch == '#' && is_comment_start(input.as_bytes(), offset) {
            normalized.push(ch);
            index += 1;
            while let Some((_, comment_char)) = chars.get(index) {
                normalized.push(*comment_char);
                index += 1;
                if *comment_char == '\n' {
                    break;
                }
            }
            continue;
        }

        if ch == '\\' && quote != Some('\'') {
            normalized.push(ch);
            if let Some((_, escaped)) = chars.get(index + 1) {
                normalized.push(*escaped);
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
            normalized.push(ch);
            index += 1;
            continue;
        }
        if ch == '"' {
            if quote == Some('"') {
                quote = None;
            } else if quote.is_none() {
                quote = Some('"');
            }
            normalized.push(ch);
            index += 1;
            continue;
        }
        if ch == '`' && quote != Some('\'') {
            normalized.push_str("$(");
            backtick_offset = Some(offset);
            index += 1;
            continue;
        }
        normalized.push(ch);
        index += 1;
    }

    if let Some(offset) = backtick_offset {
        return Err(FlintError::parse(
            "unterminated backtick command substitution",
            offset,
        ));
    }
    Ok(normalized)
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

struct Parser {
    tokens: Vec<Token>,
    cursor: usize,
    next_node_id: u64,
}

impl Parser {
    fn script(&mut self) -> Result<Script, FlintError> {
        let mut lists = Vec::new();
        self.consume_semicolons();
        while !matches!(self.peek().kind, TokenKind::End) {
            self.reject_control_flow()?;
            lists.push(self.and_or()?);
            if matches!(self.peek().kind, TokenKind::Semicolon) {
                self.consume_semicolons();
            } else if !matches!(self.peek().kind, TokenKind::End) {
                return Err(FlintError::parse("expected command separator", self.peek().offset));
            }
        }
        Ok(Script { lists })
    }

    fn reject_control_flow(&self) -> Result<(), FlintError> {
        let Some(Token {
            kind: TokenKind::Word(word),
            offset,
        }) = self.tokens.get(self.cursor)
        else {
            return Ok(());
        };
        match compatibility::refusal(word, *offset) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn and_or(&mut self) -> Result<AndOrList, FlintError> {
        let first = self.pipeline()?;
        let mut rest = Vec::new();
        loop {
            let op = match self.peek().kind {
                TokenKind::AndIf => AndOrOp::And,
                TokenKind::OrIf => AndOrOp::Or,
                _ => break,
            };
            self.cursor += 1;
            rest.push((op, self.pipeline()?));
        }
        Ok(AndOrList { first, rest })
    }

    fn pipeline(&mut self) -> Result<Pipeline, FlintError> {
        let negated = if matches!(self.peek().kind, TokenKind::Bang) {
            self.cursor += 1;
            true
        } else {
            false
        };
        let id = self.node_id();
        let mut commands = vec![self.simple_command()?];
        while matches!(self.peek().kind, TokenKind::Pipe) {
            self.cursor += 1;
            commands.push(self.simple_command()?);
        }
        Ok(Pipeline {
            id,
            negated,
            commands,
        })
    }

    fn simple_command(&mut self) -> Result<SimpleCommand, FlintError> {
        let id = self.node_id();
        let mut words = Vec::new();
        let mut redirections = Vec::new();
        loop {
            let token = self.peek().clone();
            match token.kind {
                TokenKind::Word(raw) => {
                    self.cursor += 1;
                    words.push(Word {
                        raw,
                        offset: token.offset,
                    });
                }
                TokenKind::RedirectRead
                | TokenKind::RedirectWrite
                | TokenKind::RedirectAppend
                | TokenKind::RedirectBoth
                | TokenKind::RedirectStderr
                | TokenKind::RedirectStderrAppend => {
                    self.cursor += 1;
                    let target = self.take_word("redirection target")?;
                    let (fd, kind) = match token.kind {
                        TokenKind::RedirectRead => (Some(0), RedirectionKind::Read),
                        TokenKind::RedirectWrite => (Some(1), RedirectionKind::Write),
                        TokenKind::RedirectAppend => (Some(1), RedirectionKind::Append),
                        TokenKind::RedirectBoth => (None, RedirectionKind::WriteBoth),
                        TokenKind::RedirectStderr => (Some(2), RedirectionKind::Write),
                        TokenKind::RedirectStderrAppend => (Some(2), RedirectionKind::Append),
                        _ => unreachable!(),
                    };
                    redirections.push(Redirection { fd, kind, target });
                }
                TokenKind::RedirectDuplicateInput(fd)
                | TokenKind::RedirectDuplicateOutput(fd) => {
                    let input = matches!(&token.kind, TokenKind::RedirectDuplicateInput(_));
                    self.cursor += 1;
                    let target = self.take_word("descriptor duplication target")?;
                    let fd = fd.unwrap_or(if input { 0 } else { 1 });
                    let valid = if input {
                        fd == 0 && matches!(target.raw.as_str(), "0" | "-")
                    } else {
                        matches!(fd, 1 | 2) && matches!(target.raw.as_str(), "1" | "2" | "-")
                    };
                    if !valid {
                        return Err(compatibility::refusal_for_construct(
                            "descriptor duplication outside Flint's 0/1/2 subset",
                            target.offset,
                        ));
                    }
                    redirections.push(Redirection {
                        fd: Some(fd),
                        kind: if input {
                            RedirectionKind::DuplicateInput
                        } else {
                            RedirectionKind::DuplicateOutput
                        },
                        target,
                    });
                }
                TokenKind::StderrToStdout => {
                    self.cursor += 1;
                    redirections.push(Redirection {
                        fd: Some(2),
                        kind: RedirectionKind::StderrToStdout,
                        target: Word {
                            raw: "1".to_string(),
                            offset: token.offset,
                        },
                    });
                }
                _ => break,
            }
        }
        if words.is_empty() && redirections.is_empty() {
            return Err(FlintError::parse("expected command", self.peek().offset));
        }
        Ok(SimpleCommand {
            id,
            words,
            redirections,
        })
    }

    fn take_word(&mut self, expected: &str) -> Result<Word, FlintError> {
        let token = self.peek().clone();
        match token.kind {
            TokenKind::Word(raw) => {
                self.cursor += 1;
                Ok(Word {
                    raw,
                    offset: token.offset,
                })
            }
            _ => Err(FlintError::parse(format!("expected {expected}"), token.offset)),
        }
    }

    fn consume_semicolons(&mut self) {
        while matches!(self.peek().kind, TokenKind::Semicolon) {
            self.cursor += 1;
        }
    }

    fn peek(&self) -> &Token {
        &self.tokens[self.cursor]
    }

    fn node_id(&mut self) -> u64 {
        let id = self.next_node_id;
        self.next_node_id += 1;
        id
    }
}
