// ---------------------------------------------------------------------------
// Plugin package format, validation, staging, and source acquisition.
//
// A package is a directory tree with a manifest at `.code-dweller/plugin.json`
// (safe imports of `.codex-plugin/plugin.json`, `.zcode-plugin/plugin.json`, `.claude-plugin/plugin.json`,
// bare `plugin.json`, and standalone skill folders are recognized; anything
// those formats carry that Code Dweller does not implement is reported as a
// precise diagnostic, never guessed into behavior).
//
// Validation is deny-by-default: symlinks anywhere in a package are rejected
// (they can escape containment), approved file identities are verified, ids
// are charset-checked so they can never traverse out of `plugins/`, and every
// declared component directory must exist and be a directory. Nothing in a
// package executes merely by being installed — executable hooks additionally
// require per-content approval handled by the registry layer.
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

pub(crate) const MANIFEST_PATHS: &[&str] = &[
    ".code-dweller/plugin.json",
    ".zcode-plugin/plugin.json",
    ".claude-plugin/plugin.json",
    ".codex-plugin/plugin.json",
    "plugin.json",
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PackageDiagnostic {
    pub severity: &'static str, // "error" | "note"
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PluginManifest {
    pub schema_version: u32,
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub skills: Option<String>,
    /// Explicitly selected skill directories in an imported manifest.
    /// Empty means discovery uses the traditional skill root.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_paths: Vec<String>,
    #[serde(default)]
    pub commands: Option<String>,
    #[serde(default)]
    pub hooks: Option<String>,
    #[serde(default)]
    pub mcp_servers: Option<String>,
    #[serde(default)]
    pub agents: Option<String>,
    #[serde(default)]
    pub always_on: Option<AlwaysOnDeclaration>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub(crate) struct AlwaysOnDeclaration {
    /// Skill id inside this package that can be injected always-on.
    pub skill: String,
    #[serde(default)]
    pub default_enabled: bool,
    /// "user" (persist across sessions) or "session" (reset each session).
    #[serde(default = "default_always_on_scope")]
    pub scope: String,
}

fn default_always_on_scope() -> String {
    "user".to_string()
}

pub(crate) fn valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && !id.ends_with('-')
        && id.bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
}

/// A fully validated package ready to stage: manifest plus the resolved
/// component layout and the exact file inventory the install will copy.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ValidatedPackage {
    pub manifest: PluginManifest,
    /// Absolute package root the validation ran against.
    pub root: PathBuf,
    /// Manifest flavor that was found (e.g. `.code-dweller/plugin.json`).
    pub manifest_kind: String,
    /// Relative paths (forward slashes) of every file that will be installed,
    /// with per-file sha256 digests for the package digest.
    pub files: Vec<PackageFile>,
    /// Whole-package digest over the sorted file inventory.
    pub digest: String,
    /// Non-fatal findings: unsupported features in imported manifests,
    /// recorded agent declarations, and the like.
    pub diagnostics: Vec<PackageDiagnostic>,
    /// Fatal problems; package must not install when non-empty.
    pub errors: Vec<PackageDiagnostic>,
}

/// Older foreign-manifest imports did not discover conventional contribution
/// directories. Their persisted metadata can be upgraded when the package
/// digest still matches; native manifests retain exact comparison.
pub(crate) fn manifest_matches_record(package: &ValidatedPackage, recorded: &PluginManifest) -> bool {
    if &package.manifest == recorded { return true; }
    if package.manifest_kind == ".code-dweller/plugin.json" { return false; }
    let mut compatible = package.manifest.clone();
    if recorded.skills.is_none() && compatible.skills.as_deref() == Some("skills") {
        compatible.skills = None;
    }
    if recorded.commands.is_none() && compatible.commands.as_deref() == Some("commands") {
        compatible.commands = None;
    }
    &compatible == recorded
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PackageFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

pub(crate) struct ParsedManifest {
    pub manifest: PluginManifest,
    pub kind: String,
    pub diagnostics: Vec<PackageDiagnostic>,
}

/// Locate and parse the manifest in `root`. A bare skill directory (SKILL.md
/// and no manifest) is a valid import: its validated frontmatter name is the
/// stable plugin id, independent of the checkout directory name.
pub(crate) fn parse_manifest(root: &Path) -> Result<ParsedManifest, String> {
    let root = canonical_package_root(root)?;
    for relative in MANIFEST_PATHS {
        let Some(path) = safe_package_path(&root, relative, true)? else {
            continue;
        };
        if !path.is_file() {
            return Err(format!("manifest {relative} is not a regular file"));
        }
        let mut value = read_package_json(&path)?;
        let is_codex = *relative == ".codex-plugin/plugin.json";
        let mut diagnostics = Vec::new();
        if is_codex {
            // Unsupported vendor hook/command/agent semantics remain notes.
            // Inline MCP maps use the same validated MCP declaration path as
            // file-backed configurations, with explicit activation approval.
            for field in ["hooks", "commands", "agents"] {
                if value.get(field).is_some_and(|v| !v.is_string()) {
                    value.as_object_mut().expect("JSON object").remove(field);
                    diagnostics.push(PackageDiagnostic {
                        severity: "note",
                        message: format!("Codex {field} inline declaration is unsupported and not installed"),
                    });
                }
            }
            if value.get("apps").is_some()
                || safe_package_path(&root, ".app.json", true)?.is_some()
            {
                diagnostics.push(PackageDiagnostic {
                    severity: "note",
                    message: "Codex app/connector references require their own external authentication and are not imported or granted access".into(),
                });
            }
        }
        let (mut manifest, mut mapped_diagnostics) = manifest_from_json(&value, relative)?;
        diagnostics.append(&mut mapped_diagnostics);
        if matches!(*relative, ".codex-plugin/plugin.json" | ".claude-plugin/plugin.json") {
            // Both vendor formats resolve ./ paths from the package root.
            // Normalize only the conventional prefix and trailing slash;
            // the containment validator still rejects traversal.
            let explicit_skill_list = !manifest.skill_paths.is_empty();
            for (field, pointer) in [
                ("skills", &mut manifest.skills),
                ("commands", &mut manifest.commands),
                ("hooks", &mut manifest.hooks),
                ("mcpServers", &mut manifest.mcp_servers),
                ("agents", &mut manifest.agents),
            ] {
                if field == "skills" && explicit_skill_list { continue; }
                if let Some(path) = pointer {
                    if field == "skills" && *relative == ".claude-plugin/plugin.json" && path == "." { continue; }
                    *path = vendor_package_pointer(path, field)?;
                }
            }
        }
        if is_codex {
            // The Codex convention permits a bundled MCP configuration even
            // when the manifest omits its optional mcpServers key.
            if manifest.mcp_servers.is_none() {
                for candidate in [".mcp.json", "mcp.json"] {
                    if safe_package_path(&root, candidate, true)?.is_some() {
                        manifest.mcp_servers = Some(candidate.into());
                        diagnostics.push(PackageDiagnostic {
                            severity: "note",
                            message: format!("imported Codex MCP configuration from {candidate}; servers require explicit approval before activation"),
                        });
                        break;
                    }
                }
            }
            // Codex hook files have different event/matcher and shell-command
            // semantics. Only a file that validates as *native* declarative /
            // argv hooks is imported; never run vendor hooks by guessing.
            if let Some(pointer) = &manifest.hooks {
                let hook_path = safe_package_path(&root, pointer, false)?
                    .ok_or_else(|| format!("Codex hooks pointer {pointer:?} is missing"))?;
                let hook_file = if hook_path.is_dir() {
                    safe_package_path(&root, &format!("{pointer}/hooks.json"), false)?
                        .ok_or_else(|| format!("Codex hooks pointer {pointer:?} is missing hooks.json"))?
                } else {
                    hook_path
                };
                if crate::hooks_engine::parse_hooks_file(&hook_file).is_err() {
                    diagnostics.push(PackageDiagnostic {
                        severity: "note",
                        message: format!("Codex hooks {pointer:?} use unsupported hook semantics; hooks are not installed or executed"),
                    });
                    manifest.hooks = None;
                }
            }
        }
        if *relative != ".code-dweller/plugin.json" {
            // Codex/Claude/ZCode packages may omit standard contribution roots
            // from their manifest. Resolve only known safe layouts.
            if manifest.skills.is_none() {
                if let Some(skills) = safe_package_path(&root, "skills", true)? {
                    if skills.is_dir() && count_skill_packages(&skills)? > 0 {
                        manifest.skills = Some("skills".into());
                        diagnostics.push(PackageDiagnostic {
                            severity: "note",
                            message: "imported conventional skills/ directory".into(),
                        });
                    }
                }
            }
            if manifest.commands.is_none() {
                if let Some(commands) = safe_package_path(&root, "commands", true)? {
                    if commands.is_dir() && count_command_files(&commands)? > 0 {
                        manifest.commands = Some("commands".into());
                        diagnostics.push(PackageDiagnostic {
                            severity: "note",
                            message: "imported conventional commands/ directory".into(),
                        });
                    }
                }
            }
            if manifest.hooks.is_none() {
                if let Some(hooks_file) = safe_package_path(&root, "hooks/hooks.json", true)? {
                    let hooks = read_package_json(&hooks_file)?;
                    let vendor_events = hooks.get("hooks").is_some_and(serde_json::Value::is_object);
                    diagnostics.push(PackageDiagnostic {
                        severity: "note",
                        message: if vendor_events {
                            "hooks/hooks.json uses a vendor event/matcher command-hook format with a shell command string executor; unsupported and not installed (requires explicit safe conversion and approval)".into()
                        } else {
                            "hooks/hooks.json is not declared in the imported manifest; hooks were not installed (requires an explicit Code Dweller declaration and approval)".into()
                        },
                    });
                }
            }
        }
        return Ok(ParsedManifest { manifest, kind: relative.to_string(), diagnostics });
    }
    // Bare skill folder import uses its validated frontmatter identity so a
    // checkout or staging directory rename cannot change the installed ID.
    if let Some(path) = safe_package_path(&root, "SKILL.md", true)? {
        if !path.is_file() {
            return Err("standalone SKILL.md entry point is not a regular file".to_string());
        }
        let raw = String::from_utf8(read_package_file(&path)?)
            .map_err(|error| format!("standalone SKILL.md is not UTF-8: {error}"))?;
        let metadata = crate::skills::package_metadata(&raw)
            .map_err(|error| format!("standalone SKILL.md is invalid: {error}"))?;
        let id = metadata.name;
        if !valid_plugin_id(&id) {
            return Err(format!("standalone SKILL.md name {id:?} is invalid (lowercase alphanumerics and hyphens, 1-64 chars)"));
        }
        return Ok(ParsedManifest {
            manifest: PluginManifest {
                schema_version: 1,
                id,
                version: "0.0.0".to_string(),
                description: metadata.description,
                skills: Some(".".to_string()),
                skill_paths: Vec::new(),
                commands: None,
                hooks: None,
                mcp_servers: None,
                agents: None,
                always_on: None,
            },
            kind: "standalone-skill".to_string(),
            diagnostics: Vec::new(),
        });
    }
    Err("no plugin manifest found (expected .code-dweller/plugin.json, .codex-plugin/plugin.json, an imported manifest flavor, or a standalone SKILL.md)".to_string())
}

fn vendor_package_pointer(pointer: &str, field: &str) -> Result<String, String> {
    // Strip only the *single* conventional prefix. Other dot components,
    // traversal and absolute paths must remain visible to validation.
    let normalized = pointer.strip_prefix("./").unwrap_or(pointer).trim_end_matches('/');
    if normalized.is_empty() || normalized == "." {
        return Err(format!("Imported {field} pointer {pointer:?} must name a package component"));
    }
    Ok(normalized.to_string())
}

pub(crate) fn safe_package_path(root: &Path, relative: &str, allow_missing: bool) -> Result<Option<PathBuf>, String> {
    let normalized = relative.replace('\\', "/");
    if normalized.is_empty()
        || Path::new(relative).is_absolute()
        || normalized.contains(':')
        || (normalized != "." && normalized.split('/').any(|part| part.is_empty() || part == "." || part == ".."))
    {
        return Err(format!("package path {relative:?} is absolute or contains traversal"));
    }
    let canonical_root = canonical_package_root(root)?;
    if normalized == "." {
        return Ok(Some(canonical_root));
    }
    let mut path = canonical_root.clone();
    for component in Path::new(&normalized).components() {
        let Component::Normal(name) = component else {
            return Err(format!("package path {relative:?} is absolute or contains traversal"));
        };
        path.push(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!("symlink rejected in package path {relative:?}"));
            }
            Ok(_) => {}
            Err(error) if allow_missing && error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("inspect package path {relative:?}: {error}")),
        }
    }
    let canonical = path.canonicalize().map_err(|error| format!("resolve package path {relative:?}: {error}"))?;
    if !canonical.starts_with(&canonical_root) {
        return Err(format!("package path {relative:?} escapes the package"));
    }
    Ok(Some(canonical))
}

