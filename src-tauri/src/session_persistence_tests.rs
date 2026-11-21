//! Windows session replacement contracts and actual Vite HTTP regressions.
use super::*;
use std::{cell::RefCell, io::{BufRead, BufReader, Write}, os::windows::process::CommandExt,
    process::{Child, Command, Stdio}, sync::mpsc, time::Duration};

thread_local! {
    static RECORDS: RefCell<Option<Vec<Value>>> = const { RefCell::new(None) };
}
pub(crate) fn record_operation(api: &str, flags: u32, target: &Path, elapsed: Duration, error: Option<i32>) {
    RECORDS.with(|records| {
        if let Some(records) = records.borrow_mut().as_mut() {
            records.push(json!({"api": api, "flags": flags, "target": target, "nativeError": error, "durationUs": elapsed.as_micros(), "completedEpochUs": SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros(), "pid": std::process::id()}));
        }
    });
}
fn capture() { RECORDS.with(|records| *records.borrow_mut() = Some(Vec::new())); }
fn take() -> Vec<Value> { RECORDS.with(|records| records.borrow_mut().take().unwrap_or_default()) }
fn emit(value: Value) { println!("SESSION_PERSISTENCE_RESULT {value}"); }
fn fixture() -> (tempfile::TempDir, CodeDwellerPaths, String) {
    let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/session-persistence-tests");
    fs::create_dir_all(&parent).unwrap();
    let root = tempfile::Builder::new().prefix("production-").tempdir_in(parent).unwrap();
    let paths = CodeDwellerPaths::from_roots(root.path().join("data"), "investigation".to_string(), root.path().join("source"));
    paths.ensure_directories().unwrap();
    ensure_session(&paths, "sess-production-parent", "Parent").unwrap();
    let mut id = String::new();
    for _ in 0..5 {
        id = create_legacy_run_session_fixture(&paths, "sess-production-parent", "CODING", "Session persistence regression").unwrap().session_id;
    }
    for index in 0..19 {
        append_owned_assistant_message(&paths, &id, PersistedMessage::agent_turn(format!("fixture-{index}"), "assistant", "x".repeat(32_000))).unwrap();
    }
    mark_run_working(&paths, &id, &id, "live-assistant").unwrap();
    register_live_run_turn(&id, &id, "live-assistant");
    (root, paths, id)
}
fn disk(paths: &CodeDwellerPaths, id: &str) -> Value {
    let target = session_path(paths, id).unwrap();
    let data = read_session_file(&target).unwrap();
    let temps = fs::read_dir(&paths.sessions).unwrap().filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&format!("{id}.tmp-"))).count();
    json!({"bytes": target.metadata().unwrap().len(), "revision": data.revision, "status": data.run.unwrap().status.as_str(), "messages": data.messages.len(), "temps": temps})
}
fn stream(paths: &CodeDwellerPaths, id: &str, rounds: usize, cadence: Duration) -> (Vec<Value>, Option<String>) {
    capture();
    let mut failure = None;
    for ordinal in 0..rounds {
        let result = checkpoint_run_token(paths, id, "content", &format!("streamed update {ordinal}\n"))
            .and_then(|_| flush_live_run_turn(paths, id, false));
        if let Err(error) = result { failure = Some(format!("{error:?}")); break; }
        std::thread::sleep(cadence);
    }
    (take(), failure)
}
fn retire(paths: &CodeDwellerPaths, id: &str, failed: bool) -> Value {
    let flush = flush_live_run_turn(paths, id, true);
    if failed {
        append_run_message(paths, id, PersistedMessage::agent_turn("run-failure", "assistant", "Synthetic reproduction failure")).unwrap();
        set_run_status(paths, id, RunStatus::Failed).unwrap();
    }
    json!({"flush": format!("{flush:?}"), "disk": disk(paths, id)})
}

