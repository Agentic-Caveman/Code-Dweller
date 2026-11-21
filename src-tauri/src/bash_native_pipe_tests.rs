#[test]
#[ignore = "ordinary Bash command substitution through the real contained route; optional diagnostic DLL"]
fn contained_bash_command_substitution_native_diagnosis() {
    let bash = PathBuf::from("C:/Program Files/Git/bin/bash.exe");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut failures = Vec::new();
    for (mode, case) in [
        ("unwrapped", "all"),
        ("trace", "all"),
        ("native", "version"),
        ("native", "repo"),
        ("native", "builtin"),
        ("native", "direct"),
        ("native", "exec-git"),
    ] {
        let fixture = fixture("bash-native", &git_executable(), ContainmentMode::Contained);
        std::fs::remove_file(
            crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                &fixture.paths.data_root,
            ),
        )
        .unwrap();
        std::fs::write(
            fixture.repo.join("bash-pipe-probe.sh"),
            r#"
set +e
if [ "$1" = direct ]; then echo DIRECT hello; exit 0; fi
if [ "$1" = exec-git ]; then exec git --version; fi
if [ "$1" = all ] || [ "$1" = version ]; then
version=$(git --version)
printf 'CASE version code=%s value=%s\n' "$?" "$version"
fi
if [ "$1" = all ] || [ "$1" = repo ]; then
repo=$(git rev-parse --show-toplevel)
printf 'CASE repo code=%s value=%s\n' "$?" "$repo"
fi
if [ "$1" = all ] || [ "$1" = builtin ]; then
output=$(echo hello)
printf 'CASE builtin code=%s value=%s\n' "$?" "$output"
fi
echo bash-probe-complete
"#,
        )
        .unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if mode == "unwrapped" {
                execute(
                    &fixture,
                    &bash,
                    &["--noprofile", "--norc", "bash-pipe-probe.sh", case],
                    ContainmentMode::Contained,
                    Duration::from_secs(30),
                )
            } else {
                let (driver, dll, _) =
                    pipe_shim_stage_artifacts_without_reconciliation(&fixture, source);
                std::fs::write(fixture.repo.join("pipe-poc-mode.txt"), mode).unwrap();
                let command = format!(
                    "\"{}\" --noprofile --norc bash-pipe-probe.sh {case}",
                    bash.display()
                );
                execute(
                    &fixture,
                    &driver,
                    &[dll.to_str().unwrap(), &command],
                    ContainmentMode::Contained,
                    Duration::from_secs(30),
                )
            }
        }));
        let output = match result {
            Ok(output) => output,
            Err(_) => {
                eprintln!(
                    "BASH PIPE MODE={mode} case={case} failed before completion (details above)"
                );
                if mode == "native" {
                    failures.push(format!("native {case}"));
                }
                continue;
            }
        };
        eprintln!(
            "BASH PIPE MODE={mode} case={case}\nSTDOUT={}\nSTDERR={}",
            output.stdout, output.stderr
        );
        if case == "direct" {
            assert!(output.stdout.contains("DIRECT hello"));
            continue;
        }
        if case == "exec-git" {
            assert!(output.stdout.contains("git version"));
            continue;
        }
        assert!(output.stdout.contains("bash-probe-complete"));
        if mode == "native" {
            let marker = match case {
                "version" => "CASE version code=0 value=git version",
                "repo" => "CASE repo code=0 value=/",
                _ => "CASE builtin code=0 value=hello",
            };
            if !output.stdout.contains(marker) {
                failures.push(marker.to_owned());
            }
        }
    }
    assert!(
        failures.is_empty(),
        "native creation repair must fix ordinary command substitution: {failures:?}"
    );
}

fn pipe_shim_stage_artifacts_without_reconciliation(
    fixture: &Fixture,
    source: &Path,
) -> (PathBuf, PathBuf, PathBuf) {
    let artifact = source.join("src-tauri/target/pipe-compatibility-poc");
    let driver = fixture.repo.join("pipe-compat-probe.exe");
    let dll = fixture.repo.join("pipe-compat.dll");
    let script = fixture.repo.join("stdio-poc.mjs");
    std::fs::copy(artifact.join("pipe-compat-probe.exe"), &driver).unwrap();
    std::fs::copy(artifact.join("pipe-compat.dll"), &dll).unwrap();
    std::fs::copy(
        source.join("docs/diagnostics/pipe-compatibility-poc/stdio-poc.mjs"),
        &script,
    )
    .unwrap();
    (driver, dll, script)
}

