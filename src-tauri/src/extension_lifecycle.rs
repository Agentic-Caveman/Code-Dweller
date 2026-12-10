use crate::{
    commands::{CommandError, CommandResult},
    extension_registry::{self, ExtensionRegistry, ExtensionState, PluginRecord, RegistrySnapshot},
    mcp::{self, McpServerConfig},
    paths::CodeDwellerPaths,
    plugin_packages::{self, PluginManifest, ValidatedPackage},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Output,
    sync::{Arc, Mutex, MutexGuard, OnceLock, atomic::{AtomicBool, Ordering}},
};
use tauri::{AppHandle, State};

fn extension_error(kind: &str, message: impl std::fmt::Display) -> CommandError {
    CommandError::ExtensionFailed(format!("{kind}: {}", crate::secret_sanitizer::redact_detected(&message.to_string())))
}

fn io_error(kind: &str, error: impl std::fmt::Display) -> CommandError {
    extension_error(kind, error)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExtensionInspection {
    pub source_uri: String,
    pub source_revision: Option<String>,
    pub manifest: PluginManifest,
    pub digest: String,
    pub skills: Vec<String>,
    pub commands: Vec<String>,
    pub hooks: Vec<crate::hooks_engine::HookDeclaration>,
    pub executable_hooks: usize,
    pub mcp_servers: Vec<McpServerInspection>,
    pub agents: Vec<String>,
    pub diagnostics: Vec<String>,
    pub errors: Vec<String>,
    pub requires_authorization: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpServerInspection {
    pub id: String,
    pub name: String,
    pub transport: String,
    pub command: String,
    pub args: Vec<String>,
    pub url: String,
    pub environment_variables: Vec<String>,
    pub enabled_by_default: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExtensionVerification {
    pub id: String,
    pub verified: bool,
    pub expected_digest: String,
    pub actual_digest: Option<String>,
    pub source_revision: Option<String>,
    pub diagnostics: Vec<String>,
}

struct AcquiredSource {
    root: PathBuf,
    source_uri: String,
    source_revision: Option<String>,
    _temporary_checkout: Option<tempfile::TempDir>,
}

// The registry mutex is synchronous; this lock serializes lifecycle work across MCP awaits.
static LIFECYCLE_GATE: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

async fn lifecycle_guard() -> tokio::sync::MutexGuard<'static, ()> {
    LIFECYCLE_GATE.get_or_init(|| tokio::sync::Mutex::new(())).lock().await
}

fn registry_guard(manager: &ExtensionRegistry) -> CommandResult<MutexGuard<'_, ()>> {
    manager.gate.lock().map_err(|_| extension_error("registry", "lock poisoned"))
}

fn canonical_git_uri(source: &str) -> Result<String, String> {
    let source = source.strip_prefix("git+").unwrap_or(source);
    let url = reqwest::Url::parse(source).map_err(|error| format!("invalid Git URL: {error}"))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Git sources must be HTTPS URLs without credentials, queries, or fragments".into());
    }
    Ok(url.to_string().trim_end_matches('/').to_string())
}

fn git_output(repo: Option<&Path>, args: Vec<OsString>) -> Result<Output, String> {
    let mut command = crate::host_git::standalone_command()?;
    if let Some(repo) = repo {
        command.arg("-C").arg(repo);
    }
    // The existing guarded Git command clears ambient config and redirects hooks.
    command.env("GIT_LFS_SKIP_SMUDGE", "1").args(args);
    command.output().map_err(|error| format!("start Git: {error}"))
}

fn run_git(repo: Option<&Path>, args: Vec<OsString>) -> Result<String, String> {
    let label = args.first().map(|arg| arg.to_string_lossy().into_owned()).unwrap_or_else(|| "command".into());
    let output = git_output(repo, args)?;
    if !output.status.success() {
        let detail: String = String::from_utf8_lossy(&output.stderr)
            .chars()
            .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
            .take(800)
            .collect();
        return Err(format!("git {label} failed: {}", crate::secret_sanitizer::redact_detected(detail.trim())));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn git_args(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

fn valid_revision(revision: &str) -> bool {
    !revision.is_empty()
        && revision.len() <= 200
        && !revision.starts_with('-')
        && !revision.chars().any(|c| matches!(c, '\0' | '\r' | '\n' | '\t' | ' ' | '\\'))
        && !revision.contains("@{")
}

fn acquire_source(source: &str, revision: Option<&str>) -> CommandResult<AcquiredSource> {
    let source = source.trim();
    if source.is_empty() {
        return Err(extension_error("download", "source is required"));
    }
    if source.starts_with("https://") || source.starts_with("git+https://") {
        let source_uri = canonical_git_uri(source).map_err(|e| extension_error("download", e))?;
        if revision.is_some_and(|value| !valid_revision(value)) {
            return Err(extension_error("download", "revision is invalid"));
        }
        let temporary = tempfile::tempdir().map_err(|e| io_error("download", e))?;
        let root = temporary.path().join("checkout");
        let mut clone_args = git_args(&["clone", "--no-checkout", "--no-recurse-submodules", "--depth", "1", "--"]);
        clone_args.push(source_uri.clone().into());
        clone_args.push(root.as_os_str().to_os_string());
        run_git(None, clone_args).map_err(|e| extension_error("download", e))?;

        let requested_revision = revision.unwrap_or("HEAD");
        if revision.is_some() {
            let mut fetch_args = git_args(&["fetch", "--depth=1", "--no-tags", "origin"]);
            fetch_args.push(requested_revision.into());
            run_git(Some(&root), fetch_args).map_err(|e| extension_error("download", e))?;
        }
        let expression = if revision.is_some() { "FETCH_HEAD^{commit}" } else { "HEAD^{commit}" };
        let commit = run_git(
            Some(&root),
            git_args(&["rev-parse", "--verify", "--end-of-options", expression]),
        )
        .map_err(|e| extension_error("download", e))?;
        if !(commit.len() == 40 || commit.len() == 64)
            || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(extension_error("download", "Git did not resolve a full commit ID"));
        }
        run_git(
            Some(&root),
            git_args(&["checkout", "--detach", "--force", &commit]),
        )
        .map_err(|e| extension_error("download", e))?;
        return Ok(AcquiredSource {
            root,
            source_uri,
            source_revision: Some(commit.to_ascii_lowercase()),
            _temporary_checkout: Some(temporary),
        });
    }
    if source.contains("://") || source.starts_with("git@") || revision.is_some() {
        return Err(extension_error("download", "local sources must be directory paths; revisions apply only to HTTPS Git sources"));
    }
    let path = PathBuf::from(source);
    let metadata = fs::symlink_metadata(&path).map_err(|e| io_error("download", e))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(extension_error("download", "local source must be a real directory, not a symlink"));
    }
    let root = path.canonicalize().map_err(|e| io_error("download", e))?;
    Ok(AcquiredSource {
        source_uri: root.to_string_lossy().into_owned(),
        root,
        source_revision: None,
        _temporary_checkout: None,
    })
}

fn safe_package_file(root: &Path, pointer: &str, fallback: &str) -> Option<PathBuf> {
    let root = root.canonicalize().ok()?;
    let path = root.join(pointer);
    let path = if path.is_file() { path } else { path.join(fallback) };
    let metadata = fs::symlink_metadata(&path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return None;
    }
    let canonical = path.canonicalize().ok()?;
    canonical.starts_with(&root).then_some(canonical)
}

pub(crate) fn sensitive_argument_name(argument: &str) -> bool {
    let name = argument.split('=').next().unwrap_or(argument).trim_start_matches('-').to_ascii_lowercase();
    ["token", "secret", "password", "api-key", "apikey", "credential", "authorization", "access-key"]
        .iter().any(|needle| name.contains(needle))
}

fn inspect_args(args: &[String]) -> Vec<String> {
    let mut redact_next = false;
    args.iter().map(|arg| {
        if redact_next {
            redact_next = false;
            return "[REDACTED]".to_string();
        }
        if let Some((name, _)) = arg.split_once('=') {
            if sensitive_argument_name(name) { return format!("{name}=[REDACTED]"); }
        } else if sensitive_argument_name(arg) {
            redact_next = true;
            return arg.clone();
        }
        crate::secret_sanitizer::redact_detected(arg)
    }).collect()
}

fn inspect_hook(mut hook: crate::hooks_engine::HookDeclaration) -> crate::hooks_engine::HookDeclaration {
    use crate::hooks_engine::HookOperation;
    hook.id = crate::secret_sanitizer::redact_detected(&hook.id);
    hook.matcher = hook.matcher.map(|matcher| crate::secret_sanitizer::redact_detected(&matcher));
    hook.operation = match hook.operation {
        HookOperation::Inject { content } => HookOperation::Inject {
            content: crate::secret_sanitizer::redact_detected(&content),
        },
        HookOperation::Process { command, timeout_ms, env_allowlist } => HookOperation::Process {
            command: inspect_args(&command), timeout_ms, env_allowlist,
        },
        HookOperation::Notify => HookOperation::Notify,
    };
    hook
}

fn package_identity(package: &ValidatedPackage) -> CommandResult<String> {
    if package.manifest_kind != "standalone-skill" {
        return Ok(package.manifest.id.clone());
    }
    let file = safe_package_file(&package.root, ".", "SKILL.md")
        .ok_or_else(|| extension_error("validation", "standalone SKILL.md is missing or unsafe"))?;
    let raw = fs::read_to_string(file).map_err(|e| io_error("validation", e))?;
    let metadata = crate::skills::package_metadata(&raw).map_err(|e| extension_error("validation", e))?;
    if !plugin_packages::valid_plugin_id(&metadata.name) {
        return Err(extension_error("validation", "standalone SKILL.md name must be a valid plugin id"));
    }
    Ok(metadata.name)
}

fn require_valid(package: &ValidatedPackage) -> CommandResult<()> {
    if package.errors.is_empty() { Ok(()) }
    else { Err(extension_error("validation", package.errors.iter().map(|e| e.message.as_str()).collect::<Vec<_>>().join("; "))) }
}

fn digest_is_valid(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn excluded_skills_for_selection(
    plugin_id: &str,
    available: &[String],
    selected: &[String],
) -> CommandResult<std::collections::BTreeSet<String>> {
    let available: std::collections::BTreeSet<String> = available.iter().cloned().collect();
    let chosen: std::collections::BTreeSet<String> = selected.iter().cloned().collect();
    if chosen.len() != selected.len() || !chosen.is_subset(&available) {
        return Err(extension_error("validation", "selected skills must be distinct skills declared in the inspected package"));
    }
    Ok(available.difference(&chosen)
        .map(|name| format!("{plugin_id}:{name}"))
        .collect())
}

fn package_inspection(source: &AcquiredSource, package: &ValidatedPackage) -> CommandResult<ExtensionInspection> {
    let files = &package.files;
    let root = &package.root;
    let manifest = &package.manifest;
    let identity = package_identity(package)?;
    let skills = if !manifest.skill_paths.is_empty() {
        manifest.skill_paths.iter().filter_map(|relative| {
            let skill_file = format!("{relative}/SKILL.md");
            files.iter().any(|file| file.path == skill_file).then(|| {
                Path::new(relative).file_name().and_then(|name| name.to_str())
                    .map(crate::secret_sanitizer::redact_detected)
            }).flatten()
        }).collect()
    } else { manifest.skills.as_ref().map(|pointer| {
        let direct = if pointer == "." { "SKILL.md".to_string() } else { format!("{}/SKILL.md", pointer.trim_end_matches('/')) };
        if files.iter().any(|file| file.path == direct) {
            return vec![identity.clone()];
        }
        let prefix = if pointer == "." { String::new() } else { format!("{}/", pointer.trim_end_matches('/')) };
        files.iter().filter(|file| file.path.starts_with(&prefix) && file.path.ends_with("/SKILL.md"))
            .filter_map(|file| {
                let relative = file.path.strip_prefix(&prefix)?.strip_suffix("/SKILL.md")?;
                (!relative.contains('/') && !matches!(relative, ".git" | "node_modules" | ".code-dweller-data"))
                    .then(|| crate::secret_sanitizer::redact_detected(relative))
            }).collect()
    }).unwrap_or_default() };
    let commands = manifest.commands.as_ref().map(|pointer| {
        let prefix = format!("{}/", pointer.trim_end_matches('/'));
        files.iter().filter(|file| file.path.strip_prefix(&prefix).is_some_and(|relative| !relative.split('/').any(|part| matches!(part, ".git" | "node_modules" | ".code-dweller-data"))) && Path::new(&file.path).extension().is_some_and(|ext| ext == "md"))
            .map(|file| crate::secret_sanitizer::redact_detected(&file.path)).collect()
    }).unwrap_or_default();
    let hooks: Vec<_> = manifest.hooks.as_ref().and_then(|pointer| safe_package_file(root, pointer, "hooks.json"))
        .and_then(|path| crate::hooks_engine::parse_hooks_file(&path).ok()).unwrap_or_default()
        .into_iter().map(inspect_hook).collect();
    let mut errors: Vec<String> = package.errors.iter().map(|e| e.message.clone()).collect();
    let mcp_servers: Vec<McpServerInspection> = match mcp_configurations(package, false) {
        Ok(servers) => servers.into_iter().map(|server| McpServerInspection {
            id: crate::secret_sanitizer::redact_detected(&server.id),
            name: crate::secret_sanitizer::redact_detected(&server.name),
            transport: server.transport,
            command: crate::secret_sanitizer::redact_detected(&server.command),
            args: inspect_args(&server.args),
            url: crate::secret_sanitizer::redact_detected(&server.url),
            environment_variables: server.env.into_keys().collect(),
            enabled_by_default: false,
        }).collect(),
        Err(error) => {
            errors.push(format!("{error:?}"));
            Vec::new()
        }
    };
    let agents = manifest.agents.as_ref().map(|pointer| {
        let prefix = format!("{}/", pointer.trim_end_matches('/'));
        files.iter().filter(|file| file.path.strip_prefix(&prefix).is_some_and(|relative| !relative.split('/').any(|part| matches!(part, ".git" | "node_modules" | ".code-dweller-data"))) && Path::new(&file.path).extension().is_some_and(|ext| ext == "md"))
            .map(|file| crate::secret_sanitizer::redact_detected(&file.path)).collect()
    }).unwrap_or_default();
    let executable_hooks = hooks.iter().filter(|hook| hook.is_executable()).count();
    let mut diagnostics: Vec<String> = package.diagnostics.iter().map(|d| crate::secret_sanitizer::redact_detected(&d.message)).collect();
    if executable_hooks > 0 { diagnostics.push("Executable hooks require exact-content approval before they can run".into()); }
    if !mcp_servers.is_empty() { diagnostics.push("MCP servers install disabled and require explicit enablement".into()); }
    let requires_authorization = executable_hooks > 0 || !mcp_servers.is_empty();
    let mut inspected_manifest = package.manifest.clone();
    inspected_manifest.id = crate::secret_sanitizer::redact_detected(&identity);
    inspected_manifest.version = crate::secret_sanitizer::redact_detected(&inspected_manifest.version);
    inspected_manifest.description = crate::secret_sanitizer::redact_detected(&inspected_manifest.description);
    for pointer in [
        &mut inspected_manifest.skills,
        &mut inspected_manifest.commands,
        &mut inspected_manifest.hooks,
        &mut inspected_manifest.mcp_servers,
        &mut inspected_manifest.agents,
    ] {
        if let Some(pointer) = pointer { *pointer = crate::secret_sanitizer::redact_detected(pointer); }
    }
    for pointer in &mut inspected_manifest.skill_paths {
        *pointer = crate::secret_sanitizer::redact_detected(pointer);
    }
    Ok(ExtensionInspection {
        source_uri: crate::secret_sanitizer::redact_detected(&source.source_uri),
        source_revision: source.source_revision.clone(),
        manifest: inspected_manifest,
        digest: package.digest.clone(),
        skills,
        commands,
        hooks,
        executable_hooks,
        mcp_servers,
        agents,
        diagnostics,
        errors: errors.iter().map(|error| crate::secret_sanitizer::redact_detected(error)).collect(),
        requires_authorization,
    })
}

pub(crate) async fn inspect(
    _app: &AppHandle,
    _paths: &CodeDwellerPaths,
    _manager: &ExtensionRegistry,
    source: &str,
) -> CommandResult<ExtensionInspection> {
    let _lifecycle = lifecycle_guard().await;
    let source = source.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        let acquired = acquire_source(&source, None)?;
        let package = plugin_packages::validate_package(&acquired.root)
            .map_err(|e| extension_error("validation", e))?;
        package_inspection(&acquired, &package)
    })
    .await
    .map_err(|e| extension_error("download", format!("source acquisition task failed: {e}")))?
}

