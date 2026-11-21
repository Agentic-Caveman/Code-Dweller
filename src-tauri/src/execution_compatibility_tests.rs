// Opt-in Windows release probes, included in flint_windows_release_smoke to reuse its disposable fixtures.
include!("pipe_acl_compatibility_tests.rs");
include!("pipe_shim_object_tests.rs");
include!("pipe_shim_lifecycle_tests.rs");
include!("bash_native_pipe_tests.rs");
include!("wow64_compatibility_tests.rs");
include!("msys_section_tests.rs");
include!("msys_section_acl_tests.rs");

#[test]
#[ignore = "controlled self-created-pipe interception experiment; requires separately built diagnostic DLL and driver"]
fn contained_pipe_creation_shim_experiment() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for runtime in ["bun", "node"] {
        let fixture = fixture(
            "pipe-shim-poc",
            &git_executable(),
            ContainmentMode::Contained,
        );
        std::fs::write(fixture.repo.join("pipe-poc-mode.txt"), "native-quiet").unwrap();
        std::fs::remove_file(
            crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                &fixture.paths.data_root,
            ),
        )
        .unwrap();
        let driver = fixture.repo.join("pipe-compat-probe.exe");
        let dll = fixture.repo.join("pipe-compat.dll");
        std::fs::copy(
            source.join("src-tauri/target/pipe-compatibility-poc/pipe-compat-probe.exe"),
            &driver,
        )
        .expect("build the diagnostic driver first");
        std::fs::copy(
            source.join("src-tauri/target/pipe-compatibility-poc/pipe-compat.dll"),
            &dll,
        )
        .expect("build the diagnostic DLL first");
        std::fs::copy(
            source.join("docs/diagnostics/pipe-compatibility-poc/stdio-poc.mjs"),
            fixture.repo.join("stdio-poc.mjs"),
        )
        .unwrap();
        let program = compatibility_program(runtime);
        let flags = if runtime == "node" {
            "--preserve-symlinks --preserve-symlinks-main "
        } else {
            ""
        };
        let command = format!("\"{}\" {flags}stdio-poc.mjs", program.display());
        let output = execute(
            &fixture,
            &driver,
            &[dll.to_str().unwrap(), &command],
            ContainmentMode::Contained,
            Duration::from_secs(30),
        );
        eprintln!("COMPAT PIPE SHIM runtime={runtime} {}", output.stdout);
        assert!(output.stdout.contains("grandchild-capture-pass"));
        if runtime == "bun" {
            assert!(output.stdout.contains("bun-sync-capture-pass"));
            assert!(output.stdout.contains("bun-async-capture-pass"));
        }
    }
}

#[test]
#[ignore = "controlled pipe shim tool coverage; requires the separately built diagnostic DLL and driver"]
fn contained_pipe_creation_shim_tool_coverage() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut failed = Vec::new();
    for (runtime, tail) in [
        ("python", "-c \"import subprocess,sys; r=subprocess.run([sys.executable,'-c','print(123)'],capture_output=True,text=True); assert r.returncode==0 and r.stdout.strip()=='123'; print('python-capture-pass')\""),
        ("powershell", "-NoProfile -NonInteractive -Command \"$p=New-Object System.Diagnostics.Process; $p.StartInfo.FileName='C:\\Windows\\System32\\cmd.exe'; $p.StartInfo.Arguments='/d /c echo ps-capture-pass'; $p.StartInfo.UseShellExecute=$false; $p.StartInfo.RedirectStandardOutput=$true; $p.StartInfo.RedirectStandardError=$true; if(-not $p.Start()){exit 2}; $o=$p.StandardOutput.ReadToEnd(); $e=$p.StandardError.ReadToEnd(); $p.WaitForExit(); if($p.ExitCode -ne 0 -or $o.Trim() -ne 'ps-capture-pass' -or $e){exit 3}; Write-Output $o\""),
        ("cargo", "test --offline --color never"),
        ("git", "-c core.hooksPath=.githooks -c user.name=PipeProbe -c user.email=probe@example.invalid -c commit.gpgsign=false commit --allow-empty -m pipe-probe"),
        ("wow64-cmd", "/d /c echo wow64-pass"),
    ] {
        let outcome = std::panic::catch_unwind(|| {
            let fixture = fixture("pipe-shim-tool", &git_executable(), ContainmentMode::Contained);
            std::fs::write(fixture.repo.join("pipe-poc-mode.txt"), "native-quiet").unwrap();
            std::fs::remove_file(crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(&fixture.paths.data_root)).unwrap();
            let driver = fixture.repo.join("pipe-compat-probe.exe");
            let dll = fixture.repo.join("pipe-compat.dll");
            std::fs::copy(source.join("src-tauri/target/pipe-compatibility-poc/pipe-compat-probe.exe"), &driver).unwrap();
            std::fs::copy(source.join("src-tauri/target/pipe-compatibility-poc/pipe-compat.dll"), &dll).unwrap();
            let program = if runtime == "wow64-cmd" { PathBuf::from(r"C:\Windows\SysWOW64\cmd.exe") } else { compatibility_program(runtime) };
            if runtime == "cargo" {
                std::fs::create_dir_all(fixture.repo.join("src")).unwrap();
                std::fs::write(fixture.repo.join("Cargo.toml"), "[package]\nname='pipe_capture_poc'\nversion='0.1.0'\nedition='2021'\n").unwrap();
                std::fs::write(fixture.repo.join("src/lib.rs"), "#[test] fn captured_build_script_completed() { assert_eq!(env!(\"CDW_BUILD_MARKER\"), \"build-child-marker\"); }\n").unwrap();
                std::fs::write(fixture.repo.join("build.rs"), r#"
fn main() {
    if std::env::args().any(|arg| arg == "--marker") { println!("build-child-marker"); return; }
    let output = std::process::Command::new(std::env::current_exe().unwrap()).arg("--marker").output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"build-child-marker\n");
    assert!(output.stderr.is_empty());
    println!("cargo:rustc-env=CDW_BUILD_MARKER=build-child-marker");
    println!("cargo:warning=build-script-capture-pass");
}
"#).unwrap();
            }
            if runtime == "git" {
                std::fs::create_dir_all(fixture.repo.join(".githooks")).unwrap();
                std::fs::write(fixture.repo.join(".githooks/pre-commit"), "#!/bin/sh\nvalue=$(git rev-parse --git-dir) || exit 1\n[ \"$value\" = '.git' ] || exit 2\nprintf 'git-hook-capture-pass\\n'\n").unwrap();
            }
            if runtime == "wow64-cmd" {
                let control = std::panic::catch_unwind(std::panic::AssertUnwindSafe(||
                    execute(&fixture, &program, &["/d", "/c", "echo", "wow64-pass"], ContainmentMode::Contained, Duration::from_secs(30))));
                eprintln!("COMPAT PIPE SHIM TOOL runtime=wow64-cmd unmodified_control={}", if control.is_ok() { "pass" } else { "failed_separately" });
            }
            let tail = if runtime == "git" { format!("-c \"safe.directory={}\" {tail}", fixture.repo.display()) } else { tail.to_owned() };
            let command = format!("\"{}\" {tail}", program.display());
            let output = execute(&fixture, &driver, &[dll.to_str().unwrap(), &command], ContainmentMode::Contained, Duration::from_secs(75));
            if runtime == "cargo" { assert!(output.stderr.contains("build-script-capture-pass")); }
            if runtime == "git" { assert!(output.stdout.contains("git-hook-capture-pass") || output.stderr.contains("git-hook-capture-pass"), "Git hook did not capture output: stdout={} stderr={}", output.stdout, output.stderr); }
            eprintln!("COMPAT PIPE SHIM TOOL runtime={runtime} {}", output.stdout.trim());
        });
        if outcome.is_err() { failed.push(runtime); }
    }
    assert!(
        failed.is_empty(),
        "pipe shim compatibility blockers: {failed:?}"
    );
}