#[test]
#[ignore = "native creation shim must keep another contained workspace denied"]
fn contained_native_pipe_shim_cross_workspace_denial() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let a = fixture(
        "native-pipe-a",
        &git_executable(),
        ContainmentMode::Contained,
    );
    let b = fixture(
        "native-pipe-b",
        &git_executable(),
        ContainmentMode::Contained,
    );
    let (driver, dll, _) = pipe_shim_stage_artifacts_without_reconciliation(&a, source);
    let probe_a = a.repo.join("native-server.exe");
    let probe_b = b.repo.join("native-client.exe");
    std::fs::copy(std::env::current_exe().unwrap(), &probe_a).unwrap();
    std::fs::copy(std::env::current_exe().unwrap(), &probe_b).unwrap();
    let name = format!(r"\\.\pipe\cdw-native-{}", uuid::Uuid::new_v4());
    std::fs::write(a.repo.join("native-pipe.txt"), &name).unwrap();
    std::fs::write(b.repo.join("pipe-acl-b-config.txt"), &name).unwrap();
    std::fs::write(a.repo.join("pipe-poc-mode.txt"), "native-quiet").unwrap();
    let command = format!("\"{}\" --exact flint_host::flint_windows_release_smoke::native_pipe_shim_server_child --ignored --nocapture", probe_a.display());
    std::thread::scope(|scope| {
        let server = scope.spawn(|| {
            execute(
                &a,
                &driver,
                &[dll.to_str().unwrap(), &command],
                ContainmentMode::Contained,
                Duration::from_secs(45),
            )
        });
        let ready = a.repo.join("native-pipe-ready");
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !ready.is_file() && !server.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let client = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert!(ready.is_file(), "native server was not ready");
            execute(&b, &probe_b, &["--exact", "flint_host::flint_windows_release_smoke::contained_pipe_dacl_repair_workspace_b_client", "--ignored", "--nocapture"], ContainmentMode::Contained, Duration::from_secs(30))
        }));
        let _ = std::fs::write(a.repo.join("native-pipe-release"), "release");
        let a_output = server.join().unwrap();
        let b_output = client.unwrap();
        assert!(b_output.stdout.contains("PIPE B DENIED error=5"));
        assert_ne!(
            a_output.execution_security.as_ref().unwrap()["workspaceCapabilitySid"],
            b_output.execution_security.as_ref().unwrap()["workspaceCapabilitySid"]
        );
        eprintln!("NATIVE PIPE same_execution=allowed other_workspace=denied_5");
    });
}

#[test]
#[ignore = "native-shim server fixture, invoked only under the diagnostic wrapper"]
fn native_pipe_shim_server_child() {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{CreateFileW, OPEN_EXISTING},
        System::Pipes::CreateNamedPipeW,
    };
    let name = std::fs::read_to_string("native-pipe.txt").unwrap();
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    unsafe {
        let server = CreateNamedPipeW(
            name.as_ptr(),
            3 | 0x40000 | 0x80000,
            8,
            2,
            4096,
            4096,
            0,
            std::ptr::null(),
        );
        assert_ne!(
            server,
            INVALID_HANDLE_VALUE,
            "native server create error {}",
            GetLastError()
        );
        let client = CreateFileW(
            name.as_ptr(),
            0x40100080,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        assert_ne!(
            client,
            INVALID_HANDLE_VALUE,
            "MSYS exact client access denied {}",
            GetLastError()
        );
        let next = CreateNamedPipeW(
            name.as_ptr(),
            3 | 0x40000,
            8,
            2,
            4096,
            4096,
            0,
            std::ptr::null(),
        );
        assert_ne!(next, INVALID_HANDLE_VALUE);
        CloseHandle(client);
        CloseHandle(server);
        std::fs::write("native-pipe-ready", "ready").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(35);
        while !Path::new("native-pipe-release").is_file() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        CloseHandle(next);
        assert!(Path::new("native-pipe-release").is_file());
    }
}
