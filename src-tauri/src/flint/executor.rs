use super::{
    ast::{AndOrOp, Pipeline, RedirectionKind, Script, SimpleCommand},
    builtins::{self, BuiltinContext, CommandResult},
    error::{FlintError, FlintErrorCode},
    expand::expand_word,
    io::{resolve_path, EffectKind, FlintIo},
    manifest::CapabilityManifest,
    parser,
    policy,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    time::Instant,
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

#[derive(Clone)]
struct ShellState {
    cwd: PathBuf,
    env: BTreeMap<String, String>,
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

pub fn execute(
    command: &str,
    cwd: &Path,
    config_dir: &Path,
    environment_additions: &[(String, String)],
) -> Result<FlintOutput, FlintError> {
    let script = parser::parse(command)?;
    policy::gate(&script)?;
    let io = FlintIo::new();
    let manifest = CapabilityManifest::load_or_bootstrap(config_dir, &io)?;
    let env = safe_shell_environment(environment_additions);
    let mut state = ShellState { cwd: cwd.to_path_buf(), env };
    let mut evidence = Vec::new();
    let result = run_script(&script, &mut state, &io, &manifest, environment_additions, &mut evidence)?;
    let command_name = evidence.last().map(|item| item.command.as_str()).unwrap_or("");
    let semantic_stdout = String::from_utf8_lossy(&result.stdout).to_string();
    let semantic_stderr = String::from_utf8_lossy(&result.stderr).to_string();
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

fn run_script(
    script: &Script,
    state: &mut ShellState,
    io: &FlintIo,
    manifest: &CapabilityManifest,
    additions: &[(String, String)],
    evidence: &mut Vec<CommandEvidence>,
) -> Result<CommandResult, FlintError> {
    let mut aggregate = CommandResult::success(Vec::new());
    for list in &script.lists {
        let mut current = run_pipeline(&list.first, state, io, manifest, additions, evidence)?;
        aggregate.stdout.extend_from_slice(&current.stdout);
        aggregate.stderr.extend_from_slice(&current.stderr);
        for (op, pipeline) in &list.rest {
            let should_run = matches!(op, AndOrOp::And) && current.status == 0
                || matches!(op, AndOrOp::Or) && current.status != 0;
            if should_run {
                current = run_pipeline(pipeline, state, io, manifest, additions, evidence)?;
                aggregate.stdout.extend_from_slice(&current.stdout);
                aggregate.stderr.extend_from_slice(&current.stderr);
            }
        }
        aggregate.status = current.status;
        aggregate.native_status = current.native_status;
    }
    Ok(aggregate)
}

fn run_pipeline(
    pipeline: &Pipeline,
    state: &mut ShellState,
    io: &FlintIo,
    manifest: &CapabilityManifest,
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
    additions: &[(String, String)],
    evidence: &mut Vec<CommandEvidence>,
) -> Result<CommandResult, FlintError> {
    let mut argv = Vec::new();
    let mut substitution_index = 0u64;
    for word in &command.words {
        let mut sub_state = state.clone();
        let expanded = expand_word(&word.raw, &state.cwd, &mut state.env, io, |body| {
            let nested = parser::parse(body)?;
            policy::gate(&nested)?;
            let mut nested_evidence = Vec::new();
            let result = run_script(&nested, &mut sub_state, io, manifest, additions, &mut nested_evidence)?;
            substitution_index += 1;
            let base = command.id.saturating_mul(1_000_000)
                .saturating_add(substitution_index.saturating_mul(10_000));
            for item in &mut nested_evidence {
                item.node_id = base.saturating_add(item.node_id);
                item.pipeline_id = base.saturating_add(item.pipeline_id);
            }
            evidence.extend(nested_evidence);
            Ok(String::from_utf8_lossy(&result.stdout).to_string())
        })?;
        argv.extend(expanded);
    }
    while argv.first().is_some_and(|word| is_assignment(word)) {
        let assignment = argv.remove(0);
        let (key, value) = assignment.split_once('=').unwrap();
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
        let targets = expand_word(&redirect.target.raw, &state.cwd, &mut state.env, io, |_| {
            Err(FlintError::unsupported("command substitution in redirection targets", redirect.target.offset))
        })?;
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
            RedirectionKind::StderrToStdout => unreachable!(),
        }
    }
    if argv.is_empty() {
        evidence.push(CommandEvidence {
            node_id: command.id,
            pipeline_id,
            command: "assignment".to_string(),
            argv: Vec::new(),
            shell_exit_code: 0,
            native_exit_code: None,
            duration_ms: 0,
            stdout_bytes: 0,
            stderr_bytes: 0,
            gate_decision: "allowed".to_string(),
            capability: "builtin".to_string(),
        });
        return Ok(CommandResult::success(Vec::new()));
    }
    let started = Instant::now();
    let name = argv[0].clone();
    let args = &argv[1..];
    policy::gate_expanded(&name, args)?;
    authorize_builtin_effects(&name, args, state, io);
    let (mut result, capability) = if builtins::is_builtin(&name) {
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
        let mut context = BuiltinContext {
            io,
            cwd: &mut state.cwd,
            env: &mut state.env,
        };
        let result = builtins::run(&name, args, &stdin, &mut context)?
            .expect("is_builtin and run must share one command registry");
        (result, "builtin".to_string())
    } else {
        let capability = manifest.resolve(&name)?;
        let child_env = manifest.sanitized_environment(additions, io)?;
        let stdin: Box<dyn Read + Send> = match stdin_override.take() {
            Some(stdin) => Box::new(Cursor::new(stdin)),
            None => pipeline_stdin,
        };
        let output = crate::agent_subprocess::spawn_agent_program_blocking(
            capability.executable.clone(), args.to_vec(), state.cwd.clone(), child_env, stdin,
        ).map_err(|error| builtins::external_failure(error.to_string()))?;
        (CommandResult {
            status: output.exit_code.unwrap_or(1),
            native_status: output.native_exit_code,
            stdout: output.stdout.into_bytes(),
            stderr: output.stderr.into_bytes(),
        }, capability.executable.to_string_lossy().to_string())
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
        command: name,
        argv,
        shell_exit_code: result.status,
        native_exit_code: result.native_status,
        duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        stdout_bytes,
        stderr_bytes,
        gate_decision: "allowed".to_string(),
        capability,
    });
    Ok(result)
}

fn authorize_builtin_effects(
    name: &str,
    args: &[String],
    state: &ShellState,
    io: &FlintIo,
) {
    let authorize_paths = |kind, values: Vec<&str>| {
        for value in values {
            let virtual_path = value.replace('\\', "/").to_ascii_lowercase();
            if value != "-" && !virtual_path.starts_with("/dev/") {
                io.authorize_path(kind, &resolve_path(&state.cwd, value));
            }
        }
    };

    match name {
        "cd" => {
            let target = args
                .first()
                .map(String::as_str)
                .or_else(|| state.env.get("HOME").map(String::as_str))
                .unwrap_or(".");
            authorize_paths(EffectKind::Read, vec![target]);
        }
        "cat" => authorize_paths(EffectKind::Read, builtins::operands(args, &[])),
        "ls" => {
            let values = builtins::operands(args, &[]);
            authorize_paths(
                EffectKind::Read,
                if values.is_empty() { vec!["."] } else { values },
            );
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
        "mkdir" | "touch" => {
            authorize_paths(EffectKind::Write, builtins::operands(args, &[]));
        }
        "rm" => authorize_paths(EffectKind::Delete, builtins::operands(args, &[])),
        "cp" => {
            let values = builtins::operands(args, &[]);
            if values.len() == 2 {
                authorize_paths(EffectKind::Read, vec![values[0]]);
                authorize_paths(EffectKind::Write, vec![values[1]]);
            }
        }
        "mv" => {
            let values = builtins::operands(args, &[]);
            if values.len() == 2 {
                authorize_paths(EffectKind::Delete, vec![values[0]]);
                authorize_paths(EffectKind::Write, vec![values[1]]);
            }
        }
        _ => {}
    }
}

fn is_assignment(value: &str) -> bool {
    value.split_once('=').is_some_and(|(key, _)| !key.is_empty() && key.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') && !key.starts_with(|ch: char| ch.is_ascii_digit()))
}

fn safe_shell_environment(additions: &[(String, String)]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in ["HOME", "USERPROFILE", "TEMP", "TMP", "LANG", "LC_ALL"] {
        if let Ok(value) = std::env::var(key) { env.insert(key.to_string(), value); }
    }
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

    #[test]
    fn builtins_pipeline_expansion_and_redirection_execute() {
        let temp=tempfile::tempdir().unwrap(); let config=temp.path().join("config");
        let output=execute("X='hello world'; printf '%s\\n' \"$X\" | grep world > result.txt; cat result.txt",temp.path(),&config,&[]).unwrap();
        assert_eq!(output.shell_exit_code,0); assert_eq!(output.stdout,"hello world\n"); assert_eq!(output.evidence.len(),4);
        assert_eq!(output.evidence[2].stdout_bytes,"hello world\n".len());
    }

    #[test]
    fn seeded_backticks_and_grep_count_execute() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let output = execute(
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
        let error=execute("echo x > 'AppData/Microsoft/Windows/Start Menu/Programs/Startup/x.cmd'",temp.path(),&config,&[]).unwrap_err();
        assert_eq!(error.code,super::super::error::FlintErrorCode::PolicyDenied);
    }

    #[test]
    fn expanded_startup_redirection_is_gated_before_io() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let error = execute(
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
        let output=execute("git --version",temp.path(),&config,&[]).unwrap();
        assert_eq!(output.shell_exit_code,0);
        assert!(output.stdout.to_ascii_lowercase().contains("git version"));
        assert_eq!(output.evidence[0].command,"git");
        assert_ne!(output.evidence[0].capability,"builtin");
    }

    #[test]
    fn manifested_cargo_reaches_its_brokered_rustc_child() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let command = concat!(
            "mkdir src; ",
            "printf '%s\\n' '[package]' 'name = \"flint_probe\"' 'version = \"0.1.0\"' ",
            "'edition = \"2021\"' > Cargo.toml; ",
            "printf '%s\\n' 'pub fn answer() -> u32 { 42 }' > src/lib.rs; ",
            "cargo check"
        );
        let output = execute(command, temp.path(), &config, &[]).unwrap();
        assert_eq!(output.shell_exit_code, 0, "{}", output.stderr);
        let verify_io = FlintIo::new();
        let target = temp.path().join("target");
        verify_io.authorize_path(EffectKind::Read, &target);
        assert!(verify_io.metadata(&target).unwrap().is_dir());
        assert_eq!(output.evidence.last().unwrap().command, "cargo");
    }

    #[test]
    fn glob_expands_only_when_unquoted() {
        let temp=tempfile::tempdir().unwrap(); let config=temp.path().join("config");
        let output=execute("touch a.txt b.rs; echo *.txt; echo \"*.txt\"",temp.path(),&config,&[]).unwrap();
        assert_eq!(output.stdout,"a.txt\n*.txt\n");
    }

    #[test]
    fn core_userland_options_do_not_become_file_operands() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let head = execute(
            "printf '%s\\n' c a b | sort | head -n 2",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(head.stdout, "a\nb\n");

        let sed = execute(
            "printf '%s\\n' first second | sed -n '2p'",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(sed.stdout, "second\n");

        let awk = execute(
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
        let output = execute(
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
        let producer = "python -c 'import sys;sys.stdout.buffer.write(b\"out\\n\");sys.stderr.buffer.write(b\"err\\n\")'";

        let merged = execute(
            &format!("{producer} > merged.txt 2>&1"),
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert!(merged.stdout.is_empty());
        assert!(merged.stderr.is_empty());
        let verify_io = FlintIo::new();
        let merged_path = temp.path().join("merged.txt");
        verify_io.authorize_path(EffectKind::Read, &merged_path);
        assert_eq!(verify_io.read_to_string(&merged_path).unwrap(), "out\nerr\n");

        let split = execute(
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

        execute(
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
        let output = execute(
            "printf hidden > /dev/null; printf '%s\\n' kept; printf '%s\\n' piped | cat /dev/stdin; cat /dev/null",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(output.stdout, "kept\npiped\n");

        let stderr = execute(
            "python -c 'import sys;sys.stderr.buffer.write(b\"hidden\\n\")' 2> /dev/null",
            temp.path(),
            &config,
            &[],
        )
        .unwrap();
        assert!(stderr.stderr.is_empty());
    }

    #[test]
    fn builtins_cannot_mint_their_own_io_authority() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("secret.txt");
        let setup_io = FlintIo::new();
        setup_io.authorize_path(EffectKind::Write, &file);
        setup_io.write(&file, b"secret", false).unwrap();
        let io = FlintIo::new();
        let mut cwd = temp.path().to_path_buf();
        let mut env = BTreeMap::new();
        let mut context = BuiltinContext {
            io: &io,
            cwd: &mut cwd,
            env: &mut env,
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
    fn differential_oracle_language_semantics_meet_frozen_floors() {
        #[derive(Deserialize)]
        struct OracleCase {
            id: String,
            families: Vec<String>,
            command: String,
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
        if std::process::Command::new(&bash)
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

        let mut passed = 0usize;
        let mut family_scores = BTreeMap::<String, (usize, usize)>::new();
        let mut mismatches = Vec::new();
        for case in &cases {
            let temp = tempfile::tempdir().unwrap();
            let config = temp.path().join("config");
            let expected = std::process::Command::new(&bash)
                .args(["--noprofile", "--norc", "-c", &case.command])
                .current_dir(temp.path())
                .output()
                .unwrap();
            let matches = match execute(&case.command, temp.path(), &config, &[]) {
                Ok(actual) => {
                    let matches = actual.shell_exit_code == expected.status.code().unwrap_or(1)
                        && actual.stdout.as_bytes() == expected.stdout.as_slice()
                        && actual.stderr.as_bytes() == expected.stderr.as_slice();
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
                Err(error) => {
                    mismatches.push(format!("{}: Flint error: {error:?}", case.id));
                    false
                }
            };
            if matches {
                passed += 1;
            }
            for family in &case.families {
                let score = family_scores.entry(family.clone()).or_default();
                score.1 += 1;
                if matches {
                    score.0 += 1;
                }
            }
        }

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
}
