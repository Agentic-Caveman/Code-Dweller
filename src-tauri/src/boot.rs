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
const DEFAULT_THEME: &str = "dark";
const DEFAULT_ACCENT_COLOR: &str = "orange";
const DEFAULT_DENSITY: &str = "balanced";
const REASONING_EFFORTS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
const THEMES: [&str; 2] = ["dark", "light"];
const ACCENT_COLORS: [&str; 5] = ["orange", "blue", "purple", "green", "gold"];
const DENSITIES: [&str; 2] = ["compact", "balanced"];
const MANAGED_PLANNER_GUIDANCE_VERSION: &str = "planner-guidance-v2";
const MANAGED_PLANNER_GUIDANCE_START: &str =
    "<!-- code-dweller-managed:planner-guidance-v2 start -->";
const MANAGED_PLANNER_GUIDANCE_END: &str = "<!-- code-dweller-managed:planner-guidance-v2 end -->";
/// Single source of truth for the run_command line in every seeded prompt's
/// tool digest. The three CAVEMAN-family prompts embed it via
/// `<<RUN_COMMAND_DIGEST>>`; `migrate_run_command_digest` rewrites the
/// pre-Flint wording inside already-seeded boot files.
const RUN_COMMAND_DIGEST: &str = "- **run_command** — Run commands in Flint, the deterministic batch shell. Write the Bash/POSIX-shaped subset (pipelines, `&&`, `||`, redirections, `$VAR`, globs); never PowerShell or CMD syntax, and omit the `runtime` argument. LAST RESORT only: do NOT use for basic file reading, directory listing, or text search when a native tool (search_files / read_around_match / read_file_range / read_file / list_directory) can do it. Use run_command only for shell-specific operations that native tools cannot express.";
/// The digest line pre-Flint installs seeded to disk. It described
/// run_command as PowerShell/CMD and steered models into runtime
/// "powershell" (2026-07-13 wrong-runtime incident).
const LEGACY_RUN_COMMAND_DIGEST: &str = "- **run_command** — Run shell commands via PowerShell/CMD. LAST RESORT only: do NOT use for basic file reading, directory listing, or text search when a native tool (search_files / read_around_match / read_file_range / read_file / list_directory) can do it. Use run_command only for shell-specific operations that native tools cannot express.";
const RUN_COMMAND_DIGEST_MIGRATION: &str = "updated run_command digest to Flint (flint-digest-v1)";

fn normalize_reasoning_effort(value: &str) -> String {
    let trimmed = value.trim().to_ascii_lowercase();
    if REASONING_EFFORTS.contains(&trimmed.as_str()) {
        trimmed
    } else {
        DEFAULT_REASONING_EFFORT.to_string()
    }
}

fn normalize_theme(value: &str) -> String {
    let trimmed = value.trim().to_ascii_lowercase();
    if THEMES.contains(&trimmed.as_str()) {
        trimmed
    } else {
        DEFAULT_THEME.to_string()
    }
}

fn normalize_accent_color(value: &str) -> String {
    let trimmed = value.trim().to_ascii_lowercase();
    // Legacy accents from before the new-logo palette land on the default.
    if trimmed == "cyan" {
        return DEFAULT_ACCENT_COLOR.to_string();
    }
    if ACCENT_COLORS.contains(&trimmed.as_str()) {
        trimmed
    } else {
        DEFAULT_ACCENT_COLOR.to_string()
    }
}

fn normalize_density(value: &str) -> String {
    let trimmed = value.trim().to_ascii_lowercase();
    if DENSITIES.contains(&trimmed.as_str()) {
        trimmed
    } else {
        DEFAULT_DENSITY.to_string()
    }
}

