//! C33 / B-13 — `md5sum` and `sha256sum`: algorithms, multiple operands, stdin,
//! per-operand failure, and output formatting.
//!
//! Every digest below was measured from GNU coreutils 8.32 (`md5sum`/
//! `sha256sum`) on these exact fixture bytes, not computed by the code under
//! test:
//!
//! ```text
//!   md5sum a.txt b.txt  -> <md5 a> SP SP a.txt, <md5 b> SP SP b.txt   status 0
//!   md5sum              -> <md5 stdin> SP SP -                        status 0
//!   md5sum -            -> <md5 stdin> SP SP -                        status 0
//!   md5sum              -> (empty stdin) d41d8cd9...  -                status 0
//!   md5sum missing.txt  -> (no stdout) "md5sum: missing.txt: No such
//!                          file or directory"                         status 1
//!   md5sum a m b        -> <md5 a> SP SP a.txt, <md5 b> SP SP b.txt   status 1
//!   md5sum -- a.txt     -> <md5 a> SP SP a.txt                        status 0
//! ```
//!
//! Three things here are load-bearing, and all three were wrong somewhere.
//!
//! **The separator is TWO SPACES and the stdin label is the operand as
//! written.** `sha256sum /dev/stdin` ends in `/dev/stdin`, not `-`. A tab, a
//! single space, or a normalised label all survive a "does it contain a digest"
//! smoke test while breaking every real consumer of the format.
//!
//! **A failed operand does NOT abort the invocation.** This is the batch's
//! fail-closed surface, and the reference's behaviour is the non-obvious one:
//! it digests every operand it *can* read, writes those lines, reports the
//! failures on stderr, and exits nonzero. Both sides previously aborted, which
//! discarded digests already in hand and made output depend on which operand
//! happened to fail. Continuation plus a nonzero status is what fails closed
//! here — aborting is the *less* safe of the two, because it silently drops
//! output the caller asked for.
//!
//! **A failed operand is a shell status, never a FlintError.** The script keeps
//! running, so `md5sum missing && next` must not run `next`.

use async_trait::async_trait;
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

/// Digests of the fixture bytes, from GNU coreutils 8.32.
/// `a.txt` is "A", `b.txt` is "B", `empty.txt` is "", `hello.txt` is "hello".
const MD5_A: &str = "7fc56270e7a70fa81a5935b72eacbe29";
const MD5_B: &str = "9d5ed678fe57bcca610140957afab571";
const MD5_EMPTY: &str = "d41d8cd98f00b204e9800998ecf8427e";
const MD5_HELLO: &str = "5d41402abc4b2a76b9719d911017c592";
const SHA256_A: &str = "559aead08264d5795d3909718cdd05abd49572e84fe55590eef31a88a08fdffd";
const SHA256_B: &str = "df7e70e5021544f4834bbee64a9e3789febc4be81470df629cad6ddb03320a5c";
const SHA256_EMPTY: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const SHA256_HELLO: &str =
    "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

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

/// The shell result a checksum invocation produced, reduced to what a caller sees.
#[derive(Debug, PartialEq, Eq)]
struct HashRun {
    outcome: ExecutionOutcome,
    status: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl From<flint_runtime::ExecutionResult> for HashRun {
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
        std::fs::write(root.join("a.txt"), b"A").unwrap();
        std::fs::write(root.join("b.txt"), b"B").unwrap();
        std::fs::write(root.join("empty.txt"), b"").unwrap();
        std::fs::write(root.join("hello.txt"), b"hello").unwrap();
        // Embedded NUL and a non-UTF-8 byte. A checksum must hash RAW BYTES; an
        // implementation that round-tripped through a String would either fail
        // to decode this or digest the wrong bytes.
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
            .expect("a `md5sum` operand failure is a shell result, not a refusal")
    }
}

// --- Algorithms. ---

