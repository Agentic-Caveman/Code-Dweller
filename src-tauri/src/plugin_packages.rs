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
// (they can escape containment), file and total size caps are enforced, ids
// are charset-checked so they can never traverse out of `plugins/`, and every
// declared component directory must exist and be a directory. Nothing in a
// package executes merely by being installed — executable hooks additionally
// require per-content approval handled by the registry layer.
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};

/// Per-file cap inside a package. The skill entry point has its own tighter cap.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_SKILL_BYTES: u64 = 256 * 1024;
/// Whole-package ceiling, installed from any source.
const MAX_PACKAGE_BYTES: u64 = 20 * 1024 * 1024;
const MAX_PACKAGE_FILES: usize = 4096;
const MAX_SKILLS: usize = 64;
const MAX_COMMANDS: usize = 64;
const MAX_HOOKS: usize = 32;
const MAX_MCP_SERVERS: usize = 16;
const MAX_AGENTS: usize = 16;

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
        let bytes = read_bounded_file(&path, MAX_FILE_BYTES)?;
        let raw = String::from_utf8(bytes).map_err(|error| format!("manifest {relative} is not UTF-8: {error}"))?;
        let mut value: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|error| format!("parse {relative}: {error}"))?;
        let is_codex = *relative == ".codex-plugin/plugin.json";
        let mut diagnostics = Vec::new();
        if is_codex {
            // Some Codex packages embed hooks or MCP declarations directly.
            // The importer accepts only safe, file-backed components. Preserve
            // these incompatibilities as inspection diagnostics instead of
            // rejecting an otherwise usable skill package.
            for field in ["hooks", "mcpServers", "mcp_servers", "commands", "agents"] {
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
        let (mut manifest, mut mapped_diagnostics) = manifest_from_json(&value, *relative != ".code-dweller/plugin.json")?;
        diagnostics.append(&mut mapped_diagnostics);
        if *relative == ".codex-plugin/plugin.json" {
            // Codex resolves ./ paths from the package root, not from
            // .codex-plugin/. Normalize only the documented leading ./ and
            // trailing /; the containment validator still rejects traversal.
            for (field, pointer) in [
                ("skills", &mut manifest.skills),
                ("commands", &mut manifest.commands),
                ("hooks", &mut manifest.hooks),
                ("mcpServers", &mut manifest.mcp_servers),
                ("agents", &mut manifest.agents),
            ] {
                if let Some(path) = pointer {
                    *path = codex_package_pointer(path, field)?;
                }
            }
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
                    let raw = read_bounded_file(&hooks_file, MAX_FILE_BYTES)?;
                    let hooks: serde_json::Value = serde_json::from_slice(&raw)
                        .map_err(|error| format!("parse imported hooks/hooks.json: {error}"))?;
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
        let raw = String::from_utf8(read_bounded_file(&path, MAX_SKILL_BYTES)?)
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

fn codex_package_pointer(pointer: &str, field: &str) -> Result<String, String> {
    // Strip only the *single* conventional prefix. Other dot components,
    // traversal and absolute paths must remain visible to validation.
    let normalized = pointer.strip_prefix("./").unwrap_or(pointer).trim_end_matches('/');
    if normalized.is_empty() || normalized == "." {
        return Err(format!("Codex {field} pointer {pointer:?} must name a package component"));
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

fn read_bounded_file(path: &Path, cap: u64) -> Result<Vec<u8>, String> {
    let file = fs::File::open(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    let metadata = file.metadata().map_err(|error| format!("stat {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if metadata.len() > cap {
        return Err(format!("{} exceeds {cap} byte cap", path.display()));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(cap.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    if bytes.len() as u64 > cap {
        return Err(format!("{} exceeds {cap} byte cap", path.display()));
    }
    if bytes.len() as u64 != metadata.len() {
        return Err(format!("{} changed while being read", path.display()));
    }
    Ok(bytes)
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
fn manifest_from_json(value: &serde_json::Value, imported: bool) -> Result<(PluginManifest, Vec<PackageDiagnostic>), String> {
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
            if paths.is_empty() || paths.len() > MAX_SKILLS {
                return Err(format!("imported skills list must contain 1-{MAX_SKILLS} directories"));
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
    let mcp_servers = aliased_field(value, "mcpServers", "mcp_servers")?
        .map(|value| value.as_str().map(str::to_string).ok_or("manifest field mcpServers must be a string path"))
        .transpose()?;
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
    let diagnostics = value.as_object().into_iter().flat_map(|fields| fields.keys())
        .filter(|field| !supported.contains(&field.as_str()))
        .map(|field| PackageDiagnostic {
            severity: "note",
            message: format!("unsupported manifest field {field:?} is ignored"),
        })
        .collect();
    Ok((manifest, diagnostics))
}

/// Walk `dir` collecting every regular file (relative, forward-slashed).
/// Rejects symlinks outright — a package that links outside itself can
/// smuggle content past the digest and the size caps.
fn collect_files(
    dir: &Path,
    base: &Path,
    out: &mut Vec<PackageFile>,
    total: &mut u64,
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
            // Never copy mutable plugin data or VCS noise into an install.
            let name = child.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, ".git" | "node_modules" | ".code-dweller-data") {
                continue;
            }
            collect_files(&child, base, out, total)?;
        } else if file_type.is_file() {
            if out.len() >= MAX_PACKAGE_FILES {
                return Err(format!("package exceeds {MAX_PACKAGE_FILES} file cap"));
            }
            let relative = child.strip_prefix(base).map_err(|error| error.to_string())?;
            let relative_string = relative.to_str().ok_or_else(|| "package contains a non-UTF-8 path".to_string())?
                .replace('\\', "/");
            let file_cap = if child.file_name().and_then(|name| name.to_str()) == Some("SKILL.md") {
                MAX_SKILL_BYTES
            } else {
                MAX_FILE_BYTES
            };
            let content = read_bounded_file(&child, file_cap)?;
            let bytes = content.len() as u64;
            if bytes != meta.len() {
                return Err(format!("{} changed while being inventoried", relative.display()));
            }
            *total = total.checked_add(bytes).ok_or("package size overflow")?;
            if *total > MAX_PACKAGE_BYTES {
                return Err("package exceeds 20 MiB cap".to_string());
            }
            let mut hasher = Sha256::new();
            hasher.update(&content);
            out.push(PackageFile {
                path: relative_string,
                bytes,
                sha256: format!("{:x}", hasher.finalize()),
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
                let content = String::from_utf8(read_bounded_file(&path.join("SKILL.md"), MAX_SKILL_BYTES)?)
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
                if count > MAX_SKILLS {
                    errors.push(PackageDiagnostic {
                        severity: "error",
                        message: format!("package declares {count} skills (cap {MAX_SKILLS})"),
                    });
                }
            }
            Err(error) => errors.push(PackageDiagnostic { severity: "error", message: error }),
        }
    }
    if let Some(dir) = &commands_dir {
        match count_command_files(dir) {
            Ok(count) if count > MAX_COMMANDS => errors.push(PackageDiagnostic {
                severity: "error",
                message: format!("package declares {count} commands (cap {MAX_COMMANDS})"),
            }),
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
                Ok(declarations) => {
                    if declarations.len() > MAX_HOOKS {
                        errors.push(PackageDiagnostic {
                            severity: "error",
                            message: format!("package declares {} hooks (cap {MAX_HOOKS})", declarations.len()),
                        });
                    }
                }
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
            match read_mcp_declarations(&mcp_file) {
                Ok(servers) => {
                    if servers > MAX_MCP_SERVERS {
                        errors.push(PackageDiagnostic {
                            severity: "error",
                            message: format!("package declares {servers} MCP servers (cap {MAX_MCP_SERVERS})"),
                        });
                    }
                }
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
                if count > MAX_AGENTS {
                    errors.push(PackageDiagnostic {
                        severity: "error",
                        message: format!("package declares {count} agents (cap {MAX_AGENTS})"),
                    });
                }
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
    let mut total = 0u64;
    collect_files(&root, &root, &mut files, &mut total)?;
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
pub(crate) fn read_mcp_declarations(path: &Path) -> Result<usize, String> {
    Ok(read_mcp_server_values(path)?.len())
}

/// Read the MCP server definitions from a package's declaration file into
/// `McpServerConfig`-shaped JSON values (id/name/transport/command/args/env/
/// url/enabled), so the MCP manager can own registration.
pub(crate) fn read_mcp_server_values(path: &Path) -> Result<Vec<serde_json::Value>, String> {
    let raw = String::from_utf8(read_bounded_file(path, MAX_FILE_BYTES)?)
        .map_err(|error| format!("MCP declaration file is not UTF-8: {error}"))?;
    let value: serde_json::Value = serde_json::from_str(&raw).map_err(|error| error.to_string())?;
    let map = value.as_object().ok_or("MCP declaration file must be a JSON object")?;
    let mut servers = if let Some(list) = map.get("servers") {
        list.as_array().cloned().ok_or("servers must be an array")?
    } else if let Some(definitions) = map.get("mcpServers") {
        match definitions {
            serde_json::Value::Object(inner) => inner.iter().map(|(name, config)| with_server_id(name, config)).collect::<Result<_, _>>()?,
            serde_json::Value::Array(inner) => inner.clone(),
            _ => return Err("mcpServers must be an object or array".to_string()),
        }
    } else {
        map.iter().map(|(name, config)| with_server_id(name, config)).collect::<Result<_, _>>()?
    };
    if servers.iter().any(|server| !server.is_object()) {
        return Err("each MCP server declaration must be an object".to_string());
    }
    if servers.len() > MAX_MCP_SERVERS {
        return Err(format!("package declares {} MCP servers (cap {MAX_MCP_SERVERS})", servers.len()));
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
            let source_bytes = read_bounded_file(&source, file.bytes.max(1))?;
            let mut hasher = Sha256::new();
            hasher.update(&source_bytes);
            if source_bytes.len() as u64 != file.bytes || format!("{:x}", hasher.finalize()) != file.sha256 {
                return Err(format!("package file changed after validation: {}", file.path));
            }
            let relative = safe_relative_path(&file.path)?;
            let target = destination.join(relative);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|error| format!("create {}: {error}", parent.display()))?;
            }
            fs::write(&target, source_bytes).map_err(|error| format!("copy {}: {error}", file.path))?;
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
    fn rejects_traversal_symlinks_and_bad_ids() {
        let root = temp_root("reject");
        write(&root.join(".code-dweller/plugin.json"), r#"{"schemaVersion":1,"id":"../escape","version":"1"}"#);
        let package = validate_package(&root).unwrap();
        assert!(package.errors.iter().any(|e| e.message.contains("plugin id")));

        // Symlink escape attempt.
        let root2 = temp_root("symlink");
        write(&root2.join(".code-dweller/plugin.json"), r#"{"schemaVersion":1,"id":"ok-id","version":"1"}"#);
        write(&root2.join("real.txt"), "outside content");
        #[cfg(unix)]
        std::os::unix::fs::symlink("../real.txt", root2.join("link.txt")).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file("../real.txt", root2.join("link.txt")).ok();
        let package = validate_package(&root2).unwrap();
        assert!(
            package.errors.iter().any(|e| e.message.contains("symlink"))
                || package.files.iter().all(|f| f.path != "link.txt"),
            "symlinked file must never enter the inventory: {:?} / {:?}",
            package.errors,
            package.files
        );
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&root2);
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
    fn codex_inline_vendor_components_do_not_block_usable_skills() {
        let root = temp_root("codex-inline");
        write(&root.join(".codex-plugin/plugin.json"),
            r#"{"name":"codex-inline","skills":"./skills/","hooks":{"SessionStart":["echo unsafe"]},"mcpServers":{"docs":{"url":"https://example.invalid/mcp"}}}"#);
        write(&root.join("skills/helper/SKILL.md"),
            "---\nname: helper\ndescription: A skill.\n---\n\nHelp.");
        let package = validate_package(&root).unwrap();
        assert!(package.errors.is_empty(), "{:?}", package.errors);
        assert!(package.manifest.hooks.is_none());
        assert!(package.manifest.mcp_servers.is_none());
        assert!(package.diagnostics.iter().any(|d| d.message.contains("Codex hooks inline declaration")));
        assert!(package.diagnostics.iter().any(|d| d.message.contains("Codex mcpServers inline declaration")));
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
    fn rejects_skill_entry_points_over_the_package_cap() {
        let root = temp_root("large-skill");
        write(&root.join(".code-dweller/plugin.json"), r#"{"schemaVersion":1,"id":"large-skill","version":"1","skills":"skills"}"#);
        fs::create_dir_all(root.join("skills/large")).unwrap();
        fs::write(root.join("skills/large/SKILL.md"), vec![b'x'; MAX_SKILL_BYTES as usize + 1]).unwrap();

        assert!(validate_package(&root).unwrap_err().contains("byte cap"));
        let _ = fs::remove_dir_all(&root);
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
