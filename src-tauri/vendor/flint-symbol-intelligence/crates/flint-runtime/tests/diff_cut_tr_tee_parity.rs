//! Literal C40/C41 CD executed cases.
//!
//! Pinned reference source: `the_cave/diff_cut_tr_tee_reference/`
//! `CD_C40_C41_EXECUTION_RECEIPT.md` (12,337 B,
//! sha256 42e9f59df733ae4e0b65ea21ac4b7101b9973524e4bb4401f5e1766253982aeb),
//! produced on CD main 0be9b8f6 with coreutils.rs 90fa39f7 and builtins.rs
//! d01e1272. Every case below is copied from that executed receipt — 83
//! observed results, zero mismatches on CD's first run — not reconstructed
//! from inventory keys.
//!
//! Two CD contracts are asserted here that are easy to lose:
//!   * `diff`/`cut`/`tr` unknown-flag and bad-class refusals carry
//!     `construct = None`, while `cut with multiple files` and `tee`'s flag
//!     rejection carry a construct through the shared rejector.
//!   * `tee` writes are real filesystem effects, asserted by reading the
//!     targets back after execution.
use flint_core::error::ErrorCode;
use flint_runtime::{ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions};
use std::collections::BTreeMap;
use std::path::Path;

/// What one observed case must produce.
enum Expect {
    /// A completed command: exact status, stdout and stderr.
    Ok { status: i32, stdout: String, stderr: String },
    /// A refusal carrying a construct through the shared rejector.
    Refusal { construct: String },
    /// A refusal with `construct = None` and an exact message.
    Plain { message: String },
    /// An operational Flint error. Host-dependent text is pinned by code plus
    /// substrings rather than a literal message (FLINT-CD-003).
    Runtime { code: ErrorCode, contains: Vec<String> },
}

struct Case {
    id: String,
    script: String,
    /// Created before the run and asserted unchanged afterwards.
    files: Vec<(String, String)>,
    /// Created before the run and allowed to change.
    preset: Vec<(String, String)>,
    /// Expected on-disk state after the run; `None` means must not exist.
    after: Vec<(String, Option<String>)>,
    expect: Expect,
}

fn case(id: &str, script: &str, expect: Expect) -> Case {
    Case {
        id: id.into(),
        script: script.into(),
        files: Vec::new(),
        preset: Vec::new(),
        after: Vec::new(),
        expect,
    }
}

impl Case {
    fn files(mut self, files: &[(&str, &str)]) -> Self {
        self.files = files.iter().map(|(p, b)| (p.to_string(), b.to_string())).collect();
        self
    }
    fn preset(mut self, preset: &[(&str, &str)]) -> Self {
        self.preset = preset.iter().map(|(p, b)| (p.to_string(), b.to_string())).collect();
        self
    }
    fn after(mut self, after: &[(&str, Option<&str>)]) -> Self {
        self.after = after
            .iter()
            .map(|(p, b)| (p.to_string(), b.map(str::to_string)))
            .collect();
        self
    }
}

fn ok(status: i32, stdout: &str, stderr: &str) -> Expect {
    Expect::Ok { status, stdout: stdout.into(), stderr: stderr.into() }
}
fn refusal(construct: &str) -> Expect {
    Expect::Refusal { construct: construct.into() }
}
fn plain(message: &str) -> Expect {
    Expect::Plain { message: message.into() }
}
fn runtime(code: ErrorCode, contains: &[&str]) -> Expect {
    Expect::Runtime { code, contains: contains.iter().map(|s| s.to_string()).collect() }
}

