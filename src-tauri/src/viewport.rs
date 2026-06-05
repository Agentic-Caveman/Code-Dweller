use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    task_board::{self, TaskBoardTask, TaskStatus},
};
use chrono::Local;
use serde::Serialize;
use serde_json::{json, Value};
use std::{collections::HashMap, fs, io::Write, path::Path};
use tauri::{AppHandle, Manager, State};

const PROBE_PREFIX: &str = "t26a-viewport-";
const ELECTRON_IPC_RENDERER: &str = concat!("ipc", "Renderer");
const ELECTRON_WINDOW_BRIDGE: &str = concat!("window", ".", "electron");
const SAMPLE_PNG_BASE64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYGBgAAAABQABDQottAAAAABJRU5ErkJggg==";









fn probe_task(task_id: &str, description: &str, status: TaskStatus) -> TaskBoardTask {
    TaskBoardTask {
        id: task_id.to_string(),
        task_id: task_id.to_string(),
        description: description.to_string(),
        status,
        created: now(),
        source: "viewport-probe".to_string(),
        locked_at: None,
        assigned_agent: None,
        priority: Some("medium".to_string()),
        error: None,
        task_type: Some("agentic".to_string()),
        intake_status: None,
        activation_policy: None,
        completion_criteria: Some("Populate all five viewport tabs.".to_string()),
        context_injections: Vec::new(),
        has_unread_activity: Some(false),
        agent_summary: None,
        reviewer_notes: None,
        rejection_history: Vec::new(),
        phase_registry: None,
        agentic: None,
        state_history: Vec::new(),
    }
}

fn active_observations(task_id: &str) -> Vec<Value> {
    vec![
        json!({
            "type": "statusUpdate",
            "taskId": task_id,
            "agentName": "CAVEMAN",
            "soul": "CAVEMAN.md",
            "mode": "agentic",
            "slot": "slot-0",
            "plainStatus": "Reviewing code changes",
            "tokens": { "used": 1840, "remaining": 30600, "frontierCost": "$0.00" },
            "memory": {
                "lastKgRead": "project:viewport",
                "lastKgWrite": "task:t26a",
                "lastSkillAccess": "browser:control-in-app-browser",
                "nodeCount": 42
            },
            "timestamp": now()
        }),
        json!({ "type": "reasoningStep", "content": "Inspect task observations and stream live viewport state.", "timestamp": now() }),
        json!({
            "type": "codeActivity",
            "mode": "stream",
            "path": "src/components/AgentViewportPanel.tsx",
            "language": "tsx",
            "content": "export function AgentViewportPanel() {\\n  return <section data-agent-viewport-panel=\\\"true\\\" />;\\n}",
            "highlights": [2],
            "timestamp": now()
        }),
        json!({
            "type": "codeActivity",
            "mode": "diff",
            "path": "src/components/AgentViewportPanel.tsx",
            "language": "tsx",
            "oldLines": ["- <BrowserViewportPanel />"],
            "newLines": ["+ <ViewportTabs selectedTask={task} />"],
            "timestamp": now()
        }),
        json!({ "type": "commandRan", "origin": "agent", "command": "bash -lc \"pwd && printf viewport-live\"", "status": "running", "stdout": "starting bash task", "timestamp": now() }),
        json!({ "type": "commandRan", "origin": "agent", "command": "bash -lc \"pwd && printf viewport-live\"", "status": "succeeded", "exitCode": 0, "stdout": "E:/code_dweller\nviewport-live", "timestamp": now() }),
        json!({
            "type": "browserAction",
            "tool": "browser_screenshot",
            "agentId": "BROWSER",
            "detail": {
                "title": "Code Dweller",
                "url": "http://localhost:1420/",
                "pngBase64": SAMPLE_PNG_BASE64,
                "reason": "live-viewport-probe"
            },
            "timestamp": now()
        }),
        json!({
            "type": "browserAction",
            "tool": "browser_screenshot",
            "agentId": "BROWSER",
            "detail": {
                "title": "Code Dweller live stream",
                "url": "http://localhost:1420/",
                "pngBase64": SAMPLE_PNG_BASE64,
                "reason": "live-viewport-probe-followup"
            },
            "timestamp": now()
        }),
        json!({ "type": "memoryActivity", "kind": "knowledge_write", "summary": "Recorded viewport shell wiring.", "timestamp": now() }),
    ]
}

