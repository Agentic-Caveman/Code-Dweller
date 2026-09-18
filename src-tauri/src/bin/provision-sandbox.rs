//! Headless trigger for the REAL production F3 provisioning flow.
//!
//! This binary calls the exact same `run_production_provisioning` driver the
//! Tauri `sandbox_execution_provision` command uses: installation identity →
//! elevation-aware state machine → in-process NetUserAdd fast path, or the
//! same-binary elevated helper via ShellExecuteExW("runas") when the OS
//! reports ElevationRequired. No manual `net user`, no test doubles, no
//! alternate code path: approving the UAC prompt this binary raises IS the
//! production provisioning flow.
//!
//! Usage: `provision-sandbox` (data root resolves exactly like the app:
//! `$CODE_DWELLER_APP_DATA_ROOT`, else `~/.codedweller`).
//!
//! `--helper <request-path>`: the elevated-helper entry point, invoked by
//! the normal process via ShellExecuteExW("runas"). Performs ONLY the
//! allow-listed NetUserAdd from the validated request file and exits with
//! the typed helper exit code. This keeps the trigger binary self-contained:
//! the UAC elevation re-launches THIS binary (not the Tauri app) as the
//! helper, so no app build is needed to prove the production flow.
//!
//! `--reset-helper <request-path>`: the reset-mode entry (NetUserSetInfo
//! password on the existing account), used by the interrupted-UAC Repair
//! flow when the account provably belongs to this installation but the
//! DPAPI credential is missing.

fn main() {
    let mut argv = std::env::args_os();
    let _exe = argv.next();
    if let Some(first) = argv.next() {
        if first == code_dweller_lib::sandbox_account::ELEVATED_PROVISION_ARG {
            let request_path = argv.next().map(std::path::PathBuf::from);
            let code = match request_path {
                Some(path) => {
                    code_dweller_lib::sandbox_account::run_elevated_provision_helper(&path)
                }
                None => code_dweller_lib::sandbox_account::ELEVATED_EXIT_BINDING_REFUSED,
            };
            std::process::exit(code as i32);
        }
        if first == code_dweller_lib::sandbox_account::ELEVATED_RESET_ARG {
            let request_path = argv.next().map(std::path::PathBuf::from);
            let code = match request_path {
                Some(path) => {
                    code_dweller_lib::sandbox_account::run_elevated_reset_helper(&path)
                }
                None => code_dweller_lib::sandbox_account::ELEVATED_EXIT_BINDING_REFUSED,
            };
            std::process::exit(code as i32);
        }
        if first == code_dweller_lib::sandbox_account::ELEVATED_CLEANUP_ARG {
            let request_path = argv.next().map(std::path::PathBuf::from);
            let code = match request_path {
                Some(path) => {
                    code_dweller_lib::sandbox_account::run_elevated_cleanup_helper(&path)
                }
                None => code_dweller_lib::sandbox_account::ELEVATED_EXIT_BINDING_REFUSED,
            };
            std::process::exit(code as i32);
        }
    }
    let code = run();
    std::process::exit(code);
}

