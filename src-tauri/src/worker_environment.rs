//! Worker environment planning (P4) and preparation (P5).
//!
//! P4 delivers bounded inventory and recipe-free planning: the provisional
//! engineering defaults, per-project local settings, an inventory built with
//! Git's real ignore semantics (bounded, metadata-only), and a typed plan
//! with explicit omissions and blockers. P5 adds transactional copying and
//! publication on top of a plan. Recipe parsing and hooks are the P8
//! follow-on; this module MUST NOT execute commands or download anything
//! (spec I-04, §11).
#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};

static APP_CONFIG_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

pub(crate) fn lock_app_config_write() -> Result<MutexGuard<'static, ()>, String> {
    APP_CONFIG_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .map_err(|_| "app config write lock poisoned".to_string())
}

/// Provisional non-execution resource defaults (spec §13.2). Execution
/// capacity graduated to the validated P10 shipping policy below; the
/// remaining values stay soft resource-policy defaults rather than quotas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProvisionalLimits {
    pub active_full_tree_preparations_per_host: u32,
    pub ordinary_copy_budget_bytes: u64,
    pub inheritance_inventory_limit_entries: u64,
    pub minimum_free_space_reserve_bytes: u64,
    pub worker_storage_warning_bytes: u64,
    pub managed_admission_threshold_bytes: u64,
}

impl Default for ProvisionalLimits {
    fn default() -> Self {
        Self {
            active_full_tree_preparations_per_host: 1,
            ordinary_copy_budget_bytes: 512 * 1024 * 1024,
            inheritance_inventory_limit_entries: 100_000,
            minimum_free_space_reserve_bytes: 5 * 1024 * 1024 * 1024,
            worker_storage_warning_bytes: 8 * 1024 * 1024 * 1024,
            managed_admission_threshold_bytes: 32 * 1024 * 1024 * 1024,
        }
    }
}

/// P10 execution-capacity values. These are process-admission slots, not agent
/// limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ExecutionCapacitySettings {
    pub per_host: u32,
    pub per_project: u32,
}

/// The shipped Default policy is intentionally simple: half the logical
/// processors, rounded up, with no arbitrary cap. Auto calibration is a
/// separate measured mode and must not be conflated with this heuristic.
pub(crate) fn default_execution_capacity_for_logical_processors(
    logical_processors: usize,
) -> ExecutionCapacitySettings {
    let logical_processors = u32::try_from(logical_processors).unwrap_or(u32::MAX).max(1);
    let per_host = logical_processors.div_ceil(2);
    ExecutionCapacitySettings {
        per_host,
        per_project: per_host,
    }
}

pub(crate) fn default_execution_capacity_settings() -> ExecutionCapacitySettings {
    let logical_processors = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1);
    default_execution_capacity_for_logical_processors(logical_processors)
}

impl Default for ExecutionCapacitySettings {
    fn default() -> Self {
        default_execution_capacity_settings()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ExecutionCapacityCalibration {
    pub logical_processors: u32,
    pub processor_identifier: String,
    pub total_memory_bytes: u64,
    pub measured_at: String,
}

/// Persisted user intent for execution capacity. Default is a hardware-derived
/// heuristic, Custom is explicit user input, and Auto is an applied measured
/// recommendation. Pending Auto recommendations are runtime-only until Apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum ExecutionCapacityConfig {
    Default,
    Custom {
        #[serde(rename = "perHost")]
        per_host: u32,
        #[serde(rename = "perProject")]
        per_project: u32,
    },
    Auto {
        #[serde(rename = "perHost")]
        per_host: u32,
        #[serde(rename = "perProject")]
        per_project: u32,
        calibration: ExecutionCapacityCalibration,
    },
}

impl Default for ExecutionCapacityConfig {
    fn default() -> Self {
        Self::Default
    }
}

/// Logical environment policy (spec §8.1). The `recipe` policy is the P8
/// follow-on and is deliberately absent: a local settings file claiming it is
/// rejected, never silently downgraded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EnvironmentPolicy {
    #[default]
    AutomaticBounded,
    SourceOnly,
}

/// Local, per-project environment settings (plan P4 item 2/7). Stored under
/// app config keyed by the project's safe directory name. Exact relative
/// paths only: no globs, no absolute paths, no traversal. Renderer UI may
/// display/edit these later (P9); backend validation is authoritative.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ProjectEnvironmentSettings {
    pub policy: EnvironmentPolicy,
    /// Ignored local inputs that MUST be inherited. Missing = typed blocker.
    pub required_inputs: Vec<String>,
    /// Ignored local inputs that MAY be inherited (omissions stay visible).
    pub optional_inputs: Vec<String>,
    /// Explicit larger ordinary-copy authorization. Never authorizes
    /// downloads or shared writes (spec §13.2).
    pub ordinary_copy_budget_bytes: Option<u64>,
    /// Optional project-local execution-capacity ceiling. It may only lower
    /// the global `executionCapacity.perProject` setting.
    pub execution_capacity_per_project: Option<u32>,
}

pub(crate) fn validate_execution_capacity_settings(
    settings: ExecutionCapacitySettings,
) -> Result<ExecutionCapacitySettings, String> {
    if settings.per_host == 0 {
        return Err("executionCapacity.perHost must be at least 1".to_string());
    }
    if settings.per_project == 0 {
        return Err("executionCapacity.perProject must be at least 1".to_string());
    }
    if settings.per_project > settings.per_host {
        return Err(
            "executionCapacity.perProject cannot exceed executionCapacity.perHost".to_string(),
        );
    }
    Ok(settings)
}

pub(crate) fn validate_execution_capacity_config(
    config: &ExecutionCapacityConfig,
) -> Result<(), String> {
    match config {
        ExecutionCapacityConfig::Default => Ok(()),
        ExecutionCapacityConfig::Custom {
            per_host,
            per_project,
        }
        | ExecutionCapacityConfig::Auto {
            per_host,
            per_project,
            ..
        } => validate_execution_capacity_settings(ExecutionCapacitySettings {
            per_host: *per_host,
            per_project: *per_project,
        })
        .map(|_| ()),
    }
}

pub(crate) fn effective_execution_capacity_settings(
    config: &ExecutionCapacityConfig,
) -> Result<ExecutionCapacitySettings, String> {
    validate_execution_capacity_config(config)?;
    match config {
        ExecutionCapacityConfig::Default => Ok(default_execution_capacity_settings()),
        ExecutionCapacityConfig::Custom {
            per_host,
            per_project,
        }
        | ExecutionCapacityConfig::Auto {
            per_host,
            per_project,
            ..
        } => Ok(ExecutionCapacitySettings {
            per_host: *per_host,
            per_project: *per_project,
        }),
    }
}

pub(crate) fn load_execution_capacity_config(
    paths: &crate::paths::CodeDwellerPaths,
) -> Result<ExecutionCapacityConfig, String> {
    let app_path = paths.config.join("app.json");
    if !app_path.is_file() {
        return Ok(ExecutionCapacityConfig::Default);
    }
    let body = std::fs::read(&app_path)
        .map_err(|error| format!("read execution capacity settings: {error}"))?;
    let value: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|error| format!("parse app.json for execution capacity settings: {error}"))?;
    let config = match value.get("executionCapacity") {
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|error| format!("parse executionCapacity settings: {error}"))?,
        None => ExecutionCapacityConfig::Default,
    };
    validate_execution_capacity_config(&config)?;
    Ok(config)
}

pub(crate) fn save_execution_capacity_config(
    paths: &crate::paths::CodeDwellerPaths,
    config: &ExecutionCapacityConfig,
) -> Result<(), String> {
    validate_execution_capacity_config(config)?;
    let _guard = lock_app_config_write()?;
    std::fs::create_dir_all(&paths.config)
        .map_err(|error| format!("create config directory for execution capacity: {error}"))?;
    let app_path = paths.config.join("app.json");
    let mut document = if app_path.is_file() {
        let body = std::fs::read(&app_path)
            .map_err(|error| format!("read app.json for execution capacity update: {error}"))?;
        match serde_json::from_slice::<serde_json::Value>(&body)
            .map_err(|error| format!("parse app.json for execution capacity update: {error}"))?
        {
            serde_json::Value::Object(map) => map,
            _ => return Err("app.json must contain a JSON object".to_string()),
        }
    } else {
        serde_json::Map::new()
    };
    document.insert(
        "executionCapacity".to_string(),
        serde_json::to_value(config)
            .map_err(|error| format!("serialize executionCapacity settings: {error}"))?,
    );
    let bytes = serde_json::to_vec_pretty(&serde_json::Value::Object(document))
        .map_err(|error| format!("serialize app.json execution capacity update: {error}"))?;
    std::fs::write(&app_path, bytes)
        .map_err(|error| format!("write execution capacity config: {error}"))
}

/// Load the authoritative host policy from `config/app.json`, then apply an
/// optional project-local ceiling. Malformed or nonsensical configured values
/// fail loudly.
pub(crate) fn load_execution_capacity_settings(
    paths: &crate::paths::CodeDwellerPaths,
    project_id: Option<&str>,
) -> Result<ExecutionCapacitySettings, String> {
    let global = effective_execution_capacity_settings(&load_execution_capacity_config(paths)?)?;

    let project = load_project_environment_settings(paths, project_id)?;
    let per_project = match project.execution_capacity_per_project {
        Some(0) => {
            return Err("executionCapacityPerProject must be at least 1".to_string())
        }
        Some(value) if value > global.per_project => {
            return Err(format!(
                "executionCapacityPerProject {value} cannot exceed global perProject {}",
                global.per_project
            ))
        }
        Some(value) => value,
        None => global.per_project,
    };

    Ok(ExecutionCapacitySettings {
        per_host: global.per_host,
        per_project,
    })
}

/// Why a selection is not part of the plan (spec §8.3: omissions are visible).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OmissionReason {
    /// A link: never followed into external targets (I-11).
    Link,
    /// Unsupported file semantics; reported, not silently discarded.
    UnsupportedSemantics,
    /// Optional input dropped by the budget.
    Budget,
    /// Entry beyond the bounded inventory scan.
    InventoryLimit,
    /// Ignored state that no applicable authorization covers (R3): it is
    /// never selected, never inventoried as a candidate, and never exposed.
    Permission,
}

/// Typed plan blocker (spec §15.3 subset relevant to planning).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PlanBlocker {
    MissingLocalInput,
    InheritanceBudgetExceeded,
    InventoryLimitExceeded,
    NonportableEnvironment,
    UnsupportedFileSemantics,
    PermissionRequired,
    /// Volume capacity ran out (R8: distinct from the copy budget).
    InsufficientDiskSpace,
}

/// The standing-grant key that authorizes AUTOMATIC inheritance of a
/// project's ignored state. Resolved through the EXISTING permission broker
/// (spec §8.1: "scoped by existing grants") — never a second ledger.
pub(crate) const INHERIT_IGNORED_STATE_GRANT: &str = "worker-environment:inherit-ignored-state";

/// Authorization inputs for planning (R3). Automatic bounded inheritance
/// selects ignored content beyond the explicitly listed inputs ONLY when the
/// existing permission authority holds an applicable grant; fail-closed is
/// the default. Explicitly selected inputs in local settings carry their own
/// authorization: the settings file exists because the user explicitly
/// created it (spec §19.1 "explicit authorized input selection").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InheritanceAuthorization {
    pub automatic_inheritance: bool,
    pub explicit_selections_authorized: bool,
}

impl Default for InheritanceAuthorization {
    fn default() -> Self {
        Self {
            automatic_inheritance: false,
            explicit_selections_authorized: true,
        }
    }
}

impl InheritanceAuthorization {
    /// Fully authorized (used where the caller has already verified the
    /// standing grant or in fixtures that exercise the authorized path).
    pub(crate) fn automatic() -> Self {
        Self {
            automatic_inheritance: true,
            explicit_selections_authorized: true,
        }
    }
}

/// Resolve the inheritance authorization from the existing permission
/// broker. `None` broker (tests / headless contexts) resolves fail-closed.
pub(crate) fn resolve_inheritance_authorization(
    broker: Option<&crate::permissions::PermissionBrokerState>,
    paths: &crate::paths::CodeDwellerPaths,
    parent_session_id: Option<&str>,
) -> InheritanceAuthorization {
    let automatic_inheritance = broker
        .and_then(|broker| {
            broker
                .check_standing(paths, INHERIT_IGNORED_STATE_GRANT, parent_session_id)
                .ok()
                .flatten()
        })
        .is_some();
    InheritanceAuthorization {
        automatic_inheritance,
        explicit_selections_authorized: true,
    }
}

/// Resolve inheritance authority from durable backend-owned execution lineage.
/// Assignment identity is authoritative: Main uses its own session permission
/// authority, delegated shared/private owners use their durable parent run
/// lineage. Private workspace metadata is retained only for pre-assignment
/// compatibility and never overrides a current WorkspaceAssignment.
fn resolve_run_inheritance_authorization(
    paths: &crate::paths::CodeDwellerPaths,
    run_id: &str,
    broker: Option<&crate::permissions::PermissionBrokerState>,
) -> Result<InheritanceAuthorization, String> {
    let parent_session_id = match crate::workspace_assignment::resolve_execution_assignment(paths, run_id) {
        Ok(assignment) => match assignment.owner_kind {
            crate::workspace_assignment::AssignmentOwnerKind::MainSession => run_id.to_string(),
            crate::workspace_assignment::AssignmentOwnerKind::DelegatedRun => crate::sessions::read_agent_run(paths, run_id)
                .map_err(|error| format!("read delegated environment owner {run_id}: {error:?}"))?
                .map(|run| run.parent_session_id)
                .ok_or_else(|| format!("delegated environment owner {run_id} has no durable run record"))?,
        },
        Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. }) => {
            crate::worker_workspace::load_meta(paths, run_id)?
                .map(|meta| meta.parent_session_id)
                .ok_or_else(|| format!("run {run_id} has no authoritative workspace assignment"))?
        }
        Err(error) => {
            return Err(format!(
                "environment execution assignment for {run_id} could not be resolved: {error:?}"
            ))
        }
    };
    Ok(resolve_inheritance_authorization(
        broker,
        paths,
        Some(parent_session_id.as_str()),
    ))
}

/// How consistent the capture of selected inputs can be claimed (spec §7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CaptureConsistency {
    #[default]
    BestEffort,
    Coordinated,
    Unstable,
}

/// One selected ignored input (metadata only — payloads are never read to
/// plan, spec §8.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InventoryEntry {
    /// Repo-top-relative path, forward slashes.
    pub path: String,
    /// Logical size in bytes (estimate quality is recorded on the plan).
    pub logical_size: u64,
    pub required: bool,
}

/// The complete, reviewable plan for one environment attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EnvironmentPlan {
    pub policy: EnvironmentPolicy,
    /// Selected ignored inputs (metadata only).
    pub selections: Vec<InventoryEntry>,
    /// Explicit omissions: nothing disappears silently (spec §8.3).
    pub omissions: Vec<(String, OmissionReason)>,
    /// Typed blockers; a non-empty list means NO preparation may run.
    pub blockers: Vec<PlanBlocker>,
    /// Blocker context: paths or explanations behind each blocker.
    pub blocker_details: Vec<String>,
    /// Sum of logical sizes of all scanned selections (estimate; shared
    /// extents do not exist in private copying, but this is still logical).
    pub estimated_bytes: u64,
    /// Number of entries the scan actually processed.
    pub scanned_entries: u64,
    /// True when the scan stopped early at the inventory limit.
    pub scan_truncated: bool,
    /// Special Git state detected: submodules / LFS / sparse / filters are
    /// reported, never silently accepted (spec §7.1, T-34).
    pub special_git_state: Vec<String>,
    pub capture_consistency: CaptureConsistency,
}

fn read_git_text(repo: &Path, args: &[&str]) -> Result<Option<String>, String> {
    let mut command = crate::host_git::command(repo)?;
    let output = command
        .args(args)
        .output()
        .map_err(|error| format!("run Git environment inventory: {error}"))?;
    if output.status.success() {
        Ok(Some(String::from_utf8_lossy(&output.stdout).to_string()))
    } else {
        Ok(None)
    }
}

/// Load the effective local settings for a project: the per-project file if
/// present and valid, otherwise defaults. Invalid files fail LOUDLY to the
/// caller rather than being partially honored.
pub(crate) fn load_project_environment_settings(
    paths: &crate::paths::CodeDwellerPaths,
    project_id: Option<&str>,
) -> Result<ProjectEnvironmentSettings, String> {
    let Some(project_id) = project_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(ProjectEnvironmentSettings::default());
    };
    let dir = crate::worker_workspace::worker_environment_settings_dir(paths);
    let file = dir.join(format!("{}.json", crate::worker_workspace::project_dir_name(project_id)));
    if !file.is_file() {
        return Ok(ProjectEnvironmentSettings::default());
    }
    let body = std::fs::read(&file).map_err(|error| format!("read project environment settings: {error}"))?;
    let settings: ProjectEnvironmentSettings = serde_json::from_slice(&body)
        .map_err(|error| format!("parse project environment settings: {error}"))?;
    validate_settings(&settings)?;
    Ok(settings)
}

/// Exact relative paths only (plan P4 item 7). Anything else is rejected so a
/// settings file can never weaken policy implicitly.
fn validate_settings(settings: &ProjectEnvironmentSettings) -> Result<(), String> {
    let check = |list: &Vec<String>, label: &str| -> Result<(), String> {
        for input in list {
            let path = Path::new(input);
            if input.is_empty()
                || path.is_absolute()
                || input.starts_with('/')
                || input.contains('\\')
                || input
                    .split('/')
                    .any(|component| component == ".." || component.is_empty() || component == ".")
            {
                return Err(format!(
                    "{label} input {:?} must be a relative path without traversal",
                    input
                ));
            }
        }
        Ok(())
    };
    check(&settings.required_inputs, "required")?;
    check(&settings.optional_inputs, "optional")?;
    if settings.execution_capacity_per_project == Some(0) {
        return Err("executionCapacityPerProject must be at least 1".to_string());
    }
    Ok(())
}

/// Persist per-project environment settings (validated). Backend validation
/// is authoritative regardless of what a renderer wrote earlier.
pub(crate) fn save_project_environment_settings(
    paths: &crate::paths::CodeDwellerPaths,
    project_id: &str,
    settings: &ProjectEnvironmentSettings,
) -> Result<(), String> {
    validate_settings(settings)?;
    let dir = crate::worker_workspace::worker_environment_settings_dir(paths);
    std::fs::create_dir_all(&dir).map_err(|error| format!("create settings dir: {error}"))?;
    let file = dir.join(format!("{}.json", crate::worker_workspace::project_dir_name(project_id)));
    let body = serde_json::to_vec_pretty(settings)
        .map_err(|error| format!("serialize project environment settings: {error}"))?;
    std::fs::write(&file, &body).map_err(|error| format!("write project environment settings: {error}"))?;
    Ok(())
}

