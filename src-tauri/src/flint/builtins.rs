use super::{
    error::{FlintError, FlintErrorCode},
    io::{resolve_path, FlintIo},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone)]
pub struct CommandResult {
    pub status: i32,
    pub native_status: Option<u32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl CommandResult {
    pub fn success(stdout: impl Into<Vec<u8>>) -> Self {
        Self { status: 0, native_status: None, stdout: stdout.into(), stderr: Vec::new() }
    }

    pub fn failure(message: impl Into<String>) -> Self {
        Self { status: 1, native_status: None, stdout: Vec::new(), stderr: message.into().into_bytes() }
    }
}

pub struct BuiltinContext<'a> {
    pub io: &'a FlintIo,
    pub cwd: &'a mut PathBuf,
    pub env: &'a mut BTreeMap<String, String>,
}

pub fn run(
    name: &str,
    args: &[String],
    stdin: &[u8],
    context: &mut BuiltinContext<'_>,
) -> Result<Option<CommandResult>, FlintError> {
    let result = match name {
        ":" | "true" => CommandResult::success(Vec::new()),
        "false" => CommandResult::failure(""),
        "echo" => echo(args),
        "printf" => CommandResult::success(printf(args)?.into_bytes()),
        "pwd" => CommandResult::success(format!("{}\n", context.cwd.display()).into_bytes()),
        "cd" => change_dir(args, context)?,
        "export" => export(args, context),
        "unset" => unset(args, context),
        "cat" => CommandResult::success(read_inputs(args, stdin, context)?),
        "ls" => list(args, context)?,
        "mkdir" => mkdir(args, context)?,
        "rm" => remove(args, context)?,
        "cp" => copy(args, context)?,
        "mv" => move_path(args, context)?,
        "touch" => touch(args, context)?,
        "head" => head_tail(args, stdin, context, true)?,
        "tail" => head_tail(args, stdin, context, false)?,
        "wc" => wc(args, stdin, context)?,
        "sort" => sort_lines(args, stdin, context)?,
        "uniq" => uniq(args, stdin, context)?,
        "grep" => grep(args, stdin, context)?,
        "sed" => sed(args, stdin, context)?,
        "awk" => awk(args, stdin, context)?,
        "test" | "[" => test(args, context),
        "basename" => CommandResult::success(
            format!(
                "{}\n",
                Path::new(args.first().map(String::as_str).unwrap_or(""))
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            )
            .into_bytes(),
        ),
        "dirname" => CommandResult::success(
            format!(
                "{}\n",
                Path::new(args.first().map(String::as_str).unwrap_or(""))
                    .parent()
                    .unwrap_or(Path::new("."))
                    .display()
            )
            .into_bytes(),
        ),
        _ => return Ok(None),
    };
    Ok(Some(result))
}

pub fn is_builtin(name: &str) -> bool {
    matches!(
        name,
        ":" | "true"
            | "false"
            | "echo"
            | "printf"
            | "pwd"
            | "cd"
            | "export"
            | "unset"
            | "cat"
            | "ls"
            | "mkdir"
            | "rm"
            | "cp"
            | "mv"
            | "touch"
            | "head"
            | "tail"
            | "wc"
            | "sort"
            | "uniq"
            | "grep"
            | "sed"
            | "awk"
            | "test"
            | "["
            | "basename"
            | "dirname"
    )
}

fn echo(args: &[String]) -> CommandResult {
    let suppress_newline = args.first().is_some_and(|arg| arg == "-n");
    let values = if suppress_newline { &args[1..] } else { args };
    let mut output = values.join(" ");
    if !suppress_newline {
        output.push('\n');
    }
    CommandResult::success(output.into_bytes())
}