#[tauri::command]
pub(crate) async fn extensions_inspect(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    manager: State<'_, ExtensionRegistry>,
    source: String,
) -> CommandResult<ExtensionInspection> {
    inspect(&app, &paths, &manager, &source).await
}

/// Review the exact installed package, without fetching a newer upstream
/// revision. Enabling still independently verifies both installed mirrors and
/// all permission boundaries.
pub(crate) fn inspect_installed(paths: &CodeDwellerPaths, id: &str) -> CommandResult<ExtensionInspection> {
    if !plugin_packages::valid_plugin_id(id) {
        return Err(extension_error("validation", "invalid plugin id"));
    }
    let state = extension_registry::load_state(paths)?;
    let record = state.plugins.get(id)
        .ok_or_else(|| extension_error("validation", "plugin is not installed"))?;
    let root = extension_registry::package_root(paths, &state, id, record)?;
    let package = plugin_packages::validate_package(&root)
        .map_err(|error| extension_error("validation", error))?;
    require_valid(&package)?;
    if !extension_registry::package_matches_record(&package, &root, record) {
        return Err(extension_error("verification", "plugin differs from its reviewed version; check for update and review again before enabling"));
    }
    let source = AcquiredSource {
        root,
        source_uri: record.source_uri.clone(),
        source_revision: record.source_revision.clone(),
        _temporary_checkout: None,
    };
    package_inspection(&source, &package)
}

#[tauri::command]
pub(crate) async fn extensions_inspect_installed(
    paths: State<'_, CodeDwellerPaths>,
    id: String,
) -> CommandResult<ExtensionInspection> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || inspect_installed(&paths, &id))
        .await.map_err(|error| extension_error("validation", format!("installed inspection failed: {error}")))?
}

#[derive(Debug)]
struct PackageSwap {
    target: PathBuf,
    backup: Option<PathBuf>,
    active: bool,
}

impl PackageSwap {
    fn replace(staged: &Path, target: &Path) -> Result<Self, String> {
        let backup = match fs::symlink_metadata(target) {
            Ok(_) => {
                let backup = backup_path(target);
                fs::rename(target, &backup).map_err(|e| format!("stage prior package for rollback: {e}"))?;
                Some(backup)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("inspect prior package: {error}")),
        };
        if let Err(error) = fs::rename(staged, target) {
            let restore = backup.as_ref().and_then(|path| fs::rename(path, target).err());
            return Err(match restore {
                Some(restore) => format!("publish staged package: {error}; prior package restore failed: {restore}"),
                None => format!("publish staged package: {error}"),
            });
        }
        Ok(Self { target: target.to_path_buf(), backup, active: true })
    }

    fn remove(target: &Path) -> Result<Option<Self>, String> {
        match fs::symlink_metadata(target) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("inspect installed package: {error}")),
        }
        let backup = backup_path(target);
        fs::rename(target, &backup).map_err(|e| format!("stage package for uninstall rollback: {e}"))?;
        Ok(Some(Self { target: target.to_path_buf(), backup: Some(backup), active: true }))
    }

    fn rollback(&mut self) -> Result<(), String> {
        if !self.active { return Ok(()); }
        match fs::symlink_metadata(&self.target) {
            Ok(_) => remove_package_path(&self.target).map_err(|e| format!("remove failed package revision: {e}"))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("inspect failed package revision: {error}")),
        }
        if let Some(backup) = &self.backup {
            fs::rename(backup, &self.target).map_err(|e| format!("restore prior package revision: {e}"))?;
        }
        self.active = false;
        Ok(())
    }

    fn commit(&mut self) -> Result<(), String> {
        self.active = false;
        if let Some(backup) = &self.backup {
            remove_package_path(backup).map_err(|e| format!("old package backup cleanup failed: {e}"))?;
        }
        Ok(())
    }
}

impl Drop for PackageSwap {
    fn drop(&mut self) { let _ = self.rollback(); }
}

#[derive(Default)]
struct PackageSwaps {
    active: Option<PackageSwap>,
    version: Option<PackageSwap>,
}

impl PackageSwaps {
    fn rollback(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        if let Some(swap) = &mut self.active {
            if let Err(error) = swap.rollback() { errors.push(error); }
        }
        if let Some(swap) = &mut self.version {
            if let Err(error) = swap.rollback() { errors.push(error); }
        }
        errors
    }

    fn commit(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        if let Some(swap) = &mut self.active {
            if let Err(error) = swap.commit() { errors.push(error); }
        }
        if let Some(swap) = &mut self.version {
            if let Err(error) = swap.commit() { errors.push(error); }
        }
        errors
    }

    fn rollback_after_publish(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        if let Some(swap) = &mut self.active {
            if let Err(error) = swap.rollback() { errors.push(error); }
        }
        if let Some(swap) = &mut self.version {
            if let Err(error) = swap.commit() { errors.push(error); }
        }
        errors
    }
}

fn installed_package(path: &Path) -> CommandResult<Option<ValidatedPackage>> {
    match fs::symlink_metadata(path) {
        Ok(_) => plugin_packages::validate_package(path)
            .map(Some).map_err(|e| extension_error("verification", e)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error("verification", error)),
    }
}

fn swap_package_generations(
    prepared: &PreparedPackage,
    previous: Option<&PluginRecord>,
) -> CommandResult<PackageSwaps> {
    let active = installed_package(&prepared.active_root)?;
    if let Some(previous) = previous {
        if let Some(active) = &active {
            if !active.errors.is_empty() || active.digest != previous.digest || !plugin_packages::manifest_matches_record(active, &previous.manifest) {
                return Err(extension_error("validation", "update refused because the active package was locally modified"));
            }
        }
    } else if active.is_some() {
        return Err(extension_error("validation", "an unmanaged package already exists at this plugin id"));
    }

    let version = installed_package(&prepared.version_root)?;
    let mut swaps = PackageSwaps::default();
    if let Some(version) = version {
        if !version.errors.is_empty() || version.digest != prepared.package.digest || version.manifest != prepared.package.manifest {
            return Err(extension_error("verification", "immutable package generation conflicts with staged content"));
        }
    } else {
        swaps.version = Some(PackageSwap::replace(&prepared.version_staged, &prepared.version_root)
            .map_err(|e| extension_error("activation", e))?);
    }

    let active_is_current = active.as_ref().is_some_and(|active| {
        active.errors.is_empty() && active.digest == prepared.package.digest && active.manifest == prepared.package.manifest
    });
    if !active_is_current {
        swaps.active = Some(PackageSwap::replace(&prepared.active_staged, &prepared.active_root)
            .map_err(|e| extension_error("activation", e))?);
    }
    Ok(swaps)
}

fn backup_path(target: &Path) -> PathBuf {
    target.with_file_name(format!(".extension-rollback-{}", uuid::Uuid::new_v4().simple()))
}

fn remove_package_path(path: &Path) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() && !metadata.file_type().is_symlink() { fs::remove_dir_all(path) }
    else { fs::remove_file(path) }
}

fn stage_package_copy(
    package: &ValidatedPackage,
    parent: &Path,
    plugin_id: &str,
) -> CommandResult<(tempfile::TempDir, PathBuf, ValidatedPackage)> {
    fs::create_dir_all(parent).map_err(|e| io_error("validation", e))?;
    let temp = tempfile::Builder::new().prefix(".extension-stage-").tempdir_in(parent)
        .map_err(|e| io_error("validation", e))?;
    let staged = temp.path().join(plugin_id);
    plugin_packages::stage_package(package, &staged).map_err(|e| extension_error("validation", e))?;
    let copied = plugin_packages::validate_package(&staged)
        .map_err(|e| extension_error("validation", e))?;
    require_valid(&copied)?;
    if copied.digest != package.digest || copied.manifest.id != plugin_id {
        return Err(extension_error("validation", "staged package identity or digest changed during copy"));
    }
    Ok((temp, staged, copied))
}

struct PreparedPackage {
    package: ValidatedPackage,
    active_root: PathBuf,
    _active_staging: tempfile::TempDir,
    active_staged: PathBuf,
    version_root: PathBuf,
    _version_staging: tempfile::TempDir,
    version_staged: PathBuf,
}

