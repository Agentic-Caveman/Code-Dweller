fn section_git_env(fixture: &Fixture) -> Vec<(String, String)> {
    let safe_root = crate::runtime_facade::git_safe_directory_root(&fixture.repo)
        .expect("resolve the disposable repository safe.directory root");
    crate::runtime_facade::apply_git_compat_env(Vec::new(), &safe_root)
        .expect("apply the production Git compatibility environment")
}

fn git_msys_dll() -> &'static Path {
    Path::new(r"C:\Program Files\Git\usr\bin\msys-2.0.dll")
}

fn installed_runtime_root() -> String {
    crate::msys_compat::installed_runtime_root(git_msys_dll())
        .expect("derive the installed MSYS runtime namespace")
}

fn installed_runtime_native_root() -> String {
    crate::msys_compat::installed_runtime_native_root(git_msys_dll())
        .expect("derive the installed MSYS runtime namespace")
}

#[cfg(feature = "msys-compat-shim")]
fn installed_runtime_shared_id() -> String {
    crate::msys_compat::installed_runtime_shared_id(git_msys_dll())
        .expect("read the installed MSYS runtime shared id")
}

fn section_script(fixture: &Fixture) {
    std::fs::write(
        fixture.repo.join("section-probe.sh"),
        r#"
set -eu
output=$(echo hello)
test "$output" = hello
echo SECTION_CASE_echo_pass
version=$(git --version)
case "$version" in 'git version '*) ;; *) exit 11 ;; esac
echo SECTION_CASE_git_pass
repo=$(git rev-parse --show-toplevel)
test -n "$repo"
printf 'SECTION_REPO=%s\n' "$repo"
echo SECTION_CASE_repo_pass
output=$(value=$(echo nested); echo "$value")
test "$output" = nested
echo SECTION_CASE_nested_pass
"#,
    )
    .unwrap();
}

#[test]
#[ignore = "real contained ordinary Bash workflows with diagnostic section creation repair"]
fn contained_msys_section_command_substitution() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let fixture = fixture(
        "msys-section",
        &git_executable(),
        ContainmentMode::Contained,
    );
    std::fs::remove_file(
        crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
            &fixture.paths.data_root,
        ),
    )
    .unwrap();
    let (driver, dll, _) = pipe_shim_stage_artifacts_without_reconciliation(&fixture, source);
    std::fs::write(fixture.repo.join("pipe-poc-mode.txt"), "sections").unwrap();
    section_script(&fixture);
    let command = r#""C:\Program Files\Git\bin\bash.exe" --noprofile --norc section-probe.sh"#;
    let output = execute_with_env(
        &fixture,
        &driver,
        &[dll.to_str().unwrap(), command],
        section_git_env(&fixture),
        ContainmentMode::Contained,
        Duration::from_secs(45),
    );
    eprintln!(
        "MSYS SECTION stdout={} stderr={}",
        output.stdout, output.stderr
    );
    for marker in ["echo", "git", "repo", "nested"] {
        assert!(
            output
                .stdout
                .contains(&format!("SECTION_CASE_{marker}_pass")),
            "missing Bash result {marker}"
        );
    }
    assert!(
        output.stderr.contains("SECTION_CREATED_SCOPED"),
        "the cygpid creation repair did not run: {}",
        output.stderr
    );
}

#[test]
#[ignore = "diagnose the separate Git safe.directory gap for git invoked inside Bash"]
fn contained_msys_section_git_safe_directory_gap() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let fixture = fixture(
        "msys-section-safe-dir",
        &git_executable(),
        ContainmentMode::Contained,
    );
    std::fs::remove_file(
        crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
            &fixture.paths.data_root,
        ),
    )
    .unwrap();
    let (driver, dll, _) = pipe_shim_stage_artifacts_without_reconciliation(&fixture, source);
    std::fs::write(fixture.repo.join("pipe-poc-mode.txt"), "sections").unwrap();
    section_script(&fixture);
    let command = r#""C:\Program Files\Git\bin\bash.exe" --noprofile --norc section-probe.sh"#;
    let output = execute_tolerant(
        &fixture,
        &driver,
        &[dll.to_str().unwrap(), command],
        Vec::new(),
        ContainmentMode::Contained,
        Duration::from_secs(45),
    );
    eprintln!(
        "MSYS SECTION SAFE-DIR GAP stdout={} stderr={}",
        output.stdout, output.stderr
    );
    assert!(
        output.stdout.contains("SECTION_CASE_echo_pass"),
        "echo substitution must survive the section repair"
    );
    assert!(
        output.stdout.contains("SECTION_CASE_git_pass"),
        "git --version substitution must survive the section repair"
    );
    if output.stdout.contains("SECTION_CASE_repo_pass") {
        assert_eq!(
            output.exit_code,
            Some(0),
            "repo substitution passed but Bash did not exit cleanly: {output:?}"
        );
    } else {
        assert_eq!(
            output.exit_code,
            Some(128),
            "expected Git's own safe.directory refusal: {output:?}"
        );
        assert!(
            output.stderr.contains("dubious ownership"),
            "repo substitution failed for a reason other than Git safe.directory: {}",
            output.stderr
        );
    }
}