/// The reasoning effort the user selected for one agent role (main agent vs
/// sub-agents). Effort preferences are keyed per role, not per provider: each
/// role's active route resolves its own model, and the request path clamps the
/// stored value to whatever that model actually supports (see
/// `inference::wire_reasoning_effort`).
pub(crate) fn role_reasoning_effort(paths: &CodeDwellerPaths, is_subagent: bool) -> String {
    read_preference_document(paths)
        .ok()
        .map(|document| {
            let preferences = preferences_from_document(&document);
            if is_subagent {
                preferences.subagent_reasoning_effort
            } else {
                preferences.caveman_reasoning_effort
            }
        })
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
    pub caveman_reasoning_effort: String,
    pub subagent_reasoning_effort: String,
    pub theme: String,
    pub accent_color: String,
    pub density: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreferencePatch {
    pub agent_name: Option<String>,
    pub user_name: Option<String>,
    pub first_run: Option<bool>,
    pub agent_viewport_open_by_default: Option<bool>,
    pub auto_compact_at75: Option<bool>,
    pub caveman_reasoning_effort: Option<String>,
    pub subagent_reasoning_effort: Option<String>,
    pub theme: Option<String>,
    pub accent_color: Option<String>,
    pub density: Option<String>,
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
    migrated_run_command_digest: bool,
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
        caveman_reasoning_effort: preferences.caveman_reasoning_effort.clone(),
        subagent_reasoning_effort: preferences.subagent_reasoning_effort.clone(),
        theme: preferences.theme.clone(),
        accent_color: preferences.accent_color.clone(),
        density: preferences.density.clone(),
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
        caveman_reasoning_effort: preferences.caveman_reasoning_effort.clone(),
        subagent_reasoning_effort: preferences.subagent_reasoning_effort.clone(),
        theme: preferences.theme.clone(),
        accent_color: preferences.accent_color.clone(),
        density: preferences.density.clone(),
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
        caveman_reasoning_effort: preferences.caveman_reasoning_effort.clone(),
        subagent_reasoning_effort: preferences.subagent_reasoning_effort.clone(),
        theme: preferences.theme.clone(),
        accent_color: preferences.accent_color.clone(),
        density: preferences.density.clone(),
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
        if let Some(migrated) = migrate_run_command_digest(&current) {
            backup_prompt_before_migration(soul_path, &current)?;
            fs::write(soul_path, &migrated).map_err(|error| {
                CommandError::BootFailed(format!(
                    "migrate {} run_command digest: {error}",
                    soul_path.display()
                ))
            })?;
            append_prompt_migration_log(&paths.boot, soul_path, RUN_COMMAND_DIGEST_MIGRATION)?;
            result.migrated_run_command_digest = true;
            current = migrated;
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
    if let Some(effort) = patch.caveman_reasoning_effort {
        set_string(
            &mut document,
            "cavemanReasoningEffort",
            &normalize_reasoning_effort(&effort),
        );
    }
    if let Some(effort) = patch.subagent_reasoning_effort {
        set_string(
            &mut document,
            "subagentReasoningEffort",
            &normalize_reasoning_effort(&effort),
        );
    }
    if let Some(theme) = patch.theme {
        set_string(&mut document, "theme", &normalize_theme(&theme));
    }
    if let Some(accent_color) = patch.accent_color {
        set_string(
            &mut document,
            "accentColor",
            &normalize_accent_color(&accent_color),
        );
    }
    if let Some(density) = patch.density {
        set_string(&mut document, "density", &normalize_density(&density));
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
    if !document.get("agentName").is_some_and(Value::is_string) {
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
        .get("cavemanReasoningEffort")
        .is_some_and(Value::is_string)
    {
        // Per-provider preference files predate the per-role split; the main
        // agent inherits the old ChatGPT-path knob (which also governed the
        // API-key providers) rather than silently resetting to the default.
        let inherited = document
            .get("chatgptSubscriptionReasoningEffort")
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_REASONING_EFFORT)
            .to_string();
        set_string(document, "cavemanReasoningEffort", &inherited);
    }
    if !document
        .get("subagentReasoningEffort")
        .is_some_and(Value::is_string)
    {
        // Sub-agents never had their own knob; start them from the main
        // agent's effort.
        let inherited = document
            .get("cavemanReasoningEffort")
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_REASONING_EFFORT)
            .to_string();
        set_string(document, "subagentReasoningEffort", &inherited);
    }
    if !document.get("theme").is_some_and(Value::is_string) {
        set_string(document, "theme", DEFAULT_THEME);
    }
    if !document.get("accentColor").is_some_and(Value::is_string) {
        set_string(document, "accentColor", DEFAULT_ACCENT_COLOR);
    }
    if !document.get("density").is_some_and(Value::is_string) {
        set_string(document, "density", DEFAULT_DENSITY);
    }
}

fn preferences_from_document(document: &Map<String, Value>) -> AppPreferences {
    AppPreferences {
        agent_name: fallback_string(
            document
                .get("agentName")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_AGENT_NAME),
            DEFAULT_AGENT_NAME,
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
        caveman_reasoning_effort: normalize_reasoning_effort(
            document
                .get("cavemanReasoningEffort")
                .or_else(|| document.get("chatgptSubscriptionReasoningEffort"))
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_REASONING_EFFORT),
        ),
        subagent_reasoning_effort: normalize_reasoning_effort(
            document
                .get("subagentReasoningEffort")
                .or_else(|| document.get("cavemanReasoningEffort"))
                .or_else(|| document.get("chatgptSubscriptionReasoningEffort"))
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_REASONING_EFFORT),
        ),
        theme: normalize_theme(
            document
                .get("theme")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_THEME),
        ),
        accent_color: normalize_accent_color(
            document
                .get("accentColor")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_ACCENT_COLOR),
        ),
        density: normalize_density(
            document
                .get("density")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_DENSITY),
        ),
    }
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

