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
    "snapshots",
    "logs",
    "config",
    "config/souls",
    "voices",
    "boot",
    "cavemen",
    "cache",
    "pulse",
    "tasks",
    "tasks/archive",
    "tasks/observations",
    "souls",
    "the_cave",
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

        let source_root = env::var(SOURCE_ROOT_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(|value| PathBuf::from(value.trim()))
            .unwrap_or(infer_source_root()?);

        Ok(Self {
            sessions: data_root.join("sessions"),
            models: data_root.join("models"),
            memory: data_root.join("memory"),
            knowledge: data_root.join("knowledge"),
            skills: data_root.join("skills"),
            snapshots: data_root.join("snapshots"),
            logs: data_root.join("logs"),
            config: data_root.join("config"),
            boot: data_root.join("boot"),
            cavemen: data_root.join("cavemen"),
            cache: data_root.join("cache"),
            pulse: data_root.join("pulse"),
            tasks: data_root.join("tasks"),
            souls: data_root.join("souls"),
            the_cave: data_root.join("the_cave"),
            data_root,
            source,
            source_root,
        })
    }

    pub fn bootstrap(&self) -> Result<(), Box<dyn Error>> {
        for relative in APP_DATA_DIRS {
            fs::create_dir_all(self.data_root.join(relative))?;
        }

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
            timestamp: now.to_rfc3339(),
        };
        writeln!(file, "{}", serde_json::to_string(&event)?)?;
        Ok(())
    }
}

fn infer_source_root() -> Result<PathBuf, Box<dyn Error>> {
    let current = env::current_dir()?;
    if current
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "src-tauri")
    {
        return Ok(current.parent().unwrap_or(&current).to_path_buf());
    }
    Ok(current)
}
