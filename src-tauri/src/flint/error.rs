use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlintError {
    pub code: FlintErrorCode,
    pub message: String,
    pub offset: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub construct: Option<String>,
    pub retryable: bool,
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
}

impl FlintError {
    pub fn parse(message: impl Into<String>, offset: usize) -> Self {
        Self {
            code: FlintErrorCode::ParseFailed,
            message: message.into(),
            offset,
            construct: None,
            retryable: true,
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
        }
    }

    pub fn runtime(code: FlintErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            offset: 0,
            construct: None,
            retryable: true,
        }
    }
}

impl std::fmt::Display for FlintError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} (at byte {})", self.message, self.offset)
    }
}

impl std::error::Error for FlintError {}
