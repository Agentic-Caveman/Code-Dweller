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

    // SEC-REDIRECT-002: exact-safe name-projection listings — a LIST command
    // followed by exactly one of the two canonical name projections
    // (`| ForEach-Object { $_.Name }` or `| Select-Object -ExpandProperty Name`) —
    // are equivalent to a directory listing. Strip the exact projection and
    // classify the listing prefix. Only LIST seed commands qualify; anything else
    // (arbitrary pipeline, other script block, second pipe) is not matched here and
    // falls through to the normal grammar, which rejects the pipe.
    if LIST_COMMANDS.contains(&normalized_first.as_str()) {
        if let Some(listing) = split_name_projection(command) {
            return classify_list_prefix(listing);
        }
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

/// SEC-REDIRECT-002: if `command` is a listing piped into exactly one of the two
/// canonical name projections, return the listing prefix (everything before the
/// pipe). Fail-closed: requires exactly one pipe and an exact match (ignoring case
/// and all whitespace) on the projection segment. Any other pipeline, a second
/// pipe, or a different script block returns `None` (no projection recognized).
fn split_name_projection(command: &str) -> Option<&str> {
    let mut parts = command.splitn(2, '|');
    let prefix = parts.next()?;
    let suffix = parts.next()?;
    if suffix.contains('|') {
        return None;
    }
    let compact: String = suffix
        .to_ascii_lowercase()
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    if compact == "foreach-object{$_.name}" || compact == "select-object-expandpropertyname" {
        Some(prefix.trim_end())
    } else {
        None
    }
}

/// Classify a bare listing prefix (no pipe) as a directory listing. Used after a
/// name-projection suffix has been stripped.
fn classify_list_prefix(listing: &str) -> RedirectClassification {
    let tokens = match tokenize_simple_command(listing) {
        Ok(tokens) => tokens,
        Err(reason_code) => {
            let first = listing.split_whitespace().next().unwrap_or_default();
            return rejected(first, reason_code, listing);
        }
    };
    let Some(matched) = tokens.first() else {
        return RedirectClassification::NotCandidate;
    };
    let normalized = crate::agent_subprocess::normalize_command(matched);
    if !LIST_COMMANDS.contains(&normalized.as_str()) {
        return RedirectClassification::NotCandidate;
    }
    classify_list(matched, &normalized, &tokens[1..])
}

fn classify_list(matched: &str, normalized: &str, args: &[String]) -> RedirectClassification {
    let mut path = None;
    let mut name_flag = false;
    let mut expecting_path_value = false;
    for arg in args {
        if expecting_path_value {
            // `-Path` must be followed by a single non-flag path value.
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
    if expecting_path_value {
        return rejected(matched, "missing-path-value", args.join(" "));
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

fn is_directory_equivalent(path_str: &str) -> bool {
    if path_str == "." || path_str == "./" || path_str == ".\\" {
        return true;
    }
    let path = std::path::Path::new(path_str);
    if path.is_absolute() && path.is_dir() {
        return true;
    }
    false
}

fn classify_search(matched: &str, args: &[String]) -> RedirectClassification {
    if args.len() != 2 || args.iter().any(|arg| arg.starts_with('-')) {
        return rejected(matched, "unsupported-search-shape", args.join(" "));
    }
    let pattern = &args[0];
    if pattern.chars().any(|c| matches!(c, '.' | '*' | '+' | '?' | '|' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' | '\\')) {
        return RedirectClassification::NotCandidate;
    }
    if !is_directory_equivalent(&args[1]) {
        return RedirectClassification::NotCandidate;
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
            "grep needle .",
            "grep needle ./",
            "grep needle .\\",
            "Select-String needle .",
            "findstr needle .",
        ] {
            redirect(command, "search_files");
        }

        // Test absolute existing directory redirect
        let temp_dir = std::env::temp_dir();
        let abs_dir_str = temp_dir.to_string_lossy().replace('\\', "/");
        let cmd = format!("grep needle \"{}\"", abs_dir_str);
        redirect(&cmd, "search_files");

        for command in [
            "grep needle file.txt",
            "grep needle src/main.rs",
            "findstr needle file.txt",
            "findstr needle src\\main.rs",
            "grep needle file.txt | head",
            "grep needle $file",
            "grep needle *.rs",
            "grep needle src",
            "grep needle docs",
            "grep needle Makefile",
            "grep needle README",
        ] {
            assert!(matches!(
                classify(command),
                RedirectClassification::NotCandidate | RedirectClassification::Rejected(_)
            ));
        }
    }

    #[test]
    fn redirect_examples_preserve_native_tool_argument_names() {
        let list = redirect(r#"Get-ChildItem "C:\work tree""#, "list_directory");
        assert_eq!(list.matched_command, "Get-ChildItem");
        assert_eq!(list.example["tool"], "list_directory");
        assert_eq!(list.example["args"]["path"], r"C:\work tree");

        let search = redirect(r#"Select-String "needle" ."#, "search_files");
        assert_eq!(search.example["args"]["keyword"], "needle");
        assert_eq!(search.example["args"]["path"], ".");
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

    // SEC-REDIRECT-002: exact-safe grammar expansion — `-Path` listing flag
    // and the two canonical name projections redirect to list_directory.
    #[test]
    fn name_projection_and_path_flag_listings_redirect() {
        for command in [
            "Get-ChildItem -Path .",
            "Get-ChildItem . | ForEach-Object { $_.Name }",
            "Get-ChildItem -Path . | ForEach-Object { $_.Name }",
            "Get-ChildItem . | Select-Object -ExpandProperty Name",
            "gci -Path src | Select-Object -ExpandProperty Name",
            "dir . | ForEach-Object { $_.Name }",
        ] {
            redirect(command, "list_directory");
        }
    }

    // The expansion stays fail-closed: anything outside the exact-safe forms still
    // falls through to shell handling.
    #[test]
    fn expanded_grammar_still_falls_through_unsafe_forms() {
        for command in [
            "Get-ChildItem . | Where-Object { $_.Length -gt 0 }", // arbitrary pipeline
            "Get-ChildItem .; Get-ChildItem ..",                  // semicolon chaining
            "Get-ChildItem $dir | ForEach-Object { $_.Name }",    // variable
            "Get-ChildItem -Path . -Hidden",                      // unknown flag
            "Get-ChildItem -Path . -Recurse",                     // recursion
            "Get-ChildItem . | ForEach-Object { $_.FullName }",   // non-name script block
            "Get-ChildItem . | ForEach-Object { $_.Name } | Sort-Object", // double pipe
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
            rejected(command);
        }
        // Explicit `powershell -Command ...` is not a seed command at all.
        assert!(matches!(
            classify("powershell -Command \"Get-ChildItem\""),
            RedirectClassification::NotCandidate
        ));
    }

    #[test]
    fn quoted_metacharacters_are_literals_but_effectful_and_unknown_commands_are_not_candidates() {
        redirect(r#"Select-String "a;b" ."#, "search_files");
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

    #[test]
    fn rejects_regex_patterns_in_search() {
        for command in [
            r#"grep "foo.*bar" ."#,
            r#"grep "foo.bar" ."#,
            r#"grep "foo+bar" ."#,
            r#"grep "foo?bar" ."#,
            r#"grep "TODO|FIXME" ."#,
            r#"grep "^TODO" ."#,
            r#"grep "TODO$" ."#,
            r#"grep "foo[0-9]" ."#,
            r#"grep "foo\(bar\)" ."#,
            r#"Select-String "TODO|FIXME" ."#,
            r#"Select-String "^TODO" ."#,
            r#"findstr "TODO.*FIXME" ."#,
        ] {
            assert!(
                matches!(
                    classify(command),
                    RedirectClassification::NotCandidate | RedirectClassification::Rejected(_)
                ),
                "expected regex command to fall through: {command}"
            );
        }
    }
}