fn run() -> i32 {
    #[cfg(not(windows))]
    {
        eprintln("provision-sandbox: dedicated-user execution is Windows-only");
        return 2;
    }
    #[cfg(windows)]
    {
        let data_root = match std::env::var("CODE_DWELLER_APP_DATA_ROOT") {
            Ok(value) if !value.trim().is_empty() => std::path::PathBuf::from(value.trim()),
            _ => match std::env::var("USERPROFILE") {
                Ok(home) if !home.trim().is_empty() => {
                    std::path::PathBuf::from(home.trim()).join(".codedweller")
                }
                _ => {
                    eprintln!("provision-sandbox: cannot resolve data root (USERPROFILE unset)");
                    return 2;
                }
            },
        };
        eprintln!(
            "provision-sandbox: data root = {}",
            data_root.display()
        );
        let installation_id =
            match code_dweller_lib::sandbox_account::load_or_create_installation_id(&data_root) {
                Ok(id) => id,
                Err(error) => {
                    eprintln!("provision-sandbox: installation identity failed: {error}");
                    return 3;
                }
            };
        eprintln!("provision-sandbox: installation = {installation_id}");
        // Re-launch THIS binary elevated as the helper: it implements the
        // same `--cdw-elevated-provision` entry point as the app binary, so
        // the UAC round-trip is the real production helper path.
        let exe = std::env::current_exe().map_err(|_| {
            eprintln!("provision-sandbox: cannot resolve own exe for helper override");
            2
        });
        let exe = match exe {
            Ok(exe) => exe,
            Err(code) => return code,
        };
        std::env::set_var("CDW_ELEVATED_HELPER_EXE", &exe);
        match code_dweller_lib::sandbox_account::run_production_provisioning(
            &data_root,
        ) {
            Ok(record) => {
                eprintln!(
                    "provision-sandbox: OK account={} sid={} acctGen={} credGen={}",
                    record.account_name,
                    record.account_sid,
                    record.account_generation,
                    record.credential_generation
                );
                // Bounded repair continuation: if this run left (or found)
                // a pending-Provisioning marker — e.g. the helper created
                // the account but an earlier build died before commit —
                // complete it now using the helper-attested SID (verified
                // against the live query inside) plus the request password.
                // The password never touches argv/env: read it from the
                // surviving request file, then delete the file.
                let _ = try_complete_pending_repair(&data_root);
                0
            }
            Err(error) => {
                // Interrupted-UAC recovery: this installation's helper
                // provably created the account (helper result attests the
                // live SID) but the credential is missing. The bounded
                // recovery is a SECOND UAC prompt in reset mode: fresh
                // credential → NetUserSetInfo → re-verify → publish →
                // commit. This raises UAC again — approve it to complete.
                // Trigger on CredentialUnavailable (no record but ours,
                // credential lost) OR IdentityCollision (no record + live
                // account: the strict refusal the proof overrides).
                let is_reset_case = matches!(
                    &error,
                    code_dweller_lib::sandbox_account::SandboxProvisionError::CredentialUnavailable(
                        _,
                    ) | code_dweller_lib::sandbox_account::SandboxProvisionError::IdentityCollision {
                        ..
                    },
                );
                if is_reset_case {
                    match code_dweller_lib::sandbox_account::load_interrupted_uac_proof(&data_root) {
                        Some(proof) if !proof.attested_sid.trim().is_empty() => {
                            eprintln!("provision-sandbox: credential missing after interrupted UAC run; requesting elevated reset (second UAC prompt)...");
                            match code_dweller_lib::sandbox_account::run_interrupted_uac_reset(
                                &data_root,
                                &proof.attested_sid,
                            ) {
                                Ok(record) => {
                                    eprintln!(
                                        "provision-sandbox: RESET-OK account={} sid={}",
                                        record.account_name, record.account_sid
                                    );
                                    return 0;
                                }
                                Err(reset_error) => {
                                    eprintln!("provision-sandbox: reset refused: {reset_error}");
                                }
                            }
                        }
                        other => {
                            eprintln!(
                                "provision-sandbox: no usable proof (present={}); cannot reset",
                                other.is_some()
                            );
                        }
                    }
                }
                // Pending-marker repair: the UAC helper may have created the
                // account while an older build died before commit (empty-SID
                // pending record + live account). Complete it from the
                // helper result + surviving request password, then report.
                if let code_dweller_lib::sandbox_account::SandboxProvisionError::RecordUnavailable(
                    _,
                ) = &error
                {
                    match try_complete_pending_repair(&data_root) {
                        Ok(record) => {
                            eprintln!(
                                "provision-sandbox: REPAIRED account={} sid={} acctGen={} credGen={}",
                                record.account_name,
                                record.account_sid,
                                record.account_generation,
                                record.credential_generation
                            );
                            return 0;
                        }
                        Err(repair_error) => {
                            eprintln!("provision-sandbox: repair refused: {repair_error}");
                        }
                    }
                }
                eprintln!("provision-sandbox: FAILED: {error}");
                if error.to_string().contains("cancelled") {
                    eprintln!("provision-sandbox: UAC was cancelled — re-run to try again (no state was changed)");
                    return 4;
                }
                1
            }
        }
    }
}