fn printf(args: &[String]) -> Result<String, FlintError> {
    let Some(format) = args.first() else { return Ok(String::new()); };
    let mut out = String::new();
    let mut value_index = 1usize;
    loop {
        let mut consumed = false;
        let mut chars = format.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '%' {
                match chars.next() {
                    Some('%') => out.push('%'),
                    Some('s') => { out.push_str(args.get(value_index).map(String::as_str).unwrap_or("")); value_index += 1; consumed = true; }
                    Some('d') => { out.push_str(args.get(value_index).map(String::as_str).unwrap_or("0")); value_index += 1; consumed = true; }
                    Some(other) => return Err(FlintError::unsupported(format!("printf %{other}"), 0)),
                    None => out.push('%'),
                }
            } else if ch == '\\' {
                match chars.next() { Some('n') => out.push('\n'), Some('t') => out.push('\t'), Some('r') => out.push('\r'), Some(c) => out.push(c), None => out.push('\\') }
            } else { out.push(ch); }
        }
        if !consumed || value_index >= args.len() { break; }
    }
    Ok(out)
}

fn change_dir(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let value = args
        .first()
        .cloned()
        .or_else(|| context.env.get("HOME").cloned())
        .unwrap_or_else(|| ".".to_string());
    let path = resolve_path(context.cwd, &value);
    if !context.io.metadata(&path)?.is_dir() {
        return Ok(CommandResult::failure("cd: not a directory\n"));
    }
    *context.cwd = context.io.canonicalize(&path)?;
    context.env.insert("PWD".to_string(), context.cwd.to_string_lossy().to_string());
    Ok(CommandResult::success(Vec::new()))
}

fn export(args: &[String], context: &mut BuiltinContext<'_>) -> CommandResult {
    for arg in args {
        if let Some((key, value)) = arg.split_once('=') {
            context.env.insert(key.to_string(), value.to_string());
        }
    }
    CommandResult::success(Vec::new())
}

fn unset(args: &[String], context: &mut BuiltinContext<'_>) -> CommandResult {
    for arg in args {
        context.env.remove(arg);
    }
    CommandResult::success(Vec::new())
}

fn read_one_input(
    path: Option<&str>,
    stdin: &[u8],
    context: &BuiltinContext<'_>,
) -> Result<Vec<u8>, FlintError> {
    match path {
        Some("-") | Some("/dev/stdin") | None => Ok(stdin.to_vec()),
        Some("/dev/null") => Ok(Vec::new()),
        Some(path) => context.io.read(&resolve_path(context.cwd, path)),
    }
}

fn read_inputs(
    args: &[String],
    stdin: &[u8],
    context: &BuiltinContext<'_>,
) -> Result<Vec<u8>, FlintError> {
    let values = operands(args, &[]);
    if values.is_empty() {
        return Ok(stdin.to_vec());
    }
    let mut output = Vec::new();
    for value in values {
        output.extend(read_one_input(Some(value), stdin, context)?);
    }
    Ok(output)
}

fn list(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let values = operands(args, &[]);
    if values.len() > 1 {
        return Err(FlintError::unsupported("ls with multiple targets", 0));
    }
    let target = values.first().copied().unwrap_or(".");
    let path = resolve_path(context.cwd, target);
    if context.io.metadata(&path)?.is_file() {
        return Ok(CommandResult::success(
            format!("{}\n", path.file_name().unwrap_or_default().to_string_lossy()).into_bytes(),
        ));
    }
    let show_all = args.iter().any(|arg| arg == "-a" || arg == "-A");
    let mut names = context
        .io
        .read_dir(&path)?
        .into_iter()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| show_all || !name.starts_with('.'))
        .collect::<Vec<_>>();
    names.sort_by_key(|name| name.to_ascii_lowercase());
    let output = if names.is_empty() {
        Vec::new()
    } else {
        format!("{}\n", names.join("\n")).into_bytes()
    };
    Ok(CommandResult::success(output))
}

fn mkdir(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let parents = args.iter().any(|arg| arg == "-p" || arg == "--parents");
    for value in operands(args, &[]) {
        let path = resolve_path(context.cwd, value);
        if parents {
            context.io.create_dir_all(&path)?;
        } else {
            context.io.create_dir(&path)?;
        }
    }
    Ok(CommandResult::success(Vec::new()))
}

