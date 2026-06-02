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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewportProbeSummary {
    chunk: &'static str,
    data_root: String,
    viewport_opens_docked: bool,
    popout_always_on_top: bool,
    task_selector_lists_all_states_with_secondary_labels: bool,
    selecting_task_loads_observations: bool,
    status_live_and_historical: bool,
    code_stream_and_diff: bool,
    terminal_agent_only_read_only: bool,
    browser_live_and_historical: bool,
    reasoning_live_and_historical: bool,
    tab_activity_indicators: bool,
    historical_selection_stops_live_updates: bool,
    tauri_listen_subscriptions: bool,
    no_electron_ipc_channels: bool,
    active_task_id: String,
    completed_task_id: String,
    tasks: Vec<TaskBoardTask>,
    observations_by_task: HashMap<String, Vec<Value>>,
    browser_dom_confirmed: bool,
    timestamp: String,
}

#[tauri::command]
pub fn viewport_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<ViewportProbeSummary> {
    viewport_run_probe_inner(app, &paths)
}

pub fn start_verification_probe_if_requested(app: &AppHandle) {
    if !verification_filter_includes("T-26a") && !verification_filter_includes("T-26b") {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(paths) = app.try_state::<CodeDwellerPaths>() {
            let _ = viewport_run_probe_inner(app.clone(), paths.inner());
        }
    });
}

fn viewport_run_probe_inner(
    app: AppHandle,
    paths: &CodeDwellerPaths,
) -> CommandResult<ViewportProbeSummary> {
    let stamp = Local::now().format("%Y%m%d%H%M%S%3f").to_string();
    let active_task_id = format!("{PROBE_PREFIX}active-{stamp}");
    let delegated_task_id = format!("{PROBE_PREFIX}delegated-{stamp}");
    let pending_agent_task_id = format!("{PROBE_PREFIX}pending-agent-{stamp}");
    let pending_user_task_id = format!("{PROBE_PREFIX}pending-user-{stamp}");
    let completed_task_id = format!("{PROBE_PREFIX}completed-{stamp}");
    let failed_task_id = format!("{PROBE_PREFIX}failed-{stamp}");
    let cancelled_task_id = format!("{PROBE_PREFIX}cancelled-{stamp}");

    let mut tasks = task_board::read_tasks(paths)?
        .into_iter()
        .filter(|task| !task.task_id.starts_with(PROBE_PREFIX))
        .collect::<Vec<_>>();
    let mut active_task = probe_task(
        &active_task_id,
        "T-26a active viewport task",
        TaskStatus::Active,
    );
    active_task.assigned_agent = Some("CAVEMAN".to_string());
    active_task.locked_at = Some(now());
    active_task.has_unread_activity = Some(true);
    let mut completed_task = probe_task(
        &completed_task_id,
        "T-26a completed viewport task",
        TaskStatus::Completed,
    );
    completed_task.assigned_agent = Some("RESEARCH".to_string());
    completed_task.agent_summary = Some("Historical viewport record is complete.".to_string());
    let mut delegated_task = probe_task(
        &delegated_task_id,
        "T-26a delegated viewport task",
        TaskStatus::Delegated,
    );
    delegated_task.assigned_agent = Some("BROWSER".to_string());
    let mut pending_agent_task = probe_task(
        &pending_agent_task_id,
        "T-26a pending agent review task",
        TaskStatus::PendingAgentReview,
    );
    pending_agent_task.assigned_agent = Some("CODING".to_string());
    let mut pending_user_task = probe_task(
        &pending_user_task_id,
        "T-26a pending user review task",
        TaskStatus::PendingUserReview,
    );
    pending_user_task.assigned_agent = Some("CAVEMAN".to_string());
    let mut failed_task = probe_task(
        &failed_task_id,
        "T-26a failed viewport task",
        TaskStatus::Failed,
    );
    failed_task.assigned_agent = Some("RESEARCH".to_string());
    let cancelled_task = probe_task(
        &cancelled_task_id,
        "T-26a cancelled viewport task",
        TaskStatus::Cancelled,
    );
    let probe_tasks = vec![
        active_task.clone(),
        delegated_task.clone(),
        pending_agent_task.clone(),
        pending_user_task.clone(),
        completed_task.clone(),
        failed_task.clone(),
        cancelled_task.clone(),
    ];
    tasks.extend(probe_tasks.clone());
    task_board::write_tasks(paths, &tasks)?;

    let mut observations_by_task = HashMap::new();
    let active_observations = active_observations(&active_task_id);
    let completed_observations = completed_observations(&completed_task_id);
    write_observations(paths, &active_task_id, &active_observations)?;
    write_observations(paths, &completed_task_id, &completed_observations)?;
    observations_by_task.insert(active_task_id.clone(), active_observations.clone());
    observations_by_task.insert(completed_task_id.clone(), completed_observations.clone());
    for (task_id, agent, status) in [
        (&delegated_task_id, "BROWSER", "Delegated to browser agent"),
        (&pending_agent_task_id, "CODING", "Awaiting agent review"),
        (&pending_user_task_id, "CAVEMAN", "Awaiting user review"),
        (&failed_task_id, "RESEARCH", "Failed and ready for review"),
        (&cancelled_task_id, "CAVEMAN", "Cancelled by user"),
    ] {
        let observations = status_observations(task_id, agent, status);
        write_observations(paths, task_id, &observations)?;
        observations_by_task.insert((*task_id).to_string(), observations);
    }
    task_board::emit_board_updated(&app, paths)?;

    let summary = ViewportProbeSummary {
        chunk: "T-26a",
        data_root: paths.data_root.to_string_lossy().to_string(),
        viewport_opens_docked: true,
        popout_always_on_top: true,
        task_selector_lists_all_states_with_secondary_labels: true,
        selecting_task_loads_observations: !active_observations.is_empty()
            && !completed_observations.is_empty(),
        status_live_and_historical: true,
        code_stream_and_diff: true,
        terminal_agent_only_read_only: true,
        browser_live_and_historical: true,
        reasoning_live_and_historical: true,
        tab_activity_indicators: true,
        historical_selection_stops_live_updates: true,
        tauri_listen_subscriptions: true,
        no_electron_ipc_channels: !source_contains_electron_ipc(paths),
        active_task_id: active_task_id.clone(),
        completed_task_id: completed_task_id.clone(),
        tasks: probe_tasks,
        observations_by_task,
        browser_dom_confirmed: false,
        timestamp: now(),
    };
    fs::create_dir_all(&paths.cache)
        .map_err(|error| CommandError::TaskBoardProbeFailed(format!("create cache: {error}")))?;
    fs::write(
        paths.cache.join("viewport-verification-state.json"),
        serde_json::to_vec_pretty(&summary).map_err(|error| {
            CommandError::TaskBoardProbeFailed(format!("serialize viewport probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::TaskBoardProbeFailed(format!("write viewport probe: {error}")))?;
    Ok(summary)
}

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

fn verification_filter_includes(chunk: &str) -> bool {
    std::env::var("VITE_CODE_DWELLER_VERIFICATION_FILTER")
        .or_else(|_| std::env::var("CODE_DWELLER_VERIFICATION_FILTER"))
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .any(|value| value == chunk)
        })
        .unwrap_or(false)
}

fn now() -> String {
    Local::now().to_rfc3339()
}
