#[test]
#[ignore = "controlled WOW64 control and x86 filesystem probe; build with docs/diagnostics/wow64-compatibility-poc/build.ts"]
fn wow64_unwrapped_syswow64_cmd_control_vs_native_x86_fixture() {
    let fixture = fixture(
        "wow64-control",
        &git_executable(),
        ContainmentMode::Contained,
    );
    std::fs::remove_file(
        crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
            &fixture.paths.data_root,
        ),
    )
    .unwrap();

    let control_args = ["/d", "/c", "echo", "wow64-pass"];
    let controls = [
        ("x86-forward", PathBuf::from("C:/Windows/SysWOW64/cmd.exe")),
        (
            "x86-backslash",
            PathBuf::from(r"C:\Windows\SysWOW64\cmd.exe"),
        ),
        ("x64-forward", PathBuf::from("C:/Windows/System32/cmd.exe")),
        (
            "x64-backslash",
            PathBuf::from(r"C:\Windows\System32\cmd.exe"),
        ),
    ];
    let mut control_effective_root: Option<String> = None;
    for (label, cmd) in controls {
        eprintln!(
            "WOW64_CONTROL label={label} program={} cwd={} args={control_args:?} wrapper=none containment=contained",
            cmd.display(),
            fixture.repo.display()
        );
        let (result, events) = wow64_raw_launch(&fixture, &cmd, &control_args);
        eprintln!(
            "WOW64_CONTROL label={label} lifecycle={:?}",
            events.lock().expect("read control process evidence")
        );
        match result {
            Ok(output) => {
                eprintln!(
                    "WOW64_CONTROL label={label} containment={} exit={:?} nativeExit={:?} executionSecurity={:?} stdout={:?} stderr={:?}",
                    output.containment,
                    output.exit_code,
                    output.native_exit_code,
                    output.execution_security,
                    output.stdout,
                    output.stderr
                );
                assert_eq!(output.containment, STRICT_DEDICATED);
                let security = output
                    .execution_security
                    .as_ref()
                    .expect("contained control reports token and Job evidence");
                assert_eq!(security["selectedContainment"], "contained");
                assert_eq!(security["jobObjectIdentity"], security["executionOwnerId"]);
                let effective_root = security["workspace"]["effectiveRoot"]
                    .as_str()
                    .expect("host reports the effective workspace root")
                    .to_owned();
                if let Some(previous) = &control_effective_root {
                    assert_eq!(
                        previous, &effective_root,
                        "all path variants must stay in the same disposable workspace"
                    );
                } else {
                    control_effective_root = Some(effective_root);
                }
            }
            Err(error) => eprintln!("WOW64_CONTROL label={label} launch-error={error}"),
        }
    }

    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/wow64-compatibility-poc/wow64-native-fixture-x86.exe");
    assert!(
        source.is_file(),
        "build the x86 fixture with bun run docs/diagnostics/wow64-compatibility-poc/build.ts"
    );
    let native = fixture.repo.join("wow64-native-fixture-x86.exe");
    std::fs::copy(&source, &native)
        .expect("stage the test-only x86 fixture inside the disposable workspace");
    let native_output = execute(
        &fixture,
        &native,
        &[],
        ContainmentMode::Contained,
        Duration::from_secs(30),
    );
    eprintln!(
        "WOW64_NATIVE_X86 program={} cwd={} containment={} exit={:?} nativeExit={:?} executionSecurity={:?}\nstdout:\n{}\nstderr:\n{}",
        native.display(),
        fixture.repo.display(),
        native_output.containment,
        native_output.exit_code,
        native_output.native_exit_code,
        native_output.execution_security,
        native_output.stdout,
        native_output.stderr
    );

    let security = native_output
        .execution_security
        .as_ref()
        .expect("contained route reports token and Job evidence");
    assert_eq!(native_output.containment, STRICT_DEDICATED);
    assert_eq!(security["selectedContainment"], "contained");
    assert_eq!(security["jobObjectIdentity"], security["executionOwnerId"]);
    if let Some(control_root) = &control_effective_root {
        assert_eq!(
            security["workspace"]["effectiveRoot"].as_str(),
            Some(control_root.as_str()),
            "unwrapped controls and the native fixture must use the same disposable workspace"
        );
    }
    let workspace_sid = security["workspaceCapabilitySid"]
        .as_str()
        .expect("host reports the authoritative workspace SID");
    assert!(
        native_output.stdout.contains(workspace_sid),
        "native x86 token did not report the authoritative workspace SID {workspace_sid}"
    );
    assert!(native_output.stdout.contains("process.pointerBits=32"));
    assert!(native_output.stdout.contains("job.inAnyJob=1"));
    assert!(native_output
        .stdout
        .contains("filesystem.directory.result=created"));
    assert!(native_output
        .stdout
        .contains("filesystem.file.result=created"));
    assert!(native_output.stdout.contains("filesystem.file.write=pass"));
}