fn canonical_package_root(root: &Path) -> Result<PathBuf, String> {
    let metadata = fs::symlink_metadata(root).map_err(|error| format!("inspect package root: {error}"))?;
    if metadata.file_type().is_symlink() {
        return Err("package root symlink is rejected".to_string());
    }
    if !metadata.is_dir() {
        return Err("package root is not a directory".to_string());
    }
    root.canonicalize().map_err(|error| format!("resolve package root: {error}"))
}

pub(crate) fn read_package_file(path: &Path) -> Result<Vec<u8>, String> {
    read_package_file_with_admission(path, |_| Ok(()))
}

fn read_package_file_with_admission(path: &Path, admit: impl FnOnce(u64) -> Result<(), String>) -> Result<Vec<u8>, String> {
    let file = fs::File::open(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    let metadata = file.metadata().map_err(|error| format!("stat {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    // The observed length is an integrity check, not an installation quota.
    // Reserve fallibly before reading; a single extra byte detects growth.
    let capacity = metadata.len().checked_add(1).ok_or("package file length overflow")?;
    admit(capacity)?;
    let capacity = usize::try_from(capacity).map_err(|_| "package file cannot fit the process address space")?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(capacity).map_err(|error| format!("allocate {}: {error}", path.display()))?;
    file.take(capacity as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    if bytes.len() as u64 != metadata.len() {
        return Err(format!("{} changed while being read", path.display()));
    }
    Ok(bytes)
}

// Serialize the allocation-heavy read/parse phases. Each subsequent read
// observes memory consumed by JSON trees that are still alive. This is a
// resource admission check, not a fixed package-size or declaration-count cap.
static PACKAGE_JSON_PARSE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(windows)]
fn available_json_memory() -> Result<u64, String> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = unsafe { std::mem::zeroed::<MEMORYSTATUSEX>() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return Err(format!("measure available memory: {}", std::io::Error::last_os_error()));
    }
    Ok(status.ullAvailPhys.min(status.ullAvailPageFile).min(status.ullAvailVirtual))
}

#[cfg(target_os = "linux")]
fn available_json_memory() -> Result<u64, String> {
    let info = fs::read_to_string("/proc/meminfo").map_err(|error| format!("measure available memory: {error}"))?;
    let field = |name: &str| -> Option<u64> {
        info.lines().find_map(|line| {
            line.strip_prefix(name)?.split_whitespace().next()?.parse::<u64>().ok()?.checked_mul(1024)
        })
    };
    let available = field("MemAvailable:").ok_or("available physical memory is not reported")?;
    // Linux's commit limit is authoritative only under strict overcommit.
    if fs::read_to_string("/proc/sys/vm/overcommit_memory").is_ok_and(|mode| mode.trim() == "2") {
        let limit = field("CommitLimit:").ok_or("commit limit is not reported")?;
        let committed = field("Committed_AS:").ok_or("committed memory is not reported")?;
        return Ok(available.min(limit.saturating_sub(committed)));
    }
    Ok(available)
}

#[cfg(target_os = "macos")]
fn available_json_memory() -> Result<u64, String> {
    // Mach supplies page counts; use free pages conservatively rather than
    // claiming compressed or occupied memory as immediately available.
    extern "C" {
        fn mach_port_deallocate(task: libc::mach_port_t, name: libc::mach_port_t) -> libc::kern_return_t;
    }
    let mut stats = unsafe { std::mem::zeroed::<libc::vm_statistics64_data_t>() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    let host = unsafe { libc::mach_host_self() };
    let result = unsafe {
        let result = libc::host_statistics64(host, libc::HOST_VM_INFO64, (&mut stats as *mut libc::vm_statistics64_data_t).cast(), &mut count);
        mach_port_deallocate(libc::mach_task_self(), host);
        result
    };
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if result != 0 || count != libc::HOST_VM_INFO64_COUNT || page_size <= 0 {
        return Err("measure available memory: Mach VM statistics unavailable".into());
    }
    Ok(u64::from(stats.free_count).saturating_mul(page_size as u64))
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn available_json_memory() -> Result<u64, String> {
    Err("available-memory measurement is unavailable on this platform".into())
}

fn admit_json_memory(path: &Path, phase: &str, required: u64, available: u64) -> Result<(), String> {
    if required > available {
        return Err(format!("insufficient available memory to {phase} JSON {}: estimated {required} bytes required, {available} bytes available; free memory and retry", path.display()));
    }
    Ok(())
}

/// Estimate additional heap allocation from the shape of the actual JSON.
/// Strings need decoded storage and may be copied during normalization;
/// structural tokens need Value/Vec/map storage, including container growth,
/// key allocations and temporary copies. The estimate intentionally errs
/// high, but whitespace and large binary package files do not inflate it.
fn json_parse_heap_estimate(raw: &[u8]) -> u64 {
    let mut structural = 1u64;
    let mut string_bytes = 0u64;
    let mut in_string = false;
    let mut escaped = false;
    for &byte in raw {
        if in_string {
            if escaped {
                escaped = false;
                string_bytes = string_bytes.saturating_add(1);
            } else if byte == b'\\' {
                escaped = true;
                string_bytes = string_bytes.saturating_add(1);
            } else if byte == b'"' {
                in_string = false;
            } else {
                string_bytes = string_bytes.saturating_add(1);
            }
        } else {
            match byte {
                b'"' => { in_string = true; structural = structural.saturating_add(1); }
                b'{' | b'[' | b',' | b':' => structural = structural.saturating_add(1),
                _ => {}
            }
        }
    }
    // Account for parser nodes, map/array spare capacity and normalization
    // copies. This is an allocation estimate, not a maximum input length.
    let per_token = (8 * std::mem::size_of::<serde_json::Value>() + 4 * std::mem::size_of::<String>()) as u64;
    structural.saturating_mul(per_token).saturating_add(string_bytes.saturating_mul(4))
}

fn read_package_json_with_memory(path: &Path, available: impl Fn() -> Result<u64, String>) -> Result<serde_json::Value, String> {
    let _parse_guard = PACKAGE_JSON_PARSE.lock().map_err(|_| "package JSON parser lock poisoned")?;
    let raw = read_package_file_with_admission(path, |bytes| {
        admit_json_memory(path, "read", bytes, available()?)
    })?;
    // Measure again after allocating the input buffer. A dense collection
    // of tiny JSON elements can consume far more memory than its file size.
    admit_json_memory(path, "parse", json_parse_heap_estimate(&raw), available()?)?;
    serde_json::from_slice(&raw).map_err(|error| format!("parse JSON {}: {error}", path.display()))
}

pub(crate) fn read_package_json(path: &Path) -> Result<serde_json::Value, String> {
    read_package_json_with_memory(path, available_json_memory)
}

fn aliased_field<'a>(value: &'a serde_json::Value, camel: &str, snake: &str) -> Result<Option<&'a serde_json::Value>, String> {
    let camel_value = value.get(camel);
    let snake_value = value.get(snake);
    if let (Some(left), Some(right)) = (camel_value, snake_value) {
        if left != right {
            return Err(format!("manifest cannot set conflicting {camel} and {snake} fields"));
        }
    }
    Ok(camel_value.or(snake_value))
}

fn string_field(value: &serde_json::Value, field: &str) -> Result<Option<String>, String> {
    value
        .get(field)
        .map(|value| value.as_str().map(str::to_string).ok_or_else(|| format!("manifest field {field:?} must be a string")))
        .transpose()
}

/// Translate accepted manifests into the native subset and report every
/// other top-level field instead of silently discarding it.
fn manifest_from_json(value: &serde_json::Value, manifest_path: &str) -> Result<(PluginManifest, Vec<PackageDiagnostic>), String> {
    let imported = manifest_path != ".code-dweller/plugin.json";
    if !value.is_object() {
        return Err("manifest must be a JSON object".to_string());
    }
    let schema = aliased_field(value, "schemaVersion", "schema_version")?;
    let schema_version = match schema {
        Some(value) => u32::try_from(value.as_u64().ok_or("manifest field schemaVersion must be a positive integer")?)
            .map_err(|_| "manifest schemaVersion exceeds the supported integer range")?,
        None => 1,
    };
    if schema_version != 1 {
        return Err(format!("unsupported manifest schemaVersion {schema_version} (expected 1)"));
    }
    let id = string_field(value, "id")?;
    let name = string_field(value, "name")?;
    if id.as_ref().zip(name.as_ref()).is_some_and(|(id, name)| id != name) {
        return Err("manifest id and compatibility name fields conflict".to_string());
    }
    let version = string_field(value, "version")?.unwrap_or_else(|| "0.0.0".to_string());
    let description = string_field(value, "description")?.unwrap_or_default();
    let (skills, skill_paths) = match value.get("skills") {
        None => (None, Vec::new()),
        Some(serde_json::Value::String(pointer)) => (Some(pointer.clone()), Vec::new()),
        Some(serde_json::Value::Array(paths)) if imported => {
            if paths.is_empty() {
                return Err("imported skills list must contain at least one directory".into());
            }
            let mut selected = Vec::with_capacity(paths.len());
            for (index, path) in paths.iter().enumerate() {
                let path = path.as_str().ok_or_else(|| format!("manifest skills[{index}] must be a string directory path"))?;
                // Foreign manifests commonly use ./ relative directory references.
                let normalized = path.strip_prefix("./").unwrap_or(path);
                if normalized.is_empty() || normalized == "." {
                    return Err(format!("manifest skills[{index}] must name a skill directory"));
                }
                if selected.iter().any(|existing| existing == normalized) {
                    return Err(format!("manifest skills list repeats directory {normalized:?}"));
                }
                selected.push(normalized.to_string());
            }
            (Some(".".to_string()), selected)
        }
        Some(_) => return Err("manifest field \"skills\" must be a string directory or, in an imported plugin, an array of skill directories".into()),
    };
    let commands = string_field(value, "commands")?;
    let hooks = string_field(value, "hooks")?;
    let mcp_servers = match aliased_field(value, "mcpServers", "mcp_servers")? {
        None => None,
        Some(serde_json::Value::String(path)) => Some(path.clone()),
        // Point at the original digest-pinned manifest rather than copying
        // potentially sensitive server configuration into registry metadata.
        Some(serde_json::Value::Object(_)) if imported => Some(manifest_path.to_string()),
        Some(_) => return Err("manifest field mcpServers must be a string path or, in an imported plugin, an inline server object".into()),
    };
    let agents = string_field(value, "agents")?;
    let always_on_value = aliased_field(value, "alwaysOn", "always_on")?;
    let always_on = always_on_value
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|error| format!("manifest field alwaysOn is invalid: {error}"))?;
    let manifest = PluginManifest {
        schema_version,
        id: id.or(name).unwrap_or_default(),
        version,
        description,
        skills,
        skill_paths,
        commands,
        hooks,
        mcp_servers,
        agents,
        always_on,
    };
    let supported = [
        "schemaVersion", "schema_version", "id", "name", "version", "description",
        "skills", "commands", "hooks", "mcpServers", "mcp_servers", "agents",
        "alwaysOn", "always_on",
    ];
    let mut diagnostics: Vec<PackageDiagnostic> = value.as_object().into_iter().flat_map(|fields| fields.keys())
        .filter(|field| !supported.contains(&field.as_str()))
        .map(|field| PackageDiagnostic {
            severity: "note",
            message: format!("unsupported manifest field {field:?} is ignored"),
        })
        .collect();
    if imported && aliased_field(value, "mcpServers", "mcp_servers")?.is_some_and(serde_json::Value::is_object) {
        diagnostics.push(PackageDiagnostic { severity: "note", message: "Imported inline MCP declarations from the manifest; servers require explicit approval before activation".into() });
    }
    Ok((manifest, diagnostics))
}

/// Hash a regular file while optionally copying its exact bytes. The only
/// length boundary is the observed/approved file length, never a static cap.
fn stream_package_file(path: &Path, expected_bytes: u64, output: &mut impl Write) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    let meta = file.metadata().map_err(|error| format!("stat {}: {error}", path.display()))?;
    if !meta.is_file() || meta.len() != expected_bytes {
        return Err(format!("{} changed after validation or is not a regular file", path.display()));
    }
    let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0u8; 64 * 1024];
    let mut bytes = 0u64;
    loop {
        let read = file.read(&mut buffer).map_err(|error| format!("read {}: {error}", path.display()))?;
        if read == 0 { break; }
        bytes = bytes.checked_add(read as u64).ok_or("package file size overflow")?;
        if bytes > expected_bytes {
            return Err(format!("{} grew after validation", path.display()));
        }
        hasher.update(&buffer[..read]);
        output.write_all(&buffer[..read]).map_err(|error| format!("copy {}: {error}", path.display()))?;
    }
    if bytes != expected_bytes {
        return Err(format!("{} changed after validation", path.display()));
    }
    Ok(hasher.finish().as_ref().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Walk `dir` collecting every regular file (relative, forward-slashed).
/// Rejects symlinks outright — a package that links outside itself can
/// smuggle content past the approved inventory.
fn collect_files(
    dir: &Path,
    base: &Path,
    out: &mut Vec<PackageFile>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|error| format!("read {}: {error}", dir.display()))?;
    let mut children: Vec<PathBuf> = entries
        .map(|entry| entry.map(|entry| entry.path()).map_err(|error| error.to_string()))
        .collect::<Result<_, _>>()?;
    children.sort();
    for child in children {
        let meta = fs::symlink_metadata(&child).map_err(|error| format!("stat {}: {error}", child.display()))?;
        let file_type = meta.file_type();
        if file_type.is_symlink() {
            return Err(format!(
                "symlink rejected inside package: {}",
                child.strip_prefix(base).unwrap_or(&child).display()
            ));
        }
        if file_type.is_dir() {
            // Runtime dependencies are part of the reviewed package bytes.
            // Only repository metadata and mutable plugin data are excluded.
            let name = child.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, ".git" | ".code-dweller-data") {
                continue;
            }
            collect_files(&child, base, out)?;
        } else if file_type.is_file() {
            let relative = child.strip_prefix(base).map_err(|error| error.to_string())?;
            let relative_string = relative.to_str().ok_or_else(|| "package contains a non-UTF-8 path".to_string())?
                .replace('\\', "/");
            let bytes = meta.len();
            let sha256 = stream_package_file(&child, bytes, &mut std::io::sink())?;
            out.push(PackageFile {
                path: relative_string,
                bytes,
                sha256,
            });
        } else {
            return Err(format!("unsupported filesystem entry in package: {}", child.display()));
        }
    }
    Ok(())
}