fn remove(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let recursive = args.iter().any(|arg| {
        arg == "--recursive" || arg.strip_prefix('-').is_some_and(|flags| flags.contains('r') || flags.contains('R'))
    });
    let force = args.iter().any(|arg| {
        arg == "--force" || arg.strip_prefix('-').is_some_and(|flags| flags.contains('f'))
    });
    for value in operands(args, &[]) {
        let path = resolve_path(context.cwd, value);
        if let Err(error) = context.io.remove(&path, recursive) {
            if !force {
                return Err(error);
            }
        }
    }
    Ok(CommandResult::success(Vec::new()))
}

fn copy(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let values = operands(args, &[]);
    if values.len() != 2 {
        return Ok(CommandResult::failure("cp: expected source and destination\n"));
    }
    let from = resolve_path(context.cwd, values[0]);
    let to = resolve_path(context.cwd, values[1]);
    context.io.copy(&from, &to)?;
    Ok(CommandResult::success(Vec::new()))
}

fn move_path(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let values = operands(args, &[]);
    if values.len() != 2 {
        return Ok(CommandResult::failure("mv: expected source and destination\n"));
    }
    let from = resolve_path(context.cwd, values[0]);
    let to = resolve_path(context.cwd, values[1]);
    context.io.rename(&from, &to)?;
    Ok(CommandResult::success(Vec::new()))
}

fn touch(args: &[String], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    for value in operands(args, &[]) {
        context.io.write(&resolve_path(context.cwd, value), b"", true)?;
    }
    Ok(CommandResult::success(Vec::new()))
}

fn option_number(args: &[String], default: usize) -> usize {
    args.windows(2)
        .find_map(|pair| (pair[0] == "-n").then(|| pair[1].parse().ok()).flatten())
        .or_else(|| args.iter().find_map(|arg| arg.strip_prefix('-')?.parse().ok()))
        .unwrap_or(default)
}

fn head_tail(args: &[String], stdin: &[u8], context: &mut BuiltinContext<'_>, head: bool) -> Result<CommandResult, FlintError> {
    let files = operands(args, &["-n", "--lines"]);
    if files.len() > 1 {
        return Err(FlintError::unsupported("head/tail with multiple files", 0));
    }
    let input = read_one_input(files.first().copied(), stdin, context)?;
    let text = String::from_utf8_lossy(&input);
    let lines = text.lines().collect::<Vec<_>>();
    let n = option_number(args, 10);
    let selected = if head {
        lines.into_iter().take(n).collect::<Vec<_>>()
    } else {
        lines
            .into_iter()
            .rev()
            .take(n)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    };
    let suffix = if selected.is_empty() { "" } else { "\n" };
    Ok(CommandResult::success(
        format!("{}{suffix}", selected.join("\n")).into_bytes(),
    ))
}

fn wc(args: &[String], stdin: &[u8], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let files = operands(args, &[]);
    if files.len() > 1 {
        return Err(FlintError::unsupported("wc with multiple files", 0));
    }
    let input = read_one_input(files.first().copied(), stdin, context)?;
    let text = String::from_utf8_lossy(&input);
    let count = if args.iter().any(|arg| arg == "-l" || arg == "--lines") {
        input.iter().filter(|byte| **byte == b'\n').count()
    } else if args.iter().any(|arg| arg == "-w" || arg == "--words") {
        text.split_whitespace().count()
    } else {
        input.len()
    };
    Ok(CommandResult::success(format!("{count}\n").into_bytes()))
}

fn sort_lines(args: &[String], stdin: &[u8], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let files = operands(args, &[]);
    if files.len() > 1 {
        return Err(FlintError::unsupported("sort with multiple files", 0));
    }
    let input = read_one_input(files.first().copied(), stdin, context)?;
    let text = String::from_utf8_lossy(&input);
    let mut lines = text.lines().collect::<Vec<_>>();
    lines.sort();
    if args.iter().any(|arg| arg == "-r" || arg == "--reverse") {
        lines.reverse();
    }
    let output = if lines.is_empty() {
        Vec::new()
    } else {
        format!("{}\n", lines.join("\n")).into_bytes()
    };
    Ok(CommandResult::success(output))
}