#[test]
#[ignore = "real Windows managed service/edit/validation across eight Main security configurations"]
fn managed_service_releases_workspace_only_after_durable_handoff() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    };
    for permission in ["fafo", "ask"] {
        for isolated in [false, true] {
            for mode in [ContainmentMode::Host, ContainmentMode::Contained] {
                let fixture = fixture_with_policy(
                    "background-handoff",
                    &git_executable(),
                    mode,
                    isolated,
                    permission,
                );
                std::fs::write(
                    crate::execution_containment::settings_path(&fixture.paths),
                    serde_json::to_vec(&crate::execution_containment::ContainmentSettings {
                        enabled: mode == ContainmentMode::Contained,
                        ..Default::default()
                    })
                    .unwrap(),
                )
                .unwrap();
                let bun = compatibility_program("bun");
                let hash = crate::flint::host::sha256_digest(&bun)
                    .unwrap()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>();
                let handle = format!("handoff-{}", uuid::Uuid::new_v4());
                crate::worker_execution::background_writes::begin(
                    &fixture.paths,
                    &handle,
                    crate::worker_execution::background_writes::Scope::Unbounded,
                )
                .unwrap();
                let cancel = Arc::new(AtomicBool::new(false));
                let cancel_for_child = cancel.clone();
                let (started_tx, started_rx) = mpsc::channel();
                let paths = fixture.paths.clone();
                let session = fixture.session.clone();
                let cwd = fixture.repo.clone();
                let child_handle = handle.clone();
                let launch_handle = handle.clone();
                let child = std::thread::spawn(move || {
                    let lifecycle: crate::agent_subprocess::ProcessLifecycleSink = Arc::new(
                        move |event| {
                            if matches!(
                                event,
                                crate::agent_subprocess::ProcessLifecycleEvent::Started { .. }
                            ) {
                                let result = crate::worker_execution::promote_registered_background_execution(&child_handle);
                                let _ = started_tx.send(result);
                            }
                        },
                    );
                    super::spawn_assigned_external_program_with_lifecycle(&paths, &session,
                &FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
                    route: WorkerExecutionRoute::ForegroundFlint,
                    permission_fingerprint: "a".repeat(64), command_fingerprint: "b".repeat(64),
                    background_handle: Some(launch_handle), containment: mode,
                }, bun, &hash,
                vec!["-e".into(), "Bun.serve({hostname:'127.0.0.1',port:0,fetch(){return new Response('service-ok')}}); console.log('service-ready'); setInterval(() => console.log('service-live'), 100)".into()],
                cwd, Vec::new(), Box::new(std::io::empty()), Some(Duration::from_secs(20)),
                Some(Arc::new(move || cancel_for_child.load(Ordering::SeqCst))), None, Some(lifecycle))
                });
                let started = started_rx.recv_timeout(Duration::from_secs(30));
                let domain = crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
            &fixture.paths, &fixture.session).unwrap().unwrap();
                let deadline = std::time::Instant::now() + Duration::from_secs(1);
                let lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_domain_with_cancel(
            &domain, Some(Arc::new(move || std::time::Instant::now() >= deadline)));
                let concurrent_edit = lease.is_ok();
                if concurrent_edit {
                    std::fs::write(
                        fixture.repo.join("edited-while-serving.txt"),
                        "authorized-edit",
                    )
                    .unwrap();
                }
                drop(lease);
                let validate = || {
                    std::fs::create_dir_all(fixture.repo.join(".codedweller")).unwrap();
                    std::fs::write(fixture.repo.join(".codedweller/project-validation.json"), serde_json::to_vec(&serde_json::json!({
                "version": 1,
                "commands": [{ "id": "identity", "label": "Native identity",
                    "argv": ["whoami.exe", "/user"], "scope": "workspace", "mandatory": true,
                    "runWhen": [{"kind": "always"}] }],
            })).unwrap()).unwrap();
                    tokio::runtime::Runtime::new().unwrap().block_on(
                        crate::tool_loop::validate_project(
                            &fixture.paths,
                            &fixture.repo,
                            crate::tool_loop::ValidateProjectRequest {
                                changed_files: Vec::new(),
                                include_full_suite: true,
                                command_ids: Vec::new(),
                                capture_baseline: false,
                            },
                            &fixture.session,
                            None,
                        ),
                    )
                };
                let validation = concurrent_edit.then(validate);
                let service_still_running = !child.is_finished();
                std::thread::sleep(Duration::from_millis(250));
                cancel.store(true, Ordering::SeqCst);
                let output = child.join().unwrap();
                assert!(
                    started.unwrap().unwrap(),
                    "the real process must transfer durable background custody"
                );
                let output = output.unwrap();
                assert!(
                    output.stdout.contains("service-ready"),
                    "{mode:?}: {}",
                    output.stderr
                );
                assert!(
                    output.stdout.contains("service-live"),
                    "service must remain active through concurrent validation"
                );
                assert!(
                    concurrent_edit,
                    "{mode:?}: managed service blocked an authorized edit after handoff"
                );
                assert!(
                    service_still_running,
                    "{mode:?}: validation must finish while the service remains active"
                );
                let validation = validation.unwrap().unwrap();
                assert_eq!(validation["status"], "unsettled", "{mode:?}: {validation}");
                assert_eq!(validation["commands"][0]["exitCode"], 0, "{validation}");
                crate::worker_execution::background_writes::finish(&fixture.paths, &handle)
                    .unwrap();
                let settled = validate().unwrap();
                assert_eq!(settled["status"], "passed", "{mode:?}: {settled}");
                eprintln!("COMPAT BACKGROUND permission={permission} isolated={isolated} containment={mode:?}: service/edit/validation/cancel passed");
            }
        }
    }
}

fn compatibility_program(name: &str) -> PathBuf {
    crate::mcp::find_binary_matching(name, &crate::mcp::effective_path(), |path| {
        path.extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    })
    .unwrap_or_else(|| panic!("compatibility probe requires {name}"))
}

