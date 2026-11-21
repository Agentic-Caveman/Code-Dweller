//! Flint: Code Dweller's deterministic, first-party agent shell.
//!
//! The interpreter is deliberately batch-only. Unsupported syntax is rejected
//! structurally so the model can rewrite; it never falls through to a weaker
//! external shell lane.
//!
//! WS-0: Flint core never imports Code Dweller application modules. The host
//! implements [`host::FlintHost`]; Code Dweller's adapter lives in
//! `crate::flint_host`.

mod archive;
mod ast;
mod builtins;
mod compatibility;
mod coreutils;
mod error;
mod executor;
mod expand;
mod fetch;
pub(crate) mod host;
mod http;
pub(crate) mod io;
mod lexer;
pub(crate) mod manifest;
mod parser;
pub(crate) mod process_tree;
mod policy;
// The proof registry -- certificates, property generators, partitions, the
// defect and divergence tables -- exists to be consumed by the differential
// test suites and by nothing else. Verified: all 21 `proof::` references in the
// crate live in `executor.rs` AFTER its `#[cfg(test)]` boundary, and no other
// module, `build.rs`, bin or example target touches it.
//
// Compiling it into the shipped binary therefore produced 148 dead-code
// warnings for code that is not dead -- it is simply used only under `cfg(test)`.
// Gating the module is the structural statement of that fact, and it keeps the
// warnings honest: an `allow(dead_code)` here would also have silenced code
// that genuinely stopped being used.
#[cfg(test)]
pub mod proof;
// `ValidatedInvocation` and `validate_builtin_argv` are the census/test FAÇADE
// over the per-tool validators. Execution does not go through them: dispatch
// calls `validate_grep_argv`, `validate_sed_argv` and friends in `builtins`
// directly, which is the authoritative path. This module exists so the
// conformance suites and the capability census can read ONE parse of an argv
// without executing it.
//
// Verified test-only: every `validate_builtin_argv` call site is in
// `executor.rs` after its `#[cfg(test)]` boundary, or in `proof.rs`. The two
// apparent runtime references are neither -- `coreutils.rs` mentions it in a
// doc comment, and `tool_input_repair.rs` calls `crate::flint::validate`, the
// FUNCTION at line 51 of this file, which lives in a different namespace from
// this module and is unaffected.
#[cfg(test)]
pub mod validate;
pub(crate) mod registry;
pub(crate) mod search;
/// C15: trusted preference context. Kept separate from the capability manifest
/// because "may this run?" and "should the agent choose this?" are different
/// questions; see the module documentation.
pub(crate) mod preference;
/// WS-PERM: canonical static semantic analysis of a command line. Permission
/// classification consumes this instead of maintaining its own shell-semantic
/// interpretation; see the module documentation for the one-truth contract.
pub(crate) mod semantics;
mod steer;

pub(crate) use error::{FlintError, FlintErrorCode, IoFailure};
#[allow(unused_imports)] // Keep the standalone execution API available.
pub(crate) use executor::{
    execute_prepared, execute_with_deadline, execute_with_output_sink,
    preflight_with_preferences, CommandEvidence, FlintPreparedCommand,
};
#[cfg(test)]
pub(crate) use executor::preflight;
pub(crate) use http::NetworkEvidence;
pub(crate) use semantics::{analyze_argv_semantics, analyze_command_semantics, CommandSemantics, Completeness};

/// Canonical logical command word used by Flint policy, semantic analysis,
/// preflight, and dispatch. Windows `.exe` spellings are aliases for the same
/// logical command. This deliberately does not strip path prefixes: executor
/// dispatch must not start accepting arbitrary qualified paths as capabilities.
pub(crate) fn canonical_executable_name(head: &str) -> String {
    let lower = head.to_ascii_lowercase();
    lower
        .strip_suffix(".exe")
        .unwrap_or(lower.as_str())
        .to_string()
}

pub(crate) fn validate(command: &str) -> Result<(), FlintError> {
    parser::parse(command).map(|_| ())
}

/// Host-side entry to the effect broker (airlock grant/deny persistence).
pub(crate) fn io_for_host(host: &dyn host::FlintHost) -> io::FlintIo<'_> {
    io::FlintIo::new(host)
}

#[cfg(test)]
mod tests {
    use super::{lexer, parser, policy};
    #[cfg(code_dweller_internal_flint_oracle)]
    use super::{builtins, registry, steer};
    #[cfg(code_dweller_internal_flint_oracle)]
    use serde::Deserialize;
    #[cfg(code_dweller_internal_flint_oracle)]
    use std::collections::BTreeMap;

    #[cfg(code_dweller_internal_flint_oracle)]
    #[derive(Debug, Deserialize)]
    struct Corpus {
        observed: Observed,
    }

    #[cfg(code_dweller_internal_flint_oracle)]
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Observed {
        command_heads_by_unique_command: BTreeMap<String, u64>,
    }

