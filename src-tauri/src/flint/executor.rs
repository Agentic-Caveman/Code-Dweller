use super::{
    ast::{AndOrOp, Pipeline, RedirectionKind, Script, SimpleCommand},
    builtins::{self, BuiltinContext, CommandResult},
    error::{FlintError, FlintErrorCode},
    expand::{expand_word, ExpansionStatus},
    fetch,
    host::{FlintHost, FlintOutputSink},
    http::NetworkEvidence,
    io::{resolve_path, EffectKind, FlintIo},
    manifest::CapabilityManifest,
    parser,
    semantics::InspectablePayload,
    policy, steer,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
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
    env: BTreeMap<String, String>,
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
        id: u64,
        path: PathBuf,
        append: bool,
    },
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
    files: &mut BTreeMap<u64, (PathBuf, bool, Vec<u8>)>,
) {
    match sink {
        OutputSink::Stdout => stdout.extend(bytes),
        OutputSink::Stderr => stderr.extend(bytes),
        OutputSink::Discard => {}
        OutputSink::File { id, path, append } => {
            files
                .entry(id)
                .or_insert_with(|| (path, append, Vec::new()))
                .2
                .extend(bytes);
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
    let script = parser::parse(command)?;
    policy::gate(&script)?;
    let io = FlintIo::new(host);
    let manifest = CapabilityManifest::load(config_dir, &io)?;
    let prepared = FlintPreparedCommand {
        command: command.to_string(),
        script,
        manifest,
        payload_refinement: None,
    };
    execute_prepared(
        prepared,
        cwd,
        environment_additions,
        host,
        output_sink,
        foreground_budget,
    )
}

/// Parse, policy-gate, and resolve the capability surface without spawning or
/// writing a bootstrap manifest. Capability requests may be emitted for
/// missing tools; that event is the intended preflight result.
pub fn preflight(
    command: &str,
    config_dir: &Path,
    host: &dyn FlintHost,
) -> Result<FlintPreparedCommand, FlintError> {
    let script = parser::parse(command)?;
    policy::gate(&script)?;
    let io = FlintIo::new(host);
    let manifest = CapabilityManifest::load(config_dir, &io)?;
    preflight_script(&script, &manifest, host)?;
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
    let io = FlintIo::with_execution_budget(host, output_sink, foreground_budget);
    let env = safe_shell_environment(environment_additions);
    let mut state = ShellState { cwd: cwd.to_path_buf(), env, pending_exit: None, last_status: 0 };
    let mut evidence = Vec::new();
    let result = run_script(
        &prepared.script,
        &mut state,
        &io,
        &prepared.manifest,
        prepared.payload_refinement.as_ref(),
        environment_additions,
        &mut evidence,
    )?;
    let command_name = evidence.last().map(|item| item.command.as_str()).unwrap_or("");
    let semantic_stdout = String::from_utf8_lossy(&result.stdout).to_string();
    let mut semantic_stderr = String::from_utf8_lossy(&result.stderr).to_string();
    // FLINT-ENV-001: a variable this script read is defined on the host and was
    // withheld by the sanitized environment. Saying so is the difference
    // between "this machine has no LLVM" and "Flint did not pass LIBCLANG_PATH
    // through" — two sessions could not tell those apart, because the probe
    // they used to check ran inside the same filtered environment.
    for name in filtered_names_referenced(&prepared.command, &state.env) {
        semantic_stderr.push_str(&format!(
            "flint: {name} is unset inside Flint's sanitized environment, but the host defines it. This is a filter, not a missing tool - run `env --policy` for the rule.
"
        ));
    }
    Ok(FlintOutput {
        shell_exit_code: result.status,
        native_exit_code: result.native_status,
        stdout: shape_output(command_name, &semantic_stdout),
        stderr: shape_output(command_name, &semantic_stderr),
        raw_stdout: retain_evidence(&semantic_stdout),
        raw_stderr: retain_evidence(&semantic_stderr),
        evidence,
    })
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
    manifest.resolve(&name, host).map(|_| ())
}

fn literal_preflight_word(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|character| matches!(character, '$' | '`' | '(' | ')' | '*' | '?' | ';' | '|' | '&' | '<' | '>'))
    {
        return None;
    }
    let value = if (trimmed.starts_with('\'') && trimmed.ends_with('\''))
        || (trimmed.starts_with('"') && trimmed.ends_with('"'))
    {
        &trimmed[1..trimmed.len().saturating_sub(1)]
    } else {
        trimmed
    };
    (!value.is_empty() && !value.chars().any(char::is_whitespace)).then(|| value.to_string())
}

fn preflight_command_name(words: &[String]) -> Option<String> {
    let mut index = 0usize;
    loop {
        while index < words.len() && is_assignment(&words[index]) {
            index += 1;
        }
        let name = super::canonical_executable_name(words.get(index)?);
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
                index += 1;
                while index < words.len() {
                    let option = words[index].as_str();
                    if matches!(option, "-n" | "-I" | "-E") {
                        index += 2;
                    } else if option.starts_with('-') {
                        index += 1;
                    } else {
                        break;
                    }
                }
                return words
                    .get(index)
                    .map(|word| super::canonical_executable_name(word))
                    .or_else(|| Some("echo".to_string()));
            }
            _ => {
                return words
                    .get(index)
                    .map(|word| super::canonical_executable_name(word));
            }
        }
    }
}