/// Both algorithms exist and produce the reference digests.
///
/// `md5sum` was absent from this side entirely and `sha256sum` was the only
/// spelling, so the algorithm SET is half the batch.
#[tokio::test]
async fn c33_both_algorithms_digest_to_the_reference_values() {
    let fixture = Fixture::new().await;
    for (tool, hello) in [("md5sum", MD5_HELLO), ("sha256sum", SHA256_HELLO)] {
        let run = HashRun::from(fixture.run(&format!("{tool} hello.txt")).await);
        assert_eq!(run.outcome, ExecutionOutcome::Completed, "{tool}");
        assert_eq!(run.status, Some(0), "{tool}");
        assert_eq!(
            run.stdout,
            format!("{hello}  hello.txt\n").into_bytes(),
            "{tool}"
        );
        assert!(run.stderr.is_empty(), "{tool}");
    }
}

/// Digests are over raw bytes, so a file with NUL and invalid UTF-8 still hashes.
#[tokio::test]
async fn c33_digests_are_over_raw_bytes_not_decoded_text() {
    let fixture = Fixture::new().await;
    let run = HashRun::from(fixture.run("sha256sum bin.dat").await);
    assert_eq!(run.status, Some(0));
    let text = String::from_utf8_lossy(&run.stdout).to_string();
    let (digest, label) = text.split_once("  ").expect("two-space separator");
    assert_eq!(digest.len(), 64, "sha256 hex is 64 chars: {digest}");
    assert!(digest.chars().all(|ch| ch.is_ascii_hexdigit()));
    assert_eq!(label, "bin.dat\n");
}

// --- Output formatting. ---

/// The exact bytes: `digest`, TWO SPACES, the operand, newline.
///
/// A tab or a single space would satisfy any "contains a digest" check and
/// break every real reader of the format, so the bytes are pinned literally.
#[tokio::test]
async fn c33_output_is_digest_two_spaces_operand() {
    let fixture = Fixture::new().await;
    let run = HashRun::from(fixture.run("md5sum a.txt").await);
    assert_eq!(run.stdout, format!("{MD5_A}  a.txt\n").into_bytes());
    let raw = &run.stdout;
    assert_eq!(&raw[32..34], b"  ", "separator must be two spaces");
    assert!(!raw.contains(&b'\t'), "coreutils checksum format has no tab");
    assert_eq!(&raw[34..], b"a.txt\n");
}

/// Empty input is a digest, not an error and not empty output.
#[tokio::test]
async fn c33_empty_file_digests_to_the_empty_digest() {
    let fixture = Fixture::new().await;
    for (tool, empty) in [("md5sum", MD5_EMPTY), ("sha256sum", SHA256_EMPTY)] {
        let run = HashRun::from(fixture.run(&format!("{tool} empty.txt")).await);
        assert_eq!(run.status, Some(0), "{tool}");
        assert_eq!(run.stdout, format!("{empty}  empty.txt\n").into_bytes(), "{tool}");
    }
}

// --- Multiple operands. ---

/// One line per operand, in argument order. Order is the whole contract here:
/// `a b` and `b a` must not produce the same bytes.
#[tokio::test]
async fn c33_multiple_operands_produce_one_line_each_in_argument_order() {
    let fixture = Fixture::new().await;
    let run = HashRun::from(fixture.run("md5sum a.txt b.txt empty.txt").await);
    assert_eq!(run.status, Some(0));
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        format!("{MD5_A}  a.txt\n{MD5_B}  b.txt\n{MD5_EMPTY}  empty.txt\n")
    );
    assert!(run.stderr.is_empty());

    // Reversed arguments must reverse the lines.
    let reversed = HashRun::from(fixture.run("md5sum b.txt a.txt").await);
    assert_eq!(
        String::from_utf8_lossy(&reversed.stdout),
        format!("{MD5_B}  b.txt\n{MD5_A}  a.txt\n")
    );
}

