//! Containment — the dedicated Windows restricted-execution backend.
//!
//! Containment and workspace **isolation** are deliberately separate controls
//! and must never be conflated:
//!
//! * **Isolation** decides *where* work happens (main direct vs managed Main
//!   worktree; shared subagent vs private child worktree). See
//!   [`crate::workspace_assignment::SessionWorkspacePolicy`].
//! * **Containment** decides *under which account* external programs run:
//!   the dedicated sandbox Windows account, its restricted token, the ACL
//!   projection/reconciliation that keeps it usable, and the runtime facade /
//!   related containment machinery.
//!
//! # Authority model
//!
//! The permission system is the single line in the sand. Once an action is
//! authorized by the applicable permission boundary, allowlist, or explicit
//! user approval, a lower execution mechanism must not independently overrule
//! that authorization. This module exists so containment is resolved *before*
//! the permission decision instead of acting as a second, post-hoc veto:
//!
//! ```text
//! action requested
//! → determine execution requirements
//! → containment preflight/resolution      (this module)
//! → determine the ACTUAL permission required
//! → permission engine decides
//! → execute exactly what was authorized
//! ```
//!
//! When containment is requested but cannot be satisfied, the failure is the
//! typed [`CONTAINMENT_UNAVAILABLE`] result and is folded into permission
//! resolution as the
//! [`uncontained_execution`](crate::permission_registry::UNCONTAINED_EXECUTION)
//! requirement. It is **never** a terminal post-approval denial:
//!
//! ```text
//! requested command
//! → contained execution unavailable
//! → execution now requires permission for uncontained/host execution
//! → existing permission boundary/allowlist may authorize it
//! → otherwise prompt the user
//! → YES = execute on host   NO = stop
//! ```
//!
//! Once the permission system authorizes host execution, containment gets no
//! second veto. A failure in containment infrastructure is a containment
//! failure, not a permission denial.

use crate::commands::{CommandError, CommandResult};
use crate::paths::CodeDwellerPaths;
use crate::permission_registry as registry;
use serde::{Deserialize, Serialize};
use std::fs;
use tauri::State;

/// Stable typed code every containment failure is reported under. It is what a
/// caller matches on to distinguish "containment could not be satisfied" from
/// "the permission system denied this action".
pub const CONTAINMENT_UNAVAILABLE: &str = "containment_unavailable";

/// The protected permission requested when containment cannot be satisfied and
/// execution must therefore run under the normal signed-in host account.
pub const UNCONTAINED_EXECUTION_PERMISSION: &str = registry::UNCONTAINED_EXECUTION;

pub const CONTAINMENT_SETTINGS_SCHEMA: u32 = 1;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegratedShell {
    #[default]
    Flint,
    #[serde(rename = "powershell")]
    PowerShell,
    Wsl2,
}

impl IntegratedShell {
    pub fn runtime(self) -> &'static str {
        match self { Self::Flint => "flint", Self::PowerShell => "powershell", Self::Wsl2 => "wsl2" }
    }
}

/// Filename under `config/`. Separate from every workspace/isolation setting so
/// the two controls can never be read or written as one value.
const CONTAINMENT_SETTINGS_FILE: &str = "execution-containment-settings.json";

/// Which execution backend a launch is authorized to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainmentMode {
    /// Run under the normal logged-in host account. Nothing in the dedicated
    /// sandbox account / toolchain ACL system is provisioned, inspected,
    /// reconciled, repaired, or otherwise touched for this execution.
    Host,
    /// Run through the dedicated-user containment backend.
    Contained,
}

/// The durable Containment setting. Deliberately its own record: it is not
/// derived from, written into, or migrated together with the workspace
/// isolation policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainmentSettings {
    #[serde(default)]
    pub integrated_shell: IntegratedShell,
    #[serde(default)]
    pub wsl_distribution: Option<String>,
    pub schema: u32,
    /// `false` (the default) means external programs run under the normal
    /// logged-in host account and the containment machinery is never touched.
    pub enabled: bool,
    /// Bumped by every successful change so a racing writer loses with a typed
    /// refusal instead of silently overwriting.
    pub revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

