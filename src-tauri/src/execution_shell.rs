//! Explicit external-shell preparation; lifecycle and authority stay in the assigned launcher.
use crate::execution_containment::IntegratedShell;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WslDistribution {
    pub name: String,
    pub is_default: bool,
    pub version: u32,
    pub suitable: bool,
}

fn parse_distributions(listing: &str) -> Vec<WslDistribution> {
    let separator = regex::Regex::new(r"\s{2,}").expect("fixed WSL column separator");
    listing.lines().filter_map(|line| {
        let line = line.trim().trim_start_matches('\u{feff}');
        let is_default = line.starts_with('*');
        let text = line.trim_start_matches('*').trim();
        let columns: Vec<_> = separator.split(text).collect();
        if columns.len() != 3 { return None; }
        let version = columns[2].trim().parse().ok()?;
        let name = columns[0].trim().to_string();
        let suitable = version == 2 && !matches!(name.to_ascii_lowercase().as_str(), "docker-desktop" | "docker-desktop-data");
        Some(WslDistribution { name, is_default, version, suitable })
    }).collect()
}

#[cfg(windows)]
fn wsl_program() -> Result<PathBuf, String> {
    let path = PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot is unavailable")?).join("System32/wsl.exe");
    path.is_file().then_some(path).ok_or_else(|| "wsl2_unavailable: install WSL2 and a Linux distribution; no other shell was substituted".into())
}

pub fn installed_distributions() -> Result<Vec<WslDistribution>, String> {
    #[cfg(not(windows))]
    { return Err("WSL2 requires Windows".into()); }
    #[cfg(windows)]
    {
        let mut probe = std::process::Command::new(wsl_program()?);
        crate::windows_spawn::mark_no_window(&mut probe);
        let output = probe.args(["--list", "--verbose"]).output().map_err(|error| format!("wsl2_unavailable: {error}"))?;
        if !output.status.success() { return Err("wsl2_unavailable: WSL distribution discovery failed; no other shell was substituted".into()); }
        let listing = if output.stdout.contains(&0) {
            String::from_utf16_lossy(&output.stdout.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect::<Vec<_>>())
        } else { String::from_utf8_lossy(&output.stdout).into_owned() };
        Ok(parse_distributions(&listing))
    }
}

#[tauri::command]
pub fn integrated_shell_distributions() -> crate::commands::CommandResult<Vec<WslDistribution>> {
    installed_distributions().map_err(crate::commands::CommandError::ToolFailed)
}

pub(crate) fn prepare(shell: IntegratedShell, distribution: Option<&str>, cwd: &Path, command: &str) -> Result<(PathBuf, Vec<String>), String> {
    #[cfg(not(windows))]
    { let _ = (shell, distribution, cwd, command); return Err("Integrated Shell execution currently requires Windows".into()); }
    #[cfg(windows)]
    match shell {
        IntegratedShell::Flint => Err("Flint must use its verified native/builtin dispatcher".into()),
        IntegratedShell::PowerShell => Ok((crate::agent_subprocess::windows::system_powershell_path().map_err(|error| error.to_string())?,
            vec!["-NoProfile".into(), "-NonInteractive".into(), "-Command".into(), command.into()])),
        IntegratedShell::Wsl2 => {
            let program = wsl_program()?;
            let distributions = installed_distributions()?;
            let selected = select_distribution(&distributions, distribution)?;
            let mut args = vec!["--distribution".into(), selected.name.clone()];
            args.extend(["--cd".into(), crate::paths::strip_windows_verbatim_prefix(cwd.to_path_buf()).to_string_lossy().into_owned(),
                "--exec".into(), "bash".into(), "--noprofile".into(), "--norc".into(), "-c".into(), command.into()]);
            Ok((program, args))
        }
    }
}

fn select_distribution<'a>(distributions: &'a [WslDistribution], requested: Option<&str>) -> Result<&'a WslDistribution, String> {
    let selected = distributions.iter().find(|item| requested.map_or(item.is_default, |name| name == item.name))
        .ok_or("wsl2_unavailable: selected/default distribution was not found; select an installed WSL2 distribution in Settings")?;
    if !selected.suitable {
        return Err("wsl2_unavailable: selected/default distribution must be WSL2 and must not be Docker Desktop's internal distribution. Select a development distribution in Settings; no substitution was made".into());
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wsl_selection_never_substitutes_a_distribution_or_version() {
        let distributions = parse_distributions("  NAME  STATE  VERSION\n* Legacy  Stopped  1\n  Dev Linux  Not Running  2\n  docker-desktop  Stopped  2\n");
        assert!(select_distribution(&distributions, None).is_err());
        assert_eq!(select_distribution(&distributions, Some("Dev Linux")).unwrap().name, "Dev Linux");
        assert!(select_distribution(&distributions, Some("Missing")).is_err());
        assert!(select_distribution(&distributions, Some("docker-desktop")).is_err());
    }
    #[cfg(windows)]
    #[test]
    fn powershell_preserves_the_script_as_one_argument() {
        let script = "Write-Output 'a & b'; $x = \"c\"";
        let (_, args) = prepare(IntegratedShell::PowerShell, None, Path::new("C:/"), script).unwrap();
        assert_eq!(args, ["-NoProfile", "-NonInteractive", "-Command", script]);
    }
}
