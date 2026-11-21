use flint_core::ErrorCode;
use flint_runtime::{ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions};
use async_trait::async_trait;
use flint_runtime::{
    AuthorizationRequest, CapabilityRequest, CapabilityResolution, CapabilityResolver,
    EventSink, EvidenceSink, FlintRuntime, HostError, PolicyDecision,
    PolicyEngine, RuntimeEvent, WorkspaceMutationEvent, WorkspaceMutationSink,
};
use flint_runtime::evidence::EvidenceEvent;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Create a Windows directory junction for a fixture.
///
/// `cmd` is resolved through COMSPEC rather than PATH: under the test
/// containment token `cmd` is not on PATH. `/d` disables cmd's Command
/// Processor AutoRun, which here defines `doskey`; doskey is unavailable, and
/// without `/d` cmd exits nonzero even when mklink succeeded. The junction is
/// then verified on disk rather than trusted from an exit status.
#[cfg(windows)]
fn create_test_junction(link: impl AsRef<str>, target: impl AsRef<str>) {
    let (link, target) = (link.as_ref(), target.as_ref());
    let comspec =
        std::env::var("COMSPEC").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".to_string());
    let output = std::process::Command::new(comspec)
        .args(["/d", "/c", "mklink", "/J", link, target])
        .output()
        .unwrap_or_else(|error| panic!("could not launch cmd to create a test junction: {error}"));
    assert!(
        output.status.success(),
        "could not create test junction {link} -> {target}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    // Verify the fixture itself: a directory junction exists, is a directory,
    // and resolves through to its target.
    let link_path = std::path::Path::new(link);
    assert!(
        link_path.is_dir(),
        "test junction {link} was not created as a directory"
    );
    assert!(
        link_path.join(".").is_dir(),
        "test junction {link} does not resolve through to {target}"
    );
}


fn request(script: &str, cwd: &Path, state: &Path) -> ExecutionRequest {
    ExecutionRequest { script: script.into(), cwd: cwd.into(), state_root: state.into(), environment: BTreeMap::new(), limits: ExecutionLimits::default(), correlation: BTreeMap::new() }
}

#[tokio::test]
async fn filesystem_builtins_redirections_globs_and_search_are_governed() {
    let workspace = tempfile::tempdir().unwrap(); let state = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("a.rs"), "Flint\n").unwrap();
    std::fs::write(workspace.path().join("b.rs"), "Runtime\n").unwrap();
    let host = LocalHost::open(LocalHostOptions { workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true }).await.unwrap();

    let result = host.runtime().execute(request("cat *.rs | sort > combined.txt; cp combined.txt copy.txt; mv copy.txt moved.txt; find . -name '*.txt' -type f", workspace.path(), state.path())).await.unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(std::fs::read(workspace.path().join("combined.txt")).unwrap(), b"Flint\nRuntime\n");
    assert!(workspace.path().join("moved.txt").is_file());
    assert_eq!(String::from_utf8(result.stdout.retained).unwrap(), "./combined.txt\n./moved.txt\n");

    let result = host.runtime().execute(request("rm moved.txt; test -e moved.txt", workspace.path(), state.path())).await.unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(1));
    assert!(!workspace.path().join("moved.txt").exists());
}