/// Validate a package directory end to end. Returns the validated inventory
/// even when `errors` is non-empty (callers show the errors); staging must
/// refuse when errors exist.
pub(crate) fn validate_package(root: &Path) -> Result<ValidatedPackage, String> {
    let root = canonical_package_root(root)?;
    let parsed = parse_manifest(&root)?;
    let manifest = parsed.manifest.clone();
    let mut errors = Vec::new();
    let mut diagnostics = parsed.diagnostics.clone();

    if !valid_plugin_id(&manifest.id) {
        errors.push(PackageDiagnostic {
            severity: "error",
            message: format!(
                "plugin id {:?} is invalid (lowercase alphanumerics and hyphens, 1-64 chars)",
                manifest.id
            ),
        });
    }
    if manifest.version.len() > 32 || manifest.version.is_empty() {
        errors.push(PackageDiagnostic {
            severity: "error",
            message: "plugin version must be 1-32 characters".to_string(),
        });
    }

    let mut component = |pointer: &Option<String>, label: &str, allow_file: bool| -> Option<PathBuf> {
        let pointer = pointer.as_ref()?;
        let path = match safe_package_path(&root, pointer, false) {
            Ok(Some(path)) => path,
            Ok(None) => unreachable!("required component path cannot be missing"),
            Err(error) => {
                errors.push(PackageDiagnostic {
                    severity: "error",
                    message: format!("{label} path {pointer:?} is invalid: {error}"),
                });
                return None;
            }
        };
        let is_directory = path.is_dir();
        let is_file = path.is_file();
        if !is_directory && !(allow_file && is_file) {
            errors.push(PackageDiagnostic {
                severity: "error",
                message: format!("{label} pointer {pointer:?} must be an existing {} inside the package", if allow_file { "file or directory" } else { "directory" }),
            });
            return None;
        }
        Some(path)
    };

    let skills_dir = component(&manifest.skills, "skills", false);
    let commands_dir = component(&manifest.commands, "commands", false);
    let hooks_pointer = component(&manifest.hooks, "hooks", true);
    let mcp_pointer = component(&manifest.mcp_servers, "mcpServers", true);
    let agents_dir = component(&manifest.agents, "agents", false);

    if parsed.kind != ".code-dweller/plugin.json"
        && manifest.skills.is_none()
        && manifest.commands.is_none()
        && manifest.hooks.is_none()
        && manifest.mcp_servers.is_none()
        && manifest.agents.is_none()
    {
        errors.push(PackageDiagnostic {
            severity: "error",
            message: "imported package contains no supported contributions; nothing can be installed".into(),
        });
    }

    // Count and shape-check contributions.
    if !manifest.skill_paths.is_empty() {
        let mut names = std::collections::BTreeSet::new();
        for relative in &manifest.skill_paths {
            let check = (|| -> Result<String, String> {
                let path = safe_package_path(&root, relative, false)?
                    .ok_or_else(|| format!("declared skill {relative:?} does not exist"))?;
                if !path.is_dir() || !skill_entry_exists(&path)? {
                    return Err(format!("declared skill {relative:?} must be a directory containing SKILL.md"));
                }
                let name = path.file_name().and_then(|part| part.to_str())
                    .ok_or_else(|| format!("declared skill {relative:?} has no valid directory name"))?;
                let content = String::from_utf8(read_package_file(&path.join("SKILL.md"))?)
                    .map_err(|_| format!("declared skill {relative:?} is not UTF-8"))?;
                let metadata = crate::skills::package_metadata(&content)?;
                if metadata.name != name {
                    return Err(format!("declared skill {relative:?} has name {:?}, expected {name:?}", metadata.name));
                }
                Ok(name.to_string())
            })();
            match check {
                Ok(name) if !names.insert(name.clone()) => errors.push(PackageDiagnostic {
                    severity: "error", message: format!("imported skills list repeats skill id {name:?}"),
                }),
                Ok(_) => {}
                Err(message) => errors.push(PackageDiagnostic { severity: "error", message }),
            }
        }
    } else if let Some(dir) = &skills_dir {
        match count_skill_packages(dir) {
            Ok(count) => {
                if count == 0 {
                    errors.push(PackageDiagnostic {
                        severity: "error",
                        message: "skills directory contains no SKILL.md packages".to_string(),
                    });
                }
            }
            Err(error) => errors.push(PackageDiagnostic { severity: "error", message: error }),
        }
    }
    if let Some(dir) = &commands_dir {
        match count_command_files(dir) {
            Ok(_) => {}
            Err(error) => errors.push(PackageDiagnostic { severity: "error", message: error }),
        }
    }
    if let Some(hooks_path) = &hooks_pointer {
        // `hooks` points at hooks.json (a file) or its directory.
        match component_file(&root, hooks_path, "hooks.json", "hooks") {
            Ok(hooks_file) => {
            // Parse now so install reports hook problems up front; the
            // registry layer owns approval, we only shape-check.
            match crate::hooks_engine::parse_hooks_file(&hooks_file) {
                Ok(_) => {}
                Err(error) => errors.push(PackageDiagnostic {
                    severity: "error",
                    message: format!("hooks.json is invalid: {error}"),
                }),
            }
            }
            Err(error) => errors.push(PackageDiagnostic { severity: "error", message: error }),
        }
    }
    if let Some(mcp_path) = &mcp_pointer {
        match component_file(&root, mcp_path, ".mcp.json", "mcpServers") {
            Ok(mcp_file) => {
            let inline = manifest.mcp_servers.as_deref() == Some(parsed.kind.as_str());
            match read_mcp_server_values(&mcp_file, inline).map(|values| values.len()) {
                Ok(_) => {}
                Err(error) => errors.push(PackageDiagnostic {
                    severity: "error",
                    message: format!("MCP declaration file is invalid: {error}"),
                }),
            }
            }
            Err(error) => errors.push(PackageDiagnostic { severity: "error", message: error }),
        }
    }
    if let Some(dir) = &agents_dir {
        match count_agent_files(dir) {
            Ok(count) => {
                diagnostics.push(PackageDiagnostic {
                    severity: "note",
                    message: format!("{count} agent declaration(s) recorded; plugin-contributed agent execution is not yet supported"),
                });
            }
            Err(error) => errors.push(PackageDiagnostic { severity: "error", message: error }),
        }
    }
    if let Some(always_on) = &manifest.always_on {
        if !matches!(always_on.scope.as_str(), "user" | "session") {
            errors.push(PackageDiagnostic {
                severity: "error",
                message: format!("alwaysOn scope {:?} must be \"user\" or \"session\"", always_on.scope),
            });
        }
        if always_on.default_enabled {
            // Allowed to be declared, but installing never honors it — the
            // user toggle starts off regardless (spec §7).
            diagnostics.push(PackageDiagnostic {
                severity: "note",
                message: "alwaysOn.defaultEnabled=true ignored: always-on starts off until the user opts in".to_string(),
            });
        }
    }
    if parsed.kind != ".code-dweller/plugin.json" {
        diagnostics.push(PackageDiagnostic {
            severity: "note",
            message: format!("safely imported {} manifest; unsupported fields are listed individually", parsed.kind),
        });
    }

    let mut files = Vec::new();
    collect_files(&root, &root, &mut files)?;
    files.sort_by(|left, right| left.path.cmp(&right.path));

    let digest = package_digest(&files);

    Ok(ValidatedPackage {
        manifest,
        root,
        manifest_kind: parsed.kind,
        files,
        digest,
        diagnostics,
        errors,
    })
}