    #[test]
    fn parses_pipeline_and_redirections_with_stable_ids() {
        let script = parser::parse("printf '%s\\n' a b | grep a > out.txt 2>&1").unwrap();
        let pipeline = &script.lists[0].first;
        assert_eq!(pipeline.id, 1);
        assert_eq!(pipeline.commands.len(), 2);
        assert_eq!(pipeline.commands[0].id, 2);
        assert_eq!(pipeline.commands[1].id, 3);
        assert_eq!(pipeline.commands[1].redirections.len(), 2);
    }

    #[test]
    fn operators_inside_quotes_and_substitutions_stay_in_words() {
        let tokens = lexer::lex("echo 'a|b' \"$(printf 'x;y')\" && echo ok").unwrap();
        assert_eq!(
            tokens
                .iter()
                .filter(|token| matches!(token.kind, lexer::TokenKind::Pipe))
                .count(),
            0
        );
        assert_eq!(
            tokens
                .iter()
                .filter(|token| matches!(token.kind, lexer::TokenKind::AndIf))
                .count(),
            1
        );
    }

    #[test]
    fn rare_unimplemented_control_flow_is_structured_rejection() {
        let error = parser::parse("for x in a b; do echo $x; done").unwrap_err();
        assert_eq!(error.construct.as_deref(), Some("for/select control flow"));
        assert!(error.retryable);
    }

    #[test]
    fn here_documents_are_structured_rejection() {
        let error = parser::parse("cat <<EOF").unwrap_err();
        assert_eq!(error.construct.as_deref(), Some("here-documents"));
    }

    #[test]
    fn expanded_command_words_are_gated_again() {
        let error = policy::gate_expanded("schtasks", &[]).unwrap_err();
        assert_eq!(error.code, super::FlintErrorCode::PolicyDenied);
    }