#[test]
#[ignore = "real assigned PowerShell/WSL2 execution in direct and isolated Main workspaces"]
fn selected_external_shells_use_assigned_host_execution() {
    use crate::execution_containment::IntegratedShell;
    for shell in [IntegratedShell::PowerShell, IntegratedShell::Wsl2] {
        for isolated in [false, true] {
            let fixture = fixture_with_policy(
                "selected-shell",
                &git_executable(),
                ContainmentMode::Host,
                isolated,
                "fafo",
            );
            let settings =
                crate::execution_containment::set_integrated_shell(&fixture.paths, shell, None)
                    .unwrap();
            let command = match shell {
                IntegratedShell::PowerShell => "Write-Output ('CWD:' + (Get-Location).Path); [System.IO.File]::WriteAllText((Join-Path (Get-Location) 'shell.txt'), 'powershell'); Write-Output 'shell-ok'",
                IntegratedShell::Wsl2 => "printf 'CWD:%s\\n' \"$PWD\"; printf wsl2 > shell.txt; printf 'shell-ok\\n'",
                _ => unreachable!(),
            };
            let (program, args) =
                crate::execution_shell::prepare(shell, None, &fixture.repo, command).unwrap();
            let hash = crate::flint::host::sha256_digest(&program)
                .unwrap()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            let result = super::spawn_assigned_external_program_with_lifecycle(
                &fixture.paths,
                &fixture.session,
                &FlintWorkerExecutionAuthority {
                    execution_settings_revision: Some(settings.revision),
                    route: WorkerExecutionRoute::ForegroundFlint,
                    permission_fingerprint: "a".repeat(64),
                    command_fingerprint: "b".repeat(64),
                    background_handle: None,
                    containment: ContainmentMode::Host,
                },
                program,
                &hash,
                args,
                fixture.repo.clone(),
                Vec::new(),
                Box::new(std::io::empty()),
                Some(Duration::from_secs(30)),
                None,
                None,
                None,
            )
            .unwrap();
            assert_eq!(
                result.exit_code,
                Some(0),
                "{shell:?} / isolated={isolated}: {result:?}"
            );
            assert!(result.stdout.contains("shell-ok"), "{result:?}");
            assert_eq!(
                result.execution_security.as_ref().unwrap()["tokenRestricted"],
                false
            );
            assert_eq!(
                std::fs::read_to_string(fixture.repo.join("shell.txt")).unwrap(),
                shell.runtime()
            );
            eprintln!(
                "V1 SHELL {shell:?} isolated={isolated}: actual host execution/write/output passed"
            );
        }
    }
}

#[test]
#[ignore = "actual WSL2 descendant cancellation; only the disposable owned sleep is inspected/cleaned"]
fn selected_wsl2_cancellation_reaps_linux_descendant() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    };
    let fixture = fixture("wsl-cancel", &git_executable(), ContainmentMode::Host);
    let settings = crate::execution_containment::set_integrated_shell(
        &fixture.paths,
        crate::execution_containment::IntegratedShell::Wsl2,
        None,
    )
    .unwrap();
    let script = "sleep 120 & child=$!; birth=$(awk '{print $22}' /proc/$child/stat); printf 'CDW_TEST_CHILD:%s:%s\\n' \"$child\" \"$birth\"; wait";
    let (program, args) = crate::execution_shell::prepare(
        crate::execution_containment::IntegratedShell::Wsl2,
        None,
        &fixture.repo,
        script,
    )
    .unwrap();
    let wsl = program.clone();
    let distro = args[1].clone();
    let digest = crate::flint::host::sha256_digest(&program)
        .unwrap()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel = cancelled.clone();
    let capture = Arc::new(Mutex::new(Vec::new()));
    let captured = capture.clone();
    let (tx, rx) = mpsc::channel();
    let sink: crate::agent_subprocess::OutputSink = Arc::new(move |stdout, bytes| {
        if stdout {
            let mut value = captured.lock().unwrap();
            value.extend_from_slice(bytes);
            let text = String::from_utf8_lossy(&value);
            if text.contains("CDW_TEST_CHILD:") && text.contains('\n') {
                let _ = tx.send(());
            }
        }
    });
    let paths = fixture.paths.clone();
    let owner = fixture.session.clone();
    let cwd = fixture.repo.clone();
    let runner = std::thread::spawn(move || {
        super::spawn_assigned_external_program_with_lifecycle(
            &paths,
            &owner,
            &FlintWorkerExecutionAuthority {
                execution_settings_revision: Some(settings.revision),
                route: WorkerExecutionRoute::ForegroundFlint,
                permission_fingerprint: "a".repeat(64),
                command_fingerprint: "b".repeat(64),
                background_handle: None,
                containment: ContainmentMode::Host,
            },
            program,
            &digest,
            args,
            cwd,
            Vec::new(),
            Box::new(std::io::empty()),
            Some(Duration::from_secs(30)),
            Some(Arc::new(move || cancel.load(Ordering::SeqCst))),
            Some(sink),
            None,
        )
    });
    let started = rx.recv_timeout(Duration::from_secs(20));
    cancelled.store(true, Ordering::SeqCst);
    let output = runner.join().unwrap().unwrap();
    started.unwrap();
    assert_eq!(output.exit_code, Some(137));
    let text = String::from_utf8(capture.lock().unwrap().clone()).unwrap();
    let identity = text
        .lines()
        .find_map(|line| line.strip_prefix("CDW_TEST_CHILD:"))
        .unwrap();
    let (pid, birth) = identity.split_once(':').unwrap();
    assert!(
        pid.chars().all(|value| value.is_ascii_digit())
            && birth.chars().all(|value| value.is_ascii_digit())
    );
    let mut inspect = std::process::Command::new(&wsl);
    crate::windows_spawn::mark_no_window(&mut inspect);
    let inspect = inspect
        .args([
            "--distribution",
            &distro,
            "--exec",
            "bash",
            "--noprofile",
            "--norc",
            "-c",
            "cat /proc/\"$1\"/stat 2>/dev/null || true",
            "cdw-inspect",
            pid,
        ])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&inspect.stdout);
    let fields: Vec<_> = stat.split_whitespace().collect();
    let alive = fields.get(21) == Some(&birth) && fields.get(2) != Some(&"Z");
    if alive {
        let mut cleanup = std::process::Command::new(&wsl);
        crate::windows_spawn::mark_no_window(&mut cleanup);
        let cleanup = cleanup.args(["--distribution", &distro, "--exec", "bash", "--noprofile", "--norc", "-c",
            "if [ \"$(awk '{print $22}' /proc/\"$1\"/stat 2>/dev/null)\" = \"$2\" ]; then kill -KILL \"$1\"; fi", "cdw-cleanup", pid, birth]).output().unwrap();
        assert!(cleanup.status.success());
    }
    assert!(
        !alive,
        "owned Linux child survived cancellation of the Windows WSL execution handle"
    );
}