/// Build the bounded environment plan for a run's delegated scope.
///
/// Read-only apart from nothing: planning never copies, never executes, and
/// never reads file payloads. Inventory uses `git ls-files --others
/// --ignored --exclude-standard` (real Git ignore semantics: local excludes,
/// `.git/info/exclude`, and global `core.excludesFile`), which also guarantees
/// TRACKED files are never hydration candidates.
pub(crate) fn plan_environment(
    repo_root: &Path,
    scope: &str,
    settings: &ProjectEnvironmentSettings,
    limits: &ProvisionalLimits,
    authorization: &InheritanceAuthorization,
) -> Result<EnvironmentPlan, String> {
    let mut plan = EnvironmentPlan {
        policy: settings.policy,
        selections: Vec::new(),
        omissions: Vec::new(),
        blockers: Vec::new(),
        blocker_details: Vec::new(),
        estimated_bytes: 0,
        scanned_entries: 0,
        scan_truncated: false,
        special_git_state: Vec::new(),
        capture_consistency: CaptureConsistency::BestEffort,
    };

    // R3: explicit selections without authorization are refused fail-closed.
    if !authorization.explicit_selections_authorized
        && (!settings.required_inputs.is_empty() || !settings.optional_inputs.is_empty())
    {
        plan.blockers.push(PlanBlocker::PermissionRequired);
        plan.blocker_details.push(
            "explicitly selected ignored inputs require an applicable grant; nothing was selected"
                .to_string(),
        );
    }
    if settings.policy == EnvironmentPolicy::AutomaticBounded
        && !authorization.automatic_inheritance
    {
        // Automatic bounded inheritance of ignored state beyond the explicit
        // selections is a permission-gated capability (spec §8.1, R3).
        plan.blockers.push(PlanBlocker::PermissionRequired);
        plan.blocker_details.push(
            "automatic inheritance of ignored project state requires an applicable grant; only explicitly selected inputs may be inherited"
                .to_string(),
        );
    }

    if settings.policy == EnvironmentPolicy::SourceOnly {
        // Source-only: no implicit ignored-state hydration. Required inputs
        // are still recorded as missing prerequisites, not installers.
        for required in &settings.required_inputs {
            plan.blockers.push(PlanBlocker::MissingLocalInput);
            plan.blocker_details.push(format!(
                "policy is source_only and required input {required} was not requested for inheritance"
            ));
        }
        return Ok(plan);
    }

    // Special Git state detection BEFORE any success claim (spec §7.1).
    if repo_root.join(".gitmodules").is_file() {
        plan.special_git_state.push("submodules present".to_string());
    }
    let mut attribute_texts = Vec::new();
    if let Ok(text) = std::fs::read_to_string(repo_root.join(".gitattributes")) {
        attribute_texts.push(text);
    }
    if !scope.is_empty() {
        if let Ok(text) = std::fs::read_to_string(repo_root.join(scope).join(".gitattributes")) {
            attribute_texts.push(text);
        }
    }
    for text in &attribute_texts {
        if text.contains("filter=lfs") {
            plan.special_git_state
                .push("git-lfs filters configured; LFS content is not fetched".to_string());
        }
        if text.lines().any(|line| {
            line.contains("filter=") && !line.contains("filter=lfs")
        }) {
            plan.special_git_state
                .push("custom clean/smudge filters configured; untrusted filters are never run".to_string());
        }
    }
    if read_git_text(repo_root, &["config", "--get", "core.sparseCheckout"])?
        .map(|value| value.trim() == "true")
        .unwrap_or(false)
    {
        plan.special_git_state
            .push("sparse checkout configured; out-of-cone state is not materialized".to_string());
    }

    // The tracked set: `ls-files --others --ignored` also lists
    // tracked-but-ignored files, but tracked content is never a hydration
    // candidate (spec §8.2). One metadata listing, no stats.
    let tracked: std::collections::HashSet<String> = read_git_text(repo_root, &["ls-files", "-z"])?
        .map(|text| {
            text.split('\0')
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    // Inventory: ignored untracked files under the scope, bounded.
    let mut args: Vec<&str> = vec![
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "-z",
        "--",
    ];
    let scope_arg = scope.to_string();
    if !scope.is_empty() {
        args.push(&scope_arg);
    }
    let listed = read_git_text(repo_root, &args)?
        .ok_or_else(|| "git ls-files failed while building the environment inventory".to_string())?;

    let mut required: BTreeMap<String, bool> = BTreeMap::new();
    for input in &settings.required_inputs {
        required.insert(input.clone(), true);
    }
    for input in &settings.optional_inputs {
        required.entry(input.clone()).or_insert(false);
    }

    let budget_bytes = settings
        .ordinary_copy_budget_bytes
        .unwrap_or(limits.ordinary_copy_budget_bytes);
    let mut over_budget = false;

    // git itself TRAVERSES directory links when listing ignored files, so a
    // listed path may route through a junction into external data (T-12).
    // Every ancestor component of every path is verified no-follow before the
    // final entry is stat-ed; a link ANYWHERE on the path omits the entry.
    // Each unique ancestor directory is verified exactly once.
    let mut verified_parents: std::collections::HashSet<String> = std::collections::HashSet::new();

    for path in listed.split('\0').filter(|p| !p.is_empty()) {
        if plan.scanned_entries >= limits.inheritance_inventory_limit_entries {
            plan.scan_truncated = true;
            plan.blockers.push(PlanBlocker::InventoryLimitExceeded);
            plan.blocker_details.push(format!(
                "the ignored tree has at least {} entries; the scan stopped at the inventory limit instead of continuing unbounded",
                plan.scanned_entries
            ));
            break;
        }
        plan.scanned_entries += 1;

        // Tracked content is never a hydration candidate, whatever git listed.
        if tracked.contains(path) {
            continue;
        }

        let mut escaped = false;
        if let Some(parent) = path.rfind('/').map(|position| &path[..position]) {
            let mut accumulator = String::new();
            for component in parent.split('/') {
                accumulator = if accumulator.is_empty() {
                    component.to_string()
                } else {
                    format!("{accumulator}/{component}")
                };
                if verified_parents.contains(&accumulator) {
                    continue;
                }
                match std::fs::symlink_metadata(repo_root.join(&accumulator)) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        plan.omissions.push((path.to_string(), OmissionReason::Link));
                        escaped = true;
                        break;
                    }
                    Ok(_) => {
                        verified_parents.insert(accumulator.clone());
                    }
                    Err(_) => {
                        plan.omissions
                            .push((path.to_string(), OmissionReason::UnsupportedSemantics));
                        escaped = true;
                        break;
                    }
                }
            }
        }
        if escaped {
            continue;
        }

        let full = repo_root.join(path);
        // Metadata only; never follow links (I-11).
        let metadata = match std::fs::symlink_metadata(&full) {
            Ok(metadata) => metadata,
            Err(_) => {
                plan.omissions.push((path.to_string(), OmissionReason::UnsupportedSemantics));
                continue;
            }
        };
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            plan.omissions.push((path.to_string(), OmissionReason::Link));
            if required.contains_key(path) {
                plan.blockers.push(PlanBlocker::MissingLocalInput);
                plan.blocker_details.push(format!(
                    "required input {path} is a link and cannot be inherited privately"
                ));
            }
            continue;
        }
        if !file_type.is_file() {
            plan.omissions.push((path.to_string(), OmissionReason::UnsupportedSemantics));
            continue;
        }
        let size = metadata.len();
        match required.get(path) {
            Some(&is_required) => {
                if plan.estimated_bytes + size > budget_bytes {
                    if is_required {
                        over_budget = true;
                        plan.blockers.push(PlanBlocker::InheritanceBudgetExceeded);
                        plan.blocker_details.push(format!(
                            "required input {path} ({size} bytes) exceeds the remaining ordinary-copy budget; no partial environment is planned"
                        ));
                        // The plan is blocked; nothing partial is promised.
                        let automatic: Vec<String> = plan
                            .selections
                            .iter()
                            .filter(|entry| !entry.required)
                            .map(|entry| entry.path.clone())
                            .collect();
                        for selected in automatic {
                            if let Some(position) =
                                plan.selections.iter().position(|entry| entry.path == selected)
                            {
                                let entry = plan.selections.remove(position);
                                plan.omissions.push((entry.path, OmissionReason::Budget));
                            }
                        }
                        plan.estimated_bytes = plan
                            .selections
                            .iter()
                            .map(|entry| entry.logical_size)
                            .sum();
                        continue;
                    }
                    plan.omissions.push((path.to_string(), OmissionReason::Budget));
                    continue;
                }
                plan.estimated_bytes += size;
                plan.selections.push(InventoryEntry {
                    path: path.to_string(),
                    logical_size: size,
                    required: is_required,
                });
            }
            None => {
                // R3: automatic bounded inheritance selects ignored content
                // only under an applicable grant. Without one the entry is
                // never selected and never described beyond its existence in
                // the omission record (spec §8.1: no exposure without
                // authorization).
                if !authorization.automatic_inheritance {
                    plan.omissions.push((path.to_string(), OmissionReason::Permission));
                    continue;
                }
                // Automatic bounded inheritance may select eligible content
                // only while the whole selection fits; otherwise nothing is
                // auto-hydrated (spec §8.2: no arbitrary prefix).
                if plan.estimated_bytes + size > budget_bytes {
                    over_budget = true;
                } else {
                    plan.estimated_bytes += size;
                    plan.selections.push(InventoryEntry {
                        path: path.to_string(),
                        logical_size: size,
                        required: false,
                    });
                }
            }
        }
    }

    if over_budget && !plan.blockers.contains(&PlanBlocker::InheritanceBudgetExceeded) {
        plan.blockers.push(PlanBlocker::InheritanceBudgetExceeded);
        plan.blocker_details.push(format!(
            "the automatic selection exceeds the {}-byte ordinary-copy budget; automatic hydration is skipped entirely (no arbitrary partial copy)",
            budget_bytes
        ));
        // An over-budget automatic selection plans NOTHING automatically.
        let automatic: Vec<String> = plan
            .selections
            .iter()
            .filter(|entry| !entry.required)
            .map(|entry| entry.path.clone())
            .collect();
        for path in automatic {
            if let Some(position) = plan.selections.iter().position(|entry| entry.path == path) {
                let entry = plan.selections.remove(position);
                plan.omissions.push((entry.path, OmissionReason::Budget));
            }
        }
        plan.estimated_bytes = plan
            .selections
            .iter()
            .map(|entry| entry.logical_size)
            .sum();
    }

    // Required inputs missing from the parent at all: missing prerequisites,
    // never a reason to run an installer (spec §8.2).
    for required in &settings.required_inputs {
        if !plan.selections.iter().any(|entry| &entry.path == required)
            && !plan.omissions.iter().any(|(path, _)| path == required)
            && !plan
                .blocker_details
                .iter()
                .any(|detail| detail.contains(required.as_str()))
        {
            plan.blockers.push(PlanBlocker::MissingLocalInput);
            plan.blocker_details.push(format!(
                "required input {required} does not exist in the parent workspace"
            ));
        }
    }

    Ok(plan)
}

/// Environment record axis on the workspace meta (spec §15.2). Absent on
/// legacy records = unknown; never a readiness claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EnvironmentState {
    #[default]
    Planning,
    Blocked,
    Failed,
    Cancelled,
    Prepared,
}

/// Distinct preparation failure causes (R8; spec §15.3). Ordinary copy
/// failures are NEVER retried as instability and NEVER relabelled
/// unstable_parent_capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PreparationFailureKind {
    DiskFull,
    PermissionDenied,
    CopyFailed,
    Cancelled,
    UnstableCapture,
    Collision,
    VerificationFailed,
    InsufficientFreeSpace,
}

/// Classify a filesystem error from the copy phase (R8). Windows codes:
/// 112 = ERROR_DISK_FULL, 5 = ERROR_ACCESS_DENIED, 32/33 = sharing/lock
/// violations (a live writer, not a broken disk).
fn classify_copy_error(error: &std::io::Error) -> PreparationFailureKind {
    match error.raw_os_error() {
        Some(112) => PreparationFailureKind::DiskFull,
        Some(5) => PreparationFailureKind::PermissionDenied,
        _ => PreparationFailureKind::CopyFailed,
    }
}

// ---- P5 host admission runtime (R5/R6/R7) -------------------------------
// Small, host-managed, cancellable: bounded permits, atomic volume
// reservations, and a cancellation registry. No planner, no work graph, no
// serialized mutexes on disk (plan §3.2). Lock-order contract: callers must
// NOT hold a session or per-repo integration lock while waiting here, and
// cancellation never waits on a permit or lease it is cancelling.

/// Cancellation handle for one run's preparation attempt (R7).
#[derive(Debug, Clone)]
pub(crate) struct PreparationCancel(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl PreparationCancel {
    fn is_cancelled(&self) -> bool {
        self.0
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

static PREPARATION_CANCELS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, PreparationCancel>>,
> = std::sync::OnceLock::new();
static ACTIVE_PREPARATIONS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashSet<String>>,
> = std::sync::OnceLock::new();

fn preparation_cancels() -> &'static std::sync::Mutex<std::collections::HashMap<String, PreparationCancel>> {
    PREPARATION_CANCELS.get_or_init(Default::default)
}

fn active_preparations() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    ACTIVE_PREPARATIONS.get_or_init(Default::default)
}

/// Register a preparation attempt (R7 lifecycle): a cancellation flag under
/// the run id becomes reachable and STAYS reachable until the attempt exits,
/// so a queued OR running attempt is cancellable through the normal path.
/// A retry after a finished attempt starts with fresh state because the exit
/// removed the old entry.
fn register_preparation(run_id: &str) -> PreparationCancel {
    let mut cancels = preparation_cancels().lock().unwrap();
    let cancel = PreparationCancel(Default::default());
    cancels.insert(run_id.to_string(), cancel.clone());
    cancel
}

/// Remove the run's registration exactly once (idempotent). Called when the
/// attempt terminates so no stale entry remains.
fn unregister_preparation(run_id: &str) {
    preparation_cancels().lock().unwrap().remove(run_id);
    active_preparations().lock().unwrap().remove(run_id);
}

/// True only while a preparation attempt is queued or running. A remembered
/// pre-start cancellation request does not count as an active attempt.
pub(crate) fn preparation_active(run_id: &str) -> bool {
    active_preparations().lock().unwrap().contains(run_id)
}

/// Wait for a live preparation to leave the registry. Callers must invoke
/// this before taking session/integration locks so cancellation can make
/// progress without lock inversion.
pub(crate) fn wait_for_preparation_end(
    run_id: &str,
    timeout: std::time::Duration,
) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while preparation_active(run_id) {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    true
}

fn lifecycle_allows_publication(
    paths: &crate::paths::CodeDwellerPaths,
    run_id: &str,
) -> Result<bool, String> {
    let Some(meta) = crate::worker_workspace::load_meta(paths, run_id)? else {
        return Ok(false);
    };
    if !matches!(
        meta.state,
        crate::worker_workspace::WorkspaceState::Active
            | crate::worker_workspace::WorkspaceState::Correcting
    ) {
        return Ok(false);
    }
    let run = match crate::sessions::read_agent_run(paths, run_id) {
        Ok(Some(run)) => run,
        Ok(None) => {
            #[cfg(test)]
            {
                // Unit environment fixtures intentionally omit a full
                // persisted run session. Production never treats missing
                // lifecycle ownership as publishable.
                return Ok(true);
            }
            #[cfg(not(test))]
            {
                return Ok(false);
            }
        }
        Err(error) => {
            #[cfg(test)]
            {
                let _ = error;
                return Ok(true);
            }
            #[cfg(not(test))]
            {
                return Err(format!(
                    "read worker lifecycle before environment publication: {error:?}"
                ));
            }
        }
    };
    Ok(!matches!(
        run.status,
        crate::sessions::RunStatus::Stopped
            | crate::sessions::RunStatus::TakenOver
            | crate::sessions::RunStatus::Completed
            | crate::sessions::RunStatus::ReadyForReview
            | crate::sessions::RunStatus::Failed
    ))
}

/// RAII registration: the run stays cancellable for the attempt's whole
/// lifetime and is unregistered exactly once on every exit path.
struct PreparationRegistration {
    run_id: String,
}

impl Drop for PreparationRegistration {
    fn drop(&mut self) {
        unregister_preparation(&self.run_id);
    }
}

/// Request cancellation of a run's preparation. NONBLOCKING: it only sets a
/// flag. Returns true when a live (queued or running) attempt was reached.
/// When nothing is live it returns false and records nothing, so lifecycle
/// operations cannot leave a stale cancellation that poisons a future retry.
pub(crate) fn request_preparation_cancellation(run_id: &str) -> bool {
    let cancels = preparation_cancels().lock().unwrap();
    match cancels.get(run_id) {
        Some(cancel) => {
            cancel
                .0
                .store(true, std::sync::atomic::Ordering::Relaxed);
            true
        }
        None => false,
    }
}

fn take_preparation_cancel(run_id: &str) -> PreparationCancel {
    register_preparation(run_id)
}

/// RAII admission permit (R5): bounds simultaneous full-tree preparations to
/// `active_full_tree_preparations_per_host`. The wait is cancellation-aware:
/// a queued preparation whose cancellation is requested stops waiting
/// promptly instead of blocking forever.
#[derive(Debug)]
pub(crate) struct PreparationPermit {
    _private: (),
}

#[derive(Debug, Default)]
struct PreparationPermitState {
    held: usize,
    next_ticket: u64,
    queue: std::collections::VecDeque<u64>,
}

static PREPARATION_PERMIT: std::sync::OnceLock<
    (std::sync::Mutex<PreparationPermitState>, std::sync::Condvar),
> = std::sync::OnceLock::new();

impl Drop for PreparationPermit {
    fn drop(&mut self) {
        let (mutex, condvar) = PREPARATION_PERMIT.get_or_init(|| {
            (
                std::sync::Mutex::new(PreparationPermitState::default()),
                std::sync::Condvar::new(),
            )
        });
        let mut state = mutex.lock().unwrap();
        state.held = state.held.saturating_sub(1);
        condvar.notify_all();
    }
}

fn acquire_preparation_permit(
    cancel: &PreparationCancel,
    max_permits: usize,
) -> Result<PreparationPermit, PreparationFailureKind> {
    let max = max_permits.max(1);
    let (mutex, condvar) = PREPARATION_PERMIT.get_or_init(|| {
        (
            std::sync::Mutex::new(PreparationPermitState::default()),
            std::sync::Condvar::new(),
        )
    });
    let mut state = mutex.lock().unwrap();
    let ticket = state.next_ticket;
    state.next_ticket = state.next_ticket.wrapping_add(1);
    state.queue.push_back(ticket);
    loop {
        if cancel.is_cancelled() {
            if let Some(position) = state.queue.iter().position(|queued| *queued == ticket) {
                state.queue.remove(position);
            }
            condvar.notify_all();
            return Err(PreparationFailureKind::Cancelled);
        }
        if state.held < max && state.queue.front().copied() == Some(ticket) {
            state.queue.pop_front();
            state.held += 1;
            condvar.notify_all();
            return Ok(PreparationPermit { _private: () });
        }
        // Bounded wait so the cancellation flag is polled promptly.
        let (guard, _) = condvar
            .wait_timeout(state, std::time::Duration::from_millis(100))
            .unwrap();
        state = guard;
    }
}

#[cfg(test)]
pub(crate) fn hold_preparation_permit_for_test(max_permits: usize) -> PreparationPermit {
    acquire_preparation_permit(
        &PreparationCancel(Default::default()),
        max_permits,
    )
    .expect("test preparation permit is available")
}

/// RAII per-volume byte reservation (R6). Reservations are atomic across
/// concurrent preparations: free space is read and the registry mutated
/// under one critical section, so two workers can never reserve the same
/// capacity independently.
#[derive(Debug)]
pub(crate) struct VolumeReservation {
    volume: String,
    bytes: u64,
}

impl Drop for VolumeReservation {
    fn drop(&mut self) {
        let mut reservations = VOLUME_RESERVATIONS
            .get_or_init(Default::default)
            .lock()
            .unwrap();
        if let Some(outstanding) = reservations.get_mut(&self.volume) {
            *outstanding = outstanding.saturating_sub(self.bytes);
            if *outstanding == 0 {
                reservations.remove(&self.volume);
            }
        }
    }
}

static VOLUME_RESERVATIONS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, u64>>,
> = std::sync::OnceLock::new();

/// Deterministic instability injection (tests only).
#[cfg(test)]
static TEST_INSTABILITY_FOR: std::sync::OnceLock<std::sync::Mutex<Option<String>>> =
    std::sync::OnceLock::new();

/// Live progress counters (tests only): (files copied, files published) per
/// run, so concurrency tests can prove an attempt ENTERED copy/publication
/// work before cancelling it.
#[cfg(test)]
static PREPARATION_PROGRESS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, (u32, u32)>>,
> = std::sync::OnceLock::new();

/// Deterministic lifecycle-race hook: when armed for a run, publication pauses
/// immediately after its first successful install until the normal production
/// cancellation flag is set. This lets lifecycle tests prove Stop/Takeover/
/// Accept can reach a publisher that already owns/mutated the checkout rather
/// than merely racing a very fast fixture.
#[cfg(test)]
static PAUSE_AFTER_FIRST_PUBLICATION_FOR: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashSet<String>>,
> = std::sync::OnceLock::new();

#[cfg(test)]
pub(crate) fn pause_after_first_publication_for_test(run_id: &str) {
    PAUSE_AFTER_FIRST_PUBLICATION_FOR
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .insert(run_id.to_string());
}

#[cfg(test)]
fn maybe_pause_after_first_publication(run_id: &str, cancel: &PreparationCancel) {
    let armed = PAUSE_AFTER_FIRST_PUBLICATION_FOR
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .contains(run_id);
    if !armed {
        return;
    }
    // Bounded, because this parks a preparation while it holds the host
    // admission permit. Unbounded, a cancel that never arrives does not fail
    // the test that armed it — it wedges the whole binary, quietly, at a
    // hundred milliseconds of polling per waiter. A ceiling turns that into a
    // named panic in the test responsible, in seconds.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !cancel.is_cancelled() {
        assert!(
            std::time::Instant::now() < deadline,
            "preparation for {run_id} was parked for the test and never cancelled; \
             it holds the host admission permit, so waiting longer would stall the suite"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    PAUSE_AFTER_FIRST_PUBLICATION_FOR
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .remove(run_id);
}

#[cfg(test)]
fn note_progress(run_id: &str, copied: bool, published: bool) {
    let mut progress = PREPARATION_PROGRESS
        .get_or_init(Default::default)
        .lock()
        .unwrap();
    let entry = progress.entry(run_id.to_string()).or_insert((0, 0));
    if copied {
        entry.0 += 1;
    }
    if published {
        entry.1 += 1;
    }
}

/// Live progress of a run's latest attempt (tests only).
#[cfg(test)]
pub(crate) fn preparation_progress(run_id: &str) -> (u32, u32) {
    PREPARATION_PROGRESS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .get(run_id)
        .copied()
        .unwrap_or((0, 0))
}

#[cfg(test)]
fn test_instability_requested(run_id: &str) -> bool {
    let flag = TEST_INSTABILITY_FOR
        .get_or_init(Default::default)
        .lock()
        .unwrap();
    // NOT cleared on use: the instability persists across retries, which is
    // exactly the pathological case the type must report truthfully.
    flag.as_deref() == Some(run_id)
}

/// Reserve `needed_bytes` on `volume`. `free_space_override` exists ONLY for
/// deterministic tests; production passes `None` (real probe). The refusal
/// is typed and leaves no reservation behind.
pub(crate) fn reserve_volume_space(
    volume: &str,
    needed_bytes: u64,
    reserve_bytes: u64,
    free_space_override: Option<u64>,
) -> Result<VolumeReservation, PreparationFailureKind> {
    let mut reservations = VOLUME_RESERVATIONS
        .get_or_init(Default::default)
        .lock()
        .unwrap();
    let free = free_space_override
        .or_else(|| volume_free_space_bytes(std::path::Path::new(volume)))
        .ok_or(PreparationFailureKind::InsufficientFreeSpace)?;
    let already_reserved = reservations.get(volume).copied().unwrap_or(0);
    let available = free.saturating_sub(already_reserved);
    let required = needed_bytes.saturating_add(reserve_bytes);
    if available < required {
        return Err(PreparationFailureKind::InsufficientFreeSpace);
    }
    reservations.insert(volume.to_string(), already_reserved + needed_bytes);
    Ok(VolumeReservation {
        volume: volume.to_string(),
        bytes: needed_bytes,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct EnvironmentRecord {
    pub state: EnvironmentState,
    pub policy: EnvironmentPolicy,
    /// Plan file name relative to the workspace metadata dir (full inventory
    /// retrievable by reference, never re-injected into model context).
    pub plan_ref: Option<String>,
    pub blockers: Vec<PlanBlocker>,
    pub blocker_details: Vec<String>,
    pub estimated_bytes: u64,
    pub capture_consistency: CaptureConsistency,
    /// Content-identity of the prepared generation (inventory + backend +
    /// verification method; content is not fully hashed — §9.3).
    pub generation_id: Option<String>,
    /// R8: distinct cause of the latest failure, never relabelled.
    pub failure_kind: Option<PreparationFailureKind>,
    pub updated_at: String,
}

const WORKSPACE_ENVIRONMENTS_DIR: &str = "workspace-environments";
static WORKSPACE_ENVIRONMENT_STORE_LOCK: std::sync::LazyLock<std::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(()));

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceEnvironmentEvidence {
    workspace: crate::workspace_assignment::WorkspaceRef,
    record: EnvironmentRecord,
}

fn workspace_environment_path(
    paths: &crate::paths::CodeDwellerPaths,
    workspace: &crate::workspace_assignment::WorkspaceRef,
) -> std::path::PathBuf {
    paths
        .data_root
        .join(WORKSPACE_ENVIRONMENTS_DIR)
        .join(format!("{}-{}.json", workspace.workspace_id, workspace.incarnation))
}

pub(crate) fn load_workspace_environment_record(
    paths: &crate::paths::CodeDwellerPaths,
    workspace: &crate::workspace_assignment::WorkspaceRef,
) -> Result<Option<EnvironmentRecord>, String> {
    let path = workspace_environment_path(paths, workspace);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("read workspace environment evidence: {error}")),
    };
    let evidence: WorkspaceEnvironmentEvidence = serde_json::from_slice(&bytes)
        .map_err(|error| format!("decode workspace environment evidence: {error}"))?;
    if evidence.workspace != *workspace {
        return Err("workspace environment evidence belongs to a different workspace incarnation".to_string());
    }
    Ok(Some(evidence.record))
}

fn publish_workspace_environment_record(
    paths: &crate::paths::CodeDwellerPaths,
    workspace: &crate::workspace_assignment::WorkspaceRef,
    record: &EnvironmentRecord,
) -> Result<(), String> {
    let _store_guard = WORKSPACE_ENVIRONMENT_STORE_LOCK
        .lock()
        .map_err(|_| "workspace environment evidence lock is poisoned".to_string())?;
    let path = workspace_environment_path(paths, workspace);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create workspace environment evidence dir: {error}"))?;
    }
    let body = serde_json::to_vec_pretty(&WorkspaceEnvironmentEvidence {
        workspace: workspace.clone(),
        record: record.clone(),
    })
    .map_err(|error| format!("encode workspace environment evidence: {error}"))?;
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, body)
        .map_err(|error| format!("write workspace environment evidence: {error}"))?;
    replace_workspace_environment_record(&temp, &path)
        .map_err(|error| format!("publish workspace environment evidence: {error}"))?;
    Ok(())
}

