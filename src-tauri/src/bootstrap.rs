// ---------------------------------------------------------------------------
// First-run bootstrap — owns the startup seeding sequence.
//
// Ports Electron's `ensureAppDirectories()` + `seedDefaultFiles()`
// (electron/main.ts) to Tauri. Directories are created every startup; files are
// seeded only when absent and are never overwritten. This module owns the
// startup sequence — UI commands and probes must not seed into the real
// app-data root.
//
// Idempotency / data-loss rules (BOOTSTRAP_PARITY_PLAN.md §5):
//   - never delete user data
//   - never overwrite an existing user file
//   - create missing directories every startup, missing files only when absent
//   - seeded writes are atomic (temp in same dir → fsync → rename) and only
//     land when the target did not appear meanwhile
// ---------------------------------------------------------------------------

use crate::{
    boot,
    commands::{CommandError, CommandResult},
    frontier, hints, knowledge,
    paths::CodeDwellerPaths,
    soul_defaults,
};
use chrono::Local;
use serde::Serialize;
use serde_json::json;
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};
use tauri::AppHandle;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapSummary {
    pub data_root: String,
    pub app_version: String,
    pub seeded_preferences: bool,
    pub seeded_feature_flags: bool,
    pub seeded_oauth_providers: bool,
    pub seeded_hints: bool,
    pub seeded_model_profiles: bool,
    pub seeded_boot: bool,
    pub seeded_caveman: bool,
    pub seeded_cavemen: Vec<String>,
    pub seeded_agentic_planning_skill: bool,
    pub souls: soul_defaults::SoulSeedResult,
    pub knowledge: KnowledgeSeedResult,
    pub timestamp: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeSeedResult {
    pub seeded_registry: bool,
    pub seeded_index: bool,
    pub seeded_identity_nodes: bool,
}

/// Run the full first-run bootstrap: create directories, then seed default
/// files. Safe to run on every startup — idempotent and non-destructive.
pub(crate) fn run_first_run_bootstrap(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
) -> CommandResult<BootstrapSummary> {
    ensure_app_directories(paths)?;
    seed_default_files(app, paths)
}

fn ensure_app_directories(paths: &CodeDwellerPaths) -> CommandResult<()> {
    paths
        .ensure_directories()
        .map_err(|error| CommandError::BootstrapFailed(format!("create app directories: {error}")))
}

fn seed_default_files(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
) -> CommandResult<BootstrapSummary> {
    let app_version = app.package_info().version.to_string();

    let seeded_preferences = seed_preferences(&app_version, paths)?;
    let seeded_feature_flags = seed_feature_flags(paths)?;
    let seeded_oauth_providers = frontier::ensure_oauth_providers_file(paths)?;
    let seeded_hints = hints::ensure_hints_file(paths)?;
    let seeded_model_profiles = seed_model_profiles(paths)?;
    let (seeded_boot, seeded_caveman) = boot::seed_boot_prompts(paths)?;
    // Upgrade any exact probe-placeholder worker prompts left by the old
    // sub-agent probe to the real defaults before seeding fills the rest.
    let _migrated = migrate_probe_placeholder_prompts(paths)?;
    let _upgraded = migrate_superseded_default_prompts(paths)?;
    let seeded_cavemen = seed_cavemen_prompts(paths)?;
    // Soul manifests come after the worker prompts so the default markdown
    // exists; the orphan-manifest pass then skips ids that already have one.
    let souls = soul_defaults::ensure_seeded(paths)?;
    let seeded_agentic_planning_skill = seed_agentic_planning_skill(paths)?;
    let knowledge = seed_knowledge_store(app, paths)?;

    Ok(BootstrapSummary {
        data_root: paths.data_root.to_string_lossy().to_string(),
        app_version,
        seeded_preferences,
        seeded_feature_flags,
        seeded_oauth_providers,
        seeded_hints,
        seeded_model_profiles,
        seeded_boot,
        seeded_caveman,
        seeded_cavemen: seeded_cavemen
            .iter()
            .map(|path| path.to_string_lossy().to_string())
            .collect(),
        seeded_agentic_planning_skill,
        souls,
        knowledge,
        timestamp: Local::now().to_rfc3339(),
    })
}

// ---------------------------------------------------------------------------
// Knowledge store — registry/index skeleton + initial identity fact nodes.
// The typed knowledge/ store is the only knowledge system; the legacy
// memory/knowledge_graph.json is never seeded.
// ---------------------------------------------------------------------------

fn seed_knowledge_store(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
) -> CommandResult<KnowledgeSeedResult> {
    let registry_existed = paths.knowledge.join("registry.json").is_file();
    let index_existed = paths.knowledge.join("index.json").is_file();
    knowledge::ensure_knowledge_files(paths)?;

    // Identity nodes seed from the preference fallback values (same as Electron),
    // skipping if already seeded.
    let agent_name = read_preference_string(paths, "agentName", "Agent");
    let user_name = read_preference_string(paths, "userName", "User");
    let seeded_identity_nodes =
        knowledge::seed_initial_user_model_nodes(app, paths, &agent_name, &user_name)?;

    Ok(KnowledgeSeedResult {
        seeded_registry: !registry_existed,
        seeded_index: !index_existed,
        seeded_identity_nodes,
    })
}

/// Read a string preference from config/app.json, falling back when missing or
/// invalid. Used to seed identity nodes with the current names and by
/// messaging to render the agent's display name in user-facing copy.
pub(crate) fn read_preference_string(
    paths: &CodeDwellerPaths,
    key: &str,
    fallback: &str,
) -> String {
    fs::read(paths.config.join("app.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|value| {
            value
                .get(key)
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
        })
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

// ---------------------------------------------------------------------------
// config/app.json — full Electron DEFAULT_PREFERENCES plus the runtime app
// version. Mirrors `seedFile(appPath('config','app.json'), { ...DEFAULT_PREFERENCES, version })`.
// ---------------------------------------------------------------------------

fn seed_preferences(app_version: &str, paths: &CodeDwellerPaths) -> CommandResult<bool> {
    let preferences = json!({
        "agentName": "Agent",
        "userName": "User",
        "accentColor": "orange",
        "density": "balanced",
        "viewportDefaultOpen": false,
        "viewportOpen": false,
        "taskBoardOpen": false,
        "viewportDetached": false,
        "viewportDetachedBounds": { "x": 120, "y": 120, "width": 520, "height": 460 },
        "taskBoardDetached": false,
        "taskBoardDetachedBounds": { "x": 660, "y": 120, "width": 460, "height": 600 },
        "taskDetailsDetachedBounds": { "x": 220, "y": 120, "width": 760, "height": 720 },
        "rightColumnSplit": 0.5,
        "rightColumnTopPanel": "viewport",
        "autoCompactEnabled": true,
        "knowledgeBookmarkThreshold": 5,
        "chatgptSubscriptionReasoningEffort": "medium",
        "xaiSubscriptionReasoningEffort": "medium",
        "lastSessionId": null,
        "theme": "dark",
        "firstRun": true,
        "version": app_version,
        "wslRuntimeEnabled": false,
        "wslMigrationNoticeShown": false,
    });
    seed_json_if_missing(&paths.config.join("app.json"), &preferences)
}

// ---------------------------------------------------------------------------
// config/feature-flags.json — Electron DEFAULT_FEATURE_FLAGS.
// ---------------------------------------------------------------------------

fn seed_feature_flags(paths: &CodeDwellerPaths) -> CommandResult<bool> {
    let flags = json!({
        "subscription_oauth": true,
        "agent_viewport": true,
        "self_building_tools": false,
        "teaching_mode": true,
        "autonomous_skill_creation": true,
        "secret_vaulting": true,
    });
    seed_json_if_missing(&paths.config.join("feature-flags.json"), &flags)
}

// ---------------------------------------------------------------------------
// config/model-profiles.json — empty object, matching Electron's `{}` seed.
// ---------------------------------------------------------------------------

fn seed_model_profiles(paths: &CodeDwellerPaths) -> CommandResult<bool> {
    seed_json_if_missing(&paths.config.join("model-profiles.json"), &json!({}))
}

// ---------------------------------------------------------------------------
// cavemen/*.md — the default worker-soul prompt bodies. Ported verbatim from
// Electron's DEFAULT_CAVEMEN_FILES. Never overwrites an existing prompt.
// ---------------------------------------------------------------------------

fn seed_cavemen_prompts(paths: &CodeDwellerPaths) -> CommandResult<Vec<PathBuf>> {
    let mut seeded = Vec::new();
    for (file_name, body) in soul_defaults::DEFAULT_CAVEMEN_FILES {
        let path = paths.cavemen.join(file_name);
        if seed_file_if_missing(&path, body.as_bytes())? {
            seeded.push(path);
        }
    }
    Ok(seeded)
}

// Exact prompt bodies the old `sub_agents::ensure_probe_souls()` used to write.
// They are the ONLY bodies eligible for automatic replacement by the real
// defaults — any other content is treated as user-authored and preserved.
const PROBE_PLACEHOLDER_PROMPTS: &[(&str, &str)] = &[
    (
        "RESEARCH.md",
        "# RESEARCH.md\n\nRead approved inputs and return concise findings only.\n",
    ),
    (
        "CODING.md",
        "# CODING.md\n\nProduce code or artifacts inside the resolved output root only.\n",
    ),
    (
        "WRITER.md",
        "# WRITER.md\n\nWrite handoffs from accepted dependency artifacts only.\n",
    ),
    (
        "REVIEWER.md",
        "# REVIEWER.md\n\nRead artifacts and emit accept/reject verdict JSON. Never repair output.\n",
    ),
];

// Superseded default prompt bodies (spec H5): earlier shipped defaults whose
// on-disk copies should be upgraded to the current default. Exact byte match
// only — a user-edited prompt never matches and is never touched.
const SUPERSEDED_DEFAULT_PROMPTS: &[(&str, &str)] =
    &[("REVIEWER.md", soul_defaults::SUPERSEDED_REVIEWER_MD_V1)];

/// Upgrade any worker prompt whose on-disk body byte-matches a superseded
/// shipped default to the current default (spec H5). Without this, prompt
/// fixes silently never reach existing installs — seeding never overwrites.
fn migrate_superseded_default_prompts(paths: &CodeDwellerPaths) -> CommandResult<Vec<String>> {
    let mut migrated = Vec::new();
    for (file_name, superseded) in SUPERSEDED_DEFAULT_PROMPTS {
        let path = paths.cavemen.join(file_name);
        let Ok(existing) = fs::read_to_string(&path) else {
            continue;
        };
        if existing != *superseded {
            continue;
        }
        let Some((_, real_body)) = soul_defaults::DEFAULT_CAVEMEN_FILES
            .iter()
            .find(|(name, _)| name == file_name)
        else {
            continue;
        };
        atomic_overwrite(&path, real_body.as_bytes())?;
        migrated.push((*file_name).to_string());
    }
    Ok(migrated)
}

/// Replace any exact probe-placeholder worker prompt with its real default.
/// Only bodies that byte-match a known placeholder are replaced; user-modified
/// prompts are left untouched (BOOTSTRAP_PARITY_PLAN.md §6).
fn migrate_probe_placeholder_prompts(paths: &CodeDwellerPaths) -> CommandResult<Vec<String>> {
    let mut migrated = Vec::new();
    for (file_name, placeholder) in PROBE_PLACEHOLDER_PROMPTS {
        let path = paths.cavemen.join(file_name);
        let Ok(existing) = fs::read_to_string(&path) else {
            continue;
        };
        if existing != *placeholder {
            continue;
        }
        let Some((_, real_body)) = soul_defaults::DEFAULT_CAVEMEN_FILES
            .iter()
            .find(|(name, _)| name == file_name)
        else {
            continue;
        };
        atomic_overwrite(&path, real_body.as_bytes())?;
        migrated.push((*file_name).to_string());
    }
    Ok(migrated)
}

// ---------------------------------------------------------------------------
// skills/agentic-planning-skill.md — v1 seed. The parser reads it from disk at
// inference time; the learning loop updates it later. Ported from Electron.
// ---------------------------------------------------------------------------

fn seed_agentic_planning_skill(paths: &CodeDwellerPaths) -> CommandResult<bool> {
    let path = paths.skills.join("agentic-planning-skill.md");
    if seed_file_if_missing(&path, AGENTIC_PLANNING_SKILL_SEED.as_bytes())? {
        return Ok(true);
    }
    // Spec-H5-style migration (same rule as SUPERSEDED_DEFAULT_PROMPTS): an
    // on-disk copy that byte-matches a superseded shipped seed is upgraded to
    // the current seed; any other content is user-authored and never touched.
    // Without this, the G3 removal of plan-task souls would never reach
    // existing installs — seeding never overwrites.
    let Ok(existing) = fs::read_to_string(&path) else {
        return Ok(false);
    };
    if existing == SUPERSEDED_AGENTIC_PLANNING_SKILL_V1 {
        atomic_overwrite(&path, AGENTIC_PLANNING_SKILL_SEED.as_bytes())?;
        return Ok(true);
    }
    Ok(false)
}

const AGENTIC_PLANNING_SKILL_SEED: &str = r#"# Agentic Planning Skill

## What this is
When you are in agentic mode, your response must include a structured execution plan. This skill guides you on how to produce one that works.

## The required structure
Your response must contain a JSON block with this shape:

```json
{
  "phases": [
    {
      "id": "phase_unique_id",
      "description": "What this phase accomplishes",
      "dependsOn": null,
      "tasks": [
        {
          "description": "Specific task description",
          "completionCriteria": "Specific, measurable definition of done",
          "inputs": [
            { "kind": "file_read", "path": "src-tauri/src/example.rs" },
            { "kind": "codebase_search", "query": "auth OR login OR token" },
            { "kind": "web_search", "query": "current release notes" },
            { "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" },
            { "kind": "external_read", "path": "E:\\outside-root\\context.txt", "grantRequired": true }
          ],
          "output": {
            "kind": "the_cave",
            "path": "audits/example",
            "deliverables": ["findings.md"]
          },
          "evidenceRequirements": [
            { "id": "findings", "checks": "findings.md exists with cited sources", "kind": "file_artifact" }
          ]
        }
      ]
    }
  ]
}
```

## Input kinds (use exactly these kind values)
- `file_read` — read a specific file by path (must be inside the source root)
- `codebase_search` — search the codebase with a query string: `{ "kind": "codebase_search", "query": "auth OR login OR token" }`
- `web_search` — search the web: `{ "kind": "web_search", "query": "current release notes" }` (requires a `web_citation` evidence requirement on the same task)
- `dependency` — consume a deliverable from a prior phase: `{ "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" }`
- `external_read` — read a path outside approved roots: `{ "kind": "external_read", "path": "E:\\outside-root\\context.txt", "grantRequired": true }`

Do NOT use `sourceInputs` — that field name is deprecated. Use `inputs`.

## Output kinds (use exactly these kind values)
- `the_cave` — write artifacts to the cave directory (default for most tasks)
- `source_root_write` — edit source files directly (only for tasks that must change code)
- `none` — task produces no file artifact (coordination-only and browser-observation tasks)

Complete output examples:
```json
{ "kind": "the_cave", "path": "task-folder", "deliverables": ["artifact.md"] }
{ "kind": "source_root_write", "path": "src/main.rs" }
{ "kind": "none", "reason": "coordination only" }
```

Do NOT use `outputRoot` — that field name is deprecated. Use `output`.

## Evidence kinds (the worker is derived from these)
Do NOT assign a soul or worker to any task — a plan that assigns a worker is invalid. The backend derives each task's worker from the union of its declared evidence kinds and its output kind.

Every task must declare an `evidenceRequirements` array, and every entry must declare a `kind` from exactly these values:
- `file_artifact` — the proof is a file the worker writes (report, findings doc, code artifact)
- `command_output` — the proof is the output of a shell command the worker runs
- `browser_observation` — the proof comes from a live page: navigation, clicks, screenshots, DOM/console/network inspection
- `web_citation` — the proof is a cited web search result
- `inline_analysis` — the proof is read/search-based analysis reported inline

Declare only kind combinations one worker can serve (see the worker capabilities digest provided with the planning request). In particular, no worker serves `browser_observation` together with `file_artifact` or `command_output` — split such work into dependent tasks; a later task can consume the earlier task's deliverable through a `dependency` input. Browser-observation tasks produce no files: give them output `{ "kind": "none" }`.

## Rules you must follow
- Every task must have completionCriteria. A task without criteria will be rejected.
- Every task must have an `inputs` array and an `output` object.
- Every task must have an `evidenceRequirements` array, and every entry must declare a `kind`. A task without declared evidence kinds will be rejected.
- Never include a `soul` field on any task. A plan that assigns a worker is rejected.
- Phases that depend on earlier phase outputs should have an empty tasks array and a dependsOn field pointing to the phase they need. You will be asked to fill them in after that phase completes.
- Phase IDs must be unique within the plan.
- completionCriteria should be specific enough that the assigned agent knows exactly when the work is finished without asking.

## What good completionCriteria looks like
Bad: "Research the topic"
Good: "Returns market size estimate, top 3 competitors with their positioning, and build complexity assessment. All claims cited to sources. Confidence score included."

Bad: "Write the code"
Good: "Function accepts input X, returns Y, handles Z edge case, passes the existing test suite, and includes inline comments explaining non-obvious logic."

## Phase decomposition guidance
- Split phases when a later phase needs to make judgments based on earlier phase outputs
- Keep phases together when tasks are independent and can run in parallel
- A phase with dependsOn should never have tasks at planning time — those get created after the dependency resolves
"#;

// The v1 seed exactly as previously shipped (task-level `soul` assignment).
// Eligible for automatic upgrade to the current seed on exact byte match only.
const SUPERSEDED_AGENTIC_PLANNING_SKILL_V1: &str = r#"# Agentic Planning Skill

## What this is
When you are in agentic mode, your response must include a structured execution plan. This skill guides you on how to produce one that works.

## The required structure
Your response must contain a JSON block with this shape:

```json
{
  "phases": [
    {
      "id": "phase_unique_id",
      "description": "What this phase accomplishes",
      "dependsOn": null,
      "tasks": [
        {
          "description": "Specific task description",
          "soul": "RESEARCH | CODING | WRITER | GENERALIST",
          "completionCriteria": "Specific, measurable definition of done",
            "inputs": [
            { "kind": "file_read", "path": "src-tauri/src/example.rs" },
            { "kind": "codebase_search", "query": "auth OR login OR token" },
            { "kind": "web_search", "query": "current release notes" },
            { "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" },
            { "kind": "external_read", "path": "E:\\outside-root\\context.txt", "grantRequired": true }
          ],
          "output": {
            "kind": "the_cave",
            "path": "audits/example",
            "deliverables": ["findings.md"]
          }
        }
      ]
    }
  ]
}
```

## Input kinds (use exactly these kind values)
- `file_read` — read a specific file by path (must be inside the source root)
- `codebase_search` — search the codebase with a query string: `{ "kind": "codebase_search", "query": "auth OR login OR token" }`
- `web_search` — search the web (only for souls that have a web tool): `{ "kind": "web_search", "query": "current release notes" }`
- `dependency` — consume a deliverable from a prior phase: `{ "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" }`
- `external_read` — read a path outside approved roots: `{ "kind": "external_read", "path": "E:\\outside-root\\context.txt", "grantRequired": true }`

Do NOT use `sourceInputs` — that field name is deprecated. Use `inputs`.

## Output kinds (use exactly these kind values)
- `the_cave` — write artifacts to the cave directory (default for most tasks)
- `source_root_write` — edit source files directly (only for CODING tasks that must change code)
- `none` — coordination-only task; produces no artifact (must be explicit and rare)

Complete output examples:
```json
{ "kind": "the_cave", "path": "task-folder", "deliverables": ["artifact.md"] }
{ "kind": "source_root_write", "path": "src/main.rs" }
{ "kind": "none", "reason": "coordination only" }
```

Do NOT use `outputRoot` — that field name is deprecated. Use `output`.

## Rules you must follow
- Every task must have completionCriteria. A task without criteria will be rejected.
- Every task must have an `inputs` array and an `output` object.
- soul must be one of the available worker souls. CAVEMAN plans and reviews; it is not assigned as a worker soul.
- Use GENERALIST only when none of the task metadata cleanly points to RESEARCH, CODING, WRITER, or another specialist worker soul. GENERALIST is the fallback, never the first choice.
- Phases that depend on earlier phase outputs should have an empty tasks array and a dependsOn field pointing to the phase they need. You will be asked to fill them in after that phase completes.
- Phase IDs must be unique within the plan.
- completionCriteria should be specific enough that the assigned agent knows exactly when the work is finished without asking.

## What good completionCriteria looks like
Bad: "Research the topic"
Good: "Returns market size estimate, top 3 competitors with their positioning, and build complexity assessment. All claims cited to sources. Confidence score included."

Bad: "Write the code"
Good: "Function accepts input X, returns Y, handles Z edge case, passes the existing test suite, and includes inline comments explaining non-obvious logic."

## Phase decomposition guidance
- Split phases when a later phase needs to make judgments based on earlier phase outputs
- Keep phases together when tasks are independent and can run in parallel
- A phase with dependsOn should never have tasks at planning time — those get created after the dependency resolves
"#;

// ---------------------------------------------------------------------------
// Atomic, only-if-missing seeding primitives.
// ---------------------------------------------------------------------------

fn seed_json_if_missing(path: &Path, value: &serde_json::Value) -> CommandResult<bool> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| {
        CommandError::BootstrapFailed(format!("serialize {}: {error}", path.display()))
    })?;
    seed_file_if_missing(path, &bytes)
}