async fn run(batch: &str, cases: Vec<Case>) {
    let mut mismatches = Vec::new();
    for entry in cases {
        let root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        for (path, body) in entry.files.iter().chain(entry.preset.iter()) {
            std::fs::write(root.path().join(path), body.as_bytes()).unwrap();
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
                script: entry.script.clone(),
                cwd: root.path().into(),
                state_root: state.path().into(),
                environment: BTreeMap::new(),
                limits: ExecutionLimits::default(),
                correlation: BTreeMap::new(),
            })
            .await
            .unwrap();
        // Every head in this batch is owned, so nothing may route externally.
        assert!(
            !result.evidence.iter().any(|event| event.kind == "capability_resolution"),
            "{} external routing",
            entry.id
        );
        for (path, body) in &entry.files {
            let found = std::fs::read(root.path().join(path)).unwrap();
            assert_eq!(found, body.as_bytes(), "{} modified fixture {}", entry.id, path);
        }
        for (path, wanted) in &entry.after {
            let target = root.path().join(path);
            match wanted {
                Some(body) => {
                    let found = std::fs::read(&target)
                        .unwrap_or_else(|error| panic!("{}: {} unreadable: {error}", entry.id, path));
                    if found != body.as_bytes() {
                        mismatches.push(format!(
                            "{}: {} wanted {:?}, got {:?}",
                            entry.id,
                            path,
                            body,
                            String::from_utf8_lossy(&found)
                        ));
                    }
                }
                None => {
                    if target.exists() {
                        mismatches.push(format!("{}: {} should not exist", entry.id, path));
                    }
                }
            }
        }
        println!(
            "{}",
            serde_json::json!({
                "batch": batch,
                "id": entry.id,
                "script": entry.script,
                "outcome": result.outcome,
                "status": result.shell_exit_code,
                "stdout": String::from_utf8_lossy(&result.stdout.retained),
                "stderr": String::from_utf8_lossy(&result.stderr.retained),
                "error": result.runtime_error,
            })
        );
        match &entry.expect {
            Expect::Ok { status, stdout, stderr } => {
                if result.outcome != ExecutionOutcome::Completed
                    || result.shell_exit_code != Some(*status)
                    || result.stdout.retained != stdout.as_bytes()
                    || result.stderr.retained != stderr.as_bytes()
                    || result.runtime_error.is_some()
                {
                    mismatches.push(format!(
                        "{}: wanted status={status}, stdout={stdout:?}, stderr={stderr:?}; got {:?} status={:?}, stdout={:?}, stderr={:?}, error={:?}",
                        entry.id,
                        result.outcome,
                        result.shell_exit_code,
                        String::from_utf8_lossy(&result.stdout.retained),
                        String::from_utf8_lossy(&result.stderr.retained),
                        result.runtime_error
                    ));
                }
            }
            Expect::Refusal { construct } => {
                let message = format!(
                    "Flint does not support {construct}; rewrite using the supported batch-shell subset"
                );
                let good = result.runtime_error.as_ref().is_some_and(|error| {
                    error.code == ErrorCode::UnsupportedConstruct
                        && error.construct.as_deref() == Some(construct.as_str())
                        && error.message == message
                });
                if !good
                    || result.shell_exit_code.is_some()
                    || !result.stdout.retained.is_empty()
                    || !result.stderr.retained.is_empty()
                {
                    mismatches.push(format!(
                        "{}: wanted unsupported_construct {construct:?}; got {:?}",
                        entry.id, result.runtime_error
                    ));
                }
            }
            Expect::Plain { message } => {
                // Same code as the shared rejector, but no construct field.
                let good = result.runtime_error.as_ref().is_some_and(|error| {
                    error.code == ErrorCode::UnsupportedConstruct
                        && error.construct.is_none()
                        && error.message == *message
                });
                if !good
                    || result.shell_exit_code.is_some()
                    || !result.stdout.retained.is_empty()
                    || !result.stderr.retained.is_empty()
                {
                    mismatches.push(format!(
                        "{}: wanted construct-less refusal {message:?}; got {:?}",
                        entry.id, result.runtime_error
                    ));
                }
            }
            Expect::Runtime { code, contains } => {
                let good = result.runtime_error.as_ref().is_some_and(|error| {
                    error.code == *code && contains.iter().all(|part| error.message.contains(part))
                });
                if !good {
                    mismatches.push(format!(
                        "{}: wanted {code:?} containing {contains:?}; got {:?}",
                        entry.id, result.runtime_error
                    ));
                }
            }
        }
    }
    assert!(mismatches.is_empty(), "{batch} parity mismatches:\n{}", mismatches.join("\n"));
}