fn uniq(args: &[String], stdin: &[u8], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let files = operands(args, &[]);
    if files.len() > 1 {
        return Err(FlintError::unsupported("uniq with output files", 0));
    }
    let input = read_one_input(files.first().copied(), stdin, context)?;
    let text = String::from_utf8_lossy(&input);
    let mut prior = None;
    let mut output = Vec::new();
    for line in text.lines() {
        if prior != Some(line) {
            output.push(line);
            prior = Some(line);
        }
    }
    let output = if output.is_empty() {
        Vec::new()
    } else {
        format!("{}\n", output.join("\n")).into_bytes()
    };
    Ok(CommandResult::success(output))
}

fn grep(args: &[String], stdin: &[u8], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let insensitive = args.iter().any(|arg| arg == "-i" || arg == "--ignore-case");
    let invert = args.iter().any(|arg| arg == "-v" || arg == "--invert-match");
    let numbered = args.iter().any(|arg| arg == "-n" || arg == "--line-number");
    let counted = args.iter().any(|arg| arg == "-c" || arg == "--count");
    let values = operands(args, &[]);
    let Some(pattern_text) = values.first() else {
        return Ok(CommandResult::failure("grep: missing pattern\n"));
    };
    if values.len() > 2 {
        return Err(FlintError::unsupported("grep with multiple files", 0));
    }
    let pattern = regex::RegexBuilder::new(pattern_text)
        .case_insensitive(insensitive)
        .build()
        .map_err(|error| {
            FlintError::runtime(
                FlintErrorCode::ExecutionFailed,
                format!("grep: invalid regex: {error}"),
            )
        })?;
    let input = read_one_input(values.get(1).copied(), stdin, context)?;
    let text = String::from_utf8_lossy(&input);
    let mut found = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if pattern.is_match(line) != invert {
            found.push(if numbered {
                format!("{}:{line}", index + 1)
            } else {
                line.to_string()
            });
        }
    }
    let matched = !found.is_empty();
    Ok(CommandResult {
        status: if matched { 0 } else { 1 },
        native_status: None,
        stdout: if counted {
            format!("{}\n", found.len()).into_bytes()
        } else if matched {
            format!("{}\n", found.join("\n")).into_bytes()
        } else {
            Vec::new()
        },
        stderr: Vec::new(),
    })
}

fn sed(args: &[String], stdin: &[u8], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let values = operands(args, &[]);
    let Some(expression) = values.first() else {
        return Ok(CommandResult::failure("sed: missing expression\n"));
    };
    if values.len() > 2 {
        return Err(FlintError::unsupported("sed with multiple files", 0));
    }
    let input = read_one_input(values.get(1).copied(), stdin, context)?;
    let text = String::from_utf8_lossy(&input);
    if let Some(body) = expression.strip_prefix("s/") {
        let parts = body.split('/').collect::<Vec<_>>();
        if parts.len() >= 3 {
            let output = if parts[2].contains('g') {
                text.replace(parts[0], parts[1])
            } else {
                text.lines()
                    .map(|line| line.replacen(parts[0], parts[1], 1))
                    .collect::<Vec<_>>()
                    .join("\n")
                    + if text.ends_with('\n') { "\n" } else { "" }
            };
            return Ok(CommandResult::success(output.into_bytes()));
        }
    }
    if let Some(line_number) = expression.strip_suffix('p').and_then(|value| value.parse::<usize>().ok()) {
        if args.iter().any(|arg| arg == "-n") {
            let output = text.lines().nth(line_number.saturating_sub(1)).unwrap_or("");
            return Ok(CommandResult::success(
                if output.is_empty() { Vec::new() } else { format!("{output}\n").into_bytes() },
            ));
        }
    }
    if let Some(line_number) = expression.strip_suffix('d').and_then(|value| value.parse::<usize>().ok()) {
        let output = text
            .lines()
            .enumerate()
            .filter_map(|(index, line)| (index + 1 != line_number).then_some(line))
            .collect::<Vec<_>>();
        return Ok(CommandResult::success(
            if output.is_empty() { Vec::new() } else { format!("{}\n", output.join("\n")).into_bytes() },
        ));
    }
    Err(FlintError::unsupported("this sed expression", 0))
}

