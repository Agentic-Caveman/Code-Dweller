//! Literal C34-C36 CD executed cases (pinned reference source SHA256
//! 38d78b4beaa50348e83cb70c065a0dc7af17534398a05292f8e1891ecc77e41e).
//! Cases below are copied from the authenticated probe, not reconstructed from inventory keys.
use flint_core::error::ErrorCode;
use flint_runtime::{ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions};
use std::collections::BTreeMap;

enum ProbeExpect { Ok { status: i32, stdout: String, stderr: String }, Error { construct: String } }
struct ProbeCase { id: String, script: String, files: Vec<(String, String)>, expect: ProbeExpect }
fn probe(id: &str, script: &str, files: &[(&str, &str)], expect: ProbeExpect) -> ProbeCase {
    ProbeCase { id: id.into(), script: script.into(), files: files.iter().map(|(p,b)|(p.to_string(),b.to_string())).collect(), expect }
}
fn probe_ok(status: i32, stdout: &str, stderr: &str) -> ProbeExpect {
    ProbeExpect::Ok { status, stdout: stdout.into(), stderr: stderr.into() }
}
fn probe_error(construct: &str) -> ProbeExpect { ProbeExpect::Error { construct: construct.into() } }
async fn probe_run(batch: &str, cases: Vec<ProbeCase>) {
    let mut mismatches = Vec::new();
    for case in cases {
        let root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        for (p,b) in &case.files { std::fs::write(root.path().join(p), b.as_bytes()).unwrap(); }
        let host = LocalHost::open(LocalHostOptions { workspace_root: root.path().into(), state_root: state.path().into(), noninteractive: true }).await.unwrap();
        let result = host.runtime().execute(ExecutionRequest { script: case.script.clone(), cwd: root.path().into(), state_root: state.path().into(), environment: BTreeMap::new(), limits: ExecutionLimits::default(), correlation: BTreeMap::new() }).await.unwrap();
        // No external fallback; all of the reference heads are owned.
        assert!(!result.evidence.iter().any(|e| e.kind == "capability_resolution"), "{} external routing", case.id);
        for (p,b) in &case.files { assert_eq!(std::fs::read(root.path().join(p)).unwrap(), b.as_bytes(), "{} modified fixture {}", case.id,p); }
        println!("{}", serde_json::json!({"batch":batch,"id":case.id,"script":case.script,"outcome":result.outcome,"status":result.shell_exit_code,"stdout":String::from_utf8_lossy(&result.stdout.retained),"stderr":String::from_utf8_lossy(&result.stderr.retained),"error":result.runtime_error,"evidence":result.evidence}));
        match case.expect {
            ProbeExpect::Ok { status, stdout, stderr } => {
                if result.outcome != ExecutionOutcome::Completed || result.shell_exit_code != Some(status) || result.stdout.retained != stdout.as_bytes() || result.stderr.retained != stderr.as_bytes() || result.runtime_error.is_some() {
                    mismatches.push(format!("{}: wanted status={status}, stdout={stdout:?}, stderr={stderr:?}; got {:?} status={:?}, stdout={:?}, stderr={:?}, error={:?}",case.id,result.outcome,result.shell_exit_code,String::from_utf8_lossy(&result.stdout.retained),String::from_utf8_lossy(&result.stderr.retained),result.runtime_error));
                }
            }
            ProbeExpect::Error { construct } => {
                let message = format!("Flint does not support {construct}; rewrite using the supported batch-shell subset");
                if !result.runtime_error.as_ref().is_some_and(|e| e.code == ErrorCode::UnsupportedConstruct && e.construct.as_deref()==Some(&construct) && e.message==message) || result.shell_exit_code.is_some() || !result.stdout.retained.is_empty() || !result.stderr.retained.is_empty() {
                    mismatches.push(format!("{}: wanted unsupported_construct {construct:?}; got {:?}",case.id,result.runtime_error));
                }
            }
        }
    }
    assert!(mismatches.is_empty(), "{} parity mismatches:\n{}",batch,mismatches.join("\n"));
}
    #[tokio::test]
    async fn c34_probe_matrix() {
        let l12 = "L1\nL2\nL3\nL4\nL5\nL6\nL7\nL8\nL9\nL10\nL11\nL12\n";
        let l5 = "one\ntwo\nthree\nfour\nfive\n";
        let short = "a\nb\n";
        let data = "hello world\nsecond line\n";
        let cases = vec![
            probe("c34_head_default_10", "head lines12.txt", &[("lines12.txt", l12)],
                probe_ok(0, "L1\nL2\nL3\nL4\nL5\nL6\nL7\nL8\nL9\nL10\n", "")),
            probe("c34_head_n_pair", "head -n 3 lines12.txt", &[("lines12.txt", l12)],
                probe_ok(0, "L1\nL2\nL3\n", "")),
            probe("c34_head_obsolete_num", "head -5 lines12.txt", &[("lines12.txt", l12)],
                probe_ok(0, "L1\nL2\nL3\nL4\nL5\n", "")),
            probe("c34_head_c_pair_bytes", "head -c 5 data.txt", &[("data.txt", data)],
                probe_ok(0, "hello", "")),
            probe("c34_head_bytes_long", "head --bytes 5 data.txt", &[("data.txt", data)],
                probe_ok(0, "hello", "")),
            probe("c34_head_lines_long_falls_to_default", "head --lines 3 lines12.txt", &[("lines12.txt", l12)],
                probe_ok(0, "L1\nL2\nL3\nL4\nL5\nL6\nL7\nL8\nL9\nL10\n", "")),
            probe("c34_head_zero", "head -0 lines12.txt", &[("lines12.txt", l12)],
                probe_ok(0, "", "")),
            probe("c34_tail_default_10", "tail lines12.txt", &[("lines12.txt", l12)],
                probe_ok(0, "L3\nL4\nL5\nL6\nL7\nL8\nL9\nL10\nL11\nL12\n", "")),
            probe("c34_tail_n_pair", "tail -n 2 lines12.txt", &[("lines12.txt", l12)],
                probe_ok(0, "L11\nL12\n", "")),
            probe("c34_tail_obsolete_num", "tail -3 lines12.txt", &[("lines12.txt", l12)],
                probe_ok(0, "L10\nL11\nL12\n", "")),
            probe("c34_tail_bytes_pair", "tail -c 7 data.txt", &[("data.txt", data)],
                probe_ok(0, "d line\n", "")),
            probe("c34_head_double_dash", "head -- lines5.txt", &[("lines5.txt", l5)],
                probe_ok(0, "one\ntwo\nthree\nfour\nfive\n", "")),
            probe("c34_head_attached_n_refused", "head -n3 lines12.txt", &[("lines12.txt", l12)],
                probe_error("head flag -n3 (supported: -n --lines -c --bytes)")),
            probe("c34_head_attached_c_refused", "head -c5 data.txt", &[("data.txt", data)],
                probe_error("head flag -c5 (supported: -n --lines -c --bytes)")),
            probe("c34_head_stdin_pipeline", "printf 'a\\nb\\nc\\n' | head -2", &[],
                probe_ok(0, "a\nb\n", "")),
            probe("c34_head_stdin_default", "printf 'x1\\nx2\\n' | head", &[],
                probe_ok(0, "x1\nx2\n", "")),
            probe("c34_head_stdin_dash", "printf 'p\\nq\\n' | head -n 1 -", &[],
                probe_ok(0, "p\n", "")),
            probe("c34_head_stdin_bytes", "printf 'abcdef\\n' | head -c 3", &[],
                probe_ok(0, "abc", "")),
            probe("c34_tail_stdin_pipeline", "printf 'a\\nb\\nc\\n' | tail -2", &[],
                probe_ok(0, "b\nc\n", "")),
            probe("c34_head_devnull_operand", "head /dev/null", &[],
                probe_ok(0, "", "")),
            probe("c34_head_devstdin_operand", "printf 'z\\n' | head -n 1 /dev/stdin", &[],
                probe_ok(0, "z\n", "")),
            probe("c34_head_multifile_refused", "head lines5.txt short.txt",
                &[("lines5.txt", l5), ("short.txt", short)],
                probe_error("head/tail with multiple files")),
            probe("c34_tail_multifile_refused", "tail lines5.txt short.txt",
                &[("lines5.txt", l5), ("short.txt", short)],
                probe_error("head/tail with multiple files")),
            probe("c34_head_missing", "head nope.txt", &[],
                probe_ok(1, "", "head: cannot open 'nope.txt' for reading: No such file or directory\n")),
            probe("c34_tail_missing", "tail nope.txt", &[],
                probe_ok(1, "", "tail: cannot open 'nope.txt' for reading: No such file or directory\n")),
            probe("c34_head_dir", "mkdir sub; head sub", &[],
                probe_ok(1, "", "head: error reading 'sub': Is a directory\n")),
            probe("c34_tail_dir", "mkdir sub; tail sub", &[],
                probe_ok(1, "", "tail: error reading 'sub': Is a directory\n")),
            probe("c34_head_unknown_flag", "head --frobnicate lines5.txt", &[("lines5.txt", l5)],
                probe_error("head flag --frobnicate (supported: -n --lines -c --bytes)")),
            probe("c34_tail_unknown_flag", "tail -x lines5.txt", &[("lines5.txt", l5)],
                probe_error("tail flag -x (supported: -n --lines -c --bytes)")),
            probe("c34_status_after_operand_failure", "head nope.txt; printf '%s\\n' $?", &[],
                probe_ok(0, "1\n", "head: cannot open 'nope.txt' for reading: No such file or directory\n")),
        ];
        probe_run("C34", cases).await;
    }

    #[tokio::test]
    async fn c35_probe_matrix() {
        let w1 = "one two\nthree\n";
        let w2 = "four\n";
        let empty = "";
        let w99 = format!("{}\n", "x".repeat(98));
        let wbig = format!("{}\n", "y".repeat(998));
        let cases = vec![
            probe("c35_wc_default_file", "wc w1.txt", &[("w1.txt", w1)],
                probe_ok(0, " 2  3 14 w1.txt\n", "")),
            probe("c35_wc_lines_file", "wc -l w1.txt", &[("w1.txt", w1)],
                probe_ok(0, "2 w1.txt\n", "")),
            probe("c35_wc_cluster_lw", "wc -lw w1.txt", &[("w1.txt", w1)],
                probe_ok(0, " 2  3 w1.txt\n", "")),
            probe("c35_wc_flag_order", "wc -c -l w1.txt", &[("w1.txt", w1)],
                probe_ok(0, " 2 14 w1.txt\n", "")),
            probe("c35_wc_long_lines", "wc --lines w1.txt", &[("w1.txt", w1)],
                probe_ok(0, "2 w1.txt\n", "")),
            probe("c35_wc_width_99", "wc -lw w99.txt", &[("w99.txt", w99.as_str())],
                probe_ok(0, " 1  1 w99.txt\n", "")),
            probe("c35_wc_width_999", "wc -lw wbig.txt", &[("wbig.txt", wbig.as_str())],
                probe_ok(0, "  1   1 wbig.txt\n", "")),
            probe("c35_wc_empty_file", "wc -l empty.txt", &[("empty.txt", empty)],
                probe_ok(0, "0 empty.txt\n", "")),
            probe("c35_wc_stdin_default", "printf 'ab c\\n' | wc", &[],
                probe_ok(0, "      1       2       5\n", "")),
            probe("c35_wc_stdin_lines", "printf 'ab c\\n' | wc -l", &[],
                probe_ok(0, "1\n", "")),
            probe("c35_wc_stdin_dash_name", "printf 'ab\\n' | wc -l -", &[],
                probe_ok(0, "1 -\n", "")),
            probe("c35_wc_stdin_empty", "printf '' | wc", &[],
                probe_ok(0, "      0       0       0\n", "")),
            probe("c35_wc_missing_single", "wc nope.txt", &[],
                probe_ok(1, "", "wc: nope.txt: No such file or directory\n")),
            probe("c35_wc_dir_single", "mkdir sub; wc sub", &[],
                probe_ok(1, "      0       0       0 sub\n", "wc: sub: Is a directory\n")),
            probe("c35_wc_unknown_flag", "wc -q w1.txt", &[("w1.txt", w1)],
                probe_error("wc flag -q (supported: -l --lines -w --words -c --bytes)")),
            probe("c35_status_after_operand_failure", "wc nope.txt; printf '%s\\n' $?", &[],
                probe_ok(0, "1\n", "wc: nope.txt: No such file or directory\n")),
            probe("c35_wc_multi_files", "wc -l w1.txt w2.txt", &[("w1.txt", w1), ("w2.txt", w2)],
                probe_ok(0, " 2 w1.txt\n 1 w2.txt\n 3 total\n", "")),
            probe("c35_wc_multi_missing", "wc -l w1.txt nope.txt w2.txt",
                &[("w1.txt", w1), ("w2.txt", w2)],
                probe_ok(1, " 2 w1.txt\n 1 w2.txt\n 3 total\n",
                    "wc: nope.txt: No such file or directory\n")),
            probe("c35_wc_multi_dir", "mkdir sub; wc -l w1.txt sub", &[("w1.txt", w1)],
                probe_ok(1, "      2 w1.txt\n      0 sub\n      2 total\n",
                    "wc: sub: Is a directory\n")),
            probe("c35_wc_multi_all_missing", "wc -l nope1.txt nope2.txt", &[],
                probe_ok(1, "0 total\n",
                    "wc: nope1.txt: No such file or directory\nwc: nope2.txt: No such file or directory\n")),
        ];
        probe_run("C35", cases).await;
    }

    #[tokio::test]
    async fn c36_probe_matrix() {
        let s1 = "banana\napple\ncherry\n";
        let s2 = "dog\ncat\n";
        let u1 = "a\na\nb\nb\nb\nc\n";
        let u2 = "z\n";
        let cases = vec![
            probe("c36_sort_stdin_default", "printf 'b\\na\\nc\\n' | sort", &[],
                probe_ok(0, "a\nb\nc\n", "")),
            probe("c36_sort_reverse", "printf 'b\\na\\nc\\n' | sort -r", &[],
                probe_ok(0, "c\nb\na\n", "")),
            probe("c36_sort_unique", "printf 'b\\na\\nb\\n' | sort -u", &[],
                probe_ok(0, "a\nb\n", "")),
            probe("c36_sort_numeric", "printf '10\\n9\\n-2\\nx\\n' | sort -n", &[],
                probe_ok(0, "x\n-2\n9\n10\n", "")),
            probe("c36_sort_cluster_rn", "printf '10\\n9\\n-2\\nx\\n' | sort -rn", &[],
                probe_ok(0, "10\n9\n-2\nx\n", "")),
            probe("c36_sort_long_reverse", "printf 'b\\na\\n' | sort --reverse", &[],
                probe_ok(0, "b\na\n", "")),
            probe("c36_sort_long_unique_numeric", "printf '2\\n10\\n2\\n' | sort --unique --numeric-sort", &[],
                probe_ok(0, "2\n10\n", "")),
            probe("c36_sort_cluster_ur", "printf 'b\\na\\nb\\n' | sort -ur", &[],
                probe_ok(0, "b\na\n", "")),
            probe("c36_sort_double_dash", "printf 'b\\na\\n' | sort --", &[],
                probe_ok(0, "a\nb\n", "")),
            probe("c36_sort_file_input", "sort s1.txt", &[("s1.txt", s1)],
                probe_ok(0, "apple\nbanana\ncherry\n", "")),
            probe("c36_sort_empty_stdin", "printf '' | sort", &[],
                probe_ok(0, "", "")),
            probe("c36_sort_no_final_newline", "printf 'b\\na' | sort", &[],
                probe_ok(0, "a\nb\n", "")),
            probe("c36_sort_missing", "sort nope.txt", &[],
                probe_ok(2, "", "sort: cannot read: nope.txt: No such file or directory\n")),
            probe("c36_sort_dir", "mkdir sub; sort sub", &[],
                probe_ok(2, "", "sort: read failed: sub: Is a directory\n")),
            probe("c36_sort_multifile_refused", "sort s1.txt s2.txt",
                &[("s1.txt", s1), ("s2.txt", s2)],
                probe_error("sort with multiple files")),
            probe("c36_sort_output_flag_refused", "sort -o out.txt s1.txt", &[("s1.txt", s1)],
                probe_error("sort flag -o (supported: -r --reverse -u --unique -n --numeric-sort)")),
            probe("c36_sort_key_flag_refused", "sort -k 1 s1.txt", &[("s1.txt", s1)],
                probe_error("sort flag -k (supported: -r --reverse -u --unique -n --numeric-sort)")),
            probe("c36_uniq_stdin_default", "printf 'a\\na\\nb\\nb\\nb\\n' | uniq", &[],
                probe_ok(0, "a\nb\n", "")),
            probe("c36_uniq_count", "printf 'a\\na\\nb\\nb\\nb\\n' | uniq -c", &[],
                probe_ok(0, "      2 a\n      3 b\n", "")),
            probe("c36_uniq_count_long", "printf 'x\\nx\\n' | uniq --count", &[],
                probe_ok(0, "      2 x\n", "")),
            probe("c36_uniq_non_adjacent", "printf 'a\\nb\\na\\n' | uniq", &[],
                probe_ok(0, "a\nb\na\n", "")),
            probe("c36_uniq_file", "uniq u1.txt", &[("u1.txt", u1)],
                probe_ok(0, "a\nb\nc\n", "")),
            probe("c36_uniq_file_count", "uniq -c u1.txt", &[("u1.txt", u1)],
                probe_ok(0, "      2 a\n      3 b\n      1 c\n", "")),
            probe("c36_uniq_empty_stdin", "printf '' | uniq", &[],
                probe_ok(0, "", "")),
            probe("c36_sort_uniq_pipe", "printf 'b\\nb\\na\\n' | sort | uniq", &[],
                probe_ok(0, "a\nb\n", "")),
            probe("c36_uniq_multifile_refused", "uniq u1.txt u2.txt",
                &[("u1.txt", u1), ("u2.txt", u2)],
                probe_error("uniq with output files")),
            probe("c36_uniq_unknown_flag", "uniq -f u1.txt", &[("u1.txt", u1)],
                probe_error("uniq flag -f (supported: -c --count)")),
            probe("c36_uniq_missing", "uniq nope.txt", &[],
                probe_ok(1, "", "uniq: nope.txt: No such file or directory\n")),
            probe("c36_uniq_dir", "mkdir sub; uniq sub", &[],
                probe_ok(1, "", "uniq: error reading 'sub'\n")),
        ];
        probe_run("C36", cases).await;
    }