/// sha256sum is multi-operand too. This side used to REFUSE a second operand
/// outright ("accepts one file or stdin"), which the reference never does.
#[tokio::test]
async fn c33_sha256sum_accepts_multiple_operands() {
    let fixture = Fixture::new().await;
    let run = HashRun::from(fixture.run("sha256sum a.txt b.txt").await);
    assert_eq!(run.outcome, ExecutionOutcome::Completed);
    assert_eq!(run.status, Some(0));
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        format!("{SHA256_A}  a.txt\n{SHA256_B}  b.txt\n")
    );
}

// --- stdin. ---

/// No operand digests stdin, labelled `-`.
#[tokio::test]
async fn c33_no_operand_digests_stdin_labelled_dash() {
    let fixture = Fixture::new().await;
    for tool in ["md5sum", "sha256sum"] {
        let run = HashRun::from(fixture.run(&format!("printf hello | {tool}")).await);
        assert_eq!(run.status, Some(0), "{tool}");
        let expected = if tool == "md5sum" { MD5_HELLO } else { SHA256_HELLO };
        assert_eq!(run.stdout, format!("{expected}  -\n").into_bytes(), "{tool}");
    }
}

/// `-` at an operand position reads stdin and is labelled `-` there.
///
/// The old single-path parser read this as a file literally named `-`, so it
/// reported a missing file instead of digesting stdin.
#[tokio::test]
async fn c33_dash_operand_reads_stdin_at_its_position() {
    let fixture = Fixture::new().await;
    let run = HashRun::from(fixture.run("printf hello | md5sum a.txt - b.txt").await);
    assert_eq!(run.status, Some(0));
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        format!("{MD5_A}  a.txt\n{MD5_HELLO}  -\n{MD5_B}  b.txt\n")
    );
    assert!(run.stderr.is_empty());
}

/// `/dev/stdin` reads stdin but is labelled AS WRITTEN, not normalised to `-`.
///
/// This is why `HashInput::Stdin` carries its label.
#[tokio::test]
async fn c33_dev_stdin_is_labelled_as_written() {
    let fixture = Fixture::new().await;
    let run = HashRun::from(fixture.run("printf hello | md5sum /dev/stdin").await);
    assert_eq!(run.status, Some(0));
    assert_eq!(run.stdout, format!("{MD5_HELLO}  /dev/stdin\n").into_bytes());
}

/// `/dev/null` digests the EMPTY input. Empty stdin is not an error either.
#[tokio::test]
async fn c33_empty_stdin_digests_rather_than_failing() {
    let fixture = Fixture::new().await;
    for script in ["printf '' | md5sum", "md5sum /dev/null"] {
        let run = HashRun::from(fixture.run(script).await);
        assert_eq!(run.status, Some(0), "{script}");
        assert_eq!(
            String::from_utf8_lossy(&run.stdout).lines().count(),
            1,
            "{script}: empty input still yields one line"
        );
        assert!(run.stdout.starts_with(MD5_EMPTY.as_bytes()), "{script}");
    }
    // stdin must not leak into /dev/null.
    let isolated = HashRun::from(fixture.run("printf hello | md5sum /dev/null").await);
    assert_eq!(isolated.stdout, format!("{MD5_EMPTY}  /dev/null\n").into_bytes());
}

/// `--` ends option parsing, so a leading-dash name is a file.
#[tokio::test]
async fn c33_double_dash_ends_option_parsing() {
    let fixture = Fixture::new().await;
    std::fs::write(fixture.root.join("-weird"), b"A").unwrap();
    let run = HashRun::from(fixture.run("md5sum -- -weird").await);
    assert_eq!(run.status, Some(0));
    assert_eq!(run.stdout, format!("{MD5_A}  -weird\n").into_bytes());
}

