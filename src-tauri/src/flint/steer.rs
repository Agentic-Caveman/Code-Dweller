//! WS-C: the steer table. Every denial names the sanctioned alternative or
//! the human path to a grant. Grown from log mining, not speculation — each
//! row exists because agents have reached for the denied command in real
//! sessions (2026-07-13 corpus and the mined histogram in
//! `flint-oracle/corpus-v1.json`).

use super::error::Steer;

/// A denied-command → sanctioned-alternative row. The table is data (not
/// match arms) so the snapshot test can assert the complete surface and a
/// rename can never silently orphan a steer.
pub struct SteerRow {
    pub commands: &'static [&'static str],
    pub kind: &'static str,
    pub use_instead: &'static str,
    pub example: Option<&'static str>,
    pub note: &'static str,
}

/// Commands that have a first-party builtin or sanctioned replacement.
/// Consulted before the airlock registry so a coverage question never turns
/// into a grant card when a builtin already answers it.
pub const ALIAS_STEERS: &[SteerRow] = &[
    SteerRow {
        commands: &["curl", "wget", "httpie", "http"],
        kind: "builtin_alias",
        use_instead: "fetch",
        example: Some("fetch http://127.0.0.1:8000/page.html | head -c 500"),
        note: "curl and wget are accepted directly for their common flags; the fetch builtin is the full first-party HTTP surface (or browser_navigate for rendered pages)",
    },
    SteerRow {
        commands: &["apt-get", "apt", "brew", "winget", "choco", "scoop"],
        kind: "capability_grant",
        use_instead: "the capability airlock",
        example: None,
        note: "Flint never installs software itself; invoke the tool you need and a grant card lets the user resolve or install it",
    },
    SteerRow {
        commands: &["npx", "bunx"],
        kind: "builtin_alias",
        use_instead: "bun x",
        example: Some("bun x <package> [args]"),
        note: "bun is the manifested JavaScript runtime",
    },
    SteerRow {
        commands: &["npm", "pnpm", "yarn"],
        kind: "builtin_alias",
        use_instead: "bun",
        example: Some("bun install"),
        note: "bun is the manifested JavaScript package manager",
    },
    SteerRow {
        commands: &["pip", "pip3"],
        kind: "builtin_alias",
        use_instead: "python -m pip",
        example: Some("python -m pip install <package>"),
        note: "python is manifested; module invocation avoids PATH-dependent pip shims",
    },
    SteerRow {
        commands: &["powershell", "pwsh", "cmd", "cmd.exe"],
        kind: "builtin_alias",
        use_instead: "POSIX syntax in run_command",
        example: Some("ls -a | grep pattern"),
        note: "run_command is a bash-shaped batch runtime; write POSIX, not PowerShell or CMD",
    },
    SteerRow {
        commands: &["sh", "bash", "zsh", "dash"],
        kind: "builtin_alias",
        use_instead: "the command directly",
        example: Some("printf '%s\\n' hello | grep hello"),
        note: "run_command already is the shell; drop the sh/bash -c wrapper and run the inner command",
    },
];

/// Permanent policy denials. These are load-bearing walls, not coverage gaps;
/// the steer says why and what to do instead.
pub const POLICY_STEERS: &[SteerRow] = &[
    SteerRow {
        commands: &["sudo", "runas", "su", "doas"],
        kind: "policy",
        use_instead: "an unprivileged alternative",
        example: None,
        note: "no privilege elevation exists in Flint; state what you need instead and the user can run it themselves",
    },
    SteerRow {
        commands: &["dd"],
        kind: "policy",
        use_instead: "cp, head -c, or tail -c",
        example: Some("head -c 1024 input.bin > sample.bin"),
        note: "raw device/block writes are permanently out of scope",
    },
    SteerRow {
        commands: &["mount", "umount", "mkfs", "fdisk", "diskpart"],
        kind: "policy",
        use_instead: "existing mounted paths",
        example: None,
        note: "volume and filesystem management is permanently out of scope",
    },
    SteerRow {
        commands: &["fg", "bg", "jobs", "disown", "nohup", "screen", "tmux"],
        kind: "policy",
        use_instead: "one batch command per run_command call",
        example: None,
        note: "Flint is batch-only; there is no job control. ps and kill see only Flint's own children",
    },
    SteerRow {
        commands: &["eval"],
        kind: "policy",
        use_instead: "the expanded command directly",
        example: None,
        note: "dynamic re-parsing is permanently denied; write the final command",
    },
    SteerRow {
        commands: &["schtasks"],
        kind: "policy",
        use_instead: "the host scheduled-task broker",
        example: None,
        note: "host persistence is broker-reviewed; ask the user to schedule it",
    },
];

