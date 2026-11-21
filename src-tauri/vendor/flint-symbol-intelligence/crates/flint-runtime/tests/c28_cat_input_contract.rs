//! C28 / D-15 â€” `cat` stdin, special-input, and per-operand failure behavior.
//!
//! Code Dweller's `cat` is the only reader that accepts more than one operand,
//! so it is the only one that can show multi-operand continuation at all. Its
//! contract, measured through `flint::executor::execute` at
//! `3bacd37ebfd9780ff4389eb304ded3d899d974a4`, reproduced verbatim here:
//!
//! ```text
//!   cat                   -> stdin, status 0
//!   cat -                 -> stdin, status 0
//!   cat /dev/stdin        -> stdin, status 0
//!   cat /dev/null         -> nothing, status 0
//!   cat a.txt             -> a.txt, status 0
//!   cat a.txt missing.txt -> a.txt + "cat: missing.txt: No such fileâ€¦", status 1
//!   cat a.txt d b.txt     -> a.txt + b.txt + "cat: d: Is a directory", status 1
//!   cat -n a.txt          -> refusal, request aborts
//!   cat -- a.txt          -> a.txt, status 0
//!   cat -- -a.txt         -> operand named "-a.txt", status 1 if absent
//! ```
//!
//! Three operand spellings are INPUTS rather than paths, and the difference is
//! load-bearing: `-` and `/dev/stdin` re-emit stdin at that operand's position,
//! and `/dev/null` contributes nothing. An interpreter that only recorded
//! "were there operands" would lose both orderings.
//!
//! The authorization side is part of the same contract. Standalone models those
//! three spellings as pseudo-inputs instead of filesystem paths, so they must
//! produce NO filesystem grant â€” a grant for `/dev/null` would authorize a
//! Windows path that is never read. Only real operands are authorized, and each
//! one before it is read (C11/C12, unchanged here).