/// An unsupported flag is a REFUSAL, never a silently dropped operand.
///
/// The reference exits nonzero for an unknown option; dropping the flag and
/// digesting the rest would silently produce a *success*.
#[tokio::test]
async fn c33_unknown_flag_is_refused_rather_than_ignored() {
    let fixture = Fixture::new().await;
    for tool in ["md5sum", "sha256sum"] {
        let result = fixture.run(&format!("{tool} --nope a.txt")).await;
        assert_ne!(
            result.outcome,
            ExecutionOutcome::Completed,
            "{tool}: an unknown flag must not report success"
        );
        assert!(
            stdout(&result).is_empty(),
            "{tool}: a refused flag must not emit a digest"
        );
    }
}

// --- Per-operand failure. ---

/// A missing operand is a diagnostic and status 1, with no digest for it.
///
/// Note the shape: `tool: name: reason`, and status 1 — not an abort.
#[tokio::test]
async fn c33_missing_operand_reports_and_exits_nonzero() {
    let fixture = Fixture::new().await;
    for tool in ["md5sum", "sha256sum"] {
        let run = HashRun::from(fixture.run(&format!("{tool} missing.txt")).await);
        assert_eq!(run.outcome, ExecutionOutcome::Completed, "{tool}");
        assert_eq!(run.status, Some(1), "{tool}");
        assert!(run.stdout.is_empty(), "{tool}");
        assert_eq!(
            run.stderr,
            format!("{tool}: missing.txt: No such file or directory\n").into_bytes(),
            "{tool}"
        );
    }
}

/// THE fail-closed case: surviving operands are still digested, status nonzero.
///
/// The reference digests what it can and reports what it could not. Aborting on
/// the first failure would discard digests already computed, so the output would
/// depend on which operand happened to fail — and `a m b` would lose `a`.
#[tokio::test]
async fn c33_failed_operand_does_not_discard_other_digests() {
    let fixture = Fixture::new().await;
    for (tool, a, b) in [
        ("md5sum", MD5_A, MD5_B),
        ("sha256sum", SHA256_A, SHA256_B),
    ] {
        let run = HashRun::from(fixture.run(&format!("{tool} a.txt missing.txt b.txt")).await);
        assert_eq!(run.outcome, ExecutionOutcome::Completed, "{tool}");
        assert_eq!(run.status, Some(1), "{tool}");
        // Both surviving digests are present, in argument order.
        assert_eq!(
            String::from_utf8_lossy(&run.stdout),
            format!("{a}  a.txt\n{b}  b.txt\n"),
            "{tool}: the digest before AND after the failure must survive"
        );
        assert_eq!(
            run.stderr,
            format!("{tool}: missing.txt: No such file or directory\n").into_bytes(),
            "{tool}"
        );
    }
}

/// A directory operand fails the same way a missing one does.
#[tokio::test]
async fn c33_directory_operand_fails_without_stopping_the_rest() {
    let fixture = Fixture::new().await;
    let run = HashRun::from(fixture.run("md5sum a.txt d b.txt").await);
    assert_eq!(run.outcome, ExecutionOutcome::Completed);
    assert_eq!(run.status, Some(1));
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        format!("{MD5_A}  a.txt\n{MD5_B}  b.txt\n")
    );
    assert_eq!(run.stderr, b"md5sum: d: Is a directory\n");
}
/// Several failures produce deterministic, ordered diagnostics and one status.
#[tokio::test]
async fn c33_multiple_failures_produce_ordered_deterministic_diagnostics() {
    let fixture = Fixture::new().await;
    let expected = b"md5sum: missing1.txt: No such file or directory\n\
                    md5sum: missing2.txt: No such file or directory\n\
                    md5sum: d: Is a directory\n";
    for _ in 0..3 {
        let run = HashRun::from(fixture.run("md5sum missing1.txt missing2.txt d").await);
        assert_eq!(run.status, Some(1));
        assert_eq!(run.stderr, expected);
        assert!(run.stdout.is_empty());
    }
}

