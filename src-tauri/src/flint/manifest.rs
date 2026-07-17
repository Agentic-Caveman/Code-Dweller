use super::{
    error::{FlintError, FlintErrorCode},
    io::{EffectKind, FlintIo},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, env, path::{Path, PathBuf}};

const BOOTSTRAP_CAPABILITIES: &[&str] = &[
    "git", "cargo", "rustc", "bun", "node", "python", "python3", "rg",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityManifest {
    pub version: u32,
    pub commands: BTreeMap<String, Capability>,
    #[serde(skip)]
    config_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capability {
    pub executable: PathBuf,
    #[serde(default = "default_encoding")]
    pub argument_encoding: String,
}

fn default_encoding() -> String {
    "windows-native".to_string()
}

impl CapabilityManifest {
    pub fn load_or_bootstrap(config_dir: &Path, io: &FlintIo) -> Result<Self, FlintError> {
        io.authorize_path(EffectKind::Write, config_dir);
        io.create_dir_all(config_dir)?;
        let path = config_dir.join("flint-capabilities.json");
        io.authorize_path(EffectKind::Read, &path);
        let mut manifest = if io.exists(&path).unwrap_or(false) {
            let body = io.read_to_string(&path)?;
            serde_json::from_str::<Self>(&body).map_err(|error| {
                FlintError::runtime(
                    FlintErrorCode::CapabilityDenied,
                    format!("invalid Flint capability manifest: {error}"),
                )
            })?
        } else {
            let commands = BOOTSTRAP_CAPABILITIES
                .iter()
                .filter_map(|name| detect_absolute(name, io).map(|path| ((*name).to_string(), Capability {
                    executable: path,
                    argument_encoding: default_encoding(),
                })))
                .collect();
            let manifest = Self { version: 1, commands, config_dir: config_dir.to_path_buf() };
            io.authorize_path(EffectKind::Write, &path);
            let body = serde_json::to_vec_pretty(&manifest).map_err(|error| {
                FlintError::runtime(FlintErrorCode::CapabilityDenied, error.to_string())
            })?;
            io.write(&path, &body, false)?;
            manifest
        };
        manifest.config_dir = config_dir.to_path_buf();
        for capability in manifest.commands.values() {
            if !capability.executable.is_absolute() {
                return Err(FlintError::runtime(
                    FlintErrorCode::CapabilityDenied,
                    "Flint capability paths must be absolute",
                ));
            }
            io.authorize_path(EffectKind::Read, &capability.executable);
            if !io.exists(&capability.executable)? {
                return Err(FlintError::runtime(
                    FlintErrorCode::CapabilityDenied,
                    format!("manifest executable is missing: {}", capability.executable.display()),
                ));
            }
        }
        Ok(manifest)
    }

    pub fn resolve(&self, command: &str) -> Result<&Capability, FlintError> {
        self.commands.get(command).ok_or_else(|| {
            FlintError::runtime(
                FlintErrorCode::CapabilityDenied,
                format!("external command is not present in the Flint capability manifest: {command}"),
            )
        })
    }

    pub fn sanitized_environment(
        &self,
        additions: &[(String, String)],
        io: &FlintIo,
    ) -> Result<Vec<(String, String)>, FlintError> {
        let allowed = [
            "SystemRoot", "WINDIR", "TEMP", "TMP", "USERPROFILE", "HOME", "APPDATA",
            "LOCALAPPDATA", "LANG", "LC_ALL", "TERM",
            // Windows toolchain discovery. rustc/cc locate MSVC through
            // vswhere/COM starting from these standard variables — without
            // them every `cargo build` dies with `link.exe not found` even on
            // a machine with Build Tools installed. They are machine-neutral
            // (present on every Windows install) and carry no user secrets.
            "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData",
            "CommonProgramFiles", "CommonProgramFiles(x86)", "CommonProgramW6432",
            "SystemDrive", "COMSPEC", "PATHEXT",
            "PROCESSOR_ARCHITECTURE", "NUMBER_OF_PROCESSORS",
            // Toolchain homes and an already-configured MSVC environment (a
            // VS developer shell) pass through when the host process has them.
            "CARGO_HOME", "RUSTUP_HOME",
            "VSINSTALLDIR", "VCINSTALLDIR", "VCToolsInstallDir",
            "WindowsSdkDir", "WindowsSDKVersion", "WindowsSdkVerBinPath",
            "LIB", "INCLUDE", "LIBPATH",
        ];
        let mut values = BTreeMap::new();
        for key in allowed {
            if let Ok(value) = env::var(key) {
                values.insert(key.to_string(), value);
            }
        }
        let shim_dir = self.config_dir.join("flint-bin");
        io.authorize_tree(EffectKind::Write, &shim_dir);
        io.create_dir_all(&shim_dir)?;
        for (name, capability) in &self.commands {
            #[cfg(windows)]
            {
                let shim = shim_dir.join(format!("{name}.cmd"));
                io.authorize_path(EffectKind::Write, &shim);
                let target = capability.executable.to_string_lossy().replace('"', "\"\"");
                io.write(&shim, format!("@echo off\r\n\"{target}\" %*\r\n").as_bytes(), false)?;
            }
        }
        values.insert("PATH".to_string(), shim_dir.to_string_lossy().to_string());
        for (key, value) in additions {
            if matches!(key.to_ascii_uppercase().as_str(), "HTTP_PROXY" | "HTTPS_PROXY" | "NO_PROXY") {
                values.insert(key.clone(), value.clone());
            }
        }
        Ok(values.into_iter().collect())
    }
}

fn detect_absolute(name: &str, io: &FlintIo) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    let extensions = if cfg!(windows) {
        vec![".exe", ".cmd", ".bat", ""]
    } else {
        vec![""]
    };
    for directory in env::split_paths(&path) {
        for extension in &extensions {
            let candidate = directory.join(format!("{name}{extension}"));
            io.authorize_path(EffectKind::Read, &candidate);
            if io.exists(&candidate).unwrap_or(false) {
                return io.canonicalize(&candidate).ok().or(Some(candidate));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitized_path_exposes_only_broker_shim_directory() {
        let temp = tempfile::tempdir().unwrap();
        let io = FlintIo::new();
        let manifest = CapabilityManifest::load_or_bootstrap(temp.path(), &io).unwrap();
        assert!(manifest.resolve("definitely-not-manifested").is_err());
        let env = manifest.sanitized_environment(&[], &io).unwrap();
        let path = env.iter().find(|(key, _)| key == "PATH").map(|(_, value)| value).unwrap();
        assert_eq!(Path::new(path), temp.path().join("flint-bin"));
        assert!(!path.contains(';'), "PATH must contain only the broker shim directory");
    }
}
