use crate::ast::Span;
use crate::error::{ErrorCode, FlintError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    Word(String),
    Pipe,
    AndAnd,
    OrOr,
    Semicolon,
    Newline,
    Redirect { fd: Option<u32>, op: RedirectToken },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectToken {
    Read,
    Write,
    Append,
    WriteBoth,
    DuplicateInput,
    DuplicateOutput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

pub fn lex(source: &str) -> Result<Vec<Token>, FlintError> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' => i += 1,
            b'\n' => {
                tokens.push(Token {
                    kind: TokenKind::Newline,
                    span: Span {
                        start: i,
                        end: i + 1,
                    },
                });
                i += 1;
            }
            b'#'
                if i == 0
                    || matches!(
                        bytes[i - 1],
                        b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'<' | b'>'
                    ) =>
            {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'|' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'|' {
                    tokens.push(Token {
                        kind: TokenKind::OrOr,
                        span: Span {
                            start: i,
                            end: i + 2,
                        },
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Pipe,
                        span: Span {
                            start: i,
                            end: i + 1,
                        },
                    });
                    i += 1;
                }
            }
            b'&' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                    tokens.push(Token {
                        kind: TokenKind::Redirect {
                            fd: None,
                            op: RedirectToken::WriteBoth,
                        },
                        span: Span {
                            start: i,
                            end: i + 2,
                        },
                    });
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'&' {
                    tokens.push(Token {
                        kind: TokenKind::AndAnd,
                        span: Span {
                            start: i,
                            end: i + 2,
                        },
                    });
                    i += 2;
                } else {
                    return Err(FlintError::new(
                        ErrorCode::UnsupportedConstruct,
                        "background execution is not supported",
                    )
                    .at(Span {
                        start: i,
                        end: i + 1,
                    })
                    .construct("background"));
                }
            }
            b';' => {
                tokens.push(Token {
                    kind: TokenKind::Semicolon,
                    span: Span {
                        start: i,
                        end: i + 1,
                    },
                });
                i += 1;
            }
            b'<' | b'>' | b'0'..=b'9' => {
                if let Some(token) = redirect_at(source, i)? {
                    i = token.span.end;
                    tokens.push(token);
                } else {
                    lex_word(source, &mut i, &mut tokens)?;
                }
            }
            _ => lex_word(source, &mut i, &mut tokens)?,
        }
    }
    Ok(tokens)
}

fn redirect_at(source: &str, start: usize) -> Result<Option<Token>, FlintError> {
    let b = source.as_bytes();
    let mut i = start;
    let fd_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i >= b.len() || !matches!(b[i], b'<' | b'>') {
        return Ok(None);
    }
    let fd = if i > fd_start {
        Some(
            source[fd_start..i]
                .parse::<u32>()
                .map_err(|_| FlintError::new(ErrorCode::ParseError, "invalid descriptor"))?,
        )
    } else {
        None
    };
    let op = match b[i] {
        b'<' if i + 1 < b.len() && b[i + 1] == b'&' => {
            i += 2;
            RedirectToken::DuplicateInput
        }
        b'>' if i + 1 < b.len() && b[i + 1] == b'&' => {
            i += 2;
            RedirectToken::DuplicateOutput
        }
        b'>' if i + 1 < b.len() && b[i + 1] == b'>' => {
            i += 2;
            RedirectToken::Append
        }
        b'<' => {
            i += 1;
            RedirectToken::Read
        }
        b'>' => {
            i += 1;
            RedirectToken::Write
        }
        _ => unreachable!(),
    };
    Ok(Some(Token {
        kind: TokenKind::Redirect { fd, op },
        span: Span { start, end: i },
    }))
}

fn lex_word(source: &str, i: &mut usize, tokens: &mut Vec<Token>) -> Result<(), FlintError> {
    let b = source.as_bytes();
    let start = *i;
    let windows_drive_word = b.len() >= start + 3
        && b[start].is_ascii_alphabetic()
        && b[start + 1] == b':'
        && b[start + 2] == b'\\';
    let mut single = false;
    let mut double = false;
    // A `$( ... )` body stays ONE word token no matter what it contains:
    // spaces, pipes, `&&`, `;`. Otherwise `echo $(printf x | tr x y)` would
    // lex as a pipeline of the outer command and the substitution could never
    // carry an inner one. `(` depth is counted from the opening `$(`.
    let mut command_sub_depth = 0usize;
    let mut arithmetic_depth = 0usize;
    let mut has = false;
    while *i < b.len() {
        let c = b[*i];
        if single {
            if c == b'\'' {
                single = false;
            }
            *i += 1;
            has = true;
            continue;
        }
        if double {
            if c == b'"' {
                double = false;
                *i += 1;
                has = true;
                continue;
            }
            if c == b'\\'
                && b.get(*i + 1)
                    .copied()
                    .is_some_and(double_quoted_backslash_consumes)
            {
                *i += 2;
                has = true;
                continue;
            }
            *i += 1;
            has = true;
            continue;
        }
        match c {
            b'\'' => {
                single = true;
                *i += 1;
                has = true;
            }
            b'"' => {
                double = true;
                *i += 1;
                has = true;
            }
            b'\\' => {
                if windows_drive_word {
                    *i += 1;
                } else if b.get(*i + 1).is_some() {
                    *i += 2;
                } else {
                    *i += 1;
                }
                has = true;
            }
            b'$' if b.get(*i + 1) == Some(&b'(') => {
                if b.get(*i + 2) == Some(&b'(') {
                    arithmetic_depth += 1;
                    *i += 3;
                } else {
                    command_sub_depth += 1;
                    *i += 2;
                }
                has = true;
            }
            b')' if arithmetic_depth > 0 && b.get(*i + 1) == Some(&b')') => {
                arithmetic_depth -= 1;
                *i += 2;
                has = true;
            }
            b')' if command_sub_depth > 0 => {
                command_sub_depth -= 1;
                *i += 1;
                has = true;
            }
            _ if command_sub_depth > 0 || arithmetic_depth > 0 => {
                *i += 1;
                has = true;
            }
            b' ' | b'\t' | b'\r' | b'\n' | b'|' | b'&' | b';' | b'<' | b'>' => break,
            _ => {
                *i += 1;
                has = true;
            }
        }
    }
    if single || double {
        return Err(FlintError::new(ErrorCode::ParseError, "unterminated quote")
            .at(Span { start, end: *i }));
    }
    if command_sub_depth > 0 || arithmetic_depth > 0 {
        return Err(FlintError::new(
            ErrorCode::ParseError,
            "unterminated command or arithmetic substitution",
        )
        .at(Span { start, end: *i }));
    }
    if !has {
        return Err(
            FlintError::new(ErrorCode::ParseError, "unexpected token").at(Span {
                start,
                end: start + 1,
            }),
        );
    }
    tokens.push(Token {
        kind: TokenKind::Word(source[start..*i].to_string()),
        span: Span { start, end: *i },
    });
    Ok(())
}

pub(crate) fn double_quoted_backslash_consumes(next: u8) -> bool {
    matches!(next, b'"' | b'\\' | b'$' | b'`')
}

pub(crate) fn unquoted_backslash_consumes(_next: u8) -> bool {
    true
}
