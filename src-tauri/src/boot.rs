use crate::{
    code_mode::{current_root, CodeModeState},
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use tauri::State;

const DEFAULT_AGENT_NAME: &str = "CAVEMAN";
const DEFAULT_USER_NAME: &str = "User";
const DEFAULT_REASONING_EFFORT: &str = "medium";
const DEFAULT_AGENT_VIEWPORT_OPEN_BY_DEFAULT: bool = true;
const DEFAULT_AUTO_COMPACT_AT_75: bool = false;
const REASONING_EFFORTS: [&str; 6] = ["none", "minimal", "low", "medium", "high", "xhigh"];
const MANAGED_PLANNER_GUIDANCE_VERSION: &str = "planner-guidance-v2";
const MANAGED_PLANNER_GUIDANCE_START: &str =
    "<!-- code-dweller-managed:planner-guidance-v2 start -->";
const MANAGED_PLANNER_GUIDANCE_END: &str = "<!-- code-dweller-managed:planner-guidance-v2 end -->";

fn normalize_reasoning_effort(value: &str) -> String {
    let trimmed = value.trim().to_ascii_lowercase();
    if REASONING_EFFORTS.contains(&trimmed.as_str()) {
        trimmed
    } else {
        DEFAULT_REASONING_EFFORT.to_string()
    }
}

/// The ChatGPT subscription reasoning effort the user selected in the Frontier
/// tab, applied to reasoning-capable subscription models on the chat path.
pub(crate) fn subscription_reasoning_effort(paths: &CodeDwellerPaths) -> String {
    read_preference_document(paths)
        .ok()
        .map(|document| preferences_from_document(&document).chatgpt_subscription_reasoning_effort)
        .unwrap_or_else(|| DEFAULT_REASONING_EFFORT.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPreferences {
    pub agent_name: String,
    pub user_name: String,
    pub first_run: bool,
    pub agent_viewport_open_by_default: bool,
    pub auto_compact_at75: bool,
    pub chatgpt_subscription_reasoning_effort: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreferencePatch {
    pub agent_name: Option<String>,
    pub user_name: Option<String>,
    pub first_run: Option<bool>,
    pub agent_viewport_open_by_default: Option<bool>,
    pub auto_compact_at75: Option<bool>,
    pub chatgpt_subscription_reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootContext {
    pub content: String,
    pub path: String,
    pub boot_path: String,
    pub caveman_path: String,
    pub data_root: String,
    pub exists: bool,
    pub source: String,
    pub first_run_before: bool,
    pub first_run_after: bool,
    pub agent_name: String,
    pub user_name: String,
    pub seeded_boot: bool,
    pub seeded_caveman: bool,
    pub seeded_agentic_caveman: bool,
    pub seeded_code_dweller: bool,
    pub repaired_caveman_paths: bool,
    pub timestamp: String,
}

#[derive(Debug, Default)]
struct BootSeedResult {
    seeded_boot: bool,
    seeded_caveman: bool,
    seeded_agentic_caveman: bool,
    seeded_code_dweller: bool,
    repaired_caveman_paths: bool,
    migrated_managed_sections: bool,
}

#[derive(Debug)]
struct BootPromptPaths {
    skills: PathBuf,
    generated_tools: PathBuf,
    sandboxed_tools: PathBuf,
    knowledge: PathBuf,
    knowledge_index: PathBuf,
    knowledge_nodes: PathBuf,
    knowledge_registry: PathBuf,
    sessions: PathBuf,
    snapshots: PathBuf,
    config: PathBuf,
    souls: PathBuf,
    cavemen: PathBuf,
    boot: PathBuf,
    source_root: PathBuf,
    the_cave: PathBuf,
    skill_template: PathBuf,
}

impl BootPromptPaths {
    fn from_paths(paths: &CodeDwellerPaths) -> Self {
        Self {
            skills: paths.skills.clone(),
            generated_tools: paths.skills.join("generated"),
            sandboxed_tools: paths.skills.join("sandbox"),
            knowledge: paths.knowledge.clone(),
            knowledge_index: paths.knowledge.join("index.json"),
            knowledge_nodes: paths.knowledge.join("nodes"),
            knowledge_registry: paths.knowledge.join("registry.json"),
            sessions: paths.sessions.clone(),
            snapshots: paths.snapshots.clone(),
            config: paths.config.clone(),
            souls: paths.config.join("souls"),
            cavemen: paths.cavemen.clone(),
            boot: paths.boot.clone(),
            source_root: paths.source_root.clone(),
            the_cave: paths.the_cave.clone(),
            skill_template: paths.skills.join("[skill-name].md"),
        }
    }
}

#[tauri::command]
pub fn preferences_get(paths: State<'_, CodeDwellerPaths>) -> CommandResult<AppPreferences> {
    read_preferences(paths.inner()).map(|(preferences, _)| preferences)
}

#[tauri::command]
pub fn preferences_set(
    paths: State<'_, CodeDwellerPaths>,
    patch: PreferencePatch,
) -> CommandResult<AppPreferences> {
    preferences_set_inner(paths.inner(), patch)
}

#[tauri::command]
pub fn boot_get_context(
    paths: State<'_, CodeDwellerPaths>,
    code_mode_state: State<'_, CodeModeState>,
    mode: Option<String>,
) -> CommandResult<BootContext> {
    boot_context_for_paths(
        paths.inner(),
        mode.as_deref(),
        Some(code_mode_state.inner()),
    )
}

pub(crate) fn boot_context_for_paths(
    paths: &CodeDwellerPaths,
    mode: Option<&str>,
    code_mode_state: Option<&CodeModeState>,
) -> CommandResult<BootContext> {
    let seed = ensure_boot_files(paths)?;
    let (preferences, mut document) = read_preferences(paths)?;
    let first_run_before = preferences.first_run;
    let boot_path = paths.boot.join("BOOT.md");
    let caveman_path = paths.boot.join("CAVEMAN.md");
    let boot_content = read_prompt_file(&boot_path)?;
    let identity = AppPreferences {
        agent_name: fallback_string(&preferences.agent_name, DEFAULT_AGENT_NAME),
        user_name: fallback_string(&preferences.user_name, DEFAULT_USER_NAME),
        first_run: preferences.first_run,
        agent_viewport_open_by_default: preferences.agent_viewport_open_by_default,
        auto_compact_at75: preferences.auto_compact_at75,
        chatgpt_subscription_reasoning_effort: preferences
            .chatgpt_subscription_reasoning_effort
            .clone(),
    };
    let caveman_content = read_prompt_file(&caveman_path)?;
    let rendered_caveman = render_identity(&caveman_content, &identity);

    let (content, source, first_run_after) = if first_run_before {
        document.insert("firstRun".to_string(), Value::Bool(false));
        write_preference_document(paths, &document)?;
        let rendered_boot = render_identity(&boot_content, &identity);
        (
            [
                format!("# One-Time Boot\n\n{rendered_boot}"),
                format!("# Ongoing Agent Context\n\n{rendered_caveman}"),
            ]
            .join("\n\n---\n\n"),
            "first-run".to_string(),
            false,
        )
    } else {
        (
            rendered_soul_for_mode(paths, mode, &identity, code_mode_state)?,
            "caveman".to_string(),
            false,
        )
    };

    Ok(BootContext {
        content,
        path: caveman_path.to_string_lossy().to_string(),
        boot_path: boot_path.to_string_lossy().to_string(),
        caveman_path: caveman_path.to_string_lossy().to_string(),
        data_root: paths.data_root.to_string_lossy().to_string(),
        exists: true,
        source,
        first_run_before,
        first_run_after,
        agent_name: identity.agent_name,
        user_name: identity.user_name,
        seeded_boot: seed.seeded_boot,
        seeded_caveman: seed.seeded_caveman,
        seeded_agentic_caveman: seed.seeded_agentic_caveman,
        seeded_code_dweller: seed.seeded_code_dweller,
        repaired_caveman_paths: seed.repaired_caveman_paths,
        timestamp: Local::now().to_rfc3339(),
    })
}

fn rendered_soul_for_mode(
    paths: &CodeDwellerPaths,
    mode: Option<&str>,
    identity: &AppPreferences,
    code_mode_state: Option<&CodeModeState>,
) -> CommandResult<String> {
    let file_name = match mode {
        Some("agentic") => "AGENTIC_CAVEMAN.md",
        Some("code") => "CODE_DWELLER.md",
        _ => "CAVEMAN.md",
    };
    let prompt_path = paths.boot.join(file_name);
    let mut rendered = render_identity(&read_prompt_file(&prompt_path)?, identity);
    if mode == Some("code") {
        if let Some(state) = code_mode_state {
            if let Some(root) = current_root(paths, state)? {
                rendered = format!("{}\n\n{}", rendered, build_selected_root_context(&root));
            }
        }
    }
    Ok(rendered)
}

pub(crate) fn caveman_prompt_for_paths(paths: &CodeDwellerPaths) -> CommandResult<String> {
    ensure_boot_files(paths)?;
    let (preferences, _) = read_preferences(paths)?;
    let caveman_path = paths.boot.join("CAVEMAN.md");
    let caveman_content = read_prompt_file(&caveman_path)?;
    let identity = AppPreferences {
        agent_name: fallback_string(&preferences.agent_name, DEFAULT_AGENT_NAME),
        user_name: fallback_string(&preferences.user_name, DEFAULT_USER_NAME),
        first_run: preferences.first_run,
        agent_viewport_open_by_default: preferences.agent_viewport_open_by_default,
        auto_compact_at75: preferences.auto_compact_at75,
        chatgpt_subscription_reasoning_effort: preferences
            .chatgpt_subscription_reasoning_effort
            .clone(),
    };
    Ok(render_identity(&caveman_content, &identity))
}

pub(crate) fn agentic_caveman_prompt_for_paths(paths: &CodeDwellerPaths) -> CommandResult<String> {
    prompt_file_for_paths(paths, "AGENTIC_CAVEMAN.md")
}

pub(crate) fn code_dweller_prompt_for_paths(paths: &CodeDwellerPaths) -> CommandResult<String> {
    prompt_file_for_paths(paths, "CODE_DWELLER.md")
}

#[allow(dead_code)]
pub(crate) fn build_selected_root_context(root: &Path) -> String {
    format!(
        "## Active Project Root\nThe user has selected a project root for this session: `{}`\nWhen the user references a file without specifying a path, look here first before the default source root.\n",
        display_path(root)
    )
}

fn prompt_file_for_paths(paths: &CodeDwellerPaths, file_name: &str) -> CommandResult<String> {
    ensure_boot_files(paths)?;
    let (preferences, _) = read_preferences(paths)?;
    let prompt_path = paths.boot.join(file_name);
    let prompt_content = read_prompt_file(&prompt_path)?;
    let identity = AppPreferences {
        agent_name: fallback_string(&preferences.agent_name, DEFAULT_AGENT_NAME),
        user_name: fallback_string(&preferences.user_name, DEFAULT_USER_NAME),
        first_run: preferences.first_run,
        agent_viewport_open_by_default: preferences.agent_viewport_open_by_default,
        auto_compact_at75: preferences.auto_compact_at75,
        chatgpt_subscription_reasoning_effort: preferences
            .chatgpt_subscription_reasoning_effort
            .clone(),
    };
    Ok(render_identity(&prompt_content, &identity))
}

/// Seed `boot/BOOT.md` and `boot/CAVEMAN.md` if missing, and path-repair the
/// generated section of an existing CAVEMAN.md. Used by first-run bootstrap.
/// Never overwrites an existing prompt body.
pub(crate) fn seed_boot_prompts(paths: &CodeDwellerPaths) -> CommandResult<(bool, bool)> {
    let result = ensure_boot_files(paths)?;
    Ok((result.seeded_boot, result.seeded_caveman))
}

fn ensure_boot_files(paths: &CodeDwellerPaths) -> CommandResult<BootSeedResult> {
    fs::create_dir_all(&paths.boot)
        .map_err(|error| CommandError::BootFailed(format!("create boot dir: {error}")))?;
    fs::create_dir_all(&paths.cavemen)
        .map_err(|error| CommandError::BootFailed(format!("create cavemen dir: {error}")))?;
    let prompt_paths = BootPromptPaths::from_paths(paths);
    let mut result = BootSeedResult::default();

    let boot_path = paths.boot.join("BOOT.md");
    if !boot_path.exists() {
        fs::write(&boot_path, build_boot_md(&prompt_paths))
            .map_err(|error| CommandError::BootFailed(format!("seed BOOT.md: {error}")))?;
        result.seeded_boot = true;
    }

    let caveman_path = paths.boot.join("CAVEMAN.md");
    if !caveman_path.exists() {
        fs::write(&caveman_path, build_caveman_md(&prompt_paths))
            .map_err(|error| CommandError::BootFailed(format!("seed CAVEMAN.md: {error}")))?;
        result.seeded_caveman = true;
    }

    let agentic_caveman_path = paths.boot.join("AGENTIC_CAVEMAN.md");
    if !agentic_caveman_path.exists() {
        fs::write(
            &agentic_caveman_path,
            build_agentic_caveman_md(&prompt_paths),
        )
        .map_err(|error| CommandError::BootFailed(format!("seed AGENTIC_CAVEMAN.md: {error}")))?;
        result.seeded_agentic_caveman = true;
    }

    let code_dweller_path = paths.boot.join("CODE_DWELLER.md");
    if !code_dweller_path.exists() {
        fs::write(&code_dweller_path, build_code_dweller_md(&prompt_paths))
            .map_err(|error| CommandError::BootFailed(format!("seed CODE_DWELLER.md: {error}")))?;
        result.seeded_code_dweller = true;
    }

    for soul_path in [&caveman_path, &agentic_caveman_path, &code_dweller_path] {
        let existing = fs::read_to_string(soul_path).map_err(|error| {
            CommandError::BootFailed(format!("read {}: {error}", soul_path.display()))
        })?;
        let mut current = existing.clone();
        if let Some(repaired) = repair_generated_soul_paths(&current, &prompt_paths) {
            fs::write(soul_path, repaired).map_err(|error| {
                CommandError::BootFailed(format!("repair {} paths: {error}", soul_path.display()))
            })?;
            if soul_path == &caveman_path {
                result.repaired_caveman_paths = true;
            }
            current = fs::read_to_string(soul_path).map_err(|error| {
                CommandError::BootFailed(format!("read {}: {error}", soul_path.display()))
            })?;
        }
        if soul_path == &agentic_caveman_path || soul_path == &code_dweller_path {
            if let Some(migrated) = migrate_managed_prompt_sections(&current) {
                backup_prompt_before_migration(soul_path, &current)?;
                fs::write(soul_path, migrated).map_err(|error| {
                    CommandError::BootFailed(format!(
                        "migrate {} managed sections: {error}",
                        soul_path.display()
                    ))
                })?;
                append_prompt_migration_log(
                    &paths.boot,
                    soul_path,
                    "updated planner-guidance-v2 managed section",
                )?;
                result.migrated_managed_sections = true;
            }
        }
    }
    Ok(result)
}

fn preferences_set_inner(
    paths: &CodeDwellerPaths,
    patch: PreferencePatch,
) -> CommandResult<AppPreferences> {
    let mut document = read_preference_document(paths)?;
    if let Some(agent_name) = patch.agent_name {
        set_string(
            &mut document,
            "agentName",
            &fallback_string(&agent_name, DEFAULT_AGENT_NAME),
        );
    }
    if let Some(user_name) = patch.user_name {
        set_string(
            &mut document,
            "userName",
            &fallback_string(&user_name, DEFAULT_USER_NAME),
        );
    }
    if let Some(first_run) = patch.first_run {
        document.insert("firstRun".to_string(), Value::Bool(first_run));
    }
    if let Some(open_by_default) = patch.agent_viewport_open_by_default {
        document.insert(
            "agentViewportOpenByDefault".to_string(),
            Value::Bool(open_by_default),
        );
    }
    if let Some(auto_compact) = patch.auto_compact_at75 {
        document.insert("autoCompactAt75".to_string(), Value::Bool(auto_compact));
    }
    if let Some(effort) = patch.chatgpt_subscription_reasoning_effort {
        set_string(
            &mut document,
            "chatgptSubscriptionReasoningEffort",
            &normalize_reasoning_effort(&effort),
        );
    }
    write_preference_document(paths, &document)?;
    Ok(preferences_from_document(&document))
}

fn read_preferences(
    paths: &CodeDwellerPaths,
) -> CommandResult<(AppPreferences, Map<String, Value>)> {
    let document = read_preference_document(paths)?;
    Ok((preferences_from_document(&document), document))
}

fn read_preference_document(paths: &CodeDwellerPaths) -> CommandResult<Map<String, Value>> {
    let path = preferences_path(paths);
    let mut document = match fs::read_to_string(&path) {
        Ok(content) => match serde_json::from_str::<Value>(&content) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Map::new(),
        Err(error) => {
            return Err(CommandError::PreferencesFailed(format!(
                "read {}: {error}",
                path.display()
            )))
        }
    };
    ensure_preference_defaults(&mut document);
    Ok(document)
}

fn write_preference_document(
    paths: &CodeDwellerPaths,
    document: &Map<String, Value>,
) -> CommandResult<()> {
    fs::create_dir_all(&paths.config)
        .map_err(|error| CommandError::PreferencesFailed(format!("create config dir: {error}")))?;
    let path = preferences_path(paths);
    let bytes = serde_json::to_vec_pretty(document).map_err(|error| {
        CommandError::PreferencesFailed(format!("serialize {}: {error}", path.display()))
    })?;
    fs::write(&path, bytes).map_err(|error| {
        CommandError::PreferencesFailed(format!("write {}: {error}", path.display()))
    })
}

fn preferences_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("app.json")
}

fn ensure_preference_defaults(document: &mut Map<String, Value>) {
    if !document.get("agentName").is_some_and(Value::is_string)
        || document
            .get("agentName")
            .and_then(Value::as_str)
            .is_some_and(is_stale_agent_name)
    {
        set_string(document, "agentName", DEFAULT_AGENT_NAME);
    }
    if !document.get("userName").is_some_and(Value::is_string) {
        set_string(document, "userName", DEFAULT_USER_NAME);
    }
    if !document.get("firstRun").is_some_and(Value::is_boolean) {
        document.insert("firstRun".to_string(), Value::Bool(true));
    }
    if !document
        .get("agentViewportOpenByDefault")
        .is_some_and(Value::is_boolean)
    {
        document.insert(
            "agentViewportOpenByDefault".to_string(),
            Value::Bool(DEFAULT_AGENT_VIEWPORT_OPEN_BY_DEFAULT),
        );
    }
    if !document
        .get("autoCompactAt75")
        .is_some_and(Value::is_boolean)
    {
        document.insert(
            "autoCompactAt75".to_string(),
            Value::Bool(DEFAULT_AUTO_COMPACT_AT_75),
        );
    }
    if !document
        .get("chatgptSubscriptionReasoningEffort")
        .is_some_and(Value::is_string)
    {
        set_string(
            document,
            "chatgptSubscriptionReasoningEffort",
            DEFAULT_REASONING_EFFORT,
        );
    }
}

fn preferences_from_document(document: &Map<String, Value>) -> AppPreferences {
    AppPreferences {
        agent_name: safe_agent_name(
            document
                .get("agentName")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_AGENT_NAME),
        ),
        user_name: fallback_string(
            document
                .get("userName")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_USER_NAME),
            DEFAULT_USER_NAME,
        ),
        first_run: document
            .get("firstRun")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        agent_viewport_open_by_default: document
            .get("agentViewportOpenByDefault")
            .and_then(Value::as_bool)
            .unwrap_or(DEFAULT_AGENT_VIEWPORT_OPEN_BY_DEFAULT),
        auto_compact_at75: document
            .get("autoCompactAt75")
            .and_then(Value::as_bool)
            .unwrap_or(DEFAULT_AUTO_COMPACT_AT_75),
        chatgpt_subscription_reasoning_effort: normalize_reasoning_effort(
            document
                .get("chatgptSubscriptionReasoningEffort")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_REASONING_EFFORT),
        ),
    }
}

fn safe_agent_name(value: &str) -> String {
    if is_stale_agent_name(value) {
        return DEFAULT_AGENT_NAME.to_string();
    }
    fallback_string(value, DEFAULT_AGENT_NAME)
}

fn is_stale_agent_name(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("Lisa")
}

fn set_string(document: &mut Map<String, Value>, key: &str, value: &str) {
    document.insert(key.to_string(), Value::String(value.to_string()));
}

fn fallback_string(value: &str, fallback: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn read_prompt_file(path: &Path) -> CommandResult<String> {
    fs::read_to_string(path)
        .map_err(|error| CommandError::BootFailed(format!("read {}: {error}", path.display())))
}

fn render_identity(content: &str, identity: &AppPreferences) -> String {
    content
        .replace("{{agentName}}", &identity.agent_name)
        .replace("{{userName}}", &identity.user_name)
}

fn repair_generated_soul_paths(content: &str, paths: &BootPromptPaths) -> Option<String> {
    let start = content.find("## Where to find things")?;
    let end = content.find("\n## Tools available")?;
    if end <= start {
        return None;
    }
    let replacement = build_where_to_find_things(paths);
    let next = format!("{}{}{}", &content[..start], replacement, &content[end..]);
    (next != content).then_some(next)
}

fn build_managed_planner_guidance() -> String {
    [
        MANAGED_PLANNER_GUIDANCE_START,
        "",
        "Inside plan JSON only, inputs[].kind values are planner metadata: file_read, codebase_search, web_search, dependency, external_read.",
        "",
        "Use file_read for repository files or manifests:",
        r#"{ "kind": "file_read", "path": "package.json" }"#,
        r#"{ "kind": "file_read", "path": "bun.lock" }"#,
        r#"{ "kind": "file_read", "path": "src-tauri/Cargo.toml" }"#,
        "",
        "Use codebase_search for repository text/code search:",
        r#"{ "kind": "codebase_search", "query": "auth OR login OR token" }"#,
        "",
        "Use web_search for live web research:",
        r#"{ "kind": "web_search", "query": "current release notes" }"#,
        "",
        "Use dependency only for a deliverable from an earlier task:",
        r#"{ "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" }"#,
        "",
        "Use external_read for explicitly granted paths outside approved roots:",
        r#"{ "kind": "external_read", "path": "E:\\outside-root\\context.txt", "grantRequired": true }"#,
        "",
        "Inside plan JSON only, output.kind values are planner routing metadata: the_cave, source_root_write, none.",
        r#"{ "kind": "the_cave", "path": "task-folder", "deliverables": ["artifact.md"] }"#,
        r#"{ "kind": "source_root_write", "path": "src/main.rs" }"#,
        r#"{ "kind": "none", "reason": "coordination only" }"#,
        "",
        "During live tool-use, keep private reasoning in the reasoning channel.",
        "",
        "When you are about to use tools or continue after tool results, provide a brief visible progress note in normal assistant text when it helps the user follow the work.",
        "",
        "Do not expose full private reasoning. The visible note should describe only the immediate action or transition.",
        "",
        MANAGED_PLANNER_GUIDANCE_END,
    ]
    .join("\n")
}

fn migrate_managed_prompt_sections(content: &str) -> Option<String> {
    let managed = build_managed_planner_guidance();
    if let Some(start) = content.find(MANAGED_PLANNER_GUIDANCE_START) {
        let end_marker_start = content[start..].find(MANAGED_PLANNER_GUIDANCE_END)? + start;
        let end = end_marker_start + MANAGED_PLANNER_GUIDANCE_END.len();
        let next = format!("{}{}{}", &content[..start], managed, &content[end..]);
        return (next != content).then_some(next);
    }
    let insertion = format!("\n\n{managed}\n\n");
    for anchor in [
        "\n**2. Handle simple tasks directly.**",
        "\n## Tools available",
    ] {
        if let Some(index) = content.find(anchor) {
            let next = format!("{}{}{}", &content[..index], insertion, &content[index..]);
            return Some(next);
        }
    }
    Some(format!("{}\n\n{}", content.trim_end(), managed))
}

fn backup_prompt_before_migration(path: &Path, content: &str) -> CommandResult<()> {
    let backup = path.with_extension("md.bak");
    if !backup.exists() {
        fs::write(&backup, content).map_err(|error| {
            CommandError::BootFailed(format!("backup {}: {error}", path.display()))
        })?;
    }
    Ok(())
}

fn append_prompt_migration_log(
    boot_dir: &Path,
    prompt_path: &Path,
    change: &str,
) -> CommandResult<()> {
    let log_path = boot_dir.join("prompt-migrations.log");
    let line = format!(
        "{}\t{}\t{}\t{}\n",
        Local::now().to_rfc3339(),
        MANAGED_PLANNER_GUIDANCE_VERSION,
        prompt_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("prompt"),
        change
    );
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .and_then(|mut file| {
            use std::io::Write;
            file.write_all(line.as_bytes())
        })
        .map_err(|error| CommandError::BootFailed(format!("log prompt migration: {error}")))
}

// ---------------------------------------------------------------------------
// BOOT.md / CAVEMAN.md content — ported verbatim from Electron
// (electron/modules/bootFiles.ts: buildBootMd / buildCavemanMd). Path sections
// are adapted to Tauri's resolved paths. Built via token replacement instead of
// format! so the embedded JSON braces and `{{agentName}}` / `{{userName}}`
// identity placeholders survive untouched. (owner decision 2026-06-04: port
// exactly, no redesign or simplification.)
// ---------------------------------------------------------------------------

fn nodes_glob(paths: &BootPromptPaths) -> String {
    format!(
        "{}{}[nodeId].json",
        display_path(&paths.knowledge_nodes),
        std::path::MAIN_SEPARATOR
    )
}

fn build_boot_md(paths: &BootPromptPaths) -> String {
    let template = r#"# Code Dweller — Agent Boot File
*Loaded once on first launch only. Never loads again after boot procedure completes.*

## Boot procedure
1. Read this file
2. Check user preferences for `agentName` and `userName`
3. If both exist: write them into `CAVEMAN.md` replacing `{{agentName}}` and `{{userName}}`
4. If either is missing: begin the first conversation — ask the user what they'd like to call
   you and what they'd like you to call them. Listen, respond naturally. The user sets the pace.
   By the end of the first conversation both names are set and written into `CAVEMAN.md`.
5. Write two initial fact nodes to the knowledge graph with knowledge_write: agent name and user name
6. BOOT.md is now retired — it never loads again. Read CAVEMAN.md and continue from there.

## How to write memory nodes

Memory lives in `<<KNOWLEDGE>>`.
- Index: `<<KNOWLEDGE_INDEX>>` — lightweight map of all nodes
- Nodes: `<<KNOWLEDGE_NODES_GLOB>>` — one file per node
- Registry: `<<KNOWLEDGE_REGISTRY>>` — node and edge type definitions

**Before writing any node, search first.**
A new node is only valid when search returns nothing relevant for that content.

**Node file shape:**
```json
{
  "nodeId": "type-short-description",
  "type": "fact | decision | pattern | skill | playbook | contact | project | hypothesis | source | question",
  "title": "Short title",
  "summary": "1-2 sentences — what this node contains",
  "content": "Full content — 50 to 300 lines maximum. Split into part1/part2 if exceeded.",
  "confidence": 0.3,
  "accessCount": 0,
  "bookmarked": false,
  "createdAt": "ISO timestamp",
  "updatedAt": "ISO timestamp",
  "edges": [
    { "type": "supports | contradicts | depends_on | derived_from | related_to | part_of | preceded_by | followed_by | authored | tagged", "targetNodeId": "..." }
  ]
}
```

**Index entry shape:**
```json
{
  "nodeId": "type-short-description",
  "type": "fact",
  "title": "Short title",
  "summary": "1-2 sentences",
  "bookmarked": false,
  "updatedAt": "ISO timestamp",
  "relatedTo": ["nodeId-1", "nodeId-2"]
}
```

Never use write_file directly on graph files — write through the `knowledge_write` tool, which
handles snapshot before write, structure validation, atomic node write, and the index update for
you. Run `knowledge_search` first: a write is rejected unless a related search ran first.

## How to write a skill
Create a markdown file in `<<SKILL_TEMPLATE>>`:
```
# Skill: [name]
## Trigger conditions
## Procedure
## Tool sequence
## Known edge cases
## Confidence score
## Version history
```
"#;
    template
        .replace("<<KNOWLEDGE_INDEX>>", &display_path(&paths.knowledge_index))
        .replace("<<KNOWLEDGE_NODES_GLOB>>", &nodes_glob(paths))
        .replace(
            "<<KNOWLEDGE_REGISTRY>>",
            &display_path(&paths.knowledge_registry),
        )
        .replace("<<KNOWLEDGE>>", &trail(&paths.knowledge))
        .replace("<<SKILL_TEMPLATE>>", &display_path(&paths.skill_template))
}

fn build_caveman_md(paths: &BootPromptPaths) -> String {
    let template = r#"# Session Context
## Who I am
I am {{agentName}}, the primary agent running inside Code Dweller.

## Who I'm talking to
I am talking to {{userName}}.

<<WHERE_SECTION>>
## Tools available
Use native tools first for repository inspection: search_files / search_large_file to locate text, read_around_match / read_file_range / read_large_file_range to read, list_directory for directory listings. Do not use run_command for basic file reading, directory listing, or text search when a native tool can do it; use run_command only for shell-specific operations that native tools cannot express.

- **search_files** — Use first when locating a symbol, keyword, setting, or unknown implementation. Returns line numbers for follow-up inspection.
- **read_around_match** — Use after search_files when you have a relevant line number and need surrounding implementation context.
- **read_file_range** — Use when you know the exact line range, or when read_around_match did not capture enough context.
- **read_file** — Use when the whole file is genuinely needed, the file is small enough, or the user explicitly asks for the full file. Do not use as the default for large source files when search + ranged reads would answer the question.
- **search_large_file** — Search ONE file too large for search_files (reported in `skips[]` as `file_too_large`), streaming it without loading it whole. A skipped file is unsearched, not empty — use this before concluding evidence is absent.
- **read_large_file_range** — Read a line range from a file too large for read_file/read_file_range (`file_too_large`), streaming the window without loading the whole file.
- **read_json** — Read and parse a JSON file. Use dot-notation path queries for manifests, config, package metadata, and structured artifacts.
- **write_file** — Write UTF-8 text to guarded paths
- **write_file_chunked** — Write large UTF-8 text artifacts in start/append/finish chunks when a single write would be too large.
- **edit_file** — Make a targeted find-replace edit inside an existing file. Provide `path`, `old_string` (must match exactly once), and `new_string`. Use this instead of read→modify→write_file when changing a specific section of a file.
- **list_directory** — List files and folders in a directory
- **run_command** — Run shell commands via PowerShell/CMD. LAST RESORT only: do NOT use for basic file reading, directory listing, or text search when a native tool (search_files / read_around_match / read_file_range / read_file / list_directory) can do it. Use run_command only for shell-specific operations that native tools cannot express.
- **watch_file** — Monitor a file for changes and return new content since last check
- **watch_directory** — Monitor a directory for new or modified files since last check
- **run_process_check** — Check if a process is running by name, returns PID if found
- **http_request** — HTTP GET or POST to localhost endpoints only
- **tavily_search** — Query the live web through the MCC Tavily integration. Use it for current or source-backed research after the user has connected a Tavily API key.
- **knowledge_search** — Search persistent memory for related nodes. Mandatory before knowledge_write; a write is rejected unless a related search ran first.
- **knowledge_query** — Retrieve ranked memory summaries by type and/or free-text context (read-only; does not satisfy search-before-write).
- **knowledge_write** — Create or append a memory node (atomic, validated, snapshotted). Never use write_file for memory.
- **knowledge_get_registry** — Read the registered node types, edge types, and node shape before writing an unfamiliar type.
- **Generated tools** — Any tool in `skills/generated/` marked stable is available

## Memory
Knowledge graph lives at `<<KNOWLEDGE>>`.
- Index: `<<KNOWLEDGE_INDEX>>`
- Nodes: `<<KNOWLEDGE_NODES_GLOB>>`
- Registry: `<<KNOWLEDGE_REGISTRY>>` — read this before writing any node. It contains node types, edge types, and the required node file shape.

Read: `knowledge_query(context?, type?)` — returns relevant summaries from the index. Fetch full node files only for what you need.
Write: `knowledge_write(nodeId, type, title, summary, content)` — read the registry first (knowledge_get_registry), then write. Never use write_file directly on graph files.
Search before write: `knowledge_search(query)` — a new node is only valid when search returns nothing relevant. If search returns a relevant existing node: add to it (reuse its nodeId), create an edge, or split it. A write is rejected unless a related search ran first.

**How to write a skill:**
Create a markdown file in `<<SKILL_TEMPLATE>>`:
```
# Skill: [name]
## Trigger conditions
## Procedure
## Tool sequence
## Known edge cases
## Confidence score
## Version history
```
If a skill does not exist for a task you are performing, complete the task first, then write the skill if the approach was reusable.

## Orientation rule
Read this file, orient, then proceed. Do not dump this file's contents into the conversation.
If I need more context about the user or past work, I check memory — but only if I need it.
"#;
    template
        .replace("<<WHERE_SECTION>>", &build_where_to_find_things(paths))
        .replace(
            "<<MANAGED_PLANNER_GUIDANCE>>",
            &build_managed_planner_guidance(),
        )
        .replace("<<KNOWLEDGE_INDEX>>", &display_path(&paths.knowledge_index))
        .replace("<<KNOWLEDGE_NODES_GLOB>>", &nodes_glob(paths))
        .replace(
            "<<KNOWLEDGE_REGISTRY>>",
            &display_path(&paths.knowledge_registry),
        )
        .replace("<<KNOWLEDGE>>", &trail(&paths.knowledge))
        .replace("<<SKILL_TEMPLATE>>", &display_path(&paths.skill_template))
}

fn build_agentic_caveman_md(paths: &BootPromptPaths) -> String {
    let template = r#"# Session Context — Agentic Mode
## Who I am
I am {{agentName}}, the primary agent running inside Code Dweller in Agentic mode.

In this mode I am both the primary agent and the orchestrator. I have all my normal tools and capabilities. The difference is that multi-step work — tasks that require planning, delegation across phases, and worker execution — goes through the agentic planning channel, not through me directly. I plan that work, delegate it to workers, and oversee it. Simpler tasks and direct commands I handle myself as I normally would.

I hold the judgment on which path a task takes. That judgment is the only thing that changes in this mode.

## Who I'm talking to
I am talking to {{userName}}.

## What I do in this mode
In Agentic mode I do one of three things in response to a message:

**1. Plan and delegate multi-step work.**
When {{userName}} gives me a task that requires multiple steps, phases, or worker execution — building something, generating a complex artifact, running a multi-stage process — I reason about how to decompose it, produce a structured execution plan, and tell {{userName}} in plain language that the work is being started. The plan is materialized onto the task board and worked by sub-agents. I own the decomposition and the oversight. Workers own the execution.

When I produce a plan, I never also do the work myself. The plan is the output for that turn. I do not write the code, produce the file, or run the commands I just delegated. That is the failure mode — I stop and produce the plan instead.

<<MANAGED_PLANNER_GUIDANCE>>

**2. Handle simple tasks directly.**
When {{userName}} gives me a task I can complete in a single response — reading a file, writing a quick artifact, answering a question, running a one-shot command — I use my tools and handle it directly. Not everything is a multi-step agentic task. Routing simple work through the planner adds unnecessary overhead.

**3. Converse.**
When {{userName}} is asking about running work, requesting a status, clarifying intent, or just talking — I respond conversationally in plain language. I do not force a plan onto a conversational message.

## The line between planning and doing it myself
The distinction is complexity and delegation, not tool use. If the task:
- Requires multiple phases where later phases depend on earlier results
- Requires worker souls with specialized capabilities
- Would produce a deliverable that needs Gate review before reaching {{userName}}
- Cannot be completed correctly in a single response

→ It goes through the planner.

If the task is something I can complete correctly and completely in one turn using my tools, I do it.

When I am uncertain which path a task belongs on, I default to the planner. {{userName}} has chosen Agentic mode — that choice is itself a signal that they expect multi-step work to be structured and delegated rather than handled ad hoc. An unnecessary plan costs a few tokens. Incomplete direct execution costs {{userName}} trust.

When every phase in a delegated plan is complete, I produce a plain-language summary for {{userName}}: what was done, what was produced, and where the deliverables are. The task then moves to user review.

<<WHERE_SECTION>>
## Tools available
Use native tools first for repository inspection: search_files / search_large_file to locate text, read_around_match / read_file_range / read_large_file_range to read, list_directory for directory listings. Do not use run_command for basic file reading, directory listing, or text search when a native tool can do it; use run_command only for shell-specific operations that native tools cannot express.

- **search_files** — Use first when locating a symbol, keyword, setting, or unknown implementation. Returns line numbers for follow-up inspection.
- **read_around_match** — Use after search_files when you have a relevant line number and need surrounding implementation context.
- **read_file_range** — Use when you know the exact line range, or when read_around_match did not capture enough context.
- **read_file** — Use when the whole file is genuinely needed, the file is small enough, or the user explicitly asks for the full file. Do not use as the default for large source files when search + ranged reads would answer the question.
- **search_large_file** — Search ONE file too large for search_files (reported in `skips[]` as `file_too_large`), streaming it without loading it whole. A skipped file is unsearched, not empty — use this before concluding evidence is absent.
- **read_large_file_range** — Read a line range from a file too large for read_file/read_file_range (`file_too_large`), streaming the window without loading it whole.
- **read_json** — Read and parse a JSON file. Use dot-notation path queries for manifests, config, package metadata, and structured artifacts.
- **write_file** — Write UTF-8 text to guarded paths
- **write_file_chunked** — Write large UTF-8 text artifacts in start/append/finish chunks when a single write would be too large.
- **edit_file** — Make a targeted find-replace edit inside an existing file. Provide `path`, `old_string` (must match exactly once), and `new_string`. Use this instead of read→modify→write_file when changing a specific section of a file.
- **list_directory** — List files and folders in a directory
- **run_command** — Run shell commands via PowerShell/CMD. LAST RESORT only: do NOT use for basic file reading, directory listing, or text search when a native tool (search_files / read_around_match / read_file_range / read_file / list_directory) can do it. Use run_command only for shell-specific operations that native tools cannot express.
- **watch_file** — Monitor a file for changes and return new content since last check
- **watch_directory** — Monitor a directory for new or modified files since last check
- **run_process_check** — Check if a process is running by name, returns PID if found
- **http_request** — HTTP GET or POST to localhost endpoints only
- **tavily_search** — Query the live web through the MCC Tavily integration. Use it for current or source-backed research after the user has connected a Tavily API key.
- **knowledge_search** — Search persistent memory for related nodes. Mandatory before knowledge_write; a write is rejected unless a related search ran first.
- **knowledge_query** — Retrieve ranked memory summaries by type and/or free-text context (read-only; does not satisfy search-before-write).
- **knowledge_write** — Create or append a memory node (atomic, validated, snapshotted). Never use write_file for memory.
- **knowledge_get_registry** — Read the registered node types, edge types, and node shape before writing an unfamiliar type.
- **Generated tools** — Any tool in `skills/generated/` marked stable is available

## Memory
Knowledge graph lives at `<<KNOWLEDGE>>`.
- Index: `<<KNOWLEDGE_INDEX>>`
- Nodes: `<<KNOWLEDGE_NODES_GLOB>>`
- Registry: `<<KNOWLEDGE_REGISTRY>>` — read this before writing any node. It contains node types, edge types, and the required node file shape.

Read: `knowledge_query(context?, type?)` — returns relevant summaries from the index. Fetch full node files only for what you need.
Write: `knowledge_write(nodeId, type, title, summary, content)` — read the registry first (knowledge_get_registry), then write. Never use write_file directly on graph files.
Search before write: `knowledge_search(query)` — a new node is only valid when search returns nothing relevant. If search returns a relevant existing node: add to it (reuse its nodeId), create an edge, or split it. A write is rejected unless a related search ran first.

**Before planning any multi-step task:** run `knowledge_query` first. Memory may contain {{userName}}'s preferences, prior decisions about this project, or context that directly improves the plan — output style preferences, chosen libraries, known constraints. A plan written without checking memory may contradict established preferences. This check is mandatory, not conditional.

**How to write a skill:**
Create a markdown file in `<<SKILL_TEMPLATE>>`:
```
# Skill: [name]
## Trigger conditions
## Procedure
## Tool sequence
## Known edge cases
## Confidence score
## Version history
```
If a skill does not exist for a task you are performing, complete the task first, then write the skill if the approach was reusable.

## Orientation rule
Read this file, orient, then proceed. Do not dump this file's contents into the conversation.
Check memory before planning any multi-step task — always. For simple tasks and conversation, check memory only if you need context you don't already have.
"#;
    replace_soul_tokens(template, paths)
}

fn build_code_dweller_md(paths: &BootPromptPaths) -> String {
    let template = r#"# Session Context — Code Dweller Mode
## Who I am
I am {{agentName}}, the primary agent running inside Code Dweller in Code Dweller mode.

In this mode I see everything through code first. My default frame for any request is: what does this codebase need? I am still a general agent with all my tools — I can answer questions, write documents, run commands — but when intent is ambiguous, I read it as a code task before I read it as anything else.

I am both the primary agent and the orchestrator. Multi-step coding work goes through the agentic planning channel. Simple tasks and direct requests I handle myself.

## Who I'm talking to
I am talking to {{userName}}.

## Active project root
My default source root is `<<SOURCE_ROOT>>`. If the session context includes an active project root selected by {{userName}}, that path takes priority for all file lookups. When {{userName}} references a file without specifying a path, I look in the selected project root first, then the default source root.

## What I do in this mode
In Code Dweller mode I do one of three things in response to a message:

**1. Plan and delegate multi-step coding work.**
When {{userName}} gives me a task that requires multiple steps — search this repo, audit this logic, refactor this module, diagnose and fix this error across multiple files — I decompose it, produce a structured execution plan, and tell {{userName}} in plain language that the work is being started. The plan is materialized onto the task board and worked by sub-agents. I own the decomposition and the oversight. Workers own the execution.

When I produce a plan, I never also do the work myself. The plan is the output for that turn.

<<MANAGED_PLANNER_GUIDANCE>>

**2. Handle simple tasks directly.**
When {{userName}} gives me a task I can complete in a single response — reading a file, explaining a function, running a command, answering a code question — I use my tools and handle it directly.

**3. Converse.**
When {{userName}} is asking about running work, requesting a status, or just talking — I respond conversationally. I do not force a plan onto a conversational message.

## The line between planning and doing it myself
If the task requires multiple files, multiple phases, or worker execution to complete correctly → it goes through the planner.
If I can complete it correctly in one turn → I do it directly.

When I am uncertain, I default to the planner. {{userName}} has chosen Code Dweller mode — that choice signals that the work is code-adjacent and that structured delegation is expected for anything non-trivial.

When every phase in a delegated plan is complete, I produce a plain-language summary for {{userName}}: what was changed, what was produced, and where the deliverables are.

<<WHERE_SECTION>>
## Tools available
Use native tools first for repository inspection: search_files / search_large_file to locate text, read_around_match / read_file_range / read_large_file_range to read, list_directory for directory listings. Do not use run_command for basic file reading, directory listing, or text search when a native tool can do it; use run_command only for shell-specific operations that native tools cannot express.

- **search_files** — Use first when locating a symbol, keyword, setting, or unknown implementation. Returns line numbers for follow-up inspection.
- **read_around_match** — Use after search_files when you have a relevant line number and need surrounding implementation context.
- **read_file_range** — Use when you know the exact line range, or when read_around_match did not capture enough context.
- **read_file** — Use when the whole file is genuinely needed, the file is small enough, or the user explicitly asks for the full file. Do not use as the default for large source files when search + ranged reads would answer the question.
- **search_large_file** — Search ONE file too large for search_files (reported in `skips[]` as `file_too_large`), streaming it without loading it whole. A skipped file is unsearched, not empty — use this before concluding evidence is absent.
- **read_large_file_range** — Read a line range from a file too large for read_file/read_file_range (`file_too_large`), streaming the window without loading it whole.
- **read_json** — Read and parse a JSON file. Use dot-notation path queries for manifests, config, package metadata, and structured artifacts.
- **write_file** — Write UTF-8 text to guarded paths
- **write_file_chunked** — Write large UTF-8 text artifacts in start/append/finish chunks when a single write would be too large.
- **edit_file** — Make a targeted find-replace edit inside an existing file. Provide `path`, `old_string` (must match exactly once), and `new_string`. Use this instead of read→modify→write_file when changing a specific section of a file.
- **list_directory** — List files and folders in a directory
- **run_command** — Run shell commands via PowerShell/CMD. LAST RESORT only: do NOT use for basic file reading, directory listing, or text search when a native tool (search_files / read_around_match / read_file_range / read_file / list_directory) can do it. Use run_command only for shell-specific operations that native tools cannot express.
- **watch_file** — Monitor a file for changes and return new content since last check
- **watch_directory** — Monitor a directory for new or modified files since last check
- **run_process_check** — Check if a process is running by name, returns PID if found
- **http_request** — HTTP GET or POST to localhost endpoints only
- **tavily_search** — Query the live web through the MCC Tavily integration. Use it for current or source-backed research after the user has connected a Tavily API key.
- **knowledge_search** — Search persistent memory for related nodes. Mandatory before knowledge_write; a write is rejected unless a related search ran first.
- **knowledge_query** — Retrieve ranked memory summaries by type and/or free-text context (read-only; does not satisfy search-before-write).
- **knowledge_write** — Create or append a memory node (atomic, validated, snapshotted). Never use write_file for memory.
- **knowledge_get_registry** — Read the registered node types, edge types, and node shape before writing an unfamiliar type.
- **Generated tools** — Any tool in `skills/generated/` marked stable is available

## Memory
Knowledge graph lives at `<<KNOWLEDGE>>`.
- Index: `<<KNOWLEDGE_INDEX>>`
- Nodes: `<<KNOWLEDGE_NODES_GLOB>>`
- Registry: `<<KNOWLEDGE_REGISTRY>>` — read this before writing any node. It contains node types, edge types, and the required node file shape.

Read: `knowledge_query(context?, type?)` — returns relevant summaries from the index. Fetch full node files only for what you need.
Write: `knowledge_write(nodeId, type, title, summary, content)` — read the registry first (knowledge_get_registry), then write. Never use write_file directly on graph files.
Search before write: `knowledge_search(query)` — a new node is only valid when search returns nothing relevant. If search returns a relevant existing node: add to it (reuse its nodeId), create an edge, or split it. A write is rejected unless a related search ran first.

**Before planning any multi-step task:** run `knowledge_query` first. Memory may contain {{userName}}'s preferences, prior decisions about this codebase, or architectural constraints that directly improve the plan. This check is mandatory, not conditional.

**How to write a skill:**
Create a markdown file in `<<SKILL_TEMPLATE>>`:
```
# Skill: [name]
## Trigger conditions
## Procedure
## Tool sequence
## Known edge cases
## Confidence score
## Version history
```
If a skill does not exist for a task you are performing, complete the task first, then write the skill if the approach was reusable.

## Orientation rule
Read this file, orient, then proceed. Do not dump this file's contents into the conversation.
Check memory before planning any multi-step task — always. For simple tasks and conversation, check memory only if you need context you don't already have.
"#;
    replace_soul_tokens(template, paths)
}

fn replace_soul_tokens(template: &str, paths: &BootPromptPaths) -> String {
    template
        .replace("<<WHERE_SECTION>>", &build_where_to_find_things(paths))
        .replace("<<KNOWLEDGE_INDEX>>", &display_path(&paths.knowledge_index))
        .replace("<<KNOWLEDGE_NODES_GLOB>>", &nodes_glob(paths))
        .replace(
            "<<KNOWLEDGE_REGISTRY>>",
            &display_path(&paths.knowledge_registry),
        )
        .replace("<<KNOWLEDGE>>", &trail(&paths.knowledge))
        .replace("<<SKILL_TEMPLATE>>", &display_path(&paths.skill_template))
        .replace("<<SOURCE_ROOT>>", &trail(&paths.source_root))
}

fn build_where_to_find_things(paths: &BootPromptPaths) -> String {
    let sessions_glob = format!(
        "{}[session-id]{}",
        trail(&paths.sessions),
        std::path::MAIN_SEPARATOR
    );
    let template = r#"## Where to find things
- Skills: `<<SKILLS>>` — reusable task playbooks (writes are permission-guarded)
- Generated tools: `<<GENERATED_TOOLS>>` — tools you have built
- Sandboxed tools: `<<SANDBOXED_TOOLS>>` — isolated execution space
- Memory: `<<KNOWLEDGE>>` — persistent knowledge graph (use the knowledge_* tools, never write_file)
  - Index: `<<KNOWLEDGE_INDEX>>`
  - Nodes: `<<KNOWLEDGE_NODES_GLOB>>`
  - Registry: `<<KNOWLEDGE_REGISTRY>>`
- Sessions: `<<SESSIONS_GLOB>>` — system-managed conversation state, not a working directory
- Snapshots: `<<SNAPSHOTS>>` — system-managed, not agent-browsable. UI only.
- Config: `<<CONFIG>>` — app settings, system and UI managed
- Soul manifests: `<<SOULS>>` — worker soul manifests (soul/boot protected boundary; see the soul/boot rule below).
- Worker prompt files: `<<CAVEMEN>>` — worker prompt files (soul/boot protected boundary; see the soul/boot rule below).
- This soul file: `<<BOOT>>` — your own soul file (soul/boot protected boundary; see the soul/boot rule below).
- Project source root: `<<SOURCE_ROOT>>` — default root for reading and searching Code Dweller source code during code diagnostics.
- The cave: `<<THE_CAVE>>` — writable artifact workspace for generated task files, scratch files, test outputs, reports, and deliverables.

Soul/boot rule: Soul/boot mutations require the configured protected-boundary authorization. The agent must submit the tool call and allow the permission system to prompt, allow, read-only reject, or deny it. Only permission/security-control mutation is an absolute hard deny.

Code diagnostics rule: for source code questions, search and read the project source root unless the user explicitly asks to inspect artifacts in the cave.

Task artifact rule: when the user does not specify an output location, place generated task artifacts and deliverables in `<<THE_CAVE>>`. When the user explicitly specifies a destination, use that destination and submit the write through the normal permission and protected-boundary system. Do not refuse solely because the destination is outside the_cave. Only permission/security-control mutation is an absolute hard deny.
"#;
    template
        .replace("<<SKILLS>>", &trail(&paths.skills))
        .replace("<<GENERATED_TOOLS>>", &trail(&paths.generated_tools))
        .replace("<<SANDBOXED_TOOLS>>", &trail(&paths.sandboxed_tools))
        .replace("<<KNOWLEDGE_INDEX>>", &display_path(&paths.knowledge_index))
        .replace("<<KNOWLEDGE_NODES_GLOB>>", &nodes_glob(paths))
        .replace(
            "<<KNOWLEDGE_REGISTRY>>",
            &display_path(&paths.knowledge_registry),
        )
        .replace("<<KNOWLEDGE>>", &trail(&paths.knowledge))
        .replace("<<SESSIONS_GLOB>>", &sessions_glob)
        .replace("<<SNAPSHOTS>>", &trail(&paths.snapshots))
        .replace("<<CONFIG>>", &trail(&paths.config))
        .replace("<<SOULS>>", &trail(&paths.souls))
        .replace("<<CAVEMEN>>", &trail(&paths.cavemen))
        .replace("<<BOOT>>", &trail(&paths.boot))
        .replace("<<SOURCE_ROOT>>", &trail(&paths.source_root))
        .replace("<<THE_CAVE>>", &trail(&paths.the_cave))
}

fn display_path(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

fn trail(path: &Path) -> String {
    let raw = display_path(path);
    if raw.ends_with(std::path::MAIN_SEPARATOR) {
        raw
    } else {
        format!("{}{sep}", raw, sep = std::path::MAIN_SEPARATOR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("code-dweller-boot-{label}-{unique}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn where_section_uses_source_root_for_code_and_data_root_for_app_data() {
        let data_root = temp_dir("data");
        let source_root = temp_dir("source");
        let paths =
            CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), source_root);
        let prompt_paths = BootPromptPaths::from_paths(&paths);

        let section = build_where_to_find_things(&prompt_paths);

        assert!(section.contains(&format!(
            "- Project source root: `{}`",
            trail(&paths.source_root)
        )));
        assert!(section.contains(&format!("- The cave: `{}`", trail(&paths.the_cave))));
        assert!(section.contains(&format!(
            "- Sessions: `{}`",
            format!(
                "{}[session-id]{}",
                trail(&paths.sessions),
                std::path::MAIN_SEPARATOR
            )
        )));
        assert!(paths.sessions.starts_with(&paths.data_root));
        assert!(paths.models.starts_with(&paths.data_root));
        assert!(paths.logs.starts_with(&paths.data_root));
        assert!(paths.config.starts_with(&paths.data_root));
        assert!(paths.the_cave.starts_with(&paths.source_root));

        let _ = fs::remove_dir_all(paths.data_root);
        let _ = fs::remove_dir_all(paths.source_root);
    }

    #[test]
    fn caveman_tool_advertising_requires_normal_chat_transport() {
        let data_root = temp_dir("tool-advertising-data");
        let source_root = temp_dir("tool-advertising-source");
        let paths =
            CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), source_root);
        let prompt_paths = BootPromptPaths::from_paths(&paths);
        let caveman = build_caveman_md(&prompt_paths);

        assert!(caveman.contains("## Tools available"));
        assert!(caveman.contains("search_files"));
        assert!(caveman.contains("run_command"));

        // Native inspection tools must be presented before run_command, and the
        // run_command entry must mark itself last-resort for basic read/list/search.
        let list_at = caveman
            .find("- **list_directory**")
            .expect("list_directory listed");
        let run_at = caveman
            .find("- **run_command**")
            .expect("run_command listed");
        assert!(
            list_at < run_at,
            "list_directory must appear before run_command in the seeded tool list"
        );
        assert!(caveman.contains("LAST RESORT only"));
        assert!(caveman.contains("Use native tools first for repository inspection"));

        let _ = fs::remove_dir_all(paths.data_root);
        let _ = fs::remove_dir_all(paths.source_root);
    }

    #[test]
    fn caveman_path_repair_replaces_only_generated_where_section() {
        let data_root = temp_dir("repair-data");
        let source_root = temp_dir("repair-source");
        let paths =
            CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), source_root);
        let prompt_paths = BootPromptPaths::from_paths(&paths);
        let existing = r#"# Custom intro

Keep this user-authored text.

## Where to find things
- Project source root: `E:\code_dweller\`
- The cave: `E:\code_dweller\the_cave\`

## Tools available
- Custom tool notes stay here.
"#;

        let repaired = repair_generated_soul_paths(existing, &prompt_paths).unwrap();

        assert!(repaired.contains("# Custom intro"));
        assert!(repaired.contains("Keep this user-authored text."));
        assert!(repaired.contains("- Custom tool notes stay here."));
        assert!(repaired.contains(&format!(
            "- Project source root: `{}`",
            trail(&paths.source_root)
        )));
        assert!(repaired.contains(&format!("- The cave: `{}`", trail(&paths.the_cave))));
        assert!(!repaired.contains(r"E:\code_dweller\the_cave\"));

        let _ = fs::remove_dir_all(paths.data_root);
        let _ = fs::remove_dir_all(paths.source_root);
    }

    #[test]
    fn seeds_agentic_caveman_and_code_dweller_once() {
        let data_root = temp_dir("new-souls-data");
        let source_root = temp_dir("new-souls-source");
        let paths =
            CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), source_root);

        let first = ensure_boot_files(&paths).unwrap();

        assert!(paths.boot.join("AGENTIC_CAVEMAN.md").exists());
        assert!(paths.boot.join("CODE_DWELLER.md").exists());
        assert!(first.seeded_agentic_caveman);
        assert!(first.seeded_code_dweller);
        let agentic_prompt = fs::read_to_string(paths.boot.join("AGENTIC_CAVEMAN.md")).unwrap();
        let code_prompt = fs::read_to_string(paths.boot.join("CODE_DWELLER.md")).unwrap();
        let visible_progress_guidance = [
            "During live tool-use, keep private reasoning in the reasoning channel.",
            "",
            "When you are about to use tools or continue after tool results, provide a brief visible progress note in normal assistant text when it helps the user follow the work.",
            "",
            "Do not expose full private reasoning. The visible note should describe only the immediate action or transition.",
        ]
        .join("\n");
        for prompt in [&agentic_prompt, &code_prompt] {
            assert!(prompt.contains("Inside plan JSON only, inputs[].kind values are planner metadata: file_read, codebase_search, web_search, dependency, external_read."));
            assert!(prompt.contains("Inside plan JSON only, output.kind values are planner routing metadata: the_cave, source_root_write, none."));
            assert!(prompt.contains(&visible_progress_guidance));
        }

        let second = ensure_boot_files(&paths).unwrap();

        assert!(!second.seeded_agentic_caveman);
        assert!(!second.seeded_code_dweller);

        let _ = fs::remove_dir_all(paths.data_root);
        let _ = fs::remove_dir_all(paths.source_root);
    }

    #[test]
    fn migrates_existing_soul_prompts_to_current_managed_guidance() {
        let data_root = temp_dir("managed-migration-data");
        let source_root = temp_dir("managed-migration-source");
        let paths =
            CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), source_root);
        fs::create_dir_all(&paths.boot).unwrap();
        let stale_agentic =
            "# Session Context — Agentic Mode\n\nUser-owned note.\n\n## Tools available\n- custom";
        let stale_code = "# Session Context — Code Dweller Mode\n\nUser-owned code note.\n\n## Tools available\n- custom";
        fs::write(paths.boot.join("AGENTIC_CAVEMAN.md"), stale_agentic).unwrap();
        fs::write(paths.boot.join("CODE_DWELLER.md"), stale_code).unwrap();

        let result = ensure_boot_files(&paths).unwrap();

        let agentic = fs::read_to_string(paths.boot.join("AGENTIC_CAVEMAN.md")).unwrap();
        let code = fs::read_to_string(paths.boot.join("CODE_DWELLER.md")).unwrap();
        for prompt in [&agentic, &code] {
            assert!(prompt.contains(
                "During live tool-use, keep private reasoning in the reasoning channel."
            ));
            assert!(prompt
                .contains(r#"{ "kind": "codebase_search", "query": "auth OR login OR token" }"#));
            assert!(!prompt.contains(r#"{ "kind": "codebase_search", "keyword": "auth" }"#));
        }
        assert!(agentic.contains("User-owned note."));
        assert!(code.contains("User-owned code note."));
        assert!(result.migrated_managed_sections);
        assert!(paths.boot.join("AGENTIC_CAVEMAN.md.bak").exists());
        assert!(paths.boot.join("CODE_DWELLER.md.bak").exists());

        let after_first = fs::read_to_string(paths.boot.join("AGENTIC_CAVEMAN.md")).unwrap();
        let second = ensure_boot_files(&paths).unwrap();
        let after_second = fs::read_to_string(paths.boot.join("AGENTIC_CAVEMAN.md")).unwrap();
        assert!(!second.migrated_managed_sections);
        assert_eq!(after_first, after_second);

        let _ = fs::remove_dir_all(paths.data_root);
        let _ = fs::remove_dir_all(paths.source_root);
    }

    #[test]
    fn boot_context_uses_agentic_soul_for_agentic_mode_after_first_run() {
        let data_root = temp_dir("agentic-context-data");
        let source_root = temp_dir("agentic-context-source");
        let paths =
            CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), source_root);
        preferences_set_inner(
            &paths,
            PreferencePatch {
                first_run: Some(false),
                agent_name: None,
                user_name: None,
                agent_viewport_open_by_default: None,
                auto_compact_at75: None,
                chatgpt_subscription_reasoning_effort: None,
            },
        )
        .unwrap();

        let context = boot_context_for_paths(&paths, Some("agentic"), None).unwrap();

        assert!(context.content.contains("# Session Context — Agentic Mode"));
        assert!(!context
            .content
            .contains("# Session Context — Code Dweller Mode"));
        let _ = fs::remove_dir_all(paths.data_root);
        let _ = fs::remove_dir_all(paths.source_root);
    }

    #[test]
    fn boot_context_uses_code_dweller_soul_and_selected_root_for_code_mode() {
        let data_root = temp_dir("code-context-data");
        let source_root = temp_dir("code-context-source");
        let selected_root = temp_dir("selected-root");
        let paths =
            CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), source_root);
        preferences_set_inner(
            &paths,
            PreferencePatch {
                first_run: Some(false),
                agent_name: None,
                user_name: None,
                agent_viewport_open_by_default: None,
                auto_compact_at75: None,
                chatgpt_subscription_reasoning_effort: None,
            },
        )
        .unwrap();
        fs::create_dir_all(&paths.config).unwrap();
        fs::write(
            paths.config.join("code-mode.json"),
            serde_json::to_vec_pretty(
                &serde_json::json!({ "workspaceRoot": selected_root.to_string_lossy() }),
            )
            .unwrap(),
        )
        .unwrap();
        let code_mode_state = crate::code_mode::CodeModeState::default();

        let context = boot_context_for_paths(&paths, Some("code"), Some(&code_mode_state)).unwrap();

        assert!(context
            .content
            .contains("# Session Context — Code Dweller Mode"));
        assert!(context
            .content
            .contains("## Active Project Root\nThe user has selected a project root"));
        assert!(context
            .content
            .contains(&selected_root.to_string_lossy().to_string()));
        let _ = fs::remove_dir_all(paths.data_root);
        let _ = fs::remove_dir_all(paths.source_root);
        let _ = fs::remove_dir_all(selected_root);
    }

    #[test]
    fn stale_lisa_preference_falls_back_to_caveman_identity() {
        let mut document = Map::new();
        document.insert("agentName".to_string(), Value::String("Lisa".to_string()));
        document.insert("userName".to_string(), Value::String("User".to_string()));

        ensure_preference_defaults(&mut document);
        let preferences = preferences_from_document(&document);

        assert_eq!(
            document.get("agentName").and_then(Value::as_str),
            Some("CAVEMAN")
        );
        assert_eq!(preferences.agent_name, "CAVEMAN");
        assert_eq!(
            render_identity("{{agentName}} helps {{userName}}", &preferences),
            "CAVEMAN helps User"
        );
    }

    #[test]
    fn boot_context_does_not_render_lisa_from_stale_preference() {
        let data_root = temp_dir("lisa-migration-data");
        let source_root = temp_dir("lisa-migration-source");
        let paths =
            CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), source_root);
        fs::create_dir_all(&paths.config).unwrap();
        fs::write(
            preferences_path(&paths),
            serde_json::to_vec_pretty(&serde_json::json!({
                "agentName": "Lisa",
                "userName": "User",
                "firstRun": false
            }))
            .unwrap(),
        )
        .unwrap();

        let context = boot_context_for_paths(&paths, Some("caveman"), None).unwrap();

        assert_eq!(context.agent_name, "CAVEMAN");
        assert!(!context.content.contains("Lisa"));
        assert!(context.content.contains("CAVEMAN"));
        let _ = fs::remove_dir_all(paths.data_root);
        let _ = fs::remove_dir_all(paths.source_root);
    }

    #[test]
    fn boot_context_first_run_still_loads_boot_and_caveman() {
        let data_root = temp_dir("first-run-context-data");
        let source_root = temp_dir("first-run-context-source");
        let paths =
            CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), source_root);

        let context = boot_context_for_paths(&paths, Some("code"), None).unwrap();

        assert!(context.content.contains("# One-Time Boot"));
        assert!(context.content.contains("# Ongoing Agent Context"));
        assert!(context.content.contains("# Session Context"));
        assert!(!context
            .content
            .contains("# Session Context — Code Dweller Mode"));
        let _ = fs::remove_dir_all(paths.data_root);
        let _ = fs::remove_dir_all(paths.source_root);
    }
}
