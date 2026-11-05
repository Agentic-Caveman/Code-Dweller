//! Live F3 acceptance probe: exercises the REAL production route after
//! provisioning — logon as cdwF3Sandbox → restricted token → A/B workspace
//! isolation gate + Git/Cargo/Rust/Bun/cmd/native matrix + runner-pipe
//! security checks. Every phase uses the production code paths (DPAPI
//! credential load, LogonUserW, dedicated-user strict token, facade env,
//! CreateProcessAsUserW suspended → Job → revalidate → resume).
//!
//! Usage: `live-acceptance`

use std::path::PathBuf;

fn data_root() -> PathBuf {
    match std::env::var("CODE_DWELLER_APP_DATA_ROOT") {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value.trim()),
        _ => PathBuf::from(std::env::var("USERPROFILE").unwrap()).join(".codedweller"),
    }
}

fn main() {
    let code = run();
    std::process::exit(code);
}

fn run() -> i32 {
    #[cfg(not(windows))]
    {
        eprintln!("live-acceptance: Windows-only");
        return 2;
    }
    #[cfg(windows)]
    {
        let root = data_root();
        eprintln!("live-acceptance: data root = {}", root.display());
        // Phase 0: startup reconciliation must report Ready.
        match code_dweller_lib::sandbox_account::reconcile_production_sandbox_startup(&root) {
            Ok(report) => {
                eprintln!(
                    "live-acceptance: startup Ready account={} sid={} acctGen={} credGen={} rev={} reaped={}",
                    report.account_name,
                    report.account_sid,
                    report.account_generation,
                    report.credential_generation,
                    report.backend_policy_revision,
                    report.stale_facades_reaped,
                );
            }
            Err(error) => {
                eprintln!("live-acceptance: FATAL startup reconciliation: {error}");
                return 4;
            }
        }
        // Phase 1: credential loads + logon proves TokenUser == record SID.
        let record = code_dweller_lib::sandbox_account::load_sandbox_record(&root)
            .expect("record loads")
            .expect("record present");
        let launch = match code_dweller_lib::sandbox_account::run_production_logon_check(&root) {
            Ok(launch) => launch,
            Err(error) => {
                eprintln!("live-acceptance: FATAL logon check: {error}");
                return 5;
            }
        };
        eprintln!(
            "live-acceptance: logon OK TokenUser={} (record {})",
            launch.account_sid, record.account_sid
        );
        // Phase 2: A/B workspace isolation gate via the real token path.
        match code_dweller_lib::sandbox_account::run_ab_isolation_gate(&root, &launch) {
            Ok(summary) => eprintln!("live-acceptance: A/B GATE PASS: {summary}"),
            Err(error) => {
                eprintln!("live-acceptance: A/B GATE FAIL: {error}");
                return 6;
            }
        }
        // Phase 3: toolchain matrix.
        match code_dweller_lib::sandbox_account::run_toolchain_matrix(&root, &launch) {
            Ok(summary) => eprintln!("live-acceptance: TOOLCHAIN PASS: {summary}"),
            Err(error) => {
                eprintln!("live-acceptance: TOOLCHAIN FAIL: {error}");
                return 7;
            }
        }
        // Phase 4: runner-pipe security (real CreateNamedPipeW + SD + handshake).
        match code_dweller_lib::sandbox_account::run_pipe_security_checks(&root) {
            Ok(summary) => eprintln!("live-acceptance: PIPE PASS: {summary}"),
            Err(error) => {
                eprintln!("live-acceptance: PIPE FAIL: {error}");
                return 8;
            }
        }
        eprintln!("live-acceptance: ALL LIVE PHASES PASS");
        0
    }
}
