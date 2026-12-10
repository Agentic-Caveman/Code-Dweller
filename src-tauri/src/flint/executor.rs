use super::{
    ast::{AndOrOp, Pipeline, RedirectionKind, Script, SimpleCommand},
    builtins::{self, BuiltinContext, CommandResult},
    error::{
        FlintError, FlintErrorCode, FlintEvidenceEvent, FlintEvidenceEventKind,
        FlintExecutionErrorSummary, FlintExecutionOutcome, FlintExecutionResult, FlintOwnedOutput,
        FlintSemanticOutput, FlintSinkStatus,
    },
    expand::{assignment_name, expand_word_in_context, source_has_brace_expansion, ExpansionStatus},
    fetch,
    host::{FlintHost, FlintOutputSink},
    http::NetworkEvidence,
    io::{resolve_path, EffectKind, FlintIo, PreparedRedirectionWrite, RedirectionInputIdentity},
    manifest::CapabilityManifest,
    parser,
    semantics::InspectablePayload,
    policy, steer,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::{mpsc::{self, Receiver}, Arc},
    time::{Duration, Instant},
};

const PRESENTATION_LIMIT: usize = 24_000;
const EVIDENCE_RETENTION_LIMIT: usize = 256_000;
type PresentationFilter = fn(&str) -> Option<String>;
const PRESENTATION_FILTERS: &[(&[&str], PresentationFilter)] = &[
    (&["cargo", "rustc"], rust_diagnostic_filter),
    (&["git"], git_output_filter),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandEvidence {
    pub node_id: u64,
    pub pipeline_id: u64,
    pub command: String,
    pub argv: Vec<String>,
    pub shell_exit_code: i32,
    pub native_exit_code: Option<u32>,
    pub duration_ms: u64,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
    pub gate_decision: String,
    pub capability: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owned_stdout: Option<FlintOwnedOutput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owned_stderr: Option<FlintOwnedOutput>,
    /// WS-A effect ledger: method/host/status/bytes for network builtins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkEvidence>,
}

#[derive(Debug, Clone)]
pub struct FlintOutput {
    pub shell_exit_code: i32,
    pub native_exit_code: Option<u32>,
    pub stdout: String,
    pub stderr: String,
    pub raw_stdout: String,
    pub raw_stderr: String,
    pub evidence: Vec<CommandEvidence>,
    pub execution_result: FlintExecutionResult,
}

#[derive(Debug, Clone)]
struct ExecutionIdentity {
    request_id: String,
    execution_id: String,
}

fn new_execution_identity(host: &dyn FlintHost) -> ExecutionIdentity {
    let request_id = host
        .request_id()
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
    ExecutionIdentity {
        request_id,
        execution_id: uuid::Uuid::new_v4().simple().to_string(),
    }
}

#[derive(Debug, Clone)]
struct OperationIdentity {
    operation_id: String,
    parent_operation_id: Option<String>,
    node_id: Option<u64>,
    pipeline_id: Option<u64>,
    command: Option<String>,
}

impl OperationIdentity {
    fn command(scope: &str, command: &SimpleCommand, pipeline_id: u64) -> Self {
        Self {
            operation_id: format!("{scope}/node:{}", command.id),
            parent_operation_id: Some(scope.to_string()),
            node_id: Some(command.id),
            pipeline_id: Some(pipeline_id),
            command: command.words.first().map(|word| word.raw.clone()),
        }
    }

    fn child(&self, component: &str, command: Option<String>) -> Self {
        Self {
            operation_id: format!("{}/{component}", self.operation_id),
            parent_operation_id: Some(self.operation_id.clone()),
            node_id: None,
            pipeline_id: self.pipeline_id,
            command,
        }
    }

    fn with_command(&self, command: impl Into<String>) -> Self {
        let mut identity = self.clone();
        identity.command = Some(command.into());
        identity
    }

    fn event(&self, kind: FlintEvidenceEventKind) -> FlintEvidenceEvent {
        FlintEvidenceEvent {
            execution_security: None,
            request_id: String::new(),
            execution_id: String::new(),
            sequence: 0,
            kind,
            operation_id: self.operation_id.clone(),
            parent_operation_id: self.parent_operation_id.clone(),
            node_id: self.node_id,
            pipeline_id: self.pipeline_id,
            command: self.command.clone(),
            decision: None,
            resolution: None,
            capability: None,
            shell_exit_code: None,
            error_code: None,
            outcome: None,
            stdout: None,
            stderr: None,
            partial_mutations: Vec::new(),
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

fn outcome_for_error(error: &FlintError, sink_failed: bool) -> FlintExecutionOutcome {
    if sink_failed {
        return FlintExecutionOutcome::SinkFailed;
    }
    match error.code {
        FlintErrorCode::PolicyDenied
        | FlintErrorCode::IoDenied
        | FlintErrorCode::CapabilityRequired
        | FlintErrorCode::CapabilityDenied
        | FlintErrorCode::CapabilityUnknown => FlintExecutionOutcome::Denied,
        FlintErrorCode::TimedOut => FlintExecutionOutcome::Cancelled,
        _ => FlintExecutionOutcome::Failed,
    }
}

fn owned_output(bytes: &[u8], forwarded_from: Vec<String>) -> FlintOwnedOutput {
    FlintOwnedOutput {
        observed_bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        sha256: sha256_hex(bytes),
        forwarded_from,
    }
}

fn semantic_output(
    bytes: &[u8],
    command: &str,
    forwarded_from: Vec<String>,
) -> FlintSemanticOutput {
    let text = String::from_utf8_lossy(bytes).into_owned();
    let retained = retain_evidence(&text);
    let shaped = shape_output_with_limit(command, &text, PRESENTATION_LIMIT);
    FlintSemanticOutput {
        owner_operation_id: Some("execution".to_string()),
        observed_bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        sha256: sha256_hex(bytes),
        retention_truncated: text.chars().count() > EVIDENCE_RETENTION_LIMIT,
        display: shaped.value,
        display_truncated: shaped.truncated,
        retained,
        aggregate: true,
        forwarded_from,
    }
}

fn execution_error_summary(error: &FlintError) -> FlintExecutionErrorSummary {
    FlintExecutionErrorSummary {
        code: error.code,
        message: error.message.clone(),
        offset: error.offset,
        construct: error.construct.clone(),
        retryable: error.retryable,
        steer: error.steer.clone(),
    }
}

fn append_partial_mutations(mut error: FlintError, completed: &[PathBuf]) -> FlintError {
    for path in completed {
        if !error.partial_mutations.contains(path) { error.partial_mutations.push(path.clone()); }
    }
    error
}

fn append_partial_output(
    error: FlintError,
    stdout_prefix: &[u8],
    stderr_prefix: &[u8],
) -> FlintError {
    let mut stdout = stdout_prefix.to_vec();
    let mut stderr = stderr_prefix.to_vec();
    if let Some(partial) = error.partial_output.as_ref() {
        stdout.extend_from_slice(&partial.stdout);
        stderr.extend_from_slice(&partial.stderr);
    }
    error.with_partial_output(stdout, stderr)
}

fn build_execution_result(
    identity: &ExecutionIdentity,
    outcome: FlintExecutionOutcome,
    cleanup_complete: bool,
    sink_status: FlintSinkStatus,
    sink_failure: Option<String>,
    events: &mut Vec<FlintEvidenceEvent>,
    stdout: &[u8],
    stderr: &[u8],
    command: &str,
    error: Option<&FlintError>,
) -> FlintExecutionResult {
    let forwarded_stdout: Vec<String> = events
        .iter()
        .filter_map(|event| event.stdout.as_ref())
        .flat_map(|output| output.forwarded_from.iter().cloned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let forwarded_stderr: Vec<String> = events
        .iter()
        .filter_map(|event| event.stderr.as_ref())
        .flat_map(|output| output.forwarded_from.iter().cloned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let stdout_owned = owned_output(stdout, forwarded_stdout.clone());
    let stderr_owned = owned_output(stderr, forwarded_stderr.clone());
    events.push(FlintEvidenceEvent {
        execution_security: None,
        request_id: identity.request_id.clone(),
        execution_id: identity.execution_id.clone(),
        sequence: 0,
        kind: FlintEvidenceEventKind::ExecutionTerminated,
        operation_id: "execution".to_string(),
        parent_operation_id: None,
        node_id: None,
        pipeline_id: None,
        command: None,
        decision: None,
        resolution: None,
        capability: None,
        shell_exit_code: error.and_then(|value| value.shell_exit_code),
        error_code: error.map(|value| value.code),
        outcome: Some(outcome),
        stdout: Some(stdout_owned),
        stderr: Some(stderr_owned),
        partial_mutations: error.map(|value| value.partial_mutations.clone()).unwrap_or_default(),
    });
    for (index, event) in events.iter_mut().enumerate() {
        event.request_id.clone_from(&identity.request_id);
        event.execution_id.clone_from(&identity.execution_id);
        event.sequence = u64::try_from(index + 1).unwrap_or(u64::MAX);
    }
    FlintExecutionResult {
        request_id: identity.request_id.clone(),
        execution_id: identity.execution_id.clone(),
        outcome,
        cleanup_complete,
        sink_status,
        sink_failure,
        evidence: std::mem::take(events),
        stdout: semantic_output(stdout, command, forwarded_stdout),
        stderr: semantic_output(stderr, command, forwarded_stderr),
        terminal_error: error.map(execution_error_summary),
    }
}

fn pre_dispatch_failure(
    error: FlintError,
    identity: &ExecutionIdentity,
    sink_configured: bool,
) -> FlintError {
    let sink_status = if sink_configured {
        FlintSinkStatus::NoReportedFailure
    } else {
        FlintSinkStatus::NotConfigured
    };
    let mut events = Vec::new();
    let outcome = outcome_for_error(&error, false);
    let root = OperationIdentity {
        operation_id: "execution".to_string(),
        parent_operation_id: None,
        node_id: None,
        pipeline_id: None,
        command: None,
    };
    events.push(root.event(FlintEvidenceEventKind::OperationStarted));
    let mut failed = root.event(FlintEvidenceEventKind::OperationFailed);
    failed.error_code = Some(error.code);
                    failed.shell_exit_code = error.shell_exit_code;
    failed.outcome = Some(outcome);
    events.push(failed);
    let execution = build_execution_result(
        identity,
        outcome,
        true,
        sink_status,
        None,
        &mut events,
        &[],
        &[],
        "",
        Some(&error),
    );
    error.with_execution_result(execution)
}

/// Parsed, policy-gated, capability-resolved Flint input. Preparation performs
/// no command execution and can be held across the user permission prompt so
/// approval cannot silently resolve a different executable later.
#[derive(Debug, Clone)]
pub struct FlintPreparedCommand {
    command: String,
    script: Script,
    manifest: CapabilityManifest,
    payload_refinement: Option<PayloadRefinementBinding>,
}

#[derive(Debug, Clone)]
struct PayloadRefinementBinding {
    cwd_identity: String,
    payload_path: PathBuf,
    payload_identity: String,
    payload_digest: Vec<u8>,
    executable_name: String,
    argv: Vec<String>,
    executable_path: PathBuf,
    executable_identity: String,
    executable_digest: Vec<u8>,
}

impl FlintPreparedCommand {
    /// A conservative proof that this script cannot launch an external child.
    /// Such a command can be transferred to Code Dweller's managed in-process
    /// background runner without requiring a durable OS process identity.
    pub fn runs_inline_only(&self) -> bool {
        fn inline_pipeline(pipeline: &Pipeline) -> bool {
            !pipeline.commands.is_empty() && pipeline.commands.iter().all(|command| {
                let Some(name) = command.words.first().map(|word| word.raw.as_str()) else {
                    return false;
                };
                // These dispatch other commands; a builtin head alone does
                // not prove its arguments or substitutions are also builtin.
                super::builtins::is_builtin(name)
                    && !matches!(name, "env" | "xargs" | "timeout")
                    && command.words.iter().chain(command.redirections.iter().map(|r| &r.target))
                        .all(|word| !word.raw.contains('$') && !word.raw.contains('`'))
            })
        }
        !self.script.lists.is_empty() && self.script.lists.iter().all(|list| {
            inline_pipeline(&list.first) && list.rest.iter().all(|(_, pipeline)| inline_pipeline(pipeline))
        })
    }

    /// Bind authorization that relied on host-only payload inspection to the
    /// exact prepared execution. The parsed script/argv and manifest are already
    /// immutable in this prepared value; this binding pins every mutable
    /// filesystem identity that could otherwise change across a permission wait.
    pub fn bind_payload_refinement(
        mut self,
        cwd: &Path,
        payload: &InspectablePayload,
        inspected_bytes: &[u8],
        host: &dyn FlintHost,
    ) -> Result<Self, FlintError> {
        let payload_path = PathBuf::from(&payload.path);
        let expected_payload_digest = sha256_bytes(inspected_bytes);
        let current_payload_digest = refinement_path_digest(&payload_path, "payload")?;
        if current_payload_digest != expected_payload_digest {
            return Err(refinement_changed("payload changed before authorization binding"));
        }

        let executable_path = self
            .manifest
            .executable_for(&payload.executable, host)
            .cloned()
            .ok_or_else(|| refinement_changed("refined executable is not pinned in the prepared manifest"))?;
        let executable_digest = refinement_path_digest(&executable_path, "executable")?;
        self.payload_refinement = Some(PayloadRefinementBinding {
            cwd_identity: host.path_identity(cwd),
            payload_identity: host.path_identity(&payload_path),
            payload_path,
            payload_digest: expected_payload_digest,
            executable_name: payload.executable.clone(),
            argv: payload.argv.clone(),
            executable_identity: host.path_identity(&executable_path),
            executable_path,
            executable_digest,
        });
        Ok(self)
    }
}

impl PayloadRefinementBinding {
    fn verify_before_launch(
        &self,
        name: &str,
        args: &[String],
        cwd: &Path,
        executable: &Path,
        host: &dyn FlintHost,
    ) -> Result<(), FlintError> {
        if name != self.executable_name {
            return Ok(());
        }
        if args != self.argv {
            return Err(refinement_changed("refined execution argv changed before launch"));
        }
        if host.path_identity(cwd) != self.cwd_identity {
            return Err(refinement_changed("refined execution working directory changed before launch"));
        }
        if host.path_identity(executable) != self.executable_identity
            || host.path_identity(&self.executable_path) != self.executable_identity
            || refinement_path_digest(executable, "executable")? != self.executable_digest
        {
            return Err(refinement_changed("refined executable changed before launch"));
        }
        if host.path_identity(&self.payload_path) != self.payload_identity
            || refinement_path_digest(&self.payload_path, "payload")? != self.payload_digest
        {
            return Err(refinement_changed("refined payload changed before launch"));
        }
        Ok(())
    }
}

fn sha256_bytes(bytes: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).to_vec()
}

fn refinement_path_digest(path: &Path, label: &str) -> Result<Vec<u8>, FlintError> {
    super::host::sha256_digest(path).map_err(|error| {
        refinement_changed(format!("refined {label} identity could not be verified: {error}"))
    })
}

fn refinement_changed(message: impl Into<String>) -> FlintError {
    FlintError::runtime(FlintErrorCode::PolicyDenied, message)
}

#[derive(Clone)]
struct ShellState {
    cwd: PathBuf,
    logical_cwd: PathBuf,
    env: BTreeMap<String, String>,
    exported: BTreeSet<String>,
    unset_native: BTreeSet<String>,
    /// Set by the `exit` builtin; `run_script` stops the remaining lists when it
    /// is present. Held on the shell rather than returned in a `CommandResult`
    /// because `exit` acts on the shell, not on the command that ran it.
    pending_exit: Option<i32>,
    /// The exit status of the most recently completed foreground pipeline —
    /// what `$?` reads.
    ///
    /// Shell state, not command state, and held in exactly one place. Deriving
    /// it separately in each expansion path is how a plausible-but-stale status
    /// gets published, and a believable wrong status is worse than the literal
    /// `$?` this replaces: the literal is at least visibly wrong.
    ///
    /// Updated after every pipeline completes, which is the same rule bash
    /// applies. A word is expanded before its own command runs, so the value a
    /// command sees is its predecessor's — which is the point.
    last_status: i32,
}

struct PipelineReader {
    receiver: Receiver<Vec<u8>>,
    current: Cursor<Vec<u8>>,
}

#[derive(Clone)]
enum OutputSink {
    Stdout,
    Stderr,
    Discard,
    File {
        descriptor: usize,
        destination: usize,
        append: bool,
    },
}

struct PreparedOutput {
    target: PreparedRedirectionWrite,
    truncate: bool,
    emissions: Vec<(usize, bool, Vec<u8>)>,
}

#[derive(Default)]
struct PreparedRedirections {
    outputs: Vec<PreparedOutput>,
}

impl PreparedRedirections {
    fn output(
        &mut self,
        io: &FlintIo<'_>,
        path: &Path,
        descriptor: usize,
        append: bool,
    ) -> Result<OutputSink, FlintError> {
        io.authorize_path(EffectKind::Write, path);
        let target = io.prepare_redirection_write(path)?;
        if self.outputs.iter().any(|entry| entry.target.identity() == target.identity() && !entry.target.same_object(&target)) {
            return Err(FlintError::runtime(FlintErrorCode::IoDenied, "redirection target changed between descriptor opens"));
        }
        let destination = match self.outputs.iter().position(|entry| entry.target.same_object(&target)) {
            Some(index) => {
                if !self.outputs[index].target.same_link_membership(&target) {
                    return Err(FlintError::runtime(FlintErrorCode::IoDenied, "hard-link membership changed between descriptor opens"));
                }
                self.outputs[index].truncate |= !append;
                index
            }
            None => {
                let index = self.outputs.len();
                self.outputs.push(PreparedOutput { target, truncate: !append, emissions: Vec::new() });
                index
            }
        };
        Ok(OutputSink::File { descriptor, destination, append })
    }

    fn input(&self, io: &FlintIo<'_>, path: &Path) -> Result<(Vec<u8>, RedirectionInputIdentity), FlintError> {
        io.authorize_path(EffectKind::Read, path);
        match io.read_redirection_input(path) {
            Ok(input) => Ok(input),
            Err(error) if error.io_failure == Some(super::error::IoFailure::NotFound) => {
                // Only an already prepared creation of this exact identity can
                // satisfy a missing input; never turn a read denial into data.
                let identity = io.redirection_read_identity(path)?;
                if self.outputs.iter().any(|entry| entry.target.identity() == identity && !entry.target.existed()) {
                    Ok((Vec::new(), RedirectionInputIdentity::missing(identity)))
                } else {
                    Err(error)
                }
            }
            Err(error) => Err(error),
        }
    }

    fn truncates(&self, identity: &RedirectionInputIdentity) -> bool {
        self.outputs.iter().any(|entry| entry.truncate && entry.target.matches_input(identity))
    }

    fn publish(&mut self, io: &FlintIo<'_>) -> Result<(), FlintError> {
        let mut completed = Vec::new();
        for output in &mut self.outputs {
            completed.extend(io.publish_redirection_write_recorded(&output.target, output.truncate, std::mem::take(&mut output.emissions))
                .map_err(|error| append_partial_mutations(error, &completed))?);
        }
        Ok(())
    }

    #[cfg(windows)]
    fn cleanup_native(&self, io: &FlintIo<'_>, error: &mut FlintError) {
        for output in &self.outputs {
            if let Err(cleanup) = io.cleanup_native_redirection(&output.target) {
                error.message.push_str(&format!("; native output cleanup deferred or refused: {}", cleanup.message));
                for path in cleanup.partial_mutations {
                    if !error.partial_mutations.contains(&path) { error.partial_mutations.push(path); }
                }
            }
        }
    }
}

fn redirection_failure(
    io: &FlintIo<'_>, mut preceding_stderr: Vec<u8>, message: String,
) -> Result<CommandResult, FlintError> {
    let diagnostic = format!("flint: {message}\n");
    io.charge_observed_output(0, diagnostic.len())?;
    preceding_stderr.extend_from_slice(diagnostic.as_bytes());
    Ok(CommandResult { status: 1, native_status: None, stdout: Vec::new(), stderr: preceding_stderr, network: None })
}

fn redirection_preparation_error(
    io: &FlintIo<'_>, preceding_stderr: Vec<u8>, error: FlintError,
) -> Result<CommandResult, FlintError> {
    // Only missing-path and non-directory OS failures are ordinary shell
    // errors. Host/policy/containment refusals remain fatal and actionable.
    if error.code == FlintErrorCode::ExecutionFailed
        && matches!(error.io_failure, Some(super::error::IoFailure::NotFound | super::error::IoFailure::NotADirectory))
    {
        return redirection_failure(io, preceding_stderr, error.message);
    }
    Err(append_partial_output(error, &[], &preceding_stderr))
}

impl PipelineReader {
    fn new(receiver: Receiver<Vec<u8>>) -> Self {
        Self {
            receiver,
            current: Cursor::new(Vec::new()),
        }
    }
}

impl Read for PipelineReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let count = self.current.read(buffer)?;
            if count > 0 {
                return Ok(count);
            }
            match self.receiver.recv() {
                Ok(chunk) => self.current = Cursor::new(chunk),
                Err(_) => return Ok(0),
            }
        }
    }
}

fn route_output(
    bytes: Vec<u8>,
    sink: OutputSink,
    stdout: &mut Vec<u8>,
    stderr: &mut Vec<u8>,
    redirections: &mut PreparedRedirections,
) {
    match sink {
        OutputSink::Stdout => stdout.extend(bytes),
        OutputSink::Stderr => stderr.extend(bytes),
        OutputSink::Discard => {}
        OutputSink::File { descriptor, destination, append } => {
            redirections.outputs[destination].emissions.push((descriptor, append, bytes));
        }
    }
}

#[allow(dead_code)]
pub fn execute(
    command: &str,
    cwd: &Path,
    config_dir: &Path,
    environment_additions: &[(String, String)],
    host: &dyn FlintHost,
) -> Result<FlintOutput, FlintError> {
    execute_with_output_sink(command, cwd, config_dir, environment_additions, host, None)
}

pub fn execute_with_output_sink(
    command: &str,
    cwd: &Path,
    config_dir: &Path,
    environment_additions: &[(String, String)],
    host: &dyn FlintHost,
    output_sink: Option<Arc<dyn FlintOutputSink>>,
) -> Result<FlintOutput, FlintError> {
    execute_with_deadline(
        command,
        cwd,
        config_dir,
        environment_additions,
        host,
        output_sink,
        None,
    )
}

pub fn execute_with_deadline(
    command: &str,
    cwd: &Path,
    config_dir: &Path,
    environment_additions: &[(String, String)],
    host: &dyn FlintHost,
    output_sink: Option<Arc<dyn FlintOutputSink>>,
    foreground_budget: Option<Duration>,
) -> Result<FlintOutput, FlintError> {
    let identity = new_execution_identity(host);
    let script = match parser::parse(command) {
        Ok(script) => script,
        Err(error) => return Err(pre_dispatch_failure(error, &identity, output_sink.is_some())),
    };
    if let Err(error) = policy::gate(&script) {
        return Err(pre_dispatch_failure(error, &identity, output_sink.is_some()));
    }
    let io = FlintIo::new(host);
    let manifest = match CapabilityManifest::load(config_dir, &io) {
        Ok(manifest) => manifest,
        Err(error) => return Err(pre_dispatch_failure(error, &identity, output_sink.is_some())),
    };
    let prepared = FlintPreparedCommand {
        command: command.to_string(),
        script,
        manifest,
        payload_refinement: None,
    };
    execute_prepared_with_identity(
        prepared,
        cwd,
        environment_additions,
        host,
        output_sink,
        foreground_budget,
        identity,
    )
}

/// Parse, policy-gate, and resolve the capability surface without spawning or
/// writing a bootstrap manifest. Capability requests may be emitted for
/// missing tools; that event is the intended preflight result.
#[cfg(test)]
pub fn preflight(
    command: &str,
    config_dir: &Path,
    host: &dyn FlintHost,
) -> Result<FlintPreparedCommand, FlintError> {
    preflight_with_preferences(
        command,
        config_dir,
        host,
        &super::preference::PreferenceContext::none(),
    )
}

/// C15: [`preflight`] with the trusted preference context for this execution.
///
/// Production `run_command` dispatch passes the backend-derived context (real
/// user intent plus working-root project evidence). Everything else keeps the
/// no-preference default, so the canonical package-manager preference applies.
///
/// The context is attached to the returned manifest, which `execute_prepared`
/// carries into `run_script`. That is deliberate: a command head that is only
/// known after expansion (`X=npm; $X install`) cannot be classified during
/// preflight, and must still see the same trusted context when it resolves at
/// execution time.
pub fn preflight_with_preferences(
    command: &str,
    config_dir: &Path,
    host: &dyn FlintHost,
    preferences: &super::preference::PreferenceContext,
) -> Result<FlintPreparedCommand, FlintError> {
    let identity = new_execution_identity(host);
    let script = match parser::parse(command) {
        Ok(script) => script,
        Err(error) => return Err(pre_dispatch_failure(error, &identity, false)),
    };
    if let Err(error) = policy::gate(&script) {
        return Err(pre_dispatch_failure(error, &identity, false));
    }
    let io = FlintIo::new(host);
    let manifest = match CapabilityManifest::load(config_dir, &io) {
        Ok(manifest) => manifest.with_preferences(*preferences),
        Err(error) => return Err(pre_dispatch_failure(error, &identity, false)),
    };
    if let Err(error) = preflight_script(&script, &manifest, host) {
        return Err(pre_dispatch_failure(error, &identity, false));
    }
    Ok(FlintPreparedCommand {
        command: command.to_string(),
        script,
        manifest,
        payload_refinement: None,
    })
}

pub fn execute_prepared(
    prepared: FlintPreparedCommand,
    cwd: &Path,
    environment_additions: &[(String, String)],
    host: &dyn FlintHost,
    output_sink: Option<Arc<dyn FlintOutputSink>>,
    foreground_budget: Option<Duration>,
) -> Result<FlintOutput, FlintError> {
    let identity = new_execution_identity(host);
    execute_prepared_with_identity(
        prepared,
        cwd,
        environment_additions,
        host,
        output_sink,
        foreground_budget,
        identity,
    )
}

fn execute_prepared_with_identity(
    prepared: FlintPreparedCommand,
    cwd: &Path,
    environment_additions: &[(String, String)],
    host: &dyn FlintHost,
    output_sink: Option<Arc<dyn FlintOutputSink>>,
    foreground_budget: Option<Duration>,
    identity: ExecutionIdentity,
) -> Result<FlintOutput, FlintError> {
    let sink_configured = output_sink.is_some();
    let io = FlintIo::with_execution_budget(host, output_sink, foreground_budget);
    let mut env = safe_shell_environment(environment_additions);
    env.insert("PWD".to_string(), cwd.to_string_lossy().to_string());
    let exported = env.keys().cloned().collect();
    let mut state = ShellState { cwd: cwd.to_path_buf(), logical_cwd: cwd.to_path_buf(), env, exported, unset_native: BTreeSet::new(), pending_exit: None, last_status: 0 };
    let mut evidence = Vec::new();
    let mut events = Vec::new();
    events.push(
        OperationIdentity {
            operation_id: "execution".to_string(),
            parent_operation_id: None,
            node_id: None,
            pipeline_id: None,
            command: None,
        }
        .event(FlintEvidenceEventKind::OperationStarted),
    );
    io.output_sink().command_started();
    let result = run_script(
        &prepared.script,
        &mut state,
        &io,
        &prepared.manifest,
        prepared.payload_refinement.as_ref(),
        environment_additions,
        None,
        &mut evidence,
        &mut events,
    );
    io.output_sink().command_settling();
    let sink_failure = io.output_sink().failure();
    let sink_status = match (&sink_failure, sink_configured) {
        (Some(_), _) => FlintSinkStatus::Failed,
        (None, true) => FlintSinkStatus::NoReportedFailure,
        (None, false) => FlintSinkStatus::NotConfigured,
    };
    let command_name = evidence.last().map(|item| item.command.as_str()).unwrap_or("");
    match (result, sink_failure) {
        (Err(error), Some(sink_error)) => {
            let partial = error.partial_output.clone().unwrap_or_default();
            let error = FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                format!("Flint output sink failed: {sink_error}"),
            );
            let execution = build_execution_result(
                &identity,
                outcome_for_error(&error, true),
                true,
                sink_status,
                Some(sink_error),
                &mut events,
                &partial.stdout,
                &partial.stderr,
                command_name,
                Some(&error),
            );
            Err(error.with_execution_result(execution))
        }
        (Err(error), None) => {
            let partial = error.partial_output.clone().unwrap_or_default();
            let outcome = outcome_for_error(&error, false);
            let execution = build_execution_result(
                &identity,
                outcome,
                true,
                sink_status,
                None,
                &mut events,
                &partial.stdout,
                &partial.stderr,
                command_name,
                Some(&error),
            );
            Err(error.with_execution_result(execution))
        }
        (Ok(result), Some(sink_error)) => {
            let mut error = FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                format!("Flint output sink failed: {sink_error}"),
            );
            let execution = build_execution_result(
                &identity,
                FlintExecutionOutcome::SinkFailed,
                true,
                sink_status,
                Some(sink_error),
                &mut events,
                &result.stdout,
                &result.stderr,
                command_name,
                Some(&error),
            );
            error.execution_result = Some(Box::new(execution));
            Err(error)
        }
        (Ok(result), None) => {
            let mut semantic_stderr = result.stderr;
            // FLINT-ENV-001: explain variables withheld by the sanitized environment.
            for name in filtered_names_referenced(&prepared.command, &state.env) {
                semantic_stderr.extend_from_slice(format!(
                    "flint: {name} is unset inside Flint's sanitized environment, but the host defines it. This is a filter, not a missing tool - run `env --policy` for the rule.\n"
                ).as_bytes());
            }
            let execution_result = build_execution_result(
                &identity,
                FlintExecutionOutcome::Completed,
                true,
                sink_status,
                None,
                &mut events,
                &result.stdout,
                &semantic_stderr,
                command_name,
                None,
            );
            Ok(FlintOutput {
                shell_exit_code: result.status,
                native_exit_code: result.native_status,
                stdout: execution_result.stdout.display.clone(),
                stderr: execution_result.stderr.display.clone(),
                raw_stdout: execution_result.stdout.retained.clone(),
                raw_stderr: execution_result.stderr.retained.clone(),
                evidence,
                execution_result,
            })
        }
    }
}

fn preflight_script(
    script: &Script,
    manifest: &CapabilityManifest,
    host: &dyn FlintHost,
) -> Result<(), FlintError> {
    for list in &script.lists {
        preflight_pipeline(&list.first, manifest, host)?;
        for (_, pipeline) in &list.rest {
            preflight_pipeline(pipeline, manifest, host)?;
        }
    }
    Ok(())
}

fn preflight_pipeline(
    pipeline: &Pipeline,
    manifest: &CapabilityManifest,
    host: &dyn FlintHost,
) -> Result<(), FlintError> {
    for command in &pipeline.commands {
        preflight_command(command, manifest, host)?;
    }
    Ok(())
}

fn preflight_command(
    command: &SimpleCommand,
    manifest: &CapabilityManifest,
    host: &dyn FlintHost,
) -> Result<(), FlintError> {
    let mut words = Vec::new();
    for (index, word) in command.words.iter().enumerate() {
        let Some(literal) = literal_preflight_word(&word.raw) else {
            // A dynamic command head cannot be resolved without executing its
            // expansion. Do not guess from a later argument and ask for the
            // wrong capability; execution will perform the final resolution.
            if index == 0 {
                return Ok(());
            }
            break;
        };
        words.push(literal);
    }
    let Some(name) = preflight_command_name(&words) else {
        return Ok(());
    };
    if builtins::is_builtin(&name) || matches!(name.as_str(), "env" | "timeout" | "xargs") {
        return Ok(());
    }
    let (_, capability) = manifest.resolve_invocation(&name, host)?;
    ensure_native_process_capability(capability)
}

/// Windows starts .cmd/.bat shims by creating cmd.exe, not by mapping the
/// script itself as a process image. The strict process identity verifier
/// correctly refuses that digest mismatch. Reject at Flint preflight instead
/// of requesting tool permission for a launch that can never pass integrity
/// verification. Do not silently re-run through cmd.exe /c: batch argument
/// interpretation is a separate executable-code permission boundary.
fn ensure_native_process_capability(
    capability: &crate::flint::manifest::Capability,
) -> Result<(), FlintError> {
    #[cfg(windows)]
    if capability
        .executable
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
        })
    {
        return Err(FlintError::runtime(
            FlintErrorCode::UnsupportedConstruct,
            format!(
                "approved Windows batch shim {} cannot be executed as a SHA-256-pinned native process: Windows runs cmd.exe instead, whose image digest differs. Use the underlying approved native executable directly (for npm: node.exe with npm-cli.js), or a supported native package manager. No process was started.",
                capability.executable.display()
            ),
        ));
    }
    let _ = capability;
    Ok(())
}

fn literal_preflight_word(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || source_has_brace_expansion(trimmed)
        || trimmed
            .chars()
            .any(|character| matches!(character, '$' | '`' | '(' | ')' | '*' | '?' | ';' | '|' | '&' | '<' | '>'))
    {
        return None;
    }
    let quoted = (trimmed.starts_with('\'') && trimmed.ends_with('\''))
        || (trimmed.starts_with('"') && trimmed.ends_with('"'));
    let value = if (trimmed.starts_with('\'') && trimmed.ends_with('\''))
        || (trimmed.starts_with('"') && trimmed.ends_with('"'))
    {
        &trimmed[1..trimmed.len().saturating_sub(1)]
    } else {
        trimmed
    };
    (!value.is_empty() && (quoted || !value.chars().any(char::is_whitespace)))
        .then(|| value.to_string())
}

fn preflight_command_name(words: &[String]) -> Option<String> {
    let mut index = 0usize;
    loop {
        while index < words.len() && is_assignment(&words[index]) {
            index += 1;
        }
        let name = invocation_head(words.get(index)?);
        match name.as_str() {
            "env" => {
                index += 1;
                while index < words.len() {
                    let option = words[index].to_ascii_lowercase();
                    if option == "--" {
                        index += 1;
                        break;
                    }
                    if option == "-u" || option == "--unset" {
                        index += 2;
                    } else if option.starts_with('-') || is_assignment(&words[index]) {
                        index += 1;
                    } else {
                        break;
                    }
                }
            }
            "timeout" => {
                index += 1;
                while index < words.len() && words[index].starts_with('-') {
                    index += if words[index].contains('=') { 1 } else { 2 };
                }
                index += 1; // duration
            }
            "xargs" => {
                // A malformed or partially resolved wrapper cannot request a
                // capability for a guessed child. Dispatch validates the full argv.
                let plan = parse_xargs(&words[index + 1..]).ok()?;
                return plan.command_argv.first().map(|word| invocation_head(word));
            }
            _ => {
                return words
                    .get(index)
                    .map(|word| invocation_head(word));
            }
        }
    }
}

fn invocation_head(head: &str) -> String {
    // Qualified paths must keep .exe for exact path/digest matching.
    // Bare git.exe remains the logical git capability alias.
    if Path::new(head).is_absolute() {
        head.to_string()
    } else {
        super::canonical_executable_name(head)
    }
}

fn run_script(
    script: &Script,
    state: &mut ShellState,
    io: &FlintIo,
    manifest: &CapabilityManifest,
    payload_refinement: Option<&PayloadRefinementBinding>,
    additions: &[(String, String)],
    operation_scope: Option<String>,
    evidence: &mut Vec<CommandEvidence>,
    events: &mut Vec<FlintEvidenceEvent>,
) -> Result<CommandResult, FlintError> {
    let mut aggregate = CommandResult::success(Vec::new());
    for list in &script.lists {
        let mut current = match run_pipeline(
            &list.first,
            state,
            io,
            manifest,
            payload_refinement,
            additions,
            operation_scope.as_deref(),
            evidence,
            events,
        ) {
            Ok(result) => result,
            Err(error) => {
                let mut stdout = aggregate.stdout;
                let mut stderr = aggregate.stderr;
                if let Some(partial) = error.partial_output.as_ref() {
                    stdout.extend_from_slice(&partial.stdout);
                    stderr.extend_from_slice(&partial.stderr);
                }
                return Err(error.with_partial_output(stdout, stderr));
            }
        };
        state.last_status = current.status;
        aggregate.stdout.extend_from_slice(&current.stdout);
        aggregate.stderr.extend_from_slice(&current.stderr);
        for (op, pipeline) in &list.rest {
            // `exit` ends the script, so the rest of its own `&&`/`||` chain is
            // not evaluated either — `false || exit 1 && echo unreachable` must
            // not print.
            if state.pending_exit.is_some() {
                break;
            }
            let should_run = matches!(op, AndOrOp::And) && current.status == 0
                || matches!(op, AndOrOp::Or) && current.status != 0;
            if should_run {
                current = match run_pipeline(
                    pipeline,
                    state,
                    io,
                    manifest,
                    payload_refinement,
                    additions,
                    operation_scope.as_deref(),
                    evidence,
                    events,
                ) {
                    Ok(result) => result,
                    Err(error) => {
                        let mut stdout = aggregate.stdout;
                        let mut stderr = aggregate.stderr;
                        if let Some(partial) = error.partial_output.as_ref() {
                            stdout.extend_from_slice(&partial.stdout);
                            stderr.extend_from_slice(&partial.stderr);
                        }
                        return Err(error.with_partial_output(stdout, stderr));
                    }
                };
                state.last_status = current.status;
                aggregate.stdout.extend_from_slice(&current.stdout);
                aggregate.stderr.extend_from_slice(&current.stderr);
            }
        }
        aggregate.status = current.status;
        aggregate.native_status = current.native_status;
        if let Some(status) = state.pending_exit {
            aggregate.status = status;
            aggregate.native_status = None;
            break;
        }
    }
    Ok(aggregate)
}

fn run_pipeline(
    pipeline: &Pipeline,
    state: &mut ShellState,
    io: &FlintIo,
    manifest: &CapabilityManifest,
    payload_refinement: Option<&PayloadRefinementBinding>,
    additions: &[(String, String)],
    operation_scope: Option<&str>,
    evidence: &mut Vec<CommandEvidence>,
    events: &mut Vec<FlintEvidenceEvent>,
) -> Result<CommandResult, FlintError> {
    let parent_operation_id = operation_scope.unwrap_or("execution");
    let pipeline_operation_id = format!("{parent_operation_id}/pipeline:{}", pipeline.id);
    let pipeline_operation = OperationIdentity {
        operation_id: pipeline_operation_id.clone(),
        parent_operation_id: Some(parent_operation_id.to_string()),
        node_id: None,
        pipeline_id: Some(pipeline.id),
        command: None,
    };
    events.push(pipeline_operation.event(FlintEvidenceEventKind::OperationStarted));
    if pipeline.commands.len() == 1 {
        let result = run_command(
            &pipeline.commands[0],
            pipeline.id,
            Box::new(Cursor::new(Vec::new())),
            state,
            io,
            manifest,
            payload_refinement,
            additions,
            &pipeline_operation_id,
            Vec::new(),
            evidence,
            events,
        );
        let mut result = match result {
            Ok(result) => result,
            Err(error) => {
                let mut failed = pipeline_operation.event(FlintEvidenceEventKind::OperationFailed);
                failed.error_code = Some(error.code);
                    failed.shell_exit_code = error.shell_exit_code;
                failed.outcome = Some(outcome_for_error(&error, false));
                failed.partial_mutations = error.partial_mutations.clone();
                if let Some(partial) = error.partial_output.as_ref() {
                    failed.stdout = Some(owned_output(&partial.stdout, Vec::new()));
                    failed.stderr = Some(owned_output(&partial.stderr, Vec::new()));
                }
                events.push(failed);
                return Err(error);
            }
        };
        if pipeline.negated {
            result.status = if result.status == 0 { 1 } else { 0 };
        }
        let source = format!("{pipeline_operation_id}/node:{}", pipeline.commands[0].id);
        let mut finished = pipeline_operation.event(FlintEvidenceEventKind::OperationFinished);
        finished.shell_exit_code = Some(result.status);
        finished.stdout = Some(owned_output(&result.stdout, vec![source.clone()]));
        finished.stderr = Some(owned_output(
            &result.stderr,
            if result.stderr.is_empty() { Vec::new() } else { vec![source] },
        ));
        events.push(finished);
        return Ok(result);
    }

    let base_state = state.clone();
    let boundary_count = pipeline.commands.len().saturating_sub(1);
    let mut senders = Vec::with_capacity(boundary_count);
    let mut receivers = Vec::with_capacity(boundary_count);
    for _ in 0..boundary_count {
        let (sender, receiver) = mpsc::sync_channel::<Vec<u8>>(8);
        senders.push(Some(sender));
        receivers.push(Some(receiver));
    }

    let mut outcomes = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(pipeline.commands.len());
        for (index, command) in pipeline.commands.iter().enumerate() {
            let input: Box<dyn Read + Send> = if index == 0 {
                Box::new(Cursor::new(Vec::new()))
            } else {
                Box::new(PipelineReader::new(receivers[index - 1].take().unwrap()))
            };
            let output = if index < boundary_count {
                senders[index].take()
            } else {
                None
            };
            let mut command_state = base_state.clone();
            let worker_pipeline_operation_id = pipeline_operation_id.clone();
            let input_sources = index
                .checked_sub(1)
                .map(|previous| {
                    vec![format!(
                        "{pipeline_operation_id}/node:{}",
                        pipeline.commands[previous].id
                    )]
                })
                .unwrap_or_default();
            handles.push((index, scope.spawn(move || {
                let mut command_evidence = Vec::new();
                let mut command_events = Vec::new();
                let result = run_command(
                    command,
                    pipeline.id,
                    input,
                    &mut command_state,
                    io,
                    manifest,
                    payload_refinement,
                    additions,
                    &worker_pipeline_operation_id,
                    input_sources,
                    &mut command_evidence,
                    &mut command_events,
                );
                if let (Ok(result), Some(output)) = (&result, output) {
                    for chunk in result.stdout.chunks(64 * 1024) {
                        if output.send(chunk.to_vec()).is_err() {
                            break;
                        }
                    }
                }
                (result, command_evidence, command_events)
            })));
        }
        handles
            .into_iter()
            .map(|(index, handle)| (index, handle.join()))
            .collect::<Vec<_>>()
    });
    outcomes.sort_by_key(|(index, _)| *index);

    let mut last = CommandResult::success(Vec::new());
    let mut stderr = Vec::new();
    let mut fatal_stdout = Vec::new();
    let mut fatal_stderr = Vec::new();
    let mut first_error = None;
    let final_stage = pipeline.commands.len().saturating_sub(1);
    for (index, joined) in outcomes {
        let (result, command_evidence, command_events) = match joined {
            Ok(result) => result,
            Err(_) => {
                let command = &pipeline.commands[index];
                let operation = OperationIdentity {
                    operation_id: format!("{pipeline_operation_id}/node:{}", command.id),
                    parent_operation_id: Some(pipeline_operation_id.clone()),
                    node_id: Some(command.id),
                    pipeline_id: Some(pipeline.id),
                    command: command.words.first().map(|word| word.raw.clone()),
                };
                let error = FlintError::runtime(
                    FlintErrorCode::ExecutionFailed,
                    "Flint pipeline worker panicked",
                );
                let mut failed = operation.event(FlintEvidenceEventKind::OperationFailed);
                failed.error_code = Some(error.code);
                    failed.shell_exit_code = error.shell_exit_code;
                failed.outcome = Some(FlintExecutionOutcome::Failed);
                events.push(failed);
                if first_error.is_none() {
                    first_error = Some(error);
                }
                continue;
            }
        };
        evidence.extend(command_evidence);
        events.extend(command_events);
        match result {
            Ok(result) => {
                stderr.extend_from_slice(&result.stderr);
                fatal_stderr.extend_from_slice(&result.stderr);
                if index == final_stage {
                    fatal_stdout.extend_from_slice(&result.stdout);
                }
                last = result;
            }
            Err(error) if error.required_parameter_failure => {
                let partial = error.partial_output.unwrap_or_default();
                stderr.extend_from_slice(&partial.stderr);
                fatal_stderr.extend_from_slice(&partial.stderr);
                if index == final_stage {
                    fatal_stdout.extend_from_slice(&partial.stdout);
                    last = CommandResult {
                        status: error.shell_exit_code.unwrap_or(127),
                        stdout: partial.stdout,
                        stderr: Vec::new(),
                        native_status: None,
                        network: None,
                    };
                }
            }
            Err(error) => {
                if let Some(partial) = error.partial_output.as_ref() {
                    fatal_stderr.extend_from_slice(&partial.stderr);
                    if index == final_stage {
                        fatal_stdout.extend_from_slice(&partial.stdout);
                    }
                }
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
    }
    if let Some(error) = first_error {
        let mut failed = pipeline_operation.event(FlintEvidenceEventKind::OperationFailed);
        failed.error_code = Some(error.code);
                    failed.shell_exit_code = error.shell_exit_code;
        failed.outcome = Some(outcome_for_error(&error, false));
        failed.partial_mutations = error.partial_mutations.clone();
        failed.stdout = Some(owned_output(&fatal_stdout, Vec::new()));
        failed.stderr = Some(owned_output(&fatal_stderr, Vec::new()));
        events.push(failed);
        return Err(error.with_partial_output(fatal_stdout, fatal_stderr));
    }
    last.stderr = stderr;
    if pipeline.negated {
        last.status = if last.status == 0 { 1 } else { 0 };
    }
    let stage_sources: Vec<String> = pipeline
        .commands
        .iter()
        .map(|command| format!("{pipeline_operation_id}/node:{}", command.id))
        .collect();
    let mut finished = pipeline_operation.event(FlintEvidenceEventKind::OperationFinished);
    finished.shell_exit_code = Some(last.status);
    finished.stdout = Some(owned_output(
        &last.stdout,
        stage_sources.last().cloned().into_iter().collect(),
    ));
    finished.stderr = Some(owned_output(
        &last.stderr,
        if last.stderr.is_empty() { Vec::new() } else { stage_sources },
    ));
    events.push(finished);
    Ok(last)
}

fn run_command(
    command: &SimpleCommand,
    pipeline_id: u64,
    pipeline_stdin: Box<dyn Read + Send>,
    state: &mut ShellState,
    io: &FlintIo,
    manifest: &CapabilityManifest,
    payload_refinement: Option<&PayloadRefinementBinding>,
    additions: &[(String, String)],
    operation_scope: &str,
    input_sources: Vec<String>,
    evidence: &mut Vec<CommandEvidence>,
    events: &mut Vec<FlintEvidenceEvent>,
) -> Result<CommandResult, FlintError> {
    let operation = OperationIdentity::command(operation_scope, command, pipeline_id);
    events.push(operation.event(FlintEvidenceEventKind::OperationStarted));
    match run_command_inner(
        command,
        pipeline_id,
        pipeline_stdin,
        state,
        io,
        manifest,
        payload_refinement,
        additions,
        &operation,
        input_sources,
        evidence,
        events,
    ) {
        Ok(result) => {
            let command_evidence = evidence
                .iter()
                .rev()
                .find(|item| item.operation_id.as_deref() == Some(operation.operation_id.as_str()));
            let mut finished = operation.event(FlintEvidenceEventKind::OperationFinished);
            finished.command = command_evidence.map(|item| item.command.clone());
            finished.shell_exit_code = Some(result.status);
            finished.stdout = command_evidence.and_then(|item| item.owned_stdout.clone());
            finished.stderr = command_evidence.and_then(|item| item.owned_stderr.clone());
            events.push(finished);
            Ok(result)
        }
        Err(error) => {
            let mut failed = operation.event(if error.code == FlintErrorCode::TimedOut {
                FlintEvidenceEventKind::OperationCancelled
            } else {
                FlintEvidenceEventKind::OperationFailed
            });
            failed.error_code = Some(error.code);
                    failed.shell_exit_code = error.shell_exit_code;
            failed.outcome = Some(outcome_for_error(&error, false));
            failed.partial_mutations = error.partial_mutations.clone();
            if let Some(partial) = error.partial_output.as_ref() {
                failed.stdout = Some(owned_output(&partial.stdout, Vec::new()));
                failed.stderr = Some(owned_output(&partial.stderr, Vec::new()));
            }
            events.push(failed);
            Err(error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_command_inner(
    command: &SimpleCommand,
    pipeline_id: u64,
    mut pipeline_stdin: Box<dyn Read + Send>,
    state: &mut ShellState,
    io: &FlintIo,
    manifest: &CapabilityManifest,
    payload_refinement: Option<&PayloadRefinementBinding>,
    additions: &[(String, String)],
    operation: &OperationIdentity,
    input_sources: Vec<String>,
    evidence: &mut Vec<CommandEvidence>,
    events: &mut Vec<FlintEvidenceEvent>,
) -> Result<CommandResult, FlintError> {
    let mut argv = Vec::new();
    let mut substitution_index = 0u64;
    // One status per COMMAND, shared by every word it expands, so a command
    // substitution in word 2 is visible to `$?` in word 3 exactly as bash does
    // it. Seeded from the shell's last completed pipeline.
    let mut expansion_status = ExpansionStatus {
        current: state.last_status,
        last_substitution: None,
    };
    let mut substitution_stderr = Vec::new();
    let mut substitution_stdout_sources = Vec::new();
    let mut substitution_stderr_sources = Vec::new();
    // WS-E: remember the first word that looked like an embedded Windows path
    // but lost every backslash to escaping — failures then steer to quoting.
    let mut lost_backslash_example: Option<String> = None;
    let leading_assignments = command.words.iter().take_while(|word| assignment_name(&word.raw).is_some()).count();
    let assignment_only = leading_assignments == command.words.len();
    let mut prefix_count = 0usize;
    for (word_index, word) in command.words.iter().enumerate() {
        let prefix_assignment = word_index < leading_assignments;
        let declaration_assignment = argv.get(prefix_count).is_some_and(|head| head == "export")
            && assignment_name(&word.raw).is_some();
        let sub_state = state.clone();
        let expanded_result = expand_word_in_context(
            &word.raw,
            prefix_assignment || declaration_assignment,
            &state.cwd,
            &mut state.env,
            io,
            &mut expansion_status,
            |body, expansion_env, current_status| {
            // Every substitution is a fresh child shell, even two selected
            // substitutions inside one parameter word.
            let mut sub_state = sub_state.clone();
            sub_state.env = expansion_env.clone();
            sub_state.last_status = current_status;
            let nested = parser::parse(body)?;
            policy::gate(&nested)?;
            substitution_index += 1;
            let mut substitution_operation =
                operation.child(&format!("substitution:{substitution_index}"), None);
            substitution_operation.pipeline_id = None;
            substitution_operation.node_id = None;
            let substitution_operation_id = substitution_operation.operation_id.clone();
            events.push(substitution_operation.event(FlintEvidenceEventKind::OperationStarted));
            let mut nested_evidence = Vec::new();
            let mut nested_events = Vec::new();
            let nested_result = run_script(
                &nested,
                &mut sub_state,
                io,
                manifest,
                payload_refinement,
                additions,
                Some(substitution_operation_id.clone()),
                &mut nested_evidence,
                &mut nested_events,
            );
            let base = command.id.saturating_mul(1_000_000)
                .saturating_add(substitution_index.saturating_mul(10_000));
            for item in &mut nested_evidence {
                item.node_id = base.saturating_add(item.node_id);
                item.pipeline_id = base.saturating_add(item.pipeline_id);
            }
            evidence.extend(nested_evidence);
            let nested_stdout_sources: Vec<String> = nested_events
                .iter()
                .filter(|event| {
                    event.kind == FlintEvidenceEventKind::OperationFinished
                        && event.command.is_none()
                        && event.stdout.as_ref().is_some_and(|output| output.observed_bytes > 0)
                })
                .map(|event| event.operation_id.clone())
                .collect();
            let nested_stderr_sources: Vec<String> = nested_events
                .iter()
                .filter(|event| {
                    event.kind == FlintEvidenceEventKind::OperationFinished
                        && event.command.is_none()
                        && event.stderr.as_ref().is_some_and(|output| output.observed_bytes > 0)
                })
                .map(|event| event.operation_id.clone())
                .collect();
            events.extend(nested_events);
            let result = match nested_result {
                Ok(result) => result,
                Err(error) => {
                    let partial = error.partial_output.clone().unwrap_or_default();
                    let mut failed = substitution_operation.event(
                        if error.code == FlintErrorCode::TimedOut {
                            FlintEvidenceEventKind::OperationCancelled
                        } else {
                            FlintEvidenceEventKind::OperationFailed
                        },
                    );
                    failed.error_code = Some(error.code);
                    failed.shell_exit_code = if error.required_parameter_failure { Some(1) } else { error.shell_exit_code };
                    failed.outcome = Some(outcome_for_error(&error, false));
                    failed.partial_mutations = error.partial_mutations.clone();
                    failed.stdout = Some(owned_output(&partial.stdout, nested_stdout_sources));
                    failed.stderr = Some(owned_output(&partial.stderr, nested_stderr_sources));
                    events.push(failed);
                    if error.required_parameter_failure {
                        // Bash's command-substitution subshell exits 1 on
                        // required expansion failure; its parent continues.
                        substitution_stderr.extend_from_slice(&partial.stderr);
                        substitution_stdout_sources.push(substitution_operation_id.clone());
                        substitution_stderr_sources.push(substitution_operation_id);
                        return Ok((String::from_utf8_lossy(&partial.stdout).to_string(), 1));
                    }
                    return Err(error.with_partial_output(Vec::new(), partial.stderr));
                }
            };
            substitution_stderr.extend_from_slice(&result.stderr);
            let mut finished = substitution_operation.event(FlintEvidenceEventKind::OperationFinished);
            finished.shell_exit_code = Some(result.status);
            finished.stdout = Some(owned_output(&result.stdout, nested_stdout_sources));
            finished.stderr = Some(owned_output(&result.stderr, nested_stderr_sources));
            events.push(finished);
            substitution_stdout_sources.push(substitution_operation_id.clone());
            if !result.stderr.is_empty() {
                substitution_stderr_sources.push(substitution_operation_id);
            }
            Ok((String::from_utf8_lossy(&result.stdout).to_string(), result.status))
        });
        let expanded = match expanded_result {
            Ok(expanded) => expanded,
            Err(error) => {
                let mut partial_stderr = std::mem::take(&mut substitution_stderr);
                if let Some(partial) = error.partial_output.as_ref() {
                    partial_stderr.extend_from_slice(&partial.stderr);
                }
                return Err(error.with_partial_output(Vec::new(), partial_stderr));
            }
        };
        if lost_backslash_example.is_none()
            && word.raw.contains(":\\")
            && !expanded.is_empty()
            && expanded.iter().all(|value| !value.contains('\\'))
        {
            lost_backslash_example = Some(word.raw.clone());
        }
        if prefix_assignment {
            prefix_count += 1;
            if assignment_only {
                let (key, value) = expanded[0].split_once('=').expect("expanded syntactic assignment");
                io.authorize_env(key);
                io.mutate_env(key).map_err(|error| append_partial_output(error, &[], &substitution_stderr))?;
                state.env.insert(key.to_string(), value.to_string());
            }
        }
        argv.extend(expanded);
    }
    let substitution_stderr_bytes = substitution_stderr.len();
    let mut prefix_env = Vec::new();
    for _ in 0..prefix_count {
        let assignment = argv.remove(0);
        if assignment_only { continue; }
        let (key, value) = assignment.split_once('=').unwrap();
        // An assignment prefix mutates the environment exactly as `export`
        // does, so it declares and checks the same effect. Declared here rather
        // than in `authorize_builtin_effects` because the prefix is consumed
        // before a command name is known — `FOO=1 cmd` and a bare `FOO=1` both
        // land on this path.
        io.authorize_env(key);
        io.mutate_env(key)
            .map_err(|error| append_partial_output(error, &[], &substitution_stderr))?;
        prefix_env.push((key.to_string(), value.to_string()));
    }
    let mut stdin_override = None;
    let mut stdin_identity = None;
    let mut redirections = PreparedRedirections::default();
    let mut stdout_sink = OutputSink::Stdout;
    let mut stderr_sink = OutputSink::Stderr;
    for (redirect_index, redirect) in command.redirections.iter().enumerate() {
        if matches!(redirect.kind, RedirectionKind::StderrToStdout) {
            stderr_sink = stdout_sink.clone();
            continue;
        }
        let targets = expand_word_in_context(
            &redirect.target.raw,
            false,
            &state.cwd,
            &mut state.env,
            io,
            &mut expansion_status,
            |_, _, _| {
                Err(FlintError::unsupported(
                    "command substitution in redirection targets",
                    redirect.target.offset,
                ))
            },
        )
        .map_err(|error| append_partial_output(error, &[], &substitution_stderr))?;
        let [target] = targets.as_slice() else {
            return redirection_failure(io, substitution_stderr, "ambiguous redirection target".to_string());
        };
        if target.is_empty() {
            return redirection_failure(io, substitution_stderr, "empty redirection target".to_string());
        }
        let virtual_target = target.replace('\\', "/").to_ascii_lowercase();
        if matches!(redirect.kind, RedirectionKind::Read)
            && matches!(virtual_target.as_str(), "/dev/null" | "/dev/stdin")
        {
            stdin_override = (virtual_target == "/dev/null").then(Vec::new);
            stdin_identity = None;
            continue;
        }
        if !matches!(redirect.kind, RedirectionKind::Read)
            && matches!(
                virtual_target.as_str(),
                "/dev/null" | "/dev/stdout" | "/dev/stderr"
            )
        {
            let sink = match virtual_target.as_str() {
                "/dev/null" => OutputSink::Discard,
                "/dev/stdout" => OutputSink::Stdout,
                "/dev/stderr" => OutputSink::Stderr,
                _ => unreachable!(),
            };
            if matches!(redirect.kind, RedirectionKind::WriteBoth) {
                stdout_sink = sink.clone();
                stderr_sink = sink;
            } else if redirect.fd == Some(2) {
                stderr_sink = sink;
            } else {
                stdout_sink = sink;
            }
            continue;
        }
        let path = resolve_path(&state.cwd, target);
        policy::gate_redirection_target(redirect.kind, &path)
            .map_err(|error| append_partial_output(error, &[], &substitution_stderr))?;
        match redirect.kind {
            RedirectionKind::Read => {
                let (bytes, identity) = match redirections.input(io, &path) {
                    Ok(input) => input,
                    Err(error) => return Err(append_partial_output(error, &[], &substitution_stderr)),
                };
                stdin_override = Some(bytes);
                stdin_identity = Some(identity);
            }
            RedirectionKind::Write | RedirectionKind::Append | RedirectionKind::WriteBoth => {
                let sink = match redirections.output(io, &path, redirect_index, matches!(redirect.kind, RedirectionKind::Append)) {
                    Ok(sink) => sink,
                    Err(error) => return redirection_preparation_error(io, substitution_stderr, error),
                };
                if matches!(redirect.kind, RedirectionKind::WriteBoth) {
                    stdout_sink = sink.clone();
                    stderr_sink = sink;
                } else if redirect.fd == Some(2) {
                    stderr_sink = sink;
                } else {
                    stdout_sink = sink;
                }
            }
            RedirectionKind::DuplicateInput => match (
                redirect.fd.unwrap_or(0),
                redirect.target.raw.as_str(),
            ) {
                (0, "-") => {
                    stdin_override = Some(Vec::new());
                    stdin_identity = None;
                },
                (0, "0") => {}
                _ => unreachable!("parser validates descriptor input duplication"),
            },
            RedirectionKind::DuplicateOutput => {
                let sink = match redirect.target.raw.as_str() {
                    "-" => OutputSink::Discard,
                    "1" => stdout_sink.clone(),
                    "2" => stderr_sink.clone(),
                    _ => unreachable!("parser validates descriptor output duplication"),
                };
                match redirect.fd.unwrap_or(1) {
                    1 => stdout_sink = sink,
                    2 => stderr_sink = sink,
                    _ => unreachable!("parser validates descriptor output duplication"),
                }
            }
            RedirectionKind::StderrToStdout => unreachable!(),
        }
    }
    // A truncating output open changes the contents seen by an aliased input
    // descriptor, even if that input was opened first. Project that view
    // without publishing an early write: denied/unsupported dispatch must not
    // truncate user files or consume a one-shot authorization.
    if stdin_identity.as_ref().is_some_and(|identity| redirections.truncates(identity)) {
        stdin_override = Some(Vec::new());
    }
    let outcome = (|| -> Result<CommandResult, FlintError> {
    let mut completed_mutations = Vec::new();
    let (mut result, capability, duration_ms, command_name) = if argv.is_empty() {
        let status = expansion_status.last_substitution.unwrap_or(0);
        (
            CommandResult {
                status,
                stdout: Vec::new(),
                stderr: substitution_stderr,
                native_status: None,
                network: None,
            },
            "builtin".to_string(),
            0,
            "assignment".to_string(),
        )
    } else {
        let started = Instant::now();
        let name = argv[0].clone();
        let args: Vec<String> = argv[1..].to_vec();
        let stdin = if let Some(stdin) = stdin_override.take() {
            stdin
        } else {
            let mut stdin = Vec::new();
            pipeline_stdin.read_to_end(&mut stdin).map_err(|error| {
                FlintError::runtime(
                    FlintErrorCode::ExecutionFailed,
                    format!("Flint pipeline input failed: {error}"),
                )
            }).map_err(|error| append_partial_output(error, &[], &substitution_stderr))?;
            stdin
        };
        let dispatch_operation = operation.with_command(name.clone());
        let stdout_identity = match &stdout_sink {
            OutputSink::File { destination, .. } => Some(redirections.outputs[*destination].target.identity().to_owned()),
            _ => None,
        };
        let prepared_reads = io.enter_prepared_reads(redirections.outputs.iter()
            .map(|output| output.target.read_target(output.truncate)).collect(),
            stdin_identity, stdout_identity, !redirections.outputs.is_empty());
        // Apply command assignments only during dispatch. Expansions and
        // redirection preparation already observed the parent shell.
        let mut scoped = (!prefix_env.is_empty()).then(|| state.clone());
        if let Some(child) = scoped.as_mut() {
            for (key, value) in &prefix_env {
                child.env.insert(key.clone(), value.clone());
                child.exported.insert(key.clone());
                child.unset_native.remove(key);
            }
        }
        let dispatched = dispatch_argv(
            &name,
            &args,
            stdin,
            None,
            &[],
            scoped.as_mut().unwrap_or(state),
            io,
            manifest,
            payload_refinement,
            additions,
            &dispatch_operation,
            events,
        );
        if let Some(child) = scoped {
            // Propagate only actual shell effects, not temporary assignments.
            state.cwd = child.cwd;
            state.logical_cwd = child.logical_cwd;
            state.pending_exit = child.pending_exit;
            if let Ok((result, _)) = &dispatched {
                let canonical = super::canonical_executable_name(&name);
                let changed: Vec<&str> = match canonical.as_str() {
                    "cd" if result.status == 0 => vec!["PWD", "OLDPWD"],
                    "export" | "unset" if result.status == 0 => args.iter().map(|a| a.split_once('=').map_or(a.as_str(), |(k, _)| k)).collect(),
                    _ => Vec::new(),
                };
                for key in changed {
                    if let Some(value) = child.env.get(key) {
                        state.env.insert(key.to_owned(), value.clone());
                    } else {
                        state.env.remove(key);
                    }
                    if child.exported.contains(key) { state.exported.insert(key.to_owned()); }
                    else { state.exported.remove(key); }
                    if child.unset_native.contains(key) { state.unset_native.insert(key.to_owned()); }
                    else { state.unset_native.remove(key); }
                }
            }
        }
        completed_mutations = prepared_reads.completed_mutations();
        drop(prepared_reads);
        let (mut result, capability) = match dispatched {
            Ok(dispatched) => dispatched,
            Err(mut error) => {
                // WS-E: a failure on a path that lost backslashes to POSIX
                // escaping must explain the quoting fix.
                if error.steer.is_none() {
                    if let Some(example) = &lost_backslash_example {
                        error = error.with_steer(steer::windows_path_steer(example));
                    }
                }
                let partial = error.partial_output.clone().unwrap_or_default();
                let mut stderr = substitution_stderr;
                stderr.extend_from_slice(&partial.stderr);
                return Err(append_partial_mutations(error.with_partial_output(partial.stdout, stderr), &completed_mutations));
            }
        };
        if !substitution_stderr.is_empty() {
            let mut stderr = substitution_stderr;
            stderr.extend(result.stderr);
            result.stderr = stderr;
        }
        if result.status != 0 {
            if let Some(example) = &lost_backslash_example {
                let diagnostic = format!(
                    "flint: a backslash in {example} was consumed by POSIX escaping; {}\n",
                    steer::windows_path_steer(example).render()
                );
                io.charge_observed_output(0, diagnostic.len())
                    .map_err(|error| append_partial_output(error, &result.stdout, &result.stderr))?;
                result.stderr.extend_from_slice(diagnostic.as_bytes());
            }
        }
        (result, capability, started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64, name)
    };
    let substitution_stderr_observed =
        matches!(&stderr_sink, OutputSink::Stdout | OutputSink::Stderr);
    let stdout_bytes = result.stdout.len();
    let stderr_bytes = result.stderr.len();
    let mut forwarded_stdout = input_sources;
    forwarded_stdout.extend(substitution_stdout_sources);
    let owned_stdout = owned_output(&result.stdout, forwarded_stdout);
    let owned_stderr = owned_output(&result.stderr, substitution_stderr_sources);
    let mut routed_stdout = Vec::new();
    let mut routed_stderr = Vec::new();
    route_output(
        std::mem::take(&mut result.stdout),
        stdout_sink,
        &mut routed_stdout,
        &mut routed_stderr,
        &mut redirections,
    );
    route_output(
        std::mem::take(&mut result.stderr),
        stderr_sink,
        &mut routed_stdout,
        &mut routed_stderr,
        &mut redirections,
    );
    // Nested stderr was charged at its source; count this second emission only
    // when the parent routes it back to an observed stdout/stderr stream.
    if substitution_stderr_observed {
        io.charge_observed_output(0, substitution_stderr_bytes)
            .map_err(|error| append_partial_output(error, &result.stdout, &result.stderr))?;
    }
    redirections.publish(io)
        .map_err(|error| append_partial_mutations(
            append_partial_output(error, &routed_stdout, &routed_stderr), &completed_mutations))?;
    result.stdout = routed_stdout;
    result.stderr = routed_stderr;
    evidence.push(CommandEvidence {
        node_id: command.id,
        pipeline_id,
        command: command_name,
        argv,
        shell_exit_code: result.status,
        native_exit_code: result.native_status,
        duration_ms,
        stdout_bytes,
        stderr_bytes,
        gate_decision: "allowed".to_string(),
        capability,
        operation_id: Some(operation.operation_id.clone()),
        parent_operation_id: operation.parent_operation_id.clone(),
        owned_stdout: Some(owned_stdout),
        owned_stderr: Some(owned_stderr),
        network: result.network.clone(),
    });
    Ok(result)
    })();
    #[cfg(windows)]
    let outcome = outcome.map_err(|mut error| {
        redirections.cleanup_native(io, &mut error);
        error
    });
    outcome
}

/// Gate, authorize, and run one already-expanded argv: builtin, special form
/// (`xargs`/`timeout`/`env`), or manifested external. The single funnel means
/// commands started *by* builtins (xargs batches, timeout children) face the
/// exact same policy and capability gates as top-level commands.
#[allow(clippy::too_many_arguments)]
fn dispatch_argv(
    name: &str,
    args: &[String],
    stdin: Vec<u8>,
    timeout: Option<std::time::Duration>,
    extra_env: &[(String, String)],
    state: &mut ShellState,
    io: &FlintIo<'_>,
    manifest: &CapabilityManifest,
    payload_refinement: Option<&PayloadRefinementBinding>,
    additions: &[(String, String)],
    operation: &OperationIdentity,
    events: &mut Vec<FlintEvidenceEvent>,
) -> Result<(CommandResult, String), FlintError> {
    io.output_sink().command_resumed();
    io.assert_within_deadline_public()?;
    let invocation = name;
    let canonical_name = super::canonical_executable_name(name);
    let name = canonical_name.as_str();
    policy::gate_expanded(name, args)?;
    let plan = match name {
        "cp" | "copy" => Some(builtins::C31Plan::Cp(builtins::parse_copy_args(name, args)?)),
        "diff" => Some(builtins::C31Plan::Diff(super::coreutils::parse_diff_args(args)?)),
        "test" | "[" => Some(builtins::C31Plan::Test(builtins::parse_test_invocation(name, args)?)),
        _ => None,
    };
    let archive_plan = super::archive::parse_plan(name, args)?;
    let mut decision = operation.with_command(name.to_string())
        .event(FlintEvidenceEventKind::AuthorizationDecision);
    decision.decision = Some("allow".to_string());
    events.push(decision);
    authorize_builtin_effects_with_plan(
        name,
        args,
        &state.cwd,
        extra_env.iter().rev().find(|(k,_)| k == "HOME").map(|(_,v)| v.as_str()).or_else(|| state.env.get("HOME").map(String::as_str)),
        extra_env.iter().rev().find(|(k,_)| k == "OLDPWD").map(|(_,v)| v.as_str()).or_else(|| state.env.get("OLDPWD").map(String::as_str)),
        Some(&state.logical_cwd),
        io,
        plan.as_ref(),
        archive_plan.as_ref(),
    );
    match name {
        "xargs" => return run_xargs(args, stdin, state, io, manifest, payload_refinement, additions, operation, events),
        "timeout" => return run_timeout(args, stdin, state, io, manifest, payload_refinement, additions, operation, events),
        // FLINT-ENV-001: expose the filtering rule, not just its effect. An
        // agent that can read the policy can reason about a gap instead of
        // theorising about the machine — which is what two sessions did.
        "env" if args.first().is_some_and(|arg| arg == "--policy") => {
            let result = super::coreutils::env_policy();
            io.charge_observed_output(result.stdout.len(), result.stderr.len())?;
            return Ok((result, "builtin".to_string()));
        }
        "env" if !args.is_empty() => {
            return run_env(args, stdin, timeout, state, io, manifest, payload_refinement, additions, operation, events)
        }
        _ => {}
    }
    if builtins::is_builtin(name) {
        let mut overlay_env = None;
        let env = if extra_env.is_empty() {
            &mut state.env
        } else {
            let mut overlay = state.env.clone();
            for (key, value) in extra_env {
                overlay.insert(key.clone(), value.clone());
            }
            overlay_env.insert(overlay)
        };
        if name == "env" {
            let result = super::coreutils::env_print(env, &state.exported);
            io.charge_observed_output(result.stdout.len(), result.stderr.len())?;
            return Ok((result, "builtin".to_string()));
        }
        let mut context = BuiltinContext {
            io,
            cwd: &mut state.cwd,
            logical_cwd: Some(&mut state.logical_cwd),
            env,
            host: io.host(),
            manifest,
            pending_exit: &mut state.pending_exit,
        };
        let result = if let Some(archive_plan) = archive_plan.as_ref() {
            super::archive::run_plan(archive_plan, &stdin, &mut context)?
        } else {
            match plan.as_ref() {
                Some(plan) => builtins::run_with_plan(name, args, &stdin, &mut context, Some(plan)),
                None => builtins::run(name, args, &stdin, &mut context),
            }?
                .expect("is_builtin and run must share one command registry")
        };
        if result.status == 0 {
            match name {
                "export" => {
                    for arg in args {
                        let key = arg.split_once('=').map_or(arg.as_str(), |(k, _)| k);
                        state.exported.insert(key.to_owned());
                        if state.env.contains_key(key) { state.unset_native.remove(key); }
                    }
                }
                "unset" => {
                    for key in args {
                        state.exported.remove(key);
                        state.unset_native.insert(key.clone());
                    }
                }
                "cd" => {
                    for key in ["PWD", "OLDPWD"] {
                        if state.env.contains_key(key) {
                            state.exported.insert(key.to_owned());
                            state.unset_native.remove(key);
                        }
                    }
                }
                _ => {}
            }
        }
        // Temporary command assignments must not swallow the successful
        // directory transition's PWD/OLDPWD publication.
        if name == "cd" && result.status == 0 {
            if let Some(overlay) = overlay_env {
                for key in ["PWD", "OLDPWD"] {
                    if let Some(value) = overlay.get(key) {
                        state.env.insert(key.to_string(), value.clone());
                    } else {
                        state.env.remove(key);
                    }
                }
            }
        }
        io.charge_observed_output(result.stdout.len(), result.stderr.len())?;
        return Ok((result, "builtin".to_string()));
    }
    let (capability_name, capability) = match manifest.resolve_invocation(invocation, io.host()) {
        Ok(resolved) => resolved,
        Err(error) => {
            let mut resolution = operation.with_command(name.to_string())
                .event(FlintEvidenceEventKind::CapabilityResolution);
            resolution.resolution = Some(match error.code {
                FlintErrorCode::CapabilityRequired => "known_unavailable",
                FlintErrorCode::CapabilityUnknown => "unknown",
                FlintErrorCode::CapabilityDenied | FlintErrorCode::PolicyDenied => "denied",
                _ => "failed",
            }.to_string());
            resolution.error_code = Some(error.code);
            events.push(resolution);
            return Err(error);
        }
    };
    ensure_native_process_capability(capability)?;
    // Qualified invocation may name a protected executable with a nonstandard
    // alias. Recheck policy on that approved logical name before launching it.
    policy::gate_expanded(&capability_name, args)?;
    let mut resolution = operation.with_command(name.to_string())
        .event(FlintEvidenceEventKind::CapabilityResolution);
    resolution.resolution = Some("granted".to_string());
    resolution.capability = Some(capability.executable.to_string_lossy().to_string());
    events.push(resolution);
    let expected_sha256 = if io.host().allow_changed_approved_program(
        &capability_name, &capability.executable,
    ) {
        // The user chose FAFO execution of changed approved programs.
        // Snapshot CURRENT bytes, then the normal verified-spawn API rejects
        // any replacement between this hash and actual CreateProcess.
        crate::flint::host::sha256_digest(&capability.executable)
            .map(|hash| hash.iter().map(|byte| format!("{byte:02x}")).collect::<String>())
            .map_err(|error| FlintError::runtime(FlintErrorCode::CapabilityDenied,
                format!("FAFO launch could not verify executable: {error}")))?
    } else {
        capability.sha256.clone()
    };
    if expected_sha256 != capability.sha256 {
        io.host().record_changed_program_fafo_allow(
            &capability_name, &capability.executable, &expected_sha256,
        );
    }
    // Projection refresh touches Flint-owned config/flint-bin shims (including
    // probes of other approved commands' .cmd files). Those are backend
    // maintenance operations, not model-requested file reads. Do not run them
    // through the executing command's session read scope; use the same
    // non-execution IO as manifest loading, while keeping every user-command
    // filesystem effect on the scope-enforced `io` above.
    let manifest_io = FlintIo::new(io.host());
    let host_environment = io.host().native_host_environment();
    let native_host = host_environment.is_some();
    let mut child_env: BTreeMap<String, String> = match host_environment {
        Some(environment) => environment,
        None => manifest.sanitized_environment_for(&capability_name, additions, &manifest_io)?,
    }.into_iter().collect();
    for key in &state.unset_native {
        if (!native_host && key.eq_ignore_ascii_case("PATH")) || key.eq_ignore_ascii_case("FLINT_ENV_FILTERED") { continue; }
        #[cfg(windows)]
        child_env.retain(|existing, _| !existing.eq_ignore_ascii_case(key));
        #[cfg(not(windows))]
        child_env.remove(key);
    }
    for (key, value) in &state.env {
        if !state.exported.contains(key) { continue; }
        if (!native_host && key.eq_ignore_ascii_case("PATH")) || key.eq_ignore_ascii_case("FLINT_ENV_FILTERED") {
            continue;
        }
        #[cfg(windows)]
        child_env.retain(|existing, _| !existing.eq_ignore_ascii_case(key));
        child_env.insert(key.clone(), value.clone());
    }
    for (key, value) in extra_env {
        if (!native_host && key.eq_ignore_ascii_case("PATH")) || key.eq_ignore_ascii_case("FLINT_ENV_FILTERED") { continue; }
        #[cfg(windows)]
        child_env.retain(|existing, _| !existing.eq_ignore_ascii_case(key));
        child_env.insert(key.clone(), value.clone());
    }
    if let Some(binding) = payload_refinement {
        binding.verify_before_launch(name, args, &state.cwd, &capability.executable, io.host())?;
    }
    let (effective_timeout, outer_timeout_won) = io.effective_timeout(timeout);
    io.charge_process()?;
    let output_sink = io.output_sink();
    // This is the common verified-native dispatch path, including env,
    // timeout and xargs. Only initially absent, prepared physical output
    // targets may be created early; existing targets remain private.
    let mut native = io.native_launch_preparation();
    let spawn_result = io.host().spawn_program_streaming_verified(
            capability.executable.clone(),
            &expected_sha256,
            args.to_vec(),
            state.cwd.clone(),
            child_env.into_iter().collect(),
            Box::new(Cursor::new(stdin)),
            effective_timeout,
            Some(output_sink.clone() as Arc<dyn FlintOutputSink>),
            &mut native,
        );
    if let Some(error) = native.take_error() { return Err(error); }
    let output = match spawn_result {
        Ok(output) => output,
        Err(_) if output_sink.limit_exceeded() => {
            return Err(io.observed_output_limit_error());
        }
        Err(error) => {
            let os_spawn_failure = error.starts_with("executable_launch_failure(");
            let mut failure = operation.event(FlintEvidenceEventKind::CapabilityResolution);
            failure.resolution = Some("native_execution_failure".to_string());
            failure.execution_security = Some(serde_json::json!({
                "executable": capability.executable,
                "processCreated": if os_spawn_failure { Some(false) } else { None },
                "failureClassification": if os_spawn_failure { "executable_launch_failure" }
                    else if error.contains("containment_unavailable") { "containment_unavailable" }
                    else if error.starts_with("unsupported_tool_operation:") { "unsupported_tool_operation" }
                    else { "native_launch_or_supervision_failure" },
                "detail": error,
            }));
            events.push(failure);
            return Err(builtins::external_failure(error));
        }
    };
    if let Some(security) = output.execution_security.as_ref() {
        let mut launch = operation.event(FlintEvidenceEventKind::CapabilityResolution);
        launch.resolution = Some("native_execution_security".to_string());
        launch.execution_security = Some(security.clone());
        events.push(launch);
    }
    if output_sink.limit_exceeded() {
        return Err(io.observed_output_limit_error());
    }
    let returned_bytes = u64::try_from(output.stdout.len())
        .unwrap_or(u64::MAX)
        .saturating_add(u64::try_from(output.stderr.len()).unwrap_or(u64::MAX));
    let unobserved_bytes = returned_bytes.saturating_sub(output_sink.streamed_bytes());
    if unobserved_bytes > 0 {
        io.charge_observed_output(usize::try_from(unobserved_bytes).unwrap_or(usize::MAX), 0)?;
    }
    let mut stderr = output.stderr.into_bytes();
    // Two different events, and only one of them is `timeout`'s.
    //
    // When Flint's own foreground budget kills a command the caller never asked
    // to bound, a bare 124 is unexplained and the diagnostic is the only way to
    // learn what happened — that message stays.
    //
    // When the caller wrote `timeout N`, GNU timeout is silent and 124 is the
    // whole answer. Flint used to add a line there too, which the differential
    // caught: `timeout 0.3 sleep 5` produced identical stdout and exit status
    // and an extra stderr line the reference never writes. Matching the
    // reference is what the contract claims, so the line is gone.
    if outer_timeout_won && output.exit_code == Some(124) {
        const DIAGNOSTIC: &[u8] =
            b"flint: command exceeded the default foreground limit; retry with background: true\n";
        io.charge_observed_output(0, DIAGNOSTIC.len())?;
        stderr.extend_from_slice(DIAGNOSTIC);
    }
    Ok((
        CommandResult {
            status: output.exit_code.unwrap_or(1),
            native_status: output.native_exit_code,
            stdout: output.stdout.into_bytes(),
            stderr,
            network: None,
        },
        capability.executable.to_string_lossy().to_string(),
    ))
}

#[allow(clippy::too_many_arguments)]
fn dispatch_nested_argv(
    name: &str,
    args: &[String],
    stdin: Vec<u8>,
    timeout: Option<std::time::Duration>,
    extra_env: &[(String, String)],
    state: &mut ShellState,
    io: &FlintIo<'_>,
    manifest: &CapabilityManifest,
    payload_refinement: Option<&PayloadRefinementBinding>,
    additions: &[(String, String)],
    operation: &OperationIdentity,
    events: &mut Vec<FlintEvidenceEvent>,
) -> Result<(CommandResult, String), FlintError> {
    events.push(operation.event(FlintEvidenceEventKind::OperationStarted));
    match dispatch_argv(
        name,
        args,
        stdin,
        timeout,
        extra_env,
        state,
        io,
        manifest,
        payload_refinement,
        additions,
        operation,
        events,
    ) {
        Ok((result, capability)) => {
            let mut finished = operation.event(FlintEvidenceEventKind::OperationFinished);
            finished.shell_exit_code = Some(result.status);
            finished.stdout = Some(owned_output(&result.stdout, Vec::new()));
            finished.stderr = Some(owned_output(&result.stderr, Vec::new()));
            events.push(finished);
            Ok((result, capability))
        }
        Err(error) => {
            let mut failed = operation.event(if error.code == FlintErrorCode::TimedOut {
                FlintEvidenceEventKind::OperationCancelled
            } else {
                FlintEvidenceEventKind::OperationFailed
            });
            failed.error_code = Some(error.code);
                    failed.shell_exit_code = error.shell_exit_code;
            failed.outcome = Some(outcome_for_error(&error, false));
            failed.partial_mutations = error.partial_mutations.clone();
            events.push(failed);
            Err(error)
        }
    }
}

/// The interpretation `xargs` will execute, including where the child command
/// begins — the boundary a boolean validator cannot express.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedXargs {
    pub batch_size: Option<usize>,
    pub replace_token: Option<String>,
    pub null_separated: bool,
    pub no_run_if_empty: bool,
    /// argv of the child. `xargs` with no command runs `echo`, as GNU does.
    pub command_argv: Vec<String>,
}

fn parse_xargs_count(value: Option<&str>) -> Result<usize, FlintError> {
    value.and_then(|s| s.parse::<usize>().ok()).filter(|n| *n > 0)
        .ok_or_else(|| FlintError::runtime(FlintErrorCode::ExecutionFailed,
            "xargs -n requires a positive integer"))
}

fn parse_xargs_token(value: Option<&str>) -> Result<String, FlintError> {
    value.filter(|s| !s.is_empty()).map(str::to_owned)
        .ok_or_else(|| FlintError::runtime(FlintErrorCode::ExecutionFailed,
            "xargs -I requires a nonempty replacement token"))
}

pub fn parse_xargs(args: &[String]) -> Result<ValidatedXargs, FlintError> {
    let mut batch_size: Option<usize> = None;
    let mut replace_token: Option<String> = None;
    let mut null_separated = false;
    let mut no_run_if_empty = false;
    let mut command_argv: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        if !command_argv.is_empty() {
            command_argv.push(arg.to_string());
            index += 1;
            continue;
        }
        match arg {
            "-n" => {
                index += 1;
                batch_size = Some(parse_xargs_count(args.get(index).map(String::as_str))?);
            }
            "-I" => {
                index += 1;
                replace_token = Some(parse_xargs_token(args.get(index).map(String::as_str))?);
            }
            value if value.starts_with("-n") && value.len() > 2 => {
                batch_size = Some(parse_xargs_count(Some(&value[2..]))?);
            }
            value if value.starts_with("-I") && value.len() > 2 => {
                replace_token = Some(parse_xargs_token(Some(&value[2..]))?);
            }
            "--" => {
                command_argv.extend_from_slice(&args[index + 1..]);
                break;
            }
            "-0" | "--null" => null_separated = true,
            "-r" | "--no-run-if-empty" => no_run_if_empty = true,
            value if value.starts_with('-') && value.len() > 1 => {
                return Err(FlintError::runtime(
                    FlintErrorCode::UnsupportedConstruct,
                    format!("xargs supports -n -I -0 -r; got {value}"),
                ))
            }
            value => command_argv.push(value.to_string()),
        }
        index += 1;
    }
    if command_argv.is_empty() {
        command_argv.push("echo".to_string());
    }
    Ok(ValidatedXargs { batch_size, replace_token, null_separated, no_run_if_empty, command_argv })
}

// The xargs input grammar is not shell expansion: quotes and backslash
// group bytes into arguments without evaluating substitutions or globbing.
fn parse_xargs_items(input:&str,by_line:bool)->(Vec<String>,Option<String>) {
    let mut items=Vec::new();let mut token=String::new();let mut started=false;
    let mut quote=None;let mut escape=false;
    for ch in input.chars() {
        if escape {token.push(ch);started=true;escape=false;continue;}
        if let Some(q)=quote {
            if ch==q {quote=None;continue;}
            if ch!='\n' {token.push(ch);continue;}
            return (items,Some(format!("xargs: unmatched {} quote; by default quotes are special to xargs unless you use the -0 option\n",if q=='\'' {"single"}else{"double"})));
        }
        match ch {
            '\\'=>{escape=true;started=true;}
            '\''|'"'=>{quote=Some(ch);started=true;}
            ch if ch=='\n' || (!by_line && matches!(ch,' '| '\t' | '\r' | '\x0b' | '\x0c'))=>{
                if started {items.push(std::mem::take(&mut token));started=false;}
            }
            ' '| '\t' if by_line && !started=>{}
            _=>{token.push(ch);started=true;}
        }
    }
    if let Some(q)=quote {
        return (items,Some(format!("xargs: unmatched {} quote; by default quotes are special to xargs unless you use the -0 option\n",if q=='\'' {"single"}else{"double"})));
    }
    if escape {token.push('\\');}
    if started {items.push(token);}
    (items,None)
}

fn run_xargs(
    args: &[String],
    stdin: Vec<u8>,
    state: &mut ShellState,
    io: &FlintIo<'_>,
    manifest: &CapabilityManifest,
    payload_refinement: Option<&PayloadRefinementBinding>,
    additions: &[(String, String)],
    operation: &OperationIdentity,
    events: &mut Vec<FlintEvidenceEvent>,
) -> Result<(CommandResult, String), FlintError> {
    let ValidatedXargs {
        batch_size,
        replace_token,
        null_separated,
        no_run_if_empty,
        command_argv,
    } = parse_xargs(args)?;

    let input = String::from_utf8_lossy(&stdin);
    let (items,parse_error)=if null_separated {
        (input.split_terminator('\0').map(str::to_string).collect::<Vec<_>>(),None)
    } else {
        parse_xargs_items(&input,replace_token.is_some())
    };

    let mut aggregate = CommandResult::success(Vec::new());
    let mut any_failed = false;
    let mut batch_index = 0u64;
    let mut run_batch = |batch_args: Vec<String>,
                         state: &mut ShellState,
                         aggregate: &mut CommandResult|
     -> Result<bool, FlintError> {
        let operation = operation.child(
            &format!("xargs:{batch_index}"),
            Some(command_argv[0].clone()),
        );
        batch_index = batch_index.saturating_add(1);
        let _detached_stdin = io.detach_prepared_stdin();
        let (result, _) = dispatch_nested_argv(
            &command_argv[0],
            &batch_args,
            Vec::new(),
            None,
            &[],
            state,
            io,
            manifest,
            payload_refinement,
            additions,
            &operation,
            events,
        )?;
        aggregate.stdout.extend_from_slice(&result.stdout);
        aggregate.stderr.extend_from_slice(&result.stderr);
        Ok(result.status != 0)
    };

    // GNU `xargs -r` / `--no-run-if-empty`: when the input yields no items the
    // command is not run at all -- including the implicit `echo` default. This
    // gate sits ahead of every dispatch branch so the suppressed form also costs
    // no child operation, no child capability work, and no process budget, and
    // so it cannot be bypassed by combining `-r` with `-I`/`-n`/`-0`.
    if no_run_if_empty && items.is_empty() && parse_error.is_none() {
        return Ok((CommandResult::success(Vec::new()), "builtin".to_string()));
    }

    if let Some(token) = replace_token {
        for item in items {
            let batch_args: Vec<String> = command_argv[1..]
                .iter()
                .map(|arg| arg.replace(&token, &item))
                .collect();
            any_failed |= run_batch(batch_args, state, &mut aggregate)?;
        }
    } else if items.is_empty() {
        if let Some(error)=parse_error.as_ref() {
            return Ok((CommandResult::failure(error.clone()),"builtin".to_string()));
        }
        let batch_args = command_argv[1..].to_vec();
        any_failed |= run_batch(batch_args, state, &mut aggregate)?;
    } else {
        let chunk = batch_size.unwrap_or(items.len()).max(1);
        for batch in items.chunks(chunk) {
            let mut batch_args = command_argv[1..].to_vec();
            batch_args.extend(batch.iter().cloned());
            any_failed |= run_batch(batch_args, state, &mut aggregate)?;
        }
    }
    aggregate.status = if let Some(error)=parse_error {
        aggregate.stderr.extend_from_slice(error.as_bytes());1
    } else if any_failed {123} else {0};
    Ok((aggregate, "builtin".to_string()))
}

/// The interpretation `timeout` will execute: the parsed duration and where the
/// child command begins. `None` means an operand was missing, which the builtin
/// reports as a failure rather than an error.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedTimeout {
    pub limit: std::time::Duration,
    pub capped: bool,
    pub child_argv: Vec<String>,
}

pub fn parse_timeout(args: &[String]) -> Result<Option<ValidatedTimeout>, FlintError> {
    let Some(raw_limit) = args.first() else { return Ok(None) };
    let seconds = super::coreutils::duration_seconds(raw_limit).ok_or_else(|| {
        FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("timeout: invalid duration: {raw_limit}"),
        )
    })?;
    if args.len() < 2 {
        return Ok(None);
    }
    Ok(Some(ValidatedTimeout {
        limit: std::time::Duration::from_secs_f64(seconds.min(600.0)),
        capped: seconds > 600.0,
        child_argv: args[1..].to_vec(),
    }))
}

fn run_timeout(
    args: &[String],
    stdin: Vec<u8>,
    state: &mut ShellState,
    io: &FlintIo<'_>,
    manifest: &CapabilityManifest,
    payload_refinement: Option<&PayloadRefinementBinding>,
    additions: &[(String, String)],
    operation: &OperationIdentity,
    events: &mut Vec<FlintEvidenceEvent>,
) -> Result<(CommandResult, String), FlintError> {
    let validated = match parse_timeout(args)? {
        Some(validated) => validated,
        None => {
            let result = CommandResult::failure(if args.is_empty() {
                "timeout: missing duration operand\n"
            } else {
                "timeout: missing command operand\n"
            });
            io.charge_observed_output(result.stdout.len(), result.stderr.len())?;
            return Ok((
                result,
                "builtin".to_string(),
            ))
        }
    };
    let child = &validated.child_argv[0];
    let child_args = &validated.child_argv[1..];
    let limit = validated.limit;
    let child_operation = operation.child("timeout-child", Some(child.to_string()));

    // FLINT-TIMEOUT-001: the duration used to reach only the external spawn
    // path, so `timeout 1 grep -r x .` ran unbounded and could never produce
    // 124. A builtin child is bounded here instead, enforced at the broker on
    // every filesystem touch.
    //
    // C17: the scope is execution-branch scoped and derived in one step —
    // `min(branch deadline, now + limit)` — so a nested `timeout` narrows and
    // never widens, a concurrent pipeline sibling can neither clear nor widen
    // this branch's deadline, and the guard restores the previous deadline on
    // every exit path, errors included. The explicit drop keeps the window
    // identical to the dispatch itself.
    let requested = (!limit.is_zero()).then_some(limit);
    let cap_won = validated.capped && io.effective_timeout(None).0.is_none_or(|d| d > limit);
    let started = std::time::Instant::now();
    let deadline_scope = requested.map(|limit| io.enter_command_deadline(limit));
    let outcome = dispatch_nested_argv(
        child, child_args, stdin, requested, &[], state, io, manifest, payload_refinement, additions,
        &child_operation, events,
    );
    drop(deadline_scope);
    let cap_expired = cap_won && started.elapsed() >= limit;

    match outcome {
        // Silent on expiry, as GNU timeout is. The foreground-budget case keeps
        // its diagnostic (see the external path) because that is Flint's own
        // limit firing on a command the caller never asked to bound; an explicit
        // `timeout N` needs no explanation beyond 124.
        Err(error) if error.code == FlintErrorCode::TimedOut => {
            let result = CommandResult {
                status: 124,
                native_status: None,
                stdout: Vec::new(),
                stderr: if cap_expired {
                    b"flint: timeout reached Flint's 600-second maximum\n".to_vec()
                } else if error.message.contains("foreground limit") {
                    format!("flint: {}\n", error.message).into_bytes()
                } else {
                    Vec::new()
                },
                network: None,
            };
            io.charge_observed_output(result.stdout.len(), result.stderr.len())?;
            Ok((result, "builtin".to_string()))
        }
        Ok((mut result, name)) if cap_expired && result.status == 124 => {
            let diagnostic = b"flint: timeout reached Flint's 600-second maximum\n";
            io.charge_observed_output(0, diagnostic.len())?;
            result.stderr.extend_from_slice(diagnostic);
            Ok((result, name))
        }
        other => other,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_env(
    args: &[String],
    stdin: Vec<u8>,
    timeout: Option<std::time::Duration>,
    state: &mut ShellState,
    io: &FlintIo<'_>,
    manifest: &CapabilityManifest,
    payload_refinement: Option<&PayloadRefinementBinding>,
    additions: &[(String, String)],
    operation: &OperationIdentity,
    events: &mut Vec<FlintEvidenceEvent>,
) -> Result<(CommandResult, String), FlintError> {
    let mut overlays: Vec<(String, String)> = Vec::new();
    let mut rest = &args[..];
    while let Some((first, remaining)) = rest.split_first() {
        if is_assignment(first) {
            let (key, value) = first.split_once('=').unwrap();
            // `env FOO=bar cmd` does not mutate the shell's environment, but it
            // does set the variable for the child — environment-dependent
            // execution, which is the half of the Env family that matters.
            io.authorize_env(key);
            io.mutate_env(key)?;
            overlays.push((key.to_string(), value.to_string()));
            rest = remaining;
        } else {
            break;
        }
    }
    // env is a child environment, including when the child is another
    // Flint builtin or env wrapper. Local unexported names do not cross it.
    let mut child_state = state.clone();
    child_state.env.retain(|key, _| child_state.exported.contains(key));
    for (key, value) in overlays {
        child_state.exported.insert(key.clone());
        child_state.unset_native.remove(&key);
        child_state.env.insert(key, value);
    }
    match rest.split_first() {
        None => {
            let result = super::coreutils::env_print(&child_state.env, &child_state.exported);
            io.charge_observed_output(result.stdout.len(), result.stderr.len())?;
            Ok((result, "builtin".to_string()))
        }
        Some((child, child_args)) => {
            let child_operation = operation.child("env-child", Some(child.to_string()));
            dispatch_nested_argv(
                child, child_args, stdin, timeout, &[], &mut child_state, io,
                manifest, payload_refinement, additions, &child_operation, events,
            )
        }
    }
}

// WS-PERM: `pub(crate)` because the static semantic analyzer
// (`super::semantics`) dry-runs THIS function — not a second table — to derive
// permission-relevant effects. It is the one place execution declares what a
// builtin will do; the broker denies any builtin I/O not declared here.
pub(crate) fn authorize_builtin_effects(
    name: &str,
    args: &[String],
    cwd: &Path,
    home: Option<&str>,
    io: &FlintIo,
) {
    let plan = match name {
        "cp" | "copy" => builtins::parse_copy_args(name, args).ok().map(builtins::C31Plan::Cp),
        "diff" => super::coreutils::parse_diff_args(args).ok().map(builtins::C31Plan::Diff),
        "test" | "[" => builtins::parse_test_invocation(name, args).ok().map(builtins::C31Plan::Test),
        _ => None,
    };
    let archive_plan = super::archive::parse_plan(name, args).ok().flatten();
    authorize_builtin_effects_with_plan(
        name,
        args,
        cwd,
        home,
        None,
        None,
        io,
        plan.as_ref(),
        archive_plan.as_ref(),
    );
}

fn authorize_builtin_effects_with_plan(
    name: &str,
    args: &[String],
    cwd: &Path,
    home: Option<&str>,
    oldpwd: Option<&str>,
    logical_cwd: Option<&Path>,
    io: &FlintIo,
    plan: Option<&builtins::C31Plan>,
    archive_plan: Option<&super::archive::ArchivePlan>,
) {
    let authorize_paths = |kind, values: Vec<&str>| {
        for value in values {
            let virtual_path = value.replace('\\', "/").to_ascii_lowercase();
            if value != "-" && !virtual_path.starts_with("/dev/") {
                io.authorize_path(kind, &resolve_path(cwd, value));
            }
        }
    };
    let authorize_trees = |kind, values: Vec<&str>| {
        for value in values {
            if value != "-" {
                io.authorize_tree(kind, &resolve_path(cwd, value));
            }
        }
    };

    match name {
        "cd" => {
            if let Ok((target, _)) = builtins::cd_target(args, home, oldpwd) {
                let target = if target.is_empty() { "." } else { target };
                // A selected HOME/OLDPWD value is a literal path, not a second
                // option scan. Virtual device paths remain undeclared.
                if !target.replace('\\', "/").to_ascii_lowercase().starts_with("/dev/") {
                    let path = builtins::cd_path_plan(cwd, logical_cwd.unwrap_or(cwd), target).path;
                    io.authorize_path(EffectKind::Read, &path);
                    io.authorize_path(EffectKind::Cwd, &path);
                }
            }
        }
        // Environment mutation is declared per variable name, so a script that
        // declared `FOO` cannot then rewrite `PATH`.
        "export" => {
            for arg in args {
                io.authorize_env(arg.split_once('=').map_or(arg.as_str(), |(key, _)| key));
            }
        }
        "unset" => {
            for arg in args {
                io.authorize_env(arg);
            }
        }
        "ps" => {
            if super::coreutils::validate_ps_args(args).is_ok() {io.authorize_process_inspect();}
        }
        "df" => {
            if let Ok((_,targets))=super::coreutils::df_args(args) {
                for target in targets {io.authorize_path(EffectKind::Read,&resolve_path(cwd,target));}
            }
        }
        "kill" => {
            for pid in builtins::operands(args, &[]) {
                if let Ok(pid) = pid.parse::<u32>() {
                    io.authorize_process_signal(pid);
                }
            }
        }
        "cat" => authorize_paths(EffectKind::Read, builtins::operands(args, &[])),
        "ls" | "dir" => {
            let values = builtins::operands(args, &[]);
            let targets: Vec<&str> = if values.is_empty() { vec!["."] } else { values };
            authorize_paths(EffectKind::Read, targets.clone());
            // A LONG listing reads each entry's metadata, which a plain one
            // never does. The authority is widened exactly when the flag that
            // needs it is present, and only to the IMMEDIATE CHILDREN of the
            // directories named -- enumerated through FlintIo, which the line
            // above just authorized, rather than through the host filesystem
            // directly or a whole-subtree grant a non-recursive listing does
            // not need.
            if builtins::validate_ls_argv(args).is_ok_and(|plan| plan.long || plan.time_sort) {
                for target in targets {
                    let directory = resolve_path(cwd, target);
                    if let Ok(entries) = io.read_dir(&directory) {
                        for entry in entries {
                            io.authorize_path(EffectKind::Read, &entry.path());
                        }
                    }
                    io.authorize_path(EffectKind::Read, &directory.join("."));
                    io.authorize_path(EffectKind::Read, &directory.join(".."));
                }
            }
        }
        "head" | "tail" => {
            if let Ok(plan)=builtins::parse_head_tail(name,args){
                authorize_paths(EffectKind::Read,plan.file.into_iter().collect());
            }
        }
        "wc" | "sort" | "uniq" => {
            authorize_paths(EffectKind::Read, builtins::operands(args, &[]));
        }
        "grep" | "sed" => {
            let dispatch_args = if name=="grep" {builtins::grep_dispatch_args(args)} else {args.to_vec()};
            let values = builtins::operands(&dispatch_args, &[]);
            let mut operands: Vec<&str> = values.into_iter().skip(1).filter(|v|*v!="-").collect();
            // FLINT-SED-001: `sed -i` rewrites its input, and `-i.bak` also
            // writes the backup. Declared here or the broker refuses the write
            // the builtin is about to make.
            if name == "sed" {
                if let Some(suffix) = builtins::sed_in_place_suffix(args) {
                    authorize_paths(EffectKind::Write, operands.clone());
                    if let (Some(suffix), Some(target)) = (suffix, operands.first()) {
                        authorize_paths(EffectKind::Write, vec![&format!("{target}{suffix}")]);
                    }
                }
            }
            // `grep -r DIR` reads a whole subtree, so it must declare a tree
            // effect. Declaring only the exact path would authorize the
            // directory and deny every file inside it.
            let recursive = name == "grep" && builtins::grep_is_recursive(&dispatch_args);
            if recursive {
                if builtins::operands(&dispatch_args,&[]).len()==1 {operands.push(".");}
                authorize_trees(EffectKind::Read, operands);
            } else {
                authorize_paths(EffectKind::Read, operands);
            }
        }
        "findstr" => {
            // Translate slash-flags first so /I and /N are not misread as file
            // operands; then the file(s) sit after the pattern, as in grep.
            let translated = builtins::findstr_to_grep_args(args);
            let values = builtins::operands(&translated, &[]);
            authorize_paths(EffectKind::Read, values.into_iter().skip(1).collect());
        }
        "awk" => {
            let values = builtins::operands(args, &["-F"]);
            authorize_paths(EffectKind::Read, values.into_iter().skip(1).collect());
        }
        "test" | "[" => {
            if let Some(builtins::C31Plan::Test(builtins::TestPlan::File { path, .. })) = plan {
                authorize_paths(EffectKind::Read, vec![path.as_str()]);
            }
        }
        "mkdir" => {
            if let Ok((_, values)) = builtins::parse_mkdir_args(args) {
                authorize_paths(EffectKind::Write, values.into_iter().filter(|v| !v.is_empty()).collect());
            }
        }
        // DOS `md` alias retains its existing parsing until C56.
        "md" => authorize_paths(EffectKind::Write, builtins::operands(args, &[]).into_iter().filter(|v| !v.is_empty()).collect()),
        "touch" => {
            if let Ok((_, values)) = builtins::parse_touch_args(args) {
                authorize_paths(EffectKind::Write, values);
            }
        }
        "rm" => {
            if let Ok((_, recursive, values)) = builtins::parse_rm_args(args) {
                let values=values.into_iter().filter(|v| !v.is_empty()).collect();
                if recursive {
                    authorize_trees(EffectKind::Delete, values);
                } else {
                    authorize_paths(EffectKind::Delete, values);
                }
            }
        }
        // DOS `del`/`erase` aliases retain their existing parsing until C56.
        "del" | "erase" => authorize_paths(EffectKind::Delete, builtins::operands(args, &[]).into_iter().filter(|v| !v.is_empty()).collect()),
        "cp" | "copy" => {
            if let Some(builtins::C31Plan::Cp(plan)) = plan {
                if let Some((sources, destination)) = &plan.paths {
                    if destination.is_empty() { return; }
                    let names = sources.iter().map(String::as_str).filter(|v| !v.is_empty()).collect();
                    if plan.recursive { authorize_trees(EffectKind::Read, names); }
                    else { authorize_paths(EffectKind::Read, names); }
                    // Exact destination metadata probe; no blanket grant over
                    // the target directory or its unrelated children.
                    io.authorize_path(EffectKind::Write, &resolve_path(cwd, destination));
                    if let Ok(Some(targets)) = plan.targets(cwd, io) {
                        for ((_, target),source) in targets.into_iter().zip(sources) {
                            if source.is_empty() { continue; }
                            if plan.recursive { io.authorize_tree(EffectKind::Write, &target); }
                            else { io.authorize_path(EffectKind::Write, &target); }
                        }
                    }
                }
            }
        }
        // DOS `move`/`ren`/`rename` alias mv.
        "mv" | "move" | "ren" | "rename" => {
            let values = builtins::operands(args, &[]);
            if values.len()>=2 {
                let (destination,sources)=values.split_last().unwrap();
                if destination.is_empty() { return; }
                authorize_paths(EffectKind::Delete,sources.iter().copied().filter(|v| !v.is_empty()).collect());
                authorize_paths(EffectKind::Write,vec![*destination]);
                if let Ok(Some(targets))=builtins::move_targets(&values,cwd,io) {
                    for ((_,target),source) in targets.into_iter().zip(sources) {
                        if !source.is_empty() {io.authorize_path(EffectKind::Write,&target);}
                    }
                }
            }
        }
        // WS-B coreutils closure.
        //
        // `find` declares from its AUTHORITATIVE parse, not an operand scan.
        // An expression can carry words no flag-list anticipates (`!`, `(`),
        // and a scan that guessed wrong would either under-declare the read or
        // authorize a path nobody asked for. The parse is infallible about
        // where traversal starts; when it refuses, dispatch refuses too, so
        // there is nothing left to authorize.
        "du" => {
            let values = builtins::operands(args, &[]);
            authorize_trees(
                EffectKind::Read,
                if values.is_empty() { vec!["."] } else { values },
            );
        }
        "find" => match crate::flint::coreutils::parse_find(args) {
            Ok(validated) => authorize_trees(
                EffectKind::Read,
                validated.starts.iter().map(String::as_str).filter(|v| !v.is_empty()).collect(),
            ),
            Err(_) => {}
        },
        "diff" => {
            if let Some(builtins::C31Plan::Diff(plan)) = plan {
                if plan.files.len() != 2 {
                    return;
                }
                let files = plan.files.iter().map(String::as_str).collect::<Vec<_>>();
                if plan.recursive {
                    authorize_trees(EffectKind::Read, files);
                } else {
                    authorize_paths(EffectKind::Read, files.clone());
                    if files.iter().all(|name| *name!="-") {
                        let paths=files.iter().map(|name|resolve_path(cwd,name)).collect::<Vec<_>>();
                        if let (Ok(left),Ok(right))=(io.metadata(&paths[0]),io.metadata(&paths[1])) {
                            if left.is_dir()!=right.is_dir() {
                                let directory=if left.is_dir(){0}else{1};
                                if let Some(basename)=paths[1-directory].file_name() {
                                    io.authorize_path(EffectKind::Read,&paths[directory].join(basename));
                                }
                            }
                        }
                    }
                    for name in files {
                        if name == "-" { continue; }
                        let root = resolve_path(cwd, name);
                        if let Ok(entries) = io.read_dir(&root) {
                            for entry in entries {
                                io.authorize_path(EffectKind::Read, &entry.path());
                            }
                        }
                    }
                }
            }
        }
        "cut" | "nl" | "rev" | "sha256sum" | "md5sum" | "stat" | "realpath" | "readlink" => {
            authorize_paths(
                EffectKind::Read,
                builtins::operands(args, &["-d", "-f", "-c", "--delimiter", "--fields", "--characters"]),
            );
        }
        "paste" => {
            if let Ok(plan) = super::coreutils::parse_paste_args(args) {
                authorize_paths(EffectKind::Read, plan.files.iter().map(String::as_str).collect());
            }
        }
        "comm" => {
            authorize_paths(EffectKind::Read, builtins::operands(args, &["-d"]));
        }
        "tee" => {
            for value in builtins::operands(args,&[]) {
                if !value.replace('\\',"/").to_ascii_lowercase().starts_with("/dev/") {
                    io.authorize_path(EffectKind::Write,&resolve_path(cwd,value));
                }
            }
        },
        "fetch" | "curl" | "wget" => {
            let targets = fetch::output_targets(name, args);
            authorize_paths(
                EffectKind::Write,
                targets.iter().map(String::as_str).collect(),
            );
        }
        "tar" | "zip" | "unzip" => {
            if let Some(plan) = archive_plan {
                authorize_archive_plan(plan, cwd, io);
            }
        }
        _ => {}
    }
}

fn authorize_archive_plan(plan: &super::archive::ArchivePlan, cwd: &Path, io: &FlintIo) {
    let effects = plan.effects();
    for path in effects.file_reads {
        io.authorize_path(EffectKind::Read, &resolve_path(cwd, &path));
    }
    for path in effects.tree_reads {
        io.authorize_tree(EffectKind::Read, &resolve_path(cwd, &path));
    }
    for path in effects.file_writes {
        io.authorize_path(EffectKind::Write, &resolve_path(cwd, &path));
    }
    for path in effects.tree_writes {
        io.authorize_tree(EffectKind::Write, &resolve_path(cwd, &path));
    }
}

fn is_assignment(value: &str) -> bool {
    value.split_once('=').is_some_and(|(key, _)| !key.is_empty() && key.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') && !key.starts_with(|ch: char| ch.is_ascii_digit()))
}

/// Names a script referenced with `$NAME` or `${NAME...}` that the host defines
/// and the sanitized environment withheld. Deliberately computed from the raw
/// script rather than during expansion: expansion has no stderr to speak into,
/// and one notice per run beats one per substitution.
fn filtered_names_referenced(
    command: &str,
    env: &std::collections::BTreeMap<String, String>,
) -> Vec<String> {
    let bytes = command.as_bytes();
    let mut names: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] != b'$' {
            index += 1;
            continue;
        }
        let mut cursor = index + 1;
        if bytes.get(cursor) == Some(&b'{') {
            cursor += 1;
        }
        let start = cursor;
        while cursor < bytes.len()
            && (bytes[cursor].is_ascii_alphanumeric() || bytes[cursor] == b'_')
        {
            cursor += 1;
        }
        if cursor > start {
            let name = &command[start..cursor];
            if !env.contains_key(name)
                && std::env::var(name).is_ok_and(|value| !value.is_empty())
                && !names.iter().any(|seen| seen == name)
            {
                names.push(name.to_string());
            }
        }
        index = cursor.max(index + 1);
    }
    names
}

fn safe_shell_environment(additions: &[(String, String)]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in ["HOME", "USERPROFILE", "TEMP", "TMP", "LANG", "LC_ALL"] {
        if let Ok(value) = std::env::var(key) { env.insert(key.to_string(), value); }
    }
    // Present in the shell's own environment too, so `${FLINT_ENV_FILTERED}`
    // answers "is what I am seeing the whole truth?" without running anything.
    env.insert("FLINT_ENV_FILTERED".to_string(), "1".to_string());
    for (key, value) in additions { env.insert(key.clone(), value.clone()); }
    env
}

struct ShapedOutput {
    value: String,
    truncated: bool,
}

#[cfg(test)]
fn shape_output(command: &str, value: &str) -> String {
    shape_output_with_limit(command, value, PRESENTATION_LIMIT).value
}

fn shape_output_with_limit(command: &str, value: &str, limit: usize) -> ShapedOutput {
    if value.chars().count() <= limit {
        return ShapedOutput { value: value.to_string(), truncated: false };
    }
    let lower = command.to_ascii_lowercase();
    for (commands, filter) in PRESENTATION_FILTERS {
        if commands.contains(&lower.as_str()) {
            if let Some(filtered) = filter(value) {
                return if filtered.chars().count() <= limit {
                    ShapedOutput { value: filtered, truncated: false }
                } else {
                    ShapedOutput {
                        value: cap_head_tail(&filtered, limit, "presentation filtered"),
                        truncated: true,
                    }
                };
            }
        }
    }
    ShapedOutput {
        value: cap_head_tail(value, limit, "presentation truncated; retained evidence available"),
        truncated: true,
    }
}

fn rust_diagnostic_filter(value: &str) -> Option<String> {
    let output = value
        .lines()
        .filter(|line| {
            let line = line.to_ascii_lowercase();
            line.contains("error")
                || line.contains("warning")
                || line.contains("failed")
                || line.contains("test result")
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!output.is_empty()).then_some(output)
}

fn git_output_filter(value: &str) -> Option<String> {
    let output = value
        .lines()
        .filter(|line| {
            line.starts_with("diff --git")
                || line.starts_with("@@")
                || line.starts_with("+++")
                || line.starts_with("---")
                || line.starts_with('+')
                || line.starts_with('-')
                || line.starts_with("On branch ")
                || line.starts_with("Your branch ")
                || line.starts_with("Changes ")
                || line.starts_with("Untracked files")
                || line.starts_with("nothing to commit")
                || line.starts_with('\t')
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!output.is_empty()).then_some(output)
}

fn retain_evidence(value: &str) -> String {
    if value.chars().count() <= EVIDENCE_RETENTION_LIMIT {
        value.to_string()
    } else {
        cap_head_tail(
            value,
            EVIDENCE_RETENTION_LIMIT,
            &format!(
                "evidence retention truncated; original UTF-8 bytes={}",
                value.len()
            ),
        )
    }
}

fn cap_head_tail(value: &str, limit: usize, reason: &str) -> String {
    let marker = format!("\n...[Flint {reason}]...\n");
    if limit <= marker.chars().count() {
        return value.chars().take(limit).collect();
    }
    let available = limit.saturating_sub(marker.chars().count());
    let head_count = available / 2;
    let tail_count = available.saturating_sub(head_count);
    let head = value.chars().take(head_count).collect::<String>();
    let tail = value
        .chars()
        .rev()
        .take(tail_count)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>();
    format!("{head}{marker}{tail}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn builtin_only_commands_can_promote_without_a_child_process_identity() {
        let temp = tempfile::tempdir().unwrap();
        let mut prepared = preflight("echo ready", temp.path(), &StandaloneHost::default()).unwrap();
        for command in [
            "grep -a -o -E 'literal' archive.asar | head -3",
            "echo first; wc -l file.txt",
            "grep text file.txt && head -1 file.txt",
        ] {
            prepared.script = parser::parse(command).unwrap();
            assert!(prepared.runs_inline_only(), "expected inline execution: {command}");
        }
        for command in [
            "git status",
            "grep text file.txt | git log -1",
            "env grep text file.txt",
            "xargs git status",
            "timeout 10 grep text file.txt",
            "echo $(git status)",
        ] {
            prepared.script = parser::parse(command).unwrap();
            assert!(!prepared.runs_inline_only(), "external launch must retain durable custody: {command}");
        }
    }

    #[test]
    fn massive_asar_style_grep_fails_explicitly_even_when_piped_to_head() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("archive.asar");
        std::fs::File::create(&path).unwrap().set_len(128 * 1024 * 1024 + 1).unwrap();
        let error = run_standalone(
            "grep -a -o -E '.{900}\\[executable, \"mcp\"\\].{300}' archive.asar | head -3",
            temp.path(), temp.path(), &[],
        ).unwrap_err();
        assert!(error.message.contains("exceeds 128 MiB"), "{error:?}");
    }

    #[test]
    fn pathological_newline_free_search_reports_its_bounded_line_limit() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("minified.bin"), vec![b'x'; 16 * 1024 * 1024 + 2]).unwrap();
        let error = run_standalone(
            "grep -a needle minified.bin | head -3",
            temp.path(), temp.path(), &[],
        ).unwrap_err();
        assert!(error.message.contains("line exceeding 16 MiB"), "{error:?}");
    }

    #[test]
    fn active_grep_scan_observes_managed_cancellation_between_lines() {
        struct CancelDuringScan(std::sync::atomic::AtomicUsize);
        impl FlintOutputSink for CancelDuringScan {
            fn stdout(&self, _: &[u8]) {}
            fn stderr(&self, _: &[u8]) {}
            fn cancelled(&self) -> bool {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 40
            }
        }
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("lines.txt"), "no match here\n".repeat(1_000)).unwrap();
        let sink = Arc::new(CancelDuringScan(std::sync::atomic::AtomicUsize::new(0)));
        let error = execute_with_output_sink(
            "grep needle lines.txt | head -3",
            temp.path(), temp.path(), &[], &StandaloneHost::default(), Some(sink.clone()),
        ).unwrap_err();
        assert!(sink.0.load(std::sync::atomic::Ordering::SeqCst) > 40);
        assert!(error.message.contains("cancelled"), "{error:?}");
    }

    #[test]
    fn foreground_lifecycle_settles_before_output_shaping() {
        struct Observer(std::sync::Mutex<Vec<&'static str>>);
        impl FlintOutputSink for Observer {
            fn stdout(&self, _: &[u8]) {}
            fn stderr(&self, _: &[u8]) {}
            fn command_started(&self) { self.0.lock().unwrap().push("started"); }
            fn command_resumed(&self) { self.0.lock().unwrap().push("resumed"); }
            fn command_settling(&self) { self.0.lock().unwrap().push("settling"); }
        }
        let temp = tempfile::tempdir().unwrap();
        let sink = Arc::new(Observer(std::sync::Mutex::new(Vec::new())));
        let output = execute_with_output_sink("echo first; echo second", temp.path(), temp.path(), &[], &StandaloneHost::default(), Some(sink.clone())).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        let events = sink.0.lock().unwrap();
        assert_eq!(events.first(), Some(&"started"));
        assert_eq!(events.last(), Some(&"settling"));
        assert_eq!(events.iter().filter(|event| **event == "resumed").count(), 2);
    }

    #[test]
    fn managed_builtin_sleep_observes_cancellation() {
        struct Observer {
            cancelled: std::sync::atomic::AtomicBool,
            first_check: std::sync::atomic::AtomicBool,
            entered: std::sync::mpsc::Sender<()>,
        }
        impl FlintOutputSink for Observer {
            fn stdout(&self, _: &[u8]) {}
            fn stderr(&self, _: &[u8]) {}
            fn cancelled(&self) -> bool {
                let cancelled = self.cancelled.load(std::sync::atomic::Ordering::SeqCst);
                if self.first_check.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    self.entered.send(()).unwrap();
                }
                cancelled
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let (entered, receive) = std::sync::mpsc::channel();
        let sink = Arc::new(Observer {
            cancelled: std::sync::atomic::AtomicBool::new(false),
            first_check: std::sync::atomic::AtomicBool::new(true),
            entered,
        });
        let worker_sink = sink.clone();
        let root = temp.path().to_path_buf();
        let worker = std::thread::spawn(move || execute_with_output_sink(
            "sleep 0.5", &root, &root, &[], &StandaloneHost::default(), Some(worker_sink),
        ));
        receive.recv_timeout(Duration::from_secs(5)).unwrap();
        sink.cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
        let result = worker.join().unwrap();
        assert!(result.is_err(), "sleep must stop at its cancellation checkpoint");
        assert!(result.err().unwrap().message.contains("cancelled"));
    }

    use super::*;
    use crate::flint::host::StandaloneHost;
    use sha2::Digest;
    use std::sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Condvar, Mutex as StdMutex,
    };

    /// Test-facing wrapper: every executor test runs against the pure-std
    /// StandaloneHost (WS-0 — the oracle runs independently of Code Dweller).
    fn run_standalone(
        command: &str,
        cwd: &Path,
        config: &Path,
        additions: &[(String, String)],
    ) -> Result<FlintOutput, FlintError> {
        let host = StandaloneHost::new();
        execute(command, cwd, config, additions, &host)
    }

    /// E-05: one mismatch taxonomy, defined once in the fixture.
    ///
    /// The fixture owns the vocabulary (`mismatchTaxonomy.axes`). This adapter
    /// reads it, refuses to grade at all if its compiled-in axis set has drifted
    /// from the fixture's, and can only emit a code the fixture declares. That
    /// is what makes a divergence nameable identically from either repository,
    /// instead of surfacing as bespoke assertion prose on whichever side tripped
    /// first.
    ///
    /// `REQUIRED_AXES` is explicit rather than derived on purpose: an axis
    /// silently dropped here would mean this side grades fewer dimensions than
    /// standalone and could report green while the other side reports red.
    ///
    /// Module-level rather than nested in the t01 projection test: the two t02
    /// tests below grade against the same vocabulary and must reach the same
    /// code, or a divergence could be named one way by the projection run and
    /// another way by the surrogate proof.
    use std::collections::BTreeMap;
    #[cfg(code_dweller_internal_flint_oracle)]
    use std::collections::BTreeSet;
    #[cfg(code_dweller_internal_flint_oracle)]
    use std::path::Component;
    #[cfg(code_dweller_internal_flint_oracle)]
    const TAXONOMY_VERSION: u64 = 1;
    #[cfg(code_dweller_internal_flint_oracle)]
    const AXIS_FIXTURE_CONTRACT: &str = "fixture_contract";
    #[cfg(code_dweller_internal_flint_oracle)]
    const AXIS_INVOCATION_IDENTITY: &str = "invocation_identity";
    #[cfg(code_dweller_internal_flint_oracle)]
    const AXIS_RESULT_CLASS: &str = "result_class";
    #[cfg(code_dweller_internal_flint_oracle)]
    const AXIS_SHELL_STATUS: &str = "shell_status";
    #[cfg(code_dweller_internal_flint_oracle)]
    const AXIS_STDOUT_BYTES: &str = "stdout_bytes";
    #[cfg(code_dweller_internal_flint_oracle)]
    const AXIS_STDERR_BYTES: &str = "stderr_bytes";
    #[cfg(code_dweller_internal_flint_oracle)]
    const AXIS_FILE_BYTES: &str = "file_bytes";
    #[cfg(code_dweller_internal_flint_oracle)]
    const AXIS_ARCHIVE_BYTES: &str = "archive_bytes";
    #[cfg(code_dweller_internal_flint_oracle)]
    const REQUIRED_AXES: [&str; 8] = [
        AXIS_FIXTURE_CONTRACT,
        AXIS_INVOCATION_IDENTITY,
        AXIS_RESULT_CLASS,
        AXIS_SHELL_STATUS,
        AXIS_STDOUT_BYTES,
        AXIS_STDERR_BYTES,
        AXIS_FILE_BYTES,
        AXIS_ARCHIVE_BYTES,
    ];

    #[cfg(code_dweller_internal_flint_oracle)]
    struct Taxonomy {
        codes: std::collections::BTreeSet<String>,
    }

    #[cfg(code_dweller_internal_flint_oracle)]
    impl Taxonomy {
        fn load(bank: &serde_json::Value) -> Self {
            let block = &bank["mismatchTaxonomy"];
            let version = block["version"].as_u64()
                .unwrap_or_else(|| panic!("fixture_contract: mismatchTaxonomy.version is missing"));
            assert_eq!(version, TAXONOMY_VERSION, "fixture_contract: unsupported mismatchTaxonomy version {version}");
            let axes = block["axes"].as_array()
                .unwrap_or_else(|| panic!("fixture_contract: mismatchTaxonomy.axes is missing"));
            let mut codes = std::collections::BTreeSet::new();
            for axis in axes {
                let code = axis["code"].as_str()
                    .unwrap_or_else(|| panic!("fixture_contract: taxonomy axis without a code: {axis}"));
                assert!(codes.insert(code.to_string()), "fixture_contract: duplicate taxonomy axis {code}");
            }
            let required = REQUIRED_AXES.iter().map(|code| code.to_string()).collect::<std::collections::BTreeSet<_>>();
            assert_eq!(codes, required,
                "fixture_contract: fixture taxonomy {codes:?} does not match this adapter's required axes {required:?}");
            Taxonomy { codes }
        }

        /// Gate every emission on the fixture having declared the code.
        /// Returning the `&'static` token keeps emitted codes compile-time known
        /// while still making an undeclared axis a hard failure rather than a new
        /// dialect.
        fn axis(&self, code: &'static str) -> &'static str {
            assert!(self.codes.contains(code), "fixture_contract: adapter emitted undeclared taxonomy axis {code}");
            code
        }
    }

    /// One classified divergence. `code` is always drawn from the fixture
    /// taxonomy via `Taxonomy::axis`, never written literally at a call site.
    #[cfg(code_dweller_internal_flint_oracle)]
    struct Mismatch {
        case_id: String,
        code: &'static str,
        detail: String,
    }

    #[cfg(code_dweller_internal_flint_oracle)]
    impl Mismatch {
        fn new(case_id: &str, code: &'static str, detail: impl Into<String>) -> Self {
            Mismatch { case_id: case_id.to_string(), code, detail: detail.into() }
        }
    }

    /// One report shape for both repositories, so the same divergence reads the
    /// same way whichever side observed it.
    #[cfg(code_dweller_internal_flint_oracle)]
    fn report(mismatches: &[Mismatch]) -> String {
        let lines = mismatches.iter()
            .map(|mismatch| format!("  {} [{}] {}", mismatch.case_id, mismatch.code, mismatch.detail))
            .collect::<Vec<_>>().join("\n");
        format!("convergence divergence classified by mismatchTaxonomy v{TAXONOMY_VERSION}: {} mismatch(es)\n{lines}",
            mismatches.len())
    }

    #[cfg(code_dweller_internal_flint_oracle)]
    fn is_safe_relative(raw: &str) -> bool {
        let path = Path::new(raw);
        !path.as_os_str().is_empty() && path.components().all(|part| matches!(part, Component::Normal(_)))
    }
    #[cfg(code_dweller_internal_flint_oracle)]
    fn safe_relative(raw: &str) -> &Path {
        let path = Path::new(raw);
        assert!(is_safe_relative(raw), "fixture_contract: unsafe fixture path: {raw}");
        path
    }
    /// Key *existence*, deliberately not "is not null".
    /// `expected.steerKind: null` and `expected.shellStatus: null` are
    /// meaningful pinned values -- a refusal pins no steer kind and no shell
    /// status -- so treating null as absent would make the pre-flight reject
    /// every refusal case in the fixture.
    #[cfg(code_dweller_internal_flint_oracle)]
    fn present(value: &serde_json::Value, key: &str) -> bool {
        value.get(key).is_some()
    }
    #[cfg(code_dweller_internal_flint_oracle)]
    fn text<'a>(value: &'a serde_json::Value, key: &str) -> &'a str {
        value[key].as_str().unwrap_or_else(|| panic!("fixture_contract: missing {key}: {value}"))
    }
    #[cfg(code_dweller_internal_flint_oracle)]
    fn fixture_bytes(file: &serde_json::Value) -> Vec<u8> {
        if let Some(bytes) = file["contentBytes"].as_array() {
            bytes.iter().map(|byte| u8::try_from(byte.as_u64().unwrap()).unwrap()).collect()
        } else {
            file["contentUtf8"].as_str().unwrap().as_bytes().to_vec()
        }
    }
    #[cfg(code_dweller_internal_flint_oracle)]
    fn tar_octal(field: &[u8]) -> u64 {
        let value = std::str::from_utf8(field).unwrap().trim_matches('\0').trim();
        if value.is_empty() { 0 } else { u64::from_str_radix(value, 8).unwrap() }
    }
    /// Rendered lossily but always with a length, so a divergence caused by
    /// invalid UTF-8 cannot hide behind a replacement character.
    #[cfg(code_dweller_internal_flint_oracle)]
    fn render_bytes(bytes: &[u8]) -> String {
        format!("{} byte(s) {:?}", bytes.len(), String::from_utf8_lossy(bytes))
    }
    /// Grade the deterministic-archive profile. Returns every divergence
    /// rather than asserting on the first, so a re-encoded archive reports
    /// all of its metadata drift in one classified line set.
    #[cfg(code_dweller_internal_flint_oracle)]
    fn grade_archive(workspace: &Path, profile: &serde_json::Value, id: &str, axis: &'static str) -> Vec<Mismatch> {
        let mut out = Vec::new();
        let archive = match std::fs::read(workspace.join(safe_relative(text(profile, "output")))) {
            Ok(archive) => archive,
            Err(error) => {
                out.push(Mismatch::new(id, axis, format!("archive output missing: {error}")));
                return out;
            }
        };
        if format!("{:x}", sha2::Sha256::digest(&archive)) != text(profile, "sha256") {
            out.push(Mismatch::new(id, axis, format!("archive is {} bytes, digest is not the pinned sha256", archive.len())));
        }
        let record_multiple = profile["recordMultiple"].as_u64().unwrap() as usize;
        if archive.len() % record_multiple != 0 {
            out.push(Mismatch::new(id, axis, format!("archive is {} bytes, not a multiple of the tar record size {record_multiple}", archive.len())));
        }

        let mut names = Vec::new();
        for entry in tar::Archive::new(archive.as_slice()).entries().unwrap() {
            let entry = entry.unwrap();
            let header = entry.header();
            let raw = header.as_bytes();
            let name = entry.path().unwrap().to_string_lossy().into_owned();
            for (range, want, label) in [
                (108..116, profile["uid"].as_u64(), "uid"),
                (116..124, profile["gid"].as_u64(), "gid"),
                (136..148, profile["mtime"].as_u64(), "mtime"),
            ] {
                if tar_octal(&raw[range]) != want.unwrap() {
                    out.push(Mismatch::new(id, axis, format!("archive entry {name:?} {label} differs from the pinned profile")));
                }
            }
            let mode_field = if header.entry_type().is_dir() { "directoryMode" } else { "fileMode" };
            let expected_mode = u32::from_str_radix(text(profile, mode_field).trim_start_matches('0'), 8).unwrap();
            if tar_octal(&raw[100..108]) as u32 != expected_mode {
                out.push(Mismatch::new(id, axis, format!("archive entry {name:?} {mode_field} differs from the pinned profile")));
            }
            names.push(name);
        }
        let expected_names = profile["entryNames"].as_array().unwrap().iter()
            .map(|name| name.as_str().unwrap()).collect::<Vec<_>>();
        if names != expected_names {
            out.push(Mismatch::new(id, axis, format!("archive entries {names:?} differ from the pinned profile {expected_names:?}")));
        }
        out
    }

    /// What one adapter observed for a literal invocation, normalized so the
    /// grading rules below read identically on both sides even though the two
    /// runtimes return unrelated result types.
    #[cfg(code_dweller_internal_flint_oracle)]
    struct Observation {
        completed: bool,
        result_class: String,
        steer_kind: Option<String>,
        shell_status: Option<i64>,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    }

    /// Grade one observation against one case's expectations. Every axis that
    /// diverged is returned and classified, instead of panicking on the first
    /// -- so a single run reports the whole divergence under the shared
    /// vocabulary rather than one bespoke assertion message.
    #[cfg(code_dweller_internal_flint_oracle)]
    fn grade(case: &serde_json::Value, observed: &Observation, taxonomy: &Taxonomy) -> Vec<Mismatch> {
        let id = text(case, "id");
        let script = text(&case["invocation"], "script");
        let expected = &case["expected"];
        let mut out = Vec::new();
        let completed = text(expected, "resultClass") == "completed";
        if completed != observed.completed {
            out.push(Mismatch::new(id, taxonomy.axis(AXIS_RESULT_CLASS), format!(
                "script {script:?}: expected resultClass {}, observed {}", text(expected, "resultClass"), observed.result_class)));
        }
        // A refusal has no shell status and no retained streams to compare.
        // Grading them there would compare two different kinds of thing and
        // could pass for the wrong reason, so the outcome axes split on the
        // class, not on presence.
        if completed && observed.completed {
            if observed.shell_status != expected["shellStatus"].as_i64() {
                out.push(Mismatch::new(id, taxonomy.axis(AXIS_SHELL_STATUS), format!(
                    "script {script:?}: expected shellStatus {:?}, observed {:?}", expected["shellStatus"], observed.shell_status)));
            }
            let want_stdout = text(expected, "stdoutUtf8").as_bytes();
            if observed.stdout != want_stdout {
                out.push(Mismatch::new(id, taxonomy.axis(AXIS_STDOUT_BYTES), format!(
                    "script {script:?}: expected {}, observed {}", render_bytes(want_stdout), render_bytes(&observed.stdout))));
            }
            let want_stderr = text(expected, "stderrUtf8").as_bytes();
            if observed.stderr != want_stderr {
                out.push(Mismatch::new(id, taxonomy.axis(AXIS_STDERR_BYTES), format!(
                    "script {script:?}: expected {}, observed {}", render_bytes(want_stderr), render_bytes(&observed.stderr))));
            }
        }
        if !completed && !observed.completed {
            if observed.result_class != text(expected, "resultClass") {
                out.push(Mismatch::new(id, taxonomy.axis(AXIS_RESULT_CLASS), format!(
                    "script {script:?}: expected refusal class {}, observed {}", text(expected, "resultClass"), observed.result_class)));
            }
            if observed.steer_kind.as_deref() != expected["steerKind"].as_str() {
                out.push(Mismatch::new(id, taxonomy.axis(AXIS_RESULT_CLASS), format!(
                    "script {script:?}: expected steerKind {:?}, observed {:?}", expected["steerKind"].as_str(), observed.steer_kind)));
            }
        }
        out
    }

    /// Expected final-file bytes, graded independently of the outcome axes so
    /// a missing or rewritten file is named even when the run also refused.
    #[cfg(code_dweller_internal_flint_oracle)]
    fn grade_files(workspace: &Path, case: &serde_json::Value, taxonomy: &Taxonomy) -> Vec<Mismatch> {
        let id = text(case, "id");
        let script = text(&case["invocation"], "script");
        let mut out = Vec::new();
        for file in case["expected"]["files"].as_array().unwrap() {
            let raw = text(file, "path");
            let want = fixture_bytes(file);
            match std::fs::read(workspace.join(safe_relative(raw))) {
                Err(error) => out.push(Mismatch::new(id, taxonomy.axis(AXIS_FILE_BYTES),
                    format!("script {script:?}: expected file {raw:?} missing after the run: {error}"))),
                Ok(got) if got != want => out.push(Mismatch::new(id, taxonomy.axis(AXIS_FILE_BYTES),
                    format!("script {script:?}: file {raw:?} expected {}, observed {}", render_bytes(&want), render_bytes(&got)))),
                Ok(_) => {}
            }
        }
        out
    }

    #[cfg(code_dweller_internal_flint_oracle)]
    fn preflight_fixture(bank: &serde_json::Value, taxonomy: &Taxonomy) -> (Vec<Mismatch>, BTreeSet<String>, BTreeSet<String>) {
        let contract = taxonomy.axis(AXIS_FIXTURE_CONTRACT);
        let identity = taxonomy.axis(AXIS_INVOCATION_IDENTITY);
        let mut out = Vec::new();
        let mut batches = BTreeSet::new();
        let mut incomplete = BTreeSet::new();

        // schemaVersion is a JSON number; safety and hostEvidence are strings.
        if bank["schemaVersion"] != 1 {
            out.push(Mismatch::new("<bank>", contract, format!("schemaVersion is {}, expected 1", bank["schemaVersion"])));
        }
        for (key, want) in [("safety", "curated-inert"), ("hostEvidence", "none")] {
            if bank[key].as_str() != Some(want) {
                out.push(Mismatch::new("<bank>", contract, format!("{key} is {}, expected {want}", bank[key])));
            }
        }
        let cases = bank["cases"].as_array().map(Vec::as_slice).unwrap_or_else(|| {
            out.push(Mismatch::new("<bank>", contract, "cases is not an array".to_string()));
            &[] as &[serde_json::Value]
        });

        let mut ids = BTreeSet::new();
        let mut scripts = BTreeSet::new();
        for case in cases {
            let id = case["id"].as_str().unwrap_or("<case without an id>").to_string();
            let mut flag = |detail: String, code: &'static str| out.push(Mismatch::new(&id, code, detail));
            for key in ["id", "batch", "platform", "inventoryKey", "invocation", "workspace", "authority", "limits", "expected"] {
                if !present(case, key) { flag(format!("missing {key}"), contract); }
            }
            if !ids.insert(id.clone()) { flag(format!("duplicate case ID {id}"), contract); }
            if let Some(batch) = case["batch"].as_str() { batches.insert(batch.to_string()); }

            // `invocation_identity`: the literal script is the case's
            // identity. A script that had been normalized down to its
            // inventoryKey, or shared with another case, would let two
            // different invocations collapse into one verdict -- exactly the
            // surrogate E-05 forbids.
            match case["invocation"]["script"].as_str() {
                None => flag("missing invocation.script".to_string(), identity),
                Some(script) => {
                    if Some(script) == case["inventoryKey"].as_str() {
                        flag(format!("script {script:?} equals its inventoryKey; the graded invocation must stay literal"), identity);
                    }
                    if !scripts.insert(script.to_string()) {
                        flag(format!("script {script:?} is already the graded invocation of another case"), identity);
                    }
                }
            }

            let platform = case["platform"].as_str().unwrap_or_default();
            if !matches!(platform, "all" | "windows") { flag(format!("platform {platform:?} is neither all nor windows"), contract); }
            if case["workspace"]["cwd"] != "." { flag(format!("workspace.cwd is {}, expected \".\"", case["workspace"]["cwd"]), contract); }
            if !present(&case["invocation"], "stdinBase64") || case["invocation"]["stdinBase64"] != "" {
                flag("top-level stdin is not exposed by this adapter".to_string(), contract);
            }
            if case["authority"]["policy"] != "default" { flag(format!("authority.policy is {}, expected default", case["authority"]["policy"]), contract); }
            if !case["authority"]["grants"].as_array().is_some_and(|grants| grants.is_empty()) {
                flag("authority.grants must be an empty array for this adapter".to_string(), contract);
            }
            if !case["limits"].as_object().is_some_and(|limits| limits.is_empty()) {
                flag("limits must be an empty object for this adapter".to_string(), contract);
            }
            if !case["expected"]["evidenceOrder"].is_array() { flag("expected.evidenceOrder is not an array".to_string(), contract); }
            for key in ["resultClass", "shellStatus", "stdoutUtf8", "stderrUtf8", "steerKind"] {
                if !present(&case["expected"], key) { flag(format!("missing expected.{key}"), contract); }
            }
            if !case["expected"]["files"].is_array() { flag("expected.files is not an array".to_string(), contract); }

            for kind in ["reads", "writes"] {
                match case["expected"]["effects"][kind].as_array() {
                    None => flag(format!("expected.effects.{kind} is not an array"), contract),
                    Some(paths) => for path in paths {
                        let raw = path.as_str().unwrap_or_default();
                        if !is_safe_relative(raw) { flag(format!("unsafe expected.effects.{kind} path {raw:?}"), contract); }
                    },
                }
            }
            for file in case["workspace"]["files"].as_array().into_iter().flatten()
                .chain(case["expected"]["files"].as_array().into_iter().flatten()) {
                let raw = file["path"].as_str().unwrap_or_default();
                if !is_safe_relative(raw) { flag(format!("unsafe fixture file path {raw:?}"), contract); }
                if !present(file, "contentUtf8") && !present(file, "contentBytes") {
                    flag(format!("fixture file {raw:?} declares neither contentUtf8 nor contentBytes"), contract);
                }
            }
            for directory in case["workspace"]["directories"].as_array().into_iter().flatten() {
                let raw = directory.as_str().unwrap_or_default();
                if !is_safe_relative(raw) { flag(format!("unsafe workspace directory {raw:?}"), contract); }
            }
            if let Some(profile) = case["expected"].get("archiveProfile") {
                let raw = profile["output"].as_str().unwrap_or_default();
                if !is_safe_relative(raw) { flag(format!("unsafe archiveProfile.output {raw:?}"), contract); }
                for key in ["sha256", "recordMultiple", "entryNames", "fileMode", "directoryMode", "uid", "gid", "mtime"] {
                    if !present(profile, key) { flag(format!("missing expected.archiveProfile.{key}"), contract); }
                }
            }
            if let Some(state) = case["developmentState"].as_str() {
                if !state.starts_with("expected-incomplete:") {
                    flag(format!("developmentState {state:?} is not an expected-incomplete marker"), contract);
                } else {
                    incomplete.insert(id.clone());
                }
            }
        }
        (out, batches, incomplete)
    }

    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn t01_exact_safe_cases_run_through_embedded_flint() {
        let bank: serde_json::Value = serde_json::from_str(
            include_str!("../../flint-oracle/convergence-cases-v1.json"),
        ).unwrap();
        let taxonomy = Taxonomy::load(&bank);
        let (contract_mismatches, batches, incomplete) = preflight_fixture(&bank, &taxonomy);
        // A fixture that cannot be graded is not worth executing: report it
        // whole, under one code, instead of tripping halfway through a case.
        assert!(contract_mismatches.is_empty(), "{}", report(&contract_mismatches));
        let cases = bank["cases"].as_array().unwrap();
        let mut executed = Vec::new();
        for case in cases {
            let id = case["id"].as_str().unwrap();
            if incomplete.contains(id) { continue; }
            let platform = case["platform"].as_str().unwrap();
            if platform == "windows" && !cfg!(windows) { continue; }
            let workspace = tempfile::tempdir().unwrap();
            let config_home = tempfile::tempdir().unwrap();
            let config = config_home.path().join("config");
            for directory in case["workspace"]["directories"].as_array().unwrap() {
                let relative = safe_relative(directory.as_str().unwrap());
                std::fs::create_dir_all(workspace.path().join(relative)).unwrap();
            }
            for file in case["workspace"]["files"].as_array().unwrap() {
                let relative = safe_relative(file["path"].as_str().unwrap());
                let path = workspace.path().join(relative);
                if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).unwrap(); }
                std::fs::write(path, fixture_bytes(file)).unwrap();
            }
            let environment = case["environment"].as_object().unwrap().iter()
                .map(|(key, value)| (key.clone(), value.as_str().unwrap().to_string()))
                .collect::<Vec<_>>();
            // The literal script, read from the case. Never `inventoryKey`: that
            // is the normalized grouping label, and grading it would make this a
            // surrogate oracle rather than an execution oracle.
            let script = case["invocation"]["script"].as_str().unwrap();
            let host = StandaloneHost::with_effective_path(Vec::<PathBuf>::new());
            let observation = match execute(script, workspace.path(), &config, &environment, &host) {
                Ok(output) => Observation {
                    completed: true,
                    result_class: "completed".to_string(),
                    steer_kind: None,
                    shell_status: Some(i64::from(output.shell_exit_code)),
                    stdout: output.stdout.into_bytes(),
                    stderr: output.stderr.into_bytes(),
                },
                Err(error) => {
                    // An unmapped refusal is a real divergence -- this side
                    // refused in a class the fixture never contemplated. Name it
                    // under the shared vocabulary rather than panicking with the
                    // raw error, which was not classifiable on the other side.
                    let class = match error.code {
                        FlintErrorCode::UnsupportedConstruct => "unsupported_construct".to_string(),
                        FlintErrorCode::CapabilityUnknown => "capability_unknown".to_string(),
                        FlintErrorCode::ExpansionFailed => "invalid_expansion".to_string(),
                        other => format!("unmapped_refusal:{other:?}"),
                    };
                    Observation {
                        completed: false,
                        result_class: class,
                        steer_kind: error.steer.as_ref().map(|steer| steer.kind.clone()),
                        shell_status: None,
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                    }
                }
            };
            let mut mismatches = grade(case, &observation, &taxonomy);
            mismatches.extend(grade_files(workspace.path(), case, &taxonomy));
            if let Some(profile) = case["expected"].get("archiveProfile") {
                mismatches.extend(grade_archive(workspace.path(), profile, id, taxonomy.axis(AXIS_ARCHIVE_BYTES)));
            }
            executed.push(id);
            // Defer the failure: collect every case's classification so one run
            // names the whole divergence set under the shared vocabulary.
            assert!(mismatches.is_empty(), "{}", report(&mismatches));
        }
        // The negative half of grading: rerun the witness with one deliberately
        // wrong expectation and confirm the divergence is named under the
        // shared vocabulary. The wrong expectation is applied after the run,
        // to the recorded `expected` block only -- the executed script stays
        // literal and the observation is the runtimes, not a fabrication.
        {
            let case = cases.iter().find(|case| case["id"] == "t01-c01-comment").unwrap();
            let workspace = tempfile::tempdir().unwrap();
            let config_home = tempfile::tempdir().unwrap();
            let config = config_home.path().join("config");
            let script = case["invocation"]["script"].as_str().unwrap();
            let host = StandaloneHost::with_effective_path(Vec::<PathBuf>::new());
            let output = execute(script, workspace.path(), &config, &[], &host).unwrap();
            let observation = Observation {
                completed: true,
                result_class: "completed".to_string(),
                steer_kind: None,
                shell_status: Some(i64::from(output.shell_exit_code)),
                stdout: output.stdout.into_bytes(),
                stderr: output.stderr.into_bytes(),
            };
            let mut wrong = case.clone();
            wrong["expected"]["stdoutUtf8"] = serde_json::Value::String("deliberately-wrong".to_string());
            let mismatches = grade(&wrong, &observation, &taxonomy);
            assert_eq!(mismatches.len(), 1, "one wrong expectation must yield one named mismatch, got {}", report(&mismatches));
            assert_eq!(mismatches[0].code, taxonomy.axis(AXIS_STDOUT_BYTES));
            assert_eq!(mismatches[0].case_id, "t01-c01-comment");
        }
        assert!(!executed.is_empty(), "no case executed");
        for batch in ["C01","C02","C03","C04","C05","C06","C07","C08","C09","C10","C14","C15","C32"] {
            assert!(batches.contains(batch), "fixture_contract: missing starter batch {batch}");
        }
        // C32 converged: `xargs -r`/`--no-run-if-empty` now suppresses the child
        // on empty input, so `t01-p02-xargs-empty` executes and no case is left
        // expected-incomplete.
        assert!(incomplete.is_empty(), "fixture_contract: still expected-incomplete: {incomplete:?}");
        for (id, script, key) in [
            ("t01-c14-cmdlet-literal", "Get-ChildItem .", "get-childitem"),
            ("t01-c15-unknown-uppercase", "FROBNICATE-3000.EXE --version", "frobnicate-3000"),
            ("t01-c15-powershell-suffix", "powershell.exe -NoProfile -Command Get-ChildItem", "powershell"),
        ] {
            let case = cases.iter().find(|case| case["id"] == id).unwrap();
            assert_eq!(case["invocation"]["script"], script);
            assert_eq!(case["inventoryKey"], key);
        }
    }

    /// E-05's "grade literal invocation outcomes, not normalized-head
    /// surrogates", as a test rather than a claim.
    ///
    /// `inventoryKey` collapses distinct scripts onto one label: the fixture's
    /// eleven `printf` cases and its two `false` cases are exactly that
    /// collapse. A surrogate grader keyed on the label would report those
    /// thirteen cases as thirteen copies of one invocation, so any behavioural
    /// divergence between two same-key scripts would be invisible.
    ///
    /// This test pins the property directly, in two halves:
    ///
    /// 1. Structural -- the fixture still contains same-key/different-script
    ///    pairs, so the surrogate would actually lose information here. If a
    ///    future edit deduplicated the fixture, this half fails and the
    ///    guarantee would otherwise become vacuous.
    /// 2. Behavioural -- grading is keyed on the script. Each witness is graded
    ///    twice: once against its own expectations (clean), then against the
    ///    expectations of a same-key sibling (a classified `result_class`
    ///    mismatch). A key-keyed grader would find the sibling's expectations
    ///    indistinguishable and report no mismatch at all, so the second half
    ///    goes green exactly when grading has collapsed onto the label.
    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn t02_same_inventory_key_never_collapses_two_distinct_scripts() {
        use std::collections::BTreeMap;
        let bank: serde_json::Value = serde_json::from_str(
            include_str!("../../flint-oracle/convergence-cases-v1.json"),
        ).unwrap();
        let taxonomy = Taxonomy::load(&bank);
        let cases = bank["cases"].as_array().unwrap();

        // Half 1: the fixture must retain same-key/different-script pairs. The
        // powershell witness is the sharp one -- the same `Get-ChildItem`
        // cmdlet word is reachable both as a bare script
        // (unsupported_construct) and as an argument to another program
        // (capability_unknown). Only the literal script distinguishes them.
        let witness = |id: &str| cases.iter().find(|case| case["id"] == id).unwrap();
        let cmdlet = witness("t01-c14-cmdlet-literal");
        let powershell = witness("t01-c15-powershell-suffix");
        assert_eq!(cmdlet["inventoryKey"], "get-childitem");
        assert_eq!(powershell["inventoryKey"], "powershell");
        assert_ne!(cmdlet["invocation"]["script"], powershell["invocation"]["script"]);
        assert_eq!(cmdlet["expected"]["resultClass"], "unsupported_construct");
        assert_eq!(powershell["expected"]["resultClass"], "capability_unknown");

        let mut keys = BTreeMap::<&str, BTreeSet<&str>>::new();
        for case in cases {
            keys.entry(case["inventoryKey"].as_str().unwrap())
                .or_default()
                .insert(case["invocation"]["script"].as_str().unwrap());
        }
        let collapsed = keys.values().filter(|scripts| scripts.len() > 1).count();
        assert!(collapsed >= 2,
            "invocation_identity: the fixture no longer contains same-key/different-script pairs ({collapsed} group(s)); this test's guarantee is now vacuous");

        // Half 2: grading derives from the script. Build observations that
        // satisfy each case's own expectations, then cross-grade each against a
        // same-key sibling. A key-keyed grader would report the cross-grade as
        // clean.
        let observation_for = |case: &serde_json::Value| {
            let expected = &case["expected"];
            let completed = expected["resultClass"].as_str().unwrap() == "completed";
            Observation {
                completed,
                result_class: expected["resultClass"].as_str().unwrap().to_string(),
                steer_kind: expected["steerKind"].as_str().map(str::to_string),
                shell_status: expected["shellStatus"].as_i64(),
                stdout: expected["stdoutUtf8"].as_str().unwrap().as_bytes().to_vec(),
                stderr: expected["stderrUtf8"].as_str().unwrap().as_bytes().to_vec(),
            }
        };
        for (id, sibling) in [("t01-c01-comment", "t01-c03-escaped-space"), ("t01-c02-negation", "t01-c09-previous-status")] {
            let case = witness(id);
            let other = witness(sibling);
            assert_eq!(case["inventoryKey"], other["inventoryKey"],
                "invocation_identity: {id} and {sibling} must share an inventoryKey for this cross-grade to mean anything");
            assert_ne!(case["invocation"]["script"], other["invocation"]["script"]);

            let own = grade(case, &observation_for(case), &taxonomy);
            assert!(own.is_empty(), "{id} must grade clean against its own expectations: {}", report(&own));

            let crossed = grade(other, &observation_for(case), &taxonomy);
            assert!(!crossed.is_empty(),
                "invocation_identity: {id}'s outcome graded clean against same-key sibling {sibling}; grading is keyed on inventoryKey, not the literal script");
            assert!(crossed.iter().any(|mismatch| mismatch.code == taxonomy.axis(AXIS_RESULT_CLASS)
                    || mismatch.code == taxonomy.axis(AXIS_STDOUT_BYTES)),
                "{id} vs {sibling}: cross-grade must be classified, got {}", report(&crossed));
        }

        // The powershell witness, same property on the refusal path: one script
        // is an unsupported construct, the other an unknown capability. Grading
        // the powershell outcome against the bare cmdlet's expectations must be
        // named, not silently accepted.
        let crossed = grade(cmdlet, &observation_for(powershell), &taxonomy);
        assert!(crossed.iter().any(|mismatch| mismatch.code == taxonomy.axis(AXIS_RESULT_CLASS)),
            "invocation_identity: the powershell outcome must not satisfy the bare Get-ChildItem expectations: {}", report(&crossed));
    }

    /// The taxonomy is a cross-side contract, so pin its shape here rather than
    /// letting it drift silently. `Taxonomy::load` already refuses to grade if
    /// the fixture and this adapter disagree; this test states the vocabulary in
    /// full so a rename shows up as a named diff rather than a version bump.
    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn t02_mismatch_taxonomy_is_the_shared_vocabulary() {
        let bank: serde_json::Value = serde_json::from_str(
            include_str!("../../flint-oracle/convergence-cases-v1.json"),
        ).unwrap();
        let taxonomy = Taxonomy::load(&bank);
        assert_eq!(bank["mismatchTaxonomy"]["version"], 1);
        assert_eq!(taxonomy.codes.iter().cloned().collect::<Vec<_>>(), vec![
            "archive_bytes", "file_bytes", "fixture_contract", "invocation_identity",
            "result_class", "shell_status", "stderr_bytes", "stdout_bytes",
        ]);
        // Every axis must document what it grades; an undocumented code cannot
        // be applied consistently by a second implementation.
        for axis in bank["mismatchTaxonomy"]["axes"].as_array().unwrap() {
            assert!(axis["stage"].is_string(), "taxonomy axis {} has no stage", axis["code"]);
            assert!(axis["asserts"].as_str().is_some_and(|text| !text.is_empty()),
                "taxonomy axis {} does not say what it grades", axis["code"]);
        }
        // The claims this batch deliberately does not make stay declared as
        // ungraded, so T03 inherits them explicitly instead of assuming coverage.
        assert_eq!(bank["mismatchTaxonomy"]["notYetGraded"].as_object().map(|map| map.len()), Some(2));
    }

    #[test]
    fn fatal_execution_preserves_prior_semantic_output_and_mutation_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let command = "echo prior; printf changed > marker.txt; echo $((1 / 0))";

        let error = run_standalone(command, temp.path(), temp.path(), &[]).unwrap_err();
        assert_eq!(std::fs::read(temp.path().join("marker.txt")).unwrap(), b"changed");

        let result = serde_json::to_value(error).unwrap();
        let execution = &result["executionResult"];
        assert_eq!(execution["outcome"], "failed");
        assert_eq!(execution["cleanupComplete"], true);
        assert_eq!(execution["stdout"]["observedBytes"], 6);
        assert_eq!(
            execution["stdout"]["sha256"],
            format!("{:x}", sha2::Sha256::digest(b"prior\n"))
        );
        assert!(execution["evidence"].as_array().unwrap().iter().any(|event| {
            event["kind"] == "operation_finished" && event["command"] == "printf"
        }));
    }

    #[test]
    fn c18_fatal_nested_substitution_preserves_prior_semantic_output() {
        let temp = tempfile::tempdir().unwrap();
        let command =
            r#"echo before && echo "$(printf ok)" && echo "$(printf '%s' $((1 / 0)))""#;
        let error = run_standalone(command, temp.path(), temp.path(), &[]).unwrap_err();
        let result = error.execution_result.expect("nested fatal envelope");
        let expected = b"before\nok\n";
        assert_eq!(result.outcome, FlintExecutionOutcome::Failed);
        assert!(result.cleanup_complete);
        assert_eq!(result.stdout.retained, String::from_utf8_lossy(expected));
        assert_eq!(result.stdout.observed_bytes, expected.len() as u64);
        assert_eq!(result.stdout.sha256, format!("{:x}", sha2::Sha256::digest(expected)));
        assert!(result.evidence.iter().any(|event| {
            event.kind == FlintEvidenceEventKind::OperationFinished
                && event.command.as_deref() == Some("printf")
        }));
        assert_eq!(
            result.evidence.last().unwrap().kind,
            FlintEvidenceEventKind::ExecutionTerminated
        );
    }

    #[test]
    fn c18_captured_nested_stdout_is_owned_by_the_substitution_after_fatal_expansion() {
        let temp = tempfile::tempdir().unwrap();
        let command = "echo before && echo \"$(printf child; printf boom >&2; echo $((1 / 0)))\"";
        let error = run_standalone(command, temp.path(), temp.path(), &[]).unwrap_err();
        let result = error.execution_result.expect("nested fatal envelope");
        assert_eq!(result.stdout.retained, "before\n");
        assert_eq!(result.stdout.observed_bytes, 7);
        assert_eq!(result.stderr.retained, "boom");
        assert_eq!(result.stderr.observed_bytes, 4);
        let captured = result
            .evidence
            .iter()
            .find(|event| {
                event.kind == FlintEvidenceEventKind::OperationFailed
                    && event.command.is_none()
                    && event.operation_id.ends_with("/substitution:1")
            })
            .expect("the failed substitution owns the captured child output");
        assert_eq!(
            captured.stdout.as_ref().unwrap().sha256,
            format!("{:x}", sha2::Sha256::digest(b"child"))
        );
        assert_eq!(
            captured.stderr.as_ref().unwrap().sha256,
            format!("{:x}", sha2::Sha256::digest(b"boom"))
        );
    }

    #[test]
    fn c18_nested_stderr_survives_a_dynamic_command_refusal() {
        let temp = tempfile::tempdir().unwrap();
        let command = "$(printf boom >&2; printf c18-missing-tool)";
        let error = run_standalone(command, temp.path(), temp.path(), &[]).unwrap_err();
        let result = error.execution_result.expect("dynamic refusal envelope");
        assert_eq!(result.outcome, FlintExecutionOutcome::Denied);
        assert_eq!(result.stdout.observed_bytes, 0);
        assert_eq!(result.stderr.retained, "boom");
        assert_eq!(result.stderr.sha256, format!("{:x}", sha2::Sha256::digest(b"boom")));
        assert!(result.evidence.iter().any(|event| {
            event.kind == FlintEvidenceEventKind::CapabilityResolution
                && event.resolution.as_deref() == Some("unknown")
        }));
        assert!(result.evidence.iter().any(|event| {
            event.kind == FlintEvidenceEventKind::OperationFinished
                && event.command.is_none()
                && event.stdout.as_ref().is_some_and(|output| {
                    output.sha256 == format!("{:x}", sha2::Sha256::digest(b"c18-missing-tool"))
                })
        }));
    }

    #[test]
    fn c18_nested_stderr_survives_a_later_redirection_refusal() {
        let temp = tempfile::tempdir().unwrap();
        let command = r#"echo "$(printf boom >&2; printf value)" > "$(printf target)""#;
        let error = run_standalone(command, temp.path(), temp.path(), &[]).unwrap_err();
        let result = error.execution_result.expect("redirection refusal envelope");
        assert_eq!(result.outcome, FlintExecutionOutcome::Failed);
        assert_eq!(result.stdout.observed_bytes, 0);
        assert_eq!(result.stderr.retained, "boom");
        assert_eq!(result.stderr.sha256, format!("{:x}", sha2::Sha256::digest(b"boom")));
        assert!(!temp.path().join("target").exists());
    }

    #[test]
    fn c18_pre_dispatch_refusal_has_request_identity_and_terminal_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let error = run_standalone(
            "for item in one; do echo no; done",
            temp.path(),
            temp.path(),
            &[],
        )
        .unwrap_err();
        let result = error.execution_result.expect("fatal envelope on refusal");
        assert_eq!(result.outcome, FlintExecutionOutcome::Failed);
        assert!(result.cleanup_complete);
        assert!(!result.request_id.is_empty());
        assert!(!result.execution_id.is_empty());
        assert_eq!(result.evidence.len(), 3);
        assert_eq!(
            result.evidence[0].kind,
            FlintEvidenceEventKind::OperationStarted
        );
        assert_eq!(result.evidence[1].kind, FlintEvidenceEventKind::OperationFailed);
        assert_eq!(result.evidence[2].kind, FlintEvidenceEventKind::ExecutionTerminated);
        assert!(!temp.path().join("no").exists());
    }

    #[test]
    fn c18_nested_pipeline_order_and_display_caps_preserve_semantic_output() {
        let temp = tempfile::tempdir().unwrap();
        let large = "L".repeat(PRESENTATION_LIMIT + 17);
        std::fs::write(temp.path().join("large.txt"), large.as_bytes()).unwrap();
        let command = r#"cat large.txt | cat && echo "$(printf nested)""#;
        let output = run_standalone(command, temp.path(), temp.path(), &[]).unwrap();
        let result = &output.execution_result;
        let expected = format!("{large}nested\n");
        assert_eq!(result.outcome, FlintExecutionOutcome::Completed);
        assert!(result.cleanup_complete);
        assert_eq!(result.stdout.observed_bytes, expected.len() as u64);
        assert_eq!(
            result.stdout.sha256,
            format!("{:x}", sha2::Sha256::digest(expected.as_bytes()))
        );
        assert!(!result.stdout.retention_truncated);
        assert!(result.stdout.display_truncated);
        assert_eq!(result.stdout.retained, expected);

        let finished: Vec<_> = result
            .evidence
            .iter()
            .filter(|event| event.kind == FlintEvidenceEventKind::OperationFinished)
            .collect();
        let commands: Vec<_> = finished
            .iter()
            .filter_map(|event| event.command.as_deref())
            .collect();
        assert_eq!(commands, ["cat", "cat", "printf", "echo"]);
        let cat_evidence: Vec<_> = output
            .evidence
            .iter()
            .filter(|item| item.command == "cat")
            .collect();
        let first_cat_operation = cat_evidence[0].operation_id.as_ref().unwrap();
        assert_eq!(
            cat_evidence[1].owned_stdout.as_ref().unwrap().forwarded_from,
            [first_cat_operation.clone()]
        );
        let echo_evidence = output
            .evidence
            .iter()
            .find(|item| item.command == "echo")
            .unwrap();
        let substitution_owner = &echo_evidence.owned_stdout.as_ref().unwrap().forwarded_from[0];
        assert!(result.evidence.iter().any(|event| {
            event.operation_id == *substitution_owner
                && event.command.is_none()
                && event.stdout.as_ref().is_some_and(|owned| {
                    owned.sha256 == format!("{:x}", sha2::Sha256::digest(b"nested"))
                })
        }));
        assert!(result.evidence.iter().all(|event| {
            event.request_id == result.request_id
                && event.execution_id == result.execution_id
                && !event.operation_id.is_empty()
        }));
        assert_eq!(
            result
                .evidence
                .iter()
                .map(|event| event.sequence)
                .collect::<Vec<_>>(),
            (1..=result.evidence.len() as u64).collect::<Vec<_>>()
        );
        assert!(result.stdout.owner_operation_id.is_some());
        assert_eq!(
            output
                .evidence
                .iter()
                .map(|item| item.operation_id.as_deref().unwrap_or_default())
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            4
        );
    }

    #[test]
    fn c18_fatal_pipeline_keeps_source_order_for_completed_and_failed_stages() {
        let temp = tempfile::tempdir().unwrap();
        let command = "echo prior && printf pipe | c18-missing-tool | printf concurrent && echo unreachable";
        let error = run_standalone(command, temp.path(), temp.path(), &[]).unwrap_err();
        let result = error.execution_result.expect("fatal envelope");
        assert_eq!(result.outcome, FlintExecutionOutcome::Denied);
        assert!(result.cleanup_complete);
        assert_eq!(result.stdout.retained, "prior\nconcurrent");
        assert_eq!(result.stdout.observed_bytes, 16);
        let stages: Vec<_> = result
            .evidence
            .iter()
            .filter(|event| {
                matches!(
                    event.kind,
                    FlintEvidenceEventKind::OperationFinished
                        | FlintEvidenceEventKind::OperationFailed
                )
            })
            .filter_map(|event| event.command.as_deref())
            .collect();
        assert_eq!(stages, ["echo", "printf", "c18-missing-tool", "printf"]);
        assert!(!stages.contains(&"unreachable"));
    }

    #[test]
    fn c18_sink_failure_is_a_failed_envelope_with_semantic_output() {
        struct FailedSink;
        impl FlintOutputSink for FailedSink {
            fn stdout(&self, _bytes: &[u8]) {}
            fn stderr(&self, _bytes: &[u8]) {}
            fn failure(&self) -> Option<String> {
                Some("evidence storage unavailable".to_string())
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let error = execute_with_output_sink(
            "printf visible",
            temp.path(),
            temp.path(),
            &[],
            &StandaloneHost::default(),
            Some(Arc::new(FailedSink)),
        )
        .unwrap_err();
        let result = error.execution_result.expect("sink failure envelope");
        assert_eq!(result.outcome, FlintExecutionOutcome::SinkFailed);
        assert_eq!(result.sink_status, FlintSinkStatus::Failed);
        assert!(result.cleanup_complete);
        assert_eq!(result.stdout.retained, "visible");
        assert_eq!(
            result.stdout.sha256,
            format!("{:x}", sha2::Sha256::digest(b"visible"))
        );
    }

    /// Tests that exercise a real external executable must approve it
    /// explicitly. Product execution no longer bootstraps trust from PATH, so
    /// the test harness must not quietly recreate that removed behavior.
    fn test_program_on_path(name: &str) -> PathBuf {
        let path = std::env::var_os("PATH").expect("test process must have PATH");
        let extensions: Vec<String> = if cfg!(windows) {
            std::env::var("PATHEXT")
                .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
                .split(';')
                .filter(|extension| !extension.is_empty())
                .map(|extension| extension.to_string())
                .collect()
        } else {
            vec![String::new()]
        };
        for directory in std::env::split_paths(&path) {
            for extension in &extensions {
                let candidate = directory.join(format!("{name}{extension}"));
                if candidate.is_file() {
                    return std::fs::canonicalize(&candidate).unwrap_or(candidate);
                }
            }
        }
        panic!("required test program is not on PATH: {name}");
    }

    fn grant_test_programs(config: &Path, names: &[&str]) {
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut manifest = CapabilityManifest::load(config, &io).unwrap();
        for name in names {
            manifest
                .grant(name, test_program_on_path(name), "test-explicit-grant", &io)
                .unwrap();
        }
    }

    #[test]
    fn legacy_rg_digest_fails_closed_then_reapproval_persists_and_runs() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let executable = test_program_on_path("rg");
        std::fs::write(
            config.join("flint-capabilities.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "version": 1,
                "commands": {
                    "rg": {
                        "executable": executable,
                        "argumentEncoding": "windows-native"
                    }
                },
                "denied": {}
            }))
            .unwrap(),
        )
        .unwrap();

        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let legacy = CapabilityManifest::load(&config, &io).unwrap();
        assert_eq!(
            legacy.health("rg", &host).unwrap().health,
            crate::flint::manifest::CapabilityHealth::Invalid
        );
        assert!(preflight("rg --version", &config, &host).is_err());
        let requests = host.drain_capability_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].kind,
            crate::flint::host::CapabilityRequestKind::Invalid
        );
        assert_eq!(
            requests[0].approved_path.as_deref(),
            Some(executable.to_string_lossy().as_ref())
        );

        let mut repaired = CapabilityManifest::load(&config, &io).unwrap();
        repaired
            .grant("rg", executable.clone(), "test-reapproval", &io)
            .unwrap();
        let persisted: serde_json::Value = serde_json::from_slice(
            &std::fs::read(config.join("flint-capabilities.json")).unwrap(),
        )
        .unwrap();
        let digest = persisted["commands"]["rg"]["sha256"]
            .as_str()
            .expect("re-approval persists a digest");
        assert_eq!(digest.len(), 64);
        assert!(digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));

        let reloaded = CapabilityManifest::load(&config, &io).unwrap();
        assert_eq!(
            reloaded.health("rg", &host).unwrap().health,
            crate::flint::manifest::CapabilityHealth::Ready
        );
        assert_eq!(reloaded.resolve("rg", &host).unwrap().executable, executable);
        let output = run_standalone("rg --version", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert!(output.stdout.to_ascii_lowercase().contains("ripgrep"));
    }

    #[cfg(code_dweller_internal_flint_oracle)]
    #[derive(Clone, Copy)]
    enum OracleJsonFormat {
        Compact,
        Pretty,
        PrettyNewline,
    }

    #[cfg(code_dweller_internal_flint_oracle)]
    static REGENERATE_ORACLE_ARTIFACTS: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    #[cfg(code_dweller_internal_flint_oracle)]
    fn oracle_artifact_path(file_name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("flint-oracle")
            .join(file_name)
    }

    #[cfg(code_dweller_internal_flint_oracle)]
    fn serialize_oracle_json(value: &serde_json::Value, format: OracleJsonFormat) -> Vec<u8> {
        match format {
            OracleJsonFormat::Compact => serde_json::to_vec(value).unwrap(),
            OracleJsonFormat::Pretty => serde_json::to_vec_pretty(value).unwrap(),
            OracleJsonFormat::PrettyNewline => {
                let mut bytes = serde_json::to_vec_pretty(value).unwrap();
                bytes.push(b'\n');
                bytes
            }
        }
    }

    fn short_json(value: &serde_json::Value) -> String {
        let rendered = serde_json::to_string(value).unwrap_or_else(|_| "<unserializable>".to_string());
        let mut chars = rendered.chars();
        let short: String = chars.by_ref().take(160).collect();
        if chars.next().is_some() {
            format!("{short}...")
        } else {
            short
        }
    }

    fn first_json_mismatch(
        expected: &serde_json::Value,
        generated: &serde_json::Value,
        path: &str,
    ) -> String {
        match (expected, generated) {
            (serde_json::Value::Object(expected), serde_json::Value::Object(generated)) => {
                for (key, expected_value) in expected {
                    let child = format!("{path}.{key}");
                    let Some(generated_value) = generated.get(key) else {
                        return format!("{child}: expected field is missing from generated state");
                    };
                    if expected_value != generated_value {
                        return first_json_mismatch(expected_value, generated_value, &child);
                    }
                }
                for key in generated.keys() {
                    if !expected.contains_key(key) {
                        return format!("{path}.{key}: generated state contains an unexpected field");
                    }
                }
                format!("{path}: values differ")
            }
            (serde_json::Value::Array(expected), serde_json::Value::Array(generated)) => {
                if expected.len() != generated.len() {
                    return format!(
                        "{path}: array length differs (expected {}, generated {})",
                        expected.len(),
                        generated.len()
                    );
                }
                for (index, (expected_value, generated_value)) in
                    expected.iter().zip(generated).enumerate()
                {
                    if expected_value != generated_value {
                        return first_json_mismatch(
                            expected_value,
                            generated_value,
                            &format!("{path}[{index}]"),
                        );
                    }
                }
                format!("{path}: values differ")
            }
            _ => format!(
                "{path}: expected {}, generated {}",
                short_json(expected),
                short_json(generated)
            ),
        }
    }

    fn compare_oracle_json(
        expected_bytes: &[u8],
        generated: &serde_json::Value,
    ) -> Result<(), String> {
        let expected: serde_json::Value = serde_json::from_slice(expected_bytes)
            .map_err(|error| format!("committed oracle artifact is invalid JSON: {error}"))?;
        if expected == *generated {
            return Ok(());
        }
        Err(format!(
            "oracle artifact drift; regeneration required. First mismatch: {}",
            first_json_mismatch(&expected, generated, "$")
        ))
    }

    fn verify_oracle_json_path(path: &Path, generated: &serde_json::Value) -> Result<(), String> {
        let before = std::fs::read(path)
            .map_err(|error| format!("read committed oracle artifact {}: {error}", path.display()))?;
        let comparison = compare_oracle_json(&before, generated);
        let after = std::fs::read(path)
            .map_err(|error| format!("re-read committed oracle artifact {}: {error}", path.display()))?;
        if before != after {
            return Err(format!(
                "oracle verification modified committed artifact {}; verification must be read-only",
                path.display()
            ));
        }
        comparison
    }

    #[cfg(code_dweller_internal_flint_oracle)]
    fn verify_or_regenerate_oracle_json(
        file_name: &str,
        generated: &serde_json::Value,
        format: OracleJsonFormat,
    ) {
        let path = oracle_artifact_path(file_name);
        if REGENERATE_ORACLE_ARTIFACTS.load(std::sync::atomic::Ordering::SeqCst) {
            std::fs::write(&path, serialize_oracle_json(generated, format))
                .unwrap_or_else(|error| panic!("regenerate {}: {error}", path.display()));
            return;
        }
        verify_oracle_json_path(&path, generated).unwrap_or_else(|error| {
            panic!(
                "{}: {error}. To update it deliberately, run: cargo test --lib --features flint-heavy flint::executor::tests::regenerate_flint_oracle_artifacts_explicitly -- --ignored --exact --nocapture",
                path.display()
            )
        });
    }

    #[test]
    fn oracle_verification_reports_drift_without_rewriting_expected_data() {
        let temp = tempfile::tempdir().unwrap();
        let expected_path = temp.path().join("expected.json");
        let expected = br#"{"certificates":[{"id":"shell-home-expansion","granted":false}]}"#;
        std::fs::write(&expected_path, expected).unwrap();
        let generated = serde_json::json!({
            "certificates": [{"id": "shell-home-expansion", "granted": true}],
        });

        let error = verify_oracle_json_path(&expected_path, &generated).unwrap_err();

        assert!(error.contains("regeneration required"), "{error}");
        assert!(error.contains("$.certificates[0].granted"), "{error}");
        assert_eq!(std::fs::read(&expected_path).unwrap(), expected);
    }

    #[test]
    #[cfg(all(
        feature = "flint-heavy",
        code_dweller_internal_flint_oracle
    ))]
    #[ignore = "explicit oracle regeneration; ordinary Flint verification is read-only"]
    fn regenerate_flint_oracle_artifacts_explicitly() {
        struct ResetRegenerationMode;
        impl Drop for ResetRegenerationMode {
            fn drop(&mut self) {
                REGENERATE_ORACLE_ARTIFACTS.store(false, std::sync::atomic::Ordering::SeqCst);
            }
        }

        REGENERATE_ORACLE_ARTIFACTS
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .expect("oracle regeneration mode is already active");
        let _reset = ResetRegenerationMode;

        if std::env::var("CODE_DWELLER_REGENERATE_FLINT_CENSUS_ONLY").as_deref() == Ok("1") {
            roadmap_census_of_what_flint_refuses();
            a_defect_cannot_coexist_with_a_certificate_that_awards_its_static_form();
            demonstrated_false_native_classes_still_diverge();
            every_observed_argv_shape_is_classified_by_flints_own_interpretation();
            return;
        }

        roadmap_census_of_what_flint_refuses();
        g_context_capability_boundary();
        g_filter_capability_boundary();
        shell_transformation_certificates_are_earned_by_differential();
        a_defect_cannot_coexist_with_a_certificate_that_awards_its_static_form();
        demonstrated_false_native_classes_still_diverge();
        generalization_certificates_are_earned_by_differential();
        fixtures_promote_only_the_semantic_classes_they_exercise();
        every_observed_argv_shape_is_classified_by_flints_own_interpretation();
    }

    /// Test host for C13's resolution-to-spawn boundary. It deliberately
    /// replaces the granted source after the caller's final verification, at
    /// the point where a platform spawn would have created a suspended child.
    /// The verified-spawn hook must reject the resulting image before resume.
    struct CapabilitySwapTestHost {
        inner: StandaloneHost,
        source: PathBuf,
        spawned_program: std::sync::Mutex<Option<PathBuf>>,
    }

    impl CapabilitySwapTestHost {
        fn new(source: PathBuf) -> Self {
            Self {
                inner: StandaloneHost::new(),
                source,
                spawned_program: std::sync::Mutex::new(None),
            }
        }
    }

    impl crate::flint::host::FlintHost for CapabilitySwapTestHost {
        fn path_identity(&self, path: &Path) -> String {
            self.inner.path_identity(path)
        }

        fn normalize_path(&self, raw: &str) -> String {
            self.inner.normalize_path(raw)
        }

        fn identity_within(&self, target: &str, root: &str) -> bool {
            self.inner.identity_within(target, root)
        }

        fn spawn_program_streaming_verified(
            &self,
            program: PathBuf,
            expected_sha256: &str,
            _args: Vec<String>,
            _cwd: PathBuf,
            _envs: Vec<(String, String)>,
            _stdin: Box<dyn std::io::Read + Send>,
            _timeout: Option<Duration>,
            _sink: Option<std::sync::Arc<dyn crate::flint::host::FlintOutputSink>>,
            _native: &mut crate::flint::io::NativeLaunchPreparation<'_, '_>,
        ) -> Result<crate::flint::host::HostSpawnOutput, String> {
            std::fs::write(&self.source, b"replacement-bytes")
                .map_err(|error| error.to_string())?;
            let observed_bytes = std::fs::read(&program).map_err(|error| error.to_string())?;
            let observed = sha2::Sha256::digest(&observed_bytes);
            let observed = format!("{observed:x}");
            if observed != expected_sha256 {
                return Err("capability identity drifted before process resume".to_string());
            }
            *self.spawned_program.lock().unwrap() = Some(program.clone());
            Ok(crate::flint::host::HostSpawnOutput {
                execution_security: None,
                exit_code: Some(0),
                native_exit_code: Some(0),
                stdout: String::from_utf8_lossy(&observed_bytes).to_string(),
                stderr: String::new(),
            })
        }

        fn authorize_egress(&self, url: &str, url_host: &str) -> Result<(), String> {
            self.inner.authorize_egress(url, url_host)
        }

        fn capability_request(&self, request: &crate::flint::host::CapabilityRequest) {
            self.inner.capability_request(request)
        }

        fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> {
            self.inner.disk_space(path)
        }

    }

    #[test]
    fn c13_spawn_rejects_image_swap_after_final_verification() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let executable = temp.path().join("fixture.bin");
        std::fs::write(&executable, b"authorized-bytes").unwrap();
        let manifest = serde_json::json!({
            "version": 1,
            "commands": {
                "fixture": {
                    "executable": executable,
                    "argumentEncoding": "windows-native",
                    "sha256": format!("{:x}", sha2::Sha256::digest(b"authorized-bytes"))
                }
            },
            "denied": {}
        });
        std::fs::write(
            config.join("flint-capabilities.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let host = CapabilitySwapTestHost::new(executable.clone());
        let prepared = preflight("fixture", &config, &host)
            .expect("the original capability must resolve during preflight");

        let error = execute_prepared(
            prepared,
            temp.path(),
            &[],
            &host,
            None,
            None,
        )
        .expect_err("a swapped image must not resume under the old grant");
        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(error.message.contains("identity drift"), "{error:?}");
        assert_eq!(std::fs::read(&executable).unwrap(), b"replacement-bytes");
        assert_eq!(
            host.spawned_program.lock().unwrap().as_ref(),
            None,
            "the replacement must be rejected before the child starts"
        );
    }

    #[test]
    fn comments_and_empty_scripts_preserve_execution_contract() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        for command in ["", "   ", "# comment", "  # comment\n"] {
            let output = run_standalone(command, temp.path(), &config, &[]).unwrap();
            assert_eq!(output.shell_exit_code, 0, "command={command:?}");
            assert!(output.stdout.is_empty(), "command={command:?}");
            assert!(output.stderr.is_empty(), "command={command:?}");
            assert!(output.evidence.is_empty(), "command={command:?}");
        }

        let output = run_standalone("echo foo#bar # trailing", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert_eq!(output.stdout, "foo#bar\n");
        assert!(output.stderr.is_empty());

        let output = run_standalone("false # trailing", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 1);
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());

        run_standalone("printf ok > marker.txt # trailing", temp.path(), &config, &[]).unwrap();
        assert_eq!(std::fs::read(temp.path().join("marker.txt")).unwrap(), b"ok");

        assert!(run_standalone("true &&# adjacent\n", temp.path(), &config, &[]).is_err());
    }

    #[test]
    fn c02_redirect_and_negation_contract() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        let output = run_standalone("! true", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 1);
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());

        let output = run_standalone("! false", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert_eq!(output.evidence[0].shell_exit_code, 1);

        let output = run_standalone("! sort missing.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert_eq!(
            output.stderr,
            "sort: cannot read: missing.txt: No such file or directory\n"
        );

        let output = run_standalone(
            "! printf 'x\n' | grep y",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert!(output.stdout.is_empty());

        let output = run_standalone(
            "! printf 'x\n' | grep x",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.shell_exit_code, 1);
        assert_eq!(output.stdout, "x\n");

        let output = run_standalone(
            "! false; echo $?; ! false && echo yes; ! true || echo fallback",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert_eq!(output.stdout, "0\nyes\nfallback\n");

        let output = run_standalone(
            "cat missing.txt 2>err.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.shell_exit_code, 1);
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        assert_eq!(
            std::fs::read(temp.path().join("err.txt")).unwrap(),
            b"cat: missing.txt: No such file or directory\n"
        );

        let output = run_standalone(
            "cat missing.txt 2>>err.txt; cat missing.txt 2>>err.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.shell_exit_code, 1);
        assert!(output.stderr.is_empty());
        assert_eq!(
            std::fs::read(temp.path().join("err.txt")).unwrap(),
            b"cat: missing.txt: No such file or directory\ncat: missing.txt: No such file or directory\ncat: missing.txt: No such file or directory\n"
        );

        let output = run_standalone(
            "cat missing.txt &>both.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.shell_exit_code, 1);
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        assert_eq!(
            std::fs::read(temp.path().join("both.txt")).unwrap(),
            b"cat: missing.txt: No such file or directory\n"
        );

        let output = run_standalone(
            "cat missing.txt >merged.txt 2>&1",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.shell_exit_code, 1);
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        assert_eq!(
            std::fs::read(temp.path().join("merged.txt")).unwrap(),
            b"cat: missing.txt: No such file or directory\n"
        );

        let output = run_standalone(
            "cat missing.txt 2>&1 >split.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.shell_exit_code, 1);
        assert_eq!(
            output.stdout,
            "cat: missing.txt: No such file or directory\n"
        );
        assert!(output.stderr.is_empty());
        assert!(std::fs::read(temp.path().join("split.txt")).unwrap().is_empty());

        let output = run_standalone("printf x 1>&2", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert!(output.stdout.is_empty());
        assert_eq!(output.stderr, "x");

        let output = run_standalone("cat 0<&-", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());

        let error = run_standalone(
            "echo x 2> 'AppData/Microsoft/Windows/Start Menu/Programs/Startup/denied.txt'",
            temp.path(),
            &config,
            &[],
        )
            .unwrap_err();
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        assert!(!temp
            .path()
            .join("AppData/Microsoft/Windows/Start Menu/Programs/Startup/denied.txt")
            .exists());
    }

    /// The declaration half of the four effect families the native ownership
    /// audit found missing. `flint::io` proves the broker refuses what was not
    /// declared; this proves `authorize_builtin_effects` declares what these
    /// builtins actually do, so they still work end to end.
    ///
    /// Written together deliberately: a broker with nothing declaring into it
    /// fails closed on every command, which is safe and useless.
    /// FLINT-SED-001. `sed -i` used to write the substitution to stdout and
    /// leave the file untouched at exit 0 — the edit silently did not happen.
    /// POSIX: a single-quoted word expands nothing. Guarded because the
    /// standalone Flint repo has a proven `quote-dollar-in-single` false success
    /// (1,838 observed invocations, all five providers) where `$` inside single
    /// quotes *is* expanded — corrupting every `awk '{print $N}'`, every
    /// single-quoted grep anchor, every literal `$` an agent writes.
    ///
    /// Code Dweller's expander does not have that bug: the single-quote branch
    /// in `expand.rs` pushes each character literally and continues before the
    /// `$` branch is reached. The first native audit cited the standalone
    /// finding against this codebase anyway — see audit erratum E4. This test
    /// exists so the claim is checkable rather than argued.
    /// The `wc` count selection dispatch executes is the one validation reports.
    ///
    /// FLINT-WC-002 was a drift defect before it was an output defect. `wc` sat
    /// in `ValidatedInvocation::FlagGuarded`, whose contract is that acceptance
    /// IS the whole interpretation — false for `wc`, which carries a selected
    /// count set. So the census, needing that set, grew a parser of its own,
    /// and the two disagreed in both directions: the census charged `wc -l -c`
    /// (which Flint got right) and missed `wc -lw` (which it got wrong).
    ///
    /// This asserts the interpretation and the execution against each other, not
    /// the parser against itself: the number of fields `validate_wc_argv` says
    /// were selected must equal the number of count columns Flint actually
    /// prints. A second parser reappearing anywhere would have to reproduce
    /// cluster resolution exactly to keep this passing.
    #[test]
    fn wc_selection_is_validated_once_and_dispatch_agrees() {
        use crate::flint::validate::{validate_builtin_argv, ValidatedInvocation};

        let temp = tempfile::tempdir().unwrap();
        let cfgroot = tempfile::tempdir().unwrap();
        let config = cfgroot.path().join("config");
        run_standalone("printf 'one two\\nthree\\n' > w.txt", temp.path(), &config, &[]).unwrap();

        // Every accepted spelling of the selector surface: alone, clustered,
        // separated, long, mixed, repeated, and the unselected default.
        for spelling in [
            vec!["-l"], vec!["-w"], vec!["-c"],
            vec!["--lines"], vec!["--words"], vec!["--bytes"],
            vec!["-lw"], vec!["-wl"], vec!["-lc"], vec!["-cl"], vec!["-wc"], vec!["-cw"],
            vec!["-lwc"], vec!["-cwl"],
            vec!["-l", "-w"], vec!["-c", "-l"], vec!["-l", "-w", "-c"],
            vec!["--lines", "--words"], vec!["-l", "--bytes"], vec!["-ll"],
            vec![],
        ] {
            let argv: Vec<String> = spelling
                .iter()
                .map(|s| s.to_string())
                .chain(std::iter::once("w.txt".to_string()))
                .collect();

            let plan = match validate_builtin_argv("wc", &argv) {
                Ok(ValidatedInvocation::Wc(plan)) => plan,
                other => panic!(
                    "wc {spelling:?} must validate to a Wc interpretation, got {:?}",
                    other.map(|_| "a different variant").map_err(|e| e.message)
                ),
            };
            let selected =
                usize::from(plan.lines) + usize::from(plan.words) + usize::from(plan.bytes);

            let out = run_standalone(
                &format!("wc {}", argv.join(" ")),
                temp.path(),
                &config,
                &[],
            )
            .unwrap_or_else(|e| panic!("wc {spelling:?} was refused: {}", e.message));

            // Columns Flint actually printed, minus the filename.
            let printed = out.stdout.split_whitespace().count() - 1;
            assert_eq!(
                printed, selected,
                "wc {spelling:?}: validation selected {selected} counts, dispatch printed \
                 {printed} — the two are reading different interpretations. stdout={:?}",
                out.stdout
            );
            // An unselected form is the only one allowed to print all three.
            assert_eq!(
                plan.defaulted,
                spelling.is_empty(),
                "wc {spelling:?}: `defaulted` must mean no selector was written, not that \
                 all three fields happen to be on"
            );
        }

        // The cluster must not weaken the FLAG guard: one unknown letter
        // refuses the whole cluster.
        //
        // `-lw w.txt other.txt` was here until M-MULTIOPERAND implemented
        // multiple operands. It is now ACCEPTED, and the case below asserts
        // exactly that -- validation and dispatch agreeing on the NEW answer is
        // the same property this test always checked, read the other way round.
        for refused in [vec!["-lx", "w.txt"], vec!["-lm", "w.txt"]] {
            let argv: Vec<String> = refused.iter().map(|s| s.to_string()).collect();
            assert!(
                validate_builtin_argv("wc", &argv).is_err(),
                "wc {refused:?} must be refused by validation"
            );
            assert!(
                run_standalone(&format!("wc {}", argv.join(" ")), temp.path(), &config, &[])
                    .is_err(),
                "wc {refused:?} is refused by validation, so dispatch must refuse it too"
            );
        }

        // M-MULTIOPERAND, both directions. The census believing one thing while
        // dispatch does another is the drift this whole test exists to catch,
        // and a newly SERVED form needs the check as much as a refused one.
        run_standalone("printf 'x' > other.txt", temp.path(), &config, &[]).unwrap();
        for accepted in [
            vec!["-l", "w.txt", "other.txt"],
            vec!["-lw", "w.txt", "other.txt"],
            vec!["w.txt", "other.txt"],
        ] {
            let argv: Vec<String> = accepted.iter().map(|s| s.to_string()).collect();
            let plan = match validate_builtin_argv("wc", &argv) {
                Ok(crate::flint::validate::ValidatedInvocation::Wc(plan)) => plan,
                Ok(_) => panic!("wc {accepted:?} must validate as a Wc interpretation"),
                Err(error) => panic!("wc {accepted:?} was refused: {}", error.message),
            };
            assert_eq!(
                plan.files.len(),
                2,
                "wc {accepted:?}: validation must carry BOTH operands"
            );
            let out = run_standalone(
                &format!("wc {}", argv.join(" ")),
                temp.path(),
                &config,
                &[],
            )
            .unwrap_or_else(|e| panic!("wc {accepted:?} was refused by dispatch: {}", e.message));
            // Two operands means two per-file lines plus the total, which is
            // the observable that proves dispatch read the same operand list.
            assert_eq!(
                out.stdout.lines().count(),
                3,
                "wc {accepted:?}: expected two file lines and a total, got {:?}",
                out.stdout
            );
            assert!(
                out.stdout.trim_end().ends_with("total"),
                "wc {accepted:?}: the last line must be the total, got {:?}",
                out.stdout
            );
        }
    }

    #[test]
    fn single_quoted_dollar_is_literal_here() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        let config = cfg.path().join("config");
        run_standalone("printf 'a b
c d
' > f.txt", temp.path(), &config, &[]).unwrap();
        for (cmd, want) in [
            ("awk '{print $2}' f.txt", "b
d
"),
            ("echo '$HOME'", "$HOME
"),
            ("grep -c '.$' f.txt", "2
"),
        ] {
            let out = run_standalone(cmd, temp.path(), &config, &[]).unwrap();
            assert_eq!(out.stdout, want, "`{cmd}`");
        }
    }

    /// FLINT-GREP-001: one dialect per flag, chosen from observed demand.
    ///
    /// The pattern used to be handed to the Rust engine untranslated whatever
    /// the caller asked for, which is not GNU BRE. Corpus census over the
    /// five-provider set: 5,904 plain-`grep` segments, of which 443 use `( ) { }
    /// + ?` bare — literal in BRE, metacharacters in Rust — and 26 use the
    /// escaped forms, which are the reverse. 1,726 `-E` segments. 1 `-F`.
    /// Backreferences: zero, in either dialect.
    #[test]
    fn grep_honours_one_regex_dialect_per_flag() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        let config = cfg.path().join("config");
        run_standalone(
            "printf 'saveBoard(\\nsaveBoard\\naab\\na+b\\nxy\\n' > f.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();

        for (command, expected, why) in [
            // BRE: a bare paren is an ordinary character. This was an unclosed
            // group before, and it is the single largest divergence in the
            // census at 323 segments.
            ("grep 'saveBoard(' f.txt", "saveBoard(\n", "bare ( is literal in BRE"),
            // BRE: a bare + is ordinary too.
            ("grep 'a+b' f.txt", "a+b\n", "bare + is literal in BRE"),
            // BRE: the escaped forms are the operators.
            ("grep 'a\\+b' f.txt", "aab\n", "escaped + is the quantifier in BRE"),
            // ERE: the bare forms are the operators.
            ("grep -E 'a+b' f.txt", "aab\n", "bare + quantifies in ERE"),
            ("grep -cE '^(save|xy)' f.txt", "3\n", "bare group and alternation in ERE"),
            // Fixed strings: no interpretation at all.
            ("grep -F 'saveBoard(' f.txt", "saveBoard(\n", "-F is literal"),
            ("grep -cF 'a+b' f.txt", "1\n", "-F does not quantify"),
            // -G is BRE, said explicitly.
            ("grep -G 'a+b' f.txt", "a+b\n", "-G is BRE"),
        ] {
            let outcome = run_standalone(command, temp.path(), &config, &[])
                .unwrap_or_else(|error| panic!("`{command}` ({why}): {error:?}"));
            assert_eq!(outcome.stdout, expected, "`{command}` — {why}");
        }

        // Backreferences are refused in every dialect rather than reinterpreted
        // or left to the engine's own error wording.
        for command in [
            "grep '\\(a\\)\\1' f.txt",
            "grep -E '(a)\\1' f.txt",
        ] {
            let outcome = run_standalone(command, temp.path(), &config, &[]);
            let refused = match &outcome {
                Err(error) => error.message.contains("backreference"),
                Ok(output) => output.shell_exit_code != 0,
            };
            assert!(refused, "backreference must be refused: {command} -> {outcome:?}");
        }
    }

    /// FLINT-LS-001 / FLINT-WC-001: the class B output contracts.
    ///
    /// Both builtins performed the right operation and emitted the wrong bytes,
    /// at exit 0. The oracle's existing cases did not catch either, because
    /// `touch b.txt a.txt; ls` uses same-case names and `printf … | wc -l`
    /// reads stdin — the two forms where the old and new behaviour agree.
    #[test]
    fn ls_and_wc_emit_their_declared_output_contracts() {
        let temp = tempfile::tempdir().unwrap();
        // The config directory lives outside the listed tree, or `ls` reports it.
        let config_home = tempfile::tempdir().unwrap();
        let config = config_home.path().join("config");

        // ls: GNU C-locale collation is byte order, so every uppercase name
        // sorts before every lowercase one. The old case-insensitive order
        // interleaved them.
        //
        // Names differ by more than case deliberately — Windows filesystems are
        // case-insensitive, so `B.txt` and `b.txt` would be one file and the
        // test would prove nothing.
        run_standalone(
            "touch delta.txt Alpha.txt gamma.txt Beta.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        let listed = run_standalone("ls", temp.path(), &config, &[]).unwrap();
        assert_eq!(
            listed.stdout, "Alpha.txt\nBeta.txt\ndelta.txt\ngamma.txt\n",
            "ls sorts by byte order (uppercase first), not case-insensitively"
        );

        // wc: counts in GNU's fixed order regardless of flag order, and the
        // filename when an operand was given.
        run_standalone("printf 'one two\\nthree\\n' > w.txt", temp.path(), &config, &[]).unwrap();
        // Field widths below are the reference's, not a guess. This test first
        // asserted unpadded output; the differential fixtures (`wc-*` in
        // cases-v1.json) disproved that against real GNU wc, and these
        // expectations were corrected to follow. A unit assertion encodes what
        // we believe; the differential decides what is true.
        for (command, expected) in [
            // One count field is never padded.
            ("wc -l w.txt", "2 w.txt\n"),
            ("wc -w w.txt", "3 w.txt\n"),
            ("wc -c w.txt", "14 w.txt\n"),
            // More than one field, with a file: width is the digit count of the
            // largest value (14 -> two).
            ("wc -l -c w.txt", " 2 14 w.txt\n"),
            // Flag order does not change field order.
            ("wc -c -l w.txt", " 2 14 w.txt\n"),
            // No count flag prints all three.
            ("wc w.txt", " 2  3 14 w.txt\n"),
            // From stdin there is no filename, and no maximum to size the
            // fields from, so GNU falls back to width 7.
            ("printf 'a\\nb\\n' | wc -l", "2\n"),
            ("printf 'a\\nb\\n' | wc", "      2       2       4\n"),
        ] {
            let outcome = run_standalone(command, temp.path(), &config, &[]).unwrap();
            assert_eq!(outcome.stdout, expected, "`{command}`");
        }
    }

    /// FLINT-TIMEOUT-001. The duration reached only the external spawn path, so
    /// a builtin child ran unbounded and 124 could never be produced for it.
    /// The foreground execution budget had the same hole.
    /// Class 2 of the four timeout child kinds: a builtin bounded by the broker
    /// checkpoint rather than by its own slice loop.
    ///
    /// This is **mechanism evidence, not semantic proof**. It sets an already-
    /// expired deadline and asserts the checkpoint fires — it does not compare
    /// against a reference, because there is no deterministic fixture for it:
    /// driving a builtin past a real deadline through filesystem work alone
    /// needs a sandbox large enough that the timing stops being reliable, and a
    /// flaky differential is worse than an honest gap.
    ///
    /// Per the asymmetry rule, a non-differential test cannot promote a form to
    /// PROVEN. Class 2 stays semantically UNPROVEN; what is established here is
    /// that the deadline is consulted at all.
    #[test]
    fn broker_checkpoint_fires_for_a_builtin_past_its_deadline() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let path = temp.path().join("x.txt");
        std::fs::write(&path, b"x").unwrap();
        io.authorize_path(EffectKind::Read, &path);

        // Inside the deadline: the read succeeds.
        let live = io.enter_command_deadline(Duration::from_secs(30));
        assert!(io.read(&path).is_ok());

        // Past it: the same authorized read is refused with TimedOut, which is
        // what `run_timeout` renders as 124. A zero-length scope is already
        // expired.
        let expired = io.enter_command_deadline(Duration::ZERO);
        let error = io.read(&path).expect_err("an expired deadline must stop the read");
        assert_eq!(error.code, FlintErrorCode::TimedOut);
        assert!(error.message.contains("requested limit"));
        drop(expired);

        // The nested scope popped back to the live one, which is still in
        // force — a scope exit restores, it does not clear.
        assert!(io.read(&path).is_ok());

        // Dropping the last scope restores normal operation — the deadline is
        // per-scope, not a latch.
        drop(live);
        assert!(io.read(&path).is_ok());
        assert_eq!(io.command_deadline(), None);
    }

    #[test]
    fn timeout_bounds_a_builtin_child_and_reports_124() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        // A builtin under a live timeout still completes normally when it
        // finishes in time — the guard must bound, not break.
        run_standalone("printf 'one\ntwo\n' > a.txt", temp.path(), &config, &[]).unwrap();
        let quick = run_standalone("timeout 5 cat a.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(quick.stdout, "one\ntwo\n");
        assert_eq!(quick.shell_exit_code, 0);

        // A builtin that outruns its limit reports 124 from the builtin path,
        // not a generic failure. `sleep` is the deterministic case: it is the
        // one builtin that runs long without touching the broker, so it asks
        // between slices.
        let expired = run_standalone("timeout 0.2 sleep 30", temp.path(), &config, &[]).unwrap();
        assert_eq!(
            expired.shell_exit_code, 124,
            "a builtin that outruns its timeout must report 124, got {:?}",
            expired
        );
        // Silent, as GNU timeout is. The differential caught Flint adding a
        // stderr line the reference never writes; 124 is the whole answer for
        // an explicit `timeout N`. The foreground-budget case still explains
        // itself, because there the caller never asked for a limit at all.
        assert!(
            expired.stderr.is_empty(),
            "an explicit timeout expiry is silent, got {:?}",
            expired.stderr
        );

        // Nesting narrows and never widens.
        let nested =
            run_standalone("timeout 0.2 timeout 600 sleep 30", temp.path(), &config, &[]).unwrap();
        assert_eq!(nested.shell_exit_code, 124, "inner timeout must not widen the outer one");
    }

    #[test]
    fn sed_in_place_rewrites_the_file_rather_than_printing_to_stdout() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let fixture = "printf 'one\\ntwo\\n' > a.txt";

        run_standalone(fixture, temp.path(), &config, &[]).unwrap();
        let edited = run_standalone("sed -i 's/one/ONE/' a.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(edited.stdout, "", "-i writes the file, not stdout");
        assert_eq!(edited.shell_exit_code, 0);
        let after = run_standalone("cat a.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(after.stdout, "ONE\ntwo\n", "the file must actually change");

        // Without -i the file is untouched and the result goes to stdout.
        run_standalone(fixture, temp.path(), &config, &[]).unwrap();
        let printed = run_standalone("sed 's/one/ONE/' a.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(printed.stdout, "ONE\ntwo\n");
        let unchanged = run_standalone("cat a.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(unchanged.stdout, "one\ntwo\n");

        // -i.bak keeps the original beside the edited file.
        run_standalone(fixture, temp.path(), &config, &[]).unwrap();
        run_standalone("sed -i.bak 's/two/TWO/' a.txt", temp.path(), &config, &[]).unwrap();
        let edited = run_standalone("cat a.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(edited.stdout, "one\nTWO\n");
        let backup = run_standalone("cat a.txt.bak", temp.path(), &config, &[]).unwrap();
        assert_eq!(backup.stdout, "one\ntwo\n");

        // The delete expression honours -i too. One funnel, so a supported
        // expression cannot quietly opt out of in-place editing.
        run_standalone(fixture, temp.path(), &config, &[]).unwrap();
        run_standalone("sed -i '1d' a.txt", temp.path(), &config, &[]).unwrap();
        let deleted = run_standalone("cat a.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(deleted.stdout, "two\n");

        // -i with no file operand is an error, not a silent stdin read.
        let no_file = run_standalone("printf 'x\\n' | sed -i 's/x/y/'", temp.path(), &config, &[])
            .unwrap();
        assert_ne!(no_file.shell_exit_code, 0);
    }

    #[test]
    fn touch_timestamp_value_is_not_declared_as_a_write_target() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let args = ["-t", "202608040000", "file"].map(str::to_string);

        authorize_builtin_effects("touch", &args, temp.path(), None, &io);

        let writes: Vec<_> = io
            .declared_path_effects()
            .into_iter()
            .filter(|effect| effect.kind == EffectKind::Write)
            .map(|effect| effect.path)
            .collect();
        assert_eq!(writes, vec![temp.path().join("file")]);
    }

    #[test]
    fn c29_unknown_mutation_flags_are_refused_without_mutation() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        std::fs::write(temp.path().join("rm-target"), b"keep").unwrap();

        for (command, target) in [
            ("mkdir --c29-unknown mkdir-target", "mkdir-target"),
            ("rm --c29-unknown rm-target", "rm-target"),
            ("touch --c29-unknown touch-target", "touch-target"),
        ] {
            let error = run_standalone(command, temp.path(), &config, &[])
                .expect_err("unsupported mutation flag must be refused");
            assert_eq!(error.code, FlintErrorCode::UnsupportedConstruct, "{command}: {error:?}");
            assert!(error.message.contains("flag"), "{command}: {error:?}");
            if target == "rm-target" {
                assert!(temp.path().join(target).is_file());
            } else {
                assert!(!temp.path().join(target).exists());
            }
        }

        for name in ["mkdir", "rm", "touch"] {
            let args = ["--c29-unknown", "target"].map(str::to_string);
            assert!(
                crate::flint::validate::validate_builtin_argv(name, &args).is_err(),
                "validator accepted an unknown {name} flag"
            );
            let host = StandaloneHost::new();
            let io = FlintIo::new(&host);
            authorize_builtin_effects(name, &args, temp.path(), None, &io);
            assert!(
                io.declared_path_effects().is_empty(),
                "unknown {name} flags must not declare mutation targets"
            );
        }
    }

    #[test]
    fn c29_double_dash_keeps_dash_prefixed_names_as_operands() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        run_standalone("mkdir -- -c29-dir", temp.path(), &config, &[]).unwrap();
        run_standalone("touch -- -c29-file", temp.path(), &config, &[]).unwrap();
        assert!(temp.path().join("-c29-dir").is_dir());
        assert!(temp.path().join("-c29-file").is_file());

        run_standalone("rm -- -c29-file", temp.path(), &config, &[]).unwrap();
        assert!(!temp.path().join("-c29-file").exists());
    }

    #[test]
    fn c29_recursive_rm_declares_a_delete_tree() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let args = ["-rf", "tree"].map(str::to_string);

        authorize_builtin_effects("rm", &args, temp.path(), None, &io);

        let effects = io.declared_path_effects();
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].kind, EffectKind::Delete);
        assert!(effects[0].recursive);
        assert_eq!(effects[0].path, temp.path().join("tree"));
    }

    #[test]
    fn c29_rm_continues_after_an_operationally_failed_operand() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let later = temp.path().join("later.txt");
        std::fs::write(&later, b"remove me").unwrap();

        let result=run_standalone("rm missing.txt later.txt",temp.path(),&config,&[]).unwrap();
        assert_eq!(result.shell_exit_code,1);
        assert_eq!(result.stderr,"rm: cannot remove 'missing.txt': No such file or directory\n");
        assert!(!later.exists(), "later operands should still be attempted");
    }

    #[test]
    fn c29_touch_timestamp_stamps_only_the_file_operand() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        run_standalone("touch -t 202608040000 stamped.txt", temp.path(), &config, &[]).unwrap();

        assert!(temp.path().join("stamped.txt").is_file());
        assert!(!temp.path().join("202608040000").exists());
        assert!(
            std::fs::metadata(temp.path().join("stamped.txt"))
                .unwrap()
                .modified()
                .unwrap()
                < std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 24 * 60 * 60)
        );
    }

    #[test]
    fn c29_touch_timestamp_and_missing_parent_fail_as_runtime_errors() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        for (command, diagnostic) in [
            ("touch -t invalid bad-stamp.txt", "touch: invalid date format 'invalid'\n"),
            ("touch missing-parent/file.txt", "touch: cannot touch 'missing-parent/file.txt': No such file or directory\n"),
        ] {
            let output = run_standalone(command, temp.path(), &config, &[]).unwrap();
            assert_eq!(output.shell_exit_code, 1);
            assert_eq!(output.stderr, diagnostic);
        }
        assert!(!temp.path().join("bad-stamp.txt").exists());
        assert!(!temp.path().join("missing-parent/file.txt").exists());
    }

    #[test]
    fn c29_mutation_matrix_preserves_owned_flag_spellings_and_multiple_operands() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        run_standalone("mkdir one two", temp.path(), &config, &[]).unwrap();
        run_standalone("mkdir --parents long/path", temp.path(), &config, &[]).unwrap();
        run_standalone("mkdir -p long/path", temp.path(), &config, &[]).unwrap();
        assert_eq!(run_standalone("mkdir one", temp.path(), &config, &[]).unwrap().shell_exit_code,1);
        assert_eq!(run_standalone("mkdir missing-parent/child", temp.path(), &config, &[]).unwrap().shell_exit_code,1);
        assert!(temp.path().join("one").is_dir());
        assert!(temp.path().join("two").is_dir());
        assert!(temp.path().join("long/path").is_dir());

        run_standalone("mkdir directory; touch directory/child", temp.path(), &config, &[]).unwrap();
        assert_eq!(run_standalone("rm directory", temp.path(), &config, &[]).unwrap().shell_exit_code,1);
        assert!(temp.path().join("directory/child").is_file());
        run_standalone("rm -r directory", temp.path(), &config, &[]).unwrap();
        assert!(!temp.path().join("directory").exists());
        assert_eq!(run_standalone("rm missing", temp.path(), &config, &[]).unwrap().shell_exit_code,1);
        run_standalone("rm -f missing", temp.path(), &config, &[]).unwrap();

        run_standalone("touch first second", temp.path(), &config, &[]).unwrap();
        std::fs::write(temp.path().join("existing"), b"preserve").unwrap();
        run_standalone("touch existing", temp.path(), &config, &[]).unwrap();
        assert_eq!(std::fs::read(temp.path().join("existing")).unwrap(), b"preserve");
        run_standalone("rm first second", temp.path(), &config, &[]).unwrap();
        assert!(!temp.path().join("first").exists());
        assert!(!temp.path().join("second").exists());
        run_standalone("rm -f missing --force-missing", temp.path(), &config, &[]).unwrap_err();

        for (index, flags) in [
            "-r",
            "-R",
            "--recursive",
            "-rf",
            "-fr",
            "-Rf",
            "-fR",
            "--force --recursive",
        ]
        .into_iter()
        .enumerate()
        {
            let tree = format!("tree-{index}");
            std::fs::create_dir_all(temp.path().join(&tree)).unwrap();
            std::fs::write(temp.path().join(&tree).join("child"), b"remove").unwrap();
            run_standalone(&format!("rm {flags} {tree}"), temp.path(), &config, &[]).unwrap();
            assert!(!temp.path().join(tree).exists(), "rm {flags}");
        }

        for flag in ["-f", "--force"] {
            run_standalone(&format!("rm {flag} absent-{flag}"), temp.path(), &config, &[]).unwrap();
        }
    }

    #[test]
    fn cwd_env_and_process_effects_are_declared_end_to_end() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        // Cwd: `cd` now brokers the directory change, and relative paths after
        // it still resolve against the new cwd.
        let entered = run_standalone(
            "mkdir -p a/b; cd a/b; printf 'x\\n' > f.txt; cat f.txt; basename \"$(pwd)\"",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(entered.stdout, "x\nb\n");
        assert_eq!(entered.shell_exit_code, 0);

        // Env: export/unset and an assignment prefix all declare per name.
        //
        // `Y=2 printf '%s\n' "$Y"` prints an empty line, not `2` — the argument
        // is expanded before the prefix takes effect, exactly as bash does. The
        // assertion is that the prefix is *declared and allowed*, not that it
        // leaks into its own argument list.
        let env = run_standalone(
            "export X=1; echo \"$X\"; unset X; echo \"[${X:-gone}]\"; Y=2 printf 'prefix-ok\\n'",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(env.stdout, "1\n[gone]\nprefix-ok\n");
        assert_eq!(env.shell_exit_code, 0);

        // ProcessInspect: `ps` declares before reading the process table.
        let ps = run_standalone("ps", temp.path(), &config, &[]).unwrap();
        assert!(ps.stdout.starts_with("  PID ELAPSED CMD"), "{:?}", ps.stdout);

        // ProcessSignal: `kill` declares per pid. Flint only sees its own
        // children, so an unknown pid fails at the host rather than the broker —
        // what matters here is that it reached the host at all, i.e. the
        // declaration fired.
        let kill = run_standalone("kill 999999", temp.path(), &config, &[]).unwrap();
        assert_ne!(kill.shell_exit_code, 0);
        assert!(
            !kill.stderr.contains("undeclared"),
            "kill must declare its ProcessSignal effect, not be refused by the broker: {:?}",
            kill.stderr
        );
    }

    #[test]
    fn preflight_rejects_unknown_without_bootstrapping() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let host = StandaloneHost::new();

        let error = preflight("newtool --version", &config, &host).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::CapabilityUnknown);
        assert_eq!(error.steer.as_ref().unwrap().kind, "unknown_command");
        assert!(!config.exists(), "preflight must not create a manifest");
        assert!(
            host.drain_capability_requests().is_empty(),
            "an unresolvable unknown command must not create a grant card"
        );
    }

    #[cfg(windows)]
    #[test]
    fn approved_windows_batch_shim_is_rejected_before_a_child_or_tool_approval() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let marker = temp.path().join("script-executed.txt");
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        for (alias, extension) in [("shim", "cmd"), ("batch", "BAT")] {
            let program = temp.path().join(format!("{alias}.{extension}"));
            std::fs::write(&program, format!(
                "@echo off\r\necho executed > \"{}\"\r\n",
                marker.display(),
            )).unwrap();
            let mut manifest = CapabilityManifest::load(&config, &io).unwrap();
            manifest.grant(alias, program, "explicit-user-approval", &io).unwrap();
            let error = preflight(&format!("{alias} --version"), &config, &host)
                .expect_err("a batch script is not a native Windows process image");
            assert_eq!(error.code, FlintErrorCode::UnsupportedConstruct);
            assert!(error.message.contains("cmd.exe"), "{error:?}");
            assert!(error.message.contains("No process was started"));
        }
        assert!(!marker.exists(), "preflight must not run the approved script");
    }

    #[test]
    fn builtin_and_unsupported_shell_forms_never_request_capabilities() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let host = StandaloneHost::new();

        assert!(preflight("exit 7", &config, &host).is_ok());
        assert!(host.drain_capability_requests().is_empty());

        for command in [
            "if true; then echo ok; fi",
            "for x in a; do echo $x; done",
            "while true; do echo ok; done",
            "function f() { echo ok; }",
            "cat <<EOF\nbody\nEOF",
            "echo ok && read value",
            "echo ok | read value",
            "echo ok && if true; then echo ok; fi",
        ] {
            let error = preflight(command, &config, &host).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::UnsupportedConstruct, "{command}");
            assert_eq!(
                error.steer.as_ref().map(|steer| steer.kind.as_str()),
                Some("unsupported_construct"),
                "{command}: {error:?}"
            );
            assert!(error.message.contains("does not support"), "{command}: {error:?}");
            assert!(
                host.drain_capability_requests().is_empty(),
                "{command} must not create a grant card"
            );
        }
    }

    #[test]
    fn c15_public_preflight_matrix_keeps_unknown_and_frozen_powershell_heads_out_of_acquisition() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let host = StandaloneHost::with_effective_path(Vec::<PathBuf>::new());

        for command in [
            "frobnicate-3000 --version",
            "Frobnicate-3000 --version",
            "FROBNICATE-3000.EXE --version",
            "NewTool --version",
            "nEwToOl.ExE --version",
            "powershell.exe -NoProfile -Command Get-ChildItem",
            "POWERSHELL -NoProfile -Command Get-ChildItem",
            "pwsh -NoProfile -Command Get-ChildItem",
        ] {
            let error = preflight(command, &config, &host).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::CapabilityUnknown, "{command}: {error:?}");
            assert_eq!(
                error.steer.as_ref().map(|steer| steer.kind.as_str()),
                Some("unknown_command"),
                "{command}: {error:?}"
            );
            assert!(
                host.drain_capability_requests().is_empty(),
                "{command} must not create a grant card"
            );
        }

        for (command, use_instead) in [
            ("Get-ChildItem .", "ls"),
            ("Get-Content file.txt", "cat"),
            ("Get-Location", "pwd"),
            ("Select-String needle .", "grep"),
        ] {
            let error = preflight(command, &config, &host).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::UnsupportedConstruct, "{command}: {error:?}");
            let steer = error.steer.as_ref().expect("compatibility form must teach");
            assert_eq!(steer.kind, "unsupported_construct", "{command}: {error:?}");
            assert_eq!(steer.use_instead.as_deref(), Some(use_instead), "{command}");
            assert!(host.drain_capability_requests().is_empty(), "{command}");
        }

        for command in [
            "ForEach-Object { $_.Name }",
            "Get-Date",
            "Out-String",
            "Select-Object Name",
            "Start-Process notepad",
        ] {
            let error = preflight(command, &config, &host).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::UnsupportedConstruct, "{command}: {error:?}");
            assert_eq!(error.steer.as_ref().unwrap().kind, "unsupported_construct", "{command}");
            assert!(host.drain_capability_requests().is_empty(), "{command}");
        }

    }

    #[test]
    fn c15_public_preflight_matrix_refuses_unsupported_forms_across_wrappers_and_composition() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let host = StandaloneHost::with_effective_path(Vec::<PathBuf>::new());

        for command in [
            "read value",
            "eval echo ok",
            "set -e",
            "source script.sh",
            "[[ -f file.txt ]]",
            "echo ok && read value",
            "echo ok | read value",
            "echo ok; eval echo still-no",
            "xargs read",
            "xargs -n 1 read",
            "timeout 1 read",
            "env read",
        ] {
            let error = preflight(command, &config, &host).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::UnsupportedConstruct, "{command}: {error:?}");
            let steer = error.steer.as_ref().expect("unsupported form must teach");
            assert_eq!(steer.kind, "unsupported_construct", "{command}");
            assert!(steer.use_instead.as_deref().unwrap_or_default().contains("Flint"));
            assert!(steer.example.is_some(), "{command} must include a rewrite example");
            assert!(
                host.drain_capability_requests().is_empty(),
                "{command} must not create a grant card"
            );
        }

        for command in [
            "echo $(read value)",
            "X=read; $X value",
            "X=eval; $X echo ok",
        ] {
            let error = execute(command, temp.path(), &config, &[], &host).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::UnsupportedConstruct, "{command}");
            assert_eq!(error.steer.as_ref().unwrap().kind, "unsupported_construct", "{command}");
            assert!(host.drain_capability_requests().is_empty(), "{command}");
        }
    }

    /// C15 alias/redirect matrix, driven through real `preflight` — the
    /// production dispatch path — rather than through the steer-table helper.
    ///
    /// The contract this pins, for every reconciled family:
    ///
    /// - result class is `UnsupportedConstruct` (a refusal, not a denial);
    /// - steer kind is `builtin_alias`, the same public name Standalone uses;
    /// - the advertised destination is a path Flint can actually take;
    /// - ZERO capability requests, so a compatibility form never fabricates a
    ///   grant;
    /// - ZERO execution.
    ///
    /// The families deliberately absent are the package-manager and pip rows.
    /// They used to steer toward `bun` and `python -m pip`, but neither `bun`
    /// nor `python` is a builtin or a registry entry, so the advertised
    /// destination resolved to `CapabilityUnknown`. Those commands are now
    /// classified as ordinary external-capability candidates, asserted below.
    #[test]
    fn c15_flint_owned_aliases_and_redirects_reach_real_supported_paths() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let host = StandaloneHost::with_effective_path(Vec::<PathBuf>::new());

        // The HTTP destination must be a real builtin here, not just a string.
        assert!(
            super::builtins::is_builtin("fetch"),
            "the curl/wget alias destination must be a real builtin"
        );

        // C15 — `curl` and `wget` are BUILTINS in this runtime, so
        // `preflight_command` returns before `manifest.resolve` and their
        // alias rows are never consulted: they execute against the same
        // first-party HTTP surface the row teaches. That is a strictly
        // stronger outcome than a redirect, and it is the reason their steer
        // rows exist for semantics/completeness marking rather than dispatch.
        // The commands that genuinely reach the alias table are the ones with
        // no builtin of their own.
        for command in [
            "curl http://127.0.0.1:1/page.html",
            "wget http://127.0.0.1:1/page.html",
        ] {
            let prepared = preflight(command, &config, &host)
                .unwrap_or_else(|error| panic!("{command} must execute as a builtin: {error:?}"));
            assert_eq!(prepared.command, command, "{command}");
            assert!(
                super::builtins::is_builtin("curl") && super::builtins::is_builtin("wget"),
                "{command} must stay a builtin"
            );
            assert!(
                host.drain_capability_requests().is_empty(),
                "{command} must not fabricate a capability request"
            );
        }

        for (command, use_instead) in [
            ("http GET http://127.0.0.1:1/", "fetch"),
            ("httpie GET http://127.0.0.1:1/", "fetch"),
            ("bash -lc 'echo ok'", "the command directly"),
            ("sh -c 'echo ok'", "the command directly"),
            ("zsh -lc 'echo ok'", "the command directly"),
            ("dash -c 'echo ok'", "the command directly"),
            ("cmd /c dir", "POSIX syntax in run_command"),
            ("cmd.exe /c dir", "POSIX syntax in run_command"),
        ] {
            let error = preflight(command, &config, &host).unwrap_err();
            let steer = error.steer.as_ref().expect("alias must teach");
            assert_eq!(error.code, FlintErrorCode::UnsupportedConstruct, "{command}");
            assert_eq!(steer.kind, "builtin_alias", "{command}: {error:?}");
            assert_eq!(steer.use_instead.as_deref(), Some(use_instead), "{command}");
            assert!(steer.example.is_some(), "{command} must include a runnable example");
            assert!(
                host.drain_capability_requests().is_empty(),
                "{command} must not fabricate a capability request"
            );
            assert!(
                !config.join("flint-capabilities.json").exists(),
                "{command} must not create an Approved Program List"
            );
        }
    }

    /// Install a controlled executable into `dir` and return the DIRECTORY, so a
    /// caller can use it as the effective PATH. Destination-actionability is then
    /// decided by a fixture rather than by whatever this machine has installed.
    fn install_tool(dir: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = if cfg!(windows) {
            dir.join(format!("{name}.exe"))
        } else {
            dir.join(name)
        };
        std::fs::write(&path, b"controlled tool fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&path).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions).unwrap();
        }
        dir.to_path_buf()
    }

    /// C15: the package-manager family is a PREFERENCE steer, emitted whenever
    /// the preferred destination is genuinely actionable.
    ///
    /// A prior C15 revision deleted these rows claiming `bun`/`python` were
    /// unreachable. That was false: `manifest::INITIAL_CAPABILITIES` seeds
    /// `bun`/`node`/`python`/`python3`, and the production host resolves real
    /// executables from `mcp::effective_path()`.
    ///
    /// Here Bun is a CONTROLLED executable on the effective PATH — actionable but
    /// not granted — which is precisely the case where the steer must fire and
    /// must not fabricate a grant.
    #[test]
    fn c15_package_manager_preference_fires_only_when_the_destination_is_actionable() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let bin = install_tool(&temp.path().join("bin"), "bun");
        let host = StandaloneHost::with_effective_path([bin]);

        for (command, use_instead) in [
            ("npm install", "bun"),
            ("pnpm add left-pad", "bun"),
            ("yarn install", "bun"),
            ("npx vite", "bun x"),
            ("bunx cowsay hi", "bun x"),
        ] {
            let error = preflight(command, &config, &host).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::PreferenceRedirect, "{command}: {error:?}");
            let steer = error.steer.as_ref().expect("preference must teach");
            assert_eq!(steer.kind, "preference", "{command}: {error:?}");
            assert_eq!(steer.use_instead.as_deref(), Some(use_instead), "{command}");
            assert!(
                host.drain_capability_requests().is_empty(),
                "{command}: a preference steer must not fabricate a grant"
            );
        }
    }

    /// C15: the same family, with an UNAVAILABLE destination. Steering toward a
    /// tool that cannot be reached would be a dead end, so the preference is not
    /// emitted and the original tool is classified on its own evidence instead.
    #[test]
    fn c15_unactionable_preference_destination_is_never_promised() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        // Empty effective PATH: neither `npm` nor `bun` is reachable.
        let host = StandaloneHost::with_effective_path(Vec::<PathBuf>::new());

        for command in [
            "npm install",
            "pnpm add left-pad",
            "yarn install",
            "npx vite",
            "pip install requests",
        ] {
            let error = preflight(command, &config, &host).unwrap_err();
            assert_eq!(
                error.steer.as_ref().map(|steer| steer.kind.as_str()),
                Some("unknown_command"),
                "{command}: must not promise an unreachable destination: {error:?}"
            );
            assert_eq!(error.code, FlintErrorCode::CapabilityUnknown, "{command}");
            assert!(host.drain_capability_requests().is_empty(), "{command}");
        }
    }

    /// C15: trusted project evidence bypasses the preference steer and restores
    /// ordinary capability classification. Driven through the real dispatch path
    /// with a controlled working root, so no result depends on this machine.
    #[test]
    fn c15_project_evidence_bypasses_the_preference_steer() {
        use crate::flint::preference::{PackageTool, PreferenceContext};

        for (evidence_file, tool, bypasses, still_steered) in [
            (
                "package-lock.json",
                PackageTool::Npm,
                &["npm", "npx"][..],
                &["pnpm", "yarn"][..],
            ),
            (
                "pnpm-lock.yaml",
                PackageTool::Pnpm,
                &["pnpm"][..],
                &["npm", "yarn"][..],
            ),
            (
                "yarn.lock",
                PackageTool::Yarn,
                &["yarn"][..],
                &["npm", "pnpm"][..],
            ),
        ] {
            let temp = tempfile::tempdir().unwrap();
            std::fs::write(temp.path().join(evidence_file), b"").unwrap();
            let config = temp.path().join("config");
            // Bun is actionable, so a non-bypassed command really would receive
            // the preference; the bypass assertions below are therefore about
            // preference evidence, not about destination reachability.
            let bin = install_tool(&temp.path().join("bin"), "bun");
            let host = StandaloneHost::with_effective_path([bin]);
            let preferences = PreferenceContext::for_working_root(
                None,
                temp.path(),
                temp.path(),
            );
            assert_eq!(preferences.project_tool(), Some(tool), "{evidence_file}");

            // Bypassed: falls through to ordinary classification. With no
            // evidence for the tool itself, that is an honest unknown.
            for command in bypasses {
                let manifest = CapabilityManifest::load(&config, &FlintIo::new(&host))
                    .unwrap()
                    .with_preferences(preferences);
                let error = manifest.resolve(command, &host).unwrap_err();
                assert_ne!(
                    error.steer.as_ref().map(|steer| steer.kind.as_str()),
                    Some("preference"),
                    "{command} with {evidence_file} must bypass the steer: {error:?}"
                );
                assert_eq!(error.code, FlintErrorCode::CapabilityUnknown, "{command}");
                assert!(host.drain_capability_requests().is_empty(), "{command}");
            }

            // Not bypassed: the canonical preference still stands.
            for command in still_steered {
                let manifest = CapabilityManifest::load(&config, &FlintIo::new(&host))
                    .unwrap()
                    .with_preferences(preferences);
                let error = manifest.resolve(command, &host).unwrap_err();
                assert_eq!(
                    error.steer.as_ref().map(|steer| steer.kind.as_str()),
                    Some("preference"),
                    "{command} with {evidence_file}: {error:?}"
                );
                assert!(host.drain_capability_requests().is_empty(), "{command}");
            }
        }
    }

    /// C15: explicit user intent outranks project evidence, and an explicit
    /// capability grant outranks the preference steer entirely.
    /// C15: a capability grant answers "may this run?", never "should the agent
    /// be choosing this here?".
    ///
    /// The contract this pins, over a GRANTED `npm` with an ACTIONABLE Bun
    /// destination:
    ///
    /// - no user request, no project evidence -> the preference STILL applies.
    ///   A durable global grant must not silently redefine project preference.
    /// - explicit trusted user request for npm -> npm executes.
    /// - project evidence for npm -> npm executes.
    #[test]
    fn c15_a_grant_alone_never_bypasses_the_preference() {
        use crate::flint::preference::{PackageTool, PreferenceContext};

        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        // Bun is actionable, so the preference is reachable and its absence can
        // only be explained by a bypass.
        let bin = install_tool(&temp.path().join("bin"), "bun");
        let host = StandaloneHost::with_effective_path([bin]);
        let io = FlintIo::new(&host);
        let mut grantor = CapabilityManifest::load(&config, &io).unwrap();
        grantor
            .grant("npm", std::env::current_exe().unwrap(), "test", &io)
            .unwrap();
        // Prove the grant is real before asserting what it does NOT imply. The
        // proof has to bypass the preference, otherwise a no-preference manifest
        // would steer to Bun and the grant would never be reached at all.
        let bypassing =
            crate::flint::preference::PreferenceContext::with_user_tool(
                crate::flint::preference::PackageTool::Npm,
            );
        assert!(
            CapabilityManifest::load(&config, &io)
                .unwrap()
                .with_preferences(bypassing)
                .resolve("npm", &host)
                .is_ok(),
            "the grant must be honoured by the capability path"
        );

        // State 1: granted, no user request, no project evidence. The preference
        // still applies — the grant alone is not intent.
        let no_intent = PreferenceContext::for_working_root(None, temp.path(), temp.path());
        assert_eq!(no_intent.user_tool(), None);
        assert_eq!(no_intent.project_tool(), None);
        let error = crate::flint::preflight_with_preferences(
            "npm install",
            &config,
            &host,
            &no_intent,
        )
        .unwrap_err();
        assert_eq!(
            error.steer.as_ref().map(|steer| steer.kind.as_str()),
            Some("preference"),
            "a grant alone must not bypass the preference: {error:?}"
        );
        assert!(host.drain_capability_requests().is_empty());

        // State 2: explicit user request for npm -> the grant is honoured.
        let user_npm =
            PreferenceContext::for_working_root(Some(PackageTool::Npm), temp.path(), temp.path());
        let prepared = crate::flint::preflight_with_preferences(
            "npm --version",
            &config,
            &host,
            &user_npm,
        );
        assert!(
            prepared.is_ok(),
            "explicit user intent must reach the granted path: {:?}",
            prepared.err()
        );

        // State 3: project evidence for npm -> the grant is honoured, even
        // though the user asked for nothing.
        std::fs::write(temp.path().join("package-lock.json"), b"").unwrap();
        let project_npm = PreferenceContext::for_working_root(None, temp.path(), temp.path());
        assert_eq!(project_npm.project_tool(), Some(PackageTool::Npm));
        let prepared = crate::flint::preflight_with_preferences(
            "npm --version",
            &config,
            &host,
            &project_npm,
        );
        assert!(
            prepared.is_ok(),
            "project evidence must reach the granted path: {:?}",
            prepared.err()
        );
    }

    /// C15: the project-evidence boundary. A nested package in a monorepo is
    /// judged on ITS OWN lockfile, and nothing above the authoritative
    /// workspace root can influence the answer.
    #[test]
    fn c15_project_evidence_uses_effective_cwd_and_stops_at_the_workspace_root() {
        use crate::flint::preference::{PackageTool, PreferenceContext};

        let temp = tempfile::tempdir().unwrap();

        // --- Case 1: effective cwd is a NESTED package. ---
        // repo root is a Bun project, the nested package is pnpm.
        let repo = temp.path().join("repo");
        let nested = repo.join("packages").join("app");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(repo.join("bun.lock"), b"").unwrap();
        std::fs::write(nested.join("pnpm-lock.yaml"), b"").unwrap();
        let context = PreferenceContext::for_working_root(None, &nested, &nested);
        assert_eq!(
            context.project_tool(),
            Some(PackageTool::Pnpm),
            "the nested package's own lockfile must win over the repo-root bun.lock"
        );

        // --- Case 2: the walk must not escape the authoritative boundary. ---
        // `outer` is emphatically a yarn project, but `outer/workspace` is the
        // authoritative root and has no package evidence of its own.
        let outer = temp.path().join("outer");
        let workspace = outer.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(outer.join("yarn.lock"), b"").unwrap();
        let context = PreferenceContext::for_working_root(None, &workspace, &workspace);
        assert_eq!(
            context.project_tool(),
            None,
            "a lockfile above the workspace root must not be visible"
        );

        // From a deeper cwd the walk still stops at the boundary...
        let inner = workspace.join("src").join("deep");
        std::fs::create_dir_all(&inner).unwrap();
        let context = PreferenceContext::for_working_root(None, &inner, &workspace);
        assert_eq!(context.project_tool(), None);
        // ...and the boundary itself is inclusive.
        std::fs::write(workspace.join("bun.lock"), b"").unwrap();
        let context = PreferenceContext::for_working_root(None, &inner, &workspace);
        assert_eq!(context.project_tool(), Some(PackageTool::Bun));
    }

    /// C15: preference context must survive BEYOND preflight.
    ///
    /// A dynamic command head cannot be classified during preflight — Flint
    /// deliberately refuses to guess from a later word. The context is attached
    /// to the prepared manifest, so when `$X` finally expands the real
    /// resolution still honours the trusted user/project intent.
    #[test]
    fn c15_preference_survives_dynamic_command_resolution() {
        use crate::flint::preference::{PackageTool, PreferenceContext};

        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        // Bun is actionable, so a non-bypassed expansion really would steer.
        let bin = install_tool(&temp.path().join("bin"), "bun");
        let host = StandaloneHost::with_effective_path([bin]);
        let preferences = PreferenceContext::for_working_root(None, temp.path(), temp.path());
        assert_eq!(preferences.project_tool(), None);

        // A dynamic head: preflight cannot resolve `$X`, so it is a no-op, and
        // the classification must happen at EXECUTION time.
        let prepared = crate::flint::preflight_with_preferences(
            "X=npm; $X install",
            &config,
            &host,
            &preferences,
        )
        .expect("a dynamic head cannot be classified at preflight");
        let output = execute_prepared(prepared, temp.path(), &[], &host, None, None).unwrap_err();
        assert_eq!(
            output.steer.as_ref().map(|steer| steer.kind.as_str()),
            Some("preference"),
            "the dynamic head must see the same trusted context: {output:?}"
        );
        assert_eq!(
            output
                .steer
                .as_ref()
                .and_then(|steer| steer.use_instead.as_deref()),
            Some("bun")
        );
        assert!(host.drain_capability_requests().is_empty());

        // With explicit user intent for npm, the same dynamic head reaches the
        // normal capability classification instead.
        let user_npm =
            PreferenceContext::for_working_root(Some(PackageTool::Npm), temp.path(), temp.path());
        let prepared = crate::flint::preflight_with_preferences(
            "X=npm; $X install",
            &config,
            &host,
            &user_npm,
        )
        .expect("a dynamic head cannot be classified at preflight");
        let output = execute_prepared(prepared, temp.path(), &[], &host, None, None).unwrap_err();
        assert_ne!(
            output.steer.as_ref().map(|steer| steer.kind.as_str()),
            Some("preference"),
            "explicit user intent must survive dynamic resolution: {output:?}"
        );
        assert_eq!(output.code, FlintErrorCode::CapabilityUnknown);
        assert!(host.drain_capability_requests().is_empty());
    }

    /// C15: the installer/airlock family. The old row steered `apt-get`/`apt`/
    /// `brew`/`winget`/`choco`/`scoop` toward "the capability airlock" with a
    /// bespoke `capability_grant` steer. That steer is obsolete: C15 converged
    /// real known external tools onto `request_capability`, which is the more
    /// accurate answer, and installers are ordinary tools — not Flint-owned
    /// alternatives, so not a preference either.
    #[test]
    fn c15_installer_family_uses_the_converged_known_external_contract() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        // State A — no evidence at all: an honest unknown, no grant card, and no
        // special "airlock" steer.
        let empty = StandaloneHost::with_effective_path(Vec::<PathBuf>::new());
        for command in ["apt-get install curl", "brew install jq", "winget install jq"] {
            let error = preflight(command, &config, &empty).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::CapabilityUnknown, "{command}");
            assert_eq!(
                error.steer.as_ref().map(|steer| steer.kind.as_str()),
                Some("unknown_command"),
                "{command}: the capability_grant steer is obsolete: {error:?}"
            );
            assert!(empty.drain_capability_requests().is_empty(), "{command}");
        }

        // State B — a real validated executable on the effective PATH: the
        // converged known-external contract, `request_capability`. This is the
        // proof the removed row is unnecessary.
        let bin = temp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let installer = if cfg!(windows) {
            bin.join("winget.exe")
        } else {
            bin.join("brew")
        };
        std::fs::write(&installer, b"installer fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&installer).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&installer, permissions).unwrap();
        }
        let host = StandaloneHost::with_effective_path([bin]);
        let error = preflight("winget install jq", &config, &host).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::CapabilityRequired, "{error:?}");
        assert_eq!(
            error.steer.as_ref().map(|steer| steer.kind.as_str()),
            Some("request_capability"),
            "{error:?}"
        );
        assert_eq!(
            host.drain_capability_requests().len(),
            1,
            "real executable evidence yields exactly one grant card"
        );
    }

    /// A redirect that points at a real builtin must not close the grant path
    /// for genuinely unknown tools, and a genuine capability must still reach
    /// approval. Both halves in one test so the alias work cannot quietly
    /// swallow the known-but-not-granted class.
    #[test]
    fn c15_alias_family_does_not_disturb_the_grant_path_for_real_externals() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        // `ffmpeg` is a registry entry with acquisition metadata, so it is a
        // real known-but-not-granted external even with an empty PATH.
        let host = StandaloneHost::with_effective_path(Vec::<PathBuf>::new());

        for command in [
            // `httpie` reaches the alias table; `curl` is a builtin here and
            // therefore never becomes a redirect or a grant.
            "httpie GET http://127.0.0.1:1/",
            "bash -lc 'echo ok'",
            "ffmpeg -i in.mkv",
        ] {
            let error = preflight(command, &config, &host).unwrap_err();
            let steer = error.steer.as_ref().expect("every refusal must teach");
            match command.split_whitespace().next().unwrap() {
                "httpie" | "bash" => {
                    assert_eq!(error.code, FlintErrorCode::UnsupportedConstruct, "{command}");
                    assert_eq!(steer.kind, "builtin_alias", "{command}");
                    assert!(
                        host.drain_capability_requests().is_empty(),
                        "{command} must not fabricate a grant"
                    );
                }
                other => {
                    assert_eq!(
                        error.code,
                        FlintErrorCode::CapabilityRequired,
                        "{other} must still be a real grantable capability"
                    );
                    assert_eq!(steer.kind, "request_capability", "{other}");
                    assert_eq!(
                        host.drain_capability_requests().len(),
                        1,
                        "{other} has acquisition evidence, so exactly one grant card"
                    );
                }
            }
        }

        // And the builtin half of the HTTP family is untouched by any of this:
        // `curl` still resolves with no grant and no acquisition.
        assert!(
            preflight("curl http://127.0.0.1:1/", &config, &host).is_ok(),
            "a builtin must never be diverted into the alias or grant path"
        );
        assert!(host.drain_capability_requests().is_empty());
    }

    /// The reported repro, end to end through real dispatch rather than through
    /// the builtin in isolation. `command` is shell syntax, so it must run as a
    /// builtin; and `-v` is an interrogation, so neither the head nor the
    /// operand may become an approval request — not even though `cargo` is a
    /// real, unapproved executable sitting on this machine's PATH.
    #[test]
    fn command_v_runs_as_a_builtin_and_requests_nothing_for_its_operand() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let host = StandaloneHost::new();

        let output = execute("command -v cargo", temp.path(), &config, &[], &host).unwrap();

        assert_eq!(output.shell_exit_code, 0, "{}", output.stderr);
        assert!(
            output.stdout.to_ascii_lowercase().contains("cargo"),
            "expected the resolved cargo path, got {:?}",
            output.stdout
        );
        assert!(
            host.drain_capability_requests().is_empty(),
            "`command -v` must never emit an Approved Program Request"
        );
        assert!(
            !config.join("flint-capabilities.json").exists(),
            "interrogating PATH must not create an Approved Program List"
        );
    }

    #[test]
    fn lookup_queries_respect_manifest_and_report_missing_operands() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let ambient = temp.path().join("ambient");
        std::fs::create_dir_all(&ambient).unwrap();
        let ambient_program = ambient.join(if cfg!(windows) { "ambient-tool.exe" } else { "ambient-tool" });
        std::fs::write(&ambient_program, b"never execute ambient fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&ambient_program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let host = StandaloneHost::with_effective_path([ambient]);
        assert!(host.find_executable_on_path("ambient-tool").is_some());
        let run = |script: &str| execute(script, temp.path(), &config, &[], &host).unwrap();
        for missing in 1..=4 {
            let names = (0..missing).map(|i| format!("oracle-missing-{i}")).collect::<Vec<_>>();
            for script in [format!("which echo {}", names.join(" ")), format!("which {} echo", names.join(" "))] {
                let result = run(&script);
                assert_eq!(result.shell_exit_code, missing, "{script}");
                assert!(result.stdout.is_empty());
                assert!(result.stderr.contains("which: echo is a Flint builtin, not a file\n"));
                for name in &names {
                    assert!(result.stderr.contains(&format!("which: {name}: not found in Flint manifest\n")));
                }
            }
        }
        assert_eq!(run("which echo").shell_exit_code, 0);
        assert_eq!(run("which").shell_exit_code, 1);
        assert_eq!(run(&format!("which {}", vec!["oracle-missing"; 256].join(" "))).shell_exit_code, 255);
        assert_eq!(run("type -a echo").stdout, "echo is a Flint builtin\n");
        let ambient_lookup = run("type -a ambient-tool");
        assert_eq!(ambient_lookup.shell_exit_code, 1);
        assert_eq!(ambient_lookup.stdout, "ambient-tool: not found\n");
        assert_eq!(run("which echo ambient-tool").shell_exit_code, 1);
        assert!(!config.join("flint-capabilities.json").exists());

        let approved = temp.path().join("approved-echo.exe");
        let other = temp.path().join("approved-other.exe");
        std::fs::write(&approved, b"synthetic pinned echo identity").unwrap();
        std::fs::write(&other, b"synthetic pinned other identity").unwrap();
        let io = FlintIo::new(&host);
        let mut manifest = CapabilityManifest::load(&config, &io).unwrap();
        manifest.grant("echo", approved.clone(), "test", &io).unwrap();
        manifest.grant("approved-tool", other.clone(), "test", &io).unwrap();
        let path = approved.to_string_lossy();
        let other_path = other.to_string_lossy();
        assert_eq!(run("type echo").stdout, "echo is a Flint builtin\n");
        let all = run("type -a echo approved-tool ambient-tool");
        assert_eq!(all.shell_exit_code, 1);
        assert_eq!(all.stdout, format!("echo is a Flint builtin\necho is {path}\napproved-tool is {other_path}\nambient-tool: not found\n"));
        assert_eq!(run("type -a -- echo").stdout, format!("echo is a Flint builtin\necho is {path}\n"));
        let mixed = run("which -a echo approved-tool ambient-tool");
        assert_eq!(mixed.shell_exit_code, 1);
        assert_eq!(mixed.stdout, format!("{path}\n{other_path}\n"));
        assert_eq!(run("type -t echo").shell_exit_code, 2);
        assert_eq!(run("type -a=ignored echo").shell_exit_code, 2);
        assert_eq!(run("type -- -a").shell_exit_code, 1);
        assert_eq!(run("which --unknown echo").shell_exit_code, 2);
        std::fs::write(&approved, b"changed identity").unwrap();
        assert_eq!(run("type -a echo").stdout, "echo is a Flint builtin\n");
        assert_eq!(run("which echo").stderr, "which: echo is a Flint builtin, not a file\n");
        manifest.deny_always("approved-tool", "test revocation", &io).unwrap();
        assert_eq!(run("type -a approved-tool").shell_exit_code, 1);
        assert_eq!(run("which approved-tool").shell_exit_code, 1);
        assert!(host.drain_capability_requests().is_empty());
    }

    #[test]
    fn missing_manifest_keeps_builtins_working_without_auto_approving_path() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        let output = run_standalone("echo ok", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert_eq!(output.stdout.trim(), "ok");
        assert!(
            !config.join("flint-capabilities.json").exists(),
            "normal builtin execution must not create an Approved Program List"
        );

        let host = StandaloneHost::with_effective_path(Vec::<PathBuf>::new());
        let io = FlintIo::new(&host);
        let manifest = CapabilityManifest::load(&config, &io).unwrap();
        assert!(manifest.commands.is_empty());
        let error = manifest.resolve("git", &host).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::CapabilityUnknown);
        assert_eq!(error.steer.as_ref().unwrap().kind, "unknown_command");
        assert!(
            host.drain_capability_requests().is_empty(),
            "an absent non-installable command must not create a grant card"
        );
        assert!(
            !config.join("flint-capabilities.json").exists(),
            "requesting an external program must not auto-approve it"
        );
    }

    #[test]
    fn stale_unrelated_capability_does_not_break_builtins_or_healthy_capabilities() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let python = temp.path().join("python-fixture.bin");
        std::fs::write(&python, b"python-v1").unwrap();
        let healthy = std::env::current_exe().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut manifest = CapabilityManifest::load(&config, &io).unwrap();
        manifest
            .grant("python", python.clone(), "test", &io)
            .unwrap();
        manifest
            .grant("git", healthy.clone(), "test", &io)
            .unwrap();

        std::fs::remove_file(&python).unwrap();
        let loaded = CapabilityManifest::load(&config, &io).unwrap();
        assert_eq!(
            loaded.health("python", &host).unwrap().health,
            crate::flint::manifest::CapabilityHealth::Missing
        );
        assert_eq!(loaded.resolve("git", &host).unwrap().executable, healthy);
        let output = run_standalone("echo ok", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.stdout.trim(), "ok");

        std::fs::write(&python, b"python-v2").unwrap();
        let loaded = CapabilityManifest::load(&config, &io).unwrap();
        assert_eq!(
            loaded.health("python", &host).unwrap().health,
            crate::flint::manifest::CapabilityHealth::Changed
        );
        assert_eq!(loaded.resolve("git", &host).unwrap().executable, healthy);
        let output = run_standalone("echo still-ok", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.stdout.trim(), "still-ok");
    }

    fn write_refinement_test_manifest(config: &Path, executable: &Path) {
        std::fs::create_dir_all(config).unwrap();
        std::fs::write(
            config.join("flint-capabilities.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "version": 1,
                "commands": {
                    "python": {
                        "executable": executable,
                        "argumentEncoding": "windows-native",
                        "sha256": format!("{:x}", sha2::Sha256::digest(b"fake-python-v1"))
                    }
                },
                "denied": {}
            }))
            .unwrap(),
        )
        .unwrap();
    }

    fn prepare_refined_python(
        root: &Path,
        command: &str,
    ) -> (StandaloneHost, FlintPreparedCommand, PathBuf, PathBuf) {
        let config = root.join("config");
        let executable = root.join("python-test.exe");
        let payload = root.join("script.py");
        std::fs::write(&executable, b"fake-python-v1").unwrap();
        std::fs::write(&payload, b"pass\n").unwrap();
        write_refinement_test_manifest(&config, &executable);

        let host = StandaloneHost::new();
        let semantics = super::super::semantics::analyze_command_semantics(command, root).unwrap();
        let candidate = semantics
            .payload_refinement_candidate()
            .expect("fixture payload must be refinable")
            .clone();
        let inspected = std::fs::read(&payload).unwrap();
        let prepared = preflight(command, &config, &host)
            .unwrap()
            .bind_payload_refinement(root, &candidate, &inspected, &host)
            .unwrap();
        (host, prepared, executable, payload)
    }

    #[test]
    fn refined_prepared_command_rejects_payload_change_before_execution() {
        let temp = tempfile::tempdir().unwrap();
        let (host, prepared, _executable, payload) =
            prepare_refined_python(temp.path(), "python -I -S script.py");
        std::fs::write(payload, b"import os\n").unwrap();

        let error = execute_prepared(prepared, temp.path(), &[], &host, None, None).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        assert!(error.message.contains("payload changed"), "{}", error.message);
    }

    #[test]
    fn refined_prepared_command_rejects_cwd_change_before_execution() {
        let temp = tempfile::tempdir().unwrap();
        let (host, prepared, _executable, _payload) =
            prepare_refined_python(temp.path(), "python -I -S script.py");
        let other = temp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();

        let error = execute_prepared(prepared, &other, &[], &host, None, None).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        assert!(
            error.message.contains("working directory changed"),
            "{}",
            error.message
        );
    }

    #[test]
    fn refined_prepared_command_rejects_executable_change_before_execution() {
        let temp = tempfile::tempdir().unwrap();
        let (host, prepared, executable, _payload) =
            prepare_refined_python(temp.path(), "python -I -S script.py");
        std::fs::write(executable, b"fake-python-v2").unwrap();

        let error = execute_prepared(prepared, temp.path(), &[], &host, None, None).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::CapabilityDenied);
        assert!(
            error.message.contains("changed since approval")
                || error.message.contains("capability identity drift"),
            "{}",
            error.message
        );
    }
    #[test]
    fn preflight_unwraps_safe_wrappers_without_guessing_dynamic_heads() {
        assert_eq!(preflight_command_name(&["env".into(), "FOO=bar".into(), "newtool".into()]), Some("newtool".into()));
        assert_eq!(preflight_command_name(&["timeout".into(), "5s".into(), "newtool".into()]), Some("newtool".into()));
        assert_eq!(preflight_command_name(&["xargs".into(), "-n".into(), "1".into(), "newtool".into()]), Some("newtool".into()));
        assert_eq!(preflight_command_name(&["echo".into(), "value".into()]), Some("echo".into()));
    }

    #[test]
    fn windows_executable_suffix_dispatches_builtin_by_logical_name() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output = run_standalone("echo.exe ok", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert_eq!(output.stdout.trim(), "ok");
        assert_eq!(output.evidence[0].command, "echo.exe");
        assert_eq!(output.evidence[0].capability, "builtin");
    }

    #[test]
    fn curl_exe_routes_to_first_party_curl_builtin() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let error = run_standalone(
            "curl.exe -u user:secret http://127.0.0.1:9/x",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        // The curl-specific `-u` refusal, so `curl.exe` reached the curl
        // builtin by its logical name rather than the generic arm.
        assert!(
            error.message.contains("-u with a plaintext password is denied"),
            "{}",
            error.message
        );
        assert!(
            !error.message.contains("invalid capability name"),
            "{}",
            error.message
        );
    }

    #[test]
    fn windows_executable_suffix_resolves_manifest_by_logical_name() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        grant_test_programs(&config, &["git"]);
        let output = run_standalone("git.exe --version", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert!(output.stdout.to_ascii_lowercase().contains("git version"));
        assert_eq!(output.evidence[0].command, "git.exe");
        assert_ne!(output.evidence[0].capability, "builtin");
    }

    #[test]
    fn quoted_approved_absolute_executable_invocation_runs_with_pinned_program() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let program = test_program_on_path("git");
        grant_test_programs(&config, &["git"]);
        let path = program.to_string_lossy().replace('\\', "/");
        let command = format!("\"{path}\" --version");
        let output = run_standalone(&command, temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0, "{output:?}");
        assert!(output.stdout.to_ascii_lowercase().contains("git version"), "{output:?}");
        assert_eq!(output.evidence[0].capability, program.to_string_lossy());
    }

    #[test]
    fn unknown_windows_executable_suffix_uses_logical_unknown_command_path() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let error =
            run_standalone("no-such-tool-xyz.exe", temp.path(), &config, &[]).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::CapabilityUnknown);
        assert_eq!(
            error.steer.as_ref().map(|steer| steer.kind.as_str()),
            Some("unknown_command")
        );
        assert!(
            error.message.contains("no-such-tool-xyz"),
            "{}",
            error.message
        );
        assert!(
            !error.message.contains("invalid capability name"),
            "{}",
            error.message
        );
    }


    #[test]
    fn builtins_pipeline_expansion_and_redirection_run_standalone() {
        let temp=tempfile::tempdir().unwrap(); let config=temp.path().join("config");
        let output=run_standalone("X='hello world'; printf '%s\\n' \"$X\" | grep world > result.txt; cat result.txt",temp.path(),&config,&[]).unwrap();
        assert_eq!(output.shell_exit_code,0); assert_eq!(output.stdout,"hello world\n"); assert_eq!(output.evidence.len(),4);
        assert_eq!(output.evidence[2].stdout_bytes,"hello world\n".len());
    }

    /// Recursive content search is the most-requested agent operation there
    /// is. Until this landed, Flint could grep one file and every caller had
    /// to fall back on a host-supplied tool — which is the whole difference
    /// between a runtime and a shell embedded in one application.
    #[test]
    fn grep_searches_a_tree_recursively_with_deterministic_order() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let root = temp.path();
        // Fixtures are built through Flint itself — the module tripwire keeps
        // direct filesystem calls out of this file, and dogfooding the writer
        // costs nothing.
        run_standalone(
            "mkdir src; mkdir src/inner; mkdir node_modules; \
             printf 'fn one() {}\\nlet needle = 1;\\n' > src/alpha.rs; \
             printf '// needle here\\n' > src/inner/beta.rs; \
             printf 'nothing\\n' > src/inner/gamma.rs; \
             printf 'needle\\n' > node_modules/skip.js",
            root,
            &config,
            &[],
        )
        .unwrap();

        let output = run_standalone("grep -rn needle src", root, &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        // Sorted walk, forward-slash display, file:line: prefix.
        assert_eq!(
            output.stdout,
            "src/alpha.rs:2:let needle = 1;\nsrc/inner/beta.rs:1:// needle here\n"
        );

        // Nothing is skipped implicitly; exclusion is the caller's explicit
        // choice, matching the reference implementation.
        let all = run_standalone("grep -rl needle .", root, &config, &[]).unwrap();
        assert!(all.stdout.contains("node_modules/skip.js"), "got: {}", all.stdout);
        let pruned =
            run_standalone("grep -rl --exclude-dir=node_modules needle .", root, &config, &[])
                .unwrap();
        assert!(!pruned.stdout.contains("node_modules"), "got: {}", pruned.stdout);
        assert!(pruned.stdout.contains("src/alpha.rs"));

        // Repeat runs are byte-identical: paging over a tree is only possible
        // if the walk order is stable.
        let again = run_standalone("grep -rn needle src", root, &config, &[]).unwrap();
        assert_eq!(again.stdout, output.stdout);
    }

    /// `find | xargs grep` is the composition every model reaches for, and it
    /// was dead: xargs has always existed, but grep hard-refused more than one
    /// file operand, so the pipeline failed at the last stage. Multi-file grep
    /// is what brings it to life — worth pinning, because the two halves are
    /// owned by different parts of the runtime and could drift apart again.
    /// FLINT-CASE-001. `FlintIo::check` returned the normalized comparison
    /// identity — lowercased on Windows — and every caller wrote to whatever it
    /// returned. The shell could not create `Cargo.toml`, `Makefile`,
    /// `Dockerfile` or `README.md`, and `mv cargo.toml Cargo.toml` normalized
    /// both sides to one string, so the rename was a no-op returning exit 0.
    ///
    /// It hid on case-insensitive Windows and broke the build on the Tier 1
    /// Linux and macOS targets the Flint spec gates release on.
    #[test]
    fn filenames_keep_the_case_they_were_created_with() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let root = temp.path();

        run_standalone(
            "printf 'x\\n' > MixedCase.TXT; printf 'y\\n' > ALLCAPS.MD; mkdir SrcDir",
            root,
            &config,
            &[],
        )
        .unwrap();

        let listing = run_standalone("ls", root, &config, &[]).unwrap();
        assert!(listing.stdout.contains("MixedCase.TXT"), "got: {}", listing.stdout);
        assert!(listing.stdout.contains("ALLCAPS.MD"), "got: {}", listing.stdout);
        assert!(listing.stdout.contains("SrcDir"), "got: {}", listing.stdout);
        assert!(!listing.stdout.contains("mixedcase.txt"));

        // The real artifact this bit: a manifest whose name must be exact.
        let renamed = run_standalone(
            "printf 'name = \"x\"\\n' > cargo.toml; mv cargo.toml Cargo.toml; ls",
            root,
            &config,
            &[],
        )
        .unwrap();
        assert!(renamed.stdout.contains("Cargo.toml"), "got: {}", renamed.stdout);
        assert!(
            !renamed.stdout.lines().any(|line| line.trim() == "cargo.toml"),
            "the lowercase original must be gone: {}",
            renamed.stdout
        );
    }

    /// FLINT-SED-001. `s///` was `str::replace` — literal substitution that
    /// accepted a regular expression, matched nothing, and returned exit 0 with
    /// the file unchanged. A session read that unchanged file as a blocked
    /// write and told the user containment was at fault.
    ///
    /// Byte-for-byte agreement with GNU on the dialect-sensitive cases is
    /// pinned by oracle fixtures; what those cannot cover is the one place
    /// Flint deliberately refuses.
    /// FLINT-ENV-001. Flint clears the environment and repopulates from an
    /// allowlist, which is correct and invisible: a withheld variable reads
    /// exactly like one the machine never had. Two sessions and two different
    /// models lost long stretches to that ambiguity, because the probe used to
    /// check ran inside the same filtered environment as the failure.
    #[test]
    fn a_filtered_variable_says_it_was_filtered_rather_than_reading_as_absent() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let name = "FLINT_ENV_NOTICE_PROBE";
        std::env::set_var(name, "present-on-host");

        let output = run_standalone(
            &format!("printf '[%s]\\n' \"${{{name}:-}}\""),
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        std::env::remove_var(name);

        // The value is still withheld — this does not widen the filter.
        assert_eq!(output.stdout, "[]\n");
        // But the emptiness is now attributable.
        assert!(
            output.stderr.contains(name) && output.stderr.contains("filter, not a missing tool"),
            "expected a filtering notice, got: {:?}",
            output.stderr
        );

        // A variable the host genuinely lacks stays silent: the notice must
        // mean something when it appears.
        let quiet = run_standalone(
            "printf '[%s]\\n' \"${DEFINITELY_NOT_ON_THIS_HOST_XYZ:-}\"",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(quiet.stdout, "[]\n");
        assert!(quiet.stderr.is_empty(), "got: {:?}", quiet.stderr);
    }

    #[test]
    fn env_policy_reports_the_rule_an_agent_is_being_held_to() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output = run_standalone("env --policy", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert!(output.stdout.contains("LIBCLANG_PATH"));
        assert!(output.stdout.contains("FLINT_ENV_FILTERED"));
        assert!(output.stdout.contains("filter, not a missing tool"));

        // And the marker is in the shell's own environment, so a script can
        // ask whether what it sees is the whole truth.
        let marked = run_standalone(
            "printf '%s\\n' \"$FLINT_ENV_FILTERED\"",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(marked.stdout, "1\n");
    }

    /// C23 / D-09: PWD publication. A successful `cd` writes the resolved
    /// directory into the shell's PWD as part of the builtin; a failed cd is
    /// transactional and leaves it untouched; `cd .` re-seeds a PWD the
    /// script unset; and no assignment ever moves the real directory.
    /// Standalone adopts exactly this behavior in its C23 batch -- these pins
    /// are the reference side of that convergence.
    /// Each scenario gets a fresh root: this side's mkdir refuses an existing
    /// directory, so sharing one root would fail the second scenario for a
    /// reason the test is not about.
    fn c23_fresh_run(script: &str) -> FlintOutput {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        run_standalone(script, temp.path(), &config, &[]).unwrap()
    }

    #[test]
    fn c23_pwd_is_published_by_cd_and_never_by_assignment() {
        let after_cd = c23_fresh_run("mkdir sub; cd sub; echo \"$PWD\"; pwd");
        let rows: Vec<&str> = after_cd.stdout.lines().collect();
        assert_eq!(rows.len(), 2, "stdout: {:?}", after_cd.stdout);
        assert!(!rows[0].is_empty(), "PWD must be set after cd");
        assert_eq!(rows[0], rows[1], "$PWD and pwd must print the same directory");
        assert!(
            rows[0].ends_with("sub"),
            "PWD must be the new directory, got {:?}",
            rows[0]
        );
        assert_eq!(after_cd.stderr, "", "stderr: {:?}", after_cd.stderr);

        let failed = c23_fresh_run("mkdir sub; cd sub; cd nosuch; echo \"$PWD\"; pwd");
        assert_eq!(failed.shell_exit_code, 0, "the trailing echo succeeds");
        let rows: Vec<&str> = failed.stdout.lines().collect();
        assert_eq!(rows.len(), 2, "stdout: {:?}", failed.stdout);
        assert_eq!(rows[0], rows[1], "failed cd must leave PWD where it was");
        assert!(rows[0].ends_with("sub"), "still inside sub, got {:?}", rows[0]);
        assert!(
            failed.stderr.contains("cd: nosuch"),
            "stderr: {:?}",
            failed.stderr
        );
        assert!(!failed.stderr.contains("filter, not a missing tool"));

        let reseed = c23_fresh_run("unset PWD; cd .; echo \"$PWD\"; pwd");
        let rows: Vec<&str> = reseed.stdout.lines().collect();
        assert_eq!(rows.len(), 2, "stdout: {:?}", reseed.stdout);
        assert!(!rows[0].is_empty(), "cd . must re-seed PWD");
        assert_eq!(rows[0], rows[1], "$PWD and pwd must agree after the re-seed");
        assert_eq!(reseed.stderr, "", "stderr: {:?}", reseed.stderr);

        let assigned = c23_fresh_run("PWD=/tmp; export PWD=/tmp; echo \"$PWD\"; pwd");
        let rows: Vec<&str> = assigned.stdout.lines().collect();
        assert_eq!(rows.len(), 2, "stdout: {:?}", assigned.stdout);
        assert_eq!(rows[0], "/tmp", "the assignment must be visible");
        assert_ne!(rows[1], "/tmp", "pwd must still print the real directory");
        assert!(!rows[1].is_empty());
        assert_eq!(assigned.stderr, "", "stderr: {:?}", assigned.stderr);
    }

    /// C23 isolation: variables and the cwd never survive the request, while
    /// the filter marker is re-seeded for every execution against the same
    /// config directory and workspace.
    #[test]
    fn c23_shell_state_never_leaks_between_executions() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let root = temp.path();

        let first = run_standalone(
            "pwd; mkdir sub; C23X=leak1; export C23E2=leak2; cd sub",
            root,
            &config,
            &[],
        )
        .unwrap();
        let root_line = first.stdout.lines().next().unwrap().to_string();

        let second = run_standalone(
            "printf '[%s][%s]\\n' \"${C23X:-none}\" \"${C23E2:-none}\"; printf '%s\\n' \"$FLINT_ENV_FILTERED\"; pwd",
            root,
            &config,
            &[],
        )
        .unwrap();
        let rows: Vec<&str> = second.stdout.lines().collect();
        assert_eq!(rows.len(), 3, "stdout: {:?}", second.stdout);
        assert_eq!(rows[0], "[none][none]", "variables must not survive: {:?}", rows);
        assert_eq!(rows[1], "1", "the marker is re-seeded every execution");
        assert_eq!(rows[2], root_line, "cwd must not survive either");
        assert_eq!(second.stderr, "", "stderr: {:?}", second.stderr);
    }

    /// C27 / D-13, D-14 -- the reference operand matrix, pinned here so the
    /// Standalone adoption (its `c27_pwd_cd_contract`) has an explicit source:
    /// pwd reads no operands and no options; cd permits one path operand with
    /// no option scan, defaults to HOME then `.`, rejects the empty operand as
    /// a null directory before touching the filesystem, and reports sentinel
    /// and /dev/ targets as undeclared-Read denials rather than missing
    /// directories.
    #[test]
    fn c27_reference_pwd_cd_operand_matrix() {
        // pwd: every spelling prints the directory and succeeds.
        let pwd = c23_fresh_run(
            "mkdir sub; cd sub; pwd; pwd extra; pwd a b; pwd -L; pwd -P; pwd --; pwd -; pwd -x; pwd -L extra",
        );
        assert_eq!(pwd.shell_exit_code, 0, "stderr: {:?}", pwd.stderr);
        let lines = pwd.stdout.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 9, "stdout: {:?}", pwd.stdout);
        assert!(!lines[0].is_empty());
        for line in &lines {
            assert_eq!(*line, lines[0], "every pwd spelling prints the same directory");
        }
        assert_eq!(pwd.stderr, "");

        // cd: multiple path operands are a usage error. The original
        // directory and PWD remain unchanged, with no declared path effects.
        let first = c23_fresh_run("mkdir a b; cd .; pwd; cd a b; printf '%s\\n' \"$?\"; pwd; echo \"$PWD\"");
        let rows: Vec<&str> = first.stdout.lines().collect();
        assert_eq!(rows.len(), 4, "{:?}", first.stdout);
        assert_eq!(rows[1], "2");
        assert_eq!(rows[0], rows[2]);
        assert_eq!(rows[0], rows[3]);
        assert_eq!(first.stderr, "cd: too many arguments\n");
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let args = ["a", "b"].map(str::to_string);
        authorize_builtin_effects("cd", &args, temp.path(), None, &io);
        assert!(io.declared_path_effects().is_empty());
        for script in ["cd a b", "cd -x sub2", "cd -L sub2", "cd a b c"] {
            let out = c23_fresh_run(script);
            assert_eq!(out.shell_exit_code, 2, "{script}");
            assert_eq!(out.stderr, "cd: too many arguments\n", "{script}");
        }
        for (script, named) in [
            ("cd --", "--"),
            ("cd nope", "nope"),
            ("cd ./sub2", "./sub2"),
        ] {
            let out = c23_fresh_run(script);
            assert_eq!(out.shell_exit_code, 1, "{script}");
            assert_eq!(
                out.stderr,
                format!("cd: {named}: No such file or directory\n"),
                "{script}"
            );
        }

        // HOME absent is an ordinary failure; HOME empty means stay put.
        let stays = c23_fresh_run("unset HOME; mkdir sub; cd sub; cd; pwd");
        assert_eq!(stays.stderr, "cd: HOME not set\n");
        let empty_home = c23_fresh_run("export HOME=''; cd");
        assert_eq!(empty_home.shell_exit_code, 0);
        assert_eq!(empty_home.stderr, "");
        assert!(
            stays.stdout.trim_end().ends_with("sub"),
            "stdout: {:?}",
            stays.stdout
        );
        let followed = c23_fresh_run("export HOME=\"$(pwd)\"; mkdir sub; cd sub; cd; pwd");
        assert!(
            !followed.stdout.trim_end().ends_with("sub"),
            "bare cd must follow HOME, got {:?}",
            followed.stdout
        );
        let missing = c23_fresh_run("export HOME=\"$(pwd)/sub\"; cd; printf '%s' \"$?\"");
        assert_eq!(missing.stdout, "1");
        assert!(
            missing.stderr.contains("/sub: No such file or directory"),
            "stderr: {:?}",
            missing.stderr
        );

        // The empty operand is a null directory, refused before any fs touch,
        // and the message names no operand.
        let empty = c23_fresh_run("cd \"\"");
        assert_eq!(empty.shell_exit_code, 1);
        assert_eq!(empty.stderr, "cd: null directory\n");

        // A file is not a directory; missing stays missing, as written.
        let not_dir = c23_fresh_run("touch afile; cd afile");
        assert_eq!(not_dir.shell_exit_code, 1);
        assert_eq!(not_dir.stderr, "cd: afile: Not a directory\n");

        // cd - is an OLDPWD lookup, not a literal dash path.
        let previous = c23_fresh_run("unset OLDPWD; cd -");
        assert_eq!(previous.shell_exit_code, 1);
        assert_eq!(previous.stderr, "cd: OLDPWD not set\n");
        // Virtual device targets remain structured refusals.
        for (script, tail) in [("cd /dev/null", "null")] {
            let temp = tempfile::tempdir().unwrap();
            let config = temp.path().join("config");
            let err = run_standalone(script, temp.path(), &config, &[]).unwrap_err();
            assert_eq!(err.code, FlintErrorCode::IoDenied, "{script}");
            assert!(
                err.message.contains("FlintIo rejected an undeclared Read effect on")
                    && err.message.ends_with(tail),
                "{script}: {:?}",
                err.message
            );
        }
    }

    #[test]
    fn sed_refuses_expressions_it_cannot_honour_instead_of_reporting_success() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let root = temp.path();
        run_standalone("printf 'aa bb\\n' > f.txt", root, &config, &[]).unwrap();

        // Rust's regex engine has no backreferences by design. GNU sed would
        // accept this, so refusing is a divergence — the right one, because the
        // alternative is a substitution that silently does something else.
        let refused = run_standalone(r"sed 's/\(a*\) \1/X/' f.txt", root, &config, &[]);
        match refused {
            Err(error) => assert!(
                format!("{error:?}").contains("backreference"),
                "expected a typed refusal, got: {error:?}"
            ),
            Ok(output) => panic!("backreference silently accepted: {output:?}"),
        }

        // An unsupported flag is refused rather than ignored, for the same
        // reason: `s/a/b/3` means something, and doing `s/a/b/` instead is a
        // wrong answer wearing a success.
        let flagged = run_standalone("sed 's/a/b/3' f.txt", root, &config, &[]);
        assert!(flagged.is_err(), "unsupported flag must not be dropped");

        // The file is untouched by either refusal.
        let after = run_standalone("cat f.txt", root, &config, &[]).unwrap();
        assert_eq!(after.stdout, "aa bb\n");
    }


    /// FLINT-FLAG-001 / FLINT-AWK-001: the fail-open matrix.
    ///
    /// Spec §7 said the only way to know whether the rest of Flint fails closed
    /// was a matrix over unsupported-syntax inputs, asserting exit code against
    /// actual effect. This is that matrix. It found four real cases, all of them
    /// exit 0 with the wrong thing done:
    ///
    ///   sort -u   returned duplicates -- the flag was discarded
    ///   mv -n     overwrote the file it was told not to clobber
    ///   cp -p     dropped the mode it was asked to preserve
    ///   awk       ran a different program than the one it was given
    ///
    /// The cause was structural: `operands` skips every `-flag` so file operands
    /// can be found, and each builtin then looks only for the flags it happens
    /// to implement. Everything else vanished silently.

    #[test]
    fn unsupported_syntax_is_refused_rather_than_silently_dropped() {
        let fixture = "printf 'one 1\ntwo 2\n' > a.txt; printf 'x\nx\ny\n' > dup.txt;                        printf 'p,q,r\n' > csv.txt; printf 'b\n' > b.txt";

        // Each of these asked for something the builtin does not implement. Every
        // one of them used to return exit 0 having done something else.
        for command in [
            "mv -n a.txt b.txt",
            "cp -p a.txt c.txt",
            "cut --complement -f1 csv.txt",
            // `awk '{s+=$1} END{print s}'` was here until Batch B implemented
            // scalar accumulation and the END phase. It now runs and agrees
            // with the reference across 39 fixtures and a generated rule-list
            // sweep. Listed rather than deleted, the way `sed -i`, `awk NR>1`,
            // `grep -A 2` and `grep -o` were: "this used to be refused" is
            // worth being able to read.
            // `awk 'NR>1{print}'` was here until G1 implemented line-range
            // selection. It is a range with an open upper bound and a default
            // print action, it now runs, and it agrees with the reference --
            // `range-awk-open-upper` is the differential that says so. Listed
            // here rather than deleted, the way `sed -i` was, because "this
            // used to be refused" is worth being able to read.
            "sort --sort=random a.txt",
            // FLINT-TEST-001: the catch-all used to answer `false` for every
            // unimplemented expression. An unsupported condition must not be
            // indistinguishable from a condition that was checked and failed —
            // `test` writes nothing to stdout, so the exit status is the only
            // observable and it is exactly what an agent branches on.
            "test -z ''",
            "test -n a.txt",
            "test -x a.txt",
            "test ! -f a.txt",
            "[ -z '' ]",
            // FLINT-FLAG-001 rollout. Each of these was accepted, had its flag
            // discarded, and returned exit 0 having done something else.
            // `ls -l`, `ls -la` and `ls -t` were here until L-LONG implemented
            // the long listing. They now run under a declared cross-platform
            // contract -- see DECLARED_DIVERGENCES and the Flint-native
            // contract tests -- rather than being refused. Listed rather than
            // deleted, the way `sed -i`, `awk NR>1`, `grep -A 2`, `grep -o`
            // and `awk '{s+=$1} END{print s}'` were.
            "cat -n a.txt",
            "cat -A a.txt",
            "wc -m a.txt",
            // `grep -A 2` was here until G-CONTEXT implemented context lines.
            // It now runs and agrees with the reference across 29 fixtures and a
            // generated (before, after) sweep. Listed rather than deleted, the way
            // `sed -i` and `awk NR>1` were: "this used to be refused" is worth
            // being able to read.
            // -E and -F were refused by the class A rollout and implemented by
            // class C (FLINT-GREP-001); they have their own dialect test now.
            // -w is still unimplemented and still refuses.
            "grep -w one a.txt",
            // `grep -o` was here until G-ONLYMATCH implemented match-span
            // output. It now runs and agrees with the reference across 25
            // fixtures and a generated match-layout sweep. Listed rather than
            // deleted, the way `sed -i`, `awk NR>1` and `grep -A 2` were.
            // `sed -i` was refused by the class A rollout and implemented by
            // class E (FLINT-SED-001); it has its own test now. `-E` stays
            // refused until the dialect decision.
            "sed -E 's/(o)ne/\\1/' a.txt",
            "tail -f a.txt",
        ] {
            let temp = tempfile::tempdir().unwrap();
            let config = temp.path().join("config");
            run_standalone(fixture, temp.path(), &config, &[]).unwrap();
            let outcome = run_standalone(command, temp.path(), &config, &[]);
            let refused = match &outcome {
                Err(_) => true,
                Ok(output) => output.shell_exit_code != 0,
            };
            assert!(refused, "silently accepted: {command} -> {outcome:?}");
        }

        // The flags that ARE implemented still work, and -u now actually
        // deduplicates instead of being accepted and ignored.
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        run_standalone(fixture, temp.path(), &config, &[]).unwrap();
        let deduped = run_standalone("sort -u dup.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(deduped.stdout, "x
y
");
        let reversed = run_standalone("sort -r dup.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(reversed.stdout, "y
x
x
");
        let clustered = run_standalone("cut -c1-3 a.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(clustered.stdout, "one
two
");
        let printed = run_standalone("awk '{print $2}' a.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(printed.stdout, "1
2
");

        // mv without the unsupported flag still moves, so the guard refuses the
        // flag rather than the operation.
        let moved = run_standalone("mv a.txt moved.txt; ls", temp.path(), &config, &[]).unwrap();
        assert!(moved.stdout.contains("moved.txt"), "got: {}", moved.stdout);
        assert!(!moved.stdout.lines().any(|line| line.trim() == "a.txt"));

        // The implemented flags still work, so the guard refuses the flag and
        // not the builtin. `head -20` matters most: the obsolescent count form
        // is what models overwhelmingly write and it must not be mistaken for
        // an unknown flag.
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        run_standalone(fixture, temp.path(), &config, &[]).unwrap();
        for command in [
            "ls",
            "ls -a",
            "cat a.txt",
            "wc -l a.txt",
            "wc -w a.txt",
            "wc -c a.txt",
            "head -1 a.txt",
            "head -n 1 a.txt",
            "head -c 3 a.txt",
            "tail -1 a.txt",
            "tail -n 1 a.txt",
            "grep -n one a.txt",
            "grep -rn one .",
            "grep -iv one a.txt",
            "sed -n '1p' a.txt",
            "sed 's/one/two/' a.txt",
            "du -s .",
            "du -sh .",
            "tee out.txt",
            "tee -a out.txt",
        ] {
            run_standalone(command, temp.path(), &config, &[])
                .unwrap_or_else(|error| panic!("`{command}` must still work: {error:?}"));
        }

        // The implemented `test` forms still answer, so FLINT-TEST-001 refuses
        // the expression rather than the builtin. Including the two POSIX
        // answers that are easy to mistake for fallthrough: no operands is
        // false, one operand is a non-empty-string test.
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        run_standalone(fixture, temp.path(), &config, &[]).unwrap();
        for (expression, expected) in [
            ("test -f a.txt", 0),
            ("test -d .", 0),
            ("test -e a.txt", 0),
            ("test -f nope.txt", 1),
            ("test abc = abc", 0),
            // Quoted deliberately: an unquoted `!=` is refused by the lexer
            // ("expected command separator"), which bash accepts as a plain
            // word. An honest parse refusal rather than a wrong answer, so it
            // is out of scope for FLINT-TEST-001 — recorded in the audit as
            // unsupported syntax, not false-native.
            ("test abc '!=' abc", 1),
            ("test abc '!=' xyz", 0),
            ("test nonempty", 0),
            ("test ''", 1),
            ("test", 1),
            ("[ abc = abc ]", 0),
        ] {
            let outcome = run_standalone(expression, temp.path(), &config, &[])
                .unwrap_or_else(|error| panic!("{expression} was refused: {error:?}"));
            assert_eq!(
                outcome.shell_exit_code, expected,
                "{expression} answered {} , expected {expected}",
                outcome.shell_exit_code
            );
        }
    }

    #[test]
    fn c31_recursive_copy_reconciles_tree_layout_and_overwrite() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let source = temp.path().join("source");
        let destination = temp.path().join("destination");
        std::fs::create_dir_all(source.join("nested")).unwrap();
        std::fs::create_dir(source.join("empty")).unwrap();
        std::fs::create_dir_all(destination.join("source")).unwrap();
        std::fs::write(source.join("nested/data.txt"), b"copied").unwrap();
        std::fs::write(source.join("replace.txt"), b"new").unwrap();
        std::fs::write(destination.join("source/replace.txt"), b"old").unwrap();
        std::fs::write(destination.join("source/keep.txt"), b"keep").unwrap();

        std::fs::write(destination.join("unrelated.txt"), b"outside").unwrap();
        let output = run_standalone(
            "cp -r source destination",
            temp.path(),
            &config,
            &[],
        )
        .expect("C31 owns recursive directory copy");

        assert_eq!(output.shell_exit_code, 0);
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        assert_eq!(std::fs::read(destination.join("source/nested/data.txt")).unwrap(), b"copied");
        assert!(destination.join("source/empty").is_dir());
        assert_eq!(std::fs::read(destination.join("source/replace.txt")).unwrap(), b"new");
        assert_eq!(std::fs::read(destination.join("source/keep.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read(destination.join("unrelated.txt")).unwrap(), b"outside");
        assert!(!destination.join("nested").exists());

        let created = temp.path().join("new/parent/created");
        let missing_parent=run_standalone("cp -r source new/parent/created",temp.path(),&config,&[]).unwrap();
        assert_eq!(missing_parent.shell_exit_code,1);
        assert!(!temp.path().join("new").exists());
        std::fs::create_dir_all(temp.path().join("new/parent")).unwrap();
        let output = run_standalone("cp -r source new/parent/created", temp.path(), &config, &[])
            .expect("recursive copy creates the immediate destination under an existing parent");
        assert_eq!(output.shell_exit_code, 0);
        assert_eq!(std::fs::read(created.join("nested/data.txt")).unwrap(), b"copied");
        assert!(created.join("empty").is_dir());

        std::fs::write(temp.path().join("single.txt"), b"single file").unwrap();
        let output = run_standalone(
            "cp -r single.txt new/parent/copied.txt",
            temp.path(),
            &config,
            &[],
        )
        .expect("-r also copies a file into an existing parent");
        assert_eq!(output.shell_exit_code, 0);
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        assert_eq!(
            std::fs::read(temp.path().join("new/parent/copied.txt")).unwrap(),
            b"single file"
        );

        let output = run_standalone("cp source missing-recursive-flag", temp.path(), &config, &[])
            .expect("a directory operand without -r is a shell failure");
        assert_eq!(output.shell_exit_code,1);
        assert_eq!(output.stderr,"cp: -r not specified; omitting directory 'source'\n");
        assert!(!temp.path().join("missing-recursive-flag").exists());

        for (command, target) in [
            ("cp -R source refused-upper", "refused-upper"),
            ("cp --recursive source refused-long", "refused-long"),
            ("copy -r source refused-alias-recursion", "refused-alias-recursion"),
        ] {
            let error = run_standalone(command, temp.path(), &config, &[])
                .expect_err("only canonical cp owns the reference -r spelling");
            assert_eq!(error.code, FlintErrorCode::UnsupportedConstruct, "{command}: {error:?}");
            assert!(!temp.path().join(target).exists(), "{command}");
        }
    }

    #[test]
    fn c31_file_copy_refuses_missing_destination_parents() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        std::fs::write(temp.path().join("source.txt"), b"file bytes").unwrap();

        let output = run_standalone(
            "cp source.txt nested/parent/copied.txt",
            temp.path(),
            &config,
            &[],
        )
        .expect("missing destination parent is an ordinary shell failure");

        assert_eq!(output.shell_exit_code, 1);
        assert!(!temp.path().join("nested").exists());
    }

    #[test]
    fn c31_copy_refuses_option_terminator_spellings() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        std::fs::write(temp.path().join("source.txt"), b"source").unwrap();

        for (command, target) in [
            ("cp -- source.txt first.txt", "first.txt"),
            ("cp source.txt -- second.txt", "second.txt"),
        ] {
            let error = run_standalone(command, temp.path(), &config, &[])
                .expect_err("Standalone cp does not own --");
            assert_eq!(error.code, FlintErrorCode::UnsupportedConstruct, "{command}: {error:?}");
            assert!(!temp.path().join(target).exists(), "{command}");
        }
    }

    #[test]
    fn c31_test_size_and_numeric_comparisons_use_the_shared_bracket_route() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        std::fs::write(temp.path().join("empty.txt"), b"").unwrap();
        std::fs::write(temp.path().join("nonempty.txt"), b"x").unwrap();

        for (command, expected) in [
            ("test -s nonempty.txt", 0),
            ("test -s empty.txt", 1),
            ("test -s missing.txt", 1),
            ("test 4 -eq 4", 0),
            ("test 4 -eq 5", 1),
            ("test 4 -ne 5", 0),
            ("test 4 -ne 4", 1),
            ("test 4 -lt 5", 0),
            ("test 5 -lt 4", 1),
            ("test 4 -le 4", 0),
            ("test 5 -le 4", 1),
            ("test 5 -gt 4", 0),
            ("test 4 -gt 5", 1),
            ("test 5 -ge 5", 0),
            ("test 4 -ge 5", 1),
            ("test 0 -gt -1", 0),
            ("[ -s nonempty.txt ]", 0),
            ("[ 4 -gt 3 ]", 0),
            ("[ 4 -gt 5 ]", 1),
        ] {
            let output = run_standalone(command, temp.path(), &config, &[])
                .unwrap_or_else(|error| panic!("{command} should be owned by C31: {error:?}"));
            assert_eq!(output.shell_exit_code, expected, "{command}");
            assert!(output.stdout.is_empty(), "{command}");
            assert!(output.stderr.is_empty(), "{command}");
        }

        for command in [
            "test nope -eq 4",
            "test 9223372036854775808 -eq 4",
            "[ 4 -ge 9223372036854775808 ]",
        ] {
            let error = run_standalone(command, temp.path(), &config, &[])
                .expect_err("invalid and overflowing integers must not become false tests");
            assert_eq!(error.code, FlintErrorCode::ParseFailed, "{command}: {error:?}");
            assert!(error.message.contains("integer"), "{command}: {error:?}");
        }

        for command in ["test -1 -lt 0", "[ -1 -ge -2 ]"] {
            let output = run_standalone(command, temp.path(), &config, &[])
                .expect("negative integer operands are not options");
            assert_eq!(output.shell_exit_code, 0, "{command}");
        }
    }

    #[test]
    fn c31_recursive_copy_reports_completed_mutations_when_later_work_fails() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let source = temp.path().join("source");
        let destination = temp.path().join("destination");
        std::fs::create_dir_all(source.join("z-directory")).unwrap();
        std::fs::create_dir_all(destination.join("source")).unwrap();
        std::fs::write(source.join("a-first.txt"), b"copied before failure").unwrap();
        std::fs::write(source.join("z-directory/later.txt"), b"blocked").unwrap();
        std::fs::write(destination.join("source/z-directory"), b"file blocks directory").unwrap();

        let error = run_standalone("cp -r source destination", temp.path(), &config, &[])
            .expect_err("a destination file cannot stand in for a source directory");

        assert_eq!(
            std::fs::read(destination.join("source/a-first.txt")).unwrap(),
            b"copied before failure"
        );
        assert!(
            error.partial_mutations.contains(&destination.join("source/a-first.txt")),
            "the completed copy must be reported: {error:?}"
        );
    }

    #[test]
    fn c31_recursive_copy_refuses_reparse_entries_without_following_them() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let source = temp.path().join("source");
        let outside = temp.path().join("outside");
        let destination = temp.path().join("destination");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(source.join("safe.txt"), b"inside").unwrap();
        std::fs::write(outside.join("secret.txt"), b"outside").unwrap();
        if !make_directory_link(&outside, &source.join("escape")) {
            eprintln!("directory link creation unavailable; skipping reparse witness");
            return;
        }

        let error = run_standalone("cp -r source destination", temp.path(), &config, &[])
            .expect_err("recursive copy must reject a reparse entry instead of following it");

        assert_eq!(error.code, FlintErrorCode::IoDenied, "{error:?}");
        assert!(!destination.join("escape/secret.txt").exists());
        assert_eq!(std::fs::read(outside.join("secret.txt")).unwrap(), b"outside");

        let clean_source = temp.path().join("clean-source");
        let source_link = temp.path().join("source-link");
        let linked_destination = temp.path().join("linked-destination");
        std::fs::create_dir(&clean_source).unwrap();
        std::fs::write(clean_source.join("inside.txt"), b"inside").unwrap();
        if !make_directory_link(&clean_source, &source_link) {
            eprintln!("directory link creation unavailable; skipping source-root reparse witness");
            return;
        }

        let error = run_standalone(
            "cp -r source-link linked-destination",
            temp.path(),
            &config,
            &[],
        )
        .expect_err("recursive copy must reject a reparse-point source root");

        assert_eq!(error.code, FlintErrorCode::IoDenied, "{error:?}");
        assert!(!linked_destination.exists());
    }

    #[test]
    fn c31_recursive_copy_rejects_destination_aliasing_back_into_source() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let source = temp.path().join("source");
        let alias = temp.path().join("alias");
        let destination = alias.join("copied");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("file.txt"), b"source").unwrap();
        if !make_directory_link(&source, &alias) {
            eprintln!("directory link creation unavailable; skipping source-overlap witness");
            return;
        }

        let error = run_standalone("cp -r source alias/copied", temp.path(), &config, &[])
            .expect_err("recursive copy cannot create its destination inside the source tree");

        assert_eq!(error.code, FlintErrorCode::IoDenied, "{error:?}");
        assert!(!destination.exists());
    }

    #[test]
    fn c31_recursive_copy_and_size_test_declare_their_actual_effects() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let cp_args = ["-r", "source", "destination"].map(str::to_string);
        let cp_plan = crate::flint::validate::validate_builtin_argv("cp", &cp_args)
            .expect("the validator and dispatcher must agree that -r is owned");
        let crate::flint::validate::ValidatedInvocation::Cp(parsed_cp) = &cp_plan else {
            panic!("recursive cp must retain its parsed plan");
        };
        assert!(parsed_cp.recursive);
        let cp_plan = builtins::C31Plan::Cp(parsed_cp.clone());
        authorize_builtin_effects_with_plan(
            "cp",
            &cp_args,
            temp.path(),
            None,
            None,
            None,
            &io,
            Some(&cp_plan),
            None,
        );

        let effects = io.declared_path_effects();
        assert_eq!(effects.len(), 3);
        assert_eq!(effects[0].kind, EffectKind::Read);
        assert_eq!(effects[0].path, temp.path().join("source"));
        assert!(effects[0].recursive);
        assert_eq!(effects[1].kind, EffectKind::Write);
        assert_eq!(effects[1].path, temp.path().join("destination"));
        assert!(!effects[1].recursive); // metadata probe
        assert_eq!(effects[2].kind, EffectKind::Write);
        assert_eq!(effects[2].path, temp.path().join("destination"));
        assert!(effects[2].recursive);

        let io = FlintIo::new(&host);
        let test_args = ["-s", "nonempty.txt"].map(str::to_string);
        let test_plan = crate::flint::validate::validate_builtin_argv("test", &test_args)
            .expect("test -s must retain its parsed file predicate");
        assert!(matches!(
            &test_plan,
            crate::flint::validate::ValidatedInvocation::Test(_)
        ));
        let test_plan = match test_plan {
            crate::flint::validate::ValidatedInvocation::Test(plan) => {
                builtins::C31Plan::Test(plan)
            }
            _ => unreachable!(),
        };
        authorize_builtin_effects_with_plan(
            "test",
            &test_args,
            temp.path(),
            None,
            None,
            None,
            &io,
            Some(&test_plan),
            None,
        );
        let effects = io.declared_path_effects();
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].kind, EffectKind::Read);
        assert_eq!(effects[0].path, temp.path().join("nonempty.txt"));
        assert!(!effects[0].recursive);

        let io = FlintIo::new(&host);
        let numeric_args = ["2", "-gt", "1", "]"].map(str::to_string);
        let numeric_plan = crate::flint::validate::validate_builtin_argv("[", &numeric_args)
            .expect("bracket numeric comparison must use test's plan");
        assert!(matches!(
            &numeric_plan,
            crate::flint::validate::ValidatedInvocation::Test(_)
        ));
        let numeric_plan = match numeric_plan {
            crate::flint::validate::ValidatedInvocation::Test(plan) => {
                builtins::C31Plan::Test(plan)
            }
            _ => unreachable!(),
        };
        authorize_builtin_effects_with_plan(
            "[",
            &numeric_args,
            temp.path(),
            None,
            None,
            None,
            &io,
            Some(&numeric_plan),
            None,
        );
        assert!(io.declared_path_effects().is_empty());
    }

    #[test]
    fn c31_test_size_propagates_a_broker_denial_instead_of_reporting_false() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("nonempty.txt"), b"x").unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let manifest = CapabilityManifest::load(&temp.path().join("config"), &io).unwrap();
        let mut cwd = temp.path().to_path_buf();
        let mut env = BTreeMap::new();
        let mut pending_exit = None;
        let mut context = BuiltinContext {
            io: &io,
            cwd: &mut cwd,
            logical_cwd: None,
            env: &mut env,
            host: &host,
            manifest: &manifest,
            pending_exit: &mut pending_exit,
        };
        let args = ["-s", "nonempty.txt"].map(str::to_string);
        let validated = builtins::C31Plan::Test(builtins::parse_test_args(&args).unwrap());

        let error = builtins::run_with_plan(
            "test",
            &args,
            &[],
            &mut context,
            Some(&validated),
        )
        .expect_err("undeclared metadata access must remain a broker denial");

        assert_eq!(error.code, FlintErrorCode::IoDenied, "{error:?}");
    }

    #[test]
    fn find_piped_into_xargs_grep_searches_every_matched_file() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let root = temp.path();
        run_standalone(
            "mkdir src; printf 'let needle = 1;\\n' > src/a.rs; \
             printf 'no match\\n' > src/b.rs; printf 'needle\\n' > src/c.txt",
            root,
            &config,
            &[],
        )
        .unwrap();

        let output =
            run_standalone("find src -name '*.rs' | xargs grep -l needle", root, &config, &[])
                .unwrap();
        assert_eq!(output.shell_exit_code, 0);
        // Only the .rs file that matches: find filters, grep decides.
        assert_eq!(output.stdout, "src/a.rs\n");
    }

    /// The find expression walker, against expectations pinned BYTE-FOR-BYTE
    /// from findutils 4.10 probes on this host (see the probe bench for the
    /// live differential). Traversal order is Flint-sorted and every case
    /// ends in `sort`, so no case depends on directory order.
    #[test]
    fn find_expression_semantics_end_to_end() {
        let temp = tempfile::tempdir().unwrap();
        // The config lives OUTSIDE the searched tree, or every `find .`
        // asserts about the harness instead of about find.
        let config_root = tempfile::tempdir().unwrap();
        let config = config_root.path().join("config");
        let root = temp.path();
        run_standalone(
            "mkdir -p vend sub/deep; \
             printf '' > x.rs; printf '' > y.toml; printf '' > sub/c.rs; \
             printf '' > sub/deep.txt; printf '' > vend/z.rs",
            root,
            &config,
            &[],
        )
        .unwrap();

        // The precedence trap: AND binds tighter, so the right OR branch has
        // NO type test -- every *.toml matches wherever it sits.
        let trap = run_standalone(
            "find . -type f -name '*.rs' -o -name '*.toml' | sort",
            root,
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(
            trap.stdout,
            "./sub/c.rs\n./vend/z.rs\n./x.rs\n./y.toml\n",
            "{:?}", trap.stdout
        );

        // Implicit print wraps the WHOLE expression when no action exists.
        let implicit = run_standalone(
            "find . -name '*.rs' -o -name '*.toml' | sort",
            root,
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(implicit.stdout, "./sub/c.rs\n./vend/z.rs\n./x.rs\n./y.toml\n");

        // The prune idiom: ./vend itself is not printed and never descended.
        let pruned = run_standalone(
            "find . -path ./vend -prune -o -type f -print | sort",
            root,
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(
            pruned.stdout,
            "./sub/c.rs\n./sub/deep.txt\n./x.rs\n./y.toml\n",
            "{}",
            pruned.stdout
        );

        // Print placement is semantics: an action in ONE branch prints only
        // where that branch is reached; the other branch selects silently.
        let positioned = run_standalone(
            "mkdir pd; touch pd/r.rs pd/t.toml; \
             find pd -type f -name '*.rs' -print -o -type f -name '*.toml' | sort",
            root,
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(positioned.stdout, "pd/r.rs\n");

        // Negation with the bang spelling, over files only. The pd/ tree
        // created above contributes its .toml file here -- which IS the
        // semantics under test.
        let negated =
            run_standalone("find . -type f ! -name '*.rs' | sort", root, &config, &[]).unwrap();
        assert_eq!(negated.stdout, "./pd/t.toml\n./sub/deep.txt\n./y.toml\n");

        // A prune reached at the START point suppresses the whole traversal
        // but still prints the start itself (implicit print; -prune is not an
        // action for that rule).
        let root_prune = run_standalone("find ./vend -prune", root, &config, &[]).unwrap();
        assert_eq!(root_prune.stdout, "./vend\n");

        // Explicit -a spelling joins like juxtaposition.
        let explicit_and = run_standalone(
            "find . -name '*.toml' -a -type f | sort",
            root,
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(explicit_and.stdout, "./pd/t.toml\n./y.toml\n");
    }

    /// `-newermt` / `-mmin` select on modification time through the SAME I/O
    /// broker boundary as `-mtime` always did. Stamps are exact seconds via
    /// `touch -t`, so the strict-inequality boundary is deterministic.
    #[test]
    fn find_time_predicates_select_through_the_broker_boundary() {
        let temp = tempfile::tempdir().unwrap();
        let config_root = tempfile::tempdir().unwrap();
        let config = config_root.path().join("config");
        let root = temp.path();
        run_standalone(
            "touch -t 202608040000 old.txt; \
             touch -t 202608041320 mid.txt; \
             touch -t 202608041321 late.txt; \
             touch fresh.txt",
            root,
            &config,
            &[],
        )
        .unwrap();

        // Date-only threshold is local midnight; strictly newer wins.
        let date_only =
            run_standalone("find . -maxdepth 1 -name '*.txt' -newermt 2026-08-04 | sort", root, &config, &[])
                .unwrap();
        assert_eq!(date_only.stdout, "./fresh.txt\n./late.txt\n./mid.txt\n");

        // Minute precision: a file stamped EXACTLY at the threshold second is
        // NOT selected. Strictly greater, on the boundary.
        let minute =
            run_standalone("find . -maxdepth 1 -name '*.txt' -newermt '2026-08-04 13:20' | sort", root, &config, &[])
                .unwrap();
        assert_eq!(minute.stdout, "./fresh.txt\n./late.txt\n");

        // Fresh files are inside a one-minute window; age floors to whole
        // minutes, so +0 excludes them (0 is not > 0).
        let mmin_fresh =
            run_standalone("find . -maxdepth 1 -name fresh.txt -mmin -1", root, &config, &[]).unwrap();
        assert_eq!(mmin_fresh.stdout, "./fresh.txt\n");
        let mmin_old =
            run_standalone("find . -maxdepth 1 -name old.txt -mmin +30", root, &config, &[]).unwrap();
        assert_eq!(mmin_old.stdout, "./old.txt\n");
    }

    /// The effect declaration reads the AUTHORITATIVE parse: `!` and group
    /// tokens must never be mistaken for traversal roots, and pruning cannot
    /// widen what was authorized.
    #[test]
    fn find_effect_declaration_follows_the_parsed_starts() {
        let temp = tempfile::tempdir().unwrap();
        let config_root = tempfile::tempdir().unwrap();
        let config = config_root.path().join("config");
        let root = temp.path();
        run_standalone("mkdir -p node_modules pkg; printf '' > pkg/a.ts; printf '' > node_modules/b.js", root, &config, &[]).unwrap();

        // The canonical exclusion idiom runs end to end: if `!`/`(` were read
        // as paths the tree grant would be nonsense; if starts were misread
        // the walk would refuse or list nothing.
        let excluded = run_standalone(
            "find . -path ./node_modules -prune -o -type f \\( -name '*.ts' -o -name '*.js' \\) -print | sort",
            root,
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(excluded.stdout, "./pkg/a.ts\n", "{}", excluded.stdout);

        // Bang form too.
        let bang = run_standalone(
            "find . -type f ! -path './node_modules/*' | sort",
            root,
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(bang.stdout, "./pkg/a.ts\n");
    }

    #[test]
    fn grep_accepts_multiple_files_and_names_only_mode() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let root = temp.path();
        run_standalone(
            "printf 'hit\\n' > a.txt; printf 'miss\\n' > b.txt",
            root,
            &config,
            &[],
        )
        .unwrap();

        // Previously an unsupported-construct error.
        let output = run_standalone("grep hit a.txt b.txt", root, &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert_eq!(output.stdout, "a.txt:hit\n");

        let listed = run_standalone("grep -rl hit .", root, &config, &[]).unwrap();
        assert!(listed.stdout.contains("./a.txt"), "got: {}", listed.stdout);
        assert!(!listed.stdout.contains("b.txt"));
    }

    #[test]
    fn grep_searches_files_far_larger_than_any_slurp_limit() {
        // The native search tool skips anything over 1 MB. Streaming means
        // there is no size at which searching stops being possible.
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let root = temp.path();
        run_standalone(
            "seq 1 200000 > big.log; printf 'the needle\\n' >> big.log",
            root,
            &config,
            &[],
        )
        .unwrap();

        let output = run_standalone("grep -n 'the needle' big.log", root, &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert_eq!(output.stdout, "200001:the needle\n");
    }

    #[test]
    fn grep_reports_a_directory_without_recursion_instead_of_finding_nothing() {
        // Fail closed: "you pointed me at a directory" is not the same answer
        // as "the pattern is absent".
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let root = temp.path();
        run_standalone(
            "mkdir src; printf 'needle\\n' > src/a.txt",
            root,
            &config,
            &[],
        )
        .unwrap();

        let output = run_standalone("grep needle src", root, &config, &[]).unwrap();
        assert_ne!(output.shell_exit_code, 0);
        assert!(
            output.stderr.contains("Is a directory"),
            "got: {}",
            output.stderr
        );
    }

    #[test]
    fn seeded_backticks_and_grep_count_run_standalone() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output = run_standalone(
            "printf 'x\\ny\\nx\\n' | grep -c x; echo `printf nested`",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert_eq!(output.stdout, "2\nnested\n");
    }

    #[test]
    fn ast_gate_denies_startup_redirection() {
        let temp=tempfile::tempdir().unwrap(); let config=temp.path().join("config");
        let error=run_standalone("echo x > 'AppData/Microsoft/Windows/Start Menu/Programs/Startup/x.cmd'",temp.path(),&config,&[]).unwrap_err();
        assert_eq!(error.code,super::super::error::FlintErrorCode::PolicyDenied);
    }

    #[test]
    fn expanded_startup_redirection_is_gated_before_io() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let error = run_standalone(
            "TARGET='AppData/Microsoft/Windows/Start Menu/Programs/Startup/x.cmd'; echo x > \"$TARGET\"",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert_eq!(error.code, super::super::error::FlintErrorCode::PolicyDenied);
    }

    #[test]
    fn manifested_external_runs_without_a_host_shell() {
        let temp=tempfile::tempdir().unwrap(); let config=temp.path().join("config");
        grant_test_programs(&config, &["git"]);
        let output=run_standalone("git --version",temp.path(),&config,&[]).unwrap();
        assert_eq!(output.shell_exit_code,0);
        assert!(output.stdout.to_ascii_lowercase().contains("git version"));
        assert_eq!(output.evidence[0].command,"git");
        assert_ne!(output.evidence[0].capability,"builtin");
    }

    #[test]
    fn external_launch_refreshes_private_shims_without_granting_agent_config_reads() {
        use crate::flint::host::{CapabilityRequest, FlintHost, FlintOutputSink, HostSpawnOutput};
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct ReadScopedHost {
            inner: StandaloneHost,
            project: std::path::PathBuf,
            launches: AtomicUsize,
        }
        impl FlintHost for ReadScopedHost {
            fn path_identity(&self, path: &Path) -> String { self.inner.path_identity(path) }
            fn normalize_path(&self, raw: &str) -> String { self.inner.normalize_path(raw) }
            fn identity_within(&self, target: &str, root: &str) -> bool {
                self.inner.identity_within(target, root)
            }
            fn authorize_runtime_read(&self, target: &str, _path: &Path) -> std::io::Result<()> {
                if self.identity_within(target, &self.path_identity(&self.project)) {
                    Ok(())
                } else {
                    Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "not an agent read folder"))
                }
            }
            fn spawn_program_streaming_verified(
                &self, _program: std::path::PathBuf, _sha256: &str, _args: Vec<String>,
                _cwd: std::path::PathBuf, _env: Vec<(String, String)>,
                _stdin: Box<dyn std::io::Read + Send>, _timeout: Option<std::time::Duration>,
                _sink: Option<std::sync::Arc<dyn FlintOutputSink>>,
                _native: &mut crate::flint::io::NativeLaunchPreparation<'_, '_>,
            ) -> Result<HostSpawnOutput, String> {
                self.launches.fetch_add(1, Ordering::SeqCst);
                Ok(HostSpawnOutput {
                    execution_security: None,
                    exit_code: Some(0), native_exit_code: Some(0),
                    stdout: "mock external invocation\n".into(), stderr: String::new(),
                })
            }
            fn authorize_egress(&self, _url: &str, _host: &str) -> Result<(), String> { Ok(()) }
            fn capability_request(&self, _request: &CapabilityRequest) {}
            fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> { self.inner.disk_space(path) }
        }

        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let config = temp.path().join("protected-config");
        std::fs::create_dir_all(&project).unwrap();
        let host = ReadScopedHost {
            inner: StandaloneHost::new(), project: project.clone(),
            launches: AtomicUsize::new(0),
        };
        let setup = FlintIo::new(&host);
        let mut manifest = CapabilityManifest::load(&config, &setup).unwrap();
        // The host records the launch without starting the program.
        let executable = project.join("approved-test-program.exe");
        std::fs::write(&executable, b"launch fixture").unwrap();
        for name in ["bun", "git"] {
            manifest.grant(name, executable.clone(), "approved-test-program", &setup).unwrap();
        }
        let command = format!("git -C '{}' log -1", project.to_string_lossy().replace('\\', "/"));
        let output = execute(&command, &project, &config, &[], &host)
            .unwrap_or_else(|error| panic!("{command} blocked before external launch: {error:?}"));
        assert_eq!(output.shell_exit_code, 0, "{command}");
        assert_eq!(host.launches.load(Ordering::SeqCst), 1);
        #[cfg(windows)]
        let shim = config.join("flint-bin").join("bun.cmd");
        #[cfg(windows)]
        assert!(shim.is_file(), "the launch must refresh the private shim");
        // Internal maintenance is not a user grant: the very same target must
        // still be denied to an ordinary built-in read.
        #[cfg(windows)]
        {
            let error = execute(
                &format!("cat '{}'", shim.to_string_lossy().replace('\\', "/")),
                &project, &config, &[], &host,
            ).expect_err("an agent cannot read Code Dweller's private runtime shims");
            assert!(error.message.contains("Flint read scope denied"), "{error:?}");

            // An MSYS `/c/...` target must resolve to C:, NOT the current
            // drive's `E:\c\...`. That does not grant access to the home
            // folder: the same read-scope gate still rejects it.
            let error = execute(
                "cat /c/Users/alice/.codex-chatgpt-web/config.json",
                &project, &config, &[], &host,
            ).expect_err("drive-alias interpretation must not bypass read scope");
            assert!(error.message.contains("Flint read scope denied"), "{error:?}");
            assert!(error.message.contains(r"C:\Users\alice\.codex-chatgpt-web\config.json"), "{error:?}");
        }
    }

    #[test]
    fn manifested_cargo_reaches_its_brokered_rustc_child() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        grant_test_programs(&config, &["cargo", "rustc"]);
        let command = concat!(
            "mkdir src; ",
            "printf '%s\\n' '[package]' 'name = \"flint_probe\"' 'version = \"0.1.0\"' ",
            "'edition = \"2021\"' > Cargo.toml; ",
            "printf '%s\\n' 'pub fn answer() -> u32 { 42 }' > src/lib.rs; ",
            "cargo check"
        );
        let output = run_standalone(command, temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0, "{}", output.stderr);
        let host = StandaloneHost::new();
        let verify_io = FlintIo::new(&host);
        let target = temp.path().join("target");
        verify_io.authorize_path(EffectKind::Read, &target);
        assert!(verify_io.metadata(&target).unwrap().is_dir());
        assert_eq!(output.evidence.last().unwrap().command, "cargo");
    }

    #[test]
    fn glob_expands_only_when_unquoted() {
        let temp=tempfile::tempdir().unwrap(); let config=temp.path().join("config");
        let output=run_standalone("touch a.txt b.rs; echo *.txt; echo \"*.txt\"",temp.path(),&config,&[]).unwrap();
        assert_eq!(output.stdout,"a.txt\n*.txt\n");
    }

    #[cfg(windows)]
    #[test]
    fn glob_after_cd_does_not_read_process_working_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("flint_lsp");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("symbols.rs"), "pub fn symbol() {}\n").unwrap();
        let command = format!(
            "cd '{}' && grep -n symbol *.rs | head -5",
            root.to_string_lossy().replace('\\', "/")
        );
        let output = run_standalone(&command, temp.path(), &temp.path().join("config"), &[])
            .unwrap();
        assert_eq!(output.shell_exit_code, 0, "{}", output.stderr);
        assert!(output.stdout.contains("1:pub fn symbol()"), "{}", output.stdout);
    }

    #[test]
    fn dos_file_verbs_alias_coreutils() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output = run_standalone(
            "printf 'hi\\n' > a.txt; md sub; copy a.txt sub/b.txt; move sub/b.txt sub/c.txt; \
             cat sub/c.txt; del a.txt; test -e a.txt || echo removed; dir sub",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.shell_exit_code, 0, "{}", output.stderr);
        assert!(output.stdout.contains("hi"), "copy+move preserved content: {}", output.stdout);
        assert!(output.stdout.contains("removed"), "del removed the file: {}", output.stdout);
        assert!(output.stdout.contains("c.txt"), "dir listed the moved file: {}", output.stdout);
    }

    #[test]
    fn dos_move_is_effect_gated_identically_to_mv() {
        // This is a missing relative destination INSIDE a disposable
        // Standalone workspace, not an actual protected startup directory.
        // The alias must preserve the same nonzero result and file effects.
        let target = "AppData/Microsoft/Windows/Start Menu/Programs/Startup/x.cmd";
        let run = |verb: &str| {
            let temp = tempfile::tempdir().unwrap();
            let config = temp.path().join("config");
            let output=run_standalone(
                &format!("printf x > a.txt; {verb} a.txt '{target}'"),
                temp.path(),&config,&[],
            ).unwrap();
            assert_eq!(output.shell_exit_code,1);
            assert_eq!(std::fs::read(temp.path().join("a.txt")).unwrap(),b"x");
            assert!(!temp.path().join(target).exists());
            (output.shell_exit_code,output.stderr)
        };
        assert_eq!(run("mv"),run("move"),"aliases must preserve failure and effects");
    }

    #[test]
    fn dos_findstr_aliases_grep() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        // The observed shape: /I (ignore case) + /N (line numbers) — the shim
        // must honour both, matching case-insensitively and prefixing line nums.
        let output = run_standalone(
            "printf 'Alpha\\nBETA\\n' > f.txt; findstr /I /N beta f.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.shell_exit_code, 0, "{}", output.stderr);
        assert_eq!(output.stdout, "2:BETA\n", "case-insensitive + numbered: {:?}", output.stdout);
    }

    #[test]
    fn findstr_flag_translation_maps_only_faithful_flags() {
        use super::super::builtins::findstr_to_grep_args;
        let mapped = findstr_to_grep_args(&[
            "/i".to_string(),
            "/N".to_string(),
            "/S".to_string(),
            "beta".to_string(),
        ]);
        // /I and /N map; /S is left untranslated (no honest grep equivalent).
        assert_eq!(mapped, vec!["-i", "-n", "/S", "beta"]);
    }

    #[test]
    fn core_userland_options_do_not_become_file_operands() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let head = run_standalone(
            "printf '%s\\n' c a b | sort | head -n 2",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(head.stdout, "a\nb\n");

        let sed = run_standalone(
            "printf '%s\\n' first second | sed -n '2p'",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(sed.stdout, "second\n");

        let awk = run_standalone(
            "printf '%s\\n' a,b c,d | awk -F, '{print $2}'",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(awk.stdout, "b\nd\n");
    }

    #[test]
    fn pipeline_members_have_isolated_shell_state() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output = run_standalone(
            "printf x | cd ..; pwd",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.stdout.trim(), temp.path().to_string_lossy());
        assert_eq!(output.evidence[0].pipeline_id, output.evidence[1].pipeline_id);
        assert_ne!(output.evidence[0].node_id, output.evidence[1].node_id);
    }

    #[test]
    fn c22_pipeline_state_and_stream_matrix() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let root = temp.path().to_string_lossy().into_owned();
        let cases: Vec<(&str, &str, String, i32, String)> = vec![
            ("stdin/stdout", "printf x | cat", "x".into(), 0, "".into()),
            ("three stages", "printf x | cat | cat", "x".into(), 0, "".into()),
            ("last stage succeeds", "false | true", "".into(), 0, "".into()),
            ("last stage fails", "true | false", "".into(), 1, "".into()),
            ("negate success", "! true", "".into(), 1, "".into()),
            ("negate failure", "! false", "".into(), 0, "".into()),
            ("negate final pipeline status", "! false | true", "".into(), 1, "".into()),
            ("status after success pipeline", "false | true; echo $?", "0\n".into(), 0, "".into()),
            ("status after failing pipeline", "true | false; echo $?", "1\n".into(), 0, "".into()),
            (
                "status after prior failure",
                "false; printf '%s' \"$?\" | printf '%s' \"$?\"; echo; echo $?",
                "1\n0\n".into(),
                0,
                "".into(),
            ),
            ("pipeline under and", "false | true && echo yes", "yes\n".into(), 0, "".into()),
            ("failed pipeline under and", "true | false && echo no", "".into(), 1, "".into()),
            ("successful pipeline under or", "false | true || echo no", "".into(), 0, "".into()),
            ("failed pipeline under or", "true | false || echo yes", "yes\n".into(), 0, "".into()),
            (
                "stage assignments do not reach siblings or parent",
                "X=outer; X=inner | echo \"$X\"; echo \"$X\"",
                "outer\nouter\n".into(),
                0,
                "".into(),
            ),
            (
                "last-stage assignment does not reach parent",
                "X=outer; printf x | X=inner; echo \"$X\"",
                "outer\n".into(),
                0,
                "".into(),
            ),
            (
                "first-stage assignment does not reach parent",
                "X=outer; X=inner | cat; echo \"$X\"",
                "outer\n".into(),
                0,
                "".into(),
            ),
            (
                "braced expansion assignment stays stage-local",
                "X=; printf '%s' \"${X:=inner}\" | echo \"$X\"; echo \"$X\"",
                "\n\n".into(),
                0,
                "".into(),
            ),
            (
                "single-stage cwd persists",
                "mkdir -p sub; cd sub; touch single-stage-marker",
                "".into(),
                0,
                "".into(),
            ),
            (
                "pipeline cwd is isolated and parent remains unchanged",
                "mkdir -p sub; cd sub | pwd; pwd",
                format!("{root}\n{root}\n"),
                0,
                "".into(),
            ),
            ("pwd output flows through cat", "pwd | cat", format!("{root}\n"), 0, "".into()),
            (
                "stderr is aggregated and never becomes pipeline stdin",
                "cat missing-a | cat missing-b | cat; echo $?",
                "0\n".into(),
                0,
                "cat: missing-a: No such file or directory\ncat: missing-b: No such file or directory\n".into(),
            ),
            (
                "pipeline member sees prior completed status",
                "false; printf '%s' \"$?\" | printf '%s' \"$?\"; echo",
                "1\n".into(),
                0,
                "".into(),
            ),
            (
                "command substitution contains a pipeline",
                "echo \"$(printf x | cat)\"",
                "x\n".into(),
                0,
                "".into(),
            ),
            (
                "pipeline after completed pipeline reaches substitution",
                "false | true; echo \"$(echo $?)\"",
                "0\n".into(),
                0,
                "".into(),
            ),
            (
                "substitution status inside a pipeline member",
                "false; printf '%s|%s\\n' \"$(true)\" \"$?\" | cat; echo $?",
                "|0\n0\n".into(),
                0,
                "".into(),
            ),
            (
                "nested pipeline status reaches later expansion",
                "false; printf '%s|%s\\n' \"$(printf x | false)\" \"$?\"",
                "|1\n".into(),
                0,
                "".into(),
            ),
        ];

        let mut mismatches = Vec::new();
        for (name, command, expected_stdout, expected_status, expected_stderr) in cases {
            match run_standalone(command, temp.path(), &config, &[]) {
                Ok(output)
                    if output.stdout == expected_stdout
                        && output.stderr == expected_stderr
                        && output.shell_exit_code == expected_status => {}
                Ok(output) => mismatches.push(format!(
                    "{name} ({command:?}): status={}, stdout={:?}, stderr={:?}; expected status={expected_status}, stdout={expected_stdout:?}, stderr={expected_stderr:?}",
                    output.shell_exit_code, output.stdout, output.stderr
                )),
                Err(error) => mismatches.push(format!("{name} ({command:?}): {error:?}")),
            }
        }
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
        assert!(temp.path().join("sub/single-stage-marker").exists());
    }

    #[test]
    fn c22_pipeline_errors_and_request_limits_propagate() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        let runtime_error = run_standalone(
            "cat < missing-input.txt | cat; echo SHOULD_NOT_RUN",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert_eq!(runtime_error.code, FlintErrorCode::ExecutionFailed);
        assert!(runtime_error.io_failure.is_some());

        let refusal = run_standalone(
            "rg --version | cat; echo SHOULD_NOT_RUN",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert!(matches!(
            refusal.code,
            FlintErrorCode::CapabilityRequired | FlintErrorCode::CapabilityUnknown
        ));

        const REQUEST_OUTPUT_LIMIT: u64 = 64 * 1024 * 1024;
        let large_output = temp.path().join("pipeline-output-limit.bin");
        std::fs::File::create(&large_output)
            .unwrap()
            .set_len(REQUEST_OUTPUT_LIMIT)
            .unwrap();
        let output_limit = run_standalone(
            "cat pipeline-output-limit.bin | cat",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert_eq!(output_limit.code, FlintErrorCode::ExecutionFailed);
        assert!(output_limit.message.contains("combined observed output limit exceeded"));
    }

    #[test]
    fn ordered_descriptor_redirections_match_shell_fd_semantics() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        grant_test_programs(&config, &["python"]);
        let producer = "python -c 'import sys;sys.stdout.buffer.write(b\"out\\n\");sys.stderr.buffer.write(b\"err\\n\")'";

        let merged = run_standalone(
            &format!("{producer} > merged.txt 2>&1"),
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert!(merged.stdout.is_empty());
        assert!(merged.stderr.is_empty());
        let host = StandaloneHost::new();
        let verify_io = FlintIo::new(&host);
        let merged_path = temp.path().join("merged.txt");
        verify_io.authorize_path(EffectKind::Read, &merged_path);
        assert_eq!(verify_io.read_to_string(&merged_path).unwrap(), "out\nerr\n");

        let split = run_standalone(
            &format!("{producer} 2>&1 > stdout.txt"),
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(split.stdout, "err\n");
        assert!(split.stderr.is_empty());
        let stdout_path = temp.path().join("stdout.txt");
        verify_io.authorize_path(EffectKind::Read, &stdout_path);
        assert_eq!(verify_io.read_to_string(&stdout_path).unwrap(), "out\n");

        run_standalone(
            &format!("{producer} 2>> stderr.txt; {producer} 2>> stderr.txt"),
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        let stderr_path = temp.path().join("stderr.txt");
        verify_io.authorize_path(EffectKind::Read, &stderr_path);
        assert_eq!(verify_io.read_to_string(&stderr_path).unwrap(), "err\nerr\n");
    }

    #[test]
    fn virtual_dev_endpoints_never_touch_the_host_filesystem() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output = run_standalone(
            "printf hidden > /dev/null; printf '%s\\n' kept; printf '%s\\n' piped | cat /dev/stdin; cat /dev/null",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.stdout, "kept\npiped\n");

        grant_test_programs(&config, &["python"]);
        let stderr = run_standalone(
            "python -c 'import sys;sys.stderr.buffer.write(b\"hidden\\n\")' 2> /dev/null",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert!(stderr.stderr.is_empty());
    }

    /// A denied `cd` still aborts; a merely absent one does not.
    ///
    /// FLINT-CD-002's repair turns an ordinary `cd` failure into a command
    /// failure a script can branch around. The whole risk of that repair is
    /// that it also downgrades a REFUSAL — and a confinement decision a script
    /// can catch with `||` is not a confinement decision.
    ///
    /// So the two are asserted against each other through the same function:
    /// same directory, same call, differing only in what was authorized.
    #[test]
    fn a_denied_cd_aborts_while_a_missing_one_is_a_command_failure() {
        use crate::flint::error::FlintErrorCode;

        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("good");
        std::fs::create_dir(&target).unwrap();
        let host = StandaloneHost::new();
        let config = temp.path().join("manifest-config");

        // Every case starts from the same cwd so "did it move?" is answerable.
        let start = temp.path().to_path_buf();

        // 1. Read denied. `metadata` answers IoDenied, and that must NOT be
        //    laundered into "No such file or directory" — the target is right
        //    there. This is the case the repair could plausibly have broken.
        {
            let io = FlintIo::new(&host);
            let manifest = CapabilityManifest::load(&config, &io).unwrap();
            let mut cwd = start.clone();
            let mut env = BTreeMap::new();
            let mut pending_exit = None;
            let mut context = BuiltinContext {
                io: &io, cwd: &mut cwd, logical_cwd: None, env: &mut env, host: &host,
                manifest: &manifest, pending_exit: &mut pending_exit,
            };
            let error = builtins::run("cd", &["good".to_string()], &[], &mut context)
                .expect_err("an unauthorized read of the target must abort, not report a miss");
            assert_eq!(
                error.code,
                FlintErrorCode::IoDenied,
                "a read denial must stay a denial: {}",
                error.message
            );
            assert_eq!(cwd, start, "a denied cd must not move the cwd");
        }

        // 2. Read authorized, Cwd NOT. The directory is readable and real; only
        //    ENTERING it is unauthorized. Still fatal — declaring a read of a
        //    directory has never authorized entering it.
        {
            let io = FlintIo::new(&host);
            io.authorize_path(EffectKind::Read, &target);
            let manifest = CapabilityManifest::load(&config, &io).unwrap();
            let mut cwd = start.clone();
            let mut env = BTreeMap::new();
            let mut pending_exit = None;
            let mut context = BuiltinContext {
                io: &io, cwd: &mut cwd, logical_cwd: None, env: &mut env, host: &host,
                manifest: &manifest, pending_exit: &mut pending_exit,
            };
            let error = builtins::run("cd", &["good".to_string()], &[], &mut context)
                .expect_err("an unauthorized Cwd transition must abort");
            assert_eq!(error.code, FlintErrorCode::IoDenied, "{}", error.message);
            assert_eq!(cwd, start, "a denied cd must not move the cwd");
        }

        // 3. Fully authorized, target absent. NOW it is an ordinary command
        //    failure: diagnostic, non-zero status, cwd untouched, no error.
        {
            let io = FlintIo::new(&host);
            io.authorize_path(EffectKind::Read, &start.join("nope"));
            io.authorize_path(EffectKind::Cwd, &start.join("nope"));
            let manifest = CapabilityManifest::load(&config, &io).unwrap();
            let mut cwd = start.clone();
            let mut env = BTreeMap::new();
            let mut pending_exit = None;
            let mut context = BuiltinContext {
                io: &io, cwd: &mut cwd, logical_cwd: None, env: &mut env, host: &host,
                manifest: &manifest, pending_exit: &mut pending_exit,
            };
            let result = builtins::run("cd", &["nope".to_string()], &[], &mut context)
                .expect("a missing target is a command failure, not a Flint error")
                .expect("cd produces a result");
            assert_eq!(result.status, 1);
            assert_eq!(
                String::from_utf8_lossy(&result.stderr),
                "cd: nope: No such file or directory\n"
            );
            assert!(result.stdout.is_empty());
            assert_eq!(cwd, start, "a failed cd must leave the cwd exactly as it was");
            assert!(
                !env.contains_key("PWD"),
                "a failed cd must not write PWD either — the transition did not happen"
            );
        }
    }

    /// A failed `cd` leaves the cwd it did not change.
    ///
    /// Not "unchanged from the process start" — unchanged from wherever the
    /// script had already moved to. The bug this guards against is a partial
    /// transition: resolving or authorizing far enough to write `cwd`, then
    /// failing, which would silently relocate every later relative path in the
    /// script. `after` landing in `good` is the proof, and it is observed
    /// through WHERE THE FILE IS rather than through `pwd`, whose output can
    /// never agree between two sandboxes rooted in different temp directories.
    #[test]
    fn a_failed_cd_does_not_move_the_directory_a_previous_cd_set() {
        let temp = tempfile::tempdir().unwrap();
        let cfgroot = tempfile::tempdir().unwrap();
        let config = cfgroot.path().join("config");

        let out = run_standalone(
            "mkdir good; cd good; cd missing 2>/dev/null; touch after",
            temp.path(),
            &config,
            &[],
        )
        .expect("a failed cd must not abort the run");
        assert_eq!(out.shell_exit_code, 0, "the trailing touch decides the status");
        assert!(
            temp.path().join("good/after").is_file(),
            "`after` must land in `good`: the failed cd changed nothing"
        );
        assert!(
            !temp.path().join("after").exists(),
            "`after` must NOT land in the original cwd — that would mean the failed \
             cd reset the directory"
        );

        // The other half: with no prior cd, the original cwd is what survives.
        let temp2 = tempfile::tempdir().unwrap();
        run_standalone("cd missing 2>/dev/null; touch after", temp2.path(), &config, &[])
            .expect("a failed cd must not abort the run");
        assert!(temp2.path().join("after").is_file());

        // And a failure is not a one-way door: the next cd still works.
        let temp3 = tempfile::tempdir().unwrap();
        run_standalone(
            "mkdir -p a/b; cd a; cd missing 2>/dev/null; cd b; touch deep",
            temp3.path(),
            &config,
            &[],
        )
        .expect("a failed cd must not abort the run");
        assert!(
            temp3.path().join("a/b/deep").is_file(),
            "a failed cd must leave the shell able to cd again"
        );
    }

    /// FLINT-CD-003. An inaccessible directory says so, and is not called absent.
    ///
    /// The state this needs cannot be built in the fixture language — it takes
    /// an ACL, and `icacls` is not a Flint builtin — so this is the witness
    /// that replaces a differential fixture, not a convenience.
    ///
    /// REPRODUCTION (Windows):
    ///   mkdir locked
    ///   icacls locked /deny "%USERNAME%:(OI)(CI)(RX)"
    ///   cd locked
    ///     reference:  cd: locked: Permission denied      exit 1
    ///     flint, before this repair:
    ///                 cd: locked: No such file or directory   exit 1
    ///   icacls locked /remove:d "%USERNAME%"
    ///
    /// The denial is VERIFIED before anything is asserted: running elevated, or
    /// on a filesystem that ignores ACLs, leaves the directory readable and the
    /// test would otherwise pass while proving nothing. In that case it says so
    /// and returns, rather than reporting a green it did not earn.
    #[cfg(windows)]
    #[test]
    fn an_inaccessible_directory_is_refused_as_denied_not_as_missing() {
        let temp = tempfile::tempdir().unwrap();
        let locked = temp.path().join("locked");
        std::fs::create_dir(&locked).unwrap();

        let Some(user) = std::env::var("USERNAME").ok().filter(|u| !u.is_empty()) else {
            println!("SKIP: no USERNAME to build an ACL from");
            return;
        };
        let icacls = |args: Vec<String>| {
            let mut command = std::process::Command::new("icacls");
            crate::windows_spawn::mark_no_window(&mut command);
            command.args(args).output().ok()
        };
        let denied = icacls(vec![
            locked.to_string_lossy().to_string(),
            "/deny".to_string(),
            format!("{user}:(OI)(CI)(RX)"),
        ]);
        // Always restore, whatever happens below, or the tempdir cannot be
        // cleaned up.
        let restore = || {
            icacls(vec![
                locked.to_string_lossy().to_string(),
                "/remove:d".to_string(),
                user.clone(),
            ]);
        };
        if denied.is_none_or(|out| !out.status.success()) {
            restore();
            println!("SKIP: icacls could not apply the deny rule");
            return;
        }
        // The gate: if the OS still lets us OPEN it, the state under test does
        // not exist and there is nothing to assert.
        //
        // Deliberately not `fs::metadata`: Windows answers a directory's
        // attributes from its parent, so the stat succeeds on a denied
        // directory and only opening a handle is refused. Gating on the stat
        // skipped this test while the very state it tests was in place — and a
        // skip that reports itself is still a skip.
        if std::fs::canonicalize(&locked).is_ok() {
            restore();
            println!("SKIP: the deny rule did not take effect (elevated, or an ACL-less volume)");
            return;
        }

        let cfgroot = tempfile::tempdir().unwrap();
        let config = cfgroot.path().join("config");
        let outcome = run_standalone("cd locked; touch after", temp.path(), &config, &[]);
        restore();

        let outcome = outcome.expect("an inaccessible directory is a command failure, not a fatal");
        assert_eq!(
            outcome.stderr, "cd: locked: Permission denied\n",
            "the reference says Permission denied; reporting it as missing is FLINT-CD-003"
        );
        assert!(
            temp.path().join("after").is_file(),
            "the run continues and the cwd is unchanged, so `after` lands beside `locked`"
        );
    }

    /// ROADMAP CENSUS. What current Flint genuinely refuses, at the boundary
    /// dispatch actually sees.
    ///
    /// Deliberately NOT the frozen Rev 3 census, and it writes its own artifact.
    /// The frozen extractor keeps redirect operators in argv, so
    /// `sed -n '1,60p' f 2>/dev/null` presents as three operands and is scored
    /// as a multi-file refusal -- while the executor strips redirects before
    /// dispatch and runs it. That conservatism is correct for a RULER and wrong
    /// for a ROADMAP: ranking future work by it would send effort at a
    /// measurement artifact.
    ///
    /// So this normalises the way the executor does -- drop redirect operators
    /// and their targets -- and then asks the SAME authoritative validator.
    /// Nothing is executed.
    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn roadmap_census_of_what_flint_refuses() {
        use crate::flint::validate::validate_builtin_argv;

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Shape {
            tool: String,
            argv: Vec<String>,
            weight: u64,
            piped: bool,
        }
        #[derive(Deserialize)]
        struct Observed {
            shapes: Vec<Shape>,
        }

        let observed: Observed = serde_json::from_str(include_str!(
            "../../flint-oracle/observed-argv-v1.json"
        ))
        .unwrap();

        /// Whether a word is a redirect operator the shell consumes.
        fn is_redirect_operator(word: &str) -> bool {
            let body = word.trim_start_matches(|c: char| c.is_ascii_digit());
            matches!(body, ">" | ">>" | "<" | "<<" | "<<<" | "&>" | ">&" | "<&")
                || (body.starts_with(">&") || body.starts_with("<&"))
                    && body[2..].chars().all(|c| c.is_ascii_digit())
        }
        /// Whether a word is a redirect with its target attached (`2>/dev/null`).
        fn is_attached_redirect(word: &str) -> bool {
            let body = word.trim_start_matches(|c: char| c.is_ascii_digit());
            (body.starts_with(">>") && body.len() > 2)
                || (body.starts_with('>') && !body.starts_with(">>") && body.len() > 1
                    && !body.starts_with(">&"))
                || (body.starts_with('<') && body.len() > 1 && !body.starts_with("<<"))
        }

        /// argv as dispatch receives it: redirects and their targets removed,
        /// and find's escaped group parens reduced. The corpus records SOURCE
        /// TEXT, so `find . \( -name x \)` kept its shell escapes -- but no
        /// process ever received a `\(` word: both the reference shell and
        /// Flint's lexer reduce it to `(` before argv exists. Only find gets
        /// this treatment because only there are bare paren words STRUCTURE;
        /// the same two characters inside a grep or sed word are pattern data
        /// whose backslashes may have lived inside quotes, and reducing them
        /// would fabricate refusals (a quote-blind reduction measurably
        /// corrupted seven grep/sed rows before it was narrowed). The frozen
        /// ruler keeps the escaped words untouched by design.
        fn dispatch_argv(argv: &[String]) -> Vec<String> {
            const OPEN: &str = r"\(";
            const CLOSE: &str = r"\)";
            let mut out: Vec<String> = Vec::new();
            let mut skip_target = false;
            for word in argv {
                if skip_target {
                    skip_target = false;
                    continue;
                }
                if is_redirect_operator(word) {
                    skip_target = true;
                    continue;
                }
                if is_attached_redirect(word) {
                    continue;
                }
                if word.as_str() == OPEN {
                    out.push("(".to_string());
                } else if word.as_str() == CLOSE {
                    out.push(")".to_string());
                } else {
                    out.push(word.clone());
                }
            }
            out
        }

        /// The corpus sanitizer's truncation marker.
        const ELLIPSIS: char = '\u{2026}';

        let mut rows = Vec::new();
        let (mut accepted, mut refused) = (0u64, 0u64);
        for shape in &observed.shapes {
            let normalized = dispatch_argv(&shape.argv);
            let frozen = validate_builtin_argv(&shape.tool, &shape.argv);
            let roadmap = validate_builtin_argv(&shape.tool, &normalized);
            let (verdict, reason) = match &roadmap {
                Ok(_) => ("ACCEPTED", String::new()),
                Err(error) => ("REFUSED", error.message.clone()),
            };
            if roadmap.is_ok() {
                accepted += shape.weight;
            } else {
                refused += shape.weight;
            }
            // A word ending in U+2026 was TRUNCATED by the corpus sanitizer:
            // 95 of the 96 ellipsis-bearing words in the corpus end with it.
            // A refusal caused by that truncation is a MEASUREMENT ARTIFACT,
            // not agent demand -- nobody typed an ellipsis as a flag value.
            //
            // Derived, not assumed: the truncated word is replaced by a benign
            // placeholder and the argv re-validated. If it then validates, the
            // truncation was the cause. A row that stays refused was refused
            // for a real reason and keeps it -- `grep -q pattern file...` is
            // refused for `-q`, which is genuine demand.
            //
            // Several placeholders are tried because a truncated word can sit
            // in different positions -- a flag's numeric count, a pattern, a
            // path -- and no single value is valid in all of them. The question
            // is whether ANY intact value would have been serviceable; if none
            // is, the refusal is about the form and stays.
            let truncation_artifact = roadmap.is_err()
                && normalized.iter().any(|w| w.ends_with(ELLIPSIS))
                && (["1", "placeholder", "f.txt"].iter().any(|fill| {
                    let repaired: Vec<String> = normalized
                        .iter()
                        .map(|w| if w.ends_with(ELLIPSIS) { (*fill).to_string() } else { w.clone() })
                        .collect();
                    validate_builtin_argv(&shape.tool, &repaired).is_ok()
                // A truncation in FLAG position has no replacement value --
                // the flag name itself was cut off. Deleting the stub is the
                // only faithful repair there: if the rest then validates, the
                // refusal was the marker, not demand for some unknown flag.
                // Operand-position ellipses keep the replacement-only rule:
                // `grep -q pattern file...` is genuine multi-operand demand,
                // and deleting the operand would hide exactly that.
                }) || normalized.iter().any(|w| w.ends_with(ELLIPSIS) && w.starts_with('-')
                    && {
                        let repaired: Vec<String> = normalized
                            .iter()
                            .filter(|w| !w.ends_with(ELLIPSIS))
                            .cloned()
                            .collect();
                        validate_builtin_argv(&shape.tool, &repaired).is_ok()
                    }));
            rows.push(serde_json::json!({
                "tool": shape.tool,
                "argv": shape.argv,
                "dispatchArgv": normalized,
                "truncationArtifact": truncation_artifact,
                "weight": shape.weight,
                "piped": shape.piped,
                "verdict": verdict,
                "reason": reason,
                // The frozen census's answer, so the two can be compared without
                // either being adjusted to the other.
                "frozenVerdict": if frozen.is_ok() { "ACCEPTED" } else { "REFUSED" },
                "redirectNormalized": normalized.len() != shape.argv.len(),
            }));
        }

        let out = serde_json::json!({
            "note": "Roadmap census. Same authoritative validator as the frozen census, but \
                     over argv with redirect operators removed the way the executor removes \
                     them before dispatch. Nothing is executed. This ranks future capability \
                     work; the frozen Rev 3 census remains the ruler and is untouched.",
            "distinctShapes": rows.len(),
            "acceptedWeight": accepted,
            "refusedWeight": refused,
            "rows": rows,
        });
        verify_or_regenerate_oracle_json(
            "roadmap-census-v1.json",
            &out,
            OracleJsonFormat::Compact,
        );
        println!("roadmap census: accepted {accepted}, refused {refused}");
    }

    /// G-CONTEXT capability-boundary check.
    ///
    /// An invocation is implementation demand for a capability only if
    /// implementing that capability satisfies the WHOLE invocation. So each
    /// context-refused row has its context options VIRTUALLY SATISFIED — removed
    /// — and the remainder is put back to the authoritative validator. What is
    /// still refused was never context demand.
    ///
    /// Nothing is executed.
    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn g_context_capability_boundary() {
        use crate::flint::validate::validate_builtin_argv;

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Shape {
            tool: String,
            argv: Vec<String>,
            weight: u64,
        }
        #[derive(Deserialize)]
        struct Observed {
            shapes: Vec<Shape>,
        }
        let observed: Observed = serde_json::from_str(include_str!(
            "../../flint-oracle/observed-argv-v1.json"
        ))
        .unwrap();

        /// Context options, in every spelling.
        ///
        /// Returns the argv with them removed, and whether any were present.
        /// A bare `-A` consumes the following word as its count; `-A3` carries
        /// it; a cluster like `-nA3` carries both a supported letter and the
        /// context option, so the letters are stripped rather than the word.
        fn strip_context(argv: &[String]) -> (Vec<String>, bool, Vec<String>) {
            let mut out = Vec::new();
            let mut found = Vec::new();
            let mut drop_next = false;
            for word in argv {
                if drop_next {
                    drop_next = false;
                    continue;
                }
                if let Some(rest) = word.strip_prefix("--") {
                    let name = rest.split('=').next().unwrap_or(rest);
                    if matches!(name, "after-context" | "before-context" | "context") {
                        found.push(word.clone());
                        if !rest.contains('=') {
                            drop_next = true;
                        }
                        continue;
                    }
                    out.push(word.clone());
                    continue;
                }
                if word.starts_with('-') && word.len() > 1 {
                    let body = &word[1..];
                    if body.chars().any(|c| matches!(c, 'A' | 'B' | 'C')) {
                        found.push(word.clone());
                        // Keep every letter that is not a context option; drop
                        // the digits that belong to one.
                        let kept: String = {
                            let mut keep = String::new();
                            let mut skipping_digits = false;
                            for ch in body.chars() {
                                if matches!(ch, 'A' | 'B' | 'C') {
                                    skipping_digits = true;
                                    continue;
                                }
                                if ch.is_ascii_digit() && skipping_digits {
                                    continue;
                                }
                                skipping_digits = false;
                                keep.push(ch);
                            }
                            keep
                        };
                        // No digits rode along, so the count is the next word.
                        if !body.chars().any(|c| c.is_ascii_digit()) {
                            drop_next = true;
                        }
                        if !kept.is_empty() {
                            out.push(format!("-{kept}"));
                        }
                        continue;
                    }
                }
                out.push(word.clone());
            }
            let present = !found.is_empty();
            (out, present, found)
        }

        fn is_redirect(word: &str) -> bool {
            let body = word.trim_start_matches(|c: char| c.is_ascii_digit());
            matches!(body, ">" | ">>" | "<" | "&>" | ">&" | "<&")
                || ((body.starts_with('>') || body.starts_with('<')) && body.len() > 1)
        }
        fn dispatch_argv(argv: &[String]) -> Vec<String> {
            let mut out = Vec::new();
            let mut skip = false;
            for w in argv {
                if skip {
                    skip = false;
                    continue;
                }
                if matches!(w.trim_start_matches(|c: char| c.is_ascii_digit()), ">" | ">>" | "<" | "&>" | ">&" | "<&") {
                    skip = true;
                    continue;
                }
                if is_redirect(w) {
                    continue;
                }
                out.push(w.clone());
            }
            out
        }

        let (mut only, mut composite, mut unknown) = (0u64, 0u64, 0u64);
        let (mut only_n, mut composite_n) = (0usize, 0usize);
        let mut spellings: BTreeMap<String, u64> = BTreeMap::new();
        let mut co_options: BTreeMap<String, u64> = BTreeMap::new();
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        let mut composite_reasons: BTreeMap<String, u64> = BTreeMap::new();
        let mut rows = Vec::new();
        let mut total_context = 0u64;

        for shape in &observed.shapes {
            if shape.tool != "grep" {
                continue;
            }
            let argv = dispatch_argv(&shape.argv);
            if validate_builtin_argv("grep", &argv).is_ok() {
                continue;
            }
            let (without, present, found) = strip_context(&argv);
            if !present {
                continue;
            }
            total_context += shape.weight;
            for f in &found {
                // Normalise the spelling for the syntax census.
                let spelling = if f.starts_with("--") {
                    let name = f.split('=').next().unwrap_or(f);
                    format!("{name}{}", if f.contains('=') { "=N" } else { " N" })
                } else if f.chars().any(|c| c.is_ascii_digit()) {
                    let letter = f.chars().find(|c| matches!(c, 'A' | 'B' | 'C')).unwrap();
                    let others: String = f[1..].chars().filter(|c| c.is_ascii_alphabetic() && !matches!(c, 'A' | 'B' | 'C')).collect();
                    if others.is_empty() { format!("-{letter}N") } else { format!("-{others}{letter}N (cluster)") }
                } else {
                    let letter = f.chars().find(|c| matches!(c, 'A' | 'B' | 'C')).unwrap();
                    let others: String = f[1..].chars().filter(|c| c.is_ascii_alphabetic() && !matches!(c, 'A' | 'B' | 'C')).collect();
                    if others.is_empty() { format!("-{letter} N") } else { format!("-{others}{letter} N (cluster)") }
                };
                *spellings.entry(spelling).or_default() += shape.weight;
                // The numeric value actually asked for.
                let digits: String = f.chars().filter(|c| c.is_ascii_digit()).collect();
                if !digits.is_empty() {
                    *counts.entry(digits).or_default() += shape.weight;
                }
            }
            match validate_builtin_argv("grep", &without) {
                Ok(_) => {
                    only += shape.weight;
                    only_n += 1;
                    for w in &without {
                        if w.starts_with('-') && w.len() > 1 {
                            *co_options.entry(w.clone()).or_default() += shape.weight;
                        }
                    }
                    let operands = without.iter().filter(|w| !w.starts_with('-')).count();
                    *co_options
                        .entry(format!("<{} non-flag words>", operands))
                        .or_default() += shape.weight;
                    rows.push(("CONTEXT-ONLY", shape.weight, argv.join(" ")));
                }
                Err(error) => {
                    composite += shape.weight;
                    composite_n += 1;
                    let reason = error
                        .message
                        .replace("Flint does not support ", "")
                        .split("; rewrite")
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(58)
                        .collect::<String>();
                    *composite_reasons.entry(reason).or_default() += shape.weight;
                    rows.push(("COMPOSITE", shape.weight, argv.join(" ")));
                }
            }
        }
        let _ = &mut unknown;

        let out = serde_json::json!({
            "note": "G-CONTEXT capability boundary. Context options are virtually satisfied \
                     (removed) and the remainder re-validated by the authoritative validator. \
                     CONTEXT-ONLY is the implementation payoff for a context pass; COMPOSITE \
                     needs another capability too and is not context demand.",
            "totalContextDemand": total_context,
            "contextOnlyBlocker": only,
            "contextOnlyShapes": only_n,
            "compositeContextPlusOther": composite,
            "compositeShapes": composite_n,
            "unknown": unknown,
            "spellings": spellings,
            "contextCounts": counts,
            "coOccurringSupportedOptions": co_options,
            "compositeRemainingReasons": composite_reasons,
        });
        verify_or_regenerate_oracle_json(
            "g-context-boundary-v1.json",
            &out,
            OracleJsonFormat::Pretty,
        );

        println!("G-CONTEXT boundary");
        println!("  total observed context demand : {total_context}");
        println!("  CONTEXT-ONLY BLOCKER          : {only}  ({only_n} shapes)");
        println!("  CONTEXT + OTHER GAP           : {composite}  ({composite_n} shapes)");
        println!("  UNKNOWN                       : {unknown}");
        println!("  closes: {}", only + composite + unknown == total_context);
        println!("\n  spellings:");
        for (k, v) in &spellings {
            println!("    {v:>5}  {k}");
        }
        println!("\n  context counts asked for:");
        let mut by_count: Vec<_> = counts.iter().collect();
        by_count.sort_by_key(|(_, v)| std::cmp::Reverse(**v));
        for (k, v) in by_count.iter().take(14) {
            println!("    {v:>5}  N={k}");
        }
        println!("\n  what COMPOSITE still needs:");
        let mut by_reason: Vec<_> = composite_reasons.iter().collect();
        by_reason.sort_by_key(|(_, v)| std::cmp::Reverse(**v));
        for (k, v) in by_reason.iter().take(10) {
            println!("    {v:>5}  {k}");
        }
        println!("\n  options co-occurring in CONTEXT-ONLY rows:");
        let mut by_opt: Vec<_> = co_options.iter().collect();
        by_opt.sort_by_key(|(_, v)| std::cmp::Reverse(**v));
        for (k, v) in by_opt.iter().take(14) {
            println!("    {v:>5}  {k}");
        }
    }

    /// G-FILTER capability-boundary check, and its syntax census.
    ///
    /// Same test as G-CONTEXT: virtually satisfy ONLY the path-filter options
    /// and put the remainder back to the authoritative validator. What stays
    /// refused was never filter demand.
    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn g_filter_capability_boundary() {
        use crate::flint::validate::validate_builtin_argv;

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Shape {
            tool: String,
            argv: Vec<String>,
            weight: u64,
        }
        #[derive(Deserialize)]
        struct Observed {
            shapes: Vec<Shape>,
        }
        let observed: Observed = serde_json::from_str(include_str!(
            "../../flint-oracle/observed-argv-v1.json"
        ))
        .unwrap();

        /// Every path-filter spelling, and whether the value rides along.
        const FILTERS: &[&str] = &[
            "--include", "--exclude", "--include-dir", "--exclude-dir", "--exclude-from",
        ];

        fn strip_filters(argv: &[String]) -> (Vec<String>, Vec<String>) {
            let mut out = Vec::new();
            let mut found = Vec::new();
            let mut drop_next = false;
            for word in argv {
                if drop_next {
                    drop_next = false;
                    continue;
                }
                let name = word.split('=').next().unwrap_or(word);
                if FILTERS.contains(&name) {
                    found.push(word.clone());
                    drop_next = !word.contains('=');
                    continue;
                }
                out.push(word.clone());
            }
            (out, found)
        }

        fn dispatch_argv(argv: &[String]) -> Vec<String> {
            let mut out = Vec::new();
            let mut skip = false;
            for w in argv {
                if skip {
                    skip = false;
                    continue;
                }
                let body = w.trim_start_matches(|c: char| c.is_ascii_digit());
                if matches!(body, ">" | ">>" | "<" | "&>" | ">&" | "<&") {
                    skip = true;
                    continue;
                }
                if (body.starts_with('>') || body.starts_with('<')) && body.len() > 1 {
                    continue;
                }
                out.push(w.clone());
            }
            out
        }

        let (mut only, mut composite, mut artifact) = (0u64, 0u64, 0u64);
        let (mut only_n, mut composite_n) = (0usize, 0usize);
        let mut spellings: BTreeMap<String, u64> = BTreeMap::new();
        let mut patterns: BTreeMap<String, u64> = BTreeMap::new();
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        let mut co_options: BTreeMap<String, u64> = BTreeMap::new();
        let mut co_blockers: BTreeMap<String, u64> = BTreeMap::new();
        let mut total = 0u64;

        for shape in &observed.shapes {
            if shape.tool != "grep" {
                continue;
            }
            let argv = dispatch_argv(&shape.argv);
            if validate_builtin_argv("grep", &argv).is_ok() {
                continue;
            }
            let (without, found) = strip_filters(&argv);
            if found.is_empty() {
                continue;
            }
            total += shape.weight;

            let (mut inc, mut exc) = (0usize, 0usize);
            for f in &found {
                let name = f.split('=').next().unwrap_or(f);
                let attached = if f.contains('=') { "=PATTERN" } else { " PATTERN" };
                *spellings.entry(format!("{name}{attached}")).or_default() += shape.weight;
                if let Some(value) = f.split_once('=').map(|(_, v)| v) {
                    let shape_of = value.trim_matches(['\'', '"']).to_string();
                    *patterns.entry(shape_of).or_default() += shape.weight;
                }
                match name {
                    "--include" | "--include-dir" => inc += 1,
                    _ => exc += 1,
                }
            }
            *counts
                .entry(format!("{inc} include(s) + {exc} exclude(s)"))
                .or_default() += shape.weight;

            match validate_builtin_argv("grep", &without) {
                Ok(_) => {
                    only += shape.weight;
                    only_n += 1;
                    for w in &without {
                        if w.starts_with('-') && w.len() > 1 {
                            *co_options.entry(w.clone()).or_default() += shape.weight;
                        }
                    }
                }
                Err(error) => {
                    composite += shape.weight;
                    composite_n += 1;
                    let reason = error
                        .message
                        .replace("Flint does not support ", "")
                        .split("; rewrite")
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(52)
                        .collect::<String>();
                    *co_blockers.entry(reason).or_default() += shape.weight;
                }
            }
        }
        let _ = &mut artifact;

        let out = serde_json::json!({
            "note": "G-FILTER capability boundary and syntax census. Path-filter options are \
                     virtually satisfied and the remainder re-validated by the authoritative \
                     validator. FILTER-ONLY is the implementation payoff.",
            "totalFilterDemand": total,
            "filterOnlyBlocker": only,
            "filterOnlyShapes": only_n,
            "compositeFilterPlusOther": composite,
            "compositeShapes": composite_n,
            "spellings": spellings,
            "filterCombinations": counts,
            "observedPatterns": patterns,
            "coOccurringSupportedOptions": co_options,
            "coBlockers": co_blockers,
        });
        verify_or_regenerate_oracle_json(
            "g-filter-boundary-v1.json",
            &out,
            OracleJsonFormat::Pretty,
        );

        println!("G-FILTER boundary");
        println!("  total observed filter demand : {total}");
        println!("  FILTER-ONLY BLOCKER          : {only}  ({only_n} shapes)");
        println!("  FILTER + OTHER GAP           : {composite}  ({composite_n} shapes)");
        println!("  closes: {}", only + composite == total);
        for (label, map) in [
            ("spellings", &spellings),
            ("include/exclude combinations", &counts),
            ("co-blockers on composite rows", &co_blockers),
        ] {
            println!("\n  {label}:");
            let mut v: Vec<_> = map.iter().collect();
            v.sort_by_key(|(_, w)| std::cmp::Reverse(**w));
            for (k, w) in v.iter().take(12) {
                println!("    {w:>5}  {k}");
            }
        }
        println!("\n  observed patterns (top):");
        let mut v: Vec<_> = patterns.iter().collect();
        v.sort_by_key(|(_, w)| std::cmp::Reverse(**w));
        for (k, w) in v.iter().take(16) {
            println!("    {w:>5}  {k}");
        }
        println!("\n  co-occurring supported options on FILTER-ONLY rows:");
        let mut v: Vec<_> = co_options.iter().collect();
        v.sort_by_key(|(_, w)| std::cmp::Reverse(**w));
        for (k, w) in v.iter().take(12) {
            println!("    {w:>5}  {k}");
        }
    }

    /// G-ONLYMATCH capability boundary and syntax census.
    ///
    /// Same bounded test as G-CONTEXT and G-FILTER: virtually satisfy only `-o`
    /// and put the remainder back to the authoritative validator.
    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn g_onlymatch_capability_boundary() {
        use crate::flint::validate::validate_builtin_argv;

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Shape {
            tool: String,
            argv: Vec<String>,
            weight: u64,
        }
        #[derive(Deserialize)]
        struct Observed {
            shapes: Vec<Shape>,
        }
        let observed: Observed = serde_json::from_str(include_str!(
            "../../flint-oracle/observed-argv-v1.json"
        ))
        .unwrap();

        /// argv with `-o` removed from wherever it sits, including clusters.
        fn strip_o(argv: &[String]) -> (Vec<String>, bool, Vec<String>) {
            let mut out = Vec::new();
            let mut found = Vec::new();
            for word in argv {
                if word == "--only-matching" {
                    found.push(word.clone());
                    continue;
                }
                if word.starts_with("--") || !word.starts_with('-') || word.len() < 2 {
                    out.push(word.clone());
                    continue;
                }
                let body = &word[1..];
                if !body.contains('o') {
                    out.push(word.clone());
                    continue;
                }
                found.push(word.clone());
                let kept: String = body.chars().filter(|c| *c != 'o').collect();
                if !kept.is_empty() {
                    out.push(format!("-{kept}"));
                }
            }
            let present = !found.is_empty();
            (out, present, found)
        }
        fn dispatch_argv(argv: &[String]) -> Vec<String> {
            let mut out = Vec::new();
            let mut skip = false;
            for w in argv {
                if skip {
                    skip = false;
                    continue;
                }
                let body = w.trim_start_matches(|c: char| c.is_ascii_digit());
                if matches!(body, ">" | ">>" | "<" | "&>" | ">&" | "<&") {
                    skip = true;
                    continue;
                }
                if (body.starts_with('>') || body.starts_with('<')) && body.len() > 1 {
                    continue;
                }
                out.push(w.clone());
            }
            out
        }

        let (mut only, mut composite) = (0u64, 0u64);
        let (mut only_n, mut composite_n) = (0usize, 0usize);
        let mut spellings: BTreeMap<String, u64> = BTreeMap::new();
        let mut co_options: BTreeMap<String, u64> = BTreeMap::new();
        let mut co_blockers: BTreeMap<String, u64> = BTreeMap::new();
        let mut total = 0u64;

        for shape in &observed.shapes {
            if shape.tool != "grep" {
                continue;
            }
            let argv = dispatch_argv(&shape.argv);
            if validate_builtin_argv("grep", &argv).is_ok() {
                continue;
            }
            let (without, present, found) = strip_o(&argv);
            if !present {
                continue;
            }
            total += shape.weight;
            for f in &found {
                *spellings.entry(f.clone()).or_default() += shape.weight;
            }
            match validate_builtin_argv("grep", &without) {
                Ok(_) => {
                    only += shape.weight;
                    only_n += 1;
                    for w in &without {
                        if w.starts_with('-') && w.len() > 1 {
                            *co_options.entry(w.clone()).or_default() += shape.weight;
                        }
                    }
                }
                Err(error) => {
                    composite += shape.weight;
                    composite_n += 1;
                    let reason = error
                        .message
                        .replace("Flint does not support ", "")
                        .split("; rewrite")
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(46)
                        .collect::<String>();
                    *co_blockers.entry(reason).or_default() += shape.weight;
                }
            }
        }

        println!("G-ONLYMATCH boundary");
        println!("  total observed -o demand    : {total}");
        println!("  ONLYMATCH-ONLY BLOCKER      : {only}  ({only_n} shapes)");
        println!("  ONLYMATCH + OTHER GAP       : {composite}  ({composite_n} shapes)");
        println!("  closes: {}", only + composite == total);
        for (label, map) in [
            ("spellings", &spellings),
            ("co-occurring supported options", &co_options),
            ("co-blockers on composite rows", &co_blockers),
        ] {
            println!("\n  {label}:");
            let mut v: Vec<_> = map.iter().collect();
            v.sort_by_key(|(_, w)| std::cmp::Reverse(**w));
            for (k, w) in v.iter().take(14) {
                println!("    {w:>5}  {k}");
            }
        }
    }

    /// G-BINARY capability boundary and syntax census.
    ///
    /// Same bounded test as G-CONTEXT, G-FILTER and G-ONLYMATCH: virtually
    /// satisfy only `-a` / `--text` and put the remainder back to the
    /// authoritative validator.
    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn g_binary_capability_boundary() {
        use crate::flint::validate::validate_builtin_argv;

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Shape {
            tool: String,
            argv: Vec<String>,
            weight: u64,
        }
        #[derive(Deserialize)]
        struct Observed {
            shapes: Vec<Shape>,
        }
        let observed: Observed = serde_json::from_str(include_str!(
            "../../flint-oracle/observed-argv-v1.json"
        ))
        .unwrap();

        /// argv with `-a` removed from wherever it sits, including clusters.
        fn strip_a(argv: &[String]) -> (Vec<String>, bool, Vec<String>) {
            let mut out = Vec::new();
            let mut found = Vec::new();
            for word in argv {
                if word == "--text" {
                    found.push(word.clone());
                    continue;
                }
                if word.starts_with("--") || !word.starts_with('-') || word.len() < 2 {
                    out.push(word.clone());
                    continue;
                }
                let body = &word[1..];
                if !body.contains('a') {
                    out.push(word.clone());
                    continue;
                }
                found.push(word.clone());
                let kept: String = body.chars().filter(|c| *c != 'a').collect();
                if !kept.is_empty() {
                    out.push(format!("-{kept}"));
                }
            }
            let present = !found.is_empty();
            (out, present, found)
        }
        fn dispatch_argv(argv: &[String]) -> Vec<String> {
            let mut out = Vec::new();
            let mut skip = false;
            for w in argv {
                if skip {
                    skip = false;
                    continue;
                }
                let body = w.trim_start_matches(|c: char| c.is_ascii_digit());
                if matches!(body, ">" | ">>" | "<" | "&>" | ">&" | "<&") {
                    skip = true;
                    continue;
                }
                if (body.starts_with('>') || body.starts_with('<')) && body.len() > 1 {
                    continue;
                }
                out.push(w.clone());
            }
            out
        }

        let (mut only, mut composite) = (0u64, 0u64);
        let (mut only_n, mut composite_n) = (0usize, 0usize);
        let mut spellings: BTreeMap<String, u64> = BTreeMap::new();
        let mut co_options: BTreeMap<String, u64> = BTreeMap::new();
        let mut co_blockers: BTreeMap<String, u64> = BTreeMap::new();
        let mut total = 0u64;

        for shape in &observed.shapes {
            if shape.tool != "grep" {
                continue;
            }
            let argv = dispatch_argv(&shape.argv);
            if validate_builtin_argv("grep", &argv).is_ok() {
                continue;
            }
            let (without, present, found) = strip_a(&argv);
            if !present {
                continue;
            }
            total += shape.weight;
            for f in &found {
                *spellings.entry(f.clone()).or_default() += shape.weight;
            }
            match validate_builtin_argv("grep", &without) {
                Ok(_) => {
                    only += shape.weight;
                    only_n += 1;
                    for w in &without {
                        if w.starts_with('-') && w.len() > 1 {
                            *co_options.entry(w.clone()).or_default() += shape.weight;
                        }
                    }
                }
                Err(error) => {
                    composite += shape.weight;
                    composite_n += 1;
                    let reason = error
                        .message
                        .replace("Flint does not support ", "")
                        .split("; rewrite")
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(46)
                        .collect::<String>();
                    *co_blockers.entry(reason).or_default() += shape.weight;
                }
            }
        }

        println!("G-BINARY boundary");
        println!("  total observed -a demand    : {total}");
        println!("  BINARY-ONLY BLOCKER         : {only}  ({only_n} shapes)");
        println!("  BINARY + OTHER GAP          : {composite}  ({composite_n} shapes)");
        println!("  closes: {}", only + composite == total);
        for (label, map) in [
            ("spellings", &spellings),
            ("co-occurring supported options", &co_options),
            ("co-blockers on composite rows", &co_blockers),
        ] {
            println!("
  {label}:");
            let mut v: Vec<_> = map.iter().collect();
            v.sort_by_key(|(_, w)| std::cmp::Reverse(**w));
            for (k, w) in v.iter().take(14) {
                println!("    {w:>5}  {k}");
            }
        }
    }

    /// TIER 2. Focused differential bench for whatever is under development.
    ///
    /// The full oracle runs 440 fixtures and takes ten minutes; developing a
    /// capability against it means a ten-minute edit loop. This runs whatever
    /// is listed below through the SAME comparison the oracle uses, so a form
    /// can be settled in seconds and only the settled ones become fixtures.
    ///
    /// `#[ignore]` because it is a bench, not a guard: it exists to be pointed
    /// at forms under development, and the permanent evidence is the fixture
    /// list.
    #[test]
    #[ignore]
    fn probe_bench() {
        let Some(bash) = reference_shell() else { return };
        let mut failures = Vec::new();
        let cases: Vec<String> = PROBE.iter().map(|c| (*c).to_string()).collect();
        let mut agreed = 0;
        for case in &cases {
            if differential_agrees(&bash, case, &mut failures, "probe") {
                agreed += 1;
                println!("  AGREE     {case}");
            } else {
                println!("  DIVERGE   {case}");
            }
        }
        println!("\n{agreed} / {} agree", cases.len());
        for failure in &failures {
            println!("\n{failure}");
        }
    }

    /// The forms currently under the bench. Edited freely during development.
    ///
    /// FIND EXPRESSION BATCH. Each case builds its own deterministic tree, and
    /// every listing ends in `sort` because traversal order is deliberately
    /// Flint-sorted while GNU emits directory order -- selection is what the
    /// differential proves. Expectations were pinned from findutils 4.10 by
    /// hand first; this bench re-proves them live against the reference.
    const PROBE: &[&str] = &[
        // Tree: vend/ pruned idiomatically, sub/ nested, mixed extensions.
        "mkdir -p vend sub/deep; printf '' > x.rs; printf '' > y.toml; printf '' > sub/c.rs; \
         printf '' > sub/deep.txt; printf '' > vend/z.rs; find . -name '*.rs' -o -name '*.toml' | sort",
        "mkdir -p vend sub/deep; printf '' > x.rs; printf '' > y.toml; printf '' > sub/c.rs; \
         printf '' > sub/deep.txt; printf '' > vend/z.rs; find . -type f -name '*.rs' -o -name '*.toml' | sort",
        "mkdir -p vend sub; printf '' > x.rs; printf '' > y.toml; printf '' > sub/c.rs; printf '' > vend/z.rs; \
         find . -type f ! -name '*.rs' | sort",
        "mkdir -p vend sub; printf '' > x.rs; printf '' > y.toml; printf '' > sub/c.rs; printf '' > vend/z.rs; \
         find . -type f -not -name '*.rs' | sort",
        "mkdir -p vend sub; printf '' > x.rs; printf '' > y.toml; printf '' > sub/c.rs; printf '' > vend/z.rs; \
         find . -path ./vend -prune -o -type f -print | sort",
        "mkdir -p vend sub; printf '' > vend/z.rs; find ./vend -prune",
        "mkdir -p vend sub; printf '' > x.rs; printf '' > y.toml; find . -name '*.toml' -a -type f | sort",
        "mkdir -p vend sub; printf '' > x.rs; printf '' > y.toml; find . -name '*.toml' -and -type f | sort",
        "mkdir pd; printf '' > pd/r.rs; printf '' > pd/t.toml; \
         find pd -type f -name '*.rs' -print -o -type f -name '*.toml' | sort",
        "mkdir -p node_modules pkg; printf '' > pkg/a.ts; printf '' > node_modules/b.js; \
         find . -path ./node_modules -prune -o -type f \\( -name '*.ts' -o -name '*.js' \\) -print | sort",
        "mkdir -p .git src; printf '' > src/lib.rs; printf '' > .git/config.rs; \
         find . -path ./.git -prune -o \\( -name '*.rs' -type f \\) -print | sort",
        "mkdir -p a b; printf '' > a/f.json; printf '' > b/g.json; printf '' > h.yaml; \
         find a b -maxdepth 1 -name '*.json' -o -path b -prune | sort",
        "printf '' > Makefile; mkdir m2; printf '' > m2/notes.txt; \
         find . -maxdepth 1 -type f -newermt 2020-01-01 | sort",
        "touch -t 202608040000 old.txt; touch -t 202608041320 mid.txt; touch -t 202608041321 late.txt; \
         find . -maxdepth 1 -name '*.txt' -newermt 2026-08-04 | sort",
        "touch -t 202608040000 old.txt; touch -t 202608041320 mid.txt; touch -t 202608041321 late.txt; \
         find . -maxdepth 1 -name '*.txt' -newermt '2026-08-04 13:20' | sort",
        "touch -t 202608040000 old.txt; touch -t 202608041320 mid.txt; \
         find . -maxdepth 1 -newermt '2026-08-04 13:20:00' -not -name '*.txt' | sort",
        "touch fresh.txt; find . -maxdepth 1 -name fresh.txt -mmin -5 | sort",
        "touch fresh.txt; find . -maxdepth 1 -name fresh.txt -mmin +0 | sort",
        "touch -t 202501010000 ancient.txt; find . -maxdepth 1 -name ancient.txt -mmin +30 | sort",
        "mkdir -p s1 s2; printf '' > s1/A.TXT; printf '' > s2/b.txt; \
         find . -iname '*.txt' | sort",
        "mkdir -p deep/inner; printf '' > deep/inner/f.rs; \
         find . -ipath './DEEP/*' | sort",
        "mkdir -p d1 d2; printf '' > keep.txt; printf '' > d1/skip.log; printf '' > d2/keep.md; \
         find . \\( -name keep.txt -o -name keep.md \\) -type f | sort",
        "mkdir -p n1 n2; printf '' > x.ts; printf '' > n1/y.tssx; printf '' > n2/z.txt; \
         find . \\( -path ./n1 -o -path ./n2 \\) -prune -o -type f -print | sort",
        // Exit status: no match still succeeds; bad predicate refuses.
        "mkdir -p d; printf '' > f.txt; find . -name zzz; echo exit=$?",
    ];

    /// The FLINT-NATIVE long-listing contract.
    ///
    /// `ls -l` is the one capability in this programme that CANNOT be earned
    /// against the GNU oracle, and the reason is measured rather than argued:
    /// three of its seven fields name POSIX concepts the Windows host does not
    /// expose through Flint's I/O boundary.
    ///
    ///   LINK COUNT  `Metadata::number_of_links` is unstable (`windows_by_handle`).
    ///   OWNER       no owner is exposed at all. `%USERNAME%` is the account
    ///               RUNNING the shell, a different fact from who owns a file.
    ///   GROUP       Windows has no equivalent. The reference prints a numeric
    ///               id its own `id -gn` cannot resolve.
    ///
    /// So this is a GOLDEN test against a written contract, not a differential.
    /// Its whole job is to make the contract executable: every field Flint can
    /// determine truthfully is asserted exactly, and every field it cannot is
    /// asserted to be an explicit `?` -- never a plausible substitute.
    #[test]
    fn the_long_listing_states_what_it_knows_and_marks_what_it_cannot() {
        let temp = tempfile::tempdir().unwrap();
        // The config lives OUTSIDE the listed directory, or it shows up in the
        // listing and the assertion is about the harness rather than about ls.
        let config_root = tempfile::tempdir().unwrap();
        let config = config_root.path().join("config");
        run_standalone(
            "printf 'hello\n' > readable.txt; printf '' > empty.txt; \
             printf 'MZ' > tool.exe; mkdir -p sub",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();

        let listing = run_standalone("ls -l", temp.path(), &config, &[]).unwrap();
        let lines: Vec<&str> = listing.stdout.lines().collect();

        // NO `total` LINE. It sums block allocations, and directories report
        // host-specific values no size arithmetic reproduces, so it is omitted
        // rather than derived from rounded sizes.
        assert!(
            !listing.stdout.contains("total"),
            "a derived `total` would be an invented number:\n{}",
            listing.stdout
        );

        // Byte order, and the size column right-aligned to the widest entry.
        let names: Vec<&str> = lines
            .iter()
            .map(|line| line.rsplit(' ').next().unwrap())
            .collect();
        assert_eq!(names, vec!["empty.txt", "readable.txt", "sub", "tool.exe"]);

        for line in &lines {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (mode, name) = (fields[0], *fields.last().unwrap());

            // THE THREE UNAVAILABLE FIELDS are `?`, in every row.
            assert_eq!(&fields[1..4], &["?", "?", "?"], "link/owner/group in {line}");
            // And the group and other triads, which Windows has no concept of.
            assert_eq!(&mode[4..], "??????", "group/other triads in {line}");

            // THE DETERMINABLE ONES are determined.
            let expected_head = match name {
                "sub" => "drwx",
                "tool.exe" => "-rwx",
                _ => "-rw-",
            };
            assert_eq!(&mode[..4], expected_head, "type/owner triad in {line}");
        }

        // Sizes are the real ones, right-aligned to the widest.
        assert!(lines.iter().any(|l| l.contains(" 6 ") && l.ends_with("readable.txt")));
        assert!(lines.iter().any(|l| l.contains(" 0 ") && l.ends_with("empty.txt")));
        // `-a` adds the two directory links, and a directory size is its
        // CONTENT bytes -- zero -- rather than the allocation number
        // Windows reports, which would also drag the column alignment out.
        let all = run_standalone("ls -la", temp.path(), &config, &[]).unwrap();
        assert!(all.stdout.contains("drwx?????? ? ? ? 0 "), "{}", all.stdout);
        assert_eq!(all.stdout.lines().count(), 6, "{}", all.stdout);
    }

    /// The time column, which IS determinable, in every observed spelling.
    #[test]
    fn the_long_listing_renders_every_observed_time_style() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        run_standalone("printf 'x' > f.txt", temp.path(), &config, &[]).unwrap();

        let year = chrono::Local::now().format("%Y").to_string();
        for (style, check) in [
            // The default: `Mon DD HH:MM` for a file written just now.
            ("", r"^-rw-\?{6} \? \? \? 1 [A-Z][a-z]{2} [ 0-9]\d \d\d:\d\d f\.txt$"),
            ("--time-style=full-iso", r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d{9} [+-]\d{4} f\.txt$"),
            ("--time-style=+%Y-%m-%d_%H:%M", r"\d{4}-\d\d-\d\d_\d\d:\d\d f\.txt$"),
            ("--time-style=+%H:%M", r" \d\d:\d\d f\.txt$"),
            ("--time-style=+%F_%H:%M:%S", r"\d{4}-\d\d-\d\d_\d\d:\d\d:\d\d f\.txt$"),
        ] {
            let command = format!("ls -l {style} f.txt");
            let output = run_standalone(&command, temp.path(), &config, &[]).unwrap();
            let line = output.stdout.trim_end();
            assert!(
                regex::Regex::new(check).unwrap().is_match(line),
                "`{command}` produced `{line}`, which does not match {check}"
            );
        }

        // A custom format is honoured rather than approximated.
        let output =
            run_standalone("ls -l --time-style=+%Y f.txt", temp.path(), &config, &[]).unwrap();
        assert!(output.stdout.contains(&year), "expected the current year in {}", output.stdout);
    }

    /// The layout rules that a long listing shares with the reference, and
    /// which ARE fully determinable: which operands become sections, how they
    /// are ordered, and what an unreadable operand does.
    #[test]
    fn the_long_listing_lays_out_operands_the_way_the_reference_does() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        run_standalone(
            "printf 'a' > a.txt; printf 'b' > b.txt; mkdir -p one two; printf 'x' > one/x.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();

        // Non-directory operands come first as one group, then each directory
        // under its own header, and headers appear only when more than one
        // section exists.
        let many = run_standalone("ls -l b.txt a.txt one two", temp.path(), &config, &[]).unwrap();
        let text = many.stdout;
        let a = text.find("a.txt").unwrap();
        let b = text.find("b.txt").unwrap();
        assert!(a < b, "file operands sort by byte order:\n{text}");
        assert!(text.contains("one:\n"), "a labelled section per directory:\n{text}");
        assert!(text.contains("two:\n"), "including an empty one:\n{text}");
        assert!(text.find("one:").unwrap() < text.find("two:").unwrap());

        // One directory operand alone gets no header at all.
        let single = run_standalone("ls -l one", temp.path(), &config, &[]).unwrap();
        assert!(!single.stdout.contains("one:"), "no header for a lone directory");
        assert!(single.stdout.ends_with("x.txt\n"));

        // `-d` lists the directory itself.
        let itself = run_standalone("ls -ld one", temp.path(), &config, &[]).unwrap();
        assert!(itself.stdout.starts_with("drwx??????"), "{}", itself.stdout);
        assert!(itself.stdout.ends_with("one\n"), "{}", itself.stdout);

        // `-a` adds the two directory links; `-A` is exactly the flag that
        // does not.
        let all = run_standalone("ls -la one", temp.path(), &config, &[]).unwrap();
        assert!(all.stdout.contains(" .\n") && all.stdout.contains(" ..\n"), "{}", all.stdout);
        let almost = run_standalone("ls -lA one", temp.path(), &config, &[]).unwrap();
        assert!(!almost.stdout.contains(" ..\n"), "{}", almost.stdout);

        // An operand that cannot be reached is a diagnostic and exit 2, not an
        // empty listing at exit 0.
        let missing = run_standalone("ls -l nope.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(missing.shell_exit_code, 2);
        assert!(missing.stderr.contains("cannot access 'nope.txt'"), "{}", missing.stderr);
    }

    /// Every declared divergence still diverges, and still in the way declared.
    ///
    /// A decision recorded in prose rots. This runs each witness in BOTH shells
    /// and asserts three things: that they differ at all, that Flint says what
    /// the registry says it says, and that the reference says something else.
    /// If a future change made Flint match the reference here, this test fails
    /// and the entry gets retired -- which is the point. A divergence nobody
    /// re-examines is indistinguishable from a bug nobody found.
    #[test]
    fn declared_divergences_still_diverge_exactly_as_declared() {
        use crate::flint::proof::DECLARED_DIVERGENCES;

        let Some(bash) = reference_shell() else { return };
        assert!(
            !DECLARED_DIVERGENCES.is_empty(),
            "the registry is the channel through which a deliberate difference is \
             declared; an empty one must be a statement, not an oversight"
        );

        for divergence in DECLARED_DIVERGENCES {
            assert!(
                divergence.witness.contains(divergence.tool),
                "{}: the witness must exercise the declared tool `{}`",
                divergence.id,
                divergence.tool
            );
            let temp = tempfile::tempdir().unwrap();
            let config_root = tempfile::tempdir().unwrap();
            let config = config_root.path().join("config");
            let bash_temp = tempfile::tempdir().unwrap();

            let expected = reference_output(&bash, divergence.witness, bash_temp.path())
                .unwrap();
            let reference = String::from_utf8_lossy(&expected.stdout).to_string();
            let actual = run_standalone(divergence.witness, temp.path(), &config, &[]).unwrap();

            assert_ne!(
                actual.stdout, reference,
                "{}: declared as a divergence ({}: Flint `{}` vs reference `{}`, because {}) \
                 but the outputs now agree; retire the entry",
                divergence.id,
                divergence.field,
                divergence.flint,
                divergence.reference,
                divergence.because
            );

            match divergence.flint {
                "omitted" => {
                    assert!(
                        !actual.stdout.contains("total"),
                        "{}: Flint should omit the total line, got:\n{}",
                        divergence.id,
                        actual.stdout
                    );
                    assert!(
                        reference.contains("total"),
                        "{}: the reference should still print one, got:\n{reference}",
                        divergence.id
                    );
                }
                marker => {
                    assert!(
                        actual.stdout.contains(marker),
                        "{}: Flint should render `{marker}` for {}, got:\n{}",
                        divergence.id,
                        divergence.field,
                        actual.stdout
                    );
                    assert!(
                        !reference.contains(marker),
                        "{}: the reference should not, got:\n{reference}",
                        divergence.id
                    );
                }
            }
        }
    }

    #[test]
    fn builtins_cannot_mint_their_own_io_authority() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("secret.txt");
        let host = StandaloneHost::new();
        let setup_io = FlintIo::new(&host);
        setup_io.authorize_path(EffectKind::Write, &file);
        setup_io.write(&file, b"secret", false).unwrap();
        let io = FlintIo::new(&host);
        let temp_config = temp.path().join("manifest-config");
        let manifest = CapabilityManifest::load(&temp_config, &io).unwrap();
        let mut cwd = temp.path().to_path_buf();
        let mut env = BTreeMap::new();
        let mut pending_exit = None;
        let mut context = BuiltinContext {
            io: &io,
            cwd: &mut cwd,
            logical_cwd: None,
            env: &mut env,
            host: &host,
            manifest: &manifest,
            pending_exit: &mut pending_exit,
        };
        let error = builtins::run(
            "cat",
            &["secret.txt".to_string()],
            &[],
            &mut context,
        )
        .unwrap_err();
        assert_eq!(error.code, super::super::error::FlintErrorCode::IoDenied);
    }

    #[test]
    fn presentation_filters_do_not_replace_retained_evidence() {
        let semantic = format!("{}error: decisive failure\n", "routine compiler line\n".repeat(2_000));
        let presentation = shape_output("cargo", &semantic);
        assert_eq!(presentation.trim(), "error: decisive failure");
        assert!(presentation.chars().count() <= PRESENTATION_LIMIT);
        assert_eq!(retain_evidence(&semantic), semantic);

        let oversized = format!("start\n{}end\n", "payload\n".repeat(40_000));
        let retained = retain_evidence(&oversized);
        assert!(retained.chars().count() <= EVIDENCE_RETENTION_LIMIT);
        assert!(retained.starts_with("start\n"));
        assert!(retained.ends_with("end\n"));
        assert!(retained.contains("evidence retention truncated"));
    }

    #[test]
    fn dispatch_stops_external_stream_at_request_output_limit() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Mutex as StdMutex,
        };

        #[derive(Default)]
        struct RecordingSink(StdMutex<Vec<u8>>);

        impl FlintOutputSink for RecordingSink {
            fn stdout(&self, bytes: &[u8]) {
                self.0.lock().unwrap().extend_from_slice(bytes);
            }

            fn stderr(&self, bytes: &[u8]) {
                self.0.lock().unwrap().extend_from_slice(bytes);
            }
        }

        struct SinkAwareHost {
            inner: StandaloneHost,
            emitted_chunks: AtomicUsize,
        }

        impl crate::flint::host::FlintHost for SinkAwareHost {
            fn path_identity(&self, path: &Path) -> String {
                self.inner.path_identity(path)
            }

            fn normalize_path(&self, raw: &str) -> String {
                self.inner.normalize_path(raw)
            }

            fn identity_within(&self, target: &str, root: &str) -> bool {
                self.inner.identity_within(target, root)
            }

            fn spawn_program_streaming_verified(
                &self,
                _program: PathBuf,
                _expected_sha256: &str,
                _args: Vec<String>,
                _cwd: PathBuf,
                _envs: Vec<(String, String)>,
                _stdin: Box<dyn std::io::Read + Send>,
                _timeout: Option<Duration>,
                sink: Option<Arc<dyn FlintOutputSink>>,
                _native: &mut crate::flint::io::NativeLaunchPreparation<'_, '_>,
            ) -> Result<crate::flint::host::HostSpawnOutput, String> {
                let mut stdout = Vec::new();
                let mut stderr = Vec::new();
                for (is_stdout, bytes) in [
                    (true, &b"1234"[..]),
                    (false, &b"56"[..]),
                    (true, &b"later"[..]),
                ] {
                    if sink.as_ref().is_some_and(|sink| sink.cancelled()) {
                        break;
                    }
                    self.emitted_chunks.fetch_add(1, Ordering::Relaxed);
                    if is_stdout {
                        stdout.extend_from_slice(bytes);
                    } else {
                        stderr.extend_from_slice(bytes);
                    }
                    if let Some(sink) = &sink {
                        if is_stdout {
                            sink.stdout(bytes);
                        } else {
                            sink.stderr(bytes);
                        }
                    }
                    if sink.as_ref().is_some_and(|sink| sink.cancelled()) {
                        break;
                    }
                }
                Ok(crate::flint::host::HostSpawnOutput {
                    execution_security: None,
                    exit_code: Some(137),
                    native_exit_code: Some(137),
                    stdout: String::from_utf8(stdout).unwrap(),
                    stderr: String::from_utf8(stderr).unwrap(),
                })
            }

            fn authorize_egress(&self, url: &str, host: &str) -> Result<(), String> {
                self.inner.authorize_egress(url, host)
            }

            fn capability_request(&self, request: &crate::flint::host::CapabilityRequest) {
                self.inner.capability_request(request)
            }

            fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> {
                self.inner.disk_space(path)
            }

        }

        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let executable = temp.path().join("fixture.bin");
        std::fs::write(&executable, b"fixture executable").unwrap();
        let capabilities = serde_json::json!({
            "version": 1,
            "commands": {
                "fixture": {
                    "executable": executable,
                    "argumentEncoding": "windows-native",
                    "sha256": format!("{:x}", sha2::Sha256::digest(b"fixture executable"))
                }
            },
            "denied": {}
        });
        std::fs::write(
            config.join("flint-capabilities.json"),
            serde_json::to_vec(&capabilities).unwrap(),
        )
        .unwrap();

        let host = SinkAwareHost {
            inner: StandaloneHost::new(),
            emitted_chunks: AtomicUsize::new(0),
        };
        let forwarded = Arc::new(RecordingSink::default());
        let io = FlintIo::with_execution_budget(&host, Some(forwarded.clone()), None);
        const REQUEST_OUTPUT_LIMIT: usize = 64 * 1024 * 1024;
        io.charge_observed_output(REQUEST_OUTPUT_LIMIT - 4, 0).unwrap();
        let manifest = CapabilityManifest::load(&config, &io).unwrap();
        let operation = OperationIdentity {
            operation_id: "test/pipeline:1/node:1".to_string(),
            parent_operation_id: Some("test/pipeline:1".to_string()),
            node_id: Some(1),
            pipeline_id: Some(1),
            command: Some("fixture".to_string()),
        };
        let mut events = Vec::new();
        let mut state = ShellState {
            cwd: temp.path().to_path_buf(),
            logical_cwd: temp.path().to_path_buf(),
            env: safe_shell_environment(&[]),
            exported: safe_shell_environment(&[]).keys().cloned().collect(),
            unset_native: BTreeSet::new(),
            pending_exit: None,
            last_status: 0,
        };

        let error = dispatch_argv(
            "fixture",
            &[],
            Vec::new(),
            None,
            &[],
            &mut state,
            &io,
            &manifest,
            None,
            &[],
            &operation,
            &mut events,
        )
        .unwrap_err();

        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(error.message.contains("combined observed output limit exceeded"));
        assert_eq!(host.emitted_chunks.load(Ordering::Relaxed), 2);
        assert_eq!(forwarded.0.lock().unwrap().as_slice(), b"1234");
    }

    #[test]
    fn nested_command_substitution_output_debits_the_request_budget() {
        const REQUEST_OUTPUT_LIMIT: u64 = 64 * 1024 * 1024;
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let large_output = temp.path().join("nested-output.bin");
        std::fs::File::create(&large_output)
            .unwrap()
            .set_len(REQUEST_OUTPUT_LIMIT)
            .unwrap();

        let error = match run_standalone(
            "echo \"$(cat nested-output.bin)\"",
            temp.path(),
            &config,
            &[],
        ) {
            Err(error) => error,
            Ok(output) => panic!(
                "nested plus parent output exceeded the request limit but returned {} bytes",
                output.raw_stdout.len()
            ),
        };
        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(error.message.contains("combined observed output limit exceeded"));
    }

    #[test]
    fn xargs_children_debit_the_request_process_budget() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        grant_test_programs(&config, &["python"]);
        let items = vec!["x"; 33].join(" ");
        let command = format!("echo '{items}' | xargs -n 1 python -c pass");

        let error = match run_standalone(&command, temp.path(), &config, &[]) {
            Err(error) => error,
            Ok(_) => panic!("xargs started more than the request process limit"),
        };
        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(error.message.contains("request process count limit exceeded"));
    }

    /// C17: scripted external spawns for request-accounting regressions. A
    /// spawn records the timeout the dispatch path handed it and how many
    /// chunks it was allowed to emit before the supplied sink stopped it.
    /// Output is emitted through the sink exactly as a well-behaved host must:
    /// charging and suppression belong to the sink, so the host only has to
    /// honor `cancelled()`.
    struct C17Host {
        inner: StandaloneHost,
        plans: BTreeMap<String, C17SpawnPlan>,
        spawns: AtomicUsize,
        spawn_timeouts: StdMutex<Vec<(String, Option<Duration>)>>,
        emitted_chunks: StdMutex<Vec<usize>>,
        plan_spawns: StdMutex<BTreeMap<String, usize>>,
        signals: C17Signals,
    }

    /// Deterministic interleaving gates for the C17 concurrency regressions:
    /// named counters plus a condition variable, so ordering is established by
    /// happen-before edges, never by sleeps. A wait that never arrives fails
    /// the test instead of hanging it.
    #[derive(Default)]
    struct C17Signals {
        counters: StdMutex<BTreeMap<String, usize>>,
        cv: Condvar,
    }

    impl C17Signals {
        fn signal(&self, name: &str) {
            let mut counters = self
                .counters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *counters.entry(name.to_string()).or_insert(0) += 1;
            self.cv.notify_all();
        }

        fn wait_for(&self, name: &str, count: usize) {
            let counters = self
                .counters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let (guard, timeout) = self
                .cv
                .wait_timeout_while(counters, Duration::from_secs(20), |state| {
                    state.get(name).copied().unwrap_or(0) < count
                })
                .unwrap();
            assert!(
                !timeout.timed_out(),
                "C17 interleaving gate '{name}' (count {count}) was never delivered"
            );
            drop(guard);
        }
    }

    /// One per-spawn gate slot. `signal` publishes this spawn's arrival before
    /// `wait_for` blocks, so a counterpart can order against either edge.
    #[derive(Clone, Default)]
    struct C17SpawnGate {
        signal: Option<String>,
        wait_for: Option<(String, usize)>,
    }

    #[derive(Clone, Default)]
    struct C17SpawnPlan {
        /// Streamed to stdout as 64 KiB `x` chunks before `tail`.
        filler_bytes: usize,
        /// Distinguishable chunks streamed after the filler, in order.
        tail: Vec<Vec<u8>>,
        /// Collected stdout returned without streaming.
        returned_stdout: String,
        /// Collected stderr returned without streaming.
        returned_stderr: String,
        /// One gate per spawn of this program, in order. Later spawns reuse
        /// the last entry.
        gates: Vec<C17SpawnGate>,
    }

    impl C17Host {
        fn new(plans: &[(&str, C17SpawnPlan)]) -> Self {
            Self {
                inner: StandaloneHost::new(),
                plans: plans
                    .iter()
                    .map(|(name, plan)| ((*name).to_string(), plan.clone()))
                    .collect(),
                spawns: AtomicUsize::new(0),
                spawn_timeouts: StdMutex::new(Vec::new()),
                emitted_chunks: StdMutex::new(Vec::new()),
                plan_spawns: StdMutex::new(BTreeMap::new()),
                signals: C17Signals::default(),
            }
        }

        fn spawns(&self) -> usize {
            self.spawns.load(Ordering::Relaxed)
        }

        fn recorded_timeouts(&self) -> Vec<Option<Duration>> {
            self.spawn_timeouts
                .lock()
                .unwrap()
                .iter()
                .map(|(_, timeout)| *timeout)
                .collect()
        }

        fn recorded_timeouts_for(&self, stem: &str) -> Vec<Option<Duration>> {
            self.spawn_timeouts
                .lock()
                .unwrap()
                .iter()
                .filter(|(name, _)| name == stem)
                .map(|(_, timeout)| *timeout)
                .collect()
        }

        fn emitted_chunks(&self) -> Vec<usize> {
            self.emitted_chunks.lock().unwrap().clone()
        }

        fn plan_for<'p>(&'p self, program: &'p Path) -> Option<(&'p str, &'p C17SpawnPlan)> {
            let stem = program.file_stem()?.to_str()?;
            self.plans.get(stem).map(|plan| (stem, plan))
        }
    }

    impl crate::flint::host::FlintHost for C17Host {
        fn path_identity(&self, path: &Path) -> String {
            self.inner.path_identity(path)
        }

        fn normalize_path(&self, raw: &str) -> String {
            self.inner.normalize_path(raw)
        }

        fn identity_within(&self, target: &str, root: &str) -> bool {
            self.inner.identity_within(target, root)
        }

        fn spawn_program_streaming_verified(
            &self,
            program: PathBuf,
            _expected_sha256: &str,
            _args: Vec<String>,
            _cwd: PathBuf,
            _envs: Vec<(String, String)>,
            _stdin: Box<dyn std::io::Read + Send>,
            timeout: Option<Duration>,
            sink: Option<Arc<dyn FlintOutputSink>>,
            _native: &mut crate::flint::io::NativeLaunchPreparation<'_, '_>,
        ) -> Result<crate::flint::host::HostSpawnOutput, String> {
            let (stem, plan) = match self.plan_for(&program) {
                Some((stem, plan)) => (stem.to_string(), plan.clone()),
                None => return Err(format!("no C17 spawn plan for {}", program.display())),
            };
            self.spawns.fetch_add(1, Ordering::Relaxed);
            self.spawn_timeouts.lock().unwrap().push((stem.clone(), timeout));

            // Apply this spawn's gate slot: publish this spawn's arrival
            // first, then block until the counterpart signal arrives. Ordered
            // by the condition variable, so tests never rely on sleeps.
            let gate = {
                let mut counts = self.plan_spawns.lock().unwrap();
                let index = counts.entry(stem).or_insert(0);
                let gate = plan.gates.get(*index).or_else(|| plan.gates.last()).cloned();
                *index += 1;
                gate
            };
            if let Some(gate) = gate {
                if let Some(name) = &gate.signal {
                    self.signals.signal(name);
                }
                if let Some((name, count)) = &gate.wait_for {
                    self.signals.wait_for(name, *count);
                }
            }

            let filler = vec![b'x'; 64 * 1024];
            let mut chunks: Vec<&[u8]> = Vec::new();
            let mut remaining = plan.filler_bytes;
            while remaining > 0 {
                let take = remaining.min(filler.len());
                chunks.push(&filler[..take]);
                remaining -= take;
            }
            chunks.extend(plan.tail.iter().map(Vec::as_slice));

            let mut emitted = 0usize;
            for chunk in &chunks {
                if sink.as_ref().is_some_and(|sink| sink.cancelled()) {
                    break;
                }
                if let Some(sink) = &sink {
                    sink.stdout(*chunk);
                }
                emitted += 1;
            }
            self.emitted_chunks.lock().unwrap().push(emitted);
            Ok(crate::flint::host::HostSpawnOutput {
                execution_security: None,
                exit_code: Some(0),
                native_exit_code: Some(0),
                stdout: plan.returned_stdout,
                stderr: plan.returned_stderr,
            })
        }

        fn authorize_egress(&self, url: &str, host: &str) -> Result<(), String> {
            self.inner.authorize_egress(url, host)
        }

        fn capability_request(&self, request: &crate::flint::host::CapabilityRequest) {
            self.inner.capability_request(request)
        }

        fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> {
            self.inner.disk_space(path)
        }

    }

    /// Records what the request sink actually forwarded. All-`x` filler chunks
    /// are counted; every other chunk is kept, so a crossing chunk can be
    /// asserted absent without retaining a 64 MiB body.
    #[derive(Default)]
    struct C17ChunkLog {
        filler_bytes: AtomicU64,
        interesting: StdMutex<Vec<Vec<u8>>>,
    }

    impl C17ChunkLog {
        fn observe(&self, bytes: &[u8]) {
            if !bytes.is_empty() && bytes.iter().all(|byte| *byte == b'x') {
                self.filler_bytes
                    .fetch_add(bytes.len() as u64, Ordering::Relaxed);
            } else {
                self.interesting.lock().unwrap().push(bytes.to_vec());
            }
        }

        fn forwarded_filler(&self) -> u64 {
            self.filler_bytes.load(Ordering::Relaxed)
        }

        fn interesting(&self) -> Vec<Vec<u8>> {
            self.interesting.lock().unwrap().clone()
        }
    }

    impl FlintOutputSink for C17ChunkLog {
        fn stdout(&self, bytes: &[u8]) {
            self.observe(bytes);
        }

        fn stderr(&self, bytes: &[u8]) {
            self.observe(bytes);
        }
    }

    /// Simulates the caller cancelling: the request sink reports cancellation
    /// once the first chunk has been delivered, and hosts must stop there.
    #[derive(Default)]
    struct C17CancelAfterFirstChunk {
        chunks: AtomicUsize,
    }

    impl FlintOutputSink for C17CancelAfterFirstChunk {
        fn stdout(&self, _bytes: &[u8]) {
            self.chunks.fetch_add(1, Ordering::Relaxed);
        }

        fn stderr(&self, _bytes: &[u8]) {
            self.chunks.fetch_add(1, Ordering::Relaxed);
        }

        fn cancelled(&self) -> bool {
            self.chunks.load(Ordering::Relaxed) >= 1
        }
    }

    /// One manifest entry per scripted program, each pointing at its own
    /// fixture file so the host can select a plan by executable stem.
    fn c17_capabilities(config: &Path, root: &Path, names: &[&str]) {
        std::fs::create_dir_all(config).unwrap();
        let mut commands = serde_json::Map::new();
        for name in names {
            let executable = root.join(format!("{name}.bin"));
            std::fs::write(&executable, b"fixture executable").unwrap();
            commands.insert(
                (*name).to_string(),
                serde_json::json!({
                    "executable": executable,
                    "argumentEncoding": "windows-native",
                    "sha256": format!("{:x}", sha2::Sha256::digest(b"fixture executable"))
                }),
            );
        }
        let capabilities =
            serde_json::json!({ "version": 1, "commands": commands, "denied": {} });
        std::fs::write(
            config.join("flint-capabilities.json"),
            serde_json::to_vec(&capabilities).unwrap(),
        )
        .unwrap();
    }

    /// C17: nested external commands debit the SAME request-wide process
    /// counter as top-level ones. Thirty-three spawns inside one command
    /// substitution must hit the 32-process ceiling; a nested runtime that
    /// minted its own budget would run all 33.
    #[test]
    fn c17_nested_external_spawns_share_the_parent_process_budget() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["fixture"]);
        let host = C17Host::new(&[("fixture", C17SpawnPlan::default())]);

        let body = vec!["fixture"; 33].join("; ");
        let error = execute(
            &format!("echo $({body})"),
            temp.path(),
            &config,
            &[],
            &host,
        )
        .unwrap_err();

        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(
            error.message.contains("request process count limit exceeded"),
            "{}",
            error.message
        );
        assert_eq!(
            host.spawns(),
            32,
            "the shared request counter must refuse the 33rd nested spawn"
        );
    }

    /// C17: every xargs batch dispatches through the same accounting state, so
    /// a per-child budget cannot exist. Thirty-three one-item batches must stop
    /// at the request's 32nd spawn.
    #[test]
    fn c17_xargs_children_share_one_process_budget() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["fixture"]);
        let host = C17Host::new(&[("fixture", C17SpawnPlan::default())]);

        let items = vec!["i"; 33].join(" ");
        let error = execute(
            &format!("echo '{items}' | xargs -n 1 fixture"),
            temp.path(),
            &config,
            &[],
            &host,
        )
        .unwrap_err();

        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(
            error.message.contains("request process count limit exceeded"),
            "{}",
            error.message
        );
        assert_eq!(host.spawns(), 32, "xargs children must share one budget");
    }
    /// C32: `xargs -r` / `--no-run-if-empty` suppresses the child entirely when the
    /// input yields no items. `parse_xargs` already recorded the flag into
    /// `no_run_if_empty`, but `run_xargs` discarded it and dispatched anyway, so
    /// `xargs -r touch marker` created the marker where the reference creates
    /// nothing. Reference: Git for Windows Bash 5.3.9 / GNU xargs 4.10.0, matrix
    /// pinned by `docs/convergence/P02-xargs-empty-input-probe.md`.
    #[test]
    fn c32_xargs_no_run_if_empty_suppresses_the_child_on_empty_input() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        // Zero children, status 0, no stdout -- including under the default
        // `echo`, which is the row that used to leak a stray newline.
        for command in [
            "printf '' | xargs -r",
            "printf '' | xargs -r echo",
            "printf '' | xargs -r echo SHOULD_NOT_RUN",
            "printf '' | xargs --no-run-if-empty echo",
        ] {
            let output = run_standalone(command, temp.path(), &config, &[]).unwrap();
            assert_eq!(output.shell_exit_code, 0, "{command}");
            assert_eq!(output.stdout, "", "{command}: -r emits no child output");
            assert_eq!(output.stderr, "", "{command}");
        }

        // `-r` composes with the batching options rather than being overridden
        // by them.
        for command in [
            "printf '' | xargs -n 1 -r echo",
            "printf '' | xargs -0 -r echo",
            "printf '' | xargs -I {} -r echo X{}Y",
        ] {
            let output = run_standalone(command, temp.path(), &config, &[]).unwrap();
            assert_eq!(output.shell_exit_code, 0, "{command}");
            assert_eq!(output.stdout, "", "{command}");
        }

        // A failing child is not run at all, so it cannot set the aggregate
        // status. Before the fix this row returned 123.
        let failing = run_standalone("printf '' | xargs -r false", temp.path(), &config, &[]).unwrap();
        assert_eq!(failing.shell_exit_code, 0, "-r must not run `false`");
    }

    /// C32: the suppressed form performs no child mutation. Without `-r` the
    /// same empty input still dispatches the child exactly once, so its effect
    /// is present -- this pair is the reference's own control.
    #[test]
    fn c32_xargs_no_run_if_empty_performs_no_child_mutation() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let marker = temp.path().join("marker");

        run_standalone("printf '' | xargs -r touch marker", temp.path(), &config, &[]).unwrap();
        assert!(!marker.exists(), "-r must not run the child");

        run_standalone("printf '' | xargs touch marker", temp.path(), &config, &[]).unwrap();
        assert!(marker.exists(), "without -r the child still runs once");
    }

    /// C32: empty input without `-r` still dispatches exactly once, using `echo`
    /// when no command is named, and aggregates a failing child to 123.
    #[test]
    fn c32_xargs_empty_input_without_r_still_dispatches_once() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        let defaulted = run_standalone("printf '' | xargs", temp.path(), &config, &[]).unwrap();
        assert_eq!(defaulted.shell_exit_code, 0);
        assert_eq!(defaulted.stdout, "\n");

        let failing = run_standalone("printf '' | xargs false", temp.path(), &config, &[]).unwrap();
        assert_eq!(failing.shell_exit_code, 123);

        // `-I` is line-oriented: with no lines there is nothing to substitute
        // into, so zero children run even without `-r`.
        let replaced =
            run_standalone("printf '' | xargs -I {} echo X{}Y", temp.path(), &config, &[]).unwrap();
        assert_eq!(replaced.shell_exit_code, 0);
        assert_eq!(replaced.stdout, "");
    }

    /// C32: GNU xargs does not stop at the first failing child, and reports one
    /// aggregate status rather than the last child's own code.
    #[test]
    fn c32_xargs_runs_every_batch_then_reports_one_aggregate_status() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        let output = run_standalone("printf 'a b' | xargs -n 1 wc", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 123);
        assert!(
            output.stderr.contains("wc: a:"),
            "first batch must still run: {}",
            output.stderr
        );
        assert!(
            output.stderr.contains("wc: b:"),
            "second batch must still run: {}",
            output.stderr
        );
    }

    /// C17: the suppressed form resolves no child capability and debits no
    /// process budget. Without `-r` the same input would spawn once.
    #[test]
    fn c32_xargs_no_run_if_empty_costs_no_child_process_budget() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["fixture"]);
        let host = C17Host::new(&[("fixture", C17SpawnPlan::default())]);

        let output =
            execute("printf '' | xargs -r fixture echo", temp.path(), &config, &[], &host).unwrap();
        assert_eq!(output.shell_exit_code, 0);
        assert_eq!(output.stdout, "");
        assert_eq!(host.spawns(), 0, "the suppressed child must not be spawned");

        let running =
            execute("printf '' | xargs fixture echo", temp.path(), &config, &[], &host).unwrap();
        assert_eq!(running.shell_exit_code, 0);
        assert_eq!(host.spawns(), 1, "without -r the child still spawns once");
    }

    /// C17: pipeline stages run in separate threads but share one `FlintIo`,
    /// so their spawns debit one request-wide counter. A 33-stage pipeline
    /// must stop at 32 spawns.
    #[test]
    fn c17_pipeline_stages_share_one_request_accounting_domain() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["fixture"]);
        let host = C17Host::new(&[("fixture", C17SpawnPlan::default())]);

        let pipeline = vec!["fixture"; 33].join(" | ");
        let error = execute(&pipeline, temp.path(), &config, &[], &host).unwrap_err();

        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(
            error.message.contains("request process count limit exceeded"),
            "{}",
            error.message
        );
        assert_eq!(host.spawns(), 32, "pipeline stages must share one budget");
    }

    /// C17: a command head that only becomes known after expansion (`$CMD`)
    /// dispatches through the same funnel and must debit the same counter.
    #[test]
    fn c17_expanded_command_heads_share_the_request_process_budget() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["fixture"]);
        let host = C17Host::new(&[("fixture", C17SpawnPlan::default())]);

        let calls = vec!["$CMD"; 33].join("; ");
        let error = execute(
            &format!("CMD=fixture; {calls}"),
            temp.path(),
            &config,
            &[],
            &host,
        )
        .unwrap_err();

        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(
            error.message.contains("request process count limit exceeded"),
            "{}",
            error.message
        );
        assert_eq!(host.spawns(), 32);
    }

    /// C17: wrapper children (`env`, `timeout`) dispatch through the same
    /// funnel and debit the same request-wide process counter. Thirty-four
    /// wrapper-wrapped spawns must stop at the request's 32nd.
    #[test]
    fn c17_wrapper_children_share_the_request_process_budget() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["fixture"]);
        let host = C17Host::new(&[("fixture", C17SpawnPlan::default())]);

        let pair = "env C17=1 fixture && timeout 1 fixture";
        let script = vec![pair; 17].join("; ");
        let error = execute(&script, temp.path(), &config, &[], &host).unwrap_err();

        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(
            error.message.contains("request process count limit exceeded"),
            "{}",
            error.message
        );
        assert_eq!(host.spawns(), 32, "wrapper children must share one budget");
    }

    /// C17: concurrent pipeline dispatches must not race the sanitized-`PATH`
    /// shim refresh. The refresh replaces Flint-owned shim files in place, and
    /// two stages replacing the same path at the same moment used to
    /// invalidate each other's identity-bound write authorization, failing one
    /// branch's nested dispatch ("undeclared Write effect"). Refresh is
    /// serialized now, so sixteen simultaneous refreshes must all succeed.
    #[test]
    fn c17_concurrent_dispatches_do_not_race_the_shim_refresh() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["fixture", "fixture2", "gater"]);
        let host = C17Host::new(&[]);
        let io = FlintIo::new(&host);
        let manifest = CapabilityManifest::load(&config, &io).unwrap();
        let failures = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| match manifest.sanitized_environment_for("fixture", &[], &io) {
                    Ok(_) => {}
                    Err(error) => {
                        failures.fetch_add(1, Ordering::Relaxed);
                        eprintln!("C17 concurrent refresh failed: {}", error.message);
                    }
                });
            }
        });
        assert_eq!(
            failures.load(Ordering::Relaxed),
            0,
            "concurrent shim refreshes must not fail each other"
        );
    }

    /// C17: the exact escape the review found. Stage 2 holds `timeout 10`
    /// around an xargs loop; a concurrent sibling enters and exits `timeout 30`
    /// while that loop is between children. With a request-global deadline slot
    /// the sibling's exit cleared the loop's deadline, so the second child
    /// reached `effective_timeout(None)` unbounded. Gates force exactly that
    /// interleaving with happens-before edges — no sleeps:
    ///
    ///   A pushes timeouts -> A child 1 (blocked) -> B enters/exits timeouts ->
    ///   C reads B's EOF -> C signals -> A child 1 returns -> A child 2.
    ///
    /// Every A child must stay bounded by A's own ~10s branch deadline.
    #[test]
    fn c17_concurrent_timeout_siblings_cannot_clear_each_other() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(
            &config,
            temp.path(),
            &["fixture", "fixture2", "fixture3", "gater"],
        );
        let host = C17Host::new(&[
            (
                "fixture",
                C17SpawnPlan {
                    gates: vec![
                        C17SpawnGate {
                            signal: Some("a_child".into()),
                            wait_for: Some(("c_done".into(), 1)),
                        },
                        C17SpawnGate::default(),
                    ],
                    ..Default::default()
                },
            ),
            ("fixture2", C17SpawnPlan::default()),
            (
                "fixture3",
                C17SpawnPlan {
                    gates: vec![C17SpawnGate {
                        signal: Some("c_done".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ),
            (
                "gater",
                C17SpawnPlan {
                    // B's word expansion runs before B's timeout scope, and the
                    // gate makes it wait for A's scope to exist.
                    gates: vec![C17SpawnGate {
                        wait_for: Some(("a_child".into(), 1)),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ),
        ]);

        execute(
            "echo one two \
             | timeout 10 xargs -n 1 fixture \
             | timeout 30 fixture2 $(gater) < /dev/null \
             | timeout 40 fixture3",
            temp.path(),
            &config,
            &[],
            &host,
        )
        .unwrap();

        let children = host.recorded_timeouts_for("fixture");
        assert_eq!(children.len(), 2, "both xargs children must spawn");
        for (index, timeout) in children.iter().enumerate() {
            let timeout = timeout.unwrap_or_else(|| {
                panic!(
                    "xargs child {index} ran unbounded: a concurrent sibling \
                     cleared this branch's `timeout 10` deadline"
                )
            });
            assert!(
                timeout <= Duration::from_secs(11),
                "xargs child {index} escaped its own `timeout 10` branch: {timeout:?}"
            );
        }

        let sibling = host.recorded_timeouts_for("fixture2");
        assert_eq!(sibling.len(), 1);
        let sibling = sibling[0].expect("the sibling must carry its own `timeout 30`");
        assert!(
            sibling >= Duration::from_secs(25),
            "the sibling's deadline was narrowed by another branch: {sibling:?}"
        );
        assert!(
            sibling <= Duration::from_secs(35),
            "the sibling's own `timeout 30` must win: {sibling:?}"
        );

        let watcher = host.recorded_timeouts_for("fixture3");
        assert_eq!(watcher.len(), 1);
        assert!(
            watcher[0].is_some_and(|value| value >= Duration::from_secs(35)),
            "the fourth stage must carry its own `timeout 40`: {:?}",
            watcher[0]
        );
    }

    /// C17: two concurrent pipeline siblings keep independent `timeout` scopes.
    /// `timeout 10` must not force the other branch down to 10s, and `timeout 30`
    /// must not widen the first branch to 30s. The gates hold both scopes live
    /// at once: A announces, B's gate waits for A's announcement, B announces,
    /// then A releases.
    #[test]
    fn c17_sibling_deadline_scopes_are_isolated() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["fixturea", "fixtureb", "gater2"]);
        let host = C17Host::new(&[
            (
                "fixturea",
                C17SpawnPlan {
                    gates: vec![C17SpawnGate {
                        signal: Some("a_branch".into()),
                        wait_for: Some(("b_branch".into(), 1)),
                    }],
                    ..Default::default()
                },
            ),
            (
                "gater2",
                C17SpawnPlan {
                    gates: vec![C17SpawnGate {
                        wait_for: Some(("a_branch".into(), 1)),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ),
            (
                "fixtureb",
                C17SpawnPlan {
                    gates: vec![C17SpawnGate {
                        signal: Some("b_branch".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ),
        ]);

        execute(
            "timeout 10 fixturea </dev/null | timeout 30 fixtureb $(gater2) </dev/null",
            temp.path(),
            &config,
            &[],
            &host,
        )
        .unwrap();

        let a = host.recorded_timeouts_for("fixturea");
        assert_eq!(a.len(), 1);
        let a = a[0].expect("A must carry its own `timeout 10`");
        assert!(
            a <= Duration::from_secs(11),
            "A was widened beyond its own `timeout 10`: {a:?}"
        );

        let b = host.recorded_timeouts_for("fixtureb");
        assert_eq!(b.len(), 1);
        let b = b[0].expect("B must carry its own `timeout 30`");
        assert!(
            b >= Duration::from_secs(25),
            "A's `timeout 10` narrowed the concurrent sibling: {b:?}"
        );
        assert!(b <= Duration::from_secs(35), "B's own deadline must win: {b:?}");

        // The gate substitution expands before B's timeout scope is entered,
        // so it is bounded by the request foreground budget only — GNU's own
        // argument-expansion order.
        let gater = host.recorded_timeouts_for("gater2");
        assert_eq!(gater.len(), 1);
        assert_eq!(
            gater[0], None,
            "a substitution in `timeout` arguments runs before the timeout scope"
        );
    }

    /// C17: an error raised inside the `timeout` scope (here the builtin
    /// checkpoint taking the 124 path) must still release the branch deadline.
    /// A leaked scope would silently bound later commands.
    #[test]
    fn c17_timeout_scope_is_released_after_an_early_error() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["fixture"]);
        let host = C17Host::new(&[("fixture", C17SpawnPlan::default())]);

        let output = execute(
            "timeout 0.2 sleep 30; fixture",
            temp.path(),
            &config,
            &[],
            &host,
        )
        .unwrap();
        assert_eq!(
            output.shell_exit_code, 0,
            "the branch must continue after the timeout reports 124"
        );
        let after_error = host.recorded_timeouts_for("fixture");
        assert_eq!(after_error.len(), 1);
        assert_eq!(
            after_error[0], None,
            "a stale `timeout` deadline leaked into a later branch command"
        );

        // The normal path releases the scope too.
        let host = C17Host::new(&[("fixture", C17SpawnPlan::default())]);
        execute("timeout 1 fixture; fixture", temp.path(), &config, &[], &host).unwrap();
        let fixture = host.recorded_timeouts_for("fixture");
        assert_eq!(fixture.len(), 2);
        assert!(
            fixture[0].is_some_and(|value| value <= Duration::from_secs(2)),
            "the first command must carry its own `timeout 1`: {:?}",
            fixture[0]
        );
        assert_eq!(
            fixture[1], None,
            "the scope must be released once `timeout` returns"
        );
    }

    /// C17: the foreground budget stays request-global. Concurrent siblings
    /// share it, and neither branch's own `timeout 600` can widen past it.
    #[test]
    fn c17_foreground_budget_stays_request_global_for_siblings() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["fixturea", "fixtureb"]);
        let host = C17Host::new(&[
            ("fixturea", C17SpawnPlan::default()),
            ("fixtureb", C17SpawnPlan::default()),
        ]);

        execute_with_deadline(
            "timeout 600 fixturea </dev/null | timeout 600 fixtureb </dev/null",
            temp.path(),
            &config,
            &[],
            &host,
            None,
            Some(Duration::from_millis(300)),
        )
        .unwrap();

        for stem in ["fixturea", "fixtureb"] {
            let recorded = host.recorded_timeouts_for(stem);
            assert_eq!(recorded.len(), 1);
            let timeout = recorded[0].unwrap_or_else(|| {
                panic!("{stem} received no timeout: the foreground budget must reach every sibling")
            });
            assert!(
                timeout <= Duration::from_secs(1),
                "{stem} escaped the request foreground budget: {timeout:?}"
            );
        }
    }

    /// C17: a command substitution cannot obtain a fresh output budget. With
    /// 63.5 MiB of the request's 64 MiB already observed, a nested body whose
    /// collected stdout is 1 MiB must cross the limit *inside* the nested
    /// execution; a per-substitution budget would let all 64.5 MiB through.
    #[test]
    fn c17_command_substitution_cannot_obtain_a_fresh_output_budget() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["filler", "nested"]);
        let host = C17Host::new(&[
            (
                "filler",
                C17SpawnPlan {
                    // 1016 chunks of 64 KiB = 63.5 MiB.
                    filler_bytes: 1016 * 64 * 1024,
                    ..Default::default()
                },
            ),
            (
                "nested",
                C17SpawnPlan {
                    returned_stdout: "y".repeat(1024 * 1024),
                    ..Default::default()
                },
            ),
        ]);

        let error = execute(
            "filler; echo $(nested)",
            temp.path(),
            &config,
            &[],
            &host,
        )
        .unwrap_err();

        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(
            error.message.contains("combined observed output limit exceeded"),
            "{}",
            error.message
        );
    }

    /// C17: substitution stdout is charged at its source and charged again when
    /// the parent routes that material to its own stdout — the selected
    /// Standalone accounting rule. The re-emission is what crosses here; mere
    /// capture (the assignment control) stays under the limit.
    #[test]
    fn c17_substitution_stdout_is_charged_again_when_the_parent_re_emits_it() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["filler", "nested"]);
        let host = C17Host::new(&[
            (
                "filler",
                C17SpawnPlan {
                    // 992 chunks of 64 KiB = 62 MiB.
                    filler_bytes: 992 * 64 * 1024,
                    ..Default::default()
                },
            ),
            (
                "nested",
                C17SpawnPlan {
                    returned_stdout: "y".repeat(1536 * 1024),
                    ..Default::default()
                },
            ),
        ]);

        // Re-emitted: 62 MiB + 1.5 MiB (source) + 1.5 MiB (parent output) > 64 MiB.
        let error = execute("filler; echo $(nested)", temp.path(), &config, &[], &host)
            .unwrap_err();
        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(
            error.message.contains("combined observed output limit exceeded"),
            "{}",
            error.message
        );

        // Captured but never re-emitted: the single source charge stays under.
        let captured = execute("filler; x=$(nested)", temp.path(), &config, &[], &host).unwrap();
        assert_eq!(captured.shell_exit_code, 0);
    }

    /// C17: nested stderr is charged at its source, and charged a second time
    /// only when the parent routes it back to an observed stdout/stderr
    /// stream. Redirecting the parent's stderr to a file skips the second
    /// charge — the exact selected Standalone semantics.
    #[test]
    fn c17_substitution_stderr_is_charged_again_only_when_the_parent_emits_it() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["filler", "stderry"]);
        let host = C17Host::new(&[
            (
                "filler",
                C17SpawnPlan {
                    // 992 chunks of 64 KiB = 62 MiB.
                    filler_bytes: 992 * 64 * 1024,
                    ..Default::default()
                },
            ),
            (
                "stderry",
                C17SpawnPlan {
                    returned_stderr: "e".repeat(1536 * 1024),
                    ..Default::default()
                },
            ),
        ]);

        // Parent emits the nested stderr: 62 + 1.5 + 1.5 > 64 MiB.
        let error = execute("filler; : $(stderry)", temp.path(), &config, &[], &host)
            .unwrap_err();
        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(
            error.message.contains("combined observed output limit exceeded"),
            "{}",
            error.message
        );

        // Parent redirects stderr to a file: only the source charge applies.
        let redirected = execute(
            "filler; : $(stderry) 2>nested-stderr.txt",
            temp.path(),
            &config,
            &[],
            &host,
        )
        .unwrap();
        assert_eq!(redirected.shell_exit_code, 0);
        assert_eq!(
            std::fs::metadata(temp.path().join("nested-stderr.txt"))
                .unwrap()
                .len(),
            1536 * 1024,
            "the file route must receive the nested stderr without a second charge"
        );
    }

    /// C17: every spawn consumes the tightest deadline still active on the
    /// request. A nested `timeout` must not widen the outer one, and `xargs`
    /// grandchildren — which arrive with no requested timeout — must still be
    /// bounded by the wrapping `timeout`'s deadline. Before this batch only
    /// the builtin route observed the command deadline; external children
    /// escaped both cases at the spawn boundary.
    #[test]
    fn c17_nested_timeout_cannot_extend_the_parent_deadline() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["fixture"]);

        // A nested `timeout 30` inside `timeout 1` must stay bounded by 1s.
        let host = C17Host::new(&[("fixture", C17SpawnPlan::default())]);
        execute("timeout 1 timeout 30 fixture", temp.path(), &config, &[], &host).unwrap();
        let recorded = host.recorded_timeouts();
        assert_eq!(recorded.len(), 1);
        let nested = recorded[0].expect("the spawn must carry the narrowed deadline");
        assert!(
            nested <= Duration::from_secs(2),
            "a nested timeout widened the parent deadline: {nested:?}"
        );

        // xargs children arrive with no requested timeout; the wrapping
        // `timeout`'s deadline must still bound them.
        let host = C17Host::new(&[("fixture", C17SpawnPlan::default())]);
        execute("timeout 1 xargs -n 1 fixture", temp.path(), &config, &[], &host).unwrap();
        let recorded = host.recorded_timeouts();
        assert_eq!(recorded.len(), 1);
        let child = recorded[0].expect("xargs children must inherit the active deadline");
        assert!(
            child <= Duration::from_secs(2),
            "an xargs child escaped the wrapping timeout: {child:?}"
        );

        // A request foreground budget bounds a nested timeout that asks longer.
        let host = C17Host::new(&[("fixture", C17SpawnPlan::default())]);
        execute_with_deadline(
            "timeout 600 fixture",
            temp.path(),
            &config,
            &[],
            &host,
            None,
            Some(Duration::from_millis(300)),
        )
        .unwrap();
        let recorded = host.recorded_timeouts();
        assert_eq!(recorded.len(), 1);
        let bounded = recorded[0].expect("the foreground budget must reach the spawn");
        assert!(
            bounded <= Duration::from_secs(2),
            "a nested timeout escaped the parent request budget: {bounded:?}"
        );

        // The inner, tighter scope also wins: the stack narrows both ways.
        let host = C17Host::new(&[("fixture", C17SpawnPlan::default())]);
        execute("timeout 10 timeout 1 fixture", temp.path(), &config, &[], &host).unwrap();
        let recorded = host.recorded_timeouts();
        assert_eq!(recorded.len(), 1);
        let inner = recorded[0].expect("the inner timeout must bound the spawn");
        assert!(
            inner <= Duration::from_secs(2),
            "the inner `timeout 1` must win over the outer `timeout 10`: {inner:?}"
        );
    }

    #[test]
    fn c17_parent_cancellation_reaches_nested_work() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["fixture"]);
        let host = C17Host::new(&[(
            "fixture",
            C17SpawnPlan {
                tail: vec![b"one".to_vec(), b"two".to_vec(), b"three".to_vec()],
                ..Default::default()
            },
        )]);
        let sink = Arc::new(C17CancelAfterFirstChunk::default());

        let error = execute_with_output_sink(
            "echo $(fixture); fixture",
            temp.path(),
            &config,
            &[],
            &host,
            Some(sink.clone()),
        )
        .unwrap_err();

        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(error.message.contains("command cancelled"), "{}", error.message);
        assert_eq!(
            host.emitted_chunks(),
            vec![1],
            "the nested spawn must stop at the parent's cancellation and the request must terminate before a later top-level spawn starts"
        );
        assert_eq!(sink.chunks.load(Ordering::Relaxed), 1);
    }

    /// C17: the chunk that crosses the request output limit is suppressed, not
    /// forwarded — through the production dispatch. The host may hand the sink
    /// one chunk more than the limit; the sink must refuse to forward it and
    /// must report cancellation so producers stop.
    #[test]
    fn c17_crossing_chunk_is_never_forwarded_through_the_request_sink() {
        const LIMIT: usize = 64 * 1024 * 1024;
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["fixture"]);
        let host = C17Host::new(&[(
            "fixture",
            C17SpawnPlan {
                filler_bytes: LIMIT - 4,
                tail: vec![b"1234".to_vec(), b"56".to_vec(), b"later".to_vec()],
                ..Default::default()
            },
        )]);
        let sink = Arc::new(C17ChunkLog::default());

        let error = execute_with_output_sink(
            "fixture",
            temp.path(),
            &config,
            &[],
            &host,
            Some(sink.clone()),
        )
        .unwrap_err();

        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(
            error.message.contains("combined observed output limit exceeded"),
            "{}",
            error.message
        );
        assert_eq!(
            sink.forwarded_filler(),
            (LIMIT - 4) as u64,
            "only the bytes that fit were forwarded"
        );
        assert_eq!(
            sink.interesting(),
            vec![b"1234".to_vec()],
            "the exactly-fitting chunk is forwarded; the crossing chunk is not"
        );
        assert_eq!(
            host.emitted_chunks(),
            vec![1026],
            "1024 filler chunks + the fitting chunk + the suppressed crossing \
             chunk; the later chunk must never be emitted"
        );
    }


    /// C17: a request-budget failure is authoritative through every nested
    /// runtime — it must not be rewritten as an ordinary shell status the
    /// parent can report as success.
    #[test]
    fn c17_limit_failure_survives_nested_runtimes() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["big"]);
        let host = C17Host::new(&[(
            "big",
            C17SpawnPlan {
                filler_bytes: 65 * 1024 * 1024,
                ..Default::default()
            },
        )]);

        // Inside `timeout`, the failure must not be rewritten as exit 124.
        let error = execute("timeout 30 big", temp.path(), &config, &[], &host).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(
            error.message.contains("combined observed output limit exceeded"),
            "{}",
            error.message
        );

        // Inside xargs, it must not become the aggregate child-failure status.
        let error = execute("echo x | xargs -n 1 big", temp.path(), &config, &[], &host)
            .unwrap_err();
        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(
            error.message.contains("combined observed output limit exceeded"),
            "{}",
            error.message
        );

        // Inside a substitution, it must not become a successful echo.
        let error = execute("echo $(big)", temp.path(), &config, &[], &host).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert!(
            error.message.contains("combined observed output limit exceeded"),
            "{}",
            error.message
        );
    }

    /// C17: request-wide counters belong to one top-level request. Exhausting
    /// the process or output allowance must not leak into the next request.
    #[test]
    fn c17_independent_requests_do_not_inherit_exhausted_counters() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        c17_capabilities(&config, temp.path(), &["fixture", "spend"]);
        let host = C17Host::new(&[
            ("fixture", C17SpawnPlan::default()),
            (
                "spend",
                C17SpawnPlan {
                    filler_bytes: 65 * 1024 * 1024,
                    ..Default::default()
                },
            ),
        ]);

        // Request 1 exhausts the 32-process allowance.
        let script = vec!["fixture"; 33].join("; ");
        let error = execute(&script, temp.path(), &config, &[], &host).unwrap_err();
        assert!(
            error.message.contains("request process count limit exceeded"),
            "{}",
            error.message
        );
        assert_eq!(host.spawns(), 32);

        // Request 2 starts with a full allowance.
        execute("fixture", temp.path(), &config, &[], &host).unwrap();
        assert_eq!(host.spawns(), 33);

        // Request 1 exhausts the observed-output allowance.
        let error = execute("spend", temp.path(), &config, &[], &host).unwrap_err();
        assert!(
            error.message.contains("combined observed output limit exceeded"),
            "{}",
            error.message
        );

        // Request 2 is not already over it.
        execute("fixture", temp.path(), &config, &[], &host).unwrap();
    }


    /// Every path under `root`, with file contents, so two sandboxes can be
    /// compared for what a command actually *did* rather than only what it
    /// printed. Directories are recorded with `None` so an empty directory that
    /// one side created and the other did not is a mismatch.
    ///
    /// Paths are normalised to `/` separators: the two sandboxes are different
    /// temp directories, so only the relative shape is comparable.
    fn snapshot_tree(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
        fn walk(root: &Path, at: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
            let Ok(entries) = std::fs::read_dir(at) else { return };
            for entry in entries.flatten() {
                let path = entry.path();
                let relative = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                if path.is_dir() {
                    out.insert(relative, None);
                    walk(root, &path, out);
                } else {
                    out.insert(relative, Some(std::fs::read(&path).unwrap_or_default()));
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    /// Compact rendering for a mismatch message — names plus content lengths,
    /// so a diff is readable without dumping file bodies into a panic.
    #[cfg(code_dweller_internal_flint_oracle)]
    fn tree_summary(tree: &BTreeMap<String, Option<Vec<u8>>>) -> Vec<String> {
        tree.iter()
            .map(|(path, content)| match content {
                None => format!("{path}/"),
                Some(bytes) => format!("{path}({})", bytes.len()),
            })
            .collect()
    }

    /// The oracle must score a Flint hard abort as a failed case, never skip it.
    ///
    /// A catastrophic execution failure is the *worst* class of divergence, and
    /// it is the one with no `{stdout, stderr, exit}` record to compare — so a
    /// harness that only grades normal results would let exactly the worst
    /// failures disappear. The runner's `Err` arms push a mismatch and return
    /// `false`; this pins that so a refactor cannot turn them into a skip.
    ///
    /// Uses a construct Flint refuses outright, and asserts the pairing the
    /// runner depends on: an error, and a non-zero-length diagnostic to report.
    /// Runtime conformance for the capability census.
    ///
    /// Reading `reject_unknown_flags` call sites out of the source prevents one
    /// kind of drift, but there is no single source pattern that defines what
    /// Flint accepts: `sed` normalises before checking, `find` validates in its
    /// predicate matcher, `xargs` owns a child boundary, `timeout` parses a
    /// duration, `awk` parses a program shape. Five mechanisms, five places.
    ///
    /// So the census grammar is *seeded* by extraction and *verified* here: for
    /// every case, what the census believes about acceptance must match what
    /// Flint actually does.
    ///
    /// **This proves surface classification only.** Flint agreeing with a
    /// description of itself says nothing about whether its behaviour is
    /// correct — that is the differential oracle's job, and letting this test
    /// stand in for it would be the implementation grading its own homework.
    /// One validated interpretation, three consumers — the template for the
    /// non-executing validation front door.
    ///
    /// A boolean validator is not enough for Protection 4. Three parsers can
    /// all agree that `sed -i.bak s/a/b/ f` is *accepted* while disagreeing
    /// about what it means: the guard normalises it, the builtin reads the
    /// suffix, and a census that re-parses could file it as plain `-i`. All
    /// three "agree", and the census is still wrong.
    ///
    /// So `validate_sed_argv` returns the interpretation, and the effect
    /// declaration, the builtin and the census all read that one value.
    #[test]
    fn one_validated_sed_interpretation_feeds_every_consumer() {
        use crate::flint::builtins::{sed_in_place_suffix, validate_sed_argv};

        let argv = |parts: &[&str]| parts.iter().map(|s| s.to_string()).collect::<Vec<_>>();

        // The suffix survives validation, and the normalised argv is what the
        // flag guard saw — not the raw form.
        let v = validate_sed_argv(&argv(&["-i.bak", "s/a/b/", "f.txt"])).unwrap();
        assert_eq!(v.in_place, Some(Some(".bak".to_string())));
        assert_eq!(v.normalized[0], "-i", "the guard sees a form it recognises");

        // Bare -i and no -i are distinguished, not collapsed.
        assert_eq!(validate_sed_argv(&argv(&["-i", "s/a/b/", "f"])).unwrap().in_place, Some(None));
        assert_eq!(validate_sed_argv(&argv(&["s/a/b/", "f"])).unwrap().in_place, None);

        // The effect declaration reads the same interpretation the builtin
        // does. If these ever diverge, the broker authorizes one path while the
        // builtin writes another.
        assert_eq!(
            sed_in_place_suffix(&argv(&["-i.bak", "s/a/b/", "f.txt"])),
            Some(Some(".bak".to_string()))
        );

        // Refusal is carried by the same call, so a consumer cannot read an
        // interpretation for an argv Flint would reject.
        assert!(validate_sed_argv(&argv(&["-E", "s/(a)/b/", "f"])).is_err());

        // End to end: the declared Write and the actual write agree, which is
        // what the shared interpretation buys.
        let temp = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        let config = cfg.path().join("config");
        run_standalone("printf 'one\\n' > s.txt", temp.path(), &config, &[]).unwrap();
        run_standalone("sed -i.bak 's/one/ONE/' s.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(
            run_standalone("cat s.txt", temp.path(), &config, &[]).unwrap().stdout,
            "ONE\n"
        );
        assert_eq!(
            run_standalone("cat s.txt.bak", temp.path(), &config, &[]).unwrap().stdout,
            "one\n"
        );
    }

    /// Protection 4 — corpus-wide conformance.
    ///
    /// Every distinct observed argv shape for the census-critical tools, run
    /// through Flint's authoritative non-executing interpretation. No command
    /// executes: observed shapes contain `rm`, redirections and network calls,
    /// so measuring by running them is not an option.
    ///
    /// The 19 hand-written conformance fixtures cover *known* parser
    /// boundaries. This proves the grammar holds for the whole corpus, not just
    /// the ugly cases someone already thought of — a 10,000th shape can no
    /// longer drift unnoticed.
    ///
    /// Boundary, unchanged: this establishes what Flint accepts, refuses and
    /// how it interprets argv structure. It proves nothing about semantic
    /// correctness. Flint agreeing with its own parser is not Flint proving its
    /// own behaviour.
    /// Shell-transformation certificates are earned the same way builtin ones
    /// are: their own cases, run against the reference shell.
    ///
    /// A mechanism that diverges is not granted, and its invocations fall to
    /// `UNPROVEN — shell transformation` rather than inheriting the proof of
    /// the builtin that happened to receive the resulting argv.
    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    #[cfg_attr(
        not(feature = "flint-heavy"),
        ignore = "Flint heavy acceptance -- cargo test --lib --features flint-heavy"
    )]
    fn shell_transformation_certificates_are_earned_by_differential() {
        use crate::flint::proof::SHELL_CERTIFICATES;

        let Some(bash) = reference_shell() else {
            return;
        };

        let mut report = Vec::new();
        for certificate in SHELL_CERTIFICATES {
            let cases = certificate.evidence.cases();
            assert!(
                cases.len() > 1,
                "{}: one case cannot establish a transformation class",
                certificate.id
            );
            let mut failures = Vec::new();
            let passed = differential_cases(&bash, &cases, certificate.id, &mut failures);
            report.push(serde_json::json!({
                "id": certificate.id,
                "mechanism": certificate.mechanism,
                "scope": certificate.evidence.scope().label(),
                "cases": cases.len(),
                "passed": passed,
                "granted": passed == cases.len(),
                "stateAxes": certificate.state_axes.iter().map(|a| a.name).collect::<Vec<_>>(),
                // A certificate whose state axes are preconditions the corpus
                // cannot establish is granted and still awards nothing.
                "unconditional": certificate.state_axes.iter().all(|a| match a.coverage {
                    crate::flint::proof::StateCoverage::Generalized { .. } => true,
                    crate::flint::proof::StateCoverage::Precondition { requires } =>
                        crate::flint::proof::corpus_can_establish(requires),
                }),
                "divergences": failures,
            }));
        }

        let out = serde_json::json!({
            "note": "Certificates for the shell transformation stage. A builtin \
                     certificate begins after argv exists, so `echo \"$HOME\"` needs \
                     evidence for the expansion as well as for echo. A mechanism that \
                     is not granted here leaves its invocations UNPROVEN no matter how \
                     well the receiving builtin is proven.",
            "certificates": report,
            "defectiveMechanisms": crate::flint::proof::defective_mechanisms(),
            "refusedMechanisms": crate::flint::proof::refused_mechanisms(),
        });
        verify_or_regenerate_oracle_json(
            "shell-certificates-v1.json",
            &out,
            OracleJsonFormat::PrettyNewline,
        );

        // Unlike the builtin certificates, a divergence here is RECORDED rather
        // than fatal: an unsupported transformation is a real finding, and the
        // ledger's job is to stop it inheriting proof, not to refuse to run.
        assert!(
            report.iter().any(|r| r["granted"].as_bool() == Some(true)),
            "no shell transformation is proven at all; the harness is broken rather than Flint"
        );
    }

    /// A correct builtin certificate cannot promote an invocation whose argv
    /// was produced by an unproven shell transformation.
    ///
    /// `echo` is the strongest builtin claim in the audit — a 60-case generated
    /// property certificate. It still must not carry `echo "$HOME"`, because
    /// the question there is what `$HOME` expanded to, and that certificate's
    /// domain starts with argv already produced.
    #[test]
    fn a_builtin_certificate_cannot_promote_an_unproven_shell_transformation() {
        use crate::flint::proof::{certificate_for, shell_scope, ShellScope};
        use crate::flint::validate::validate_builtin_argv;

        let granted = ["shell-assignment-derived"];
        // `~/logs` carries none of the characters echo's predicate screens for,
        // so the builtin certificate genuinely reaches it — which is the point.
        // The predicate is one guard; the ledger gate must be another, or a
        // transformation the predicate does not happen to spell would ride in
        // on the builtin's proof.
        let argv = vec!["~/logs".to_string()];
        let validated = validate_builtin_argv("echo", &argv).unwrap();

        assert_eq!(
            certificate_for("echo", &validated, &argv, false).map(|c| c.id),
            Some("echo-literal-arguments"),
            "this test is only meaningful while echo's certificate reaches this argv"
        );

        // The shell side is not proven, and that is what decides the verdict.
        assert_eq!(
            shell_scope(&["tilde".to_string()], &granted),
            ShellScope::Unproven,
            "tilde expansion has no certificate and must not read as proven"
        );
        assert_eq!(
            shell_scope(&["environment-variable".to_string()], &granted),
            ShellScope::Unproven,
            "an environment expansion with no certificate must not read as proven"
        );

        // Contrast: the same builtin certificate, over an argv no transformation
        // produced, is unaffected.
        assert_eq!(
            shell_scope(&["literal-or-quote-only".to_string()], &granted),
            ShellScope::LiteralOrQuoteOnly
        );
        // And an expansion that IS certified passes the shell stage.
        assert_eq!(
            shell_scope(&["assignment-derived".to_string()], &granted),
            ShellScope::Proven
        );
    }

    /// A known-bad shell transformation overrides otherwise-correct builtin
    /// proof.
    ///
    /// The case this was written for: `echo "$?"` once reached `echo` as two
    /// literal characters, which `echo` then printed perfectly. The invocation
    /// was still wrong, and the verdict had to come from the stage that failed
    /// rather than the stage that succeeded. That mechanism has since been
    /// repaired, and no statically detectable defective mechanism remains — so
    /// the precedence is exercised against a FABRICATED registry below rather
    /// than against production data that no longer contains a subject.
    #[test]
    fn a_known_bad_shell_transformation_overrides_builtin_proof() {
        use crate::flint::proof::{shell_scope, ShellScope};

        let every_shell_certificate: Vec<&str> = crate::flint::proof::SHELL_CERTIFICATES
            .iter()
            .map(|c| c.id)
            .collect();

        // A FABRICATED defect registry. `DEFECTIVE_MECHANISMS` is empty, so a
        // loop over it executes no assertion and passes for the wrong reason.
        // `shell_scope` is a one-line delegate to `shell_scope_against`, so
        // handing it a synthetic registry runs the production precedence.
        // These names exist nowhere in production.
        let defective = ["synthetic-defective"];
        let refused = ["synthetic-refused"];
        let scope = |mechanisms: &[&str]| {
            crate::flint::proof::shell_scope_against(
                &mechanisms.iter().map(|m| m.to_string()).collect::<Vec<_>>(),
                &every_shell_certificate,
                &defective,
                &refused,
            )
        };

        // A defect outranks every certificate, including all of them at once.
        assert_eq!(
            scope(&["synthetic-defective"]),
            ShellScope::Defect,
            "a registered defective mechanism must override any certificate"
        );
        // Mixed with a proven mechanism, the defect still decides.
        assert_eq!(scope(&["assignment-derived", "synthetic-defective"]), ShellScope::Defect);
        // Order within the invocation does not change the verdict.
        assert_eq!(scope(&["synthetic-defective", "assignment-derived"]), ShellScope::Defect);
        // A defect outranks a refusal: getting argv wrong is not the same
        // outcome as declining to build it, and the wrong one is charged.
        assert_eq!(scope(&["synthetic-refused", "synthetic-defective"]), ShellScope::Defect);
        // It outranks an unrecognised transformation too.
        assert_eq!(scope(&["other-active", "synthetic-defective"]), ShellScope::Defect);
        // `literal-or-quote-only` records that nothing transformed the command
        // and must not mask a mechanism that did.
        assert_eq!(scope(&["literal-or-quote-only", "synthetic-defective"]), ShellScope::Defect);
        // The contrast that makes the assertions above mean something: with the
        // defect absent, every one of these rows reaches a different verdict.
        assert_eq!(scope(&["assignment-derived"]), ShellScope::Proven);
        assert_eq!(scope(&["synthetic-refused"]), ShellScope::Refused);
        assert_eq!(scope(&["other-active"]), ShellScope::Unknown);
        assert_eq!(scope(&["literal-or-quote-only"]), ShellScope::LiteralOrQuoteOnly);

        // Production registrations, through the same function. This arm is
        // vacuous while the defect list is empty — which is why the synthetic
        // cases above exist rather than instead of them.
        for mechanism in crate::flint::proof::defective_mechanisms() {
            assert_eq!(
                shell_scope(&[mechanism.to_string()], &every_shell_certificate),
                ShellScope::Defect,
                "{mechanism} is registered defective and must override any certificate"
            );
        }
        for mechanism in crate::flint::proof::refused_mechanisms() {
            assert_eq!(
                shell_scope(&[mechanism.to_string()], &every_shell_certificate),
                ShellScope::Refused,
                "{mechanism} is declined outright, which is not the same as wrong"
            );
        }
        // An unrecognised mechanism is never proven, certificates or not.
        assert_eq!(
            shell_scope(&["no-such-mechanism".to_string()], &every_shell_certificate),
            ShellScope::Unproven
        );
        // An unrecognised transformation is never proven either.
        assert_eq!(
            shell_scope(&["other-active".to_string()], &every_shell_certificate),
            ShellScope::Unknown
        );
    }

    /// A known defect may not coexist with a certificate that would award its
    /// static form.
    ///
    /// This is the `cd nope` guard. The static proof key of `cd nope` is the
    /// key of every other single-relative-operand `cd`, so `cd-path-forms`
    /// *does* apply to it. What separates them is runtime state — whether the
    /// target exists — and an earlier draft excused that by saying existence
    /// "was never one of the certificate's axes".
    ///
    /// **A failed differential reveals a semantic axis whether or not the
    /// certificate declared it.** So for every defect that differs from a
    /// correct execution only by runtime state, any certificate reaching its
    /// static form must either prove that axis across its values, or declare a
    /// precondition excluding it — and a precondition the corpus cannot
    /// establish awards nothing.
    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn a_defect_cannot_coexist_with_a_certificate_that_awards_its_static_form() {
        use crate::flint::proof::{
            certificate_for, corpus_can_establish, state_scope, transfer_key, StateCoverage,
            StateScope, CERTIFICATES, DEMONSTRATED_DEFECTS,
        };
        use crate::flint::validate::validate_builtin_argv;

        let mut report = Vec::new();
        for defect in DEMONSTRATED_DEFECTS {
            let args: Vec<String> = defect.args.iter().map(|a| a.to_string()).collect();
            let validated = validate_builtin_argv(defect.tool, &args)
                .unwrap_or_else(|e| panic!("{}: witness argv is refused: {e:?}", defect.id));
            let static_key = transfer_key(defect.tool, &validated, &args, false);

            let mut overlapping = Vec::new();
            for certificate in CERTIFICATES {
                if !(certificate.applies)(defect.tool, &validated, &args, false) {
                    continue;
                }
                overlapping.push(certificate.id);

                if defect.dynamic_axis.is_empty() {
                    // Visible in argv, so the predicate itself must exclude it.
                    panic!(
                        "{} is statically detectable yet certificate {} still applies to it; \
                         narrow the predicate",
                        defect.id, certificate.id
                    );
                }
                match certificate
                    .state_axes
                    .iter()
                    .find(|a| a.name == defect.dynamic_axis)
                {
                    None => panic!(
                        "{}: certificate {} awards the static form `{static_key}` and never \
                         mentions the `{}` axis the defect turns on. Silence is not coverage — \
                         declare the axis as a precondition or prove it.",
                        defect.id, certificate.id, defect.dynamic_axis
                    ),
                    Some(axis) => match axis.coverage {
                        StateCoverage::Generalized { .. } => panic!(
                            "{}: certificate {} declares `{}` GENERALIZED, but this defect is a \
                             diverging value of exactly that axis. A generalized axis cannot \
                             have a diverging value.",
                            defect.id, certificate.id, defect.dynamic_axis
                        ),
                        StateCoverage::Precondition { requires } => assert!(
                            !corpus_can_establish(requires),
                            "{}: certificate {} requires `{requires}`, which the corpus claims \
                             it can establish — then it must also establish that this defect's \
                             state does not hold",
                            defect.id,
                            certificate.id
                        ),
                    },
                }
            }

            // What the census would actually do with this defect's own form.
            let awarded = certificate_for(defect.tool, &validated, &args, false);
            let scope = state_scope(defect.tool, awarded);
            report.push(serde_json::json!({
                "id": defect.id,
                "staticProofKey": static_key,
                "dynamicAxis": if defect.dynamic_axis.is_empty() { "none (visible in argv)" } else { defect.dynamic_axis },
                "corpusCanObserveThatState": !defect.dynamic_axis.is_empty()
                    && corpus_can_establish(defect.dynamic_axis),
                "overlappingCertificates": overlapping,
                "resultingStateScope": scope.label(),
                "wouldBeAwardedTrueNative": scope != StateScope::Unknown
                    && defect.dynamic_axis.is_empty(),
            }));
        }

        let out = serde_json::json!({
            "note": "For each demonstrated defect: the static proof key the census \
                     derives for it, the runtime-state axis that distinguishes it, \
                     whether the corpus can observe that state, and which certificates \
                     reach the same static form.",
            "defects": report,
        });
        verify_or_regenerate_oracle_json(
            "defect-overlap-v1.json",
            &out,
            OracleJsonFormat::PrettyNewline,
        );
    }

    /// A generalized axis must be backed by cases that actually vary it, and a
    /// `property` certificate must be a generated domain rather than a
    /// hand-picked list wearing the word.
    #[test]
    fn certificate_evidence_matches_the_scope_it_claims() {
        use crate::flint::proof::{Evidence, Expect, StateCoverage, CERTIFICATES};

        for certificate in CERTIFICATES {
            let cases = certificate.evidence.cases();

            for axis in certificate.state_axes {
                if let StateCoverage::Generalized { witnesses } = axis.coverage {
                    assert!(
                        witnesses.len() > 1,
                        "{}: axis `{}` claims generalization from {} witness(es); one value is \
                         not a range",
                        certificate.id,
                        axis.name,
                        witnesses.len()
                    );
                    for witness in witnesses {
                        assert!(
                            cases.iter().any(|c| c.contains(witness)),
                            "{}: axis `{}` claims generalization witnessed by `{witness}`, \
                             which no case contains",
                            certificate.id,
                            axis.name
                        );
                    }
                }
            }

            // PREFLIGHT. Every case must exercise the form the certificate
            // grants, and that is decidable HERE -- it needs the validator and
            // nothing else. This used to live inside the differential, so
            // finding that one case of 49 was the wrong shape cost a full
            // ten-minute oracle run. The offending case is NAMED, because
            // "48 of 49" is a symptom rather than a diagnosis.
            let uncovered: Vec<&String> = cases
                .iter()
                .filter(|case| !case_exercises(case, certificate))
                .collect();
            assert!(
                uncovered.is_empty(),
                "{}: {} of {} cases do not exercise the form this certificate grants, \
                 so the evidence does not cover the claim. First offender:\n    {}",
                certificate.id,
                uncovered.len(),
                cases.len(),
                uncovered.first().map(|c| c.as_str()).unwrap_or(""),
            );

            if let Evidence::Property { domain, invariant, partitions, .. } = &certificate.evidence {
                assert!(
                    !domain.is_empty() && !invariant.is_empty(),
                    "{}: a property certificate must declare its domain and its invariant",
                    certificate.id
                );
                // A generated domain produces more cases than anyone enumerates
                // by hand, and re-running it must produce the same ones.
                assert!(
                    cases.len() >= 30,
                    "{}: {} cases is a hand-picked list, not a generated domain — relabel it \
                     MATRIX or generate the domain",
                    certificate.id,
                    cases.len()
                );
                assert_eq!(
                    cases,
                    certificate.evidence.cases(),
                    "{}: generation must be deterministic or the evidence cannot be re-checked",
                    certificate.id
                );
                let distinct: std::collections::BTreeSet<&String> = cases.iter().collect();
                assert!(
                    distinct.len() * 10 >= cases.len() * 9,
                    "{}: generated cases are mostly duplicates ({} distinct of {})",
                    certificate.id,
                    distinct.len(),
                    cases.len()
                );

                // Count and uniqueness are hygiene: they say the generator ran.
                // Only the declared partitions say it covered the domain the
                // certificate claims, and only the absent ones say what the
                // certificate deliberately does NOT generalize over.
                assert!(
                    partitions.len() >= 4,
                    "{}: a property certificate must declare the partitions of its domain",
                    certificate.id
                );
                for partition in *partitions {
                    let hits = cases.iter().filter(|c| (partition.hit)(c)).count();
                    match partition.expect {
                        Expect::AtLeastOne => assert!(
                            hits > 0,
                            "{}: declared partition `{}` was never generated; the domain                              claims coverage the cases do not have",
                            certificate.id,
                            partition.name
                        ),
                        Expect::None => assert_eq!(
                            hits, 0,
                            "{}: partition `{}` is declared out of scope but the generator                              produced {hits} case(s) in it — the certificate would prove                              more than its domain admits",
                            certificate.id, partition.name
                        ),
                    }
                }
            }
        }
    }

    // These witnesses must remain positive regressions after retiring their
    // stale negative registry entries. No wider certificate credit follows.
    #[test]
    fn repaired_historical_defect_witnesses_stay_fixed() {
        let cd = c23_fresh_run("printf x > afile && cd afile/deeper");
        assert_eq!(cd.shell_exit_code, 1, "FLINT-CD-004");
        assert_eq!(cd.stderr, "cd: afile/deeper: Not a directory\n", "FLINT-CD-004");
        for (id, command, stdout) in [
            ("FLINT-WC-003", r"printf 'alpha beta\ngamma\n' > f && wc -lw < f", " 2  3\n"),
            ("FLINT-TAIL-002", r"printf 'a\nb\nc' > f && tail -n 1 f", "c"),
            ("FLINT-SORT-002", r"printf 'b\na\nc\na\n' > f && sort -n f", "a\na\nb\nc\n"),
        ] {
            let out = c23_fresh_run(command);
            assert_eq!(out.shell_exit_code, 0, "{id}");
            assert_eq!(out.stderr, "", "{id}");
            assert_eq!(out.stdout, stdout, "{id}");
        }
    }

    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn repaired_historical_stream_witnesses_match_gnu() {
        let bash = reference_shell().expect("reference Bash required");
        for (id, command) in [
            ("FLINT-WC-003", r"printf 'alpha beta\ngamma\n' > f && wc -lw < f"),
            ("FLINT-TAIL-002", r"printf 'a\nb\nc' > f && tail -n 1 f"),
            ("FLINT-SORT-002", r"printf 'b\na\nc\na\n' > f && sort -n f"),
        ] {
            if let Some(failure) = differential_case(&bash, command, id) {
                panic!("{failure}");
            }
        }
    }

    /// Every registered false-native class still diverges from the reference.
    ///
    /// The mirror of the certificate test, and it fails in the opposite
    /// direction: a defect that has been fixed must be **removed** from the
    /// registry, not left standing as a claim nothing checks. An audit that can
    /// only accumulate findings is not measuring anything.
    ///
    /// Every one of these was found by a certificate matrix rather than by the
    /// fixture corpus — generating a parameter sweep reached input shapes and
    /// flag combinations no hand-written fixture had in 163 tries.
    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn demonstrated_false_native_classes_still_diverge() {
        use crate::flint::proof::DEMONSTRATED_DEFECTS;

        let Some(bash) = reference_shell() else {
            return;
        };

        let mut fixed = Vec::new();
        let mut report = Vec::new();
        for defect in DEMONSTRATED_DEFECTS {
            let mut ignored = Vec::new();
            let diverges = !differential_agrees(&bash, defect.witness, &mut ignored, defect.id);
            if !diverges {
                fixed.push(defect.id);
            }
            report.push(serde_json::json!({
                "id": defect.id,
                "witness": defect.witness,
                "flint": defect.flint,
                "reference": defect.reference,
                "staticallyDetectable": defect.statically_detectable,
                "stillDiverges": diverges,
            }));
        }

        let out = serde_json::json!({
            "note": "Forms Flint accepts and gets wrong, each with a witness command \
                     that diverges from GNU bash. Found by the certificate matrices, \
                     not by the fixture corpus. A defect whose witness stops diverging \
                     must be removed from the registry.",
            "defects": report,
        });
        verify_or_regenerate_oracle_json(
            "demonstrated-defects-v1.json",
            &out,
            OracleJsonFormat::PrettyNewline,
        );

        assert!(
            fixed.is_empty(),
            "these registered defects no longer diverge and must be removed from \
             DEMONSTRATED_DEFECTS: {fixed:?}"
        );
    }

    /// Every generalization certificate is earned against the reference shell.
    ///
    /// A certificate lets one fixture's evidence cross a parameter — `head -20`
    /// standing for `head -5`, `cd sub` standing for `cd ../other`. That licence
    /// must come from differential evidence, never from reading the source and
    /// noticing one code path serves every value. So each certificate ships its
    /// own case matrix, every case runs against bash, and a single divergence
    /// fails this test rather than quietly narrowing what was claimed.
    ///
    /// Two properties are asserted beyond "the cases pass":
    ///
    /// 1. every generated case must itself satisfy the certificate's `applies`
    ///    predicate — otherwise the evidence covers something other than what
    ///    the certificate grants;
    /// 2. the matrix must actually vary the parameter it names, so a
    ///    single-case certificate cannot claim invariance.
    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    #[cfg_attr(
        not(feature = "flint-heavy"),
        ignore = "Flint heavy acceptance -- cargo test --lib --features flint-heavy"
    )]
    fn generalization_certificates_are_earned_by_differential() {
        use crate::flint::proof::{ProofScope, CERTIFICATES};

        let Some(bash) = reference_shell() else {
            return;
        };

        let mut report = Vec::new();
        let mut failures = Vec::new();

        for certificate in CERTIFICATES {
            let cases = certificate.evidence.cases();
            assert!(
                cases.len() > 1,
                "{}: a certificate claiming invariance needs a matrix, not one case",
                certificate.id
            );

            // Coverage is settled by the cheap preflight in
            // `certificate_evidence_matches_the_scope_it_claims`, which needs no
            // subprocess. Recomputed here only so the artifact still reports it.
            let covered = cases.iter().filter(|case| case_exercises(case, certificate)).count();

            let passed = differential_cases(&bash, &cases, certificate.id, &mut failures);

            report.push(serde_json::json!({
                "id": certificate.id,
                "scope": certificate.scope().label(),
                "parameters": certificate.parameters,
                "cases": cases.len(),
                "passed": passed,
                "predicateCovered": covered,
                "granted": passed == cases.len(),
            }));
        }

        let granted: Vec<&serde_json::Value> = report
            .iter()
            .filter(|r| r["granted"].as_bool() == Some(true))
            .collect();

        let out = serde_json::json!({
            "note": "Generalization certificates, each earned by running its own case \
                     matrix against GNU bash. A certificate is the ONLY way proof \
                     transfers beyond an exact form; without one, differing semantic \
                     parameters remain distinct proof keys.",
            "certificates": report,
            "granted": granted.len(),
        });
        verify_or_regenerate_oracle_json(
            "certificates-v1.json",
            &out,
            OracleJsonFormat::PrettyNewline,
        );

        assert!(
            failures.is_empty(),
            "{} certificate case(s) diverged from the reference; a certificate cannot \
             outlive its evidence — narrow the predicate or drop the certificate:\n{}",
            failures.len(),
            failures.join("\n")
        );
        assert_eq!(
            granted.len(),
            CERTIFICATES.len(),
            "every certificate in force must be granted by its own matrix"
        );
        // ProofScope::Exact is the default and is never granted by a
        // certificate; a certificate claiming it would be a no-op wearing the
        // name of a licence.
        assert!(
            CERTIFICATES.iter().all(|c| c.scope() != ProofScope::Exact),
            "a certificate may not claim exact scope"
        );
    }

    /// Split a case segment into words, honouring quotes.
    ///
    /// `split_whitespace` turns `cd 'two words'` into two operands, which made
    /// the spaced-path case look as though it did not exercise the certificate
    /// it was written for. The harness has to read a command the way the shell
    /// does or it cannot check what the evidence covers.
    fn quoted_words(segment: &str) -> Vec<String> {
        let mut words = Vec::new();
        let mut current = String::new();
        let mut started = false;
        let mut quote: Option<char> = None;
        for ch in segment.chars() {
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => current.push(ch),
                None if ch == '\'' || ch == '"' => {
                    quote = Some(ch);
                    started = true;
                }
                None if ch.is_whitespace() => {
                    if started {
                        words.push(std::mem::take(&mut current));
                        started = false;
                    }
                }
                None => {
                    current.push(ch);
                    started = true;
                }
            }
        }
        if started {
            words.push(current);
        }
        words
    }

    /// Git for Windows ships the reference shell; without it the differential
    /// tests are skipped rather than silently passing.
    fn reference_shell() -> Option<PathBuf> {
        let candidates: Vec<PathBuf> = if cfg!(windows) {
            [
                r"C:\Program Files\Git\bin\bash.exe",
                r"C:\Program Files\Git\usr\bin\bash.exe",
            ]
            .iter()
            .map(PathBuf::from)
            .collect()
        } else {
            vec![PathBuf::from("bash")]
        };
        let bash = candidates.into_iter().find(|p| p.exists() || !cfg!(windows))?;
        let mut command = std::process::Command::new(&bash);
        crate::windows_spawn::mark_no_window(&mut command);
        command.arg("--version").output().ok()?;
        Some(bash)
    }

    /// Does this case actually run the form its certificate grants?
    ///
    /// A case may place the certified invocation anywhere -- the `cd` matrix
    /// ends in `pwd`, because a cwd change is only observable through something
    /// that reads the cwd afterwards -- so every segment is checked and any one
    /// of them counts.
    fn case_exercises(case: &str, certificate: &crate::flint::proof::Certificate) -> bool {
        use crate::flint::validate::validate_builtin_argv;
        command_segments(case).iter().any(|segment| {
            let words: Vec<String> = quoted_words(segment);
            let Some((tool, args)) = words.split_first() else {
                return false;
            };
            let piped = case.contains(&format!("| {tool} "));
            validate_builtin_argv(tool, args)
                .is_ok_and(|validated| (certificate.applies)(tool, &validated, args, piped))
        })
    }

    /// Split a case into the commands the shell would run, respecting quotes.
    ///
    /// The naive version split on `&&`, `|` and `;` unconditionally, which is
    /// correct until a program operand CONTAINS one: `sed -n '2,3p;7,8p' f`
    /// became `sed -n '2,3p` and `7,8p' f`, neither of which validates, and a
    /// certificate over multi-clause programs was reported as covering none of
    /// its own cases. A quoted separator belongs to the operand, exactly as it
    /// does in the shell that actually runs the case.
    fn command_segments(case: &str) -> Vec<String> {
        let mut segments = Vec::new();
        let mut current = String::new();
        let mut quote: Option<char> = None;
        let bytes: Vec<char> = case.chars().collect();
        let mut index = 0;
        while index < bytes.len() {
            let ch = bytes[index];
            match quote {
                Some(open) => {
                    if ch == open {
                        quote = None;
                    }
                    current.push(ch);
                    index += 1;
                }
                None => {
                    if ch == '\'' || ch == '"' {
                        quote = Some(ch);
                        current.push(ch);
                        index += 1;
                    } else if ch == ';' || ch == '|' {
                        segments.push(std::mem::take(&mut current));
                        // `&&` and `||` are two characters; one extra skip.
                        if index + 1 < bytes.len() && bytes[index + 1] == ch {
                            index += 1;
                        }
                        index += 1;
                    } else if ch == '&' {
                        segments.push(std::mem::take(&mut current));
                        if index + 1 < bytes.len() && bytes[index + 1] == '&' {
                            index += 1;
                        }
                        index += 1;
                    } else {
                        current.push(ch);
                        index += 1;
                    }
                }
            }
        }
        segments.push(current);
        segments
    }

    /// Run one command in both shells and compare all four observable
    /// dimensions. Same comparison the corpus oracle uses, so a certificate is
    /// held to the standard the fixtures are.
    fn differential_agrees(
        bash: &Path,
        command: &str,
        failures: &mut Vec<String>,
        label: &str,
    ) -> bool {
        match differential_case(bash, command, label) {
            Some(failure) => {
                failures.push(failure);
                false
            }
            None => true,
        }
    }

    /// Git Bash on Windows can reinterpret consecutive backslashes passed
    /// as a native -c argument. Keep the reference script outside the measured
    /// working tree and transmit its exact bytes via a file instead.
    fn reference_output(bash: &Path, script: &str, cwd: &Path) -> std::io::Result<std::process::Output> {
        let source = tempfile::tempdir()?;
        let file = source.path().join("oracle.sh");
        std::fs::write(&file, script.as_bytes())?;
        let mut command = std::process::Command::new(bash);
        crate::windows_spawn::mark_no_window(&mut command);
        command.args(["--noprofile", "--norc"]).arg(file)
            .env("LC_ALL", "C").env("LANG", "C").current_dir(cwd).output()
    }

    /// One differential case, decided in isolation: `None` when Flint and the
    /// reference shell agree on stdout, stderr, exit status and the resulting
    /// file tree, otherwise the rendered mismatch.
    ///
    /// Split out of `differential_agrees` so a case can be decided without
    /// holding a `&mut` accumulator, which is what lets the certificate banks
    /// run their cases concurrently.
    fn differential_case(bash: &Path, command: &str, label: &str) -> Option<String> {
        let bash_temp = tempfile::tempdir().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let config_root = tempfile::tempdir().unwrap();
        let config = config_root.path().join("config");

        let expected = reference_output(bash, command, bash_temp.path())
            .unwrap();

        match run_standalone(command, temp.path(), &config, &[]) {
            Ok(actual) => {
                let bash_tree = snapshot_tree(bash_temp.path());
                let flint_tree = snapshot_tree(temp.path());
                let matches = actual.shell_exit_code == expected.status.code().unwrap_or(1)
                    && actual.stdout.as_bytes() == expected.stdout.as_slice()
                    && actual.stderr.as_bytes() == expected.stderr.as_slice()
                    && bash_tree == flint_tree;
                if matches {
                    return None;
                }
                Some(format!(
                    "  [{label}] {command}\n     flint=({:?},{:?},{}) bash=({:?},{:?},{}) tree={}",
                    actual.stdout,
                    actual.stderr,
                    actual.shell_exit_code,
                    String::from_utf8_lossy(&expected.stdout),
                    String::from_utf8_lossy(&expected.stderr),
                    expected.status.code().unwrap_or(1),
                    if bash_tree == flint_tree { "same" } else { "DIFFERS" }
                ))
            }
            Err(error) => Some(format!("  [{label}] {command}\n     flint error: {error:?}")),
        }
    }

    #[test]
    #[ignore = "explicit Flint differential verification requires Git Bash"]
    fn tr_and_reference_transport_match_gnu() {
        use crate::flint::validate::{validate_builtin_argv, ValidatedInvocation};
        let bash = reference_shell().expect("reference Bash required");
        let cases = [
            r"printf 'a\r\nb\t\a\0\n' | tr -cd '\11\12\40-\176'",
            r"printf 'a\tB\r\n' | tr -c '[:print:]' '\n'",
            r"printf 'a\nB\t\001' | tr -dc '[:print:]'",
            r"printf 'a\tB' | tr --complement --delete '[:print:]'",
            r"printf 'a\\\\z\n' | grep -iE 'a\\\\z'",
            r"printf '%s\n' 'a\\z' 'no-match' | grep -iE 'a\\\\z'",
        ];
        for command in cases {
            if let Some(failure) = differential_case(&bash, command, "tr-reference-repair") { panic!("{failure}"); }
        }
        for args in [
            vec!["-cd", r"\11\12\40-\176"],
            vec!["-c", "[:print:]", r"\n"],
            vec!["--delete", "[:upper:]"],
        ] {
            let args: Vec<String> = args.into_iter().map(str::to_string).collect();
            assert!(matches!(validate_builtin_argv("tr", &args), Ok(ValidatedInvocation::Tr)));
        }
        for args in [vec!["-s", "a"], vec!["-d", "[:unsupported:]"]] {
            let args: Vec<String> = args.into_iter().map(str::to_string).collect();
            assert!(validate_builtin_argv("tr", &args).is_err());
        }
    }

    #[test]
    #[ignore = "explicit Flint differential verification requires Git Bash"]
    fn diff_and_multi_source_copy_match_gnu() {
        let bash = reference_shell().expect("reference Bash required");
        let cases = [
            "printf 'alpha\\nbeta\\n' > a; printf 'alpha\\ngamma\\n' > b; diff a b",
            "printf 'a\\n' > a; printf 'b\\n' > b; diff -q a b",
            "printf 'a\\n' > a; printf 'b\\n' > b; diff --brief a b",
            "printf 'a\\n' > a; printf 'b\\n' > b; diff -r a b",
            "printf 'a\\n' > a; printf 'b\\n' > b; touch -t 202001010101 a b; diff -u a b",
            "printf 'a' > a; printf 'a\\n' > b; diff a b",
            "mkdir -p a/sub b/sub; printf 'a\\n' > a/sub/x; printf 'b\\n' > b/sub/x; printf 'unique' > b/extra; diff -r a b",
            "mkdir -p a/sub b/sub; printf 'a\\n' > a/sub/x; printf 'b\\n' > b/sub/x; diff -rq a b",
            "mkdir dst; printf 'one' > a; printf 'two' > b; cp a b dst",
            "mkdir -p dir dst; printf 'one' > dir/a; printf 'two' > b; cp -r dir b dst",
            "mkdir dst; printf 'one' > a; cp a dst",
        ];
        for command in cases {
            if let Some(failure) = differential_case(&bash, command, "diff-copy-repair") { panic!("{failure}"); }
        }
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("dst")).unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let args = ["a", "b", "dst"].map(str::to_string);
        authorize_builtin_effects("cp", &args, temp.path(), None, &io);
        let writes: Vec<_> = io.declared_path_effects().into_iter()
            .filter(|e| e.kind == EffectKind::Write).collect();
        assert_eq!(writes.len(), 3);
        assert!(writes.iter().all(|e| !e.recursive));
        for name in ["dst", "dst/a", "dst/b"] {
            assert!(writes.iter().any(|e| e.path == temp.path().join(name)));
        }
        let io = FlintIo::new(&host);
        let args = ["-r", "--label", "ignored-label", "a", "b"].map(str::to_string);
        authorize_builtin_effects("diff", &args, temp.path(), None, &io);
        let reads = io.declared_path_effects();
        assert_eq!(reads.len(), 2);
        assert!(reads.iter().all(|e| e.kind == EffectKind::Read && e.recursive));
        assert!(crate::flint::validate::validate_builtin_argv("diff", &["--unknown".to_string()]).is_err());
    }

    #[test]
    #[ignore = "explicit shared stdin differential requires Git Bash"]
    fn repeated_stdin_operands_match_gnu() {
        let bash=reference_shell().expect("reference Bash required");
        for command in [
            "printf '1\\n2\\n3\\n' | paste - -",
            "printf '1\\n2\\n3\\n' | paste -s - -",
            "printf '1\\n2\\n3' | paste - - -",
            "printf 'a\\nb\\nc\\nd\\n' | paste -d , - -",
            "printf 'x\\ny\\n' > f; printf '1\\n2\\n3\\n' | paste - f -",
            "printf '' | paste -s - -",
            "printf '1\\n2\\n3\\n' | cat - -",
            "printf '1\\n2\\n3\\n' | nl - -",
            "printf '1\\n2\\n3\\n' | comm - -",
        ] {
            if let Some(failure)=differential_case(&bash,command,"shared-stdin") {panic!("{failure}");}
        }
    }

    #[test]
    #[ignore = "explicit GNU regex and default recursive search differential"]
    fn gnu_regex_and_implicit_recursive_grep_match_reference() {
        let bash=reference_shell().expect("reference Bash required");
        for command in [
            r#"printf 'needle\nother\n' > f; grep -rn needle"#,
            r#"printf 'needle\nother\n' > f; grep -rl needle"#,
            r#"printf 'needle\nother\n' > f; printf 'needle stdin\n' | grep -rn needle"#,
            r#"printf 'needle\nother\n' > f; printf 'needle stdin\n' | grep -rn needle -"#,
            r#"printf 'needle\nother\n' > f; grep -rn needle ."#,
            r#"printf 'needle\nother\n' > f; grep -rn -A 1 needle"#,
            r#"printf 'alpha\nbeta\n' | grep '\`alpha'"#,
            r#"printf 'alpha\nbeta\n' | grep "alpha\\'""#,
            r#"printf '$x\nother\n' | grep '$x'"#,
            r#"printf 'a$b\nother\n' | grep 'a$b'"#,
            r#"printf 'a^b\nother\n' | grep 'a^b'"#,
            r#"printf 'a\nb\n' | grep '^\(a\|b\)$'"#,
            r#"printf 'b)\nother\n' | grep -E 'a|b)'"#,
            r#"printf 'a?\nother\n' | grep -E 'a\?'"#,
            r#"printf 'a?\nother\n' | grep 'a\?'"#,
            r#"printf '$x\nother\n' | sed 's#$x#replaced#'"#,
            r#"printf 'a\nother\n' | sed 's/a/\$x/'"#,
            r#"printf 'abc9\nother\n' | grep '^[[:alpha:]]\+[0-9]$'"#,
            // GNU BRE leading repetition, and escaped ordinary letters.
            r#"printf '+++\nother\n++\n+\n' | grep -v '^\+\+\+'"#,
            r#"printf 'r\n1\nother\n' | grep -c '\r'"#,
            r#"printf 'd\n1\nddd\n555\nx\n' | grep -E '^\d+$|^x$'"#,
            r#"printf '+a\na\n+b\n' | grep '^\(\+a\)$'"#,
            r#"printf '+b\nb\na\n' | grep '^a\|\+b$'"#,
            r#"printf '*\na\n\n' | grep '^*$'"#,
            r#"printf '{1}\na\n1\n' | grep '^\{1\}$'"#,
            r#"printf 'a\naa\naaa\n' | grep '^a\{2\}$'"#,

            r#"printf 'd\n1\n\\\n' | grep '^[\d]$'"#,
            r#"printf 'd\n1\n\\\n' | grep -E '^[\d]$'"#,
            r#"printf 'd\n1\nr\nn\nt\nA\nz\n' | grep -E '\d|\r|\n|\t|\A|\z'"#,
            r#"printf 'd\n1\nr\n' | sed 's/\d/X/g'"#,
            r#"printf 'a\tb\n' | sed 's/\t/X/g'"#,
            r#"printf '+++\nother\n' | sed 's/^\+\+\+/X/'"#,

        ] {
            if let Some(failure)=differential_case(&bash,command,"gnu-expression-regression"){panic!("{failure}");}
        }
    }

    /// Small, public subset of the internal differential fixtures. Explicitly
    /// exercised by public verification with a real reference shell.
    #[test]
    #[ignore = "explicit public differential verification requires Git Bash"]
    fn public_flint_differential_fixtures() {
        let bash = if cfg!(windows) {
            [r"C:\Program Files\Git\bin\bash.exe", r"C:\Program Files\Git\usr\bin\bash.exe"]
                .into_iter().map(PathBuf::from).find(|path| path.is_file())
                .expect("public differential verification requires Git for Windows Bash")
        } else {
            PathBuf::from("bash")
        };
        let probe = std::process::Command::new(&bash).arg("--version").output()
            .expect("reference Bash must be executable");
        assert!(probe.status.success(), "reference Bash failed its version probe");
        let cases: Vec<serde_json::Value> = serde_json::from_str(
            include_str!("../../flint-public-fixtures/differential-v1.json"),
        ).expect("public fixture JSON");
        assert_eq!(cases.len(), 23, "public fixture count drift");
        let mut ids = std::collections::HashSet::new();
        let mut failures = Vec::new();
        for case in &cases {
            let id = case["id"].as_str().expect("fixture id");
            let command = case["command"].as_str().expect("fixture command");
            assert!(ids.insert(id), "duplicate fixture {id}");
            differential_agrees(&bash, command, &mut failures, id);
        }
        assert!(failures.is_empty(), "public differential failures:\n{}", failures.join("\n"));
        println!("public Flint differential fixtures: {}/{} passed", cases.len(), cases.len());
    }

    /// Heavyweight Flint acceptance must not drift back into the default gate.
    ///
    /// The default `cargo test --lib` ran for 14 minutes because three tests
    /// crossed the WHOLE proof registry with a reference-shell subprocess per
    /// case: 1,034 generalization certificate cases, 677 oracle fixtures and the
    /// shell transformation bank. Everything else in the suite finished in under
    /// a minute. Nothing marked them as different in kind, so they were simply
    /// billed to every developer who touched a button in the UI.
    ///
    /// This is the structural rule that keeps them out, stated so a NEW heavy
    /// test cannot be added without noticing: a test that walks a full
    /// certificate registry or the fixture corpus AND spawns the reference shell
    /// belongs to the heavy bank and must carry the `flint-heavy` gate.
    ///
    /// Cheap tests are deliberately NOT caught by it, and both halves matter:
    /// `certificate_evidence_matches_the_scope_it_claims` walks every
    /// certificate but never spawns a shell, and
    /// `demonstrated_false_native_classes_still_diverge` spawns a shell but only
    /// for six witnesses. Both stay in the normal gate, which is the point --
    /// the expensive thing is the PRODUCT of the two, not either alone.
    #[test]
    fn heavy_flint_acceptance_stays_out_of_the_default_test_gate() {
        const SOURCE: &str = include_str!("executor.rs");
        const GATE: &str = "feature = \"flint-heavy\"";
        // Walking the whole proof surface...
        const BULK: &[&str] = &["CERTIFICATES", "SHELL_CERTIFICATES", "cases-v1.json"];
        // ...with a reference-shell subprocess per case.
        const SPAWNS_REFERENCE: &[&str] =
            &["differential_cases(", "differential_agrees(", "differential_case("];

        // The bank as it stands. Listed as well as derived so that DELETING the
        // gate is caught even if someone also removes the marker that makes the
        // structural rule fire.
        const HEAVY: &[&str] = &[
            "differential_oracle_language_semantics_meet_frozen_floors",
            "generalization_certificates_are_earned_by_differential",
            "shell_transformation_certificates_are_earned_by_differential",
        ];
        // This test NAMES every heavy test and quotes the markers it looks for,
        // so it matches itself on every rule it applies. It is judged by the
        // gate it enforces, not by the strings it carries.
        const SELF: &str = "heavy_flint_acceptance_stays_out_of_the_default_test_gate";

        // Each `#[test]` and everything up to the next one: the attributes that
        // introduce a test, then the body it owns. A test is identified by the
        // function its OWN block defines, never by a name it merely mentions.
        let tests: Vec<(String, &str, &str)> = SOURCE
            .split("#[test]")
            .skip(1)
            .filter_map(|block| {
                let open = block.find("fn ")?;
                let name: String =
                    block[open + 3..].chars().take_while(|c| *c != '(').collect();
                Some((name, &block[..open], &block[open..]))
            })
            .collect();

        for wanted in HEAVY {
            let (_, head, _) = tests
                .iter()
                .find(|(name, _, _)| name == wanted)
                .unwrap_or_else(|| panic!("{wanted} no longer exists"));
            assert!(
                head.contains(GATE),
                "{wanted} lost its `flint-heavy` gate -- it would run in the default \
                 `cargo test --lib` again and put the 14 minutes back"
            );
        }

        for (name, head, body) in &tests {
            if name == SELF {
                continue;
            }
            // `probe_bench` is a bench rather than a guard and carries a plain
            // `#[ignore]`; it never runs by default either way.
            if head.contains("#[ignore") && !head.contains(GATE) {
                continue;
            }
            let bulk = BULK.iter().any(|marker| body.contains(marker));
            let spawns = SPAWNS_REFERENCE.iter().any(|marker| body.contains(marker));
            if bulk && spawns {
                assert!(
                    head.contains(GATE),
                    "{name} crosses a full proof registry AND spawns the reference \
                     shell, which is the heavy bank's shape. Gate it with\n    \
                     #[cfg_attr(not(feature = \"flint-heavy\"), ignore = \"...\")]\n\
                     and add it to this test's HEAVY list, or the default \
                     `cargo test --lib` pays for it."
                );
            }
        }
    }

    /// How many differential cases may be in flight at once.
    ///
    /// Each worker holds a live bash process, a Flint interpreter and three
    /// temp directories, and these banks already carry one unexplained
    /// resource-related abort, so the pool is capped well below the core count
    /// rather than left unbounded.
    #[cfg(code_dweller_internal_flint_oracle)]
    const DIFFERENTIAL_WORKERS: usize = 8;

    /// Decide many differential cases at once, returning how many agreed and
    /// appending every mismatch to `failures` IN CASE ORDER.
    ///
    /// Concurrency is sound here because a case was already self-contained:
    /// `differential_case` gives bash and Flint their own fresh temp
    /// directories, hands bash its working directory through
    /// `Command::current_dir` rather than a process-wide `chdir`, and builds a
    /// new `StandaloneHost` per call. Nothing under `flint` holds global mutable
    /// state, and nothing here reads or writes an environment variable. The only
    /// thing the sequential loop provided was ordered accumulation, which the
    /// case index restores exactly -- so the pass count and the failure list are
    /// byte-identical to a serial run whatever order the workers finish in.
    #[cfg(code_dweller_internal_flint_oracle)]
    fn differential_cases(
        bash: &Path,
        cases: &[String],
        label: &str,
        failures: &mut Vec<String>,
    ) -> usize {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Mutex;

        let cursor = AtomicUsize::new(0);
        let collected: Mutex<Vec<(usize, Option<String>)>> =
            Mutex::new(Vec::with_capacity(cases.len()));
        let workers = std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(2)
            .min(DIFFERENTIAL_WORKERS)
            .min(cases.len().max(1));

        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| loop {
                    let index = cursor.fetch_add(1, Ordering::Relaxed);
                    let Some(command) = cases.get(index) else { break };
                    let outcome = differential_case(bash, command, label);
                    collected.lock().unwrap().push((index, outcome));
                });
            }
        });

        let mut collected = collected.into_inner().unwrap();
        collected.sort_by_key(|(index, _)| *index);
        let mut passed = 0usize;
        for (_, outcome) in collected {
            match outcome {
                Some(failure) => failures.push(failure),
                None => passed += 1,
            }
        }
        passed
    }

    /// What each differential fixture actually proves, as semantic proof keys.
    ///
    /// A fixture promotes only the class it exercised. Grading transfer by flag
    /// set credited `grep -E 'a(b|c)+$'` to a fixture that ran `grep -E foo`,
    /// and credited `sleep` with sleeping on the strength of it exiting 0.
    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn fixtures_promote_only_the_semantic_classes_they_exercise() {
        use crate::flint::proof::{classification_key, transfer_key};
        use crate::flint::validate::{validate_builtin_argv, ValidatedInvocation};
        use std::collections::BTreeSet;

        #[derive(Deserialize)]
        struct Row {
            id: String,
            tool: String,
            argv: Vec<String>,
            piped: bool,
        }
        #[derive(Deserialize)]
        struct Fixtures {
            rows: Vec<Row>,
        }

        let fixtures: Fixtures =
            serde_json::from_str(include_str!("../../flint-oracle/fixture-argv-v1.json")).unwrap();

        let mut proven: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut unprovable: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut refused_in_fixture = 0usize;

        for row in &fixtures.rows {
            match validate_builtin_argv(&row.tool, &row.argv) {
                Ok(ValidatedInvocation::NoValidator) => {}
                Ok(interpretation) => {
                    let key = classification_key(&row.tool, &interpretation, &row.argv, row.piped);
                    if key.provable_by_oracle() {
                        let exact = transfer_key(&row.tool, &interpretation, &row.argv, row.piped);
                        proven.entry(exact).or_default().insert(row.id.clone());
                    } else {
                        // The fixture runs and passes, but every dimension it
                        // compares is blind to the behaviour the key names.
                        unprovable
                            .entry(key.id())
                            .or_default()
                            .push(format!("{:?}", key.unmeasured()));
                    }
                }
                // A fixture may deliberately exercise a refusal; it proves the
                // refusal, not the form.
                Err(_) => refused_in_fixture += 1,
            }
        }

        assert!(
            !proven.is_empty(),
            "no fixture established any semantic class — the mapping is broken"
        );
        assert!(
            !unprovable.is_empty(),
            "expected at least the timing-dependent classes to be unprovable;              if this fires the observable model stopped discriminating"
        );

        let out = serde_json::json!({
            "note": "EXACT-FORM proof transfer keys each differential fixture establishes.                      A fixture proves the form it ran and nothing broader; anything wider                      requires a generalization certificate. A key appears under                      `unprovableByOracle` when the fixture passes but the oracle compares no                      dimension that could distinguish correct from incorrect behaviour.",
            "fixtureInvocations": fixtures.rows.len(),
            "provenKeys": proven.len(),
            "unprovableKeys": unprovable.len(),
            "refusedInsideFixtures": refused_in_fixture,
            "proven": proven,
            "unprovableByOracle": unprovable,
        });
        verify_or_regenerate_oracle_json(
            "fixture-proof-keys-v1.json",
            &out,
            OracleJsonFormat::PrettyNewline,
        );
    }

    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn every_observed_argv_shape_is_classified_by_flints_own_interpretation() {
        use crate::flint::proof::{
            certificate_for, classification_key, demonstrated_defect_for, state_scope,
            transfer_key,
        };
        use crate::flint::validate::{validate_builtin_argv, ValidatedInvocation};

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Shape {
            tool: String,
            argv: Vec<String>,
            weight: u64,
            /// Which shell transformations had to run to produce this argv.
            /// The builtin stage begins after these; `echo "$HOME"` cannot
            /// inherit `echo`'s proof for the expansion that made its argument.
            #[serde(default)]
            shell_mechanisms: Vec<String>,
            /// Portion of `weight` arriving through a command whose shell path
            /// is already defective — an unexpanded special parameter. Carried
            /// through untouched so the verdict ledger can charge a
            /// before-validation failure against the shape it spoils.
            weight_argv_corrupted: u64,
            weight_downstream: u64,
            /// Whether the observed invocation was preceded by `|`. Read from
            /// the corpus rather than guessed from the argv: `head -c 3` looks
            /// like it has a file operand named `3`.
            piped: bool,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Observed {
            distinct_argv_shapes: usize,
            shapes: Vec<Shape>,
        }

        let observed: Observed =
            serde_json::from_str(include_str!("../../flint-oracle/observed-argv-v1.json")).unwrap();
        assert_eq!(
            observed.shapes.len(),
            observed.distinct_argv_shapes,
            "the extract's own count must match its rows"
        );

        #[derive(Default, Clone)]
        struct Tally {
            accepted: usize,
            unguarded: usize,
            refused: usize,
            unknown: usize,
            child_boundaries: usize,
            weighted_accepted: u64,
            weighted_unguarded: u64,
            weighted_refused: u64,
            weighted_unknown: u64,
        }
        let mut per_tool: BTreeMap<String, Tally> = BTreeMap::new();

        for shape in &observed.shapes {
            let tally = per_tool.entry(shape.tool.clone()).or_default();
            match validate_builtin_argv(&shape.tool, &shape.argv) {
                Ok(ValidatedInvocation::NoValidator) => {
                    tally.unknown += 1;
                    tally.weighted_unknown += shape.weight;
                }
                // Accepted, but by a builtin with no flag guard at all. Counted
                // apart from guarded acceptance because nothing refused it —
                // and "nothing refused it" is not evidence that it is supported.
                Ok(ValidatedInvocation::Unguarded) => {
                    tally.unguarded += 1;
                    tally.weighted_unguarded += shape.weight;
                }
                Ok(interpretation) => {
                    tally.accepted += 1;
                    tally.weighted_accepted += shape.weight;
                    if interpretation.child_argv().is_some() {
                        tally.child_boundaries += 1;
                    }
                }
                Err(_) => {
                    tally.refused += 1;
                    tally.weighted_refused += shape.weight;
                }
            }
        }

        // Every table closes. A shape that is neither accepted, refused nor
        // explicitly unknown would mean the classifier silently dropped it —
        // the failure mode that made three earlier census attempts unusable.
        let mut report = String::from(
            "\n  tool        shapes  accepted  refused  unknown  child-bnd   weighted\n",
        );
        let (mut total, mut acc, mut ref_, mut unk) = (0usize, 0usize, 0usize, 0usize);
        for (tool, t) in &per_tool {
            let shapes = t.accepted + t.unguarded + t.refused + t.unknown;
            report.push_str(&format!(
                "  {:<10}{:>8}{:>10}{:>9}{:>9}{:>11}{:>11}\n",
                tool,
                shapes,
                t.accepted,
                t.refused,
                t.unknown,
                t.child_boundaries,
                t.weighted_accepted
                    + t.weighted_unguarded
                    + t.weighted_refused
                    + t.weighted_unknown
            ));
            total += shapes;
            acc += t.accepted + t.unguarded;
            ref_ += t.refused;
            unk += t.unknown;
        }
        report.push_str(&format!(
            "  {:<10}{:>8}{:>10}{:>9}{:>9}\n",
            "TOTAL", total, acc, ref_, unk
        ));

        assert_eq!(
            acc + ref_ + unk,
            total,
            "classification must close: accepted + refused + unknown != shapes{report}"
        );
        assert_eq!(
            total,
            observed.shapes.len(),
            "every observed shape must receive a classification{report}"
        );

        // UNKNOWN is a real result and may be non-zero while grammars are being
        // written — but it must be *reported*, never absorbed. If this fires,
        // publish the count and exclude those shapes from capability totals.
        assert_eq!(
            unk, 0,
            "shapes with no non-executing validator remain; they must be excluded from \
             capability totals rather than guessed at{report}"
        );

        // Guard against a vacuous pass: both outcomes must actually occur.
        assert!(
            acc > 0 && ref_ > 0,
            "conformance needs both outcomes represented{report}"
        );

        // Child boundaries are part of the interpretation, not a side note.
        let wrappers: usize = per_tool
            .iter()
            .filter(|(tool, _)| *tool == "xargs" || *tool == "timeout")
            .map(|(_, t)| t.child_boundaries)
            .sum();
        assert!(
            wrappers > 0,
            "xargs/timeout must expose where child argv begins{report}"
        );

        // Emit the classification for the capability ledger. The refusal reason
        // comes from Flint's own error, so the ledger buckets by what Flint
        // actually said rather than by a heuristic reading of the flags — the
        // mistake that made three earlier refusal censuses unusable.
        let mut rows = Vec::new();
        for shape in &observed.shapes {
            let validated = validate_builtin_argv(&shape.tool, &shape.argv);
            let (classification, reason) = match &validated {
                Ok(ValidatedInvocation::NoValidator) => ("UNKNOWN", String::new()),
                Ok(ValidatedInvocation::Unguarded) => ("ACCEPTED_UNGUARDED", String::new()),
                Ok(_) => ("ACCEPTED", String::new()),
                Err(error) => ("REFUSED_RECOGNIZED", error.message.clone()),
            };
            // The proof key is the semantic class a fixture would have to
            // exercise to establish this invocation — derived from Flint's own
            // interpretation, so the census cannot disagree with dispatch about
            // what the command means.
            let (proof_key, unmeasured, transfer, certificate, defect, state) = match &validated {
                Ok(interpretation) => {
                    let key = classification_key(
                        &shape.tool,
                        interpretation,
                        &shape.argv,
                        shape.piped,
                    );
                    let unmeasured: Vec<String> = key
                        .unmeasured()
                        .iter()
                        .map(|o| format!("{o:?}"))
                        .collect();
                    // The classification key groups demand. Only the transfer
                    // key -- or a certificate -- may move evidence.
                    let transfer = transfer_key(
                        &shape.tool,
                        interpretation,
                        &shape.argv,
                        shape.piped,
                    );
                    let awarding =
                        certificate_for(&shape.tool, interpretation, &shape.argv, shape.piped);
                    // Runtime state decides whether ANY evidence transfers, so
                    // it is computed here rather than left to the ledger.
                    let scope = state_scope(&shape.tool, awarding);
                    let certificate = awarding.map(|c| (c.id, c.scope().label()));
                    let defect =
                        demonstrated_defect_for(&shape.tool, interpretation, &shape.argv)
                            .map(|d| d.id);
                    (key.id(), unmeasured, transfer, certificate, defect, scope.label())
                }
                Err(_) => (String::new(), Vec::new(), String::new(), None, None, "n/a"),
            };
            rows.push(serde_json::json!({
                "tool": shape.tool,
                "argv": shape.argv,
                "weight": shape.weight,
                "weightArgvCorrupted": shape.weight_argv_corrupted,
                "weightDownstream": shape.weight_downstream,
                "piped": shape.piped,
                "classification": classification,
                "reason": reason,
                "classificationKey": proof_key,
                "transferKey": transfer,
                "certificate": certificate.map(|(id, _)| id),
                "certificateScope": certificate.map(|(_, scope)| scope),
                "demonstratedDefect": defect,
                "stateScope": state,
                "shellMechanisms": shape.shell_mechanisms,
                "requiredStateAxes": crate::flint::proof::tool_state_axes(&shape.tool),
                "unmeasuredObservables": unmeasured,
            }));
        }
        let out = serde_json::json!({
            "note": "Per-shape classification from Flint's own non-executing interpretation. \
                     Refusal reasons are Flint's error messages, not inferred from the flags.",
            "distinctShapes": rows.len(),
            "accepted": acc,
            "refusedRecognized": ref_,
            "unknown": unk,
            "rows": rows,
        });
        verify_or_regenerate_oracle_json(
            "census-classification-v1.json",
            &out,
            OracleJsonFormat::Compact,
        );

        println!("{report}");
    }

    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn census_grammar_agrees_with_flint_about_what_it_accepts() {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Case {
            tool: String,
            argv: Vec<String>,
            expect: String,
            #[serde(default)]
            capability: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Fixture {
            cases: Vec<Case>,
        }

        let fixture: Fixture =
            serde_json::from_str(include_str!("../../flint-oracle/census-conformance-v1.json"))
                .unwrap();

        let temp = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        let config = cfg.path().join("config");
        // A tiny fixture tree so accepted forms have something to work on.
        run_standalone(
            "printf 'b\\na\\n' > f.txt; mkdir -p sub; printf 'x' > sub/a.rs",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();

        let mut disagreements = Vec::new();
        for case in &fixture.cases {
            let command = format!("{} {}", case.tool, case.argv.join(" "));
            let outcome = run_standalone(&command, temp.path(), &config, &[]);
            // "Accepted" means Flint ran the form. A non-zero exit is still
            // acceptance — `grep` finding nothing is not a refusal.
            let accepted = outcome.is_ok();
            let expected_accepted = match case.expect.as_str() {
                "ACCEPTED" => true,
                "REFUSED_RECOGNIZED" => false,
                other => {
                    disagreements.push(format!("{command}: census says {other}, which needs a rule here"));
                    continue;
                }
            };
            if accepted != expected_accepted {
                disagreements.push(format!(
                    "{command}: census says {} ({}), Flint {}",
                    case.expect,
                    case.capability.as_deref().unwrap_or("-"),
                    if accepted { "accepted it" } else { "refused it" }
                ));
            }
        }

        assert!(
            disagreements.is_empty(),
            "the census grammar has drifted from Flint:\n  {}",
            disagreements.join("\n  ")
        );

        // Guard against a vacuous pass. If every case were refused — a broken
        // fixture tree, a config that denies everything — the loop above agrees
        // with itself and proves nothing. Both outcomes must actually occur.
        let accepted = fixture.cases.iter().filter(|c| c.expect == "ACCEPTED").count();
        let refused = fixture.cases.iter().filter(|c| c.expect == "REFUSED_RECOGNIZED").count();
        assert!(
            accepted >= 3 && refused >= 3,
            "conformance needs both outcomes represented: {accepted} accepted, {refused} refused"
        );
        assert_eq!(
            accepted + refused,
            fixture.cases.len(),
            "every case must carry a classification the runtime check understands — \
             an UNKNOWN row fails census completeness rather than being skipped"
        );
    }

    #[test]
    fn oracle_scores_a_flint_abort_as_a_mismatch() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        let config = cfg.path().join("config");

        // `eval` is permanently denied, so this aborts rather than returning a
        // comparable result — the same shape as any hard failure.
        let outcome = run_standalone("eval 'echo hi'", temp.path(), &config, &[]);
        let error = outcome.expect_err("fixture must abort for this test to mean anything");

        // What the runner does with it: format a mismatch line and score false.
        let recorded = format!("case-id: Flint error: {error:?}");
        assert!(recorded.contains("Flint error:"));
        assert!(
            recorded.len() > "case-id: Flint error: ".len(),
            "an abort must carry a reportable diagnostic, not an empty record"
        );
    }

    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    #[cfg_attr(
        not(feature = "flint-heavy"),
        ignore = "Flint heavy acceptance -- cargo test --lib --features flint-heavy"
    )]
    fn differential_oracle_language_semantics_meet_frozen_floors() {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct OracleCase {
            id: String,
            families: Vec<String>,
            command: String,
            /// WS-E: spec'd divergences (e.g. `windows-paths`) assert the
            /// Flint-specific contract directly instead of comparing to bash.
            #[serde(default)]
            divergence: Option<String>,
            #[serde(default)]
            expect: Option<OracleExpectation>,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct OracleExpectation {
            stdout: String,
            exit_code: i32,
        }

        let bash = if cfg!(windows) {
            [
                r"C:\Program Files\Git\bin\bash.exe",
                r"C:\Program Files\Git\usr\bin\bash.exe",
            ]
            .into_iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())
        } else {
            Some(PathBuf::from("bash"))
        };
        let Some(bash) = bash else { return; };
        let mut probe = std::process::Command::new(&bash);
        crate::windows_spawn::mark_no_window(&mut probe);
        if probe
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }

        let cases: Vec<OracleCase> =
            serde_json::from_str(include_str!("../../flint-oracle/cases-v1.json")).unwrap();
        let corpus: serde_json::Value =
            serde_json::from_str(include_str!("../../flint-oracle/corpus-v1.json")).unwrap();
        // The corpus records the case count it was generated with; a mismatch
        // means cases-v1.json and corpus-v1.json drifted out of sync.
        assert_eq!(
            cases.len() as u64,
            corpus["oracleFixtures"]["count"].as_u64().unwrap(),
            "cases-v1.json count must match corpus-v1.json oracleFixtures.count"
        );

        // One case, decided in isolation: whether it matched, and any notes it
        // produced.
        //
        // Parallel-safe for exactly the reasons `differential_case` is -- fresh
        // temp directories per case, bash's working directory passed through
        // `Command::current_dir` rather than a process-wide `chdir`, a new
        // `StandaloneHost` per call, and no global mutable state under `flint`.
        // The verdict and its notes are a function of the case alone, so the
        // scoring fold below reproduces the sequential result exactly.
        fn oracle_case(bash: &Path, case: &OracleCase) -> (bool, Vec<String>) {
            let mut mismatches: Vec<String> = Vec::new();
            // Bash and Flint each get a fresh cwd (fixtures like `mkdir` are
            // not idempotent), and the Flint config dir lives outside the
            // case cwd so enumerating builtins (`find`) never see it.
            let bash_temp = tempfile::tempdir().unwrap();
            let temp = tempfile::tempdir().unwrap();
            let config_root = tempfile::tempdir().unwrap();
            let config = config_root.path().join("config");
            // The reference gets the machine's real PATH, so a case that drives
            // an external program is comparing bash-with-python against
            // Flint-without-it, and the divergence it reports is the missing
            // grant rather than the language semantics the case was written to
            // pin. Product execution does not bootstrap trust from PATH, so the
            // approval has to be explicit here exactly as it is in every other
            // test that runs a real executable.
            //
            // Granted per case from the case's own text: the bank is not
            // entitled to a standing grant for a program it never invokes.
            for program in ["python"] {
                if case.command.contains(program) {
                    grant_test_programs(&config, &[program]);
                }
            }
            if let Some(divergence) = &case.divergence {
                // Divergence class: bash is not the referee here — the case
                // embeds the versioned Flint contract.
                let expectation = case.expect.as_ref().unwrap_or_else(|| {
                    panic!("divergence case {} ({divergence}) must embed expect", case.id)
                });
                let matches = match run_standalone(&case.command, temp.path(), &config, &[]) {
                    Ok(actual) => {
                        let matches = actual.stdout == expectation.stdout
                            && actual.shell_exit_code == expectation.exit_code;
                        if !matches {
                            mismatches.push(format!(
                                "{}: Flint=({:?},{}) contract=({:?},{})",
                                case.id,
                                actual.stdout,
                                actual.shell_exit_code,
                                expectation.stdout,
                                expectation.exit_code
                            ));
                        }
                        matches
                    }
                    Err(error) => {
                        mismatches.push(format!("{}: Flint error: {error:?}", case.id));
                        false
                    }
                };
                return (matches, mismatches);
            }
            // Flint claims GNU behaviour *in the C locale* (FLINT-LS-001), so
            // the reference must be pinned to it. Without this the collation
            // used by `ls` and `sort` is whatever the machine happens to be set
            // to, and a passing fixture proves something unreproducible.
            let expected = reference_output(&bash, &case.command, bash_temp.path())
                .unwrap_or_else(|error| {
                    // A fixture the reference cannot even be handed -- an
                    // embedded NUL, for instance -- must name itself. This used
                    // to panic with only an OS error, which says nothing about
                    // which of 146 cases was malformed.
                    panic!("oracle case {} could not be run by the reference: {error}", case.id)
                });
            let matches = match run_standalone(&case.command, temp.path(), &config, &[]) {
                Ok(actual) => {
                    // Output is three channels; a command's meaning is not.
                    // `sed -i` that never touches the file produces exactly the
                    // stdout, stderr and exit code of one that does — that was
                    // the FLINT-SED-001 bug, and a stdout-only oracle would have
                    // called it proven. So the resulting trees are compared too.
                    let bash_tree = snapshot_tree(bash_temp.path());
                    let flint_tree = snapshot_tree(temp.path());
                    if bash_tree != flint_tree {
                        mismatches.push(format!(
                            "{}: filesystem state differs — bash={:?} flint={:?}",
                            case.id,
                            tree_summary(&bash_tree),
                            tree_summary(&flint_tree)
                        ));
                    }
                    let matches = actual.shell_exit_code == expected.status.code().unwrap_or(1)
                        && actual.stdout.as_bytes() == expected.stdout.as_slice()
                        && actual.stderr.as_bytes() == expected.stderr.as_slice()
                        && bash_tree == flint_tree;
                    if !matches {
                        mismatches.push(format!(
                            "{}: Flint=({:?},{:?},{}) bash=({:?},{:?},{})",
                            case.id,
                            actual.stdout,
                            actual.stderr,
                            actual.shell_exit_code,
                            String::from_utf8_lossy(&expected.stdout),
                            String::from_utf8_lossy(&expected.stderr),
                            expected.status.code().unwrap_or(1)
                        ));
                    }
                    matches
                }
                // INVARIANT: every case produces a verdict. Flint failing to
                // return a comparable result is itself a failed differential,
                // never a skipped or unscored case.
                //
                // This is what makes a hard abort gradeable at all. FLINT-MISSING-001
                // -- `cat nope.txt` aborting the run where bash prints a
                // diagnostic and returns 1 -- surfaced here as a mismatch, not
                // as a case that quietly went missing. The bug survived because
                // no fixture had ever named a file that was not there, not
                // because the harness would have looked away.
                //
                // Guarded by `oracle_scores_a_flint_abort_as_a_mismatch`, so a
                // future refactor cannot turn this branch into a skip and hide
                // the worst class of failure.
                Err(error) => {
                    mismatches.push(format!("{}: Flint error: {error:?}", case.id));
                    false
                }
            };
            (matches, mismatches)
        }

        // Decide every case concurrently, then fold the verdicts BY CASE INDEX.
        // Scoring stays sequential and ordered, so `passed`, `family_scores` and
        // the mismatch list are identical to the serial run no matter which
        // worker finishes first.
        let mut passed = 0usize;
        let mut family_scores = BTreeMap::<String, (usize, usize)>::new();
        let mut mismatches: Vec<String> = Vec::new();
        {
            use std::sync::atomic::{AtomicUsize, Ordering};
            use std::sync::Mutex;

            let cursor = AtomicUsize::new(0);
            let verdicts: Mutex<Vec<(usize, bool, Vec<String>)>> =
                Mutex::new(Vec::with_capacity(cases.len()));
            let workers = std::thread::available_parallelism()
                .map(|count| count.get())
                .unwrap_or(2)
                .min(DIFFERENTIAL_WORKERS)
                .min(cases.len().max(1));

            std::thread::scope(|scope| {
                for _ in 0..workers {
                    scope.spawn(|| loop {
                        let index = cursor.fetch_add(1, Ordering::Relaxed);
                        let Some(case) = cases.get(index) else { break };
                        let (matched, notes) = oracle_case(&bash, case);
                        verdicts.lock().unwrap().push((index, matched, notes));
                    });
                }
            });

            let mut verdicts = verdicts.into_inner().unwrap();
            verdicts.sort_by_key(|(index, _, _)| *index);
            for (index, matched, notes) in verdicts {
                mismatches.extend(notes);
                if matched {
                    passed += 1;
                }
                for family in &cases[index].families {
                    let score = family_scores.entry(family.clone()).or_default();
                    score.1 += 1;
                    if matched {
                        score.0 += 1;
                    }
                }
            }
        }

        // Zero-mismatch, not merely above a floor.
        //
        // The score/floor model was built to migrate a surface toward
        // compatibility, and it tolerates a case that silently diverges as long
        // as its family average holds. That is the wrong instrument for
        // establishing what a form has *earned*: `uniq -c` diverged for the
        // entire life of this harness — the flag was in the accepted list and
        // honoured nowhere — and no floor ever noticed, because `coreutils` had
        // enough passing siblings to carry it.
        //
        // A fixture exists to prove one form. If it does not match the
        // reference, that form is not proven, and averaging it away is how an
        // audit ends up asserting things that were never true. The floors below
        // stay as a second, coarser guard.
        assert!(
            mismatches.is_empty(),
            "{} oracle case(s) diverge from the reference: {}",
            mismatches.len(),
            mismatches.join(" ;; ")
        );

        let global_target = corpus["compatibilityTarget"]["global"].as_f64().unwrap();
        let global_score = passed as f64 / cases.len() as f64;
        assert!(
            global_score >= global_target,
            "Flint oracle global score {global_score:.3} is below {global_target:.3}: {}",
            mismatches.join("; ")
        );
        for (family, floor) in corpus["compatibilityTarget"]["perConstructFloors"]
            .as_object()
            .unwrap()
        {
            let (family_passed, family_total) = family_scores
                .get(family)
                .copied()
                .unwrap_or_default();
            assert!(family_total > 0, "oracle family {family} has no fixtures");
            let score = family_passed as f64 / family_total as f64;
            let floor = floor.as_f64().unwrap();
            assert!(
                score >= floor,
                "Flint oracle {family} score {score:.3} is below {floor:.3}: {}",
                mismatches.join("; ")
            );
        }
    }

    #[test]
    fn windows_drive_paths_survive_unquoted_words() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output =
            run_standalone(r"echo E:\alpha\beta.html", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.stdout, "E:\\alpha\\beta.html\n");

        #[cfg(windows)]
        {
            run_standalone(
                "printf 'drive-path payload' > probe.txt",
                temp.path(),
                &config,
                &[],
            )
            .unwrap();
            let command = format!("cat {}", temp.path().join("probe.txt").display());
            assert!(command.contains(":\\"), "fixture must exercise a drive path");
            let output = run_standalone(&command, temp.path(), &config, &[]).unwrap();
            assert_eq!(output.stdout, "drive-path payload");
        }
    }

    /// C04 REGRESSION: a wildcard in a PARENT component must still traverse.
    ///
    /// Before C04 expansion called `io.glob`, the multi-component walker, so
    /// `sub/*/f.rs` expanded. C04 moved expansion to `io.glob_with_mask` to
    /// preserve per-character quote provenance, and its delegation gate asked
    /// whether EVERY character of the pattern was mask-active. The mask marks
    /// only unquoted `* ? [ ]` (see `push_text`), so `/`, letters and dots are
    /// always false and the gate could never open for a real pathname. The
    /// walker became unreachable and every wildcard-parent pattern came back
    /// literal.
    #[test]
    fn c04_wildcard_parent_components_still_traverse() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        for dir in ["sub/a", "sub/b", "crates/core", "crates/run"] {
            std::fs::create_dir_all(temp.path().join(dir)).unwrap();
        }
        std::fs::write(temp.path().join("sub/a/f.rs"), "a").unwrap();
        std::fs::write(temp.path().join("sub/b/f.rs"), "b").unwrap();
        std::fs::write(temp.path().join("crates/core/Cargo.toml"), "core
").unwrap();
        std::fs::write(temp.path().join("crates/run/Cargo.toml"), "run
").unwrap();

        // A: plain wildcard parent.
        let output = run_standalone("echo sub/*/f.rs", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.stdout, "sub/a/f.rs sub/b/f.rs
");

        // B: wildcard parent with a bracket class in the basename.
        let output =
            run_standalone("echo crates/*/[Cc]argo.toml", temp.path(), &config, &[]).unwrap();
        assert_eq!(
            output.stdout,
            "crates/core/Cargo.toml crates/run/Cargo.toml
"
        );

        // C: a consumer must receive the matched files, not the literal
        // pattern. This is the failure that actually bites: `cat` was handed
        // the pattern as a filename and reported "No such file or directory".
        let output =
            run_standalone("cat crates/*/[Cc]argo.toml", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.stdout, "core
run
");
        assert_eq!(output.shell_exit_code, 0, "cat must succeed, stderr={}", output.stderr);
    }

    /// C04 REGRESSION: a missing wildcard parent is a MISS, never an abort.
    ///
    /// FLINT-GLOB-005 already established this inside `io.glob`, but the masked
    /// path never reached `glob`, so the miss handling never ran and the run
    /// died on the directory read instead.
    #[test]
    fn c04_missing_wildcard_parent_is_a_miss_not_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        let output = run_standalone("echo nodir/*.rs", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.stdout, "nodir/*.rs
");
        assert_eq!(output.shell_exit_code, 0);

        let output = run_standalone("echo a/b/*.rs", temp.path(), &config, &[]).unwrap();
        assert_eq!(output.stdout, "a/b/*.rs
");
        assert_eq!(output.shell_exit_code, 0);

        // The script must survive and keep going.
        let output =
            run_standalone("cat nodir/*.rs || echo recovered", temp.path(), &config, &[]).unwrap();
        assert!(
            output.stdout.contains("recovered"),
            "run must recover, stdout={} stderr={}",
            output.stdout,
            output.stderr
        );
    }

    /// C04 INVARIANT: delegation must not resurrect a protected metacharacter.
    ///
    /// `io.glob` is unmasked -- it treats every `*` in the pattern as live. So
    /// the gate may only hand a pattern over when NO glob metacharacter in it is
    /// quoted or escaped. A quoted wildcard parent has to stay literal even
    /// though another metacharacter in the same word is active, which is exactly
    /// the provenance C04 exists to preserve.
    #[test]
    fn c04_protected_parent_wildcards_are_not_reactivated_by_delegation() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        for dir in ["sub/a", "sub/b"] {
            std::fs::create_dir_all(temp.path().join(dir)).unwrap();
        }
        std::fs::write(temp.path().join("sub/a/f.rs"), "a").unwrap();
        std::fs::write(temp.path().join("sub/b/f.rs"), "b").unwrap();

        for word in [
            // quoted parent wildcard, nothing else active
            "sub/\"*\"/f.rs",
            // single-quoted parent wildcard
            "sub/'*'/f.rs",
            // escaped parent wildcard
            r"sub/\*/f.rs",
            // protected parent, ACTIVE basename metacharacter: the active one
            // must not carry the protected one into the unmasked walker
            "sub/\"*\"/f*.rs",
        ] {
            let output =
                run_standalone(&format!("echo {word}"), temp.path(), &config, &[]).unwrap();
            assert!(
                !output.stdout.contains("sub/a/f.rs"),
                "protected parent wildcard must not traverse: word={word} stdout={}",
                output.stdout
            );
        }
    }

    #[test]
    fn c21_bracket_operators_keep_quote_provenance() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        std::fs::create_dir(temp.path().join("tree")).unwrap();
        for name in ["A1.txt", "B1.txt", "C1.txt"] {
            std::fs::write(temp.path().join("tree").join(name), "fixture").unwrap();
        }
        for directory in ["tree/A1", "tree/B1", "tree/C1"] {
            std::fs::create_dir_all(temp.path().join(directory)).unwrap();
            std::fs::write(temp.path().join(directory).join("Leaf.txt"), "fixture").unwrap();
        }

        let output = run_standalone(
            "printf 'range:<%s>\\n' tree/[A-C]1.txt; printf 'negation:<%s>\\n' tree/[!A]1.txt; printf 'quoted-range:<%s>\\n' tree/[A'-'C]1.txt; printf 'quoted-negation:<%s>\\n' tree/['!'A]1.txt; printf 'protected-parent:<%s>\\n' tree/[A'-'C]1/Leaf.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(
            output.stdout,
            "range:<tree/A1.txt>\nrange:<tree/B1.txt>\nrange:<tree/C1.txt>\nnegation:<tree/B1.txt>\nnegation:<tree/C1.txt>\nquoted-range:<tree/A1.txt>\nquoted-range:<tree/C1.txt>\nquoted-negation:<tree/A1.txt>\nprotected-parent:<tree/A1/Leaf.txt>\nprotected-parent:<tree/C1/Leaf.txt>\n"
        );
    }

    #[test]
    fn c04_glob_provenance_is_per_character() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        for name in ["aa", "ab", "alpha.txt", "beta.txt", "pre-alpha.txt", "literal-star.txt", "other.bin"] {
            std::fs::write(temp.path().join(name), name).unwrap();
        }
        let additions = vec![
            ("X".to_string(), "a".to_string()),
            ("G".to_string(), "*.txt".to_string()),
            ("STAR".to_string(), "*".to_string()),
        ];
        let cases = [
            ("$G", "<alpha.txt>\n<beta.txt>\n<literal-star.txt>\n<pre-alpha.txt>\n"),
            ("\"$G\"", "<*.txt>\n"),
            ("pre$G", "<pre-alpha.txt>\n"),
            ("\"pre-\"$G", "<pre-alpha.txt>\n"),
            ("$STAR\".txt\"", "<alpha.txt>\n<beta.txt>\n<literal-star.txt>\n<pre-alpha.txt>\n"),
            ("$STAR\"literal*\"", "<*literal*>\n"),
            ("\"literal*\"$STAR", "<literal**>\n"),
            ("'literal*'$STAR", "<literal**>\n"),
            ("\\*$G", "<**.txt>\n"),
            ("$G\\*", "<*.txt*>\n"),
            ("$X?", "<aa>\n<ab>\n"),
            ("\"$X\"*", "<aa>\n<ab>\n<alpha.txt>\n"),
            ("$X\"*\"", "<a*>\n"),
            ("\"$X*\"", "<a*>\n"),
            ("\"$X\"[ab]", "<aa>\n<ab>\n"),
            ("$(printf '*.txt')", "<alpha.txt>\n<beta.txt>\n<literal-star.txt>\n<pre-alpha.txt>\n"),
            ("\"pre-\"$(printf '*.txt')", "<pre-alpha.txt>\n"),
        ];
        for (word, expected) in cases {
            let output = run_standalone(
                &format!("printf '<%s>\\n' {word}"),
                temp.path(),
                &config,
                &additions,
            )
            .unwrap();
            assert_eq!(output.stdout, expected, "word={word}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn c20_glob_rendering_matrix_matches_case_and_path_spelling() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        std::fs::create_dir_all(temp.path().join("CaseDir/Sub")).unwrap();
        for name in ["Alpha.txt", "_first.txt", "a.txt", "b.txt", "c.txt", "Upper.TXT"] {
            std::fs::write(temp.path().join("CaseDir").join(name), name).unwrap();
        }
        std::fs::write(temp.path().join("CaseDir/Sub/nested.txt"), "nested").unwrap();

        let slash_root = temp.path().to_string_lossy().replace('\\', "/");
        let native_root = temp.path().to_string_lossy();
        let drive_script = format!(
            r#"printf 'drive-slash:<%s>\n' {slash_root}/CaseDir/*.TXT;
printf 'drive-backslash:<%s>\n' {native_root}\CaseDir\*.TXT;
printf 'quoted-backslash:<%s>\n' '{native_root}\CaseDir\'*.TXT;
printf 'quoted-drive:<%s>\n' "{slash_root}"/CaseDir/*.TXT"#
        );
        let drive_output = run_standalone(&drive_script, temp.path(), &config, &[]).unwrap();
        let output = run_standalone(
            r#"printf 'literal:<%s>\n' CaseDir/Alpha.txt;
printf 'dot-literal:<%s>\n' ./CaseDir/Alpha.txt;
printf 'case-exact:<%s>\n' CaseDir/Al*.txt;
printf 'case-mismatch:<%s>\n' CaseDir/al*.txt;
printf 'lower-extension:<%s>\n' CaseDir/*.txt;
printf 'upper-extension:<%s>\n' CaseDir/*.TXT;
printf 'question:<%s>\n' CaseDir/?.txt;
printf 'range:<%s>\n' CaseDir/[a-c].txt;
printf 'quoted:<%s>\n' "CaseDir/*.txt";
printf 'escaped:<%s>\n' CaseDir/\*.txt;
printf 'missing-final:<%s>\n' CaseDir/Missing*.txt;
printf 'missing-parent:<%s>\n' Missing/*.txt;
printf 'relative-dot:<%s>\n' ./CaseDir/*.txt;
printf 'middle-dot:<%s>\n' CaseDir/./*.TXT;
printf 'directory:<%s>\n' CaseDir/S*;
printf 'wildcard-parent:<%s>\n' CaseDir/*/*.txt;
printf 'parent:<%s>\n' CaseDir/Sub/../*.TXT;
printf 'backslash:<%s>\n' CaseDir\\Sub\\*.txt;
printf 'mixed:<%s>\n' CaseDir\\Sub/*.txt;
printf 'substitution:<%s>\n' $(printf '%s\n' ./CaseDir/*.txt)"#,
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(
            output.stdout,
            concat!(
                "literal:<CaseDir/Alpha.txt>\n",
                "dot-literal:<./CaseDir/Alpha.txt>\n",
                "case-exact:<CaseDir/Alpha.txt>\n",
                "case-mismatch:<CaseDir/al*.txt>\n",
                "lower-extension:<CaseDir/Alpha.txt>\n",
                "lower-extension:<CaseDir/_first.txt>\n",
                "lower-extension:<CaseDir/a.txt>\n",
                "lower-extension:<CaseDir/b.txt>\n",
                "lower-extension:<CaseDir/c.txt>\n",
                "upper-extension:<CaseDir/Upper.TXT>\n",
                "question:<CaseDir/a.txt>\n",
                "question:<CaseDir/b.txt>\n",
                "question:<CaseDir/c.txt>\n",
                "range:<CaseDir/a.txt>\n",
                "range:<CaseDir/b.txt>\n",
                "range:<CaseDir/c.txt>\n",
                "quoted:<CaseDir/*.txt>\n",
                "escaped:<CaseDir/*.txt>\n",
                "missing-final:<CaseDir/Missing*.txt>\n",
                "missing-parent:<Missing/*.txt>\n",
                "relative-dot:<./CaseDir/Alpha.txt>\n",
                "relative-dot:<./CaseDir/_first.txt>\n",
                "relative-dot:<./CaseDir/a.txt>\n",
                "relative-dot:<./CaseDir/b.txt>\n",
                "relative-dot:<./CaseDir/c.txt>\n",
                "middle-dot:<CaseDir/./Upper.TXT>\n",
                "directory:<CaseDir/Sub>\n",
                "wildcard-parent:<CaseDir/Sub/nested.txt>\n",
                "parent:<CaseDir/Sub/../Upper.TXT>\n",
                "backslash:<CaseDir\\Sub\\*.txt>\n",
                "mixed:<CaseDir\\Sub/*.txt>\n",
                "substitution:<./CaseDir/Alpha.txt>\n",
                "substitution:<./CaseDir/_first.txt>\n",
                "substitution:<./CaseDir/a.txt>\n",
                "substitution:<./CaseDir/b.txt>\n",
                "substitution:<./CaseDir/c.txt>\n",
            ),
            "C20 relative path matrix; absolute output was {:?}",
            drive_output.stdout
        );
        assert_eq!(
            drive_output.stdout,
            [
                format!("drive-slash:<{slash_root}/CaseDir/Upper.TXT>"),
                format!("drive-backslash:<{slash_root}/CaseDir/Upper.TXT>"),
                format!("quoted-backslash:<{slash_root}/CaseDir/Upper.TXT>"),
                format!("quoted-drive:<{slash_root}/CaseDir/Upper.TXT>"),
            ]
            .join("\n")
                + "\n",
            "C20 absolute drive matrix"
        );

        let nested_cwd = temp.path().join("CaseDir/Sub");
        let output = run_standalone(
            "printf 'confined-parent:<%s>\\n' ../*.TXT",
            &nested_cwd,
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.stdout, "confined-parent:<../Upper.TXT>\n");
    }

    #[test]
    fn c05_tilde_uses_mutable_shell_state_and_nested_isolation() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output = run_standalone(
            "HOME=C:/first; printf '<%s>\\n' ~; HOME=C:/second; printf '<%s>\\n' ~; printf '<%s>|<%s>\\n' \"$(HOME=C:/inner; printf '%s' ~)\" ~",
            temp.path(),
            &config,
            &[(String::from("USERPROFILE"), String::from("C:/fallback"))],
        )
        .unwrap();
        assert_eq!(
            output.stdout,
            "<C:/first>\n<C:/second>\n<C:/inner>|<C:/second>\n"
        );
        let exported = run_standalone(
            "HOME=C:/outer; export HOME=C:/third; printf '<%s>\\n' ~",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(exported.stdout, "<C:/third>\n");
    }

    #[test]
    fn c06_invalid_name_refuses_before_command_execution() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let error = run_standalone(
            "printf '%s' ${1X:=value} > marker.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert_eq!(error.code, super::super::error::FlintErrorCode::ExpansionFailed);
        assert_eq!(error.message, "invalid variable name");
        assert!(!temp.path().join("marker.txt").exists());

        let nested = run_standalone(
            "printf '%s' \"$(printf '%s' \"${1X}\")\"",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert_eq!(nested.code, super::super::error::FlintErrorCode::ExpansionFailed);
    }

    #[test]
    fn c07_arithmetic_context_and_failure_effects() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output = run_standalone(
            "printf '<%s>|<%s>|<%s>\\n' $((1 + 2)) \"$((1 + 2))\" pre$((1 + 2))post; printf '<%s>\\n' \"$(printf '%s' $((1 + 2)))\"",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.stdout, "<3>|<3>|<pre3post>\n<3>\n");

        let error = run_standalone(
            "printf '%s' $((1 / 0)) > marker.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert_eq!(error.code, super::super::error::FlintErrorCode::ExpansionFailed);
        assert_eq!(error.message, "division by zero");
        assert!(!temp.path().join("marker.txt").exists());

        let variables = run_standalone(
            "X=3; printf '<%s>|<%s>|<%s>\\n' $((X + 1)) $((X * 2)) $((X + 0)); printf '<%s>|<%s>\\n' \"$(X=4; printf '%s' $((X + 1)))\" $((X + 1))",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(variables.stdout, "<4>|<6>|<3>\n<5>|<4>\n");

        let error = run_standalone(
            "BAD=abc; printf '%s' $((BAD + 1)) > invalid-variable.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert_eq!(error.code, super::super::error::FlintErrorCode::ExpansionFailed);
        assert_eq!(error.message, "unsupported arithmetic expression: BAD");
        assert!(!temp.path().join("invalid-variable.txt").exists());

        let unset = run_standalone(
            "X=3; unset X; printf '%s' $((X + 1))",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert_eq!(unset.code, super::super::error::FlintErrorCode::ExpansionFailed);
        assert_eq!(unset.message, "unsupported arithmetic expression: X");
    }

    #[test]
    fn lost_backslash_failures_carry_a_quoting_steer() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        // The drive path is embedded mid-word, so the WS-E word-start rule
        // does not protect it and POSIX escaping eats the backslashes.
        let output = run_standalone(
            r"cat logs:E:\nowhere\missing.html",
            temp.path(),
            &config,
            &[],
        );
        match output {
            Ok(output) => {
                assert_ne!(output.shell_exit_code, 0);
                assert!(output.stderr.contains("consumed by POSIX escaping"), "{}", output.stderr);
            }
            Err(error) => {
                assert_eq!(error.steer.unwrap().kind, "windows_path_quoting");
            }
        }
    }

    #[test]
    fn coreutils_closure_pipelines_execute() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        let seq_tr = run_standalone("seq 3 | tr '\\n' ','", temp.path(), &config, &[]).unwrap();
        assert_eq!(seq_tr.stdout, "1,2,3,");

        let cut = run_standalone(
            "printf 'a,b\\nc,d\\n' | cut -d, -f2",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(cut.stdout, "b\nd\n");

        let xargs = run_standalone(
            "printf '1 2 3' | xargs -n 1 echo",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(xargs.stdout, "1\n2\n3\n");

        let find = run_standalone(
            "mkdir sub; touch sub/a.txt sub/b.rs; find . -name '*.txt'",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(find.stdout, "./sub/a.txt\n");

        let diff = run_standalone(
            "printf 'a\\nb\\n' > f1; printf 'a\\nc\\n' > f2; diff -u --label f1 --label f2 f1 f2",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(diff.shell_exit_code, 1);
        assert!(diff.stdout.contains("--- f1\n+++ f2\n"), "{}", diff.stdout);
        assert!(diff.stdout.contains("-b\n+c\n"), "{}", diff.stdout);

        let tee = run_standalone(
            "printf teed | tee copy.txt; cat copy.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(tee.stdout, "teedteed");

        let rev = run_standalone("printf 'abc\\n' | rev", temp.path(), &config, &[]).unwrap();
        assert_eq!(rev.stdout, "cba\n");

        let md5 = run_standalone("printf hello | md5sum", temp.path(), &config, &[]).unwrap();
        assert_eq!(md5.stdout, "5d41402abc4b2a76b9719d911017c592  -\n");

        let ps = run_standalone("ps", temp.path(), &config, &[]).unwrap();
        assert!(ps.stdout.contains("PID"));

        let kill = run_standalone("kill 999999", temp.path(), &config, &[]).unwrap();
        assert_ne!(kill.shell_exit_code, 0);
        assert!(kill.stderr.contains("not a running Flint child"));
    }

    #[test]
    fn archive_and_hash_builtins_round_trip_under_flint_io() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output = run_standalone(
            concat!(
                "mkdir pack; printf hello > pack/a.txt; ",
                "tar -czf out.tgz pack; rm -r pack; tar -tzf out.tgz; ",
                "tar -xzf out.tgz; cat pack/a.txt; ",
                "sha256sum pack/a.txt; ",
                "zip bundle.zip pack; unzip -l bundle.zip"
            ),
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.shell_exit_code, 0, "{}", output.stderr);
        assert!(output.stdout.contains("pack/\n"), "{}", output.stdout);
        assert!(output.stdout.contains("hello"));
        // sha256 of "hello".
        assert!(output
            .stdout
            .contains("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"));
        assert!(output.stdout.contains("pack/a.txt"));
    }

    /// C33 / B-13 — `md5sum`/`sha256sum`: algorithms, multiple operands, stdin,
    /// per-operand failure, and output formatting.
    ///
    /// Every digest here was measured from GNU coreutils 8.32 on these exact
    /// fixture bytes, and the fixture bytes are created by this test, so the
    /// reference could be run on them directly:
    ///
    /// ```text
    ///   md5sum a.txt b.txt  -> <md5 a> SP SP a.txt, <md5 b> SP SP b.txt   status 0
    ///   md5sum              -> <md5 stdin> SP SP -                        status 0
    ///   md5sum missing.txt  -> (no stdout) "md5sum: missing.txt: No such
    ///                          file or directory"                         status 1
    ///   md5sum a m b        -> <md5 a> SP SP a.txt, <md5 b> SP SP b.txt   status 1
    /// ```
    ///
    /// The last line is the batch's fail-closed surface and the reason this
    /// test exists: the reference CONTINUES past an unreadable operand, and this
    /// side used to abort, discarding digests already in hand. Aborting is the
    /// less safe behaviour, not the safer one — it silently drops output the
    /// caller asked for and makes the result depend on which operand failed.
    /// Continuation plus a nonzero status is what fails closed.
    #[test]
    fn c33_checksum_contract_matches_the_reference() {
        const MD5_A: &str = "7fc56270e7a70fa81a5935b72eacbe29";
        const MD5_B: &str = "9d5ed678fe57bcca610140957afab571";
        const MD5_EMPTY: &str = "d41d8cd98f00b204e9800998ecf8427e";
        const MD5_HELLO: &str = "5d41402abc4b2a76b9719d911017c592";
        const SHA256_A: &str = "559aead08264d5795d3909718cdd05abd49572e84fe55590eef31a88a08fdffd";
        const SHA256_B: &str = "df7e70e5021544f4834bbee64a9e3789febc4be81470df629cad6ddb03320a5c";
        const SHA256_HELLO: &str =
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        for (name, bytes) in [
            ("a.txt", &b"A"[..]),
            ("b.txt", &b"B"[..]),
            ("hello.txt", &b"hello"[..]),
            ("empty.txt", &b""[..]),
        ] {
            std::fs::write(temp.path().join(name), bytes).unwrap();
        }
        std::fs::create_dir(temp.path().join("d")).unwrap();

        // --- Algorithms and formatting: `digest` + TWO SPACES + operand. ---
        let single = run_standalone("md5sum a.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(single.shell_exit_code, 0, "{}", single.stderr);
        assert_eq!(single.stdout, format!("{MD5_A}  a.txt\n"));
        for (tool, hello) in [("md5sum", MD5_HELLO), ("sha256sum", SHA256_HELLO)] {
            let run = run_standalone(&format!("{tool} hello.txt"), temp.path(), &config, &[]).unwrap();
            assert_eq!(run.shell_exit_code, 0, "{tool}: {}", run.stderr);
            assert_eq!(run.stdout, format!("{hello}  hello.txt\n"), "{tool}");
        }

        // --- Multiple operands, one line each, in argument order. ---
        let multi = run_standalone("md5sum a.txt b.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(multi.shell_exit_code, 0, "{}", multi.stderr);
        assert_eq!(multi.stdout, format!("{MD5_A}  a.txt\n{MD5_B}  b.txt\n"));
        let reversed = run_standalone("sha256sum b.txt a.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(reversed.stdout, format!("{SHA256_B}  b.txt\n{SHA256_A}  a.txt\n"));

        // --- stdin: no operand, and `-` at an operand position. ---
        let stdin = run_standalone("printf hello | md5sum", temp.path(), &config, &[]).unwrap();
        assert_eq!(stdin.shell_exit_code, 0, "{}", stdin.stderr);
        assert_eq!(stdin.stdout, format!("{MD5_HELLO}  -\n"));
        let dashed =
            run_standalone("printf hello | md5sum a.txt - b.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(dashed.shell_exit_code, 0, "{}", dashed.stderr);
        assert_eq!(dashed.stdout, format!("{MD5_A}  a.txt\n{MD5_HELLO}  -\n{MD5_B}  b.txt\n"));

        // `/dev/stdin` reads stdin but is labelled AS WRITTEN, not normalised.
        let dev_stdin =
            run_standalone("printf hello | md5sum /dev/stdin", temp.path(), &config, &[]).unwrap();
        assert_eq!(dev_stdin.stdout, format!("{MD5_HELLO}  /dev/stdin\n"));

        // --- Empty stdin is a digest, not an error. ---
        let empty_stdin = run_standalone("md5sum", temp.path(), &config, &[]).unwrap();
        assert_eq!(empty_stdin.shell_exit_code, 0, "{}", empty_stdin.stderr);
        assert_eq!(empty_stdin.stdout, format!("{MD5_EMPTY}  -\n"));

        // --- A missing operand: diagnostic, nonzero status, no digest for it. ---
        let missing = run_standalone("md5sum missing.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(missing.shell_exit_code, 1);
        assert_eq!(missing.stdout, "");
        assert_eq!(missing.stderr, "md5sum: missing.txt: No such file or directory\n");

        // --- THE fail-closed case: surviving digests are NOT discarded. ---
        let mixed =
            run_standalone("md5sum a.txt missing.txt b.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(mixed.shell_exit_code, 1);
        assert_eq!(
            mixed.stdout,
            format!("{MD5_A}  a.txt\n{MD5_B}  b.txt\n"),
            "the digest before AND after the failure must both survive"
        );
        assert_eq!(mixed.stderr, "md5sum: missing.txt: No such file or directory\n");

        // A directory operand fails the same way and stops nothing.
        let dir = run_standalone("md5sum a.txt d b.txt", temp.path(), &config, &[]).unwrap();
        assert_eq!(dir.shell_exit_code, 1);
        assert_eq!(dir.stdout, format!("{MD5_A}  a.txt\n{MD5_B}  b.txt\n"));
        assert_eq!(dir.stderr, "md5sum: d: Is a directory\n");

        // --- The failure is a shell status: `&&` must not proceed. ---
        let gated = run_standalone(
            "md5sum missing.txt && printf 'SHOULD-NOT-RUN'",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert!(
            !gated.stdout.contains("SHOULD-NOT-RUN"),
            "a failed operand must not satisfy &&"
        );
        assert_eq!(gated.shell_exit_code, 1);

        // An ordinary operand failure is never promoted to an abort: the script
        // continues. (The final status is `printf`'s, which is 0.)
        let continued =
            run_standalone("md5sum missing.txt; printf 'after'", temp.path(), &config, &[])
                .unwrap();
        assert_eq!(continued.stdout, "after", "the script must continue");
        assert_eq!(continued.stderr, "md5sum: missing.txt: No such file or directory\n");

        // --- An unknown flag is a REFUSAL, never a silently dropped operand. ---
        let flagged = run_standalone("md5sum --nope a.txt", temp.path(), &config, &[]);
        assert!(
            flagged.is_err() || flagged.as_ref().unwrap().shell_exit_code != 0,
            "an unknown flag must not report success"
        );
        if let Ok(run) = flagged {
            assert!(run.stdout.is_empty(), "a refused flag must not emit a digest");
        }

        // --- `--` ends option parsing. ---
        std::fs::write(temp.path().join("-weird"), b"A").unwrap();
        let dashed_name = run_standalone("md5sum -- -weird", temp.path(), &config, &[]).unwrap();
        assert_eq!(dashed_name.shell_exit_code, 0, "{}", dashed_name.stderr);
        assert_eq!(dashed_name.stdout, format!("{MD5_A}  -weird\n"));
    }

    #[test]
    fn c49_archive_creation_never_emits_unsafe_source_names() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(workspace.join("sub")).unwrap();
        std::fs::write(workspace.join("sub/absolute.txt"), b"absolute").unwrap();
        std::fs::write(workspace.join("file.txt"), b"parent").unwrap();
        let absolute = workspace
            .join("sub/absolute.txt")
            .to_string_lossy()
            .replace('\\', "/");
        let mut unsafe_entries = Vec::new();

        for (command, archive_name) in [
            (format!("zip absolute.zip '{absolute}'"), "absolute.zip"),
            (
                format!("tar -cf absolute.tar '{absolute}'"),
                "absolute.tar",
            ),
            ("zip parent.zip sub/../file.txt".into(), "parent.zip"),
            (
                "tar -cf parent.tar sub/../file.txt".into(),
                "parent.tar",
            ),
        ] {
            let archive_path = workspace.join(archive_name);
            match run_standalone(&command, &workspace, &config, &[]) {
                Ok(output) if output.shell_exit_code == 0 => {
                    let bytes = std::fs::read(&archive_path).unwrap();
                    let entries = if archive_name.ends_with(".zip") {
                        let mut archive = ::zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
                        (0..archive.len())
                            .map(|index| archive.by_index(index).unwrap().name().to_owned())
                            .collect::<Vec<_>>()
                    } else {
                        ::tar::Archive::new(Cursor::new(bytes))
                            .entries()
                            .unwrap()
                            .map(|entry| {
                                entry.unwrap().path().unwrap().to_string_lossy().into_owned()
                            })
                            .collect::<Vec<_>>()
                    };
                    for entry in entries {
                        let normalized = entry.replace('\\', "/");
                        if normalized.starts_with('/')
                            || normalized.contains(':')
                            || normalized.split('/').any(|part| matches!(part, "." | ".."))
                        {
                            unsafe_entries.push(format!("{command}: {entry}"));
                        }
                    }
                }
                Ok(output) => {
                    assert!(
                        !archive_path.exists(),
                        "a refused archive creation must not publish {archive_name}"
                    );
                    assert!(
                        output.stderr.contains("refusing unsafe archive member name"),
                        "archive refusal should explain the unsafe name: {}",
                        output.stderr
                    );
                }
                Err(error) => {
                    assert!(
                        !archive_path.exists(),
                        "a refused archive creation must not publish {archive_name}"
                    );
                    assert!(
                        error.message.contains("refusing unsafe archive member name"),
                        "archive refusal should explain the unsafe name: {}",
                        error.message
                    );
                }
            }
        }
        assert!(unsafe_entries.is_empty(), "unsafe archive entries: {unsafe_entries:?}");
    }

    #[test]
    fn c48_late_invalid_zip_member_publishes_nothing() {
        use std::io::Write;
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let archive = std::fs::File::create(temp.path().join("late.zip")).unwrap();
        let mut writer = ::zip::ZipWriter::new(archive);
        let options = ::zip::write::SimpleFileOptions::default();
        writer.start_file("a.txt", options).unwrap();
        writer.write_all(b"a").unwrap();
        writer.start_file("b.txt", options).unwrap();
        writer.write_all(b"b").unwrap();
        writer.start_file("../escape.txt", options).unwrap();
        writer.write_all(b"bad").unwrap();
        writer.finish().unwrap();
        std::fs::create_dir(temp.path().join("out")).unwrap();
        std::fs::write(temp.path().join("out/unrelated.txt"), b"keep").unwrap();

        let error = run_standalone("unzip late.zip -d out", temp.path(), &config, &[]).unwrap_err();

        assert!(error.message.contains("escapes the extraction directory"));
        assert!(!temp.path().join("out/a.txt").exists());
        assert!(!temp.path().join("out/b.txt").exists());
        assert_eq!(std::fs::read(temp.path().join("out/unrelated.txt")).unwrap(), b"keep");
    }

    #[test]
    fn c50_archive_commands_match_the_shared_production_fixture() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(workspace.join("tar-out")).unwrap();
        std::fs::create_dir_all(workspace.join("zip-out")).unwrap();
        std::fs::write(workspace.join("one.txt"), b"one").unwrap();
        std::fs::write(workspace.join("two.txt"), b"two").unwrap();
        std::fs::write(workspace.join("-"), b"dash").unwrap();
        std::fs::write(workspace.join("zip-out/one.txt"), b"old").unwrap();
        std::fs::write(workspace.join("malformed.tgz"), b"not gzip").unwrap();
        std::fs::write(workspace.join("malformed.zip"), b"not a zip").unwrap();

        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/c50_archive_commands.json"
        ))
        .unwrap();
        assert_eq!(fixture["version"], 1);
        for case in fixture["cases"].as_array().unwrap() {
            let id = case["id"].as_str().unwrap();
            let command = case["command"].as_str().unwrap();
            let expected_outcome = case["outcome"].as_str().unwrap();
            let expected_stdout = case["stdout"].as_str().unwrap();
            let result = run_standalone(command, &workspace, &config, &[]);

            match expected_outcome {
                "success" => {
                    let output = result.unwrap_or_else(|error| panic!("{id}: {error:?}"));
                    assert_eq!(output.shell_exit_code, 0, "{id}: {}", output.stderr);
                    assert_eq!(output.stdout, expected_stdout, "{id}");
                }
                "failure" => match result {
                    Ok(output) => {
                        assert_ne!(output.shell_exit_code, 0, "{id}: {output:?}");
                        assert_eq!(output.stdout, expected_stdout, "{id}");
                    }
                    Err(_) => {}
                },
                other => panic!("unknown fixture outcome {other:?} for {id}"),
            }
        }

        assert_eq!(std::fs::read(workspace.join("tar-out/one.txt")).unwrap(), b"one");
        assert_eq!(std::fs::read(workspace.join("tar-out/two.txt")).unwrap(), b"two");
        assert_eq!(std::fs::read(workspace.join("zip-out/one.txt")).unwrap(), b"one");
        assert_eq!(std::fs::read(workspace.join("zip-out/two.txt")).unwrap(), b"two");
        assert!(!workspace.join("c50-list-out").exists());
        assert!(!workspace.join("rejected-out").exists());
        assert!(!workspace.join("malformed-out").exists());
        assert!(!workspace.join("rejected.tar").exists());
        assert!(!workspace.join("rejected.zip").exists());
        assert!(!workspace.join("rejected-missing.zip").exists());
        assert!(!workspace.join("first").exists());
        assert!(!workspace.join("second").exists());
        assert!(!workspace.join("-q").exists());
    }

    #[test]
    fn c50_archive_authority_comes_from_the_validated_mode() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();

        for (name, archive, args) in [
            (
                "unzip",
                "bundle.zip",
                ["-lq", "bundle.zip", "-d", "listing"].map(str::to_string).to_vec(),
            ),
            (
                "tar",
                "bundle.tar",
                ["-tzvf", "bundle.tar"].map(str::to_string).to_vec(),
            ),
            (
                "unzip",
                "bundle.zip",
                ["-vq", "bundle.zip", "-d", "listing"].map(str::to_string).to_vec(),
            ),
        ] {
            let plan = crate::flint::archive::parse_plan(name, &args).unwrap().unwrap();
            assert!(crate::flint::validate::validate_builtin_argv(name, &args).is_ok());
            let parsed_effects = plan.effects();
            assert_eq!(parsed_effects.file_reads, vec![archive], "{name}");
            assert!(parsed_effects.tree_reads.is_empty(), "{name}: {parsed_effects:?}");
            assert!(parsed_effects.file_writes.is_empty(), "{name}: {parsed_effects:?}");
            assert!(parsed_effects.tree_writes.is_empty(), "{name}: {parsed_effects:?}");

            let io = FlintIo::new(&host);
            authorize_builtin_effects_with_plan(name, &args, temp.path(), None, None, None, &io, None, Some(&plan));
            let effects = io.declared_path_effects();
            assert!(effects.iter().any(|effect| {
                effect.kind == EffectKind::Read
                    && effect.path.file_name().is_some_and(|component| component == archive)
            }), "archive read missing for {name}: {effects:?}");
            assert!(
                effects.iter().all(|effect| effect.kind != EffectKind::Write),
                "list-only command requested write authority: {effects:?}"
            );
        }

        for (name, args) in [
            ("tar", vec!["-xf".to_string(), "bundle.tar".to_string(), "extra".to_string()]),
            ("unzip", vec!["bundle.zip".to_string(), "other.zip".to_string()]),
            ("unzip", vec!["-d".to_string(), "-q".to_string(), "bundle.zip".to_string()]),
        ] {
            assert!(crate::flint::archive::parse_plan(name, &args).is_err());
            assert!(crate::flint::validate::validate_builtin_argv(name, &args).is_err());
            let io = FlintIo::new(&host);
            authorize_builtin_effects_with_plan(name, &args, temp.path(), None, None, None, &io, None, None);
            assert!(io.declared_path_effects().is_empty(), "refused argv declared authority: {name} {args:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn c48_unzip_refuses_existing_junction_before_publication() {
        use std::io::Write;
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let workspace = temp.path().join("workspace");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(workspace.join("out")).unwrap();
        std::fs::create_dir(&outside).unwrap();
        if !make_directory_link(&outside, &workspace.join("out/escape")) {
            eprintln!("directory junction creation unavailable; skipping witness");
            return;
        }
        let archive = std::fs::File::create(workspace.join("junction.zip")).unwrap();
        let mut writer = ::zip::ZipWriter::new(archive);
        let options = ::zip::write::SimpleFileOptions::default();
        writer.start_file("first.txt", options).unwrap();
        writer.write_all(b"first").unwrap();
        writer.start_file("escape/outside.txt", options).unwrap();
        writer.write_all(b"outside").unwrap();
        writer.finish().unwrap();

        let error = run_standalone("unzip junction.zip -d out", &workspace, &config, &[]).unwrap_err();

        assert_eq!(error.code, super::super::error::FlintErrorCode::IoDenied);
        assert!(!workspace.join("out/first.txt").exists());
        assert!(!outside.join("outside.txt").exists());
    }

    #[test]
    fn timeout_kills_a_manifested_child_with_exit_124() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        grant_test_programs(&config, &["python"]);
        let started = Instant::now();
        let output = run_standalone(
            "timeout 1 python -c 'import time;time.sleep(30)'",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.shell_exit_code, 124);
        // The exit code is the real assertion. This bound only proves the child
        // did not run its full 30s sleep — it was 20s and flaked under
        // full-suite parallel load, where spawning a real interpreter can be
        // slow. Widened to keep the meaning without the false red.
        //
        // NOT timeout-fidelity evidence. "A 1s timeout finished inside 27s"
        // says nothing about expiry timing, signal behaviour, process-tree
        // termination or cleanup. Do not cite this test as semantic proof of
        // the timeout contract; the differential phase owes a real one.
        assert!(started.elapsed() < std::time::Duration::from_secs(27));
    }

    #[test]
    fn every_denial_class_teaches_at_the_executor_surface() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");

        // C15: the alias example must be a family that survived the audit.
        // Package-manager rows are preferences, not aliases; `httpie` is a
        // genuine Flint-owned alias with a real destination.
        let httpie = run_standalone("httpie GET http://127.0.0.1:9/x", temp.path(), &config, &[])
            .unwrap_err();
        assert_eq!(httpie.code, super::super::error::FlintErrorCode::UnsupportedConstruct);
        assert_eq!(httpie.steer.unwrap().use_instead.as_deref(), Some("fetch"));

        let sudo = run_standalone("sudo ls", temp.path(), &config, &[]).unwrap_err();
        assert_eq!(sudo.code, super::super::error::FlintErrorCode::PolicyDenied);
        assert!(sudo.steer.unwrap().note.unwrap().contains("no privilege elevation"));

        let ffmpeg = run_standalone("ffmpeg -i in.mp4", temp.path(), &config, &[]).unwrap_err();
        assert_eq!(ffmpeg.code, super::super::error::FlintErrorCode::CapabilityRequired);
        assert_eq!(ffmpeg.steer.unwrap().kind, "request_capability");

        // A token that resolves to nothing and is not a known installable tool
        // teaches too, but it teaches the truth: it is an unknown command, not
        // a program awaiting approval. `ffmpeg` above is the contrast — it is
        // absent as well, but the registry knows how to acquire it, so a grant
        // card there is a real offer rather than an impossible one.
        let unknown =
            run_standalone("frobnicate-3000 --all", temp.path(), &config, &[]).unwrap_err();
        assert_eq!(unknown.code, super::super::error::FlintErrorCode::CapabilityUnknown);
        assert_eq!(unknown.steer.unwrap().kind, "unknown_command");

        // C15: the package-manager family teaches the canonical tool. It is a
        // PREFERENCE, not an alias and not a denial — `npm` is a real external
        // capability, and a user or the project can always override the
        // preference (proved in the C15 preference tests).
        let preference_bin = install_tool(&temp.path().join("preference-bin"), "bun");
        let preference_host = StandaloneHost::with_effective_path([preference_bin]);
        let npm_preference = preflight("npm install", &config, &preference_host).unwrap_err();
        assert_eq!(
            npm_preference.code,
            super::super::error::FlintErrorCode::PreferenceRedirect
        );
        let npm_steer = npm_preference
            .steer
            .clone()
            .expect("every refusal must teach");
        assert_eq!(npm_steer.kind, "preference", "{npm_preference:?}");
        assert_eq!(npm_steer.use_instead.as_deref(), Some("bun"));

        let credentials = run_standalone(
            "curl -u user:secret http://127.0.0.1:9/x",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert_eq!(credentials.code, super::super::error::FlintErrorCode::PolicyDenied);
        // The steer names the path that exists: a vaulted handle in a header.
        assert_eq!(
            credentials.steer.unwrap().use_instead.as_deref(),
            Some(super::super::http::CREDENTIAL_HANDLE_USE)
        );

        // A handle is not plaintext, so it passes the parse-time refusal — and
        // a host that has not implemented the spend boundary refuses it before
        // anything is sent.
        let unspendable = run_standalone(
            "curl -H 'Authorization: Bearer {{secret:ref-0123abcd}}' https://api.example.com/user",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert_eq!(unspendable.code, super::super::error::FlintErrorCode::PolicyDenied);
        assert!(
            unspendable.message.contains("cannot spend vaulted credentials"),
            "{}",
            unspendable.message
        );
        assert_eq!(unspendable.steer.unwrap().kind, "user_denied");
    }

    #[cfg(windows)]
    #[test]
    fn bun_package_script_reaches_native_local_bins_for_multiple_commands() {
        use std::{fs as disk};
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let tool = project.join("fixture-tool");
        disk::create_dir_all(&tool).unwrap();
        disk::write(
            project.join("package.json"),
            r#"{
              "private": true,
              "scripts": { "build": "fixture-tool first && fixture-tool second" },
              "devDependencies": { "fixture-tool": "file:./fixture-tool" }
            }"#,
        )
        .unwrap();
        disk::write(
            tool.join("package.json"),
            r#"{
              "name": "fixture-tool",
              "version": "1.0.0",
              "bin": { "fixture-tool": "index.js" }
            }"#,
        )
        .unwrap();
        disk::write(
            tool.join("index.js"),
            "console.log(`fixture:${process.argv[2]}`);\n",
        )
        .unwrap();

        let setup_host = StandaloneHost::new();
        let setup_io = FlintIo::new(&setup_host);
        let setup_config = temp.path().join("setup-config");
        let bun = test_program_on_path("bun");
        let mut setup_manifest = CapabilityManifest::load(&setup_config, &setup_io).unwrap();
        setup_manifest
            .grant("bun", bun.clone(), "test-explicit-grant", &setup_io)
            .unwrap();
        let mut install_command = std::process::Command::new(&bun);
        crate::windows_spawn::mark_no_window(&mut install_command);
        let install = install_command
            .args(["install", "--offline", "--ignore-scripts"])
            .current_dir(&project)
            .env("TEMP", temp.path())
            .env("TMP", temp.path())
            .env("BUN_TMPDIR", temp.path())
            .env("BUN_INSTALL", temp.path().join("bun-install"))
            .output()
            .unwrap();
        assert!(
            install.status.success(),
            "bun install failed: {}{}",
            String::from_utf8_lossy(&install.stdout),
            String::from_utf8_lossy(&install.stderr)
        );
        assert!(project.join("node_modules/.bin/fixture-tool.exe").is_file());

        let flint_config = temp.path().join("flint-config");
        grant_test_programs(&flint_config, &["bun"]);
        let output = run_standalone(
            "bun run build",
            &project,
            &flint_config,
            &[],
        )
        .unwrap();

        assert_eq!(output.shell_exit_code, 0, "{}", output.stderr);
        assert!(output.stdout.contains("fixture:first"));
        assert!(output.stdout.contains("fixture:second"));
        let path = disk::read_to_string(
            flint_config.join("flint-bin/bun.cmd"),
        )
        .unwrap();
        assert!(!path.contains("node_modules"));
    }

    #[test]
    fn assignment_with_command_substitution_and_redirection_routes_stderr_to_file() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output = run_standalone(
            r#"X="$(cat missing-input.txt)" 2>outer.err"#,
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.shell_exit_code, 1);
        assert!(output.stderr.is_empty(), "result stderr should be empty: {}", output.stderr);
        let err_content = std::fs::read_to_string(temp.path().join("outer.err")).unwrap();
        assert!(err_content.contains("missing-input.txt"), "{}", err_content);
    }

    #[test]
    fn rm_f_suppresses_missing_target_under_directory_symlink() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let real_dir = temp.path().join("real_dir");
        std::fs::create_dir(&real_dir).unwrap();
        let link_dir = temp.path().join("link_dir");
        #[cfg(windows)]
        let _ = std::os::windows::fs::symlink_dir(&real_dir, &link_dir);
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(&real_dir, &link_dir);

        if link_dir.exists() {
            let output = run_standalone(
                "rm -f link_dir/missing_child; printf after",
                temp.path(),
                &config,
                &[],
            )
            .unwrap();
            assert_eq!(output.shell_exit_code, 0);
            assert_eq!(output.stdout, "after");
            assert!(output.stderr.is_empty());
        }
    }

    /// A junction needs no privilege on Windows, unlike `symlink_dir`, so a
    /// witness built on one actually runs on an ordinary developer machine --
    /// and a junction is what the reported case was.
    #[cfg(windows)]
    fn make_directory_link(target: &Path, link: &Path) -> bool {
        let mut command = std::process::Command::new("cmd");
        crate::windows_spawn::mark_no_window(&mut command);
        command
            .args([
                "/c",
                "mklink",
                "/J",
                &link.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .status()
            .is_ok_and(|status| status.success())
    }

    #[cfg(unix)]
    fn make_directory_link(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    /// A link pointing out of the directory it lives in must not take the
    /// listing with it.
    ///
    /// The reported shape: a data root inside the workspace holding
    /// `models -> <a shared model library on another path>`. Every `ls`, `find`
    /// and `du` over that root answered `IoDenied` at offset 0 -- the whole
    /// command, not the one entry -- so the thirty-odd sibling entries became
    /// unreachable, and `2>/dev/null` and `|| true` could not recover them
    /// either, because nothing had run.
    ///
    /// Naming the link is in-bounds. Following it is not, and still is not.
    #[test]
    fn a_link_out_of_a_directory_does_not_take_the_listing_with_it() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let workspace = temp.path().join("workspace");
        let data = workspace.join("data");
        let outside = temp.path().join("shared-library");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(data.join("config.json"), b"{}").unwrap();
        std::fs::write(data.join("notes.md"), b"notes").unwrap();
        std::fs::write(outside.join("model.gguf"), b"weights").unwrap();

        if !make_directory_link(&outside, &data.join("models")) {
            eprintln!("directory reparse/link creation unavailable; skipping witness");
            return;
        }

        let listing = run_standalone("ls -la data", &workspace, &config, &[]).unwrap();
        assert_eq!(listing.shell_exit_code, 0, "stderr: {}", listing.stderr);
        assert!(listing.stdout.contains("config.json"), "got: {}", listing.stdout);
        assert!(listing.stdout.contains("notes.md"), "got: {}", listing.stdout);
        // Reported, not resolved: the row is there and its columns are not
        // invented.
        assert!(listing.stdout.contains("models"), "got: {}", listing.stdout);

        let found = run_standalone("find data -print", &workspace, &config, &[]).unwrap();
        assert_eq!(found.shell_exit_code, 0, "stderr: {}", found.stderr);
        assert!(found.stdout.contains("data/config.json"), "got: {}", found.stdout);
        assert!(found.stdout.contains("data/models"), "got: {}", found.stdout);
        assert!(
            !found.stdout.contains("model.gguf"),
            "find must not descend through a link out of the tree: {}",
            found.stdout
        );

        // The recovery the agent kept reaching for now works, which is the
        // whole point: the command runs, so the shell can act on its result.
        let guarded = run_standalone("ls data 2>/dev/null || echo RECOVERED", &workspace, &config, &[])
            .unwrap();
        assert_eq!(guarded.shell_exit_code, 0, "stderr: {}", guarded.stderr);
        assert!(guarded.stdout.contains("config.json"), "got: {}", guarded.stdout);
        assert!(!guarded.stdout.contains("RECOVERED"), "got: {}", guarded.stdout);
    }

    #[cfg(windows)]
    #[test]
    fn du_does_not_follow_in_workspace_junctions() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let workspace = temp.path().join("workspace");
        let tree = workspace.join("tree");
        let real = tree.join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("data.bin"), vec![b'x'; 1024]).unwrap();

        if !make_directory_link(&real, &tree.join("alias")) {
            eprintln!("directory junction creation unavailable; skipping witness");
            return;
        }

        let output = run_standalone("du tree", &workspace, &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0, "stderr: {}", output.stderr);
        assert_eq!(output.stdout, "1\ttree/real\n1\ttree\n");
        assert!(!output.stdout.contains("alias"), "got: {}", output.stdout);
    }

    /// C11/B-30: a Windows junction inside the archived tree must not silently
    /// become a second read of whatever it points at. A junction that leaves
    /// the tree is named by the walk and refused, so no archive is produced
    /// from a traversal the effect declaration cannot vouch for.
    #[cfg(windows)]
    #[test]
    fn archive_creation_refuses_a_junction_that_leaves_the_tree() {
        for (create, archive) in [
            ("tar -cf out.tar pack", "out.tar"),
            ("zip out.zip pack", "out.zip"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let config = temp.path().join("config");
            let workspace = temp.path().join("workspace");
            let outside = temp.path().join("outside");
            std::fs::create_dir_all(workspace.join("pack")).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("secret.txt"), b"secret").unwrap();

            let link = workspace.join("pack").join("junction");
            if !make_directory_link(&outside, &link) {
                eprintln!("directory junction creation unavailable; skipping witness");
                return;
            }

            match run_standalone(create, &workspace, &config, &[]) {
                Ok(output) => {
                    assert_ne!(
                        output.shell_exit_code, 0,
                        "{create} must not archive through an out-of-tree junction; stdout: {}",
                        output.stdout
                    );
                }
                Err(error) => {
                    assert!(
                        error.message.contains("link out of the tree"),
                        "{create} refusal must name the link, got: {}",
                        error.message
                    );
                }
            }
            assert!(
                !workspace.join(archive).exists(),
                "no archive may be produced from a refused walk: {create}"
            );
            assert!(
                workspace.join("pack").exists(),
                "the refused walk must not disturb the source tree: {create}"
            );
        }
    }

    #[test]
    fn rm_f_ignores_proven_absence_below_non_directory() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let result = run_standalone(
            "printf data > parent-file; rm -f parent-file/child; echo after > marker.txt",
            temp.path(), &config, &[],
        ).unwrap();
        assert_eq!(result.shell_exit_code,0);
        assert_eq!(std::fs::read(temp.path().join("parent-file")).unwrap(),b"data");
        assert!(temp.path().join("marker.txt").exists());
    }

    #[test]
    fn rm_f_rejects_nonempty_directory_without_recursive() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let result = run_standalone(
            "mkdir nonempty; touch nonempty/child; rm -f nonempty || echo recovered",
            temp.path(), &config, &[],
        ).unwrap();
        assert_eq!(result.shell_exit_code,0);
        assert_eq!(result.stdout,"recovered\n");
        assert_eq!(result.stderr,"rm: cannot remove 'nonempty': Is a directory\n");
        assert!(temp.path().join("nonempty/child").exists());
    }

    #[test]
    fn c19_external_process_observes_shell_environment_and_cwd() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let workspace = temp.path().join("workspace");
        let child_cwd = workspace.join("Child Cwd");
        std::fs::create_dir_all(&child_cwd).unwrap();
        std::fs::create_dir_all(&config).unwrap();

        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut manifest = CapabilityManifest::load(&config, &io).unwrap();
        let (probe_executable, probe_args) = c19_probe(&child_cwd, true);
        manifest.grant("tool", probe_executable, "test", &io).unwrap();
        let additions = [
            ("FLINT_C19_PROBE".to_string(), "1".to_string()),
            ("FLINT_C19_BASE".to_string(), "request".to_string()),
            ("FLINT_C19_EMPTY".to_string(), String::new()),
            ("FLINT_C19_OVERRIDE".to_string(), "request".to_string()),
            ("FLINT_C19_REMOVE".to_string(), "remove-me".to_string()),
            ("PATH".to_string(), "hostile-request-path".to_string()),
        ];

        let output = execute(
            &format!("cd 'Child Cwd'; FLINT_C19_MISSING=local-only; FLINT_C19_EXPORTED=exported; export FLINT_C19_EXPORTED; unset FLINT_C19_REMOVE HOME; FLINT_C19_PREFIX=command tool {probe_args}"),
            &workspace,
            &config,
            &additions,
            &host,
        )
        .unwrap();

        assert_eq!(output.shell_exit_code, 0, "{}", output.stderr);
        let report = output
            .stdout
            .lines()
            .find_map(|line| line.split_once("FLINT_C19_REPORT=").map(|(_, report)| report))
            .expect("controlled external process report");
        let report: serde_json::Value = serde_json::from_str(report).unwrap();
        assert_eq!(
            Path::new(report["cwd"].as_str().unwrap()).canonicalize().unwrap(),
            child_cwd.canonicalize().unwrap()
        );
        assert_eq!(
            Path::new(report["cwd"].as_str().unwrap()).file_name().unwrap(),
            "Child Cwd"
        );
        #[cfg(windows)]
        assert_eq!(report["argv"], serde_json::json!(["probe-alpha", "probe beta", "--exact"]));
        #[cfg(not(windows))]
        assert_eq!(
            report["argv"],
            serde_json::json!([
                "c19_external_env_probe_child",
                "--exact",
                "flint::executor::tests::c19_external_env_probe_child",
                "--nocapture"
            ])
        );
        assert_eq!(report["env"]["FLINT_C19_BASE"], "request");
        assert_eq!(report["env"]["FLINT_C19_EMPTY"], "");
        assert!(report["env"]["FLINT_C19_MISSING"].is_null());
        assert_eq!(report["env"]["FLINT_C19_PREFIX"], "command");
        assert_eq!(report["env"]["FLINT_C19_EXPORTED"], "exported");
        assert!(report["env"]["FLINT_C19_REMOVE"].is_null());
        assert!(report["env"]["HOME"].is_null(), "explicit unset must not be restored from the host allowlist");
        assert_eq!(report["env"]["FLINT_C19_OVERRIDE"], "request");
        assert_eq!(
            std::env::split_paths(report["env"]["PATH"].as_str().unwrap()).last(),
            Some(config.join("flint-bin"))
        );
    }

    #[cfg(windows)]
    fn c19_system_executable(relative: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(std::env::var_os("SystemRoot").expect("Windows SystemRoot"))
            .join("System32")
            .join(relative)
    }

    fn c19_probe(child_cwd: &Path, with_argv: bool) -> (PathBuf, &'static str) {
        #[cfg(windows)]
        let probe_executable = c19_system_executable(r"WindowsPowerShell\v1.0\powershell.exe");
        #[cfg(not(windows))]
        let probe_executable = std::env::current_exe().unwrap();
        #[cfg(not(windows))]
        let _ = (child_cwd, with_argv);
        #[cfg(windows)]
        let probe_args = {
            std::fs::write(
                child_cwd.join("c19-env-probe.ps1"),
                r#"[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$keys = @('FLINT_C19_BASE','FLINT_C19_EMPTY','FLINT_C19_MISSING','FLINT_C19_PREFIX','FLINT_C19_EXPORTED','FLINT_C19_REMOVE','FLINT_C19_OVERRIDE','HOME','PATH')
$processEnv = [System.Environment]::GetEnvironmentVariables()
$envValues = [ordered]@{}
foreach ($key in $keys) {
    if ($processEnv.Contains($key)) { $envValues[$key] = $processEnv[$key] }
    else { $envValues[$key] = $null }
}
$report = @{ env = $envValues; cwd = [System.Environment]::CurrentDirectory; argv = @($args) }
[Console]::Out.WriteLine('FLINT_C19_REPORT=' + (ConvertTo-Json -InputObject $report -Depth 5 -Compress))
"#,
            )
            .unwrap();
            if with_argv { "-NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File c19-env-probe.ps1 probe-alpha 'probe beta' --exact" } else { "-NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File c19-env-probe.ps1" }
        };
        #[cfg(not(windows))]
        let probe_args = "c19_external_env_probe_child --exact flint::executor::tests::c19_external_env_probe_child --nocapture";

        (probe_executable, probe_args)
    }

    #[test]
    fn c19_shell_environment_reaches_pipeline_substitution_and_nested_dispatch() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let workspace = temp.path().join("workspace");
        let child_cwd = workspace.join("Child Cwd");
        std::fs::create_dir_all(&child_cwd).unwrap();
        std::fs::create_dir_all(&config).unwrap();

        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut manifest = CapabilityManifest::load(&config, &io).unwrap();
        let (probe_executable, probe_args) = c19_probe(&child_cwd, false);
        manifest.grant("tool", probe_executable, "test", &io).unwrap();
        let additions = [
            ("FLINT_C19_PROBE".to_string(), "1".to_string()),
            ("FLINT_C19_BASE".to_string(), "request".to_string()),
            ("FLINT_C19_EMPTY".to_string(), String::new()),
            ("FLINT_C19_OVERRIDE".to_string(), "request".to_string()),
            ("FLINT_C19_REMOVE".to_string(), "remove-me".to_string()),
            ("PATH".to_string(), "hostile-request-path".to_string()),
        ];

        for (script, expected) in [
            (
                format!("cd 'Child Cwd'; FLINT_C19_PREFIX=pipeline tool {probe_args} | cat"),
                "pipeline",
            ),
            (
                format!("cd 'Child Cwd'; echo \"$(FLINT_C19_PREFIX=substitution tool {probe_args})\""),
                "substitution",
            ),
            (
                format!("cd 'Child Cwd'; printf '{probe_args}' | FLINT_C19_PREFIX=xargs xargs tool"),
                "xargs",
            ),
            (
                format!("cd 'Child Cwd'; env FLINT_C19_PREFIX=outer env FLINT_C19_OVERRIDE=inner tool {probe_args}"),
                "outer",
            ),
        ] {
            let output = execute(&script, &workspace, &config, &additions, &host).unwrap();
            assert_eq!(output.shell_exit_code, 0, "{script}: {}", output.stderr);
            let report = output
                .stdout
                .lines()
                .find_map(|line| line.split_once("FLINT_C19_REPORT=").map(|(_, report)| report))
                .expect("controlled external process report");
            let report: serde_json::Value = serde_json::from_str(report).unwrap();
            assert_eq!(report["env"]["FLINT_C19_PREFIX"], expected, "{script}");
            assert!(!report["env"]["PATH"].as_str().unwrap().contains("hostile-request-path"), "{script}");
            assert_eq!(
                Path::new(report["cwd"].as_str().unwrap()).canonicalize().unwrap(),
                child_cwd.canonicalize().unwrap(),
                "{script}"
            );
            assert_eq!(
                Path::new(report["cwd"].as_str().unwrap()).file_name().unwrap(),
                "Child Cwd",
                "{script}"
            );
            assert_eq!(
                std::env::split_paths(report["env"]["PATH"].as_str().unwrap()).last(),
                Some(config.join("flint-bin")),
                "{script}"
            );
        }
    }

    #[test]
    fn c19_host_path_candidate_is_not_executed_without_a_manifest_grant() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let workspace = temp.path().join("workspace");
        let hostile_path = temp.path().join("hostile-bin");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&hostile_path).unwrap();

        let name = if cfg!(windows) { "ambient-tool.exe" } else { "ambient-tool" };
        let hostile_executable = hostile_path.join(name);
        #[cfg(windows)]
        let hostile_source = c19_system_executable("cmd.exe");
        #[cfg(not(windows))]
        let hostile_source = std::env::current_exe().unwrap();
        std::fs::copy(hostile_source, &hostile_executable).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                &hostile_executable,
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }

        let host = StandaloneHost::with_effective_path([hostile_path.clone()]);
        let additions = [
            ("FLINT_C19_PROBE".to_string(), "1".to_string()),
            ("PATH".to_string(), hostile_path.to_string_lossy().into_owned()),
        ];
        let result = execute(
            &format!("{name} c19_external_env_probe_child --exact flint::executor::tests::c19_external_env_probe_child --nocapture"),
            &workspace,
            &config,
            &additions,
            &host,
        );

        assert!(result.is_err(), "an ungranted PATH candidate must not run");
        let requests = host.drain_capability_requests();
        assert_eq!(requests.len(), 1, "the host may request a grant, never spawn it");
        assert_eq!(requests[0].command, "ambient-tool");
    }

    #[cfg(not(windows))]
    #[test]
    fn c19_external_env_probe_child() {
        if std::env::var_os("FLINT_C19_PROBE").is_some() {
            let keys = [
                "FLINT_C19_BASE",
                "FLINT_C19_EMPTY",
                "FLINT_C19_MISSING",
                "FLINT_C19_PREFIX",
                "FLINT_C19_EXPORTED",
                "FLINT_C19_REMOVE",
                "FLINT_C19_OVERRIDE",
                "HOME",
                "PATH",
            ];
            let env = keys
                .into_iter()
                .map(|key| (key, std::env::var(key).ok()))
                .collect::<BTreeMap<_, _>>();
            println!(
                "FLINT_C19_REPORT={}",
                serde_json::json!({
                    "argv": std::env::args().skip(1).collect::<Vec<_>>(),
                    "cwd": std::env::current_dir().unwrap().to_string_lossy(),
                    "env": env,
                })
            );
        }
    }
}
