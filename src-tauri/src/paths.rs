use chrono::Local;
use serde::Serialize;
use std::{
    env,
    error::Error,
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
};
use tauri::{AppHandle, Manager};

const DATA_ROOT_ENV: &str = "CODE_DWELLER_APP_DATA_ROOT";
const SOURCE_ROOT_ENV: &str = "CODE_DWELLER_SOURCE_ROOT";

// App-data directories created on every startup. Mirrors Electron's
// `ensureAppDirectories()` directory list. Two Tauri-only directories are kept
// because Tauri features depend on them: `sessions/.trash` (session trash) and
// `voices` (TTS voice reference store). Root-level `souls` and app-data
// `the_cave` are intentionally absent: soul manifests live under `config/souls`
// and `the_cave` lives in the project root (owner decision 2026-06-04).
const APP_DATA_DIRS: &[&str] = &[
    "sessions",
    "sessions/.trash",
    "models",
    "memory",
    "knowledge",
    "knowledge/nodes",
    "skills",
    "skills/generated",
    "skills/sandbox",
    "commands",
    "plugins",
    "plugins-data",
    "snapshots",
    "logs",
    "logs/request-captures",
    "config",
    "config/souls",
    "voices",
    "boot",
    "cavemen",
    "cache",
    "cache/logos",
    "pulse",
    "tasks",
    "tasks/archive",
    "tasks/observations",
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeDwellerPaths {
    pub data_root: PathBuf,
    pub source: String,
    pub source_root: PathBuf,
    pub sessions: PathBuf,
    pub models: PathBuf,
    pub memory: PathBuf,
    pub knowledge: PathBuf,
    pub skills: PathBuf,
    /// User-owned command templates (`<name>.md`, nested dirs join with `:`).
    pub commands: PathBuf,
    /// Installed extension packages (immutable after install).
    pub plugins: PathBuf,
    /// Per-plugin mutable data, separate from the immutable package files.
    pub plugins_data: PathBuf,
    /// Builtin skill package roots, in priority order (resource dir first so a
    /// bundled build uses shipped packages; the source-tree path covers dev).
    /// Scanned after user/generated skills — a user copy shadows a builtin.
    pub builtin_skills: Vec<PathBuf>,
    pub snapshots: PathBuf,
    pub logs: PathBuf,
    pub config: PathBuf,
    pub boot: PathBuf,
    pub cavemen: PathBuf,
    pub cache: PathBuf,
    pub pulse: PathBuf,
    pub tasks: PathBuf,
    pub souls: PathBuf,
    pub the_cave: PathBuf,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BootEvent<'a> {
    event: &'a str,
    data_root: &'a str,
    data_root_source: &'a str,
    build_commit: &'static str,
    build_id: &'static str,
    timestamp: String,
}

impl CodeDwellerPaths {
    pub fn resolve(app: &AppHandle) -> Result<Self, Box<dyn Error>> {
        let (data_root, source) = match env::var(DATA_ROOT_ENV) {
            Ok(value) if !value.trim().is_empty() => {
                (PathBuf::from(value.trim()), format!("env:{DATA_ROOT_ENV}"))
            }
            // Fresh-install default: ~/.codedweller (the user's home directory),
            // matching the dev mock backend in vite.config.ts. The Tauri
            // app_data_dir (AppData\Roaming on Windows) is intentionally NOT used.
            _ => (
                app.path().home_dir()?.join(".codedweller"),
                "home:.codedweller".to_string(),
            ),
        };

        let source_root = resolve_source_root()?;

        let mut paths = Self::from_roots(data_root, source, source_root);
        // A bundled build keeps builtin skill packages under the Tauri
        // resource dir; candidates that do not exist are skipped at scan time.
        if let Ok(resource_dir) = app.path().resource_dir() {
            paths.builtin_skills.insert(
                0,
                resource_dir.join("resources").join("skills"),
            );
            paths.builtin_skills.push(resource_dir.join("skills"));
        }
        Ok(paths)
    }

    /// Maintenance constructor: build the layout for a data root only, with a
    /// placeholder source root. Used by the F3 legacy-launch disposition CLI,
    /// which touches nothing under the source root.
    pub fn for_data_root(data_root: PathBuf) -> Self {
        Self::from_roots(data_root, "maintenance".to_string(), PathBuf::from("."))
    }

    /// Build the path layout from explicit roots. `resolve()` derives the roots
    /// from env/home; this is the shared construction logic (also used by tests).
    pub(crate) fn from_roots(data_root: PathBuf, source: String, source_root: PathBuf) -> Self {
        Self {
            sessions: data_root.join("sessions"),
            models: data_root.join("models"),
            memory: data_root.join("memory"),
            knowledge: data_root.join("knowledge"),
            skills: data_root.join("skills"),
            commands: data_root.join("commands"),
            plugins: data_root.join("plugins"),
            plugins_data: data_root.join("plugins-data"),
            builtin_skills: vec![
                source_root.join("src-tauri").join("resources").join("skills"),
            ],
            snapshots: data_root.join("snapshots"),
            logs: data_root.join("logs"),
            config: data_root.join("config"),
            boot: data_root.join("boot"),
            cavemen: data_root.join("cavemen"),
            cache: data_root.join("cache"),
            pulse: data_root.join("pulse"),
            tasks: data_root.join("tasks"),
            // Soul manifests live under config/souls (parity with Electron's
            // SOULS_DIR = appPath('config', 'souls')), never a root-level dir.
            souls: data_root.join("config").join("souls"),
            // the_cave is the project-root artifact workspace, matching Electron's
            // CAVE_ROOT = PROJECT_ROOT/the_cave. It is NOT under app-data.
            the_cave: source_root.join("the_cave"),
            data_root,
            source,
            source_root,
        }
    }

    /// Clone the app-data layout while replacing the code/source working root
    /// and project artifact cave for one project-scoped operation. App data
    /// layout remains unchanged; source-relative resolution and `the_cave`
    /// move to the project root.
    #[cfg(test)]
    pub(crate) fn for_working_root(&self, working_root: PathBuf) -> Self {
        let mut scoped = self.clone();
        scoped.the_cave = working_root.join("the_cave");
        scoped.source_root = working_root;
        scoped
    }

    /// Create every app-data directory plus the project-root `the_cave`.
    /// Idempotent: missing directories are created, existing ones untouched.
    pub fn ensure_directories(&self) -> Result<(), Box<dyn Error>> {
        for relative in APP_DATA_DIRS {
            fs::create_dir_all(self.data_root.join(relative))?;
        }
        fs::create_dir_all(&self.the_cave)?;
        Ok(())
    }

    pub fn bootstrap(&self) -> Result<(), Box<dyn Error>> {
        self.ensure_directories()?;
        self.append_boot_event()?;
        Ok(())
    }

    fn append_boot_event(&self) -> Result<(), Box<dyn Error>> {
        let now = Local::now();
        let log_path = self
            .logs
            .join(format!("execution-{}.log", now.format("%Y-%m-%d")));
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)?;
        let data_root = self.data_root.to_string_lossy();
        let event = BootEvent {
            event: "boot",
            data_root: data_root.as_ref(),
            data_root_source: &self.source,
            build_commit: env!("CODE_DWELLER_BUILD_COMMIT"),
            build_id: env!("CODE_DWELLER_BUILD_ID"),
            timestamp: now.to_rfc3339(),
        };
        writeln!(file, "{}", serde_json::to_string(&event)?)?;
        Ok(())
    }
}