/// Atomically replace workspace-owned environment evidence. Windows
/// `std::fs::rename` refuses to overwrite an existing file, but environment
/// generations are expected to advance. Use the same replace-existing
/// semantics as other durable stores so a second preparation updates evidence
/// instead of failing after its first successful publication.
fn replace_workspace_environment_record(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), std::io::Error> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let source: Vec<u16> = crate::paths::strip_windows_verbatim_prefix(source.to_path_buf())
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let destination: Vec<u16> =
            crate::paths::strip_windows_verbatim_prefix(destination.to_path_buf())
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
        if unsafe {
            MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } != 0
        {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(source, destination)
    }
}

/// Workspace-owned environment identity consumed by execution permits. A
/// shared external checkout needs no source-to-source hydration: its material
/// state already lives in that workspace. Private preparation still keeps its
/// run-local journal for recovery, but publishes the resulting generation here
/// so execution identity follows the workspace rather than worker metadata.
pub(crate) fn resolve_workspace_environment_identity(
    paths: &crate::paths::CodeDwellerPaths,
    workspace: &crate::workspace_assignment::WorkspaceRef,
    compatibility_owner: &str,
) -> Result<(String, Option<String>), String> {
    let identity = format!("{}:{}", workspace.workspace_id, workspace.incarnation);
    if let Some(record) = load_workspace_environment_record(paths, workspace)? {
        return Ok((identity, record.generation_id));
    }
    // Compatibility bridge for a private workspace prepared before the F3
    // workspace-owned evidence file existed. This does not establish workspace
    // identity; it only migrates the already-recorded generation on read.
    if let Some(meta) = crate::worker_workspace::load_meta(paths, compatibility_owner)? {
        if let Some(record) = meta.environment.as_ref() {
            if record.generation_id.is_some() {
                let _ = publish_workspace_environment_record(paths, workspace, record);
                return Ok((identity, record.generation_id.clone()));
            }
        }
    }
    Ok((identity, None))
}

fn in_place_workspace_environment_record(
    paths: &crate::paths::CodeDwellerPaths,
    assignment: &crate::workspace_assignment::ResolvedExecutionAssignment,
) -> Result<EnvironmentRecord, String> {
    let settings = load_project_environment_settings(paths, assignment.project_id.as_deref())?;
    let generation_id = sha256_hex(
        format!(
            "workspace={}\nincarnation={}\nbackend=in-place\n",
            assignment.workspace.workspace_id, assignment.workspace.incarnation
        )
        .as_bytes(),
    );
    let record = EnvironmentRecord {
        state: EnvironmentState::Prepared,
        policy: settings.policy,
        plan_ref: None,
        blockers: Vec::new(),
        blocker_details: Vec::new(),
        estimated_bytes: 0,
        capture_consistency: CaptureConsistency::BestEffort,
        generation_id: Some(generation_id),
        failure_kind: None,
        updated_at: crate::worker_workspace::now_stamp_public(),
    };
    publish_workspace_environment_record(paths, &assignment.workspace, &record)?;
    Ok(record)
}

/// Plan a run's environment: read-only inventory + persisted reviewable plan.
/// No copying, no commands, no network (plan P4 acceptance). Fail-closed on
/// authorization: automatic inheritance is planned only under a grant.
#[cfg(test)]
pub(crate) fn plan_worker_environment(
    paths: &crate::paths::CodeDwellerPaths,
    run_id: &str,
) -> Result<EnvironmentRecord, String> {
    plan_worker_environment_with(paths, run_id, &InheritanceAuthorization::default())
}

/// Planning with an explicit authorization (resolved by the caller from the
/// existing permission broker via [`resolve_inheritance_authorization`]).
pub(crate) fn plan_worker_environment_with(
    paths: &crate::paths::CodeDwellerPaths,
    run_id: &str,
    authorization: &InheritanceAuthorization,
) -> Result<EnvironmentRecord, String> {
    let Some(meta) = crate::worker_workspace::load_meta(paths, run_id)? else {
        let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, run_id)
            .map_err(|error| format!("resolve workspace environment assignment: {error:?}"))?;
        if matches!(
            assignment.placement,
            crate::workspace_assignment::WorkspacePlacement::MainDirect
                | crate::workspace_assignment::WorkspacePlacement::MainIsolated
                | crate::workspace_assignment::WorkspacePlacement::SharedParent
        ) {
            return in_place_workspace_environment_record(paths, &assignment);
        }
        return Err(format!("run {run_id} has no materializable private workspace"));
    };
    if meta.state == crate::worker_workspace::WorkspaceState::Released {
        return Err(format!("run {run_id} workspace is released"));
    }
    let settings = load_project_environment_settings(paths, meta.project_id.as_deref())?;
    let plan = plan_environment(
        std::path::Path::new(&meta.repo_root),
        &meta.scope(),
        &settings,
        &ProvisionalLimits::default(),
        authorization,
    )?;

    // Persist the full plan as bounded owned metadata, retrievable by ref.
    let plan_dir = crate::worker_workspace::meta_dir(paths, run_id).join("environment");
    std::fs::create_dir_all(&plan_dir)
        .map_err(|error| format!("create environment plan dir: {error}"))?;
    let attempt = std::fs::read_dir(&plan_dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with("plan-attempt-"))
                .count()
                + 1
        })
        .unwrap_or(1);
    let plan_file = format!("plan-attempt-{attempt}.json");
    let body = serde_json::to_vec_pretty(&plan)
        .map_err(|error| format!("serialize environment plan: {error}"))?;
    std::fs::write(plan_dir.join(&plan_file), &body)
        .map_err(|error| format!("write environment plan: {error}"))?;

    let record = EnvironmentRecord {
        state: if plan.blockers.is_empty() {
            EnvironmentState::Planning
        } else {
            EnvironmentState::Blocked
        },
        policy: plan.policy,
        plan_ref: Some(format!("environment/{plan_file}")),
        blockers: plan.blockers.clone(),
        blocker_details: plan.blocker_details.clone(),
        estimated_bytes: plan.estimated_bytes,
        capture_consistency: plan.capture_consistency,
        generation_id: None,
        failure_kind: None,
        updated_at: crate::worker_workspace::now_stamp_public(),
    };
    save_environment_record(paths, run_id, &record)?;
    Ok(record)
}

/// Persist an environment record onto the workspace meta.
pub(crate) fn save_environment_record(
    paths: &crate::paths::CodeDwellerPaths,
    run_id: &str,
    record: &EnvironmentRecord,
) -> Result<(), String> {
    let Some(mut meta) = crate::worker_workspace::load_meta(paths, run_id)? else {
        return Err(format!("run {run_id} has no worker workspace"));
    };
    meta.environment = Some(record.clone());
    crate::worker_workspace::save_meta(paths, &meta)?;
    if let Ok(crate::workspace_assignment::EffectiveWorkspace::Assigned(resolved)) =
        crate::workspace_assignment::resolve_effective_workspace(paths, run_id, None)
    {
        publish_workspace_environment_record(paths, &resolved.effective_workspace, record)?;
    }
    Ok(())
}

// ---- P5: transactional private copying with recoverable publication ------

/// One journalled preparation entry: durable per-path identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct JournalEntry {
    path: String,
    size: u64,
    copied: bool,
    published: bool,
    /// SHA-256 of the copied content (R11: same-sized changes are visible).
    hash: Option<String>,
    /// Whether the plan marked this entry required (needed to recompute the
    /// generation identity during recovery; R9-repair).
    required: bool,
}

/// Durable journal for one preparation attempt (spec §9/§18: a crash can
/// always classify every path as not-yet-copied, copied-unpublished, or
/// published; a successful Git/fs step is never the only evidence).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PreparationJournal {
    attempt: u32,
    run_id: String,
    backend: String,
    selections: Vec<JournalEntry>,
    budget_bytes: u64,
    copied_bytes: u64,
    failure: Option<String>,
    /// R8: distinct failure cause, persisted with the journal.
    failure_kind: Option<PreparationFailureKind>,
    /// R11: the generation identity this attempt is building.
    generation_id: Option<String>,
    /// True once every entry was published into the checkout and verified.
    publication_complete: bool,
    /// R10-repair: the attempt installed SOME entries but did not complete.
    /// The journal then records exactly what remains, and the environment
    /// must never be treated as Prepared from it.
    partial_generation: bool,
}

impl PreparationJournal {
    fn load(dir: &Path, attempt: u32) -> Option<Self> {
        let body = std::fs::read(dir.join(format!("preparation-attempt-{attempt}.journal.json"))).ok()?;
        serde_json::from_slice(&body).ok()
    }

    fn save(&self, dir: &Path) -> Result<(), String> {
        let path = dir.join(format!("preparation-attempt-{}.journal.json", self.attempt));
        let body = serde_json::to_vec_pretty(self)
            .map_err(|error| format!("serialize preparation journal: {error}"))?;
        let tmp = dir.join(format!(
            "preparation-attempt-{}.journal.json.tmp",
            self.attempt
        ));
        std::fs::write(&tmp, &body).map_err(|error| format!("write preparation journal: {error}"))?;
        std::fs::rename(&tmp, &path).map_err(|error| format!("commit preparation journal: {error}"))?;
        Ok(())
    }
}

/// Coarse volume free-space probe for the reserve check (spec §13.3).
/// `None` = the platform probe is unavailable; the reserve is then recorded
/// as unverified rather than guessed.
pub(crate) fn volume_free_space_bytes(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut free: u64 = 0;
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), std::ptr::null_mut(), std::ptr::null_mut(), &mut free) };
        if ok != 0 { Some(free) } else { None }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(data);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// Stream-copy a file while hashing its content (R11): same-sized changes
/// produce a different hash. Returns the copied byte count and the content
/// hash.
fn copy_file_hashed(source: &Path, destination: &Path) -> Result<(u64, String), std::io::Error> {
    use sha2::Digest;
    use std::io::{Read, Write};
    let mut input = std::fs::File::open(source)?;
    let mut output = std::fs::File::create(destination)?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        output.write_all(&buffer[..read])?;
        total += read as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    Ok((total, hex))
}

/// Hash a file's content (streaming, bounded read loop).
fn hash_file(path: &Path) -> Result<String, std::io::Error> {
    use sha2::Digest;
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_digest(&hasher))
}

fn hex_digest(hasher: &sha2::Sha256) -> String {
    use sha2::Digest;
    let digest = hasher.clone().finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// Environment generation identity (spec §9.3): the selected inventory WITH
/// PER-ENTRY CONTENT HASHES (R11: same-sized changed content yields a
/// different identity), source association, backend, and verification
/// method. This identity is what later validation/evidence/cache logic keys
/// on (P9), so it must move whenever inherited content moves.
fn generation_identity(
    run_id: &str,
    repo_root: &str,
    selections: &[(String, u64, bool, String)],
) -> String {
    let mut canonical = String::new();
    canonical.push_str(&format!("run={run_id}\n"));
    canonical.push_str(&format!("repo={repo_root}\n"));
    canonical.push_str("backend=private-copy\nrecipe=none\n");
    canonical.push_str("verification=sha256-content\n");
    let mut sorted: Vec<&(String, u64, bool, String)> = selections.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, size, required, hash) in sorted {
        canonical.push_str(&format!("{path}\t{size}\t{required}\t{hash}\n"));
    }
    sha256_hex(canonical.as_bytes())
}

/// Identity inputs from journal selections (recovery can recompute the
/// generation identity from VERIFIED content because the journal now
/// carries the requiredness of every entry).
fn identity_inputs(selections: &[JournalEntry]) -> Vec<(String, u64, bool, String)> {
    selections
        .iter()
        .map(|entry| {
            (
                entry.path.clone(),
                entry.size,
                entry.required,
                entry.hash.clone().unwrap_or_default(),
            )
        })
        .collect()
}

/// Prepare the planned environment by bounded private copying into the
/// worker's checkout (plan P5). No commands run, nothing downloads, and no
/// hardlinks or parent links are ever created. Publication is journalled;
/// a failed or cancelled attempt never leaves a "prepared" claim behind and
/// never overwrites worker-created or tracked content.
#[cfg(test)]
pub(crate) fn prepare_environment(
    paths: &crate::paths::CodeDwellerPaths,
    run_id: &str,
) -> Result<EnvironmentRecord, String> {
    prepare_environment_full(
        paths,
        run_id,
        &ProvisionalLimits::default(),
        &InheritanceAuthorization::default(),
    )
}

/// Prepare with explicit limits (tests and future per-project authorization).
pub(crate) fn prepare_environment_with_limits(
    paths: &crate::paths::CodeDwellerPaths,
    run_id: &str,
    limits: &ProvisionalLimits,
) -> Result<EnvironmentRecord, String> {
    prepare_environment_full(paths, run_id, limits, &InheritanceAuthorization::default())
}

/// The full preparation entry point: limits + inheritance authorization.
pub(crate) fn prepare_environment_full(
    paths: &crate::paths::CodeDwellerPaths,
    run_id: &str,
    limits: &ProvisionalLimits,
    authorization: &InheritanceAuthorization,
) -> Result<EnvironmentRecord, String> {
    prepare_environment_impl(paths, run_id, limits, authorization)
}

/// PRODUCTION preparation entry point: resolves the inheritance
/// authorization through the EXISTING permission broker using the run's
/// trusted parent session (never model/worker arguments). This is the only
/// caller a UI/lifecycle surface should use; the `_full` variant exists for
/// tests that inject explicit authorization.
pub(crate) fn prepare_environment_authorized(
    app: &tauri::AppHandle,
    paths: &crate::paths::CodeDwellerPaths,
    run_id: &str,
) -> Result<EnvironmentRecord, String> {
    use tauri::Manager;
    let broker = app.try_state::<crate::permissions::PermissionBrokerState>();
    let authorization = resolve_run_inheritance_authorization(
        paths,
        run_id,
        broker.as_deref(),
    )?;
    prepare_environment_full(
        paths,
        run_id,
        &ProvisionalLimits::default(),
        &authorization,
    )
}

/// PRODUCTION planning entry point: same trusted authorization resolution as
/// [`prepare_environment_authorized`].
pub(crate) fn plan_worker_environment_authorized(
    app: &tauri::AppHandle,
    paths: &crate::paths::CodeDwellerPaths,
    run_id: &str,
) -> Result<EnvironmentRecord, String> {
    use tauri::Manager;
    let broker = app.try_state::<crate::permissions::PermissionBrokerState>();
    let authorization = resolve_run_inheritance_authorization(
        paths,
        run_id,
        broker.as_deref(),
    )?;
    plan_worker_environment_with(paths, run_id, &authorization)
}