#[tokio::test]
async fn c40_diff_probe_matrix() {
    let three = "one\ntwo\nthree\n";
    let changed = "one\n2\nthree\n";
    let base_a: &str = "l01\nl02\nl03\nl04\nl05\nl06\nl07\nl08\nl09\nl10\nl11\nl12\nl13\nl14\nl15\n";
    let right_gap0: &str = "l01\nl02\nr03\nr04\nl05\nl06\nl07\nl08\nl09\nl10\nl11\nl12\nl13\nl14\nl15\n";
    let right_gap4: &str = "l01\nl02\nr03\nl04\nl05\nl06\nl07\nr08\nl09\nl10\nl11\nl12\nl13\nl14\nl15\n";
    let right_gap6: &str = "l01\nl02\nr03\nl04\nl05\nl06\nl07\nl08\nl09\nr10\nl11\nl12\nl13\nl14\nl15\n";
    let right_gap7: &str = "l01\nl02\nr03\nl04\nl05\nl06\nl07\nl08\nl09\nl10\nr11\nl12\nl13\nl14\nl15\n";
    let right_gap9: &str = "l01\nl02\nr03\nl04\nl05\nl06\nl07\nl08\nl09\nl10\nl11\nl12\nr13\nl14\nl15\n";
    let cases = vec![
        case("c40_diff_identical", "diff a.txt same.txt", ok(0, "", ""))
            .files(&[("a.txt", three), ("same.txt", three)]),
        case("c40_diff_unified_change", "diff a.txt b.txt", ok(
            1,
            "--- a.txt\n+++ b.txt\n@@ -1,3 +1,3 @@\n one\n-two\n+2\n three\n",
            "",
        ))
        .files(&[("a.txt", three), ("b.txt", changed)]),
        case("c40_diff_add_at_top", "diff x.txt yx.txt", ok(
            1,
            "--- x.txt\n+++ yx.txt\n@@ -1 +1,2 @@\n+y\n x\n",
            "",
        ))
        .files(&[("x.txt", "x\n"), ("yx.txt", "y\nx\n")]),
        case("c40_diff_labels", "diff --label L --label R a.txt b.txt", ok(
            1,
            "--- L\n+++ R\n@@ -1,3 +1,3 @@\n one\n-two\n+2\n three\n",
            "",
        ))
        .files(&[("a.txt", three), ("b.txt", changed)]),
        // `-u` is accepted and changes nothing: unified is the only mode.
        case("c40_diff_u_flag", "diff -u a.txt b.txt", ok(
            1,
            "--- a.txt\n+++ b.txt\n@@ -1,3 +1,3 @@\n one\n-two\n+2\n three\n",
            "",
        ))
        .files(&[("a.txt", three), ("b.txt", changed)]),
        case(
            "c40_diff_unknown_flag",
            "diff -q a.txt b.txt",
            plain("diff supports unified output only (-u, --label); got -q"),
        )
        .files(&[("a.txt", three), ("b.txt", changed)]),
        case(
            "c40_diff_one_file",
            "diff a.txt",
            ok(1, "", "diff: expected exactly two files\n"),
        )
        .files(&[("a.txt", three)]),
        case(
            "c40_diff_three_files",
            "diff a.txt b.txt same.txt",
            ok(1, "", "diff: expected exactly two files\n"),
        )
        .files(&[("a.txt", three), ("b.txt", changed), ("same.txt", three)]),
        case(
            "c40_diff_label_missing_value",
            "diff a.txt --label",
            runtime(ErrorCode::ExecutionFailed, &["diff: --label requires a value"]),
        )
        .files(&[("a.txt", three)]),
        // Host-dependent: absolute path plus the OS's own wording.
        case(
            "c40_diff_missing_file",
            "diff nope.txt b.txt",
            runtime(ErrorCode::ExecutionFailed, &["Flint could not open", "nope.txt"]),
        )
        .files(&[("b.txt", changed)]),
        case("c40_diff_stdin_left", "printf 'a\\nb\\n' | diff - r.txt", ok(
            1,
            "--- -\n+++ r.txt\n@@ -1,2 +1,2 @@\n a\n-b\n+B\n",
            "",
        ))
        .files(&[("r.txt", "a\nB\n")]),
        case("c40_diff_both_stdin", "printf 'a\\n' | diff - -", ok(0, "", "")),
        case("c40_diff_no_final_newline", "diff a_nonl.txt b_nonl.txt", ok(
            1,
            "--- a_nonl.txt\n+++ b_nonl.txt\n@@ -1,2 +1,2 @@\n a\n-b\n\\ No newline at end of file\n+c\n\\ No newline at end of file\n",
            "",
        ))
        .files(&[("a_nonl.txt", "a\nb"), ("b_nonl.txt", "a\nc")]),
        case("c40_diff_empty_to_content", "diff emp.txt x.txt", ok(
            1,
            "--- emp.txt\n+++ x.txt\n@@ -0,0 +1 @@\n+x\n",
            "",
        ))
        .files(&[("emp.txt", ""), ("x.txt", "x\n")]),
        case(
            "c40_diff_dir_operand",
            "mkdir sub; diff sub b.txt",
            runtime(ErrorCode::ExecutionFailed, &["Flint could not open", "sub"]),
        )
        .files(&[("b.txt", changed)]),
        case(
            "c40_diff_line_cap",
            "diff a.txt big.txt",
            runtime(ErrorCode::ExecutionFailed, &["diff inputs exceed the 20000-line builtin cap"]),
        )
        .files(&[("a.txt", three)]),
        // Context-width ladder: two changes separated by 0 unchanged line(s).
        // Distinguishes DIFF_CONTEXT; the prior bank could not.
        case("c40_ctx_gap0", "diff a.txt b.txt", ok(
            1,
            "--- a.txt\n+++ b.txt\n@@ -1,7 +1,7 @@\n l01\n l02\n-l03\n-l04\n+r03\n+r04\n l05\n l06\n l07\n",
            "",
        ))
        .files(&[("a.txt", base_a), ("b.txt", right_gap0)]),

        // Context-width ladder: two changes separated by 4 unchanged line(s).
        // Distinguishes DIFF_CONTEXT; the prior bank could not.
        case("c40_ctx_gap4", "diff a.txt b.txt", ok(
            1,
            "--- a.txt\n+++ b.txt\n@@ -1,11 +1,11 @@\n l01\n l02\n-l03\n+r03\n l04\n l05\n l06\n l07\n-l08\n+r08\n l09\n l10\n l11\n",
            "",
        ))
        .files(&[("a.txt", base_a), ("b.txt", right_gap4)]),

        // Context-width ladder: two changes separated by 6 unchanged line(s).
        // Distinguishes DIFF_CONTEXT; the prior bank could not.
        case("c40_ctx_gap6", "diff a.txt b.txt", ok(
            1,
            "--- a.txt\n+++ b.txt\n@@ -1,13 +1,13 @@\n l01\n l02\n-l03\n+r03\n l04\n l05\n l06\n l07\n l08\n l09\n-l10\n+r10\n l11\n l12\n l13\n",
            "",
        ))
        .files(&[("a.txt", base_a), ("b.txt", right_gap6)]),

        // Context-width ladder: two changes separated by 7 unchanged line(s).
        // Distinguishes DIFF_CONTEXT; the prior bank could not.
        case("c40_ctx_gap7", "diff a.txt b.txt", ok(
            1,
            "--- a.txt\n+++ b.txt\n@@ -1,6 +1,6 @@\n l01\n l02\n-l03\n+r03\n l04\n l05\n l06\n@@ -8,7 +8,7 @@\n l08\n l09\n l10\n-l11\n+r11\n l12\n l13\n l14\n",
            "",
        ))
        .files(&[("a.txt", base_a), ("b.txt", right_gap7)]),

        // Context-width ladder: two changes separated by 9 unchanged line(s).
        // Distinguishes DIFF_CONTEXT; the prior bank could not.
        case("c40_ctx_gap9", "diff a.txt b.txt", ok(
            1,
            "--- a.txt\n+++ b.txt\n@@ -1,6 +1,6 @@\n l01\n l02\n-l03\n+r03\n l04\n l05\n l06\n@@ -10,6 +10,6 @@\n l10\n l11\n l12\n-l13\n+r13\n l14\n l15\n",
            "",
        ))
        .files(&[("a.txt", base_a), ("b.txt", right_gap9)]),
    ]
    .into_iter()
    .map(|entry| {
        if entry.id == "c40_diff_line_cap" {
            use std::fmt::Write;
            let mut big = String::new();
            for i in 0..20001 { writeln!(big, "line{i}").unwrap(); }
            entry.preset(&[("big.txt", &big)])
        } else {
            entry
        }
    })
    .collect();
    run("C40", cases).await;
}