fn resolve_source_root() -> Result<PathBuf, Box<dyn Error>> {
    if let Ok(value) = env::var(SOURCE_ROOT_ENV) {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return normalize_source_root(PathBuf::from(trimmed));
        }
    }

    infer_source_root()
}

fn infer_source_root() -> Result<PathBuf, Box<dyn Error>> {
    #[cfg(debug_assertions)]
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        let manifest_dir = PathBuf::from(manifest_dir);
        let source_root = if manifest_dir
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == "src-tauri")
        {
            manifest_dir.parent().unwrap_or(&manifest_dir).to_path_buf()
        } else {
            manifest_dir
        };
        return normalize_source_root(source_root);
    }

    let current = env::current_dir()?;
    if current
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "src-tauri")
    {
        return normalize_source_root(current.parent().unwrap_or(&current).to_path_buf());
    }
    normalize_source_root(current)
}

fn normalize_source_root(path: PathBuf) -> Result<PathBuf, Box<dyn Error>> {
    let absolute = if path.is_absolute() {
        path
    } else {
        env::current_dir()?.join(path)
    };
    let normalized = absolute.canonicalize().unwrap_or(absolute);
    Ok(strip_windows_verbatim_prefix(normalized))
}

/// Strip Windows' `\?\` extended-length prefix from a path.
///
/// `Path::canonicalize` always returns this form on Windows, and it is the form
/// persisted roots are stored and round-trip-validated in, so it cannot simply
/// be removed at the source. But it is *not* accepted by everything: `git`
/// rejects it both as `-C <dir>` ("cannot change to '\?\E:\...'") and as a
/// positional path ("Could not access"), and `CreateProcess` rejects it as a
/// working directory (`WinError 267`). Anything handing a path to another
/// process must pass it through here first — inside the app the prefix is
/// correct, outside it is not.
#[cfg(windows)]
pub(crate) fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{stripped}"));
    }
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(stripped);
    }
    path
}

