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
    pub build_commit: &'static str,
    pub build_id: &'static str,
    pub seeded_preferences: bool,
    pub seeded_feature_flags: bool,
    pub seeded_oauth_providers: bool,
    pub seeded_hints: bool,
    pub seeded_model_profiles: bool,
    pub seeded_boot: bool,
    pub seeded_caveman: bool,
    pub seeded_cavemen: Vec<String>,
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

// Release qualification stamps both identifiers at compile time. Ordinary
// source builds, including optimized local builds, carry the unverified marker.
// This is an update-routing decision, not proof of executable authenticity.
fn app_update_mode_for_build(debug: bool, commit: &str, build_id: &str) -> &'static str {
    if !debug
        && commit.len() == 40
        && commit.bytes().all(|b| b.is_ascii_hexdigit())
        && !build_id.is_empty()
        && build_id != "development-unverified"
    {
        "packaged"
    } else {
        "source"
    }
}

#[tauri::command]
pub fn app_update_mode() -> &'static str {
    app_update_mode_for_build(
        cfg!(debug_assertions),
        env!("CODE_DWELLER_BUILD_COMMIT"),
        env!("CODE_DWELLER_BUILD_ID"),
    )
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
    let build_commit = env!("CODE_DWELLER_BUILD_COMMIT");
    let build_id = env!("CODE_DWELLER_BUILD_ID");
    eprintln!("[code-dweller] version={app_version} build_commit={build_commit} build_id={build_id}");

    let seeded_preferences = seed_preferences(&app_version, paths)?;
    let seeded_feature_flags = seed_feature_flags(paths)?;
    let seeded_oauth_providers = frontier::ensure_oauth_providers_file(paths)?;
    let seeded_hints = hints::ensure_hints_file(paths)?;
    let seeded_model_profiles = seed_model_profiles(paths)?;
    let (seeded_boot, seeded_caveman) = boot::seed_boot_prompts(paths)?;
    let _upgraded = migrate_superseded_default_prompts(paths)?;
    let seeded_cavemen = seed_cavemen_prompts(paths)?;
    // Reach existing installs with the shipped Flint shell guidance; seeding
    // above only creates missing prompts, never touching ones already on disk.
    let _touched_workers = migrate_worker_prompt_touchups(paths)?;
    // Soul manifests come after the worker prompts so the default markdown
    // exists; the orphan-manifest pass then skips ids that already have one.
    let souls = soul_defaults::ensure_seeded(paths)?;
    let knowledge = seed_knowledge_store(app, paths)?;

    Ok(BootstrapSummary {
        data_root: paths.data_root.to_string_lossy().to_string(),
        app_version,
        build_commit,
        build_id,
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
        "agentsOpen": false,
        "agentsDetached": false,
        "agentsDetachedBounds": { "x": 660, "y": 120, "width": 460, "height": 600 },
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
        "executionCapacity": { "mode": "default" },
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

// Superseded default prompt bodies (spec H5): earlier shipped defaults whose
// on-disk copies should be upgraded to the current default. Exact byte match
// only — a user-edited prompt never matches and is never touched.
const SUPERSEDED_DEFAULT_PROMPTS: &[(&str, &str)] = &[];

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

// Targeted worker-prompt touch-ups that must reach existing installs. Unlike
// the byte-match upgrades above, these replace one specific legacy clause and
// preserve any surrounding user edits; idempotent because the legacy anchor is
// gone once the policy is present, and a user-rewritten line simply fails to
// match.
const WORKER_FLINT_POLICY_MARKER: &str = "Use Flint via `run_command` for inspection or composition when it is clearer or semantically better";

const WORKER_PROMPT_TOUCHUPS: &[(&str, &str, &str)] = &[
    (
        "GENERALIST.md",
        "`write_file_chunked` for large ones, `run_command` only for steps no other tool can express.",
        "`write_file_chunked` for large ones. Prefer native structured tools when they directly fit. Use Flint via `run_command` for inspection or composition when it is clearer or semantically better. Flint commands must use Bash/POSIX syntax, never PowerShell or CMD; omit the `runtime` argument.",
    ),
    (
        "CODING.md",
        "run it with `run_command` and read the output. Otherwise trace each criterion against the code you changed.",
        "run it with `run_command` and read the output. Prefer native structured tools when they directly fit. Use Flint via `run_command` for inspection or composition when it is clearer or semantically better. Flint commands must use Bash/POSIX syntax, never PowerShell or CMD; omit the `runtime` argument. Otherwise trace each criterion against the code you changed.",
    ),
];

/// Insert the current native-tool/Flint selection policy into existing
/// CODING/GENERALIST worker prompts. Seeding never overwrites, so without this
/// the current shipped guidance never reaches installs that already have these
/// prompts on disk. Edit-safe and idempotent (see `WORKER_PROMPT_TOUCHUPS`).
fn migrate_worker_prompt_touchups(paths: &CodeDwellerPaths) -> CommandResult<Vec<String>> {
    let mut migrated = Vec::new();
    for (file_name, legacy, replacement) in WORKER_PROMPT_TOUCHUPS {
        let path = paths.cavemen.join(file_name);
        let Ok(existing) = fs::read_to_string(&path) else {
            continue;
        };
        if existing.contains(WORKER_FLINT_POLICY_MARKER) || !existing.contains(legacy) {
            continue;
        }
        let updated = existing.replace(legacy, replacement);
        atomic_overwrite(&path, updated.as_bytes())?;
        migrated.push((*file_name).to_string());
    }
    Ok(migrated)
}


// The v2 seed exactly as previously shipped (example `file_read` paths drawn
// from this repository's own layout). Eligible for automatic upgrade to the
// current seed on exact byte match only.

// The v1 seed exactly as previously shipped (task-level `soul` assignment).
// Eligible for automatic upgrade to the current seed on exact byte match only.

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

    #[test]
    fn app_update_mode_requires_a_non_debug_release_build_identity() {
        let commit = "a".repeat(40);
        assert_eq!(app_update_mode_for_build(false, &commit, "release-123"), "packaged");
        assert_eq!(app_update_mode_for_build(true, &commit, "release-123"), "source");
        assert_eq!(app_update_mode_for_build(false, "development-unverified", "development-unverified"), "source");
        assert_eq!(app_update_mode_for_build(false, &commit, "development-unverified"), "source");
        assert_eq!(app_update_mode_for_build(false, "bad", "release-123"), "source");
        assert_eq!(app_update_mode_for_build(false, &commit, ""), "source");
    }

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
        assert_eq!(prefs["executionCapacity"]["mode"], "default");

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
        assert_eq!(first.len(), soul_defaults::DEFAULT_CAVEMEN_FILES.len());
        assert!(paths.cavemen.join("GENERALIST.md").is_file());
        assert!(paths.cavemen.join("GOALKEEPER.md").is_file());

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
        let caveman = fs::read_to_string(paths.boot.join("CAVEMAN.md")).unwrap();
        assert!(caveman.contains("# Session Context"));
        assert!(caveman.contains("{{agentName}}"));
        assert!(caveman.contains("## Where to find things"));
        assert!(caveman.contains("Current task workspace: defined by the live session"));
        assert!(!caveman.contains("The cave: `"));
        assert!(!caveman.contains("Project source root:"));
        assert!(!caveman.contains(&paths.source_root.to_string_lossy().as_ref()));
        assert!(!caveman.contains(&paths.the_cave.to_string_lossy().as_ref()));
        // Task artifact defaults are relative to the live effective workspace;
        // explicit destinations still use the normal permission system.
        assert!(caveman.contains("when the user does not specify an output location"));
        assert!(caveman.contains("`the_cave` directory beneath the live effective workspace"));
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
    fn worker_prompt_touchups_insert_current_flint_policy_once_and_preserve_edits() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();

        // Pre-Flint on-disk bodies carrying the legacy anchors.
        let legacy_generalist = "# GENERALIST.md\n\n\
            3. Produce the output: `edit_file` for targeted changes, `write_file` \
            for new files, `write_file_chunked` for large ones, `run_command` only \
            for steps no other tool can express.\n";
        let legacy_coding = "# CODING.md\n\n\
            5. Verify: run it with `run_command` and read the output. Otherwise \
            trace each criterion against the code you changed.\n";
        fs::write(paths.cavemen.join("GENERALIST.md"), legacy_generalist).unwrap();
        fs::write(paths.cavemen.join("CODING.md"), legacy_coding).unwrap();

        let migrated = migrate_worker_prompt_touchups(&paths).unwrap();
        assert_eq!(migrated.len(), 2);
        for name in ["GENERALIST.md", "CODING.md"] {
            let body = fs::read_to_string(paths.cavemen.join(name)).unwrap();
            assert!(body.contains("Prefer native structured tools when they directly fit"));
            assert!(body.contains(
                "use Flint via `run_command` for inspection or composition when it is clearer or semantically better"
            ) || body.contains(
                "Use Flint via `run_command` for inspection or composition when it is clearer or semantically better"
            ));
            assert!(
                body.contains("Flint commands must use Bash/POSIX syntax, never PowerShell or CMD")
            );
            assert!(!body.contains("only for steps no other tool can express"));
            assert!(!body.contains("a broad coreutils set"));
        }

        // Idempotent: a second pass finds no anchor and rewrites nothing.
        let second = migrate_worker_prompt_touchups(&paths).unwrap();
        assert!(second.is_empty());

        // Freshly seeded defaults already carry the clause — never double-touched.
        let (_, fresh) = temp_paths();
        ensure_app_directories(&fresh).unwrap();
        seed_cavemen_prompts(&fresh).unwrap();
        assert!(migrate_worker_prompt_touchups(&fresh).unwrap().is_empty());

        // A user who rewrote the run_command line keeps their edit.
        fs::write(
            fresh.cavemen.join("GENERALIST.md"),
            "# GENERALIST.md\n\nI shell out my own way.\n",
        )
        .unwrap();
        let before = fs::read(fresh.cavemen.join("GENERALIST.md")).unwrap();
        migrate_worker_prompt_touchups(&fresh).unwrap();
        assert_eq!(fs::read(fresh.cavemen.join("GENERALIST.md")).unwrap(), before);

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
        // A manifest that predates `seenTools` adopts the whole permitted set:
        // its toggles never reached the runtime, so nothing absent from it can
        // have been a decision.
        assert!(tools.contains(&"run_command".to_string()));
        assert!(tools.contains(&"write_file_chunked".to_string()));
        // A tool the matrix does not grant is dropped rather than kept. It
        // could never reach a run -- the manifest is intersected with the
        // matrix ceiling before tools reach the runtime, and `save_manifest`
        // refuses unknown tools -- so storing it only made the Workshop's
        // count describe something that did not exist.
        assert!(!tools.contains(&"my_custom_tool".to_string()));

        let _ = fs::remove_dir_all(base);
    }

    /// The Workshop's toggles only mean something if seeding leaves them
    /// alone. Backfilling every missing default -- which is what this did
    /// before tools reached the runtime -- would switch a tool back on at every
    /// launch, one line under a card claiming it was off.
    #[test]
    fn seeding_does_not_switch_a_deliberately_disabled_tool_back_on() {
        let (base, paths) = temp_paths();
        ensure_app_directories(&paths).unwrap();
        seed_cavemen_prompts(&paths).unwrap();
        soul_defaults::ensure_seeded(&paths).unwrap();

        let path = paths.souls.join("CODING.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let kept: Vec<serde_json::Value> = manifest["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|tool| tool.as_str() != Some("edit_file"))
            .cloned()
            .collect();
        manifest["tools"] = serde_json::Value::Array(kept);
        fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();

        soul_defaults::ensure_seeded(&paths).unwrap();

        let after: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let tools: Vec<String> = after["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool.as_str().unwrap().to_string())
            .collect();
        assert!(!tools.contains(&"edit_file".to_string()));
        // The rest of the set is untouched.
        assert!(tools.contains(&"write_file".to_string()));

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

}