fn lookup(table: &'static [SteerRow], command: &str) -> Option<&'static SteerRow> {
    table
        .iter()
        .find(|row| row.commands.iter().any(|name| name.eq_ignore_ascii_case(command)))
}

fn to_steer(row: &SteerRow) -> Steer {
    let mut steer = Steer::new(row.kind).use_instead(row.use_instead).note(row.note);
    if let Some(example) = row.example {
        steer = steer.example(example);
    }
    steer
}

/// Steer for a command denied at the capability manifest because a sanctioned
/// alternative already exists.
pub fn alias_steer(command: &str) -> Option<Steer> {
    lookup(ALIAS_STEERS, command).map(to_steer)
}

/// Steer for a command that is a deliberate, permanent policy denial.
pub fn policy_steer(command: &str) -> Option<Steer> {
    lookup(POLICY_STEERS, command).map(to_steer)
}

/// Steer for a registry-recognized command awaiting a user grant (§8 airlock).
pub fn grant_steer(command: &str) -> Steer {
    Steer::new("capability_grant")
        .use_instead(format!("a user grant for '{command}' (pin an absolute executable)"))
        .note(format!(
            "ask the user to grant '{command}' — the grant pins an absolute executable and never performs PATH execution"
        ))
}

/// Steer for a command head that is neither a supported builtin nor a
/// validated external executable. This is deliberately not a grant steer:
/// Flint must not offer capability acquisition without positive evidence.
pub fn unknown_command_steer(command: &str) -> Steer {
    Steer::new("unknown_command")
        .use_instead("a supported Flint builtin or an executable resolved on PATH")
        .example(format!("command -v {command}"))
        .note(format!(
            "'{command}' was not found as a supported command or a validated executable on PATH"
        ))
}

/// Steer attached to failures on paths that lost backslashes to POSIX
/// escaping (WS-E).
pub fn windows_path_steer(example_path: &str) -> Steer {
    Steer::new("windows_path_quoting")
        .use_instead("single quotes or forward slashes for Windows paths")
        .example(format!("'{example_path}'"))
        .note("an unquoted backslash escapes the next character unless the word starts with a drive prefix like E:\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WS-F snapshot: the complete steer table. A rename or removal must fail
    /// here loudly instead of silently orphaning a steer.
    #[test]
    fn steer_table_snapshot_is_complete() {
        let alias: Vec<(&[&str], &str)> = ALIAS_STEERS
            .iter()
            .map(|row| (row.commands, row.use_instead))
            .collect();
        assert_eq!(
            alias,
            vec![
                (
                    &["curl", "wget", "httpie", "http"] as &[&str],
                    "fetch"
                ),
                (
                    &["apt-get", "apt", "brew", "winget", "choco", "scoop"] as &[&str],
                    "the capability airlock"
                ),
                (&["npx", "bunx"] as &[&str], "bun x"),
                (&["npm", "pnpm", "yarn"] as &[&str], "bun"),
                (&["pip", "pip3"] as &[&str], "python -m pip"),
                (
                    &["powershell", "pwsh", "cmd", "cmd.exe"] as &[&str],
                    "POSIX syntax in run_command"
                ),
                (
                    &["sh", "bash", "zsh", "dash"] as &[&str],
                    "the command directly"
                ),
            ]
        );
        let policy: Vec<&[&str]> = POLICY_STEERS.iter().map(|row| row.commands).collect();
        assert_eq!(
            policy,
            vec![
                &["sudo", "runas", "su", "doas"] as &[&str],
                &["dd"] as &[&str],
                &["mount", "umount", "mkfs", "fdisk", "diskpart"] as &[&str],
                &["fg", "bg", "jobs", "disown", "nohup", "screen", "tmux"] as &[&str],
                &["eval"] as &[&str],
                &["schtasks"] as &[&str],
            ]
        );
    }

    #[test]
    fn every_row_renders_a_teaching_line() {
        for row in ALIAS_STEERS.iter().chain(POLICY_STEERS.iter()) {
            for command in row.commands {
                let steer = alias_steer(command).or_else(|| policy_steer(command)).unwrap();
                let rendered = steer.render();
                assert!(rendered.starts_with("steer: "), "{command}: {rendered}");
                assert!(steer.use_instead.is_some(), "{command} must name an alternative");
            }
        }
    }

    #[test]
    fn curl_steer_matches_spec_example() {
        let steer = alias_steer("curl").unwrap();
        assert_eq!(steer.kind, "builtin_alias");
        assert_eq!(steer.use_instead.as_deref(), Some("fetch"));
        assert_eq!(
            steer.example.as_deref(),
            Some("fetch http://127.0.0.1:8000/page.html | head -c 500")
        );
    }

    #[test]
    fn bunx_steers_to_the_same_sanctioned_bun_x_path_as_npx() {
        let steer = alias_steer("bunx").expect("bunx must be a first-party alias");
        assert_eq!(steer.kind, "builtin_alias");
        assert_eq!(steer.use_instead.as_deref(), Some("bun x"));
        assert_eq!(steer.example.as_deref(), Some("bun x <package> [args]"));
    }
}
