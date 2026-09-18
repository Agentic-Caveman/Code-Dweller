use super::{compatibility, error::FlintError};

/// Whether a `!` at this point in the token stream sits where a pipeline may
/// begin, and is therefore the negation reserved word. Anywhere else it is an
/// ordinary character of the word being read.
fn bang_negates_pipeline(tokens: &[Token]) -> bool {
    match tokens.last().map(|token| &token.kind) {
        None => true,
        Some(kind) => matches!(
            kind,
            TokenKind::Semicolon | TokenKind::Pipe | TokenKind::AndIf | TokenKind::OrIf | TokenKind::Bang
        ),
    }
}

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
    RedirectDuplicateInput(Option<u8>),
    RedirectDuplicateOutput(Option<u8>),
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
            // WS-E: inside an unquoted word that began with a Windows drive
            // prefix (`E:`), a backslash is a literal separator — it must not
            // consume the following character (which may be whitespace or an
            // operator terminating the word).
            let bytes = word.as_bytes();
            let windows_drive_word =
                bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
            word.push(ch);
            if windows_drive_word {
                index += 1;
                continue;
            }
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

        if ch == '#' && word.is_empty() {
            while index < chars.len() && chars[index].1 != '\n' {
                index += 1;
            }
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
            ('0'..='9', Some('>'), Some('&')) => Some((
                TokenKind::RedirectDuplicateOutput(Some(ch.to_digit(10).unwrap() as u8)),
                3,
            )),
            ('0'..='9', Some('<'), Some('&')) => Some((
                TokenKind::RedirectDuplicateInput(Some(ch.to_digit(10).unwrap() as u8)),
                3,
            )),
            ('2', Some('>'), Some('>')) => Some((TokenKind::RedirectStderrAppend, 3)),
            ('2', Some('>'), _) => Some((TokenKind::RedirectStderr, 2)),
            ('&', Some('>'), _) => Some((TokenKind::RedirectBoth, 2)),
            ('>', Some('>'), _) => Some((TokenKind::RedirectAppend, 2)),
            ('>', Some('&'), _) => Some((TokenKind::RedirectDuplicateOutput(None), 2)),
            ('>', _, _) => Some((TokenKind::RedirectWrite, 1)),
            ('<', Some('<'), Some('<')) => {
                return Err(compatibility::refusal_for_construct("here-strings", offset));
            }
            ('<', Some('<'), _) => {
                return Err(compatibility::refusal_for_construct("here-documents", offset));
            }
            ('<', Some('&'), _) => Some((TokenKind::RedirectDuplicateInput(None), 2)),
            ('<', _, _) => Some((TokenKind::RedirectRead, 1)),
            ('|', _, _) => Some((TokenKind::Pipe, 1)),
            (';', _, _) => Some((TokenKind::Semicolon, 1)),
            // `!` is the POSIX reserved word that negates a PIPELINE, so it
            // is an operator only where a pipeline could begin: after a
            // separator (`;`, `&&`, `|`, another `!`) or at line start.
            // Everywhere else bash passes it through as an ordinary word --
            // which is what makes `find . -type f ! -name x` reach find with
            // its argument intact and `[!ab].rs` a bracket expression rather
            // than a parse error. The old rule recognized `!` whenever the
            // current word was empty, so any post-whitespace bang became an
            // operator mid-command and every such argv died as a parse
            // error before dispatch.
            ('!', _, _) if word.is_empty() && bang_negates_pipeline(&tokens) => {
                Some((TokenKind::Bang, 1))
            }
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