fn prepare_environment_impl(
    paths: &crate::paths::CodeDwellerPaths,
    run_id: &str,
    limits: &ProvisionalLimits,
    authorization: &InheritanceAuthorization,
) -> Result<EnvironmentRecord, String> {
    let Some(meta) = crate::worker_workspace::load_meta(paths, run_id)? else {
        let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, run_id)
            .map_err(|error| format!("resolve workspace environment assignment: {error:?}"))?;
        if matches!(
            assignment.placement,
            crate::workspace_assignment::WorkspacePlacement::MainDirect
                | crate::workspace_assignment::WorkspacePlacement::MainIsolated
                | crate::workspace_assignment::WorkspacePlacement::SharedParent
        ) {
            return in_place_workspace_environment_record(paths, &assignment);
        }
        return Err(format!("run {run_id} has no materializable private workspace"));
    };
    if meta.state == crate::worker_workspace::WorkspaceState::Released {
        return Err(format!("run {run_id} workspace is released"));
    }
    // Reuse within the same worker — but ONLY after revalidation (R11): the
    // checkout materialization must still match the generation identity AND
    // the parent inputs must be unchanged. A same-sized content change on
    // either side forces a fresh plan + preparation; the stale identity is
    // never silently reused by later validation/evidence logic.
    if let Some(existing) = &meta.environment {
        if existing.state == EnvironmentState::Prepared {
            if let Some(revalidated) = revalidate_prepared_environment(paths, &meta, existing)? {
                return Ok(revalidated);
            }
            // Falls through to a fresh preparation below.
        }
    }

    // R5/R7: admission BEFORE any other work; the bounded wait is
    // cancellation-aware and NO session/integration lock is held here.
    // R3-repair: the permit count honors the limits SUPPLIED TO THIS
    // ATTEMPT, not a global default. The registration keeps the run
    // cancellable (queued or running) until the attempt exits.
    // One preparation owns a run at a time. Without this per-run admission,
    // two callers for the same run could replace each other's cancellation
    // handle and the first RAII drop could unregister the second attempt.
    // Cross-run concurrency is still governed by the host permit below.
    if !active_preparations()
        .lock()
        .unwrap()
        .insert(run_id.to_string())
    {
        return Err(format!(
            "environment preparation is already active for run {run_id}"
        ));
    }
    let cancel = take_preparation_cancel(run_id);
    let _registration = PreparationRegistration {
        run_id: run_id.to_string(),
    };
    let max_permits = usize::try_from(limits.active_full_tree_preparations_per_host).unwrap_or(1);
    let _permit = acquire_preparation_permit(&cancel, max_permits).map_err(|kind| {
        format!("preparation did not start: {kind:?}")
    })?;

    let settings = load_project_environment_settings(paths, meta.project_id.as_deref())?;
    let repo_root = std::path::PathBuf::from(&meta.repo_root);
    let checkout = std::path::PathBuf::from(&meta.worktree_path);

    // Fresh plan for this attempt (identity recheck at preparation time),
    // persisted so the executed plan is reviewable.
    let plan = plan_environment(
        &repo_root,
        &meta.scope(),
        &settings,
        limits,
        authorization,
    )?;
    let fresh_plan_ref: Option<String> = {
        let plan_dir = crate::worker_workspace::meta_dir(paths, run_id).join("environment");
        std::fs::create_dir_all(&plan_dir)
            .map_err(|error| format!("create environment dir: {error}"))?;
        let plan_attempt = std::fs::read_dir(&plan_dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| {
                        entry.file_name().to_string_lossy().starts_with("plan-attempt-")
                    })
                    .count()
                    + 1
            })
            .unwrap_or(1);
        let plan_file = format!("plan-attempt-{plan_attempt}.json");
        let body = serde_json::to_vec_pretty(&plan)
            .map_err(|error| format!("serialize environment plan: {error}"))?;
        std::fs::write(plan_dir.join(&plan_file), &body)
            .map_err(|error| format!("write environment plan: {error}"))?;
        Some(format!("environment/{plan_file}"))
    };
    if plan.blockers.is_empty() && plan.selections.is_empty() && settings.policy == EnvironmentPolicy::SourceOnly
    {
        let record = EnvironmentRecord {
            state: EnvironmentState::Blocked,
            policy: settings.policy,
            plan_ref: fresh_plan_ref,
            blockers: vec![PlanBlocker::MissingLocalInput],
            blocker_details: vec!["source_only policy: no inheritance requested".to_string()],
            estimated_bytes: 0,
            capture_consistency: CaptureConsistency::BestEffort,
            generation_id: None,
            failure_kind: None,
            updated_at: crate::worker_workspace::now_stamp_public(),
        };
        save_environment_record(paths, run_id, &record)?;
        return Ok(record);
    }

    // A blocked plan never reaches the copy phase: no attempt directory, no
    // reservation, no publication (R3/R5/R8).
    if !plan.blockers.is_empty() {
        let record = EnvironmentRecord {
            state: EnvironmentState::Blocked,
            policy: plan.policy,
            plan_ref: fresh_plan_ref,
            blockers: plan.blockers.clone(),
            blocker_details: plan.blocker_details.clone(),
            estimated_bytes: plan.estimated_bytes,
            capture_consistency: plan.capture_consistency,
            generation_id: None,
            failure_kind: None,
            updated_at: crate::worker_workspace::now_stamp_public(),
        };
        save_environment_record(paths, run_id, &record)?;
        return Ok(record);
    }

    // R6: atomic cross-preparation volume reservation. Concurrent workers
    // can never independently reserve the same capacity: outstanding
    // reservations are deducted under one critical section.
    let reservation = if plan.estimated_bytes > 0 {
        let volume = crate::worker_workspace::volume_prefix_public(checkout.parent().unwrap_or(&checkout));
        match reserve_volume_space(
            &volume,
            plan.estimated_bytes,
            limits.minimum_free_space_reserve_bytes,
            None,
        ) {
            Ok(reservation) => Some(reservation),
            Err(kind) => {
                let record = EnvironmentRecord {
                    state: EnvironmentState::Failed,
                    policy: plan.policy,
                    plan_ref: fresh_plan_ref.clone(),
                    // R8-repair: the failure is VOLUME CAPACITY, not the
                    // copy budget — the blocker type must say so.
                    blockers: vec![PlanBlocker::InsufficientDiskSpace],
                    blocker_details: vec![format!(
                        "insufficient free space on the workspace volume for this preparation ({kind:?}); concurrent reservations are honored"
                    )],
                    estimated_bytes: plan.estimated_bytes,
                    capture_consistency: plan.capture_consistency,
                    generation_id: None,
                    failure_kind: Some(kind),
                    updated_at: crate::worker_workspace::now_stamp_public(),
                };
                save_environment_record(paths, run_id, &record)?;
                return Ok(record);
            }
        }
    } else {
        None
    };
    let _reservation_guard = reservation;

    // Attempt directory: unpublished, owned (spec §8.3).
    let env_dir = crate::worker_workspace::meta_dir(paths, run_id).join("environment");
    std::fs::create_dir_all(&env_dir).map_err(|error| format!("create environment dir: {error}"))?;
    let attempt = std::fs::read_dir(&env_dir)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().to_string_lossy().to_string();
                    name.strip_prefix("preparation-attempt-")
                        .and_then(|rest| rest.split('.').next())
                        .and_then(|number| number.parse::<u32>().ok())
                })
                .max()
                .unwrap_or(0)
                + 1
        })
        .unwrap_or(1);
    let attempt_dir = env_dir.join(format!("preparation-attempt-{attempt}"));

    let mut journal = PreparationJournal {
        attempt,
        run_id: run_id.to_string(),
        backend: "private-copy".to_string(),
        selections: plan
            .selections
            .iter()
            .map(|entry| JournalEntry {
                path: entry.path.clone(),
                size: entry.logical_size,
                required: entry.required,
                ..Default::default()
            })
            .collect(),
        budget_bytes: settings
            .ordinary_copy_budget_bytes
            .unwrap_or(limits.ordinary_copy_budget_bytes),
        copied_bytes: 0,
        failure: None,
        failure_kind: None,
        generation_id: None,
        publication_complete: false,
        partial_generation: false,
    };

    let mut record = EnvironmentRecord {
        state: EnvironmentState::Planning,
        policy: plan.policy,
        plan_ref: fresh_plan_ref.clone(),
        blockers: Vec::new(),
        blocker_details: Vec::new(),
        estimated_bytes: plan.estimated_bytes,
        capture_consistency: plan.capture_consistency,
        generation_id: None,
        failure_kind: None,
        updated_at: crate::worker_workspace::now_stamp_public(),
    };

    // Copy phase: per-entry stat → hashed copy → re-stat. Copy ERRORS are
    // typed and final (R8: no retry, never relabelled unstable); only a
    // detected INPUT change aborts the attempt and retries (spec §7.2), at
    // most twice before reporting unstable_parent_capture. Cancellation is
    // checked at every entry boundary (R7).
    let mut instability_retries: u32 = 0;
    let copy_outcome: Result<String, (PreparationFailureKind, String)> = loop {
        if cancel.is_cancelled() {
            break Err((
                PreparationFailureKind::Cancelled,
                "preparation cancelled".to_string(),
            ));
        }
        journal.copied_bytes = 0;
        for entry in journal.selections.iter_mut() {
            entry.copied = false;
            entry.hash = None;
        }
        std::fs::create_dir_all(&attempt_dir)
            .map_err(|error| format!("create preparation dir: {error}"))?;
        let mut input_changed = false;
        let mut abort_kind: Option<(PreparationFailureKind, String)> = None;
        for index in 0..journal.selections.len() {
            if cancel.is_cancelled() {
                abort_kind = Some((
                    PreparationFailureKind::Cancelled,
                    "preparation cancelled during copying".to_string(),
                ));
                break;
            }
            let path = journal.selections[index].path.clone();
            let source = repo_root.join(&path);
            let Ok(before) = std::fs::symlink_metadata(&source) else {
                // The input vanished: a real capture change, retryable.
                journal.failure = Some(format!("selected input {path} vanished before copying"));
                input_changed = true;
                abort_kind = Some((
                    PreparationFailureKind::UnstableCapture,
                    journal.failure.clone().unwrap_or_default(),
                ));
                break;
            };
            let destination = attempt_dir.join(&path);
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent).map_err(|error| {
                    format!("create preparation subdir: {error}")
                })?;
            }
            let copied = copy_file_hashed(&source, &destination);
            let (bytes, hash) = match copied {
                Ok(result) => result,
                Err(error) => {
                    // R8: typed, FINAL — ordinary copy failures are never
                    // retried as instability.
                    let kind = classify_copy_error(&error);
                    let detail = format!("copying {path} failed: {error}");
                    abort_kind = Some((kind, detail));
                    break;
                }
            };
            let Ok(after) = std::fs::symlink_metadata(&source) else {
                journal.failure = Some(format!("selected input {path} vanished during copying"));
                input_changed = true;
                abort_kind = Some((
                    PreparationFailureKind::UnstableCapture,
                    journal.failure.clone().unwrap_or_default(),
                ));
                break;
            };
            // Deterministic test hook (mirrors worker_workspace's failure
            // injection): pretend the input changed under the attempt.
            #[cfg(test)]
            if test_instability_requested(run_id) {
                input_changed = true;
                abort_kind = Some((
                    PreparationFailureKind::UnstableCapture,
                    format!("selected input {path} changed while the attempt was copying it"),
                ));
                break;
            }
            if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
                journal.failure = Some(format!(
                    "selected input {path} changed while the attempt was copying it"
                ));
                input_changed = true;
                abort_kind = Some((
                    PreparationFailureKind::UnstableCapture,
                    journal.failure.clone().unwrap_or_default(),
                ));
                break;
            }
            journal.selections[index].copied = true;
            journal.selections[index].hash = Some(hash);
            journal.copied_bytes += bytes;
            #[cfg(test)]
            note_progress(run_id, true, false);
        }
        if abort_kind.is_none() {
            break Ok(String::new());
        }
        let (kind, detail) = abort_kind.unwrap();
        journal.failure = Some(detail.clone());
        journal.failure_kind = Some(kind);
        let _ = journal.save(&env_dir);
        let _ = crate::worker_filesystem::remove_tree_no_follow(&attempt_dir);
        if kind == PreparationFailureKind::UnstableCapture && input_changed {
            instability_retries += 1;
            if instability_retries <= 2 {
                // Retry ONLY the instability case (spec §7.2: at most twice).
                continue;
            }
            break Err((
                PreparationFailureKind::UnstableCapture,
                "unstable_parent_capture: selected inputs kept changing while copying; the capture was reported unstable instead of published".to_string(),
            ));
        }
        // Cancellation and typed copy failures end the attempt immediately.
        break Err((kind, detail));
    };

    if let Err((kind, failure)) = copy_outcome {
        journal.failure = Some(failure.clone());
        journal.failure_kind = Some(kind);
        let _ = journal.save(&env_dir);
        let _ = crate::worker_filesystem::remove_tree_no_follow(&attempt_dir);
        record.state = match kind {
            PreparationFailureKind::Cancelled => EnvironmentState::Cancelled,
            _ => EnvironmentState::Failed,
        };
        record.capture_consistency = if kind == PreparationFailureKind::UnstableCapture {
            CaptureConsistency::Unstable
        } else {
            record.capture_consistency
        };
        record.failure_kind = Some(kind);
        record.blocker_details = vec![failure];
        save_environment_record(paths, run_id, &record)?;
        return Ok(record);
    }
    journal.save(&env_dir)?;

    // Lifecycle ownership is revalidated immediately before publication.
    // Copying into the attempt-owned staging area may continue briefly after
    // a stop/takeover signal, but no staged bytes may enter a checkout whose
    // run has already left an active lifecycle state.
    if cancel.is_cancelled() || !lifecycle_allows_publication(paths, run_id)? {
        let detail = "environment preparation cancelled before publication because worker lifecycle ownership changed".to_string();
        journal.failure = Some(detail.clone());
        journal.failure_kind = Some(PreparationFailureKind::Cancelled);
        let _ = journal.save(&env_dir);
        let _ = crate::worker_filesystem::remove_tree_no_follow(&attempt_dir);
        record.state = EnvironmentState::Cancelled;
        record.failure_kind = Some(PreparationFailureKind::Cancelled);
        record.blocker_details = vec![detail];
        save_environment_record(paths, run_id, &record)?;
        return Ok(record);
    }

    // R9: the publication phase holds the exclusive workspace mutation
    // lease, so a concurrent worker edit cannot be overwritten. Each entry
    // is installed by writing a temporary file and renaming WITHOUT
    // replace-existing semantics, closing the destination.exists() → copy()
    // race at the filesystem level.
    //
    // R9/R11-repair: destinations the harness ITSELF published in earlier
    // attempts of this run (previous generations AND partial ones) may be
    // replaced during a refresh — but ONLY after proving the current
    // destination still matches the previously published CONTENT HASH. A
    // worker-modified hydrated file never matches and is never deleted; the
    // refresh fails with a typed collision instead.
    // Keep the NEWEST harness-published identity per path. `read_dir` order is
    // unspecified; blindly overwriting a HashMap entry here could otherwise
    // compare the checkout against an older generation's hash and either
    // report a false conflict or misclassify worker content that happens to
    // equal an older generation.
    let mut previous_published: std::collections::HashMap<String, (u32, String)> =
        std::collections::HashMap::new();
    if let Ok(entries) = std::fs::read_dir(&env_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !(name.starts_with("preparation-attempt-") && name.ends_with(".journal.json")) {
                continue;
            }
            let Ok(body) = std::fs::read(entry.path()) else {
                continue;
            };
            let Ok(prior) = serde_json::from_slice::<PreparationJournal>(&body) else {
                continue;
            };
            if prior.attempt >= attempt {
                continue;
            }
            for selection in &prior.selections {
                if selection.published {
                    if let Some(hash) = &selection.hash {
                        let replace = previous_published
                            .get(&selection.path)
                            .map(|(recorded_attempt, _)| prior.attempt > *recorded_attempt)
                            .unwrap_or(true);
                        if replace {
                            previous_published.insert(
                                selection.path.clone(),
                                (prior.attempt, hash.clone()),
                            );
                        }
                    }
                }
            }
        }
    }
    // F2: the publication contends on the checkout's mutation domain, not on
    // the run id, so any member of the same physical checkout coordinates here.
    let _lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_checkout(&checkout.to_string_lossy());
    let mut source_mutation_epoch = crate::workspace_assignment::begin_source_mutation_epoch_for_root(
        paths,
        &checkout.to_string_lossy(),
    )
    .map_err(|error| format!("begin environment publication source mutation epoch: {error:?}"))?;
    let mut publication_failure: Option<(PreparationFailureKind, String)> = None;
    for index in 0..journal.selections.len() {
        if cancel.is_cancelled() {
            publication_failure = Some((
                PreparationFailureKind::Cancelled,
                "preparation cancelled during publication".to_string(),
            ));
            break;
        }
        let path = journal.selections[index].path.clone();
        let source = attempt_dir.join(&path);
        let destination = checkout.join(&path);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("create publication subdir: {error}"))?;
        }
        let staging = destination.with_extension(format!(
            "{}.cd-hydrating",
            destination
                .extension()
                .map(|ext| ext.to_string_lossy().to_string())
                .unwrap_or_default()
        ));
        let staged = copy_file_hashed(&source, &staging);
        match staged {
            Ok(_) => {}
            Err(error) => {
                let _ = std::fs::remove_file(&staging);
                let kind = classify_copy_error(&error);
                publication_failure = Some((
                    kind,
                    format!("publishing {path} failed: {error}"),
                ));
                break;
            }
        }
        // Atomic claim: rename succeeds only if the destination STILL does
        // not exist. A worker edit that landed between the exists() check
        // and this rename makes the rename fail; the worker's file wins —
        // unless the destination is the harness's OWN previously published
        // content (proven by hash) being refreshed.
        let claimed = rename_if_absent(&staging, &destination).or_else(|_| {
            let replaceable = previous_published
                .get(&path)
                .map(|(_, expected)| {
                    hash_file(&destination)
                        .map(|actual| &actual == expected)
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            if replaceable {
                std::fs::remove_file(&destination)?;
                rename_if_absent(&staging, &destination)
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "destination exists",
                ))
            }
        });
        let _ = std::fs::remove_file(&staging);
        match claimed {
            Ok(()) => {
                journal.selections[index].published = true;
                journal.save(&env_dir)?;
                #[cfg(test)]
                {
                    note_progress(run_id, false, true);
                    if journal.selections.iter().filter(|entry| entry.published).count() == 1 {
                        maybe_pause_after_first_publication(run_id, &cancel);
                    }
                }
            }
            Err(_) => {
                let _ = std::fs::remove_file(&staging);
                let worker_modified = previous_published.contains_key(&path);
                publication_failure = Some((
                    PreparationFailureKind::Collision,
                    if worker_modified {
                        format!(
                            "hydration conflict at {path}: the worker modified a previously hydrated file; the worker version is preserved and the environment is not refreshed"
                        )
                    } else {
                        format!(
                            "hydration collision at {path}: worker-owned or tracked content appeared during publication and is preserved"
                        )
                    },
                ));
                break;
            }
        }
    }

    if let Some((kind, detail)) = publication_failure {
        journal.failure = Some(detail.clone());
        journal.failure_kind = Some(kind);
        // R10-repair: the attempt installed SOME entries — record the
        // partial generation explicitly so nothing later treats the
        // leftovers as a usable Prepared environment.
        if journal.selections.iter().any(|entry| entry.published) {
            journal.partial_generation = true;
        }
        let _ = journal.save(&env_dir);
        record.state = match kind {
            PreparationFailureKind::Cancelled => EnvironmentState::Cancelled,
            _ => EnvironmentState::Failed,
        };
        record.failure_kind = Some(kind);
        record.blocker_details = vec![detail];
        save_environment_record(paths, run_id, &record)?;
        return Ok(record);
    }

    if let Some(epoch) = source_mutation_epoch.as_mut() {
        epoch
            .close()
            .map_err(|error| format!("close environment publication source mutation epoch: {error:?}"))?;
    }

    // Verify: every destination present with the planned size AND the hashed
    // content recorded at copy time (R11).
    for entry in &journal.selections {
        let destination = checkout.join(&entry.path);
        let verified = std::fs::symlink_metadata(&destination)
            .ok()
            .filter(|metadata| metadata.len() == entry.size)
            .and_then(|_| hash_file(&destination).ok())
            .filter(|hash| Some(hash) == entry.hash.as_ref())
            .is_some();
        if !verified {
            let detail = format!("verification failed for {}", entry.path);
            journal.failure = Some(detail.clone());
            journal.failure_kind = Some(PreparationFailureKind::VerificationFailed);
            let _ = journal.save(&env_dir);
            record.state = EnvironmentState::Failed;
            record.failure_kind = Some(PreparationFailureKind::VerificationFailed);
            record.blocker_details = vec![detail];
            save_environment_record(paths, run_id, &record)?;
            return Ok(record);
        }
    }

    // Prepared: the attempt's own materialization is no longer needed
    // (publication copied it into the worker's private checkout).
    let _ = crate::worker_filesystem::remove_tree_no_follow(&attempt_dir);
    let hashes: Vec<(String, u64, bool, String)> = journal
        .selections
        .iter()
        .map(|entry| {
            (
                entry.path.clone(),
                entry.size,
                plan
                    .selections
                    .iter()
                    .find(|selected| selected.path == entry.path)
                    .map(|selected| selected.required)
                    .unwrap_or(false),
                entry.hash.clone().unwrap_or_default(),
            )
        })
        .collect();
    journal.generation_id = Some(generation_identity(run_id, &meta.repo_root, &hashes));
    journal.publication_complete = true;
    journal.save(&env_dir)?;
    record.state = EnvironmentState::Prepared;
    record.plan_ref = fresh_plan_ref;
    record.generation_id = journal.generation_id.clone();
    save_environment_record(paths, run_id, &record)?;
    Ok(record)
}

/// Move `staging` onto `destination` ONLY if the destination does not exist.
/// This is the atomic guard that closes the exists→copy race (R9): a worker
/// edit landing in between wins, the hydration is refused.
fn rename_if_absent(staging: &Path, destination: &Path) -> Result<(), std::io::Error> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_COPY_ALLOWED, MOVEFILE_WRITE_THROUGH,
        };
        const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
        let from: Vec<u16> = crate::paths::strip_windows_verbatim_prefix(staging.to_path_buf())
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let to: Vec<u16> = crate::paths::strip_windows_verbatim_prefix(destination.to_path_buf())
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // Deliberately WITHOUT MOVEFILE_REPLACE_EXISTING.
        let flags = MOVEFILE_WRITE_THROUGH | MOVEFILE_COPY_ALLOWED;
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags & !MOVEFILE_REPLACE_EXISTING) } != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(windows))]
    {
        // rename(2) never replaces an existing destination silently on POSIX
        // for directories, but DOES replace files — check first, then rename.
        if destination.exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "destination exists",
            ));
        }
        std::fs::rename(staging, destination)
    }
}

/// Revalidate a Prepared environment before reuse (R11). Returns
/// `Ok(Some(record))` when the generation still holds (checkout materialization
/// AND parent inputs match the recorded identity), `Ok(None)` when a fresh
/// preparation is required (changed/missing content on either side), and an
/// error for record-keeping failures.
fn revalidate_prepared_environment(
    paths: &crate::paths::CodeDwellerPaths,
    meta: &crate::worker_workspace::WorkerWorkspaceMeta,
    existing: &EnvironmentRecord,
) -> Result<Option<EnvironmentRecord>, String> {
    let Some(generation) = &existing.generation_id else {
        return Ok(None);
    };
    let env_dir = crate::worker_workspace::meta_dir(paths, &meta.run_session_id).join("environment");
    // Find the journal of the prepared generation (the latest complete one).
    let mut latest: Option<PreparationJournal> = None;
    if let Ok(entries) = std::fs::read_dir(&env_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("preparation-attempt-") && name.ends_with(".journal.json") {
                if let Ok(journal) = serde_json::from_slice::<PreparationJournal>(
                    &std::fs::read(entry.path()).unwrap_or_default(),
                ) {
                    if journal.publication_complete
                        && journal.generation_id.as_deref() == Some(generation.as_str())
                    {
                        match &latest {
                            Some(current) if current.attempt >= journal.attempt => {}
                            _ => latest = Some(journal),
                        }
                    }
                }
            }
        }
    }
    let Some(journal) = latest else {
        // The generation's journal is gone: identity cannot be revalidated.
        return Ok(None);
    };
    let repo_root = std::path::PathBuf::from(&meta.repo_root);
    let checkout = std::path::PathBuf::from(&meta.worktree_path);
    for entry in &journal.selections {
        let Some(hash) = &entry.hash else {
            return Ok(None);
        };
        // The checkout copy must still exist and match.
        match hash_file(&checkout.join(&entry.path)) {
            Ok(actual) if &actual == hash => {}
            _ => return Ok(None),
        }
        // The parent input must still match (same size AND same content).
        match hash_file(&repo_root.join(&entry.path)) {
            Ok(actual) if &actual == hash => {}
            _ => return Ok(None),
        }
    }
    Ok(Some(existing.clone()))
}

