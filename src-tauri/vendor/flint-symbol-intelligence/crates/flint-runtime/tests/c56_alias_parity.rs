//! C56: DOS/Windows alias dispatch pinned to Code Dweller's EXECUTED reference.
//!
//! Pinned reference: `the_cave/convergence_reference/c56/`
//! `c56_matrix.json` (15,350 B, sha256 46f0a2f0...), `observed_c56_results.json`
//! (14,371 B, sha256 f4ea4c01...), `probe_raw_c56.txt` (6,857 B, sha256
//! 798d8cf0...), `probe_source_insert.rs.txt` (8,014 B, sha256 7d04bd0b...).
//! 40 observed rows: 19 MATCH + 21 OBSERVE + 0 MISMATCH + 0 MISSING. The
//! expectations below are the OBSERVED values; messages containing CD's temp
//! paths are matched with the workspace prefix normalized to `<TMP>`.
//! CD lineage: main 3813d5a9, builtins.rs d01e1272, executor.rs 33dffec7.
//!
//! C56 supplement (receipt `a9eaff0b`): CD's executor lowercases the head
//! before registry lookup (executor.rs:2702), and the executed supplement
//! observed DEL, Del, DIR, and ECHO dispatching -- pinned below as the s1-s4
//! rows. The earlier ST-side case-sensitive registry note was superseded by
//! that observation. The `designed_out` rows (`dir /b`, `del /q`, `md /q`)
//! remain intentionally absent exactly as they were on CD.

// The receipt was executed on Windows. Most of it pins alias dispatch, which
// is platform-independent and is therefore asserted on every target. Four rows
// embed Windows-only evidence -- backslash separators, Windows OS error strings
// (`os error 145`, `os error 2`), and a PATH entry named `powershell.exe` -- so
// those run only on Windows. Unix keeps its own coverage of the alias layer
// instead of losing it.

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
        construct: &'static str,
        message: &'static str,
    },
}

enum Want {
    Absent,
    File(&'static str),
    Dir,
}

struct EffectCheck {
    rel: &'static str,
    want: Want,
}

fn absent(rel: &'static str) -> EffectCheck {
    EffectCheck { rel, want: Want::Absent }
}

fn file(rel: &'static str, content: &'static str) -> EffectCheck {
    EffectCheck { rel, want: Want::File(content) }
}

fn dir(rel: &'static str) -> EffectCheck {
    EffectCheck { rel, want: Want::Dir }
}

async fn check(id: &str, script: &str, expect: Expect, effects: &[EffectCheck]) {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    // The standard C56 fixture set, verbatim from CD's
    // probe_source_insert.rs.txt `c56_write_fixtures`.
    std::fs::write(workspace.path().join("src.txt"), "A\n").unwrap();
    std::fs::write(workspace.path().join("victim.txt"), "V\n").unwrap();
    std::fs::write(workspace.path().join("existing.txt"), "OLD\n").unwrap();
    std::fs::write(workspace.path().join("f.txt"), "needle here\nsecond line\n").unwrap();
    std::fs::write(workspace.path().join("icase.txt"), "needle here\nUPPER CASE\n").unwrap();
    std::fs::create_dir_all(workspace.path().join("somedir")).unwrap();
    std::fs::write(workspace.path().join("somedir/x.txt"), "X\n").unwrap();
    std::fs::write(workspace.path().join("somedir/y.txt"), "Y\n").unwrap();
    std::fs::create_dir_all(workspace.path().join("emptydir")).unwrap();
    std::fs::create_dir_all(workspace.path().join("lsdir")).unwrap();
    std::fs::write(workspace.path().join("lsdir/a1.txt"), "one\n").unwrap();
    std::fs::write(workspace.path().join("lsdir/b1.txt"), "two\n").unwrap();
    // CD's manifest resolution consults HOST-PROVIDED PATH evidence (its
    // `with_effective_path` control), never the ambient environment (the
    // C15 ambient-path contract). This harness injects a controlled entry
    // directory containing only `powershell.exe`, so exactly the g5 row
    // gains PATH evidence and every other classification stays grant-based
    // regardless of the machine's ambient PATH.
    let path_dir = tempfile::tempdir().unwrap();
    std::fs::write(path_dir.path().join("powershell.exe"), b"").unwrap();
    let host = LocalHost::open_with_path_entries(
        LocalHostOptions {
            workspace_root: workspace.path().into(),
            state_root: state.path().into(),
            noninteractive: true,
        },
        Some(vec![path_dir.path().to_path_buf()]),
    )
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
        Expect::Refusal { code, construct, message } => {
            // CD's outcome mapping: capability-class refusals
            // (Unknown/Required/Denied) are Denied; everything else --
            // structural UnsupportedConstruct and execution failures like
            // del's missing operand -- is Failed.
            let want_outcome = if matches!(
                code,
                ErrorCode::CapabilityUnknown
                    | ErrorCode::CapabilityRequired
                    | ErrorCode::PolicyDenied
                    | ErrorCode::CapabilityDenied
            ) {
                ExecutionOutcome::Denied
            } else {
                ExecutionOutcome::Failed
            };
            assert_eq!(result.outcome, want_outcome, "{id}: expected a refusal, got {result:?}");
            let error = result.runtime_error.expect("{id}: refusal must carry an error");
            assert_eq!(error.code, code, "{id}");
            assert_eq!(
                error.construct.as_deref().unwrap_or_default(),
                construct,
                "{id}: construct mismatch"
            );
            let normalized = error.message.replace(&workspace.path().display().to_string(), "<TMP>");
            assert_eq!(normalized, message, "{id}: message mismatch");
        }
    }
    for effect in effects {
        let path = workspace.path().join(effect.rel);
        match effect.want {
            Want::Absent => assert!(!path.exists(), "{id}: {} should be absent", effect.rel),
            Want::Dir => assert!(path.is_dir(), "{id}: {} should be a directory", effect.rel),
            Want::File(content) => {
                assert!(path.is_file(), "{id}: {} should be a file", effect.rel);
                assert_eq!(
                    std::fs::read_to_string(&path).unwrap(),
                    content,
                    "{id}: {} content mismatch",
                    effect.rel
                );
            }
        }
    }
}