fn stage_package_pair(package: &ValidatedPackage, paths: &CodeDwellerPaths, plugin_id: &str) -> CommandResult<PreparedPackage> {
    let version_root = extension_registry::versioned_package_root(paths, plugin_id, &package.digest)?;
    let version_parent = version_root.parent().ok_or_else(|| extension_error("validation", "versioned package path has no parent"))?;
    let (version_staging, version_staged, version_package) = stage_package_copy(package, version_parent, plugin_id)?;
    let (active_staging, active_staged, active_package) = stage_package_copy(&version_package, &paths.plugins, plugin_id)?;
    if active_package.digest != version_package.digest || active_package.manifest != version_package.manifest {
        return Err(extension_error("validation", "active package copy differs from its immutable generation"));
    }
    Ok(PreparedPackage {
        package: version_package,
        active_root: paths.plugins.join(plugin_id),
        _active_staging: active_staging,
        active_staged,
        version_root,
        _version_staging: version_staging,
        version_staged,
    })
}

fn plugin_mcp_id(plugin_id: &str, local_id: &str) -> String {
    let slug: String = local_id.to_ascii_lowercase().chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>().split('-').filter(|part| !part.is_empty()).collect::<Vec<_>>().join("-");
    let slug = if slug.is_empty() { "server" } else { &slug };
    let hash = format!("{:x}", Sha256::digest(format!("{plugin_id}:{local_id}").as_bytes()));
    let owner = plugin_id.chars().take(32).collect::<String>().trim_end_matches('-').to_string();
    let name_len = 64usize.saturating_sub(owner.len() + 1 + 1 + 8);
    format!("{}-{}-{}", owner, slug.chars().take(name_len).collect::<String>().trim_end_matches('-'), &hash[..8])
}

/// Resolve vendor package-root placeholders against verified package files,
/// using the eventual installed generation for the registered argv. Never
/// bind a server to a temporary checkout or permit traversal through a token.
fn resolve_mcp_package_value(package: &ValidatedPackage, launch_root: &Path, value: &str) -> CommandResult<String> {
    for token in ["${CLAUDE_PLUGIN_ROOT}", "${CODEX_PLUGIN_ROOT}"] {
        if let Some(rest) = value.strip_prefix(token) {
            if rest.is_empty() {
                return Ok(launch_root.to_string_lossy().into_owned());
            }
            let relative = rest.strip_prefix('/').or_else(|| rest.strip_prefix('\\'))
                .ok_or_else(|| extension_error("validation", "plugin-root placeholder must be followed by a package-relative path"))?;
            let relative = relative.replace('\\', "/");
            let path = plugin_packages::safe_package_path(&package.root, &relative, false)
                .map_err(|e| extension_error("validation", e))?
                .ok_or_else(|| extension_error("validation", "MCP package path is missing"))?;
            // Only files included in the approved inventory can back a local
            // launcher. Ignored source-only folders must not become targets.
            if !package.files.iter().any(|file| file.path == relative
                || (path.is_dir() && file.path.starts_with(&format!("{relative}/")))) {
                return Err(extension_error("validation", "MCP package path is not part of the approved inventory"));
            }
            return Ok(launch_root.join(relative).to_string_lossy().into_owned());
        }
        if value.contains(token) {
            return Err(extension_error("validation", "embedded plugin-root placeholder is unsupported; use a separate path argument"));
        }
    }
    Ok(value.to_string())
}

fn mcp_configurations(package: &ValidatedPackage, enabled: bool) -> CommandResult<Vec<McpServerConfig>> {
    mcp_configurations_at(package, &package.root, enabled)
}

fn mcp_configurations_at(package: &ValidatedPackage, launch_root: &Path, enabled: bool) -> CommandResult<Vec<McpServerConfig>> {
    let Some(pointer) = &package.manifest.mcp_servers else { return Ok(Vec::new()) };
    let Some(file) = safe_package_file(&package.root, pointer, ".mcp.json") else {
        return Err(extension_error("validation", "MCP declaration file is missing or unsafe"));
    };
    let values = plugin_packages::read_mcp_server_values(&file, pointer == &package.manifest_kind)
        .map_err(|e| extension_error("validation", e))?;
    let mut configs = Vec::new();
    let mut ids = BTreeSet::new();
    for value in values {
        let local_id = value.get("id").or_else(|| value.get("name")).and_then(serde_json::Value::as_str)
            .ok_or_else(|| extension_error("validation", "each MCP server requires an id or name"))?;
        if local_id.trim().is_empty() {
            return Err(extension_error("validation", "MCP server id must not be empty"));
        }
        let id = plugin_mcp_id(&package.manifest.id, local_id);
        if !ids.insert(id.clone()) { return Err(extension_error("validation", format!("duplicate MCP server id {local_id:?}"))); }
        let name = value.get("name").and_then(serde_json::Value::as_str).unwrap_or(local_id).trim();
        if name.is_empty() { return Err(extension_error("validation", "MCP server name must not be empty")); }
        let transport = value.get("transport").or_else(|| value.get("type")).and_then(serde_json::Value::as_str)
            .unwrap_or_else(|| if value.get("url").and_then(serde_json::Value::as_str).is_some() { "http" } else { "stdio" });
        if !matches!(transport, "http" | "stdio") {
            return Err(extension_error("validation", format!("unsupported MCP transport {transport:?}")));
        }
        let command = value.get("command").and_then(serde_json::Value::as_str).unwrap_or_default().to_string();
        let url = value.get("url").and_then(serde_json::Value::as_str).unwrap_or_default().to_string();
        if transport == "stdio" && command.trim().is_empty() {
            return Err(extension_error("validation", format!("stdio MCP server {local_id:?} requires a command")));
        }
        if transport == "http" && url.trim().is_empty() {
            return Err(extension_error("validation", format!("HTTP MCP server {local_id:?} requires a URL")));
        }
        if transport == "http" {
            let parsed = reqwest::Url::parse(url.trim())
                .map_err(|e| extension_error("validation", format!("invalid MCP URL: {e}")))?;
            if !matches!(parsed.scheme(), "http" | "https") || !parsed.username().is_empty()
                || parsed.password().is_some() || parsed.query().is_some() || parsed.fragment().is_some()
            {
                return Err(extension_error("validation", "MCP URLs must use HTTP(S) and contain no credentials, query, or fragment"));
            }
        }
        let args: Vec<String> = value.get("args").map(|v| serde_json::from_value(v.clone()))
            .transpose().map_err(|e| extension_error("validation", e))?.unwrap_or_default();
        let env: BTreeMap<String, String> = value.get("env").map(|v| serde_json::from_value(v.clone()))
            .transpose().map_err(|e| extension_error("validation", e))?.unwrap_or_default();
        let command = resolve_mcp_package_value(package, launch_root, &command)?;
        let args = args.iter().map(|arg| resolve_mcp_package_value(package, launch_root, arg)).collect::<CommandResult<Vec<_>>>()?;
        let env = env.into_iter().map(|(key, value)| Ok((key, resolve_mcp_package_value(package, launch_root, &value)?)))
            .collect::<CommandResult<BTreeMap<_, _>>>()?;
        configs.push(McpServerConfig {
            id,
            name: name.to_string(),
            transport: transport.to_string(),
            command,
            args,
            env,
            url,
            enabled,
            owner_plugin_id: Some(package.manifest.id.clone()),
        });
    }
    Ok(configs)
}

/// A resident connection's reviewed source identity. A filesystem notification
/// invalidates this proof; an unavailable watcher never permits cached trust.
/// External folders remain mutable, unlike managed immutable generations.
pub(crate) struct IntegratedMcpProof {
    pub root: PathBuf,
    digest: String,
    manifest: PluginManifest,
    config: McpServerConfig,
    dirty: Arc<AtomicBool>,
    watcher: Option<Mutex<notify_debouncer_mini::notify::RecommendedWatcher>>,
}

impl IntegratedMcpProof {
    pub(crate) fn invalidated(&self) -> bool { self.dirty.load(Ordering::Acquire) }
}

fn watch_integrated_source(root: &Path, dirty: Arc<AtomicBool>) -> Option<Mutex<notify_debouncer_mini::notify::RecommendedWatcher>> {
    use notify_debouncer_mini::notify::{self, EventKind, RecursiveMode, Watcher, event::{MetadataKind, ModifyKind}};
    let watched_root = root.to_path_buf();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let relevant = match event {
            Err(_) => true,
            Ok(event) if event.need_rescan() => true,
            Ok(event) if matches!(event.kind, EventKind::Access(_) | EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime))) => false,
            Ok(event) => event.paths.is_empty() || event.paths.iter().any(|path| {
                // The parent watch also detects replacement of the source root.
                // Ignore unrelated siblings, but not ambiguous paths or events
                // inside the package (including changes to ignored directories).
                path.starts_with(&watched_root) || watched_root.starts_with(path)
                    || path.parent() != watched_root.parent()
            }),
        };
        if relevant { dirty.store(true, Ordering::Release); }
    }).ok()?;
    watcher.watch(root, RecursiveMode::Recursive).ok()?;
    if let Some(parent) = root.parent() { watcher.watch(parent, RecursiveMode::NonRecursive).ok()?; }
    Some(Mutex::new(watcher))
}

/// Verify mutable local integrations before launch and after observed changes.
/// A clean resident proof avoids reading every dependency on every MCP call.
/// On watcher failure, verify all bytes instead of trusting an old proof.
pub(crate) fn verify_integrated_mcp_proof(paths: &CodeDwellerPaths, config: &McpServerConfig, activating: bool, prior: Option<Arc<IntegratedMcpProof>>) -> Result<Option<Arc<IntegratedMcpProof>>, String> {
    let Some(owner) = &config.owner_plugin_id else { return Ok(None) };
    let state = extension_registry::load_state(paths).map_err(|e| format!("{e:?}"))?;
    let record = state.plugins.get(owner).ok_or_else(|| format!("owning plugin {owner} is no longer registered"))?;
    if !record.integrated { return Ok(None); }
    if !record.enabled && !activating { return Err(format!("integrated plugin {owner} is disabled; enable it first")); }
    let root = extension_registry::package_root(paths, &state, owner, record).map_err(|e| format!("{e:?}"))?;
    if let Some(proof) = prior {
        if proof.watcher.is_some() && !proof.invalidated() && proof.root == root
            && proof.digest == record.digest && proof.manifest == record.manifest
            && proof.config == *config
            && fs::symlink_metadata(&root).is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
            && root.canonicalize().is_ok_and(|canonical| canonical == root)
            && !proof.invalidated() {
            return Ok(Some(proof));
        }
    }
    // Start observing before hashing, so changes during verification also
    // invalidate the resulting proof. Never reuse an unobserved source.
    let dirty = Arc::new(AtomicBool::new(false));
    let watcher = watch_integrated_source(&root, dirty.clone());
    let package = plugin_packages::validate_package(&root).map_err(|e| format!("integrated plugin {owner} is unavailable: {e}"))?;
    if !extension_registry::package_matches_record(&package, &root, record) {
        return Err(format!("integrated plugin {owner} changed; check for update, review and enable it again"));
    }
    let declared = mcp_configurations(&package, false).map_err(|e| format!("{e:?}"))?;
    if !declared.iter().any(|server| same_mcp_security_config(server, config)) {
        return Err(format!("integrated plugin {owner} MCP registration differs from the reviewed declaration"));
    }
    if dirty.load(Ordering::Acquire) {
        return Err(format!("integrated plugin {owner} changed while verifying; retry after the source is stable"));
    }
    Ok(Some(Arc::new(IntegratedMcpProof { root, digest: record.digest.clone(), manifest: record.manifest.clone(), config: config.clone(), dirty, watcher })))
}

#[cfg(test)]
fn verify_integrated_mcp(paths: &CodeDwellerPaths, config: &McpServerConfig, activating: bool) -> Result<Option<PathBuf>, String> {
    verify_integrated_mcp_proof(paths, config, activating, None).map(|proof| proof.map(|proof| proof.root.clone()))
}

fn same_mcp_security_config(left: &McpServerConfig, right: &McpServerConfig) -> bool {
    left.id == right.id && left.transport == right.transport && left.command == right.command
        && left.args == right.args && left.env == right.env && left.url == right.url
}

fn mcp_definitions_changed(new: &[McpServerConfig], old: &[McpServerConfig]) -> bool {
    new.len() != old.len() || new.iter().any(|server| !old.iter().any(|previous| same_mcp_security_config(server, previous)))
}