impl Default for ContainmentSettings {
    fn default() -> Self {
        Self {
            integrated_shell: IntegratedShell::Flint,
            wsl_distribution: None,
            schema: CONTAINMENT_SETTINGS_SCHEMA,
            enabled: false,
            revision: 1,
            updated_at: None,
        }
    }
}

/// The resolved containment posture for one requested execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainmentResolution {
    /// The backend this execution is allowed to use.
    pub mode: ContainmentMode,
    /// `true` when the Containment setting governs this execution at all.
    /// `false` means containment was never requested, so there is no
    /// containment boundary to cross and nothing to bypass.
    pub requested: bool,
    /// `Some(typed detail)` when containment was requested but could not be
    /// satisfied. The execution then needs `uncontained_execution` authority;
    /// it is never, by itself, a reason to stop.
    pub unavailable: Option<String>,
}

impl ContainmentResolution {
    /// Containment was never requested for this call: host execution needs no
    /// authority beyond the call's ordinary permissions.
    pub fn not_requested() -> Self {
        Self {
            mode: ContainmentMode::Host,
            requested: false,
            unavailable: None,
        }
    }

    /// Whether permission resolution must additionally require
    /// `uncontained_execution` for this call.
    pub fn requires_uncontained_execution(&self) -> bool {
        self.unavailable.is_some()
    }

    /// The typed `containment_unavailable` detail, if any.
    pub fn unavailable_detail(&self) -> Option<&str> {
        self.unavailable.as_deref()
    }

    /// Resolve the mode this launch may actually use, given whether the
    /// permission system authorized the required authority.
    ///
    /// * Containment OFF → host, always. No permission beyond the ordinary
    ///   ones is needed because no containment boundary is being crossed.
    /// * Containment ON and satisfied → contained, only for an authorized call.
    /// * Containment ON and unavailable → host, only when
    ///   `uncontained_execution` was authorized; otherwise a typed refusal.
    ///
    /// A denial from the permission system stays authoritative in every case.
    pub fn authorized_mode(&self, permission_granted: bool) -> Result<ContainmentMode, String> {
        if !permission_granted {
            return Err(format!(
                "{CONTAINMENT_UNAVAILABLE}: permission denied the requested execution"
            ));
        }
        Ok(self.mode)
    }
}

/// Format a containment preflight failure as the stable typed result. Kept in
/// one place so no caller can report it as a permission denial by accident.
pub fn unavailable_error(detail: impl std::fmt::Display) -> String {
    format!("{CONTAINMENT_UNAVAILABLE}: {detail}")
}

/// Typed marker for a containment failure proven to have been raised **before
/// the target process was created**.
///
/// Such a failure is an input to permission resolution, not a veto: the action
/// was already authorized to run, only *which account* runs it changed. It may
/// therefore be taken back to the permission engine for
/// [`UNCONTAINED_EXECUTION_PERMISSION`] and, if that authorizes host
/// execution, retried on the host — with no risk of the command running twice,
/// because the contained process is proven never to have started.
pub const CONTAINMENT_UNAVAILABLE_PRE_PROCESS: &str = "containment_unavailable_pre_process";

pub fn pre_process_unavailable_error(detail: impl std::fmt::Display) -> String {
    format!("{CONTAINMENT_UNAVAILABLE_PRE_PROCESS}: {detail}")
}

/// A containment failure raised before the target process existed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LateContainmentFailure {
    pub detail: String,
}

impl LateContainmentFailure {
    pub fn new(detail: impl std::fmt::Display) -> Self {
        Self {
            detail: detail.to_string(),
        }
    }

    pub fn to_error(&self) -> String {
        pre_process_unavailable_error(&self.detail)
    }

    /// Recover a late containment failure from a reported tool error.
    ///
    /// Returns `None` unless the error carries the explicit pre-process
    /// marker: a failure that cannot prove the process never started is
    /// terminal and must never be retried. The marker is searched for rather
    /// than anchored at the start, because launch errors travel wrapped in
    /// tool/Flint prose.
    pub fn from_error(error: &str) -> Option<Self> {
        let needle = format!("{CONTAINMENT_UNAVAILABLE_PRE_PROCESS}: ");
        let at = error.find(&needle)?;
        let rest = &error[at + needle.len()..];
        let rest = rest.lines().next().unwrap_or(rest).trim();
        Some(Self::new(rest))
    }
}

