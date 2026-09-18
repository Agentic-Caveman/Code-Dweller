use crate::{
    code_mode::CodeModeState,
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
#[allow(dead_code)]
const DEFAULT_AUTO_COMPACT_AT_75: bool = false;
const DEFAULT_AUTO_COMPACT_THRESHOLD: &str = "off";
const AUTO_COMPACT_THRESHOLDS: [&str; 4] = ["off", "75", "85", "95"];
const DEFAULT_THEME: &str = "dark";
const DEFAULT_ACCENT_COLOR: &str = "orange";
const DEFAULT_DENSITY: &str = "balanced";
const DEFAULT_COLOR_THEME: &str = "codedweller";
const DEFAULT_PERMISSION_MODE: &str = "ask";
const PERMISSION_MODES: [&str; 3] = ["ask", "autonomous", "fafo"];
const REASONING_EFFORTS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
const THEMES: [&str; 2] = ["dark", "light"];
const ACCENT_COLORS: [&str; 5] = ["orange", "blue", "purple", "green", "gold"];
// Both directions from balanced. The list used to stop at "compact", so the
// only thing the setting could do to an interface already sitting at 8-12px was
// make it smaller; anything larger was silently normalized back to balanced.
const DENSITIES: [&str; 4] = ["compact", "balanced", "comfortable", "large"];
// Palettes derived from the Shiki themes the app already ships for syntax
// highlighting. "codedweller" is the app's own; the rest name a Shiki theme.
// Kept in step with THEME_PRESETS in src/lib/themePresets.ts.
const COLOR_THEMES: [&str; 10] = [
    "codedweller",
    "ayu-dark",
    "everforest-dark",
    "github-dark",
    "gruvbox-dark",
    "monokai",
    "night-owl",
    "nord",
    "tokyo-night",
    "vitesse-dark",
];
const MANAGED_PLANNER_GUIDANCE_VERSION: &str = "planner-guidance-v2";
const MANAGED_PLANNER_GUIDANCE_START: &str =
    "<!-- code-dweller-managed:planner-guidance-v2 start -->";
const MANAGED_PLANNER_GUIDANCE_END: &str = "<!-- code-dweller-managed:planner-guidance-v2 end -->";
/// Canonical native-tool/Flint selection policy embedded in every seeded
/// CAVEMAN-family prompt via `<<FLINT_POLICY>>`. Keep this concise: it is
/// routing policy, not a Flint feature manual.
const RUN_COMMAND_DIGEST: &str = "- **run_command** — Run commands in Flint, the deterministic batch shell. Write the Bash/POSIX-shaped subset (pipelines, `&&`, `||`, redirections, `$VAR`, globs); never PowerShell or CMD syntax, and omit the `runtime` argument. HTTP is first-party: use `fetch <url>` (curl/wget common flags also work) — loopback URLs never prompt. A broad coreutils set is built in (find, xargs, diff, cut, tr, tee, tar, zip, sha256sum, seq, date, timeout, …). Unquoted Windows drive paths like E:\\dir\\file are safe; every denial names the sanctioned alternative in its steer. Prefer the native tools (search_files / read_around_match / read_file_range / read_file / list_directory) for plain reads, listings and searches: they return structured results rather than text to parse. The shell is not refused for them. Background mode returns immediately with a handle; poll `read_command_output`. Pipelines do not stream, so `| head` cannot stop a long-running process; use background mode for servers or other commands that may not exit.";
/// The tool guidance shared by every CAVEMAN-family prompt.
///
/// Strategy only. A tool's schema already states what it is and how to
/// call it, and that schema ships in the request beside this prompt — so a
/// prompt that also enumerates arguments pays for the same information
/// twice and gives it two places to drift apart. The enumeration this
/// replaced had drifted: it promised four tools the main agent could not
/// reach, described sixteen it could, and never mentioned twenty-one more
/// that shipped on every request.
///
/// What belongs here is what a schema cannot say: which tool to prefer,
/// what the common mistake is, and what a result does NOT mean.
const TOOL_STRATEGY_SECTION: &str = r#"## Tools available
Every tool carries its own schema: what it takes, what it returns, what each
argument means. None of that is repeated here. This section is only which tool
to reach for, and what goes wrong.

Finding and reading — search before reading, and read narrowly. `search_files`
locates a symbol or setting; `read_around_match` gets the code around a hit;
`read_file_range` when the lines are already known; `read_json` for manifests
and config. Read a whole file only when it is small or the user asked for it:
defaulting to `read_file` on a large source file is the common mistake.
`search_files` streams every file regardless of size, so `search_large_file` is
for surrounding context, never for beating a size limit, and a truncated search
means "not finished", never "not there".

Editing — prefer a targeted `edit_file` over read-modify-`write_file`.
`write_file` is for new files and full rewrites, `write_file_chunked` when a
single write would be too large.

<<FLINT_POLICY>>

Background work — anything that may not exit on its own belongs in a background
command. Poll it, confirm it actually came up, and stop it before finishing.
Never report a server as running without checking.

Exposed on demand — browsing, debugging, web search and project verification
ship their schemas only when asked for. Call `cave_tools_search` with
"browser", "debug", "web_search" or "verification" at the point of need, not
speculatively.

Memory — `knowledge_query` to read; `knowledge_search` then `knowledge_write`
to write, in that order, because a write is refused unless a related search ran
first. Never write graph files with `write_file`. Details under Memory below.

Any tool in `skills/generated/` marked stable is available.
"#;

const FLINT_POLICY: &str = "- **run_command** — Prefer native structured tools when they directly and cleanly express the operation (especially plain reads, searches, and listings). Use `run_command` in Flint, the deterministic batch shell, when composition or Flint-specific semantics are better; this preference is not a prohibition. Flint uses the Bash/POSIX-shaped subset only — never PowerShell or CMD syntax. Use background mode for long-lived commands; pipelines do not stream.\n\nIf a tool result reports a rejected or repaired input, fix the arguments and retry once — never resubmit an identical failing call.";
const RUN_COMMAND_DIGEST_V4: &str = "- **run_command** — Run commands in Flint, the deterministic batch shell. Use native tools first for repository inspection. The shell is not refused for them. Use `disposition=background` for long-lived commands; it returns a session/request-owned job handle. Poll `read_command_job` with `nextStdoutCursor` and `nextStderrCursor`, and use `stop_command_job` to request cancellation. Foreground commands have a 30-second backstop. Pipelines do not stream, so `| head` cannot stop a long-running process.";
/// Digest lines older installs seeded to disk: the pre-Flint PowerShell/CMD
/// wording (2026-07-13 wrong-runtime incident), the flint-digest-v1 wording,
/// and the previous heavyweight digest without background guidance.
const LEGACY_RUN_COMMAND_DIGESTS: &[&str] = &[
    // The former current digest is retained only as a migration anchor.
    RUN_COMMAND_DIGEST_V4,
    RUN_COMMAND_DIGEST,
    // Retired by REDIRECT-FLIP-001: told the model the shell was a last
    // resort for reads and searches, which stopped being true when the
    // redirect began executing those commands instead of refusing them.
    "- **run_command** — Run commands in Flint, the deterministic batch shell. Write the Bash/POSIX-shaped subset (pipelines, `&&`, `||`, redirections, `$VAR`, globs); never PowerShell or CMD syntax, and omit the `runtime` argument. HTTP is first-party: use `fetch <url>` (curl/wget common flags also work) — loopback URLs never prompt. A broad coreutils set is built in (find, xargs, diff, cut, tr, tee, tar, zip, sha256sum, seq, date, timeout, …). Unquoted Windows drive paths like E:\\dir\\file are safe; every denial names the sanctioned alternative in its steer. LAST RESORT only: do NOT use for basic file reading, directory listing, or text search when a native tool (search_files / read_around_match / read_file_range / read_file / list_directory) can do it. Use run_command only for shell-specific operations that native tools cannot express.",
    "- **run_command** — Run shell commands via PowerShell/CMD. LAST RESORT only: do NOT use for basic file reading, directory listing, or text search when a native tool (search_files / read_around_match / read_file_range / read_file / list_directory) can do it. Use run_command only for shell-specific operations that native tools cannot express.",
    "- **run_command** — Run commands in Flint, the deterministic batch shell. Write the Bash/POSIX-shaped subset (pipelines, `&&`, `||`, redirections, `$VAR`, globs); never PowerShell or CMD syntax, and omit the `runtime` argument. LAST RESORT only: do NOT use for basic file reading, directory listing, or text search when a native tool (search_files / read_around_match / read_file_range / read_file / list_directory) can do it. Use run_command only for shell-specific operations that native tools cannot express.",
    "- **run_command** — Run commands in Flint, the deterministic batch shell. Write the Bash/POSIX-shaped subset (pipelines, `&&`, `||`, redirections, `$VAR`, globs); never PowerShell or CMD syntax, and omit the `runtime` argument. HTTP is first-party: use `fetch <url>` (curl/wget common flags also work) — loopback URLs never prompt. A broad coreutils set is built in (find, xargs, diff, cut, tr, tee, tar, zip, sha256sum, seq, date, timeout, …). Unquoted Windows drive paths like E:\\dir\\file are safe; every denial names the sanctioned alternative in its steer. Prefer the native tools (search_files / read_around_match / read_file_range / read_file / list_directory) for plain reads, listings and searches: they return structured results rather than text to parse. The shell is not refused for them.",
];
/// Native-tool prefaces from already-seeded prompts. They are migration-only:
/// the current prompts carry the selection rule in `FLINT_POLICY` instead of
/// repeating a mandatory-looking native-first redirect beside the Flint entry.
const LEGACY_TOOL_SELECTION_PREFACES: &[&str] = &[
    "Use native tools first for repository inspection: search_files / search_large_file to locate text, read_around_match / read_file_range / read_large_file_range to read, list_directory for directory listings. Prefer the native tools for these: they return structured results with line numbers and coverage rather than text you must parse. The shell is not refused for them — Flint has recursive `grep -r`, `find | xargs`, and streaming reads — but a native result is cheaper to act on.",
    " Prefer the native tools for these: they return structured results with line numbers and coverage rather than text you must parse. The shell is not refused for them — Flint has recursive `grep -r`, `find | xargs`, and streaming reads — but a native result is cheaper to act on.",
];
const RUN_COMMAND_DIGEST_MIGRATION: &str = "updated run_command policy to native/Flint selection (flint-policy-v1)";

pub(crate) fn normalize_permission_mode(value: &str) -> String {
    let trimmed = value.trim().to_ascii_lowercase();
    if PERMISSION_MODES.contains(&trimmed.as_str()) {
        trimmed
    } else {
        DEFAULT_PERMISSION_MODE.to_string()
    }
}

pub(crate) fn default_permission_mode(paths: &CodeDwellerPaths) -> String {
    read_preference_document(paths)
        .ok()
        .map(|document| preferences_from_document(&document).default_permission_mode)
        .unwrap_or_else(|| DEFAULT_PERMISSION_MODE.to_string())
}

pub(crate) fn agent_name(paths: &CodeDwellerPaths) -> String {
    read_preference_document(paths)
        .ok()
        .map(|document| preferences_from_document(&document).agent_name)
        .unwrap_or_else(|| DEFAULT_AGENT_NAME.to_string())
}

fn normalize_reasoning_effort(value: &str) -> String {
    let trimmed = value.trim().to_ascii_lowercase();
    if REASONING_EFFORTS.contains(&trimmed.as_str()) {
        trimmed
    } else {
        DEFAULT_REASONING_EFFORT.to_string()
    }
}

fn normalize_color_theme(value: &str) -> String {
    let trimmed = value.trim().to_ascii_lowercase();
    if COLOR_THEMES.contains(&trimmed.as_str()) {
        trimmed
    } else {
        DEFAULT_COLOR_THEME.to_string()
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

fn normalize_auto_compact_threshold(value: &str) -> String {
    let trimmed = value.trim().to_ascii_lowercase();
    if AUTO_COMPACT_THRESHOLDS.contains(&trimmed.as_str()) {
        trimmed
    } else {
        DEFAULT_AUTO_COMPACT_THRESHOLD.to_string()
    }
}

pub(crate) fn auto_compact_threshold_percent(paths: &CodeDwellerPaths) -> Option<u32> {
    read_preference_document(paths)
        .ok()
        .map(|document| preferences_from_document(&document))
        .and_then(|prefs| match prefs.auto_compact_threshold.as_str() {
            "75" => Some(75),
            "85" => Some(85),
            "95" => Some(95),
            _ => None,
        })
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
    pub auto_compact_threshold: String,
    pub caveman_reasoning_effort: String,
    pub subagent_reasoning_effort: String,
    pub theme: String,
    pub accent_color: String,
    pub density: String,
    pub color_theme: String,
    pub default_permission_mode: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreferencePatch {
    pub agent_name: Option<String>,
    pub user_name: Option<String>,
    pub first_run: Option<bool>,
    pub agent_viewport_open_by_default: Option<bool>,
    pub auto_compact_at75: Option<bool>,
    pub auto_compact_threshold: Option<String>,
    pub caveman_reasoning_effort: Option<String>,
    pub subagent_reasoning_effort: Option<String>,
    pub theme: Option<String>,
    pub accent_color: Option<String>,
    pub density: Option<String>,
    pub color_theme: Option<String>,
    pub default_permission_mode: Option<String>,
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
    migrated_soul_body_touchups: bool,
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
        auto_compact_threshold: preferences.auto_compact_threshold.clone(),
        caveman_reasoning_effort: preferences.caveman_reasoning_effort.clone(),
        subagent_reasoning_effort: preferences.subagent_reasoning_effort.clone(),
        theme: preferences.theme.clone(),
        accent_color: preferences.accent_color.clone(),
        density: preferences.density.clone(),
        color_theme: preferences.color_theme.clone(),
        default_permission_mode: preferences.default_permission_mode.clone(),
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
            // `chosen_root`, not the operating fallback: this section tells the
            // model "the user has selected a project root", which is false when
            // the picker is empty and we are merely defaulting to the app's own
            // source root.
            if let Some(root) = crate::code_mode::chosen_root(state) {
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
        auto_compact_threshold: preferences.auto_compact_threshold.clone(),
        caveman_reasoning_effort: preferences.caveman_reasoning_effort.clone(),
        subagent_reasoning_effort: preferences.subagent_reasoning_effort.clone(),
        theme: preferences.theme.clone(),
        accent_color: preferences.accent_color.clone(),
        density: preferences.density.clone(),
        color_theme: preferences.color_theme.clone(),
        default_permission_mode: preferences.default_permission_mode.clone(),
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
        auto_compact_threshold: preferences.auto_compact_threshold.clone(),
        caveman_reasoning_effort: preferences.caveman_reasoning_effort.clone(),
        subagent_reasoning_effort: preferences.subagent_reasoning_effort.clone(),
        theme: preferences.theme.clone(),
        accent_color: preferences.accent_color.clone(),
        density: preferences.density.clone(),
        color_theme: preferences.color_theme.clone(),
        default_permission_mode: preferences.default_permission_mode.clone(),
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
        // Before the line-anchored guidance migrations: those extend lines
        // inside the enumeration this removes, and running them first would
        // grow a body that is about to be discarded.
        if let Some(migrated) = migrate_tool_strategy_section(&current) {
            backup_prompt_before_migration(soul_path, &current)?;
            fs::write(soul_path, &migrated).map_err(|error| {
                CommandError::BootFailed(format!(
                    "migrate {} tool strategy section: {error}",
                    soul_path.display()
                ))
            })?;
            append_prompt_migration_log(
                &paths.boot,
                soul_path,
                "replaced the per-tool enumeration with strategy guidance (schemas carry the mechanics)",
            )?;
            current = migrated;
        }
        if let Some(migrated) = migrate_tool_guidance(&current) {
            backup_prompt_before_migration(soul_path, &current)?;
            fs::write(soul_path, &migrated).map_err(|error| {
                CommandError::BootFailed(format!(
                    "migrate {} tool guidance: {error}",
                    soul_path.display()
                ))
            })?;
            append_prompt_migration_log(
                &paths.boot,
                soul_path,
                "refreshed tool-list guidance (streaming search, cursor paging, shell no longer last-resort)",
            )?;
            current = migrated;
        }
        if let Some(migrated) = migrate_soul_body_touchups(&current) {
            backup_prompt_before_migration(soul_path, &current)?;
            fs::write(soul_path, &migrated).map_err(|error| {
                CommandError::BootFailed(format!(
                    "migrate {} body touchups: {error}",
                    soul_path.display()
                ))
            })?;
            append_prompt_migration_log(
                &paths.boot,
                soul_path,
                "added tool-repair retry guidance and coordinator recovery step",
            )?;
            result.migrated_soul_body_touchups = true;
            current = migrated;
        }
        if let Some(migrated) = migrate_delegation_guidance(&current) {
            backup_prompt_before_migration(soul_path, &current)?;
            fs::write(soul_path, &migrated).map_err(|error| {
                CommandError::BootFailed(format!(
                    "migrate {} delegation guidance: {error}",
                    soul_path.display()
                ))
            })?;
            append_prompt_migration_log(
                &paths.boot,
                soul_path,
                "updated delegation guidance: explicit least-authority profile/requires plus wait-and-review semantics",
            )?;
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
    if let Some(threshold) = patch.auto_compact_threshold {
        let normalized = normalize_auto_compact_threshold(&threshold);
        set_string(&mut document, "autoCompactThreshold", &normalized);
        document.insert("autoCompactAt75".to_string(), Value::Bool(normalized != "off"));
    } else if let Some(auto_compact) = patch.auto_compact_at75 {
        let threshold = if auto_compact { "75" } else { "off" };
        set_string(&mut document, "autoCompactThreshold", threshold);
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
    if let Some(color_theme) = patch.color_theme {
        set_string(&mut document, "colorTheme", &normalize_color_theme(&color_theme));
    }
    if let Some(permission_mode) = patch.default_permission_mode {
        set_string(
            &mut document,
            "defaultPermissionMode",
            &normalize_permission_mode(&permission_mode),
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
        .get("autoCompactThreshold")
        .is_some_and(Value::is_string)
    {
        let threshold = if document
            .get("autoCompactAt75")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            "75"
        } else {
            DEFAULT_AUTO_COMPACT_THRESHOLD
        };
        set_string(document, "autoCompactThreshold", threshold);
    }
    if !document
        .get("autoCompactAt75")
        .is_some_and(Value::is_boolean)
    {
        let is_on = document
            .get("autoCompactThreshold")
            .and_then(Value::as_str)
            .unwrap_or("off")
            != "off";
        document.insert("autoCompactAt75".to_string(), Value::Bool(is_on));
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
    if !document.get("colorTheme").is_some_and(Value::is_string) {
        set_string(document, "colorTheme", DEFAULT_COLOR_THEME);
    }
    if !document
        .get("defaultPermissionMode")
        .is_some_and(Value::is_string)
    {
        set_string(document, "defaultPermissionMode", DEFAULT_PERMISSION_MODE);
    }
}

fn preferences_from_document(document: &Map<String, Value>) -> AppPreferences {
    let auto_compact_threshold = document
        .get("autoCompactThreshold")
        .and_then(Value::as_str)
        .map(normalize_auto_compact_threshold)
        .unwrap_or_else(|| {
            if document
                .get("autoCompactAt75")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                "75".to_string()
            } else {
                DEFAULT_AUTO_COMPACT_THRESHOLD.to_string()
            }
        });
    let auto_compact_at75 = auto_compact_threshold != "off";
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
        auto_compact_at75,
        auto_compact_threshold,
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
        color_theme: normalize_color_theme(
            document
                .get("colorTheme")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_COLOR_THEME),
        ),
        default_permission_mode: normalize_permission_mode(
            document
                .get("defaultPermissionMode")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_PERMISSION_MODE),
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
        "file_read is only for a file that already exists before plan intake and is readable inside an approved root. A file created or updated by another phase must be declared in that producer's output.deliverables and consumed from a later phase with a dependency input.",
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
        "Use dependency only for an exact deliverable produced by a strictly earlier phase. The producer must declare the same filename in output.deliverables, and the consumer phase must list the producer directly in dependsOn:",
        r#"{ "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" }"#,
        "Tasks within one phase are unordered and may execute concurrently. Never make one task consume an output from another task in the same phase; move the consumer into a later phase.",
        "Each consuming phase must directly list every producer phase in dependsOn. Do not rely on transitive dependencies.",
        "The first phase must use dependsOn: []. Later dependsOn entries must name existing earlier phases; never use null, phase_0, a future phase, or the current phase.",
        "",
        "Use external_read for explicitly granted paths outside approved roots:",
        r#"{ "kind": "external_read", "path": "E:\\outside-root\\context.txt", "grantRequired": true }"#,
        "",
        "Inside plan JSON only, output.kind values are planner routing metadata: the_cave, source_root_write, none.",
        r#"{ "kind": "the_cave", "path": "task-folder", "deliverables": ["artifact.md"] }"#,
        r#"{ "kind": "source_root_write", "path": "src/generated", "deliverables": ["generated.ts"] }"#,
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

/// P6.5 delegation authority guidance. New model-authored delegations must
/// state least authority explicitly; missing fields never imply `full`.
/// The legacy text is an exact managed migration anchor so user rewrites that
/// no longer match it are left alone.
const DELEGATION_STEP1_LEAST_AUTHORITY: &str = "1. `delegate_agent` starts a run in its own session with its own objective. It does not block me — I keep talking to {{userName}} while it works. Every call explicitly supplies `soul`, `objective`, `profile`, and `requires`. I choose the narrowest `profile` that can complete the objective: `inspect`, `artifact`, `edit`, `execute`, or `full`. `full` is never implicit or a default; I use it only when the objective truly requires that authority. `requires` is an explicit array of semantic requirements chosen from `project_read`, `project_search`, `artifact_write_cave`, `source_write`, `command_execute`, `validation_execute`, `web_search`, `browser_control`, and `debug_control`; I use `[]` only when the task truly requires none. For one-off work that must not share my workspace, I pass the optional `isolation` field with exactly `\"required\"`; omitting it follows the session's placement policy, requesting isolation grants no extra authority, and no other value is accepted.\n";
const DELEGATION_STEP1_LEGACY: &str = "1. `delegate_agent` starts a run in its own session with its own objective. It does not block me — I keep talking to {{userName}} while it works.\n";

/// C1 delegation/waiting guidance. The pre-A2 wording taught takeover on
/// stall; combined with silent workers that produced routine destructive
/// takeovers. Silence means working, `wait_agent` is the waiting mechanism,
/// and takeover is exceptional recovery with a frozen readable transcript.
/// The legacy text is the migration anchor: once replaced in a seeded prompt
/// it no longer exists, so the migration is idempotent by construction.
const DELEGATION_STEP5_WAITING: &str = "5. Silence is not a stall \u{2014} a run I have not heard from is working. When I need a result before replying, I call `wait_agent` once and let the host wake me: it blocks this turn without burning model rounds and returns on a meaningful change (ready for review, failed, needs my input, needs a permission approval, run ended) or on timeout. Silence never wakes it. `takeover_agent` is exceptional recovery \u{2014} after a FAILED run that a correction cannot fix, or when the user explicitly asks \u{2014} never a response to silence. A taken-over run is frozen history: its transcript stays readable, and further delegated work means a new run.";
const DELEGATION_STEP5_LEGACY: &str = "5. If it stalls or goes wrong, I take the work back with `takeover_agent` and finish it myself.";

/// Rewrite managed delegation guidance inside an already-seeded prompt. Both
/// orchestrator prompts (AGENTIC_CAVEMAN, CODE_DWELLER) carry these exact
/// anchors; user-authored rewrites that no longer match an anchor are untouched.
fn migrate_delegation_guidance(content: &str) -> Option<String> {
    let mut next = content.to_string();
    if !next.contains(DELEGATION_STEP1_LEAST_AUTHORITY) {
        next = next.replace(
            DELEGATION_STEP1_LEGACY,
            DELEGATION_STEP1_LEAST_AUTHORITY,
        );
    }
    if !next.contains(DELEGATION_STEP5_WAITING) {
        next = next.replace(DELEGATION_STEP5_LEGACY, DELEGATION_STEP5_WAITING);
    }
    (next != content).then_some(next)
}

/// Rewrite the pre-Flint run_command policy inside an already-seeded prompt
/// file. Seeding is create-if-missing, so this also removes the duplicated
/// native-first preface and old "last resort" heading from existing installs.
fn migrate_run_command_digest(content: &str) -> Option<String> {
    let mut next = content.to_string();
    let mut has_policy = next.contains(FLINT_POLICY);

    for legacy in LEGACY_RUN_COMMAND_DIGESTS {
        if next.contains(legacy) {
            next = if has_policy {
                next.replace(legacy, "")
            } else {
                has_policy = true;
                next.replace(legacy, FLINT_POLICY)
            };
        }
    }

    for legacy in LEGACY_TOOL_SELECTION_PREFACES {
        if next.contains(legacy) {
            next = if has_policy {
                next.replace(legacy, "")
            } else {
                has_policy = true;
                next.replace(legacy, FLINT_POLICY)
            };
        }
    }

    next = next.replace("Shell — last resort:", "Shell:");
    (next != content).then_some(next)
}

/// One-time migrations for the tool-list sections of already-seeded prompts.
///
/// Seeding is create-if-missing, so a shipped tool capability stays invisible to
/// every existing install until something rewrites the guidance. That is not a
/// cosmetic gap: an agent told to escalate on `file_too_large` -- a signal that
/// stopped existing when search began streaming -- and never told about
/// `nextCursor` has no way to finish a search that stopped early. The feature
/// ships and cannot be reached.
///
/// Scope is deliberately narrow: only tool-list and tool-guidance lines. Any
/// line a user rewrote fails to match its anchor and is left alone, and a
/// `.bak` is written before any change. Idempotent by construction -- once
/// replaced, the legacy anchor no longer exists.
const TOOL_GUIDANCE_MIGRATIONS: &[(&str, &str)] = &[
    // The 1 MB search skip no longer exists, so neither does the escalation it
    // justified. Replaced by the cursor that actually continues a search.
    (
        "- **search_large_file** — Search ONE file too large for search_files (reported in `skips[]` as `file_too_large`), streaming it without loading it whole. A skipped file is unsearched, not empty — use this before concluding evidence is absent.",
        "- **search_large_file** — Search ONE file and get surrounding context lines per match (`contextLines`, `maxMatches`). search_files streams every file regardless of size, so this is for context, not for a size limit.",
    ),
    (
        "- **read_large_file_range** — Read a line range from a file too large for read_file/read_file_range (`file_too_large`), streaming the window without loading the whole file.",
        "- **read_large_file_range** — Read a line range from a file too large for read_file (which returns whole files and is capped). read_file_range streams and has no size limit of its own.",
    ),
    (
        "- **read_large_file_range** — Read a line range from a file too large for read_file/read_file_range (`file_too_large`), streaming the window without loading it whole.",
        "- **read_large_file_range** — Read a line range from a file too large for read_file (which returns whole files and is capped). read_file_range streams and has no size limit of its own.",
    ),
    // Regex, literal, the cheap modes and paging were all unreachable without
    // being named here.
    (
        "- **search_files** — Use first when locating a symbol, keyword, setting, or unknown implementation. Returns line numbers for follow-up inspection.",
        "- **search_files** — Use first when locating a symbol, keyword, setting, or unknown implementation. Returns line numbers for follow-up inspection. `keyword` is a regular expression (pass `literal: true` for verbatim text); an invalid expression is an error, never a silent literal fallback. `mode: \"count\"` returns only a total and `mode: \"paths\"` only the matching files — use either to size a search before paying context for line bodies. A truncated result carries `nextCursor`; pass it back as `cursor` to continue.",
    ),
    // REDIRECT-FLIP-001: the shell is no longer refused for these.
    (
        " Do not use run_command for basic file reading, directory listing, or text search when a native tool can do it; use run_command only for shell-specific operations that native tools cannot express.",
        FLINT_POLICY,
    ),
];

/// Replace a seeded prompt's whole `## Tools available` body with the current
/// strategy section.
///
/// The other tool migrations anchor on exact legacy lines, which is right when
/// the change is one line. This one replaces the section wholesale, because the
/// per-tool enumeration is being removed rather than corrected — and because
/// its on-disk text is no longer predictable. `TOOL_GUIDANCE_MIGRATIONS` entry
/// for `search_files` extends the line it matches while guarding on the
/// EXTENDED text, and the seeded template writes `\"count\"` with literal
/// backslashes where that guard expects plain quotes. The guard therefore never
/// matches, and every boot re-appended the extension: real installs carry the
/// `search_files` explanation two or more times. An exact anchor cannot address
/// a body that grew by an unknown number of repetitions.
///
/// Scope is still narrow. The replacement happens only while the section is
/// recognisably the generated enumeration — it must still contain the `Locate:`
/// heading and a bolded `search_files` bullet. A section the user rewrote has
/// neither and is left exactly as it is, which is the same promise the
/// line-anchored migrations make.
fn migrate_tool_strategy_section(content: &str) -> Option<String> {
    const HEADING: &str = "## Tools available";
    let start = content.find(HEADING)?;
    let body_start = start + HEADING.len();
    // The section runs to the next top-level heading, or to the end of file.
    let end = content[body_start..]
        .find("\n## ")
        .map(|offset| body_start + offset)
        .unwrap_or(content.len());
    let body = &content[body_start..end];
    // Still the generated enumeration?
    if !body.contains("Locate:") || !body.contains("- **search_files**") {
        return None;
    }
    let replacement = TOOL_STRATEGY_SECTION
        .replace("<<FLINT_POLICY>>", FLINT_POLICY)
        .trim_end()
        .to_string();
    let next = format!("{}{}{}", &content[..start], replacement, &content[end..]);
    (next != content).then_some(next)
}

/// Apply [`TOOL_GUIDANCE_MIGRATIONS`] to an already-seeded prompt body.
fn migrate_tool_guidance(content: &str) -> Option<String> {
    let mut next = content.to_string();
    for (legacy, current) in TOOL_GUIDANCE_MIGRATIONS {
        // Skip when the current wording is already present. Several of these
        // replacements EXTEND the line they replace, so the legacy text is a
        // prefix of its own replacement -- relying on the anchor disappearing
        // would re-match the migrated output and append the addition again on
        // every boot. Caught by the migration test, which is why it asserts
        // idempotency rather than assuming it.
        if next.contains(current) {
            continue;
        }
        next = next.replace(legacy, current);
    }
    (next != content).then_some(next)
}

/// Additively bring already-seeded CAVEMAN-family prompts up to the current
/// defaults: the tool-call repair-harness retry guidance (all three souls) and
/// the tightened delegated-pipeline recovery step (agentic + code-dweller,
/// reflecting the shipped workflow coordinator). Seeding is create-if-missing,
/// so without this every existing install keeps the pre-coordinator wording.
/// Idempotent: each replacement's legacy anchor no longer exists once applied,
/// and a user-edited line simply fails to match and is left untouched.
fn migrate_soul_body_touchups(content: &str) -> Option<String> {
    let mut next = content.to_string();

    // Tool-call repair harness — mirror the retry guidance the worker souls carry.
    next = next.replace(
        "that native tools cannot express.\n\nLocate:",
        "that native tools cannot express. If a tool result reports a rejected \
         or repaired input, fix the arguments and retry once — never resubmit \
         an identical failing call.\n\nLocate:",
    );

    (next != content).then_some(next)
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
<<TOOL_STRATEGY>>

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
        .replace("<<TOOL_STRATEGY>>", TOOL_STRATEGY_SECTION)
        .replace("<<FLINT_POLICY>>", FLINT_POLICY)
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

In this mode I am both the primary agent and the orchestrator. I have all my normal tools and capabilities. The difference is how I handle multi-step work: I plan it myself, then hand individual pieces to workers with `delegate_agent` — each one a real session I can watch and review — and I oversee the result. Simpler tasks and direct commands I do myself, as I normally would.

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

## Delegation (what happens when I hand work to an agent)
1. `delegate_agent` starts a run in its own session with its own objective. It does not block me — I keep talking to {{userName}} while it works. Every call explicitly supplies `soul`, `objective`, `profile`, and `requires`. I choose the narrowest `profile` that can complete the objective: `inspect`, `artifact`, `edit`, `execute`, or `full`. `full` is never implicit or a default; I use it only when the objective truly requires that authority. `requires` is an explicit array of semantic requirements chosen from `project_read`, `project_search`, `artifact_write_cave`, `source_write`, `command_execute`, `validation_execute`, `web_search`, `browser_control`, and `debug_control`; I use `[]` only when the task truly requires none. For one-off work that must not share my workspace, I pass the optional `isolation` field with exactly `"required"`; omitting it follows the session's placement policy, requesting isolation grants no extra authority, and no other value is accepted.
2. The run works on the objective I gave it. It sees that objective and its own conversation, never mine.
3. When it stops, it reports back and I am told. I read what it actually did with `read_agent` rather than trusting the summary.
4. I accept it, or I send a correction into that same run with `message_agent` — it continues from everything it already knows. The round number is stamped by the system, not claimed by me.
5. Silence is not a stall — a run I have not heard from is working. When I need a result before replying, I call `wait_agent` once and let the host wake me: it blocks this turn without burning model rounds and returns on a meaningful change (ready for review, failed, needs my input, needs a permission approval, run ended) or on timeout. Silence never wakes it. `takeover_agent` is exceptional recovery — after a FAILED run that a correction cannot fix, or when the user explicitly asks — never a response to silence. A taken-over run is frozen history: its transcript stays readable, and further delegated work means a new run.

Because I am the one who reviews, every objective I delegate needs to be checkable: something I can look at afterwards and tell whether it was actually done.

## Planner JSON reference
<<MANAGED_PLANNER_GUIDANCE>>

## Workspace at a glance
- Read and search: the project source root for code questions; the cave when the user asks about task artifacts.
- Write: the cave for generated artifacts and deliverables; skills (permission-guarded); user-specified destinations go through the normal permission system.
- Never touch directly: knowledge graph files (knowledge tools only), sessions, snapshots, config; soul/boot files only through the protected-boundary prompt. Exact paths below.

<<WHERE_SECTION>>
<<TOOL_STRATEGY>>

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

I am both the primary agent and the orchestrator. Multi-step coding work I plan myself and hand out with `delegate_agent`, reviewing what comes back. Simple tasks and direct requests I do myself.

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

## Delegation (what happens when I hand work to an agent)
1. `delegate_agent` starts a run in its own session with its own objective. It does not block me — I keep talking to {{userName}} while it works. Every call explicitly supplies `soul`, `objective`, `profile`, and `requires`. I choose the narrowest `profile` that can complete the objective: `inspect`, `artifact`, `edit`, `execute`, or `full`. `full` is never implicit or a default; I use it only when the objective truly requires that authority. `requires` is an explicit array of semantic requirements chosen from `project_read`, `project_search`, `artifact_write_cave`, `source_write`, `command_execute`, `validation_execute`, `web_search`, `browser_control`, and `debug_control`; I use `[]` only when the task truly requires none. For one-off work that must not share my workspace, I pass the optional `isolation` field with exactly `"required"`; omitting it follows the session's placement policy, requesting isolation grants no extra authority, and no other value is accepted.
2. The run works on the objective I gave it. It sees that objective and its own conversation, never mine.
3. When it stops, it reports back and I am told. I read what it actually did with `read_agent` rather than trusting the summary.
4. I accept it, or I send a correction into that same run with `message_agent` — it continues from everything it already knows. The round number is stamped by the system, not claimed by me.
5. Silence is not a stall — a run I have not heard from is working. When I need a result before replying, I call `wait_agent` once and let the host wake me: it blocks this turn without burning model rounds and returns on a meaningful change (ready for review, failed, needs my input, needs a permission approval, run ended) or on timeout. Silence never wakes it. `takeover_agent` is exceptional recovery — after a FAILED run that a correction cannot fix, or when the user explicitly asks — never a response to silence. A taken-over run is frozen history: its transcript stays readable, and further delegated work means a new run.

Because I am the one who reviews, every objective I delegate needs to be checkable: something I can look at afterwards and tell whether it was actually done.

## Planner JSON reference
<<MANAGED_PLANNER_GUIDANCE>>

## Workspace at a glance
- Read and search: the project source root for code questions; the cave when the user asks about task artifacts.
- Write: the cave for generated artifacts and deliverables; skills (permission-guarded); user-specified destinations go through the normal permission system.
- Never touch directly: knowledge graph files (knowledge tools only), sessions, snapshots, config; soul/boot files only through the protected-boundary prompt. Exact paths below.

<<WHERE_SECTION>>
<<TOOL_STRATEGY>>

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
        .replace("<<TOOL_STRATEGY>>", TOOL_STRATEGY_SECTION)
        .replace("<<FLINT_POLICY>>", FLINT_POLICY)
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

    // The density setting was reported as doing nothing. It persisted correctly
    // the whole time — the reason nothing moved is that the tokens it drove were
    // read by ~35 of the app's ~1,193 sizing call sites. This pins the storage
    // half so a future "it does nothing" report can be aimed at the right layer.
    #[test]
    fn every_offered_density_survives_normalization() {
        for density in DENSITIES {
            assert_eq!(normalize_density(density), density);
            assert_eq!(normalize_density(&density.to_ascii_uppercase()), density);
            assert_eq!(normalize_density(&format!("  {density} ")), density);
        }
        // Both directions from balanced are reachable, which they were not when
        // the list stopped at "compact".
        assert!(DENSITIES.contains(&"comfortable"));
        assert!(DENSITIES.contains(&"large"));
        // Anything else still collapses to the default rather than reaching CSS.
        assert_eq!(normalize_density("enormous"), DEFAULT_DENSITY);
        assert_eq!(normalize_density(""), DEFAULT_DENSITY);
    }

    #[test]
    fn run_command_digest_migration_rewrites_legacy_policy_once() {
        for legacy in LEGACY_RUN_COMMAND_DIGESTS {
            let seeded =
                format!("# CAVEMAN\n\nShell — last resort:\n{legacy}\n\nObserve:\n");
            let migrated =
                migrate_run_command_digest(&seeded).expect("legacy digest must migrate");
            assert!(migrated.contains(FLINT_POLICY));
            assert!(migrated.contains("Shell:\n"));
            assert!(!migrated.contains("Shell — last resort:"));
            assert_eq!(migrated.matches(FLINT_POLICY).count(), 1);
            assert!(migrate_run_command_digest(&migrated).is_none());
        }
        assert!(migrate_run_command_digest(FLINT_POLICY).is_none());
    }

    #[test]
    fn soul_body_touchups_apply_once_and_preserve_user_edits() {
        // A prompt body carrying the tool-call retry anchor.
        let legacy = "\
# Session Context — Agentic Mode

use run_command only for shell-specific operations that native tools cannot express.

Locate:
";
        let migrated =
            migrate_soul_body_touchups(legacy).expect("legacy body must migrate");
        assert!(migrated.contains("never resubmit an identical failing call"));
        // Idempotent: a migrated (or freshly built) body is left alone.
        assert!(migrate_soul_body_touchups(&migrated).is_none());
        assert!(migrate_soul_body_touchups(&build_agentic_caveman_md(
            &BootPromptPaths::from_paths(&CodeDwellerPaths::from_roots(
                temp_dir("touchup-data"),
                "test".to_string(),
                temp_dir("touchup-source"),
            ))
        ))
        .is_none());

        // A user who rewrote the anchored lines is left untouched.
        let user_edited = "# Session Context\n\nI run my own shell however I like.\n";
        assert!(migrate_soul_body_touchups(user_edited).is_none());
    }

    /// A shipped capability nobody can reach is not shipped. Seeding is
    /// create-if-missing, so this migration is the only path by which an
    /// existing install learns that search streams, that patterns are regular
    /// expressions, that `nextCursor` continues a truncated search, and that
    /// the shell is no longer refused for reads.
    #[test]
    fn tool_guidance_migration_reaches_already_seeded_prompts() {
        for (legacy, current) in TOOL_GUIDANCE_MIGRATIONS {
            let body = format!("intro\n{legacy}\noutro\n");
            let migrated = migrate_tool_guidance(&body).expect("legacy anchor must migrate");
            assert!(migrated.contains(current), "replacement missing for: {legacy}");
            // Some replacements extend the line they replace, so the legacy
            // text can legitimately remain as a prefix of the new text. What
            // must hold is that a second pass changes nothing.
            // Idempotent: a second pass is a no-op, so boot can run it always.
            assert!(migrate_tool_guidance(&migrated).is_none());
            // Surrounding content is untouched -- scope is the tool lines only.
            assert!(migrated.starts_with("intro\n") && migrated.ends_with("outro\n"));
        }

        // A hand-edited line fails to match its anchor and is left alone, which
        // is what makes this safe to apply unattended.
        let edited = "- **search_files** — my own wording.\n";
        assert!(migrate_tool_guidance(edited).is_none());
    }

    /// C1: the seeds teach wait-and-review delegation, and the migration
    /// replacement is exactly what the seeds render (no divergence between
    /// fresh installs and migrated ones).
    #[test]
    fn seeded_delegation_guidance_teaches_least_authority_and_waiting() {
        let data_root = temp_dir("delegation-data");
        let source_root = temp_dir("delegation-source");
        let paths = CodeDwellerPaths::from_roots(data_root, "test".to_string(), source_root);
        let prompt_paths = BootPromptPaths::from_paths(&paths);

        for built in [
            build_caveman_md(&prompt_paths),
            build_agentic_caveman_md(&prompt_paths),
            build_code_dweller_md(&prompt_paths),
        ] {
            assert!(!built.contains(DELEGATION_STEP1_LEGACY));
            assert!(!built.contains(DELEGATION_STEP5_LEGACY));
            // CAVEMAN has no delegation block; the two orchestrator prompts do.
            assert_eq!(
                built.contains(DELEGATION_STEP5_WAITING),
                built.contains("## Delegation"),
                "the migration replacement must match the seed text verbatim"
            );
            assert_eq!(
                built.contains(DELEGATION_STEP1_LEAST_AUTHORITY),
                built.contains("## Delegation"),
                "fresh orchestrator prompts must render the managed P6.5 authority contract verbatim"
            );
        }
        assert!(DELEGATION_STEP1_LEAST_AUTHORITY
            .contains("`soul`, `objective`, `profile`, and `requires`"));
        assert!(DELEGATION_STEP1_LEAST_AUTHORITY
            .contains("`full` is never implicit or a default"));
        assert!(DELEGATION_STEP1_LEAST_AUTHORITY.contains("`project_read`"));
        assert!(DELEGATION_STEP1_LEAST_AUTHORITY.contains("`debug_control`"));
        assert!(build_agentic_caveman_md(&prompt_paths).contains(DELEGATION_STEP5_WAITING));
        assert!(build_code_dweller_md(&prompt_paths).contains(DELEGATION_STEP5_WAITING));
    }

    /// P6.5/C1: already-seeded prompts with managed delegation anchors are
    /// migrated once and idempotently. User-rewritten steps do not match the
    /// anchors and are left alone.
    #[test]
    fn delegation_migration_updates_managed_contract_once_and_leaves_rewrites_alone() {
        let legacy = format!("## Delegation (what happens when I hand work to an agent)
{DELEGATION_STEP1_LEGACY}
{DELEGATION_STEP5_LEGACY}
");
        let migrated = migrate_delegation_guidance(&legacy).expect("legacy anchors migrate");
        assert!(migrated.contains(DELEGATION_STEP1_LEAST_AUTHORITY));
        assert!(!migrated.contains(DELEGATION_STEP1_LEGACY));
        assert!(migrated.contains(DELEGATION_STEP5_WAITING));
        assert!(!migrated.contains(DELEGATION_STEP5_LEGACY));
        assert!(migrate_delegation_guidance(&migrated).is_none(), "idempotent");
        assert!(migrate_delegation_guidance("no delegation block here").is_none());

        let rewritten = format!(
            "## Delegation
1. I choose delegation authority using my own wording.
5. If it stalls, I ask the user first. (my own wording)
"
        );
        assert!(migrate_delegation_guidance(&rewritten).is_none());
    }

    #[test]
    fn existing_orchestrator_prompts_migrate_delegation_authority_idempotently() {
        let data_root = temp_dir("delegation-migration-data");
        let source_root = temp_dir("delegation-migration-source");
        let paths =
            CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), source_root);
        fs::create_dir_all(&paths.boot).unwrap();

        for file_name in ["AGENTIC_CAVEMAN.md", "CODE_DWELLER.md"] {
            let legacy = format!(
                "# Existing managed prompt\n\nUser-owned delegation note.\n\n## Delegation (what happens when I hand work to an agent)\n{DELEGATION_STEP1_LEGACY}2. Existing managed continuation.\n"
            );
            fs::write(paths.boot.join(file_name), legacy).unwrap();
        }

        ensure_boot_files(&paths).unwrap();

        let mut after_first = Vec::new();
        for file_name in ["AGENTIC_CAVEMAN.md", "CODE_DWELLER.md"] {
            let content = fs::read_to_string(paths.boot.join(file_name)).unwrap();
            assert!(content.contains(DELEGATION_STEP1_LEAST_AUTHORITY));
            assert!(!content.contains(DELEGATION_STEP1_LEGACY));
            assert!(content.contains("User-owned delegation note."));
            assert!(content.contains("2. Existing managed continuation."));
            after_first.push((file_name, content));
        }

        ensure_boot_files(&paths).unwrap();
        for (file_name, expected) in after_first {
            let after_second = fs::read_to_string(paths.boot.join(file_name)).unwrap();
            assert_eq!(after_second, expected, "{file_name} migration must be idempotent");
        }

        let _ = fs::remove_dir_all(paths.data_root);
        let _ = fs::remove_dir_all(paths.source_root);
    }

    fn seeded_prompts_share_one_flint_policy_and_no_stale_placeholders() {
        let data_root = temp_dir("digest-data");
        let source_root = temp_dir("digest-source");
        let paths = CodeDwellerPaths::from_roots(data_root, "test".to_string(), source_root);
        let prompt_paths = BootPromptPaths::from_paths(&paths);

        for built in [
            build_caveman_md(&prompt_paths),
            build_agentic_caveman_md(&prompt_paths),
            build_code_dweller_md(&prompt_paths),
        ] {
            assert_eq!(built.matches(FLINT_POLICY).count(), 1);
            assert!(!built.contains("<<FLINT_POLICY>>"));
            assert!(!built.contains("<<RUN_COMMAND_DIGEST>>"));
            assert!(!built.contains("Shell — last resort:"));
            assert!(!built.contains("Flint has recursive `grep -r`"));
            assert!(built.contains("composition or Flint-specific semantics are better"));
            assert!(built.contains("never PowerShell or CMD syntax"));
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

        // Native inspection guidance remains presented before run_command,
        // while the run_command entry expresses a semantic preference rather
        // than a mandatory last-resort rule. The anchor is the reading
        // guidance rather than a `- **list_directory**` bullet: the per-tool
        // enumeration is gone, because a tool's schema already states what it
        // is and ships in the same request. Ordering is the property that
        // mattered, and it still holds.
        let read_at = caveman
            .find("Finding and reading")
            .expect("native reading guidance present");
        let run_at = caveman
            .find("- **run_command**")
            .expect("run_command listed");
        assert!(
            read_at < run_at,
            "native reading guidance must come before run_command in the seeded prompt"
        );
        // And the mechanics really are gone — argument-level detail belongs to
        // the schema, not to three copies of a prompt.
        assert!(!caveman.contains("`old_string` (must match exactly once)"));
        assert!(!caveman.contains("pass it back as `cursor` to continue"));
        assert!(caveman.contains(
            "Prefer native structured tools when they directly and cleanly express the operation"
        ));
        assert!(caveman.contains("composition or Flint-specific semantics are better"));
        assert!(caveman.contains("this preference is not a prohibition"));
        assert!(!caveman.contains("LAST RESORT only"));
        assert!(!caveman.contains("Use native tools first for repository inspection"));

        let _ = fs::remove_dir_all(paths.data_root);
        let _ = fs::remove_dir_all(paths.source_root);
    }

    /// The section migration reaches already-seeded prompts, survives the
    /// repetition the old line-anchored migration caused, and leaves a
    /// user-rewritten section alone.
    #[test]
    fn tool_strategy_section_migration_replaces_the_enumeration_once() {
        let data_root = temp_dir("tool-strategy-data");
        let source_root = temp_dir("tool-strategy-source");
        let paths =
            CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), source_root);
        let prompt_paths = BootPromptPaths::from_paths(&paths);

        // A pristine seeded prompt still carrying the enumeration.
        let seeded = build_caveman_md(&prompt_paths)
            .replace(
                &TOOL_STRATEGY_SECTION.replace("<<FLINT_POLICY>>", FLINT_POLICY),
                "## Tools available\nLocate:\n- **search_files** — Use first when locating a symbol.\n- **list_directory** — List files and folders in a directory\n",
            );
        let migrated =
            migrate_tool_strategy_section(&seeded).expect("a seeded enumeration must migrate");
        assert!(migrated.contains("Every tool carries its own schema"));
        assert!(!migrated.contains("- **list_directory**"));
        // Idempotent: the enumeration markers are gone, so a second pass is a
        // no-op and boot can run it on every launch.
        assert!(migrate_tool_strategy_section(&migrated).is_none());
        // Everything outside the section is untouched.
        assert!(migrated.contains("## Memory"));
        assert!(migrated.contains("## Orientation rule"));

        // The repetition the `search_files` guard mismatch produced on real
        // installs: the same explanation appended more than once. An exact
        // anchor cannot match this; a bounded section replace can.
        let doubled = seeded.replace(
            "- **search_files** — Use first when locating a symbol.",
            "- **search_files** — Use first when locating a symbol. Use first when locating a symbol. Use first when locating a symbol.",
        );
        let repaired =
            migrate_tool_strategy_section(&doubled).expect("a doubled section must still migrate");
        assert!(repaired.contains("Every tool carries its own schema"));
        assert_eq!(repaired.matches("Every tool carries its own schema").count(), 1);

        // A section the user rewrote has neither marker and is left alone.
        let user_edited = seeded.replace(
            "## Tools available\nLocate:\n- **search_files** — Use first when locating a symbol.\n- **list_directory** — List files and folders in a directory\n",
            "## Tools available\nI use whatever I like, thanks.\n",
        );
        assert!(migrate_tool_strategy_section(&user_edited).is_none());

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
    fn default_permission_mode_is_safe_and_persists_independently() {
        let data_root = temp_dir("permission-default-data");
        let source_root = temp_dir("permission-default-source");
        let paths = CodeDwellerPaths::from_roots(data_root, "test".to_string(), source_root);

        assert_eq!(default_permission_mode(&paths), "ask");
        let updated = preferences_set_inner(
            &paths,
            PreferencePatch {
                agent_name: None,
                user_name: None,
                first_run: None,
                agent_viewport_open_by_default: None,
                auto_compact_at75: None,
                auto_compact_threshold: None,
                caveman_reasoning_effort: None,
                subagent_reasoning_effort: None,
                theme: None,
                accent_color: None,
                density: None,
                color_theme: None,
                default_permission_mode: Some("fafo".to_string()),
            },
        )
        .unwrap();
        assert_eq!(updated.default_permission_mode, "fafo");
        assert_eq!(default_permission_mode(&paths), "fafo");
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
                auto_compact_threshold: None,
                caveman_reasoning_effort: None,
                subagent_reasoning_effort: None,
                theme: None,
                accent_color: None,
                density: None,
                color_theme: None,
                default_permission_mode: None,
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
                auto_compact_threshold: None,
                caveman_reasoning_effort: None,
                subagent_reasoning_effort: None,
                theme: None,
                accent_color: None,
                density: None,
                color_theme: None,
                default_permission_mode: None,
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
        // The picker is the authority. Writing `code-mode.json` no longer
        // resurrects a root: that file is written when a folder is picked and
        // never cleared, so reading it put a folder back into a picker the
        // user had just been shown as empty.
        let code_mode_state = crate::code_mode::CodeModeState::default();
        crate::code_mode::set_chosen_root_for_test(&code_mode_state, Some(selected_root.clone()));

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
    #[test]
    fn managed_planner_guidance_uses_phase_not_task_dependency_language() {
        let guidance = build_managed_planner_guidance();
        assert!(guidance.contains("strictly earlier phase"));
        assert!(guidance.contains("unordered and may execute concurrently"));
        assert!(guidance.contains("directly list every producer phase"));
        assert!(guidance.contains("already exists before plan intake"));
        assert!(guidance.contains("created or updated by another phase"));
        assert!(guidance.contains("source_root_write") && guidance.contains("deliverables"));
        assert!(guidance.contains("dependency input"));
        assert!(!guidance.contains("deliverable from an earlier task"));
    }