fn hook_security_digests(package: &ValidatedPackage) -> BTreeMap<String, String> {
    let Some(pointer) = &package.manifest.hooks else { return BTreeMap::new() };
    let Some(file) = safe_package_file(&package.root, pointer, "hooks.json") else { return BTreeMap::new() };
    crate::hooks_engine::parse_hooks_file(&file).unwrap_or_default().into_iter()
        .filter(|hook| hook.is_executable())
        .map(|hook| (hook.id.clone(), hook.security_digest()))
        .collect()
}

fn preserve_mcp_settings(new: &mut [McpServerConfig], old: &[McpServerConfig], enabled: bool) {
    for config in new {
        config.enabled = enabled && old.iter().find(|previous| same_mcp_security_config(config, previous))
            .is_some_and(|previous| previous.enabled);
    }
}

/// A reviewed external revision must receive a new activation when its
/// executable content changes, even if its MCP declaration is unchanged.
fn registration_activation(previous: Option<&PluginRecord>, digest: &str, integrated: bool, desired_mcp: &mut [McpServerConfig], previous_mcp: &[McpServerConfig]) -> (bool, bool) {
    let changed = integrated && previous.is_some_and(|record| record.digest != digest);
    let enabled = !changed && previous.is_some_and(|record| record.enabled);
    preserve_mcp_settings(desired_mcp, previous_mcp, enabled);
    (enabled, changed)
}

fn check_mcp_id_ownership(configs: &[McpServerConfig], existing: &[McpServerConfig], plugin_id: &str) -> CommandResult<()> {
    for config in configs {
        if let Some(other) = existing.iter().find(|server| server.id == config.id) {
            if other.owner_plugin_id.as_deref() != Some(plugin_id) {
                return Err(extension_error("validation", format!("MCP server id {} is already owned by another entry", config.id)));
            }
        }
    }
    Ok(())
}

async fn sync_owned_mcp(
    app: &AppHandle,
    plugin_id: &str,
    previous: &[McpServerConfig],
    desired: &[McpServerConfig],
) -> CommandResult<()> {
    for config in desired {
        if previous.iter().any(|old| old == config) { continue; }
        mcp::upsert_owned_server(app, plugin_id, config.clone())
            .await.map_err(|e| extension_error("activation", format!("register MCP {}: {e:?}", config.id)))?;
    }
    for config in previous.iter().filter(|old| !desired.iter().any(|new| new.id == old.id)) {
        mcp::remove_owned_server(app, plugin_id, &config.id)
            .await.map_err(|e| extension_error("activation", format!("remove MCP {}: {e:?}", config.id)))?;
    }
    Ok(())
}

async fn set_owned_mcp_enabled(
    app: &AppHandle,
    plugin_id: &str,
    servers: &[McpServerConfig],
    enabled: bool,
) -> CommandResult<()> {
    for server in servers.iter().filter(|server| server.enabled != enabled) {
        mcp::set_owned_server_enabled(app, plugin_id, &server.id, enabled)
            .await.map_err(|e| extension_error("activation", format!("set MCP {} enabled={enabled}: {e:?}", server.id)))?;
    }
    Ok(())
}

async fn restore_owned_mcp(app: &AppHandle, plugin_id: &str, previous: &[McpServerConfig], attempted: &[McpServerConfig]) -> Vec<String> {
    let mut errors = Vec::new();
    for config in attempted.iter().filter(|config| !previous.iter().any(|old| old.id == config.id)) {
        if let Err(error) = mcp::remove_owned_server(app, plugin_id, &config.id).await {
            errors.push(format!("remove attempted MCP {}: {error:?}", config.id));
        }
    }
    for config in previous {
        if let Err(error) = mcp::upsert_owned_server(app, plugin_id, config.clone()).await {
            errors.push(format!("restore MCP {}: {error:?}", config.id));
        }
    }
    errors
}

fn plugin_record_matches(left: Option<&PluginRecord>, right: Option<&PluginRecord>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => match (serde_json::to_value(left), serde_json::to_value(right)) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        },
        _ => false,
    }
}

fn restore_plugin_state(
    paths: &CodeDwellerPaths,
    manager: &ExtensionRegistry,
    plugin_id: &str,
    before: &ExtensionState,
    expected: Option<&PluginRecord>,
    restore_plugin_options: bool,
) -> CommandResult<()> {
    let _guard = registry_guard(manager)?;
    let mut current = crate::extension_registry::load_state(paths)?;
    if !plugin_record_matches(current.plugins.get(plugin_id), expected) {
        return Err(extension_error("rollback", "plugin changed concurrently; preserving the newer registry state"));
    }
    if let Some(record) = before.plugins.get(plugin_id) {
        current.plugins.insert(plugin_id.to_string(), record.clone());
    } else {
        current.plugins.remove(plugin_id);
    }
    current.package_generations.remove(plugin_id);
    if let Some(generation) = before.package_generations.get(plugin_id) {
        current.package_generations.insert(plugin_id.to_string(), generation.clone());
    }
    let prefix = format!("{plugin_id}:");
    current.hook_approvals.retain(|key, _| !key.starts_with(&prefix));
    current.hook_approvals.extend(before.hook_approvals.iter().filter(|(key, _)| key.starts_with(&prefix)).map(|(key, value)| (key.clone(), value.clone())));
    if restore_plugin_options {
        current.disabled_entries.retain(|entry| !entry.starts_with(&prefix));
        current.disabled_entries.extend(before.disabled_entries.iter().filter(|entry| entry.starts_with(&prefix)).cloned());
        current.excluded_skill_entries.retain(|entry| !entry.starts_with(&prefix));
        current.excluded_skill_entries.extend(before.excluded_skill_entries.iter().filter(|entry| entry.starts_with(&prefix)).cloned());
        current.always_on.retain(|key, _| !key.starts_with(&prefix));
        current.always_on.extend(before.always_on.iter().filter(|(key, _)| key.starts_with(&prefix)).map(|(key, value)| (key.clone(), *value)));
    }
    current.registry_revision = current.registry_revision.max(before.registry_revision);
    crate::extension_registry::save_state(paths, &current)
}

fn rollback_error(primary: CommandError, failures: Vec<String>) -> CommandError {
    if failures.is_empty() { return primary; }
    let message = match primary { CommandError::ExtensionFailed(message) => message, other => format!("{other:?}") };
    extension_error("rollback", format!("{message}; {}", failures.join("; ")))
}

fn commit_staged_package(
    paths: &CodeDwellerPaths,
    manager: &ExtensionRegistry,
    plugin_id: &str,
    previous: Option<&PluginRecord>,
    next: &PluginRecord,
    mut swaps: PackageSwaps,
    selected_skill_exclusions: Option<&std::collections::BTreeSet<String>>,
) -> CommandResult<(ExtensionState, PackageSwaps)> {
    let _registry = registry_guard(manager)?;
    let before = crate::extension_registry::load_state(paths)?;
    if !plugin_record_matches(before.plugins.get(plugin_id), previous) {
        return Err(extension_error("rollback", "plugin registry changed during lifecycle operation"));
    }
    let mut state = before.clone();
    state.plugins.insert(plugin_id.to_string(), next.clone());
    if let Some(exclusions) = selected_skill_exclusions {
        let prefix = format!("{plugin_id}:");
        state.excluded_skill_entries.retain(|entry| !entry.starts_with(&prefix));
        state.excluded_skill_entries.extend(exclusions.iter().cloned());
    }
    if next.integrated { state.package_generations.remove(plugin_id); }
    else { state.package_generations.insert(plugin_id.to_string(), next.digest.clone()); }
    revoke_hook_approvals_on_digest_change(
        &mut state,
        plugin_id,
        previous.map(|record| record.digest.as_str()),
        &next.digest,
    );
    if let Err(error) = crate::extension_registry::save_state(paths, &state) {
        let _ = swaps.rollback();
        return Err(error);
    }
    Ok((before, swaps))
}

fn plugin_diagnostics(package: &ValidatedPackage, update: bool, mcp_changed: bool, has_mcp: bool) -> Vec<String> {
    let mut diagnostics: Vec<String> = package.diagnostics.iter()
        .map(|diagnostic| crate::secret_sanitizer::redact_detected(&diagnostic.message)).collect();
    if !hook_security_digests(package).is_empty() {
        diagnostics.push("Executable hooks remain blocked until each exact hook revision is approved".into());
    }
    if has_mcp && !update {
        diagnostics.push("MCP servers install disabled until the plugin is explicitly enabled".into());
    } else if mcp_changed {
        diagnostics.push("New or changed MCP definitions remain disabled pending explicit enablement".into());
    }
    diagnostics
}

fn validate_expected_digest(expected: &str, actual: &str) -> CommandResult<()> {
    if !digest_is_valid(expected) {
        return Err(extension_error("validation", "expectedDigest must be a 64-character SHA-256 digest"));
    }
    if !expected.eq_ignore_ascii_case(actual) {
        return Err(extension_error("verification", format!("package digest changed: expected {expected}, received {actual}")));
    }
    Ok(())
}

fn plugin_owned_servers(paths: &CodeDwellerPaths, plugin_id: &str) -> Vec<McpServerConfig> {
    mcp::all_server_configs(paths).into_iter()
        .filter(|server| server.owner_plugin_id.as_deref() == Some(plugin_id)).collect()
}

fn revoke_hook_approvals_on_digest_change(
    state: &mut ExtensionState,
    plugin_id: &str,
    previous_digest: Option<&str>,
    next_digest: &str,
) {
    if previous_digest == Some(next_digest) { return; }
    let prefix = format!("{plugin_id}:");
    state.hook_approvals.retain(|key, _| !key.starts_with(&prefix));
}

async fn rollback_package_transaction(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    manager: &ExtensionRegistry,
    plugin_id: &str,
    before: &ExtensionState,
    expected: Option<&PluginRecord>,
    previous_mcp: &[McpServerConfig],
    attempted_mcp: &[McpServerConfig],
    swaps: Option<&mut PackageSwaps>,
    restore_plugin_options: bool,
) -> Vec<String> {
    let mut failures = Vec::new();
    if let Some(swaps) = swaps { failures.extend(swaps.rollback_after_publish()); }
    failures.extend(restore_owned_mcp(app, plugin_id, previous_mcp, attempted_mcp).await);
    if let Err(error) = restore_plugin_state(paths, manager, plugin_id, before, expected, restore_plugin_options) {
        failures.push(format!("restore registry: {error:?}"));
    }
    if let Err(error) = manager.publish(app, paths) {
        failures.push(format!("publish rollback: {error:?}"));
    }
    failures
}

/// Integration never calls staging or writes into the source directory.
fn prepare_package(package: &ValidatedPackage, paths: &CodeDwellerPaths, plugin_id: &str, integrated: bool) -> CommandResult<Option<PreparedPackage>> {
    if !integrated { return stage_package_pair(package, paths, plugin_id).map(Some); }
    // A managed folder cannot be registered as a user-owned external source.
    // Disallow an ancestor of the data root too: registry writes would change it.
    let data = paths.data_root.canonicalize().unwrap_or_else(|_| paths.data_root.clone());
    if package.root.starts_with(&data) || data.starts_with(&package.root) {
        return Err(extension_error("validation", "choose an existing plugin folder outside Code Dweller's managed data directory"));
    }
    Ok(None)
}

