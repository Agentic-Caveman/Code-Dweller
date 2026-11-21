//! Operator component lifecycle for project LSP symbol servers.
//!
//! These are operator IPC commands, deliberately absent from the model tool
//! registry. Nothing here runs as a side effect of a preference change:
//! enabling LSP never installs a component, and disabling never uninstalls one.
//!
//! Every mutating action is two steps. `plan` is read-only and returns a
//! single-use, expiring token bound to the action, the reviewed catalog digest,
//! the language, and the platform target. `apply` consumes that token and
//! refuses when any of those bindings no longer hold, so an operator confirms
//! exactly what was shown rather than a boolean the caller could forge.
//!
//! Delivery is the production release path: the embedded catalog plus
//! content-addressed manifests at the pinned release origin. There is no
//! dependency on a developer release output, and no local bundle is required
//! for install, repair, or uninstall.
//!
//! Replacement is exclusive. `apply` takes the service's component-maintenance
//! guard for the whole operation, which waits for in-flight semantic requests
//! and blocks new ones, and only then inspects the live languages. A global
//! "is it in use" flag would race a launch that is already in progress; the
//! guard is what actually excludes it.

use crate::paths::CodeDwellerPaths;
use crate::project_lsp_service::ProjectLspService;
use flint_symbols::LanguageKey;
use serde::{Deserialize, Serialize};
use std::fs;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Bounded pending-plan table. A plan is a short-lived operator review, not a
/// durable record.
const MAX_PLANS: usize = 16;
/// How long an operator has to confirm a reviewed plan.
const PLAN_TTL_MILLIS: u64 = 10 * 60 * 1000;
/// Marker file written by the installer inside each component directory.
const MARKER_FILE: &str = "flint-marker.json";
/// The only delivery path this module performs.
const DELIVERY_RELEASE_HTTPS: &str = "release-https";

/// Mirrors Flint's private `closure_components` order: runtime/toolchain first,
/// then language dependencies, then the server. Kept explicit because the
/// vendor does not export the closure yet; `closure_ids_resolve_in_the_catalog`
/// fails if the pinned catalog stops matching this table.
fn closure_ids(language: LanguageKey) -> &'static [&'static str] {
    match language {
        LanguageKey::TypeScript => &["node-runtime", "typescript", "typescript-language-server"],
        LanguageKey::Python => &["node-runtime", "pyright"],
        LanguageKey::Rust => &["rust-toolchain", "rust-analyzer"],
        LanguageKey::Go => &["go-toolchain", "gopls"],
    }
}

fn required_ids(language: LanguageKey) -> &'static [&'static str] {
    flint_supply::symbol_supply::required_components(language)
}

const ALL_LANGUAGES: [LanguageKey; 4] = [
    LanguageKey::Rust,
    LanguageKey::Python,
    LanguageKey::TypeScript,
    LanguageKey::Go,
];

/// Every language whose closure contains this component. `node-runtime` is
/// shared, so it belongs to more than one language and is in use while any of
/// them is active.
fn component_languages(component_id: &str) -> Vec<LanguageKey> {
    ALL_LANGUAGES
        .into_iter()
        .filter(|language| closure_ids(*language).contains(&component_id))
        .collect()
}

/// The first live `(root, language)` that would be disturbed by replacing this
/// component, if any. Pure so the decision is testable without a live server.
fn in_use(
    active: &[(String, LanguageKey)],
    languages: &[LanguageKey],
) -> Option<(String, LanguageKey)> {
    active
        .iter()
        .find(|(_, language)| languages.contains(language))
        .cloned()
}

fn state_root(paths: &CodeDwellerPaths) -> PathBuf {
    crate::project_lsp_runtime::component_state_root(paths)
}

fn now_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

fn symbol_error(error: flint_symbols::SymbolError) -> String {
    format!("{:?}: {}", error.code, error.message)
}