use async_trait::async_trait;
use flint_core::ErrorCode;
use flint_runtime::evidence::EvidenceEvent;
use flint_runtime::{
    AuthorizationRequest, CapabilityRequest, CapabilityResolution, CapabilityResolver, EventSink,
    EvidenceSink, ExecutionLimits, ExecutionOutcome, ExecutionRequest, FlintRuntime, HostError,
    LocalHost, LocalHostOptions, PolicyDecision, PolicyEngine, RuntimeEvent, WorkspaceMutationEvent,
    WorkspaceMutationSink,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MISSING: &str = "cat: missing.txt: No such file or directory\n";

fn request(script: &str, cwd: &Path, state: &Path) -> ExecutionRequest {
    ExecutionRequest {
        script: script.into(),
        cwd: cwd.into(),
        state_root: state.into(),
        environment: BTreeMap::new(),
        limits: ExecutionLimits::default(),
        correlation: BTreeMap::new(),
    }
}

fn stdout(result: &flint_runtime::ExecutionResult) -> &[u8] {
    &result.stdout.retained
}

fn stderr(result: &flint_runtime::ExecutionResult) -> &[u8] {
    &result.stderr.retained
}

/// The shell result a `cat` invocation produced, reduced to what a caller sees.
#[derive(Debug, PartialEq, Eq)]
struct CatRun {
    outcome: ExecutionOutcome,
    status: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl From<flint_runtime::ExecutionResult> for CatRun {
    fn from(result: flint_runtime::ExecutionResult) -> Self {
        Self {
            outcome: result.outcome,
            status: result.shell_exit_code,
            stdout: result.stdout.retained,
            stderr: result.stderr.retained,
        }
    }
}

/// A workspace holding the controlled fixtures every case below shares. No case
/// depends on a machine file: each temp root is created by the test itself.
struct Fixture {
    /// Held only so the temp root outlives the tests that read its fixtures.
    _workspace: tempfile::TempDir,
    state: tempfile::TempDir,
    host: LocalHost,
    root: PathBuf,
}

impl Fixture {
    async fn new() -> Self {
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let root = workspace.path().to_path_buf();
        std::fs::write(root.join("a.txt"), b"A\n").unwrap();
        std::fs::write(root.join("b.txt"), b"B\n").unwrap();
        std::fs::write(root.join("empty.txt"), b"").unwrap();
        // Embedded NUL and a non-UTF-8 byte: `cat` copies bytes and does not
        // decode text, so a reader that round-tripped through a String would
        // lose both of these.
        std::fs::write(root.join("bin.dat"), [0x00u8, 0xff, 0x00, b'\n']).unwrap();
        std::fs::create_dir(root.join("d")).unwrap();
        let host = LocalHost::open(LocalHostOptions {
            workspace_root: root.clone(),
            state_root: state.path().to_path_buf(),
            noninteractive: true,
        })
        .await
        .unwrap();
        Self {
            _workspace: workspace,
            state,
            host,
            root,
        }
    }

    async fn run(&self, script: &str) -> flint_runtime::ExecutionResult {
        self.host
            .runtime()
            .execute(request(script, &self.root, self.state.path()))
            .await
            .expect("a `cat` operand failure is a shell result, not a refusal")
    }
}

// --- Stdin and the special input spellings. ---

/// The three ways to ask for stdin all mean stdin, and none of them is a path.
#[tokio::test]
async fn c28_stdin_spellings_all_read_the_commands_own_stdin() {
    let fixture = Fixture::new().await;
    for script in [
        "printf 'S\\n' | cat",
        "printf 'S\\n' | cat -",
        "printf 'S\\n' | cat /dev/stdin",
    ] {
        let run = CatRun::from(fixture.run(script).await);
        assert_eq!(
            run,
            CatRun {
                outcome: ExecutionOutcome::Completed,
                status: Some(0),
                stdout: b"S\n".to_vec(),
                stderr: Vec::new(),
            },
            "{script}"
        );
    }
}

/// `/dev/null` is an input that is always empty â€” and it is NOT "no operand".
///
/// That distinction is why the interpreter keeps a plan rather than a flag:
/// `cat` with no operand re-emits stdin, while `cat /dev/null` with a full
/// stdin pending emits nothing.
#[tokio::test]
async fn c28_dev_null_is_empty_input_not_missing_stdin() {
    let fixture = Fixture::new().await;
    let run = CatRun::from(fixture.run("printf 'S\\n' | cat /dev/null").await);
    assert_eq!(run.outcome, ExecutionOutcome::Completed);
    assert_eq!(run.status, Some(0));
    assert!(run.stdout.is_empty(), "stdin must NOT leak into /dev/null");
    assert!(run.stderr.is_empty());
}

/// stdin appears at the operand's written position, not first and not last.
#[tokio::test]
async fn c28_stdin_appears_at_its_operand_position() {
    let fixture = Fixture::new().await;
    for (script, expected) in [
        ("printf 'S\\n' | cat - a.txt", "S\nA\n"),
        ("printf 'S\\n' | cat a.txt -", "A\nS\n"),
        ("printf 'S\\n' | cat a.txt - b.txt", "A\nS\nB\n"),
    ] {
        let run = CatRun::from(fixture.run(script).await);
        assert_eq!(String::from_utf8_lossy(&run.stdout), expected, "{script}");
        assert_eq!(run.status, Some(0), "{script}");
        assert!(run.stderr.is_empty(), "{script}");
    }
}

/// Binary payloads survive: `cat` copies bytes, embedded NUL included.
#[tokio::test]
async fn c28_binary_and_empty_files_are_copied_verbatim() {
    let fixture = Fixture::new().await;
    let binary = CatRun::from(fixture.run("cat bin.dat").await);
    assert_eq!(binary.stdout, [0x00u8, 0xff, 0x00, b'\n']);
    assert_eq!(binary.status, Some(0));

    let empty = CatRun::from(fixture.run("cat empty.txt").await);
    assert!(empty.stdout.is_empty());
    assert_eq!(empty.status, Some(0));
}

// --- Per-operand failure behavior. ---

/// A failed operand is a shell status, and the operands around it still run.
///
/// This is the case that motivated the batch: a reader that stopped at the
/// first failure would emit only `A\n` and discard the rest, and one that kept
/// going but reported success would let `cat f missing && next` proceed.
#[tokio::test]
async fn c28_failed_operand_is_a_status_and_later_operands_still_run() {
    let fixture = Fixture::new().await;
    for script in [
        "cat a.txt missing.txt",
        "cat missing.txt a.txt",
        "cat a.txt d b.txt",
    ] {
        let run = CatRun::from(fixture.run(script).await);
        assert_eq!(run.outcome, ExecutionOutcome::Completed, "{script}");
        assert_eq!(run.status, Some(1), "{script}");
        assert!(run.stderr.starts_with(b"cat: "), "{script}");
    }
    // Bytes from successful operands survive on both sides of a failure.
    assert_eq!(
        stdout(&fixture.run("cat a.txt missing.txt b.txt").await),
        b"A\nB\n"
    );
    assert_eq!(stdout(&fixture.run("cat a.txt d b.txt").await), b"A\nB\n");
    assert_eq!(
        stderr(&fixture.run("cat a.txt d b.txt").await),
        b"cat: d: Is a directory\n"
    );
}

/// Diagnostics are per-operand and appear in operand order, repeatably.
#[tokio::test]
async fn c28_multiple_failures_produce_deterministic_ordered_diagnostics() {
    let fixture = Fixture::new().await;
    let expected = b"cat: missing1.txt: No such file or directory\n\
                    cat: missing2.txt: No such file or directory\n\
                    cat: d: Is a directory\n";
    for _ in 0..3 {
        let run = CatRun::from(fixture.run("cat missing1.txt missing2.txt d").await);
        assert_eq!(run.status, Some(1));
        assert_eq!(run.stderr, expected);
        assert!(run.stdout.is_empty());
    }
}

/// The final status is nonzero if ANY operand failed, and `$?` sees it.
#[tokio::test]
async fn c28_final_status_is_nonzero_when_any_operand_failed() {
    let fixture = Fixture::new().await;
    let result = fixture
        .run("cat a.txt missing.txt; printf 'status=%s\\n' $?")
        .await;
    assert_eq!(stdout(&result), b"A\nstatus=1\n");
    assert_eq!(stderr(&result), MISSING.as_bytes());
}

/// An ordinary operand failure is never promoted into an aborting FlintError.
///
/// `cat missing.txt || echo fallback` is an ordinary recovery idiom. If a miss
/// aborted the request it would be unreachable, and this is the boundary that
/// keeps the shell's own failure machinery â€” not the interpreter â€” in charge.
#[tokio::test]
async fn c28_ordinary_operand_failures_stay_shell_results() {
    let fixture = Fixture::new().await;
    let result = fixture
        .run("cat missing.txt || printf 'recovered:%s\\n' $?")
        .await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert!(result.runtime_error.is_none());
    assert_eq!(stdout(&result), b"recovered:1\n");
    assert_eq!(stderr(&result), MISSING.as_bytes());

    let skipped = fixture
        .run("cat missing.txt && printf 'SHOULD_NOT_RUN'")
        .await;
    assert!(stdout(&skipped).is_empty());
}

/// `cat` reads no flags, and an unsupported one is refused rather than dropped.
#[tokio::test]
async fn c28_unsupported_flags_are_refused_not_discarded() {
    let fixture = Fixture::new().await;
    for script in ["cat -n a.txt", "cat --bogus a.txt", "cat -A a.txt"] {
        let result = fixture.run(script).await;
        assert_eq!(result.outcome, ExecutionOutcome::Failed, "{script}");
        let code = result
            .runtime_error
            .as_ref()
            .expect("an unsupported flag is a structured refusal")
            .code
            .clone();
        // Standalone's established option-refusal class; Code Dweller names the
        // same refusal UnsupportedConstruct. Both abort the request, which is
        // the shared contract â€” the class label is C09/C15 territory, not C28.
        assert_eq!(code, ErrorCode::UnsupportedOption, "{script}");
        assert!(stdout(&result).is_empty(), "{script}");
    }
}

/// `--` ends option parsing, so a `-`-named file is a file and not a flag.
#[tokio::test]
async fn c28_double_dash_ends_option_parsing() {
    let fixture = Fixture::new().await;
    let result = fixture.run("cat -- a.txt").await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(stdout(&result), b"A\n");
    assert_eq!(result.shell_exit_code, Some(0));

    // The operand is the NAME "-a.txt" â€” not an option, and not a refusal.
    let absent = fixture.run("cat -- -a.txt").await;
    assert_eq!(absent.outcome, ExecutionOutcome::Completed);
    assert_eq!(absent.shell_exit_code, Some(1));
    assert_eq!(stderr(&absent), b"cat: -a.txt: No such file or directory\n");
}

// --- The authorization invariant. ---

struct RecordingPolicy(Arc<Mutex<Vec<AuthorizationRequest>>>);
#[async_trait]
impl PolicyEngine for RecordingPolicy {
    async fn evaluate(&self, request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        self.0.lock().unwrap().push(request);
        Ok(PolicyDecision::Allow)
    }
}

struct NoCapabilities;
#[async_trait]
impl CapabilityResolver for NoCapabilities {
    async fn resolve(
        &self,
        _request: CapabilityRequest,
    ) -> Result<CapabilityResolution, HostError> {
        Err(HostError {
            code: "unavailable".into(),
            message: "this contract exercises builtins only".into(),
        })
    }
}

struct Discard;
#[async_trait]
impl EvidenceSink for Discard {
    async fn append(&self, _event: EvidenceEvent) -> Result<(), HostError> {
        Ok(())
    }
}
#[async_trait]
impl EventSink for Discard {
    async fn emit(&self, _event: RuntimeEvent) -> Result<(), HostError> {
        Ok(())
    }
}
#[async_trait]
impl WorkspaceMutationSink for Discard {
    async fn append(&self, _event: WorkspaceMutationEvent) -> Result<(), HostError> {
        Ok(())
    }
}

/// Run `script` and return the workspace alongside every filesystem path the
/// runtime asked to authorize. The workspace travels with the list so a caller
/// can prove the grants stayed inside it, and so the directory still exists
/// when the caller resolves those paths.
async fn authorizations(script: &str) -> (tempfile::TempDir, Vec<String>) {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let root = workspace.path().to_path_buf();
    std::fs::write(root.join("a.txt"), b"A\n").unwrap();
    std::fs::write(root.join("b.txt"), b"B\n").unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let runtime = FlintRuntime::builder()
        .policy_engine(Arc::new(RecordingPolicy(recorded.clone())))
        .capability_resolver(Arc::new(NoCapabilities))
        .evidence_sink(Arc::new(Discard))
        .event_sink(Arc::new(Discard))
        .mutation_sink(Arc::new(Discard))
        .build()
        .unwrap();
    runtime
        .execute(request(script, &root, state.path()))
        .await
        .expect("builtin-only script");
    // The runtime holds a clone of `recorded` for its own lifetime, so the
    // recorded set is read back while the guard is still alive.
    let decisions = recorded.lock().unwrap();
    let paths: Vec<String> = decisions
        .iter()
        .map(|entry| match entry {
            AuthorizationRequest::FileRead { path, .. }
            | AuthorizationRequest::FileWrite { path, .. }
            | AuthorizationRequest::FileDelete { path, .. } => path.display().to_string(),
            other => panic!("cat declared an unexpected effect: {other:?}"),
        })
        .collect();
    (workspace, paths)
}

/// A pseudo-input is not a filesystem path, so it must not be authorized as one.
#[tokio::test]
async fn c28_pseudo_inputs_receive_no_filesystem_authorization() {
    for script in ["cat", "cat -", "cat /dev/stdin", "cat /dev/null"] {
        let (_workspace, requested) = authorizations(script).await;
        assert!(
            requested.is_empty(),
            "{script} must not declare a filesystem effect, got {requested:?}"
        );
    }
}

/// Every real operand is authorized, in operand order, and nothing else is.
#[tokio::test]
async fn c28_authorization_targets_exactly_the_real_operands_in_order() {
    let (workspace, requested) = authorizations("cat - a.txt /dev/null b.txt missing.txt").await;
    let root = workspace.path();
    let names: Vec<String> = requested
        .iter()
        .map(|path| {
            Path::new(path)
                .file_name()
                .expect("an authorized cat operand names a file")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    // `missing.txt` is authorized too: an operand that turns out to be absent is
    // still an operand, and authorizing it up front is what keeps its read
    // inside the broker path instead of around it. A failure on one operand
    // therefore cannot push a later one outside the authorized set.
    assert_eq!(names, ["a.txt", "b.txt", "missing.txt"]);
    // Every grant stays inside this test's own workspace root. A pseudo-input
    // that had been turned into a path resolves outside it — a drive-rooted
    // device path on Windows — so containment proves the point without
    // pattern-matching a temp directory's random name. `lexical` hands the
    // policy a verbatim `\\?\` path, which is stripped here only so the
    // comparison is on resolved paths, not spellings: a Windows runner hands
    // the test an 8.3 short name while the policy's verbatim grant carries the
    // long one.
    for path in &requested {
        let normalized = Path::new(path.strip_prefix(r"\\?\").unwrap_or(path));
        assert!(
            std::fs::canonicalize(
                normalized.parent().expect("an authorized operand has a parent"),
            )
            .unwrap_or_else(|error| panic!("{path} does not resolve: {error}"))
            .starts_with(std::fs::canonicalize(root).expect("the workspace root resolves")),
            "{path} escaped the workspace root {root:?}"
        );
    }
}
