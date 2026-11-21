//! Host-neutral name paths with segment escaping and overload disambiguation.

use crate::error::{SymbolError, SymbolErrorCode};

fn escape_segment(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

fn unescape_segment(segment: &str) -> String {
    segment.replace("~1", "/").replace("~0", "~")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameMatchMode {
    Exact,
    Substring,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamePath {
    absolute: bool,
    text: String,
    segments: Vec<String>,
}

impl NamePath {
    pub fn parse(text: &str) -> Result<Self, SymbolError> {
        let invalid = || {
            SymbolError::new(
                SymbolErrorCode::RequestInvalid,
                format!("invalid name path: {text:?}"),
            )
        };
        if text.is_empty() {
            return Err(invalid());
        }
        let (absolute, body) = match text.strip_prefix('/') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        if body.is_empty() {
            return Err(invalid());
        }
        let mut segments = Vec::new();
        for raw in body.split('/') {
            if raw.is_empty() {
                return Err(invalid());
            }
            segments.push(unescape_segment(raw));
        }
        Ok(Self {
            absolute,
            text: text.to_string(),
            segments,
        })
    }

    pub fn from_segments<I, S>(absolute: bool, segments: I) -> Result<Self, SymbolError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let raw_segments = segments
            .into_iter()
            .map(|segment| segment.as_ref().to_string())
            .collect::<Vec<_>>();
        if raw_segments.is_empty() || raw_segments.iter().any(|segment| segment.is_empty()) {
            return Err(SymbolError::new(
                SymbolErrorCode::RequestInvalid,
                "name path segments must not be empty",
            ));
        }
        let escaped = raw_segments
            .iter()
            .map(|segment| escape_segment(segment))
            .collect::<Vec<_>>()
            .join("/");
        let text = if absolute {
            format!("/{escaped}")
        } else {
            escaped
        };
        Ok(Self {
            absolute,
            text,
            segments: raw_segments,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn segments(&self) -> Vec<&str> {
        self.segments.iter().map(String::as_str).collect()
    }

    pub fn matches(&self, full: &NamePath, mode: NameMatchMode) -> bool {
        if self.segments.is_empty() || full.segments.len() < self.segments.len() {
            return false;
        }
        match mode {
            NameMatchMode::Exact => {
                if self.absolute {
                    full.absolute && self.segments == full.segments
                } else {
                    let tail = &full.segments[full.segments.len() - self.segments.len()..];
                    *tail == self.segments
                }
            }
            NameMatchMode::Substring => {
                let head = self.segments.len() - 1;
                let tail = &full.segments[full.segments.len() - self.segments.len()..];
                if tail[..head] != self.segments[..head] {
                    return false;
                }
                tail[head].contains(&self.segments[head])
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverloadCandidate {
    pub segment: String,
    pub position: String,
}

impl OverloadCandidate {
    pub fn new(segment: impl Into<String>, position: impl Into<String>) -> Self {
        Self {
            segment: segment.into(),
            position: position.into(),
        }
    }
}

fn sort_key(candidate: &OverloadCandidate) -> (String, u64, u64, String) {
    let mut parts = candidate.position.splitn(3, ':');
    let line = parts.next().unwrap_or("").parse().unwrap_or(0);
    let column = parts.next().unwrap_or("").parse().unwrap_or(0);
    (
        candidate.segment.clone(),
        line,
        column,
        parts.next().unwrap_or("").to_string(),
    )
}

pub fn disambiguate_overloads(candidates: &[OverloadCandidate]) -> Vec<OverloadCandidate> {
    let mut sorted = candidates.to_vec();
    sorted.sort_by_key(sort_key);
    let mut result = Vec::with_capacity(sorted.len());
    for group in sorted.chunk_by(|left, right| left.segment == right.segment) {
        if group.len() > 1 {
            for (offset, candidate) in group.iter().enumerate() {
                let mut candidate = candidate.clone();
                candidate.segment = format!("{}[{offset}]", candidate.segment);
                result.push(candidate);
            }
        } else {
            result.extend(group.iter().cloned());
        }
    }
    result
}
