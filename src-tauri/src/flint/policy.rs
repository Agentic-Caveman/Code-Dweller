use super::{ast::{RedirectionKind, Script}, error::{FlintError, FlintErrorCode}};
use std::path::Path;

pub fn gate(script: &Script) -> Result<(), FlintError> {
    for list in &script.lists {
        for pipeline in std::iter::once(&list.first).chain(list.rest.iter().map(|(_, pipeline)| pipeline)) {
            for command in &pipeline.commands {
                let command_word = command.words.first().map(|word| word.raw.trim_matches(['\'', '"']).to_ascii_lowercase()).unwrap_or_default();
                if matches!(command_word.as_str(), "eval" | "schtasks" | "sudo" | "runas") {
                    return Err(denied(format!("dynamic, elevated, or persistence command: {command_word}")));
                }
                if command_word == "sc" && command.words.get(1).is_some_and(|word| word.raw.eq_ignore_ascii_case("create")) {
                    return Err(denied("Windows service creation"));
                }
                if command_word == "reg" && command.words.iter().any(|word| word.raw.to_ascii_lowercase().contains("\\run")) {
                    return Err(denied("Windows Run-key persistence"));
                }
                for redirection in &command.redirections {
                    let target = redirection.target.raw.replace('/', "\\").to_ascii_lowercase();
                    if !matches!(redirection.kind, RedirectionKind::Read | RedirectionKind::StderrToStdout)
                        && target.contains("start menu\\programs\\startup")
                    {
                        return Err(denied("Startup-folder persistence redirection"));
                    }
                }
            }
        }
    }
    Ok(())
}

pub fn gate_expanded(command: &str, args: &[String]) -> Result<(), FlintError> {
    let command = command.to_ascii_lowercase();
    if matches!(command.as_str(), "eval" | "schtasks" | "sudo" | "runas") {
        return Err(denied(format!(
            "dynamic, elevated, or persistence command after expansion: {command}"
        )));
    }
    if command == "sc" && args.first().is_some_and(|arg| arg.eq_ignore_ascii_case("create")) {
        return Err(denied("Windows service creation after expansion"));
    }
    if command == "reg"
        && args
            .iter()
            .any(|arg| arg.replace('/', "\\").to_ascii_lowercase().contains("\\run"))
    {
        return Err(denied("Windows Run-key persistence after expansion"));
    }
    Ok(())
}

pub fn gate_redirection_target(kind: RedirectionKind, target: &Path) -> Result<(), FlintError> {
    if matches!(kind, RedirectionKind::Read | RedirectionKind::StderrToStdout) {
        return Ok(());
    }
    let target = target
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    if target.contains("start menu\\programs\\startup") {
        return Err(denied("Startup-folder persistence redirection after expansion"));
    }
    Ok(())
}

fn denied(reason: impl Into<String>) -> FlintError {
    FlintError::runtime(FlintErrorCode::PolicyDenied, format!("Flint AST policy denied {0}", reason.into()))
}
