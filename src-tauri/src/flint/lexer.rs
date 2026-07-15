use super::error::FlintError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    Word(String),
    AndIf,
    OrIf,
    Pipe,
    Semicolon,
    Bang,
    RedirectRead,
    RedirectWrite,
    RedirectAppend,
    RedirectBoth,
    RedirectStderr,
    RedirectStderrAppend,
    StderrToStdout,
    End,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub offset: usize,
}

pub fn lex(input: &str) -> Result<Vec<Token>, FlintError> {
    let chars = input.char_indices().collect::<Vec<_>>();
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut word_offset = 0usize;
    let mut quote: Option<char> = None;
    let mut command_sub_depth = 0usize;
    let mut arithmetic_depth = 0usize;
    let mut index = 0usize;

    let flush = |tokens: &mut Vec<Token>, word: &mut String, offset: usize| {
        if !word.is_empty() {
            tokens.push(Token {
                kind: TokenKind::Word(std::mem::take(word)),
                offset,
            });
        }
    };

    while index < chars.len() {
        let (offset, ch) = chars[index];
        let next = chars.get(index + 1).map(|(_, ch)| *ch);
        let next2 = chars.get(index + 2).map(|(_, ch)| *ch);
        if word.is_empty() {
            word_offset = offset;
        }

        if let Some(active) = quote {
            word.push(ch);
            if ch == '\\' && active == '"' {
                if let Some((_, escaped)) = chars.get(index + 1) {
                    word.push(*escaped);
                    index += 2;
                    continue;
                }
            }
            if ch == active {
                quote = None;
            }
            index += 1;
            continue;
        }

        if ch == '\\' {
            word.push(ch);
            if let Some((_, escaped)) = chars.get(index + 1) {
                word.push(*escaped);
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            word.push(ch);
            index += 1;
            continue;
        }
        if ch == '$' && next == Some('(') {
            word.push('$');
            word.push('(');
            if next2 == Some('(') {
                word.push('(');
                arithmetic_depth += 1;
                index += 3;
            } else {
                command_sub_depth += 1;
                index += 2;
            }
            continue;
        }
        if ch == ')' && arithmetic_depth > 0 && next == Some(')') {
            word.push(')');
            word.push(')');
            arithmetic_depth -= 1;
            index += 2;
            continue;
        }
        if ch == ')' && command_sub_depth > 0 {
            word.push(ch);
            command_sub_depth -= 1;
            index += 1;
            continue;
        }
        if command_sub_depth > 0 || arithmetic_depth > 0 {
            word.push(ch);
            index += 1;
            continue;
        }

        if ch.is_whitespace() {
            flush(&mut tokens, &mut word, word_offset);
            if ch == '\n' {
                if !matches!(tokens.last().map(|token| &token.kind), Some(TokenKind::Semicolon)) {
                    tokens.push(Token {
                        kind: TokenKind::Semicolon,
                        offset,
                    });
                }
            }
            index += 1;
            continue;
        }

        let operator = match (ch, next, next2) {
            ('&', Some('&'), _) => Some((TokenKind::AndIf, 2)),
            ('|', Some('|'), _) => Some((TokenKind::OrIf, 2)),
            ('2', Some('>'), Some('&')) if chars.get(index + 3).map(|(_, c)| *c) == Some('1') => {
                Some((TokenKind::StderrToStdout, 4))
            }
            ('2', Some('>'), Some('>')) => Some((TokenKind::RedirectStderrAppend, 3)),
            ('2', Some('>'), _) => Some((TokenKind::RedirectStderr, 2)),
            ('&', Some('>'), _) => Some((TokenKind::RedirectBoth, 2)),
            ('>', Some('>'), _) => Some((TokenKind::RedirectAppend, 2)),
            ('>', _, _) => Some((TokenKind::RedirectWrite, 1)),
            ('<', Some('<'), Some('<')) => {
                return Err(FlintError::unsupported("here-strings", offset));
            }
            ('<', Some('<'), _) => {
                return Err(FlintError::unsupported("here-documents", offset));
            }
            ('<', _, _) => Some((TokenKind::RedirectRead, 1)),
            ('|', _, _) => Some((TokenKind::Pipe, 1)),
            (';', _, _) => Some((TokenKind::Semicolon, 1)),
            ('!', _, _) => Some((TokenKind::Bang, 1)),
            _ => None,
        };
        if let Some((kind, width)) = operator {
            flush(&mut tokens, &mut word, word_offset);
            tokens.push(Token { kind, offset });
            index += width;
            continue;
        }
        word.push(ch);
        index += 1;
    }

    if let Some(active) = quote {
        return Err(FlintError::parse(
            format!("unterminated {active} quote"),
            input.len(),
        ));
    }
    if command_sub_depth > 0 || arithmetic_depth > 0 {
        return Err(FlintError::parse(
            "unterminated command or arithmetic substitution",
            input.len(),
        ));
    }
    flush(&mut tokens, &mut word, word_offset);
    tokens.push(Token {
        kind: TokenKind::End,
        offset: input.len(),
    });
    Ok(tokens)
}
