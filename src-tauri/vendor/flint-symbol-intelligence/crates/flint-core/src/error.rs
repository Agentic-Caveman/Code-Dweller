use crate::ast::Span;
use crate::steer::Steer;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    ParseError,
    UnsupportedConstruct,
    PreferenceRedirect,
    InvalidExpansion,
    ArithmeticError,
    InvalidPath,
    IoDenied,
    PolicyDenied,
    ApprovalRequired,
    UnsupportedOption,
    CapabilityRequired,
    CapabilityUnknown,
    /// A command head that is structurally invalid for capability
    /// projection (for example a flag word reaching the resolver as a
    /// command name). Distinct from `CapabilityUnknown`: the name was
    /// never a candidate command at all.
    CapabilityDenied,
    CapabilityDrift,
    CapabilitySpawnFailed,
    ExecutionFailed,
    NetworkDenied,
    SecretEgressDenied,
    NetworkLimitExceeded,
    ArchiveLimitExceeded,
    TimedOut,
    Cancelled,
    OutputLimitExceeded,
    CleanupFailed,
    InternalError,
}

/// The filesystem reason carried with an operational I/O failure. Authorization
/// and confinement refusals remain `IoDenied`/`PolicyDenied` and have no reason
/// here, so command flags such as `rm -f` cannot suppress a refusal.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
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
            std::io::ErrorKind::NotFound => Self::NotFound,
            std::io::ErrorKind::PermissionDenied => Self::PermissionDenied,
            std::io::ErrorKind::NotADirectory => Self::NotADirectory,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FlintError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_failure: Option<IoFailure>,
    pub span: Option<Span>,
    pub construct: Option<String>,
    pub steer: Option<Steer>,
    pub cleanup_complete: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partial_mutations: Vec<PathBuf>,
}

impl FlintError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            io_failure: None,
            span: None,
            construct: None,
            steer: None,
            cleanup_complete: None,
            partial_mutations: Vec::new(),
        }
    }
    pub fn at(mut self, span: Span) -> Self {
        self.span = Some(span);
        self
    }
    pub fn with_io_failure(mut self, failure: IoFailure) -> Self {
        self.io_failure = Some(failure);
        self
    }
    pub fn construct(mut self, name: impl Into<String>) -> Self {
        self.construct = Some(name.into());
        self
    }
    pub fn with_steer(mut self, steer: Steer) -> Self {
        self.steer = Some(steer);
        self
    }
    pub fn cleanup(mut self, complete: bool) -> Self {
        self.cleanup_complete = Some(complete);
        self
    }
    pub fn partial_mutations(mut self, paths: Vec<PathBuf>) -> Self {
        self.partial_mutations = paths;
        self
    }
    pub fn details(&self) -> BTreeMap<String, String> {
        BTreeMap::from([(String::from("code"), self.code.to_string())])
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = match self {
            Self::ParseError => "parse_error",
            Self::UnsupportedConstruct => "unsupported_construct",
            Self::PreferenceRedirect => "preference_redirect",
            Self::InvalidExpansion => "invalid_expansion",
            Self::ArithmeticError => "arithmetic_error",
            Self::InvalidPath => "invalid_path",
            Self::IoDenied => "io_denied",
            Self::PolicyDenied => "policy_denied",
            Self::ApprovalRequired => "approval_required",
            Self::UnsupportedOption => "unsupported_option",
            Self::CapabilityRequired => "capability_required",
            Self::CapabilityUnknown => "capability_unknown",
            Self::CapabilityDenied => "capability_denied",
            Self::CapabilityDrift => "capability_drift",
            Self::CapabilitySpawnFailed => "capability_spawn_failed",
            Self::ExecutionFailed => "execution_failed",
            Self::NetworkDenied => "network_denied",
            Self::SecretEgressDenied => "secret_egress_denied",
            Self::NetworkLimitExceeded => "network_limit_exceeded",
            Self::ArchiveLimitExceeded => "archive_limit_exceeded",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
            Self::OutputLimitExceeded => "output_limit_exceeded",
            Self::CleanupFailed => "cleanup_failed",
            Self::InternalError => "internal_error",
        };
        f.write_str(value)
    }
}
impl fmt::Display for FlintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)?;
        if let Some(construct) = &self.construct {
            write!(f, " (construct: {construct})")?;
        }
        Ok(())
    }
}
impl std::error::Error for FlintError {}