#[tokio::test]
async fn c41_cut_probe_matrix() {
    let tabbed = "a\tb\tc\n";
    let cases = vec![
        case("c41_cut_fields_delim", "printf 'a:b:c\\n' | cut -d: -f2", ok(0, "b\n", "")),
        case("c41_cut_fields_list", "printf 'a:b:c\\n' | cut -d: -f1,3", ok(0, "a:c\n", "")),
        case("c41_cut_attached_delim", "cut -d, -f2 d.txt", ok(0, "y\n", ""))
            .files(&[("d.txt", "x,y\n")]),
        case("c41_cut_open_range", "cut -f2- t.txt", ok(0, "b\tc\n", "")).files(&[("t.txt", tabbed)]),
        case("c41_cut_fields_pair", "cut -f1,2 t.txt", ok(0, "a\tb\n", "")).files(&[("t.txt", tabbed)]),
        case("c41_cut_chars_range", "printf 'hello\\n' | cut -c2-4", ok(0, "ell\n", "")),
        // `-c` is checked before `-f`, so characters win.
        case(
            "c41_cut_chars_beats_fields",
            "printf 'a:b:c\\n' | cut -c1 -d: -f2",
            ok(0, "a\n", ""),
        ),
        case(
            "c41_cut_s_skips_undelimited",
            "printf 'a\\nb:c\\n' | cut -d: -s -f2",
            ok(0, "c\n", ""),
        ),
        case(
            "c41_cut_keeps_undelimited",
            "printf 'a\\nb:c\\n' | cut -d: -f2",
            ok(0, "a\nc\n", ""),
        ),
        case(
            "c41_cut_no_selector_nonempty",
            "printf 'a\\n' | cut",
            ok(1, "", "cut: you must specify a list of fields (-f) or characters (-c)\n"),
        ),
        // The selector check lives inside the line loop, so empty input never
        // reaches it.
        case("c41_cut_no_selector_empty", "printf '' | cut", ok(0, "", "")),
        case(
            "c41_cut_unknown_flag",
            "cut -x -f1 d.txt",
            plain("cut supports -d -f -c -s; got -x"),
        )
        .files(&[("d.txt", "x,y\n")]),
        // This one DOES carry a construct, unlike the flag refusal above.
        case("c41_cut_multifile_refused", "cut -f1 d.txt d2.txt", refusal("cut with multiple files"))
            .files(&[("d.txt", "x,y\n"), ("d2.txt", "p,q\n")]),
        case("c41_cut_d_missing_value", "cut -d", runtime(
            ErrorCode::ExecutionFailed,
            &["cut: -d requires a value"],
        )),
        case("c41_cut_field_zero", "cut -f0 d.txt", runtime(
            ErrorCode::ExecutionFailed,
            &["cut: invalid field value: 0"],
        ))
        .files(&[("d.txt", "x,y\n")]),
        case(
            "c41_cut_missing_file",
            "cut -f1 nope.txt",
            runtime(ErrorCode::ExecutionFailed, &["Flint could not open", "nope.txt"]),
        ),
        case(
            "c41_cut_dir",
            "mkdir sub; cut -f1 sub",
            runtime(ErrorCode::ExecutionFailed, &["Flint could not open", "sub"]),
        ),
        // A selected field past the end is empty, but the line is still emitted.
        case("c41_cut_field_out_of_range", "cut -f5 ob.txt", ok(0, "\n", ""))
            .files(&[("ob.txt", "a\tb\n")]),
        // CD accepts a multi-char delimiter; GNU does not.
        case("c41_cut_multichar_delimiter", "cut -dXY -f2 m.txt", ok(0, "b\n", ""))
            .files(&[("m.txt", "aXYb\n")]),
        case("c41_cut_stdin_dash", "printf 'p:q\\n' | cut -d: -f2 -", ok(0, "q\n", "")),
        // `-c` positions are characters, not bytes.
        case("c41_cut_utf8_chars", "cut -c2-3 u.txt", ok(0, "βγ\n", ""))
            .files(&[("u.txt", "αβγ\n")]),
    ];
    run("C41-cut", cases).await;
}