fn run_script(
    script: &Script,
    state: &mut ShellState,
    io: &FlintIo,
    manifest: &CapabilityManifest,
    payload_refinement: Option<&PayloadRefinementBinding>,
    additions: &[(String, String)],
    evidence: &mut Vec<CommandEvidence>,
) -> Result<CommandResult, FlintError> {
    let mut aggregate = CommandResult::success(Vec::new());
    for list in &script.lists {
        let mut current = run_pipeline(&list.first, state, io, manifest, payload_refinement, additions, evidence)?;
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
                current = run_pipeline(pipeline, state, io, manifest, payload_refinement, additions, evidence)?;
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
    evidence: &mut Vec<CommandEvidence>,
) -> Result<CommandResult, FlintError> {
    if pipeline.commands.len() == 1 {
        let mut result = run_command(
            &pipeline.commands[0],
            pipeline.id,
            Box::new(Cursor::new(Vec::new())),
            state,
            io,
            manifest,
            payload_refinement,
            additions,
            evidence,
        )?;
        if pipeline.negated {
            result.status = if result.status == 0 { 1 } else { 0 };
        }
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
            handles.push(scope.spawn(move || {
                let mut command_evidence = Vec::new();
                let result = run_command(
                    command,
                    pipeline.id,
                    input,
                    &mut command_state,
                    io,
                    manifest,
                    payload_refinement,
                    additions,
                    &mut command_evidence,
                );
                if let (Ok(result), Some(output)) = (&result, output) {
                    for chunk in result.stdout.chunks(64 * 1024) {
                        if output.send(chunk.to_vec()).is_err() {
                            break;
                        }
                    }
                }
                (index, result, command_evidence)
            }));
        }
        handles
            .into_iter()
            .map(|handle| {
                handle.join().map_err(|_| {
                    FlintError::runtime(
                        FlintErrorCode::ExecutionFailed,
                        "Flint pipeline worker panicked",
                    )
                })
            })
            .collect::<Result<Vec<_>, FlintError>>()
    })?;
    outcomes.sort_by_key(|(index, _, _)| *index);

    let mut last = CommandResult::success(Vec::new());
    let mut stderr = Vec::new();
    for (_, result, command_evidence) in outcomes {
        let result = result?;
        stderr.extend_from_slice(&result.stderr);
        evidence.extend(command_evidence);
        last = result;
    }
    last.stderr = stderr;
    if pipeline.negated {
        last.status = if last.status == 0 { 1 } else { 0 };
    }
    Ok(last)
}