/// Write `bytes` to `path` only when no file is present. Returns whether a new
/// file was written. Existing files are never touched.
pub(crate) fn seed_file_if_missing(path: &Path, bytes: &[u8]) -> CommandResult<bool> {
    if path.exists() {
        return Ok(false);
    }
    atomic_write_if_missing(path, bytes)
}

/// Atomic seed: write a temp file in the target directory, fsync it, then rename
/// into place only if the target still does not exist. If the target appeared
/// meanwhile, the temp file is discarded and nothing is overwritten.
fn atomic_write_if_missing(path: &Path, bytes: &[u8]) -> CommandResult<bool> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            CommandError::BootstrapFailed(format!("create {}: {error}", parent.display()))
        })?;
    }
    let stamp = Local::now().format("%Y%m%d%H%M%S%6f").to_string();
    let temp = path.with_extension(format!(
        "{}.bootstrap-tmp-{stamp}",
        path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("seed")
    ));
    {
        let mut file = File::create(&temp).map_err(|error| {
            CommandError::BootstrapFailed(format!("write temp {}: {error}", temp.display()))
        })?;
        file.write_all(bytes).map_err(|error| {
            CommandError::BootstrapFailed(format!("write temp {}: {error}", temp.display()))
        })?;
        file.sync_all().map_err(|error| {
            CommandError::BootstrapFailed(format!("sync temp {}: {error}", temp.display()))
        })?;
    }
    if path.exists() {
        let _ = fs::remove_file(&temp);
        return Ok(false);
    }
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        CommandError::BootstrapFailed(format!("commit {}: {error}", path.display()))
    })?;
    Ok(true)
}