#[test]
fn replacement_failure_records_operation_without_session_content() {
    let (_root, paths, id) = fixture();
    let log = paths.logs.join("session-persistence-failures.jsonl");
    assert!(!log.exists(), "successful writes must not emit failure diagnostics");
    let target = session_path(&paths, &id).unwrap();
    let mut data = read_session_file(&target).unwrap();
    data.title = "must-not-appear-in-diagnostic".to_string();
    let mut permissions = target.metadata().unwrap().permissions();
    permissions.set_readonly(true); fs::set_permissions(&target, permissions.clone()).unwrap();
    let result = write_session_atomic(&paths, &mut data);
    permissions.set_readonly(false); fs::set_permissions(&target, permissions).unwrap();
    assert!(result.is_err());
    let text = fs::read_to_string(log).expect("failed commit must record its operation");
    assert!(!text.contains("must-not-appear-in-diagnostic"));
    let event: Value = serde_json::from_str(text.trim()).unwrap();
    assert_eq!(event["type"], "sessionPersistenceFailed");
    assert_eq!(event["sessionId"], id);
    assert_eq!(event["revision"], data.revision);
    assert_eq!(event["nativeError"], 5);
    assert_eq!(event["operation"], "SetFileInformationByHandle(FileRenameInfoEx)");
    assert!(event["targetState"]["readonly"].as_bool().unwrap());
    assert!(event["pid"].as_u64().unwrap() > 0);
    assert!(event["threadId"].as_u64().unwrap() > 0);
}

#[test]
fn session_replacement_keeps_a_normal_reader_snapshot_with_long_unicode_paths() {
    use std::io::Read;
    let (_root, mut paths, id) = fixture();
    let old = session_path(&paths, &id).unwrap();
    paths.sessions = paths.sessions.join("日本語-session").join("long-parent-".repeat(20));
    fs::create_dir_all(&paths.sessions).unwrap();
    let target = session_path(&paths, &id).unwrap();
    fs::copy(old, &target).unwrap();
    let before = fs::read(&target).unwrap();
    let mut reader = File::open(&target).unwrap();
    let mut data = read_session_file(&target).unwrap();
    data.title = "After replacement".to_string();
    capture();
    write_session_atomic(&paths, &mut data).unwrap();
    let records = take();
    assert!(records.iter().any(|record| record["api"] == "SetFileInformationByHandle(FileRenameInfoEx)" && record["nativeError"].is_null()));
    let mut retained = Vec::new(); reader.read_to_end(&mut retained).unwrap();
    assert_eq!(retained, before);
    assert_eq!(read_session_file(&target).unwrap().title, "After replacement");
    drop(reader);
}

#[test]
fn replacement_failure_identifies_target_parent_resolution() {
    let (_root, paths, id) = fixture();
    let source = session_path(&paths, &id).unwrap();
    let target = paths.sessions.join("absent-parent/sess-missing.json");
    let failure = crate::tool_loop::replace_session_staged(&source, &target).unwrap_err();
    assert_eq!(failure.operation, "canonicalize_target_parent");
    assert!(failure.error.raw_os_error().is_some());
    assert!(source.is_file());
}

#[test]
fn failed_replacement_preserves_both_files_and_releases_the_source_handle() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_root, paths, id) = fixture();
    let target = session_path(&paths, &id).unwrap();
    let before = fs::read(&target).unwrap();
    let staged = paths.sessions.join("replacement.tmp");
    fs::write(&staged, b"replacement bytes").unwrap();
    let mut permissions = target.metadata().unwrap().permissions();
    permissions.set_readonly(true); fs::set_permissions(&target, permissions.clone()).unwrap();
    let result = crate::tool_loop::replace_session_staged(&staged, &target);
    permissions.set_readonly(false); fs::set_permissions(&target, permissions).unwrap();
    let failure = result.unwrap_err();
    assert_eq!(failure.initial_move_error, Some(5));
    assert_eq!(failure.error.raw_os_error(), Some(5));
    assert_eq!(fs::read(&target).unwrap(), before);
    assert_eq!(fs::read(&staged).unwrap(), b"replacement bytes");
    // Exclusive reopen after the failure detects a leaked DELETE-access source handle.
    drop(File::options().write(true).share_mode(0).open(&staged).unwrap());
}

#[test]
fn diagnostic_output_failure_does_not_replace_the_commit_error() {
    let (_root, mut paths, id) = fixture();
    paths.logs = paths.data_root.join("not-a-log-directory");
    fs::write(&paths.logs, b"blocked").unwrap();
    let target = session_path(&paths, &id).unwrap();
    let mut data = read_session_file(&target).unwrap();
    let before = fs::read(&target).unwrap();
    let mut permissions = target.metadata().unwrap().permissions();
    permissions.set_readonly(true); fs::set_permissions(&target, permissions.clone()).unwrap();
    let result = write_session_atomic(&paths, &mut data);
    permissions.set_readonly(false); fs::set_permissions(&target, permissions).unwrap();
    assert!(format!("{:?}", result.unwrap_err()).contains("commit session: Access is denied. (os error 5)"));
    assert_eq!(fs::read(target).unwrap(), before);
}