#[tokio::test]
async fn c41_tr_probe_matrix() {
    let cases = vec![
        case("c41_tr_case_range", "printf 'hello\\n' | tr a-z A-Z", ok(0, "HELLO\n", "")),
        case("c41_tr_literal_equal", "printf 'abc\\n' | tr abc xyz", ok(0, "xyz\n", "")),
        // A shorter SET2 is padded with its last character.
        case("c41_tr_to_shorter_pads_last", "printf 'abcd\\n' | tr a-d xyz", ok(0, "xyzz\n", "")),
        case("c41_tr_delete_range", "printf 'a1b2c\\n' | tr -d '0-9'", ok(0, "abc\n", "")),
        case("c41_tr_delete_class", "printf 'a1b2\\n' | tr -d '[:digit:]'", ok(0, "ab\n", "")),
        case(
            "c41_tr_class_map",
            "printf 'Abc\\n' | tr '[:lower:]' '[:upper:]'",
            ok(0, "ABC\n", ""),
        ),
        case("c41_tr_escape_tab", "printf 'a\\tb\\n' | tr '\\t' '-'", ok(0, "a-b\n", "")),
        case("c41_tr_missing_operand", "printf 'x\\n' | tr", ok(1, "", "tr: missing operand\n")),
        case("c41_tr_one_set_only", "printf 'x\\n' | tr a", ok(1, "", "tr: missing operand\n")),
        case(
            "c41_tr_unknown_flag",
            "printf 'x\\n' | tr -s a b",
            plain("tr supports SET1 SET2 and -d SET1; got -s"),
        ),
        case(
            "c41_tr_bad_class",
            "printf 'x\\n' | tr '[:punct:]' y",
            plain("tr does not support the [:punct:] class"),
        ),
        // A third operand is silently ignored; GNU errors.
        case("c41_tr_third_set_ignored", "printf 'abc\\n' | tr a b c", ok(0, "bbc\n", "")),
        case("c41_tr_delete_missing_set", "printf 'x\\n' | tr -d", ok(1, "", "tr: missing operand\n")),
        case(
            "c41_tr_empty_set2",
            "printf 'ab\\n' | tr a ''",
            ok(1, "", "tr: when not truncating set1, string2 must be non-empty\n"),
        ),
        // A longer SET2 leaves its tail unused.
        case("c41_tr_to_longer_unused", "printf 'ba\\n' | tr ab yzq", ok(0, "zy\n", "")),
        case("c41_tr_dash_operands", "printf 'a\\n' | tr - -", ok(0, "a\n", "")),
        // `-d` uses SET1 only and ignores SET2.
        case("c41_tr_delete_uses_set1_only", "printf 'abc\\n' | tr -d a b", ok(0, "bc\n", "")),
        // `[:space:]` includes the newline, so the output has no trailing one.
        case(
            "c41_tr_space_class_includes_newline",
            "printf 'a b\\n' | tr '[:space:]' '-'",
            ok(0, "a-b-", ""),
        ),
    ];
    run("C41-tr", cases).await;
}