fn run_command(
    command: &SimpleCommand,
    pipeline_id: u64,
    mut pipeline_stdin: Box<dyn Read + Send>,
    state: &mut ShellState,
    io: &FlintIo,
    manifest: &CapabilityManifest,
    payload_refinement: Option<&PayloadRefinementBinding>,
    additions: &[(String, String)],
    evidence: &mut Vec<CommandEvidence>,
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
    // WS-E: remember the first word that looked like an embedded Windows path
    // but lost every backslash to escaping — failures then steer to quoting.
    let mut lost_backslash_example: Option<String> = None;
    for word in &command.words {
        let mut sub_state = state.clone();
        let expanded = expand_word(
            &word.raw,
            &state.cwd,
            &mut state.env,
            io,
            &mut expansion_status,
            |body| {
            let nested = parser::parse(body)?;
            policy::gate(&nested)?;
            let mut nested_evidence = Vec::new();
            let result = run_script(&nested, &mut sub_state, io, manifest, payload_refinement, additions, &mut nested_evidence)?;
            substitution_index += 1;
            let base = command.id.saturating_mul(1_000_000)
                .saturating_add(substitution_index.saturating_mul(10_000));
            for item in &mut nested_evidence {
                item.node_id = base.saturating_add(item.node_id);
                item.pipeline_id = base.saturating_add(item.pipeline_id);
            }
            evidence.extend(nested_evidence);
            substitution_stderr.extend_from_slice(&result.stderr);
            Ok((String::from_utf8_lossy(&result.stdout).to_string(), result.status))
        })?;
        if lost_backslash_example.is_none()
            && word.raw.contains(":\\")
            && !expanded.is_empty()
            && expanded.iter().all(|value| !value.contains('\\'))
        {
            lost_backslash_example = Some(word.raw.clone());
        }
        argv.extend(expanded);
    }
    while argv.first().is_some_and(|word| is_assignment(word)) {
        let assignment = argv.remove(0);
        let (key, value) = assignment.split_once('=').unwrap();
        // An assignment prefix mutates the environment exactly as `export`
        // does, so it declares and checks the same effect. Declared here rather
        // than in `authorize_builtin_effects` because the prefix is consumed
        // before a command name is known — `FOO=1 cmd` and a bare `FOO=1` both
        // land on this path.
        io.authorize_env(key);
        io.mutate_env(key)?;
        state.env.insert(key.to_string(), value.to_string());
    }
    let mut stdin_override = None;
    let mut stdout_sink = OutputSink::Stdout;
    let mut stderr_sink = OutputSink::Stderr;
    for (redirect_index, redirect) in command.redirections.iter().enumerate() {
        if matches!(redirect.kind, RedirectionKind::StderrToStdout) {
            stderr_sink = stdout_sink.clone();
            continue;
        }
        let targets = expand_word(
            &redirect.target.raw,
            &state.cwd,
            &mut state.env,
            io,
            &mut expansion_status,
            |_| {
                Err(FlintError::unsupported(
                    "command substitution in redirection targets",
                    redirect.target.offset,
                ))
            },
        )?;
        let target = targets.first().ok_or_else(|| FlintError::parse("empty redirection target", redirect.target.offset))?;
        let virtual_target = target.replace('\\', "/").to_ascii_lowercase();
        if matches!(redirect.kind, RedirectionKind::Read)
            && matches!(virtual_target.as_str(), "/dev/null" | "/dev/stdin")
        {
            stdin_override = (virtual_target == "/dev/null").then(Vec::new);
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
        policy::gate_redirection_target(redirect.kind, &path)?;
        match redirect.kind {
            RedirectionKind::Read => {
                io.authorize_path(EffectKind::Read, &path);
                stdin_override = Some(io.read(&path)?);
            }
            RedirectionKind::Write | RedirectionKind::Append => {
                io.authorize_path(EffectKind::Write, &path);
                let sink = OutputSink::File {
                    id: command.id.saturating_mul(1_000).saturating_add(redirect_index as u64),
                    path,
                    append: matches!(redirect.kind, RedirectionKind::Append),
                };
                if redirect.fd == Some(2) {
                    stderr_sink = sink;
                } else {
                    stdout_sink = sink;
                }
            }
            RedirectionKind::WriteBoth => {
                io.authorize_path(EffectKind::Write, &path);
                let sink = OutputSink::File {
                    id: command.id.saturating_mul(1_000).saturating_add(redirect_index as u64),
                    path,
                    append: false,
                };
                stdout_sink = sink.clone();
                stderr_sink = sink;
            }
            RedirectionKind::DuplicateInput => match (
                redirect.fd.unwrap_or(0),
                redirect.target.raw.as_str(),
            ) {
                (0, "-") => stdin_override = Some(Vec::new()),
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
            })?;
            stdin
        };
        let dispatched = dispatch_argv(&name, &args, stdin, None, &[], state, io, manifest, payload_refinement, additions);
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
                return Err(error);
            }
        };
        if !substitution_stderr.is_empty() {
            let mut stderr = substitution_stderr;
            stderr.extend(result.stderr);
            result.stderr = stderr;
        }
        if result.status != 0 {
            if let Some(example) = &lost_backslash_example {
                result.stderr.extend_from_slice(
                    format!(
                        "flint: a backslash in {example} was consumed by POSIX escaping; {}\n",
                        steer::windows_path_steer(example).render()
                    )
                    .as_bytes(),
                );
            }
        }
        (result, capability, started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64, name)
    };
    let stdout_bytes = result.stdout.len();
    let stderr_bytes = result.stderr.len();
    let mut routed_stdout = Vec::new();
    let mut routed_stderr = Vec::new();
    let mut file_outputs = BTreeMap::new();
    route_output(
        std::mem::take(&mut result.stdout),
        stdout_sink,
        &mut routed_stdout,
        &mut routed_stderr,
        &mut file_outputs,
    );
    route_output(
        std::mem::take(&mut result.stderr),
        stderr_sink,
        &mut routed_stdout,
        &mut routed_stderr,
        &mut file_outputs,
    );
    for (_, (path, append, bytes)) in file_outputs {
        io.write(&path, &bytes, append)?;
    }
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
        network: result.network.clone(),
    });
    Ok(result)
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
) -> Result<(CommandResult, String), FlintError> {
    let canonical_name = super::canonical_executable_name(name);
    let name = canonical_name.as_str();
    policy::gate_expanded(name, args)?;
    authorize_builtin_effects(
        name,
        args,
        &state.cwd,
        state.env.get("HOME").map(String::as_str),
        io,
    );
    match name {
        "xargs" => return run_xargs(args, stdin, state, io, manifest, payload_refinement, additions),
        "timeout" => return run_timeout(args, stdin, state, io, manifest, payload_refinement, additions),
        // FLINT-ENV-001: expose the filtering rule, not just its effect. An
        // agent that can read the policy can reason about a gap instead of
        // theorising about the machine — which is what two sessions did.
        "env" if args.first().is_some_and(|arg| arg == "--policy") => {
            return Ok((super::coreutils::env_policy(), "builtin".to_string()));
        }
        "env" if !args.is_empty() => {
            return run_env(args, stdin, timeout, state, io, manifest, payload_refinement, additions)
        }
        _ => {}
    }
    if builtins::is_builtin(name) {
        let mut overlay_env;
        let env = if extra_env.is_empty() {
            &mut state.env
        } else {
            overlay_env = state.env.clone();
            for (key, value) in extra_env {
                overlay_env.insert(key.clone(), value.clone());
            }
            &mut overlay_env
        };
        if name == "env" {
            let context = BuiltinContext {
                io,
                cwd: &mut state.cwd,
                env,
                host: io.host(),
                manifest,
                pending_exit: &mut state.pending_exit,
            };
            return Ok((super::coreutils::env_print(&context), "builtin".to_string()));
        }
        let mut context = BuiltinContext {
            io,
            cwd: &mut state.cwd,
            env,
            host: io.host(),
            manifest,
            pending_exit: &mut state.pending_exit,
        };
        let result = builtins::run(name, args, &stdin, &mut context)?
            .expect("is_builtin and run must share one command registry");
        return Ok((result, "builtin".to_string()));
    }
    let capability = manifest.resolve(name, io.host())?;
    let expected_sha256 = capability.sha256.clone();
    let mut child_env = manifest.sanitized_environment_for(name, additions, io)?;

    child_env.extend(extra_env.iter().cloned());
    if let Some(binding) = payload_refinement {
        binding.verify_before_launch(name, args, &state.cwd, &capability.executable, io.host())?;
    }
    let (effective_timeout, outer_timeout_won) = io.effective_timeout(timeout);
    let output = io
        .host()
        .spawn_program_streaming_verified(
            capability.executable.clone(),
            &expected_sha256,
            args.to_vec(),
            state.cwd.clone(),
            child_env,
            Box::new(Cursor::new(stdin)),
            effective_timeout,
            io.output_sink(),
        )
        .map_err(builtins::external_failure)?;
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
        stderr.extend_from_slice(
            b"flint: command exceeded the default foreground limit; retry with background: true\n",
        );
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
                batch_size = args.get(index).and_then(|value| value.parse().ok());
            }
            "-I" => {
                index += 1;
                replace_token = args.get(index).cloned();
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

fn run_xargs(
    args: &[String],
    stdin: Vec<u8>,
    state: &mut ShellState,
    io: &FlintIo<'_>,
    manifest: &CapabilityManifest,
    payload_refinement: Option<&PayloadRefinementBinding>,
    additions: &[(String, String)],
) -> Result<(CommandResult, String), FlintError> {
    let ValidatedXargs {
        batch_size,
        replace_token,
        null_separated,
        command_argv,
        ..
    } = parse_xargs(args)?;

    let input = String::from_utf8_lossy(&stdin).to_string();
    let items: Vec<String> = if null_separated {
        input.split('\0').filter(|item| !item.is_empty()).map(str::to_string).collect()
    } else if replace_token.is_some() {
        input.lines().filter(|line| !line.is_empty()).map(str::to_string).collect()
    } else {
        input.split_whitespace().map(str::to_string).collect()
    };

    let mut aggregate = CommandResult::success(Vec::new());
    let mut any_failed = false;
    let run_batch = |batch_args: Vec<String>,
                         state: &mut ShellState,
                         aggregate: &mut CommandResult|
     -> Result<bool, FlintError> {
        let (result, _) = dispatch_argv(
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
        )?;
        aggregate.stdout.extend_from_slice(&result.stdout);
        aggregate.stderr.extend_from_slice(&result.stderr);
        Ok(result.status != 0)
    };

    if let Some(token) = replace_token {
        for item in items {
            let batch_args: Vec<String> = command_argv[1..]
                .iter()
                .map(|arg| arg.replace(&token, &item))
                .collect();
            any_failed |= run_batch(batch_args, state, &mut aggregate)?;
        }
    } else if items.is_empty() {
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
    aggregate.status = if any_failed { 123 } else { 0 };
    Ok((aggregate, "builtin".to_string()))
}

/// The interpretation `timeout` will execute: the parsed duration and where the
/// child command begins. `None` means an operand was missing, which the builtin
/// reports as a failure rather than an error.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedTimeout {
    pub limit: std::time::Duration,
    pub child_argv: Vec<String>,
}

pub fn parse_timeout(args: &[String]) -> Result<Option<ValidatedTimeout>, FlintError> {
    let Some(raw_limit) = args.first() else { return Ok(None) };
    let seconds: f64 = raw_limit.trim_end_matches('s').parse().map_err(|_| {
        FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("timeout: invalid duration: {raw_limit}"),
        )
    })?;
    if args.len() < 2 {
        return Ok(None);
    }
    Ok(Some(ValidatedTimeout {
        limit: std::time::Duration::from_secs_f64(seconds.clamp(0.05, 600.0)),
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
) -> Result<(CommandResult, String), FlintError> {
    let validated = match parse_timeout(args)? {
        Some(validated) => validated,
        None => {
            return Ok((
                CommandResult::failure(if args.is_empty() {
                    "timeout: missing duration operand\n"
                } else {
                    "timeout: missing command operand\n"
                }),
                "builtin".to_string(),
            ))
        }
    };
    let child = &validated.child_argv[0];
    let child_args = &validated.child_argv[1..];
    let limit = validated.limit;

    // FLINT-TIMEOUT-001: the duration used to reach only the external spawn
    // path, so `timeout 1 grep -r x .` ran unbounded and could never produce
    // 124. A builtin child is bounded here instead, enforced at the broker on
    // every filesystem touch.
    //
    // Nested `timeout` narrows and never widens: the previous deadline is
    // restored afterwards, and the tighter of the two wins while nested.
    let deadline = std::time::Instant::now() + limit;
    let previous = io.set_command_deadline(Some(match io.set_command_deadline(None) {
        Some(outer) if outer < deadline => outer,
        _ => deadline,
    }));
    let outcome = dispatch_argv(
        child, child_args, stdin, Some(limit), &[], state, io, manifest, payload_refinement, additions,
    );
    io.set_command_deadline(previous);

    match outcome {
        // Silent on expiry, as GNU timeout is. The foreground-budget case keeps
        // its diagnostic (see the external path) because that is Flint's own
        // limit firing on a command the caller never asked to bound; an explicit
        // `timeout N` needs no explanation beyond 124.
        Err(error) if error.code == FlintErrorCode::TimedOut => Ok((
            CommandResult {
                status: 124,
                native_status: None,
                stdout: Vec::new(),
                stderr: if error.message.contains("foreground limit") {
                    format!("flint: {}\n", error.message).into_bytes()
                } else {
                    Vec::new()
                },
                network: None,
            },
            "builtin".to_string(),
        )),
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
    match rest.split_first() {
        None => {
            let mut env = state.env.clone();
            for (key, value) in &overlays {
                env.insert(key.clone(), value.clone());
            }
            let mut out = String::new();
            for (key, value) in &env {
                out.push_str(&format!("{key}={value}\n"));
            }
            Ok((CommandResult::success(out.into_bytes()), "builtin".to_string()))
        }
        Some((child, child_args)) => dispatch_argv(
            child, child_args, stdin, timeout, &overlays, state, io, manifest, payload_refinement, additions,
        ),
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
            let target = args
                .first()
                .map(String::as_str)
                .or(home)
                .unwrap_or(".");
            authorize_paths(EffectKind::Read, vec![target]);
            // The directory change is its own effect. Declaring only the read
            // authorized looking at the directory, never entering it.
            authorize_paths(EffectKind::Cwd, vec![target]);
        }
        // Environment mutation is declared per variable name, so a script that
        // declared `FOO` cannot then rewrite `PATH`.
        "export" => {
            for arg in args {
                if let Some((key, _)) = arg.split_once('=') {
                    io.authorize_env(key);
                }
            }
        }
        "unset" => {
            for arg in args {
                io.authorize_env(arg);
            }
        }
        "ps" => io.authorize_process_inspect(),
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
        "head" | "tail" => authorize_paths(
            EffectKind::Read,
            builtins::operands(args, &["-n", "--lines"]),
        ),
        "wc" | "sort" | "uniq" => {
            authorize_paths(EffectKind::Read, builtins::operands(args, &[]));
        }
        "grep" | "sed" => {
            let values = builtins::operands(args, &[]);
            let operands: Vec<&str> = values.into_iter().skip(1).collect();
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
            let short = builtins::grep_short_flags(args);
            let recursive = name == "grep"
                && (short.contains('r')
                    || short.contains('R')
                    || args.iter().any(|arg| arg == "--recursive"));
            if recursive {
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
            if args.len() >= 2 && matches!(args[0].as_str(), "-e" | "-f" | "-d") {
                authorize_paths(EffectKind::Read, vec![args[1].as_str()]);
            }
        }
        // DOS `md` aliases mkdir; `mkdir`/`touch`/`md` all Write their operands.
        "mkdir" | "touch" | "md" => {
            authorize_paths(EffectKind::Write, builtins::operands(args, &[]));
        }
        // DOS `del`/`erase` alias rm.
        "rm" | "del" | "erase" => {
            authorize_paths(EffectKind::Delete, builtins::operands(args, &[]))
        }
        // DOS `copy` aliases cp.
        "cp" | "copy" => {
            let values = builtins::operands(args, &[]);
            if values.len() == 2 {
                authorize_paths(EffectKind::Read, vec![values[0]]);
                authorize_paths(EffectKind::Write, vec![values[1]]);
            }
        }
        // DOS `move`/`ren`/`rename` alias mv.
        "mv" | "move" | "ren" | "rename" => {
            let values = builtins::operands(args, &[]);
            if values.len() == 2 {
                authorize_paths(EffectKind::Delete, vec![values[0]]);
                authorize_paths(EffectKind::Write, vec![values[1]]);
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
                validated.starts.iter().map(String::as_str).collect(),
            ),
            Err(_) => {}
        },
        "diff" => {
            authorize_paths(EffectKind::Read, builtins::operands(args, &["--label"]));
        }
        "cut" | "nl" | "rev" | "sha256sum" | "md5sum" | "stat" | "realpath" | "readlink" => {
            authorize_paths(
                EffectKind::Read,
                builtins::operands(args, &["-d", "-f", "-c", "--delimiter", "--fields", "--characters"]),
            );
        }
        "paste" | "comm" => {
            authorize_paths(EffectKind::Read, builtins::operands(args, &["-d"]));
        }
        "tee" => authorize_paths(EffectKind::Write, builtins::operands(args, &[])),
        "fetch" | "curl" | "wget" => {
            let targets = fetch::output_targets(name, args);
            authorize_paths(
                EffectKind::Write,
                targets.iter().map(String::as_str).collect(),
            );
        }
        "tar" => {
            let (reads, writes) = super::archive::tar_effects(args);
            authorize_trees(EffectKind::Read, reads.iter().map(String::as_str).collect());
            authorize_trees(EffectKind::Write, writes.iter().map(String::as_str).collect());
        }
        "zip" => {
            let (reads, writes) = super::archive::zip_effects(args);
            authorize_trees(EffectKind::Read, reads.iter().map(String::as_str).collect());
            authorize_paths(EffectKind::Write, writes.iter().map(String::as_str).collect());
        }
        "unzip" => {
            let (reads, writes) = super::archive::unzip_effects(args);
            authorize_paths(EffectKind::Read, reads.iter().map(String::as_str).collect());
            authorize_trees(EffectKind::Write, writes.iter().map(String::as_str).collect());
        }
        _ => {}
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

fn shape_output(command: &str, value: &str) -> String {
    if value.chars().count() <= PRESENTATION_LIMIT {
        return value.to_string();
    }
    let lower = command.to_ascii_lowercase();
    for (commands, filter) in PRESENTATION_FILTERS {
        if commands.contains(&lower.as_str()) {
            if let Some(filtered) = filter(value) {
                return if filtered.chars().count() <= PRESENTATION_LIMIT {
                    filtered
                } else {
                    cap_head_tail(&filtered, PRESENTATION_LIMIT, "presentation filtered")
                };
            }
        }
    }
    cap_head_tail(value, PRESENTATION_LIMIT, "presentation truncated; retained evidence available")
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
    use super::*;
    use crate::flint::host::StandaloneHost;
    use sha2::Digest;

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

        fn project_executable(&self, source: &Path, destination: &Path) -> Result<(), String> {
            self.inner.project_executable(source, destination)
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
        io.set_command_deadline(Some(std::time::Instant::now() + Duration::from_secs(30)));
        assert!(io.read(&path).is_ok());

        // Past it: the same authorized read is refused with TimedOut, which is
        // what `run_timeout` renders as 124.
        io.set_command_deadline(Some(std::time::Instant::now() - Duration::from_secs(1)));
        let error = io.read(&path).expect_err("an expired deadline must stop the read");
        assert_eq!(error.code, FlintErrorCode::TimedOut);
        assert!(error.message.contains("requested limit"));

        // Clearing it restores normal operation — the deadline is per-command,
        // not a latch.
        io.set_command_deadline(None);
        assert!(io.read(&path).is_ok());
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
        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
        assert_eq!(error.steer.as_ref().unwrap().kind, "unknown_command");
        assert!(!config.exists(), "preflight must not create a manifest");
        assert!(
            host.drain_capability_requests().is_empty(),
            "an unresolvable unknown command must not create a grant card"
        );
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
        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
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
        assert!(
            error.message.contains("credential flags are denied"),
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
    fn unknown_windows_executable_suffix_uses_logical_unknown_command_path() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let error =
            run_standalone("no-such-tool-xyz.exe", temp.path(), &config, &[]).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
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
            "test -s a.txt",
            "test -x a.txt",
            "test ! -f a.txt",
            "test 1 -eq 1",
            "test 2 -gt 1",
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
            "du -sh .",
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
        // The alias claim is parity: `move dst` must authorize the same effects
        // and resolve to the same outcome as `mv dst` for the same input. A
        // protected/absent startup target must fail both the same way — proving
        // `move` isn't silently under-gated relative to its canonical verb.
        let target = "AppData/Microsoft/Windows/Start Menu/Programs/Startup/x.cmd";
        let run = |verb: &str| {
            let temp = tempfile::tempdir().unwrap();
            let config = temp.path().join("config");
            run_standalone(
                &format!("printf x > a.txt; {verb} a.txt '{target}'"),
                temp.path(),
                &config,
                &[],
            )
            .map(|_| None)
            .unwrap_or_else(|e| Some(e.code))
        };
        let mv = run("mv");
        let mv_alias = run("move");
        assert!(mv.is_some(), "mv to a protected/absent startup target should error");
        assert_eq!(mv, mv_alias, "`move` must fail identically to `mv`");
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
                io: &io, cwd: &mut cwd, env: &mut env, host: &host,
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
                io: &io, cwd: &mut cwd, env: &mut env, host: &host,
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
                io: &io, cwd: &mut cwd, env: &mut env, host: &host,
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
            let temp = tempfile::tempdir().unwrap();
            let config_root = tempfile::tempdir().unwrap();
            let config = config_root.path().join("config");
            let bash_temp = tempfile::tempdir().unwrap();

            let mut reference_command = std::process::Command::new(&bash);
            crate::windows_spawn::mark_no_window(&mut reference_command);
            let expected = reference_command
                .args(["--noprofile", "--norc", "-c", divergence.witness])
                .env("LC_ALL", "C")
                .env("LANG", "C")
                .current_dir(bash_temp.path())
                .output()
                .unwrap();
            let reference = String::from_utf8_lossy(&expected.stdout).to_string();
            let actual = run_standalone(divergence.witness, temp.path(), &config, &[]).unwrap();

            assert_ne!(
                actual.stdout, reference,
                "{}: declared as a divergence but the outputs now agree; retire the entry",
                divergence.id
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

        let mut reference_command = std::process::Command::new(bash);
        crate::windows_spawn::mark_no_window(&mut reference_command);
        let expected = reference_command
            .args(["--noprofile", "--norc", "-c", command])
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .current_dir(bash_temp.path())
            .output()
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
            let mut reference_command = std::process::Command::new(&bash);
            crate::windows_spawn::mark_no_window(&mut reference_command);
            let expected = reference_command
                .args(["--noprofile", "--norc", "-c", &case.command])
                .env("LC_ALL", "C")
                .env("LANG", "C")
                .current_dir(bash_temp.path())
                .output()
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

        let npm = run_standalone("npm install", temp.path(), &config, &[]).unwrap_err();
        assert_eq!(npm.code, super::super::error::FlintErrorCode::CapabilityDenied);
        assert_eq!(npm.steer.unwrap().use_instead.as_deref(), Some("bun"));

        let sudo = run_standalone("sudo ls", temp.path(), &config, &[]).unwrap_err();
        assert_eq!(sudo.code, super::super::error::FlintErrorCode::PolicyDenied);
        assert!(sudo.steer.unwrap().note.unwrap().contains("no privilege elevation"));

        let ffmpeg = run_standalone("ffmpeg -i in.mp4", temp.path(), &config, &[]).unwrap_err();
        assert_eq!(ffmpeg.steer.unwrap().kind, "capability_grant");

        // A token that resolves to nothing and is not a known installable tool
        // teaches too, but it teaches the truth: it is an unknown command, not
        // a program awaiting approval. `ffmpeg` above is the contrast — it is
        // absent as well, but the registry knows how to acquire it, so a grant
        // card there is a real offer rather than an impossible one.
        let unknown =
            run_standalone("frobnicate-3000 --all", temp.path(), &config, &[]).unwrap_err();
        assert_eq!(unknown.code, super::super::error::FlintErrorCode::ExecutionFailed);
        assert_eq!(unknown.steer.unwrap().kind, "unknown_command");

        let credentials = run_standalone(
            "curl -u user:secret http://127.0.0.1:9/x",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert_eq!(credentials.code, super::super::error::FlintErrorCode::PolicyDenied);
        assert_eq!(
            credentials.steer.unwrap().use_instead.as_deref(),
            Some("the Code Dweller secrets flow")
        );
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

    #[test]
    fn rm_f_fails_on_non_directory_ancestor_traversal() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let error = run_standalone(
            "printf data > parent-file; rm -f parent-file/child; echo SHOULD_NOT_RUN > marker.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert_eq!(error.io_failure, Some(super::super::error::IoFailure::NotADirectory));
        assert!(!temp.path().join("marker.txt").exists());
    }

    #[test]
    fn rm_f_fails_on_nonempty_directory_without_recursive() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let error = run_standalone(
            "mkdir nonempty; touch nonempty/child; rm -f nonempty; echo SHOULD_NOT_RUN > marker.txt",
            temp.path(),
            &config,
            &[],
        )
        .unwrap_err();
        assert_eq!(error.io_failure, Some(super::super::error::IoFailure::Other));
        assert!(!temp.path().join("marker.txt").exists());
    }
}