/// Reconcile an interrupted preparation/publication for one run (R10).
/// Called from startup recovery and retry. Classification rules:
/// - journal claims complete publication → verify every destination
///   (size + content hash): all match → Prepared; anything else → Failed
///   (VerificationFailed), nothing deleted.
/// - journal shows a fully COPIED attempt that never finished publishing →
///   safely COMPLETE the publication under the mutation lease (atomic
///   rename-if-absent; a worker-owned destination wins as a Collision).
/// - anything else (partial copy, failure, cancellation) → ROLLBACK: remove
///   ONLY the attempt-owned materialization and record the typed outcome.
/// Worker source, parent state, and sibling state are never modified beyond
/// the attempt's own journaled destinations.
pub(crate) fn reconcile_environment_state(
    paths: &crate::paths::CodeDwellerPaths,
    run_id: &str,
) -> Result<(), String> {
    let Some(meta) = crate::worker_workspace::load_meta(paths, run_id)? else {
        return Ok(());
    };
    let env_dir = crate::worker_workspace::meta_dir(paths, run_id).join("environment");
    let Some(mut journal) = latest_preparation_journal(&env_dir) else {
        // No journals. A Prepared claim without any journal cannot be
        // revalidated after recovery: mark it unverified (spec: recovered
        // environments become absent/unverified when their materialization
        // is gone).
        if let Some(record) = &meta.environment {
            if record.state == EnvironmentState::Prepared {
                let mut updated = record.clone();
                updated.state = EnvironmentState::Failed;
                updated.failure_kind = Some(PreparationFailureKind::VerificationFailed);
                updated.blocker_details =
                    vec!["environment materialization could not be verified after recovery".to_string()];
                updated.updated_at = crate::worker_workspace::now_stamp_public();
                save_environment_record(paths, run_id, &updated)?;
            }
        }
        return Ok(());
    };
    let checkout = std::path::PathBuf::from(&meta.worktree_path);
    let attempt_dir = env_dir.join(format!("preparation-attempt-{}", journal.attempt));

    if journal.publication_complete {
        let all_verified = journal.selections.iter().all(|entry| {
            let destination = checkout.join(&entry.path);
            std::fs::symlink_metadata(&destination)
                .ok()
                .filter(|metadata| metadata.len() == entry.size)
                .and_then(|_| hash_file(&destination).ok())
                .filter(|hash| Some(hash) == entry.hash.as_ref())
                .is_some()
        });
        // R9-repair item: a recovered Prepared claim needs a VALID
        // generation identity derived from the verified content — not just
        // a stored string.
        let recomputed = generation_identity(
            run_id,
            &meta.repo_root,
            &identity_inputs(&journal.selections),
        );
        let generation_valid =
            journal.generation_id.as_deref() == Some(recomputed.as_str());
        if all_verified && generation_valid {
            if let Some(record) = &meta.environment {
                if record.state != EnvironmentState::Prepared {
                    let mut updated = record.clone();
                    updated.state = EnvironmentState::Prepared;
                    updated.generation_id = Some(recomputed);
                    updated.failure_kind = None;
                    updated.updated_at = crate::worker_workspace::now_stamp_public();
                    save_environment_record(paths, run_id, &updated)?;
                }
            }
        } else {
            let mut updated = meta.environment.clone().unwrap_or_default();
            updated.state = EnvironmentState::Failed;
            updated.failure_kind = Some(PreparationFailureKind::VerificationFailed);
            updated.blocker_details = vec![if !all_verified {
                "interrupted publication reconciled: destinations no longer verify".to_string()
            } else {
                "interrupted publication reconciled: generation identity could not be confirmed; environment remains unverified".to_string()
            }];
            updated.updated_at = crate::worker_workspace::now_stamp_public();
            save_environment_record(paths, run_id, &updated)?;
        }
        return Ok(());
    }

    let all_copied = !journal.selections.is_empty()
        && journal.selections.iter().all(|entry| entry.copied);
    // A partial generation (failure/collision/cancellation mid-publication)
    // is never completed by recovery: the conflict that stopped it needs
    // resolution, and its leftover published entries stay recorded but
    // never become Prepared.
    let completable = all_copied
        && attempt_dir.is_dir()
        && !journal.partial_generation
        && !matches!(
            journal.failure_kind,
            Some(PreparationFailureKind::Collision)
                | Some(PreparationFailureKind::Cancelled)
        );
    if completable {
        // Complete the interrupted publication safely.
        let _lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_checkout(&checkout.to_string_lossy());
        let mut source_mutation_epoch = crate::workspace_assignment::begin_source_mutation_epoch_for_root(
            paths,
            &checkout.to_string_lossy(),
        )
        .map_err(|error| format!("begin recovery source mutation epoch: {error:?}"))?;
        // R8/R10 repair: neither a journal boolean nor a previously published
        // destination is trusted. Every entry is verified against the hash
        // captured by this attempt BEFORE recovery publishes anything else:
        // unpublished entries verify in staging; already-published entries
        // verify in the checkout. A worker edit after the crash therefore
        // cannot be silently blessed as part of the recovered generation.
        for entry in &journal.selections {
            let candidate = if entry.published {
                checkout.join(&entry.path)
            } else {
                attempt_dir.join(&entry.path)
            };
            let verified = std::fs::symlink_metadata(&candidate)
                .ok()
                .filter(|metadata| metadata.len() == entry.size)
                .and_then(|_| hash_file(&candidate).ok())
                .filter(|hash| Some(hash) == entry.hash.as_ref())
                .is_some();
            if !verified {
                let _ = crate::worker_filesystem::remove_tree_no_follow(&attempt_dir);
                journal.failure = Some(format!(
                    "interrupted publication reconciled: {} content for {} failed verification",
                    if entry.published { "published" } else { "staged" },
                    entry.path
                ));
                journal.failure_kind = Some(PreparationFailureKind::VerificationFailed);
                journal.partial_generation =
                    journal.selections.iter().any(|selection| selection.published);
                let _ = journal.save(&env_dir);
                let mut updated = meta.environment.clone().unwrap_or_default();
                updated.state = EnvironmentState::Failed;
                updated.failure_kind = Some(PreparationFailureKind::VerificationFailed);
                updated.blocker_details = vec![format!(
                    "interrupted publication reconciled: {} content for {} failed verification; the environment remains unverified",
                    if entry.published { "published" } else { "staged" },
                    entry.path,
                )];
                updated.updated_at = crate::worker_workspace::now_stamp_public();
                save_environment_record(paths, run_id, &updated)?;
                return Ok(());
            }
        }
        for index in 0..journal.selections.len() {
            if journal.selections[index].published {
                continue;
            }
            let path = journal.selections[index].path.clone();
            let source = attempt_dir.join(&path);
            let destination = checkout.join(&path);
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| format!("create publication subdir: {error}"))?;
            }
            if rename_if_absent(&source, &destination).is_err() {
                // A worker-owned destination appeared: it wins (R9).
                journal.failure = Some(format!(
                    "interrupted publication reconciled: hydration collision at {path}; worker content preserved"
                ));
                journal.failure_kind = Some(PreparationFailureKind::Collision);
                journal.partial_generation =
                    journal.selections.iter().any(|selection| selection.published);
                let _ = journal.save(&env_dir);
                let mut updated = meta.environment.clone().unwrap_or_default();
                updated.state = EnvironmentState::Failed;
                updated.failure_kind = Some(PreparationFailureKind::Collision);
                updated.blocker_details = vec![format!(
                    "interrupted publication reconciled: hydration collision at {}; worker content preserved",
                    path
                )];
                updated.updated_at = crate::worker_workspace::now_stamp_public();
                save_environment_record(paths, run_id, &updated)?;
                let _ = crate::worker_filesystem::remove_tree_no_follow(&attempt_dir);
                return Ok(());
            }
            journal.selections[index].published = true;
            journal.partial_generation = true;
            journal.save(&env_dir)?;
        }
        let _ = crate::worker_filesystem::remove_tree_no_follow(&attempt_dir);

        // Final verification is deliberately repeated after publication. The
        // mutation lease excludes Code Dweller worker writers during this
        // section, and the recheck also catches any external filesystem actor
        // that changed a destination between the preflight verification and
        // the final generation decision.
        let destinations_verified = journal.selections.iter().all(|entry| {
            let destination = checkout.join(&entry.path);
            std::fs::symlink_metadata(&destination)
                .ok()
                .filter(|metadata| metadata.len() == entry.size)
                .and_then(|_| hash_file(&destination).ok())
                .filter(|hash| Some(hash) == entry.hash.as_ref())
                .is_some()
        });
        if !destinations_verified {
            journal.failure = Some(
                "interrupted publication reconciled: final destination verification failed"
                    .to_string(),
            );
            journal.failure_kind = Some(PreparationFailureKind::VerificationFailed);
            journal.partial_generation = true;
            journal.save(&env_dir)?;
            let mut updated = meta.environment.clone().unwrap_or_default();
            updated.state = EnvironmentState::Failed;
            updated.failure_kind = Some(PreparationFailureKind::VerificationFailed);
            updated.blocker_details = vec![
                "interrupted publication reconciled: final destination verification failed; the partial generation remains unverified"
                    .to_string(),
            ];
            updated.updated_at = crate::worker_workspace::now_stamp_public();
            save_environment_record(paths, run_id, &updated)?;
            return Ok(());
        }

        // R9-repair item: Prepared only with a generation identity derived
        // from the VERIFIED content. A journal that crashed before
        // finalizing its identity leaves the environment unverified/failed
        // — never Prepared without an exact identity.
        let recomputed = generation_identity(
            run_id,
            &meta.repo_root,
            &identity_inputs(&journal.selections),
        );
        if journal.generation_id.as_deref() == Some(recomputed.as_str()) {
            journal.publication_complete = true;
            journal.partial_generation = false;
            journal.save(&env_dir)?;
            let base = meta
                .environment
                .clone()
                .unwrap_or_else(|| EnvironmentRecord {
                    state: EnvironmentState::Planning,
                    policy: EnvironmentPolicy::AutomaticBounded,
                    plan_ref: None,
                    blockers: Vec::new(),
                    blocker_details: Vec::new(),
                    estimated_bytes: journal.copied_bytes,
                    capture_consistency: CaptureConsistency::BestEffort,
                    generation_id: None,
                    failure_kind: None,
                    updated_at: crate::worker_workspace::now_stamp_public(),
                });
            let mut updated = base;
            updated.state = EnvironmentState::Prepared;
            updated.generation_id = Some(recomputed);
            updated.failure_kind = None;
            updated.updated_at = crate::worker_workspace::now_stamp_public();
            save_environment_record(paths, run_id, &updated)?;
        } else {
            journal.failure = Some(
                "interrupted publication reconciled: the attempt crashed before finalizing a generation identity"
                    .to_string(),
            );
            journal.failure_kind = Some(PreparationFailureKind::VerificationFailed);
            journal.partial_generation = true;
            journal.save(&env_dir)?;
            let mut updated = meta.environment.clone().unwrap_or_default();
            updated.state = EnvironmentState::Failed;
            updated.failure_kind = Some(PreparationFailureKind::VerificationFailed);
            updated.blocker_details = vec![
                "interrupted publication reconciled: the attempt crashed before finalizing a generation identity; the environment remains unverified"
                    .to_string(),
            ];
            updated.updated_at = crate::worker_workspace::now_stamp_public();
            save_environment_record(paths, run_id, &updated)?;
        }
        if let Some(epoch) = source_mutation_epoch.as_mut() {
            epoch
                .close()
                .map_err(|error| format!("close recovery source mutation epoch: {error:?}"))?;
        }
        return Ok(());
    }

    // Rollback path: partial/failed/cancelled attempt. Remove ONLY the
    // attempt-owned directory; the worker checkout is untouched.
    if attempt_dir.is_dir() {
        let _ = crate::worker_filesystem::remove_tree_no_follow(&attempt_dir);
    }
    // A crash mid-copy can leave a journal without any persisted record;
    // recovery still records the reconciled truth.
    let base_record = meta.environment.clone().unwrap_or(EnvironmentRecord {
        state: EnvironmentState::Planning,
        policy: EnvironmentPolicy::AutomaticBounded,
        plan_ref: None,
        blockers: Vec::new(),
        blocker_details: Vec::new(),
        estimated_bytes: journal.copied_bytes,
        capture_consistency: CaptureConsistency::BestEffort,
        generation_id: None,
        failure_kind: None,
        updated_at: crate::worker_workspace::now_stamp_public(),
    });
    if matches!(
        base_record.state,
        EnvironmentState::Planning | EnvironmentState::Prepared
    ) {
        let mut updated = base_record.clone();
        updated.state = match journal.failure_kind {
            Some(PreparationFailureKind::Cancelled) => EnvironmentState::Cancelled,
            _ => EnvironmentState::Failed,
        };
        updated.failure_kind = journal
            .failure_kind
            .or(Some(PreparationFailureKind::CopyFailed));
        updated.blocker_details = vec![journal.failure.clone().unwrap_or_else(|| {
            "interrupted preparation reconciled: attempt-owned materialization removed; source state untouched".to_string()
        })];
        updated.updated_at = crate::worker_workspace::now_stamp_public();
        save_environment_record(paths, run_id, &updated)?;
    }
    Ok(())
}

/// The highest-attempt journal in the environment directory, if any.
fn latest_preparation_journal(env_dir: &Path) -> Option<PreparationJournal> {
    let entries = std::fs::read_dir(env_dir).ok()?;
    let mut best: Option<PreparationJournal> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !(name.starts_with("preparation-attempt-") && name.ends_with(".journal.json")) {
            continue;
        }
        let Ok(body) = std::fs::read(entry.path()) else {
            continue;
        };
        let Ok(journal) = serde_json::from_slice::<PreparationJournal>(&body) else {
            continue;
        };
        match &best {
            Some(current) if current.attempt >= journal.attempt => {}
            _ => best = Some(journal),
        }
    }
    best
}

/// The highest-attempt journal BELOW `before_attempt` whose publication
/// completed — i.e. a generation this run's harness actually installed.
fn latest_complete_preparation_journal(
    env_dir: &Path,
    before_attempt: u32,
) -> Option<PreparationJournal> {
    let entries = std::fs::read_dir(env_dir).ok()?;
    let mut best: Option<PreparationJournal> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !(name.starts_with("preparation-attempt-") && name.ends_with(".journal.json")) {
            continue;
        }
        let Ok(body) = std::fs::read(entry.path()) else {
            continue;
        };
        let Ok(journal) = serde_json::from_slice::<PreparationJournal>(&body) else {
            continue;
        };
        if !journal.publication_complete || journal.attempt >= before_attempt {
            continue;
        }
        match &best {
            Some(current) if current.attempt >= journal.attempt => {}
            _ => best = Some(journal),
        }
    }
    best
}

// ---- Lifecycle surface (Tauri commands; the UI/parent-model entry) ----

/// Plan a run's environment through the trusted broker authorization.
#[tauri::command]
pub fn worker_environment_plan(
    app: tauri::AppHandle,
    paths: tauri::State<'_, crate::paths::CodeDwellerPaths>,
    run_id: String,
) -> crate::commands::CommandResult<serde_json::Value> {
    let record = plan_worker_environment_authorized(&app, paths.inner(), &run_id)
        .map_err(crate::commands::CommandError::SessionFailed)?;
    Ok(serde_json::to_value(&record).unwrap_or(serde_json::Value::Null))
}

/// Prepare a run's environment through the trusted broker authorization.
#[tauri::command]
pub fn worker_environment_prepare(
    app: tauri::AppHandle,
    paths: tauri::State<'_, crate::paths::CodeDwellerPaths>,
    run_id: String,
) -> crate::commands::CommandResult<serde_json::Value> {
    let record = prepare_environment_authorized(&app, paths.inner(), &run_id)
        .map_err(crate::commands::CommandError::SessionFailed)?;
    Ok(serde_json::to_value(&record).unwrap_or(serde_json::Value::Null))
}