#[tokio::test]
async fn c56_alias_rows_match_the_executed_reference() {
    // ---- G1 bare equivalence (a1-a10) ----
    check("c56-a1", "move src.txt dst.txt",
        Expect::Ok { status: 0, stdout: "", stderr: "" },
        &[absent("src.txt"), file("dst.txt", "A\n")]).await;
    check("c56-a2", "ren src.txt dst.txt",
        Expect::Ok { status: 0, stdout: "", stderr: "" },
        &[absent("src.txt"), file("dst.txt", "A\n")]).await;
    check("c56-a3", "rename src.txt dst.txt",
        Expect::Ok { status: 0, stdout: "", stderr: "" },
        &[absent("src.txt"), file("dst.txt", "A\n")]).await;
    check("c56-a4", "copy src.txt dst.txt",
        Expect::Ok { status: 0, stdout: "", stderr: "" },
        &[file("src.txt", "A\n"), file("dst.txt", "A\n")]).await;
    check("c56-a5", "del victim.txt",
        Expect::Ok { status: 0, stdout: "", stderr: "" },
        &[absent("victim.txt")]).await;
    check("c56-a6", "erase victim.txt",
        Expect::Ok { status: 0, stdout: "", stderr: "" },
        &[absent("victim.txt")]).await;
    check("c56-a7", "md newdir",
        Expect::Ok { status: 0, stdout: "", stderr: "" },
        &[dir("newdir")]).await;
    check("c56-a8", "dir lsdir",
        Expect::Ok { status: 0, stdout: "a1.txt\nb1.txt\n", stderr: "" }, &[]).await;
    check("c56-a9", "ls lsdir",
        Expect::Ok { status: 0, stdout: "a1.txt\nb1.txt\n", stderr: "" }, &[]).await;
    check("c56-a10", "findstr needle f.txt",
        Expect::Ok { status: 0, stdout: "needle here\n", stderr: "" }, &[]).await;

    // ---- G2 findstr shim (b1-b7) ----
    check("c56-b1", "findstr /I NEEDLE icase.txt",
        Expect::Ok { status: 0, stdout: "needle here\n", stderr: "" }, &[]).await;
    check("c56-b2", "findstr /N needle f.txt",
        Expect::Ok { status: 0, stdout: "1:needle here\n", stderr: "" }, &[]).await;
    check("c56-b3", "findstr /I /N NEEDLE icase.txt",
        Expect::Ok { status: 0, stdout: "1:needle here\n", stderr: "" }, &[]).await;
    check("c56-b4", "findstr /i needle f.txt",
        Expect::Ok { status: 0, stdout: "needle here\n", stderr: "" }, &[]).await;
    // Unmapped slash-flags pass through: "/S" becomes the grep PATTERN and
    // "needle" the first file operand, which is missing -> status 2.
    check("c56-b5", "findstr /S needle f.txt",
        Expect::Ok { status: 2, stdout: "", stderr: "grep: needle: No such file or directory\n" }, &[]).await;
    check("c56-b6", "findstr /R needle f.txt",
        Expect::Ok { status: 2, stdout: "", stderr: "grep: needle: No such file or directory\n" }, &[]).await;
    check("c56-b7", "findstr /C:two f.txt",
        Expect::Ok { status: 1, stdout: "", stderr: "" }, &[]).await;

    // ---- G3 slash-flag limitation (c1-c2) ----
    check("c56-c1", "copy /y src.txt dst.txt",
        Expect::Ok { status: 1, stdout: "", stderr: "cp: expected source and destination\n" },
        &[absent("dst.txt")]).await;
    check("c56-c2", "move /y src.txt dst.txt",
        Expect::Ok { status: 1, stdout: "", stderr: "mv: expected source and destination\n" },
        &[absent("dst.txt")]).await;

    // ---- G4 POSIX flags on aliases (d1-d4) ----
    check("c56-d1", "del -f missing.txt",
        Expect::Ok { status: 0, stdout: "", stderr: "" }, &[]).await;
    if cfg!(windows) {
        check("c56-d2", "del missing.txt",
            Expect::Refusal {
                code: ErrorCode::ExecutionFailed,
                construct: "",
                message: "Flint could not remove <TMP>\\missing.txt: target does not exist",
            },
            &[]).await;
    }
    check("c56-d3", "md -p a/b/c",
        Expect::Ok { status: 0, stdout: "", stderr: "" },
        &[dir("a/b/c")]).await;
    // The alias is narrower than cp: even -r is refused, with the EMPTY
    // supported list (CD d4 observed).
    check("c56-d4", "copy -r src.txt dst.txt",
        Expect::Refusal {
            code: ErrorCode::UnsupportedConstruct,
            construct: "cp flag -r (supported: )",
            message: "Flint does not support cp flag -r (supported: ); rewrite using the supported batch-shell subset",
        },
        &[absent("dst.txt")]).await;

    // ---- G5 del directory (e1-e3) ----
    // -r removes the whole tree with only the top-level Delete declared.
    check("c56-e1", "del -r somedir",
        Expect::Ok { status: 0, stdout: "", stderr: "" },
        &[absent("somedir"), absent("somedir/x.txt"), absent("somedir/y.txt")]).await;
    if cfg!(windows) {
        check("c56-e2", "del somedir",
            Expect::Refusal {
                code: ErrorCode::ExecutionFailed,
                construct: "",
                message: "Flint could not remove <TMP>\\somedir: The directory is not empty. (os error 145)",
            },
            &[dir("somedir"), file("somedir/x.txt", "X\n"), file("somedir/y.txt", "Y\n")]).await;
    }
    check("c56-e3", "del emptydir",
        Expect::Ok { status: 0, stdout: "", stderr: "" },
        &[absent("emptydir")]).await;

    // ---- G6 arity / io failures (f1-f4) ----
    check("c56-f1", "copy only.txt",
        Expect::Ok { status: 1, stdout: "", stderr: "cp: expected source and destination\n" },
        &[absent("dst.txt")]).await;
    check("c56-f2", "move only.txt",
        Expect::Ok { status: 1, stdout: "", stderr: "mv: expected source and destination\n" },
        &[absent("dst.txt")]).await;
    if cfg!(windows) {
        check("c56-f3", "copy missing.txt dst.txt",
            Expect::Refusal {
                code: ErrorCode::ExecutionFailed,
                construct: "",
                message: "Flint could not open read entry <TMP>\\missing.txt: The system cannot find the file specified. (os error 2)",
            },
            &[absent("dst.txt")]).await;
    }
    // rename onto an existing destination replaces it (the mv contract).
    check("c56-f4", "move src.txt existing.txt",
        Expect::Ok { status: 0, stdout: "", stderr: "" },
        &[absent("src.txt"), file("existing.txt", "A\n")]).await;

    // ---- G7 tier-1 never-alias (g1-g5) ----
    check("c56-g1", "cmd /c echo hi",
        Expect::Refusal {
            code: ErrorCode::UnsupportedConstruct,
            construct: "",
            message: "Flint redirects unsupported command 'cmd' to a supported path",
        },
        &[]).await;
    check("c56-g2", "cmd.exe /c dir",
        Expect::Refusal {
            code: ErrorCode::UnsupportedConstruct,
            construct: "",
            message: "Flint redirects unsupported command 'cmd' to a supported path",
        },
        &[]).await;
    check("c56-g3", "cls",
        Expect::Refusal {
            code: ErrorCode::CapabilityUnknown,
            construct: "",
            message: "unknown or unsupported command: cls",
        },
        &[]).await;
    // DOS `type` is sacrificed to the POSIX type builtin (the C42 contract).
    check("c56-g4", "type f.txt",
        Expect::Ok { status: 1, stdout: "f.txt: not found\n", stderr: "" }, &[]).await;
    // The powershell HEAD is an external candidate: CD's manifest resolution
    // finds it on the host-provided effective PATH and reports
    // CapabilityRequired (g5). The harness injects the controlled entry
    // directory above; ambient PATH is never consulted.
    if cfg!(windows) {
        check("c56-g5", "powershell Get-Content f.txt",
            Expect::Refusal {
                code: ErrorCode::CapabilityRequired,
                construct: "",
                message: "external command is not present in the Flint capability manifest: powershell",
            },
            &[]).await;

    }
    // ---- G8 PowerShell steer (h1-h5) ----
    check("c56-h1", "Get-Content f.txt",
        Expect::Refusal {
            code: ErrorCode::UnsupportedConstruct,
            construct: "PowerShell cmdlet Get-Content",
            message: "Flint does not support PowerShell cmdlet Get-Content; rewrite using the supported batch-shell subset",
        },
        &[]).await;
    check("c56-h2", "Select-String needle f.txt",
        Expect::Refusal {
            code: ErrorCode::UnsupportedConstruct,
            construct: "PowerShell cmdlet Select-String",
            message: "Flint does not support PowerShell cmdlet Select-String; rewrite using the supported batch-shell subset",
        },
        &[]).await;
    check("c56-h3", "Get-ChildItem",
        Expect::Refusal {
            code: ErrorCode::UnsupportedConstruct,
            construct: "PowerShell cmdlet Get-ChildItem",
            message: "Flint does not support PowerShell cmdlet Get-ChildItem; rewrite using the supported batch-shell subset",
        },
        &[]).await;
    check("c56-h4", "Get-Date",
        Expect::Refusal {
            code: ErrorCode::UnsupportedConstruct,
            construct: "PowerShell cmdlet Get-Date",
            message: "Flint does not support PowerShell cmdlet Get-Date; rewrite using the supported batch-shell subset",
        },
        &[]).await;
    check("c56-h5", "ForEach-Object",
        Expect::Refusal {
            code: ErrorCode::UnsupportedConstruct,
            construct: "PowerShell cmdlet ForEach-Object",
            message: "Flint does not support PowerShell cmdlet ForEach-Object; rewrite using the supported batch-shell subset",
        },
        &[]).await;

    // ---- C56 supplement (receipt a9eaff0b): case-insensitive dispatch ----
    // CD's executor lowercases the head before registry lookup
    // (executor.rs:2702); the executed supplement observed DEL, Del, DIR,
    // and ECHO dispatching on CD.
    check("c56-s1", "DEL victim.txt",
        Expect::Ok { status: 0, stdout: "", stderr: "" },
        &[absent("victim.txt")]).await;
    check("c56-s2", "Del victim.txt",
        Expect::Ok { status: 0, stdout: "", stderr: "" },
        &[absent("victim.txt")]).await;
    check("c56-s3", "DIR lsdir",
        Expect::Ok { status: 0, stdout: "a1.txt\nb1.txt\n", stderr: "" }, &[]).await;
    check("c56-s4", "ECHO hi",
        Expect::Ok { status: 0, stdout: "hi\n", stderr: "" }, &[]).await;
}