#[test]
#[ignore = "native child fixture for contained IPC diagnostics"]
fn native_pipe_access_probe_child() {
    println!(
        "PIPE LOGON OWNER PROBE {:?}",
        crate::agent_subprocess::windows::probe_logon_default_owner_for_test()
    );
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, OPEN_EXISTING};
    use windows_sys::Win32::System::Pipes::CreateNamedPipeW;
    for mask in [0x80000000u32, 0x40000000, 0x40000, 0x80, 0x100, 0x40040080] {
        let name: Vec<u16> = format!(
            "\\\\.\\pipe\\cdw-v1-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        )
        .encode_utf16()
        .chain([0])
        .collect();
        unsafe {
            let server = CreateNamedPipeW(
                name.as_ptr(),
                3 | 0x40000 | 0x80000,
                0,
                1,
                4096,
                4096,
                0,
                std::ptr::null(),
            );
            assert_ne!(
                server,
                INVALID_HANDLE_VALUE,
                "CreateNamedPipeW failed: {}",
                GetLastError()
            );
            let mut descriptor = std::ptr::null_mut();
            let flags = DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION;
            let security = GetSecurityInfo(
                server,
                SE_KERNEL_OBJECT,
                flags,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut descriptor,
            );
            if security == 0 {
                let mut sddl = std::ptr::null_mut();
                let mut length = 0;
                if ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    descriptor,
                    1,
                    flags,
                    &mut sddl,
                    &mut length,
                ) != 0
                {
                    println!(
                        "PIPE ACL mask={mask:x}: {}",
                        String::from_utf16_lossy(std::slice::from_raw_parts(
                            sddl,
                            length.saturating_sub(1) as usize
                        ))
                    );
                    LocalFree(sddl.cast());
                }
                LocalFree(descriptor);
            } else {
                println!("PIPE ACL query error={security}");
            }
            let client = CreateFileW(
                name.as_ptr(),
                mask,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            let error = if client == INVALID_HANDLE_VALUE {
                GetLastError()
            } else {
                0
            };
            println!("PIPE ACCESS mask={mask:x} error={error}");
            if client != INVALID_HANDLE_VALUE {
                CloseHandle(client);
            }
            CloseHandle(server);
        }
    }

    // Contrast named-pipe defaults with anonymous pipes. The latter use the
    // restricted token's default DACL, whereas the former receive the
    // system's named-pipe default. Keep this as a diagnosis, not a fallback.
    unsafe {
        use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
        use windows_sys::Win32::System::Pipes::CreatePipe;
        let mut read = std::ptr::null_mut();
        let mut write = std::ptr::null_mut();
        let created = CreatePipe(&mut read, &mut write, std::ptr::null(), 0);
        let create_error = if created == 0 { GetLastError() } else { 0 };
        assert_ne!(
            created, 0,
            "restricted token could not create anonymous pipe: {create_error}"
        );
        if created != 0 {
            let source = b"ipc";
            let mut sent = 0u32;
            let wrote = WriteFile(
                write,
                source.as_ptr(),
                source.len() as u32,
                &mut sent,
                std::ptr::null_mut(),
            );
            let write_error = if wrote == 0 { GetLastError() } else { 0 };
            assert_ne!(
                wrote, 0,
                "restricted token could not write anonymous pipe: {write_error}"
            );
            let mut output = [0u8; 3];
            let mut received = 0u32;
            let read_ok = ReadFile(
                read,
                output.as_mut_ptr(),
                output.len() as u32,
                &mut received,
                std::ptr::null_mut(),
            );
            let read_error = if read_ok == 0 { GetLastError() } else { 0 };
            println!("PIPE ANONYMOUS create_error={create_error} write_error={write_error} read_error={read_error} sent={sent} received={received}");
            CloseHandle(read);
            CloseHandle(write);
            assert_eq!(
                (read_error, sent, received, output),
                (0, 3, 3, *b"ipc"),
                "anonymous pipe corrupted captured output"
            );
        } else {
            println!("PIPE ANONYMOUS create_error={create_error}");
        }
    }

    // Probe the documented narrow correction *on a pipe we own*, without
    // changing the sandbox token, any workspace ACL, or any unrelated pipe.
    // This proves whether the extra WRITE_RESTRICTED check can be satisfied
    // by a per-workspace ACE; it does not repair third-party libuv pipes.
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenRestrictedSids, TokenUser, SECURITY_ATTRIBUTES, TOKEN_GROUPS,
        TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = std::ptr::null_mut();
        assert_ne!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token),
            0
        );
        let sid_from = |kind| {
            let mut needed = 0;
            GetTokenInformation(token, kind, std::ptr::null_mut(), 0, &mut needed);
            assert!(needed > 0);
            let mut bytes = vec![0u8; needed as usize];
            assert_ne!(
                GetTokenInformation(token, kind, bytes.as_mut_ptr().cast(), needed, &mut needed),
                0
            );
            bytes
        };
        let restricted = sid_from(TokenRestrictedSids);
        let user = sid_from(TokenUser);
        let groups = &*(restricted.as_ptr().cast::<TOKEN_GROUPS>());
        assert!(groups.GroupCount >= 1);
        let user_sid = (*(user.as_ptr().cast::<TOKEN_USER>())).User.Sid;
        let workspace_sid = groups.Groups[0].Sid;
        let sid_string = |sid| {
            let mut result = std::ptr::null_mut();
            assert_ne!(ConvertSidToStringSidW(sid, &mut result), 0);
            let length = (0..).take_while(|&offset| *result.add(offset) != 0).count();
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(result, length));
            LocalFree(result.cast());
            text
        };
        let sddl = format!(
            "D:P(A;;GA;;;{})(A;;GA;;;{})",
            sid_string(user_sid),
            sid_string(workspace_sid)
        );
        let encoded: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
        let mut descriptor = std::ptr::null_mut();
        assert_ne!(
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                encoded.as_ptr(),
                1,
                &mut descriptor,
                std::ptr::null_mut()
            ),
            0,
            "workspace-pipe SDDL conversion failed: {}",
            GetLastError()
        );
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let pipe: Vec<u16> = format!(
            "\\\\.\\pipe\\cdw-narrow-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        )
        .encode_utf16()
        .chain([0])
        .collect();
        let server = CreateNamedPipeW(
            pipe.as_ptr(),
            3 | 0x40000 | 0x80000,
            0,
            1,
            4096,
            4096,
            0,
            &mut attributes,
        );
        let server_error = if server == INVALID_HANDLE_VALUE {
            GetLastError()
        } else {
            0
        };
        assert_ne!(
            server, INVALID_HANDLE_VALUE,
            "narrow pipe server failed: {server_error}"
        );
        let client = CreateFileW(
            pipe.as_ptr(),
            0x40040080,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        let client_error = if client == INVALID_HANDLE_VALUE {
            GetLastError()
        } else {
            0
        };
        println!("PIPE NARROW WORKSPACE ACCESS client_error={client_error}");
        if client != INVALID_HANDLE_VALUE {
            CloseHandle(client);
        }
        // Use a fresh server instance after the in-process client. Windows
        // otherwise returns ERROR_PIPE_BUSY (231), which is not an ACL denial.
        CloseHandle(server);
        let server = CreateNamedPipeW(
            pipe.as_ptr(),
            3 | 0x40000 | 0x80000,
            0,
            1,
            4096,
            4096,
            0,
            &mut attributes,
        );
        assert_ne!(
            server,
            INVALID_HANDLE_VALUE,
            "recreate scoped server failed: {}",
            GetLastError()
        );
        // A separate *restricted child process* inherits this workspace
        // identity, and must also be able to open the workspace-scoped pipe.
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        crate::windows_spawn::mark_no_window(&mut child);
        let child_result = std::env::current_exe()
            .unwrap()
            .with_extension("pipe-child-result.txt");
        let status = child
            .args([
                "--exact",
                "flint_host::flint_windows_release_smoke::native_pipe_workspace_client_child",
                "--ignored",
                "--nocapture",
            ])
            .env(
                "CDW_NARROW_PIPE_CLIENT",
                String::from_utf16_lossy(&pipe[..pipe.len() - 1]),
            )
            .env("CDW_NARROW_PIPE_CLIENT_RESULT", &child_result)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        let child_detail = std::fs::read_to_string(&child_result)
            .unwrap_or_else(|error| format!("missing child result: {error}"));
        println!("PIPE NARROW WORKSPACE CHILD status={status} detail={child_detail}");
        CloseHandle(server);
        LocalFree(descriptor.cast());
        CloseHandle(token);
        assert_eq!(
            client_error, 0,
            "workspace-scoped ACE did not permit libuv-style requested access"
        );
        assert!(status.success(), "a separate child in the same workspace could not connect to the workspace-scoped pipe: {child_detail}");
    }
}