/// Atomic write that replaces the destination. Reserved for explicit migrations
/// (e.g. replacing an exact probe placeholder), never a blind overwrite.
fn atomic_overwrite(path: &Path, bytes: &[u8]) -> CommandResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            CommandError::BootstrapFailed(format!("create {}: {error}", parent.display()))
        })?;
    }
    let stamp = Local::now().format("%Y%m%d%H%M%S%6f").to_string();
    let temp = path.with_extension(format!(
        "{}.migrate-tmp-{stamp}",
        path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("seed")
    ));
    {
        let mut file = File::create(&temp).map_err(|error| {
            CommandError::BootstrapFailed(format!("write temp {}: {error}", temp.display()))
        })?;
        file.write_all(bytes).map_err(|error| {
            CommandError::BootstrapFailed(format!("write temp {}: {error}", temp.display()))
        })?;
        file.sync_all().map_err(|error| {
            CommandError::BootstrapFailed(format!("sync temp {}: {error}", temp.display()))
        })?;
    }
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        CommandError::BootstrapFailed(format!("commit {}: {error}", path.display()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_paths() -> (PathBuf, CodeDwellerPaths) {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let unique = format!(
            "cd-bootstrap-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let base = std::env::temp_dir().join(unique);
        let data_root = base.join("data");
        let source_root = base.join("src");
        let paths = CodeDwellerPaths::from_roots(data_root, "test".to_string(), source_root);
        (base, paths)
    }

    #[test]
    fn ensure_directories_creates_parity_layout() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();
        assert!(paths.config.join("souls").is_dir());
        assert!(paths.cache.join("logos").is_dir());
        assert!(paths.knowledge.join("nodes").is_dir());
        assert!(paths.data_root.join("voices").is_dir());
        // the_cave lives under the project root, never under app-data.
        assert!(paths.the_cave.is_dir());
        assert!(paths.the_cave.starts_with(&paths.source_root));
        assert!(!paths.data_root.join("the_cave").exists());
        assert!(!paths.data_root.join("souls").exists());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn seeds_default_config_and_is_idempotent() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();

        assert!(seed_preferences("9.9.9", &paths).unwrap());
        assert!(!seed_preferences("9.9.9", &paths).unwrap());
        let prefs: serde_json::Value =
            serde_json::from_slice(&fs::read(paths.config.join("app.json")).unwrap()).unwrap();
        assert_eq!(prefs["version"], "9.9.9");
        assert_eq!(prefs["agentName"], "Agent");
        assert_eq!(prefs["knowledgeBookmarkThreshold"], 5);
        assert_eq!(prefs["chatgptSubscriptionReasoningEffort"], "medium");
        assert_eq!(prefs["xaiSubscriptionReasoningEffort"], "medium");

        assert!(seed_feature_flags(&paths).unwrap());
        assert!(!seed_feature_flags(&paths).unwrap());
        let flags: serde_json::Value =
            serde_json::from_slice(&fs::read(paths.config.join("feature-flags.json")).unwrap())
                .unwrap();
        assert_eq!(flags["subscription_oauth"], true);
        assert_eq!(flags["self_building_tools"], false);

        assert!(seed_model_profiles(&paths).unwrap());
        let profiles: serde_json::Value =
            serde_json::from_slice(&fs::read(paths.config.join("model-profiles.json")).unwrap())
                .unwrap();
        assert!(profiles.as_object().unwrap().is_empty());

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn seeds_cavemen_prompts_without_overwriting() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();

        let first = seed_cavemen_prompts(&paths).unwrap();
        assert_eq!(first.len(), 6);
        assert!(paths.cavemen.join("GENERALIST.md").is_file());
        assert!(paths.cavemen.join("REVIEWER.md").is_file());

        // Idempotent: second run seeds nothing and leaves bodies untouched.
        let original = fs::read(paths.cavemen.join("CODING.md")).unwrap();
        let second = seed_cavemen_prompts(&paths).unwrap();
        assert!(second.is_empty());
        assert_eq!(fs::read(paths.cavemen.join("CODING.md")).unwrap(), original);

        // A user-customized prompt is never replaced.
        fs::write(paths.cavemen.join("WRITER.md"), b"custom soul body").unwrap();
        seed_cavemen_prompts(&paths).unwrap();
        assert_eq!(
            fs::read(paths.cavemen.join("WRITER.md")).unwrap(),
            b"custom soul body"
        );

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn seeds_boot_prompts_with_electron_parity() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();

        let (seeded_boot, seeded_caveman) = boot::seed_boot_prompts(&paths).unwrap();
        assert!(seeded_boot && seeded_caveman);

        let boot_md = fs::read_to_string(paths.boot.join("BOOT.md")).unwrap();
        assert!(boot_md.contains("# Code Dweller — Agent Boot File"));
        assert!(boot_md.contains("## How to write a skill"));
        // The Task Board binding rule was removed from the seeded BOOT.md.
        assert!(!boot_md.contains("Task Board binding rule"));

        let caveman = fs::read_to_string(paths.boot.join("CAVEMAN.md")).unwrap();
        assert!(caveman.contains("# Session Context"));
        assert!(caveman.contains("{{agentName}}"));
        assert!(caveman.contains("## Where to find things"));
        assert!(caveman.contains("The cave:"));
        assert!(caveman.contains("Project source root:"));
        // Task artifact rule: three-case form — default to the_cave, explicit
        // destination uses the permission system, permission-control is hard deny.
        assert!(caveman.contains("when the user does not specify an output location"));
        assert!(
            caveman.contains("Only permission/security-control mutation is an absolute hard deny")
        );
        assert!(
            !caveman.contains("<<"),
            "unreplaced path token left in CAVEMAN.md"
        );

        // Re-running must not change the seeded prompts (path repair is stable).
        let before = fs::read(paths.boot.join("CAVEMAN.md")).unwrap();
        boot::seed_boot_prompts(&paths).unwrap();
        assert_eq!(fs::read(paths.boot.join("CAVEMAN.md")).unwrap(), before);

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn soul_registry_seeds_all_default_manifests() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();
        seed_cavemen_prompts(&paths).unwrap();

        let result = soul_defaults::ensure_seeded(&paths).unwrap();
        assert!(result.seeded_browser_stub);
        for id in [
            "GENERALIST",
            "RESEARCH",
            "CODING",
            "WRITER",
            "TASK_BOARD_AGENT",
            "REVIEWER",
            "BROWSER",
        ] {
            let manifest = paths.souls.join(format!("{id}.json"));
            assert!(manifest.is_file(), "missing manifest for {id}");
            let value: serde_json::Value =
                serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
            // The manifest's promptFile must point at an existing prompt body.
            let prompt_file = value["promptFile"].as_str().unwrap();
            assert!(paths.cavemen.join(prompt_file).is_file());
        }
        // BROWSER ships enabled — its browser + CDP debug tooling is wired.
        let browser: serde_json::Value =
            serde_json::from_slice(&fs::read(paths.souls.join("BROWSER.json")).unwrap()).unwrap();
        assert_eq!(browser["enabled"], true);
        assert!(paths.cavemen.join("BROWSER.md").is_file());

        // Idempotent: a second pass seeds nothing new.
        let second = soul_defaults::ensure_seeded(&paths).unwrap();
        assert!(second.seeded_manifests.is_empty());
        assert!(second.orphan_manifests.is_empty());
        assert!(!second.seeded_browser_stub);

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn soul_registry_backfills_tools_without_clobbering_user_manifest() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();
        seed_cavemen_prompts(&paths).unwrap();

        // A user-edited GENERALIST manifest: custom displayName, a user-added
        // tool, and a missing default tool.
        let custom = serde_json::json!({
            "id": "GENERALIST",
            "displayName": "My Generalist",
            "promptFile": "GENERALIST.md",
            "description": "edited",
            "tags": ["custom"],
            "tools": ["read_file", "my_custom_tool"],
            "memoryAccess": true,
            "enabled": true,
        });
        fs::write(
            paths.souls.join("GENERALIST.json"),
            serde_json::to_vec_pretty(&custom).unwrap(),
        )
        .unwrap();

        soul_defaults::ensure_seeded(&paths).unwrap();

        let merged: serde_json::Value =
            serde_json::from_slice(&fs::read(paths.souls.join("GENERALIST.json")).unwrap())
                .unwrap();
        // User fields preserved.
        assert_eq!(merged["displayName"], "My Generalist");
        assert_eq!(merged["memoryAccess"], true);
        let tools: Vec<String> = merged["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.as_str().unwrap().to_string())
            .collect();
        // User tool kept, missing default tools added.
        assert!(tools.contains(&"my_custom_tool".to_string()));
        assert!(tools.contains(&"run_command".to_string()));
        assert!(tools.contains(&"write_file_chunked".to_string()));

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn soul_registry_generates_orphan_manifest() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();
        fs::write(paths.cavemen.join("CUSTOM.md"), b"# CUSTOM soul body").unwrap();

        let result = soul_defaults::ensure_seeded(&paths).unwrap();
        assert!(result.orphan_manifests.contains(&"CUSTOM".to_string()));

        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(paths.souls.join("CUSTOM.json")).unwrap()).unwrap();
        assert_eq!(manifest["id"], "CUSTOM");
        assert_eq!(manifest["promptFile"], "CUSTOM.md");
        assert_eq!(manifest["enabled"], true);

        // CAVEMAN.md (if present in cavemen) must never get a worker manifest.
        fs::write(paths.cavemen.join("CAVEMAN.md"), b"# main agent").unwrap();
        soul_defaults::ensure_seeded(&paths).unwrap();
        assert!(!paths.souls.join("CAVEMAN.json").exists());

        // Idempotent: existing orphan manifest is never overwritten.
        let before = fs::read(paths.souls.join("CUSTOM.json")).unwrap();
        soul_defaults::ensure_seeded(&paths).unwrap();
        assert_eq!(fs::read(paths.souls.join("CUSTOM.json")).unwrap(), before);

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn migrates_exact_probe_placeholder_only() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();

        // Exact old-probe placeholder is upgraded to the real default.
        fs::write(
            paths.cavemen.join("RESEARCH.md"),
            "# RESEARCH.md\n\nRead approved inputs and return concise findings only.\n",
        )
        .unwrap();
        // A user-modified prompt is preserved.
        fs::write(paths.cavemen.join("CODING.md"), b"# my own coding soul").unwrap();

        let migrated = migrate_probe_placeholder_prompts(&paths).unwrap();
        assert_eq!(migrated, vec!["RESEARCH.md".to_string()]);

        let research = fs::read_to_string(paths.cavemen.join("RESEARCH.md")).unwrap();
        assert!(research.contains("# RESEARCH.md — Research Worker"));
        assert_eq!(
            fs::read_to_string(paths.cavemen.join("CODING.md")).unwrap(),
            "# my own coding soul"
        );

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn knowledge_files_seed_registry_and_index_idempotently() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();

        assert!(!paths.knowledge.join("registry.json").is_file());
        assert!(!paths.knowledge.join("index.json").is_file());

        knowledge::ensure_knowledge_files(&paths).unwrap();
        assert!(paths.knowledge.join("nodes").is_dir());

        let registry: serde_json::Value =
            serde_json::from_slice(&fs::read(paths.knowledge.join("registry.json")).unwrap())
                .unwrap();
        assert!(registry["nodeTypes"].as_array().unwrap().len() >= 10);
        assert!(registry["edgeTypes"].as_array().unwrap().len() >= 10);

        let index: serde_json::Value =
            serde_json::from_slice(&fs::read(paths.knowledge.join("index.json")).unwrap()).unwrap();
        assert!(index["entries"].as_array().unwrap().is_empty());

        // Idempotent: existing files are left byte-for-byte untouched.
        let registry_before = fs::read(paths.knowledge.join("registry.json")).unwrap();
        knowledge::ensure_knowledge_files(&paths).unwrap();
        assert_eq!(
            fs::read(paths.knowledge.join("registry.json")).unwrap(),
            registry_before
        );

        // Legacy single-file graph must never be created.
        assert!(!paths.memory.join("knowledge_graph.json").exists());

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn identity_seed_pending_tracks_marker_and_nodes() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();
        knowledge::ensure_knowledge_files(&paths).unwrap();

        // Fresh store: seeding is pending.
        assert!(knowledge::identity_seed_pending(&paths));

        // The .seeded marker stops repeat seeding.
        fs::write(paths.knowledge.join(".seeded"), "2026-06-04T00:00:00Z").unwrap();
        assert!(!knowledge::identity_seed_pending(&paths));
        fs::remove_file(paths.knowledge.join(".seeded")).unwrap();

        // An already-present identity node also stops seeding (existing data root).
        fs::write(
            paths
                .knowledge
                .join("nodes")
                .join("fact-user-identity.json"),
            "{}",
        )
        .unwrap();
        assert!(!knowledge::identity_seed_pending(&paths));

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn seeds_oauth_providers_from_bundled_config() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();

        assert!(frontier::ensure_oauth_providers_file(&paths).unwrap());
        let oauth: serde_json::Value =
            serde_json::from_slice(&fs::read(paths.config.join("oauth-providers.json")).unwrap())
                .unwrap();
        // Bundled config carries the chatgpt provider (not Electron's empty set).
        assert!(oauth["providers"]["chatgpt"].is_object());

        // Idempotent and never overwrites an existing file.
        assert!(!frontier::ensure_oauth_providers_file(&paths).unwrap());
        fs::write(paths.config.join("oauth-providers.json"), b"user edited").unwrap();
        assert!(!frontier::ensure_oauth_providers_file(&paths).unwrap());
        assert_eq!(
            fs::read(paths.config.join("oauth-providers.json")).unwrap(),
            b"user edited"
        );

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn seeds_hints_and_migrates_electron_array() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();

        // Fresh seed: canonical object schema.
        assert!(hints::ensure_hints_file(&paths).unwrap());
        let seeded: serde_json::Value =
            serde_json::from_slice(&fs::read(paths.config.join("hints.json")).unwrap()).unwrap();
        assert!(seeded["hints"].is_object());
        assert_eq!(seeded["globalEnabled"], true);
        // Idempotent: existing object file is left untouched.
        assert!(!hints::ensure_hints_file(&paths).unwrap());

        // Electron array file is migrated in place, preserving fired/enabled.
        let (base2, paths2) = temp_paths();
        ensure_app_directories(&paths2).unwrap();
        let electron = serde_json::json!([
            { "id": "viewport_intro", "trigger": "commandRan", "fired": true, "enabled": true },
            { "id": "compact_hint", "trigger": "tokenCountHigh", "fired": false, "enabled": false }
        ]);
        fs::write(
            paths2.config.join("hints.json"),
            serde_json::to_vec_pretty(&electron).unwrap(),
        )
        .unwrap();
        assert!(hints::ensure_hints_file(&paths2).unwrap());
        let migrated: serde_json::Value =
            serde_json::from_slice(&fs::read(paths2.config.join("hints.json")).unwrap()).unwrap();
        assert!(migrated["hints"].is_object());
        assert_eq!(migrated["hints"]["viewport_intro"]["fired"], true);
        assert_eq!(migrated["hints"]["compact_hint"]["enabled"], false);

        let _ = fs::remove_dir_all(base);
        let _ = fs::remove_dir_all(base2);
    }

    /// Run every file seeder a real first run would, except the identity-node
    /// write (which needs a live AppHandle for the pre-write snapshot). Returns
    /// `true` only if at least one seeder reported it wrote something.
    fn seed_all_files_except_identity_nodes(paths: &CodeDwellerPaths) -> bool {
        let mut wrote = false;
        wrote |= seed_preferences("1.2.3", paths).unwrap();
        wrote |= seed_feature_flags(paths).unwrap();
        wrote |= frontier::ensure_oauth_providers_file(paths).unwrap();
        wrote |= hints::ensure_hints_file(paths).unwrap();
        wrote |= seed_model_profiles(paths).unwrap();
        let (b, c) = boot::seed_boot_prompts(paths).unwrap();
        wrote |= b || c;
        wrote |= !migrate_probe_placeholder_prompts(paths).unwrap().is_empty();
        wrote |= !seed_cavemen_prompts(paths).unwrap().is_empty();
        let souls = soul_defaults::ensure_seeded(paths).unwrap();
        wrote |= souls.seeded_browser_stub
            || !souls.seeded_manifests.is_empty()
            || !souls.backfilled_manifests.is_empty()
            || !souls.orphan_manifests.is_empty();
        wrote |= seed_agentic_planning_skill(paths).unwrap();
        let registry_existed = paths.knowledge.join("registry.json").is_file();
        let index_existed = paths.knowledge.join("index.json").is_file();
        knowledge::ensure_knowledge_files(paths).unwrap();
        wrote |= !registry_existed || !index_existed;
        wrote
    }

    /// Final validation: a brand-new app-data root produces the complete
    /// structure described in BOOTSTRAP_PARITY_PLAN.md §6, and a second pass
    /// changes nothing (whole-tree idempotency).
    #[test]
    fn fresh_root_matches_plan_structure_and_is_idempotent() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();
        assert!(seed_all_files_except_identity_nodes(&paths));

        // Directories (Electron parity; the_cave under project root).
        for dir in [
            &paths.models,
            &paths.sessions,
            &paths.memory,
            &paths.skills,
            &paths.skills.join("generated"),
            &paths.skills.join("sandbox"),
            &paths.snapshots,
            &paths.logs,
            &paths.config,
            &paths.souls, // config/souls
            &paths.boot,
            &paths.cavemen,
            &paths.cache,
            &paths.cache.join("logos"),
            &paths.tasks,
            &paths.tasks.join("archive"),
            &paths.tasks.join("observations"),
            &paths.knowledge,
            &paths.knowledge.join("nodes"),
            &paths.pulse,
            &paths.the_cave,
        ] {
            assert!(dir.is_dir(), "missing directory: {}", dir.display());
        }
        assert!(paths.the_cave.starts_with(&paths.source_root));
        assert!(!paths.data_root.join("the_cave").exists());
        assert!(!paths.data_root.join("souls").exists());

        // Config files.
        for file in [
            "app.json",
            "hints.json",
            "feature-flags.json",
            "oauth-providers.json",
            "model-profiles.json",
        ] {
            assert!(paths.config.join(file).is_file(), "missing config/{file}");
        }
        // Boot prompts.
        assert!(paths.boot.join("BOOT.md").is_file());
        assert!(paths.boot.join("CAVEMAN.md").is_file());
        // Worker prompts + BROWSER prompt.
        for prompt in [
            "GENERALIST.md",
            "CODING.md",
            "RESEARCH.md",
            "TASK_BOARD_AGENT.md",
            "WRITER.md",
            "REVIEWER.md",
            "BROWSER.md",
        ] {
            assert!(
                paths.cavemen.join(prompt).is_file(),
                "missing cavemen/{prompt}"
            );
        }
        // Soul manifests, each pointing at an existing prompt body.
        for id in [
            "GENERALIST",
            "CODING",
            "RESEARCH",
            "TASK_BOARD_AGENT",
            "WRITER",
            "REVIEWER",
            "BROWSER",
        ] {
            let manifest = paths.souls.join(format!("{id}.json"));
            assert!(manifest.is_file(), "missing config/souls/{id}.json");
            let value: serde_json::Value =
                serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
            let prompt_file = value["promptFile"].as_str().unwrap();
            assert!(paths.cavemen.join(prompt_file).is_file());
        }
        // Skill + knowledge skeleton.
        assert!(paths.skills.join("agentic-planning-skill.md").is_file());
        assert!(paths.knowledge.join("registry.json").is_file());
        assert!(paths.knowledge.join("index.json").is_file());

        // Content spot-checks.
        let profiles: serde_json::Value =
            serde_json::from_slice(&fs::read(paths.config.join("model-profiles.json")).unwrap())
                .unwrap();
        assert!(profiles.as_object().unwrap().is_empty());
        let oauth: serde_json::Value =
            serde_json::from_slice(&fs::read(paths.config.join("oauth-providers.json")).unwrap())
                .unwrap();
        assert!(oauth["providers"]["chatgpt"].is_object());
        // Identity nodes would seed at real startup (no marker yet on a fresh root).
        assert!(knowledge::identity_seed_pending(&paths));

        // Whole-tree idempotency: snapshot every file, re-run, compare.
        let before = snapshot_tree(&paths.data_root);
        assert!(
            !seed_all_files_except_identity_nodes(&paths),
            "second pass reported a write on an already-seeded root"
        );
        let after = snapshot_tree(&paths.data_root);
        assert_eq!(before, after, "second bootstrap pass changed the data root");

        let _ = fs::remove_dir_all(base);
    }

    /// Map of relative path -> file bytes for every file under `root`, excluding
    /// the rolling boot-event log which legitimately changes between runs.
    fn snapshot_tree(root: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        let mut out = std::collections::BTreeMap::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if let Ok(rel) = path.strip_prefix(root) {
                    out.insert(rel.to_string_lossy().to_string(), fs::read(&path).unwrap());
                }
            }
        }
        out
    }
}