fn completed_observations(task_id: &str) -> Vec<Value> {
    vec![
        json!({
            "type": "statusUpdate",
            "taskId": task_id,
            "agentName": "RESEARCH",
            "soul": "RESEARCH.md",
            "mode": "agentic",
            "slot": "slot-1",
            "plainStatus": "Completed browser and terminal review",
            "tokens": { "used": 7200, "remaining": 25240, "frontierCost": "$0.03" },
            "memory": {
                "lastKgRead": "pattern:browser-passive",
                "lastKgWrite": "task:t26a-complete",
                "lastSkillAccess": "documents:none",
                "nodeCount": 48
            },
            "timestamp": now()
        }),
        json!({ "type": "reasoningStep", "content": "Historical reasoning is reconstructed from the task observation record.", "timestamp": now() }),
        json!({
            "type": "codeActivity",
            "mode": "diff",
            "path": "src/App.tsx",
            "language": "tsx",
            "oldLines": ["- <ViewportTab label=\\\"Browser\\\" />"],
            "newLines": ["+ <ViewportTab label=\\\"STATUS\\\" />", "+ <ViewportTab label=\\\"CODE\\\" />"],
            "timestamp": now()
        }),
        json!({ "type": "commandRan", "origin": "agent", "command": "bash -lc \"bun tsc --noEmit\"", "status": "succeeded", "exitCode": 0, "stdout": "clean", "timestamp": now() }),
        json!({
            "type": "browserAction",
            "tool": "browser_screenshot",
            "agentId": "BROWSER",
            "detail": {
                "title": "Completed browser record",
                "url": "http://localhost:1420/history",
                "pngBase64": SAMPLE_PNG_BASE64,
                "reason": "historical-viewport-probe"
            },
            "timestamp": now()
        }),
    ]
}

fn status_observations(task_id: &str, agent: &str, plain_status: &str) -> Vec<Value> {
    vec![json!({
        "type": "statusUpdate",
        "taskId": task_id,
        "agentName": agent,
        "soul": format!("{agent}.md"),
        "mode": "agentic",
        "slot": "review",
        "plainStatus": plain_status,
        "tokens": { "used": 512, "remaining": 32000, "frontierCost": "$0.00" },
        "memory": {
            "lastKgRead": "task:selector",
            "lastKgWrite": "task:selector-state",
            "lastSkillAccess": "none",
            "nodeCount": 3
        },
        "timestamp": now()
    })]
}

fn write_observations(
    paths: &CodeDwellerPaths,
    task_id: &str,
    observations: &[Value],
) -> CommandResult<()> {
    let dir = paths.tasks.join("observations");
    fs::create_dir_all(&dir)
        .map_err(|error| CommandError::TaskBoardProbeFailed(format!("create observations: {error}")))?;
    let path = dir.join(format!("{task_id}.jsonl"));
    let mut file = fs::File::create(&path).map_err(|error| {
        CommandError::TaskBoardProbeFailed(format!("open {}: {error}", path.display()))
    })?;
    for observation in observations {
        writeln!(
            file,
            "{}",
            serde_json::to_string(observation).map_err(|error| {
                CommandError::TaskBoardProbeFailed(format!("serialize observation: {error}"))
            })?
        )
        .map_err(|error| {
            CommandError::TaskBoardProbeFailed(format!("write {}: {error}", path.display()))
        })?;
    }
    Ok(())
}

fn source_contains_electron_ipc(paths: &CodeDwellerPaths) -> bool {
    ["src", "src-tauri/src"]
        .iter()
        .any(|relative| path_contains_electron_ipc(&paths.source_root.join(relative)))
}

fn path_contains_electron_ipc(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if metadata.is_file() {
        return fs::read_to_string(path)
            .map(|source| {
                source.contains(ELECTRON_IPC_RENDERER)
                    || source.contains(ELECTRON_WINDOW_BRIDGE)
            })
            .unwrap_or(false);
    }
    if !metadata.is_dir() {
        return false;
    }
    fs::read_dir(path)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .any(|entry| path_contains_electron_ipc(&entry.path()))
        })
        .unwrap_or(false)
}



fn now() -> String {
    Local::now().to_rfc3339()
}
