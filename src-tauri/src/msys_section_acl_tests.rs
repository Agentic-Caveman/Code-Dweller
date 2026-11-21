#[test]
#[ignore = "contained native section DACL repair and cross-workspace isolation proof"]
fn contained_msys_section_acl_workspace_isolation() {
    use std::{
        panic::{catch_unwind, AssertUnwindSafe},
        path::{Path, PathBuf},
        thread,
        time::{Duration, Instant},
    };

    struct ReleaseSignal(PathBuf);
    impl Drop for ReleaseSignal {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "release");
        }
    }

    let source = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let executable = source.join("src-tauri/target/msys-section-poc/section_probe.exe");
    assert!(
        executable.is_file(),
        "run `bun run docs/diagnostics/msys-section-poc/build.ts` first"
    );
    let git = git_executable();
    let workspace_a = fixture("msys-section-acl-a", &git, ContainmentMode::Contained);
    let workspace_b = fixture("msys-section-acl-b", &git, ContainmentMode::Contained);
    for fixture in [&workspace_a, &workspace_b] {
        std::fs::remove_file(
            crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                &fixture.paths.data_root,
            ),
        )
        .unwrap();
    }

    let probe_a = workspace_a.repo.join("section-probe.exe");
    let probe_b = workspace_b.repo.join("section-probe.exe");
    std::fs::copy(&executable, &probe_a).expect("stage native probe in workspace A");
    std::fs::copy(&executable, &probe_b).expect("stage native probe in workspace B");

    let object_name = format!(r"Local\cdw-section-acl-{}", uuid::Uuid::new_v4().simple());
    let ready_path = workspace_a.repo.join("section-acl-ready.txt");
    let release_path = workspace_a.repo.join("section-acl-release.txt");
    let _ = std::fs::remove_file(&ready_path);
    let _ = std::fs::remove_file(&release_path);
    let a_args = [
        "--create",
        object_name.as_str(),
        ready_path.to_str().unwrap(),
        release_path.to_str().unwrap(),
    ];
    let b_args = ["--open", object_name.as_str()];

    thread::scope(|scope| {
        let _release_signal = ReleaseSignal(release_path.clone());
        let a_thread = scope.spawn(|| {
            execute(
                &workspace_a,
                &probe_a,
                &a_args,
                ContainmentMode::Contained,
                Duration::from_secs(90),
            )
        });

        let ready_deadline = Instant::now() + Duration::from_secs(30);
        let mut ready = None;
        while !a_thread.is_finished() && Instant::now() < ready_deadline {
            if let Ok(value) = std::fs::read_to_string(&ready_path) {
                if !value.trim().is_empty() {
                    ready = Some(value);
                    break;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }

        let b_result = ready.as_ref().map(|_| {
            catch_unwind(AssertUnwindSafe(|| {
                execute(
                    &workspace_b,
                    &probe_b,
                    &b_args,
                    ContainmentMode::Contained,
                    Duration::from_secs(30),
                )
            }))
        });
        let release_error = std::fs::write(&release_path, "release").err();
        drop(_release_signal);

        let a_output = a_thread.join().unwrap_or_else(|payload| {
            let detail = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("unknown workspace A probe panic");
            panic!("workspace A native section probe failed: {detail}");
        });
        if let Some(error) = release_error {
            panic!("could not release workspace A section probe: {error}");
        }
        let b_output = match b_result {
            Some(Ok(output)) => output,
            Some(Err(payload)) => {
                let detail = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("unknown workspace B probe panic");
                panic!("workspace B native section probe failed: {detail}");
            }
            None => panic!(
                "workspace A section probe did not publish readiness: stdout={} stderr={}",
                a_output.stdout, a_output.stderr,
            ),
        };

        let security_a = a_output
            .execution_security
            .as_ref()
            .expect("workspace A execution security");
        let security_b = b_output
            .execution_security
            .as_ref()
            .expect("workspace B execution security");
        let account_a = security_a["accountSid"]
            .as_str()
            .expect("workspace A sandbox account SID");
        let account_b = security_b["accountSid"]
            .as_str()
            .expect("workspace B sandbox account SID");
        let sid_a = security_a["workspaceCapabilitySid"]
            .as_str()
            .expect("workspace A capability SID");
        let sid_b = security_b["workspaceCapabilitySid"]
            .as_str()
            .expect("workspace B capability SID");
        assert_eq!(
            account_a, account_b,
            "fixtures must use the same sandbox account"
        );
        assert_ne!(
            sid_a, sid_b,
            "fixtures must use distinct workspace capabilities"
        );
        assert_eq!(
            ready.unwrap().trim(),
            sid_a,
            "native A must use the authoritative workspace capability SID"
        );
        assert!(
            a_output
                .stdout
                .contains(&format!("SECTION_A workspace_sid={sid_a}")),
            "{a_output:?}"
        );
        assert!(
            b_output
                .stdout
                .contains(&format!("SECTION_B workspace_sid={sid_b}")),
            "{b_output:?}"
        );
        assert!(
            a_output.stdout.contains("creation_last_error=0 fresh=1"),
            "{a_output:?}"
        );
        assert!(
            a_output
                .stdout
                .contains("baseline_status=0xC0000022 desired=0x000F0007"),
            "{a_output:?}"
        );
        assert!(
            a_output.stdout.contains("collision_gate status=0xC0000035"),
            "{a_output:?}"
        );
        assert!(
            a_output
                .stdout
                .contains("proposal_dacl_different=1 dacl_unchanged=1"),
            "{a_output:?}"
        );
        assert!(
            a_output
                .stdout
                .contains("narrow_grant=0x00000007 retry_status=0xC0000022"),
            "{a_output:?}"
        );
        assert!(
            a_output.stdout.contains("original_aces_preserved=1"),
            "{a_output:?}"
        );
        assert!(
            a_output
                .stdout
                .contains("exact_grant=0x000F0007 retry_success=1"),
            "{a_output:?}"
        );
        for candidate in ["0x000D0007", "0x000B0007", "0x00070007", "0x000E0007"] {
            assert!(
                a_output.stdout.contains(&format!(
                    "candidate={candidate} creation_last_error=0 fresh=1 exact_status=0x"
                )),
                "{a_output:?}"
            );
        }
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
        eprintln!(
            "MSYS SECTION ACL account={account_a} A_sid={sid_a} B_sid={sid_b}\nA: {}\nB: {}",
            a_output.stdout, b_output.stdout
        );
    });
}
