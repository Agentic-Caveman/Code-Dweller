use crate::{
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

const DEFAULT_AGENT_NAME: &str = "Agent";
const DEFAULT_USER_NAME: &str = "User";
const DEFAULT_REASONING_EFFORT: &str = "medium";
const REASONING_EFFORTS: [&str; 6] = ["none", "minimal", "low", "medium", "high", "xhigh"];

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
    pub chatgpt_subscription_reasoning_effort: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreferencePatch {
    pub agent_name: Option<String>,
    pub user_name: Option<String>,
    pub first_run: Option<bool>,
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
    pub repaired_caveman_paths: bool,
    pub timestamp: String,
}



#[derive(Debug, Default)]
struct BootSeedResult {
    seeded_boot: bool,
    seeded_caveman: bool,
    repaired_caveman_paths: bool,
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
pub fn boot_get_context(paths: State<'_, CodeDwellerPaths>) -> CommandResult<BootContext> {
    boot_context_for_paths(paths.inner())
}



pub(crate) fn boot_context_for_paths(paths: &CodeDwellerPaths) -> CommandResult<BootContext> {
    let seed = ensure_boot_files(paths)?;
    let (preferences, mut document) = read_preferences(paths)?;
    let first_run_before = preferences.first_run;
    let boot_path = paths.boot.join("BOOT.md");
    let caveman_path = paths.boot.join("CAVEMAN.md");
    let boot_content = read_prompt_file(&boot_path)?;
    let caveman_content = read_prompt_file(&caveman_path)?;
    let identity = AppPreferences {
        agent_name: fallback_string(&preferences.agent_name, DEFAULT_AGENT_NAME),
        user_name: fallback_string(&preferences.user_name, DEFAULT_USER_NAME),
        first_run: preferences.first_run,
        chatgpt_subscription_reasoning_effort: preferences.chatgpt_subscription_reasoning_effort.clone(),
    };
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
        (rendered_caveman, "caveman".to_string(), false)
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
        repaired_caveman_paths: seed.repaired_caveman_paths,
        timestamp: Local::now().to_rfc3339(),
    })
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
        chatgpt_subscription_reasoning_effort: preferences.chatgpt_subscription_reasoning_effort.clone(),
    };
    Ok(render_identity(&caveman_content, &identity))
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
        return Ok(result);
    }

    let existing = fs::read_to_string(&caveman_path)
        .map_err(|error| CommandError::BootFailed(format!("read CAVEMAN.md: {error}")))?;
    if let Some(repaired) = repair_generated_caveman_paths(&existing, &prompt_paths) {
        fs::write(&caveman_path, repaired).map_err(|error| {
            CommandError::BootFailed(format!("repair CAVEMAN.md paths: {error}"))
        })?;
        result.repaired_caveman_paths = true;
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
        chatgpt_subscription_reasoning_effort: normalize_reasoning_effort(
            document
                .get("chatgptSubscriptionReasoningEffort")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_REASONING_EFFORT),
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

fn repair_generated_caveman_paths(content: &str, paths: &BootPromptPaths) -> Option<String> {
    let start = content.find("## Where to find things")?;
    let end = content.find("\n## Tools available")?;
    if end <= start {
        return None;
    }
    let replacement = build_where_to_find_things(paths);
    let next = format!("{}{}{}", &content[..start], replacement, &content[end..]);
    (next != content).then_some(next)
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
- **run_command** — Run shell commands via PowerShell/CMD
- **list_directory** — List files and folders in a directory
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
        .replace("<<KNOWLEDGE_INDEX>>", &display_path(&paths.knowledge_index))
        .replace("<<KNOWLEDGE_NODES_GLOB>>", &nodes_glob(paths))
        .replace(
            "<<KNOWLEDGE_REGISTRY>>",
            &display_path(&paths.knowledge_registry),
        )
        .replace("<<KNOWLEDGE>>", &trail(&paths.knowledge))
        .replace("<<SKILL_TEMPLATE>>", &display_path(&paths.skill_template))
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

        let repaired = repair_generated_caveman_paths(existing, &prompt_paths).unwrap();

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
}