/// What the permission system authorizes for a late containment failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UncontainedAuthorization {
    /// An existing permission boundary, allowlist/preapproval or standing grant
    /// already authorizes uncontained execution. No prompt is needed.
    AlreadyAuthorized,
    /// The user explicitly approved uncontained execution for this action.
    Approved,
    /// The permission system denied uncontained execution.
    Denied,
}

/// What the dispatcher must do with a late containment failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LateContainmentPlan {
    /// Execute the same authorized action on the host account. Reachable only
    /// while the contained process is proven not to have started, so one
    /// action can never execute twice.
    RetryOnHost { detail: String },
    /// Stop: the permission system denied the execution that would actually
    /// occur.
    Stop { detail: String },
}

/// A late containment failure may only decide **which permission is required**.
/// What happens next is entirely the permission system's answer: containment
/// never vetoes an action the permission system has authorized, and never
/// downgrades execution on its own.
pub fn plan_late_containment(
    failure: &LateContainmentFailure,
    authorization: UncontainedAuthorization,
) -> LateContainmentPlan {
    match authorization {
        UncontainedAuthorization::AlreadyAuthorized | UncontainedAuthorization::Approved => {
            LateContainmentPlan::RetryOnHost {
                detail: failure.detail.clone(),
            }
        }
        UncontainedAuthorization::Denied => LateContainmentPlan::Stop {
            detail: failure.detail.clone(),
        },
    }
}

pub fn settings_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.config.join(CONTAINMENT_SETTINGS_FILE)
}

/// Read the durable Containment setting.
///
/// * Missing file → [`ContainmentSettings::default`] (containment OFF); the
///   absence of a setting is never silently upgraded into forced containment.
/// * Corrupt/unreadable file → typed error. [`resolve_containment`] turns that
///   into `containment_unavailable` so the permission system — not a guess —
///   decides what may run.
pub fn read_settings(paths: &CodeDwellerPaths) -> Result<ContainmentSettings, String> {
    let path = settings_path(paths);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ContainmentSettings::default())
        }
        Err(error) => return Err(format!("read {}: {error}", path.display())),
    };
    let settings: ContainmentSettings = serde_json::from_slice(&bytes)
        .map_err(|error| format!("parse {}: {error}", path.display()))?;
    if settings.schema != CONTAINMENT_SETTINGS_SCHEMA {
        return Err(format!(
            "parse {}: unsupported containment settings schema {}",
            path.display(),
            settings.schema
        ));
    }
    if settings.enabled && settings.integrated_shell != IntegratedShell::Flint {
        return Err("invalid execution settings: containment is enabled with a non-Flint shell; select Flint or explicitly disable containment".into());
    }
    Ok(settings)
}

fn write_settings(paths: &CodeDwellerPaths, settings: &ContainmentSettings) -> Result<(), String> {
    let path = settings_path(paths);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create containment config dir: {error}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(
        &tmp,
        serde_json::to_vec_pretty(settings)
            .map_err(|error| format!("serialize containment settings: {error}"))?,
    )
    .map_err(|error| format!("write containment settings: {error}"))?;
    fs::rename(&tmp, &path).map_err(|error| format!("commit containment settings: {error}"))
}

/// Change the Containment setting. This never touches workspace isolation.
pub fn set_enabled(paths: &CodeDwellerPaths, enabled: bool) -> Result<ContainmentSettings, String> {
    let _guard = crate::permissions::acquire_execution_permission_launch_guard()?;
    let current = read_settings(paths)?;
    if enabled && current.integrated_shell != IntegratedShell::Flint {
        return Err("Containment is available only with Flint. Select Flint before enabling containment.".into());
    }
    let settings = ContainmentSettings {
        integrated_shell: current.integrated_shell,
        wsl_distribution: current.wsl_distribution,
        schema: CONTAINMENT_SETTINGS_SCHEMA,
        enabled,
        revision: current.revision.checked_add(1).ok_or("execution settings revision exhausted")?,
        updated_at: Some(crate::worker_workspace::now_stamp_public()),
    };
    write_settings(paths, &settings)?;
    Ok(settings)
}