/// CD observed `diff` as unified-only: `--- `/`+++ `/`@@` headers with
/// context lines, never `1c1`/`<`/`>` normal format (receipt case
/// c40_diff_unified_change).
#[tokio::test]
async fn diff_two_files_emit_unified_output_and_exit_convention() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("same-a.txt"), "same\n").unwrap();
    std::fs::write(workspace.path().join("same-b.txt"), "same\n").unwrap();
    std::fs::write(workspace.path().join("before.txt"), "before\n").unwrap();
    std::fs::write(workspace.path().join("after.txt"), "after\n").unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let same = host
        .runtime()
        .execute(request("diff same-a.txt same-b.txt", workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(same.outcome, ExecutionOutcome::Completed, "{same:?}");
    assert_eq!(same.shell_exit_code, Some(0));
    assert!(same.stdout.retained.is_empty());
    assert!(same.stderr.retained.is_empty());

    let different = host
        .runtime()
        .execute(request("diff before.txt after.txt", workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(different.outcome, ExecutionOutcome::Completed, "{different:?}");
    assert_eq!(different.shell_exit_code, Some(1));
    assert_eq!(
        different.stdout.retained,
        b"--- before.txt\n+++ after.txt\n@@ -1 +1 @@\n-before\n+after\n"
    );
    assert!(different.stderr.retained.is_empty());
}

/// Two changes separated by a single unchanged line fall inside one context
/// window, so CD's unified output merges them into one hunk instead of emitting
/// separate `2c2`/`4c4` blocks.
///
/// The merged boundary encodes context = 3, which CD's <= 3-line cases cannot
/// distinguish; see the module caveat and the escalation to CD.
#[tokio::test]
async fn diff_two_files_merge_nearby_changes_into_one_unified_hunk() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("before.txt"), "a\nb\nc\nd\ne\n").unwrap();
    std::fs::write(workspace.path().join("after.txt"), "a\nB\nc\nD\ne\n").unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request("diff before.txt after.txt", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(1));
    assert_eq!(
        result.stdout.retained,
        b"--- before.txt\n+++ after.txt\n@@ -1,5 +1,5 @@\n a\n-b\n+B\n c\n-d\n+D\n e\n"
    );
    assert!(result.stderr.retained.is_empty());
}

/// CD observed a missing operand as an operational Flint error carrying the
/// absolute path and the host's own wording, not a status-2 shell diagnostic
/// (receipt case c40_diff_missing_file). The literal text is host-dependent, so
/// this pins the code and the operand name (FLINT-CD-003).
#[tokio::test]
async fn diff_unreadable_operand_is_an_operational_open_failure() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("present.txt"), "present\n").unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request("diff present.txt missing.txt", workspace.path(), state.path()))
        .await
        .unwrap();

    let error = result
        .runtime_error
        .as_ref()
        .unwrap_or_else(|| panic!("expected an operational open failure, got {result:?}"));
    assert_eq!(error.code, ErrorCode::ExecutionFailed, "{result:?}");
    assert!(error.message.starts_with("Flint could not open"), "{result:?}");
    assert!(error.message.contains("missing.txt"), "{result:?}");
    assert!(result.shell_exit_code.is_none(), "{result:?}");
    assert!(result.stdout.retained.is_empty(), "{result:?}");
}

#[tokio::test]
async fn du_sh_reports_recursive_workspace_size_in_human_readable_form() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("one.bin"), vec![b'a'; 1024]).unwrap();
    std::fs::create_dir(workspace.path().join("nested")).unwrap();
    std::fs::write(workspace.path().join("nested/two.bin"), vec![b'b'; 512]).unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request("du -sh .", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(result.stdout.retained, b"1.5K\t.\n");
    assert!(result.stderr.retained.is_empty());

    let small = host
        .runtime()
        .execute(request("du -sh nested/two.bin", workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(small.outcome, ExecutionOutcome::Completed, "{small:?}");
    assert_eq!(small.shell_exit_code, Some(0));
    assert_eq!(small.stdout.retained, b"512\tnested/two.bin\n");
    assert!(small.stderr.retained.is_empty());
}

#[tokio::test]
async fn du_defaults_to_postorder_and_summarizes_multiple_targets() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(workspace.path().join("Alpha/a")).unwrap();
    std::fs::create_dir_all(workspace.path().join("Alpha/z")).unwrap();
    std::fs::create_dir(workspace.path().join("Beta")).unwrap();
    std::fs::write(workspace.path().join("Alpha/a/one.bin"), vec![b'a'; 512]).unwrap();
    std::fs::write(workspace.path().join("Alpha/z/two.bin"), vec![b'z'; 1024]).unwrap();
    std::fs::write(workspace.path().join("Beta/three.bin"), vec![b'b'; 1024]).unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let tree = host.runtime().execute(request("du", workspace.path(), state.path())).await.unwrap();
    assert_eq!(tree.outcome, ExecutionOutcome::Completed, "{tree:?}");
    assert_eq!(tree.stdout.retained, b"1\t./Alpha/a\n1\t./Alpha/z\n2\t./Alpha\n1\t./Beta\n3\t.\n");

    let summary = host.runtime().execute(request("du -s Alpha Beta", workspace.path(), state.path())).await.unwrap();
    assert_eq!(summary.outcome, ExecutionOutcome::Completed, "{summary:?}");
    assert_eq!(summary.stdout.retained, b"2\tAlpha\n1\tBeta\n");

    let long_summary = host.runtime().execute(request("du --summarize Alpha Beta", workspace.path(), state.path())).await.unwrap();
    assert_eq!(long_summary.outcome, ExecutionOutcome::Completed, "{long_summary:?}");
    assert_eq!(long_summary.stdout.retained, summary.stdout.retained);
}

#[tokio::test]
async fn du_denies_a_descendant_before_running_the_builtin() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let tree = workspace.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    std::fs::write(tree.join("denied.bin"), b"secret").unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let runtime = FlintRuntime::builder()
        .policy_engine(Arc::new(DenyDuDescendant { requests: requests.clone() }))
        .capability_resolver(Arc::new(NoCapabilities))
        .evidence_sink(Arc::new(NoopEvidence))
        .event_sink(Arc::new(NoopEvents))
        .mutation_sink(Arc::new(MutationRecorder(Arc::new(Mutex::new(Vec::new())))))
        .build()
        .unwrap();

    let result = runtime.execute(request("du -sh tree", workspace.path(), state.path())).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Denied, "{result:?}");
    assert_eq!(result.runtime_error.as_ref().map(|error| &error.code), Some(&ErrorCode::PolicyDenied));
    assert!(result.stdout.retained.is_empty());
    assert!(requests.lock().unwrap().iter().any(|request| matches!(
        request,
        AuthorizationRequest::FileRead { path, .. } if path.file_name().and_then(|name| name.to_str()) == Some("denied.bin")
    )));
}