/// Request cancellation of a run's live (queued or running) preparation.
/// Nonblocking; returns whether a live attempt was reached.
#[tauri::command]
pub fn worker_environment_cancel(
    run_id: String,
) -> crate::commands::CommandResult<bool> {
    Ok(request_preparation_cancellation(&run_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::CodeDwellerPaths;
    use tempfile::TempDir;

    fn init_repo(label: &str) -> (TempDir, std::path::PathBuf) {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join(label);
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            command.arg("-C").arg(&root).args(args);
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "--initial-branch", "main"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "test"]);
        git(&["config", "core.autocrlf", "false"]);
        (temp, root)
    }

    fn commit_all(root: &std::path::Path) {
        let mut add = std::process::Command::new("git");
        add.arg("-C").arg(root).args(["add", "-A"]);
        crate::windows_spawn::mark_no_window(&mut add);
        let output = add.output().unwrap();
        assert!(output.status.success());
        let mut commit = std::process::Command::new("git");
        commit.arg("-C").arg(root).args(["commit", "-m", "initial"]);
        crate::windows_spawn::mark_no_window(&mut commit);
        let output = commit.output().unwrap();
        assert!(output.status.success());
    }

    fn write(root: &std::path::Path, rel: &str, content: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    fn settings_for(
        policy: EnvironmentPolicy,
        required: &[&str],
        optional: &[&str],
    ) -> ProjectEnvironmentSettings {
        ProjectEnvironmentSettings {
            policy,
            required_inputs: required.iter().map(|s| s.to_string()).collect(),
            optional_inputs: optional.iter().map(|s| s.to_string()).collect(),
            ordinary_copy_budget_bytes: None,
            execution_capacity_per_project: None,
        }
    }

    #[test]
    fn all_eligible_files_fit_into_a_complete_plan() {
        let (_temp, repo) = init_repo("env-fit");
        write(&repo, "App.ts", "committed\n");
        write(&repo, ".gitignore", "build/\n");
        commit_all(&repo);
        write(&repo, "build/deps/lib.dat", &"x".repeat(1024));
        write(&repo, "build/cache.idx", &"y".repeat(512));

        let plan = plan_environment(&repo, "", &settings_for(EnvironmentPolicy::AutomaticBounded, &[], &[]), &ProvisionalLimits::default(), &InheritanceAuthorization::automatic()).unwrap();
        assert!(plan.blockers.is_empty(), "{plan:?}");
        assert_eq!(plan.selections.len(), 2);
        assert_eq!(plan.estimated_bytes, 1024 + 512);
        assert!(plan.scan_truncated == false);
    }

    #[test]
    fn tracked_files_are_never_hydration_candidates() {
        let (_temp, repo) = init_repo("env-tracked");
        // The file is committed BEFORE the ignore rule exists: it is truly
        // tracked, and later matching an ignore rule must not turn it into a
        // hydration candidate.
        write(&repo, "legacy/config.json", "tracked-but-ignored\n");
        commit_all(&repo);
        write(&repo, ".gitignore", "legacy/\n*.log\n");
        write(&repo, "untracked.log", "ignored noise\n");
        let plan = plan_environment(&repo, "", &settings_for(EnvironmentPolicy::AutomaticBounded, &[], &[]), &ProvisionalLimits::default(), &InheritanceAuthorization::automatic()).unwrap();
        assert!(
            !plan.selections.iter().any(|entry| entry.path == "legacy/config.json"),
            "tracked-but-ignored files are not ignored-state candidates: {plan:?}"
        );
        assert!(
            plan.selections.iter().any(|entry| entry.path == "untracked.log"),
            "ignored untracked files are candidates: {plan:?}"
        );
    }

    #[test]
    fn required_input_missing_is_a_typed_blocker_not_an_installer() {
        let (_temp, repo) = init_repo("env-missing");
        write(&repo, "App.ts", "committed\n");
        commit_all(&repo);
        let plan = plan_environment(
            &repo,
            "",
            &settings_for(EnvironmentPolicy::AutomaticBounded, &["local-sdk/lib.dat"], &[]),
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        assert!(plan.blockers.contains(&PlanBlocker::MissingLocalInput));
        assert!(plan.blocker_details.iter().any(|d| d.contains("local-sdk/lib.dat")));
        assert!(plan.selections.is_empty());
    }

    #[test]
    fn budget_exceeded_explains_and_never_hydrates_a_partial_selection() {
        let (_temp, repo) = init_repo("env-budget");
        write(&repo, "App.ts", "committed\n");
        write(&repo, ".gitignore", "build/\n");
        commit_all(&repo);
        write(&repo, "build/a.bin", &"a".repeat(600));
        write(&repo, "build/b.bin", &"b".repeat(600));

        let mut limits = ProvisionalLimits::default();
        limits.ordinary_copy_budget_bytes = 1000;
        let plan = plan_environment(
            &repo,
            "",
            &settings_for(EnvironmentPolicy::AutomaticBounded, &[], &[]),
            &limits,
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        // No arbitrary prefix: the whole automatic selection is skipped.
        assert!(plan.blockers.contains(&PlanBlocker::InheritanceBudgetExceeded));
        assert!(
            plan.blocker_details.iter().any(|d| d.contains("no arbitrary partial copy")),
            "{plan:?}"
        );
        assert!(plan.selections.is_empty(), "no partial automatic hydration: {plan:?}");
        assert!(plan.omissions.iter().any(|(_, reason)| *reason == OmissionReason::Budget));
    }

    #[test]
    fn required_input_over_budget_is_a_blocker_and_optional_is_omitted() {
        let (_temp, repo) = init_repo("env-req-budget");
        write(&repo, "App.ts", "committed\n");
        write(&repo, ".gitignore", "build/\n");
        commit_all(&repo);
        write(&repo, "build/required-sdk.bin", &"r".repeat(900));
        write(&repo, "build/optional-cache.bin", &"o".repeat(400));

        let mut limits = ProvisionalLimits::default();
        limits.ordinary_copy_budget_bytes = 1000;
        let plan = plan_environment(
            &repo,
            "",
            &settings_for(
                EnvironmentPolicy::AutomaticBounded,
                &["build/required-sdk.bin"],
                &["build/optional-cache.bin"],
            ),
            &limits,
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        assert!(plan.blockers.contains(&PlanBlocker::InheritanceBudgetExceeded));
        assert!(
            plan.blocker_details.iter().any(|d| d.contains("build/required-sdk.bin")),
            "{plan:?}"
        );
        assert!(
            plan.omissions.iter().any(|(path, reason)| path == "build/optional-cache.bin" && *reason == OmissionReason::Budget),
            "optional over-budget input omitted visibly: {plan:?}"
        );
    }

    #[test]
    fn links_are_omitted_and_never_followed() {
        let (_temp, repo) = init_repo("env-links");
        write(&repo, "App.ts", "committed\n");
        write(&repo, ".gitignore", "build/\n");
        commit_all(&repo);
        write(&repo, "build/inside.txt", "kept\n");
        // A link INSIDE the ignored tree pointing OUTSIDE the repo.
        let outside = tempfile::TempDir::new().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "external\n").unwrap();
        #[cfg(windows)]
        {
            let link = repo.join("build").join("ext-link");
            let mut mklink_command = std::process::Command::new("cmd");
            mklink_command.args([
                "/C",
                "mklink",
                "/J",
                &link.to_string_lossy().replace('/', "\\"),
                &outside.path().to_string_lossy().replace('/', "\\"),
            ]);
            crate::windows_spawn::mark_no_window(&mut mklink_command);
            let output = mklink_command.output().unwrap();
            assert!(output.status.success());
        }

        let plan = plan_environment(&repo, "", &settings_for(EnvironmentPolicy::AutomaticBounded, &[], &[]), &ProvisionalLimits::default(), &InheritanceAuthorization::automatic()).unwrap();
        // git lists files THROUGH the junction, so the entry routed via the
        // link appears under `build/ext-link/...` and must be omitted as a
        // link — never inventoried as external content.
        assert!(
            plan.omissions.iter().any(|(path, reason)| path.starts_with("build/ext-link") && *reason == OmissionReason::Link),
            "link-routed entry omitted as a link: {plan:?}"
        );
        // The external target's content is never inventoried.
        assert!(!plan.selections.iter().any(|entry| entry.path.contains("secret.txt")));
        assert!(plan.selections.iter().any(|entry| entry.path == "build/inside.txt"));
        let _ = outside;
    }

    #[test]
    fn inventory_limit_stops_the_scan_with_a_typed_outcome() {
        let (_temp, repo) = init_repo("env-limit");
        write(&repo, "App.ts", "committed\n");
        write(&repo, ".gitignore", "build/\n");
        commit_all(&repo);
        for index in 0..50 {
            write(&repo, &format!("build/f{index}.bin"), "x");
        }
        let mut limits = ProvisionalLimits::default();
        limits.inheritance_inventory_limit_entries = 10;
        let plan = plan_environment(
            &repo,
            "",
            &settings_for(EnvironmentPolicy::AutomaticBounded, &[], &[]),
            &limits,
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        assert!(plan.scan_truncated);
        assert!(plan.blockers.contains(&PlanBlocker::InventoryLimitExceeded));
        assert_eq!(plan.scanned_entries, 10);
    }

    #[test]
    fn source_only_policy_plans_nothing_and_records_missing_prerequisites() {
        let (_temp, repo) = init_repo("env-source-only");
        write(&repo, "App.ts", "committed\n");
        write(&repo, ".gitignore", "build/\n");
        commit_all(&repo);
        write(&repo, "build/local-sdk.bin", "present\n");
        let plan = plan_environment(
            &repo,
            "",
            &settings_for(EnvironmentPolicy::SourceOnly, &["build/local-sdk.bin"], &[]),
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        assert!(plan.selections.is_empty());
        assert!(plan.blockers.contains(&PlanBlocker::MissingLocalInput));
    }

    #[test]
    fn scoped_delegation_cannot_inherit_repository_siblings() {
        let (_temp, repo) = init_repo("env-scope");
        write(&repo, "packages/foo/lib.ts", "foo\n");
        write(&repo, ".gitignore", "cache/\n");
        commit_all(&repo);
        write(&repo, "packages/foo/cache/foo-cache.bin", "in scope\n");
        write(&repo, "cache/repo-cache.bin", "out of scope\n");

        let plan = plan_environment(
            &repo,
            "packages/foo",
            &settings_for(EnvironmentPolicy::AutomaticBounded, &[], &[]),
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        assert!(plan.selections.iter().any(|entry| entry.path == "packages/foo/cache/foo-cache.bin"));
        assert!(!plan.selections.iter().any(|entry| entry.path == "cache/repo-cache.bin"));
    }

    #[test]
    fn unknown_directory_names_get_no_special_classification() {
        // "node_modules" is not magic: it is a path like any other.
        let (_temp, repo) = init_repo("env-no-magic");
        write(&repo, "App.ts", "committed\n");
        write(&repo, ".gitignore", "node_modules/\n");
        commit_all(&repo);
        write(&repo, "node_modules/left/index.js", "x");

        let plan = plan_environment(&repo, "", &settings_for(EnvironmentPolicy::AutomaticBounded, &[], &[]), &ProvisionalLimits::default(), &InheritanceAuthorization::automatic()).unwrap();
        assert_eq!(plan.selections.len(), 1);
        assert_eq!(plan.selections[0].path, "node_modules/left/index.js");
    }

    #[test]
    fn special_git_state_is_reported_not_silent() {
        let (_temp, repo) = init_repo("env-gitstate");
        write(&repo, "App.ts", "committed\n");
        write(&repo, ".gitattributes", "*.bin filter=lfs diff=lfs merge=lfs\n");
        write(&repo, ".gitignore", "build/\n");
        commit_all(&repo);
        write(&repo, "build/model.bin", "pointer-or-content\n");
        let plan = plan_environment(&repo, "", &settings_for(EnvironmentPolicy::AutomaticBounded, &[], &[]), &ProvisionalLimits::default(), &InheritanceAuthorization::automatic()).unwrap();
        assert!(
            plan.special_git_state.iter().any(|note| note.contains("git-lfs")),
            "{plan:?}"
        );
    }

    // R4 (replaces the fixture that expected ignored credentials to be
    // selected): secret-bearing ignored content must NOT be selected or
    // exposed without an applicable grant, and must be handled
    // content-blind even when authorization exists.
    #[test]
    fn secret_ignored_content_is_not_selected_without_a_grant() {
        let (_temp, repo) = init_repo("env-secrets-denied");
        write(&repo, "App.ts", "committed\n");
        write(&repo, ".gitignore", "secrets/\n");
        commit_all(&repo);
        write(&repo, "secrets/credentials.env", "API_KEY=super-secret-value-12345\n");
        write(&repo, "build/public-dep.dat", "harmless\n");

        // Fail-closed authorization: no automatic grant.
        let plan = plan_environment(
            &repo,
            "",
            &settings_for(EnvironmentPolicy::AutomaticBounded, &[], &[]),
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::default(),
        )
        .unwrap();
        assert!(
            !plan.selections.iter().any(|entry| entry.path == "secrets/credentials.env"),
            "secret ignored state must not be selected without a grant: {plan:?}"
        );
        assert!(
            plan.selections.is_empty(),
            "NO automatic selection happens without a grant: {plan:?}"
        );
        assert!(plan.blockers.contains(&PlanBlocker::PermissionRequired));
        // The omission record names the class of refusal; even so, the
        // selection inventory never carries the file's content.
        let plan_json = serde_json::to_string(&plan).unwrap();
        assert!(
            !plan_json.contains("super-secret-value"),
            "plan metadata must never embed payloads: {plan_json}"
        );
    }

    #[test]
    fn secret_ignored_content_under_a_grant_stays_content_blind() {
        let (_temp, repo) = init_repo("env-secrets-granted");
        write(&repo, "App.ts", "committed\n");
        write(&repo, ".gitignore", "secrets/\n");
        commit_all(&repo);
        write(&repo, "secrets/credentials.env", "API_KEY=super-secret-value-12345\n");

        // With an applicable grant the file is selected — but the plan
        // carries only its path and logical size, never its content.
        let plan = plan_environment(
            &repo,
            "",
            &settings_for(EnvironmentPolicy::AutomaticBounded, &[], &[]),
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        assert!(
            plan.selections.iter().any(|entry| entry.path == "secrets/credentials.env"),
            "authorized selection records path and size: {plan:?}"
        );
        assert_eq!(
            plan.selections.iter().find(|entry| entry.path == "secrets/credentials.env").unwrap().logical_size,
            "API_KEY=super-secret-value-12345\n".len() as u64
        );
        let plan_json = serde_json::to_string(&plan).unwrap();
        assert!(
            !plan_json.contains("super-secret-value"),
            "authorized plans are still content-blind: {plan_json}"
        );
        assert!(!plan.blockers.contains(&PlanBlocker::PermissionRequired));
    }

    #[test]
    fn secret_ignored_content_is_never_copied_without_a_grant() {
        let (_temp, repo, paths) = preparation_fixture("env-prep-secret", "sess-env-secret-1");
        // The parent has ignored secret content; no grant is configured.
        let gitignore = repo.join(".gitignore");
        let mut rules = std::fs::read_to_string(&gitignore).unwrap();
        if !rules.contains("secrets/") {
            rules.push_str("secrets/\n");
            std::fs::write(&gitignore, rules).unwrap();
        }
        let secret_dir = repo.join("secrets");
        std::fs::create_dir_all(&secret_dir).unwrap();
        std::fs::write(secret_dir.join("credentials.env"), "API_KEY=leaked-value-98765\n").unwrap();

        let record = prepare_environment(&paths, "sess-env-secret-1").unwrap();
        assert_eq!(record.state, EnvironmentState::Blocked, "{record:?}");
        assert!(record.blockers.contains(&PlanBlocker::PermissionRequired));

        // Nothing secret-bearing was copied into the private checkout.
        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-secret-1")
            .unwrap()
            .unwrap();
        let checkout = std::path::Path::new(&meta.worktree_path);
        assert!(!checkout.join("secrets/credentials.env").exists());
        assert!(!checkout.join("secrets").exists());
    }

    #[test]
    fn production_authorization_uses_the_recorded_parent_session_grant() {
        let (_temp, _repo, paths) =
            preparation_fixture("env-broker-auth", "sess-env-broker-auth-1");
        let broker = crate::permissions::PermissionBrokerState::default();

        let denied = resolve_run_inheritance_authorization(
            &paths,
            "sess-env-broker-auth-1",
            Some(&broker),
        )
        .unwrap();
        assert!(!denied.automatic_inheritance);

        // A grant on some other chat cannot authorize this worker.
        broker.grant_session_standing_for_test(
            &paths,
            INHERIT_IGNORED_STATE_GRANT,
            "sess-other-parent",
        );
        let still_denied = resolve_run_inheritance_authorization(
            &paths,
            "sess-env-broker-auth-1",
            Some(&broker),
        )
        .unwrap();
        assert!(!still_denied.automatic_inheritance);

        // The durable worker metadata names sess-env-prep-parent as owner;
        // only that parent's standing grant authorizes automatic inheritance.
        broker.grant_session_standing_for_test(
            &paths,
            INHERIT_IGNORED_STATE_GRANT,
            "sess-env-prep-parent",
        );
        let allowed = resolve_run_inheritance_authorization(
            &paths,
            "sess-env-broker-auth-1",
            Some(&broker),
        )
        .unwrap();
        assert!(allowed.automatic_inheritance);
    }

    #[test]
    fn plan_metadata_never_contains_file_contents() {
        let (_temp, repo) = init_repo("env-secrets");
        write(&repo, "App.ts", "committed\n");
        write(&repo, ".gitignore", "secrets/\n");
        commit_all(&repo);
        let secret_body = "API_KEY=super-secret-value-12345\n";
        write(&repo, "secrets/credentials.env", secret_body);

        let plan = plan_environment(&repo, "", &settings_for(EnvironmentPolicy::AutomaticBounded, &[], &[]), &ProvisionalLimits::default(), &InheritanceAuthorization::automatic()).unwrap();
        let plan_json = serde_json::to_string(&plan).unwrap();
        assert!(
            !plan_json.contains("super-secret-value"),
            "plan metadata must never embed payloads: {plan_json}"
        );
        assert!(plan.selections.iter().any(|entry| entry.path == "secrets/credentials.env"));
    }

    #[test]
    fn invalid_settings_fail_loudly() {
        let temp = TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        let dir = crate::worker_workspace::worker_environment_settings_dir(&paths);
        std::fs::create_dir_all(&dir).unwrap();
        let project_file = dir.join(format!("{}.json", crate::worker_workspace::project_dir_name("proj-1")));
        // Traversal attempt in required inputs.
        std::fs::write(
            &project_file,
            r#"{"policy":"automatic_bounded","requiredInputs":["../escape"],"optionalInputs":[]}"#,
        )
        .unwrap();
        let error = load_project_environment_settings(&paths, Some("proj-1")).unwrap_err();
        assert!(error.contains("relative path without traversal"), "{error}");
    }

    // ---- P5: transactional private copying ----

    /// Fixture: committed repo, ignored dependency content, a run workspace
    /// whose checkout is a real Git worktree of that repo.
    /// Serializes the tests that drive real preparations against each other.
    ///
    /// The admission queue, the active-run set and the cancellation registry
    /// are process-wide on purpose: the host cap is per HOST, and one running
    /// app is one host. The test binary is not. It runs many "hosts" as threads
    /// inside one process, so they all share the one queue — and one test parks
    /// a preparation deliberately (proving a duplicate start is rejected while
    /// the first is still live), holding that queue against every other test in
    /// the file until it cancels. Three runs of the suite stalled exactly there.
    ///
    /// Deliberately NOT enforced inside `acquire_preparation_permit`: three
    /// tests exist to prove the permit's own concurrent behaviour, and they
    /// still need real concurrency between their own threads. The turn-taking
    /// belongs between tests, not inside the mechanism under test.
    static PREPARATION_TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn serialize_preparation_tests() -> std::sync::MutexGuard<'static, ()> {
        // Poisoning carries no meaning here — the guard orders tests, it does
        // not protect data. Propagating it would turn one genuine failure into
        // a cascade of poison errors in every test that ran after it, hiding
        // the one result that mattered.
        PREPARATION_TEST_SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The fixture's scratch directory and the turn it holds, dropped together.
    ///
    /// Bundled rather than returned as a fourth tuple element so a test cannot
    /// take the directory and forget the turn: every test built on this fixture
    /// is serialized by construction, including ones not yet written. Field
    /// order is the drop order — the directory is removed before the turn is
    /// released, so the next test never starts while this one's tree is still
    /// being torn down.
    struct PreparationFixtureScope {
        _temp: TempDir,
        _serial: std::sync::MutexGuard<'static, ()>,
    }

    fn preparation_fixture(
        label: &str,
        run_id: &str,
    ) -> (PreparationFixtureScope, std::path::PathBuf, CodeDwellerPaths) {
        let serial = serialize_preparation_tests();
        let (temp, repo) = init_repo(label);
        write(&repo, "App.ts", "committed\n");
        write(&repo, ".gitignore", "build/\n");
        commit_all(&repo);
        write(&repo, "build/sdk/lib.dat", "dependency-content\n");
        write(&repo, "build/sdk/tables.dat", "table-content\n");

        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        sessions_fixture_with_repo(&paths, &repo, run_id);
        (
            PreparationFixtureScope {
                _temp: temp,
                _serial: serial,
            },
            repo,
            paths,
        )
    }

    fn sessions_fixture_with_repo(
        paths: &CodeDwellerPaths,
        repo: &std::path::Path,
        run_id: &str,
    ) {
        use crate::worker_workspace as ws;
        // Build the workspace through the real delegation path (prepare
        // creates and guards the metadata dir itself).
        let routing = ws::prepare_for_run_at(
            paths,
            "sess-env-prep-parent",
            repo.to_str().unwrap(),
            run_id,
            "CODING",
            "CODING 1",
            "work",
        )
        .unwrap();
        assert!(matches!(routing, ws::RunWorkspaceRouting::Isolated(_)));
    }

    #[test]
    fn prepare_copies_into_checkout_and_marks_prepared() {
        let (_temp, repo, paths) = preparation_fixture("env-prep-ok", "sess-env-prep-1");
        let record = prepare_environment_full(&paths, "sess-env-prep-1", &ProvisionalLimits::default(), &InheritanceAuthorization::automatic()).unwrap();
        assert_eq!(record.state, EnvironmentState::Prepared, "{record:?}");
        assert!(record.generation_id.is_some());
        assert!(record.blockers.is_empty());

        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-prep-1")
            .unwrap()
            .unwrap();
        let checkout = std::path::Path::new(&meta.worktree_path);
        assert_eq!(
            std::fs::read_to_string(checkout.join("build/sdk/lib.dat")).unwrap(),
            "dependency-content\n",
            "hydrated content must land in the private checkout"
        );
        assert_eq!(
            std::fs::read_to_string(checkout.join("build/sdk/tables.dat")).unwrap(),
            "table-content\n"
        );
        let plan_path = crate::worker_workspace::meta_dir(&paths, "sess-env-prep-1")
            .join(record.plan_ref.as_deref().unwrap());
        assert!(plan_path.is_file());
        let _ = repo;

        // Reuse within the same worker: idempotent, same generation.
        let again = prepare_environment_full(&paths, "sess-env-prep-1", &ProvisionalLimits::default(), &InheritanceAuthorization::automatic()).unwrap();
        assert_eq!(again.state, EnvironmentState::Prepared);
        assert_eq!(again.generation_id, record.generation_id);
    }

    #[test]
    fn prepare_never_overwrites_worker_created_destinations() {
        let (_temp, repo, paths) = preparation_fixture("env-prep-collide", "sess-env-prep-2");
        // The worker created a file at a planned destination before publication.
        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-prep-2")
            .unwrap()
            .unwrap();
        let checkout = std::path::Path::new(&meta.worktree_path);
        let colliding = checkout.join("build/sdk/lib.dat");
        std::fs::create_dir_all(colliding.parent().unwrap()).unwrap();
        std::fs::write(&colliding, "worker-created-content\n").unwrap();

        let record = prepare_environment_full(&paths, "sess-env-prep-2", &ProvisionalLimits::default(), &InheritanceAuthorization::automatic()).unwrap();
        assert_eq!(record.state, EnvironmentState::Failed, "{record:?}");
        assert!(
            record
                .blocker_details
                .iter()
                .any(|detail| detail.contains("hydration collision")),
            "{record:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&colliding).unwrap(),
            "worker-created-content\n",
            "worker-owned content is never overwritten by hydration"
        );
        let _ = repo;
    }

    #[test]
    fn prepared_copy_is_independent_of_the_parent() {
        let (_temp, repo, paths) = preparation_fixture("env-prep-indep", "sess-env-prep-3");
        prepare_environment_full(&paths, "sess-env-prep-3", &ProvisionalLimits::default(), &InheritanceAuthorization::automatic()).unwrap();
        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-prep-3")
            .unwrap()
            .unwrap();
        let checkout = std::path::Path::new(&meta.worktree_path);
        // Parent mutation after preparation must not reach the private copy.
        std::fs::write(repo.join("build/sdk/lib.dat"), "parent-mutated\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(checkout.join("build/sdk/lib.dat")).unwrap(),
            "dependency-content\n",
            "the private copy stays independent"
        );
    }

    #[test]
    fn hydration_does_not_leak_into_the_worker_delta() {
        let (_temp, _repo, paths) = preparation_fixture("env-prep-delta", "sess-env-prep-4");
        prepare_environment_full(&paths, "sess-env-prep-4", &ProvisionalLimits::default(), &InheritanceAuthorization::automatic()).unwrap();
        // Snapshot: the hydrated ignored files are untracked-ignored, so the
        // worker delta (diff baseline -> head) must not include them.
        crate::worker_workspace::snapshot_worker_state(&paths, "sess-env-prep-4").unwrap();
        let delta = crate::worker_workspace::worker_delta_files(&paths, "sess-env-prep-4").unwrap();
        assert!(
            delta.is_empty(),
            "hydration must not appear as a source delta: {delta:?}"
        );
    }

    #[test]
    fn insufficient_free_space_is_a_typed_outcome_without_copying() {
        let (_temp, _repo, paths) = preparation_fixture("env-prep-space", "sess-env-prep-5");
        let mut limits = ProvisionalLimits::default();
        // Reserve larger than any real volume: the reserve check must fail.
        limits.minimum_free_space_reserve_bytes = u64::MAX / 2;
        let record = prepare_environment_full(&paths, "sess-env-prep-5", &limits, &InheritanceAuthorization::automatic()).unwrap();
        assert_eq!(record.state, EnvironmentState::Failed, "{record:?}");
        assert!(
            record
                .blocker_details
                .iter()
                .any(|detail| detail.contains("insufficient free space")),
            "{record:?}"
        );
        // R8-repair: the COMPLETE outcome is consistently classified —
        // failure_kind AND blocker both name DISK CAPACITY, never the copy
        // budget.
        assert_eq!(
            record.failure_kind,
            Some(PreparationFailureKind::InsufficientFreeSpace)
        );
        assert_eq!(
            record.blockers,
            vec![PlanBlocker::InsufficientDiskSpace],
            "insufficient disk space must not be reported as a copy-budget problem: {record:?}"
        );
        // Nothing was published.
        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-prep-5")
            .unwrap()
            .unwrap();
        let checkout = std::path::Path::new(&meta.worktree_path);
        assert!(!checkout.join("build/sdk/lib.dat").exists());
    }

    #[test]
    fn probe_helper_smoke() {
        let free = volume_free_space_bytes(std::path::Path::new("C:\\"));
        println!("PROBE free = {:?}", free);
        assert!(free.is_some(), "volume probe failed on C:\\");
    }

    // ---- R7: cancellation-aware provisioning ----

    #[test]
    fn cancellation_without_a_live_attempt_does_not_poison_the_next_preparation() {
        let (_temp, _repo, paths) = preparation_fixture("env-prep-cancel", "sess-env-cancel-1");
        assert!(
            !request_preparation_cancellation("sess-env-cancel-1"),
            "there is no queued/running preparation to cancel"
        );
        assert!(!preparation_active("sess-env-cancel-1"));

        // A no-op lifecycle cancellation must leave no stale flag behind; the
        // next independent attempt starts clean and can prepare normally.
        let record = prepare_environment_full(
            &paths,
            "sess-env-cancel-1",
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        assert_eq!(record.state, EnvironmentState::Prepared, "{record:?}");
        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-cancel-1")
            .unwrap()
            .unwrap();
        let checkout = std::path::Path::new(&meta.worktree_path);
        assert_eq!(
            std::fs::read_to_string(checkout.join("build/sdk/lib.dat")).unwrap(),
            "dependency-content\n"
        );
        assert!(!preparation_active("sess-env-cancel-1"));
    }

    // ---- R8: distinct failure typing ----

    #[test]
    fn ordinary_copy_failure_is_typed_and_never_relabelled_unstable() {
        let (_temp, repo, paths) = preparation_fixture("env-prep-iofail", "sess-env-iofail-1");
        // Hold the parent input with no sharing flags: the copy fails with a
        // sharing violation (os error 32), which is an ORDINARY copy failure
        // — not instability, not disk-full, not permission.
        use std::os::windows::fs::OpenOptionsExt;
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(repo.join("build/sdk/lib.dat"))
            .unwrap();

        let record = prepare_environment_full(&paths, "sess-env-iofail-1", &ProvisionalLimits::default(), &InheritanceAuthorization::automatic()).unwrap();
        assert_eq!(record.state, EnvironmentState::Failed, "{record:?}");
        assert_eq!(
            record.failure_kind,
            Some(PreparationFailureKind::CopyFailed),
            "an ordinary copy failure keeps its own type: {record:?}"
        );
        // Exactly ONE attempt: ordinary copy failures are never retried as
        // instability (three attempts would mean the instability path ran).
        let env_dir = crate::worker_workspace::meta_dir(&paths, "sess-env-iofail-1").join("environment");
        let attempts = std::fs::read_dir(&env_dir)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("preparation-attempt-")
            })
            .count();
        assert_eq!(attempts, 1, "no instability retry storm for copy failures");
        let _ = held;
    }

    #[test]
    fn unstable_capture_is_reported_after_two_retries_and_never_confused_with_copy_failure() {
        let (_temp, _repo, paths) = preparation_fixture("env-prep-unstable", "sess-env-unstable-1");
        *TEST_INSTABILITY_FOR
            .get_or_init(Default::default)
            .lock()
            .unwrap() = Some("sess-env-unstable-1".to_string());

        let record = prepare_environment_full(&paths, "sess-env-unstable-1", &ProvisionalLimits::default(), &InheritanceAuthorization::automatic()).unwrap();
        assert_eq!(record.state, EnvironmentState::Failed, "{record:?}");
        assert_eq!(
            record.failure_kind,
            Some(PreparationFailureKind::UnstableCapture),
            "{record:?}"
        );
        assert_eq!(record.capture_consistency, CaptureConsistency::Unstable);
        assert!(
            record
                .blocker_details
                .iter()
                .any(|detail| detail.contains("unstable_parent_capture")),
            "{record:?}"
        );
        // The type space stays distinct: this is NOT CopyFailed/Cancelled.
        assert_ne!(record.failure_kind, Some(PreparationFailureKind::CopyFailed));
        assert_ne!(record.failure_kind, Some(PreparationFailureKind::Cancelled));
    }

    #[test]
    fn collision_failures_carry_their_own_type() {
        let (_temp, repo, paths) = preparation_fixture("env-prep-collide-kind", "sess-env-collide-1");
        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-collide-1")
            .unwrap()
            .unwrap();
        let colliding = std::path::Path::new(&meta.worktree_path).join("build/sdk/lib.dat");
        std::fs::create_dir_all(colliding.parent().unwrap()).unwrap();
        std::fs::write(&colliding, "worker-created-content\n").unwrap();

        let record = prepare_environment_full(&paths, "sess-env-collide-1", &ProvisionalLimits::default(), &InheritanceAuthorization::automatic()).unwrap();
        assert_eq!(record.failure_kind, Some(PreparationFailureKind::Collision));
        assert_eq!(
            std::fs::read_to_string(&colliding).unwrap(),
            "worker-created-content\n"
        );
        let _ = repo;
    }

    #[test]
    fn copy_error_classification_is_exact() {
        assert_eq!(
            classify_copy_error(&std::io::Error::from_raw_os_error(112)),
            PreparationFailureKind::DiskFull
        );
        assert_eq!(
            classify_copy_error(&std::io::Error::from_raw_os_error(5)),
            PreparationFailureKind::PermissionDenied
        );
        assert_eq!(
            classify_copy_error(&std::io::Error::from_raw_os_error(32)),
            PreparationFailureKind::CopyFailed
        );
        assert_eq!(
            classify_copy_error(&std::io::Error::from_raw_os_error(0)),
            PreparationFailureKind::CopyFailed
        );
    }

    // ---- R9: mutation lease ----

    #[test]
    fn mutation_lease_is_exclusive_and_releases_on_drop() {
        let domain = "sess-lease-1-checkout";
        let lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_domain(
            crate::worker_workspace::workspace_mutation_domain_key(domain).as_str(),
        );
        // A second acquisition must not complete while the first is held:
        // use a thread with a timeout-style observation via try-lock semantics.
        let key = crate::worker_workspace::workspace_mutation_domain_key(domain);
        let holder = std::thread::spawn(move || {
            crate::worker_workspace::acquire_workspace_mutation_lease_for_domain(&key)
        });
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(
            !holder.is_finished(),
            "the lease must be exclusive: a second acquirer waits"
        );
        drop(lease);
        let second = holder.join().unwrap();
        drop(second);
    }

    // ---- R10: recovery/reconciliation of interrupted journals ----

    #[test]
    fn interrupted_publication_is_completed_by_recovery() {
        let (_temp, _repo, paths) = preparation_fixture("env-prep-recover", "sess-env-recover-1");
        // Prepare fully, then reconstruct an interrupted-publication state:
        // the second destination is missing and the journal says incomplete.
        prepare_environment_full(
            &paths,
            "sess-env-recover-1",
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-recover-1")
            .unwrap()
            .unwrap();
        let checkout = std::path::PathBuf::from(&meta.worktree_path);
        std::fs::remove_file(checkout.join("build/sdk/tables.dat")).unwrap();

        let env_dir = crate::worker_workspace::meta_dir(&paths, "sess-env-recover-1").join("environment");
        let mut journal = latest_preparation_journal(&env_dir).unwrap();
        journal.publication_complete = false;
        journal.selections[1].published = false;
        // Rebuild the attempt-owned staging so recovery can complete it.
        let attempt_dir = env_dir.join(format!("preparation-attempt-{}", journal.attempt));
        std::fs::create_dir_all(attempt_dir.join("build/sdk")).unwrap();
        std::fs::write(attempt_dir.join("build/sdk/tables.dat"), "table-content\n").unwrap();
        std::fs::write(attempt_dir.join("build/sdk/lib.dat"), "dependency-content\n").unwrap();
        journal.save(&env_dir).unwrap();
        // Mark the record in-flight like a crashed run would have left it.
        let mut in_flight = crate::worker_workspace::load_meta(&paths, "sess-env-recover-1")
            .unwrap()
            .unwrap()
            .environment
            .unwrap();
        in_flight.state = EnvironmentState::Planning;
        crate::worker_environment::save_environment_record(&paths, "sess-env-recover-1", &in_flight)
            .unwrap();

        recover_all_and_reconcile(&paths);

        // The missing destination was completed from the attempt journal.
        assert_eq!(
            std::fs::read_to_string(checkout.join("build/sdk/tables.dat")).unwrap(),
            "table-content\n",
            "recovery completes the interrupted publication"
        );
        // Worker source (App.ts) and the other destination are untouched.
        assert_eq!(
            std::fs::read_to_string(checkout.join("App.ts")).unwrap(),
            "committed\n"
        );
        let stored = crate::worker_workspace::load_meta(&paths, "sess-env-recover-1")
            .unwrap()
            .unwrap();
        assert_eq!(stored.environment.unwrap().state, EnvironmentState::Prepared);
        // Attempt-owned staging removed.
        assert!(!attempt_dir.exists());
    }

    #[test]
    fn partial_attempt_is_rolled_back_by_recovery_without_touching_the_checkout() {
        let (_temp, _repo, paths) = preparation_fixture("env-prep-rollback", "sess-env-rollback-1");
        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-rollback-1")
            .unwrap()
            .unwrap();
        let checkout = std::path::PathBuf::from(&meta.worktree_path);

        // A crashed attempt: nothing copied, a stray staging file, a
        // cancelled failure kind.
        let env_dir = crate::worker_workspace::meta_dir(&paths, "sess-env-rollback-1").join("environment");
        std::fs::create_dir_all(&env_dir).unwrap();
        let journal = PreparationJournal {
            attempt: 1,
            run_id: "sess-env-rollback-1".to_string(),
            backend: "private-copy".to_string(),
            selections: vec![JournalEntry {
                path: "build/sdk/lib.dat".to_string(),
                size: "dependency-content\n".len() as u64,
                copied: false,
                published: false,
                hash: None,
                required: false,
            }],
            budget_bytes: 512 * 1024 * 1024,
            copied_bytes: 0,
            failure: Some("preparation cancelled".to_string()),
            failure_kind: Some(PreparationFailureKind::Cancelled),
            generation_id: None,
            publication_complete: false,
            partial_generation: false,
        };
        journal.save(&env_dir).unwrap();
        let attempt_dir = env_dir.join("preparation-attempt-1");
        std::fs::create_dir_all(attempt_dir.join("build/sdk")).unwrap();
        std::fs::write(attempt_dir.join("build/sdk/lib.dat"), "junk").unwrap();

        recover_all_and_reconcile(&paths);

        // Attempt-owned staging removed; checkout never touched.
        assert!(!attempt_dir.exists());
        assert!(!checkout.join("build/sdk/lib.dat").exists());
        assert_eq!(
            std::fs::read_to_string(checkout.join("App.ts")).unwrap(),
            "committed\n"
        );
        let stored = crate::worker_workspace::load_meta(&paths, "sess-env-rollback-1")
            .unwrap()
            .unwrap();
        let record = stored.environment.unwrap();
        assert_eq!(record.state, EnvironmentState::Cancelled);
        assert_eq!(
            record.failure_kind,
            Some(PreparationFailureKind::Cancelled)
        );
    }

    /// Drive recover_all's environment reconciliation over a fixture
    /// (recover_all itself calls reconcile_environment_state per record).
    fn recover_all_and_reconcile(paths: &CodeDwellerPaths) {
        crate::worker_workspace::recover_all(paths);
    }

    // ---- R11: content-hashed identity + revalidation ----

    #[test]
    fn same_sized_changed_input_forces_repreparation_with_a_new_identity() {
        let (_temp, repo, paths) = preparation_fixture("env-prep-reident", "sess-env-reident-1");
        let first = prepare_environment_full(
            &paths,
            "sess-env-reident-1",
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        let generation_one = first.generation_id.clone().unwrap();

        // Same LENGTH, different content: a size-only identity would reuse
        // the stale generation; the content-hashed identity must not.
        let original = std::fs::read_to_string(repo.join("build/sdk/lib.dat")).unwrap();
        let same_sized_replacement: String = original
            .chars()
            .map(|c| if c == 'd' { 'D' } else { c })
            .collect();
        assert_eq!(same_sized_replacement.len(), original.len());
        std::fs::write(repo.join("build/sdk/lib.dat"), &same_sized_replacement).unwrap();

        let second = prepare_environment_full(
            &paths,
            "sess-env-reident-1",
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        assert_eq!(second.state, EnvironmentState::Prepared, "{second:?}");
        assert_ne!(
            second.generation_id, first.generation_id,
            "same-sized changed content must yield a different identity"
        );
        // The private checkout carries the NEW content.
        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-reident-1")
            .unwrap()
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(std::path::Path::new(&meta.worktree_path).join("build/sdk/lib.dat"))
                .unwrap(),
            same_sized_replacement
        );
        let _ = generation_one;
    }

    #[test]
    fn unchanged_prepared_environment_is_reused_after_revalidation() {
        let (_temp, _repo, paths) = preparation_fixture("env-prep-reuse", "sess-env-reuse-1");
        let first = prepare_environment_full(
            &paths,
            "sess-env-reuse-1",
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        // Second call revalidates checkout copies AND parent inputs; nothing
        // changed, so the SAME generation is reused.
        let second = prepare_environment_full(
            &paths,
            "sess-env-reuse-1",
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        assert_eq!(first.generation_id, second.generation_id);
        assert_eq!(second.state, EnvironmentState::Prepared);
    }

    // ---- R5: host preparation admission ----

    #[test]
    fn preparation_admission_bounds_simultaneous_full_tree_preparations() {
        // Drives the shared queue without a fixture, so it takes its turn here.
        let _serial = serialize_preparation_tests();
        let default_max =
            usize::try_from(ProvisionalLimits::default().active_full_tree_preparations_per_host)
                .unwrap_or(1);
        // The host allows exactly `active_full_tree_preparations_per_host`
        // (1) simultaneous full-tree preparations: a second acquirer BLOCKS
        // until the first releases, and a queued-and-cancelled acquirer
        // stops waiting promptly.
        let first =
            acquire_preparation_permit(&take_preparation_cancel("permit-probe-a"), default_max)
                .expect("first permit is free");
        let second = std::thread::spawn(move || {
            acquire_preparation_permit(
                &take_preparation_cancel("permit-probe-b"),
                default_max,
            )
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            !second.is_finished(),
            "the second full-tree preparation must queue: admission bounds concurrency"
        );
        drop(first);
        let second = second.join().unwrap();
        assert!(second.is_ok(), "the permit is granted once released");
        drop(second);

        // Queued + cancelled: the wait must end promptly with a typed
        // cancellation instead of blocking forever. The queued attempt
        // registers first; cancellation never creates a future/pending flag.
        let occupier = acquire_preparation_permit(
            &take_preparation_cancel("permit-probe-d"),
            default_max,
        )
        .expect("occupier holds the only permit");
        let queued = std::thread::spawn(move || {
            acquire_preparation_permit(&take_preparation_cancel("permit-probe-c"), default_max)
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!queued.is_finished(), "the cancelled probe must actually be queued first");
        assert!(
            request_preparation_cancellation("permit-probe-c"),
            "the queued preparation must be reachable through the live cancellation registry"
        );
        for _ in 0..50 {
            if queued.is_finished() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            queued.is_finished(),
            "a queued preparation whose cancellation is requested must stop waiting"
        );
        let queued = queued.join().unwrap();
        assert_eq!(
            queued.unwrap_err(),
            PreparationFailureKind::Cancelled,
            "queue-time cancellation is typed, never a hang or a failure"
        );
        drop(occupier);
        // R5-repair: the limit comes from the ATTEMPT's limits, not a
        // global default — a non-default host preparation limit is honored.
        let mut relaxed = ProvisionalLimits::default();
        relaxed.active_full_tree_preparations_per_host = 2;
        let relaxed_max =
            usize::try_from(relaxed.active_full_tree_preparations_per_host).unwrap_or(2);
        let one = acquire_preparation_permit(&take_preparation_cancel("permit-relaxed-1"), relaxed_max)
            .expect("first of two");
        let two_handle = std::thread::spawn(move || {
            acquire_preparation_permit(&take_preparation_cancel("permit-relaxed-2"), relaxed_max)
        });
        let two = two_handle.join().unwrap();
        assert!(
            two.is_ok(),
            "with a 2-permit limit the second acquisition must be admitted immediately (not queued behind the first)"
        );
        drop(one);
        drop(two);
    }

    #[test]
    fn preparation_admission_is_fifo_for_queued_attempts() {
        // Drives the shared queue without a fixture, so it takes its turn here.
        let _serial = serialize_preparation_tests();
        let max = 1;
        let first = acquire_preparation_permit(
            &take_preparation_cancel("permit-fifo-holder"),
            max,
        )
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();

        let tx_one = tx.clone();
        let one = std::thread::spawn(move || {
            let permit = acquire_preparation_permit(
                &take_preparation_cancel("permit-fifo-1"),
                max,
            )
            .unwrap();
            tx_one.send(1u8).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(25));
            drop(permit);
        });
        for _ in 0..100 {
            let queued = PREPARATION_PERMIT
                .get()
                .map(|(state, _)| state.lock().unwrap().queue.len())
                .unwrap_or(0);
            if queued >= 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        let tx_two = tx.clone();
        let two = std::thread::spawn(move || {
            let permit = acquire_preparation_permit(
                &take_preparation_cancel("permit-fifo-2"),
                max,
            )
            .unwrap();
            tx_two.send(2u8).unwrap();
            drop(permit);
        });
        for _ in 0..100 {
            let queued = PREPARATION_PERMIT
                .get()
                .map(|(state, _)| state.lock().unwrap().queue.len())
                .unwrap_or(0);
            if queued >= 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        drop(first);
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap(), 1);
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap(), 2);
        one.join().unwrap();
        two.join().unwrap();
        unregister_preparation("permit-fifo-holder");
        unregister_preparation("permit-fifo-1");
        unregister_preparation("permit-fifo-2");
    }

    #[test]
    fn concurrent_preparations_serialize_through_admission_and_all_complete() {
        // Two runs over the same repo fire preparations concurrently; the
        // host permit serializes them and both complete with correct
        // content — no interleaved publication, no shared-writer downgrade.
        let (_temp, repo, paths) = preparation_fixture("env-prep-concurrent", "sess-env-conc-1");
        for run_id in ["sess-env-conc-2", "sess-env-conc-3"] {
            crate::worker_workspace::prepare_for_run_at(
                &paths,
                "sess-env-prep-parent",
                repo.to_str().unwrap(),
                run_id,
                "CODING",
                "CODING 1",
                "work",
            )
            .unwrap();
        }
        let handles: Vec<_> = ["sess-env-conc-1", "sess-env-conc-2", "sess-env-conc-3"]
            .into_iter()
            .map(|run_id| {
                let paths = paths.clone();
                std::thread::spawn(move || {
                    prepare_environment_full(
                        &paths,
                        run_id,
                        &ProvisionalLimits::default(),
                        &InheritanceAuthorization::automatic(),
                    )
                    .unwrap()
                })
            })
            .collect();
        for handle in handles {
            let record = handle.join().unwrap();
            assert_eq!(record.state, EnvironmentState::Prepared, "{record:?}");
        }
        // Every run's checkout carries the hydrated content.
        for run_id in ["sess-env-conc-1", "sess-env-conc-2", "sess-env-conc-3"] {
            let meta = crate::worker_workspace::load_meta(&paths, run_id)
                .unwrap()
                .unwrap();
            let content =
                std::fs::read_to_string(std::path::Path::new(&meta.worktree_path).join("build/sdk/lib.dat"))
                    .unwrap();
            assert_eq!(content, "dependency-content\n", "{run_id}");
        }
    }

    // ---- R6: atomic volume reservations ----

    #[test]
    fn volume_reservations_are_atomic_across_concurrent_preparations() {
        // Free space 1000, no reserve: concurrent workers each wanting 300
        // can NEVER reserve more than 1000 in total. The reservations are
        // HELD (returned from the threads and kept alive) so the accounting
        // is observed under real contention.
        let free_override = Some(1000u64);
        let handles: Vec<_> = (0..8)
            .map(|_index| {
                std::thread::spawn(move || {
                    reserve_volume_space("T:\\probe", 300, 0, free_override)
                })
            })
            .collect();
        let held: Vec<_> = handles.into_iter().map(|handle| handle.join().unwrap()).collect();
        let granted = held.iter().filter(|result| result.is_ok()).count();
        assert_eq!(
            granted, 3,
            "exactly floor(1000/300) reservations may hold at once — no overcommit"
        );
        assert_eq!(outstanding_reservations("T:\\probe"), 900);
        // Releasing the held reservations returns the capacity exactly.
        drop(held);
        assert_eq!(outstanding_reservations("T:\\probe"), 0);
        assert!(
            reserve_volume_space("T:\\probe", 1000, 0, free_override).is_ok(),
            "released capacity is usable again"
        );
    }

    #[test]
    fn reservation_refusal_is_typed_and_leaves_no_outstanding_capacity() {
        let before = outstanding_reservations("T:\\refusal");
        let refused = reserve_volume_space("T:\\refusal", u64::MAX, 0, Some(1000));
        assert_eq!(
            refused.unwrap_err(),
            PreparationFailureKind::InsufficientFreeSpace
        );
        assert_eq!(
            outstanding_reservations("T:\\refusal"),
            before,
            "a refused reservation leaves nothing behind"
        );
    }

    fn outstanding_reservations(volume: &str) -> u64 {
        VOLUME_RESERVATIONS
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .get(volume)
            .copied()
            .unwrap_or(0)
    }

    // ---- R7-repair: LIVE cancellation (queued, mid-copy, mid-publication) ----

    /// Fixture variant with many small ignored files so the copy loop runs
    /// long enough for another thread to observe and cancel it.
    fn wide_preparation_fixture(
        label: &str,
        run_id: &str,
        files: usize,
    ) -> (PreparationFixtureScope, std::path::PathBuf, CodeDwellerPaths) {
        let (temp, repo, paths) = preparation_fixture(label, run_id);
        for index in 0..files {
            write(&repo, &format!("build/many/f{index}.dat"), &format!("content-{index}\n"));
        }
        (temp, repo, paths)
    }

    #[test]
    fn running_preparation_is_cancellable_mid_copy() {
        let (_temp, repo, paths) = wide_preparation_fixture("env-prep-live-cancel", "sess-env-live-1", 400);
        let handles = std::thread::spawn({
            let paths = paths.clone();
            move || {
                prepare_environment_full(
                    &paths,
                    "sess-env-live-1",
                    &ProvisionalLimits::default(),
                    &InheritanceAuthorization::automatic(),
                )
                .unwrap()
            }
        });
        // Prove the attempt ENTERED copy work before cancelling.
        let mut entered = false;
        for _ in 0..2000 {
            if preparation_progress("sess-env-live-1").0 >= 5 {
                entered = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(entered, "the preparation never entered its copy phase");
        let reached = request_preparation_cancellation("sess-env-live-1");
        assert!(reached, "a RUNNING preparation must be reachable by the normal cancellation path");

        let record = handles.join().unwrap();
        assert_eq!(record.state, EnvironmentState::Cancelled, "{record:?}");
        assert_eq!(record.failure_kind, Some(PreparationFailureKind::Cancelled));

        // No publication, no source corruption: the worker checkout keeps
        // its exact baseline source files.
        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-live-1")
            .unwrap()
            .unwrap();
        let checkout = std::path::Path::new(&meta.worktree_path);
        assert_eq!(
            std::fs::read_to_string(checkout.join("App.ts")).unwrap().replace("\r\n", "\n"),
            "committed\n"
        );
        assert!(!checkout.join("build/many/f399.dat").exists());
        // Cleanup unregistered exactly once: no live attempt remains.
        let reached_after = request_preparation_cancellation("sess-env-live-1");
        assert!(!reached_after, "no stale registration may remain after the attempt exited");
        let _ = repo;
    }

    #[test]
    fn publication_phase_is_cancellable_and_records_a_partial_generation() {
        let (_temp, _repo, paths) = wide_preparation_fixture("env-prep-live-pub", "sess-env-live-2", 400);
        let handles = std::thread::spawn({
            let paths = paths.clone();
            move || {
                prepare_environment_full(
                    &paths,
                    "sess-env-live-2",
                    &ProvisionalLimits::default(),
                    &InheritanceAuthorization::automatic(),
                )
                .unwrap()
            }
        });
        // Wait until publication has actually started installing files.
        let mut entered = false;
        for _ in 0..20000 {
            if preparation_progress("sess-env-live-2").1 >= 1 {
                entered = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(entered, "the preparation never entered its publication phase");
        let reached = request_preparation_cancellation("sess-env-live-2");
        assert!(reached, "publication must remain cancellable");

        let record = handles.join().unwrap();
        assert_eq!(record.state, EnvironmentState::Cancelled, "{record:?}");
        // The journal records exactly what was installed (partial generation).
        let env_dir = crate::worker_workspace::meta_dir(&paths, "sess-env-live-2").join("environment");
        let journal = latest_preparation_journal(&env_dir).unwrap();
        assert!(
            journal.partial_generation || !journal.selections.iter().any(|entry| entry.published),
            "a cancelled publication records its partial state: {journal:?}"
        );
        // Recovery never promotes a partial/cancelled attempt to Prepared.
        crate::worker_workspace::recover_all(&paths);
        let stored = crate::worker_workspace::load_meta(&paths, "sess-env-live-2")
            .unwrap()
            .unwrap();
        assert_ne!(
            stored.environment.as_ref().map(|record| record.state),
            Some(EnvironmentState::Prepared),
            "a partial generation must never read as Prepared"
        );
    }

    #[test]
    fn duplicate_same_run_preparation_is_rejected_without_stealing_cancellation_ownership() {
        let (_temp, _repo, paths) =
            wide_preparation_fixture("env-prep-duplicate", "sess-env-duplicate-1", 64);
        let run_id = "sess-env-duplicate-1";
        pause_after_first_publication_for_test(run_id);
        let first = std::thread::spawn({
            let paths = paths.clone();
            move || {
                prepare_environment_full(
                    &paths,
                    run_id,
                    &ProvisionalLimits::default(),
                    &InheritanceAuthorization::automatic(),
                )
                .unwrap()
            }
        });
        for _ in 0..5_000 {
            if preparation_progress(run_id).1 >= 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(preparation_active(run_id));

        let duplicate = prepare_environment_full(
            &paths,
            run_id,
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap_err();
        assert!(duplicate.contains("already active"), "{duplicate}");

        assert!(
            request_preparation_cancellation(run_id),
            "the original attempt must retain the live cancellation handle"
        );
        let record = first.join().unwrap();
        assert_eq!(record.state, EnvironmentState::Cancelled);
        assert!(!preparation_active(run_id));
    }

    // ---- R9/R11-repair: worker-modified hydrated files are never replaced ----

    #[test]
    fn worker_modified_hydrated_file_survives_refresh_and_reports_conflict() {
        let (_temp, repo, paths) = preparation_fixture("env-prep-wmod", "sess-env-wmod-1");
        // 1. Hydrate.
        prepare_environment_full(
            &paths,
            "sess-env-wmod-1",
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-wmod-1")
            .unwrap()
            .unwrap();
        let hydrated = std::path::Path::new(&meta.worktree_path).join("build/sdk/lib.dat");
        // 2. The WORKER modifies the hydrated checkout copy.
        std::fs::write(&hydrated, "worker-edit-of-hydrated-file\n").unwrap();
        // 3. The parent version changes (refresh trigger).
        std::fs::write(repo.join("build/sdk/lib.dat"), "parent-refreshed-content\n").unwrap();

        // 4. Reprepare/refresh.
        let record = prepare_environment_full(
            &paths,
            "sess-env-wmod-1",
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();

        // The worker version survived UNCHANGED and the refresh reported a
        // typed conflict instead of replacing it.
        assert_eq!(
            std::fs::read_to_string(&hydrated).unwrap(),
            "worker-edit-of-hydrated-file\n",
            "a worker-modified previously hydrated file must never be deleted"
        );
        assert_eq!(record.state, EnvironmentState::Failed, "{record:?}");
        assert_eq!(record.failure_kind, Some(PreparationFailureKind::Collision));
        assert!(
            record
                .blocker_details
                .iter()
                .any(|detail| detail.contains("worker modified a previously hydrated file")),
            "{record:?}"
        );
    }

    // ---- R10-repair: partial publication honesty ----

    #[test]
    fn partial_publication_failure_records_what_remains_and_never_reads_prepared() {
        let (_temp, repo, paths) = preparation_fixture("env-prep-partial", "sess-env-partial-1");
        // A worker file exists at the SECOND destination: entry 1 publishes,
        // entry 2 collides — a mid-publication failure.
        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-partial-1")
            .unwrap()
            .unwrap();
        let second = std::path::Path::new(&meta.worktree_path).join("build/sdk/tables.dat");
        std::fs::create_dir_all(second.parent().unwrap()).unwrap();
        std::fs::write(&second, "worker-created-tables\n").unwrap();

        let record = prepare_environment_full(
            &paths,
            "sess-env-partial-1",
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        assert_eq!(record.state, EnvironmentState::Failed, "{record:?}");

        // The journal records exactly what remains (partial generation).
        let env_dir = crate::worker_workspace::meta_dir(&paths, "sess-env-partial-1").join("environment");
        let journal = latest_preparation_journal(&env_dir).unwrap();
        assert!(journal.partial_generation, "{journal:?}");
        assert!(journal.selections[0].published);
        assert!(!journal.selections[1].published);

        // Checkout + metadata are consistent: first file present (recorded),
        // worker file intact, record NOT Prepared.
        let first = std::path::Path::new(&meta.worktree_path).join("build/sdk/lib.dat");
        assert!(first.is_file(), "the recorded partial entry is real");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "worker-created-tables\n");
        crate::worker_workspace::recover_all(&paths);
        let stored = crate::worker_workspace::load_meta(&paths, "sess-env-partial-1")
            .unwrap()
            .unwrap();
        assert_ne!(
            stored.environment.as_ref().map(|record| record.state),
            Some(EnvironmentState::Prepared),
            "a partial generation must never read as Prepared"
        );

        // After the blocker is removed, a retry refreshes its OWN published
        // entry (hash-verified) and completes.
        std::fs::remove_file(&second).unwrap();
        let retry = prepare_environment_full(
            &paths,
            "sess-env-partial-1",
            &ProvisionalLimits::default(),
            &InheritanceAuthorization::automatic(),
        )
        .unwrap();
        assert_eq!(retry.state, EnvironmentState::Prepared, "{retry:?}");
        let _ = repo;
    }

    // ---- R10-repair: staged content verification + generation identity ----

    /// Build an interrupted all-copied/unpublished attempt with real staged
    /// content (hashes recorded), like a crash between copy and publication.
    fn stage_interrupted_attempt(paths: &CodeDwellerPaths, repo: &std::path::Path, run_id: &str) {
        crate::worker_workspace::load_meta(paths, run_id)
            .unwrap()
            .expect("worker metadata exists before staging an attempt");
        let env_dir = crate::worker_workspace::meta_dir(paths, run_id).join("environment");
        std::fs::create_dir_all(&env_dir).unwrap();
        let attempt_dir = env_dir.join("preparation-attempt-1");
        let mut selections = Vec::new();
        for rel in ["build/sdk/lib.dat", "build/sdk/tables.dat"] {
            let source = repo.join(rel);
            let staged = attempt_dir.join(rel);
            std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
            let (_bytes, hash) = copy_file_hashed(&source, &staged).unwrap();
            selections.push(JournalEntry {
                path: rel.to_string(),
                size: std::fs::symlink_metadata(&source).unwrap().len(),
                copied: true,
                published: false,
                hash: Some(hash),
                required: false,
            });
        }
        PreparationJournal {
            attempt: 1,
            run_id: run_id.to_string(),
            backend: "private-copy".to_string(),
            selections,
            budget_bytes: 512 * 1024 * 1024,
            copied_bytes: 2,
            failure: None,
            failure_kind: None,
            generation_id: None,
            publication_complete: false,
            partial_generation: false,
        }
        .save(&env_dir)
        .unwrap();
    }

    #[test]
    fn tampered_staging_is_never_published_by_recovery() {
        let (_temp, repo, paths) = preparation_fixture("env-prep-tamper", "sess-env-tamper-1");
        stage_interrupted_attempt(&paths, &repo, "sess-env-tamper-1");
        // Tamper: replace one staged file with DIFFERENT content.
        let staged = crate::worker_workspace::meta_dir(&paths, "sess-env-tamper-1")
            .join("environment/preparation-attempt-1/build/sdk/tables.dat");
        std::fs::write(&staged, "tampered-content\n").unwrap();

        crate::worker_workspace::recover_all(&paths);

        // Nothing was published; the record says verification failed.
        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-tamper-1")
            .unwrap()
            .unwrap();
        let checkout = std::path::Path::new(&meta.worktree_path);
        assert!(
            !checkout.join("build/sdk/lib.dat").exists() && !checkout.join("build/sdk/tables.dat").exists(),
            "tampered staging must never reach the checkout"
        );
        let record = stored_environment_record(&paths, "sess-env-tamper-1");
        assert_eq!(record.state, EnvironmentState::Failed);
        assert_eq!(
            record.failure_kind,
            Some(PreparationFailureKind::VerificationFailed)
        );
        // The attempt-owned staging was rolled back.
        assert!(!staged.exists());
    }

    #[test]
    fn tampered_already_published_entry_prevents_recovery_from_blessing_or_finishing_generation() {
        let (_temp, repo, paths) =
            preparation_fixture("env-prep-published-tamper", "sess-env-published-tamper-1");
        let run_id = "sess-env-published-tamper-1";
        stage_interrupted_attempt(&paths, &repo, run_id);
        let env_dir = crate::worker_workspace::meta_dir(&paths, run_id).join("environment");
        let attempt_dir = env_dir.join("preparation-attempt-1");
        let mut journal = PreparationJournal::load(&env_dir, 1).unwrap();
        let meta = crate::worker_workspace::load_meta(&paths, run_id).unwrap().unwrap();
        let checkout = std::path::PathBuf::from(&meta.worktree_path);

        // Simulate a crash after the first entry was atomically published and
        // journaled, but before the second entry or generation finalization.
        let first = journal.selections[0].path.clone();
        let first_source = attempt_dir.join(&first);
        let first_destination = checkout.join(&first);
        std::fs::create_dir_all(first_destination.parent().unwrap()).unwrap();
        rename_if_absent(&first_source, &first_destination).unwrap();
        journal.selections[0].published = true;
        journal.save(&env_dir).unwrap();

        // A worker/external actor changes the already-published destination
        // before restart. Recovery must neither overwrite/bless it nor publish
        // the remaining staged entry and call the mixed state Prepared.
        std::fs::write(&first_destination, "worker-modified-after-crash\n").unwrap();
        let second = journal.selections[1].path.clone();
        let second_destination = checkout.join(&second);

        crate::worker_workspace::recover_all(&paths);

        assert_eq!(
            std::fs::read_to_string(&first_destination).unwrap(),
            "worker-modified-after-crash\n",
            "recovery must preserve changed checkout content"
        );
        assert!(
            !second_destination.exists(),
            "recovery must not continue publishing a generation whose prior destination no longer verifies"
        );
        let record = stored_environment_record(&paths, run_id);
        assert_eq!(record.state, EnvironmentState::Failed);
        assert_eq!(
            record.failure_kind,
            Some(PreparationFailureKind::VerificationFailed)
        );
        let reconciled = PreparationJournal::load(&env_dir, 1).unwrap();
        assert!(reconciled.partial_generation);
        assert_eq!(
            reconciled.failure_kind,
            Some(PreparationFailureKind::VerificationFailed)
        );
    }

    #[test]
    fn crash_before_generation_identity_never_yields_prepared() {
        let (_temp, repo, paths) = preparation_fixture("env-prep-nogen", "sess-env-nogen-1");
        stage_interrupted_attempt(&paths, &repo, "sess-env-nogen-1");
        // The journal has NO generation identity (crash before finalization)
        // and its staged content is INTACT — publication may complete, but
        // the environment must not become Prepared without an identity.

        crate::worker_workspace::recover_all(&paths);

        let meta = crate::worker_workspace::load_meta(&paths, "sess-env-nogen-1")
            .unwrap()
            .unwrap();
        let checkout = std::path::Path::new(&meta.worktree_path);
        assert_eq!(
            std::fs::read_to_string(checkout.join("build/sdk/lib.dat")).unwrap(),
            "dependency-content\n",
            "verified staged content completes the publication"
        );
        let record = stored_environment_record(&paths, "sess-env-nogen-1");
        assert_ne!(
            record.state,
            EnvironmentState::Prepared,
            "no Prepared state may exist without a validated generation identity: {record:?}"
        );
        assert_eq!(record.state, EnvironmentState::Failed);
        assert_eq!(
            record.failure_kind,
            Some(PreparationFailureKind::VerificationFailed)
        );
        assert!(record.generation_id.is_none());
    }

    fn stored_environment_record(paths: &CodeDwellerPaths, run_id: &str) -> EnvironmentRecord {
        crate::worker_workspace::load_meta(paths, run_id)
            .unwrap()
            .unwrap()
            .environment
            .unwrap_or_default()
    }

    #[test]
    fn missing_settings_file_is_the_default() {
        let temp = TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        let settings = load_project_environment_settings(&paths, Some("absent-project")).unwrap();
        assert_eq!(settings, ProjectEnvironmentSettings::default());
    }

    #[test]
    fn execution_capacity_missing_global_settings_use_default_half_logical_processor_heuristic() {
        let temp = TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "capacity-default".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();

        let expected = default_execution_capacity_settings();
        assert_eq!(load_execution_capacity_settings(&paths, None).unwrap(), expected);
        assert_eq!(expected.per_project, expected.per_host);
    }

    #[test]
    fn execution_capacity_default_heuristic_is_half_logical_processors_without_a_cap() {
        assert_eq!(
            default_execution_capacity_for_logical_processors(1),
            ExecutionCapacitySettings {
                per_host: 1,
                per_project: 1,
            }
        );
        assert_eq!(
            default_execution_capacity_for_logical_processors(4),
            ExecutionCapacitySettings {
                per_host: 2,
                per_project: 2,
            }
        );
        assert_eq!(
            default_execution_capacity_for_logical_processors(8),
            ExecutionCapacitySettings {
                per_host: 4,
                per_project: 4,
            }
        );
        assert_eq!(
            default_execution_capacity_for_logical_processors(16),
            ExecutionCapacitySettings {
                per_host: 8,
                per_project: 8,
            }
        );
        assert_eq!(
            default_execution_capacity_for_logical_processors(32),
            ExecutionCapacitySettings {
                per_host: 16,
                per_project: 16,
            }
        );
    }

    #[test]
    fn execution_capacity_custom_values_may_exceed_the_default() {
        let temp = TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "capacity-custom".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        std::fs::write(
            paths.config.join("app.json"),
            br#"{"executionCapacity":{"mode":"custom","perHost":32,"perProject":24}}"#,
        )
        .unwrap();

        assert_eq!(
            load_execution_capacity_settings(&paths, None).unwrap(),
            ExecutionCapacitySettings {
                per_host: 32,
                per_project: 24,
            }
        );
    }

    #[test]
    fn execution_capacity_custom_and_project_lower_ceiling_are_authoritative() {
        let temp = TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "capacity-override".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        std::fs::write(
            paths.config.join("app.json"),
            br#"{"executionCapacity":{"mode":"custom","perHost":12,"perProject":10}}"#,
        )
        .unwrap();
        save_project_environment_settings(
            &paths,
            "project-capacity",
            &ProjectEnvironmentSettings {
                execution_capacity_per_project: Some(6),
                ..ProjectEnvironmentSettings::default()
            },
        )
        .unwrap();

        assert_eq!(
            load_execution_capacity_settings(&paths, Some("project-capacity")).unwrap(),
            ExecutionCapacitySettings {
                per_host: 12,
                per_project: 6,
            }
        );
    }

    #[test]
    fn execution_capacity_invalid_global_or_widening_project_override_fails_loudly() {
        let temp = TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "capacity-invalid".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        std::fs::write(
            paths.config.join("app.json"),
            br#"{"executionCapacity":{"mode":"custom","perHost":0,"perProject":1}}"#,
        )
        .unwrap();
        assert!(load_execution_capacity_settings(&paths, None)
            .unwrap_err()
            .contains("perHost must be at least 1"));

        std::fs::write(
            paths.config.join("app.json"),
            br#"{"executionCapacity":{"mode":"custom","perHost":2,"perProject":2}}"#,
        )
        .unwrap();
        save_project_environment_settings(
            &paths,
            "project-capacity",
            &ProjectEnvironmentSettings {
                execution_capacity_per_project: Some(3),
                ..ProjectEnvironmentSettings::default()
            },
        )
        .unwrap();
        assert!(load_execution_capacity_settings(&paths, Some("project-capacity"))
            .unwrap_err()
            .contains("cannot exceed global perProject 2"));
    }


    #[test]
    fn workspace_environment_evidence_replaces_an_existing_generation() {
        let temp = TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "workspace-env-replace".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let workspace = crate::workspace_assignment::WorkspaceRef {
            workspace_id: "ws-env-replace".to_string(),
            incarnation: "inc-env-replace".to_string(),
        };
        let first = EnvironmentRecord {
            state: EnvironmentState::Prepared,
            policy: EnvironmentPolicy::AutomaticBounded,
            plan_ref: None,
            blockers: Vec::new(),
            blocker_details: Vec::new(),
            estimated_bytes: 0,
            capture_consistency: CaptureConsistency::Coordinated,
            generation_id: Some("generation-1".to_string()),
            failure_kind: None,
            updated_at: crate::worker_workspace::now_stamp_public(),
        };
        let mut second = first.clone();
        second.generation_id = Some("generation-2".to_string());
        second.updated_at = crate::worker_workspace::now_stamp_public();

        publish_workspace_environment_record(&paths, &workspace, &first).unwrap();
        publish_workspace_environment_record(&paths, &workspace, &second).unwrap();
        assert_eq!(
            load_workspace_environment_record(&paths, &workspace)
                .unwrap()
                .unwrap()
                .generation_id,
            second.generation_id
        );
    }

    // End-to-end P4: plan a run's environment, persist the reviewable plan,
    // and record a blocked/queued environment state on the meta.
    #[test]
    fn plan_worker_environment_persists_record_and_reviewable_plan() {
        let (temp, repo) = init_repo("env-e2e");
        write(&repo, "App.ts", "committed\n");
        write(&repo, ".gitignore", "build/\n");
        commit_all(&repo);
        write(&repo, "build/deps/lib.dat", "ignored-dep\n");
        write(&repo, "build/missing-required.dat", &"x".repeat(8));
        std::fs::remove_file(repo.join("build/missing-required.dat")).unwrap();

        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        save_project_environment_settings(
            &paths,
            "proj-env-e2e",
            &settings_for(
                EnvironmentPolicy::AutomaticBounded,
                &["build/missing-required.dat"],
                &[],
            ),
        )
        .unwrap();

        // A run with project identity bound.
        let run_id = "sess-env-e2e-1";
        std::fs::create_dir_all(crate::worker_workspace::meta_dir(&paths, run_id)).unwrap();
        let meta = crate::worker_workspace::WorkerWorkspaceMeta {
            run_session_id: run_id.to_string(),
            parent_session_id: "sess-env-e2e-parent".to_string(),
            project_id: Some("proj-env-e2e".to_string()),
            repo_root: crate::worker_workspace::canonical_root_str(repo.to_str().unwrap()).unwrap(),
            workspace_root: crate::worker_workspace::canonical_root_str(repo.to_str().unwrap()).unwrap(),
            ..Default::default()
        };
        crate::worker_workspace::save_meta(&paths, &meta).unwrap();

        let record = plan_worker_environment_with(&paths, run_id, &InheritanceAuthorization::automatic()).unwrap();
        assert!(record.blockers.contains(&PlanBlocker::MissingLocalInput));
        assert_eq!(record.state, EnvironmentState::Blocked);
        assert!(record.plan_ref.is_some());

        // The full plan file exists and is retrievable by reference.
        let plan_path = crate::worker_workspace::meta_dir(&paths, run_id).join(record.plan_ref.as_deref().unwrap());
        assert!(plan_path.is_file());
        let plan_body = std::fs::read_to_string(&plan_path).unwrap();
        assert!(plan_body.contains("build/deps/lib.dat"), "inventory persisted: {plan_body}");

        // The record is on the meta; legacy absence would have been unknown.
        let stored = crate::worker_workspace::load_meta(&paths, run_id).unwrap().unwrap();
        let environment = stored.environment.expect("environment record persisted");
        assert_eq!(environment.state, EnvironmentState::Blocked);

        // Summary projects the record's own state, never "ready".
        let summary = crate::worker_workspace::workspace_summary(&paths, run_id).unwrap();
        assert_eq!(summary["environmentState"], serde_json::json!("blocked"));
    }

    #[test]
    fn a_fitting_plan_records_queued_planning_state() {
        let (temp, repo) = init_repo("env-e2e-fit");
        write(&repo, "App.ts", "committed\n");
        write(&repo, ".gitignore", "build/\n");
        commit_all(&repo);
        write(&repo, "build/lib.dat", "dep\n");

        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        let run_id = "sess-env-e2e-2";
        std::fs::create_dir_all(crate::worker_workspace::meta_dir(&paths, run_id)).unwrap();
        let meta = crate::worker_workspace::WorkerWorkspaceMeta {
            run_session_id: run_id.to_string(),
            repo_root: crate::worker_workspace::canonical_root_str(repo.to_str().unwrap()).unwrap(),
            workspace_root: crate::worker_workspace::canonical_root_str(repo.to_str().unwrap()).unwrap(),
            ..Default::default()
        };
        crate::worker_workspace::save_meta(&paths, &meta).unwrap();

        let record = plan_worker_environment_with(&paths, run_id, &InheritanceAuthorization::automatic()).unwrap();
        assert!(record.blockers.is_empty(), "{record:?}");
        assert_eq!(record.state, EnvironmentState::Planning);
    }

    /// Minimal P10 preparation-cost remeasurement. Correctness/FIFO serialization
    /// is covered by normal tests; this opt-in bench retains only the realistic
    /// 1000-small-files + 32 MiB copy-cost measurement behind the one-preparation
    /// host default.
    #[test]
    #[ignore = "P10 concurrent preparation measurement — explicit opt-in only"]
    fn p10_measure_concurrent_preparation_small_files_and_large_binary() {
        use std::time::Instant;

        let (_scope, repo, paths) =
            preparation_fixture("p10-env-concurrent-bench", "sess-p10-env-concurrent-a");
        for index in 0..1000usize {
            write(
                &repo,
                &format!("build/small/f{index:04}.dat"),
                &"s".repeat(1024),
            );
        }
        std::fs::create_dir_all(repo.join("build/large")).unwrap();
        std::fs::write(
            repo.join("build/large/blob.bin"),
            vec![0x5au8; 32 * 1024 * 1024],
        )
        .unwrap();

        crate::worker_workspace::prepare_for_run_at(
            &paths,
            "sess-env-prep-parent",
            repo.to_str().unwrap(),
            "sess-p10-env-concurrent-b",
            "CODING",
            "CODING 2",
            "work",
        )
        .unwrap();

        let started = Instant::now();
        let workers = ["sess-p10-env-concurrent-a", "sess-p10-env-concurrent-b"]
            .into_iter()
            .map(|run_id| {
                let paths = paths.clone();
                std::thread::spawn(move || {
                    let one = Instant::now();
                    let record = prepare_environment_full(
                        &paths,
                        run_id,
                        &ProvisionalLimits::default(),
                        &InheritanceAuthorization::automatic(),
                    )
                    .unwrap();
                    assert_eq!(record.state, EnvironmentState::Prepared);
                    (one.elapsed().as_millis(), record.estimated_bytes)
                })
            })
            .collect::<Vec<_>>();

        let results = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>();
        println!(
            "P10-MEASURE concurrent_preparation total_wall_ms={} runs={results:?}",
            started.elapsed().as_millis(),
        );
    }

}