#[test]
#[ignore = "real repaired cygpid section must remain writable only by its creating workspace"]
fn contained_msys_repaired_section_cross_workspace_denial() {
    use std::{
        panic::{catch_unwind, AssertUnwindSafe},
        thread,
        time::Instant,
    };

    let source = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let executable = source.join("src-tauri/target/msys-section-poc/section_probe.exe");
    assert!(
        executable.is_file(),
        "run `bun run src-tauri/msys-shim/section-probe/build.ts` first"
    );
    let git = git_executable();
    let workspace_a = fixture("msys-section-holder-a", &git, ContainmentMode::Contained);
    let workspace_b = fixture("msys-section-holder-b", &git, ContainmentMode::Contained);
    for fixture in [&workspace_a, &workspace_b] {
        std::fs::remove_file(
            crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                &fixture.paths.data_root,
            ),
        )
        .unwrap();
    }

    let (driver, dll, _) = pipe_shim_stage_artifacts_without_reconciliation(&workspace_a, source);
    std::fs::write(workspace_a.repo.join("pipe-poc-mode.txt"), "sections").unwrap();
    let probe_b = workspace_b.repo.join("section-probe.exe");
    std::fs::copy(&executable, &probe_b).expect("stage the native section probe in workspace B");

    let pid_path = workspace_a.repo.join("msys-section-pid.txt");
    let release_path = workspace_a.repo.join("msys-section-release.txt");
    let _ = std::fs::remove_file(&pid_path);
    let _ = std::fs::remove_file(&release_path);
    std::fs::write(
        workspace_a.repo.join("section-holder.sh"),
        r#"
set -eu
output=$(echo hello)
test "$output" = hello
printf '%s' "$$" > msys-section-pid.txt
printf 'SECTION_HOLDER_READY\n'
while [ ! -f msys-section-release.txt ]; do sleep 1; done
printf 'SECTION_HOLDER_RELEASED\n'
"#,
    )
    .unwrap();
    let command = r#""C:\Program Files\Git\bin\bash.exe" --noprofile --norc section-holder.sh"#;
    let a_args = [dll.to_str().unwrap(), command];

    thread::scope(|scope| {
        let holder = scope.spawn(|| {
            execute(
                &workspace_a,
                &driver,
                &a_args,
                ContainmentMode::Contained,
                Duration::from_secs(90),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut msys_pid = None;
        while !holder.is_finished() && Instant::now() < deadline {
            if let Ok(value) = std::fs::read_to_string(&pid_path) {
                let value = value.trim();
                if !value.is_empty() && value.chars().all(|character| character.is_ascii_digit()) {
                    msys_pid = Some(value.to_owned());
                    break;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        let msys_pid = match msys_pid {
            Some(pid) => pid,
            None => {
                let output = holder.join().unwrap_or_else(|payload| {
                    panic!("section holder panicked before publishing its MSYS pid: {payload:?}");
                });
                panic!(
                    "section holder never published its MSYS pid: stdout={} stderr={}",
                    output.stdout, output.stderr
                );
            }
        };
        let runtime_root = installed_runtime_root();
        let native_root = installed_runtime_native_root();
        let object_name = format!(r"Global\{runtime_root}\cygpid.{msys_pid}");
        eprintln!("MSYS SECTION object={object_name}");
        let b_args = ["--open", object_name.as_str()];
        let b_result = catch_unwind(AssertUnwindSafe(|| {
            execute(
                &workspace_b,
                &probe_b,
                &b_args,
                ContainmentMode::Contained,
                Duration::from_secs(30),
            )
        }));
        let release_error = std::fs::write(&release_path, "release").err();
        let a_output = holder.join().unwrap_or_else(|payload| {
            panic!("section holder panicked: {payload:?}");
        });
        if let Some(error) = release_error {
            panic!("could not release the section holder: {error}");
        }
        assert!(
            a_output.stderr.contains(&format!(
                r"object={native_root}\cygpid.{msys_pid} mask=000d0002"
            )),
            "the holder's cygpid section was not created through the scoped repair: {}",
            a_output.stderr,
        );
        let b_output = match b_result {
            Ok(output) => output,
            Err(payload) => panic!(
                "workspace B section probe panicked: {payload:?}\nA stderr: {}",
                a_output.stderr
            ),
        };

        assert!(
            b_output
                .stdout
                .contains("read_mask=0x00000004 read_status=0x"),
            "{b_output:?}"
        );
        assert!(
            b_output
                .stdout
                .contains("write_mask=0x00000002 write_status=0xC0000022"),
            "{b_output:?}"
        );
        assert!(
            b_output
                .stdout
                .contains("open_status=0xC0000022 desired=0x000F0007"),
            "{b_output:?}"
        );
        let security_a = a_output
            .execution_security
            .as_ref()
            .expect("workspace A execution security");
        let security_b = b_output
            .execution_security
            .as_ref()
            .expect("workspace B execution security");
        assert_ne!(
            security_a["workspaceCapabilitySid"], security_b["workspaceCapabilitySid"],
            "the fixtures must use distinct workspace capabilities",
        );
        eprintln!(
            "MSYS REPAIRED SECTION cross_workspace=denied_write_and_full read_only=allowed A_sid={} B_sid={}\nA: {}\nB: {}",
            security_a["workspaceCapabilitySid"], security_b["workspaceCapabilitySid"],
            a_output.stdout, b_output.stdout,
        );
    });
}

fn concurrent_workspaces(partition_user_shared: bool) {
    use std::thread;

    let source = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let git = git_executable();
    let workspace_a = fixture("msys-section-parallel-a", &git, ContainmentMode::Contained);
    let workspace_b = fixture("msys-section-parallel-b", &git, ContainmentMode::Contained);
    for fixture in [&workspace_a, &workspace_b] {
        std::fs::remove_file(
            crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                &fixture.paths.data_root,
            ),
        )
        .unwrap();
    }

    let mut staged = Vec::new();
    for (fixture, label) in [(&workspace_a, "a"), (&workspace_b, "b")] {
        let (driver, dll, _) = pipe_shim_stage_artifacts_without_reconciliation(fixture, source);
        std::fs::write(fixture.repo.join("pipe-poc-mode.txt"), "sections").unwrap();
        if partition_user_shared {
            std::fs::write(fixture.repo.join("pipe-poc-partition-user-shared.txt"), "1").unwrap();
        }
        std::fs::write(
            fixture.repo.join("parallel.sh"),
            format!(
                r#"
set -eu
output=$(echo hello)
test "$output" = hello
version=$(git --version)
case "$version" in 'git version '*) ;; *) exit 11 ;; esac
printf 'PARALLEL_PASS_{}\n'
"#,
                label.to_uppercase()
            ),
        )
        .unwrap();
        staged.push((fixture, driver, dll));
    }
    let command = r#""C:\Program Files\Git\bin\bash.exe" --noprofile --norc parallel.sh"#;

    thread::scope(|scope| {
        let threads = staged
            .iter()
            .map(|(fixture, driver, dll)| {
                let args = [dll.to_str().unwrap(), command];
                scope.spawn(move || {
                    execute(
                        *fixture,
                        driver,
                        &args,
                        ContainmentMode::Contained,
                        Duration::from_secs(60),
                    )
                })
            })
            .collect::<Vec<_>>();
        let outputs = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<Vec<_>>();
        for (output, label) in outputs.iter().zip(["A", "B"]) {
            assert!(
                output.stdout.contains(&format!("PARALLEL_PASS_{label}")),
                "{output:?}"
            );
            assert!(
                output.stderr.contains("SECTION_CREATED_SCOPED"),
                "{output:?}"
            );
            if partition_user_shared {
                assert!(
                    output.stderr.contains("SECTION_PARTITIONED_USER"),
                    "{output:?}"
                );
            }
        }
        let sid_a = outputs[0].execution_security.as_ref().unwrap()["workspaceCapabilitySid"]
            .as_str()
            .unwrap();
        let sid_b = outputs[1].execution_security.as_ref().unwrap()["workspaceCapabilitySid"]
            .as_str()
            .unwrap();
        assert_ne!(
            sid_a, sid_b,
            "the simultaneous fixtures must use distinct workspace capabilities"
        );
        eprintln!(
            "MSYS SECTION CONCURRENT workspaces=2 partition_user_shared={partition_user_shared} substitution=pass A_sid={sid_a} B_sid={sid_b}"
        );
    });
}

#[test]
#[ignore = "contained Bash substitution cancellation must reap the section-repaired process tree"]
fn contained_msys_section_cancellation_reaps_process_tree() {
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        thread,
        time::Instant,
    };

    let source = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let fixture = fixture(
        "msys-section-cancel",
        &git_executable(),
        ContainmentMode::Contained,
    );
    std::fs::remove_file(
        crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
            &fixture.paths.data_root,
        ),
    )
    .unwrap();
    let (driver, dll, _) = pipe_shim_stage_artifacts_without_reconciliation(&fixture, source);
    std::fs::write(fixture.repo.join("pipe-poc-mode.txt"), "sections").unwrap();
    let marker_names = [
        "cancel-bash.pid",
        "cancel-subshell.pid",
        "cancel-sleep.pid",
        "cancel-ready",
        "cancel-output.txt",
        "cancel-error.txt",
    ];
    for name in marker_names {
        let _ = std::fs::remove_file(fixture.repo.join(name));
    }
    std::fs::write(
        fixture.repo.join("cancel.sh"),
        r#"
set -eu
winpid() { ps -l -p "$1" | sed 's/.*COMMAND[[:space:]]*//' | awk 'NF {print $4; exit}'; }
# A Cygwin fork helper can briefly answer for the job before the final sleep
# image exists. Publish a WINPID only after two consecutive reads agree.
stable_winpid() {
  last=
  attempt=0
  while [ "$attempt" -lt 100 ]; do
    value=$(winpid "$1" || true)
    if [ -n "$value" ] && [ "$value" = "$last" ]; then printf '%s' "$value"; return 0; fi
    last=$value
    sleep 0.02
    attempt=$((attempt+1))
  done
  return 1
}
stable_winpid $$ > cancel-bash.pid || { printf 'unstable bash winpid\n' > cancel-error.txt; exit 1; }
output=$(stable_winpid $BASHPID > cancel-subshell.pid || { printf 'unstable subshell winpid\n' > cancel-error.txt; exit 1; }
sleep 60 &
job=$!
stable_winpid $job > cancel-sleep.pid || { printf 'unstable sleep winpid\n' > cancel-error.txt; exit 1; }
printf ready > cancel-ready
wait "$job")
printf '%s' "$output" > cancel-output.txt
"#,
    )
    .unwrap();
    let command = r#""C:\Program Files\Git\bin\bash.exe" --noprofile --norc cancel.sh"#;
    let args = [dll.to_str().unwrap(), command];
    let cancelled = Arc::new(AtomicBool::new(false));
    struct CancelGuard(Arc<AtomicBool>);
    impl Drop for CancelGuard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let _cancel_guard = CancelGuard(cancelled.clone());

    thread::scope(|scope| {
        let fixture_ref = &fixture;
        let driver_ref = &driver;
        let args_ref = &args;
        let worker_cancelled = cancelled.clone();
        let worker = scope.spawn(move || {
            let cancel: crate::agent_subprocess::CancelCheck =
                Arc::new(move || worker_cancelled.load(Ordering::SeqCst));
            launch_with_env_and_cancel(
                fixture_ref,
                driver_ref,
                args_ref,
                Vec::new(),
                ContainmentMode::Contained,
                Duration::from_secs(60),
                Some(cancel),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut pids = None;
        while !worker.is_finished() && Instant::now() < deadline {
            let read = |name: &str| -> Option<u32> {
                std::fs::read_to_string(fixture.repo.join(name))
                    .ok()?
                    .trim()
                    .parse()
                    .ok()
            };
            if let (Some(bash), Some(subshell), Some(sleep)) = (
                read("cancel-bash.pid"),
                read("cancel-subshell.pid"),
                read("cancel-sleep.pid"),
            ) {
                pids = Some((bash, subshell, sleep));
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let (bash_pid, subshell_pid, sleep_pid) = match pids {
            Some(pids) => pids,
            None => {
                cancelled.store(true, Ordering::SeqCst);
                let output = worker.join().unwrap();
                panic!("Bash never published its cancellation process tree: {output:?}");
            }
        };
        assert_ne!(
            bash_pid, subshell_pid,
            "the command substitution must run in a subshell"
        );
        assert_ne!(
            subshell_pid, sleep_pid,
            "sleep must be a distinct child process"
        );
        let diagnostic_snapshot = |snapshot: &[PipeShimProcessEntry]| -> Vec<String> {
            snapshot
                .iter()
                .filter(|entry| {
                    let image = entry.image.to_ascii_lowercase();
                    image.contains("bash") || image == "sleep.exe"
                })
                .take(40)
                .map(|entry| {
                    format!(
                        "{} pid={} parent={}",
                        entry.image, entry.pid, entry.parent_pid
                    )
                })
                .collect()
        };
        let readiness_deadline = Instant::now() + Duration::from_secs(10);
        let (identities, before) = loop {
            let snapshot =
                pipe_shim_process_snapshot().expect("query process list before cancellation");
            let mut identities = Vec::with_capacity(3);
            let mut problems = Vec::new();
            for (role, pid, expected_image) in [
                ("bash", bash_pid, "bash"),
                ("subshell", subshell_pid, "bash"),
                ("sleep", sleep_pid, "sleep.exe"),
            ] {
                let Some(entry) = snapshot.iter().find(|entry| entry.pid == pid) else {
                    problems.push(format!("{role} pid {pid} absent"));
                    continue;
                };
                let image = entry.image.to_ascii_lowercase();
                let image_matches = if expected_image == "sleep.exe" {
                    image == "sleep.exe"
                } else {
                    image.contains("bash")
                };
                if !image_matches {
                    problems.push(format!(
                        "{role} pid {pid} image {} (expected {expected_image})",
                        entry.image
                    ));
                    continue;
                }
                // Creation time is a stronger identity, but OpenProcess can
                // transiently fail for a live sandboxed process. Presence and
                // image are the readiness condition; the original identity
                // semantics (fall back to parent+image when unavailable) stay.
                identities.push(PipeShimProcessIdentity {
                    pid,
                    parent_pid: entry.parent_pid,
                    image: entry.image.clone(),
                    creation_time: pipe_shim_process_creation_time(pid),
                });
            }
            if problems.is_empty() {
                break (identities, snapshot);
            }
            let early_exit = fixture.repo.join("cancel-output.txt").exists()
                || fixture.repo.join("cancel-error.txt").exists()
                || worker.is_finished();
            assert!(
                !early_exit && Instant::now() < readiness_deadline,
                "the cancellation fixture ended before its process tree was observable: {}; \
                 worker_finished={} output_marker={} error_marker={} ready_marker={} snapshot={:?}",
                problems.join("; "),
                worker.is_finished(),
                fixture.repo.join("cancel-output.txt").exists(),
                fixture.repo.join("cancel-error.txt").exists(),
                fixture.repo.join("cancel-ready").exists(),
                diagnostic_snapshot(&snapshot),
            );
            thread::sleep(Duration::from_millis(20));
        };
        assert!(
            fixture.repo.join("cancel-ready").exists(),
            "the script did not publish its readiness marker"
        );
        assert!(
            !fixture.repo.join("cancel-output.txt").exists(),
            "the script completed before cancellation; the reaping assertion would be vacuous"
        );
        let _ = &before;
        let driver_identity = before
            .iter()
            .find(|entry| entry.image.eq_ignore_ascii_case("pipe-compat-probe.exe"))
            .map(|entry| PipeShimProcessIdentity {
                pid: entry.pid,
                parent_pid: entry.parent_pid,
                image: entry.image.clone(),
                creation_time: pipe_shim_process_creation_time(entry.pid),
            })
            .expect("the contained driver must be live before cancellation");

        cancelled.store(true, Ordering::SeqCst);
        let output = worker.join().unwrap();
        assert_eq!(
            output.exit_code,
            Some(137),
            "cancellation must terminate the Bash tree: {output:?}"
        );
        assert!(
            output.stderr.contains("PIPE_SHIM_LOADED"),
            "the diagnostic shim did not load: {output:?}"
        );
        assert!(
            output.stderr.contains("SECTION_CREATED_SCOPED"),
            "the section repair did not run: {output:?}"
        );

        let deadline = Instant::now() + Duration::from_secs(15);
        let remaining = loop {
            let snapshot =
                pipe_shim_process_snapshot().expect("query process list after cancellation");
            let remaining = std::iter::once(&driver_identity)
                .chain(identities.iter())
                .filter(|identity| pipe_shim_same_process_is_present(identity, &snapshot))
                .collect::<Vec<_>>();
            if remaining.is_empty() || Instant::now() >= deadline {
                break remaining;
            }
            thread::sleep(Duration::from_millis(50));
        };
        assert!(
            remaining.is_empty(),
            "Bash/subshell/sleep/driver survived cancellation: {remaining:?}"
        );
        eprintln!(
            "MSYS SECTION CANCELLATION bash={bash_pid} subshell={subshell_pid} sleep={sleep_pid} driver={} exit=137 reaped=all",
            driver_identity.pid,
        );
    });
}

#[test]
#[ignore = "simultaneous contained ordinary Bash substitution across two workspaces"]
fn contained_msys_section_concurrent_workspaces() {
    concurrent_workspaces(false);
}

#[test]
#[ignore = "simultaneous contained Bash across two workspaces with diagnostic per-workspace user-shared partition"]
fn contained_msys_section_concurrent_workspaces_partitioned() {
    concurrent_workspaces(true);
}

#[cfg(feature = "msys-compat-shim")]
fn production_same_workspace_output(
    trace: bool,
    explicit_git_env: bool,
) -> crate::agent_subprocess::AgentSubprocessOutput {
    let fixture = fixture(
        "msys-production-shim",
        &git_executable(),
        ContainmentMode::Contained,
    );
    std::fs::remove_file(
        crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
            &fixture.paths.data_root,
        ),
    )
    .unwrap();
    section_script(&fixture);
    let mut env = if explicit_git_env {
        section_git_env(&fixture)
    } else {
        Vec::new()
    };
    if trace {
        env.push(("CDW_MSYS_SHIM_TRACE".to_string(), "1".to_string()));
    }
    let bash = Path::new(r"C:\Program Files\Git\bin\bash.exe");
    execute_with_env(
        &fixture,
        bash,
        &["--noprofile", "--norc", "section-probe.sh"],
        env,
        ContainmentMode::Contained,
        Duration::from_secs(45),
    )
}

#[test]
#[ignore = "gated production MSYS shim: same-workspace Bash substitution and Git workflow"]
#[cfg(feature = "msys-compat-shim")]
fn contained_production_msys_shim_same_workspace_workflow() {
    let output = production_same_workspace_output(true, true);
    eprintln!(
        "MSYS PRODUCTION SHIM stdout={} stderr={}",
        output.stdout, output.stderr
    );
    for marker in ["echo", "git", "repo", "nested"] {
        assert!(
            output
                .stdout
                .contains(&format!("SECTION_CASE_{marker}_pass")),
            "missing Bash result {marker}: {}",
            output.stdout
        );
    }
    assert!(
        output.stderr.contains("SECTION_PARTITIONED_USER") && output.stderr.contains("scoped=1"),
        "production shim did not partition and scope the user-shared section: {}",
        output.stderr
    );
    let expected_shared_id = installed_runtime_shared_id();
    assert!(
        output.stderr.contains(&format!(
            "MSYS_SHARED_ID id={expected_shared_id} source=cygwin_internal"
        )),
        "the shim did not discover the runtime's own shared id: {}",
        output.stderr
    );
}

#[test]
#[ignore = "gated production MSYS shim: same-workspace workflow without trace instrumentation"]
#[cfg(feature = "msys-compat-shim")]
fn contained_production_msys_shim_same_workspace_workflow_without_trace() {
    let output = production_same_workspace_output(false, true);
    eprintln!(
        "MSYS PRODUCTION SHIM (no trace) stdout={} stderr={}",
        output.stdout, output.stderr
    );
    for marker in ["echo", "git", "repo", "nested"] {
        assert!(
            output
                .stdout
                .contains(&format!("SECTION_CASE_{marker}_pass")),
            "missing Bash result {marker}: {}",
            output.stdout
        );
    }
    assert!(
        !output.stderr.contains("PIPE_TRACE") && !output.stderr.contains("SECTION_TRACE"),
        "normal production mode must not emit diagnostic traces: {}",
        output.stderr
    );
}

#[test]
#[ignore = "gated production MSYS shim: host supplies Git compatibility env to Bash"]
#[cfg(feature = "msys-compat-shim")]
fn contained_production_msys_shim_bash_git_environment() {
    let output = production_same_workspace_output(true, false);
    eprintln!(
        "MSYS PRODUCTION SHIM (implicit Git env) stdout={} stderr={}",
        output.stdout, output.stderr
    );
    for marker in ["echo", "git", "repo", "nested"] {
        assert!(
            output
                .stdout
                .contains(&format!("SECTION_CASE_{marker}_pass")),
            "missing Bash result {marker}: {}",
            output.stdout
        );
    }
    assert!(
        output.stderr.contains("SECTION_PARTITIONED_USER") && output.stderr.contains("scoped=1"),
        "production shim did not partition and scope the user-shared section: {}",
        output.stderr
    );
}

#[test]
#[ignore = "gated production MSYS shim: another workspace cannot write the user-shared section"]
#[cfg(feature = "msys-compat-shim")]
fn contained_production_msys_shim_cross_workspace_user_shared_denial() {
    use std::{
        panic::{catch_unwind, AssertUnwindSafe},
        thread,
        time::Instant,
    };

    let source = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let executable = source.join("src-tauri/target/msys-section-poc/section_probe.exe");
    assert!(
        executable.is_file(),
        "run `bun run src-tauri/msys-shim/section-probe/build.ts` first"
    );
    let git = git_executable();
    let workspace_a = fixture("msys-production-holder-a", &git, ContainmentMode::Contained);
    let workspace_b = fixture("msys-production-holder-b", &git, ContainmentMode::Contained);
    for fixture in [&workspace_a, &workspace_b] {
        std::fs::remove_file(
            crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                &fixture.paths.data_root,
            ),
        )
        .unwrap();
    }
    let probe_b = workspace_b.repo.join("section-probe.exe");
    std::fs::copy(&executable, &probe_b).expect("stage the native section probe in workspace B");
    let bash = Path::new(r"C:\Program Files\Git\bin\bash.exe");
    let identity = execute_with_env(
        &workspace_a,
        bash,
        &["--noprofile", "--norc", "-c", "true"],
        Vec::new(),
        ContainmentMode::Contained,
        Duration::from_secs(30),
    );
    let security = identity
        .execution_security
        .as_ref()
        .expect("workspace A execution security");
    let account_sid = security["accountSid"]
        .as_str()
        .expect("sandbox account SID");
    let workspace_a_sid = security["workspaceCapabilitySid"]
        .as_str()
        .expect("workspace A SID");
    let ready_path = workspace_a.repo.join("msys-section-ready.txt");
    let release_path = workspace_a.repo.join("msys-section-release.txt");
    let _ = std::fs::remove_file(&ready_path);
    let _ = std::fs::remove_file(&release_path);
    std::fs::write(
        workspace_a.repo.join("section-holder.sh"),
        r#"
set -eu
output=$(echo hello)
test "$output" = hello
printf 'ready' > msys-section-ready.txt
while [ ! -f msys-section-release.txt ]; do sleep 1; done
printf 'SECTION_HOLDER_RELEASED\n'
"#,
    )
    .unwrap();
    let object_name = format!(
        r"Global\{}\{account_sid}.1.{workspace_a_sid}",
        installed_runtime_root()
    );
    thread::scope(|scope| {
        let holder = scope.spawn(|| {
            execute_with_env(
                &workspace_a,
                bash,
                &["--noprofile", "--norc", "section-holder.sh"],
                vec![("CDW_MSYS_SHIM_TRACE".to_string(), "1".to_string())],
                ContainmentMode::Contained,
                Duration::from_secs(90),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        while !holder.is_finished() && Instant::now() < deadline && !ready_path.is_file() {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            ready_path.is_file(),
            "the user-shared section holder never became ready"
        );
        let b_args = ["--open", object_name.as_str()];
        let b_result = catch_unwind(AssertUnwindSafe(|| {
            execute_with_env(
                &workspace_b,
                &probe_b,
                &b_args,
                Vec::new(),
                ContainmentMode::Contained,
                Duration::from_secs(30),
            )
        }));
        let release_error = std::fs::write(&release_path, "release").err();
        let a_output = holder.join().unwrap_or_else(|payload| {
            panic!("user-shared section holder panicked: {payload:?}");
        });
        if let Some(error) = release_error {
            panic!("could not release the user-shared section holder: {error}");
        }
        assert!(
            a_output.stderr.contains("SECTION_PARTITIONED_USER")
                && a_output.stderr.contains("scoped=1"),
            "the holder's user-shared section was not partitioned and scoped: {}",
            a_output.stderr,
        );
        let expected_shared_id = installed_runtime_shared_id();
        assert!(
            a_output.stderr.contains(&format!(
                "MSYS_SHARED_ID id={expected_shared_id} source=cygwin_internal"
            )),
            "the holder did not discover the runtime's own shared id: {}",
            a_output.stderr,
        );
        let b_output = match b_result {
            Ok(output) => output,
            Err(payload) => panic!(
                "workspace B section probe panicked: {payload:?}\nA stderr: {}",
                a_output.stderr
            ),
        };
        assert!(
            b_output
                .stdout
                .contains("read_mask=0x00000004 read_status=0x"),
            "{b_output:?}"
        );
        assert!(
            b_output
                .stdout
                .contains("write_mask=0x00000002 write_status=0xC0000022"),
            "workspace B must not write workspace A's user-shared section: {b_output:?}",
        );
        assert!(
            b_output.stdout.contains("open_status=0xC0000022 desired=0x000F0007"),
            "workspace B must not open workspace A's user-shared section for full access: {b_output:?}",
        );
        let security_b = b_output
            .execution_security
            .as_ref()
            .expect("workspace B execution security");
        assert_ne!(
            security["workspaceCapabilitySid"], security_b["workspaceCapabilitySid"],
            "the fixtures must use distinct workspace capabilities",
        );
        eprintln!(
            "MSYS PRODUCTION SHIM USER-SHARED cross_workspace=denied_write A_sid={workspace_a_sid} B_sid={} object={object_name}",
            security_b["workspaceCapabilitySid"].as_str().unwrap(),
        );
    });
}

#[test]
#[ignore = "gated production MSYS shim: cancellation reaps the section-repaired process tree"]
#[cfg(feature = "msys-compat-shim")]
fn contained_production_msys_shim_cancellation_reaps_process_tree() {
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        thread,
        time::Instant,
    };

    let fixture = fixture(
        "msys-production-cancel",
        &git_executable(),
        ContainmentMode::Contained,
    );
    std::fs::remove_file(
        crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
            &fixture.paths.data_root,
        ),
    )
    .unwrap();
    let marker_names = [
        "cancel-bash.pid",
        "cancel-subshell.pid",
        "cancel-sleep.pid",
        "cancel-ready",
        "cancel-output.txt",
        "cancel-error.txt",
    ];
    for name in marker_names {
        let _ = std::fs::remove_file(fixture.repo.join(name));
    }
    std::fs::write(
        fixture.repo.join("cancel.sh"),
        r#"
set -eu
winpid() { ps -l -p "$1" | sed 's/.*COMMAND[[:space:]]*//' | awk 'NF {print $4; exit}'; }
# A Cygwin fork helper can briefly answer for the job before the final sleep
# image exists. Publish a WINPID only after two consecutive reads agree.
stable_winpid() {
  last=
  attempt=0
  while [ "$attempt" -lt 100 ]; do
    value=$(winpid "$1" || true)
    if [ -n "$value" ] && [ "$value" = "$last" ]; then printf '%s' "$value"; return 0; fi
    last=$value
    sleep 0.02
    attempt=$((attempt+1))
  done
  return 1
}
stable_winpid $$ > cancel-bash.pid || { printf 'unstable bash winpid\n' > cancel-error.txt; exit 1; }
output=$(stable_winpid $BASHPID > cancel-subshell.pid || { printf 'unstable subshell winpid\n' > cancel-error.txt; exit 1; }
sleep 60 &
job=$!
stable_winpid $job > cancel-sleep.pid || { printf 'unstable sleep winpid\n' > cancel-error.txt; exit 1; }
printf ready > cancel-ready
wait "$job")
printf '%s' "$output" > cancel-output.txt
"#,
    )
    .unwrap();
    let bash = Path::new(r"C:\Program Files\Git\bin\bash.exe");
    let cancelled = Arc::new(AtomicBool::new(false));
    struct CancelGuard(Arc<AtomicBool>);
    impl Drop for CancelGuard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let _cancel_guard = CancelGuard(cancelled.clone());

    thread::scope(|scope| {
        let fixture_ref = &fixture;
        let worker_cancelled = cancelled.clone();
        let worker = scope.spawn(move || {
            let cancel: crate::agent_subprocess::CancelCheck =
                Arc::new(move || worker_cancelled.load(Ordering::SeqCst));
            launch_with_env_and_cancel(
                fixture_ref,
                bash,
                &["--noprofile", "--norc", "cancel.sh"],
                vec![("CDW_MSYS_SHIM_TRACE".to_string(), "1".to_string())],
                ContainmentMode::Contained,
                Duration::from_secs(60),
                Some(cancel),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut pids = None;
        while !worker.is_finished() && Instant::now() < deadline {
            let read = |name: &str| -> Option<u32> {
                std::fs::read_to_string(fixture.repo.join(name))
                    .ok()?
                    .trim()
                    .parse()
                    .ok()
            };
            if let (Some(bash), Some(subshell), Some(sleep)) = (
                read("cancel-bash.pid"),
                read("cancel-subshell.pid"),
                read("cancel-sleep.pid"),
            ) {
                pids = Some((bash, subshell, sleep));
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let (bash_pid, subshell_pid, sleep_pid) = match pids {
            Some(pids) => pids,
            None => {
                cancelled.store(true, Ordering::SeqCst);
                let output = worker.join().unwrap();
                panic!("Bash never published its cancellation process tree: {output:?}");
            }
        };
        assert_ne!(
            bash_pid, subshell_pid,
            "the command substitution must run in a subshell"
        );
        assert_ne!(
            subshell_pid, sleep_pid,
            "sleep must be a distinct child process"
        );
        let diagnostic_snapshot = |snapshot: &[PipeShimProcessEntry]| -> Vec<String> {
            snapshot
                .iter()
                .filter(|entry| {
                    let image = entry.image.to_ascii_lowercase();
                    image.contains("bash") || image == "sleep.exe"
                })
                .take(40)
                .map(|entry| {
                    format!(
                        "{} pid={} parent={}",
                        entry.image, entry.pid, entry.parent_pid
                    )
                })
                .collect()
        };
        let readiness_deadline = Instant::now() + Duration::from_secs(10);
        let (identities, before) = loop {
            let snapshot =
                pipe_shim_process_snapshot().expect("query process list before cancellation");
            let mut identities = Vec::with_capacity(3);
            let mut problems = Vec::new();
            for (role, pid, expected_image) in [
                ("bash", bash_pid, "bash"),
                ("subshell", subshell_pid, "bash"),
                ("sleep", sleep_pid, "sleep.exe"),
            ] {
                let Some(entry) = snapshot.iter().find(|entry| entry.pid == pid) else {
                    problems.push(format!("{role} pid {pid} absent"));
                    continue;
                };
                let image = entry.image.to_ascii_lowercase();
                let image_matches = if expected_image == "sleep.exe" {
                    image == "sleep.exe"
                } else {
                    image.contains("bash")
                };
                if !image_matches {
                    problems.push(format!(
                        "{role} pid {pid} image {} (expected {expected_image})",
                        entry.image
                    ));
                    continue;
                }
                // Creation time is a stronger identity, but OpenProcess can
                // transiently fail for a live sandboxed process. Presence and
                // image are the readiness condition; the original identity
                // semantics (fall back to parent+image when unavailable) stay.
                identities.push(PipeShimProcessIdentity {
                    pid,
                    parent_pid: entry.parent_pid,
                    image: entry.image.clone(),
                    creation_time: pipe_shim_process_creation_time(pid),
                });
            }
            if problems.is_empty() {
                break (identities, snapshot);
            }
            let early_exit = fixture.repo.join("cancel-output.txt").exists()
                || fixture.repo.join("cancel-error.txt").exists()
                || worker.is_finished();
            assert!(
                !early_exit && Instant::now() < readiness_deadline,
                "the cancellation fixture ended before its process tree was observable: {}; \
                 worker_finished={} output_marker={} error_marker={} ready_marker={} snapshot={:?}",
                problems.join("; "),
                worker.is_finished(),
                fixture.repo.join("cancel-output.txt").exists(),
                fixture.repo.join("cancel-error.txt").exists(),
                fixture.repo.join("cancel-ready").exists(),
                diagnostic_snapshot(&snapshot),
            );
            thread::sleep(Duration::from_millis(20));
        };
        assert!(
            fixture.repo.join("cancel-ready").exists(),
            "the script did not publish its readiness marker"
        );
        assert!(
            !fixture.repo.join("cancel-output.txt").exists(),
            "the script completed before cancellation; the reaping assertion would be vacuous"
        );
        let _ = &before;

        cancelled.store(true, Ordering::SeqCst);
        let output = worker.join().unwrap();
        assert_eq!(
            output.exit_code,
            Some(137),
            "cancellation must terminate the Bash tree: {output:?}"
        );
        assert!(
            output.stderr.contains("PIPE_SHIM_LOADED"),
            "the production shim did not load: {output:?}"
        );
        assert!(
            output.stderr.contains("SECTION_CREATED_SCOPED"),
            "the section repair did not run: {output:?}"
        );

        let deadline = Instant::now() + Duration::from_secs(15);
        let remaining = loop {
            let snapshot =
                pipe_shim_process_snapshot().expect("query process list after cancellation");
            let remaining = identities
                .iter()
                .filter(|identity| pipe_shim_same_process_is_present(identity, &snapshot))
                .collect::<Vec<_>>();
            if remaining.is_empty() || Instant::now() >= deadline {
                break remaining;
            }
            thread::sleep(Duration::from_millis(50));
        };
        assert!(
            remaining.is_empty(),
            "Bash/subshell/sleep survived cancellation: {remaining:?}"
        );
        eprintln!(
            "MSYS PRODUCTION SHIM CANCELLATION bash={bash_pid} subshell={subshell_pid} sleep={sleep_pid} exit=137 reaped=all"
        );
    });
}

#[test]
#[ignore = "gated production MSYS shim: simultaneous workspaces stay isolated"]
#[cfg(feature = "msys-compat-shim")]
fn contained_production_msys_shim_concurrent_workspaces() {
    use std::thread;

    let git = git_executable();
    let workspace_a = fixture(
        "msys-production-parallel-a",
        &git,
        ContainmentMode::Contained,
    );
    let workspace_b = fixture(
        "msys-production-parallel-b",
        &git,
        ContainmentMode::Contained,
    );
    for fixture in [&workspace_a, &workspace_b] {
        std::fs::remove_file(
            crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                &fixture.paths.data_root,
            ),
        )
        .unwrap();
        section_script(fixture);
    }
    let bash = Path::new(r"C:\Program Files\Git\bin\bash.exe");
    let run = |fixture: &Fixture| {
        let mut env = section_git_env(fixture);
        env.push(("CDW_MSYS_SHIM_TRACE".to_string(), "1".to_string()));
        execute_with_env(
            fixture,
            bash,
            &["--noprofile", "--norc", "section-probe.sh"],
            env,
            ContainmentMode::Contained,
            Duration::from_secs(60),
        )
    };
    thread::scope(|scope| {
        let a = scope.spawn(|| run(&workspace_a));
        let b = scope.spawn(|| run(&workspace_b));
        let outputs = [a.join().unwrap(), b.join().unwrap()];
        for (output, label) in outputs.iter().zip(["A", "B"]) {
            for marker in ["echo", "git", "repo", "nested"] {
                assert!(
                    output
                        .stdout
                        .contains(&format!("SECTION_CASE_{marker}_pass")),
                    "workspace {label} missing Bash result {marker}: {}",
                    output.stdout
                );
            }
            assert!(
                output.stderr.contains("SECTION_PARTITIONED_USER")
                    && output.stderr.contains("scoped=1"),
                "workspace {label} did not partition and scope the user-shared section: {}",
                output.stderr
            );
        }
        let sid_a = outputs[0].execution_security.as_ref().unwrap()["workspaceCapabilitySid"]
            .as_str()
            .unwrap();
        let sid_b = outputs[1].execution_security.as_ref().unwrap()["workspaceCapabilitySid"]
            .as_str()
            .unwrap();
        assert_ne!(
            sid_a, sid_b,
            "the simultaneous fixtures must use distinct workspace capabilities"
        );
        eprintln!(
            "MSYS PRODUCTION SHIM CONCURRENT workspaces=2 substitution=pass A_sid={sid_a} B_sid={sid_b}"
        );
    });
}