#[test]
#[ignore = "native restricted workspace IPC child fixture; invoked only by parent diagnostic"]
fn native_pipe_workspace_client_child() {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, OPEN_EXISTING};
    let pipe = std::env::var("CDW_NARROW_PIPE_CLIENT")
        .expect("restricted pipe child requires a scoped fixture");
    let pipe: Vec<u16> = pipe.encode_utf16().chain([0]).collect();
    unsafe {
        let client = CreateFileW(
            pipe.as_ptr(),
            0x40040080,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        let error = if client == INVALID_HANDLE_VALUE {
            GetLastError()
        } else {
            0
        };
        if let Ok(path) = std::env::var("CDW_NARROW_PIPE_CLIENT_RESULT") {
            std::fs::write(path, format!("client access error {error}")).unwrap();
        }
        if client != INVALID_HANDLE_VALUE {
            CloseHandle(client);
        }
        assert_eq!(
            error, 0,
            "separate contained child cannot connect to workspace IPC"
        );
    }
}

#[test]
#[ignore = "actual dedicated-token named-pipe access and security-descriptor diagnosis"]
fn contained_native_pipe_access_diagnosis() {
    let fixture = fixture("native-ipc", &git_executable(), ContainmentMode::Contained);
    let probe = fixture.repo.join("ipc-probe.exe");
    std::fs::copy(std::env::current_exe().unwrap(), &probe).unwrap();
    let output = execute(
        &fixture,
        &probe,
        &[
            "--exact",
            "flint_host::flint_windows_release_smoke::native_pipe_access_probe_child",
            "--ignored",
            "--nocapture",
        ],
        ContainmentMode::Contained,
        Duration::from_secs(30),
    );
    eprintln!("COMPAT IPC NATIVE {}", output.stdout);
    assert!(output.stdout.contains("PIPE ACCESS"));
}

#[test]
#[ignore = "actual account ACL privacy, shared metadata lease lifetime and exact cleanup"]
fn ancestor_metadata_lease_does_not_expose_private_contents() {
    let fixture = fixture(
        "metadata-privacy",
        &git_executable(),
        ContainmentMode::Contained,
    );
    let sibling = fixture._temp.path().join("private-sibling.txt");
    std::fs::write(&sibling, "private-fixture-content").unwrap();
    let before = crate::sandbox_account::named_security_info(fixture._temp.path()).unwrap();
    let first = crate::worker_execution::prepare_worker_execution_launch(
        &fixture.paths,
        &fixture.session,
        WorkerExecutionRoute::ForegroundFlint,
        &"a".repeat(64),
        &"b".repeat(64),
    )
    .unwrap()
    .unwrap();
    let second = crate::worker_execution::prepare_worker_execution_launch(
        &fixture.paths,
        &fixture.session,
        WorkerExecutionRoute::ForegroundFlint,
        &"a".repeat(64),
        &"b".repeat(64),
    )
    .unwrap()
    .unwrap();
    let dedicated = super::provision_dedicated_user_for_launch(
        &fixture.paths,
        &fixture.session,
        &first.owner_id,
        first.owner_revision,
    )
    .unwrap()
    .unwrap();
    let parent = crate::paths::strip_windows_verbatim_prefix(fixture._temp.path().to_path_buf())
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        crate::agent_subprocess::windows::sandbox_metadata_visibility(
            &dedicated,
            &[parent.clone()]
        )
        .unwrap(),
        [false]
    );
    let mut one = crate::sandbox_account::ancestor_metadata::Guard::acquire(
        &fixture.paths,
        &first.owner_id,
        &dedicated,
        &[fixture.repo.clone()],
    )
    .unwrap();
    let mut two = crate::sandbox_account::ancestor_metadata::Guard::acquire(
        &fixture.paths,
        &second.owner_id,
        &dedicated,
        &[fixture.repo.clone()],
    )
    .unwrap();
    assert_eq!(
        crate::agent_subprocess::windows::sandbox_metadata_visibility(
            &dedicated,
            &[parent.clone()]
        )
        .unwrap(),
        [true]
    );
    assert_eq!(
        crate::agent_subprocess::windows::sandbox_private_content_probe(
            &dedicated,
            fixture._temp.path(),
            &sibling
        )
        .unwrap(),
        (false, false)
    );
    one.close().unwrap();
    assert_eq!(
        crate::agent_subprocess::windows::sandbox_metadata_visibility(
            &dedicated,
            &[parent.clone()]
        )
        .unwrap(),
        [true]
    );
    two.close().unwrap();
    assert_eq!(
        crate::agent_subprocess::windows::sandbox_metadata_visibility(&dedicated, &[parent])
            .unwrap(),
        [false]
    );
    assert_eq!(
        crate::sandbox_account::named_security_info(fixture._temp.path()).unwrap(),
        before,
        "cleanup must restore the exact target ACL without rewriting other ACEs"
    );
    for owner in [first, second] {
        crate::worker_execution::finalize_execution_owner(
            &fixture.paths,
            &owner.owner_id,
            owner.owner_revision,
            crate::worker_execution::ExecutionFinalizationKind::CancelledBeforeLaunch,
            "metadata-only probe never created a target process",
        )
        .unwrap();
    }
}

