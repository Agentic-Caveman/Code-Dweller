//! C55: the owned grep surface pinned to Code Dweller's EXECUTED reference.
//!
//! Pinned reference: `the_cave/convergence_reference/c55/`
//! `CD_C55_EXECUTION_RECEIPT.md` (11,001 B,
//! sha256 74f6b4c500ee771bb3f41737bbf26cda3169e3478727ad8607c8ac26a45ea10e),
//! `observed_c55_results.json` (23,147 B, sha256 75a36bfa...). 44 rows:
//! 39 MATCH + 4 corrected-by-observation + 1 observe-pinned. Expectations
//! below are the OBSERVED values, including the four corrections (b5 two
//! alpha spans; g4/g5 `--exclude` refused as dead code; h6 non-numeric
//! context count refused) and the pinned h4 bare-grep result.

use flint_core::error::ErrorCode;
use flint_runtime::{ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions};
use std::collections::BTreeMap;
use std::path::Path;

fn request(script: String, cwd: &Path, state: &Path) -> ExecutionRequest {
    ExecutionRequest {
        script,
        cwd: cwd.into(),
        state_root: state.into(),
        environment: BTreeMap::new(),
        limits: ExecutionLimits::default(),
        correlation: BTreeMap::new(),
    }
}

enum Expect {
    Ok {
        status: i32,
        stdout: &'static str,
        stderr: &'static str,
    },
    Refusal {
        code: ErrorCode,
        message: &'static str,
    },
}

const ALPHA: &[u8] = b"cat dog bird\nthe cat sleeps\ndog runs fast\nquiet corner\n";
const BETA: &[u8] = b"cat\nnothing relevant\ncat cat cat\n";
const REGEX_TXT: &[u8] =
    b"(x marked\naaab expanded\nab group\nabab doubled\na.b dot\na+b literal\n";
const ZZ: &[u8] = b"xyz\n";
const BIN_DAT: &[u8] = b"needle\n\x00tail\n";
const CTX: &[u8] = b"line1\nline2\nMATCH3\nline4\nline5\nMATCH6\nline7\nline8\n";
const F1: &[u8] = b"needle1\nctxA\n";
const F2: &[u8] = b"needle2\nctxB\n";
const A_TXT: &[u8] = b"hit\n";
const TREE_A: &[u8] = b"hit here\n";
const TREE_B_LOG: &[u8] = b"hit in log\n";
const TREE_SUB_C: &[u8] = b"hit deep\n";

async fn check(id: &str, script: &str, files: &[(&str, &[u8])], expect: Expect) {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    for (name, bytes) in files {
        let path = workspace.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, bytes).unwrap();
    }
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    let result = host
        .runtime()
        .execute(request(script.to_string(), workspace.path(), state.path()))
        .await
        .unwrap();
    match expect {
        Expect::Ok { status, stdout, stderr } => {
            assert_eq!(
                result.outcome,
                ExecutionOutcome::Completed,
                "{id}: {:?}",
                result.runtime_error
            );
            assert_eq!(result.shell_exit_code, Some(status), "{id}");
            assert_eq!(
                String::from_utf8_lossy(&result.stdout.retained),
                stdout,
                "{id}: stdout mismatch"
            );
            assert_eq!(
                String::from_utf8_lossy(&result.stderr.retained),
                stderr,
                "{id}: stderr mismatch"
            );
        }
        Expect::Refusal { code, message } => {
            assert_eq!(
                result.outcome,
                ExecutionOutcome::Failed,
                "{id}: expected a refusal, got {result:?}"
            );
            let error = result.runtime_error.expect("{id}: refusal must carry an error");
            assert_eq!(error.code, code, "{id}");
            assert_eq!(error.message, message, "{id}");
        }
    }
}