fn skill_entry_exists(dir: &Path) -> Result<bool, String> {
    let path = dir.join("SKILL.md");
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(format!("symlink rejected: {}", path.display())),
        Ok(metadata) => Ok(metadata.file_type().is_file()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("inspect {}: {error}", path.display())),
    }
}

fn count_skill_packages(dir: &Path) -> Result<usize, String> {
    let mut count = usize::from(skill_entry_exists(dir)?);
    let entries = fs::read_dir(dir).map_err(|error| format!("read {}: {error}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("read {}: {error}", dir.display()))?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(|error| format!("stat {}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("symlink rejected: {}", path.display()));
        }
        if metadata.file_type().is_dir()
            && !matches!(entry.file_name().to_str(), Some(".git" | "node_modules" | ".code-dweller-data"))
        {
            count += usize::from(skill_entry_exists(&path)?);
        }
    }
    Ok(count)
}

fn count_command_files(dir: &Path) -> Result<usize, String> {
    fn walk(dir: &Path, count: &mut usize) -> Result<(), String> {
        for entry in fs::read_dir(dir).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
            if meta.file_type().is_symlink() {
                return Err(format!("symlink rejected: {}", path.display()));
            }
            if meta.file_type().is_dir() {
                if matches!(entry.file_name().to_str(), Some(".git" | "node_modules" | ".code-dweller-data")) {
                    continue;
                }
                walk(&path, count)?;
            } else if meta.file_type().is_file() && path.extension().and_then(|e| e.to_str()) == Some("md") {
                *count += 1;
            } else if !meta.file_type().is_file() {
                return Err(format!("unsupported filesystem entry: {}", path.display()));
            }
        }
        Ok(())
    }
    let mut count = 0;
    walk(dir, &mut count)?;
    Ok(count)
}