async fn install_or_update(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    manager: &ExtensionRegistry,
    source: &str,
    revision: Option<&str>,
    expected_digest: &str,
    update: bool,
    selected_skills: Option<Vec<String>>,
    requested_integration: bool,
) -> CommandResult<RegistrySnapshot> {
    let _lifecycle = lifecycle_guard().await;
    let source = source.to_string();
    let revision = revision.map(str::to_string);
    let expected_digest = expected_digest.to_string();
    let package_paths = paths.clone();
    let (acquired, source_package, prepared, integrated) = tauri::async_runtime::spawn_blocking(move || {
        if requested_integration && (source.trim().starts_with("https://") || source.trim().starts_with("git+https://") || revision.is_some()) {
            return Err(extension_error("validation", "integration requires an existing local folder"));
        }
        let acquired = acquire_source(&source, revision.as_deref())?;
        let source_package = plugin_packages::validate_package(&acquired.root)
            .map_err(|e| extension_error("validation", e))?;
        require_valid(&source_package)?;
        validate_expected_digest(&expected_digest, &source_package.digest)?;
        let plugin_id = package_identity(&source_package)?;
        let state = extension_registry::load_state(&package_paths)?;
        let previous = state.plugins.get(&plugin_id);
        if update != previous.is_some() {
            return Err(extension_error("validation", if update { "plugin is not installed; use install" } else { "plugin is already installed; use update" }));
        }
        let integrated = previous.map_or(requested_integration, |record| record.integrated);
        if integrated && (acquired.source_revision.is_some() || previous.is_some_and(|record| record.source_uri != acquired.source_uri)) {
            return Err(extension_error("validation", "integrated plugins can only be refreshed from their registered local folder"));
        }
        let prepared = prepare_package(&source_package, &package_paths, &plugin_id, integrated)?;
        Ok::<_, CommandError>((acquired, source_package, prepared, integrated))
    })
    .await
    .map_err(|e| extension_error("download", format!("source acquisition task failed: {e}")))??;
    let package = prepared.as_ref().map(|prepared| &prepared.package).unwrap_or(&source_package);
    let plugin_id = package.manifest.id.clone();
    let selected_skill_exclusions = if !update {
        selected_skills.map(|selected| {
            let inspection = package_inspection(&acquired, package)?;
            excluded_skills_for_selection(&plugin_id, &inspection.skills, &selected)
        }).transpose()?
    } else { None };
    let before = crate::extension_registry::load_state(paths)?;
    let previous_record = before.plugins.get(&plugin_id).cloned();
    if update != previous_record.is_some() {
        return Err(extension_error("validation", if update { "plugin is not installed; use install" } else { "plugin is already installed; use update" }));
    }
    if previous_record.as_ref().is_some_and(|record| record.integrated != integrated || (integrated && record.source_uri != acquired.source_uri)) {
        return Err(extension_error("verification", "plugin source or setup method changed during inspection"));
    }
    if update && !integrated {
        let previous = previous_record.as_ref().unwrap();
        let immutable = extension_registry::package_root(paths, &before, &plugin_id, previous)?;
        let current = plugin_packages::validate_package(&immutable).map_err(|e| extension_error("verification", e))?;
        if !current.errors.is_empty() || current.digest != previous.digest || !plugin_packages::manifest_matches_record(&current, &previous.manifest) {
            return Err(extension_error("verification", "installed package changed; verify or repair before updating"));
        }
        if let Some(active) = installed_package(&prepared.as_ref().unwrap().active_root)? {
            if !active.errors.is_empty() || active.digest != previous.digest || !plugin_packages::manifest_matches_record(&active, &previous.manifest) {
                return Err(extension_error("validation", "update refused because the active package was locally modified"));
            }
        }
    } else if !update && !integrated && installed_package(&prepared.as_ref().unwrap().active_root)?.is_some() {
        return Err(extension_error("validation", "an unmanaged package already exists at this plugin id"));
    }

    let previous_mcp = plugin_owned_servers(paths, &plugin_id);
    if !update && !previous_mcp.is_empty() {
        return Err(extension_error("validation", "orphaned MCP ownership exists for this plugin id"));
    }
    // The staged directory will be renamed during publication. Resolve the
    // canonical parent (already created by staging) and final generation name
    // so activation and later verification agree on the exact installed path.
    let launch_root = if let Some(prepared) = &prepared {
        let generation_parent = prepared.version_root.parent().ok_or_else(|| extension_error("validation", "missing MCP generation parent"))?;
        generation_parent.canonicalize().map_err(|e| io_error("validation", e))?.join(&plugin_id)
    } else { package.root.clone() };
    let mut desired_mcp = mcp_configurations_at(package, &launch_root, false)?;
    check_mcp_id_ownership(&desired_mcp, &mcp::all_server_configs(paths), &plugin_id)?;
    let (enabled, integration_changed) = registration_activation(previous_record.as_ref(), &package.digest, integrated, &mut desired_mcp, &previous_mcp);
    let mcp_changed = update && (integration_changed || mcp_definitions_changed(&desired_mcp, &previous_mcp));
    let mut diagnostics = plugin_diagnostics(package, update, mcp_changed, !desired_mcp.is_empty());
    if integrated { diagnostics.push("Integrated from the existing local folder. Code Dweller does not copy or uninstall its files. Review external changes before enabling.".into()); }
    let next_record = PluginRecord {
        manifest: package.manifest.clone(),
        source_uri: acquired.source_uri.clone(),
        source_revision: acquired.source_revision.clone(),
        integrated,
        digest: package.digest.clone(),
        enabled,
        diagnostics,
    };

    if let Err(primary) = sync_owned_mcp(app, &plugin_id, &previous_mcp, &desired_mcp).await {
        let failures = restore_owned_mcp(app, &plugin_id, &previous_mcp, &desired_mcp).await;
        return Err(rollback_error(primary, failures));
    }

    let swaps_result = if let Some(prepared) = &prepared { swap_package_generations(prepared, previous_record.as_ref()) }
        else { Ok(PackageSwaps::default()) };
    let swaps = match swaps_result {
        Ok(swaps) => swaps,
        Err(primary) => {
            let failures = restore_owned_mcp(app, &plugin_id, &previous_mcp, &desired_mcp).await;
            return Err(rollback_error(primary, failures));
        }
    };
    let (before_commit, mut swaps) = match commit_staged_package(paths, manager, &plugin_id, previous_record.as_ref(), &next_record, swaps, selected_skill_exclusions.as_ref()) {
        Ok(commit) => commit,
        Err(primary) => {
            let failures = restore_owned_mcp(app, &plugin_id, &previous_mcp, &desired_mcp).await;
            return Err(rollback_error(primary, failures));
        }
    };
    let snapshot = match manager.publish(app, paths) {
        Ok(snapshot) => snapshot,
        Err(primary) => {
            let failures = rollback_package_transaction(
                app, paths, manager, &plugin_id, &before_commit, Some(&next_record),
                &previous_mcp, &desired_mcp, Some(&mut swaps), selected_skill_exclusions.is_some(),
            ).await;
            return Err(rollback_error(primary, failures));
        }
    };
    let cleanup_warnings = swaps.commit();
    if !cleanup_warnings.is_empty() {
        let mut snapshot = snapshot;
        if let Some(record) = snapshot.plugins.get_mut(&plugin_id) { record.diagnostics.extend(cleanup_warnings); }
        return Ok(snapshot);
    }
    Ok(snapshot)
}

pub(crate) async fn install(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    manager: &ExtensionRegistry,
    source: &str,
    revision: Option<&str>,
    expected_digest: &str,
    integrated: bool,
) -> CommandResult<RegistrySnapshot> {
    install_or_update(app, paths, manager, source, revision, expected_digest, false, None, integrated).await
}

pub(crate) async fn update(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    manager: &ExtensionRegistry,
    source: &str,
    revision: Option<&str>,
    expected_digest: &str,
) -> CommandResult<RegistrySnapshot> {
    install_or_update(app, paths, manager, source, revision, expected_digest, true, None, false).await
}

#[tauri::command]
pub(crate) async fn extensions_install(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    manager: State<'_, ExtensionRegistry>,
    source: String,
    revision: Option<String>,
    expected_digest: String,
    selected_skills: Option<Vec<String>>,
    integrated: Option<bool>,
) -> CommandResult<RegistrySnapshot> {
    install_or_update(&app, &paths, &manager, &source, revision.as_deref(), &expected_digest, false, selected_skills, integrated.unwrap_or(false)).await
}

#[tauri::command]
pub(crate) async fn extensions_update(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    manager: State<'_, ExtensionRegistry>,
    source: String,
    revision: Option<String>,
    expected_digest: String,
) -> CommandResult<RegistrySnapshot> {
    update(&app, &paths, &manager, &source, revision.as_deref(), &expected_digest).await
}

pub(crate) async fn set_enabled(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    manager: &ExtensionRegistry,
    id: &str,
    enabled: bool,
) -> CommandResult<RegistrySnapshot> {
    let _lifecycle = lifecycle_guard().await;
    let before;
    let previous;
    let attempted;
    let expected;
    before = crate::extension_registry::load_state(paths)?;
    expected = before.plugins.get(id).cloned()
        .ok_or_else(|| extension_error("validation", format!("unknown plugin: {id}")))?;
    if !plugin_packages::valid_plugin_id(id) { return Err(extension_error("validation", "invalid plugin id")); }
    previous = plugin_owned_servers(paths, id);
    if enabled {
        let package_root = extension_registry::package_root(paths, &before, id, &expected)?;
        let package = plugin_packages::validate_package(&package_root)
            .map_err(|e| extension_error("validation", e))?;
        require_valid(&package)?;
        if !extension_registry::package_matches_record(&package, &package_root, &expected) {
            return Err(extension_error("verification", "plugin changed; review the current files before enabling"));
        }
        if !expected.integrated {
            let active = installed_package(&paths.plugins.join(id))?
                .ok_or_else(|| extension_error("verification", "active plugin package is missing"))?;
            if !active.errors.is_empty() || active.digest != expected.digest || !plugin_packages::manifest_matches_record(&active, &expected.manifest) {
                return Err(extension_error("verification", "active package mirror was locally modified"));
            }
        }
        let declared_mcp = mcp_configurations(&package, false)?;
        check_mcp_id_ownership(&declared_mcp, &mcp::all_server_configs(paths), id)?;
        if mcp_definitions_changed(&declared_mcp, &previous) {
            return Err(extension_error("verification", "plugin-owned MCP registrations do not match the installed package"));
        }
    }
    attempted = previous.iter().cloned().map(|mut config| { config.enabled = enabled; config }).collect::<Vec<_>>();

    if let Err(primary) = set_owned_mcp_enabled(app, id, &previous, enabled).await {
        let failures = restore_owned_mcp(app, id, &previous, &attempted).await;
        return Err(rollback_error(primary, failures));
    }

    let next_record = {
        let commit = (|| -> CommandResult<PluginRecord> {
            let _registry = registry_guard(manager)?;
            let mut current = crate::extension_registry::load_state(paths)?;
            if !plugin_record_matches(current.plugins.get(id), Some(&expected)) {
                return Err(extension_error("rollback", "plugin changed during enablement"));
            }
            let mut updated = expected.clone();
            updated.enabled = enabled;
            current.plugins.insert(id.to_string(), updated.clone());
            crate::extension_registry::save_state(paths, &current)?;
            Ok(updated)
        })();
        match commit {
            Ok(record) => record,
            Err(primary) => {
                let failures = restore_owned_mcp(app, id, &previous, &attempted).await;
                return Err(rollback_error(primary, failures));
            }
        }
    };
    let snapshot = match manager.publish(app, paths) {
        Ok(snapshot) => snapshot,
        Err(primary) => {
            let failures = rollback_package_transaction(
                app, paths, manager, id, &before, Some(&next_record),
                &previous, &attempted, None, false,
            ).await;
            return Err(rollback_error(primary, failures));
        }
    };
    Ok(snapshot)
}

#[tauri::command]
pub(crate) async fn extensions_plugin_set_enabled(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    manager: State<'_, ExtensionRegistry>,
    id: String,
    enabled: bool,
) -> CommandResult<RegistrySnapshot> {
    set_enabled(&app, &paths, &manager, &id, enabled).await
}

fn remove_managed_mirror(paths: &CodeDwellerPaths, id: &str, record: &PluginRecord) -> Result<Option<PackageSwap>, String> {
    if record.integrated { Ok(None) }
    else { PackageSwap::remove(&paths.plugins.join(id)) }
}

fn remove_plugin_registration(state: &mut ExtensionState, id: &str) {
    state.plugins.remove(id);
    state.package_generations.remove(id);
    let prefix = format!("{id}:");
    state.disabled_entries.retain(|entry| !entry.starts_with(&prefix));
    state.excluded_skill_entries.retain(|entry| !entry.starts_with(&prefix));
    state.hook_approvals.retain(|key, _| !key.starts_with(&prefix));
    state.always_on.retain(|key, _| !key.starts_with(&prefix));
}