#[test]
#[ignore = "real contained workspace-owned executable and managed Main Git proof"]
fn contained_workspace_program_and_managed_main_git() {
    let git = git_executable();
    for permission in ["fafo", "ask"] {
        let fixture = fixture_with_policy(
            "managed-git",
            &git,
            ContainmentMode::Contained,
            true,
            permission,
        );
        std::fs::remove_file(
            crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                &fixture.paths.data_root,
            ),
        )
        .unwrap();
        let program = fixture.repo.join("identity.exe");
        std::fs::copy(
            PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/whoami.exe"),
            &program,
        )
        .unwrap();
        execute(
            &fixture,
            &program,
            &["/user"],
            ContainmentMode::Contained,
            Duration::from_secs(30),
        );
        std::fs::remove_file(program).unwrap();
        std::fs::write(fixture.repo.join("isolated-proof.txt"), "managed-checkout").unwrap();
        execute(
            &fixture,
            &git,
            &["add", "isolated-proof.txt"],
            ContainmentMode::Contained,
            Duration::from_secs(30),
        );
        execute(
            &fixture,
            &git,
            &[
                "-c",
                "user.name=Probe",
                "-c",
                "user.email=probe@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "isolated-proof",
            ],
            ContainmentMode::Contained,
            Duration::from_secs(30),
        );
        let status = execute(
            &fixture,
            &git,
            &["status", "--porcelain=v1"],
            ContainmentMode::Contained,
            Duration::from_secs(30),
        );
        assert!(status.stdout.trim().is_empty(), "{}", status.stdout);
        assert!(
            !fixture
                ._temp
                .path()
                .join("repo/isolated-proof.txt")
                .exists(),
            "isolated Git must not write source files in the real project"
        );
        let identity = crate::worker_execution::load_worker_containment_identity(
            &fixture.paths,
            &fixture.session,
        )
        .unwrap()
        .unwrap();
        assert!(
            identity.private_git_metadata.is_none(),
            "temporary Git authority must be released"
        );
    }
}

#[test]
#[ignore = "v1 release gate: real contained child stdout/stderr capture must work without weakening workspace containment"]
fn contained_child_stdio_capture_v1_gate() {
    let fixture = fixture("child-stdio", &git_executable(), ContainmentMode::Contained);
    std::fs::remove_file(
        crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
            &fixture.paths.data_root,
        ),
    )
    .unwrap();
    std::fs::write(fixture.repo.join("stdio-probe.ts"), r#"
import {dlopen, FFIType, ptr} from 'bun:ffi';
const kernel = dlopen('kernel32.dll', {
  CreateNamedPipeW: {args:[FFIType.ptr,FFIType.u32,FFIType.u32,FFIType.u32,FFIType.u32,FFIType.u32,FFIType.u32,FFIType.ptr], returns:FFIType.ptr},
  CreateFileW: {args:[FFIType.ptr,FFIType.u32,FFIType.u32,FFIType.ptr,FFIType.u32,FFIType.u32,FFIType.ptr], returns:FFIType.ptr},
  GetLastError: {args:[],returns:FFIType.u32}, CloseHandle:{args:[FFIType.ptr],returns:FFIType.bool},
});
const name = Buffer.from('\\\\.\\pipe\\cdw-compat-' + process.pid + '-' + Date.now() + '\0', 'utf16le');
const server = kernel.symbols.CreateNamedPipeW(ptr(name), 0x40000 | 0x80000 | 1, 0, 1, 65536, 65536, 0, null);
const serverError = kernel.symbols.GetLastError();
const client = kernel.symbols.CreateFileW(ptr(name), 0x40000000 | 0x80 | 0x40000, 0, null, 3, 0, null);
const clientError = kernel.symbols.GetLastError();
console.log(JSON.stringify({stage:'native_stdio_pipe',server:Number(server),serverError,client:Number(client),clientError}));
kernel.symbols.CloseHandle(client); kernel.symbols.CloseHandle(server);
for (const sync of [true,false]) for (const stdio of ['ignore','pipe']) {
  try {
    const options = {stdin:'ignore',stdout:stdio,stderr:stdio};
    if(sync) { const child=Bun.spawnSync([process.execPath,'--version'],options); console.log(JSON.stringify({sync,stdio,exit:child.exitCode})); }
    else { const child=Bun.spawn([process.execPath,'--version'],options); if(stdio==='pipe') await Promise.all([new Response(child.stdout).text(),new Response(child.stderr).text()]); console.log(JSON.stringify({sync,stdio,exit:await child.exited})); }
  } catch(error) { console.log(JSON.stringify({sync,stdio,error:error.code,syscall:error.syscall})); }
}
console.log('stdio-probe-complete');
"#).unwrap();
    let bun = compatibility_program("bun");
    let output = execute(
        &fixture,
        &bun,
        &["stdio-probe.ts"],
        ContainmentMode::Contained,
        Duration::from_secs(30),
    );
    assert!(output.stdout.contains("stdio-probe-complete"));
    eprintln!("COMPAT CHILD STDIO {}", output.stdout);
    // This is a release assertion, not just a diagnostic printout. Prior to
    // the IPC fix both pipe variants reported EPERM/uv_spawn while the test
    // incorrectly passed because the fixture printed its completion marker.
    assert!(
        output.stdout.contains("\"clientError\":0"),
        "restricted native pipe client cannot reconnect with requested write/DACL access: {}",
        output.stdout
    );
    for sync in [true, false] {
        let expected = format!("\"sync\":{sync},\"stdio\":\"pipe\",\"exit\":0");
        assert!(
            output.stdout.contains(&expected),
            "contained child output capture did not succeed (expected {expected}): {}",
            output.stdout
        );
    }
}