pub fn set_integrated_shell(paths: &CodeDwellerPaths, shell: IntegratedShell, distribution: Option<&str>) -> Result<ContainmentSettings, String> {
    let _guard = crate::permissions::acquire_execution_permission_launch_guard()?;
    let mut settings = read_settings(paths)?;
    if shell != IntegratedShell::Flint && settings.enabled {
        return Err("Turn off Containment explicitly before selecting PowerShell or WSL2. The shell and containment settings have not changed.".into());
    }
    settings.integrated_shell = shell;
    let distribution = distribution.map(str::trim).filter(|value| !value.is_empty());
    if distribution.is_some_and(|value| value.starts_with('-') || value.chars().any(char::is_control)) {
        return Err("WSL distribution must be an installed distribution name".into());
    }
    settings.wsl_distribution = distribution.map(str::to_string);
    settings.revision = settings.revision.checked_add(1).ok_or("execution settings revision exhausted")?;
    settings.updated_at = Some(crate::worker_workspace::now_stamp_public());
    write_settings(paths, &settings)?;
    Ok(settings)
}

// ---------------------------------------------------------------------------
// Containment preflight / resolution
// ---------------------------------------------------------------------------

/// Containment preflight: prove the dedicated restricted-execution backend can
/// actually be used for this owner *before* the permission engine decides.
///
/// This deliberately covers exactly the checks that used to run after
/// authorization and could kill an already-approved action — the authoritative
/// assignment, the backend policy revision, the sandbox account + DPAPI
/// credential, the **shared-toolchain reconciliation** (the `.rust` class of
/// failure) and the held ordinary-access revalidation.
///
/// Every failure here is a *containment* failure and is fed back into
/// permission resolution; none of it is a permission denial.
/// [`crate::sandbox_account::ensure_sandbox_shared_toolchain_access_for_launch`]
/// still validates the whole discovered toolchain set for a contained launch —
/// that invariant is preserved on purpose; it simply no longer occurs after the
/// permission system has already said yes.
#[cfg(windows)]
pub fn preflight(paths: &CodeDwellerPaths, owner_session_id: &str) -> Result<(), String> {
    let assignment =
        crate::workspace_assignment::resolve_execution_assignment(paths, owner_session_id)
            .map_err(|error| {
                format!("containment needs an authoritative execution assignment: {error:?}")
            })?;
    if assignment.backend_policy_revision
        != crate::sandbox_account::DEDICATED_USER_BACKEND_POLICY_REVISION
    {
        return Err(format!(
            "unknown backend policy revision {}",
            assignment.backend_policy_revision
        ));
    }
    let (_record, _credential) =
        crate::sandbox_account::ensure_provisioned_for_canonical_launch(&paths.data_root)
            .map_err(|error| format!("sandbox account/toolchain preflight failed: {error}"))?;
    let record = crate::sandbox_account::load_sandbox_record(&paths.data_root)
        .map_err(|error| format!("sandbox account record reload failed: {error}"))?
        .ok_or_else(|| "sandbox account record vanished after preflight".to_string())?;
    crate::sandbox_account::revalidate_all_sandbox_ordinary_access_for_launch(
        &paths.data_root,
        &record,
    )
    .map_err(|error| format!("sandbox held ordinary-access validation failed: {error}"))?;
    Ok(())
}

#[cfg(not(windows))]
pub fn preflight(_paths: &CodeDwellerPaths, _owner_session_id: &str) -> Result<(), String> {
    Err("restricted-execution containment is Windows-only".to_string())
}