fn wow64_raw_launch(
    fixture: &Fixture,
    program: &Path,
    args: &[&str],
) -> (
    Result<crate::agent_subprocess::AgentSubprocessOutput, String>,
    Arc<Mutex<Vec<ProcessLifecycleEvent>>>,
) {
    let events = Arc::new(Mutex::new(Vec::<ProcessLifecycleEvent>::new()));
    let observed = Arc::clone(&events);
    let lifecycle: ProcessLifecycleSink = Arc::new(move |event| {
        observed
            .lock()
            .expect("lock WOW64 lifecycle evidence")
            .push(event);
    });
    let mut fingerprint = Sha256::new();
    fingerprint.update(format!("{}:{}:{args:?}", fixture.session, program.display()).as_bytes());
    let authority = FlintWorkerExecutionAuthority {
        execution_settings_revision: None,
        route: WorkerExecutionRoute::ForegroundFlint,
        permission_fingerprint: "a".repeat(64),
        command_fingerprint: format!("{:x}", fingerprint.finalize()),
        background_handle: None,
        containment: ContainmentMode::Contained,
    };
    let output = spawn_assigned_external_program_with_lifecycle(
        &fixture.paths,
        &fixture.session,
        &authority,
        program.to_path_buf(),
        &executable_sha256(program),
        args.iter().map(|arg| (*arg).to_owned()).collect(),
        fixture.repo.clone(),
        vec![
            ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
            ("GCM_INTERACTIVE".to_owned(), "never".to_owned()),
        ],
        Box::new(std::io::empty()),
        Some(Duration::from_secs(30)),
        None,
        None,
        Some(lifecycle),
    );
    (output, events)
}

