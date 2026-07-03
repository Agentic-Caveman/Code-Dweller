use serde_json::{json, Value};

const LIST_COMMANDS: &[&str] = &["get-childitem", "gci", "dir", "ls"];
const READ_COMMANDS: &[&str] = &["get-content", "cat", "type"];
// TODO: search redirects require a flag-aware semantic equivalence parser.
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
    // Search commands are seed candidates so they produce Rejected (not NotCandidate)
    // when their shape is recognized — this preserves telemetry for the audit log.
    // TODO: search redirects require a flag-aware semantic equivalence parser.
    rejected(matched_command, "search-redirect-disabled", command)
}

fn is_seed_command(command: &str) -> bool {
    LIST_COMMANDS.contains(&command)
        || READ_COMMANDS.contains(&command)
        || SEARCH_COMMANDS.contains(&command)
}

fn classify_list(matched: &str, normalized: &str, args: &[String]) -> RedirectClassification {
    let mut path = None;
    let mut expecting_path_value = false;
    for arg in args {
        if expecting_path_value {
            if arg.starts_with('-') {
                return rejected(matched, "missing-path-value", args.join(" "));
            }
            if path.replace(arg.clone()).is_some() {
                return rejected(matched, "unexpected-argument-count", args.join(" "));
            }
            expecting_path_value = false;
        } else if arg.eq_ignore_ascii_case("-Path") {
            expecting_path_value = true;
        } else if arg.eq_ignore_ascii_case("-Name") && normalized != "ls" {
            // -Name projects only file names; list_directory has no names-only mode.
            return rejected(matched, "names-only-projection", args.join(" "));
        } else if arg.starts_with('-') {
            return rejected(matched, "unsupported-flag", args.join(" "));
        } else if path.replace(arg.clone()).is_some() {
            return rejected(matched, "unexpected-argument-count", args.join(" "));
        }
    }
    if expecting_path_value {
        return rejected(matched, "missing-path-value", args.join(" "));
    }
    let path = path.unwrap_or_else(|| ".".to_string());
    if has_glob_chars(&path) {
        return rejected(matched, "glob-in-path", path);
    }
    if has_file_extension(&path) {
        return rejected(matched, "possible-file-target", path);
    }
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
        if has_glob_chars(&args[2]) {
            return rejected(matched, "glob-in-path", args[2].clone());
        }
        return RedirectClassification::Redirect(ToolRedirect {
            matched_command: matched.to_string(),
            use_tool: "read_file_range",
            reason:
                "A bounded native file-range tool preserves this simple line-count read intent.",
            example: json!({
                "tool": "read_file_range",
                "args": { "path": args[2], "startLine": 1, "endLine": end_line }
            }),
        });
    }
    if args.len() != 1 || args[0].starts_with('-') {
        return rejected(matched, "unsupported-read-shape", args.join(" "));
    }
    if has_glob_chars(&args[0]) {
        return rejected(matched, "glob-in-path", args[0].clone());
    }
    RedirectClassification::Redirect(ToolRedirect {
        matched_command: matched.to_string(),
        use_tool: "read_file",
        reason: "The native file reader applies the existing size-aware read policy before returning content.",
        example: json!({ "tool": "read_file", "args": { "path": args[0] } }),
    })
}

/// True if `s` contains any glob/wildcard metacharacter: `*`, `?`, `[`, `]`.
/// Applied even after tokenization so that quoted globs (e.g. `"*.rs"`) are caught.
fn has_glob_chars(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '*' | '?' | '[' | ']'))
}

/// True if the last path segment has a file-like extension — a `.` that is not the
/// first character of the segment (so `.git` and `.codedweller` are not treated as
/// extensions). Examples: `README.md` → true, `package.json` → true, `.git` → false,
/// `src` → false.
///
/// This is a conservative lexical rejection: `list_directory` requires a directory;
/// if the path looks like a file, fall through to shell rather than redirecting.
fn has_file_extension(path: &str) -> bool {
    let segment = path
        .rsplit(|c| c == '/' || c == '\\')
        .find(|s| !s.is_empty())
        .unwrap_or(path);
    // Must have a '.' that is not the first character of the segment.
    if let Some(dot_pos) = segment.rfind('.') {
        dot_pos > 0
    } else {
        false
    }
}

