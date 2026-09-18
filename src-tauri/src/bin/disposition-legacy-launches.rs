//! F3 maintenance: disposition the two exact historical pre-invariant
//! `Launching` records that wedge the host execution-capacity slots.
//!
//! These two records predate the F3 §7 launch-Job-marker invariant, so the
//! §7 restart-recovery logic cannot prove their launch trees died with the
//! host and must leave them fail-closed. This binary is the only sanctioned
//! way to disposition them: it is scoped to those two exact owner ids, takes
//! the expected revision and operator evidence as arguments, preserves the
//! original record bytes and sha256 in the F3 evidence directory before any
//! mutation, and then finalizes the record through the normal durable
//! revision/finalization path.
//!
//! It claims no process and kills nothing.
//!
//! Usage:
//!   disposition-legacy-launches --dry-run
//!   disposition-legacy-launches --recover
//!   disposition-legacy-launches --owner <id> --revision <n> --evidence "<text>"
//!
//! `--dry-run` reports what it WOULD do for each of the two records and exits
//! without mutating anything. `--recover` runs the normal §7 restart
//! reconciliation over the whole store: a marker-bearing Launching record
//! whose named Job is verifiably gone converges to a typed finalized state and
//! releases its slot; anything ambiguous stays fail-closed.

use std::path::PathBuf;

const KNOWN: &[(&str, &str)] = &[
    (
        "execution-owner-892b496e196b49fe9098f3891ab48f4a",
        "sess-1789549402216647300",
    ),
    (
        "execution-owner-e3067cbb0cad41dfaaadcc44ba2c2528",
        "sess-1789549996131560400",
    ),
];

fn data_root() -> PathBuf {
    match std::env::var("CODE_DWELLER_APP_DATA_ROOT") {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value.trim()),
        _ => PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join(".codedweller"),
    }
}

fn parse_args() -> Result<(Option<String>, Option<u32>, String, bool, bool), String> {
    let mut owner: Option<String> = None;
    let mut revision: Option<u32> = None;
    let mut evidence = String::new();
    let mut dry_run = false;
    let mut recover = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dry-run" => dry_run = true,
            "--recover" => recover = true,
            "--owner" => {
                owner = Some(
                    args.next()
                        .ok_or_else(|| "--owner requires a value".to_string())?,
                )
            }
            "--revision" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--revision requires a value".to_string())?;
                revision = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| format!("--revision must be a number, got {value}"))?,
                )
            }
            "--evidence" => {
                evidence = args
                    .next()
                    .ok_or_else(|| "--evidence requires a value".to_string())?
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok((owner, revision, evidence, dry_run, recover))
}

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    #[cfg(not(windows))]
    {
        eprintln!("disposition-legacy-launches: Windows-only");
        return 2;
    }
    #[cfg(windows)]
    {
        let (owner, revision, evidence, dry_run, recover) = match parse_args() {
            Ok(value) => value,
            Err(error) => {
                eprintln!("disposition-legacy-launches: bad arguments: {error}");
                return 2;
            }
        };
        let root = data_root();
        eprintln!("disposition-legacy-launches: data root = {}", root.display());
        let paths = code_dweller_lib::maintenance::CodeDwellerPaths::for_data_root(root);

        if recover {
            // The normal §7 restart-recovery pass: marker-bearing Launching
            // records whose named Job is verifiably gone converge to a typed
            // finalized state; anything ambiguous stays fail-closed.
            match code_dweller_lib::maintenance::recover_all_execution_owners_after_restart(
                &paths,
            ) {
                Ok(outcomes) => {
                    for (owner_id, decision) in &outcomes {
                        eprintln!(
                            "disposition-legacy-launches: recover {owner_id} -> {decision:?}"
                        );
                    }
                    eprintln!(
                        "disposition-legacy-launches: reconciliation pass complete ({} records)",
                        outcomes.len()
                    );
                    return 0;
                }
                Err(error) => {
                    eprintln!("disposition-legacy-launches: reconciliation FAILED: {error}");
                    return 6;
                }
            }
        }

        if dry_run {
            for (owner_id, run_session) in KNOWN {
                match code_dweller_lib::maintenance::probe_legacy_launch(&paths, owner_id) {
                    Ok(Some((state, revision))) => {
                        eprintln!(
                            "disposition-legacy-launches: {owner_id} (run {run_session}) state={state} revision={revision} — would disposition"
                        );
                    }
                    Ok(None) => {
                        eprintln!(
                            "disposition-legacy-launches: {owner_id} (run {run_session}) — no record present"
                        );
                    }
                    Err(error) => {
                        eprintln!(
                            "disposition-legacy-launches: {owner_id} probe failed: {error}"
                        );
                        return 3;
                    }
                }
            }
            return 0;
        }

        let (owner_id, expected_revision) = match (owner, revision) {
            (Some(owner), Some(revision)) => (owner, revision),
            _ => {
                eprintln!(
                    "disposition-legacy-launches: --owner and --revision are required (use --dry-run to inspect)"
                );
                return 2;
            }
        };
        if !KNOWN.iter().any(|(id, _)| *id == owner_id) {
            eprintln!(
                "disposition-legacy-launches: refuses owner {owner_id}: not one of the two known historical records"
            );
            return 4;
        }
        if evidence.trim().is_empty() {
            eprintln!("disposition-legacy-launches: --evidence must be non-empty");
            return 2;
        }
        match code_dweller_lib::maintenance::disposition_legacy_pre_invariant_launch(
            &paths,
            &owner_id,
            expected_revision,
            &evidence,
        ) {
            Ok(finalized) => {
                eprintln!(
                    "disposition-legacy-launches: dispositioned {} revision {} -> {}",
                    owner_id, finalized.revision, finalized.state
                );
                0
            }
            Err(error) => {
                eprintln!("disposition-legacy-launches: FAILED {owner_id}: {error}");
                5
            }
        }
    }
}
