use super::error::{FlintError, Steer};

/// The deliberately small set of shell words/forms Flint recognizes but does
/// not implement. Keeping this separate from builtin dispatch is important:
/// these are refusals, never successful no-ops and never capability lookups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UnsupportedShellConstruct {
    pub construct: &'static str,
    pub example: &'static str,
}

fn powershell_builtin_alias(raw: &str) -> Option<&'static str> {
    [
        ("Get-ChildItem", "ls"),
        ("Get-Content", "cat"),
        ("Get-Location", "pwd"),
        ("Select-String", "grep"),
    ]
    .iter()
    .find_map(|(head, builtin)| raw.eq_ignore_ascii_case(head).then_some(*builtin))
}

fn is_unsupported_powershell_head(raw: &str) -> bool {
    [
        "ForEach-Object",
        "Get-Date",
        "Out-String",
        "Select-Object",
        "Start-Process",
    ]
    .iter()
    .any(|head| raw.eq_ignore_ascii_case(head))
}

pub(crate) fn classify(raw: &str) -> Option<UnsupportedShellConstruct> {
    let plain = raw.trim_matches(['\'', '"']);
    if powershell_builtin_alias(plain).is_some() || is_unsupported_powershell_head(plain) {
        return Some(UnsupportedShellConstruct {
            construct: "PowerShell cmdlet compatibility form",
            example: "rewrite using the supported Flint batch-shell subset",
        });
    }
    let construct = match plain {
        "if" | "then" | "elif" | "else" | "fi" => UnsupportedShellConstruct {
            construct: "if/elif control flow",
            example: "run the supported commands separately and use && or ||",
        },
        "for" | "in" | "select" | "do" | "done" => UnsupportedShellConstruct {
            construct: "for/select control flow",
            example: "use separate supported commands instead of a shell loop",
        },
        "while" | "until" => UnsupportedShellConstruct {
            construct: "while/until control flow",
            example: "use a bounded sequence of supported commands",
        },
        "case" | "esac" => UnsupportedShellConstruct {
            construct: "case control flow",
            example: "use separate supported commands and explicit && or || branches",
        },
        "function" | "source" | "." | "eval" | "alias" | "unalias" | "read" | "set"
        | "shopt" | "trap" | "return" | "break" | "continue" | "local" | "declare"
        | "typeset" | "let" | "exec" => UnsupportedShellConstruct {
            construct: "unsupported shell builtin or function form",
            example: "rewrite using Flint builtins and external commands",
        },
        "[[" | "]]" => UnsupportedShellConstruct {
            construct: "shell conditional expressions",
            example: "use the supported test builtin ([ ... ])",
        },
        _ if raw.starts_with("$'") => UnsupportedShellConstruct {
            construct: "ANSI-C quoted strings",
            example: "use ordinary single- or double-quoted strings",
        },
        _ if plain.contains("=(") => UnsupportedShellConstruct {
            construct: "shell arrays",
            example: "pass explicit arguments to a supported command",
        },
        _ if plain.contains("()") => UnsupportedShellConstruct {
            construct: "shell functions",
            example: "run supported commands directly",
        },
        _ => return None,
    };
    Some(construct)
}

pub(crate) fn refusal(raw: &str, offset: usize) -> Option<FlintError> {
    let plain = raw.trim_matches(['\'', '"']);
    if let Some(builtin) = powershell_builtin_alias(plain) {
        return Some(
            FlintError::unsupported(format!("PowerShell cmdlet {plain}"), offset).with_steer(
                Steer::new("unsupported_construct")
                    .use_instead(builtin)
                    .example(format!("{builtin} <args>"))
                    .note(format!(
                        "{plain} is a recognized PowerShell compatibility form; use the supported Flint builtin instead"
                    )),
            ),
        );
    }
    if is_unsupported_powershell_head(plain) {
        return Some(
            FlintError::unsupported(format!("PowerShell cmdlet {plain}"), offset).with_steer(
                Steer::new("unsupported_construct")
                    .use_instead("the supported Flint batch-shell subset")
                    .example("rewrite the command using supported Flint commands")
                    .note(format!(
                        "{plain} is a recognized PowerShell compatibility form; no external command or capability request was used"
                    )),
            ),
        );
    }
    classify(raw).map(|construct| refusal_for_construct(construct.construct, offset))
}

pub(crate) fn refusal_for_construct(construct: &str, offset: usize) -> FlintError {
    FlintError::unsupported(construct, offset).with_steer(
        Steer::new("unsupported_construct")
            .use_instead("the supported Flint batch-shell subset")
            .example("rewrite the command without shell control flow or functions")
            .note(format!(
                "{construct} is recognized but unsupported; no external command or capability request was used"
            )),
    )
}

#[cfg(test)]
mod tests {
    use super::classify;

    #[test]
    fn classifier_is_bounded_and_does_not_match_arbitrary_words() {
        assert!(classify("if").is_some());
        assert!(classify("[[").is_some());
        assert!(classify("Get-ChildItem").is_some());
        assert!(classify("get-date").is_some());
        assert!(classify("no-such-tool-xyz").is_none());
        assert!(classify("command").is_none());
    }
}
