//! End-to-end contracts for command substitution `$(...)` in the standalone
//! runtime. Every case mirrors proven embedded-Flint behavior (the
//! `shell-command-substitution` certificate matrix plus its bash semantics):
//! a substitution body is a FULL nested execution through the same policy,
//! capability, and evidence path as any outer command.

use async_trait::async_trait;
use flint_core::{ErrorCode, Steer};
use flint_runtime::evidence::EvidenceEvent;
use flint_runtime::{
    AuthorizationRequest, CapabilityRequest, CapabilityResolution, CapabilityResolver,
    ExecutionLimits, ExecutionOutcome, ExecutionRequest, FlintRuntime, HostError, LocalHost,
    LocalHostOptions, PolicyDecision, PolicyEngine, RuntimeEvent, WorkspaceMutationEvent,
    WorkspaceMutationSink,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

async fn host() -> (LocalHost, tempfile::TempDir, tempfile::TempDir) {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    (host, workspace, state)
}

fn request(script: &str, cwd: &Path, state_root: &Path) -> ExecutionRequest {
    ExecutionRequest {
        script: script.into(),
        cwd: cwd.into(),
        state_root: state_root.into(),
        environment: BTreeMap::new(),
        limits: ExecutionLimits {
            timeout: Duration::from_secs(10),
            ..ExecutionLimits::default()
        },
        correlation: BTreeMap::new(),
    }
}

async fn run(script: &str) -> flint_runtime::ExecutionResult {
    let (host, workspace, state) = host().await;
    host.runtime()
        .execute(request(
            script,
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap()
}

fn stdout(result: &flint_runtime::ExecutionResult) -> String {
    String::from_utf8_lossy(&result.stdout.retained).into_owned()
}

// --- The embedded certificate matrix, end to end. ---

#[tokio::test]
async fn quoted_and_unquoted_substitution_capture_stdout() {
    let result = run(r#"echo "$(printf x)""#).await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(stdout(&result), "x\n");
    let result = run(r"echo $(printf x)").await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(stdout(&result), "x\n");
}

#[tokio::test]
async fn quoted_output_is_not_field_split() {
    let result = run(r#"echo "$(printf 'a b')""#).await;
    assert_eq!(stdout(&result), "a b\n");
    // Unquoted output IS field split: printf sees two arguments.
    let result = run(r"printf '[%s]' $(printf 'a b')").await;
    assert_eq!(stdout(&result), "[a][b]");
}

#[tokio::test]
async fn empty_output_yields_one_empty_quoted_field() {
    let result = run(r#"echo "[$(printf '')]""#).await;
    assert_eq!(stdout(&result), "[]\n");
}

#[tokio::test]
async fn trailing_newlines_are_stripped_like_bash() {
    let result = run(r#"printf 'a\nb\n\n\n' > f && echo "$(cat f)""#).await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(stdout(&result), "a\nb\n");
}

#[tokio::test]
async fn substitution_joins_into_ordinary_words() {
    let result = run(r#"echo "pre$(printf mid)post""#).await;
    assert_eq!(stdout(&result), "premidpost\n");
    let result = run(r#"echo "$(printf a)$(printf b)""#).await;
    assert_eq!(stdout(&result), "ab\n");
}

#[tokio::test]
async fn pipelines_and_or_and_separator_inside_substitution() {
    let result = run(r#"echo "$(printf 'b\na\n' | sort)""#).await;
    assert_eq!(stdout(&result), "a\nb\n");
    let result = run(r#"echo "$(true && printf ok)""#).await;
    assert_eq!(stdout(&result), "ok\n");
    // A failing left side of && contributes empty output, not a failed outer.
    let result = run(r#"echo "$(false && printf no)""#).await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(stdout(&result), "\n");
    let result = run(r#"echo "$(false; printf ok)""#).await;
    assert_eq!(stdout(&result), "ok\n");
}

#[tokio::test]
async fn nonzero_inner_status_does_not_fail_the_outer_command() {
    let result = run(r"echo $(false)").await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(stdout(&result), "\n");
}

#[tokio::test]
async fn variable_and_arithmetic_expansion_compose_with_substitution() {
    let (host, workspace, state) = host().await;
    let mut request = request(
        r#"echo "hello $NAME from $(printf sub) and $((2+3))""#,
        workspace.path(),
        state.path(),
    );
    request
        .environment
        .insert(String::from("NAME"), String::from("flint"));
    let result = host.runtime().execute(request).await.unwrap();
    assert_eq!(stdout(&result), "hello flint from sub and 5\n");
}

#[tokio::test]
async fn nested_command_substitution_runs_inner_bodies() {
    let result = run(r#"echo "$(echo "$(printf deep)")""#).await;
    assert_eq!(stdout(&result), "deep\n");
    // Arithmetic inside a substitution: the lexer's depth tracking keeps the
    // `))` of `$((` from closing the outer `$(`.
    let result = run(r#"echo "$(echo $((1 + 1)))""#).await;
    assert_eq!(stdout(&result), "2\n");
}

#[tokio::test]
async fn unquoted_output_is_globbed() {
    let (host, workspace, state) = host().await;
    std::fs::write(workspace.path().join("b.rs"), "").unwrap();
    std::fs::write(workspace.path().join("a.rs"), "").unwrap();
    std::fs::write(workspace.path().join("c.txt"), "").unwrap();
    let result = host
        .runtime()
        .execute(request(
            r"printf '%s\n' $(printf '*.rs')",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(stdout(&result), "a.rs\nb.rs\n");
}

#[tokio::test]
async fn substitution_can_supply_the_command_name() {
    let result = run("$(printf echo) hello").await;
    assert_eq!(stdout(&result), "hello\n");
}

// --- Suppression and refusal. ---

#[tokio::test]
async fn single_quotes_and_escapes_suppress_substitution() {
    let result = run(r"echo '$(printf x)'").await;
    assert_eq!(stdout(&result), "$(printf x)\n");
    let result = run(r"echo \$(printf x)").await;
    assert_eq!(stdout(&result), "$(printf x)\n");
    let result = run(r#"echo "\$(printf x)""#).await;
    assert_eq!(stdout(&result), "$(printf x)\n");
}

#[tokio::test]
async fn unclosed_substitution_refuses_the_execution() {
    // An unclosed substitution is a LEX error represented by a structured
    // terminal result before anything can run.
    let (host, workspace, state) = host().await;
    let result = host
        .runtime()
        .execute(request(r"echo $(printf x", workspace.path(), state.path()))
        .await
        .expect("pre-dispatch parse refusal is returned in the execution envelope");
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(result.runtime_error.as_ref().unwrap().code, ErrorCode::ParseError);
    assert_eq!(result.evidence.len(), 1);
    assert_eq!(result.evidence[0].kind, "execution_failed");
    assert!(!result.evidence[0].fields["operationId"].is_null());
}

#[tokio::test]
async fn redirection_targets_refuse_substitution() {
    let result = run(r"echo hi > $(printf f)").await;
    let error = result.runtime_error.expect("structured refusal");
    assert_eq!(error.code, ErrorCode::UnsupportedConstruct);
    assert_eq!(error.message, "command substitution in redirection targets");
}

#[tokio::test]
async fn unsupported_inner_construct_refuses_the_outer_command() {
    // The inner body is parsed with the same grammar: control flow stays
    // outside the language, even wrapped in a substitution.
    let result = run("echo $(if true; then echo x; fi)").await;
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    let error = result.runtime_error.as_ref().expect("structured refusal");
    assert_eq!(error.code, ErrorCode::UnsupportedConstruct);
}

// --- The substitution goes through the broker. ---

#[tokio::test]
async fn inner_commands_leave_evidence_in_the_outer_run() {
    let (host, workspace, state) = host().await;
    let result = host
        .runtime()
        .execute(request(
            r#"echo "$(printf x)""#,
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    let commands: Vec<&str> = result
        .evidence
        .iter()
        .filter(|event| event.kind == "command_finished")
        .filter_map(|event| event.fields.get("command").and_then(|v| v.as_str()))
        .collect();
    // Both the inner body AND the outer command appear, in execution order,
    // under one execution id with a monotonic sequence.
    assert_eq!(commands, vec!["printf", "echo"]);
    let sequences: Vec<u64> = result.evidence.iter().map(|event| event.sequence).collect();
    let mut sorted = sequences.clone();
    sorted.sort_unstable();
    assert_eq!(sequences, sorted, "evidence sequence stays monotonic");
    assert!(result.evidence.iter().all(|event| event.execution_id
        == result.execution_id));
}

#[tokio::test]
async fn c18_operation_identity_and_tiny_retention_preserve_nested_pipeline_semantics() {
    let (host, workspace, state) = host().await;
    let mut execution = request(
        r#"touch marker && printf '%s' "$(printf inner)" | cat"#,
        workspace.path(),
        state.path(),
    );
    execution.limits.stdout_retained_bytes = 2;
    execution.limits.stderr_retained_bytes = 1;
    // The nested printf and the top-level pipeline each own five semantic
    // bytes. A two-byte display cap does not change either value or the budget.
    execution.limits.combined_observed_bytes = 10;

    let result = host.runtime().execute(execution).await.unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert!(workspace.path().join("marker").exists());
    assert_eq!(result.stdout.retained, b"in");
    assert_eq!(result.stdout.observed_bytes, 5);
    assert_eq!(result.stdout.sha256, format!("{:x}", Sha256::digest(b"inner")));
    assert!(result.stdout.truncated);

    let commands: Vec<_> = result
        .evidence
        .iter()
        .filter(|event| event.kind == "command_finished")
        .collect();
    let command_names: Vec<_> = commands
        .iter()
        .filter_map(|event| event.fields.get("command").and_then(|value| value.as_str()))
        .collect();
    assert_eq!(command_names, ["touch", "printf", "printf", "cat"]);

    assert!(result.evidence.iter().all(|event| event.execution_id == result.execution_id));
    assert!(result.evidence.iter().all(|event| {
        event.fields["operationId"]
            .as_str()
            .is_some_and(|operation_id| !operation_id.is_empty())
    }));
    let substitution = result
        .evidence
        .iter()
        .find(|event| event.kind == "substitution_completed")
        .expect("the captured substitution has an explicit completion record");
    assert_eq!(commands[1].fields["parentOperationId"], substitution.fields["operationId"]);
    assert_eq!(substitution.fields["parentOperationId"], commands[2].fields["operationId"]);
    assert_eq!(
        commands[2].fields["consumedSubstitutionOperationIds"],
        serde_json::json!([substitution.fields["operationId"]])
    );
    assert_eq!(commands[2].fields["forwardedStderrOperationIds"], serde_json::json!([]));
    assert_eq!(commands[2].fields["stdoutSha256"], result.stdout.sha256);
    assert_eq!(commands[3].fields["stdoutSha256"], result.stdout.sha256);
    assert_ne!(commands[0].fields["operationId"], commands[1].fields["operationId"]);
    assert_ne!(commands[2].fields["operationId"], commands[3].fields["operationId"]);
}

#[tokio::test]
async fn c18_fatal_nested_expansion_keeps_partial_output_and_prior_effect_evidence() {
    let (host, workspace, state) = host().await;
    let mut execution = request(
        r#"touch marker && echo before && echo "$(printf ok)" && echo "$(printf '%s' $((1 / 0)))""#,
        workspace.path(),
        state.path(),
    );
    execution.limits.stdout_retained_bytes = 2;
    execution.limits.stderr_retained_bytes = 2;

    let result = host.runtime().execute(execution).await.unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(result.shell_exit_code, None);
    assert_eq!(result.runtime_error.as_ref().unwrap().code, ErrorCode::ArithmeticError);
    assert!(workspace.path().join("marker").exists());
    assert_eq!(result.stdout.retained, b"be");
    assert_eq!(result.stdout.observed_bytes, 10);
    assert_eq!(result.stdout.sha256, format!("{:x}", Sha256::digest(b"before\nok\n")));

    let completed: Vec<_> = result
        .evidence
        .iter()
        .filter(|event| event.kind == "command_finished")
        .filter_map(|event| event.fields.get("command").and_then(|value| value.as_str()))
        .collect();
    assert_eq!(completed, ["touch", "echo", "printf", "echo"]);
    assert_eq!(result.evidence.last().unwrap().kind, "execution_failed");
    assert!(result.evidence.iter().all(|event| !event.fields["operationId"].is_null()));
    assert_eq!(result.runtime_error.as_ref().unwrap().cleanup_complete, Some(true));
}

#[tokio::test]
async fn c18_pre_dispatch_refusal_returns_an_identified_terminal_result() {
    let (host, workspace, state) = host().await;
    let result = host
        .runtime()
        .execute(request("if true; then echo no; fi", workspace.path(), state.path()))
        .await
        .expect("pre-dispatch refusal is represented by the authoritative result");

    assert!(!result.execution_id.is_empty());
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(result.runtime_error.as_ref().unwrap().code, ErrorCode::UnsupportedConstruct);
    assert_eq!(result.stdout.observed_bytes, 0);
    assert_eq!(result.stderr.observed_bytes, 0);
    assert_eq!(result.evidence.len(), 1);
    assert_eq!(result.evidence[0].kind, "execution_failed");
    assert!(!result.evidence[0].fields["operationId"].is_null());
}

#[tokio::test]
async fn c18_pipeline_refusal_keeps_prior_output_and_resolution_identity() {
    let (host, workspace, state) = host().await;
    let mut execution = request(
        "touch marker && echo before && printf x | frobnicate-3000 && echo unreachable",
        workspace.path(),
        state.path(),
    );
    execution.limits.stdout_retained_bytes = 3;

    let result = host.runtime().execute(execution).await.unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    assert_eq!(result.runtime_error.as_ref().unwrap().code, ErrorCode::CapabilityUnknown);
    assert_eq!(result.runtime_error.as_ref().unwrap().cleanup_complete, Some(true));
    assert!(workspace.path().join("marker").exists());
    assert_eq!(result.stdout.retained, b"bef");
    assert_eq!(result.stdout.observed_bytes, 7);
    assert_eq!(result.stdout.sha256, format!("{:x}", Sha256::digest(b"before\n")));

    let resolution = result
        .evidence
        .iter()
        .find(|event| event.kind == "capability_resolution")
        .expect("the denied pipeline stage has an explicit resolution record");
    assert_eq!(resolution.fields["command"], "frobnicate-3000");
    assert!(resolution.fields["operationId"].as_str().is_some());
    let completed: Vec<_> = result
        .evidence
        .iter()
        .filter(|event| event.kind == "command_finished")
        .filter_map(|event| event.fields.get("command").and_then(|value| value.as_str()))
        .collect();
    assert_eq!(completed, ["touch", "echo", "printf"]);
    assert!(!completed.contains(&"frobnicate-3000"));
    assert!(result.evidence.iter().any(|event| event.kind == "execution_denied"));
}

#[tokio::test]
async fn c18_evidence_sink_failure_returns_only_persisted_records() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let persisted: Arc<Mutex<Vec<EvidenceEvent>>> = Arc::new(Mutex::new(Vec::new()));

    struct Allow;
    #[async_trait]
    impl PolicyEngine for Allow {
        async fn evaluate(
            &self,
            _request: AuthorizationRequest,
        ) -> Result<PolicyDecision, HostError> {
            Ok(PolicyDecision::Allow)
        }
    }
    struct NeverAsked;
    #[async_trait]
    impl CapabilityResolver for NeverAsked {
        async fn resolve(
            &self,
            _request: CapabilityRequest,
        ) -> Result<CapabilityResolution, HostError> {
            Ok(CapabilityResolution::Unknown)
        }
    }
    struct FailSecondAppend(Arc<Mutex<Vec<EvidenceEvent>>>);
    #[async_trait]
    impl flint_runtime::EvidenceSink for FailSecondAppend {
        async fn append(&self, event: EvidenceEvent) -> Result<(), HostError> {
            if event.sequence == 2 {
                return Err(HostError {
                    code: "storage_failure".into(),
                    message: "evidence persistence unavailable".into(),
                });
            }
            self.0.lock().unwrap().push(event);
            Ok(())
        }
    }
    struct NoopEvents;
    #[async_trait]
    impl flint_runtime::EventSink for NoopEvents {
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

    let runtime = FlintRuntime::builder()
        .policy_engine(Arc::new(Allow))
        .capability_resolver(Arc::new(NeverAsked))
        .evidence_sink(Arc::new(FailSecondAppend(persisted.clone())))
        .event_sink(Arc::new(NoopEvents))
        .mutation_sink(Arc::new(NoopMutations))
        .build()
        .unwrap();
    let result = runtime
        .execute(request(
            "echo prior && touch must-not-run",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert!(result.runtime_error.as_ref().unwrap().message.contains("evidence persistence unavailable"));
    assert_eq!(result.stdout.retained, b"prior\n");
    assert!(!workspace.path().join("must-not-run").exists());
    let persisted = persisted.lock().unwrap().clone();
    assert_eq!(result.evidence, persisted);
    assert!(result.evidence.iter().all(|event| event.sequence != 2));
}

// --- Request-wide accounting and semantic/presentation separation. ---

#[tokio::test]
async fn substitution_text_is_independent_of_retention_cap() {
    // Default stdout_retained_bytes is 1 MiB. The substitution produces MORE
    // than that; the command text must still be the complete semantic stdout,
    // with the retention cap visible only as `truncated` on the descriptor.
    let (host, workspace, state) = host().await;
    let content = vec![b'A'; 1024 * 1024 + 16];
    std::fs::write(workspace.path().join("big.txt"), &content).unwrap();
    let result = host
        .runtime()
        .execute(request(
            r#"echo "$(cat big.txt)""#,
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    // Exactly the file plus echo's newline — every byte spliced.
    assert_eq!(result.stdout.observed_bytes, (content.len() + 1) as u64);
    let mut full_output = content.clone();
    full_output.push(b'\n');
    let expected = Sha256::digest(&full_output);
    assert_eq!(result.stdout.sha256, format!("{expected:x}"));
    // The presentation cap is still honest about the FINAL payload.
    assert!(result.stdout.truncated);
}

#[tokio::test]
async fn nested_observed_bytes_debit_the_request_budget() {
    let (host, workspace, state) = host().await;
    std::fs::write(workspace.path().join("f.txt"), "x".repeat(90)).unwrap();
    // Nested `cat` observes 90 bytes; the outer `echo` re-emits 91. The
    // request-wide total is 181 — no fresh budget for work inside $().
    let limits = ExecutionLimits { combined_observed_bytes: 100, ..ExecutionLimits::default() };
    let mut execution = request(
        r#"echo "$(cat f.txt)""#,
        workspace.path(),
        state.path(),
    );
    execution.limits = limits;
    let result = host.runtime().execute(execution).await.unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    let error = result.runtime_error.as_ref().expect("budget refusal");
    assert_eq!(error.code, ErrorCode::OutputLimitExceeded);
}

#[tokio::test]
async fn observed_budget_boundary_counts_nested_and_outer_together() {
    let (host, workspace, state) = host().await;
    std::fs::write(workspace.path().join("f.txt"), "x".repeat(90)).unwrap();
    let make = |budget: u64| {
        let limits = ExecutionLimits { combined_observed_bytes: budget, ..ExecutionLimits::default() };
        let mut execution = request(
            r#"echo "$(cat f.txt)""#,
            workspace.path(),
            state.path(),
        );
        execution.limits = limits;
        execution
    };
    // Exactly at the request-wide total: allowed (failure is strictly over).
    let result = host.runtime().execute(make(181)).await.unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    // Comfortably over nested output alone but within the request total.
    let result = host.runtime().execute(make(400)).await.unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
}

#[tokio::test]
async fn mutation_epochs_are_request_wide_and_monotonic() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let mutations: Arc<Mutex<Vec<WorkspaceMutationEvent>>> = Arc::new(Mutex::new(Vec::new()));

    struct Allow;
    #[async_trait]
    impl PolicyEngine for Allow {
        async fn evaluate(
            &self,
            _request: AuthorizationRequest,
        ) -> Result<PolicyDecision, HostError> {
            Ok(PolicyDecision::Allow)
        }
    }
    struct NeverAsked;
    #[async_trait]
    impl CapabilityResolver for NeverAsked {
        async fn resolve(
            &self,
            _request: CapabilityRequest,
        ) -> Result<CapabilityResolution, HostError> {
            Ok(CapabilityResolution::Unknown)
        }
    }
    struct NoopEvidence;
    #[async_trait]
    impl flint_runtime::EvidenceSink for NoopEvidence {
        async fn append(&self, _event: EvidenceEvent) -> Result<(), HostError> {
            Ok(())
        }
    }
    struct NoopEvents;
    #[async_trait]
    impl flint_runtime::EventSink for NoopEvents {
        async fn emit(&self, _event: RuntimeEvent) -> Result<(), HostError> {
            Ok(())
        }
    }
    struct RecordingMutations(Arc<Mutex<Vec<WorkspaceMutationEvent>>>);
    #[async_trait]
    impl WorkspaceMutationSink for RecordingMutations {
        async fn append(&self, event: WorkspaceMutationEvent) -> Result<(), HostError> {
            self.0.lock().unwrap().push(event);
            Ok(())
        }
    }

    let runtime = FlintRuntime::builder()
        .policy_engine(Arc::new(Allow))
        .capability_resolver(Arc::new(NeverAsked))
        .evidence_sink(Arc::new(NoopEvidence))
        .event_sink(Arc::new(NoopEvents))
        .mutation_sink(Arc::new(RecordingMutations(mutations.clone())))
        .build()
        .unwrap();
    let result = runtime
        .execute(request(
            r#"echo "$(touch inner_a)" && touch outer_b && echo "$(touch inner_c)""#,
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);

    let events = mutations.lock().unwrap().clone();
    let names: Vec<String> = events
        .iter()
        .map(|event| {
            event.paths[0]
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    // Completion order: inner, outer, inner again.
    assert_eq!(names, vec!["inner_a", "outer_b", "inner_c"]);
    // Epochs never restart for nested execution, and operation ids stay
    // unique per mutation batch.
    let epochs: Vec<u64> = events.iter().map(|event| event.epoch).collect();
    assert_eq!(epochs, vec![1, 2, 3]);
    let mut operation_ids: Vec<&str> =
        events.iter().map(|event| event.operation_id.as_str()).collect();
    operation_ids.sort_unstable();
    operation_ids.dedup();
    assert_eq!(operation_ids.len(), 3);
    // One execution identity across nested and outer mutations.
    assert!(events
        .iter()
        .all(|event| event.operation_id.starts_with(&result.execution_id)));
}

// --- Evidence sequencing: one authority across nested and outer. ---

/// The three views of the evidence trail must agree exactly: the evidence
/// returned in ExecutionResult, the sequence persisted by the EvidenceSink,
/// and the sequence emitted as RuntimeEvent::Evidence — same execution id,
/// globally monotonic, no duplicates, sink order == returned order.
#[tokio::test]
async fn evidence_sequences_agree_across_result_sink_and_events() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let persisted: Arc<Mutex<Vec<EvidenceEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let emitted: Arc<Mutex<Vec<EvidenceEvent>>> = Arc::new(Mutex::new(Vec::new()));

    struct Allow;
    #[async_trait]
    impl PolicyEngine for Allow {
        async fn evaluate(
            &self,
            _request: AuthorizationRequest,
        ) -> Result<PolicyDecision, HostError> {
            Ok(PolicyDecision::Allow)
        }
    }
    struct NeverAsked;
    #[async_trait]
    impl CapabilityResolver for NeverAsked {
        async fn resolve(
            &self,
            _request: CapabilityRequest,
        ) -> Result<CapabilityResolution, HostError> {
            Ok(CapabilityResolution::Unknown)
        }
    }
    struct RecordingEvidence(Arc<Mutex<Vec<EvidenceEvent>>>);
    #[async_trait]
    impl flint_runtime::EvidenceSink for RecordingEvidence {
        async fn append(&self, event: EvidenceEvent) -> Result<(), HostError> {
            self.0.lock().unwrap().push(event);
            Ok(())
        }
    }
    struct RecordingEvents(Arc<Mutex<Vec<EvidenceEvent>>>);
    #[async_trait]
    impl flint_runtime::EventSink for RecordingEvents {
        async fn emit(&self, event: RuntimeEvent) -> Result<(), HostError> {
            if let RuntimeEvent::Evidence(evidence) = event {
                self.0.lock().unwrap().push(evidence);
            }
            Ok(())
        }
    }
    struct NoopMutationsSink;
    #[async_trait]
    impl WorkspaceMutationSink for NoopMutationsSink {
        async fn append(&self, _event: WorkspaceMutationEvent) -> Result<(), HostError> {
            Ok(())
        }
    }

    let runtime = FlintRuntime::builder()
        .policy_engine(Arc::new(Allow))
        .capability_resolver(Arc::new(NeverAsked))
        .evidence_sink(Arc::new(RecordingEvidence(persisted.clone())))
        .event_sink(Arc::new(RecordingEvents(emitted.clone())))
        .mutation_sink(Arc::new(NoopMutationsSink))
        .build()
        .unwrap();
    // Outer evidence BEFORE a substitution, two substitutions, outer evidence
    // AFTER. Every command is expected to contribute exactly one
    // `command_finished` event.
    let script = r#"echo start && echo "$(echo sub1)" && echo "$(echo sub2)" && echo end"#;
    let result = runtime
        .execute(request(script, workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);

    let expected: Vec<u64> = (1..=8).collect();
    let returned: Vec<u64> = result.evidence.iter().map(|event| event.sequence).collect();
    let sink: Vec<u64> = persisted.lock().unwrap().iter().map(|event| event.sequence).collect();
    let events: Vec<u64> = emitted.lock().unwrap().iter().map(|event| event.sequence).collect();

    assert_eq!(returned, expected, "result.evidence must be 1..=6 in order");
    assert_eq!(
        sink, expected,
        "EvidenceSink must persist the globally assigned sequence"
    );
    assert_eq!(
        events, expected,
        "RuntimeEvent::Evidence must emit the globally assigned sequence"
    );
    // Same identity and view-for-view agreement, element by element.
    let signature = |event: &EvidenceEvent| {
        (
            event.execution_id.clone(),
            event.sequence,
            event.kind.clone(),
            event
                .fields
                .get("command")
                .and_then(|value| value.as_str().map(ToOwned::to_owned))
                .unwrap_or_default(),
        )
    };
    let returned_view: Vec<_> = result.evidence.iter().map(signature).collect();
    let sink_view: Vec<_> = persisted.lock().unwrap().iter().map(signature).collect();
    let events_view: Vec<_> = emitted.lock().unwrap().iter().map(signature).collect();
    assert_eq!(returned_view, sink_view, "sink order == returned order");
    assert_eq!(returned_view, events_view, "event order == returned order");
    assert!(result
        .evidence
        .iter()
        .all(|event| event.execution_id == result.execution_id));
}

#[tokio::test]
async fn policy_denial_inside_a_substitution_denies_the_whole_command() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let secret = workspace.path().join("secret.txt");
    std::fs::write(&secret, "sensitive").unwrap();

    struct DenySecretRead;
    #[async_trait]
    impl PolicyEngine for DenySecretRead {
        async fn evaluate(
            &self,
            request: AuthorizationRequest,
        ) -> Result<PolicyDecision, HostError> {
            if matches!(&request, AuthorizationRequest::FileRead { path, .. }
                if path.file_name().map(|name| name == "secret.txt").unwrap_or(false))
            {
                return Ok(PolicyDecision::Deny {
                    code: ErrorCode::PolicyDenied,
                    reason: "secret file".into(),
                    steer: Some(Steer::new("avoid_secret")),
                });
            }
            Ok(PolicyDecision::Allow)
        }
    }

    struct NeverAsked;
    #[async_trait]
    impl CapabilityResolver for NeverAsked {
        async fn resolve(&self, _request: CapabilityRequest) -> Result<CapabilityResolution, HostError> {
            Ok(CapabilityResolution::Unknown)
        }
    }
    struct NoopEvidence;
    #[async_trait]
    impl flint_runtime::EvidenceSink for NoopEvidence {
        async fn append(&self, _event: EvidenceEvent) -> Result<(), HostError> {
            Ok(())
        }
    }
    struct NoopEvents;
    #[async_trait]
    impl flint_runtime::EventSink for NoopEvents {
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

    let runtime = FlintRuntime::builder()
        .policy_engine(Arc::new(DenySecretRead))
        .capability_resolver(Arc::new(NeverAsked))
        .evidence_sink(Arc::new(NoopEvidence))
        .event_sink(Arc::new(NoopEvents))
        .mutation_sink(Arc::new(NoopMutations))
        .build()
        .unwrap();
    let request = request(
        r#"echo "$(cat secret.txt)""#,
        workspace.path(),
        state.path(),
    );
    let result = runtime.execute(request).await.unwrap();

    // The inner read was denied through the normal policy path, so the whole
    // command is DENIED and the outer echo never runs: no bypass, no partial
    // execution, no substituted output.
    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    assert_eq!(stdout(&result), "");
    let error = result.runtime_error.as_ref().expect("denial carries the reason");
    assert_eq!(error.code, ErrorCode::PolicyDenied);
}

#[tokio::test]
async fn inner_capability_command_executes_through_the_same_resolver() {
    // `wc` on a real file inside a substitution: the inner builtin's read is
    // authorized against the workspace, and its counted output is spliced.
    let (host, workspace, state) = host().await;
    std::fs::write(workspace.path().join("f.txt"), "one\ntwo\n").unwrap();
    let result = host
        .runtime()
        .execute(request(
            r#"echo "lines=$(wc -l f.txt)""#,
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    let out = stdout(&result);
    assert!(out.starts_with("lines=2"), "got: {out}");
}

#[tokio::test]
async fn inner_cwd_change_does_not_leak_into_the_outer_run() {
    let (host, workspace, state) = host().await;
    let result = host
        .runtime()
        .execute(request(
            "mkdir -p sub && echo \"$(cd sub && true)\" && touch marker && test -f marker && echo present",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    // `touch marker` landed in the OUTER cwd — the inner `cd sub` did not
    // leak out of the substitution.
    assert_eq!(stdout(&result), "\npresent\n");
    assert!(workspace.path().join("marker").exists());
    assert!(!workspace.path().join("sub").join("marker").exists());
}

#[tokio::test]
async fn inner_stderr_is_forwarded_not_captured() {
    let result = run(r#"echo "$(printf boom >&2)""#).await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(stdout(&result), "\n");
    assert_eq!(String::from_utf8_lossy(&result.stderr.retained), "boom");
}

#[tokio::test]
async fn substitutions_in_separate_words_do_not_share_nested_environment_or_status() {
    let result = run(r#"echo "$(X=hello; echo $X)" "$(echo ${X:-empty})""#).await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(stdout(&result), "hello empty\n");

    let result = run(r#"echo "$(false; echo first)" "$(printf 'status:%s' $?)""#).await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(stdout(&result), "first status:0\n");
}

#[tokio::test]
async fn substitutions_in_same_word_share_nested_environment_cwd_and_status() {
    // Same word environment sharing:
    let result = run(r#"echo "$(X=hello)$(echo ${X:-empty})""#).await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(stdout(&result), "hello\n");

    // Different words environment isolation:
    let result = run(r#"echo "$(X=hello)" "$(echo ${X:-empty})""#).await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(stdout(&result), " empty\n");

    // Same word cwd sharing:
    let (h1, workspace1, state1) = host().await;
    let result = h1
        .runtime()
        .execute(request(
            r#"mkdir -p sub && touch sub/inside.txt && echo "$(cd sub)$(test -f inside.txt && echo inside)""#,
            workspace1.path(),
            state1.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(stdout(&result), "inside\n");

    // Different word cwd isolation:
    let (h2, workspace2, state2) = host().await;
    let result = h2
        .runtime()
        .execute(request(
            r#"mkdir -p sub && touch sub/inside.txt && echo "$(cd sub)" "$(test -f inside.txt && echo inside || echo outer)""#,
            workspace2.path(),
            state2.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(stdout(&result), " outer\n");

    // Same word status propagation:
    let result = run(r#"echo "$(false)$(printf 'status:%s' $?)""#).await;
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(stdout(&result), "status:1\n");
}
