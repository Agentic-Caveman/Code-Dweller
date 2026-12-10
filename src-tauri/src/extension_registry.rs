use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    plugin_packages::PluginManifest,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::{BTreeMap, BTreeSet}, fs, io::Write, path::{Path, PathBuf}, sync::Mutex};
use tauri::{AppHandle, Emitter, Manager, State};

fn error(message: impl Into<String>) -> CommandError {
    CommandError::ExtensionFailed(message.into())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PluginRecord {
    pub manifest: PluginManifest,
    pub source_uri: String,
    pub source_revision: Option<String>,
    /// Local integration references an external, user-owned directory.
    /// Older records are managed copies.
    #[serde(default)]
    pub integrated: bool,
    pub digest: String,
    pub enabled: bool,
    #[serde(default)]
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExtensionState {
    pub registry_revision: u64,
    #[serde(default)]
    pub plugins: BTreeMap<String, PluginRecord>,
    #[serde(default)]
    pub disabled_entries: BTreeSet<String>,
    /// Skill contributions removed from the active registry, without
    /// mutating or invalidating their immutable third-party package.
    #[serde(default)]
    pub excluded_skill_entries: BTreeSet<String>,
    #[serde(default)]
    pub hook_approvals: BTreeMap<String, String>,
    #[serde(default)]
    pub always_on: BTreeMap<String, bool>,
    /// Digest-keyed immutable package generation; missing means a legacy install under `plugins/<id>`.
    #[serde(default)]
    pub package_generations: BTreeMap<String, String>,
    #[serde(default)]
    fingerprint: String,
}

pub(crate) fn versioned_package_root(paths: &CodeDwellerPaths, id: &str, digest: &str) -> CommandResult<PathBuf> {
    if !crate::plugin_packages::valid_plugin_id(id)
        || digest.len() != 64
        || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(error("invalid plugin package generation"));
    }
    Ok(paths.plugins.join(".versions").join(id).join(digest).join(id))
}

pub(crate) fn package_root(paths: &CodeDwellerPaths, state: &ExtensionState, id: &str, record: &PluginRecord) -> CommandResult<PathBuf> {
    if !crate::plugin_packages::valid_plugin_id(id) {
        return Err(error("invalid plugin id in registry"));
    }
    if record.integrated {
        let root = PathBuf::from(&record.source_uri);
        if !root.is_absolute() || record.source_revision.is_some() || state.package_generations.contains_key(id) {
            return Err(error(format!("invalid local integration record for {id}")));
        }
        return Ok(root);
    }
    match state.package_generations.get(id) {
        None => Ok(paths.plugins.join(id)),
        Some(generation) if generation == &record.digest => versioned_package_root(paths, id, generation),
        Some(_) => Err(error(format!("plugin {id} has an inconsistent package generation"))),
    }
}

/// Check the exact reviewed location as well as the content. A moved or
/// retargeted external directory is not implicitly approved.
pub(crate) fn package_matches_record(package: &crate::plugin_packages::ValidatedPackage, root: &Path, record: &PluginRecord) -> bool {
    (!record.integrated || package.root == root)
        && package.errors.is_empty() && package.digest == record.digest
        && crate::plugin_packages::manifest_matches_record(package, &record.manifest)
}

pub(crate) fn load_state(paths: &CodeDwellerPaths) -> CommandResult<ExtensionState> {
    match fs::read(paths.config.join("extensions.json")) {
        Ok(raw) => serde_json::from_slice(&raw).map_err(|e| error(format!("registry state is invalid: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ExtensionState::default()),
        Err(e) => Err(error(format!("read registry: {e}"))),
    }
}

pub(crate) fn save_state(paths: &CodeDwellerPaths, state: &ExtensionState) -> CommandResult<()> {
    fs::create_dir_all(&paths.config).map_err(|e| error(e.to_string()))?;
    let mut file = tempfile::NamedTempFile::new_in(&paths.config).map_err(|e| error(e.to_string()))?;
    let raw = serde_json::to_vec_pretty(state).map_err(|e| error(e.to_string()))?;
    file.write_all(&raw).and_then(|_| file.as_file().sync_all()).map_err(|e| error(e.to_string()))?;
    file.persist(paths.config.join("extensions.json")).map_err(|e| error(e.to_string()))?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RegistryEntry {
    pub id: String,
    pub kind: String,
    pub namespace: String,
    pub origin: String,
    pub owner_plugin_id: Option<String>,
    pub source_uri: Option<String>,
    pub source_revision: Option<String>,
    pub package_path: String,
    pub version: Option<String>,
    pub enabled: bool,
    pub valid: bool,
    pub diagnostics: Vec<String>,
    pub digest: String,
    pub registry_revision: u64,
    pub description: String,
    pub disable_model_invocation: bool,
    pub argument_hint: Option<String>,
    #[serde(skip)]
    content: String,
    #[serde(skip)]
    pub(crate) supporting_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RegistrySnapshot {
    pub registry_revision: u64,
    pub entries: Vec<RegistryEntry>,
    pub plugins: BTreeMap<String, PluginRecord>,
    pub integration_issues: BTreeMap<String, String>,
    pub excluded_skill_entries: BTreeSet<String>,
    pub always_on: BTreeMap<String, bool>,
}

#[derive(Default)]
pub(crate) struct ExtensionRegistry {
    pub(crate) gate: Mutex<()>,
    invocations: Mutex<BTreeSet<(String, String)>>,
    watcher: Mutex<Option<notify_debouncer_mini::Debouncer<notify_debouncer_mini::notify::RecommendedWatcher>>>,
}

pub(crate) fn start(app: &AppHandle) -> CommandResult<()> {
    use notify_debouncer_mini::{new_debouncer, notify::RecursiveMode};
    let paths = app.state::<CodeDwellerPaths>();
    let registry = app.state::<ExtensionRegistry>();
    migrate_legacy_package_roots(&paths)?;
    // The renderer requests the initial snapshot as soon as it mounts, and
    // every invocation independently validates the registry. Do not duplicate
    // a full plugin inventory/hash scan on the native setup thread.
    let handle = app.clone();
    let mut watcher = new_debouncer(std::time::Duration::from_millis(300), move |events: notify_debouncer_mini::DebounceEventResult| {
        match events {
            Ok(events) => {
                let paths = handle.state::<CodeDwellerPaths>();
                // The config directory is shared with unrelated, frequently
                // written settings. Only the registry settings affect this
                // snapshot; plugin/skill/command changes still refresh it.
                if !events.iter().any(|event| {
                    !event.path.starts_with(&paths.config)
                        || event.path == paths.config.join("extensions.json")
                }) { return; }
                if let Err(e) = handle.state::<ExtensionRegistry>().publish(&handle, &paths) {
                    eprintln!("[extensions] registry refresh failed: {e:?}");
                }
            }
            Err(e) => eprintln!("[extensions] registry watcher failed: {e:?}"),
        }
    }).map_err(|e| error(format!("create extension watcher: {e}")))?;
    for root in [&paths.skills, &paths.commands, &paths.plugins] {
        fs::create_dir_all(root).map_err(|e| error(e.to_string()))?;
        watcher.watcher().watch(root, RecursiveMode::Recursive).map_err(|e| error(format!("watch {}: {e}", root.display())))?;
    }
    watcher.watcher().watch(&paths.config, RecursiveMode::NonRecursive).map_err(|e| error(format!("watch registry settings: {e}")))?;
    *registry.watcher.lock().map_err(|_| error("watcher lock poisoned"))? = Some(watcher);
    Ok(())
}

fn migrate_legacy_package_roots(paths: &CodeDwellerPaths) -> CommandResult<()> {
    let mut state = load_state(paths)?;
    let legacy: Vec<_> = state.plugins.iter()
        .filter(|(id, record)| !record.integrated && !state.package_generations.contains_key(*id))
        .map(|(id, record)| (id.clone(), record.clone()))
        .collect();
    let mut changed = false;
    for (id, record) in legacy {
        if !crate::plugin_packages::valid_plugin_id(&id) { continue; }
        let package = match crate::plugin_packages::validate_package(&paths.plugins.join(&id)) {
            Ok(package) if package.errors.is_empty() && package.digest == record.digest && crate::plugin_packages::manifest_matches_record(&package, &record.manifest) => package,
            _ => continue,
        };
        let target = versioned_package_root(paths, &id, &record.digest)?;
        match fs::symlink_metadata(&target) {
            Ok(_) => {
                let existing = crate::plugin_packages::validate_package(&target)
                    .map_err(|e| error(format!("validate immutable package {id}: {e}")))?;
                if !existing.errors.is_empty() || existing.digest != record.digest || !crate::plugin_packages::manifest_matches_record(&existing, &record.manifest) {
                    return Err(error(format!("immutable package generation for {id} conflicts with its registry digest")));
                }
            }
            Err(not_found) if not_found.kind() == std::io::ErrorKind::NotFound => {
                let parent = target.parent().ok_or_else(|| error("versioned package path has no parent"))?;
                fs::create_dir_all(parent).map_err(|e| error(e.to_string()))?;
                let staging = tempfile::Builder::new().prefix(".extension-migrate-").tempdir_in(parent)
                    .map_err(|e| error(e.to_string()))?;
                let staged = staging.path().join(&id);
                crate::plugin_packages::stage_package(&package, &staged).map_err(error)?;
                fs::rename(&staged, &target).map_err(|e| error(format!("publish immutable package {id}: {e}")))?;
            }
            Err(error) => return Err(error.into()),
        }
        state.package_generations.insert(id, record.digest);
        changed = true;
    }
    if changed { save_state(paths, &state)?; }
    Ok(())
}

fn digest(raw: &[u8]) -> String { format!("{:x}", Sha256::digest(raw)) }

/// Every ancestor is checked: rejecting only the leaf would permit a linked references directory.
fn safe_file(root: &Path, file: &Path) -> Result<String, String> {
    let relative = file.strip_prefix(root).map_err(|_| "file escapes package")?;
    let mut current = root.to_path_buf();
    if fs::symlink_metadata(root).map_err(|e| e.to_string())?.file_type().is_symlink() {
        return Err("symlinked package is not supported".into());
    }
    for part in relative.components() {
        if !matches!(part, std::path::Component::Normal(_)) { return Err("invalid package path".into()); }
        current.push(part);
        if fs::symlink_metadata(&current).map_err(|e| e.to_string())?.file_type().is_symlink() {
            return Err("symlinked supporting files are not supported".into());
        }
    }
    let meta = fs::metadata(file).map_err(|e| e.to_string())?;
    if !meta.is_file() { return Err("entry must be a regular file".into()); }
    String::from_utf8(crate::plugin_packages::read_package_file(file)?).map_err(|e| e.to_string())
}

fn support_files(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
        if depth > 8 || out.len() >= 128 { return; }
        let Ok(children) = fs::read_dir(dir) else { return };
        let mut children: Vec<_> = children.filter_map(Result::ok).map(|e| e.path()).collect();
        children.sort();
        for path in children {
            if out.len() >= 128 { break; }
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if meta.file_type().is_symlink() { continue; }
            if meta.is_dir() { walk(root, &path, depth + 1, out); }
            else if meta.is_file() && path.strip_prefix(root).is_ok() {
                out.push(path.to_string_lossy().into_owned());
            }
        }
    }
    let mut out = Vec::new();
    for name in ["references", "assets", "scripts"] {
        let dir = root.join(name);
        if fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
            walk(root, &dir, 0, &mut out);
        }
    }
    out
}

fn skill_entry(root: &Path, local_id: &str, origin: &str, plugin: Option<(&str, &PluginRecord)>, enabled: bool) -> RegistryEntry {
    let file = root.join("SKILL.md");
    let read = safe_file(root, &file);
    let content = read.as_ref().cloned().unwrap_or_default();
    let parsed = read.and_then(|raw| crate::skills::package_metadata(&raw))
        .and_then(|m| if m.name == local_id { Ok(m) } else { Err("SKILL.md name must match directory id".into()) });
    let mut diagnostics = Vec::new();
    let (description, disable_model_invocation) = match parsed {
        Ok(m) => (m.description, m.disable_model_invocation),
        Err(e) => { diagnostics.push(e); (String::new(), false) }
    };
    let namespace = plugin.map(|(id, _)| id).unwrap_or(origin).to_string();
    RegistryEntry {
        id: plugin.map(|(id, _)| format!("{id}:{local_id}")).unwrap_or_else(|| local_id.into()),
        kind: "skill".into(), namespace, origin: origin.into(),
        owner_plugin_id: plugin.map(|(id, _)| id.to_string()),
        source_uri: plugin.map(|(_, p)| p.source_uri.clone()),
        source_revision: plugin.and_then(|(_, p)| p.source_revision.clone()),
        package_path: root.to_string_lossy().into_owned(),
        version: plugin.map(|(_, p)| p.manifest.version.clone()),
        enabled, valid: diagnostics.is_empty(), diagnostics, digest: digest(content.as_bytes()),
        registry_revision: 0, description, disable_model_invocation, argument_hint: None,
        content, supporting_files: support_files(root),
    }
}

fn collect_entries(paths: &CodeDwellerPaths, state: &ExtensionState, integration_issues: &mut BTreeMap<String, String>) -> CommandResult<Vec<RegistryEntry>> {
    let mut entries = Vec::new();
    for summary in crate::skills::list_inner(paths)? {
        let origin = match summary.origin {
            crate::skills::SkillOrigin::User => "user",
            crate::skills::SkillOrigin::Generated => "generated",
            crate::skills::SkillOrigin::Builtin => "builtin",
            crate::skills::SkillOrigin::Sandbox => "sandbox",
        };
        let root = PathBuf::from(&summary.path).parent().unwrap().to_path_buf();
        let mut entry = skill_entry(&root, &summary.id, origin, None, origin != "sandbox");
        if summary.shadows_duplicate { entry.diagnostics.push("A lower-priority package shares this name; user > generated > builtin > sandbox".into()); }
        entries.push(entry);
    }
    let mut command_roots = vec![(paths.commands.clone(), None)];
    for (id, plugin) in &state.plugins {
        let root = match package_root(paths, state, id, plugin) {
            Ok(root) => root,
            Err(error) if plugin.integrated => {
                integration_issues.insert(id.clone(), format!("Local integration is unavailable: {error:?}"));
                continue;
            }
            Err(error) => return Err(error),
        };
        let verification = crate::plugin_packages::validate_package(&root);
        let verified = verification.as_ref().is_ok_and(|p| package_matches_record(p, &root, plugin));
        // Do not traverse, read or expose unreviewed external contributions.
        if plugin.integrated && !verified {
            let detail = match verification {
                Ok(_) => "Local plugin files changed. Review local changes before using this plugin again.".to_string(),
                Err(error) => format!("Local plugin folder is unavailable or invalid: {error}"),
            };
            integration_issues.insert(id.clone(), crate::secret_sanitizer::redact_detected(&detail));
            continue;
        }
        let start = entries.len();
        if let Some(pointer) = &plugin.manifest.skills {
            if !plugin.manifest.skill_paths.is_empty() {
                for relative in &plugin.manifest.skill_paths {
                    let Ok(Some(dir)) = crate::plugin_packages::safe_package_path(&root, relative, false) else { continue };
                    let Some(local) = dir.file_name().and_then(|s| s.to_str()) else { continue };
                    if dir.join("SKILL.md").is_file() {
                        entries.push(skill_entry(&dir, local, "plugin", Some((id, plugin)), plugin.enabled));
                    }
                }
            } else {
                let skills_root = root.join(pointer);
                if skills_root.join("SKILL.md").is_file() {
                    entries.push(skill_entry(&skills_root, id, "plugin", Some((id, plugin)), plugin.enabled));
                } else if let Ok(children) = fs::read_dir(&skills_root) {
                    let mut dirs: Vec<_> = children.filter_map(Result::ok).map(|e| e.path()).collect();
                    dirs.sort();
                    for dir in dirs {
                        let Some(local) = dir.file_name().and_then(|s| s.to_str()) else { continue };
                        if matches!(local, ".git" | "node_modules" | ".code-dweller-data") { continue; }
                        if dir.join("SKILL.md").is_file() {
                            entries.push(skill_entry(&dir, local, "plugin", Some((id, plugin)), plugin.enabled));
                        }
                    }
                }
            }
        }
        if !verified {
            for entry in &mut entries[start..] {
                entry.valid = false;
                entry.diagnostics.push("Installed package changed or failed validation; inspect and reinstall".into());
            }
        }
        if let Some(pointer) = &plugin.manifest.commands {
            command_roots.push((root.join(pointer), Some((id, plugin, verified))));
        }
    }
    for (root, plugin) in command_roots {
        let mut commands = Vec::new();
        crate::command_templates::scan_root(&root, &mut commands);
        for command in commands {
            let mut diagnostics: Vec<String> = command.validation_error.into_iter().collect();
            if plugin.is_some_and(|(_, _, verified)| !verified) { diagnostics.push("Installed package changed or failed validation".into()); }
            let content = safe_file(&root, Path::new(&command.path)).unwrap_or_else(|e| { diagnostics.push(e); String::new() });
            entries.push(RegistryEntry {
                id: plugin.map(|(id, _, _)| format!("{id}:{}", command.id)).unwrap_or(command.id),
                kind: "command".into(),
                namespace: plugin.map(|(id, _, _)| id.as_str()).unwrap_or("user").into(),
                origin: if plugin.is_some() { "plugin" } else { "user" }.into(),
                owner_plugin_id: plugin.map(|(id, _, _)| id.clone()),
                source_uri: plugin.map(|(_, p, _)| p.source_uri.clone()),
                source_revision: plugin.and_then(|(_, p, _)| p.source_revision.clone()),
                package_path: command.path,
                version: plugin.map(|(_, p, _)| p.manifest.version.clone()),
                enabled: plugin.map(|(_, p, _)| p.enabled).unwrap_or(true),
                valid: diagnostics.is_empty(), diagnostics, digest: digest(content.as_bytes()),
                registry_revision: 0, description: command.description, disable_model_invocation: false,
                argument_hint: command.argument_hint, content, supporting_files: Vec::new(),
            });
        }
    }
    entries.retain(|entry| entry.kind != "skill" || !state.excluded_skill_entries.contains(&entry.id));
    for entry in &mut entries {
        if state.disabled_entries.contains(&entry.id) { entry.enabled = false; }
    }
    entries.sort_by(|a, b| (&a.kind, &a.id).cmp(&(&b.kind, &b.id)));
    Ok(entries)
}

impl ExtensionRegistry {
    pub(crate) fn snapshot(&self, paths: &CodeDwellerPaths) -> CommandResult<RegistrySnapshot> {
        let _guard = self.gate.lock().map_err(|_| error("registry lock poisoned"))?;
        self.snapshot_locked(paths)
    }

    fn snapshot_locked(&self, paths: &CodeDwellerPaths) -> CommandResult<RegistrySnapshot> {
        let mut state = load_state(paths)?;
        let mut integration_issues = BTreeMap::new();
        let mut entries = collect_entries(paths, &state, &mut integration_issues)?;
        let serialized = serde_json::to_vec(&(&entries, &state.plugins, &integration_issues, &state.excluded_skill_entries, &state.always_on, &state.hook_approvals, &state.package_generations))
            .map_err(|e| error(e.to_string()))?;
        let fingerprint = digest(&serialized);
        if state.fingerprint != fingerprint {
            state.registry_revision = state.registry_revision.checked_add(1).ok_or_else(|| error("registry revision exhausted"))?;
            state.fingerprint = fingerprint;
            save_state(paths, &state)?;
        }
        for entry in &mut entries { entry.registry_revision = state.registry_revision; }
        Ok(RegistrySnapshot { registry_revision: state.registry_revision, entries, plugins: state.plugins, integration_issues, excluded_skill_entries: state.excluded_skill_entries, always_on: state.always_on })
    }

    pub(crate) fn publish(&self, app: &AppHandle, paths: &CodeDwellerPaths) -> CommandResult<RegistrySnapshot> {
        let snapshot = self.snapshot(paths)?;
        app.emit("extensions-changed", &snapshot).map_err(|e| error(format!("publish registry notification: {e}")))?;
        Ok(snapshot)
    }

    pub(crate) fn set_enabled(&self, paths: &CodeDwellerPaths, id: &str, enabled: bool) -> CommandResult<()> {
        let _guard = self.gate.lock().map_err(|_| error("registry lock poisoned"))?;
        let snapshot = self.snapshot_locked(paths)?;
        if !snapshot.entries.iter().any(|e| e.id == id) { return Err(error(format!("unknown extension: {id}"))); }
        let mut state = load_state(paths)?;
        if enabled { state.disabled_entries.remove(id); } else { state.disabled_entries.insert(id.into()); }
        save_state(paths, &state)?;
        self.snapshot_locked(paths)?;
        Ok(())
    }

    pub(crate) fn set_plugin_skill_included(&self, paths: &CodeDwellerPaths, id: &str, included: bool) -> CommandResult<()> {
        let _guard = self.gate.lock().map_err(|_| error("registry lock poisoned"))?;
        let state = load_state(paths)?;
        let (plugin_id, skill_id) = id.split_once(':').ok_or_else(|| error("expected a plugin-owned skill id"))?;
        if !crate::plugin_packages::valid_plugin_id(plugin_id) || skill_id.is_empty() || skill_id.contains(':') {
            return Err(error("invalid plugin skill id"));
        }
        let plugin = state.plugins.get(plugin_id).ok_or_else(|| error("unknown owning plugin"))?;
        let package_path = package_root(paths, &state, plugin_id, plugin)?;
        let validated = crate::plugin_packages::validate_package(&package_path)
            .map_err(error)?;
        if !package_matches_record(&validated, &package_path, plugin) {
            return Err(error("installed plugin content differs from its pinned revision"));
        }
        // Compare against a registry snapshot with the exclusion temporarily
        // absent to prove the exact id belongs to this plugin and is a skill.
        let mut probe = state.clone();
        probe.excluded_skill_entries.remove(id);
        if !collect_entries(paths, &probe, &mut BTreeMap::new())?.iter().any(|entry|
            entry.id == id && entry.kind == "skill" && entry.owner_plugin_id.as_deref() == Some(plugin_id) && entry.valid) {
            return Err(error("skill is not a valid contribution of this installed plugin"));
        }
        let mut next = state;
        if included { next.excluded_skill_entries.remove(id); }
        else { next.excluded_skill_entries.insert(id.to_owned()); }
        save_state(paths, &next)?;
        self.snapshot_locked(paths)?;
        Ok(())
    }

    pub(crate) fn clear_user_skill_setting(&self, paths: &CodeDwellerPaths, id: &str) -> CommandResult<()> {
        let _guard = self.gate.lock().map_err(|_| error("registry lock poisoned"))?;
        let mut state = load_state(paths)?;
        if state.disabled_entries.remove(id) { save_state(paths, &state)?; }
        Ok(())
    }

    pub(crate) fn invoke(&self, paths: &CodeDwellerPaths, input: SkillInvokeInput) -> CommandResult<SkillInvocation> {
        if input.session_id.trim().is_empty() { return Err(error("skill invocation requires a session")); }
        let snapshot = self.snapshot(paths)?;
        let entry = resolve(&snapshot, &input.id, "skill")?;
        if !entry.enabled { return Err(error("skill or owning plugin is disabled")); }
        if !entry.valid { return Err(error(format!("invalid skill: {}", entry.diagnostics.join("; ")))); }
        if entry.disable_model_invocation && !input.explicit { return Err(error("skill requires explicit user selection")); }
        if input.explicit && input.invocation_id.as_deref().is_none_or(str::is_empty) {
            return Err(error("explicit selection requires an invocation ID"));
        }
        if let Some(invocation_id) = &input.invocation_id {
            let mut handled = self.invocations.lock().map_err(|_| error("invocation lock poisoned"))?;
            if handled.len() >= 100_000 { return Err(error("invocation ledger capacity reached")); }
            if !handled.insert((input.session_id.clone(), invocation_id.clone())) {
                return Err(error("invocation already handled"));
            }
        }
        Ok(SkillInvocation { id: entry.id.clone(), registry_revision: snapshot.registry_revision,
            origin: entry.origin.clone(), version: entry.version.clone(), digest: entry.digest.clone(),
            content: entry.content.clone(), args: input.args, supporting_files: entry.supporting_files.clone() })
    }

}

fn resolve<'a>(snapshot: &'a RegistrySnapshot, id: &str, kind: &str) -> CommandResult<&'a RegistryEntry> {
    let exact: Vec<_> = snapshot.entries.iter().filter(|e| e.kind == kind && e.id == id).collect();
    if exact.len() == 1 { return Ok(exact[0]); }
    let matches: Vec<_> = snapshot.entries.iter().filter(|e| e.kind == kind && e.id.rsplit(':').next() == Some(id)).collect();
    match matches.as_slice() {
        [entry] => Ok(entry),
        [] => Err(error(format!("unknown {kind}: {id}"))),
        _ => Err(error(format!("ambiguous {kind}: {id}; use a qualified ID"))),
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SkillInvokeInput {
    pub id: String,
    pub args: Option<String>,
    pub session_id: String,
    pub invocation_id: Option<String>,
    #[serde(default)]
    pub explicit: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SkillInvocation {
    pub id: String,
    pub registry_revision: u64,
    pub origin: String,
    pub version: Option<String>,
    pub digest: String,
    pub content: String,
    pub args: Option<String>,
    pub supporting_files: Vec<String>,
}

#[tauri::command]
pub(crate) async fn extensions_snapshot(app: AppHandle) -> CommandResult<RegistrySnapshot> {
    tauri::async_runtime::spawn_blocking(move || {
        let paths = app.state::<CodeDwellerPaths>();
        app.state::<ExtensionRegistry>().snapshot(&paths)
    }).await.map_err(|e| error(format!("registry snapshot task failed: {e}")))?
}

#[tauri::command(async)]
pub(crate) fn extensions_set_enabled(app: AppHandle, paths: State<'_, CodeDwellerPaths>, registry: State<'_, ExtensionRegistry>, id: String, enabled: bool) -> CommandResult<RegistrySnapshot> {
    registry.set_enabled(&paths, &id, enabled)?;
    registry.publish(&app, &paths)
}

#[tauri::command(async)]
pub(crate) fn extensions_plugin_skill_set_included(app: AppHandle, paths: State<'_, CodeDwellerPaths>, registry: State<'_, ExtensionRegistry>, id: String, included: bool) -> CommandResult<RegistrySnapshot> {
    registry.set_plugin_skill_included(&paths, &id, included)?;
    registry.publish(&app, &paths)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HookReview {
    pub hook: crate::hooks_engine::HookDeclaration,
    pub digest: String,
    pub approved: bool,
}

fn installed_hook_reviews(paths: &CodeDwellerPaths, state: &ExtensionState, id: &str) -> CommandResult<Vec<HookReview>> {
    let record = state.plugins.get(id).ok_or_else(|| error(format!("unknown plugin: {id}")))?;
    let hooks = crate::hooks_engine::verified_plugin_hooks(paths, state, id, record).map_err(error)?;
    Ok(hooks.into_iter().map(|loaded| {
        let digest = loaded.declaration.security_digest();
        let key = format!("{id}:{}", loaded.declaration.id);
        let approved = state.hook_approvals.get(&key).is_some_and(|value| value == &digest);
        HookReview { hook: loaded.declaration, digest, approved }
    }).collect())
}

fn change_hook_approval(
    paths: &CodeDwellerPaths, state: &mut ExtensionState, id: &str,
    hook_id: &str, expected_digest: &str, approved: bool,
) -> CommandResult<()> {
    let reviews = installed_hook_reviews(paths, state, id)?;
    let reviewed = reviews.iter().find(|review| review.hook.id == hook_id)
        .ok_or_else(|| error(format!("hook {id}:{hook_id} is not installed")))?;
    if !reviewed.hook.is_executable() { return Err(error("only executable hooks require approval")); }
    if reviewed.digest != expected_digest {
        return Err(error("hook declaration changed since review; inspect it again"));
    }
    let key = format!("{id}:{hook_id}");
    if approved { state.hook_approvals.insert(key, reviewed.digest.clone()); }
    else { state.hook_approvals.remove(&key); }
    Ok(())
}

#[tauri::command(async)]
pub(crate) fn extensions_review_hooks(
    paths: State<'_, CodeDwellerPaths>, registry: State<'_, ExtensionRegistry>, id: String,
) -> CommandResult<Vec<HookReview>> {
    let _guard = registry.gate.lock().map_err(|_| error("registry lock poisoned"))?;
    installed_hook_reviews(&paths, &load_state(&paths)?, &id)
}

#[tauri::command(async)]
pub(crate) fn extensions_set_hook_approval(
    app: AppHandle, paths: State<'_, CodeDwellerPaths>, registry: State<'_, ExtensionRegistry>,
    id: String, hook_id: String, expected_digest: String, approved: bool,
) -> CommandResult<Vec<HookReview>> {
    {
        let _guard = registry.gate.lock().map_err(|_| error("registry lock poisoned"))?;
        let mut state = load_state(&paths)?;
        change_hook_approval(&paths, &mut state, &id, &hook_id, &expected_digest, approved)?;
        save_state(&paths, &state)?;
    }
    registry.publish(&app, &paths)?;
    installed_hook_reviews(&paths, &load_state(&paths)?, &id)
}

#[tauri::command(async)]
pub(crate) fn extensions_set_always_on(app: AppHandle, paths: State<'_, CodeDwellerPaths>, registry: State<'_, ExtensionRegistry>, id: String, enabled: bool, session_id: Option<String>) -> CommandResult<RegistrySnapshot> {
    {
        let _guard = registry.gate.lock().map_err(|_| error("registry lock poisoned"))?;
        let mut state = load_state(&paths)?;
        let plugin = state.plugins.get(&id).ok_or_else(|| error("unknown plugin"))?;
        let declaration = plugin.manifest.always_on.as_ref().ok_or_else(|| error("plugin does not declare an always-on skill"))?;
        if declaration.scope == "session" && session_id.as_deref().is_none_or(str::is_empty) {
            return Err(error("this always-on declaration requires a session scope"));
        }
        let key = always_on_key(&id, session_id.as_deref())?;
        state.always_on.insert(key, enabled);
        save_state(&paths, &state)?;
    }
    registry.publish(&app, &paths)
}

fn always_on_key(id: &str, session: Option<&str>) -> CommandResult<String> {
    match session {
        Some(session) if session.is_empty() || session.len() > 200 || session.chars().any(char::is_control) => Err(error("invalid session scope")),
        Some(session) => Ok(format!("{id}:always-on:{session}")),
        None => Ok(format!("{id}:always-on")),
    }
}

pub(crate) fn always_on_enabled(state: &ExtensionState, id: &str, session: Option<&str>) -> bool {
    if let Some(value) = session.and_then(|session| state.always_on.get(&format!("{id}:always-on:{session}"))) { return *value; }
    state.always_on.get(&format!("{id}:always-on")).copied().unwrap_or(false)
}

pub(crate) fn always_on_hooks(paths: &CodeDwellerPaths, session: Option<&str>) -> CommandResult<Vec<crate::hooks_engine::LoadedHook>> {
    use crate::hooks_engine::{HookDeclaration, HookEvent, HookOperation, LoadedHook};
    let state = load_state(paths)?;
    let mut hooks = Vec::new();
    for (id, record) in &state.plugins {
        if !record.enabled || !always_on_enabled(&state, id, session) { continue; }
        let Some(declaration) = &record.manifest.always_on else { continue };
        let declared_skill_id = format!("{id}:{}", declaration.skill);
        if state.excluded_skill_entries.contains(&declared_skill_id)
            || state.disabled_entries.contains(&declared_skill_id) { continue; }
        if !crate::plugin_packages::valid_plugin_id(&declaration.skill) { return Err(error("always-on skill ID is invalid")); }
        let root = package_root(paths, &state, id, record)?;
        let package = crate::plugin_packages::validate_package(&root).map_err(error)?;
        if !package_matches_record(&package, &root, record) {
            return Err(error(format!("always-on package {id} changed; inspect it before enabling")));
        }
        let pointer = record.manifest.skills.as_deref().ok_or_else(|| error("always-on skill root is missing"))?;
        let skills_root = root.join(pointer);
        let skill_root = if !record.manifest.skill_paths.is_empty() {
            let relative = record.manifest.skill_paths.iter()
                .find(|relative| Path::new(relative).file_name().and_then(|part| part.to_str()) == Some(declaration.skill.as_str()))
                .ok_or_else(|| error("always-on skill is not declared in the imported skills list"))?;
            crate::plugin_packages::safe_package_path(&root, relative, false)
                .map_err(error)?.ok_or_else(|| error("always-on skill path is missing"))?
        } else if skills_root.join("SKILL.md").is_file() { skills_root } else { skills_root.join(&declaration.skill) };
        let content = safe_file(&root, &skill_root.join("SKILL.md")).map_err(error)?;
        let metadata = crate::skills::package_metadata(&content).map_err(error)?;
        if metadata.name != declaration.skill { return Err(error("always-on skill identity does not match its declaration")); }
        if content.len() > 8 * 1024 { return Err(error("always-on skill exceeds the declarative context limit (8 KiB)")); }
        hooks.push(LoadedHook { plugin_id: id.clone(), package_root: root,
            declaration: HookDeclaration { id: "always-on".into(), event: HookEvent::UserPromptSubmit,
                matcher: None, operation: HookOperation::Inject { content: format!("Third-party skill context ({id}, package digest {}). Existing permission and instruction authority still applies.\n{content}", record.digest) } },
        });
    }
    Ok(hooks)
}

#[tauri::command(async)]
pub(crate) fn extensions_skill_invoke(app: AppHandle, paths: State<'_, CodeDwellerPaths>, registry: State<'_, ExtensionRegistry>, input: SkillInvokeInput) -> CommandResult<SkillInvocation> {
    let session_id = input.session_id.clone();
    let result = registry.invoke(&paths, input)?;
    crate::execution_stream::emit_execution_event(&app, &paths, &crate::execution_stream::ExecutionEvent {
        event_type: crate::execution_stream::ExecutionEventType::SkillInvoked,
        payload: serde_json::json!({"sessionId":session_id,"skillId":result.id,"registryRevision":result.registry_revision,"origin":result.origin,"digest":result.digest}),
    })?;
    Ok(result)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CommandExpansion {
    pub id: String,
    pub expanded: String,
    pub skills: Vec<String>,
    pub registry_revision: u64,
}

#[tauri::command(async)]
pub(crate) fn extensions_expand_command(paths: State<'_, CodeDwellerPaths>, registry: State<'_, ExtensionRegistry>, id: String, args: String) -> CommandResult<CommandExpansion> {
    let snapshot = registry.snapshot(&paths)?;
    let entry = resolve(&snapshot, &id, "command")?;
    if !entry.enabled || !entry.valid { return Err(error("command is disabled or invalid")); }
    let parsed = crate::command_templates::parse_command(&entry.content).map_err(error)?;
    let mut skills = Vec::new();
    if let Some(dependencies) = parsed.skills_hint {
        for id in dependencies.split([',', ' ']).filter(|s| !s.is_empty()) {
            let dependency = resolve(&snapshot, id, "skill")?;
            if !dependency.enabled || !dependency.valid { return Err(error(format!("command dependency {id} is unavailable"))); }
            if !skills.contains(&dependency.id) { skills.push(dependency.id.clone()); }
        }
    }
    let expanded = crate::command_templates::expand_command(&parsed.body, &args).map_err(error)?;
    Ok(CommandExpansion { id: entry.id.clone(), expanded: expanded.expanded, skills, registry_revision: snapshot.registry_revision })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::CodeDwellerPaths;
    use std::fs;

    #[test]
    fn plugin_skill_remove_and_restore_preserves_package_bytes_and_isolation() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(root.path().join("data"));
        let package_root = paths.plugins.join("selectable");
        fs::create_dir_all(package_root.join(".code-dweller")).unwrap();
        for skill in ["alpha", "beta"] {
            let dir = package_root.join("skills").join(skill);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("SKILL.md"),
                format!("---\nname: {skill}\ndescription: Skill {skill}\n---\n\nUse {skill}.")).unwrap();
        }
        fs::write(package_root.join(".code-dweller/plugin.json"),
            r#"{"schemaVersion":1,"id":"selectable","version":"1","skills":"skills"}"#).unwrap();
        let package = crate::plugin_packages::validate_package(&package_root).unwrap();
        assert!(package.errors.is_empty());
        let original_digest = package.digest.clone();
        let mut state = ExtensionState::default();
        state.plugins.insert("selectable".into(), PluginRecord {
            manifest: package.manifest, source_uri: "local".into(),
            integrated: false, source_revision: None, digest: original_digest.clone(),
            enabled: true, diagnostics: vec![],
        });
        save_state(&paths, &state).unwrap();
        let registry = ExtensionRegistry::default();
        assert_eq!(registry.snapshot(&paths).unwrap().entries.iter().filter(|entry| entry.owner_plugin_id.as_deref() == Some("selectable")).count(), 2);
        registry.set_plugin_skill_included(&paths, "selectable:alpha", false).unwrap();
        let snapshot = registry.snapshot(&paths).unwrap();
        assert!(!snapshot.entries.iter().any(|entry| entry.id == "selectable:alpha"));
        assert!(snapshot.entries.iter().any(|entry| entry.id == "selectable:beta"));
        assert!(registry.invoke(&paths, SkillInvokeInput { id: "selectable:alpha".into(),
            args: None, session_id: "session".into(), invocation_id: None, explicit: false }).is_err());
        assert!(registry.set_plugin_skill_included(&paths, "selectable:missing", false).is_err());
        assert_eq!(crate::plugin_packages::validate_package(&package_root).unwrap().digest, original_digest);
        registry.set_plugin_skill_included(&paths, "selectable:alpha", true).unwrap();
        assert!(registry.snapshot(&paths).unwrap().entries.iter().any(|entry| entry.id == "selectable:alpha"));
        registry.set_enabled(&paths, "selectable:alpha", false).unwrap();
        assert!(!registry.snapshot(&paths).unwrap().entries.iter().find(|entry| entry.id == "selectable:alpha").unwrap().enabled);
    }

    #[test]
    fn imported_nested_skill_selection_is_visible_and_invocable() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().to_path_buf());
        let root = paths.plugins.join("nested-import");
        fs::create_dir_all(root.join(".claude-plugin")).unwrap();
        fs::write(root.join(".claude-plugin/plugin.json"),
            r#"{"name":"nested-import","skills":["./skills/engineering/tdd","./skills/productivity/grilling"]}"#).unwrap();
        for (category, id) in [("engineering", "tdd"), ("productivity", "grilling"), ("misc", "excluded")] {
            let dir = root.join(format!("skills/{category}/{id}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("SKILL.md"), format!("---\nname: {id}\ndescription: {id} instructions\n---\n\nDo {id}")).unwrap();
        }
        let validated = crate::plugin_packages::validate_package(&root).unwrap();
        assert!(validated.errors.is_empty(), "{:?}", validated.errors);
        let mut state = ExtensionState::default();
        state.plugins.insert("nested-import".into(), PluginRecord {
            manifest: validated.manifest, source_uri: "local".into(), integrated: false, source_revision: None,
            digest: validated.digest, enabled: true, diagnostics: vec![],
        });
        save_state(&paths, &state).unwrap();
        let registry = ExtensionRegistry::default();
        let snapshot = registry.snapshot(&paths).unwrap();
        let skill_ids: Vec<_> = snapshot.entries.iter().filter(|entry| entry.kind == "skill").map(|entry| entry.id.as_str()).collect();
        assert_eq!(skill_ids, ["nested-import:grilling", "nested-import:tdd"]);
        for id in skill_ids {
            assert!(registry.invoke(&paths, SkillInvokeInput {
                id: id.to_string(), args: None, session_id: "session".into(),
                invocation_id: None, explicit: false,
            }).is_ok(), "{id} should invoke");
        }
    }

    #[test]
    fn hook_approval_is_bound_to_installed_verified_declaration() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().into());
        let root = paths.plugins.join("hook-plugin");
        fs::create_dir_all(root.join(".code-dweller")).unwrap();
        fs::create_dir_all(root.join("hooks")).unwrap();
        fs::write(root.join(".code-dweller/plugin.json"),
            r#"{"schemaVersion":1,"id":"hook-plugin","version":"1.0","hooks":"hooks/hooks.json"}"#).unwrap();
        let hooks = root.join("hooks/hooks.json");
        fs::write(&hooks, r#"{"hooks":[{"id":"audit","event":"PostToolUse","type":"process","command":["audit.exe"],"timeoutMs":1000}]}"#).unwrap();
        let validated = crate::plugin_packages::validate_package(&root).unwrap();
        assert!(validated.errors.is_empty(), "{:?}", validated.errors);
        let mut state = ExtensionState::default();
        state.plugins.insert("hook-plugin".into(), PluginRecord {
            manifest: validated.manifest, digest: validated.digest,
            enabled: true, source_uri: root.to_string_lossy().to_string(),
            integrated: false, source_revision: None, diagnostics: Vec::new(),
        });
        let review = installed_hook_reviews(&paths, &state, "hook-plugin").unwrap();
        assert_eq!(review.len(), 1);
        assert!(!review[0].approved);
        assert!(change_hook_approval(&paths, &mut state, "hook-plugin", "audit", &"a".repeat(64), true).is_err());
        assert!(state.hook_approvals.is_empty());
        change_hook_approval(&paths, &mut state, "hook-plugin", "audit", &review[0].digest, true).unwrap();
        assert!(installed_hook_reviews(&paths, &state, "hook-plugin").unwrap()[0].approved);
        change_hook_approval(&paths, &mut state, "hook-plugin", "audit", &review[0].digest, false).unwrap();
        assert!(state.hook_approvals.is_empty());
        fs::write(&hooks, r#"{"hooks":[{"id":"audit","event":"PostToolUse","type":"process","command":["changed.exe"],"timeoutMs":1000}]}"#).unwrap();
        assert!(change_hook_approval(&paths, &mut state, "hook-plugin", "audit", &review[0].digest, true).is_err());
    }

    #[test]
    fn always_on_is_opt_in_and_session_override_wins() {
        let mut state = ExtensionState::default();
        assert!(!always_on_enabled(&state, "plugin", Some("session")));
        state.always_on.insert(always_on_key("plugin", None).unwrap(), true);
        assert!(always_on_enabled(&state, "plugin", Some("session")));
        state.always_on.insert(always_on_key("plugin", Some("session")).unwrap(), false);
        assert!(!always_on_enabled(&state, "plugin", Some("session")));
        assert!(always_on_enabled(&state, "plugin", Some("another-session")));
        assert!(always_on_key("plugin", Some("")).is_err());
    }

    #[test]
    fn corrupt_state_is_not_replaced_by_empty_registry() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(root.path().into());
        fs::create_dir_all(&paths.config).unwrap();
        fs::write(paths.config.join("extensions.json"), "broken").unwrap();
        assert!(ExtensionRegistry::default().snapshot(&paths).is_err());
        assert_eq!(fs::read_to_string(paths.config.join("extensions.json")).unwrap(), "broken");
    }

    #[test]
    fn supporting_file_read_refuses_traversal_but_accepts_large_entries() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("package")).unwrap();
        fs::write(root.path().join("secret.md"), "secret").unwrap();
        let package = root.path().join("package");
        assert!(safe_file(&package, &package.join("../secret.md")).is_err());
        fs::write(package.join("large.md"), vec![b'x'; 256 * 1024 + 1]).unwrap();
        assert_eq!(safe_file(&package, &package.join("large.md")).unwrap().len(), 256 * 1024 + 1);
    }

    #[test]
    fn command_content_change_advances_revision_without_changing_old_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(root.path().into());
        fs::create_dir_all(&paths.commands).unwrap();
        let file = paths.commands.join("review.md");
        fs::write(&file, "Review the old version").unwrap();
        let registry = ExtensionRegistry::default();
        let old = registry.snapshot(&paths).unwrap();
        fs::write(file, "Review the new version").unwrap();
        let current = registry.snapshot(&paths).unwrap();
        assert!(current.registry_revision > old.registry_revision);
        assert_eq!(old.entries[0].content, "Review the old version");
        assert_eq!(current.entries[0].content, "Review the new version");
        assert_ne!(old.entries[0].digest, current.entries[0].digest);
    }

    #[test]
    fn installed_content_changes_are_rejected_at_invocation() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(root.path().into());
        let package = paths.plugins.join("example-plugin");
        fs::create_dir_all(package.join(".code-dweller")).unwrap();
        fs::create_dir_all(package.join("skills/example")).unwrap();
        fs::write(package.join(".code-dweller/plugin.json"), r#"{"schemaVersion":1,"id":"example-plugin","version":"1.0.0","skills":"skills"}"#).unwrap();
        let file = package.join("skills/example/SKILL.md");
        fs::write(&file, "---\nname: example\ndescription: Plugin example\n---\nOriginal instructions").unwrap();
        let validated = crate::plugin_packages::validate_package(&package).unwrap();
        let mut state = ExtensionState::default();
        state.plugins.insert("example-plugin".into(), PluginRecord { manifest: validated.manifest, source_uri: "local".into(), integrated: false, source_revision: None, digest: validated.digest, enabled: true, diagnostics: vec![] });
        save_state(&paths, &state).unwrap();
        let registry = ExtensionRegistry::default();
        let input = SkillInvokeInput { id: "example-plugin:example".into(), args: None, session_id: "session".into(), invocation_id: None, explicit: false };
        assert!(registry.invoke(&paths, input.clone()).is_ok());
        fs::write(&file, "---\nname: example\ndescription: Plugin example\n---\nUnreviewed instructions").unwrap();
        assert!(registry.invoke(&paths, input).is_err());
    }

    #[test]
    fn revisions_track_content_and_disabled_skills_stay_visible() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(root.path().into());
        let dir = paths.skills.join("example");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), "---\nname: example\ndescription: Example task\n---\nFirst instructions").unwrap();
        let registry = ExtensionRegistry::default();
        let first = registry.snapshot(&paths).unwrap();
        assert_eq!(first.entries.len(), 1);
        assert_eq!(registry.snapshot(&paths).unwrap().registry_revision, first.registry_revision);
        fs::write(dir.join("SKILL.md"), "---\nname: example\ndescription: Example task\n---\nChanged instructions").unwrap();
        let changed = registry.snapshot(&paths).unwrap();
        assert!(changed.registry_revision > first.registry_revision);
        registry.set_enabled(&paths, "example", false).unwrap();
        let disabled = registry.snapshot(&paths).unwrap();
        assert_eq!(disabled.entries.len(), 1);
        assert!(!disabled.entries[0].enabled);
        assert!(registry.invoke(&paths, SkillInvokeInput { id: "example".into(), args: None, session_id: "session".into(), invocation_id: None, explicit: false }).is_err());
        let reloaded = ExtensionRegistry::default();
        assert!(!reloaded.snapshot(&paths).unwrap().entries[0].enabled);
    }

    #[test]
    fn explicit_selection_is_deduplicated_and_model_only_policy_is_enforced() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(root.path().into());
        let dir = paths.skills.join("explicit");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), "---\nname: explicit\ndescription: User selection only\ndisable-model-invocation: true\n---\nDo the selected task").unwrap();
        let registry = ExtensionRegistry::default();
        let mut input = SkillInvokeInput { id: "explicit".into(), args: None, session_id: "session".into(), invocation_id: Some("selection-1".into()), explicit: false };
        assert!(registry.invoke(&paths, input.clone()).is_err());
        input.explicit = true;
        assert!(registry.invoke(&paths, input.clone()).unwrap().content.contains("Do the selected task"));
        assert!(registry.invoke(&paths, input).is_err());
        assert!(registry.snapshot(&paths).unwrap().entries[0].disable_model_invocation);
    }
}