/// Resolve containment for one requested execution. This is the step between
/// "determine execution requirements" and "determine the actual permission
/// required".
///
/// * Containment OFF → [`ContainmentResolution::not_requested`] with **no**
///   containment touch at all: the sandbox account, its toolchain ACL ledger
///   and the runtime facade are not provisioned, inspected, reconciled or
///   repaired for this execution. Flint classification, permissions, protected
///   boundaries, secret controls and network controls still apply normally.
/// * Containment ON → preflight; success means the contained backend is
///   available, failure means `containment_unavailable`.
/// * No authoritative assignment → containment does not apply to this call
///   (there is no assigned lane that could run contained), so nothing is
///   bypassed and nothing extra is required.
pub fn resolve_containment(
    paths: &CodeDwellerPaths,
    owner_session_id: Option<&str>,
) -> ContainmentResolution {
    let settings = match read_settings(paths) {
        Ok(settings) => settings,
        Err(error) => {
            return ContainmentResolution {
                mode: ContainmentMode::Host,
                requested: true,
                unavailable: Some(unavailable_error(format!(
                    "containment settings are unreadable: {error}"
                ))),
            }
        }
    };
    if !settings.enabled {
        return ContainmentResolution::not_requested();
    }
    let Some(owner) = owner_session_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return ContainmentResolution::not_requested();
    };
    match crate::workspace_assignment::resolve_execution_assignment(paths, owner) {
        Ok(_) => {}
        Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. }) => {
            // No assigned lane exists for this owner, so no contained lane
            // could have been used. Containment is not applicable — this is
            // not a bypass and demands no extra authority.
            return ContainmentResolution::not_requested();
        }
        Err(error) => {
            return ContainmentResolution {
                mode: ContainmentMode::Host,
                requested: true,
                unavailable: Some(unavailable_error(format!(
                    "execution assignment could not be resolved: {error:?}"
                ))),
            }
        }
    }
    match preflight(paths, owner) {
        Ok(()) => ContainmentResolution {
            mode: ContainmentMode::Contained,
            requested: true,
            unavailable: None,
        },
        Err(detail) => ContainmentResolution {
            mode: ContainmentMode::Host,
            requested: true,
            unavailable: Some(unavailable_error(detail)),
        },
    }
}


// ---------------------------------------------------------------------------
// Settings surface
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainmentStateView {
    pub integrated_shell: IntegratedShell,
    pub wsl_distribution: Option<String>,
    pub schema: u32,
    pub enabled: bool,
    pub revision: u32,
    pub updated_at: Option<String>,
}

impl From<ContainmentSettings> for ContainmentStateView {
    fn from(settings: ContainmentSettings) -> Self {
        Self {
            integrated_shell: settings.integrated_shell,
            wsl_distribution: settings.wsl_distribution,
            schema: settings.schema,
            enabled: settings.enabled,
            revision: settings.revision,
            updated_at: settings.updated_at,
        }
    }
}