#[tokio::test]
async fn c55_grep_rows_match_the_executed_reference() {
    // ---- dialect ----
    check(
        "c55-a1",
        "grep '(x' regex.txt",
        &[("regex.txt", REGEX_TXT)],
        Expect::Ok { status: 0, stdout: "(x marked\n", stderr: "" },
    )
    .await;
    check(
        "c55-a2",
        "grep 'ab\\+' regex.txt",
        &[("regex.txt", REGEX_TXT)],
        Expect::Ok {
            status: 0,
            stdout: "aaab expanded\nab group\nabab doubled\n",
            stderr: "",
        },
    )
    .await;
    check(
        "c55-a3",
        "grep -E 'cat|dog' alpha.txt",
        &[("alpha.txt", ALPHA)],
        Expect::Ok {
            status: 0,
            stdout: "cat dog bird\nthe cat sleeps\ndog runs fast\n",
            stderr: "",
        },
    )
    .await;
    check(
        "c55-a4",
        "grep -E '(a)\\1' regex.txt",
        &[("regex.txt", REGEX_TXT)],
        Expect::Refusal {
            code: ErrorCode::UnsupportedConstruct,
            message:
                "Flint does not support grep -E backreference \\1 (no backreference support); rewrite using the supported batch-shell subset",
        },
    )
    .await;
    check(
        "c55-a5",
        "grep -F 'a.b' regex.txt",
        &[("regex.txt", REGEX_TXT)],
        Expect::Ok { status: 0, stdout: "a.b dot\n", stderr: "" },
    )
    .await;
    check(
        "c55-a6",
        "grep 'a+b' regex.txt",
        &[("regex.txt", REGEX_TXT)],
        Expect::Ok { status: 0, stdout: "a+b literal\n", stderr: "" },
    )
    .await;
    check(
        "c55-a7",
        "grep '[' regex.txt",
        &[("regex.txt", REGEX_TXT)],
        Expect::Refusal {
            code: ErrorCode::ExecutionFailed,
            message:
                "grep: invalid regex: regex parse error:\n    [\n    ^\nerror: unclosed character class",
        },
    )
    .await;
    // ---- only-matching ----
    check(
        "c55-b1",
        "grep -o 'cat' beta.txt",
        &[("beta.txt", BETA)],
        Expect::Ok { status: 0, stdout: "cat\ncat\ncat\ncat\n", stderr: "" },
    )
    .await;
    check(
        "c55-b2",
        "grep -on 'cat' beta.txt",
        &[("beta.txt", BETA)],
        Expect::Ok {
            status: 0,
            stdout: "1:cat\n3:cat\n3:cat\n3:cat\n",
            stderr: "",
        },
    )
    .await;
    check(
        "c55-b3",
        "grep -o -C1 'cat' beta.txt",
        &[("beta.txt", BETA)],
        Expect::Ok { status: 0, stdout: "cat\ncat\ncat\ncat\n", stderr: "" },
    )
    .await;
    check(
        "c55-b4",
        "grep -oc 'cat' beta.txt",
        &[("beta.txt", BETA)],
        Expect::Ok { status: 0, stdout: "2\n", stderr: "" },
    )
    .await;
    // b5 OBSERVED (corrects the source-inferred expectation): alpha has TWO
    // cat-bearing lines.
    check(
        "c55-b5",
        "grep -o 'cat' alpha.txt beta.txt",
        &[("alpha.txt", ALPHA), ("beta.txt", BETA)],
        Expect::Ok {
            status: 0,
            stdout: "alpha.txt:cat\nalpha.txt:cat\nbeta.txt:cat\nbeta.txt:cat\nbeta.txt:cat\nbeta.txt:cat\n",
            stderr: "",
        },
    )
    .await;
    check(
        "c55-b6",
        "grep -oE 'x*' zz.txt",
        &[("zz.txt", ZZ)],
        Expect::Ok { status: 0, stdout: "x\n", stderr: "" },
    )
    .await;
    // ---- names ----
    check(
        "c55-c1",
        "grep -l cat alpha.txt beta.txt",
        &[("alpha.txt", ALPHA), ("beta.txt", BETA)],
        Expect::Ok { status: 0, stdout: "alpha.txt\nbeta.txt\n", stderr: "" },
    )
    .await;
    check(
        "c55-c2",
        "grep -l cat alpha.txt",
        &[("alpha.txt", ALPHA)],
        Expect::Ok { status: 0, stdout: "alpha.txt\n", stderr: "" },
    )
    .await;
    check(
        "c55-c3",
        "printf 'cat\nfish\n' | grep -l cat",
        &[],
        Expect::Ok { status: 0, stdout: "(standard input)\n", stderr: "" },
    )
    .await;
    check(
        "c55-c4",
        "grep -l zzz alpha.txt beta.txt",
        &[("alpha.txt", ALPHA), ("beta.txt", BETA)],
        Expect::Ok { status: 1, stdout: "", stderr: "" },
    )
    .await;
    check(
        "c55-c5",
        "grep -l needle bin.dat",
        &[("bin.dat", BIN_DAT)],
        Expect::Ok { status: 0, stdout: "bin.dat\n", stderr: "" },
    )
    .await;
    check(
        "c55-c6",
        "grep -lc cat alpha.txt beta.txt",
        &[("alpha.txt", ALPHA), ("beta.txt", BETA)],
        Expect::Ok {
            status: 0,
            stdout: "alpha.txt:2\nbeta.txt:2\n",
            stderr: "",
        },
    )
    .await;
    // ---- prefix ----
    check(
        "c55-d1",
        "grep cat alpha.txt",
        &[("alpha.txt", ALPHA)],
        Expect::Ok {
            status: 0,
            stdout: "cat dog bird\nthe cat sleeps\n",
            stderr: "",
        },
    )
    .await;
    check(
        "c55-d2",
        "grep cat alpha.txt beta.txt",
        &[("alpha.txt", ALPHA), ("beta.txt", BETA)],
        Expect::Ok {
            status: 0,
            stdout: "alpha.txt:cat dog bird\nalpha.txt:the cat sleeps\nbeta.txt:cat\nbeta.txt:cat cat cat\n",
            stderr: "",
        },
    )
    .await;
    check(
        "c55-d3",
        "grep -h cat alpha.txt beta.txt",
        &[("alpha.txt", ALPHA), ("beta.txt", BETA)],
        Expect::Ok {
            status: 0,
            stdout: "cat dog bird\nthe cat sleeps\ncat\ncat cat cat\n",
            stderr: "",
        },
    )
    .await;
    check(
        "c55-d4",
        "grep -r cat tree",
        &[("tree/a.txt", TREE_A), ("tree/b.log", TREE_B_LOG), ("tree/sub/c.txt", TREE_SUB_C)],
        Expect::Ok { status: 1, stdout: "", stderr: "" },
    )
    .await;
    // ---- count ----
    check(
        "c55-e1",
        "grep -c cat beta.txt",
        &[("beta.txt", BETA)],
        Expect::Ok { status: 0, stdout: "2\n", stderr: "" },
    )
    .await;
    check(
        "c55-e2",
        "grep -c cat alpha.txt beta.txt",
        &[("alpha.txt", ALPHA), ("beta.txt", BETA)],
        Expect::Ok {
            status: 0,
            stdout: "alpha.txt:2\nbeta.txt:2\n",
            stderr: "",
        },
    )
    .await;
    check(
        "c55-e3",
        "grep -cv cat alpha.txt",
        &[("alpha.txt", ALPHA)],
        Expect::Ok { status: 0, stdout: "2\n", stderr: "" },
    )
    .await;
    check(
        "c55-e4",
        "grep -c -A1 MATCH ctx.txt",
        &[("ctx.txt", CTX)],
        Expect::Ok { status: 0, stdout: "2\n", stderr: "" },
    )
    .await;
    check(
        "c55-e5",
        "grep -c zzz alpha.txt",
        &[("alpha.txt", ALPHA)],
        Expect::Ok { status: 1, stdout: "0\n", stderr: "" },
    )
    .await;
    // ---- context ----
    check(
        "c55-f1",
        "grep -A1 MATCH ctx.txt",
        &[("ctx.txt", CTX)],
        Expect::Ok {
            status: 0,
            stdout: "MATCH3\nline4\n--\nMATCH6\nline7\n",
            stderr: "",
        },
    )
    .await;
    check(
        "c55-f2",
        "grep -A2 MATCH ctx.txt",
        &[("ctx.txt", CTX)],
        Expect::Ok {
            status: 0,
            stdout: "MATCH3\nline4\nline5\nMATCH6\nline7\nline8\n",
            stderr: "",
        },
    )
    .await;
    check(
        "c55-f3",
        "grep -n -C1 MATCH ctx.txt",
        &[("ctx.txt", CTX)],
        Expect::Ok {
            status: 0,
            stdout: "2-line2\n3:MATCH3\n4-line4\n5-line5\n6:MATCH6\n7-line7\n",
            stderr: "",
        },
    )
    .await;
    check(
        "c55-f4",
        "grep -A1 needle f1.txt f2.txt",
        &[("f1.txt", F1), ("f2.txt", F2)],
        Expect::Ok {
            status: 0,
            stdout: "f1.txt:needle1\nf1.txt-ctxA\n--\nf2.txt:needle2\nf2.txt-ctxB\n",
            stderr: "",
        },
    )
    .await;
    check(
        "c55-f5",
        "grep -B2 MATCH3 ctx.txt",
        &[("ctx.txt", CTX)],
        Expect::Ok {
            status: 0,
            stdout: "line1\nline2\nMATCH3\n",
            stderr: "",
        },
    )
    .await;
    // ---- filters ----
    check(
        "c55-g1",
        "grep -l hit --include='*.ts' a.txt",
        &[("a.txt", A_TXT)],
        Expect::Ok { status: 1, stdout: "", stderr: "" },
    )
    .await;
    check(
        "c55-g2",
        "grep -r --include='*.txt' hit tree",
        &[("tree/a.txt", TREE_A), ("tree/b.log", TREE_B_LOG), ("tree/sub/c.txt", TREE_SUB_C)],
        Expect::Ok {
            status: 0,
            stdout: "tree/a.txt:hit here\ntree/sub/c.txt:hit deep\n",
            stderr: "",
        },
    )
    .await;
    check(
        "c55-g3",
        "grep -r --exclude-dir=sub hit tree",
        &[("tree/a.txt", TREE_A), ("tree/b.log", TREE_B_LOG), ("tree/sub/c.txt", TREE_SUB_C)],
        Expect::Ok {
            status: 0,
            stdout: "tree/a.txt:hit here\ntree/b.log:hit in log\n",
            stderr: "",
        },
    )
    .await;
    // g4/g5 OBSERVED (the dead-code finding): --exclude is refused by the
    // flag guard with the verbatim supported list before grep() runs.
    check(
        "c55-g4",
        "grep -r --exclude='*.log' hit tree",
        &[("tree/a.txt", TREE_A), ("tree/b.log", TREE_B_LOG), ("tree/sub/c.txt", TREE_SUB_C)],
        Expect::Refusal {
            code: ErrorCode::UnsupportedConstruct,
            message: "Flint does not support grep flag --exclude=*.log (supported: -i --ignore-case -v --invert-match -n --line-number -c --count -l --files-with-matches -h --no-filename -r -R --recursive --exclude-dir --include -E --extended-regexp -F --fixed-strings -G --basic-regexp -A --after-context -B --before-context -C --context -o --only-matching -a --text); rewrite using the supported batch-shell subset",
        },
    )
    .await;
    check(
        "c55-g5",
        "grep -r --include='*.txt' --exclude='a.txt' hit tree",
        &[("tree/a.txt", TREE_A), ("tree/b.log", TREE_B_LOG), ("tree/sub/c.txt", TREE_SUB_C)],
        Expect::Refusal {
            code: ErrorCode::UnsupportedConstruct,
            message: "Flint does not support grep flag --exclude=a.txt (supported: -i --ignore-case -v --invert-match -n --line-number -c --count -l --files-with-matches -h --no-filename -r -R --recursive --exclude-dir --include -E --extended-regexp -F --fixed-strings -G --basic-regexp -A --after-context -B --before-context -C --context -o --only-matching -a --text); rewrite using the supported batch-shell subset",
        },
    )
    .await;
    // ---- status ----
    check(
        "c55-h1",
        "grep zzz alpha.txt",
        &[("alpha.txt", ALPHA)],
        Expect::Ok { status: 1, stdout: "", stderr: "" },
    )
    .await;
    check(
        "c55-h2",
        "grep cat alpha.txt missing.txt",
        &[("alpha.txt", ALPHA)],
        Expect::Ok {
            status: 2,
            stdout: "cat dog bird\nthe cat sleeps\n",
            stderr: "grep: missing.txt: No such file or directory\n",
        },
    )
    .await;
    check(
        "c55-h3",
        "grep cat tree",
        &[("tree/a.txt", TREE_A), ("tree/b.log", TREE_B_LOG), ("tree/sub/c.txt", TREE_SUB_C)],
        Expect::Ok {
            status: 2,
            stdout: "",
            stderr: "grep: tree: Is a directory\n",
        },
    )
    .await;
    // h4 OBSERVED_PINNED: bare grep is a shell result, not a refusal.
    check(
        "c55-h4",
        "grep",
        &[],
        Expect::Ok { status: 1, stdout: "", stderr: "grep: missing pattern\n" },
    )
    .await;
    check(
        "c55-h5",
        "grep -nA1 cat beta.txt",
        &[("beta.txt", BETA)],
        Expect::Ok {
            status: 0,
            stdout: "1:cat\n2-nothing relevant\n3:cat cat cat\n",
            stderr: "",
        },
    )
    .await;
    check(
        "c55-h6",
        "grep -A cat alpha.txt",
        &[("alpha.txt", ALPHA)],
        Expect::Refusal {
            code: ErrorCode::UnsupportedConstruct,
            message:
                "Flint does not support grep -A with a non-numeric count; rewrite using the supported batch-shell subset",
        },
    )
    .await;
}