#[cfg(not(windows))]
pub(crate) fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

/// Encode a filesystem path for legacy Win32 APIs, not for a child process.
/// Keep ordinary short-path semantics and existing verbatim paths unchanged.
/// For long paths use an absolute DOS/UNC spelling without opening the
/// filesystem (in particular, do not resolve a junction into its target).
#[cfg(windows)]
pub(crate) fn windows_filesystem_wide(path: &std::path::Path) -> std::io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};
    use std::io::{Error, ErrorKind};
    let raw: Vec<u16> = path.as_os_str().encode_wide().collect();
    if raw.contains(&0) {
        return Err(Error::new(ErrorKind::InvalidInput, "NUL in filesystem path"));
    }
    let absolute = std::path::absolute(path)?;
    let absolute_wide: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    if absolute_wide.len() < 248 || raw.starts_with(&[92, 92, 63, 92]) {
        return Ok(raw.into_iter().chain(Some(0)).collect());
    }
    // A verbatim prefix changes interpretation of trailing dots/spaces and
    // DOS device names. Refuse those ambiguous long spellings rather than
    // accidentally opening a different object.
    for component in path.components().chain(absolute.components()) {
        match component {
            Component::Normal(name) => {
                let units: Vec<u16> = name.encode_wide().collect();
                let stem = name.to_string_lossy().split('.').next().unwrap_or("")
                    .trim_end_matches(' ').to_ascii_uppercase();
                let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
                    || ["COM", "LPT"].iter().any(|prefix| stem.strip_prefix(*prefix).is_some_and(|suffix|
                        matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")));
                if units.last().is_some_and(|unit| *unit == 32 || *unit == 46)
                    || units.contains(&58) || device {
                    return Err(Error::new(ErrorKind::InvalidInput, "ambiguous long-path component"));
                }
            }
            _ => {}
        }
    }
    if absolute.components().any(|component| matches!(component, Component::ParentDir | Component::CurDir)) {
        return Err(Error::new(ErrorKind::InvalidInput, "unresolved long-path traversal"));
    }
    let mut wide: Vec<u16> = match absolute.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) => r"\\?\".encode_utf16().chain(absolute_wide).collect(),
            Prefix::UNC(_, _) => r"\\?\UNC\".encode_utf16().chain(absolute_wide.into_iter().skip(2)).collect(),
            Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(_, _) => absolute_wide,
            _ => return Err(Error::new(ErrorKind::InvalidInput, "unsupported long filesystem path prefix")),
        },
        _ => return Err(Error::new(ErrorKind::InvalidInput, "absolute filesystem path required")),
    };
    wide.push(0);
    Ok(wide)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::Path,
        sync::Mutex,
        time::{SystemTime, UNIX_EPOCH},
    };

    static CURRENT_DIR_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!("code-dweller-{label}-{unique}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn normalized(path: &Path) -> String {
        path.canonicalize()
            .unwrap_or_else(|_| path.to_path_buf())
            .to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    }

    #[test]
    fn debug_fallback_uses_manifest_parent_when_process_cwd_differs() {
        let _guard = CURRENT_DIR_LOCK.lock().unwrap();
        let original_cwd = env::current_dir().unwrap();
        let unrelated_cwd = temp_dir("source-root-cwd");

        env::set_current_dir(&unrelated_cwd).unwrap();
        let resolved = infer_source_root();
        env::set_current_dir(&original_cwd).unwrap();

        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let expected = manifest_dir.parent().unwrap_or(&manifest_dir);
        assert_eq!(normalized(&resolved.unwrap()), normalized(expected));

        let _ = fs::remove_dir_all(unrelated_cwd);
    }

    #[test]
    fn source_root_env_override_does_not_move_app_data_layout() {
        let _guard = CURRENT_DIR_LOCK.lock().unwrap();
        let previous = env::var(SOURCE_ROOT_ENV).ok();
        let source_root = temp_dir("source-root-override");
        let data_root = temp_dir("app-data-root");

        env::set_var(SOURCE_ROOT_ENV, &source_root);
        let resolved_source_root = resolve_source_root().unwrap();
        match previous {
            Some(value) => env::set_var(SOURCE_ROOT_ENV, value),
            None => env::remove_var(SOURCE_ROOT_ENV),
        }

        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            resolved_source_root.clone(),
        );

        assert_eq!(normalized(&paths.data_root), normalized(&data_root));
        assert_eq!(
            normalized(&paths.models),
            normalized(&data_root.join("models"))
        );
        assert_eq!(
            normalized(&paths.sessions),
            normalized(&data_root.join("sessions"))
        );
        assert_eq!(normalized(&paths.logs), normalized(&data_root.join("logs")));
        assert_eq!(
            normalized(&paths.config),
            normalized(&data_root.join("config"))
        );
        assert_eq!(normalized(&paths.boot), normalized(&data_root.join("boot")));
        assert_eq!(
            normalized(&paths.the_cave),
            normalized(&resolved_source_root.join("the_cave"))
        );

        let _ = fs::remove_dir_all(source_root);
        let _ = fs::remove_dir_all(data_root);
    }

    #[test]
    fn for_working_root_scopes_source_root_and_the_cave_without_moving_app_data() {
        let app_data = temp_dir("app-data");
        let global_source = temp_dir("global-source");
        let project_root = temp_dir("project-root");

        let global_paths = CodeDwellerPaths::from_roots(
            app_data.clone(),
            "test".to_string(),
            global_source.clone(),
        );

        let scoped = global_paths.for_working_root(project_root.clone());

        // Project-scoped roots move to project
        assert_eq!(scoped.source_root, project_root);
        assert_eq!(scoped.the_cave, project_root.join("the_cave"));

        // App-data-backed paths remain unchanged
        assert_eq!(scoped.data_root, global_paths.data_root);
        assert_eq!(scoped.sessions, global_paths.sessions);
        assert_eq!(scoped.models, global_paths.models);
        assert_eq!(scoped.memory, global_paths.memory);
        assert_eq!(scoped.knowledge, global_paths.knowledge);
        assert_eq!(scoped.skills, global_paths.skills);
        assert_eq!(scoped.snapshots, global_paths.snapshots);
        assert_eq!(scoped.logs, global_paths.logs);
        assert_eq!(scoped.config, global_paths.config);
        assert_eq!(scoped.boot, global_paths.boot);
        assert_eq!(scoped.cavemen, global_paths.cavemen);
        assert_eq!(scoped.cache, global_paths.cache);
        assert_eq!(scoped.pulse, global_paths.pulse);
        assert_eq!(scoped.tasks, global_paths.tasks);
        assert_eq!(scoped.souls, global_paths.souls);

        let _ = fs::remove_dir_all(app_data);
        let _ = fs::remove_dir_all(global_source);
        let _ = fs::remove_dir_all(project_root);
    }
}
