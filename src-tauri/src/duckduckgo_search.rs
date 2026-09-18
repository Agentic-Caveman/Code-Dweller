use crate::commands::{CommandError, CommandResult};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, process::Command};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuckDuckGoIntegrationState {
    id: &'static str,
    connected: bool,
    account: Option<String>,
    error: Option<String>,
}

#[tauri::command]
pub fn duckduckgo_get_state() -> CommandResult<DuckDuckGoIntegrationState> {
    Ok(build_state())
}

#[tauri::command]
pub fn duckduckgo_install() -> CommandResult<DuckDuckGoIntegrationState> {
    let mut command = Command::new("python");
    crate::windows_spawn::mark_no_window(&mut command);
    let output = command
        .args(["-m", "pip", "install", "duckduckgo-search"])
        .output()
        .map_err(|error| {
            CommandError::ToolFailed(format!("start Python package installer: {error}"))
        })?;
    if !output.status.success() {
        return Err(CommandError::ToolFailed(format!(
            "DuckDuckGo search dependency install failed: {}",
            clean_process_error(&output.stderr)
        )));
    }
    Ok(build_state())
}

pub fn execute_duckduckgo_search(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    run_python_import_check()?;
    let query = required_string(args, "query")?;
    let max_results = optional_bounded_u64(args, "max_results", 1, 20).unwrap_or(10);
    let output = run_python_duckduckgo(query, max_results)
        .map_err(|error| format!("DuckDuckGo search failed: {error}"))?;
    serde_json::from_str::<Value>(&output).map_err(|error| {
        format!(
            "parse duckduckgo-search output: {error}; output preview: {}",
            output.chars().take(240).collect::<String>()
        )
    })
}

fn build_state() -> DuckDuckGoIntegrationState {
    match run_python_import_check() {
        Ok(()) => DuckDuckGoIntegrationState {
            id: "duckduckgo",
            connected: true,
            account: Some("duckduckgo-search available".to_string()),
            error: None,
        },
        Err(error) => DuckDuckGoIntegrationState {
            id: "duckduckgo",
            connected: false,
            account: None,
            error: Some(error),
        },
    }
}

fn run_python_import_check() -> Result<(), String> {
    let mut command = Command::new("python");
    crate::windows_spawn::mark_no_window(&mut command);
    let output = command
        .args(["-c", "from duckduckgo_search import DDGS"])
        .output()
        .map_err(|error| {
            format!("Python is not available to install or run DuckDuckGo search: {error}")
        })?;
    if output.status.success() {
        return Ok(());
    }
    Err("DuckDuckGo search is not installed yet. Use Install to run python -m pip install duckduckgo-search with the Python interpreter on PATH.".to_string())
}

fn run_python_duckduckgo(query: &str, max_results: u64) -> Result<String, String> {
    let script = r#"
import json
import sys
from duckduckgo_search import DDGS

query = sys.argv[1]
max_results = int(sys.argv[2])
with DDGS() as ddgs:
    results = list(ddgs.text(query, max_results=max_results))
print(json.dumps({"query": query, "results": results}, ensure_ascii=False))
"#;
    let mut command = Command::new("python");
    crate::windows_spawn::mark_no_window(&mut command);
    let output = command
        .args(["-c", script, query, &max_results.to_string()])
        .output()
        .map_err(|error| format!("start python: {error}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).to_string());
    }
    Err(clean_process_error(&output.stderr))
}

fn clean_process_error(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let last_line = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("Python process failed.");
    last_line.chars().take(240).collect::<String>()
}

fn required_string<'a>(args: &'a BTreeMap<String, Value>, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("'{key}' is required."))
}

fn optional_bounded_u64(
    args: &BTreeMap<String, Value>,
    key: &str,
    min: u64,
    max: u64,
) -> Option<u64> {
    let value = args.get(key)?.as_u64()?;
    Some(value.clamp(min, max))
}