#[test]
fn replacement_cannot_remove_a_destination_directory() {
    let (_root, paths, _) = fixture();
    let staged = paths.sessions.join("replacement.tmp");
    let target = paths.sessions.join("destination-directory");
    fs::write(&staged, b"new").unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep.txt"), b"original").unwrap();
    assert!(crate::tool_loop::replace_session_staged(&staged, &target).is_err());
    assert_eq!(fs::read(staged).unwrap(), b"new");
    assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"original");
}

struct ChildGuard(Child);
impl Drop for ChildGuard { fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); } }

#[test]
#[ignore = "requires Node/Vite; run bun scripts/test-session-persistence.mjs"]
fn vite_fallback_and_checkpoint() {
    vite_case(true, false);
}

#[test]
#[ignore = "requires Node/Vite; run bun scripts/test-session-persistence.mjs"]
fn vite_idle_control_and_checkpoint() {
    vite_case(false, false);
}

#[test]
#[ignore = "requires Node/Vite; run bun scripts/test-session-persistence.mjs"]
fn vite_correlates_a_genuine_commit_failure() {
    vite_case(true, true);
}

fn vite_case(read: bool, deny_replace: bool) {
    let (_root, paths, id) = fixture();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    // Match the application's actual Vite runtime (Node); Bun drives the outer test runner.
    let child = Command::new("node")
        .arg(repo.join("scripts/lib/session-persistence-reader.mjs"))
        .arg(&paths.data_root).arg(&id).arg(if read { "read" } else { "idle" }).current_dir(repo)
        .env("CODE_DWELLER_APP_DATA_ROOT", &paths.data_root).env("CODE_DWELLER_SOURCE_ROOT", &paths.source_root)
        .creation_flags(0x08000000).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let mut child = ChildGuard(child);
    let stdout = child.0.stdout.take().unwrap();
    let (ready_tx, ready_rx) = mpsc::channel(); let (done_tx, done_rx) = mpsc::channel();
    let (final_tx, final_rx) = mpsc::channel();
    let output = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let line = line.unwrap();
            if line.starts_with("VITE_READY ") { ready_tx.send(line).unwrap(); }
            else if line.starts_with("VITE_DONE ") { done_tx.send(line).unwrap(); }
            else if let Some(value) = line.strip_prefix("VITE_FINAL ") { final_tx.send(serde_json::from_str::<Value>(value).unwrap()).unwrap(); }
        }
    });
    let ready = ready_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    let target = session_path(&paths, &id).unwrap();
    let mut permissions = target.metadata().unwrap().permissions();
    if deny_replace { permissions.set_readonly(true); fs::set_permissions(&target, permissions.clone()).unwrap(); }
    child.0.stdin.as_mut().unwrap().write_all(b"start\n").unwrap();
    let (records, failure) = stream(&paths, &id, 60, Duration::from_millis(100));
    let done = done_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    if deny_replace { permissions.set_readonly(false); fs::set_permissions(&target, permissions).unwrap(); }
    child.0.stdin.as_mut().unwrap().write_all(b"finish\n").unwrap();
    let final_view = final_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(final_view["sessionId"], id);
    assert_eq!(final_view["revision"], read_session_file(&target).unwrap().revision);
    assert_eq!(final_view["catalogHasSession"], true);
    let native_log = final_view["logs"]["session-persistence-failures.jsonl"].as_array().unwrap();
    let vite_log = final_view["logs"]["vite-session-persistence-failures.jsonl"].as_array().unwrap();
    if deny_replace {
        assert!(failure.is_some());
        assert_eq!(native_log.len(), 1); assert_eq!(vite_log.len(), 1);
        assert_eq!(native_log[0]["attemptId"], vite_log[0]["attemptId"]);
        assert_eq!(native_log[0]["operation"], "SetFileInformationByHandle(FileRenameInfoEx)");
        assert_eq!(native_log[0]["pid"], vite_log[0]["nativePid"]);
    } else { assert!(native_log.is_empty()); assert!(vite_log.is_empty()); }
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() { break status; }
        assert!(Instant::now() < deadline); std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success()); output.join().unwrap();
    let after = retire(&paths, &id, failure.is_some());
    emit(json!({"case": if deny_replace { "vite_correlates_a_genuine_commit_failure" } else if read { "vite_fallback_and_checkpoint" } else { "vite_idle_control_and_checkpoint" }, "ready": ready, "done": done, "finalView": final_view, "records": records, "failure": failure, "after": after}));
    assert!(deny_replace || failure.is_none(), "Vite session reads must not interfere with session persistence");
}