#[tokio::test]
async fn c41_tee_probe_matrix() {
    let cases = vec![
        case("c41_tee_writes_and_echoes", "printf 'data\\n' | tee out.txt", ok(0, "data\n", ""))
            .after(&[("out.txt", Some("data\n"))]),
        // `-a` appends and never becomes a file of its own.
        case(
            "c41_tee_append_flag",
            "printf 'b\\n' | tee -a out2.txt",
            ok(0, "b\n", ""),
        )
        .preset(&[("out2.txt", "a\n")])
        .after(&[("out2.txt", Some("a\nb\n")), ("-a", None)]),
        case(
            "c41_tee_multiple_targets",
            "printf 'x\\n' | tee m1.txt m2.txt",
            ok(0, "x\n", ""),
        )
        .after(&[("m1.txt", Some("x\n")), ("m2.txt", Some("x\n"))]),
        case("c41_tee_no_operand_echo_only", "printf 'x\\n' | tee", ok(0, "x\n", "")),
        case("c41_tee_overwrites", "printf 'new\\n' | tee ow.txt", ok(0, "new\n", ""))
            .preset(&[("ow.txt", "old\n")])
            .after(&[("ow.txt", Some("new\n"))]),
        // The refusal happens before execution, so the target is never created.
        case(
            "c41_tee_unknown_flag",
            "printf 'x\\n' | tee -q t3.txt",
            refusal("tee flag -q (supported: -a --append)"),
        )
        .after(&[("t3.txt", None)]),
        case(
            "c41_tee_long_append",
            "printf 'y\\n' | tee --append la.txt",
            ok(0, "y\n", ""),
        )
        .preset(&[("la.txt", "z\n")])
        .after(&[("la.txt", Some("z\ny\n"))]),
    ];
    run("C41-tee", cases).await;
}