#[test]
#[ignore = "requires CODE_DWELLER_TEST_RUST_TOOLCHAIN naming an installed nondefault Rust toolchain"]
fn contained_rustup_environment_override_selects_requested_version() {
    let selected = std::env::var("CODE_DWELLER_TEST_RUST_TOOLCHAIN").unwrap();
    let fixture = fixture(
        "rust-version",
        &git_executable(),
        ContainmentMode::Contained,
    );
    std::fs::remove_file(
        crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
            &fixture.paths.data_root,
        ),
    )
    .unwrap();
    let mut reference = std::process::Command::new(compatibility_program("rustup"));
    crate::windows_spawn::mark_no_window(&mut reference);
    let reference = reference
        .args(["run", &selected, "cargo", "--version"])
        .output()
        .unwrap();
    assert!(reference.status.success());
    let manifest_host =
        super::CodeDwellerFlintHost::headless_for_test(fixture.paths.clone(), None, None);
    crate::flint::manifest::CapabilityManifest::initialize(
        &fixture.paths.config,
        &[(
            "cargo".into(),
            compatibility_program("cargo"),
            "compatibility".into(),
        )],
        &crate::flint::io_for_host(&manifest_host),
    )
    .unwrap();
    let host = super::CodeDwellerFlintHost::headless_for_test(
        fixture.paths.clone(),
        Some(fixture.session.clone()),
        Some(FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
            route: WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: "a".repeat(64),
            command_fingerprint: "b".repeat(64),
            background_handle: None,
            containment: ContainmentMode::Contained,
        }),
    );
    let operand = format!("+{selected}");
    let mut ordinary_args = vec![operand.clone(), "--version".into()];
    crate::sandbox_account::apply_sandbox_shared_toolchain_env(
        &fixture.paths.data_root,
        &fixture.repo,
        &compatibility_program("bun"),
        &mut ordinary_args,
        Vec::new(),
    )
    .unwrap();
    assert_eq!(
        ordinary_args,
        vec![operand, "--version".to_string()],
        "ordinary native operands must not be consumed as Rustup selectors"
    );
    let mut empty_selector = vec!["+".to_string(), "--version".into()];
    let refused = crate::sandbox_account::apply_sandbox_shared_toolchain_env(
        &fixture.paths.data_root,
        &fixture.repo,
        &compatibility_program("cargo"),
        &mut empty_selector,
        Vec::new(),
    );
    assert!(refused.unwrap_err().contains("must not be empty"));
    assert_eq!(
        empty_selector[0], "+",
        "a rejected selector must leave the authorized argv intact"
    );
    let outputs = [
        format!("RUSTUP_TOOLCHAIN='{selected}' cargo --version"),
        format!("RUSTUP_TOOLCHAIN=stable cargo +{selected} --version"),
    ]
    .map(|command| {
        let output = crate::flint::execute_with_deadline(
            &command,
            &fixture.repo,
            &fixture.paths.config,
            &[],
            &host,
            None,
            Some(Duration::from_secs(30)),
        );
        (command, output)
    });
    crate::sandbox_account::release_test_shared_toolchain_path(
        &fixture.paths.data_root,
        &fixture.paths.config.join("flint-bin"),
    )
    .unwrap();
    for (command, output) in outputs {
        let output = output.unwrap();
        assert_eq!(output.shell_exit_code, 0, "{command}: {}", output.stderr);
        assert_eq!(
            output.stdout.trim(),
            String::from_utf8_lossy(&reference.stdout).trim(),
            "{command}"
        );
    }
}

#[test]
#[ignore = "requires installed CODE_DWELLER_TEST_RUST_TOOLCHAIN and no inherited RUSTUP_TOOLCHAIN"]
fn contained_standard_project_toolchain_files_select_installed_version() {
    assert!(
        std::env::var_os("RUSTUP_TOOLCHAIN").is_none(),
        "run without an inherited override to exercise project selection"
    );
    let selected = std::env::var("CODE_DWELLER_TEST_RUST_TOOLCHAIN").unwrap();
    let fixture = fixture(
        "project-rust-version",
        &git_executable(),
        ContainmentMode::Contained,
    );
    std::fs::remove_file(
        crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
            &fixture.paths.data_root,
        ),
    )
    .unwrap();
    let manifest_host =
        super::CodeDwellerFlintHost::headless_for_test(fixture.paths.clone(), None, None);
    crate::flint::manifest::CapabilityManifest::initialize(
        &fixture.paths.config,
        &["cargo", "rustc"].map(|name| {
            (
                name.into(),
                compatibility_program(name),
                "project version probe".into(),
            )
        }),
        &crate::flint::io_for_host(&manifest_host),
    )
    .unwrap();
    let host = super::CodeDwellerFlintHost::headless_for_test(
        fixture.paths.clone(),
        Some(fixture.session.clone()),
        Some(FlintWorkerExecutionAuthority {
            execution_settings_revision: None,
            route: WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: "a".repeat(64),
            command_fingerprint: "b".repeat(64),
            background_handle: None,
            containment: ContainmentMode::Contained,
        }),
    );
    let nested = fixture.repo.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let mut results = Vec::new();
    for (name, contents) in [
        (
            "rust-toolchain.toml",
            format!("[toolchain]\nchannel = \"{selected}\"\nprofile = \"minimal\"\n"),
        ),
        ("rust-toolchain", format!("{selected}\n")),
    ] {
        std::fs::write(fixture.repo.join(name), contents).unwrap();
        for program in ["cargo", "rustc"] {
            let mut reference = std::process::Command::new(compatibility_program("rustup"));
            crate::windows_spawn::mark_no_window(&mut reference);
            let reference = reference
                .args(["run", &selected, program, "--version"])
                .output()
                .unwrap();
            assert!(reference.status.success());
            for cwd in [&fixture.repo, &nested] {
                let result = crate::flint::execute_with_deadline(
                    &format!("{program} --version"),
                    cwd,
                    &fixture.paths.config,
                    &[],
                    &host,
                    None,
                    Some(Duration::from_secs(30)),
                );
                results.push((
                    format!("{name} / {program} / nested={}", cwd == &nested),
                    reference.stdout.clone(),
                    result,
                ));
            }
        }
        std::fs::remove_file(fixture.repo.join(name)).unwrap();
    }
    crate::sandbox_account::release_test_shared_toolchain_path(
        &fixture.paths.data_root,
        &fixture.paths.config.join("flint-bin"),
    )
    .unwrap();
    for (case, expected, result) in results {
        let result = result.unwrap();
        assert_eq!(result.shell_exit_code, 0, "{case}: {}", result.stderr);
        assert_eq!(
            result.stdout.trim(),
            String::from_utf8_lossy(&expected).trim(),
            "{case}"
        );
    }
}