/// Complete a pending-Provisioning marker left by an interrupted UAC run:
/// helper-attested SID (from the newest `*.result.json`) must equal the
/// live account SID; the password comes from the surviving request file
/// (never argv/env) and the request file is deleted after use.
#[cfg(windows)]
fn try_complete_pending_repair(
    data_root: &std::path::Path,
) -> Result<code_dweller_lib::sandbox_account::SandboxAccountRecord, String> {
    use code_dweller_lib::sandbox_account as sb;
    let record = sb::load_sandbox_record(data_root).map_err(|error| error.to_string())?;
    let Some(record) = record else {
        return Err("no sandbox record".to_string());
    };
    if record.pending != Some(sb::SandboxPendingState::Provisioning) {
        return Err("record is not pending provisioning".to_string());
    }
    // Newest helper result wins.
    let elevated = data_root.join("elevated");
    let mut results: Vec<_> = std::fs::read_dir(&elevated)
        .map_err(|error| format!("elevated dir read failed: {error}"))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .filter(|path| path.to_string_lossy().contains(".request.result.json"))
        .collect();
    results.sort_by_key(|path| {
        path.metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(std::time::UNIX_EPOCH)
    });
    let result_path = results.pop().ok_or("no helper result file")?;
    let result_bytes =
        std::fs::read(&result_path).map_err(|error| format!("result read failed: {error}"))?;
    let result: serde_json::Value =
        serde_json::from_slice(&result_bytes).map_err(|error| format!("result parse: {error}"))?;
    if result.get("status").and_then(|value| value.as_str()) != Some("ok") {
        return Err(format!(
            "helper reported failure: {}",
            result
                .get("errorDetail")
                .and_then(|value| value.as_str())
                .unwrap_or("unknown")
        ));
    }
    let attested = result
        .get("accountSid")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    if attested.trim().is_empty() {
        return Err("helper result has no SID".to_string());
    }
    // Surviving request file carries the password (same nonce stem).
    let stem = result_path
        .to_string_lossy()
        .replace(".request.result.json", "");
    let request_path = std::path::PathBuf::from(format!("{stem}.request.json"));
    let request_bytes =
        std::fs::read(&request_path).map_err(|error| format!("request read failed: {error}"))?;
    let request: serde_json::Value =
        serde_json::from_slice(&request_bytes).map_err(|error| format!("request parse: {error}"))?;
    let password: Vec<u16> = request
        .get("passwordUtf16")
        .and_then(|value| value.as_array())
        .map(|array| {
            array
                .iter()
                .filter_map(|value| value.as_u64().map(|unit| unit as u16))
                .collect()
        })
        .unwrap_or_default();
    if password.is_empty() {
        return Err("request file has no password".to_string());
    }
    let repaired = sb::repair_pending_provisioning_with_live_sid(
        data_root,
        &attested,
        &password,
    )
    .map_err(|error| error.to_string())?;
    // Password material consumed: delete the request file now. The result
    // file (no secret) stays for diagnosis.
    std::fs::remove_file(&request_path).ok();
    Ok(repaired)
}

/// Shared helper-proof loader: newest `*.request.result.json` (attested
/// SID) + surviving `*.request.json` (caller-held password). Returns
/// `(attested_sid, password)`. The request file is NOT deleted here; the
/// caller deletes it after the credential is published.
#[cfg(windows)]
fn load_helper_proof(
    data_root: &std::path::Path,
) -> Result<(String, Vec<u16>, std::path::PathBuf), String> {
    let elevated = data_root.join("elevated");
    let mut results: Vec<_> = std::fs::read_dir(&elevated)
        .map_err(|error| format!("elevated dir read failed: {error}"))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .filter(|path| path.to_string_lossy().contains(".request.result.json"))
        .collect();
    results.sort_by_key(|path| {
        path.metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(std::time::UNIX_EPOCH)
    });
    let result_path = results.pop().ok_or("no helper result file")?;
    let result_bytes =
        std::fs::read(&result_path).map_err(|error| format!("result read failed: {error}"))?;
    let result: serde_json::Value =
        serde_json::from_slice(&result_bytes).map_err(|error| format!("result parse: {error}"))?;
    if result.get("status").and_then(|value| value.as_str()) != Some("ok") {
        return Err(format!(
            "helper reported failure: {}",
            result
                .get("errorDetail")
                .and_then(|value| value.as_str())
                .unwrap_or("unknown")
        ));
    }
    let attested = result
        .get("accountSid")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    if attested.trim().is_empty() {
        return Err("helper result has no SID".to_string());
    }
    let stem = result_path
        .to_string_lossy()
        .replace(".request.result.json", "");
    let request_path = std::path::PathBuf::from(format!("{stem}.request.json"));
    let request_bytes =
        std::fs::read(&request_path).map_err(|error| format!("request read failed: {error}"))?;
    let request: serde_json::Value =
        serde_json::from_slice(&request_bytes).map_err(|error| format!("request parse: {error}"))?;
    let password: Vec<u16> = request
        .get("passwordUtf16")
        .and_then(|value| value.as_array())
        .map(|array| {
            array
                .iter()
                .filter_map(|value| value.as_u64().map(|unit| unit as u16))
                .collect()
        })
        .unwrap_or_default();
    if password.is_empty() {
        return Err("request file has no password".to_string());
    }
    Ok((attested, password, request_path))
}

/// No-record-but-live-account repair via the attested state machine.
#[cfg(windows)]
fn try_complete_unrecorded_repair(
    data_root: &std::path::Path,
) -> Result<code_dweller_lib::sandbox_account::SandboxAccountRecord, String> {
    use code_dweller_lib::sandbox_account as sb;
    let (attested, mut password, request_path) = load_helper_proof(data_root)?;
    let attestation = sb::RepairAttestation {
        attested_sid: attested,
        password_utf16: password.clone(),
    };
    for unit in password.iter_mut() {
        *unit = 0;
    }
    let record = sb::run_attested_sandbox_repair(
        data_root,
        attestation,
    )
    .map_err(|error| error.to_string())?;
    std::fs::remove_file(&request_path).ok();
    Ok(record)
}