/// The declared/undeclared split CD observed: a declared out-of-root effect is
/// permitted by the broker, and confinement bites only undeclared effects.
/// This records the ST verdict for the same six scripts so the C36 hold can be
/// released only when both sides agree.
#[tokio::test]
async fn declared_out_of_root_effects_observation() {
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("outside.txt"), b"z\n").unwrap();
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("b.txt"), b"B\n").unwrap();

    let scripts = [
        ("sort_outside", "sort ../outside.txt"),
        ("uniq_outside", "uniq ../outside.txt"),
        ("head_outside", "head ../outside.txt"),
        ("diff_outside", "diff ../outside.txt b.txt"),
        ("cut_outside", "cut -f1 ../outside.txt"),
        ("tee_write_outside", "printf 'w\\n' | tee ../outside_w.txt"),
    ];

    let mut observed = Vec::new();
    for (id, script) in scripts {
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
                script: script.into(),
                cwd: root.path().into(),
                state_root: state.path().into(),
                environment: BTreeMap::new(),
                limits: ExecutionLimits::default(),
                correlation: BTreeMap::new(),
            })
            .await
            .unwrap();
        let verdict = format!(
            "{id}: outcome={:?} status={:?} stdout={:?} stderr={:?} error={:?}",
            result.outcome,
            result.shell_exit_code,
            String::from_utf8_lossy(&result.stdout.retained),
            String::from_utf8_lossy(&result.stderr.retained),
            result.runtime_error
        );
        println!("{verdict}");
        observed.push(verdict);
    }
    // Observation only: this asserts nothing about the verdict, because the
    // contract is agreed only once CD's and ST's verdicts are compared.
    assert_eq!(observed.len(), scripts.len());
    let _ = Path::new(".");
}