/// The nonzero status is observable as `$?`, so `&&` does not proceed.
///
/// This is what makes continuation safe rather than a silent success: the
/// script keeps running, but the failure is still visible to the next step.
#[tokio::test]
async fn c33_failure_status_is_visible_to_dollar_question() {
    let fixture = Fixture::new().await;
    let result = fixture
        .run("md5sum missing.txt; printf 'status=%s\\n' $?")
        .await;
    assert_eq!(stdout(&result), b"status=1\n");
    assert_eq!(
        stderr(&result),
        b"md5sum: missing.txt: No such file or directory\n"
    );

    // `&&` must not fire on a failed operand.
    let gated = fixture
        .run("md5sum missing.txt && printf 'SHOULD-NOT-RUN\\n'")
        .await;
    assert!(
        !String::from_utf8_lossy(stdout(&gated)).contains("SHOULD-NOT-RUN"),
        "a failed operand must not satisfy &&"
    );
}

/// An ordinary operand failure is never promoted into an aborting FlintError.
///
/// The proof is that the SECOND command runs at all. An aborting FlintError
/// would end the request there and `after` would never be printed.
///
/// The status is 0, not 1, and that is correct rather than a regression: a
/// shell's status is its LAST command's, and this script ends in `printf`. The
/// failure is still observable — `$?` sees it (covered above) and `&&` still
/// short-circuits. Asserting 1 here would be asserting a shell that does not
/// exist.
#[tokio::test]
async fn c33_operand_failure_is_never_promoted_to_a_flint_error() {
    let fixture = Fixture::new().await;
    let run = HashRun::from(fixture.run("md5sum missing.txt; printf 'after\\n'").await);
    assert_eq!(run.outcome, ExecutionOutcome::Completed);
    assert_eq!(run.stdout, b"after\n", "the script must continue past the failure");
    assert_eq!(
        run.stderr,
        b"md5sum: missing.txt: No such file or directory\n"
    );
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

/// Run `script` and return the workspace root alongside every filesystem path
/// the runtime asked to authorize.
async fn authorizations(script: &str) -> (PathBuf, Vec<String>) {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let root = workspace.path().to_path_buf();
    std::fs::write(root.join("a.txt"), b"A").unwrap();
    std::fs::write(root.join("b.txt"), b"B").unwrap();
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
    let decisions = recorded.lock().unwrap();
    let paths: Vec<String> = decisions
        .iter()
        .map(|entry| match entry {
            AuthorizationRequest::FileRead { path, .. }
            | AuthorizationRequest::FileWrite { path, .. }
            | AuthorizationRequest::FileDelete { path, .. } => path.display().to_string(),
            other => panic!("a checksum declared an unexpected effect: {other:?}"),
        })
        .collect();
    (root, paths)
}

/// A pseudo-input is not a filesystem path, so it must not be authorized as one.
///
/// Same rule C28 established for `cat`: authorizing `/dev/null` would grant a
/// Windows path that is never read. Only real operands are authorized.
#[tokio::test]
async fn c33_pseudo_inputs_receive_no_filesystem_authorization() {
    for script in [
        "printf hello | md5sum",
        "printf hello | md5sum -",
        "printf hello | md5sum /dev/stdin",
        "md5sum /dev/null",
    ] {
        let (_root, requested) = authorizations(script).await;
        assert!(
            requested.is_empty(),
            "{script} must not declare a filesystem effect, got {requested:?}"
        );
    }
}

/// Every real operand is authorized, in operand order, and nothing else is.
///
/// A missing operand is authorized too: it is still an operand, and authorizing
/// it up front keeps its read inside the broker path.
#[tokio::test]
async fn c33_authorization_targets_exactly_the_real_operands_in_order() {
    let (_root, requested) =
        authorizations("md5sum a.txt - /dev/null b.txt missing.txt").await;
    let names: Vec<String> = requested
        .iter()
        .map(|path| {
            Path::new(path)
                .file_name()
                .expect("an authorized checksum operand names a file")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(names, vec!["a.txt", "b.txt", "missing.txt"]);
}