#[test]
#[ignore = "real Windows Git/Bun/Cargo workflows across all eight Main security configurations"]
fn authorized_development_workflow_matrix() {
    let git = git_executable();
    let bun = compatibility_program("bun");
    let cargo = compatibility_program("cargo");
    let mut failures = Vec::new();
    for permission in ["fafo", "ask"] {
        for mode in [ContainmentMode::Host, ContainmentMode::Contained] {
            for isolated in [false, true] {
                let fixture =
                    fixture_with_policy("compatibility", &git, mode, isolated, permission);
                crate::execution_containment::set_enabled(
                    &fixture.paths,
                    mode == ContainmentMode::Contained,
                )
                .unwrap();
                if mode == ContainmentMode::Contained {
                    std::fs::remove_file(
                        crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                            &fixture.paths.data_root,
                        ),
                    )
                    .unwrap();
                }
                let manifest_host = super::CodeDwellerFlintHost::headless_for_test(
                    fixture.paths.clone(),
                    None,
                    None,
                );
                crate::flint::manifest::CapabilityManifest::initialize(
                    &fixture.paths.config,
                    &[
                        ("git".into(), git.clone(), "compatibility".into()),
                        ("bun".into(), bun.clone(), "compatibility".into()),
                        ("cargo".into(), cargo.clone(), "compatibility".into()),
                    ],
                    &crate::flint::io_for_host(&manifest_host),
                )
                .unwrap();
                std::fs::create_dir_all(fixture.repo.join("src")).unwrap();
                std::fs::write(
                    fixture.repo.join("Cargo.toml"),
                    "[package]\nname='compatibility_probe'\nversion='0.1.0'\nedition='2021'\n",
                )
                .unwrap();
                std::fs::write(
                    fixture.repo.join("src/lib.rs"),
                    "#[test] fn linked_test_runs() { assert_eq!(2 + 2, 4); }\n",
                )
                .unwrap();
                std::fs::write(
                    fixture.repo.join("package.json"),
                    r#"{"name":"compatibility-probe","scripts":{"verify":"bun child.ts"}}"#,
                )
                .unwrap();
                std::fs::write(fixture.repo.join("child.ts"), r#"
const child = Bun.spawnSync([process.execPath, '--eval', "console.log('child-ok')"]);
if (child.exitCode !== 0 || !new TextDecoder().decode(child.stdout).includes('child-ok')) throw new Error('child failed');
console.log('script-ok');
"#).unwrap();
                let authority = FlintWorkerExecutionAuthority {
                    execution_settings_revision: None,
                    route: WorkerExecutionRoute::ForegroundFlint,
                    permission_fingerprint: "a".repeat(64),
                    command_fingerprint: "b".repeat(64),
                    background_handle: None,
                    containment: mode,
                };
                let builtin_host = super::CodeDwellerFlintHost::bound_workspace_host_for_test(
                    fixture.paths.clone(),
                    &fixture.session,
                    fixture.repo.clone(),
                    Vec::new(),
                    Vec::new(),
                );
                crate::flint::execute_with_deadline(
                    "printf readable > result.txt",
                    &fixture.repo,
                    &fixture.paths.config,
                    &[],
                    &builtin_host,
                    None,
                    Some(Duration::from_secs(10)),
                )
                .unwrap();
                let host = super::CodeDwellerFlintHost::headless_for_test(
                    fixture.paths.clone(),
                    Some(fixture.session.clone()),
                    Some(authority),
                );
                for command in [
                    "printf 'alpha\\nbeta\\n' | grep beta && cat result.txt",
                    "git add -- README.md && git -c user.name=Probe -c user.email=probe@example.invalid -c commit.gpgsign=false commit --allow-empty -m probe && git status --porcelain=v1",
                    "bun run verify",
                    "bun build child.ts --target bun --outdir dist",
                    "cargo test --offline",
                ] {
                    let output = match crate::flint::execute_with_deadline(command, &fixture.repo, &fixture.paths.config,
                        &[], &host, None, Some(Duration::from_secs(75))) {
                        Ok(output) if output.shell_exit_code == 0 => output,
                        result => {
                            let detail = match result { Ok(output) => output.stderr, Err(error) => error.message };
                            failures.push(format!("{permission}/{mode:?}/isolated={isolated}: {command}: {detail}"));
                            eprintln!("COMPAT FAIL {}", failures.last().unwrap());
                            continue;
                        }
                    };
                    for event in &output.execution_result.evidence {
                        if let Some(security) = event.execution_security.as_ref().filter(|security| security.get("tokenRestricted").is_some()) {
                            assert_eq!(security["tokenRestricted"], mode == ContainmentMode::Contained);
                            assert_eq!(security["preResumeAuthorityCheck"], true);
                        }
                    }
                    eprintln!("COMPAT PASS {permission}/{mode:?}/isolated={isolated}: {command}");
                }
                assert!(fixture.repo.join("dist/child.js").is_file());
                assert_eq!(
                    std::fs::read_to_string(fixture.repo.join("result.txt")).unwrap(),
                    "readable"
                );
                if mode == ContainmentMode::Contained {
                    crate::sandbox_account::release_test_shared_toolchain_path(
                        &fixture.paths.data_root,
                        &fixture.paths.config.join("flint-bin"),
                    )
                    .unwrap();
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
#[ignore = "bounded live server and workspace-lock diagnosis; records the unresolved concurrent-edit limitation"]
fn development_server_workspace_lease_diagnosis() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    for mode in [ContainmentMode::Host, ContainmentMode::Contained] {
        let fixture = fixture("server-compatibility", &git_executable(), mode);
        if mode == ContainmentMode::Contained {
            std::fs::remove_file(
                crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                    &fixture.paths.data_root,
                ),
            )
            .unwrap();
        }
        std::fs::write(fixture.repo.join("server.ts"), "const s = Bun.serve({hostname:'127.0.0.1',port:0,fetch(){return new Response('service-ok')}}); console.log('READY:' + s.port);\n").unwrap();
        let bun = compatibility_program("bun");
        let sha = executable_sha256(&bun);
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel = cancelled.clone();
        let (sender, receiver) = mpsc::channel();
        let sink: crate::agent_subprocess::OutputSink = Arc::new(move |stdout, bytes| {
            if stdout {
                let _ = sender.send(String::from_utf8_lossy(bytes).into_owned());
            }
        });
        let paths = fixture.paths.clone();
        let session = fixture.session.clone();
        let cwd = fixture.repo.clone();
        let worker = std::thread::spawn(move || {
            super::spawn_assigned_external_program(
                &paths,
                &session,
                &FlintWorkerExecutionAuthority {
                    execution_settings_revision: None,
                    route: WorkerExecutionRoute::BackgroundFlint,
                    permission_fingerprint: "c".repeat(64),
                    command_fingerprint: "d".repeat(64),
                    background_handle: None,
                    containment: mode,
                },
                bun,
                &sha,
                vec!["server.ts".into()],
                cwd,
                Vec::new(),
                Box::new(std::io::empty()),
                Some(Duration::from_secs(20)),
                Some(Arc::new(move || cancel.load(Ordering::SeqCst))),
                Some(sink),
            )
        });
        let mut text = String::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !text.contains('\n') && std::time::Instant::now() < deadline {
            if let Ok(chunk) = receiver.recv_timeout(Duration::from_millis(100)) {
                text.push_str(&chunk);
            }
        }
        let port = text
            .trim()
            .strip_prefix("READY:")
            .and_then(|port| port.parse::<u16>().ok());
        let response = port.map(|port| {
            use std::io::{Read, Write};
            let mut socket = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            socket
                .write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .unwrap();
            let mut response = String::new();
            socket.read_to_string(&mut response).unwrap();
            response
        });
        let domain =
            crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
                &fixture.paths,
                &fixture.session,
            )
            .unwrap()
            .unwrap();
        let started = std::time::Instant::now();
        let lease =
            crate::worker_workspace::acquire_workspace_mutation_lease_for_domain_with_cancel(
                &domain,
                Some(Arc::new(move || {
                    started.elapsed() >= Duration::from_millis(300)
                })),
            );
        let blocked = lease.is_err();
        drop(lease);
        cancelled.store(true, Ordering::SeqCst);
        let output = worker.join().unwrap().unwrap();
        assert!(port.is_some(), "server did not become ready: {output:?}");
        assert!(response.unwrap().contains("service-ok"));
        assert!(
            blocked,
            "update this diagnosis when concurrent workspace edits are supported"
        );
        assert!(
            std::net::TcpStream::connect(("127.0.0.1", port.unwrap())).is_err(),
            "owned service must stop on cancellation"
        );
        eprintln!("COMPAT LIMIT {mode:?}: service responds and cancels; workspace edits wait for service termination");
    }
}
