#[test]
#[ignore = "simultaneous contained Bun pipe-shim captures across isolated workspaces"]
fn contained_pipe_shim_parallel_workspace_captures() {
    use std::{path::Path, thread, time::Duration};

    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root");
    let bun = compatibility_program("bun");
    let git = git_executable();
    let workspace_a = fixture("pipe-shim-parallel-a", &git, ContainmentMode::Contained);
    let workspace_b = fixture("pipe-shim-parallel-b", &git, ContainmentMode::Contained);
    let (driver_a, dll_a, script_a) = pipe_shim_stage_artifacts(&workspace_a, source);
    let (driver_b, dll_b, script_b) = pipe_shim_stage_artifacts(&workspace_b, source);
    let command_a = pipe_shim_command_line(&bun, &script_a, &[]);
    let command_b = pipe_shim_command_line(&bun, &script_b, &[]);
    let args_a = [dll_a.to_str().expect("A DLL path"), command_a.as_str()];
    let args_b = [dll_b.to_str().expect("B DLL path"), command_b.as_str()];

    thread::scope(|scope| {
        let a = scope.spawn(|| {
            execute(
                &workspace_a,
                &driver_a,
                &args_a,
                ContainmentMode::Contained,
                Duration::from_secs(60),
            )
        });
        let b = scope.spawn(|| {
            execute(
                &workspace_b,
                &driver_b,
                &args_b,
                ContainmentMode::Contained,
                Duration::from_secs(60),
            )
        });
        let a = a.join().unwrap_or_else(|payload| {
            panic!(
                "workspace A capture panicked: {}",
                pipe_shim_panic_message(payload)
            )
        });
        let b = b.join().unwrap_or_else(|payload| {
            panic!(
                "workspace B capture panicked: {}",
                pipe_shim_panic_message(payload)
            )
        });

        let sid_a = a
            .execution_security
            .as_ref()
            .and_then(|security| security.get("workspaceCapabilitySid"))
            .and_then(serde_json::Value::as_str)
            .expect("A launch workspace SID");
        let sid_b = b
            .execution_security
            .as_ref()
            .and_then(|security| security.get("workspaceCapabilitySid"))
            .and_then(serde_json::Value::as_str)
            .expect("B launch workspace SID");
        assert_ne!(
            sid_a, sid_b,
            "the simultaneous fixtures must have separate workspace capabilities"
        );
        for output in [&a, &b] {
            assert!(
                output.stdout.contains("node-compatible-sync-capture-pass"),
                "{output:?}"
            );
            assert!(
                output.stdout.contains("node-compatible-async-capture-pass"),
                "{output:?}"
            );
            assert!(
                output.stdout.contains("bun-sync-capture-pass"),
                "{output:?}"
            );
            assert!(
                output.stdout.contains("bun-async-capture-pass"),
                "{output:?}"
            );
            assert!(
                output.stdout.contains("grandchild-capture-pass"),
                "{output:?}"
            );
        }
    });
}

