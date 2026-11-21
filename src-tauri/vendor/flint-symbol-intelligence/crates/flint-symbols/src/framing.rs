//! Bounded LSP `Content-Length` framing.
//!
//! Hard limits from specification Section 16.1: an 8 KiB header block, a
//! 32 MiB body, and JSON nesting of at most 128 after parsing. Every
//! violation is the typed `symbol_protocol_violation`; a partial parse is
//! never treated as a semantic response.
//!
//! [`FramedReader`] owns its byte buffer, so fragmented headers, fragmented
//! bodies, multiple frames per read, and trailing bytes after a header all
//! survive across calls.

use crate::error::{SymbolError, SymbolErrorCode};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const MAX_HEADER_BYTES: usize = 8 * 1024;
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_JSON_NESTING: usize = 128;

pub(crate) fn protocol_violation(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::ProtocolViolation, message)
}

enum Extract {
    NeedMoreData,
    Frame(Vec<u8>),
    Fatal(SymbolError),
}

/// Stateful framed-message reader over one byte stream.
pub struct FramedReader<R> {
    inner: R,
    buffer: Vec<u8>,
}

impl<R: AsyncRead + Unpin> FramedReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            buffer: Vec::with_capacity(8192),
        }
    }

    pub fn into_inner(self) -> R {
        self.inner
    }

    /// Read one framed message. Returns `None` only on a clean EOF between
    /// frames; an EOF inside a header or body is a fatal violation.
    pub async fn read_frame(&mut self) -> Result<Option<Vec<u8>>, SymbolError> {
        loop {
            match self.extract() {
                Extract::NeedMoreData => {}
                Extract::Frame(frame) => return Ok(Some(frame)),
                Extract::Fatal(error) => return Err(error),
            }
            let mut chunk = [0u8; 8192];
            let read = self
                .inner
                .read(&mut chunk)
                .await
                .map_err(|error| protocol_violation(format!("read failed: {error}")))?;
            if read == 0 {
                if self.buffer.is_empty() {
                    return Ok(None);
                }
                return Err(protocol_violation("stream ended inside a message"));
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }

    fn extract(&mut self) -> Extract {
        let Some(header_end) = self
            .buffer
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .map(|index| index + 4)
        else {
            if self.buffer.len() > MAX_HEADER_BYTES {
                return Extract::Fatal(protocol_violation(
                    "header block exceeds the 8 KiB limit",
                ));
            }
            return Extract::NeedMoreData;
        };
        let header_text = match std::str::from_utf8(&self.buffer[..header_end]) {
            Ok(text) => text,
            Err(_) => {
                return Extract::Fatal(protocol_violation(
                    "header block is not valid ASCII/UTF-8",
                ))
            }
        };

        let mut content_length: Option<usize> = None;
        for line in header_text.split("\r\n") {
            if line.is_empty() {
                continue;
            }
            let Some((name, value)) = line.split_once(':') else {
                return Extract::Fatal(protocol_violation("malformed header line"));
            };
            if name.trim().eq_ignore_ascii_case("content-length") {
                let parsed: usize = match value.trim().parse() {
                    Ok(parsed) => parsed,
                    Err(_) => {
                        return Extract::Fatal(protocol_violation("invalid Content-Length value"))
                    }
                };
                if content_length.replace(parsed).is_some() {
                    return Extract::Fatal(protocol_violation("duplicate Content-Length header"));
                }
            }
            // Other headers (for example Content-Type) are tolerated.
        }
        let Some(length) = content_length else {
            return Extract::Fatal(protocol_violation("missing Content-Length"));
        };
        if length > MAX_BODY_BYTES {
            return Extract::Fatal(protocol_violation(format!(
                "declared body of {length} bytes exceeds the 32 MiB limit"
            )));
        }

        let total = header_end + length;
        if self.buffer.len() < total {
            return Extract::NeedMoreData;
        }
        let frame = self.buffer[header_end..total].to_vec();
        self.buffer.drain(..total);
        Extract::Frame(frame)
    }
}

/// Decode one framed body: UTF-8, well-formed JSON, and nesting depth within
/// the hard limit. Any failure is a fatal protocol violation.
pub fn decode_message(body: &[u8]) -> Result<Value, SymbolError> {
    let text = std::str::from_utf8(body).map_err(|_| protocol_violation("body is not UTF-8"))?;
    let value: Value =
        serde_json::from_str(text).map_err(|error| protocol_violation(format!("malformed JSON: {error}")))?;
    ensure_nesting(&value, 1)?;
    Ok(value)
}

fn ensure_nesting(value: &Value, depth: usize) -> Result<(), SymbolError> {
    if depth > MAX_JSON_NESTING {
        return Err(protocol_violation(format!(
            "JSON nesting exceeds {MAX_JSON_NESTING}"
        )));
    }
    match value {
        Value::Array(items) => {
            for item in items {
                ensure_nesting(item, depth + 1)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for item in map.values() {
                ensure_nesting(item, depth + 1)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Frame and write one message.
pub async fn write_message(
    writer: &mut (impl AsyncWrite + Unpin),
    message: &Value,
) -> Result<(), SymbolError> {
    let body =
        serde_json::to_vec(message).map_err(|error| protocol_violation(format!("encode failed: {error}")))?;
    writer
        .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
        .await
        .map_err(|error| SymbolError::new(SymbolErrorCode::ServerCrashed, format!("header write failed: {error}")))?;
    writer
        .write_all(&body)
        .await
        .map_err(|error| SymbolError::new(SymbolErrorCode::ServerCrashed, format!("body write failed: {error}")))?;
    writer
        .flush()
        .await
        .map_err(|error| SymbolError::new(SymbolErrorCode::ServerCrashed, format!("flush failed: {error}")))?;
    Ok(())
}