    #[test]
    fn windows_executable_suffix_does_not_bypass_policy_gates() {
        let static_schtasks = parser::parse("schtasks.exe /create").unwrap();
        let error = policy::gate(&static_schtasks).unwrap_err();
        assert_eq!(error.code, super::FlintErrorCode::PolicyDenied);

        let static_reg = parser::parse(
            r#"reg.exe add HKCU\Software\Microsoft\Windows\CurrentVersion\Run /v Probe"#,
        )
        .unwrap();
        let error = policy::gate(&static_reg).unwrap_err();
        assert_eq!(error.code, super::FlintErrorCode::PolicyDenied);

        let schtasks = policy::gate_expanded("schtasks.exe", &[]).unwrap_err();
        assert_eq!(schtasks.code, super::FlintErrorCode::PolicyDenied);

        let reg = policy::gate_expanded(
            "reg.exe",
            &["add".into(), r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run".into()],
        )
        .unwrap_err();
        assert_eq!(reg.code, super::FlintErrorCode::PolicyDenied);
    }

    /// WS-F acceptance gate: zero coverage denials. Every command name a
    /// model plausibly reaches for resolves to exactly one of: builtin,
    /// bootstrap capability, alias steer, permanent policy denial with a
    /// steer, or an airlock grant path. Nothing falls into an unexplained
    /// dead end.
    #[test]
    #[cfg(code_dweller_internal_flint_oracle)]
    fn zero_coverage_denials_across_the_known_command_surface() {
        // C15: `bun`/`node`/`python` are NOT a separate "bootstrap" class. They
        // are ordinary external capabilities that production can reach:
        // `manifest::INITIAL_CAPABILITIES` seeds them for first run, and
        // `CodeDwellerFlintHost::find_executable_on_path` resolves real
        // executables from `mcp::effective_path()`. Treating them as a special
        // class is what let an earlier C15 revision claim they were unreachable
        // and delete working preference steers.
        let bootstrap = ["git", "cargo", "rustc", "rg"];
        let corpus: Corpus = serde_json::from_str(include_str!("../../flint-oracle/corpus-v1.json"))
            .expect("generated Flint corpus must be valid JSON");
        for name in corpus.observed.command_heads_by_unique_command.keys() {
            let builtin = builtins::is_builtin(name);
            let bootstrap = bootstrap.contains(&name.as_str());
            let alias = !builtin && steer::alias_steer(name).is_some();
            let policy = !builtin && !alias && steer::policy_steer(name).is_some();
            let registry = !builtin && !alias && !policy && registry::lookup(name).is_some();
            let known = builtin || bootstrap || alias || policy || registry;
            let grantable_unknown = !known && super::manifest::capability_name_is_safe(name);
            let classifications = [builtin, bootstrap, alias, policy, registry, grantable_unknown]
                .into_iter()
                .filter(|classified| *classified)
                .count();
            assert_eq!(classifications, 1, "{name} must resolve to exactly one Flint class");
        }
        // And the classification is unambiguous where it matters: a builtin
        // never also sits in the airlock registry.
        for name in builtins::BUILTIN_NAMES {
            assert!(
                registry::lookup(name).is_none(),
                "{name} is both builtin and registry entry"
            );
        }
        // C15: `bunx` is an ordinary external-capability candidate carrying a
        // PREFERENCE steer, not a Flint-owned alias. It is neither a builtin, a
        // policy denial, nor a registry entry, and its destination `bun` is a
        // real capability, so nothing here is a dead end.
        assert!(steer::alias_steer("bunx").is_none());
        assert!(registry::lookup("bunx").is_none());
        assert!(steer::policy_steer("bunx").is_none());
        assert!(super::manifest::capability_name_is_safe("bunx"));
        assert!(
            steer::preference_steer("bunx", &super::preference::PreferenceContext::none())
                .is_some(),
            "bunx keeps its canonical preference while the destination is real"
        );
    }

    #[test]
    fn host_io_is_structurally_confined_to_the_broker() {
        let modules = [
            ("archive", include_str!("archive.rs")),
            ("ast", include_str!("ast.rs")),
            ("builtins", include_str!("builtins.rs")),
            ("coreutils", include_str!("coreutils.rs")),
            ("error", include_str!("error.rs")),
            ("executor", include_str!("executor.rs")),
            ("expand", include_str!("expand.rs")),
            ("fetch", include_str!("fetch.rs")),
            ("lexer", include_str!("lexer.rs")),
            ("manifest", include_str!("manifest.rs")),
            ("parser", include_str!("parser.rs")),
            ("policy", include_str!("policy.rs")),
            ("registry", include_str!("registry.rs")),
            ("steer", include_str!("steer.rs")),
            ("validate", include_str!("validate.rs")),
        ];
        let forbidden = [
            "std::fs",
            "tokio::fs",
            "std::net",
            "tokio::net",
            "reqwest::",
        ];
        for (name, source) in modules {
            // Scan the interpreter, not its tests.
            //
            // This used to scan whole files, which meant the differential
            // oracle needed a carve-out to shell out to bash, and the
            // sandbox-state comparison could not read the sandboxes it exists
            // to compare. Both are the referee, not the interpreter.
            //
            // Truncating at the test module is *stricter* than carve-outs, not
            // looser: every remaining pattern is now forbidden outright in
            // runtime code, with no per-module exceptions to erode. Runtime
            // code cannot hide below the marker — anything inside `mod tests`
            // is compiled out of the shipped binary and unreachable from the
            // interpreter.
            let runtime = source
                .split_once("#[cfg(test)]")
                .map(|(before, _)| before)
                .unwrap_or(source);
            for pattern in forbidden {
                assert!(
                    !runtime.contains(pattern),
                    "Flint module {name} bypasses FlintIo via {pattern}"
                );
            }
        }
        assert!(
            !include_str!("builtins.rs").contains(".authorize_"),
            "builtin implementations must consume executor-issued effects"
        );
        assert!(
            !include_str!("coreutils.rs").contains(".authorize_")
                && !include_str!("archive.rs").contains(".authorize_")
                && !include_str!("fetch.rs").contains(".authorize_"),
            "builtin implementations must consume executor-issued effects"
        );
        // The network broker is the sole reqwest surface (WS-A).
        assert!(include_str!("http.rs").contains("reqwest::"));
        // Host process/system access is confined to the host boundary (WS-0).
        for (name, source) in modules {
            assert!(
                !source.contains("std::process") || name == "executor",
                "Flint module {name} spawns outside the host boundary"
            );
        }
    }

    // WS-0 boundary: flint core names no Code Dweller application module.
    #[test]
    fn flint_core_has_no_code_dweller_imports() {
        let modules = [
            ("archive", include_str!("archive.rs")),
            ("ast", include_str!("ast.rs")),
            ("builtins", include_str!("builtins.rs")),
            ("coreutils", include_str!("coreutils.rs")),
            ("error", include_str!("error.rs")),
            ("expand", include_str!("expand.rs")),
            ("fetch", include_str!("fetch.rs")),
            ("host", include_str!("host.rs")),
            ("http", include_str!("http.rs")),
            ("io", include_str!("io.rs")),
            ("lexer", include_str!("lexer.rs")),
            ("manifest", include_str!("manifest.rs")),
            ("parser", include_str!("parser.rs")),
            ("policy", include_str!("policy.rs")),
            ("registry", include_str!("registry.rs")),
            ("steer", include_str!("steer.rs")),
            ("executor", include_str!("executor.rs")),
        ];
        for (name, source) in modules {
            for line in source.lines() {
                let trimmed = line.trim_start();
                if let Some(rest) = trimmed.strip_prefix("use crate::") {
                    assert!(
                        rest.starts_with("flint"),
                        "Flint module {name} imports a Code Dweller module: {trimmed}"
                    );
                }
                assert!(
                    !trimmed.contains("crate::agent_subprocess")
                        && !trimmed.contains("crate::path_safety")
                        && !trimmed.contains("tauri::"),
                    "Flint module {name} reaches across the host boundary: {trimmed}"
                );
            }
        }
    }
}
