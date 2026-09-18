use serde::{Deserialize, Serialize};

/// I2 — every denial teaches. A machine-readable pointer from a denied or
/// failed command to the sanctioned alternative (or the human path to a
/// grant). The repair harness and tool-result envelope render it verbatim, so
/// the steer survives any harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Steer {
    /// Steer class: `builtin_alias`, `capability_grant`, `policy`,
    /// `unknown_command`, `flag_subset`, `windows_path_quoting`, `user_denied`.
    pub kind: String,
    /// The sanctioned command or flow to use instead, when one exists.
    #[serde(rename = "use", skip_serializing_if = "Option::is_none")]
    pub use_instead: Option<String>,
    /// A ready-to-run example of the sanctioned path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example: Option<String>,
    /// Human-readable context (e.g. the user's deny-always reason).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Steer {
    pub fn new(kind: &str) -> Self {
        Self {
            kind: kind.to_string(),
            use_instead: None,
            example: None,
            note: None,
        }
    }

    pub fn use_instead(mut self, value: impl Into<String>) -> Self {
        self.use_instead = Some(value.into());
        self
    }

    pub fn example(mut self, value: impl Into<String>) -> Self {
        self.example = Some(value.into());
        self
    }

    pub fn note(mut self, value: impl Into<String>) -> Self {
        self.note = Some(value.into());
        self
    }

    /// One-line rendering appended to denial messages so the lesson reaches
    /// the model even through a harness that only forwards `message`.
    pub fn render(&self) -> String {
        let mut parts = Vec::new();
        if let Some(use_instead) = &self.use_instead {
            parts.push(format!("use {use_instead}"));
        }
        if let Some(example) = &self.example {
            parts.push(format!("e.g. {example}"));
        }
        if let Some(note) = &self.note {
            parts.push(note.clone());
        }
        if parts.is_empty() {
            format!("steer: {}", self.kind)
        } else {
            format!("steer: {}", parts.join("; "))
        }
    }
}

/// Why a filesystem operation failed, kept as a TYPE rather than as prose.
///
/// FLINT-CD-003. `io_error` used to format a `std::io::Error` into a message
/// and drop its `ErrorKind`, so by the time a builtin saw the failure the only
/// thing left was English. `cd` could not tell "there is nothing here" from
/// "you may not enter this" and reported both as missing, where the reference
/// says `Permission denied` for the second.
///
/// Deliberately NOT a mirror of `std::io::ErrorKind`: only the distinctions a
/// builtin diagnostic actually turns on are named, and `Other` stays `Other`
/// rather than inviting a guess at a reason nobody measured.
///
/// This is NOT the authorization channel. Broker and confinement denials are
/// `FlintErrorCode::IoDenied`, they are decided before the filesystem is ever
/// touched, and they are not representable here — so no builtin can reach for
/// an `IoFailure` and accidentally downgrade a refusal into a recoverable
/// operand error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IoFailure {
    NotFound,
    PermissionDenied,
    NotADirectory,
    Other,
}

impl From<std::io::ErrorKind> for IoFailure {
    fn from(kind: std::io::ErrorKind) -> Self {
        match kind {
            std::io::ErrorKind::NotFound => IoFailure::NotFound,
            std::io::ErrorKind::PermissionDenied => IoFailure::PermissionDenied,
            std::io::ErrorKind::NotADirectory => IoFailure::NotADirectory,
            _ => IoFailure::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlintError {
    pub code: FlintErrorCode,
    pub message: String,
    /// The filesystem reason, when this error came from one. `None` for every
    /// error that is not a filesystem failure, authorization denials included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_failure: Option<IoFailure>,
    pub offset: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub construct: Option<String>,
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer: Option<Steer>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlintErrorCode {
    ParseFailed,
    UnsupportedConstruct,
    ExpansionFailed,
    PolicyDenied,
    IoDenied,
    CapabilityDenied,
    ExecutionFailed,
    /// A builtin ran past the deadline it was given -- either `timeout N` or
    /// the foreground execution budget. Distinct so the executor can render it
    /// as exit 124 rather than a generic failure.
    TimedOut,
}

impl FlintError {
    pub fn parse(message: impl Into<String>, offset: usize) -> Self {
        Self {
            code: FlintErrorCode::ParseFailed,
            message: message.into(),
            offset,
            construct: None,
            retryable: true,
            steer: None,
            io_failure: None,
        }
    }

    pub fn unsupported(construct: impl Into<String>, offset: usize) -> Self {
        let construct = construct.into();
        Self {
            code: FlintErrorCode::UnsupportedConstruct,
            message: format!(
                "Flint does not support {construct}; rewrite using the supported batch-shell subset"
            ),
            offset,
            construct: Some(construct),
            retryable: true,
            steer: None,
            io_failure: None,
        }
    }

    pub fn runtime(code: FlintErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            offset: 0,
            construct: None,
            retryable: true,
            steer: None,
            io_failure: None,
        }
    }

    /// Attach the filesystem reason. Used only by the IO layer, at the one
    /// place a `std::io::Error` is converted.
    pub fn with_io_failure(mut self, failure: IoFailure) -> Self {
        self.io_failure = Some(failure);
        self
    }

    pub fn with_steer(mut self, steer: Steer) -> Self {
        self.steer = Some(steer);
        self
    }
}

impl std::fmt::Display for FlintError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} (at byte {})", self.message, self.offset)?;
        if let Some(steer) = &self.steer {
            write!(formatter, " [{}]", steer.render())?;
        }
        Ok(())
    }
}

impl std::error::Error for FlintError {}