#[test]
#[ignore = "bounded x64-driver/x86-helper injection and observational SysWOW64 cmd trace; build with the WOW64 diagnostic Bun script"]
fn wow64_bounded_x86_injection_and_cmd_trace() {
    let fixture = fixture(
        "wow64-injection",
        &git_executable(),
        ContainmentMode::Contained,
    );
    std::fs::remove_file(
        crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
            &fixture.paths.data_root,
        ),
    )
    .unwrap();

    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/wow64-compatibility-poc");
    let staged = [
        (
            "wow64-native-fixture-x86.exe",
            target.join("wow64-native-fixture-x86.exe"),
        ),
        ("wow64-helper-x86.exe", target.join("wow64-helper-x86.exe")),
        ("wow64-trace-x86.dll", target.join("wow64-trace-x86.dll")),
        ("wow64-driver-x64.exe", target.join("wow64-driver-x64.exe")),
    ];
    for (name, artifact) in staged {
        assert!(
            artifact.is_file(),
            "build WOW64 artifacts with bun run docs/diagnostics/wow64-compatibility-poc/build.ts"
        );
        std::fs::copy(artifact, fixture.repo.join(name))
            .expect("stage diagnostic artifact inside disposable workspace");
    }

    let probe = fixture.repo.join("wow64-native-fixture-x86.exe");
    let helper = fixture.repo.join("wow64-helper-x86.exe");
    let driver = fixture.repo.join("wow64-driver-x64.exe");
    let probe_output = execute(
        &fixture,
        &driver,
        &[helper.to_str().unwrap(), "probe", probe.to_str().unwrap()],
        ContainmentMode::Contained,
        Duration::from_secs(30),
    );
    eprintln!(
        "WOW64_INJECTED_NATIVE_X86 containment={} exit={:?} nativeExit={:?} executionSecurity={:?}\nstdout:\n{}\nstderr:\n{}",
        probe_output.containment,
        probe_output.exit_code,
        probe_output.native_exit_code,
        probe_output.execution_security,
        probe_output.stdout,
        probe_output.stderr
    );
    let probe_security = probe_output
        .execution_security
        .as_ref()
        .expect("contained driver reports token and Job evidence");
    assert_eq!(probe_security["selectedContainment"], "contained");
    assert_eq!(
        probe_security["jobObjectIdentity"],
        probe_security["executionOwnerId"]
    );
    let probe_workspace_sid = probe_security["workspaceCapabilitySid"]
        .as_str()
        .expect("host reports the authoritative workspace SID");
    assert!(probe_output.stdout.contains(probe_workspace_sid));
    for expected in [
        "driver.targetSameUserAndRestrictedSids=1",
        "driver.targetInAnyJob=1",
        "driver.helperSameUserAndRestrictedSids=1",
        "driver.helperInAnyJob=1",
        "driver.helper.inheritedHandleCount=4",
        "helper.sameUserAndRestrictedSids=1",
        "helper.inAnyJob=1",
        "target.inAnyJob=1",
        "helper.detoursUpdate.result=success",
        "process.injectedDll=x86",
        "process.injectedDllJob=1",
        "process.traceAttached=1",
        "filesystem.directory.result=created",
        "filesystem.file.result=created",
        "filesystem.file.write=pass",
        "driver.targetExitCode=0",
    ] {
        assert!(probe_output.stdout.contains(expected), "missing {expected}");
    }

    let cmd_output = execute(
        &fixture,
        &driver,
        &[helper.to_str().unwrap(), "cmd"],
        ContainmentMode::Contained,
        Duration::from_secs(30),
    );
    let trace_file_denial = cmd_output.stderr.contains("WOW64_TRACE api=NtCreateFile");
    let trace_section_denial = cmd_output
        .stderr
        .contains("WOW64_TRACE api=NtCreateSection");
    eprintln!(
        "WOW64_INJECTED_CMD containment={} exit={:?} nativeExit={:?} traceNtCreateFileDenied={} traceNtCreateSectionDenied={} executionSecurity={:?}\nstdout:\n{}\nstderr:\n{}",
        cmd_output.containment,
        cmd_output.exit_code,
        cmd_output.native_exit_code,
        trace_file_denial,
        trace_section_denial,
        cmd_output.execution_security,
        cmd_output.stdout,
        cmd_output.stderr
    );
    let cmd_security = cmd_output
        .execution_security
        .as_ref()
        .expect("contained driver reports token and Job evidence");
    assert_eq!(cmd_output.containment, STRICT_DEDICATED);
    assert_eq!(cmd_security["selectedContainment"], "contained");
    assert_eq!(
        cmd_security["jobObjectIdentity"],
        cmd_security["executionOwnerId"]
    );
    let cmd_workspace_sid = cmd_security["workspaceCapabilitySid"]
        .as_str()
        .expect("host reports the authoritative workspace SID");
    assert!(cmd_output.stdout.contains(cmd_workspace_sid));
    for expected in [
        "driver.helperSameUserAndRestrictedSids=1",
        "driver.helperInAnyJob=1",
        "helper.sameUserAndRestrictedSids=1",
        "helper.inAnyJob=1",
        "target.inAnyJob=1",
        "helper.detoursUpdate.result=success",
        "x86:1:1",
        "driver.targetExitCode=0",
    ] {
        assert!(cmd_output.stdout.contains(expected), "missing {expected}");
    }
    assert!(
        cmd_output.stderr.contains("WOW64_DLL_LOADED pid=")
            && cmd_output.stderr.contains("bits=32 job=1 trace=1"),
        "SysWOW64 cmd did not report the injected x86 DLL before running its command"
    );
    assert!(
        !trace_file_denial && !trace_section_denial,
        "the successful traced cmd run observed a denied NtCreateFile or NtCreateSection call"
    );
}
