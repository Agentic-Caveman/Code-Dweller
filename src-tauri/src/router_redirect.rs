use serde_json::{json, Value};

const LIST_COMMANDS: &[&str] = &["get-childitem", "gci", "dir", "ls"];
const READ_COMMANDS: &[&str] = &["get-content", "cat", "type"];
const SEARCH_COMMANDS: &[&str] = &["select-string", "grep", "findstr"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolRedirect {
    pub(crate) matched_command: String,
    pub(crate) use_tool: &'static str,
    pub(crate) reason: &'static str,
    pub(crate) example: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RejectedRedirectCandidate {
    pub(crate) matched_command: String,
    pub(crate) reason_code: &'static str,
    pub(crate) argument_shape: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RedirectClassification {
    Redirect(ToolRedirect),
    Rejected(RejectedRedirectCandidate),
    NotCandidate,
}

pub(crate) fn classify(command: &str) -> RedirectClassification {
    let raw_first = command
        .trim_start()
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_matches(['\'', '"']);
    let normalized_first = crate::agent_subprocess::normalize_command(raw_first);
    if !is_seed_command(&normalized_first) {
        return RedirectClassification::NotCandidate;
    }

    let tokens = match tokenize_simple_command(command) {
        Ok(tokens) => tokens,
        Err(reason_code) => {
            return rejected(raw_first, reason_code, command);
        }
    };
    let Some(matched_command) = tokens.first() else {
        return RedirectClassification::NotCandidate;
    };
    let normalized = crate::agent_subprocess::normalize_command(matched_command);
    if LIST_COMMANDS.contains(&normalized.as_str()) {
        return classify_list(matched_command, &normalized, &tokens[1..]);
    }
    if READ_COMMANDS.contains(&normalized.as_str()) {
        return classify_read(matched_command, &tokens[1..]);
    }
    classify_search(matched_command, &tokens[1..])
}

fn is_seed_command(command: &str) -> bool {
    LIST_COMMANDS.contains(&command)
        || READ_COMMANDS.contains(&command)
        || SEARCH_COMMANDS.contains(&command)
}

fn classify_list(matched: &str, normalized: &str, args: &[String]) -> RedirectClassification {
    let mut path = None;
    let mut name_flag = false;
    for arg in args {
        if arg.eq_ignore_ascii_case("-Name") && normalized != "ls" {
            if name_flag {
                return rejected(matched, "duplicate-flag", args.join(" "));
            }
            name_flag = true;
        } else if arg.starts_with('-') {
            return rejected(matched, "unsupported-flag", args.join(" "));
        } else if path.replace(arg.clone()).is_some() {
            return rejected(matched, "unexpected-argument-count", args.join(" "));
        }
    }
    let path = path.unwrap_or_else(|| ".".to_string());
    RedirectClassification::Redirect(ToolRedirect {
        matched_command: matched.to_string(),
        use_tool: "list_directory",
        reason: "A native directory listing tool exists and is safer than raw shell for this simple read-only listing.",
        example: json!({ "tool": "list_directory", "args": { "path": path } }),
    })
}

fn classify_read(matched: &str, args: &[String]) -> RedirectClassification {
    if args.len() == 3 && args[0].eq_ignore_ascii_case("-TotalCount") {
        let Ok(end_line) = args[1].parse::<u64>() else {
            return rejected(matched, "invalid-range", args.join(" "));
        };
        if end_line == 0 || args[2].starts_with('-') {
            return rejected(matched, "invalid-range", args.join(" "));
        }
        return RedirectClassification::Redirect(ToolRedirect {
            matched_command: matched.to_string(),
            use_tool: "read_file_range",
            reason: "A bounded native file-range tool preserves this simple line-count read intent.",
            example: json!({
                "tool": "read_file_range",
                "args": { "path": args[2], "startLine": 1, "endLine": end_line }
            }),
        });
    }
    if args.len() != 1 || args[0].starts_with('-') {
        return rejected(matched, "unsupported-read-shape", args.join(" "));
    }
    RedirectClassification::Redirect(ToolRedirect {
        matched_command: matched.to_string(),
        use_tool: "read_file",
        reason: "The native file reader applies the existing size-aware read policy before returning content.",
        example: json!({ "tool": "read_file", "args": { "path": args[0] } }),
    })
}

fn classify_search(matched: &str, args: &[String]) -> RedirectClassification {
    if args.len() != 2 || args.iter().any(|arg| arg.starts_with('-')) {
        return rejected(matched, "unsupported-search-shape", args.join(" "));
    }
    RedirectClassification::Redirect(ToolRedirect {
        matched_command: matched.to_string(),
        use_tool: "search_files",
        reason: "A native literal text-search tool preserves this simple read-only search.",
        example: json!({
            "tool": "search_files",
            "args": { "keyword": args[0], "path": args[1] }
        }),
    })
}

fn rejected(matched: &str, reason_code: &'static str, shape: impl AsRef<str>) -> RedirectClassification {
    RedirectClassification::Rejected(RejectedRedirectCandidate {
        matched_command: matched.to_string(),
        reason_code,
        argument_shape: rough_argument_shape(shape.as_ref()),
    })
}

fn rough_argument_shape(value: &str) -> String {
    value
        .split_whitespace()
        .skip(1)
        .map(|part| if part.starts_with('-') { "flag" } else { "arg" })
        .collect::<Vec<_>>()
        .join("+")
}

fn tokenize_simple_command(command: &str) -> Result<Vec<String>, &'static str> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let chars = command.chars().collect::<Vec<_>>();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        match quote {
            Some(active) if ch == active => quote = None,
            Some('\'') => current.push(ch),
            Some('"') => {
                if ch == '$' || ch == '`' {
                    return Err("variable-or-substitution");
                }
                current.push(ch);
            }
            Some(_) => unreachable!(),
            None if ch == '\'' || ch == '"' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            None if matches!(ch, ';' | '|' | '>' | '<' | '{' | '}' | '`' | '$') => {
                return Err("shell-metacharacter");
            }
            None if ch == '*' || ch == '?' => return Err("glob-expansion"),
            None => current.push(ch),
        }
        index += 1;
    }
    if quote.is_some() {
        return Err("unclosed-quote");
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    if tokens.iter().skip(1).any(|token| token.starts_with(r"\\")) {
        return Err("network-path");
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redirect(command: &str, expected_tool: &str) -> ToolRedirect {
        let RedirectClassification::Redirect(redirect) = classify(command) else {
            panic!("expected redirect for {command}");
        };
        assert_eq!(redirect.use_tool, expected_tool);
        redirect
    }

    fn rejected(command: &str) {
        assert!(
            matches!(classify(command), RedirectClassification::Rejected(_)),
            "expected known candidate to fall through: {command}"
        );
    }

    #[test]
    fn redirects_only_the_static_seed_commands_with_equivalent_arguments() {
        for command in [
            "Get-ChildItem",
            r#"Get-ChildItem "C:\work tree""#,
            "gci .",
            "dir src",
            "ls src",
            "Get-ChildItem -Name src",
        ] {
            redirect(command, "list_directory");
        }
        for command in ["Get-Content small.txt", "cat small.txt", "type small.txt"] {
            redirect(command, "read_file");
        }
        let ranged = redirect("Get-Content -TotalCount 25 small.txt", "read_file_range");
        assert_eq!(ranged.example["args"]["startLine"], 1);
        assert_eq!(ranged.example["args"]["endLine"], 25);
        for command in [
            r#"Select-String "needle" src"#,
            "grep needle file.txt",
            "findstr needle file.txt",
        ] {
            redirect(command, "search_files");
        }
    }

    #[test]
    fn redirect_examples_preserve_native_tool_argument_names() {
        let list = redirect(r#"Get-ChildItem "C:\work tree""#, "list_directory");
        assert_eq!(list.matched_command, "Get-ChildItem");
        assert_eq!(list.example["tool"], "list_directory");
        assert_eq!(list.example["args"]["path"], r"C:\work tree");

        let search = redirect(r#"Select-String "needle" src"#, "search_files");
        assert_eq!(search.example["args"]["keyword"], "needle");
        assert_eq!(search.example["args"]["path"], "src");
    }

    #[test]
    fn known_commands_with_ambiguous_or_unsupported_grammar_fall_through() {
        for command in [
            "Get-ChildItem . | ForEach-Object { $_.Name }",
            "ls -la",
            "ls -l",
            "Get-ChildItem -Force .",
            "Get-ChildItem -Recurse .",
            "Get-Content a.txt b.txt",
            "Get-Content -Tail 10 app.log",
            "cat *.log",
            "grep -R needle .",
            r#"Select-String "$needle" src"#,
            r"Get-ChildItem \\server\share",
            "Get-ChildItem .; Get-ChildItem ..",
            "Get-ChildItem . && echo done",
            "Get-ChildItem . || echo failed",
            "Get-ChildItem . > listing.txt",
            "Get-ChildItem $(Get-Location)",
            "Get-ChildItem `pwd`",
        ] {
            rejected(command);
        }
    }

    #[test]
    fn quoted_metacharacters_are_literals_but_effectful_and_unknown_commands_are_not_candidates() {
        redirect(r#"Select-String "a;b" src"#, "search_files");
        for command in [
            "Test-Path src",
            "Get-Item src",
            "stat src",
            "Remove-Item file.txt",
        ] {
            assert!(matches!(
                classify(command),
                RedirectClassification::NotCandidate
            ));
        }
    }
}