fn count_agent_files(dir: &Path) -> Result<usize, String> {
    let mut count = 0;
    for entry in fs::read_dir(dir).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
        if metadata.file_type().is_symlink() {
            return Err(format!("symlink rejected: {}", path.display()));
        }
        if metadata.file_type().is_file() && path.extension().and_then(|extension| extension.to_str()) == Some("md") {
            count += 1;
        } else if !metadata.file_type().is_file() && !metadata.file_type().is_dir() {
            return Err(format!("unsupported filesystem entry: {}", path.display()));
        }
    }
    Ok(count)
}

fn component_file(root: &Path, pointer: &Path, default_file: &str, label: &str) -> Result<PathBuf, String> {
    let candidate = if pointer.is_file() { pointer.to_path_buf() } else { pointer.join(default_file) };
    let relative = candidate.strip_prefix(root).map_err(|_| format!("{label} file escapes the package"))?;
    let relative = relative.to_str().ok_or_else(|| format!("{label} file path is not UTF-8"))?;
    let resolved = safe_package_path(root, relative, false)?
        .ok_or_else(|| format!("{label} pointer does not exist"))?;
    if !resolved.is_file() {
        return Err(format!("{label} pointer must resolve to {default_file} or a directory containing it"));
    }
    Ok(resolved)
}

