//! Read-only discovery of native system language servers. Finding a program
//! supplies candidate evidence, not permission to execute it: the host's
//! executable approval and one-shot daemon grant remain mandatory.

use flint_core::CanonicalProjectIdentity;
use flint_symbols::LanguageKey;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

// Reject implausibly large executables before hashing arbitrary PATH files.
const MAX_NATIVE_EXECUTABLE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone)]
pub(super) struct SystemServer {
    pub executable: PathBuf,
    pub sha256: String,
}

fn server_name(language: LanguageKey) -> Option<&'static str> {
    match language {
        LanguageKey::Rust => Some(if cfg!(windows) { "rust-analyzer.exe" } else { "rust-analyzer" }),
        LanguageKey::Go => Some(if cfg!(windows) { "gopls.exe" } else { "gopls" }),
        _ => None,
    }
}

fn in_project(path: &Path, project_root: &Path) -> bool {
    #[cfg(windows)]
    {
        let path = path.to_string_lossy().to_ascii_lowercase();
        let root = project_root.to_string_lossy().to_ascii_lowercase();
        path == root || path.strip_prefix(&root)
            .is_some_and(|rest| rest.starts_with('\\') || rest.starts_with('/'))
    }
    #[cfg(not(windows))]
    {
        path.starts_with(project_root)
    }
}

