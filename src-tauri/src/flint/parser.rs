use super::{
    ast::{AndOrList, AndOrOp, Pipeline, Redirection, RedirectionKind, Script, SimpleCommand, Word},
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
    use super::normalize_backticks;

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
        if lists.is_empty() {
            return Err(FlintError::parse("empty command", 0));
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
        let plain = word.trim_matches(['\'', '"']);
        let construct = match plain {
            "if" | "elif" | "else" | "fi" => Some("if/elif control flow"),
            "for" | "select" => Some("for/select control flow"),
            "while" | "until" | "do" | "done" => Some("while/until control flow"),
            "case" | "esac" => Some("case control flow"),
            "function" => Some("shell functions"),
            _ if word.starts_with("$'") => Some("ANSI-C quoted strings"),
            _ if plain.contains("=(") => Some("shell arrays"),
            _ if plain.contains("()") => Some("shell functions"),
            _ => None,
        };
        match construct {
            Some(construct) => Err(FlintError::unsupported(construct, *offset)),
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