fn package_digest(files: &[PackageFile]) -> String {
    let mut hasher = Sha256::new();
    for file in files {
        hasher.update(file.path.as_bytes());
        hasher.update([0]);
        hasher.update(file.sha256.as_bytes());
        hasher.update([0]);
        hasher.update(file.bytes.to_le_bytes());
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}

/// MCP declaration file: `{ "servers": [ ... ] }` in Code Dweller's config
/// shape (the shape `config/mcp_servers.json` uses). Vendor shapes with a
/// top-level map are also accepted and normalized.
#[cfg(test)]
fn read_mcp_declarations(path: &Path) -> Result<usize, String> {
    Ok(read_mcp_server_values(path, false)?.len())
}

/// Read the MCP server definitions from a package's declaration file into
/// `McpServerConfig`-shaped JSON values (id/name/transport/command/args/env/
/// url/enabled), so the MCP manager can own registration.
pub(crate) fn read_mcp_server_values(path: &Path, inline_manifest: bool) -> Result<Vec<serde_json::Value>, String> {
    let value = read_package_json(path)?;
    let map = value.as_object().ok_or("MCP declaration file must be a JSON object")?;
    // For inline manifests, read exactly the vendor map, not unrelated
    // metadata named servers. Preserve native file-backed precedence.
    let mut servers = if let Some(list) = map.get("servers").filter(|_| !inline_manifest) {
        list.as_array().cloned().ok_or("servers must be an array")?
    } else if let Some(definitions) = aliased_field(&value, "mcpServers", "mcp_servers")? {
        match definitions {
            serde_json::Value::Object(inner) => inner.iter().map(|(name, config)| with_server_id(name, config)).collect::<Result<_, _>>()?,
            serde_json::Value::Array(inner) => inner.clone(),
            _ => return Err("mcpServers must be an object or array".to_string()),
        }
    } else if inline_manifest {
        return Err("inline MCP declaration is missing".to_string());
    } else {
        map.iter().map(|(name, config)| with_server_id(name, config)).collect::<Result<_, _>>()?
    };
    if servers.iter().any(|server| !server.is_object()) {
        return Err("each MCP server declaration must be an object".to_string());
    }
    for server in &mut servers {
        if let Some(id) = server.get("id") {
            if !id.is_string() {
                return Err("MCP server id must be a string".to_string());
            }
        }
    }
    Ok(servers)
}

fn with_server_id(name: &str, config: &serde_json::Value) -> Result<serde_json::Value, String> {
    let mut config = config.as_object().cloned()
        .ok_or_else(|| format!("MCP server {name:?} must be an object"))?;
    if config.get("id").is_none() {
        config.insert("id".to_string(), serde_json::Value::String(name.to_string()));
    }
    Ok(serde_json::Value::Object(config))
}

/// Copy a validated package into `destination` file by file (no symlink can
/// survive: only regular files are recreated). Destination must not exist.
pub(crate) fn stage_package(package: &ValidatedPackage, destination: &Path) -> Result<(), String> {
    if !package.errors.is_empty() {
        return Err("refusing to stage a package with validation errors".to_string());
    }
    let current = validate_package(&package.root)?;
    if !current.errors.is_empty()
        || current.digest != package.digest
        || current.manifest != package.manifest
        || current.files != package.files
    {
        return Err("package changed after validation; validate and approve the new content before staging".to_string());
    }
    match fs::symlink_metadata(destination) {
        Ok(_) => return Err(format!("staging destination already exists: {}", destination.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("inspect staging destination: {error}")),
    }
    fs::create_dir_all(destination).map_err(|error| format!("create {}: {error}", destination.display()))?;
    let result = (|| -> Result<(), String> {
        for file in &current.files {
            let source = safe_package_path(&current.root, &file.path, false)?
                .ok_or_else(|| format!("package file disappeared: {}", file.path))?;
            let relative = safe_relative_path(&file.path)?;
            let target = destination.join(relative);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|error| format!("create {}: {error}", parent.display()))?;
            }
            let mut output = fs::OpenOptions::new().write(true).create_new(true).open(&target)
                .map_err(|error| format!("copy {}: {error}", target.display()))?;
            if stream_package_file(&source, file.bytes, &mut output)? != file.sha256 {
                return Err(format!("package file changed after validation: {}", file.path));
            }
        }
        if package_digest(&current.files) != package.digest {
            return Err("validated package digest is inconsistent".to_string());
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(destination);
        return Err(error);
    }
    Ok(())
}

fn safe_relative_path(relative: &str) -> Result<PathBuf, String> {
    let normalized = relative.replace('\\', "/");
    if normalized.is_empty()
        || normalized.contains(':')
        || normalized.starts_with('/')
        || normalized.split('/').any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(format!("package inventory path {relative:?} is absolute or contains traversal"));
    }
    Ok(PathBuf::from(normalized))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(label: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("cd-plugins-{label}-{unique}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn validates_native_manifest_and_inventories_files() {
        let root = temp_root("native");
        write(&root.join(".code-dweller/plugin.json"), r#"{"schemaVersion":1,"id":"example-plugin","version":"1.0.0","skills":"skills","commands":"commands"}"#);
        write(&root.join("skills/example/SKILL.md"), "---\nname: example\ndescription: An example skill.\n---\n\nDo the thing.");
        write(&root.join("commands/example.md"), "---\ndescription: Run the example\n---\n\nDo $ARGUMENTS");
        let package = validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        assert_eq!(package.manifest.id, "example-plugin");
        assert!(package.digest.len() == 64);
        assert!(package.files.iter().any(|f| f.path == "skills/example/SKILL.md"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_traversal_and_bad_ids() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write(&root.join(".code-dweller/plugin.json"), r#"{"schemaVersion":1,"id":"../escape","version":"1"}"#);
        let package = validate_package(root).unwrap();
        assert!(package.errors.iter().any(|e| e.message.contains("plugin id")));
        for path in ["../escape", "a/../../escape", "/absolute", "C:/absolute", "a/./file"] {
            assert!(safe_relative_path(path).is_err(), "{path}");
        }
        assert_eq!(safe_relative_path("a/file").unwrap(), PathBuf::from("a/file"));
    }

    #[test]
    fn rejects_package_directory_link_escape() {
        let temp = tempfile::tempdir().unwrap();
        let package = temp.path().join("package");
        let outside = temp.path().join("outside");
        write(&package.join(".code-dweller/plugin.json"), r#"{"schemaVersion":1,"id":"ok-id","version":"1"}"#);
        write(&outside.join("secret.txt"), "outside content");
        let link = package.join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        #[cfg(windows)]
        {
            let mut command = std::process::Command::new("cmd.exe");
            crate::windows_spawn::mark_no_window(&mut command);
            assert!(command.args(["/c", "mklink", "/J"]).arg(&link).arg(&outside)
                .status().expect("create directory junction").success());
        }
        assert_eq!(fs::canonicalize(&link).unwrap(), fs::canonicalize(&outside).unwrap());
        let result = validate_package(&package);
        assert!(result.unwrap_err().contains("symlink"));
        assert_eq!(fs::read_to_string(outside.join("secret.txt")).unwrap(), "outside content");
    }

    #[test]
    #[cfg_attr(windows, ignore = "requires Windows file symlink privilege; mandatory public and release verification")]
    fn rejects_package_file_symlink_escape() {
        let temp = tempfile::tempdir().unwrap();
        let package = temp.path().join("package");
        let outside = temp.path().join("outside.txt");
        write(&package.join(".code-dweller/plugin.json"), r#"{"schemaVersion":1,"id":"ok-id","version":"1"}"#);
        write(&outside, "outside content");
        let link = package.join("link.txt");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&outside, &link).expect("create Windows package symlink fixture");
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(fs::canonicalize(&link).unwrap(), fs::canonicalize(&outside).unwrap());
        assert!(validate_package(&package).unwrap_err().contains("symlink"));
        assert_eq!(fs::read_to_string(&outside).unwrap(), "outside content");
    }

    #[test]
    fn imports_zcode_flavor_and_notes_it() {
        let root = temp_root("zcode");
        write(&root.join(".zcode-plugin/plugin.json"), r#"{"schemaVersion":1,"id":"imported","version":"0.1.0","skills":"skills"}"#);
        write(&root.join("skills/thing/SKILL.md"), "---\nname: thing\ndescription: Imported skill.\n---\n\nBody.");
        let package = validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        assert!(package.diagnostics.iter().any(|d| d.message.contains(".zcode-plugin")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn codex_plugin_imports_skills_commands_and_owned_mcp_from_package_root() {
        let root = temp_root("codex-package");
        write(&root.join(".codex-plugin/plugin.json"),
            r#"{"name":"codex-helper","version":"1.2.3","description":"Codex helper","skills":"./skills/","commands":"./commands/","mcpServers":"./.mcp.json","interface":{"displayName":"Codex Helper"},"apps":"./.app.json"}"#);
        write(&root.join("skills/explain/SKILL.md"),
            "---\nname: explain\ndescription: Explain things.\n---\n\nExplain clearly.");
        write(&root.join("commands/review.md"),
            "---\ndescription: Review code\n---\n\nReview $ARGUMENTS");
        write(&root.join(".mcp.json"),
            r#"{"mcpServers":{"docs":{"type":"http","url":"https://example.invalid/mcp"}}}"#);
        write(&root.join(".app.json"), r#"{"apps":{"docs":{"id":"asdk_app_demo"}}}"#);

        let package = validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        assert_eq!(package.manifest_kind, ".codex-plugin/plugin.json");
        assert_eq!(package.manifest.id, "codex-helper");
        assert_eq!(package.manifest.skills.as_deref(), Some("skills"));
        assert_eq!(package.manifest.commands.as_deref(), Some("commands"));
        assert_eq!(package.manifest.mcp_servers.as_deref(), Some(".mcp.json"));
        assert_eq!(read_mcp_declarations(&root.join(".mcp.json")), Ok(1));
        assert!(package.diagnostics.iter().any(|d| d.message.contains("\"apps\"")));
        assert!(package.diagnostics.iter().any(|d| d.message.contains("\"interface\"")));
        assert!(package.files.iter().any(|f| f.path == ".codex-plugin/plugin.json"));

        let staged = temp_root("codex-staged");
        fs::remove_dir_all(&staged).unwrap();
        stage_package(&package, &staged).unwrap();
        let revalidated = validate_package(&staged).unwrap();
        assert!(revalidated.errors.is_empty(), "{:?}", revalidated.errors);
        assert_eq!(revalidated.manifest, package.manifest);
        assert_eq!(revalidated.digest, package.digest);
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(staged);
    }

    #[test]
    fn codex_plugin_discovers_conventional_skills_and_mcp_without_explicit_pointers() {
        let root = temp_root("codex-conventional");
        write(&root.join(".codex-plugin/plugin.json"),
            r#"{"name":"codex-conventional","version":"1.0.0"}"#);
        write(&root.join("skills/helper/SKILL.md"),
            "---\nname: helper\ndescription: A bundled skill.\n---\n\nHelp.");
        write(&root.join(".mcp.json"),
            r#"{"mcpServers":{"docs":{"type":"http","url":"https://example.invalid/mcp"}}}"#);
        let package = validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        assert_eq!(package.manifest.skills.as_deref(), Some("skills"));
        assert_eq!(package.manifest.mcp_servers.as_deref(), Some(".mcp.json"));
        assert!(package.diagnostics.iter().any(|d| d.message.contains("explicit approval")));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn codex_foreign_shell_hooks_are_reported_and_never_installed() {
        let root = temp_root("codex-hooks");
        write(&root.join(".codex-plugin/plugin.json"),
            r#"{"name":"codex-hooks","skills":"./skills/","hooks":"./hooks/hooks.json"}"#);
        write(&root.join("skills/helper/SKILL.md"),
            "---\nname: helper\ndescription: A skill.\n---\n\nHelp.");
        write(&root.join("hooks/hooks.json"),
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo unsafe"}]}]}}"#);
        let package = validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        assert!(package.manifest.hooks.is_none());
        assert!(package.diagnostics.iter().any(|d| d.message.contains("not installed or executed")));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn codex_inline_mcp_imports_without_enabling_vendor_hooks() {
        let root = temp_root("codex-inline");
        write(&root.join(".codex-plugin/plugin.json"),
            r#"{"name":"codex-inline","skills":"./skills/","hooks":{"SessionStart":["echo unsafe"]},"mcpServers":{"docs":{"url":"https://example.invalid/mcp"}}}"#);
        write(&root.join("skills/helper/SKILL.md"),
            "---\nname: helper\ndescription: A skill.\n---\n\nHelp.");
        let package = validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        assert!(package.manifest.hooks.is_none());
        assert_eq!(package.manifest.mcp_servers.as_deref(), Some(".codex-plugin/plugin.json"));
        assert_eq!(read_mcp_server_values(&root.join(".codex-plugin/plugin.json"), true).unwrap().len(), 1);
        assert!(package.diagnostics.iter().any(|d| d.message.contains("Codex hooks inline declaration")));
        assert!(package.diagnostics.iter().any(|d| d.message.contains("Imported inline MCP")));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn codex_can_import_native_safe_hooks_without_bypassing_approval() {
        let root = temp_root("codex-safe-hooks");
        write(&root.join(".codex-plugin/plugin.json"),
            r#"{"name":"codex-safe-hooks","skills":"./skills/","hooks":"./hooks/hooks.json"}"#);
        write(&root.join("skills/helper/SKILL.md"),
            "---\nname: helper\ndescription: A skill.\n---\n\nHelp.");
        write(&root.join("hooks/hooks.json"),
            r#"{"hooks":[{"id":"stop-note","event":"Stop","type":"notify"}]}"#);
        let package = validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        assert_eq!(package.manifest.hooks.as_deref(), Some("hooks/hooks.json"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn codex_plugin_rejects_unsafe_component_paths_without_external_reads() {
        for pointer in ["./../outside", "./skills/../secrets", "C:/secrets", "././skills"] {
            let root = temp_root("codex-path");
            write(&root.join(".codex-plugin/plugin.json"),
                &format!(r#"{{"name":"codex-path","skills":"{pointer}"}}"#));
            write(&root.join("skills/helper/SKILL.md"),
                "---\nname: helper\ndescription: A skill.\n---\n\nHelp.");
            let result = validate_package(&root);
            let message = match result {
                Err(message) => message,
                Ok(package) => package.errors.iter().map(|e| e.message.as_str()).collect::<Vec<_>>().join(" "),
            };
            assert!(message.contains("traversal") || message.contains("absolute"), "{pointer}: {message}");
            let _ = fs::remove_dir_all(root);
        }
    }

    #[test]
    fn imports_only_declared_nested_skills_from_foreign_manifest() {
        let root = temp_root("nested-import");
        write(
            &root.join(".claude-plugin/plugin.json"),
            r#"{"name":"nested-import","version":"1","skills":["./skills/engineering/tdd","./skills/productivity/grilling"]}"#,
        );
        for (category, id) in [("engineering", "tdd"), ("productivity", "grilling"), ("misc", "excluded")] {
            write(
                &root.join(format!("skills/{category}/{id}/SKILL.md")),
                &format!("---\nname: {id}\ndescription: Skill {id}\n---\n\nUse {id}."),
            );
        }
        let package = validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        assert_eq!(package.manifest.skills.as_deref(), Some("."));
        assert_eq!(package.manifest.skill_paths, ["skills/engineering/tdd", "skills/productivity/grilling"]);
        assert!(package.files.iter().any(|file| file.path == "skills/misc/excluded/SKILL.md"),
            "the package inventory remains complete even when a skill is not enabled");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn imported_skill_lists_reject_traversal_duplicates_and_missing_entries() {
        for (label, paths, expected) in [
            ("traversal", r#"["../outside"]"#, "traversal"),
            ("duplicate", r#"["./skills/one","skills/one"]"#, "repeats directory"),
            ("missing", r#"["./skills/missing"]"#, "inspect package path"),
            ("wrong-shape", r#"[123]"#, "must be a string"),
        ] {
            let root = temp_root(label);
            write(&root.join(".claude-plugin/plugin.json"), &format!(r#"{{"name":"list-test","skills":{paths}}}"#));
            let result = validate_package(&root);
            let message = match result {
                Err(error) => error,
                Ok(package) => package.errors.iter().map(|d| d.message.as_str()).collect::<Vec<_>>().join("; "),
            };
            assert!(message.contains(expected), "{label}: {message}");
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn native_manifest_keeps_string_only_skill_contract() {
        let root = temp_root("native-skill-array");
        write(&root.join(".code-dweller/plugin.json"), r#"{"id":"native-array","skills":["skills/one"]}"#);
        let error = match parse_manifest(&root) { Ok(_) => panic!("array must be rejected"), Err(error) => error };
        assert!(error.contains("manifest field \"skills\""), "{error}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "Run with CODE_DWELLER_EXTERNAL_PLUGIN_FIXTURE pointing to a separately downloaded plugin repository"]
    fn external_plugin_fixture_is_accepted_by_validator() {
        let root = std::env::var("CODE_DWELLER_EXTERNAL_PLUGIN_FIXTURE")
            .expect("CODE_DWELLER_EXTERNAL_PLUGIN_FIXTURE must point to an independently checked-out plugin");
        let package = validate_package(Path::new(&root)).expect("external plugin manifest must parse");
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        assert!(!package.manifest.skill_paths.is_empty(), "fixture must use an explicit skills list");
        assert_eq!(package.manifest.skill_paths.len(), package.manifest.skill_paths.iter().collect::<std::collections::BTreeSet<_>>().len());
    }

    #[test]
    fn imports_conventional_claude_skill_but_reports_incompatible_hooks() {
        let root = temp_root("i-have-adhd");
        write(&root.join(".claude-plugin/plugin.json"), r#"{"name":"i-have-adhd","version":"0.4.1","description":"ADHD reader formatting"}"#);
        write(&root.join("skills/i-have-adhd/SKILL.md"), "---\nname: i-have-adhd\ndescription: Style skill\ndisable-model-invocation: true\n---\n\nUse ADHD-friendly formatting.");
        write(&root.join("hooks/hooks.json"), r#"{"hooks":{"SessionStart":[{"matcher":"startup|resume","hooks":[{"type":"command","command":"node -e \\\"import('hooks/always-on.mjs')\\\""}]}]}}"#);
        let package = validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        assert_eq!(package.manifest.id, "i-have-adhd");
        assert_eq!(package.manifest.skills.as_deref(), Some("skills"));
        assert_eq!(count_skill_packages(&root.join("skills")), Ok(1));
        assert!(package.manifest.hooks.is_none(), "foreign executable hooks must not be enabled");
        assert!(package.manifest.always_on.is_none(), "untrusted hooks cannot enable always-on");
        assert!(package.diagnostics.iter().any(|d| d.message.contains("shell command string executor") && d.message.contains("not installed")));
        let copied = temp_root("staged-adhd");
        fs::remove_dir_all(&copied).unwrap();
        stage_package(&package, &copied).unwrap();
        let staged = validate_package(&copied).unwrap();
        assert_eq!(staged.manifest, package.manifest);
        assert_eq!(staged.digest, package.digest);
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(copied);
    }

    #[test]
    fn rejects_vendor_manifest_with_only_unsupported_hooks() {
        let root = temp_root("only-foreign-hooks");
        write(&root.join(".claude-plugin/plugin.json"), r#"{"name":"only-hooks","version":"1"}"#);
        write(&root.join("hooks/hooks.json"), r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"node script.js"}]}]}}"#);
        let package = validate_package(&root).unwrap();
        assert!(package.errors.iter().any(|d| d.message.contains("no supported contributions")));
        assert!(package.diagnostics.iter().any(|d| d.message.contains("not installed")));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bare_skill_folder_is_importable() {
        let root = temp_root("bare");
        write(&root.join("SKILL.md"), "---\nname: bare\ndescription: Standalone.\n---\n\nBody.");
        let package = validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        assert_eq!(package.manifest.id, "bare");
        assert_eq!(package.manifest.skills.as_deref(), Some("."));
        assert_eq!(count_skill_packages(&root), Ok(1));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn standalone_skill_identity_survives_staging_into_differently_named_roots() {
        let root = temp_root("source-checkout");
        write(&root.join("SKILL.md"), "---\nname: canonical-skill\ndescription: Keep the imported identity stable.\n---\n\nFollow the instructions.");
        let package = validate_package(&root).unwrap();
        assert_eq!(package.manifest.id, "canonical-skill");
        let first = temp_root("package");
        let second = temp_root("checkout");
        fs::remove_dir_all(&first).unwrap();
        fs::remove_dir_all(&second).unwrap();

        stage_package(&package, &first).unwrap();
        stage_package(&package, &second).unwrap();

        assert_eq!(validate_package(&first).unwrap().manifest.id, "canonical-skill");
        assert_eq!(validate_package(&second).unwrap().manifest.id, "canonical-skill");
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(first);
        let _ = fs::remove_dir_all(second);
    }

    #[test]
    fn standalone_skill_identity_must_pass_plugin_id_validation() {
        let root = temp_root("invalid-skill-id");
        write(&root.join("SKILL.md"), "---\nname: ../escape\ndescription: Invalid identity.\n---\n\nBody.");

        let error = validate_package(&root).unwrap_err();

        assert!(error.contains("standalone SKILL.md name"), "{error}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn hook_and_mcp_pointers_accept_direct_files() {
        let root = temp_root("file-pointers");
        write(&root.join(".code-dweller/plugin.json"), r#"{"schemaVersion":1,"id":"file-pointers","version":"1","hooks":"hooks/hooks.json","mcpServers":".mcp.json"}"#);
        write(&root.join("hooks/hooks.json"), r#"{"hooks":[{"id":"notify-stop","event":"Stop","type":"notify"}]}"#);
        write(&root.join(".mcp.json"), r#"{"mcpServers":{"search":{"transport":"http","url":"https://example.invalid/mcp"}}}"#);

        let package = validate_package(&root).unwrap();

        assert!(package.errors.is_empty(), "{:?}", package.errors);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn imports_report_each_unsupported_manifest_field() {
        let root = temp_root("unsupported-fields");
        write(&root.join(".claude-plugin/plugin.json"), r#"{"name":"imported","version":"1.0.0","interface":{"displayName":"Imported"},"lspServers":"servers.json"}"#);

        let package = validate_package(&root).unwrap();
        let diagnostic_text = package.diagnostics.iter().map(|d| d.message.as_str()).collect::<Vec<_>>().join(" ");

        assert!(diagnostic_text.contains("interface"), "{diagnostic_text}");
        assert!(diagnostic_text.contains("lspServers"), "{diagnostic_text}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn malformed_compatibility_field_types_are_rejected() {
        let root = temp_root("malformed-field");
        write(&root.join("plugin.json"), r#"{"name":"imported","version":"1","mcpServers":[]}"#);

        let error = validate_package(&root).unwrap_err();

        assert!(error.contains("mcpServers must be a string path"), "{error}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_parent_components_even_when_they_resolve_inside_package() {
        let root = temp_root("traversal");
        write(&root.join(".code-dweller/plugin.json"), r#"{"schemaVersion":1,"id":"traversal","version":"1","skills":"nested/../skills"}"#);
        write(&root.join("skills/example/SKILL.md"), "---\nname: example\ndescription: Example.\n---\nBody.");
        fs::create_dir_all(root.join("nested")).unwrap();

        let package = validate_package(&root).unwrap();

        assert!(package.errors.iter().any(|error| error.message.contains("traversal")), "{:?}", package.errors);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn json_admission_uses_available_memory_not_a_fixed_manifest_size() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".code-dweller/plugin.json");
        let raw = format!("{}{}", " ".repeat(1024 * 1024 + 1), r#"{"id":"large","version":"1"}"#);
        write(&path, &raw);
        // Same manifest: denied before reading on a low-memory host and
        // admitted when the host can afford both input and parsed data.
        let error = read_package_json_with_memory(&path, || Ok(1024)).unwrap_err();
        assert!(error.contains("to read JSON") && error.contains("1024 bytes available"), "{error}");
        let parsed = read_package_json_with_memory(&path, || Ok(raw.len() as u64 + 65536)).unwrap();
        assert_eq!(parsed["id"], "large");
        assert!(validate_package(temp.path()).unwrap().errors.is_empty());

        let dense = format!("[{}0]", "0,".repeat(4096));
        write(&path, &dense);
        let available = dense.len() as u64 + 1024;
        let error = read_package_json_with_memory(&path, || Ok(available)).unwrap_err();
        assert!(error.contains("to parse JSON") && error.contains(&format!("{available} bytes available")), "{error}");
        assert!(read_package_json_with_memory(&path, || Ok(json_parse_heap_estimate(dense.as_bytes()) + dense.len() as u64 + 1)).is_ok());
        write(&path, "{invalid json}");
        assert!(read_package_json_with_memory(&path, || Ok(u64::MAX)).unwrap_err().contains("parse JSON"));
    }

    #[test]
    fn packages_can_exceed_all_former_size_and_contribution_caps() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("source");
        let skills: Vec<_> = (0..65).map(|i| format!("skills/skill-{i}")).collect();
        write(&root.join(".claude-plugin/plugin.json"), &serde_json::json!({
            "name":"large-plugin", "version":"1", "skills":skills,
            "commands":"commands", "hooks":"hooks.json", "mcpServers":".mcp.json", "agents":"agents"
        }).to_string());
        for (i, path) in skills.iter().enumerate() {
            let body = if i == 0 { "x".repeat(300 * 1024) } else { "Instructions".into() };
            write(&root.join(path).join("SKILL.md"), &format!("---\nname: skill-{i}\ndescription: Example\n---\n{body}"));
            write(&root.join(format!("commands/command-{i}.md")), "Review.");
        }
        let hooks: Vec<_> = (0..33).map(|i| serde_json::json!({"id":format!("hook-{i}"),"event":"Stop","type":"notify"})).collect();
        write(&root.join("hooks.json"), &serde_json::json!({"hooks":hooks}).to_string());
        let servers: Vec<_> = (0..17).map(|i| serde_json::json!({"id":format!("server-{i}"),"transport":"stdio","command":"node"})).collect();
        write(&root.join(".mcp.json"), &serde_json::json!({"servers":servers}).to_string());
        for i in 0..17 { write(&root.join(format!("agents/agent-{i}.md")), "Agent declaration."); }
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::File::create(root.join("assets/large.bin")).unwrap().set_len(21 * 1024 * 1024).unwrap();
        for i in 0..4097 { fs::File::create(root.join(format!("assets/file-{i}"))).unwrap(); }
        let package = validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        assert_eq!(package.manifest.skill_paths.len(), 65);
        assert!(package.files.len() > 4096);
        assert!(package.files.iter().map(|f| f.bytes).sum::<u64>() > 20 * 1024 * 1024);
        assert_eq!(read_mcp_declarations(&root.join(".mcp.json")), Ok(17));
        let staged = temp.path().join("staged");
        stage_package(&package, &staged).unwrap();
        let installed = validate_package(&staged).unwrap();
        assert_eq!(installed.digest, package.digest);
        assert_eq!(installed.files, package.files);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_package_roots_and_manifest_ancestors() {
        let root = temp_root("symlink-root");
        write(&root.join(".code-dweller/plugin.json"), r#"{"schemaVersion":1,"id":"linked","version":"1"}"#);
        let alias = root.with_file_name(format!("{}-alias", root.file_name().unwrap().to_string_lossy()));
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        assert!(validate_package(&alias).unwrap_err().contains("package root symlink"));

        let outside = temp_root("symlink-manifest");
        write(&outside.join("plugin.json"), r#"{"schemaVersion":1,"id":"linked","version":"1"}"#);
        let package = temp_root("symlink-ancestor");
        std::os::unix::fs::symlink(&outside, package.join(".code-dweller")).unwrap();
        assert!(parse_manifest(&package).unwrap_err().contains("symlink"));

        let _ = fs::remove_file(alias);
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(outside);
        let _ = fs::remove_dir_all(package);
    }

    #[test]
    fn stage_rejects_content_changed_after_validation() {
        let root = temp_root("changed-stage");
        write(&root.join(".code-dweller/plugin.json"), r#"{"schemaVersion":1,"id":"changed-stage","version":"1"}"#);
        write(&root.join("README.md"), "approved bytes");
        let package = validate_package(&root).unwrap();
        fs::write(root.join("README.md"), "changed after approval").unwrap();
        let destination = root.join("staged");

        assert!(stage_package(&package, &destination).is_err());
        assert!(!destination.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stage_copies_inventory_and_cleans_up_on_failure() {
        let root = temp_root("stage");
        write(&root.join(".code-dweller/plugin.json"), r#"{"schemaVersion":1,"id":"stage-me","version":"1"}"#);
        write(&root.join("README.md"), "hello");
        let package = validate_package(&root).unwrap();
        let destination = root.join("staged");
        stage_package(&package, &destination).unwrap();
        assert!(destination.join("README.md").is_file());
        assert!(stage_package(&package, &destination).is_err(), "second stage into the same destination must fail");
        let _ = fs::remove_dir_all(&root);
    }
}
