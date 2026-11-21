//! Literal C54 CD executed cases — batches 1 and 2 (P01–P12, T01–T09).
//!
//! Sources (preserved byte-for-byte in ST Main):
//! `the_cave/convergence_resume/CD_C54_AB_RECEIPT.md` (P01–P06, sha256
//! c7669e03793ddf88…), `the_cave/convergence_resume/CD_C54_BATCH2_RECEIPT.md`
//! (P07–P12 + T01–T09 + non-mutation proof, source sha256
//! 1c43fc09f8469755…). Every expected value below is copied from those
//! observed CD records — public `grep` builtin through the broker — not
//! reconstructed from inventory keys or source inference.
//!
//! Vector constructions are the peer-agreed B4 fixtures, independently
//! re-derived and sha256-verified on 2026-10-10:
//! - A: `needle\n` + 3065 x-bytes + NUL `\n` (NUL@3072)
//! - B: `needle\n` + 81913 x-bytes + NUL `\n` (NUL@81920)
//! - C: 71680 x-bytes + NUL `\n` + `needle\n` (NUL@143360, match AFTER NUL)
//! - D: vector B with the single NUL replaced by `x` (NUL-free control)
use flint_runtime::{ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions};
use std::collections::BTreeMap;

struct Case {
    id: &'static str,
    script: String,
    want_status: i32,
    want_stdout: &'static str,
    want_stderr: &'static str,
}

fn case(id: &'static str, script: &str, want_status: i32, want_stdout: &'static str, want_stderr: &'static str) -> Case {
    Case { id, script: script.into(), want_status, want_stdout, want_stderr }
}

fn vec_a() -> Vec<u8> {
    let mut bytes = b"needle\n".to_vec();
    bytes.extend(std::iter::repeat_n(b'x', 3065));
    bytes.extend(b"\x00\n");
    bytes
}

fn vec_b() -> Vec<u8> {
    let mut bytes = b"needle\n".to_vec();
    bytes.extend(std::iter::repeat_n(b'x', 81913));
    bytes.extend(b"\x00\n");
    bytes
}

fn vec_c() -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend(std::iter::repeat_n(b'x', 71680));
    bytes.extend(b"\x00\n");
    bytes.extend(b"needle\n");
    bytes
}

fn vec_d() -> Vec<u8> {
    let mut bytes = b"needle\n".to_vec();
    bytes.extend(std::iter::repeat_n(b'x', 81913));
    bytes.extend(b"x\n");
    bytes
}

/// ws_std miniature workspace from the batch-2 receipt:
/// a.txt needle on line 2, b.txt needle twice, b.bin binary match,
/// sub/c.txt no match.
fn std_tree() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("d/a.txt", b"alpha\nneedle\nomega\n".to_vec()),
        ("d/b.txt", b"needle twice\nsecond needle\n".to_vec()),
        ("d/b.bin", b"a\x00needle\n".to_vec()),
        ("d/sub/c.txt", b"nothing here\n".to_vec()),
    ]
}

/// ws_exdir variant: the excluded subtree contains a matching file, so a
/// real prune (T06) must hide it.
fn exdir_tree() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("d/a.txt", b"alpha\nneedle\nomega\n".to_vec()),
        ("d/b.txt", b"needle twice\nsecond needle\n".to_vec()),
        ("d/b.bin", b"a\x00needle\n".to_vec()),
        ("d/sub/c.txt", b"needle in sub\n".to_vec()),
    ]
}

/// ws_ctx variant: seven lines, needle at 3 and 6 (T08).
fn ctx_file() -> Vec<(&'static str, Vec<u8>)> {
    vec![("d/e.txt", b"l1\nl2\nneedle\nl4\nl5\nneedle\nl7\n".to_vec())]
}

async fn run_case(batch: &str, tree: Vec<(&'static str, Vec<u8>)>, case: &Case) -> String {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    for (path, bytes) in &tree {
        let target = root.path().join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&target, bytes).unwrap();
    }
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: root.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    let result = host
        .runtime()
        .execute(ExecutionRequest {
            script: case.script.clone(),
            cwd: root.path().into(),
            state_root: state.path().into(),
            environment: BTreeMap::new(),
            limits: ExecutionLimits::default(),
            correlation: BTreeMap::new(),
        })
        .await
        .unwrap();
    // grep is an owned builtin; no external capability routing may appear.
    assert!(
        !result.evidence.iter().any(|event| event.kind == "capability_resolution"),
        "{} external routing",
        case.id
    );
    // ST-side input non-mutation, mirroring CD's NON_MUTATION_PROOF.
    for (path, bytes) in &tree {
        assert_eq!(
            std::fs::read(root.path().join(path)).unwrap(),
            bytes.as_slice(),
            "{} modified fixture {}",
            case.id,
            path
        );
    }
    let got_stdout = String::from_utf8_lossy(&result.stdout.retained).into_owned();
    let got_stderr = String::from_utf8_lossy(&result.stderr.retained).into_owned();
    println!(
        "{}",
        serde_json::json!({
            "batch": batch,
            "id": case.id,
            "script": case.script,
            "outcome": result.outcome,
            "status": result.shell_exit_code,
            "stdout": got_stdout,
            "stderr": got_stderr,
            "error": result.runtime_error,
        })
    );
    if result.outcome != ExecutionOutcome::Completed
        || result.shell_exit_code != Some(case.want_status)
        || result.stdout.retained != case.want_stdout.as_bytes()
        || result.stderr.retained != case.want_stderr.as_bytes()
        || result.runtime_error.is_some()
    {
        format!(
            "{}: wanted status={}, stdout={:?}, stderr={:?}; got outcome={:?} status={:?}, stdout={:?}, stderr={:?}, error={:?}",
            case.id,
            case.want_status,
            case.want_stdout,
            case.want_stderr,
            result.outcome,
            result.shell_exit_code,
            got_stdout,
            got_stderr,
            result.runtime_error
        )
    } else {
        String::new()
    }
}

