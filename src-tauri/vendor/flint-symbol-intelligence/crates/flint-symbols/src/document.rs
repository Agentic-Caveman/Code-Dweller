//! Exact source decoding and LSP/model position conversion.

use crate::{sha256_hex, SourcePosition, SymbolError, SymbolErrorCode};
use flint_core::{FileEncoding, FileIdentity, LineEnding};
use lsp_types::Position;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionEncoding {
    Utf8,
    Utf16,
}

#[derive(Debug, Clone)]
pub struct VersionedFile {
    pub bytes: Vec<u8>,
    pub identity: FileIdentity,
}

impl VersionedFile {
    pub fn from_bytes(bytes: Vec<u8>, modified_identity: Option<String>) -> Self {
        let encoding = detect_encoding(&bytes);
        let text = decode_bytes(&bytes, encoding).expect("detected encoding always decodes");
        Self {
            identity: FileIdentity {
                schema_version: 1,
                sha256: Some(sha256_hex(&bytes)),
                byte_len: bytes.len() as u64,
                modified_identity,
                encoding,
                line_ending: detect_line_ending(&text),
            },
            bytes,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DecodedDocument {
    pub text: String,
    pub identity: FileIdentity,
}

pub fn decode_document(file: VersionedFile) -> Result<DecodedDocument, SymbolError> {
    if file.identity.byte_len != file.bytes.len() as u64
        || file
            .identity
            .sha256
            .as_deref()
            .is_some_and(|expected| expected != sha256_hex(&file.bytes))
    {
        return Err(SymbolError::new(
            SymbolErrorCode::SourceUnreadable,
            "versioned file identity does not match its bytes",
        ));
    }
    let text = decode_bytes(&file.bytes, file.identity.encoding)?;
    if detect_line_ending(&text) != file.identity.line_ending {
        return Err(SymbolError::new(
            SymbolErrorCode::SourceUnreadable,
            "versioned file line-ending identity does not match its bytes",
        ));
    }
    Ok(DecodedDocument {
        text,
        identity: file.identity,
    })
}

pub fn lsp_to_source_position(
    text: &str,
    position: Position,
    encoding: PositionEncoding,
) -> Result<SourcePosition, SymbolError> {
    let line = line_at(text, position.line)?;
    let scalar_offset = units_to_scalars(line, position.character, encoding)?;
    Ok(SourcePosition {
        line: position.line + 1,
        column: scalar_offset + 1,
    })
}

pub fn source_to_lsp_position(
    text: &str,
    position: SourcePosition,
    encoding: PositionEncoding,
) -> Result<Position, SymbolError> {
    position.validate()?;
    let line_index = position.line - 1;
    let line = line_at(text, line_index)?;
    let scalar_offset = position.column - 1;
    let mut units = 0u32;
    let mut seen = 0u32;
    for character in line.chars() {
        if seen == scalar_offset {
            break;
        }
        seen += 1;
        units += match encoding {
            PositionEncoding::Utf8 => character.len_utf8() as u32,
            PositionEncoding::Utf16 => character.len_utf16() as u32,
        };
    }
    if seen != scalar_offset {
        return Err(position_error("source column is outside the line"));
    }
    Ok(Position::new(line_index, units))
}

pub fn source_position_to_byte_offset(
    text: &str,
    position: SourcePosition,
) -> Result<usize, SymbolError> {
    position.validate()?;
    if text.is_empty() && position.line == 1 && position.column == 1 {
        return Ok(0);
    }
    let mut base = 0usize;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        if index + 1 == position.line as usize {
            let content = line.strip_suffix('\n').unwrap_or(line);
            let content = content.strip_suffix('\r').unwrap_or(content);
            let scalar = (position.column - 1) as usize;
            let offset = if scalar == content.chars().count() {
                content.len()
            } else {
                content
                    .char_indices()
                    .nth(scalar)
                    .map(|(offset, _)| offset)
                    .ok_or_else(|| position_error("source column is outside the line"))?
            };
            return Ok(base + offset);
        }
        base += line.len();
    }
    Err(position_error("source line is outside the document"))
}

pub fn encode_document(text: &str, encoding: FileEncoding) -> Result<Vec<u8>, SymbolError> {
    match encoding {
        FileEncoding::Utf8 => Ok(text.as_bytes().to_vec()),
        FileEncoding::Utf8Bom => {
            let mut bytes = vec![0xef, 0xbb, 0xbf];
            bytes.extend_from_slice(text.as_bytes());
            Ok(bytes)
        }
        FileEncoding::Latin1 => text
            .chars()
            .map(|character| {
                u8::try_from(character as u32).map_err(|_| {
                    SymbolError::new(
                        SymbolErrorCode::RenameNotValid,
                        "rename output cannot be represented in Latin-1",
                    )
                })
            })
            .collect(),
    }
}

fn line_at(text: &str, index: u32) -> Result<&str, SymbolError> {
    text.split('\n')
        .nth(index as usize)
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .ok_or_else(|| position_error("line is outside the document"))
}

fn units_to_scalars(
    line: &str,
    target: u32,
    encoding: PositionEncoding,
) -> Result<u32, SymbolError> {
    let mut units = 0u32;
    let mut scalars = 0u32;
    for character in line.chars() {
        if units == target {
            return Ok(scalars);
        }
        units += match encoding {
            PositionEncoding::Utf8 => character.len_utf8() as u32,
            PositionEncoding::Utf16 => character.len_utf16() as u32,
        };
        if units > target {
            return Err(position_error("LSP position splits a Unicode scalar"));
        }
        scalars += 1;
    }
    if units == target {
        Ok(scalars)
    } else {
        Err(position_error("LSP character is outside the line"))
    }
}

fn detect_encoding(bytes: &[u8]) -> FileEncoding {
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        FileEncoding::Utf8Bom
    } else if std::str::from_utf8(bytes).is_ok() {
        FileEncoding::Utf8
    } else {
        FileEncoding::Latin1
    }
}

fn decode_bytes(bytes: &[u8], encoding: FileEncoding) -> Result<String, SymbolError> {
    match encoding {
        FileEncoding::Utf8 => std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| SymbolError::new(SymbolErrorCode::SourceUnreadable, "file marked UTF-8 contains invalid bytes")),
        FileEncoding::Utf8Bom => {
            let body = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).ok_or_else(|| {
                SymbolError::new(SymbolErrorCode::SourceUnreadable, "UTF-8 BOM identity has no BOM")
            })?;
            std::str::from_utf8(body)
                .map(str::to_owned)
                .map_err(|_| SymbolError::new(SymbolErrorCode::SourceUnreadable, "BOM file contains invalid UTF-8"))
        }
        FileEncoding::Latin1 => Ok(bytes.iter().map(|byte| char::from(*byte)).collect()),
    }
}

fn detect_line_ending(text: &str) -> LineEnding {
    let crlf = text.as_bytes().windows(2).filter(|pair| *pair == b"\r\n").count();
    let lf = text.as_bytes().iter().filter(|byte| **byte == b'\n').count();
    if crlf == 0 {
        LineEnding::Lf
    } else if crlf == lf {
        LineEnding::Crlf
    } else {
        LineEnding::Mixed
    }
}

fn position_error(message: &str) -> SymbolError {
    SymbolError::new(SymbolErrorCode::PositionInvalid, message)
}