fn awk(args: &[String], stdin: &[u8], context: &mut BuiltinContext<'_>) -> Result<CommandResult, FlintError> {
    let values = operands(args, &["-F"]);
    let Some(program) = values.first() else {
        return Ok(CommandResult::failure("awk: missing program\n"));
    };
    if values.len() > 2 {
        return Err(FlintError::unsupported("awk with multiple files", 0));
    }
    let input = read_one_input(values.get(1).copied(), stdin, context)?;
    let text = String::from_utf8_lossy(&input);
    let separator = args
        .windows(2)
        .find_map(|pair| (pair[0] == "-F").then_some(pair[1].as_str()))
        .or_else(|| args.iter().find_map(|arg| arg.strip_prefix("-F").filter(|value| !value.is_empty())));
    let field = program
        .find('$')
        .and_then(|index| program[index + 1..].chars().next())
        .and_then(|value| value.to_digit(10))
        .map(|value| value as usize);
    let predicate = program
        .strip_prefix('/')
        .and_then(|value| value.split_once('/'))
        .map(|(pattern, _)| pattern);
    if let Some(field) = field {
        let output = text
            .lines()
            .filter(|line| predicate.is_none_or(|pattern| line.contains(pattern)))
            .map(|line| {
                if let Some(separator) = separator {
                    line.split(separator).nth(field.saturating_sub(1)).unwrap_or("")
                } else {
                    line.split_whitespace().nth(field.saturating_sub(1)).unwrap_or("")
                }
            })
            .collect::<Vec<_>>();
        return Ok(CommandResult::success(
            if output.is_empty() { Vec::new() } else { format!("{}\n", output.join("\n")).into_bytes() },
        ));
    }
    Err(FlintError::unsupported("this awk program", 0))
}

fn test(args: &[String], context: &mut BuiltinContext<'_>) -> CommandResult {
    let args = args
        .iter()
        .filter(|arg| arg.as_str() != "]")
        .collect::<Vec<_>>();
    let success = match args.as_slice() {
        [flag, path] if matches!(flag.as_str(), "-e" | "-f" | "-d") => {
            let path = resolve_path(context.cwd, path);
            context.io.metadata(&path).is_ok_and(|metadata| {
                flag.as_str() == "-e"
                    || (flag.as_str() == "-f" && metadata.is_file())
                    || (flag.as_str() == "-d" && metadata.is_dir())
            })
        }
        [left, op, right] if matches!(op.as_str(), "=" | "==") => left == right,
        [left, op, right] if op.as_str() == "!=" => left != right,
        [value] => !value.is_empty(),
        _ => false,
    };
    if success {
        CommandResult::success(Vec::new())
    } else {
        CommandResult::failure("")
    }
}

pub(super) fn operands<'a>(args: &'a [String], options_with_values: &[&str]) -> Vec<&'a str> {
    let mut output = Vec::new();
    let mut index = 0usize;
    let mut options = true;
    while index < args.len() {
        let value = args[index].as_str();
        if options && value == "--" {
            options = false;
            index += 1;
            continue;
        }
        if options && options_with_values.contains(&value) {
            index += 2;
            continue;
        }
        if options && value.starts_with('-') && value != "-" {
            index += 1;
            continue;
        }
        output.push(value);
        index += 1;
    }
    output
}

pub fn external_failure(error: impl Into<String>) -> FlintError {
    FlintError::runtime(FlintErrorCode::ExecutionFailed, error)
}
