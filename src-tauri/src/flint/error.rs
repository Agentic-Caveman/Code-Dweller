use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// I2 — every denial teaches. A machine-readable pointer from a denied or
/// failed command to the sanctioned alternative (or the human path to a
/// grant). The repair harness and tool-result envelope render it verbatim, so
/// the steer survives any harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Steer {
    /// Steer class: `builtin_alias`, `request_capability`, `policy`,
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
    IsDirectory,
    AlreadyExists,
    SameFile,
    DirectoryNotEmpty,
    InvalidInput,
    Other,
}

impl From<std::io::ErrorKind> for IoFailure {
    fn from(kind: std::io::ErrorKind) -> Self {
        match kind {
            std::io::ErrorKind::NotFound => IoFailure::NotFound,
            std::io::ErrorKind::PermissionDenied => IoFailure::PermissionDenied,
            std::io::ErrorKind::NotADirectory => IoFailure::NotADirectory,
            std::io::ErrorKind::IsADirectory => IoFailure::IsDirectory,
            std::io::ErrorKind::AlreadyExists => IoFailure::AlreadyExists,
            std::io::ErrorKind::DirectoryNotEmpty => IoFailure::DirectoryNotEmpty,
            _ => IoFailure::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlintExecutionOutcome {
    Completed,
    Failed,
    Denied,
    Cancelled,
    SinkFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlintEvidenceEventKind {
    AuthorizationDecision,
    CapabilityResolution,
    OperationStarted,
    OperationFinished,
    OperationFailed,
    OperationCancelled,
    ExecutionTerminated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlintOwnedOutput {
    pub observed_bytes: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forwarded_from: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlintSemanticOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_operation_id: Option<String>,
    pub observed_bytes: u64,
    pub sha256: String,
    pub retained: String,
    pub display: String,
    pub retention_truncated: bool,
    pub display_truncated: bool,
    pub aggregate: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forwarded_from: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlintEvidenceEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_security: Option<serde_json::Value>,
    pub request_id: String,
    pub execution_id: String,
    pub sequence: u64,
    pub kind: FlintEvidenceEventKind,
    pub operation_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_operation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pipeline_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<FlintErrorCode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<FlintExecutionOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout: Option<FlintOwnedOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr: Option<FlintOwnedOutput>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partial_mutations: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlintExecutionErrorSummary {
    pub code: FlintErrorCode,
    pub message: String,
    pub offset: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub construct: Option<String>,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steer: Option<Steer>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlintSinkStatus {
    NotConfigured,
    NoReportedFailure,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlintExecutionResult {
    pub request_id: String,
    pub execution_id: String,
    pub outcome: FlintExecutionOutcome,
    pub cleanup_complete: bool,
    pub sink_status: FlintSinkStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sink_failure: Option<String>,
    pub evidence: Vec<FlintEvidenceEvent>,
    pub stdout: FlintSemanticOutput,
    pub stderr: FlintSemanticOutput,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_error: Option<FlintExecutionErrorSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PartialExecutionOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Proof that a mutation failed at an ordinary operand boundary, before
/// publication, or in one atomic namespace operation. A raw OS error alone
/// is not proof: host authorization and transaction failures can carry an
/// OS error too. Only the IO implementation may attach this internal tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MutationOperand {
    Target,
    Source,
    Destination,
    BlockingAncestor(PathBuf),
    DirectoryDestination,
    SelfTree,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partial_mutations: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_result: Option<Box<FlintExecutionResult>>,
    /// Shell-language termination status, independent of a native process.
    /// Absent for policy, containment, capability and infrastructure errors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_exit_code: Option<i32>,
    #[serde(skip)]
    pub(crate) required_parameter_failure: bool,
    #[serde(skip)]
    pub(crate) partial_output: Option<PartialExecutionOutput>,
    /// Internal distinction between an individual path denial and loss of
    /// the read authority needed by the entire execution.
    #[serde(skip)]
    pub(crate) read_authority_unavailable: bool,
    #[serde(skip)]
    pub(crate) mutation_operand: Option<MutationOperand>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlintErrorCode {
    ParseFailed,
    UnsupportedConstruct,
    /// A valid command was intentionally not attempted because Code Dweller's
    /// canonical tool preference applies in this context. Unlike
    /// `UnsupportedConstruct`, this is not a syntax/grammar failure and may be
    /// bypassed by trusted user or project intent.
    PreferenceRedirect,
    ExpansionFailed,
    PolicyDenied,
    IoDenied,
    /// A real external capability with positive executable or acquisition
    /// evidence exists, but it is not currently granted.
    CapabilityRequired,
    /// No builtin, compatibility form, executable evidence, or acquisition
    /// metadata identifies this command. This is not an approval state.
    CapabilityUnknown,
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
            partial_mutations: Vec::new(),
            execution_result: None,
            shell_exit_code: None,
            required_parameter_failure: false,
            partial_output: None,
            read_authority_unavailable: false,
            mutation_operand: None,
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
            partial_mutations: Vec::new(),
            execution_result: None,
            shell_exit_code: None,
            required_parameter_failure: false,
            partial_output: None,
            read_authority_unavailable: false,
            mutation_operand: None,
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
            partial_mutations: Vec::new(),
            execution_result: None,
            shell_exit_code: None,
            required_parameter_failure: false,
            partial_output: None,
            read_authority_unavailable: false,
            mutation_operand: None,
        }
    }

    pub(crate) fn required_parameter(message: String, stderr: Vec<u8>) -> Self {
        let mut error = Self::runtime(FlintErrorCode::ExpansionFailed, message);
        error.shell_exit_code = Some(127);
        error.required_parameter_failure = true;
        error.with_partial_output(Vec::new(), stderr)
    }

    /// Attach the filesystem reason. Used only by the IO layer, at the one
    /// place a `std::io::Error` is converted.
    pub fn with_io_failure(mut self, failure: IoFailure) -> Self {
        self.io_failure = Some(failure);
        self
    }

    pub(crate) fn at_mutation_operand(mut self, operand: MutationOperand) -> Self {
        // PermissionDenied can originate from the host's write/delete
        // authorization. Other can represent a failed journal or lost
        // authority. Neither is a recoverable shell operand error.
        if self.code == FlintErrorCode::ExecutionFailed && self.partial_mutations.is_empty()
            && matches!(self.io_failure, Some(IoFailure::NotFound | IoFailure::NotADirectory |
                IoFailure::IsDirectory | IoFailure::AlreadyExists | IoFailure::SameFile |
                IoFailure::DirectoryNotEmpty | IoFailure::InvalidInput))
            && self.mutation_operand.is_none() {
            self.mutation_operand = Some(operand);
        }
        self
    }

    pub fn with_steer(mut self, steer: Steer) -> Self {
        self.steer = Some(steer);
        self
    }

    pub fn with_partial_mutations(mut self, paths: Vec<PathBuf>) -> Self {
        self.partial_mutations = paths;
        self
    }

    pub(crate) fn with_partial_output(
        mut self,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    ) -> Self {
        self.partial_output = Some(PartialExecutionOutput { stdout, stderr });
        self
    }

    pub(crate) fn with_execution_result(mut self, result: FlintExecutionResult) -> Self {
        self.execution_result = Some(Box::new(result));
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