#[test]
#[ignore = "contained pipe-shim cancellation must reap its captured Bun process tree"]
fn contained_pipe_shim_cancellation_reaps_captured_process_tree() {
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc, Mutex,
        },
        thread,
        time::{Duration, Instant},
    };

    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root");
    let bun = compatibility_program("bun");
    let git = git_executable();
    let fixture = fixture("pipe-shim-cancel", &git, ContainmentMode::Contained);
    let (driver, dll, script) = pipe_shim_stage_artifacts(&fixture, source);
    let marker_path = fixture.repo.join("pipe-shim-process-tree.json");
    let _ = std::fs::remove_file(&marker_path);
    let command = pipe_shim_command_line(
        &bun,
        &script,
        &[
            "cancel".to_string(),
            marker_path.to_string_lossy().into_owned(),
        ],
    );
    let args = vec![dll.to_string_lossy().into_owned(), command];
    let expected_sha256 = executable_sha256(&driver);
    let authority = FlintWorkerExecutionAuthority {
        execution_settings_revision: None,
        route: WorkerExecutionRoute::ForegroundFlint,
        permission_fingerprint: "a".repeat(64),
        command_fingerprint: "b".repeat(64),
        background_handle: None,
        containment: ContainmentMode::Contained,
    };

    let cancelled = Arc::new(AtomicBool::new(false));
    let cancellation = cancelled.clone();
    let cancel_check: crate::agent_subprocess::CancelCheck =
        Arc::new(move || cancellation.load(Ordering::SeqCst));
    let (output_ready_tx, output_ready_rx) = mpsc::channel();
    let observed_output = Arc::new(Mutex::new((Vec::new(), Vec::new())));
    let observed_output_sink = observed_output.clone();
    let output_ready_sent = Arc::new(AtomicBool::new(false));
    let output_ready_once = output_ready_sent.clone();
    let output_sink: crate::agent_subprocess::OutputSink = Arc::new(move |stdout, bytes| {
        let ready = {
            let mut output = observed_output_sink
                .lock()
                .expect("lock observed pipe-shim output");
            if stdout {
                output.0.extend_from_slice(bytes);
            } else {
                output.1.extend_from_slice(bytes);
            }
            [
                "TREE_READY",
                "cancel-root-stdout-marker",
                "cancel-child-stdout-marker",
                "cancel-grandchild-stdout-marker",
            ]
            .iter()
            .all(|marker| {
                output
                    .0
                    .windows(marker.len())
                    .any(|window| window == marker.as_bytes())
            }) && [
                "cancel-root-stderr-marker",
                "cancel-child-stderr-marker",
                "cancel-grandchild-stderr-marker",
            ]
            .iter()
            .all(|marker| {
                output
                    .1
                    .windows(marker.len())
                    .any(|window| window == marker.as_bytes())
            })
        };
        if ready && !output_ready_once.swap(true, Ordering::SeqCst) {
            let _ = output_ready_tx.send(());
        }
    });
    let (lifecycle_tx, lifecycle_rx) = mpsc::channel();
    let lifecycle: crate::agent_subprocess::ProcessLifecycleSink = Arc::new(move |event| {
        let _ = lifecycle_tx.send(event);
    });

    struct PipeShimWorkerGuard {
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
        worker: Option<
            std::thread::JoinHandle<Result<crate::agent_subprocess::AgentSubprocessOutput, String>>,
        >,
    }
    impl Drop for PipeShimWorkerGuard {
        fn drop(&mut self) {
            self.cancelled
                .store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    let paths = fixture.paths.clone();
    let session = fixture.session.clone();
    let cwd = fixture.repo.clone();
    let driver_for_worker = driver.clone();
    let mut worker = PipeShimWorkerGuard {
        cancelled: cancelled.clone(),
        worker: Some(thread::spawn(move || {
            super::spawn_assigned_external_program_with_lifecycle(
                &paths,
                &session,
                &authority,
                driver_for_worker,
                &expected_sha256,
                args,
                cwd,
                vec![
                    ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
                    ("GCM_INTERACTIVE".to_string(), "never".to_string()),
                ],
                Box::new(std::io::empty()),
                Some(Duration::from_secs(60)),
                Some(cancel_check),
                Some(output_sink),
                Some(lifecycle),
            )
        })),
    };

    let started = lifecycle_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("pipe-shim driver must start before the cancellation probe");
    let driver_pid = match started {
        crate::agent_subprocess::ProcessLifecycleEvent::Started { pid } => pid,
        other => panic!("expected driver start event, got {other:?}"),
    };
    let ready = output_ready_rx.recv_timeout(Duration::from_secs(30));
    if ready.is_err() {
        cancelled.store(true, Ordering::SeqCst);
        let result = worker
            .worker
            .take()
            .expect("worker handle")
            .join()
            .unwrap_or_else(|payload| {
                panic!(
                    "pipe-shim worker panicked before readiness: {}",
                    pipe_shim_panic_message(payload)
                )
            });
        panic!("contained pipe-shim script never published TREE_READY: {result:?}");
    }
    let marker_deadline = Instant::now() + Duration::from_secs(10);
    let pids = loop {
        if let Ok(bytes) = std::fs::read(&marker_path) {
            break serde_json::from_slice::<PipeShimProcessPids>(&bytes)
                .expect("read atomic pipe-shim process tree marker");
        }
        if Instant::now() >= marker_deadline {
            cancelled.store(true, Ordering::SeqCst);
            let result = worker
                .worker
                .take()
                .expect("worker handle")
                .join()
                .unwrap_or_else(|payload| {
                    panic!(
                        "pipe-shim worker panicked before PID marker: {}",
                        pipe_shim_panic_message(payload)
                    )
                });
            panic!("TREE_READY arrived without a PID marker: {result:?}");
        }
        thread::sleep(Duration::from_millis(20));
    };
    assert!(
        pids.root > 0 && pids.child > 0 && pids.grandchild > 0,
        "invalid process PIDs: {pids:?}"
    );
    assert_ne!(pids.root, pids.child);
    assert_ne!(pids.root, pids.grandchild);
    assert_ne!(pids.child, pids.grandchild);

    let expected = [
        (driver_pid, None, "pipe-compat-probe.exe"),
        (pids.root, Some(driver_pid), "bun.exe"),
        (pids.child, Some(pids.root), "bun.exe"),
        (pids.grandchild, Some(pids.child), "bun.exe"),
    ];
    let before = pipe_shim_process_snapshot().expect("query process list before cancellation");
    let identities = expected.map(|(pid, parent, image)| {
        let entry = before
            .iter()
            .find(|entry| entry.pid == pid)
            .unwrap_or_else(|| {
                panic!("captured PID {pid} was not live before cancellation: {before:?}")
            });
        assert!(
            entry.image.eq_ignore_ascii_case(image),
            "PID {pid} image mismatch: {entry:?}"
        );
        if let Some(parent) = parent {
            assert_eq!(
                entry.parent_pid, parent,
                "PID {pid} parent mismatch: {entry:?}"
            );
        }
        PipeShimProcessIdentity {
            pid,
            parent_pid: entry.parent_pid,
            image: entry.image.clone(),
            creation_time: pipe_shim_process_creation_time(pid),
        }
    });

    cancelled.store(true, Ordering::SeqCst);
    let output = worker
        .worker
        .take()
        .expect("worker handle")
        .join()
        .unwrap_or_else(|payload| {
            panic!(
                "cancellation worker panicked: {}",
                pipe_shim_panic_message(payload)
            )
        })
        .unwrap_or_else(|error| panic!("contained pipe-shim cancellation failed: {error}"));
    assert_eq!(output.exit_code, Some(137), "{output:?}");
    for marker in [
        "cancel-root-stdout-marker",
        "cancel-child-stdout-marker",
        "cancel-grandchild-stdout-marker",
    ] {
        assert!(
            output.stdout.contains(marker),
            "missing retained stdout marker {marker}: {output:?}"
        );
    }
    for marker in [
        "cancel-root-stderr-marker",
        "cancel-child-stderr-marker",
        "cancel-grandchild-stderr-marker",
    ] {
        assert!(
            output.stderr.contains(marker),
            "missing retained stderr marker {marker}: {output:?}"
        );
    }

    let deadline = Instant::now() + Duration::from_secs(15);
    let remaining = loop {
        let snapshot = pipe_shim_process_snapshot().expect("query process list after cancellation");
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
        "captured process IDs survived cancellation: {remaining:?}"
    );
    let exited = lifecycle_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("driver root exit event");
    assert_eq!(
        exited,
        crate::agent_subprocess::ProcessLifecycleEvent::RootExited {
            pid: driver_pid,
            exit_code: Some(137)
        }
    );
}

#[derive(Debug, serde::Deserialize)]
struct PipeShimProcessPids {
    root: u32,
    child: u32,
    grandchild: u32,
}

#[derive(Debug)]
struct PipeShimProcessIdentity {
    pid: u32,
    parent_pid: u32,
    image: String,
    creation_time: Option<u64>,
}

#[derive(Debug)]
struct PipeShimProcessEntry {
    pid: u32,
    parent_pid: u32,
    image: String,
}

struct PipeShimSnapshotHandle(windows_sys::Win32::Foundation::HANDLE);
impl Drop for PipeShimSnapshotHandle {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

fn pipe_shim_process_snapshot() -> Result<Vec<PipeShimProcessEntry>, String> {
    use windows_sys::Win32::{
        Foundation::{GetLastError, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        },
    };

    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(format!("CreateToolhelp32Snapshot failed: {}", unsafe {
            GetLastError()
        }));
    }
    let snapshot = PipeShimSnapshotHandle(raw);
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    if unsafe { Process32FirstW(snapshot.0, &mut entry) } == 0 {
        return Err(format!("Process32FirstW failed: {}", unsafe {
            GetLastError()
        }));
    }
    let mut processes = Vec::new();
    loop {
        let length = entry
            .szExeFile
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(entry.szExeFile.len());
        processes.push(PipeShimProcessEntry {
            pid: entry.th32ProcessID,
            parent_pid: entry.th32ParentProcessID,
            image: String::from_utf16_lossy(&entry.szExeFile[..length]),
        });
        if unsafe { Process32NextW(snapshot.0, &mut entry) } == 0 {
            break;
        }
    }
    Ok(processes)
}

fn pipe_shim_process_creation_time(pid: u32) -> Option<u64> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME},
        System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };

    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut creation: FILETIME = std::mem::zeroed();
        let mut exit: FILETIME = std::mem::zeroed();
        let mut kernel: FILETIME = std::mem::zeroed();
        let mut user: FILETIME = std::mem::zeroed();
        let result =
            if GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user) != 0 {
                Some(((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64)
            } else {
                None
            };
        CloseHandle(process);
        result
    }
}