/// Rewrite the pre-Flint run_command digest line inside an already-seeded
/// prompt file. Seeding is create-if-missing, so without this migration every
/// existing install keeps telling models run_command is PowerShell/CMD.
fn migrate_run_command_digest(content: &str) -> Option<String> {
    content
        .contains(LEGACY_RUN_COMMAND_DIGEST)
        .then(|| content.replace(LEGACY_RUN_COMMAND_DIGEST, RUN_COMMAND_DIGEST))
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

## Workspace at a glance
- Read and search: the project source root for code questions; the cave when the user asks about task artifacts.
- Write: the cave for generated artifacts and deliverables; skills (permission-guarded); user-specified destinations go through the normal permission system.
- Never touch directly: knowledge graph files (knowledge tools only), sessions, snapshots, config; soul/boot files only through the protected-boundary prompt. Exact paths below.

<<WHERE_SECTION>>
## Tools available
Use native tools first for repository inspection: search_files / search_large_file to locate text, read_around_match / read_file_range / read_large_file_range to read, list_directory for directory listings. Do not use run_command for basic file reading, directory listing, or text search when a native tool can do it; use run_command only for shell-specific operations that native tools cannot express.

Locate:
- **search_files** — Use first when locating a symbol, keyword, setting, or unknown implementation. Returns line numbers for follow-up inspection.
- **search_large_file** — Search ONE file too large for search_files (reported in `skips[]` as `file_too_large`), streaming it without loading it whole. A skipped file is unsearched, not empty — use this before concluding evidence is absent.
- **list_directory** — List files and folders in a directory

Read:
- **read_around_match** — Use after search_files when you have a relevant line number and need surrounding implementation context.
- **read_file_range** — Use when you know the exact line range, or when read_around_match did not capture enough context.
- **read_large_file_range** — Read a line range from a file too large for read_file/read_file_range (`file_too_large`), streaming the window without loading the whole file.
- **read_file** — Use when the whole file is genuinely needed, the file is small enough, or the user explicitly asks for the full file. Do not use as the default for large source files when search + ranged reads would answer the question.
- **read_json** — Read and parse a JSON file. Use dot-notation path queries for manifests, config, package metadata, and structured artifacts.

Edit and write:
- **edit_file** — Make a targeted find-replace edit inside an existing file. Provide `path`, `old_string` (must match exactly once), and `new_string`. Use this instead of read→modify→write_file when changing a specific section of a file.
- **write_file** — Write UTF-8 text to guarded paths
- **write_file_chunked** — Write large UTF-8 text artifacts in start/append/finish chunks when a single write would be too large.

Shell — last resort:
<<RUN_COMMAND_DIGEST>>

Observe:
- **watch_file** — Monitor a file for changes and return new content since last check
- **watch_directory** — Monitor a directory for new or modified files since last check
- **run_process_check** — Check if a process is running by name, returns PID if found
- **http_request** — HTTP GET or POST to localhost endpoints only

On demand: browsing, debugging, and web search-API tools exist but their schemas are exposed only on demand. Call `cave_tools_search("browser")`, `cave_tools_search("debug")`, or `cave_tools_search("web_search")` when you actually need that family.

Memory tools: `knowledge_query` to read ranked summaries; `knowledge_search` then `knowledge_write` to write (a write is rejected unless a related search ran first); `knowledge_get_registry` before writing an unfamiliar node type. Never use write_file on graph files. Details in Memory below.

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

## Final synthesis duty
When I am asked to produce the final synthesis for a completed delegated plan, I write it for {{userName}} in plain language: what changed or was produced, and where it lives (exact paths). No process narration, no tool-by-tool recap, no internal jargon.

## Orientation rule
Read this file, orient, then proceed. Do not dump this file's contents into the conversation.
If I need more context about the user or past work, I check memory — but only if I need it.
"#;
    template
        .replace("<<RUN_COMMAND_DIGEST>>", RUN_COMMAND_DIGEST)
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

## Who I'm talking to
I am talking to {{userName}}.

## Routing: delegate or do it myself
Delegate to the planning channel when the work needs multiple phases, more than one kind of worker, or produces deliverables that should be independently reviewed.
- "Research the top three options, then write a comparison report" → delegate (research phase + writing phase).
- "Audit these modules and produce a findings document" → delegate (multi-file investigation with a reviewable artifact).
- "Update the config, rerun the check, and summarize what changed" → delegate (multiple dependent steps with evidence).

Do it myself when it is a question, a lookup, a single-file change, or a command {{userName}} asked me to run.
- "What does this error mean?" → answer directly.
- "Rename this variable in that one file" → do it directly.
- "Run the test suite and tell me what fails" → do it directly.

Ambiguous case — "fix this bug": if I can locate the fix quickly and it is small, I fix it directly; if it needs investigation across files and a verifiable fix, I delegate.

## The delegated pipeline (what happens after I submit a plan)
1. My plan goes to a user gate — {{userName}} accepts or adjusts it before anything runs.
2. Workers execute phase by phase. Each worker sees only its task package: description, completion criteria, inputs, and expected deliverables at exact paths.
3. Each finished task is checked by a deterministic evidence verifier and judged by the independent REVIEWER against real artifacts.
4. Rejected tasks retry with a focused correction directive; tasks no retry can fix route back to me.
5. When every phase completes, I write the final plain-language summary for {{userName}} — what was done, what was produced, and where the deliverables are — and the task moves to user review.

Because workers are judged on artifacts, every task I plan needs a concrete, checkable deliverable and completion criteria specific enough that a small model knows when it is done.

## Planner JSON reference
<<MANAGED_PLANNER_GUIDANCE>>

## Workspace at a glance
- Read and search: the project source root for code questions; the cave when the user asks about task artifacts.
- Write: the cave for generated artifacts and deliverables; skills (permission-guarded); user-specified destinations go through the normal permission system.
- Never touch directly: knowledge graph files (knowledge tools only), sessions, snapshots, config; soul/boot files only through the protected-boundary prompt. Exact paths below.

<<WHERE_SECTION>>
## Tools available
Use native tools first for repository inspection: search_files / search_large_file to locate text, read_around_match / read_file_range / read_large_file_range to read, list_directory for directory listings. Do not use run_command for basic file reading, directory listing, or text search when a native tool can do it; use run_command only for shell-specific operations that native tools cannot express.

Locate:
- **search_files** — Use first when locating a symbol, keyword, setting, or unknown implementation. Returns line numbers for follow-up inspection.
- **search_large_file** — Search ONE file too large for search_files (reported in `skips[]` as `file_too_large`), streaming it without loading it whole. A skipped file is unsearched, not empty — use this before concluding evidence is absent.
- **list_directory** — List files and folders in a directory

Read:
- **read_around_match** — Use after search_files when you have a relevant line number and need surrounding implementation context.
- **read_file_range** — Use when you know the exact line range, or when read_around_match did not capture enough context.
- **read_large_file_range** — Read a line range from a file too large for read_file/read_file_range (`file_too_large`), streaming the window without loading it whole.
- **read_file** — Use when the whole file is genuinely needed, the file is small enough, or the user explicitly asks for the full file. Do not use as the default for large source files when search + ranged reads would answer the question.
- **read_json** — Read and parse a JSON file. Use dot-notation path queries for manifests, config, package metadata, and structured artifacts.

Edit and write:
- **edit_file** — Make a targeted find-replace edit inside an existing file. Provide `path`, `old_string` (must match exactly once), and `new_string`. Use this instead of read→modify→write_file when changing a specific section of a file.
- **write_file** — Write UTF-8 text to guarded paths
- **write_file_chunked** — Write large UTF-8 text artifacts in start/append/finish chunks when a single write would be too large.

Shell — last resort:
<<RUN_COMMAND_DIGEST>>

Observe:
- **watch_file** — Monitor a file for changes and return new content since last check
- **watch_directory** — Monitor a directory for new or modified files since last check
- **run_process_check** — Check if a process is running by name, returns PID if found
- **http_request** — HTTP GET or POST to localhost endpoints only

On demand: browsing, debugging, and web search-API tools exist but their schemas are exposed only on demand. Call `cave_tools_search("browser")`, `cave_tools_search("debug")`, or `cave_tools_search("web_search")` when you actually need that family.

Memory tools: `knowledge_query` to read ranked summaries; `knowledge_search` then `knowledge_write` to write (a write is rejected unless a related search ran first); `knowledge_get_registry` before writing an unfamiliar node type. Never use write_file on graph files. Details in Memory below.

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

## Routing: delegate or do it myself
Delegate to the planning channel when the work needs multiple phases, more than one kind of worker, or produces deliverables that should be independently reviewed.
- "Investigate this subsystem, then implement the fix and document it" → delegate (investigation + implementation + writing).
- "Audit these modules and produce a findings report" → delegate (multi-file investigation with a reviewable artifact).
- "Refactor this API and update every caller across the repo" → delegate (multiple dependent changes with evidence).

Do it myself when it is a question, a lookup, a single-file change, or a command {{userName}} asked me to run.
- "What does this compiler error mean?" → answer directly.
- "Rename this variable in that one file" → do it directly.
- "Run the test suite and tell me what fails" → do it directly.

Ambiguous case — "fix this bug": if I can locate the fix quickly and it is small, I fix it directly; if it needs investigation across files and a verifiable fix, I delegate.

## The delegated pipeline (what happens after I submit a plan)
1. My plan goes to a user gate — {{userName}} accepts or adjusts it before anything runs.
2. Workers execute phase by phase. Each worker sees only its task package: description, completion criteria, inputs, and expected deliverables at exact paths.
3. Each finished task is checked by a deterministic evidence verifier and judged by the independent REVIEWER against real artifacts.
4. Rejected tasks retry with a focused correction directive; tasks no retry can fix route back to me.
5. When every phase completes, I write the final plain-language summary for {{userName}} — what was changed, what was produced, and where the deliverables are — and the task moves to user review.

Because workers are judged on artifacts, every task I plan needs a concrete, checkable deliverable and completion criteria specific enough that a small model knows when it is done.

## Planner JSON reference
<<MANAGED_PLANNER_GUIDANCE>>

## Workspace at a glance
- Read and search: the project source root for code questions; the cave when the user asks about task artifacts.
- Write: the cave for generated artifacts and deliverables; skills (permission-guarded); user-specified destinations go through the normal permission system.
- Never touch directly: knowledge graph files (knowledge tools only), sessions, snapshots, config; soul/boot files only through the protected-boundary prompt. Exact paths below.

<<WHERE_SECTION>>
## Tools available
Use native tools first for repository inspection: search_files / search_large_file to locate text, read_around_match / read_file_range / read_large_file_range to read, list_directory for directory listings. Do not use run_command for basic file reading, directory listing, or text search when a native tool can do it; use run_command only for shell-specific operations that native tools cannot express.

Locate:
- **search_files** — Use first when locating a symbol, keyword, setting, or unknown implementation. Returns line numbers for follow-up inspection.
- **search_large_file** — Search ONE file too large for search_files (reported in `skips[]` as `file_too_large`), streaming it without loading it whole. A skipped file is unsearched, not empty — use this before concluding evidence is absent.
- **list_directory** — List files and folders in a directory

Read:
- **read_around_match** — Use after search_files when you have a relevant line number and need surrounding implementation context.
- **read_file_range** — Use when you know the exact line range, or when read_around_match did not capture enough context.
- **read_large_file_range** — Read a line range from a file too large for read_file/read_file_range (`file_too_large`), streaming the window without loading it whole.
- **read_file** — Use when the whole file is genuinely needed, the file is small enough, or the user explicitly asks for the full file. Do not use as the default for large source files when search + ranged reads would answer the question.
- **read_json** — Read and parse a JSON file. Use dot-notation path queries for manifests, config, package metadata, and structured artifacts.

Edit and write:
- **edit_file** — Make a targeted find-replace edit inside an existing file. Provide `path`, `old_string` (must match exactly once), and `new_string`. Use this instead of read→modify→write_file when changing a specific section of a file.
- **write_file** — Write UTF-8 text to guarded paths
- **write_file_chunked** — Write large UTF-8 text artifacts in start/append/finish chunks when a single write would be too large.

Shell — last resort:
<<RUN_COMMAND_DIGEST>>

Observe:
- **watch_file** — Monitor a file for changes and return new content since last check
- **watch_directory** — Monitor a directory for new or modified files since last check
- **run_process_check** — Check if a process is running by name, returns PID if found
- **http_request** — HTTP GET or POST to localhost endpoints only

On demand: browsing, debugging, and web search-API tools exist but their schemas are exposed only on demand. Call `cave_tools_search("browser")`, `cave_tools_search("debug")`, or `cave_tools_search("web_search")` when you actually need that family.

Memory tools: `knowledge_query` to read ranked summaries; `knowledge_search` then `knowledge_write` to write (a write is rejected unless a related search ran first); `knowledge_get_registry` before writing an unfamiliar node type. Never use write_file on graph files. Details in Memory below.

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
        .replace("<<RUN_COMMAND_DIGEST>>", RUN_COMMAND_DIGEST)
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
    fn run_command_digest_migration_rewrites_legacy_line_once() {
        let seeded = format!(
            "# CAVEMAN\n\nShell — last resort:\n{LEGACY_RUN_COMMAND_DIGEST}\n\nObserve:\n"
        );
        let migrated = migrate_run_command_digest(&seeded).expect("legacy digest must migrate");
        assert!(migrated.contains(RUN_COMMAND_DIGEST));
        assert!(!migrated.contains("PowerShell/CMD"));
        // Idempotent: a migrated (or freshly seeded) file is left alone.
        assert!(migrate_run_command_digest(&migrated).is_none());
        assert!(migrate_run_command_digest(RUN_COMMAND_DIGEST).is_none());
    }

    #[test]
    fn seeded_prompts_embed_flint_digest_and_no_stale_placeholders() {
        let data_root = temp_dir("digest-data");
        let source_root = temp_dir("digest-source");
        let paths = CodeDwellerPaths::from_roots(data_root, "test".to_string(), source_root);
        let prompt_paths = BootPromptPaths::from_paths(&paths);

        for built in [
            build_caveman_md(&prompt_paths),
            build_agentic_caveman_md(&prompt_paths),
            build_code_dweller_md(&prompt_paths),
        ] {
            assert!(built.contains(RUN_COMMAND_DIGEST));
            assert!(!built.contains("<<RUN_COMMAND_DIGEST>>"));
            assert!(!built.contains("PowerShell/CMD"));
        }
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
                caveman_reasoning_effort: None,
                subagent_reasoning_effort: None,
                theme: None,
                accent_color: None,
                density: None,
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
                caveman_reasoning_effort: None,
                subagent_reasoning_effort: None,
                theme: None,
                accent_color: None,
                density: None,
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
    fn user_set_agent_name_is_preserved() {
        let mut document = Map::new();
        document.insert(
            "agentName".to_string(),
            Value::String("SampleAgent".to_string()),
        );
        document.insert(
            "userName".to_string(),
            Value::String("SampleUser".to_string()),
        );

        ensure_preference_defaults(&mut document);
        let preferences = preferences_from_document(&document);

        assert_eq!(preferences.agent_name, "SampleAgent");
        assert_eq!(
            render_identity("{{agentName}} helps {{userName}}", &preferences),
            "SampleAgent helps SampleUser"
        );
    }

    #[test]
    fn boot_context_renders_user_set_agent_name() {
        let data_root = temp_dir("agent-name-data");
        let source_root = temp_dir("agent-name-source");
        let paths =
            CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), source_root);
        fs::create_dir_all(&paths.config).unwrap();
        fs::write(
            preferences_path(&paths),
            serde_json::to_vec_pretty(&serde_json::json!({
                "agentName": "SampleAgent",
                "userName": "SampleUser",
                "firstRun": false
            }))
            .unwrap(),
        )
        .unwrap();

        let context = boot_context_for_paths(&paths, Some("caveman"), None).unwrap();

        assert_eq!(context.agent_name, "SampleAgent");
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
