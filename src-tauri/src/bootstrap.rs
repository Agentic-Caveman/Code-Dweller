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
    pub seeded_model_profiles: bool,
    pub seeded_boot: bool,
    pub seeded_caveman: bool,
    pub seeded_cavemen: Vec<String>,
    pub seeded_agentic_planning_skill: bool,
    pub timestamp: String,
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
    let seeded_model_profiles = seed_model_profiles(paths)?;
    let (seeded_boot, seeded_caveman) = boot::seed_boot_prompts(paths)?;
    let seeded_cavemen = seed_cavemen_prompts(paths)?;
    let seeded_agentic_planning_skill = seed_agentic_planning_skill(paths)?;

    Ok(BootstrapSummary {
        data_root: paths.data_root.to_string_lossy().to_string(),
        app_version,
        seeded_preferences,
        seeded_feature_flags,
        seeded_model_profiles,
        seeded_boot,
        seeded_caveman,
        seeded_cavemen: seeded_cavemen
            .iter()
            .map(|path| path.to_string_lossy().to_string())
            .collect(),
        seeded_agentic_planning_skill,
        timestamp: Local::now().to_rfc3339(),
    })
}

// ---------------------------------------------------------------------------
// config/app.json — full Electron DEFAULT_PREFERENCES plus the runtime app
// version. Mirrors `seedFile(appPath('config','app.json'), { ...DEFAULT_PREFERENCES, version })`.
// ---------------------------------------------------------------------------

fn seed_preferences(app_version: &str, paths: &CodeDwellerPaths) -> CommandResult<bool> {
    let preferences = json!({
        "agentName": "Agent",
        "userName": "User",
        "accentColor": "cyan",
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

// ---------------------------------------------------------------------------
// skills/agentic-planning-skill.md — v1 seed. The parser reads it from disk at
// inference time; the learning loop updates it later. Ported from Electron.
// ---------------------------------------------------------------------------

fn seed_agentic_planning_skill(paths: &CodeDwellerPaths) -> CommandResult<bool> {
    seed_file_if_missing(
        &paths.skills.join("agentic-planning-skill.md"),
        AGENTIC_PLANNING_SKILL_SEED.as_bytes(),
    )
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
          "soul": "RESEARCH | CODING | WRITER | GENERALIST",
          "completionCriteria": "Specific, measurable definition of done",
          "deliverables": ["deliverable_name"]
        }
      ]
    }
  ]
}
```

## Rules you must follow
- Every task must have completionCriteria. A task without criteria will be rejected.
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
        path.extension().and_then(|ext| ext.to_str()).unwrap_or("seed")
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
        let paths =
            CodeDwellerPaths::from_roots(data_root, "test".to_string(), source_root);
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
        assert!(boot_md.contains("Task Board binding rule"));

        let caveman = fs::read_to_string(paths.boot.join("CAVEMAN.md")).unwrap();
        assert!(caveman.contains("# Session Context"));
        assert!(caveman.contains("{{agentName}}"));
        assert!(caveman.contains("## Where to find things"));
        assert!(caveman.contains("The cave:"));
        assert!(caveman.contains("Project source root:"));

        // Re-running must not change the seeded prompts (path repair is stable).
        let before = fs::read(paths.boot.join("CAVEMAN.md")).unwrap();
        boot::seed_boot_prompts(&paths).unwrap();
        assert_eq!(fs::read(paths.boot.join("CAVEMAN.md")).unwrap(), before);

        let _ = fs::remove_dir_all(base);
    }
}
