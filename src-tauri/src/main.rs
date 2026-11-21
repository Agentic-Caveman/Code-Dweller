// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    // A real packaged executable proves the immutable build values without
    // booting a second desktop instance. A Windows GUI-subsystem exe cannot
    // reliably return stdout to a terminal, so the verifier reads a JSON file.
    if argv.get(1).is_some_and(|arg| arg == "--cdw-build-info") {
        if argv.len() != 3 {
            std::process::exit(2);
        }
        let info = serde_json::json!({
            "commit": env!("CODE_DWELLER_BUILD_COMMIT"),
            "buildId": env!("CODE_DWELLER_BUILD_ID"),
            "version": env!("CARGO_PKG_VERSION"),
            "cdpSmokeBuild": cfg!(feature = "release-cdp-smoke"),
        });
        match std::fs::write(&argv[2], serde_json::to_vec(&info).expect("build info serializes")) {
            Ok(()) => std::process::exit(0),
            Err(_) => std::process::exit(1),
        }
    }
    if argv.get(1).is_some_and(|arg| arg == "--cdw-repair-action-log-root") {
        if argv.len() != 4 {
            eprintln!("Usage: --cdw-repair-action-log-root <previous-data-root> <current-data-root>");
            std::process::exit(2);
        }
        match code_dweller_lib::maintenance::repair_action_log_data_root(
            std::path::Path::new(&argv[2]),
            std::path::Path::new(&argv[3]),
        ) {
            Ok(state) => {
                println!("{}", serde_json::to_string(&state).expect("security state serializes"));
                std::process::exit(0);
            }
            Err(error) => {
                eprintln!("Action-log relocation verification failed: {error}");
                std::process::exit(1);
            }
        }
    }
    // F3 elevated provisioning helper: same-binary UAC entry point. When
    // argv contains `--cdw-elevated-provision <request-path>`, perform ONLY
    // the allow-listed NetUserAdd from the validated request file and exit
    // with the helper exit code — never initialize the Tauri runtime here.
    #[cfg(windows)]
    {
        // Collect argv once: the arguments are consumed positionally below
        // (each helper consumes the argument that follows its flag), and a
        // `for` loop would move the iterator out from under those reads.
        let mut index = 1usize;
        while index < argv.len() {
            let arg = &argv[index];
            index += 1;
            if arg == code_dweller_lib::sandbox_account::ELEVATED_PROVISION_ARG {
                let request_path = argv
                    .get(index)
                    .map(std::path::PathBuf::from);
                let code = match request_path {
                    Some(path) => {
                        code_dweller_lib::sandbox_account::run_elevated_provision_helper(&path)
                    }
                    None => {
                        code_dweller_lib::sandbox_account::ELEVATED_EXIT_BINDING_REFUSED
                    }
                };
                std::process::exit(code as i32);
            }
            if arg == code_dweller_lib::sandbox_account::ELEVATED_RESET_ARG {
                let request_path = argv
                    .get(index)
                    .map(std::path::PathBuf::from);
                let code = match request_path {
                    Some(path) => {
                        code_dweller_lib::sandbox_account::run_elevated_reset_helper(&path)
                    }
                    None => {
                        code_dweller_lib::sandbox_account::ELEVATED_EXIT_BINDING_REFUSED
                    }
                };
                std::process::exit(code as i32);
            }
            if arg == code_dweller_lib::sandbox_account::ELEVATED_CLEANUP_ARG {
                let request_path = argv
                    .get(index)
                    .map(std::path::PathBuf::from);
                let code = match request_path {
                    Some(path) => {
                        code_dweller_lib::sandbox_account::run_elevated_cleanup_helper(&path)
                    }
                    None => {
                        code_dweller_lib::sandbox_account::ELEVATED_EXIT_BINDING_REFUSED
                    }
                };
                std::process::exit(code as i32);
            }
            if arg == "--cdw-runner" {
                // Remaining argv (12 fields): endpoint nonceHex ownerId
                // ownerRevision permitId workspaceId incarnation
                // assignmentRevision hostProcessHandle stdinRead
                // stdoutWrite stderrWrite.
                //
                // ONE pipe connection is retained across the whole
                // conversation: handshake, host ack, launch request, target
                // creation, launch result. The runner creates the target
                // under a restricted token derived from its own
                // (sandbox-account) logon context — the privilege-free path
                // required when the ordinary host is non-elevated —
                // duplicates the target handles INTO the host, and exits
                // without resuming (the host is the sole resume authority).
                let rest: Vec<String> = argv
                    .iter()
                    .skip(2)
                    .map(|value| value.to_string_lossy().into_owned())
                    .collect();
                let code = code_dweller_lib::runner_ipc::windows_pipe::run_runner(&rest);
                std::process::exit(code as i32);
            }
        }
    }
    code_dweller_lib::run()
}