#[tokio::test]
async fn du_executes_the_authorized_size_snapshot_without_rewalking() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let tree = workspace.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    let earlier = tree.join("a.bin");
    std::fs::write(&earlier, vec![b'a'; 512]).unwrap();
    std::fs::write(tree.join("z.bin"), vec![b'z'; 1024]).unwrap();
    let runtime = FlintRuntime::builder()
        .policy_engine(Arc::new(MutateDuRead {
            trigger: "z.bin".into(),
            target: earlier.clone(),
            replacement: vec![b'm'; 4096],
            mutated: AtomicBool::new(false),
        }))
        .capability_resolver(Arc::new(NoCapabilities))
        .evidence_sink(Arc::new(NoopEvidence))
        .event_sink(Arc::new(NoopEvents))
        .mutation_sink(Arc::new(MutationRecorder(Arc::new(Mutex::new(Vec::new())))))
        .build()
        .unwrap();

    let result = runtime.execute(request("du -s tree", workspace.path(), state.path())).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.stdout.retained, b"2\ttree\n");
    assert_eq!(std::fs::metadata(earlier).unwrap().len(), 4096);
}

#[cfg(windows)]
#[tokio::test]
async fn du_does_not_follow_in_workspace_junctions() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let tree = workspace.path().join("tree");
    let real = tree.join("real");
    let alias = tree.join("alias");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(real.join("data.bin"), vec![b'x'; 1024]).unwrap();
    let alias_arg = alias.to_string_lossy().into_owned();
    let real_arg = real.to_string_lossy().into_owned();
    create_test_junction(alias_arg, real_arg);

    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request("du tree", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.stdout.retained, b"1\ttree/real\n1\ttree\n");
    assert!(!String::from_utf8_lossy(&result.stdout.retained).contains("alias"));
}

#[tokio::test]
async fn host_containment_policy_fails_closed_with_a_steer() {
    // C36 ruling (2026-10-13): unconditional project-root containment lives
    // in the host layer, not the runtime. The reference host grants declared
    // out-of-root effects (see c36_out_of_root_parity); a HOST that installs
    // a containing policy must still fail closed with a steer.
    struct ContainingPolicy {
        root: std::path::PathBuf,
    }
    #[async_trait::async_trait]
    impl flint_runtime::PolicyEngine for ContainingPolicy {
        async fn evaluate(
            &self,
            request: flint_runtime::AuthorizationRequest,
        ) -> Result<flint_runtime::PolicyDecision, flint_runtime::HostError> {
            let contained = match &request {
                flint_runtime::AuthorizationRequest::FileRead { path, .. }
                | flint_runtime::AuthorizationRequest::FileWrite { path, .. }
                | flint_runtime::AuthorizationRequest::FileDelete { path, .. } => {
                    path.starts_with(&self.root)
                }
                _ => true,
            };
            Ok(if contained {
                flint_runtime::PolicyDecision::Allow
            } else {
                flint_runtime::PolicyDecision::Deny {
                    code: ErrorCode::PolicyDenied,
                    reason: "effect is outside the standalone local policy".into(),
                    steer: Some(flint_core::Steer::new("use_local_workspace_or_loopback")),
                }
            })
        }
    }
    struct NoCapabilities;
    #[async_trait::async_trait]
    impl flint_runtime::CapabilityResolver for NoCapabilities {
        async fn resolve(
            &self,
            request: flint_runtime::CapabilityRequest,
        ) -> Result<flint_runtime::CapabilityResolution, flint_runtime::HostError> {
            Ok(flint_runtime::CapabilityResolution::KnownUnavailable(
                request,
            ))
        }
    }
    struct NoEvidence;
    #[async_trait::async_trait]
    impl flint_runtime::EvidenceSink for NoEvidence {
        async fn append(
            &self,
            _event: flint_runtime::evidence::EvidenceEvent,
        ) -> Result<(), flint_runtime::HostError> {
            Ok(())
        }
    }
    struct NoEvents;
    #[async_trait::async_trait]
    impl flint_runtime::EventSink for NoEvents {
        async fn emit(
            &self,
            _event: flint_runtime::RuntimeEvent,
        ) -> Result<(), flint_runtime::HostError> {
            Ok(())
        }
    }
    struct NoMutations;
    #[async_trait::async_trait]
    impl flint_runtime::WorkspaceMutationSink for NoMutations {
        async fn append(
            &self,
            _event: flint_runtime::WorkspaceMutationEvent,
        ) -> Result<(), flint_runtime::HostError> {
            Ok(())
        }
    }

    let parent = tempfile::tempdir().unwrap();
    let workspace = parent.path().join("workspace"); let state = parent.path().join("state");
    std::fs::create_dir_all(&workspace).unwrap(); std::fs::create_dir_all(&state).unwrap();
    std::fs::write(parent.path().join("secret.txt"), "secret").unwrap();
    let runtime = FlintRuntime::builder()
        .policy_engine(std::sync::Arc::new(ContainingPolicy {
            root: std::fs::canonicalize(&workspace).unwrap(),
        }))
        .capability_resolver(std::sync::Arc::new(NoCapabilities))
        .evidence_sink(std::sync::Arc::new(NoEvidence))
        .event_sink(std::sync::Arc::new(NoEvents))
        .mutation_sink(std::sync::Arc::new(NoMutations))
        .build()
        .unwrap();

    let result = runtime.execute(request("cat ../secret.txt", &workspace, &state)).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    let error = result.runtime_error.unwrap();
    assert!(matches!(error.code, ErrorCode::PolicyDenied | ErrorCode::IoDenied));
    assert!(error.steer.is_some());
}