fn rejected(
    matched: &str,
    reason_code: &'static str,
    shape: impl AsRef<str>,
) -> RedirectClassification {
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
            None if matches!(ch, '*' | '?' | '[' | ']') => return Err("glob-expansion"),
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

    fn falls_through(command: &str) {
        assert!(
            matches!(
                classify(command),
                RedirectClassification::NotCandidate | RedirectClassification::Rejected(_)
            ),
            "expected command to fall through: {command}"
        );
    }

    #[test]
    fn redirects_list_and_read_commands_with_equivalent_arguments() {
        for command in [
            "Get-ChildItem",
            r#"Get-ChildItem "C:\work tree""#,
            "gci .",
            "dir src",
            "ls src",
        ] {
            redirect(command, "list_directory");
        }
        for command in ["Get-Content small.txt", "cat small.txt", "type small.txt"] {
            redirect(command, "read_file");
        }
        let ranged = redirect("Get-Content -TotalCount 25 small.txt", "read_file_range");
        assert_eq!(ranged.example["args"]["startLine"], 1);
        assert_eq!(ranged.example["args"]["endLine"], 25);
    }

    #[test]
    fn search_commands_are_not_redirected() {
        // Search redirects are disabled pending a flag-aware semantic equivalence parser.
        for command in [
            "grep needle .",
            "grep needle ./",
            r#"grep needle .\"#,
            "Select-String needle .",
            "findstr needle .",
            "grep needle file.txt",
            "grep needle src",
            "grep needle docs",
        ] {
            falls_through(command);
        }
    }

    #[test]
    fn redirect_examples_preserve_native_tool_argument_names() {
        let list = redirect(r#"Get-ChildItem "C:\work tree""#, "list_directory");
        assert_eq!(list.matched_command, "Get-ChildItem");
        assert_eq!(list.example["tool"], "list_directory");
        assert_eq!(list.example["args"]["path"], r"C:\work tree");
    }

    #[test]
    fn known_commands_with_ambiguous_or_unsupported_grammar_fall_through() {
        for command in [
            "ls -la",
            "ls -l",
            "Get-ChildItem -Force .",
            "Get-ChildItem -Recurse .",
            "Get-Content a.txt b.txt",
            "Get-Content -Tail 10 app.log",
            r"Get-ChildItem \\server\share",
            "Get-ChildItem .; Get-ChildItem ..",
            "Get-ChildItem . && echo done",
            "Get-ChildItem . || echo failed",
            "Get-ChildItem . > listing.txt",
            "Get-ChildItem $(Get-Location)",
            "Get-ChildItem `pwd`",
        ] {
            falls_through(command);
        }
    }

    #[test]
    fn list_file_targets_fall_through() {
        // file-like targets: list_directory cannot prove these are directories.
        // The runtime directory check enforces this; these fall through at classify time
        // via glob chars or at runtime.
        for command in [
            "ls README.md",
            "dir package.json",
            "Get-ChildItem file.txt",
            r#"Get-ChildItem "*.rs""#,
            "cat *.log",
            r#"Get-Content "*.rs""#,
            r#"type "file?.txt""#,
        ] {
            falls_through(command);
        }
    }

    #[test]
    fn name_flag_falls_through() {
        // -Name projects only names; list_directory has no names-only mode.
        for command in [
            "Get-ChildItem -Name .",
            "Get-ChildItem -Name src",
            "gci -Name src",
        ] {
            falls_through(command);
        }
    }

    #[test]
    fn pipe_projections_fall_through() {
        // Pipe is a shell metacharacter — tokenizer rejects, falls through.
        for command in [
            "Get-ChildItem . | ForEach-Object { $_.Name }",
            "Get-ChildItem . | Select-Object -ExpandProperty Name",
            "Get-ChildItem -Path . | ForEach-Object { $_.Name }",
            "gci -Path src | Select-Object -ExpandProperty Name",
            "dir . | ForEach-Object { $_.Name }",
        ] {
            falls_through(command);
        }
    }

    #[test]
    fn path_flag_listing_redirects() {
        redirect("Get-ChildItem -Path .", "list_directory");
        redirect("gci -Path src", "list_directory");
    }

    #[test]
    fn glob_chars_in_unquoted_args_fall_through() {
        for command in [
            "ls *.rs",
            "dir *.log",
            "cat *.txt",
            "Get-ChildItem *.rs",
            "ls [a-z]",
            "ls file?.txt",
        ] {
            falls_through(command);
        }
    }

    #[test]
    fn glob_chars_in_quoted_args_fall_through() {
        for command in [
            r#"Get-ChildItem "*.rs""#,
            r#"ls "*.log""#,
            r#"Get-Content "*.rs""#,
            r#"cat "*.log""#,
            r#"type "file?.txt""#,
            r#"ls "[abc]""#,
        ] {
            falls_through(command);
        }
    }

    #[test]
    fn expanded_grammar_still_falls_through_unsafe_forms() {
        for command in [
            "Get-ChildItem . | Where-Object { $_.Length -gt 0 }",
            "Get-ChildItem .; Get-ChildItem ..",
            "Get-ChildItem $dir | ForEach-Object { $_.Name }",
            "Get-ChildItem -Path . -Hidden",
            "Get-ChildItem -Path . -Recurse",
            "Get-ChildItem . | ForEach-Object { $_.FullName }",
            "Get-ChildItem . | ForEach-Object { $_.Name } | Sort-Object",
            "Get-ChildItem -File",
            "Get-ChildItem -Directory",
            "Get-ChildItem -Path src -File",
            "Get-ChildItem -Path src -Directory",
            "Get-ChildItem -Path src -Recurse",
            "Get-ChildItem -Path src -Filter *.rs",
            "Get-ChildItem -Path src -Hidden",
            "Get-ChildItem -Path src -File | ForEach-Object { $_.Name }",
            "Get-ChildItem -Path src -Directory | Select-Object -ExpandProperty Name",
        ] {
            falls_through(command);
        }
        assert!(matches!(
            classify("powershell -Command \"Get-ChildItem\""),
            RedirectClassification::NotCandidate
        ));
    }

    #[test]
    fn non_seed_commands_are_not_candidates() {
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
