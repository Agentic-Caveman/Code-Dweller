//! C44 public-runtime reachability for the owned text utilities.
//!
//! The pinned fixture test (`c44_text_utilities_match_the_pinned_gnu_fixture`
//! in `builtins.rs`) drives `run_builtin` directly, so it cannot observe how
//! the public runtime routes a command head. These contract tests execute
//! scripts through `FlintRuntime::execute` and pin the routing facts the
//! fixture cannot see:
//!
//! * the four owned heads are listed in `FOUNDATION_BUILTINS`, the gate that
//!   keeps `api.rs` from sending them to capability resolution and the
//!   external-process path;
//! * file, stdin (`-`), and multi-input forms finish as builtins with the
//!   fixture-pinned bytes and no `capability_resolution` evidence event;
//! * a counting resolver that refuses owned heads is never consulted for them,
//!   which is what owned precedence means at the public boundary.

use async_trait::async_trait;
use flint_runtime::evidence::EvidenceEvent;
use flint_runtime::{
    AuthorizationRequest, CapabilityProbe, CapabilityRequest, CapabilityResolution,
    CapabilityResolver, EventSink, EvidenceSink, ExecutionLimits, ExecutionOutcome,
    ExecutionRequest, ExecutionResult, FlintRuntime, HostError, LocalHost, LocalHostOptions,
    PolicyDecision, PolicyEngine, RuntimeEvent, WorkspaceMutationEvent, WorkspaceMutationSink,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// The C44 owned heads: implemented in `builtins.rs`, expected to be reachable
/// through the public runtime without consulting capability resolution.
const OWNED_HEADS: [&str; 13] = [
    "nl", "comm", "paste", "rev", "move", "ren", "rename", "copy", "del", "erase", "md",
    "dir", "findstr",
];

fn request(script: &str, cwd: &Path, state_root: &Path) -> ExecutionRequest {
    ExecutionRequest {
        script: script.into(),
        cwd: cwd.into(),
        state_root: state_root.into(),
        environment: BTreeMap::new(),
        limits: ExecutionLimits::default(),
        correlation: BTreeMap::new(),
    }
}

/// The exact workspace bytes every case runs against. Chosen so each expected
/// string is derivable from the pinned fixture shapes (blank-line handling via
/// `nl -ba`, comm's three-column prefixes, paste's join semantics, rev's
/// per-line reversal) without re-touching the fixture blob.
const FIXTURE_FILES: [(&str, &str); 9] = [
    ("plain.txt", "one\nthree\n"),
    ("blank.txt", "one\n\nthree\n"),
    ("extra.txt", "four\n"),
    ("c1.txt", "a\nb\nc\n"),
    ("c2.txt", "a\nb\nd\n"),
    ("p1.txt", "1\n2\n3\n"),
    ("p2.txt", "a\nb\nc\n"),
    ("r1.txt", "one\nthree\n"),
    ("r2.txt", "abc\n"),
];

fn write_fixture(root: &Path) {
    for (name, content) in FIXTURE_FILES {
        std::fs::write(root.join(name), content).unwrap();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Category {
    File,
    Multi,
    Stdin,
    Refusal,
}

#[derive(Clone, Copy)]
struct OwnedCase {
    id: &'static str,
    head: &'static str,
    category: Category,
    script: &'static str,
    status: i32,
    stdout: &'static str,
    stderr: &'static str,
}

static OWNED_CASES: [OwnedCase; 17] = [
    // --- file operands ---
    OwnedCase {
        id: "nl-file",
        head: "nl",
        category: Category::File,
        script: "nl plain.txt",
        status: 0,
        stdout: "     1\tone\n     2\tthree\n",
        stderr: "",
    },
    OwnedCase {
        id: "nl-file-blank-ba",
        head: "nl",
        category: Category::File,
        script: "nl -ba blank.txt",
        status: 0,
        stdout: "     1\tone\n     2\t\n     3\tthree\n",
        stderr: "",
    },
    OwnedCase {
        id: "comm-two-files",
        head: "comm",
        category: Category::File,
        script: "comm c1.txt c2.txt",
        status: 0,
        stdout: "\t\ta\n\t\tb\nc\n\td\n",
        stderr: "",
    },
    OwnedCase {
        id: "paste-two-files",
        head: "paste",
        category: Category::File,
        script: "paste p1.txt p2.txt",
        status: 0,
        stdout: "1\ta\n2\tb\n3\tc\n",
        stderr: "",
    },
    OwnedCase {
        id: "rev-file",
        head: "rev",
        category: Category::File,
        script: "rev r1.txt",
        status: 0,
        stdout: "eno\neerht\n",
        stderr: "",
    },
    // --- multi-input ---
    OwnedCase {
        id: "nl-multi-file",
        head: "nl",
        category: Category::Multi,
        script: "nl plain.txt extra.txt",
        status: 0,
        stdout: "     1\tone\n     2\tthree\n     3\tfour\n",
        stderr: "",
    },
    OwnedCase {
        id: "paste-delimiter-multi",
        head: "paste",
        category: Category::Multi,
        script: "paste -d : p1.txt p2.txt",
        status: 0,
        stdout: "1:a\n2:b\n3:c\n",
        stderr: "",
    },
    OwnedCase {
        id: "paste-serial-multi",
        head: "paste",
        category: Category::Multi,
        script: "paste -s p1.txt p2.txt",
        status: 0,
        stdout: "1\t2\t3\na\tb\tc\n",
        stderr: "",
    },
    OwnedCase {
        id: "rev-multi-file",
        head: "rev",
        category: Category::Multi,
        script: "rev r1.txt r2.txt",
        status: 0,
        stdout: "eno\neerht\ncba\n",
        stderr: "",
    },
    // --- stdin via `-` (piped, so the public runtime really feeds stdin) ---
    OwnedCase {
        id: "nl-stdin",
        head: "nl",
        category: Category::Stdin,
        script: "printf 'one\\n\\nthree\\n' | nl -ba -",
        status: 0,
        stdout: "     1\tone\n     2\t\n     3\tthree\n",
        stderr: "",
    },
    OwnedCase {
        id: "comm-stdin",
        head: "comm",
        category: Category::Stdin,
        script: "printf 'a\\nb\\nc\\n' | comm - c2.txt",
        status: 0,
        stdout: "\t\ta\n\t\tb\nc\n\td\n",
        stderr: "",
    },
    OwnedCase {
        id: "paste-stdin",
        head: "paste",
        category: Category::Stdin,
        script: "printf 'x\\ny\\n' | paste - p1.txt",
        status: 0,
        stdout: "x\t1\ny\t2\n\t3\n",
        stderr: "",
    },
    OwnedCase {
        id: "rev-stdin",
        head: "rev",
        category: Category::Stdin,
        script: "printf 'ab\\ncd\\n' | rev -",
        status: 0,
        stdout: "ba\ndc\n",
        stderr: "",
    },
    // --- owned refusals stay shell results, still never external ---
    OwnedCase {
        id: "nl-refusal",
        head: "nl",
        category: Category::Refusal,
        script: "nl --bogus plain.txt",
        status: 1,
        stdout: "",
        stderr: "nl: unrecognized option '--bogus'\n",
    },
    OwnedCase {
        id: "comm-refusal",
        head: "comm",
        category: Category::Refusal,
        script: "comm --bogus c1.txt c2.txt",
        status: 1,
        stdout: "",
        stderr: "comm: unrecognized option '--bogus'\n",
    },
    OwnedCase {
        id: "paste-refusal",
        head: "paste",
        category: Category::Refusal,
        script: "paste --bogus p1.txt",
        status: 1,
        stdout: "",
        stderr: "paste: unrecognized option '--bogus'\n",
    },
    OwnedCase {
        id: "rev-refusal",
        head: "rev",
        category: Category::Refusal,
        script: "rev --bogus r1.txt",
        status: 1,
        stdout: "",
        stderr: "rev: unrecognized option '--bogus'\n",
    },
];

fn cases_in(category: Category) -> impl Iterator<Item = &'static OwnedCase> {
    OWNED_CASES.iter().filter(move |case| case.category == category)
}

async fn run_case(case: &OwnedCase) -> ExecutionResult {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    write_fixture(workspace.path());
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    host.runtime()
        .execute(request(case.script, workspace.path(), state.path()))
        .await
        .unwrap()
}

fn assert_no_capability_evidence(result: &ExecutionResult, case_id: &str) {
    assert!(
        !result
            .evidence
            .iter()
            .any(|event| event.kind == "capability_resolution"),
        "{case_id}: the capability resolver was consulted for an owned head"
    );
}

fn assert_owned_execution(result: &ExecutionResult, case: &OwnedCase) {
    // Checked first so a registry gap reports itself as such instead of
    // surfacing as a bare outcome/status mismatch.
    assert_no_capability_evidence(result, case.id);
    assert_eq!(
        result.outcome,
        ExecutionOutcome::Completed,
        "{}: {result:?}",
        case.id
    );
    assert_eq!(
        result.shell_exit_code,
        Some(case.status),
        "{}: exit status",
        case.id
    );
    assert!(result.runtime_error.is_none(), "{}: {result:?}", case.id);
    assert_eq!(
        String::from_utf8_lossy(&result.stdout.retained),
        case.stdout,
        "{}: stdout",
        case.id
    );
    assert_eq!(
        String::from_utf8_lossy(&result.stderr.retained),
        case.stderr,
        "{}: stderr",
        case.id
    );
    assert!(
        result.evidence.iter().any(|event| {
            event.kind == "command_finished"
                && event.fields.get("command").and_then(serde_json::Value::as_str)
                    == Some(case.head)
                && event.fields.get("kind").and_then(serde_json::Value::as_str)
                    == Some("builtin")
                && event.fields.get("exitCode").and_then(serde_json::Value::as_i64)
                    == Some(i64::from(case.status))
        }),
        "{}: no command_finished marked {} as a builtin with status {}",
        case.id,
        case.head,
        case.status
    );
}

#[tokio::test]
async fn c44_file_operand_cases_finish_as_owned_builtins() {
    for case in cases_in(Category::File) {
        let result = run_case(case).await;
        assert_owned_execution(&result, case);
    }
}

#[tokio::test]
async fn c44_multi_input_cases_finish_as_owned_builtins() {
    for case in cases_in(Category::Multi) {
        let result = run_case(case).await;
        assert_owned_execution(&result, case);
    }
}

#[tokio::test]
async fn c44_stdin_pipe_cases_finish_as_owned_builtins() {
    for case in cases_in(Category::Stdin) {
        let result = run_case(case).await;
        assert_owned_execution(&result, case);
    }
}

#[tokio::test]
async fn c44_owned_refusals_stay_shell_results_without_external_routing() {
    for case in cases_in(Category::Refusal) {
        let result = run_case(case).await;
        assert_owned_execution(&result, case);
    }
}

// ---------------------------------------------------------------------------
// Owned precedence: a resolver that counts every call and refuses owned heads
// must never see them. Before the registry lists the four heads, `api.rs`
// consults this resolver first and the assertion inside `resolve` fires.
// ---------------------------------------------------------------------------

struct AllowPolicy;

#[async_trait]
impl PolicyEngine for AllowPolicy {
    async fn evaluate(&self, _request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        Ok(PolicyDecision::Allow)
    }
}

struct NoopEvidence;

#[async_trait]
impl EvidenceSink for NoopEvidence {
    async fn append(&self, _event: EvidenceEvent) -> Result<(), HostError> {
        Ok(())
    }
}

struct NoopEvents;

#[async_trait]
impl EventSink for NoopEvents {
    async fn emit(&self, _event: RuntimeEvent) -> Result<(), HostError> {
        Ok(())
    }
}

struct NoopMutations;

#[async_trait]
impl WorkspaceMutationSink for NoopMutations {
    async fn append(&self, _event: WorkspaceMutationEvent) -> Result<(), HostError> {
        Ok(())
    }
}

struct CountingRefusingResolver {
    resolved: Arc<Mutex<Vec<String>>>,
    probed: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl CapabilityResolver for CountingRefusingResolver {
    async fn resolve(&self, request: CapabilityRequest) -> Result<CapabilityResolution, HostError> {
        // Record first so the final emptiness assertion still catches the call
        // even if a panic were somehow contained.
        self.resolved.lock().unwrap().push(request.command.clone());
        assert!(
            !OWNED_HEADS.contains(&request.command.as_str()),
            "owned head {:?} reached capability resolution; registry precedence is broken",
            request.command
        );
        Ok(CapabilityResolution::Unknown)
    }

    fn probe(&self, command: &str) -> CapabilityProbe {
        self.probed.lock().unwrap().push(command.to_string());
        CapabilityProbe::Unknown
    }
}

fn counting_runtime(
    resolved: Arc<Mutex<Vec<String>>>,
    probed: Arc<Mutex<Vec<String>>>,
) -> FlintRuntime {
    FlintRuntime::builder()
        .policy_engine(Arc::new(AllowPolicy))
        .capability_resolver(Arc::new(CountingRefusingResolver { resolved, probed }))
        .evidence_sink(Arc::new(NoopEvidence))
        .event_sink(Arc::new(NoopEvents))
        .mutation_sink(Arc::new(NoopMutations))
        .preference(flint_runtime::preference::PreferenceContext::default())
        .build()
        .unwrap()
}

#[tokio::test]
async fn c44_owned_heads_never_reach_the_capability_resolver() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    write_fixture(workspace.path());
    let resolved = Arc::new(Mutex::new(Vec::<String>::new()));
    let probed = Arc::new(Mutex::new(Vec::<String>::new()));
    let runtime = counting_runtime(resolved.clone(), probed.clone());

    for case in OWNED_CASES.iter() {
        let result = runtime
            .execute(request(case.script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_no_capability_evidence(&result, case.id);
        assert_eq!(
            result.outcome,
            ExecutionOutcome::Completed,
            "{}: {result:?}",
            case.id
        );
        assert_eq!(
            result.shell_exit_code,
            Some(case.status),
            "{}: exit status",
            case.id
        );
        assert_eq!(
            String::from_utf8_lossy(&result.stdout.retained),
            case.stdout,
            "{}: stdout",
            case.id
        );
        assert_eq!(
            String::from_utf8_lossy(&result.stderr.retained),
            case.stderr,
            "{}: stderr",
            case.id
        );
    }

    let resolved_calls = resolved.lock().unwrap().clone();
    assert!(
        resolved_calls.is_empty(),
        "capability resolve() was called for: {resolved_calls:?}"
    );
    let owned_probes: Vec<String> = probed
        .lock()
        .unwrap()
        .iter()
        .filter(|command| OWNED_HEADS.contains(&command.as_str()))
        .cloned()
        .collect();
    assert!(
        owned_probes.is_empty(),
        "probe() saw owned heads: {owned_probes:?}"
    );
}

#[test]
fn c44_owned_heads_are_listed_in_the_foundation_registry() {
    for head in OWNED_HEADS {
        assert!(
            flint_runtime::builtins::FOUNDATION_BUILTINS.contains(&head),
            "{head} is implemented in builtins.rs but missing from FOUNDATION_BUILTINS; \
             the public runtime would route it to external capability resolution \
             instead of the builtin dispatch"
        );
    }
}
