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
///
/// C15 — these are **unconditional compatibility classifications**: the
/// destination is a Flint-owned path (a builtin, or "run the command directly"
/// because `run_command` already is the shell). Nothing here is a mere
/// preference, so nothing here is overridable by user or project intent.
///
/// Preference steers live in [`PREFERENCE_STEERS`] instead, because they make a
/// weaker claim and must be bypassable.
pub const ALIAS_STEERS: &[SteerRow] = &[
    SteerRow {
        commands: &["curl", "wget", "httpie", "http"],
        kind: "builtin_alias",
        use_instead: "fetch",
        example: Some("fetch http://127.0.0.1:8000/page.html | head -c 500"),
        note: "curl and wget are accepted directly for their common flags; the fetch builtin is the full first-party HTTP surface (or browser_navigate for rendered pages)",
    },
    SteerRow {
        commands: &["cmd", "cmd.exe"],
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

/// C15 — preference steers: "no trusted reason to choose this noncanonical
/// tool, so use the canonical one."
///
/// These rows make a deliberately WEAKER claim than [`ALIAS_STEERS`]. They do
/// not say the command is unsupported or unavailable — `npm`, `pnpm`, `yarn`,
/// `npx`, `bunx`, `pip` and `pip3` are ordinary external capabilities that a
/// user may legitimately grant, and every one of them can be reached when a
/// validated executable exists on the effective PATH
/// (`mcp::effective_path()`) or the user grants it. A prior C15 revision
/// removed these rows on the false premise that `bun`/`python` were unreachable
/// for lacking a builtin or static registry entry; production contradicts that
/// (`manifest::INITIAL_CAPABILITIES` seeds `bun`, `node`, `python`, `python3`,
/// and `CodeDwellerFlintHost::find_executable_on_path` resolves real
/// executables). They are restored here as *conditional* rows: see
/// [`preference_steer`], which consults the trusted [`PreferenceContext`] and
/// falls through to ordinary capability classification whenever the user or the
/// project genuinely needs the original tool.
///
/// The steer never grants or invents the destination. `bun` and `python` reach
/// the normal capability path — a real grant, or `CapabilityRequired` when a
/// validated executable exists — the moment the agent actually runs them.
pub const PREFERENCE_STEERS: &[SteerRow] = &[
    SteerRow {
        commands: &["npx", "bunx"],
        kind: "preference",
        use_instead: "bun x",
        example: Some("bun x <package> [args]"),
        note: "bun is the canonical JavaScript runtime here; say so if this project or this turn must use npx or bunx",
    },
    SteerRow {
        commands: &["npm", "pnpm", "yarn"],
        kind: "preference",
        use_instead: "bun",
        example: Some("bun install"),
        note: "bun is the canonical JavaScript package manager here; say so if this project or this turn must use npm, pnpm or yarn",
    },
    SteerRow {
        commands: &["pip", "pip3"],
        kind: "preference",
        use_instead: "python -m pip",
        example: Some("python -m pip install <package>"),
        note: "module invocation avoids PATH-dependent pip shims; say so if this project or this turn must use the pip shim directly",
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
/// alternative already exists. Unconditional: the destination is a Flint-owned
/// path, so no user or project preference can make the original form correct.
pub fn alias_steer(command: &str) -> Option<Steer> {
    lookup(ALIAS_STEERS, command).map(to_steer)
}

/// C15 — the preference-aware steer, or `None` when the steer must not apply.
///
/// Returns `None` (so the command falls through to ordinary capability
/// classification) whenever trusted evidence says this tool is what the user
/// or the project actually wants:
///
/// 1. the real latest user message named it explicitly, or
/// 2. the authoritative working root carries unambiguous project evidence for
///    its family.
///
/// A capability grant is deliberately NOT such evidence. "npm is granted" answers
/// *may npm run*, not *should the agent be choosing npm here*, so a global
/// grant alone leaves the canonical preference in force.
pub fn preference_steer(
    command: &str,
    preferences: &crate::flint::preference::PreferenceContext,
) -> Option<Steer> {
    let row = lookup(PREFERENCE_STEERS, command)?;
    if preferences.bypasses_preference(command) {
        return None;
    }
    let mut steer = to_steer(row);
    // The steer still applies — this is a different tool from the one the user
    // asked for — but say why, so a user who deliberately chose another tool is
    // not silently overridden. The steer remains a preference, never a denial.
    if let Some(requested) = preferences.user_tool() {
        let same_tool = crate::flint::preference::PackageTool::from_command(command)
            .map(|tool| tool == requested)
            .unwrap_or(false);
        if !same_tool {
            steer = steer.note(format!(
                "the canonical tool here is {}, but this turn explicitly asked for {}",
                row.use_instead,
                requested.as_str()
            ));
        }
    }
    Some(steer)
}

/// C15: the executable a preference row's destination actually names — the
/// first word of `use_instead` (`bun x` -> `bun`, `python -m pip` -> `python`).
///
/// This is the command whose reachability decides whether the steer may be
/// emitted at all: a preference that points at an unrunnable tool is a dead end.
pub fn preference_destination_head(command: &str) -> Option<&'static str> {
    let row = lookup(PREFERENCE_STEERS, command)?;
    Some(
        row.use_instead
            .split_whitespace()
            .next()
            .unwrap_or(row.use_instead),
    )
}

/// Steer for a command that is a deliberate, permanent policy denial.
pub fn policy_steer(command: &str) -> Option<Steer> {
    lookup(POLICY_STEERS, command).map(to_steer)
}

/// Steer for a registry-recognized command awaiting a user grant (§8 airlock).
pub fn grant_steer(command: &str) -> Steer {
    Steer::new("request_capability")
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
                (&["cmd", "cmd.exe"] as &[&str], "POSIX syntax in run_command"),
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
                &["schtasks"] as &[&str],
            ]
        );
        let preference: Vec<(&[&str], &str)> = PREFERENCE_STEERS
            .iter()
            .map(|row| (row.commands, row.use_instead))
            .collect();
        assert_eq!(
            preference,
            vec![
                (&["npx", "bunx"] as &[&str], "bun x"),
                (&["npm", "pnpm", "yarn"] as &[&str], "bun"),
                (&["pip", "pip3"] as &[&str], "python -m pip"),
            ]
        );
        // The two tables must never overlap: a command that is an unconditional
        // compatibility form must not also be a preference row, or the bypass
        // could silently re-enable a destination that is not Flint-owned.
        for alias_row in ALIAS_STEERS {
            for command in alias_row.commands {
                assert!(
                    lookup(PREFERENCE_STEERS, command).is_none(),
                    "{command} is both an alias and a preference row"
                );
            }
        }
    }

    /// C15: an UNCONDITIONAL alias steer must name a Flint-owned destination —
    /// a builtin, or prose meaning "rewrite the script". A destination that is
    /// merely another external tool belongs in `PREFERENCE_STEERS` instead,
    /// because it cannot be asserted unconditionally.
    #[test]
    fn every_unconditional_alias_destination_is_flint_owned() {
        for row in ALIAS_STEERS {
            let destination = row.use_instead;
            let looks_like_a_command = destination
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "_-.".contains(character));
            if looks_like_a_command {
                assert!(
                    super::super::builtins::is_builtin(destination),
                    "unconditional alias destination '{destination}' is neither a builtin nor prose"
                );
            }
        }
    }

    /// C15: the package-manager and pip families are PREFERENCE steers, not
    /// unconditional aliases. They are restored deliberately — `bun`, `node` and
    /// `python` are genuine Code Dweller capabilities (`INITIAL_CAPABILITIES`
    /// seeds them; `find_executable_on_path` resolves real executables on
    /// `mcp::effective_path()`), so the earlier removal on an "unreachable"
    /// premise was wrong.
    #[test]
    fn package_managers_are_preference_steers_not_aliases() {
        use crate::flint::preference::PreferenceContext;
        let none = PreferenceContext::none();
        for command in ["npm", "pnpm", "yarn", "npx", "bunx", "pip", "pip3"] {
            assert!(
                alias_steer(command).is_none(),
                "{command} must not be an unconditional alias"
            );
            let steer = preference_steer(command, &none)
                .unwrap_or_else(|| panic!("{command} must keep its canonical preference"));
            assert_eq!(steer.kind, "preference", "{command}");
            assert!(steer.use_instead.is_some(), "{command}");
        }
        // The destinations themselves are never steered: they are what the
        // agent should reach for.
        for command in ["bun", "python", "node"] {
            assert!(alias_steer(command).is_none(), "{command}");
            assert!(preference_steer(command, &none).is_none(), "{command}");
        }
    }

    /// C15: the preference steer is bypassed exactly when trusted evidence says
    /// the original tool is the one that belongs here, and never otherwise.
    #[test]
    fn preference_steer_yields_to_user_and_project_intent() {
        use crate::flint::preference::{PackageTool, PreferenceContext};

        // No evidence: canonical preference stands for the whole family.
        let none = PreferenceContext::none();
        for command in ["npm", "pnpm", "yarn", "npx", "bunx", "pip", "pip3"] {
            assert!(preference_steer(command, &none).is_some(), "{command}");
        }

        // Explicit user request: only that family is exempt.
        let user = PreferenceContext::with_user_tool(PackageTool::Npm);
        assert!(preference_steer("npm", &user).is_none());
        assert!(preference_steer("npx", &user).is_none(), "npx is the npm runner");
        for command in ["pnpm", "yarn", "bunx", "pip"] {
            assert!(
                preference_steer(command, &user).is_some(),
                "{command} is not what the user asked for"
            );
        }
    }

    #[test]
    fn every_row_renders_a_teaching_line() {
        use crate::flint::preference::PreferenceContext;
        let none = PreferenceContext::none();
        for row in ALIAS_STEERS.iter().chain(POLICY_STEERS.iter()) {
            for command in row.commands {
                let steer = alias_steer(command).or_else(|| policy_steer(command)).unwrap();
                let rendered = steer.render();
                assert!(rendered.starts_with("steer: "), "{command}: {rendered}");
                assert!(steer.use_instead.is_some(), "{command} must name an alternative");
            }
        }
        for row in PREFERENCE_STEERS {
            for command in row.commands {
                let steer =
                    preference_steer(command, &none).expect("preference must teach");
                assert!(steer.render().starts_with("steer: "), "{command}");
                assert!(steer.use_instead.is_some(), "{command}");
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

    /// C15: the shell-host wrapper family is a genuine Flint-owned redirect —
    /// `run_command` is already the shell, so the destination ("the command
    /// directly") is a real supported path on both sides.
    #[test]
    fn shell_host_wrappers_steer_to_a_path_flint_actually_takes() {
        for command in ["sh", "bash", "zsh", "dash", "cmd", "cmd.exe"] {
            let steer = alias_steer(command).expect("shell host must be a Flint-owned alias");
            assert_eq!(steer.kind, "builtin_alias", "{command}");
            assert!(steer.example.is_some(), "{command} must include a runnable example");
        }
    }
}