#[test]
fn workspace_policy_compares_canonical_forms() {
    let parent = tempfile::tempdir().unwrap();
    let workspace = parent.path().join("workspace");
    let outside = parent.path().join("outside");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let canonical_workspace = workspace.canonicalize().unwrap();

    assert!(flint_runtime::policy::allows_workspace(
        &canonical_workspace,
        &workspace.join("new.txt")
    ));
    assert!(!flint_runtime::policy::allows_workspace(
        &canonical_workspace,
        &outside.join("new.txt")
    ));
}

#[cfg(windows)]
#[tokio::test]
async fn windows_native_mixed_and_reused_search_paths_stay_inside_workspace() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let source = workspace.path().join("src");
    std::fs::create_dir(&source).unwrap();
    let file = source.join("main.rs");
    std::fs::write(&file, "Flint\n").unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().canonicalize().unwrap(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    let native_file = file.to_string_lossy();
    let slash_file = native_file.replace('\\', "/");
    let native_source = source.to_string_lossy();
    let script = format!(
        "grep -n Flint {native_file}; grep -n Flint {slash_file}; find {native_source} -name '*.rs' | xargs grep -n Flint"
    );

    let result = host
        .runtime()
        .execute(request(&script, workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.stdout.retained, b"1:Flint\n1:Flint\n1:Flint\n");
}

struct Allow;
#[async_trait]
impl PolicyEngine for Allow {
    async fn evaluate(&self, _request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        Ok(PolicyDecision::Allow)
    }
}

struct DenyDuDescendant {
    requests: Arc<Mutex<Vec<AuthorizationRequest>>>,
}

struct MutateDuRead {
    trigger: String,
    target: PathBuf,
    replacement: Vec<u8>,
    mutated: AtomicBool,
}
#[async_trait]
impl PolicyEngine for MutateDuRead {
    async fn evaluate(&self, request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        if matches!(
            &request,
            AuthorizationRequest::FileRead { path, .. }
                if path.file_name().and_then(|name| name.to_str()) == Some(self.trigger.as_str())
        ) && !self.mutated.swap(true, Ordering::Relaxed)
        {
            std::fs::write(&self.target, &self.replacement).map_err(|error| HostError {
                code: "du_test_mutation_failed".into(),
                message: error.to_string(),
            })?;
        }
        Ok(PolicyDecision::Allow)
    }
}
#[async_trait]
impl PolicyEngine for DenyDuDescendant {
    async fn evaluate(&self, request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        let denied = matches!(
            &request,
            AuthorizationRequest::FileRead { path, .. }
                if path.file_name().and_then(|name| name.to_str()) == Some("denied.bin")
        );
        self.requests.lock().unwrap().push(request);
        if denied {
            Ok(PolicyDecision::Deny {
                code: ErrorCode::PolicyDenied,
                reason: "du descendant denied".into(),
                steer: None,
            })
        } else {
            Ok(PolicyDecision::Allow)
        }
    }
}
struct NoCapabilities;
#[async_trait]
impl CapabilityResolver for NoCapabilities {
    async fn resolve(&self, request: CapabilityRequest) -> Result<CapabilityResolution, HostError> {
        Ok(CapabilityResolution::KnownUnavailable(request))
    }
}
struct NoopEvidence;
#[async_trait]
impl EvidenceSink for NoopEvidence {
    async fn append(&self, _event: EvidenceEvent) -> Result<(), HostError> { Ok(()) }
}
struct NoopEvents;
#[async_trait]
impl EventSink for NoopEvents {
    async fn emit(&self, _event: RuntimeEvent) -> Result<(), HostError> { Ok(()) }
}
struct MutationRecorder(Arc<Mutex<Vec<WorkspaceMutationEvent>>>);
#[async_trait]
impl WorkspaceMutationSink for MutationRecorder {
    async fn append(&self, event: WorkspaceMutationEvent) -> Result<(), HostError> {
        self.0.lock().unwrap().push(event);
        Ok(())
    }
}

#[tokio::test]
async fn mutations_are_reported_in_complete_monotonic_operations() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let runtime = FlintRuntime::builder()
        .policy_engine(Arc::new(Allow))
        .capability_resolver(Arc::new(NoCapabilities))
        .evidence_sink(Arc::new(NoopEvidence))
        .event_sink(Arc::new(NoopEvents))
        .mutation_sink(Arc::new(MutationRecorder(recorded.clone())))
        .build()
        .unwrap();

    let result = runtime
        .execute(request("touch one.txt; echo Flint > two.txt", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    let events = recorded.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].epoch, 1);
    assert_eq!(events[1].epoch, 2);
    assert!(events.iter().all(|event| event.complete));
    let canonical_workspace = workspace.path().canonicalize().unwrap();
    assert!(events.iter().all(|event| event.project_root == canonical_workspace));
    assert!(events
        .iter()
        .flat_map(|event| event.paths.iter())
        .all(|path| path.starts_with(&canonical_workspace)));
}