fn native_header(file: &mut File) -> std::io::Result<bool> {
    let mut header = [0u8; 64];
    if file.read_exact(&mut header).is_err() {
        return Ok(false);
    }
    #[cfg(windows)]
    {
        if &header[..2] != b"MZ" {
            return Ok(false);
        }
        let offset = u32::from_le_bytes(header[60..64].try_into().unwrap()) as u64;
        if !(64..=4096).contains(&offset) {
            return Ok(false);
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut pe = [0u8; 6];
        if file.read_exact(&mut pe).is_err() {
            return Ok(false);
        }
        Ok(&pe[..4] == b"PE\0\0" && u16::from_le_bytes([pe[4], pe[5]]) == 0x8664)
    }
    #[cfg(not(windows))]
    {
        Ok(&header[..4] == b"\x7fELF"
            && header[4] == 2
            && header[5] == 1
            && u16::from_le_bytes([header[18], header[19]])
                == if cfg!(target_arch = "aarch64") { 0xb7 } else { 0x3e })
    }
}

fn verified_candidate(path: &Path, project_root: Option<&Path>) -> Option<SystemServer> {
    // Refuse symlink entrypoints rather than trusting an indirection that can
    // redirect between candidate selection and executable approval.
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() == 0
        || metadata.len() > MAX_NATIVE_EXECUTABLE_BYTES
    {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    let executable = path.canonicalize().ok()?;
    if project_root.is_some_and(|root| in_project(&executable, root))
        || executable.components().any(|component| {
            component.as_os_str().to_string_lossy().eq_ignore_ascii_case("WindowsApps")
        })
    {
        return None;
    }
    let mut file = File::open(&executable).ok()?;
    if !native_header(&mut file).ok()? {
        return None;
    }
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut sha = Sha256::new();
    let mut buffer = [0u8; 65536];
    let mut count = 0u64;
    loop {
        let size = file.read(&mut buffer).ok()?;
        if size == 0 {
            break;
        }
        count += size as u64;
        if count > MAX_NATIVE_EXECUTABLE_BYTES {
            return None;
        }
        sha.update(&buffer[..size]);
    }
    if count != metadata.len() {
        return None;
    }
    let sha256 = format!("{:x}", sha.finalize());
    // rustup installs native proxy executables named rust-analyzer. They can
    // select and execute a different, mutable server using user/toolchain
    // state, so hashing the proxy would not identify the real server.
    let is_rust_analyzer = executable.file_name().is_some_and(|name| {
        name.to_string_lossy().eq_ignore_ascii_case(if cfg!(windows) {
            "rust-analyzer.exe"
        } else {
            "rust-analyzer"
        })
    });
    if is_rust_analyzer {
        let rustup = executable.with_file_name(if cfg!(windows) { "rustup.exe" } else { "rustup" });
        if let Some(proxy) = verified_candidate(&rustup, project_root) {
            if proxy.sha256 == sha256 {
                return None;
            }
        }
    }
    Some(SystemServer {
        executable: crate::process::host_execution_form(&executable),
        sha256,
    })
}

fn discover_on_path(
    project: &CanonicalProjectIdentity,
    language: LanguageKey,
    path_value: &OsStr,
) -> Option<SystemServer> {
    let name = server_name(language)?;
    let project_root = project.canonical_root.canonicalize().ok()?;
    for dir in std::env::split_paths(path_value) {
        // Relative entries resolve against a caller-controlled cwd.
        if !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join(name);
        if let Some(server) = verified_candidate(&candidate, Some(&project_root)) {
            return Some(server);
        }
    }
    None
}

pub(super) fn discover(
    project: &CanonicalProjectIdentity,
    language: LanguageKey,
) -> Option<SystemServer> {
    let path = std::env::var_os("PATH")?;
    discover_on_path(project, language, &path)
}

/// Explicit selections do not use PATH. Both preview and resolution enforce
/// the exact native server role and format, with project ownership checked
/// during resolution (the global Settings preview has no project).
pub(super) fn verify_explicit(
    state_root: &Path,
    language: LanguageKey,
    executable: &Path,
    project: Option<&CanonicalProjectIdentity>,
) -> Option<SystemServer> {
    let name = server_name(language)?;
    if !executable.is_absolute()
        || !executable.file_name().is_some_and(|leaf| {
            if cfg!(windows) {
                leaf.to_string_lossy().eq_ignore_ascii_case(name)
            } else {
                leaf == OsStr::new(name)
            }
        })
    {
        return None;
    }
    let root = match project {
        Some(project) => Some(project.canonical_root.canonicalize().ok()?),
        None => None,
    };
    let managed_components = state_root.join("symbols").join("components").canonicalize().ok();
    if let (Some(managed_components), Ok(canonical_executable)) = (managed_components, executable.canonicalize()) {
        if in_project(&canonical_executable, &managed_components) {
            return None;
        }
    }
    verified_candidate(executable, root.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flint_symbols::project::identity_for;

    fn native_fixture() -> Vec<u8> {
        #[cfg(windows)]
        {
            let mut bytes = vec![0u8; 128];
            bytes[..2].copy_from_slice(b"MZ");
            bytes[60..64].copy_from_slice(&64u32.to_le_bytes());
            bytes[64..68].copy_from_slice(b"PE\0\0");
            bytes[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
            bytes
        }
        #[cfg(not(windows))]
        {
            let mut bytes = vec![0u8; 128];
            bytes[..4].copy_from_slice(b"\x7fELF");
            bytes[4] = 2;
            bytes[5] = 1;
            bytes[18..20].copy_from_slice(
                &(if cfg!(target_arch = "aarch64") { 0xb7u16 } else { 0x3eu16 }).to_le_bytes(),
            );
            bytes
        }
    }

    fn write_candidate(dir: &Path, name: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, native_fixture()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    #[test]
    fn scans_only_absolute_entries_and_returns_exact_executable_digest() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let installed = root.path().join("system");
        let expected = write_candidate(&installed, server_name(LanguageKey::Rust).unwrap());
        let identity = identity_for(&project.canonicalize().unwrap());
        let path = std::env::join_paths([PathBuf::from("relative"), installed]).unwrap();
        let found = discover_on_path(&identity, LanguageKey::Rust, &path).unwrap();
        assert_eq!(found.executable.canonicalize().unwrap(), expected.canonicalize().unwrap());
        assert_eq!(found.sha256, flint_symbols::sha256_hex(&native_fixture()));
        assert!(discover_on_path(&identity, LanguageKey::Python, &path).is_none());
    }

    #[test]
    fn refuses_project_owned_candidates_and_non_native_wrappers() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let program = write_candidate(&project, server_name(LanguageKey::Go).unwrap());
        let identity = identity_for(&project.canonicalize().unwrap());
        let path = std::env::join_paths([project.clone()]).unwrap();
        assert!(discover_on_path(&identity, LanguageKey::Go, &path).is_none());
        fs::write(&program, b"#!/bin/sh\necho injected\n").unwrap();
        assert!(verified_candidate(&program, Some(root.path())).is_none());
    }

    #[test]
    fn changed_binary_receives_a_different_digest() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let program = write_candidate(root.path(), server_name(LanguageKey::Go).unwrap());
        let before = verified_candidate(&program, Some(&project)).unwrap();
        let mut changed = native_fixture();
        changed.push(99);
        fs::write(&program, changed).unwrap();
        let after = verified_candidate(&program, Some(&project)).unwrap();
        assert_ne!(before.sha256, after.sha256);
    }

    #[test]
    fn rustup_proxy_is_not_mistaken_for_a_direct_rust_analyzer_server() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let server = write_candidate(root.path(), server_name(LanguageKey::Rust).unwrap());
        let _proxy = write_candidate(
            root.path(), if cfg!(windows) { "rustup.exe" } else { "rustup" },
        );
        assert!(verified_candidate(&server, Some(&project)).is_none());
    }
}