fn pipe_shim_same_process_is_present(
    identity: &PipeShimProcessIdentity,
    snapshot: &[PipeShimProcessEntry],
) -> bool {
    let Some(entry) = snapshot.iter().find(|entry| entry.pid == identity.pid) else {
        return false;
    };
    if let Some(creation_time) = identity.creation_time {
        return pipe_shim_process_creation_time(identity.pid)
            .is_none_or(|current| current == creation_time);
    }
    entry.parent_pid == identity.parent_pid && entry.image.eq_ignore_ascii_case(&identity.image)
}

fn pipe_shim_stage_artifacts(
    fixture: &Fixture,
    source: &std::path::Path,
) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    std::fs::write(fixture.repo.join("pipe-poc-mode.txt"), "native-quiet").unwrap();
    std::fs::remove_file(
        crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
            &fixture.paths.data_root,
        ),
    )
    .unwrap();
    let artifact_root = source.join("src-tauri/target/pipe-compatibility-poc");
    let driver = fixture.repo.join("pipe-compat-probe.exe");
    let dll = fixture.repo.join("pipe-compat.dll");
    let script = fixture.repo.join("stdio-poc.mjs");
    std::fs::copy(artifact_root.join("pipe-compat-probe.exe"), &driver)
        .expect("build the diagnostic pipe driver first with bun run docs/diagnostics/pipe-compatibility-poc/build.ts");
    std::fs::copy(artifact_root.join("pipe-compat.dll"), &dll)
        .expect("copy diagnostic pipe DLL into the fixture workspace");
    std::fs::copy(
        source.join("docs/diagnostics/pipe-compatibility-poc/stdio-poc.mjs"),
        &script,
    )
    .expect("copy pipe-shim Bun probe script");
    (driver, dll, script)
}

fn pipe_shim_command_line(
    bun: &std::path::Path,
    script: &std::path::Path,
    extra: &[String],
) -> String {
    std::iter::once(bun.to_string_lossy().into_owned())
        .chain(std::iter::once(script.to_string_lossy().into_owned()))
        .chain(extra.iter().cloned())
        .map(|argument| pipe_shim_quote_arg(&argument))
        .collect::<Vec<_>>()
        .join(" ")
}

fn pipe_shim_quote_arg(value: &str) -> String {
    // These fixture arguments are modes or complete Windows filenames.
    assert!(!value.contains('"') && !value.ends_with('\\'));
    format!("\"{value}\"")
}

fn pipe_shim_panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|value| (*value).to_string())
        })
        .unwrap_or_else(|| "unknown thread panic".to_string())
}