fn flint_error(error: flint_core::FlintError) -> String {
    format!("{:?}: {}", error.code, error.message)
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentStatus {
    pub state_root: String,
    /// Digest of the catalog both resolution and installation use.
    pub catalog_sha256: Option<String>,
    pub catalog_source: Option<String>,
    pub target: Option<String>,
    /// The pinned release origin manifests are fetched from.
    pub release_origin: String,
    pub languages: Vec<LanguageStatus>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanguageStatus {
    pub language: LanguageKey,
    pub components: Vec<ComponentState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentState {
    pub component_id: String,
    pub version: Option<String>,
    pub target: Option<String>,
    pub installed: bool,
    pub verified: bool,
    pub installed_bytes: Option<u64>,
    pub manifest_sha256: Option<String>,
    /// `https`, `offline-bundle`, or `in-memory`.
    pub source: Option<String>,
    pub source_url: Option<String>,
    pub detail: Option<String>,
}

fn source_label(source: &flint_symbols::ArtifactSource) -> (&'static str, Option<String>) {
    match source {
        flint_symbols::ArtifactSource::Https(url) => ("https", Some(url.clone())),
        flint_symbols::ArtifactSource::OfflineBundle => ("offline-bundle", None),
        flint_symbols::ArtifactSource::InMemory => ("in-memory", None),
    }
}

fn marker_path(
    installer: &flint_supply::installer::ComponentInstaller,
    id: &str,
    version: &str,
    target: &str,
) -> PathBuf {
    installer.component_dir(id, version, target).join(MARKER_FILE)
}

pub(crate) fn missing_required(state: &Path, language: LanguageKey) -> Result<Vec<&'static str>, String> {
    let target = flint_supply::symbol_supply::native_symbol_target()
        .ok_or_else(|| "no supported component target matches this host".to_string())?;
    let active = flint_supply::symbol_supply::load_active_catalog(None).map_err(symbol_error)?;
    let mut missing = Vec::new();
    for id in required_ids(language) {
        let record = active.catalog.select(id, target).map_err(symbol_error)?;
        if flint_supply::symbol_supply::verify_installed_component(state, record).is_err() {
            missing.push(*id);
        }
    }
    Ok(missing)
}

/// Caller holds the component maintenance guard while checking and installing.
pub(crate) async fn provision_required(
    state: &Path,
    language: LanguageKey,
    live: &[(String, LanguageKey)],
) -> Result<(), String> {
    let missing = missing_required(state, language)?;
    if missing.is_empty() { return Ok(()); }
    for id in &missing {
        if let Some((root, running)) = in_use(live, &component_languages(id)) {
            return Err(format!("{id} is in use by a running {running:?} server for {root}; retry after it stops"));
        }
    }
    let target = flint_supply::symbol_supply::native_symbol_target()
        .ok_or_else(|| "no supported component target matches this host".to_string())?;
    let active = flint_supply::symbol_supply::load_active_catalog(None).map_err(symbol_error)?;
    let origins = allowed_component_origins(&active.catalog, required_ids(language), target)?;
    let policy = CatalogOriginPolicy::from_origins(&origins);
    flint_supply::symbol_supply::supply_required_language_release_https(
        state, language, &policy, now_unix_millis(), false,
    ).await.map_err(symbol_error)?;
    Ok(())
}

/// Installed bytes come from the verified marker, never from a directory walk.
fn installed_bytes(path: &Path) -> Option<u64> {
    let bytes = std::fs::read(path).ok()?;
    let marker: flint_symbols::InstalledMarker = serde_json::from_slice(&bytes).ok()?;
    Some(marker.files.iter().map(|file| file.size).sum())
}

fn component_state(
    state: &Path,
    installer: &flint_supply::installer::ComponentInstaller,
    record: &flint_symbols::CatalogRecord,
) -> ComponentState {
    let marker = marker_path(
        installer,
        &record.component_id,
        &record.server_version,
        &record.target,
    );
    let current_marker = marker.is_file();
    // The catalog selects the desired version's directory. Looking ONLY there
    // made an older installed version vanish from status whenever a new catalog
    // revision changed its version, displaying "Install" instead of "Upgrade".
    // Only count a sibling version with a marker for this same platform target.
    let stale_version_present = !current_marker && marker
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(|component_root| fs::read_dir(component_root).ok())
        .is_some_and(|versions| {
            versions.flatten().any(|candidate| {
                candidate.path()
                    .join(&record.target)
                    .join(MARKER_FILE)
                    .is_file()
            })
        });
    let installed = current_marker || stale_version_present;
    let (source, source_url) = source_label(&record.artifact_source);
    let verification = if current_marker {
        flint_supply::symbol_supply::verify_installed_component(state, record).map_err(symbol_error)
    } else {
        Ok(())
    };
    ComponentState {
        component_id: record.component_id.clone(),
        version: Some(record.server_version.clone()),
        target: Some(record.target.clone()),
        installed,
        verified: current_marker && verification.is_ok(),
        installed_bytes: installed.then(|| installed_bytes(&marker)).flatten(),
        manifest_sha256: Some(record.manifest_sha256.clone()),
        source: Some(source.to_string()),
        source_url,
        detail: match verification {
            Ok(()) if stale_version_present => Some("a previous catalog version is installed; upgrade available".to_string()),
            Ok(()) if installed => None,
            Ok(()) => Some("not installed".to_string()),
            Err(error) => Some(error),
        },
    }
}

/// Read-only. Creates no directory, publishes no catalog, starts nothing, and
/// performs no network request.
pub(crate) fn component_status(paths: &CodeDwellerPaths) -> Result<ComponentStatus, String> {
    let state = state_root(paths);
    let installer = flint_supply::installer::ComponentInstaller::new(&state);
    let target = flint_supply::symbol_supply::native_symbol_target().map(str::to_string);

    let active = flint_supply::symbol_supply::load_active_catalog(None).map_err(symbol_error)?;

    let mut languages = Vec::with_capacity(ALL_LANGUAGES.len());
    for language in ALL_LANGUAGES {
        let mut components = Vec::new();
        for id in required_ids(language) {
            let Some(target) = target.as_deref() else { continue };
            match active.catalog.select(id, target) {
                Ok(record) => components.push(component_state(&state, &installer, record)),
                Err(error) => components.push(ComponentState {
                    component_id: (*id).to_string(),
                    version: None,
                    target: Some(target.to_string()),
                    installed: false,
                    verified: false,
                    installed_bytes: None,
                    manifest_sha256: None,
                    source: None,
                    source_url: None,
                    detail: Some(symbol_error(error)),
                }),
            }
        }
        languages.push(LanguageStatus { language, components });
    }

    Ok(ComponentStatus {
        state_root: state.to_string_lossy().into_owned(),
        catalog_sha256: Some(active.sha256.clone()),
        catalog_source: Some(active.source.to_string()),
        target,
        release_origin: flint_supply::symbol_supply::SYMBOL_COMPONENT_RELEASE_ORIGIN.to_string(),
        languages,
        detail: None,
    })
}

// ---------------------------------------------------------------------------
// Plans
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ComponentAction {
    Install,
    Repair,
    Uninstall,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedComponent {
    pub component_id: String,
    pub version: String,
    pub target: String,
    pub source: String,
    pub source_url: Option<String>,
    pub manifest_sha256: String,
    pub installed: bool,
    pub verified: bool,
    pub installed_bytes: Option<u64>,
    /// Always `None` for release delivery: the artifact size lives in the
    /// manifest, which the review step deliberately does not fetch.
    pub download_bytes: Option<u64>,
    /// What `installed_bytes`/`download_bytes` actually measure.
    pub size_basis: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentPlan {
    pub token: String,
    pub action: ComponentAction,
    pub language: Option<LanguageKey>,
    pub component_id: Option<String>,
    pub target: String,
    pub catalog_sha256: String,
    /// `release-https`.
    pub delivery: String,
    /// Every origin the download policy will allow, including the pinned
    /// manifest origin. Anything else, including a redirect, is refused.
    pub allowed_origins: Vec<String>,
    pub expires_in_seconds: u64,
    pub components: Vec<PlannedComponent>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct PendingPlan {
    action: ComponentAction,
    language: Option<LanguageKey>,
    component_id: Option<String>,
    target: String,
    catalog_sha256: String,
    expires_unix_millis: u64,
}

static PLANS: LazyLock<Mutex<BTreeMap<String, PendingPlan>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn plans() -> Result<std::sync::MutexGuard<'static, BTreeMap<String, PendingPlan>>, String> {
    PLANS
        .lock()
        .map_err(|_| "component plan state poisoned".to_string())
}

/// Drop expired plans and, when still over the bound, the oldest ones.
fn prune(plans: &mut BTreeMap<String, PendingPlan>, now: u64) {
    plans.retain(|_, plan| plan.expires_unix_millis > now);
    while plans.len() >= MAX_PLANS {
        let Some(oldest) = plans
            .iter()
            .min_by_key(|(_, plan)| plan.expires_unix_millis)
            .map(|(token, _)| token.clone())
        else {
            break;
        };
        plans.remove(&oldest);
    }
}

/// Origins a release-delivery download may touch: the pinned manifest origin
/// plus each catalog artifact origin in the closure.
fn allowed_origins(
    catalog: &flint_symbols::Catalog,
    language: LanguageKey,
    target: &str,
) -> Result<Vec<String>, String> {
    allowed_component_origins(catalog, required_ids(language), target)
}

fn allowed_component_origins(
    catalog: &flint_symbols::Catalog,
    ids: &[&str],
    target: &str,
) -> Result<Vec<String>, String> {
    let mut origins = BTreeSet::new();
    origins.insert(
        https_origin(flint_supply::symbol_supply::SYMBOL_COMPONENT_RELEASE_ORIGIN)
            .ok_or_else(|| "the pinned release origin is not an HTTPS origin".to_string())?,
    );
    for id in ids {
        let record = catalog.select(id, target).map_err(symbol_error)?;
        match &record.artifact_source {
            flint_symbols::ArtifactSource::Https(url) => {
                let origin = https_origin(url).ok_or_else(|| {
                    format!("{id} has an artifact URL that is not an HTTPS origin")
                })?;
                // GitHub release assets redirect to this fixed CDN. It is
                // included in the operator's reviewed origins, never learned
                // from an arbitrary redirect response. Bytes remain pinned by
                // the catalog-selected manifest's artifact digest.
                if origin == "https://github.com" && url.contains("/releases/download/") {
                    origins.insert("https://release-assets.githubusercontent.com".to_string());
                }
                origins.insert(origin);
            }
            flint_symbols::ArtifactSource::OfflineBundle => {
                return Err(format!(
                    "{id} is offline-only; release delivery cannot install this closure"
                ))
            }
            flint_symbols::ArtifactSource::InMemory => {
                return Err(format!(
                    "{id} is an in-memory fixture and cannot be installed on this host"
                ))
            }
        }
    }
    Ok(origins.into_iter().collect())
}

/// Read-only review step. Returns what would happen, with sizes and sources,
/// and a token that authorizes exactly that.
///
/// The live-language note is advisory only: the authoritative exclusion check
/// happens in `apply`, after the maintenance guard is held.
pub(crate) async fn plan(
    paths: &CodeDwellerPaths,
    service: &ProjectLspService,
    action: ComponentAction,
    language: Option<LanguageKey>,
    component_id: Option<String>,
) -> Result<ComponentPlan, String> {
    let state = state_root(paths);
    let target = flint_supply::symbol_supply::native_symbol_target()
        .ok_or_else(|| "no reviewed component target matches this host".to_string())?
        .to_string();
    let active = flint_supply::symbol_supply::load_active_catalog(None).map_err(symbol_error)?;

    let mut warnings = Vec::new();
    let ids: Vec<String> = match action {
        ComponentAction::Install | ComponentAction::Repair => {
            let language =
                language.ok_or_else(|| "install and repair require a language".to_string())?;
            required_ids(language)
                .iter()
                .map(|id| (*id).to_string())
                .collect()
        }
        ComponentAction::Uninstall => {
            let component_id = component_id
                .clone()
                .filter(|id| !id.trim().is_empty())
                .ok_or_else(|| "uninstall requires a component id".to_string())?;
            if !ALL_LANGUAGES
                .into_iter()
                .any(|language| closure_ids(language).contains(&component_id.as_str()))
            {
                return Err(format!("{component_id} is not a managed symbol component"));
            }
            vec![component_id]
        }
    };

    // Verification reads and hashes every installed file, so it runs on the
    // blocking pool rather than on the async executor.
    let components = {
        let catalog = active.catalog.clone();
        let ids = ids.clone();
        let target = target.clone();
        let state = state.clone();
        tokio::task::spawn_blocking(move || {
            let installer = flint_supply::installer::ComponentInstaller::new(&state);
            let mut components = Vec::with_capacity(ids.len());
            for id in &ids {
                let record = catalog.select(id, &target).map_err(symbol_error)?;
                let current = component_state(&state, &installer, record);
                let (source, source_url) = source_label(&record.artifact_source);
                components.push(PlannedComponent {
                    component_id: record.component_id.clone(),
                    version: record.server_version.clone(),
                    target: record.target.clone(),
                    source: source.to_string(),
                    source_url,
                    manifest_sha256: record.manifest_sha256.clone(),
                    installed: current.installed,
                    verified: current.verified,
                    installed_bytes: current.installed_bytes,
                    download_bytes: None,
                    size_basis: if current.installed {
                        "installed marker".to_string()
                    } else {
                        "unknown until download".to_string()
                    },
                });
            }
            Ok::<_, String>(components)
        })
        .await
        .map_err(|error| format!("component review task failed: {error}"))??
    };

    // Origins are only meaningful for a download; uninstall touches no network.
    let origins = match action {
        ComponentAction::Install | ComponentAction::Repair => {
            let language = language.expect("checked above");
            match allowed_origins(&active.catalog, language, &target) {
                Ok(origins) => origins,
                Err(error) => {
                    warnings.push(error);
                    Vec::new()
                }
            }
        }
        ComponentAction::Uninstall => Vec::new(),
    };

    if action == ComponentAction::Install
        && components.iter().all(|component| component.verified)
    {
        warnings.push("every component in this closure is already installed and verified".to_string());
    }
    if action == ComponentAction::Repair
        && components.iter().all(|component| !component.installed)
    {
        warnings.push("nothing in this closure is installed; install instead of repair".to_string());
    }
    if matches!(action, ComponentAction::Install | ComponentAction::Repair) {
        warnings.push(
            "download sizes are unknown until each manifest is fetched; the plan bounds them by the catalog pins"
                .to_string(),
        );
    }

    let live = service.active_languages().await;
    let affected: Vec<LanguageKey> = match action {
        ComponentAction::Install | ComponentAction::Repair => language.into_iter().collect(),
        ComponentAction::Uninstall => component_languages(&ids[0]),
    };
    if let Some((root, language)) = in_use(&live, &affected) {
        warnings.push(format!(
            "a {language:?} language server is running for {root}; confirming will be refused until it stops"
        ));
    }

    let now = now_unix_millis();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let pending = PendingPlan {
        action,
        language,
        component_id: component_id.clone(),
        target: target.clone(),
        catalog_sha256: active.sha256.clone(),
        expires_unix_millis: now + PLAN_TTL_MILLIS,
    };
    {
        let mut table = plans()?;
        prune(&mut table, now);
        table.insert(token.clone(), pending);
    }

    Ok(ComponentPlan {
        token,
        action,
        language,
        component_id,
        target,
        catalog_sha256: active.sha256,
        delivery: DELIVERY_RELEASE_HTTPS.to_string(),
        allowed_origins: origins,
        expires_in_seconds: PLAN_TTL_MILLIS / 1000,
        components,
        warnings,
    })
}

// ---------------------------------------------------------------------------
// Apply
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentApplyResult {
    pub action: ComponentAction,
    pub components: Vec<String>,
    pub status: ComponentStatus,
}

/// Consume a reviewed plan. The token is removed before any effect, so a
/// failed or partial apply can never be replayed.
///
/// The maintenance guard is taken first and held for the whole operation, so
/// no semantic request can be inside a server call while component bytes are
/// replaced, and no launch can slip in between the check and the replacement.
pub(crate) async fn apply(
    paths: &CodeDwellerPaths,
    service: &ProjectLspService,
    token: &str,
) -> Result<ComponentApplyResult, String> {
    let pending = {
        let mut table = plans()?;
        let pending = table
            .remove(token)
            .ok_or_else(|| "this plan is unknown, already used, or expired".to_string())?;
        if pending.expires_unix_millis <= now_unix_millis() {
            return Err("this plan expired before it was confirmed".to_string());
        }
        pending
    };

    let state = state_root(paths);
    let target = flint_supply::symbol_supply::native_symbol_target()
        .ok_or_else(|| "no reviewed component target matches this host".to_string())?;
    if target != pending.target {
        return Err("the platform target changed since this plan was reviewed".to_string());
    }
    let active = flint_supply::symbol_supply::load_active_catalog(None).map_err(symbol_error)?;
    if active.sha256 != pending.catalog_sha256 {
        return Err("the component catalog changed since this plan was reviewed".to_string());
    }

    // Exclusive from here: in-flight requests drain, new ones wait.
    let _maintenance = service.begin_component_maintenance().await;
    let live = service.active_languages().await;

    let components = match pending.action {
        ComponentAction::Install | ComponentAction::Repair => {
            let language = pending
                .language
                .ok_or_else(|| "this plan has no language".to_string())?;
            supply_language(
                &state,
                &active.catalog,
                language,
                target,
                &live,
                pending.action == ComponentAction::Repair,
            )
            .await?
        }
        ComponentAction::Uninstall => {
            let component_id = pending
                .component_id
                .ok_or_else(|| "this plan has no component id".to_string())?;
            uninstall_component(&state, &active.catalog, &component_id, target, &live)?
        }
    };

    service.setup.invalidate_all();

    // Status re-verifies every installed tree; keep it off the async executor.
    let status_paths = paths.clone();
    let status = tokio::task::spawn_blocking(move || component_status(&status_paths))
        .await
        .map_err(|error| format!("component status task failed: {error}"))??;

    Ok(ComponentApplyResult {
        action: pending.action,
        components,
        status,
    })
}

/// Install or repair one language closure from the pinned release origin.
///
/// The policy allows exactly the reviewed origins: the manifest origin and the
/// catalog artifact origins. Flint additionally refuses any non-HTTPS hop, so
/// this narrows rather than replaces that check. A redirect to any other origin
/// is refused rather than followed.
async fn supply_language(
    state: &Path,
    catalog: &flint_symbols::Catalog,
    language: LanguageKey,
    target: &str,
    live: &[(String, LanguageKey)],
    repair: bool,
) -> Result<Vec<String>, String> {
    let touched = if repair {
        required_ids(language).to_vec()
    } else {
        missing_required(state, language)?
    };
    for id in touched {
        if let Some((root, running)) = in_use(live, &component_languages(id)) {
            return Err(format!(
                "{id} is in use by a running {running:?} server for {root}; retry after it stops"
            ));
        }
    }
    let origins = allowed_origins(catalog, language, target)?;
    let policy = CatalogOriginPolicy::from_origins(&origins);
    let markers = flint_supply::symbol_supply::supply_required_language_release_https(
        state,
        language,
        &policy,
        now_unix_millis(),
        repair,
    )
    .await
    .map_err(symbol_error)?;
    Ok(markers
        .into_iter()
        .map(|marker| marker.component_id)
        .collect())
}

fn uninstall_component(
    state: &Path,
    catalog: &flint_symbols::Catalog,
    component_id: &str,
    target: &str,
    live: &[(String, LanguageKey)],
) -> Result<Vec<String>, String> {
    let record = catalog.select(component_id, target).map_err(symbol_error)?;
    let languages = component_languages(component_id);
    if let Some((root, language)) = in_use(live, &languages) {
        return Err(format!(
            "{component_id} is in use by a running {language:?} language server for {root}; disable the project or wait for idle shutdown"
        ));
    }
    let installer = flint_supply::installer::ComponentInstaller::new(state);
    installer
        .uninstall(&record.component_id, &record.server_version, &record.target, false)
        .map_err(flint_error)?;
    Ok(vec![record.component_id.clone()])
}

// ---------------------------------------------------------------------------
// Network policy
// ---------------------------------------------------------------------------

/// Allows only the reviewed origins, and only for network connects. Flint
/// additionally refuses any non-HTTPS hop, so this narrows rather than replaces
/// that check.
struct CatalogOriginPolicy {
    origins: BTreeSet<String>,
}

impl CatalogOriginPolicy {
    fn from_origins(origins: &[String]) -> Self {
        Self {
            origins: origins.iter().cloned().collect(),
        }
    }
}

#[async_trait::async_trait]
impl flint_supply::host::PolicyEngine for CatalogOriginPolicy {
    async fn evaluate(
        &self,
        request: flint_supply::host::AuthorizationRequest,
    ) -> Result<flint_supply::host::PolicyDecision, flint_supply::host::HostError> {
        let attempted_origin = match &request {
            flint_supply::host::AuthorizationRequest::NetworkConnect { url, .. } => https_origin(url),
            _ => None,
        };
        let allowed = attempted_origin.as_ref().is_some_and(|origin| self.origins.contains(origin));
        Ok(if allowed {
            flint_supply::host::PolicyDecision::Allow
        } else {
            flint_supply::host::PolicyDecision::Deny {
                code: flint_core::ErrorCode::NetworkDenied,
                reason: format!("component download to {} is outside the reviewed catalog origins",
                    attempted_origin.as_deref().unwrap_or("an unrecognized origin")),
                steer: None,
            }
        })
    }
}

/// `https://host[:port]` with a lowercased authority, or `None` when the URL is
/// not an absolute HTTPS URL. Deliberately dependency-free.
fn https_origin(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    Some(format!("https://{}", authority.to_ascii_lowercase()))
}

// ---------------------------------------------------------------------------
// Operator IPC
// ---------------------------------------------------------------------------

/// Read-only component status. Never installs, repairs, or removes anything.
///
/// `async` here is Tauri's "run this off the main thread" marker, not an async
/// fn: status re-verifies every installed component tree, which is far too much
/// hashing to do on the UI thread.
#[tauri::command(async)]
pub fn project_lsp_components_status(
    paths: tauri::State<'_, CodeDwellerPaths>,
) -> Result<ComponentStatus, String> {
    component_status(&paths)
}

/// Review step: returns sizes, sources, and a single-use token. No effects.
#[tauri::command]
pub async fn project_lsp_components_plan(
    paths: tauri::State<'_, CodeDwellerPaths>,
    service: tauri::State<'_, ProjectLspService>,
    action: ComponentAction,
    language: Option<LanguageKey>,
    component_id: Option<String>,
) -> Result<ComponentPlan, String> {
    let paths = paths.inner().clone();
    let service = service.inner().clone();
    plan(&paths, &service, action, language, component_id).await
}

/// Confirmation step: performs exactly the reviewed action, once, under the
/// exclusive component-maintenance guard.
#[tauri::command]
pub async fn project_lsp_components_apply(
    paths: tauri::State<'_, CodeDwellerPaths>,
    service: tauri::State<'_, ProjectLspService>,
    token: String,
) -> Result<ComponentApplyResult, String> {
    let paths = paths.inner().clone();
    let service = service.inner().clone();
    apply(&paths, &service, &token).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(root: &Path) -> CodeDwellerPaths {
        CodeDwellerPaths::for_data_root(root.join("app"))
    }

    /// A real service instance with no activation: every language is idle, so
    /// the exclusion check passes and the real refusal comes from the installer.
    fn idle_service(paths: &CodeDwellerPaths) -> ProjectLspService {
        ProjectLspService::new(state_root(paths))
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("test runtime")
    }

    fn catalog() -> flint_symbols::Catalog {
        flint_supply::symbol_supply::load_active_catalog(None)
            .unwrap()
            .catalog
    }

    fn target() -> &'static str {
        flint_supply::symbol_supply::native_symbol_target().unwrap()
    }

    #[test]
    fn closure_ids_resolve_in_the_catalog() {
        let catalog = catalog();
        for language in ALL_LANGUAGES {
            for id in closure_ids(language) {
                catalog.select(id, target()).unwrap_or_else(|error| {
                    panic!("{language:?} closure member {id}: {}", error.message)
                });
            }
        }
    }

    /// The duplicated closure table must agree with the vendor's own
    /// language-to-server map: the server is always the last closure member.
    #[test]
    fn closure_server_matches_the_provider_language_map() {
        for language in ALL_LANGUAGES {
            let server = flint_supply::symbol_supply::component_for_language(language)
                .unwrap_or_else(|| panic!("{language:?} has no managed server component"));
            assert_eq!(
                closure_ids(language).last().copied(),
                Some(server),
                "{language:?} closure must end with its server component"
            );
        }
    }

    #[test]
    fn shared_runtime_belongs_to_more_than_one_language() {
        assert_eq!(component_languages("node-runtime").len(), 2);
        assert_eq!(
            component_languages("rust-analyzer"),
            vec![LanguageKey::Rust]
        );
        assert!(component_languages("not-a-component").is_empty());
    }

    #[test]
    fn automatic_setup_needs_servers_and_their_runtime_not_optional_toolchains() {
        assert_eq!(required_ids(LanguageKey::Rust), &["rust-analyzer"]);
        assert_eq!(required_ids(LanguageKey::Go), &["gopls"]);
        assert_eq!(required_ids(LanguageKey::Python), &["node-runtime", "pyright"]);
        assert_eq!(required_ids(LanguageKey::TypeScript), &["node-runtime", "typescript", "typescript-language-server"]);
    }

    #[test]
    fn status_and_install_plan_expose_only_required_server_components() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let status = component_status(&paths).unwrap();
        for language in ALL_LANGUAGES {
            let actual = status
                .languages
                .iter()
                .find(|entry| entry.language == language)
                .expect("status language")
                .components
                .iter()
                .map(|component| component.component_id.as_str())
                .collect::<Vec<_>>();
            assert_eq!(actual, required_ids(language), "status for {language:?}");
        }

        let service = idle_service(&paths);
        let plan = runtime()
            .block_on(plan(
                &paths,
                &service,
                ComponentAction::Install,
                Some(LanguageKey::Rust),
                None,
            ))
            .unwrap();
        let planned = plan
            .components
            .iter()
            .map(|component| component.component_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(planned, required_ids(LanguageKey::Rust));
    }

    #[test]
    fn missing_automatic_components_are_detected_without_creating_state() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("components");
        assert_eq!(missing_required(&state, LanguageKey::Rust).unwrap(), vec!["rust-analyzer"]);
        assert!(!state.exists());
    }

    #[test]
    fn automatic_setup_refuses_to_replace_a_shared_component_in_use() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("components");
        let live = vec![("other-project".to_string(), LanguageKey::TypeScript)];
        let error = runtime().block_on(provision_required(&state, LanguageKey::Python, &live)).unwrap_err();
        assert!(error.contains("node-runtime is in use"), "{error}");
        assert!(!state.exists());
    }

    #[test]
    fn manual_repair_refuses_to_replace_a_shared_runtime_in_use() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("components");
        let live = vec![("typescript-project".to_string(), LanguageKey::TypeScript)];
        let error = runtime().block_on(supply_language(
            &state, &catalog(), LanguageKey::Python, target(), &live, true,
        )).unwrap_err();
        assert!(error.contains("node-runtime is in use"), "{error}");
        assert!(!state.exists());
    }

    #[tokio::test]
    async fn automatic_setup_honors_network_denial_before_writing() {
        struct DenyNetwork;
        #[async_trait::async_trait]
        impl flint_supply::host::PolicyEngine for DenyNetwork {
            async fn evaluate(&self, _: flint_supply::host::AuthorizationRequest)
                -> Result<flint_supply::host::PolicyDecision, flint_supply::host::HostError>
            {
                Ok(flint_supply::host::PolicyDecision::Deny {
                    code: flint_core::ErrorCode::NetworkDenied,
                    reason: "network disabled".into(),
                    steer: None,
                })
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("components");
        let error = flint_supply::symbol_supply::supply_required_language_release_https(
            &state, LanguageKey::Rust, &DenyNetwork, 0, false,
        ).await.unwrap_err();
        assert!(error.message.contains("network disabled"), "{}", error.message);
        assert!(!state.exists());
    }

    #[tokio::test]
    async fn cancelled_acquisition_before_network_authority_leaves_no_component_state() {
        struct PendingNetwork {
            entered: tokio::sync::Notify,
        }
        #[async_trait::async_trait]
        impl flint_supply::host::PolicyEngine for PendingNetwork {
            async fn evaluate(&self, _: flint_supply::host::AuthorizationRequest)
                -> Result<flint_supply::host::PolicyDecision, flint_supply::host::HostError>
            {
                self.entered.notify_one();
                std::future::pending().await
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("components");
        let source = state.clone();
        let policy = std::sync::Arc::new(PendingNetwork { entered: tokio::sync::Notify::new() });
        let waiting = std::sync::Arc::clone(&policy);
        let task = tokio::spawn(async move {
            flint_supply::symbol_supply::supply_required_language_release_https(
                &source, LanguageKey::Rust, waiting.as_ref(), 0, false,
            ).await
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), policy.entered.notified())
            .await.expect("component acquisition never reached host network policy");
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(!state.exists(), "cancelled setup must not create staged or installed state");
    }

    #[test]
    fn in_use_matches_only_the_affected_languages() {
        let live = vec![
            ("c:/a".to_string(), LanguageKey::TypeScript),
            ("c:/b".to_string(), LanguageKey::Rust),
        ];
        assert_eq!(
            in_use(&live, &component_languages("rust-analyzer")),
            Some(("c:/b".to_string(), LanguageKey::Rust))
        );
        // node-runtime is shared, so a TypeScript server also blocks it.
        assert_eq!(
            in_use(&live, &component_languages("node-runtime")),
            Some(("c:/a".to_string(), LanguageKey::TypeScript))
        );
        // gopls is unaffected by either live server.
        assert_eq!(in_use(&live, &component_languages("gopls")), None);
        assert_eq!(in_use(&[], &component_languages("gopls")), None);
    }

    #[test]
    fn status_on_an_empty_state_root_reports_missing_and_creates_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let status = component_status(&paths).unwrap();
        assert_eq!(status.languages.len(), ALL_LANGUAGES.len());
        assert_eq!(
            status.release_origin,
            flint_supply::symbol_supply::SYMBOL_COMPONENT_RELEASE_ORIGIN
        );
        for language in &status.languages {
            assert!(!language.components.is_empty());
            for component in &language.components {
                assert!(
                    !component.installed,
                    "{} must not be installed",
                    component.component_id
                );
                assert!(!component.verified);
            }
        }
        assert!(
            !state_root(&paths).exists(),
            "status must not create the state root"
        );
    }

    #[test]
    fn status_does_not_trust_a_marker_without_its_pinned_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let state = state_root(&paths);
        let catalog = catalog();
        let record = catalog.select("rust-analyzer", target()).unwrap();
        let installer = flint_supply::installer::ComponentInstaller::new(&state);
        let directory = installer.component_dir(&record.component_id, &record.server_version, &record.target);
        std::fs::create_dir_all(&directory).unwrap();
        let marker = flint_symbols::InstalledMarker {
            schema_version: 1, component_id: record.component_id.clone(),
            server_version: record.server_version.clone(), target: record.target.clone(),
            catalog_manifest_sha256: record.manifest_sha256.clone(), files: vec![],
            entrypoint: record.entrypoint.clone(), entrypoint_sha256: "0".repeat(64),
            notices: vec![], installed_at_unix_millis: 0, installer_version: 1,
        };
        std::fs::write(directory.join(MARKER_FILE), marker.to_json_bytes().unwrap()).unwrap();
        let status = component_status(&paths).unwrap();
        let rust = status.languages.iter().find(|item| item.language == LanguageKey::Rust).unwrap();
        let analyzer = rust.components.iter().find(|item| item.component_id == "rust-analyzer").unwrap();
        assert!(analyzer.installed);
        assert!(!analyzer.verified, "a self-authored marker is not verification");
        assert!(missing_required(&state, LanguageKey::Rust).unwrap().contains(&"rust-analyzer"));
    }

    #[test]
    fn status_reports_an_older_catalog_version_as_an_upgrade_not_a_fresh_install() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let state = state_root(&paths);
        let catalog = catalog();
        let record = catalog.select("rust-analyzer", target()).unwrap();
        let installer = flint_supply::installer::ComponentInstaller::new(&state);
        let previous = installer.component_dir(&record.component_id, "previous-catalog-release", &record.target);
        std::fs::create_dir_all(&previous).unwrap();
        std::fs::write(previous.join(MARKER_FILE), b"previous-installed-release").unwrap();
        let status = component_status(&paths).unwrap();
        let rust = status.languages.iter().find(|item| item.language == LanguageKey::Rust).unwrap();
        let analyzer = rust.components.iter().find(|item| item.component_id == "rust-analyzer").unwrap();
        assert!(analyzer.installed, "older install must remain visible to the upgrade path");
        assert!(!analyzer.verified, "old version is never verified against a new catalog");
        assert!(analyzer.detail.as_deref().unwrap_or("").contains("upgrade available"));
    }

    #[test]
    fn plan_has_no_effects_and_registers_a_bound_token() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let service = idle_service(&paths);
        let plan = runtime()
            .block_on(plan(
                &paths,
                &service,
                ComponentAction::Install,
                Some(LanguageKey::Rust),
                None,
            ))
            .unwrap();
        assert_eq!(plan.action, ComponentAction::Install);
        assert_eq!(plan.language, Some(LanguageKey::Rust));
        assert_eq!(plan.delivery, DELIVERY_RELEASE_HTTPS);
        assert_eq!(plan.components.len(), required_ids(LanguageKey::Rust).len());
        // Download sizes are explicitly unknown, never invented.
        for component in &plan.components {
            assert_eq!(component.download_bytes, None);
            assert_eq!(component.size_basis, "unknown until download");
        }
        assert!(!state_root(&paths).exists());
        // Registered for confirmation, but nothing has been applied.
        assert!(plans().unwrap().contains_key(&plan.token));
    }

    #[test]
    fn plan_lists_the_manifest_origin_and_every_artifact_origin() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let service = idle_service(&paths);
        let plan = runtime()
            .block_on(plan(
                &paths,
                &service,
                ComponentAction::Install,
                Some(LanguageKey::TypeScript),
                None,
            ))
            .unwrap();
        let manifest_origin =
            https_origin(flint_supply::symbol_supply::SYMBOL_COMPONENT_RELEASE_ORIGIN).unwrap();
        assert!(
            plan.allowed_origins.contains(&manifest_origin),
            "the pinned manifest origin must be reviewed: {:?}",
            plan.allowed_origins
        );
        assert!(plan.allowed_origins.len() >= 2, "artifact origins missing");
        for origin in &plan.allowed_origins {
            assert!(origin.starts_with("https://"), "non-HTTPS origin {origin}");
        }
    }

    #[test]
    fn pinned_github_release_cdn_is_reviewed_but_arbitrary_redirects_are_denied() {
        use flint_supply::host::{AuthorizationRequest, PolicyDecision, PolicyEngine};
        let active = flint_supply::symbol_supply::load_active_catalog(None).unwrap();
        let target = "windows-x86_64";
        let origins = allowed_origins(&active.catalog, LanguageKey::Rust, target).unwrap();
        assert!(origins.iter().any(|origin| origin == "https://github.com"));
        assert!(origins.iter().any(|origin| origin == "https://release-assets.githubusercontent.com"));
        let typescript = allowed_origins(&active.catalog, LanguageKey::TypeScript, target).unwrap();
        assert!(!typescript.iter().any(|origin| origin == "https://release-assets.githubusercontent.com"));
        let policy = CatalogOriginPolicy::from_origins(&origins);
        let decision = |url: &str| runtime().block_on(policy.evaluate(AuthorizationRequest::NetworkConnect {
            execution_id: "component-redirect-test".into(), url: url.into(),
        })).unwrap();
        assert!(matches!(decision("https://release-assets.githubusercontent.com/asset"), PolicyDecision::Allow));
        assert!(matches!(decision("https://release-assets.githubusercontent.com.evil.example/asset"), PolicyDecision::Deny { .. }));
        assert!(matches!(decision("http://release-assets.githubusercontent.com/asset"), PolicyDecision::Deny { .. }));
        assert!(matches!(decision("https://unreviewed.example/asset"), PolicyDecision::Deny { .. }));
    }

    #[test]
    fn plan_rejects_unknown_components_and_missing_language() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let service = idle_service(&paths);
        let plan_for = |action, language, component_id| {
            runtime().block_on(plan(&paths, &service, action, language, component_id))
        };
        assert!(plan_for(ComponentAction::Install, None, None).is_err());
        assert!(plan_for(ComponentAction::Uninstall, None, None).is_err());
        assert!(plan_for(ComponentAction::Uninstall, None, Some("curl".into())).is_err());
        assert!(plan_for(ComponentAction::Uninstall, None, Some("  ".into())).is_err());
    }

    #[test]
    fn plan_tokens_are_single_use_and_expire() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let service = idle_service(&paths);
        let plan = runtime()
            .block_on(plan(
                &paths,
                &service,
                ComponentAction::Install,
                Some(LanguageKey::Rust),
                None,
            ))
            .unwrap();
        // Consume it directly: the token must not survive a second attempt.
        assert!(plans().unwrap().remove(&plan.token).is_some());
        assert!(plans().unwrap().get(&plan.token).is_none());

        let expired = runtime()
            .block_on(super::plan(
                &paths,
                &service,
                ComponentAction::Install,
                Some(LanguageKey::Rust),
                None,
            ))
            .unwrap();
        {
            let mut table = plans().unwrap();
            table.get_mut(&expired.token).unwrap().expires_unix_millis = now_unix_millis() - 1;
        }
        let error = runtime()
            .block_on(apply(&paths, &service, &expired.token))
            .unwrap_err();
        assert!(error.contains("expired"), "unexpected error: {error}");
    }

    #[test]
    fn apply_refuses_an_unknown_token_without_effects() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let service = idle_service(&paths);
        let error = runtime()
            .block_on(apply(&paths, &service, "not-a-plan"))
            .unwrap_err();
        assert!(error.contains("unknown"), "unexpected error: {error}");
        assert!(!state_root(&paths).exists());
    }

    #[test]
    fn apply_refuses_when_the_reviewed_catalog_changed() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let service = idle_service(&paths);
        let plan = runtime()
            .block_on(plan(
                &paths,
                &service,
                ComponentAction::Install,
                Some(LanguageKey::Rust),
                None,
            ))
            .unwrap();
        {
            let mut table = plans().unwrap();
            table.get_mut(&plan.token).unwrap().catalog_sha256 = "0".repeat(64);
        }
        let error = runtime()
            .block_on(apply(&paths, &service, &plan.token))
            .unwrap_err();
        assert!(error.contains("catalog changed"), "unexpected error: {error}");
    }

    #[test]
    fn install_refuses_while_the_language_is_live() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let live = vec![("c:/project".to_string(), LanguageKey::Rust)];
        let error = runtime()
            .block_on(supply_language(
                &state_root(&paths),
                &catalog(),
                LanguageKey::Rust,
                target(),
                &live,
                false,
            ))
            .unwrap_err();
        assert!(error.contains("rust-analyzer is in use"), "unexpected error: {error}");
        assert!(!state_root(&paths).exists());
    }

    #[test]
    fn uninstall_refuses_a_component_in_use() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let live = vec![("c:/project".to_string(), LanguageKey::Rust)];
        let error = uninstall_component(
            &state_root(&paths),
            &catalog(),
            "rust-analyzer",
            target(),
            &live,
        )
        .unwrap_err();
        assert!(error.contains("in use"), "unexpected error: {error}");
    }

    #[test]
    fn uninstall_of_an_idle_component_reaches_the_installer() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let error =
            uninstall_component(&state_root(&paths), &catalog(), "rust-analyzer", target(), &[])
                .unwrap_err();
        // Nothing is installed here, so the refusal must come from the installer,
        // never from the in-use check, and never from a missing release bundle.
        assert!(!error.contains("in use"), "unexpected error: {error}");
        assert!(!error.contains("release"), "unexpected error: {error}");
    }

    #[test]
    fn maintenance_guard_is_exclusive_against_semantic_work() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        let service = idle_service(&paths);
        runtime().block_on(async {
            // A fresh service has nothing live, so the guard is immediately
            // available and reports no active languages.
            let guard = service.begin_component_maintenance().await;
            assert!(service.active_languages().await.is_empty());
            assert!(!service.is_language_active("c:/project", LanguageKey::Rust).await);
            drop(guard);
        });
    }

    #[test]
    fn origin_policy_allows_only_reviewed_origins() {
        let origins = vec![
            "https://dl.agenticcaveman.com".to_string(),
            "https://registry.npmjs.org".to_string(),
        ];
        let policy = CatalogOriginPolicy::from_origins(&origins);
        let runtime = runtime();
        let evaluate = |url: &str| {
            runtime
                .block_on(flint_supply::host::PolicyEngine::evaluate(
                    &policy,
                    flint_supply::host::AuthorizationRequest::NetworkConnect {
                        execution_id: "test".into(),
                        url: url.into(),
                    },
                ))
                .unwrap()
        };
        assert_eq!(
            evaluate("https://dl.agenticcaveman.com/flint/symbol-components-v1.0.0/manifest-x.json"),
            flint_supply::host::PolicyDecision::Allow
        );
        assert_eq!(
            evaluate("https://registry.npmjs.org/typescript-language-server/-/x.tgz"),
            flint_supply::host::PolicyDecision::Allow
        );
        // Same host, different scheme or origin, is refused.
        assert!(matches!(
            evaluate("http://registry.npmjs.org/x.tgz"),
            flint_supply::host::PolicyDecision::Deny { .. }
        ));
        assert!(matches!(
            evaluate("https://evil.example/x.tgz"),
            flint_supply::host::PolicyDecision::Deny { .. }
        ));
        assert!(matches!(
            evaluate("https://registry.npmjs.org.evil.example/x.tgz"),
            flint_supply::host::PolicyDecision::Deny { .. }
        ));
    }

    #[test]
    fn origin_policy_denies_non_network_requests() {
        let policy = CatalogOriginPolicy::from_origins(&["https://nodejs.org".to_string()]);
        let decision = runtime()
            .block_on(flint_supply::host::PolicyEngine::evaluate(
                &policy,
                flint_supply::host::AuthorizationRequest::FileWrite {
                    execution_id: "test".into(),
                    path: PathBuf::from("C:/Windows/system32/evil.dll"),
                },
            ))
            .unwrap();
        assert!(matches!(
            decision,
            flint_supply::host::PolicyDecision::Deny { .. }
        ));
    }

    #[test]
    fn origins_are_parsed_without_a_url_dependency() {
        assert_eq!(
            https_origin("https://NodeJS.org/a/b?c#d").as_deref(),
            Some("https://nodejs.org")
        );
        assert_eq!(
            https_origin("https://example.com:8443/x").as_deref(),
            Some("https://example.com:8443")
        );
        assert_eq!(https_origin("http://example.com/x"), None);
        assert_eq!(https_origin("https://"), None);
        assert_eq!(https_origin("https://user@example.com/x"), None);
        assert_eq!(https_origin("not a url"), None);
    }

    #[test]
    fn prune_bounds_the_table_and_drops_expired_plans() {
        let now = 1_000_000u64;
        let mut table = BTreeMap::new();
        for index in 0..(MAX_PLANS * 2) {
            table.insert(
                format!("token-{index}"),
                PendingPlan {
                    action: ComponentAction::Install,
                    language: Some(LanguageKey::Rust),
                    component_id: None,
                    target: "windows-x86_64".into(),
                    catalog_sha256: "digest".into(),
                    expires_unix_millis: now + index as u64 + 1,
                },
            );
        }
        prune(&mut table, now);
        assert!(table.len() < MAX_PLANS, "table was not bounded");
        // The survivors are the newest expiries.
        assert!(table.contains_key(&format!("token-{}", MAX_PLANS * 2 - 1)));

        let mut expired = BTreeMap::new();
        expired.insert(
            "old".to_string(),
            PendingPlan {
                action: ComponentAction::Install,
                language: None,
                component_id: None,
                target: "windows-x86_64".into(),
                catalog_sha256: "digest".into(),
                expires_unix_millis: now - 1,
            },
        );
        prune(&mut expired, now);
        assert!(expired.is_empty());
    }
}