#[tokio::test]
async fn c54_probe_matrix() {
    // (fixture tree, case) queue; every case runs in its own fresh tempdir.
    let mut queue = Vec::new();

    // ---- Batch 1: vectors A/B (CD_C54_AB_RECEIPT.md, observed 2026-10-10) ----
    for (id, script, file, bytes, status, stdout) in [
        ("P01", "grep needle a/vec.bin", "a/vec.bin", vec_a(), 0, "Binary file a/vec.bin matches\n"),
        ("P02", "grep -c needle a/vec.bin", "a/vec.bin", vec_a(), 0, "1\n"),
        ("P03", "grep -a needle a/vec.bin", "a/vec.bin", vec_a(), 0, "needle\n"),
        ("P04", "grep needle b/vec.bin", "b/vec.bin", vec_b(), 0, "Binary file b/vec.bin matches\n"),
        ("P05", "grep -c needle b/vec.bin", "b/vec.bin", vec_b(), 0, "1\n"),
        ("P06", "grep -a needle b/vec.bin", "b/vec.bin", vec_b(), 0, "needle\n"),
    ] {
        queue.push((vec![(file, bytes)], case(id, script, status, stdout, "")));
    }

    // ---- Batch 2: vectors C/D (P07–P12) ----
    for (id, script, file, bytes, status, stdout) in [
        ("P07", "grep needle c.bin", "c.bin", vec_c(), 0, "Binary file c.bin matches\n"),
        ("P08", "grep -c needle c.bin", "c.bin", vec_c(), 0, "1\n"),
        ("P09", "grep -a needle c.bin", "c.bin", vec_c(), 0, "needle\n"),
        ("P10", "grep needle d.txt", "d.txt", vec_d(), 0, "needle\n"),
        ("P11", "grep -c needle d.txt", "d.txt", vec_d(), 0, "1\n"),
        ("P12", "grep -a needle d.txt", "d.txt", vec_d(), 0, "needle\n"),
    ] {
        queue.push((vec![(file, bytes)], case(id, script, status, stdout, "")));
    }

    // ---- Batch 2: recursive set (T01–T09) ----
    queue.push((std_tree(), case("T01", "grep -rn needle d", 0,
        "d/a.txt:2:needle\nBinary file d/b.bin matches\nd/b.txt:1:needle twice\nd/b.txt:2:second needle\n", "")));
    queue.push((std_tree(), case("T02", "grep -r needle d", 0,
        "d/a.txt:needle\nBinary file d/b.bin matches\nd/b.txt:needle twice\nd/b.txt:second needle\n", "")));
    queue.push((std_tree(), case("T03", "grep -r zzzz d", 1, "", "")));
    queue.push((std_tree(), case("T04", "grep -rc needle d", 0,
        "d/a.txt:1\nd/b.bin:1\nd/b.txt:2\nd/sub/c.txt:0\n", "")));
    queue.push((std_tree(), case("T05", "grep -rn --include='*.txt' needle d", 0,
        "d/a.txt:2:needle\nd/b.txt:1:needle twice\nd/b.txt:2:second needle\n", "")));
    queue.push((exdir_tree(), case("T06", "grep -rn --exclude-dir=sub needle d", 0,
        "d/a.txt:2:needle\nBinary file d/b.bin matches\nd/b.txt:1:needle twice\nd/b.txt:2:second needle\n", "")));
    queue.push((std_tree(), case("T07", "grep needle d", 2, "", "grep: d: Is a directory\n")));
    queue.push((ctx_file(), case("T08", "grep -n -A1 needle d/e.txt", 0,
        "3:needle\n4-l4\n--\n6:needle\n7-l7\n", "")));
    queue.push((Vec::new(), case("T09", "printf 'a\\0needle\\n' | grep needle", 0,
        "Binary file (standard input) matches\n", "")));

    let mut mismatches: Vec<String> = Vec::new();
    for (tree, probe) in &queue {
        let mismatch = run_case("c54", tree.clone(), probe).await;
        if !mismatch.is_empty() {
            mismatches.push(mismatch);
        }
    }
    assert!(
        mismatches.is_empty(),
        "C54 parity mismatches:\n{}",
        mismatches.join("\n")
    );
}