pub(crate) async fn uninstall(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    manager: &ExtensionRegistry,
    id: &str,
) -> CommandResult<RegistrySnapshot> {
    if !plugin_packages::valid_plugin_id(&id) { return Err(extension_error("validation", "invalid plugin id")); }
    let _lifecycle = lifecycle_guard().await;
    let observed = crate::extension_registry::load_state(paths)?;
    let expected = observed.plugins.get(id).cloned()
        .ok_or_else(|| extension_error("validation", format!("unknown plugin: {id}")))?;
    let previous_mcp = plugin_owned_servers(paths, id);
    if let Err(primary) = sync_owned_mcp(app, id, &previous_mcp, &[]).await {
        let failures = restore_owned_mcp(app, id, &previous_mcp, &[]).await;
        return Err(rollback_error(primary, failures));
    }
    let mut swaps = PackageSwaps::default();
    swaps.active = match remove_managed_mirror(paths, id, &expected) {
        Ok(swap) => swap,
        Err(error) => {
            let failures = restore_owned_mcp(app, id, &previous_mcp, &[]).await;
            return Err(rollback_error(extension_error("activation", error), failures));
        }
    };
    let commit_result: CommandResult<(ExtensionState, PackageSwaps)> = (move || {
        let _registry = registry_guard(manager)?;
        let before = crate::extension_registry::load_state(paths)?;
        if !plugin_record_matches(before.plugins.get(id), Some(&expected)) {
            return Err(extension_error("rollback", "plugin changed during uninstall"));
        }
        let mut next = before.clone();
        remove_plugin_registration(&mut next, id);
        crate::extension_registry::save_state(paths, &next)?;
        Ok((before, swaps))
    })();
    let (before, mut swaps) = match commit_result {
        Ok(commit) => commit,
        Err(primary) => {
            let failures = restore_owned_mcp(app, id, &previous_mcp, &[]).await;
            return Err(rollback_error(primary, failures));
        }
    };
    let snapshot = match manager.publish(app, paths) {
        Ok(snapshot) => snapshot,
        Err(primary) => {
            let failures = rollback_package_transaction(
                app, paths, manager, id, &before, None, &previous_mcp, &[], Some(&mut swaps), true,
            ).await;
            return Err(rollback_error(primary, failures));
        }
    };
    let cleanup_warnings = swaps.commit();
    if !cleanup_warnings.is_empty() {
        return Err(extension_error("rollback", format!("plugin was removed, but {}", cleanup_warnings.join("; "))));
    }
    Ok(snapshot)
}

#[tauri::command]
pub(crate) async fn extensions_uninstall(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    manager: State<'_, ExtensionRegistry>,
    id: String,
) -> CommandResult<RegistrySnapshot> {
    uninstall(&app, &paths, &manager, &id).await
}

