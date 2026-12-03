// ---------------------------------------------------------------------------
// Command templates — deterministic `.md` prompt files.
//
// A command is a Markdown file under `<data>/commands/` (or a plugin's
// commands directory): the file's relative path is the command name, with
// nested directories joining into a stable `namespace:command` id
// (`review/code.md` → `/review:code`). Frontmatter keys: `description`,
// `argument-hint`, `allowed-tools`, `model`, `skills`. The body expands
// before the prompt is sent — `$ARGUMENTS` (full argument string), `$1`…`$N`
// (positional, tokenized), `$$` (literal `$`). Arguments given with no
// placeholder are appended under a "User arguments:" block so nothing the
// user typed can silently disappear.
//
// `allowed-tools` and `model` are hints recorded on the entry — they never
// grant tool privileges or switch the active model (spec §5.1).
// ---------------------------------------------------------------------------

use serde::Serialize;
use std::{fs, path::{Path, PathBuf}};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CommandTemplate {
    /// Invocation key: relative path with `.md` stripped, separators → `:`.
    pub id: String,
    pub description: String,
    pub argument_hint: Option<String>,
    /// Hint only — never a privilege grant.
    pub allowed_tools_hint: Option<String>,
    /// Hint only — never a model switch.
    pub model_hint: Option<String>,
    /// Skill ids to auto-mount when the command is sent.
    pub skills_hint: Option<String>,
    pub path: String,
    pub validation_error: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedCommand {
    pub description: String,
    pub argument_hint: Option<String>,
    pub allowed_tools_hint: Option<String>,
    pub model_hint: Option<String>,
    pub skills_hint: Option<String>,
    pub body: String,
}

pub(crate) fn valid_command_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().next().is_some_and(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
        && id
            .bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-' || ch == b'_' || ch == b':')
}

/// Command name from a file path relative to its scan root: separators
/// become `:` and the `.md` extension is dropped. `review/code.md` →
/// `review:code` — a `/` inside an invocation would be ambiguous with a
/// path, so the spec fixes `:` as the join.
pub(crate) fn command_id_from_path(root: &Path, file: &Path) -> Option<String> {
    let relative = file.strip_prefix(root).ok()?;
    let mut id = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(":");
    if let Some(stripped) = id.strip_suffix(".md") {
        id = stripped.to_string();
    }
    Some(id.to_ascii_lowercase())
}

/// Parse one command file. Frontmatter is a flat block of `key: value`
/// single-line scalars (the same shape the skills scanner accepts); a body
/// with no frontmatter is still a command whose description defaults to
/// its first non-empty line.
pub(crate) fn parse_command(raw: &str) -> Result<ParsedCommand, String> {
    let mut lines = raw.split_inclusive('\n');
    let mut description = None;
    let mut argument_hint = None;
    let mut allowed_tools_hint = None;
    let mut model_hint = None;
    let mut skills_hint = None;
    let mut body_start = 0usize;
    if lines.next().map(str::trim) == Some("---") {
        let mut body_offset = raw.split_inclusive('\n').next().map(str::len).unwrap_or(0);
        let mut closed = false;
        for line in lines.by_ref() {
            body_offset += line.len();
            let trimmed = line.trim();
            if trimmed == "---" {
                closed = true;
                break;
            }
            if let Some((key, value)) = trimmed.split_once(':') {
                let value = value.trim().trim_matches('"').to_string();
                match key.trim() {
                    "description" => description = Some(value),
                    "argument-hint" => argument_hint = Some(value),
                    "allowed-tools" => allowed_tools_hint = Some(value),
                    "model" => model_hint = Some(value),
                    "skills" => skills_hint = Some(value),
                    _ => {} // unknown keys are ignored, command still loads
                }
            }
        }
        if !closed {
            return Err("command frontmatter is not closed".into());
        }
        body_start = body_offset;
    }
    let body = &raw[body_start.min(raw.len())..];
    if !body.lines().any(|line| !line.trim().is_empty()) {
        return Err("command has no prompt body".into());
    }
    let description = match description {
        Some(description) if !description.is_empty() => description,
        _ => body
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("")
            .trim()
            .chars()
            .take(120)
            .collect::<String>(),
    };
    if description.is_empty() {
        return Err("command needs a description or a non-empty body".into());
    }
    Ok(ParsedCommand {
        description,
        argument_hint,
        allowed_tools_hint,
        model_hint,
        skills_hint,
        body: body.to_string(),
    })
}

/// Split an argument string the way the composer stages it: whitespace
/// separated, with single quotes preserving everything inside, double quotes
/// preserving spaces and honoring backslash escapes, and every other
/// character (including all Unicode) taken literally.
pub(crate) fn tokenize_arguments(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut chars = input.chars().peekable();
    let mut has_current = false;
    while let Some(ch) = chars.next() {
        match ch {
            '\'' => {
                has_current = true;
                for inner in chars.by_ref() {
                    if inner == '\'' {
                        break;
                    }
                    current.push(inner);
                }
            }
            '"' => {
                has_current = true;
                while let Some(inner) = chars.next() {
                    if inner == '\\' {
                        if let Some(escaped) = chars.next() {
                            current.push(escaped);
                        }
                        continue;
                    }
                    if inner == '"' {
                        break;
                    }
                    current.push(inner);
                }
            }
            ch if ch.is_whitespace() => {
                if has_current {
                    tokens.push(std::mem::take(&mut current));
                    has_current = false;
                }
            }
            ch => {
                has_current = true;
                current.push(ch);
            }
        }
    }
    if has_current {
        tokens.push(current);
    }
    tokens
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExpandedCommand {
    pub expanded: String,
    /// False when arguments were provided but no placeholder consumed them;
    /// the caller must not drop them.
    pub consumed_arguments: bool,
}

/// Expand a command body against the argument string. Deterministic, no
/// shell involved anywhere. `$$` escapes a literal `$` so a template can
/// mention `$ARGUMENTS` verbatim.
pub(crate) fn expand_command(body: &str, arguments: &str) -> Result<ExpandedCommand, String> {
    let tokens = tokenize_arguments(arguments);
    let mut expanded = String::with_capacity(body.len());
    let mut consumed = false;
    let bytes = body.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'$' {
            if index + 1 < bytes.len() && bytes[index + 1] == b'$' {
                expanded.push('$');
                index += 2;
                continue;
            }
            if body[index..].starts_with("$ARGUMENTS") {
                expanded.push_str(arguments);
                consumed = consumed || !arguments.is_empty();
                index += "$ARGUMENTS".len();
                continue;
            }
            if index + 1 < bytes.len() && bytes[index + 1].is_ascii_digit() {
                let mut end = index + 1;
                while end < bytes.len() && bytes[end].is_ascii_digit() { end += 1; }
                if let Ok(position) = body[index + 1..end].parse::<usize>() {
                  if position >= 1 {
                    expanded.push_str(tokens.get(position - 1).map(String::as_str).unwrap_or(""));
                    consumed = consumed || position <= tokens.len();
                    index = end;
                    continue;
                  }
                }
            }
        }
        // Advance one full UTF-8 character so multi-byte input never splits.
        let ch_len = body[index..].chars().next().map(char::len_utf8).unwrap_or(1);
        expanded.push_str(&body[index..(index + ch_len).min(body.len())]);
        index += ch_len;
    }
    if !arguments.is_empty() && !consumed {
        expanded.push_str("\n\nUser arguments: ");
        expanded.push_str(arguments);
    }
    Ok(ExpandedCommand { expanded, consumed_arguments: consumed })
}

/// Scan a commands root recursively. Returns one entry per `.md` file;
/// invalid ids and unparseable files surface as entries with
/// `validation_error` (visible, not silently missing).
pub(crate) fn scan_root(root: &Path, entries: &mut Vec<CommandTemplate>) {
    fn walk(dir: &Path, root: &Path, entries: &mut Vec<CommandTemplate>) {
        let Ok(children) = fs::read_dir(dir) else { return };
        let mut paths: Vec<PathBuf> = children.filter_map(Result::ok).map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            let file_type = meta.file_type();
            if file_type.is_symlink() {
                continue; // a symlinked command is refused, not followed
            }
            if file_type.is_dir() {
                // Installed runtime dependencies are not command contributions.
                if matches!(path.file_name().and_then(|name| name.to_str()), Some(".git" | "node_modules" | ".code-dweller-data")) {
                    continue;
                }
                walk(&path, root, entries);
            } else if path.extension().and_then(|e| e.to_str()) == Some("md") {
                let Some(id) = command_id_from_path(root, &path) else { continue };
                let validation: Result<CommandTemplate, String> = (|| {
                    if !valid_command_id(&id) {
                        return Err(format!(
                            "command name {id:?} is invalid (lowercase letters, digits, '-', '_', ':'; nested folders join with ':')"
                        ));
                    }
                    let raw = fs::read_to_string(&path)
                        .map_err(|error| format!("read {}: {error}", path.display()))?;
                    let parsed = parse_command(&raw)?;
                    Ok(CommandTemplate {
                        id: id.clone(),
                        description: parsed.description,
                        argument_hint: parsed.argument_hint,
                        allowed_tools_hint: parsed.allowed_tools_hint,
                        model_hint: parsed.model_hint,
                        skills_hint: parsed.skills_hint,
                        path: path.to_string_lossy().to_string(),
                        validation_error: None,
                    })
                })();
                let entry = match validation {
                    Ok(entry) => entry,
                    Err(error) => CommandTemplate {
                        id: id.clone(),
                        description: id.clone(),
                        argument_hint: None,
                        allowed_tools_hint: None,
                        model_hint: None,
                        skills_hint: None,
                        path: path.to_string_lossy().to_string(),
                        validation_error: Some(error),
                    },
                };
                // First match wins (user root scanned before plugin roots).
                if !entries.iter().any(|existing| existing.id == entry.id) {
                    entries.push(entry);
                }
            }
        }
    }
    walk(root, root, entries);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_frontmatter_preserves_unicode_body() {
        let parsed = parse_command("---\r\ndescription: A Windows command\r\n---\r\n\r\nReview café $1.").unwrap();
        assert_eq!(parsed.body.trim(), "Review café $1.");
        assert_eq!(expand_command(&parsed.body, "世界").unwrap().expanded.trim(), "Review café 世界.");
    }

    #[test]
    fn positional_arguments_support_two_digit_indexes() {
        assert_eq!(expand_command("Tenth: $10; first: $1", "one two three four five six seven eight nine ten").unwrap().expanded,
            "Tenth: ten; first: one");
    }

    #[test]
    fn full_arguments_preserve_original_spacing() {
        assert_eq!(expand_command("<$ARGUMENTS>", "  café  世界  ").unwrap().expanded, "<  café  世界  >");
    }

    #[test]
    fn parses_frontmatter_and_defaults_description_to_first_line() {
        let with_meta = "---\ndescription: Run the release checklist\nargument-hint: <version>\n---\n\nShip $1.";
        let parsed = parse_command(with_meta).unwrap();
        assert_eq!(parsed.description, "Run the release checklist");
        assert_eq!(parsed.argument_hint.as_deref(), Some("<version>"));
        assert!(parsed.body.contains("Ship $1."));

        let bare = "Check the build and report failures.";
        let parsed = parse_command(bare).unwrap();
        assert_eq!(parsed.description, "Check the build and report failures.");
    }

    #[test]
    fn rejects_empty_and_unclosed_templates() {
        assert!(parse_command("---\ndescription: x\n").is_err());
        assert!(parse_command("   \n\n  ").is_err());
    }

    #[test]
    fn command_ids_use_colon_namespaces() {
        let root = Path::new("/commands");
        assert_eq!(
            command_id_from_path(root, Path::new("/commands/review/code.md")).as_deref(),
            Some("review:code")
        );
        assert_eq!(
            command_id_from_path(root, Path::new("/commands/Compact.md")).as_deref(),
            Some("compact")
        );
        assert!(!valid_command_id("review/code"));
        assert!(!valid_command_id("Bad Name"));
        assert!(!valid_command_id(""));
        assert!(valid_command_id("a"));
        assert!(valid_command_id("review:code"));
    }

    #[test]
    fn tokenizer_handles_quotes_escapes_and_unicode() {
        assert_eq!(
            tokenize_arguments("ship it now"),
            vec!["ship", "it", "now"]
        );
        assert_eq!(
            tokenize_arguments("fix \"the build\" now"),
            vec!["fix", "the build", "now"]
        );
        assert_eq!(
            tokenize_arguments("quote 'a literal $1'"),
            vec!["quote", "a literal $1"]
        );
        assert_eq!(
            tokenize_arguments(r#"escape "a \" quote""#),
            vec!["escape", "a \" quote"]
        );
        assert_eq!(
            tokenize_arguments("emoji ✅ path"),
            vec!["emoji", "✅", "path"]
        );
        assert_eq!(tokenize_arguments(""), Vec::<String>::new());
    }

    #[test]
    fn expands_arguments_positionals_and_escapes() {
        let expanded = expand_command("Do $ARGUMENTS today.", "the thing").unwrap();
        assert_eq!(expanded.expanded, "Do the thing today.");
        assert!(expanded.consumed_arguments);

        let expanded = expand_command("Review $1 against $2.", "main feature/x").unwrap();
        assert_eq!(expanded.expanded, "Review main against feature/x.");

        // Unicode argument never splits a multi-byte character.
        let expanded = expand_command("Check $1.", "引数").unwrap();
        assert_eq!(expanded.expanded, "Check 引数.");

        // $$ escapes the placeholder itself.
        let expanded = expand_command("Mention $$ARGUMENTS literally.", "x").unwrap();
        assert_eq!(expanded.expanded, "Mention $ARGUMENTS literally.\n\nUser arguments: x");
        assert!(!expanded.consumed_arguments);

        // Arguments with no placeholder are appended, never dropped.
        let expanded = expand_command("Just a body.", "extra words").unwrap();
        assert!(expanded.expanded.contains("User arguments: extra words"));

        // No arguments, no placeholder: nothing appended.
        let expanded = expand_command("Just a body.", "").unwrap();
        assert_eq!(expanded.expanded, "Just a body.");
    }

    #[test]
    fn scans_root_first_match_wins_and_reports_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("commands");
        fs::create_dir_all(root.join("review")).unwrap();
        fs::write(root.join("review/code.md"), "---\ndescription: Review code\n---\nReview $ARGUMENTS.").unwrap();
        fs::write(root.join("Bad Name.md"), "invalid id").unwrap();
        let mut entries = Vec::new();
        scan_root(&root, &mut entries);
        assert_eq!(entries.len(), 2);
        let review = entries.iter().find(|e| e.id == "review:code").unwrap();
        assert_eq!(review.description, "Review code");
        assert!(review.validation_error.is_none());
        let bad = entries.iter().find(|e| e.id == "bad name").unwrap();
        assert!(bad.validation_error.is_some());
        assert_eq!(bad.id, "bad name");
    }
}