#[tauri::command]
pub fn containment_get_state(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<ContainmentStateView> {
    let settings = read_settings(paths.inner()).map_err(CommandError::PermissionFailed)?;
    Ok(settings.into())
}

#[tauri::command]
pub fn containment_set_enabled(
    paths: State<'_, CodeDwellerPaths>,
    enabled: bool,
) -> CommandResult<ContainmentStateView> {
    let settings = set_enabled(paths.inner(), enabled).map_err(CommandError::PermissionFailed)?;
    Ok(settings.into())
}

#[tauri::command]
pub fn integrated_shell_set(paths: State<'_, CodeDwellerPaths>, shell: IntegratedShell, wsl_distribution: Option<String>) -> CommandResult<ContainmentStateView> {
    set_integrated_shell(paths.inner(), shell, wsl_distribution.as_deref()).map(Into::into).map_err(CommandError::PermissionFailed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn integrated_shell_switch_requires_explicit_containment_disable() {
        let temp = tempfile::tempdir().unwrap();
        let paths = test_paths(temp.path());
        assert_eq!(read_settings(&paths).unwrap().integrated_shell, IntegratedShell::Flint);
        let enabled = set_enabled(&paths, true).unwrap();
        for shell in [IntegratedShell::PowerShell, IntegratedShell::Wsl2] {
            assert!(set_integrated_shell(&paths, shell, None).unwrap_err().contains("explicitly"));
            assert_eq!(read_settings(&paths).unwrap(), enabled);
        }
        set_enabled(&paths, false).unwrap();
        for shell in [IntegratedShell::PowerShell, IntegratedShell::Wsl2] {
            let selected = set_integrated_shell(&paths, shell, None).unwrap();
            assert!(!selected.enabled);
            assert!(set_enabled(&paths, true).is_err());
            assert_eq!(read_settings(&paths).unwrap(), selected);
        }
        set_integrated_shell(&paths, IntegratedShell::Flint, None).unwrap();
        assert!(set_enabled(&paths, true).unwrap().enabled);
    }

    fn test_paths(temp: &Path) -> CodeDwellerPaths {
        crate::worker_workspace::paths_for_test(temp)
    }

    /// Deliberately broken containment state: a corrupt sandbox account record
    /// and a corrupt shared-toolchain ledger standing in for the reported
    /// `C:\Users\...\.rust` reconciliation failure.
    fn poison_containment_state(paths: &CodeDwellerPaths) {
        fs::create_dir_all(&paths.data_root).unwrap();
        fs::write(
            paths.data_root.join("sandbox-account.json"),
            b"{ this is not a sandbox account record",
        )
        .unwrap();
        fs::write(
            paths.data_root.join("shared-toolchain-ledger.json"),
            b"{ corrupt ledger",
        )
        .unwrap();
    }

    #[test]
    fn containment_defaults_to_off_and_is_recorded_separately_from_isolation() {
        let temp = tempfile::tempdir().unwrap();
        let paths = test_paths(temp.path());
        assert!(
            !settings_path(&paths).exists(),
            "an absent containment setting must not invent forced containment"
        );
        let settings = read_settings(&paths).unwrap();
        assert!(!settings.enabled, "containment must default to OFF");
        assert_eq!(settings.schema, CONTAINMENT_SETTINGS_SCHEMA);
        // Containment is its own durable record; it is never written into, or
        // read from, the workspace isolation policy.
        assert_ne!(
            settings_path(&paths).file_name().unwrap(),
            std::ffi::OsStr::new("worker-workspace-settings.json")
        );
    }

    #[test]
    fn containment_setting_round_trips_without_touching_workspace_isolation() {
        let temp = tempfile::tempdir().unwrap();
        let paths = test_paths(temp.path());
        let enabled = set_enabled(&paths, true).unwrap();
        assert!(enabled.enabled);
        assert_eq!(enabled.revision, 2);
        assert!(read_settings(&paths).unwrap().enabled);
        let disabled = set_enabled(&paths, false).unwrap();
        assert!(!disabled.enabled);
        assert_eq!(disabled.revision, 3);
    }

    #[test]
    fn corrupt_containment_settings_become_typed_unavailability_not_a_guess() {
        let temp = tempfile::tempdir().unwrap();
        let paths = test_paths(temp.path());
        fs::create_dir_all(&paths.config).unwrap();
        fs::write(settings_path(&paths), b"{ not json").unwrap();
        assert!(read_settings(&paths).is_err());
        let resolution = resolve_containment(&paths, Some("sess-x"));
        assert!(resolution.requires_uncontained_execution());
        assert!(resolution
            .unavailable_detail()
            .unwrap()
            .starts_with(CONTAINMENT_UNAVAILABLE));
    }

    #[test]
    fn containment_off_makes_broken_containment_state_completely_irrelevant() {
        let temp = tempfile::tempdir().unwrap();
        let paths = test_paths(temp.path());
        poison_containment_state(&paths);
        let resolution = resolve_containment(&paths, Some("sess-python"));
        assert_eq!(resolution.mode, ContainmentMode::Host);
        assert!(!resolution.requested);
        assert!(!resolution.requires_uncontained_execution());
        // Containment OFF crosses no containment boundary, so no containment
        // authority is needed — the ordinary permission for the command is the
        // whole authority question.
        assert_eq!(resolution.authorized_mode(true), Ok(ContainmentMode::Host));
    }

    #[test]
    fn containment_on_preflight_failure_is_typed_unavailability() {
        let temp = tempfile::tempdir().unwrap();
        let paths = test_paths(temp.path());
        set_enabled(&paths, true).unwrap();
        poison_containment_state(&paths);
        // Preflight runs before permission resolution; any failure is a
        // containment failure, never a permission denial.
        let detail = preflight(&paths, "sess-broken-toolchain").unwrap_err();
        assert!(
            !detail.contains("permission"),
            "a containment failure must not be reported as a permission denial: {detail}"
        );
        let typed = unavailable_error(&detail);
        assert!(typed.starts_with(CONTAINMENT_UNAVAILABLE), "got {typed}");
    }

    #[test]
    fn uncontained_execution_denial_stops_the_action() {
        let resolution = ContainmentResolution {
            mode: ContainmentMode::Host,
            requested: true,
            unavailable: Some(unavailable_error("shared toolchain reconciliation failed")),
        };
        let error = resolution.authorized_mode(false).unwrap_err();
        assert!(error.starts_with(CONTAINMENT_UNAVAILABLE), "got {error}");
    }

    #[test]
    fn permission_denial_stays_authoritative_for_contained_execution() {
        let contained = ContainmentResolution {
            mode: ContainmentMode::Contained,
            requested: true,
            unavailable: None,
        };
        assert_eq!(contained.authorized_mode(true), Ok(ContainmentMode::Contained));
        let denied = contained.authorized_mode(false).unwrap_err();
        assert!(denied.starts_with(CONTAINMENT_UNAVAILABLE));
    }

    #[test]
    fn a_late_containment_failure_round_trips_only_through_the_pre_process_marker() {
        let failure = LateContainmentFailure::new("shared toolchain reconciliation failed");
        let error = failure.to_error();
        // The marker is what proves no process ever existed.
        assert_eq!(
            LateContainmentFailure::from_error(&error).as_ref(),
            Some(&failure)
        );
        // It survives being wrapped in tool/Flint prose on the way out.
        let wrapped = format!("Flint worker failed: {error}\n(note)");
        assert_eq!(
            LateContainmentFailure::from_error(&wrapped).as_ref(),
            Some(&failure)
        );
        // A failure that cannot prove that is terminal and never retried.
        assert_eq!(
            LateContainmentFailure::from_error("process exited with status 1"),
            None
        );
        assert_eq!(
            LateContainmentFailure::from_error(&unavailable_error("preflight failed")),
            None
        );
    }

    #[test]
    fn late_containment_allow_and_preapproval_retry_the_same_action_on_the_host() {
        let failure = LateContainmentFailure::new("runtime facade authority unavailable");
        for authorization in [
            UncontainedAuthorization::AlreadyAuthorized,
            UncontainedAuthorization::Approved,
        ] {
            assert_eq!(
                plan_late_containment(&failure, authorization),
                LateContainmentPlan::RetryOnHost {
                    detail: "runtime facade authority unavailable".to_string()
                },
                "{authorization:?} must authorize the host retry"
            );
        }
    }

    #[test]
    fn late_containment_denial_stops_the_action() {
        let failure = LateContainmentFailure::new("dedicated-user backend unavailable");
        assert_eq!(
            plan_late_containment(&failure, UncontainedAuthorization::Denied),
            LateContainmentPlan::Stop {
                detail: "dedicated-user backend unavailable".to_string()
            }
        );
    }

    #[test]
    fn a_late_containment_failure_never_decides_its_own_outcome() {
        // The only thing containment may decide is which permission is
        // required. Every outcome here comes from `authorization`, never from
        // the failure itself — so containment can never veto an action the
        // permission system authorized, and never downgrades on its own.
        let failure = LateContainmentFailure::new("anything");
        let outcomes = [
            plan_late_containment(&failure, UncontainedAuthorization::AlreadyAuthorized),
            plan_late_containment(&failure, UncontainedAuthorization::Approved),
            plan_late_containment(&failure, UncontainedAuthorization::Denied),
        ];
        assert!(matches!(outcomes[0], LateContainmentPlan::RetryOnHost { .. }));
        assert!(matches!(outcomes[1], LateContainmentPlan::RetryOnHost { .. }));
        assert!(matches!(outcomes[2], LateContainmentPlan::Stop { .. }));
    }

}