pub(crate) fn verify(
    _app: &AppHandle,
    paths: &CodeDwellerPaths,
    _manager: &ExtensionRegistry,
    id: &str,
) -> CommandResult<ExtensionVerification> {
    if !plugin_packages::valid_plugin_id(id) { return Err(extension_error("validation", "invalid plugin id")); }
    let state = crate::extension_registry::load_state(paths)?;
    let record = state.plugins.get(id).ok_or_else(|| extension_error("validation", format!("unknown plugin: {id}")))?;
    let package_root = extension_registry::package_root(paths, &state, id, record)?;
    let package = match plugin_packages::validate_package(&package_root) {
        Ok(package) => package,
        Err(error) => return Ok(ExtensionVerification {
            id: id.to_string(), verified: false, expected_digest: record.digest.clone(), actual_digest: None,
            source_revision: record.source_revision.clone(), diagnostics: vec![format!("{error:?}")],
        }),
    };
    let mut diagnostics: Vec<String> = package.errors.iter().map(|e| e.message.clone()).collect();
    if package.digest != record.digest { diagnostics.push("installed package digest does not match its pinned record".into()); }
    if !plugin_packages::manifest_matches_record(&package, &record.manifest) { diagnostics.push("installed manifest differs from the registry record".into()); }
    if record.integrated {
        if package.root != package_root { diagnostics.push("integrated source resolves to a different directory".into()); }
    } else {
        match installed_package(&paths.plugins.join(id)) {
            Ok(Some(active)) if active.errors.is_empty() && active.digest == record.digest && plugin_packages::manifest_matches_record(&active, &record.manifest) => {}
            Ok(_) => diagnostics.push("active package mirror is missing or locally modified".into()),
            Err(error) => diagnostics.push(format!("active package mirror could not be verified: {error:?}")),
        }
    }
    match mcp_configurations(&package, false) {
        Ok(declared) => {
            let registered = plugin_owned_servers(paths, id);
            if mcp_definitions_changed(&declared, &registered) {
                diagnostics.push("plugin-owned MCP registrations do not match the installed package".into());
            }
            if let Err(error) = check_mcp_id_ownership(&declared, &mcp::all_server_configs(paths), id) {
                diagnostics.push(format!("{error:?}"));
            }
        }
        Err(error) => diagnostics.push(format!("{error:?}")),
    }
    if record.source_uri.starts_with("https://") && !record.source_revision.as_deref().is_some_and(|revision| {
        (revision.len() == 40 || revision.len() == 64) && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        diagnostics.push("Git provenance is missing a full pinned commit".into());
    }
    Ok(ExtensionVerification {
        id: id.to_string(),
        verified: diagnostics.is_empty(),
        expected_digest: record.digest.clone(),
        actual_digest: Some(package.digest),
        source_revision: record.source_revision.clone(),
        diagnostics,
    })
}

#[tauri::command(async)]
pub(crate) fn extensions_verify(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    manager: State<'_, ExtensionRegistry>,
    id: String,
) -> CommandResult<ExtensionVerification> {
    verify(&app, &paths, &manager, &id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_package_flows_through_existing_inspection_and_owned_mcp_rules() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("codex-package");
        fs::create_dir_all(root.join(".codex-plugin")).unwrap();
        fs::create_dir_all(root.join("skills/codex-help")).unwrap();
        fs::create_dir_all(root.join("commands")).unwrap();
        fs::write(root.join(".codex-plugin/plugin.json"),
            r#"{"name":"codex-helper","version":"1.0.0","skills":"./skills/","commands":"./commands/","mcpServers":"./.mcp.json","apps":"./.app.json"}"#).unwrap();
        fs::write(root.join("skills/codex-help/SKILL.md"),
            "---\nname: codex-help\ndescription: Help with Codex.\n---\n\nHelp.").unwrap();
        fs::write(root.join("commands/review.md"), "---\ndescription: Review\n---\nReview $ARGUMENTS").unwrap();
        fs::write(root.join(".mcp.json"),
            r#"{"mcpServers":{"docs":{"type":"http","url":"https://example.invalid/mcp"}}}"#).unwrap();
        fs::write(root.join(".app.json"), r#"{"apps":{}}"#).unwrap();
        let package = plugin_packages::validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        let source = AcquiredSource {
            source_uri: root.to_string_lossy().into_owned(),
            source_revision: None,
            root: root.clone(),
            _temporary_checkout: None,
        };
        let inspection = package_inspection(&source, &package).unwrap();
        assert!(inspection.errors.is_empty(), "{:?}", inspection.errors);
        assert_eq!(inspection.skills, ["codex-help"]);
        assert_eq!(inspection.commands, ["commands/review.md"]);
        assert_eq!(inspection.mcp_servers.len(), 1);
        assert!(!inspection.mcp_servers[0].enabled_by_default);
        assert!(inspection.requires_authorization);
        assert!(inspection.diagnostics.iter().any(|d| d.contains("not imported or granted access")));

        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        let staged = paths.plugins.join("codex-helper");
        plugin_packages::stage_package(&package, &staged).unwrap();
        let mut state = ExtensionState::default();
        state.plugins.insert("codex-helper".into(), PluginRecord {
            manifest: package.manifest.clone(), source_uri: source.source_uri,
            integrated: false, source_revision: None, digest: package.digest, enabled: true, diagnostics: Vec::new(),
        });
        extension_registry::save_state(&paths, &state).unwrap();
        let snapshot = ExtensionRegistry::default().snapshot(&paths).unwrap();
        assert!(snapshot.entries.iter().any(|entry| entry.id == "codex-helper:codex-help" && entry.enabled));
    }

    #[test]
    fn claude_inline_mcp_uses_installed_generation_and_preserves_approval() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("source with spaces");
        fs::create_dir_all(root.join(".claude-plugin")).unwrap();
        fs::create_dir_all(root.join("skills/reverse-engineer-anything")).unwrap();
        fs::create_dir_all(root.join("scripts")).unwrap();
        fs::write(root.join(".claude-plugin/plugin.json"), r#"{"name":"rea","version":"7.0.0","skills":"./skills","mcpServers":{"rea":{"command":"node","args":["${CLAUDE_PLUGIN_ROOT}/scripts/plugin-mcp-launcher.mjs","7.0.0"]}}}"#).unwrap();
        fs::write(root.join("skills/reverse-engineer-anything/SKILL.md"), "---\nname: reverse-engineer-anything\ndescription: Example skill\n---\nInstructions.").unwrap();
        fs::create_dir_all(root.join("node_modules/runtime-dependency")).unwrap();
        fs::write(root.join("node_modules/runtime-dependency/package.json"), r#"{"name":"runtime-dependency","type":"module","exports":"./index.js"}"#).unwrap();
        fs::write(root.join("node_modules/runtime-dependency/index.js"), "export const runtime = true;").unwrap();
        fs::write(root.join("scripts/plugin-mcp-launcher.mjs"), "import { runtime } from 'runtime-dependency';").unwrap();
        let package = plugin_packages::validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        assert_eq!(package.manifest.skills.as_deref(), Some("skills"));
        assert_eq!(package.manifest.mcp_servers.as_deref(), Some(".claude-plugin/plugin.json"));
        let source = AcquiredSource { source_uri: root.to_string_lossy().into_owned(), source_revision: None, root: root.clone(), _temporary_checkout: None };
        let inspection = package_inspection(&source, &package).unwrap();
        assert!(inspection.errors.is_empty(), "{:?}", inspection.errors);
        assert_eq!(inspection.skills, ["reverse-engineer-anything"]);
        assert_eq!(inspection.mcp_servers.len(), 1);
        assert!(!inspection.mcp_servers[0].enabled_by_default);
        assert!(inspection.requires_authorization);
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data with spaces"));
        let prepared = stage_package_pair(&package, &paths, "rea").unwrap();
        let launch_root = prepared.version_root.parent().unwrap().canonicalize().unwrap().join("rea");
        let declared = mcp_configurations_at(&prepared.package, &launch_root, false).unwrap();
        assert_eq!(declared[0].args[0], launch_root.join("scripts/plugin-mcp-launcher.mjs").to_string_lossy());
        assert_eq!(declared[0].args[1], "7.0.0");
        assert_eq!(declared[0].owner_plugin_id.as_deref(), Some("rea"));
        assert!(!declared[0].enabled);
        let mut swaps = swap_package_generations(&prepared, None).unwrap();
        let installed = plugin_packages::validate_package(&prepared.version_root).unwrap();
        let registered = mcp_configurations(&installed, false).unwrap();
        assert!(!mcp_definitions_changed(&registered, &declared));
        assert!(Path::new(&declared[0].args[0]).is_file());
        for target in [&prepared.version_root, &prepared.active_root] {
            assert_eq!(fs::read_to_string(target.join("node_modules/runtime-dependency/index.js")).unwrap(), "export const runtime = true;");
        }
        assert!(installed.files.iter().any(|file| file.path == "node_modules/runtime-dependency/index.js"));
        fs::write(prepared.version_root.join("node_modules/runtime-dependency/index.js"), "export const runtime = false;").unwrap();
        assert_ne!(plugin_packages::validate_package(&prepared.version_root).unwrap().digest, installed.digest);
        assert!(resolve_mcp_package_value(&installed, &launch_root, "${CLAUDE_PLUGIN_ROOT}/../escape").is_err());
        assert!(resolve_mcp_package_value(&installed, &launch_root, "${CLAUDE_PLUGIN_ROOT}/missing.mjs").is_err());
        swaps.commit();
    }

    #[test]
    fn selective_skill_install_rejects_unknown_duplicate_and_cross_plugin_ids() {
        let available = vec!["alpha".to_string(), "beta".to_string(), "gamma".to_string()];
        let excluded = excluded_skills_for_selection("my-plugin", &available, &["alpha".to_string(), "gamma".to_string()]).unwrap();
        assert_eq!(excluded, std::collections::BTreeSet::from(["my-plugin:beta".to_string()]));
        assert!(excluded_skills_for_selection("my-plugin", &available, &["alpha".into(), "alpha".into()]).is_err());
        assert!(excluded_skills_for_selection("my-plugin", &available, &["other-plugin:alpha".into()]).is_err());
        assert!(excluded_skills_for_selection("my-plugin", &available, &["not-in-package".into()]).is_err());
        assert!(excluded_skills_for_selection("my-plugin", &available, &available).unwrap().is_empty());
    }

    #[test]
    fn selective_install_keeps_package_digest_but_registers_only_chosen_skill() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        let source_root = temp.path().join("source-plugin");
        let package = write_plugin_package(&source_root, "1.0.0", "Supporting reference");
        let prepared = stage_package_pair(&package, &paths, "example-plugin").unwrap();
        let record = PluginRecord {
            manifest: prepared.package.manifest.clone(),
            source_uri: "local".into(), integrated: false, source_revision: None,
            digest: prepared.package.digest.clone(), enabled: true, diagnostics: vec![],
        };
        let mut exclusions = std::collections::BTreeSet::new();
        exclusions.insert("example-plugin:demo".to_owned());
        let registry = ExtensionRegistry::default();
        let swapped = swap_package_generations(&prepared, None).unwrap();
        let (_, mut swaps) = commit_staged_package(
            &paths, &registry, "example-plugin", None, &record, swapped, Some(&exclusions),
        ).unwrap();
        assert!(swaps.commit().is_empty());
        let installed = registry.snapshot(&paths).unwrap();
        assert!(installed.excluded_skill_entries.contains("example-plugin:demo"));
        assert!(!installed.entries.iter().any(|entry| entry.id == "example-plugin:demo"));
        assert_eq!(installed.plugins["example-plugin"].digest, package.digest);
        registry.set_plugin_skill_included(&paths, "example-plugin:demo", true).unwrap();
        assert!(registry.snapshot(&paths).unwrap().entries.iter().any(|entry| entry.id == "example-plugin:demo"));
    }

    #[test]
    fn installed_review_uses_pinned_content_and_refuses_modified_packages() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        let root = paths.plugins.join("example-plugin");
        let package = write_plugin_package(&root, "1.2.0", "Original guide");
        let mut state = ExtensionState::default();
        state.plugins.insert("example-plugin".into(), PluginRecord {
            manifest: package.manifest.clone(),
            source_uri: "https://github.com/example/plugin".into(),
            integrated: false, source_revision: Some("f".repeat(40)),
            digest: package.digest.clone(),
            enabled: false,
            diagnostics: vec![],
        });
        extension_registry::save_state(&paths, &state).unwrap();
        let inspection = inspect_installed(&paths, "example-plugin").unwrap();
        assert_eq!(inspection.source_revision, Some("f".repeat(40)));
        assert_eq!(inspection.digest, package.digest);
        assert_eq!(inspection.skills, ["demo"]);
        fs::write(root.join("skills/demo/SKILL.md"), "modified without review").unwrap();
        assert!(inspect_installed(&paths, "example-plugin").is_err(),
            "locally modified installed content must not be approved for activation");
    }

    #[test]
    #[ignore = "Run with CODE_DWELLER_EXTERNAL_PLUGIN_FIXTURE pointing to a separately downloaded plugin repository"]
    fn external_plugin_fixture_inspection_and_staging() {
        let root = PathBuf::from(std::env::var("CODE_DWELLER_EXTERNAL_PLUGIN_FIXTURE")
            .expect("CODE_DWELLER_EXTERNAL_PLUGIN_FIXTURE must be set"));
        let source = AcquiredSource {
            source_uri: root.to_string_lossy().into_owned(),
            source_revision: None,
            root: root.clone(),
            _temporary_checkout: None,
        };
        let package = plugin_packages::validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        let inspection = package_inspection(&source, &package).unwrap();
        assert!(inspection.errors.is_empty(), "{:?}", inspection.errors);
        if !package.manifest.skill_paths.is_empty() {
            assert_eq!(inspection.skills.len(), package.manifest.skill_paths.len());
        }
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        if std::env::var_os("CODE_DWELLER_EXTERNAL_PLUGIN_INTEGRATION").is_some() {
            let id = package.manifest.id.as_str();
            let manager = ExtensionRegistry::default();
            assert!(prepare_package(&package, &paths, id, true).unwrap().is_none());
            let record = PluginRecord { manifest: package.manifest.clone(), source_uri: package.root.to_string_lossy().into_owned(),
                source_revision: None, integrated: true, digest: package.digest.clone(), enabled: false, diagnostics: vec![] };
            let (_, mut swaps) = commit_staged_package(&paths, &manager, id, None, &record, PackageSwaps::default(), None).unwrap();
            assert!(swaps.commit().is_empty());
            let configs = mcp_configurations(&package, false).unwrap();
            assert!(configs.iter().any(|config| config.transport == "stdio"));
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            for config in configs.iter().filter(|config| config.transport == "stdio") {
                let started = std::time::Instant::now();
                let proof = verify_integrated_mcp_proof(&paths, config, true, None).unwrap().unwrap();
                let root = proof.root.clone();
                assert_eq!(root, package.root);
                let verification_time = started.elapsed();
                let (info, count) = runtime.block_on(crate::mcp::probe_stdio_at(config, Some(&root))).unwrap();
                assert!(count > 0, "integrated MCP returned no tools");
                let warm_started = std::time::Instant::now();
                let warm = verify_integrated_mcp_proof(&paths, config, true, Some(proof.clone())).unwrap().unwrap();
                assert!(Arc::ptr_eq(&proof, &warm), "unchanged resident source must reuse its proof");
                eprintln!("Warm verified source lookup: {:?}", warm_started.elapsed());
                eprintln!("Verified integrated MCP: {info}; {count} tools; path {}; verification {:?}; digest {}", root.display(), verification_time, package.digest);
            }
            let mut state = extension_registry::load_state(&paths).unwrap();
            assert!(state.package_generations.is_empty());
            assert!(!paths.plugins.exists(), "integration must not copy a package");
            assert!(remove_managed_mirror(&paths, id, &record).unwrap().is_none());
            remove_plugin_registration(&mut state, id);
            extension_registry::save_state(&paths, &state).unwrap();
            assert!(state.plugins.is_empty());
            assert_eq!(plugin_packages::validate_package(&package.root).unwrap().digest, package.digest, "original package changed");
            return;
        }
        // Explicit opt-in for a real, trusted fixture's stdio handshake. Use
        // the production verified staging copy, not the original checkout.
        if std::env::var_os("CODE_DWELLER_EXTERNAL_PLUGIN_MCP_STARTUP").is_some() {
            let (_staging, _staged, installed) = stage_package_copy(&package, &paths.plugins, &package.manifest.id).unwrap();
            assert_eq!(installed.digest, package.digest);
            let configs = mcp_configurations(&installed, false).unwrap();
            assert!(!configs.is_empty());
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            for config in configs.iter().filter(|config| config.transport == "stdio") {
                let (info, count) = runtime.block_on(crate::mcp::probe_installed_stdio(config)).unwrap();
                assert!(count > 0, "installed MCP returned no tools");
                eprintln!("Verified installed MCP: {info}; {count} tools; digest {}", installed.digest);
            }
            return;
        }
        let prepared = stage_package_pair(&package, &paths, &package.manifest.id).unwrap();
        assert_eq!(prepared.package.digest, package.digest);
        assert_eq!(prepared.package.manifest.skill_paths, package.manifest.skill_paths);
        let installed_root = paths.plugins.join(&package.manifest.id);
        plugin_packages::stage_package(&package, &installed_root).unwrap();
        let mut state = ExtensionState::default();
        state.plugins.insert(package.manifest.id.clone(), PluginRecord {
            manifest: package.manifest.clone(), source_uri: source.source_uri,
            integrated: false, source_revision: None, digest: package.digest,
            enabled: true, diagnostics: Vec::new(),
        });
        extension_registry::save_state(&paths, &state).unwrap();
        let manager = ExtensionRegistry::default();
        let snapshot = manager.snapshot(&paths).unwrap();
        let installed_skills: Vec<_> = snapshot.entries.iter()
            .filter(|entry| entry.owner_plugin_id.as_deref() == Some(package.manifest.id.as_str()) && entry.kind == "skill")
            .collect();
        assert_eq!(installed_skills.len(), inspection.skills.len(), "all inspected skills should be registered");
        assert!(installed_skills.iter().all(|entry| entry.valid && entry.enabled));
    }

    fn write_plugin_package(root: &Path, version: &str, reference: &str) -> ValidatedPackage {
        fs::create_dir_all(root.join(".code-dweller")).unwrap();
        fs::create_dir_all(root.join("skills/demo/references")).unwrap();
        fs::write(
            root.join(".code-dweller/plugin.json"),
            format!(r#"{{"schemaVersion":1,"id":"example-plugin","version":"{version}","skills":"skills"}}"#),
        ).unwrap();
        fs::write(root.join("skills/demo/SKILL.md"), "---\nname: demo\ndescription: Demo skill\n---\nUse the guide.").unwrap();
        fs::write(root.join("skills/demo/references/guide.md"), reference).unwrap();
        let package = plugin_packages::validate_package(root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        package
    }

    #[test]
    fn integration_registers_original_files_rejects_changes_and_unlinks_without_copying() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("existing installation");
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        fs::create_dir_all(&paths.data_root).unwrap();
        write_plugin_package(&source, "1", "original guide");
        fs::write(source.join(".code-dweller/plugin.json"), r#"{"schemaVersion":1,"id":"example-plugin","version":"1","skills":"skills","mcpServers":".mcp.json"}"#).unwrap();
        fs::write(source.join(".mcp.json"), r#"{"mcpServers":{"example":{"command":"node","args":["${CLAUDE_PLUGIN_ROOT}/server.mjs"]}}}"#).unwrap();
        fs::write(source.join("server.mjs"), "import './node_modules/example/index.js';").unwrap();
        fs::create_dir_all(source.join("node_modules/example")).unwrap();
        fs::write(source.join("node_modules/example/index.js"), "export const version = 1;").unwrap();
        let package = plugin_packages::validate_package(&source).unwrap();
        require_valid(&package).unwrap();
        let id = package.manifest.id.as_str();
        assert!(prepare_package(&package, &paths, id, true).unwrap().is_none());
        let manager = ExtensionRegistry::default();
        let mut record = PluginRecord { manifest: package.manifest.clone(), source_uri: package.root.to_string_lossy().into_owned(),
            source_revision: None, integrated: true, digest: package.digest.clone(), enabled: false, diagnostics: vec![] };
        let mut configs = mcp_configurations(&package, false).unwrap();
        assert_eq!(configs[0].args[0], package.root.join("server.mjs").to_string_lossy());
        assert_eq!(registration_activation(None, &record.digest, true, &mut configs, &[]), (false, false));
        let (_, mut swaps) = commit_staged_package(&paths, &manager, id, None, &record, PackageSwaps::default(), None).unwrap();
        assert!(swaps.commit().is_empty());
        let state = extension_registry::load_state(&paths).unwrap();
        assert!(state.package_generations.is_empty());
        assert_eq!(extension_registry::package_root(&paths, &state, id, &record).unwrap(), package.root);
        assert!(!paths.plugins.exists());
        assert_eq!(inspect_installed(&paths, id).unwrap().digest, record.digest);
        assert!(verify_integrated_mcp(&paths, &configs[0], false).is_err());
        assert_eq!(verify_integrated_mcp(&paths, &configs[0], true).unwrap(), Some(package.root.clone()));
        // Explicit activation of the reviewed revision, then an external update.
        record.enabled = true;
        let mut state = state;
        state.plugins.insert(id.into(), record.clone());
        state.hook_approvals.insert(format!("{id}:example"), "approval".into());
        extension_registry::save_state(&paths, &state).unwrap();
        configs[0].enabled = true;
        let proof = verify_integrated_mcp_proof(&paths, &configs[0], false, None).unwrap().unwrap();
        let warm = verify_integrated_mcp_proof(&paths, &configs[0], false, Some(proof.clone())).unwrap().unwrap();
        assert!(Arc::ptr_eq(&proof, &warm), "unchanged source must reuse its proof");
        let snapshot = manager.snapshot(&paths).unwrap();
        assert!(snapshot.entries.iter().any(|entry| entry.owner_plugin_id.as_deref() == Some(id) && entry.valid && entry.enabled && Path::new(&entry.package_path).starts_with(&package.root)));
        fs::write(source.join("node_modules/example/index.js"), "export const version = 2;").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !proof.invalidated() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(proof.invalidated(), "dependency edit must invalidate resident verification");
        assert!(inspect_installed(&paths, id).is_err());
        assert!(verify_integrated_mcp_proof(&paths, &configs[0], false, Some(proof)).is_err());
        let changed = manager.snapshot(&paths).unwrap();
        assert!(changed.integration_issues.contains_key(id));
        assert!(!changed.entries.iter().any(|entry| entry.owner_plugin_id.as_deref() == Some(id)));
        let updated = plugin_packages::validate_package(&source).unwrap();
        let mut desired = mcp_configurations(&updated, false).unwrap();
        assert_eq!(registration_activation(Some(&record), &updated.digest, true, &mut desired, &configs), (false, true));
        assert!(!desired[0].enabled);
        let next = PluginRecord { digest: updated.digest.clone(), enabled: false, ..record.clone() };
        let (_, mut swaps) = commit_staged_package(&paths, &manager, id, Some(&record), &next, PackageSwaps::default(), None).unwrap();
        assert!(swaps.commit().is_empty());
        let mut state = extension_registry::load_state(&paths).unwrap();
        assert!(state.hook_approvals.is_empty());
        assert!(manager.snapshot(&paths).unwrap().integration_issues.is_empty());
        assert!(remove_managed_mirror(&paths, id, &next).unwrap().is_none());
        remove_plugin_registration(&mut state, id);
        extension_registry::save_state(&paths, &state).unwrap();
        assert!(!manager.snapshot(&paths).unwrap().plugins.contains_key(id));
        assert_eq!(plugin_packages::validate_package(&source).unwrap().digest, updated.digest);
        assert!(!paths.plugins.exists());
    }

    #[test]
    fn accepts_only_safe_https_git_sources() {
        assert_eq!(
            canonical_git_uri("https://github.com/example/plugin.git").unwrap(),
            "https://github.com/example/plugin.git"
        );
        assert!(canonical_git_uri("git://github.com/example/plugin.git").is_err());
        assert!(canonical_git_uri("https://user:secret@github.com/example/plugin.git").is_err());
        assert!(canonical_git_uri("https://github.com/example/plugin.git?token=secret").is_err());
    }

    #[test]
    fn namespaced_mcp_ids_are_bounded_valid_and_distinct() {
        let first = plugin_mcp_id("example-plugin", "Search server");
        let second = plugin_mcp_id("example-plugin", "Files server");
        assert!(first.len() <= 64);
        assert!(first.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
        assert_ne!(first, second);
    }

    #[test]
    fn package_digest_change_revokes_every_plugin_hook_approval() {
        let mut state = ExtensionState::default();
        state.hook_approvals.insert("plugin:unchanged-declaration".into(), "approved".into());
        state.hook_approvals.insert("plugin:changed-declaration".into(), "approved".into());
        state.hook_approvals.insert("other:hook".into(), "bbb".into());

        revoke_hook_approvals_on_digest_change(&mut state, "plugin", Some("old-package"), "new-package");

        assert!(!state.hook_approvals.contains_key("plugin:unchanged-declaration"));
        assert!(!state.hook_approvals.contains_key("plugin:changed-declaration"));
        assert_eq!(state.hook_approvals.get("other:hook").map(String::as_str), Some("bbb"));
        state.hook_approvals.insert("plugin:unchanged-declaration".into(), "approved".into());
        revoke_hook_approvals_on_digest_change(&mut state, "plugin", Some("new-package"), "new-package");
        assert!(state.hook_approvals.contains_key("plugin:unchanged-declaration"));
    }

    #[test]
    fn expected_digest_must_match_a_sha256_inspection() {
        let digest = "a".repeat(64);
        assert!(validate_expected_digest(&digest, &digest.to_ascii_uppercase()).is_ok());
        assert!(validate_expected_digest(&"b".repeat(64), &digest).is_err());
        assert!(validate_expected_digest("short", &digest).is_err());
    }

    #[test]
    fn package_inspection_redacts_secret_arguments() {
        let args = vec!["--api-key".into(), "do-not-show".into(), "--mode=stdio".into()];
        assert_eq!(inspect_args(&args), vec!["--api-key", "[REDACTED]", "--mode=stdio"]);
    }

    #[test]
    fn accepts_standalone_skill_and_mcp_file_pointer_packages() {
        let temp = tempfile::tempdir().unwrap();
        let skill = temp.path().join("checkout");
        fs::create_dir_all(&skill).unwrap();
        fs::write(skill.join("SKILL.md"), "---\nname: standalone\ndescription: Imported skill\n---\nInstructions.").unwrap();
        let package = plugin_packages::validate_package(&skill).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        let id = package_identity(&package).unwrap();
        assert_eq!(id, "standalone");
        let (_staging_guard, staged, copied) = stage_package_copy(&package, &temp.path().join("stage"), &id).unwrap();
        assert_eq!(copied.manifest.id, id, "staging/Git checkout basenames must not replace skill identity");
        assert_eq!(copied.digest, package.digest);
        assert!(staged.join("SKILL.md").is_file());

        let mcp = temp.path().join("mcp-plugin");
        fs::create_dir_all(mcp.join(".code-dweller")).unwrap();
        fs::write(
            mcp.join(".code-dweller/plugin.json"),
            r#"{"schemaVersion":1,"id":"mcp-plugin","version":"1","mcpServers":".mcp.json"}"#,
        ).unwrap();
        fs::write(
            mcp.join(".mcp.json"),
            r#"{"servers":[{"id":"local","transport":"stdio","command":"approved-server","args":[]}] }"#,
        ).unwrap();
        let package = plugin_packages::validate_package(&mcp).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        let servers = mcp_configurations(&package, false).unwrap();
        assert_eq!(servers.len(), 1);
        assert!(!servers[0].enabled);
        assert_eq!(servers[0].owner_plugin_id.as_deref(), Some("mcp-plugin"));
    }

    #[test]
    fn committed_generations_keep_inflight_support_paths_and_rollback_state() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        let old_source = temp.path().join("old-source");
        let old_package = write_plugin_package(&old_source, "1.0.0", "old reference");
        let plugin_id = "example-plugin";
        let old_prepared = stage_package_pair(&old_package, &paths, plugin_id).unwrap();
        let old_record = PluginRecord {
            manifest: old_prepared.package.manifest.clone(),
            source_uri: old_source.to_string_lossy().into_owned(),
            integrated: false, source_revision: None,
            digest: old_prepared.package.digest.clone(),
            enabled: true,
            diagnostics: Vec::new(),
        };
        let registry = ExtensionRegistry::default();
        let initial_swaps = swap_package_generations(&old_prepared, None).unwrap();
        let (_, mut initial_swaps) = commit_staged_package(
            &paths, &registry, plugin_id, None, &old_record, initial_swaps, None,
        ).unwrap();
        assert!(initial_swaps.commit().is_empty());
        let old_snapshot = registry.snapshot(&paths).unwrap();
        let old_entry = old_snapshot.entries.iter().find(|entry| entry.id == "example-plugin:demo").unwrap();
        let old_support = old_entry.supporting_files[0].clone();
        assert!(old_support.contains(".versions"));
        assert_eq!(fs::read_to_string(&old_support).unwrap(), "old reference");

        let new_source = temp.path().join("new-source");
        let new_package = write_plugin_package(&new_source, "2.0.0", "new reference");
        let failed_prepared = stage_package_pair(&new_package, &paths, plugin_id).unwrap();
        let mut failed_swaps = swap_package_generations(&failed_prepared, Some(&old_record)).unwrap();
        let still_old = registry.snapshot(&paths).unwrap();
        let still_old_entry = still_old.entries.iter().find(|entry| entry.id == "example-plugin:demo").unwrap();
        assert_eq!(still_old_entry.supporting_files[0], old_support);
        assert_eq!(fs::read_to_string(&still_old_entry.supporting_files[0]).unwrap(), "old reference");
        assert!(failed_swaps.rollback().is_empty());
        assert_eq!(fs::read_to_string(paths.plugins.join(plugin_id).join("skills/demo/references/guide.md")).unwrap(), "old reference");

        let new_prepared = stage_package_pair(&new_package, &paths, plugin_id).unwrap();
        let new_record = PluginRecord {
            manifest: new_prepared.package.manifest.clone(),
            source_uri: new_source.to_string_lossy().into_owned(),
            integrated: false, source_revision: None,
            digest: new_prepared.package.digest.clone(),
            enabled: true,
            diagnostics: Vec::new(),
        };
        let new_swaps = swap_package_generations(&new_prepared, Some(&old_record)).unwrap();
        let (before_commit, mut new_swaps) = commit_staged_package(
            &paths, &registry, plugin_id, Some(&old_record), &new_record, new_swaps, None,
        ).unwrap();
        let new_snapshot = registry.snapshot(&paths).unwrap();
        let new_entry = new_snapshot.entries.iter().find(|entry| entry.id == "example-plugin:demo").unwrap();
        assert_ne!(new_entry.supporting_files[0], old_support);
        assert_eq!(fs::read_to_string(&old_support).unwrap(), "old reference");
        assert_eq!(fs::read_to_string(&new_entry.supporting_files[0]).unwrap(), "new reference");

        assert!(new_swaps.rollback_after_publish().is_empty());
        assert_eq!(fs::read_to_string(&new_entry.supporting_files[0]).unwrap(), "new reference");
        restore_plugin_state(&paths, &registry, plugin_id, &before_commit, Some(&new_record), false).unwrap();
        let rolled_back = registry.snapshot(&paths).unwrap();
        assert_eq!(rolled_back.plugins[plugin_id].digest, old_record.digest);
        assert_eq!(fs::read_to_string(&old_support).unwrap(), "old reference");
    }

    #[test]
    fn update_refuses_local_package_edits_without_overwriting_them() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        let source = temp.path().join("source");
        let package = write_plugin_package(&source, "1.0.0", "approved reference");
        let prepared = stage_package_pair(&package, &paths, "example-plugin").unwrap();
        let record = PluginRecord {
            manifest: prepared.package.manifest.clone(),
            source_uri: source.to_string_lossy().into_owned(),
            integrated: false, source_revision: None,
            digest: prepared.package.digest.clone(),
            enabled: true,
            diagnostics: Vec::new(),
        };
        let registry = ExtensionRegistry::default();
        let swaps = swap_package_generations(&prepared, None).unwrap();
        let (_, mut swaps) = commit_staged_package(&paths, &registry, "example-plugin", None, &record, swaps, None).unwrap();
        assert!(swaps.commit().is_empty());
        let local_file = paths.plugins.join("example-plugin/skills/demo/references/guide.md");
        fs::write(&local_file, "user edit").unwrap();
        let next_source = temp.path().join("next-source");
        let next = write_plugin_package(&next_source, "2.0.0", "new upstream reference");
        let prepared_next = stage_package_pair(&next, &paths, "example-plugin").unwrap();

        assert!(swap_package_generations(&prepared_next, Some(&record)).is_err());
        assert_eq!(fs::read_to_string(local_file).unwrap(), "user edit");
    }

    #[test]
    fn foreign_import_can_upgrade_discovered_skill_without_relaxing_integrity() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        let source = temp.path().join("foreign");
        fs::create_dir_all(source.join(".claude-plugin")).unwrap();
        fs::create_dir_all(source.join("skills/demo")).unwrap();
        fs::write(source.join(".claude-plugin/plugin.json"), r#"{"name":"foreign","version":"1"}"#).unwrap();
        fs::write(source.join("skills/demo/SKILL.md"), "---\nname: demo\ndescription: Demo\n---\nUse it.").unwrap();
        let package = plugin_packages::validate_package(&source).unwrap();
        assert!(package.errors.is_empty());
        assert_eq!(package.manifest.skills.as_deref(), Some("skills"));
        let prepared = stage_package_pair(&package, &paths, "foreign").unwrap();
        let mut old_manifest = package.manifest.clone();
        old_manifest.skills = None;
        let old_record = PluginRecord {
            manifest: old_manifest.clone(), source_uri: "foreign".into(),
            integrated: false, source_revision: None, digest: package.digest.clone(), enabled: false,
            diagnostics: vec![],
        };
        let swaps = swap_package_generations(&prepared, None).unwrap();
        let (_, mut swaps) = commit_staged_package(
            &paths, &ExtensionRegistry::default(), "foreign", None, &old_record, swaps, None,
        ).unwrap();
        assert!(swaps.commit().is_empty());
        let installed = installed_package(&prepared.active_root).unwrap().unwrap();
        assert_eq!(installed.digest, old_record.digest);
        assert!(plugin_packages::manifest_matches_record(&installed, &old_manifest));
        assert!(swap_package_generations(&prepared, Some(&old_record)).is_ok());

        let mut wrong_manifest = old_manifest.clone();
        wrong_manifest.description = "modified metadata".into();
        assert!(!plugin_packages::manifest_matches_record(&installed, &wrong_manifest));
        fs::write(prepared.active_root.join("skills/demo/SKILL.md"), "changed locally").unwrap();
        assert!(swap_package_generations(&prepared, Some(&old_record)).is_err());

        let native = temp.path().join("native");
        let native_package = write_plugin_package(&native, "1", "original");
        let mut missing_skills = native_package.manifest.clone();
        missing_skills.skills = None;
        assert!(!plugin_packages::manifest_matches_record(&native_package, &missing_skills));
    }
}