#[cfg(unix)]
#[tokio::test]
async fn recursive_operations_never_follow_directory_symlinks() {
    use std::os::unix::fs::symlink;

    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::create_dir(workspace.path().join("real")).unwrap();
    std::fs::write(workspace.path().join("real/secret.txt"), "safe").unwrap();
    symlink("real", workspace.path().join("link")).unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let found = host
        .runtime()
        .execute(request("find . -name secret.txt", workspace.path(), state.path()))
        .await
        .unwrap();
    // `find .` prints the root exactly as given, so matches beneath it carry
    // the `./` prefix. The comparison stays exact on purpose: a walk that
    // descended through `link` would also emit `./link/secret.txt`.
    assert_eq!(found.stdout.retained, b"./real/secret.txt\n");
    host.runtime()
        .execute(request("rm -rf link", workspace.path(), state.path()))
        .await
        .unwrap();
    assert!(!workspace.path().join("link").exists());
    assert_eq!(std::fs::read(workspace.path().join("real/secret.txt")).unwrap(), b"safe");
}

#[cfg(windows)]
#[tokio::test]
async fn glob_expansion_renders_windows_paths_with_shell_slashes() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let directory = workspace.path().join("CaseDir");
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("Inside.txt"), "inside").unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request("echo CaseDir/*.txt", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(result.stdout.retained, b"CaseDir/Inside.txt\n");

    let result = host
        .runtime()
        .execute(request(
            "printf '<%s>\\n' ./CaseDir/Inside.txt; printf '<%s>\\n' $(printf '%s\\n' ./CaseDir/*.txt)",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(
        result.stdout.retained,
        b"<./CaseDir/Inside.txt>\n<./CaseDir/Inside.txt>\n"
    );

    let result = host
        .runtime()
        .execute(request("echo CaseDir/./*.txt", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.stdout.retained, b"CaseDir/./Inside.txt\n");

    let absolute_workspace = workspace.path().to_string_lossy().replace('\\', "/");
    let result = host
        .runtime()
        .execute(
            request(
                &format!("echo \"{absolute_workspace}/CaseDir/\"*.txt"),
                workspace.path(),
                state.path(),
            ),
        )
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.stdout.retained, format!("{absolute_workspace}/CaseDir/Inside.txt\n").as_bytes());
}

#[tokio::test]
async fn glob_case_and_bracket_matrix_matches_reference() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    for name in ["Alpha.TXT", "a.txt", "b.txt", "c.txt"] {
        std::fs::write(workspace.path().join(name), name).unwrap();
    }
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request(
            "printf 'case-exact:<%s>\\n' Al*.TXT; printf 'case-mismatch:<%s>\\n' al*.TXT; printf 'lower-extension:<%s>\\n' *.txt; printf 'upper-extension:<%s>\\n' *.TXT; printf 'question:<%s>\\n' ?.txt; printf 'set:<%s>\\n' [a-c].txt",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(
        result.stdout.retained,
        b"case-exact:<Alpha.TXT>\ncase-mismatch:<al*.TXT>\nlower-extension:<a.txt>\nlower-extension:<b.txt>\nlower-extension:<c.txt>\nupper-extension:<Alpha.TXT>\nquestion:<a.txt>\nquestion:<b.txt>\nquestion:<c.txt>\nset:<a.txt>\nset:<b.txt>\nset:<c.txt>\n"
    );

    std::fs::create_dir(workspace.path().join("sub")).unwrap();
    let result = host
        .runtime()
        .execute(request(
            "cd sub; printf 'confined-parent:<%s>\\n' ../*.TXT",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.stdout.retained, b"confined-parent:<../Alpha.TXT>\n");
}

#[tokio::test]
async fn glob_with_missing_parent_preserves_pattern_and_continues() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::create_dir(workspace.path().join("CaseDir")).unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request(
            "printf '<%s>\\n' MissingDir/*.RS; printf '<%s>\\n' CaseDir/MissingDir/*.RS; echo survived",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(
        result.stdout.retained,
        b"<MissingDir/*.RS>\n<CaseDir/MissingDir/*.RS>\nsurvived\n"
    );
    assert!(result.stderr.retained.is_empty());
}

#[tokio::test]
async fn c21_glob_walks_masked_parent_components_and_preserves_order_and_spelling() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    for path in [
        "tree/C1/branch/Leaf.txt",
        "tree/A2/branch/Leaf.txt",
        "tree/B1/branch/Leaf.txt",
        "tree/A1/branch/Leaf.txt",
        "tree/Lit[x]/branch/Leaf.txt",
        "tree/Litx/branch/Leaf.txt",
        "tree/A1.txt",
        "tree/B1.txt",
        "tree/C1.txt",
        "tree/A1/branch/Item[x].txt",
        "tree/A1/branch/Itemx.txt",
        "tree/Ω1/branch/é.txt",
        "tree/A1/deeper/branch/Deep.txt",
    ] {
        let path = workspace.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "fixture").unwrap();
    }
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request(
            "printf 'range:<%s>\\n' tree/[A-B][1-2]/branch/Leaf.txt; printf 'negation:<%s>\\n' tree/[!A]1/branch/Leaf.txt; printf 'protected-range-parent:<%s>\\n' tree/[A'-'C]1/branch/Leaf.txt; printf 'protected-negation-parent:<%s>\\n' tree/['!'A]1/branch/Leaf.txt; printf 'quoted-range-leaf:<%s>\\n' tree/[A'-'C]1.txt; printf 'quoted-negation-leaf:<%s>\\n' tree/['!'A]1.txt; printf 'nested:<%s>\\n' tree/**/branch/Leaf.txt; printf 'spelling:<%s>\\n' ./tree/[A-B]1/branch/Leaf.txt; printf 'protected-parent:<%s>\\n' tree/'Lit[x]'/branch/*.txt; printf 'protected-leaf:<%s>\\n' tree/A*/branch/'Item[x].txt'; printf 'missing:<%s>\\n' tree/Missing*/branch/Leaf.txt; printf 'unmatched:<%s>\\n' tree/A1/branch/no-match*.txt; printf 'unicode:<%s>\\n' tree/?1/branch/?.txt",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(
        String::from_utf8(result.stdout.retained).unwrap(),
        "range:<tree/A1/branch/Leaf.txt>\nrange:<tree/A2/branch/Leaf.txt>\nrange:<tree/B1/branch/Leaf.txt>\nnegation:<tree/B1/branch/Leaf.txt>\nnegation:<tree/C1/branch/Leaf.txt>\nprotected-range-parent:<tree/[A-C]1/branch/Leaf.txt>\nprotected-negation-parent:<tree/[!A]1/branch/Leaf.txt>\nquoted-range-leaf:<tree/A1.txt>\nquoted-range-leaf:<tree/C1.txt>\nquoted-negation-leaf:<tree/A1.txt>\nnested:<tree/A1/branch/Leaf.txt>\nnested:<tree/A2/branch/Leaf.txt>\nnested:<tree/B1/branch/Leaf.txt>\nnested:<tree/C1/branch/Leaf.txt>\nnested:<tree/Lit[x]/branch/Leaf.txt>\nnested:<tree/Litx/branch/Leaf.txt>\nspelling:<./tree/A1/branch/Leaf.txt>\nspelling:<./tree/B1/branch/Leaf.txt>\nprotected-parent:<tree/Lit[x]/branch/*.txt>\nprotected-leaf:<tree/A*/branch/Item[x].txt>\nmissing:<tree/Missing*/branch/Leaf.txt>\nunmatched:<tree/A1/branch/no-match*.txt>\nunicode:<tree/Ω1/branch/é.txt>\n"
    );
}

#[cfg(windows)]
#[test]
fn glob_rejects_outside_junction_candidates_and_missing_tails() {
    // Escaping junction candidates refuse as undeclared Reads (IoDenied): the
    // runtime enforces granted capability boundaries, while unconditional
    // project-root containment is host policy, applied at the host layer.
    let parent = tempfile::tempdir().unwrap();
    let workspace = parent.path().join("workspace");
    let outside = parent.path().join("outside");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let inside = workspace.join("inside");
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::write(inside.join("Secret.RS"), "safe").unwrap();
    std::fs::write(outside.join("Secret.TXT"), "escape").unwrap();
    let safe_junction = workspace.join("Safe");
    let safe_junction_arg = safe_junction.to_string_lossy().into_owned();
    let inside_arg = inside.to_string_lossy().into_owned();
    create_test_junction(safe_junction_arg, &inside_arg);
    let junction = workspace.join("Escape");
    let junction_arg = junction.to_string_lossy().into_owned();
    let outside_arg = outside.to_string_lossy().into_owned();
    create_test_junction(junction_arg, outside_arg);

    let filesystem = flint_runtime::filesystem::FileSystem::new(&workspace).unwrap();
    assert_eq!(filesystem.glob(&workspace, "S*").unwrap(), ["Safe"]);
    assert_eq!(
        filesystem.glob(&workspace, "S*/Secret.RS").unwrap(),
        ["Safe/Secret.RS"]
    );
    let alias_a = workspace.join("AliasA");
    let alias_a_arg = alias_a.to_string_lossy().into_owned();
    let alias_b = workspace.join("AliasB");
    let alias_b_arg = alias_b.to_string_lossy().into_owned();
    for alias in [&alias_a_arg, &alias_b_arg] {
        create_test_junction(alias, &inside_arg);
    }
    assert_eq!(
        filesystem.glob(&workspace, "A*/*.RS").unwrap(),
        ["AliasA/Secret.RS", "AliasB/Secret.RS"]
    );
    assert_eq!(
        filesystem.glob(&workspace, "inside/*.RS").unwrap(),
        ["inside/Secret.RS"]
    );
    let escaped = filesystem
        .glob(&workspace, "E*/Secret.TXT")
        .expect_err("an escaping wildcard-parent candidate must be denied before exposure");
    assert_eq!(escaped.code, ErrorCode::IoDenied, "{escaped:?}");
    let error = filesystem
        .glob(&workspace, "Escape/MissingDir/*.RS")
        .unwrap_err();

    assert_eq!(error.code, ErrorCode::IoDenied, "{error:?}");

    let error = filesystem
        .glob(&workspace, "E*")
        .expect_err("an escaping reparse candidate must be denied before it is rendered");
    assert_eq!(error.code, ErrorCode::IoDenied, "{error:?}");

    let cycle_a = workspace.join("CycleA");
    let cycle_b = workspace.join("CycleB");
    std::fs::create_dir_all(&cycle_a).unwrap();
    std::fs::create_dir_all(&cycle_b).unwrap();
    std::fs::write(cycle_a.join("marker.txt"), "a").unwrap();
    for (link, target) in [(cycle_a.join("back"), &cycle_b), (cycle_b.join("back"), &cycle_a)] {
        let link = link.to_string_lossy().into_owned();
        let target = target.to_string_lossy().into_owned();
        create_test_junction(link, target);
    }
    assert_eq!(
        filesystem.glob(&workspace, "CycleA/*/*/marker.txt").unwrap(),
        ["CycleA/back/back/marker.txt"]
    );
}

#[tokio::test]
async fn c29_mutations_honor_double_dash_for_dash_prefixed_paths() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    for (command, path, is_directory) in [
        ("mkdir -- -c29-dir", "-c29-dir", true),
        ("touch -- -c29-file", "-c29-file", false),
    ] {
        let result = host
            .runtime()
            .execute(request(command, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{command}: {result:?}");
        assert_eq!(workspace.path().join(path).is_dir(), is_directory, "{command}");
        assert_eq!(workspace.path().join(path).is_file(), !is_directory, "{command}");
    }

    let result = host
        .runtime()
        .execute(request("rm -- -c29-file", workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert!(!workspace.path().join("-c29-file").exists());
}

#[tokio::test]
async fn c29_touch_timestamp_is_not_a_write_target() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request(
            "touch -t 202608040000 stamped.txt",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(0));
    assert!(workspace.path().join("stamped.txt").is_file());
    assert!(!workspace.path().join("202608040000").exists());
    assert!(
        std::fs::metadata(workspace.path().join("stamped.txt"))
            .unwrap()
            .modified()
            .unwrap()
            < std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 24 * 60 * 60),
        "touch -t must set the requested timestamp, not the current time"
    );
}

#[tokio::test]
async fn c29_touch_timestamp_failure_and_missing_parent_keep_runtime_errors() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    for (command, target, io_failure) in [
        ("touch -t invalid bad-stamp.txt", "bad-stamp.txt", None),
        (
            "touch missing-parent/file.txt",
            "missing-parent/file.txt",
            Some(flint_core::IoFailure::NotFound),
        ),
    ] {
        let result = host
            .runtime()
            .execute(request(command, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Failed, "{command}: {result:?}");
        assert_eq!(result.shell_exit_code, None);
        assert_eq!(
            result.runtime_error.as_ref().map(|error| &error.code),
            Some(&ErrorCode::ExecutionFailed)
        );
        assert_eq!(
            result.runtime_error.as_ref().and_then(|error| error.io_failure),
            io_failure
        );
        assert!(!workspace.path().join(target).exists());
    }
}

#[tokio::test]
async fn c29_mutation_matrix_preserves_owned_operand_behavior() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    macro_rules! run {
        ($command:expr) => {
            host.runtime()
                .execute(request($command, workspace.path(), state.path()))
                .await
                .unwrap()
        };
    }

    let result = run!("mkdir one two");
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert!(workspace.path().join("one").is_dir());
    assert!(workspace.path().join("two").is_dir());
    assert_eq!(run!("mkdir one").outcome, ExecutionOutcome::Failed);
    assert_eq!(run!("mkdir no-parent/child").outcome, ExecutionOutcome::Failed);
    assert!(!workspace.path().join("no-parent").exists());
    assert_eq!(run!("mkdir -p nested/path").outcome, ExecutionOutcome::Completed);
    assert_eq!(run!("mkdir -p nested/path").outcome, ExecutionOutcome::Completed);
    assert_eq!(run!("mkdir --parents long/parents").outcome, ExecutionOutcome::Completed);

    assert_eq!(run!("touch first.txt second.txt").outcome, ExecutionOutcome::Completed);
    std::fs::write(workspace.path().join("existing.txt"), b"preserve").unwrap();
    assert_eq!(run!("touch existing.txt").outcome, ExecutionOutcome::Completed);
    assert_eq!(std::fs::read(workspace.path().join("existing.txt")).unwrap(), b"preserve");

    assert_eq!(run!("rm first.txt second.txt").outcome, ExecutionOutcome::Completed);
    assert!(!workspace.path().join("first.txt").exists());
    assert!(!workspace.path().join("second.txt").exists());
    assert_eq!(run!("rm -f absent.txt").outcome, ExecutionOutcome::Completed);
    assert_eq!(run!("rm --force absent-long.txt").outcome, ExecutionOutcome::Completed);
    assert_eq!(run!("mkdir directory; touch directory/child").outcome, ExecutionOutcome::Completed);
    assert_eq!(run!("rm directory").outcome, ExecutionOutcome::Failed);
    assert!(workspace.path().join("directory/child").is_file());
    assert_eq!(run!("rm -r directory").outcome, ExecutionOutcome::Completed);
    assert!(!workspace.path().join("directory").exists());
    assert_eq!(run!("mkdir -p recursive/child; touch recursive/child/file").outcome, ExecutionOutcome::Completed);
    assert_eq!(run!("rm -rf recursive").outcome, ExecutionOutcome::Completed);
    assert!(!workspace.path().join("recursive").exists());

    for (index, flags) in ["-R", "--recursive", "-fr", "-Rf", "-fR", "--force --recursive"]
        .into_iter()
        .enumerate()
    {
        let tree = format!("owned-tree-{index}");
        std::fs::create_dir_all(workspace.path().join(&tree)).unwrap();
        std::fs::write(workspace.path().join(&tree).join("child"), b"remove").unwrap();
        assert_eq!(
            run!(&format!("rm {flags} {tree}")).outcome,
            ExecutionOutcome::Completed,
            "rm {flags}"
        );
        assert!(!workspace.path().join(tree).exists());
    }

    std::fs::write(workspace.path().join("refused-rm"), b"keep").unwrap();

    for (command, target) in [
        ("mkdir --bad refused-dir", "refused-dir"),
        ("rm --bad refused-rm", "refused-rm"),
        ("touch --bad refused-file", "refused-file"),
    ] {
        let result = run!(command);
        assert_eq!(result.outcome, ExecutionOutcome::Failed, "{command}: {result:?}");
        assert_eq!(
            result.runtime_error.as_ref().map(|error| &error.code),
            Some(&ErrorCode::UnsupportedOption)
        );
        if target == "refused-rm" {
            assert!(workspace.path().join(target).is_file());
        } else {
            assert!(!workspace.path().join(target).exists());
        }
    }
}

#[cfg(windows)]
#[tokio::test]
async fn c29_nonrecursive_rm_removes_junction_entry_only() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("outside.txt"), b"safe").unwrap();
    let link = workspace.path().join("link");
    let link_arg = link.to_string_lossy().into_owned();
    let target_arg = outside.path().to_string_lossy().into_owned();
    create_test_junction(link_arg, target_arg);

    let filesystem = flint_runtime::filesystem::FileSystem::new(workspace.path()).unwrap();
    let result = filesystem.remove(workspace.path(), Path::new("link"), false, false);
    assert!(result.is_ok(), "removing junction entry failed: {result:?}");
    assert!(outside.path().exists());
    assert!(outside.path().join("outside.txt").exists());
}
