//! Per-workspace MSYS2 compatibility shim.
//!
//! The diagnostic experiments proved that the MSYS2 `.1` user-shared section
//! and first-instance named-pipe DACLs need a per-workspace capability ACE.
//! This module is the production seam for that repair, but it is gated OFF by
//! default (`msys-compat-shim` feature). It stages the exact built shim under a
//! host-authored, protected directory, binds the workspace SID into a sidecar,
//! verifies the bytes and the target token, and injects into the suspended
//! target. Every failure is fail-closed; there is no unrestricted fallback.

use std::path::{Path, PathBuf};

pub(crate) const SHIM_DLL_NAME: &str = "cdw-msys-shim.dll";
pub(crate) const SHIM_SIDECAR_NAME: &str = "workspace.sid";
const PINNED_SHIM_SHA256: &str = env!("CDW_MSYS_SHIM_SHA256");

pub(crate) fn enabled() -> bool {
    cfg!(feature = "msys-compat-shim")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StagedShim {
    pub dll_path: PathBuf,
    pub sha256: String,
    pub workspace_sid: String,
}

pub(crate) fn source_dll_path() -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    if let Some(manifest) = option_env!("CARGO_MANIFEST_DIR") {
        let candidate = Path::new(manifest)
            .join("target/pipe-compatibility-poc")
            .join(SHIM_DLL_NAME);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    let exe = std::env::current_exe()
        .map_err(|error| format!("resolve current executable for MSYS shim: {error}"))?;
    let directory = exe
        .parent()
        .ok_or_else(|| "current executable has no parent directory".to_string())?;
    for candidate in [
        directory.join("resources/msys-shim").join(SHIM_DLL_NAME),
        directory.join(SHIM_DLL_NAME),
    ] {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    #[cfg(debug_assertions)]
    if let Some(manifest) = option_env!("CARGO_MANIFEST_DIR") {
        // Cargo test binaries live under target/debug/deps, so they do not
        // have the app's bundled resources beside the executable. Use the
        // checked-in resource until the release gate rebuilds the exact DLL.
        let candidate = Path::new(manifest)
            .join("resources/msys-shim")
            .join(SHIM_DLL_NAME);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "MSYS compatibility shim artifact {SHIM_DLL_NAME} is not installed"
    ))
}

/// Host-owned staging root. The app-data root already grants the sandbox
/// reader SID read/execute and withholds write/delete, so the target can load
/// the staged DLL but cannot replace it or its parent directory.
pub(crate) fn staging_root() -> Result<PathBuf, String> {
    let data_root = match std::env::var("CODE_DWELLER_APP_DATA_ROOT") {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value.trim()),
        _ => {
            let home = std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .ok_or_else(|| "resolve host home directory for MSYS shim staging".to_string())?;
            PathBuf::from(home).join(".codedweller")
        }
    };
    Ok(crate::paths::strip_windows_verbatim_prefix(data_root).join("msys-shim"))
}

pub(crate) fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path)
        .map_err(|error| format!("open {} for hashing: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)
        .map_err(|error| format!("hash {}: {error}", path.display()))?;
    Ok(format!("{:x}", hasher.finalize()))
}

fn workspace_directory_name(workspace_sid: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(workspace_sid.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Test mirror of the shim's discovery: the runtime embeds
/// `%%% MSYS shared id: <dll identifier>S<shared data>` in the blob returned by
/// `cygwin_internal(CW_GETVERSIONINFO)`. That line and `cygwin_version.shared_id`
/// are generated from the same `mkvers.sh` expression, so it names the exact
/// object-directory prefix the runtime uses.
#[cfg(test)]
fn parse_shared_id_blob(bytes: &[u8]) -> Result<String, String> {
    const MARKER: &[u8] = b" shared id: ";
    let start = bytes
        .windows(MARKER.len())
        .position(|window| window == MARKER)
        .ok_or_else(|| "MSYS version blob has no shared id line".to_string())?;
    let value = &bytes[start + MARKER.len()..];
    let end = value
        .iter()
        .position(|byte| *byte == b'\n' || *byte == b'\r')
        .unwrap_or(value.len());
    let value = &value[..end];
    if value.is_empty() {
        return Err("MSYS shared id is empty".to_string());
    }
    if value.len() > 100 {
        return Err("MSYS shared id is unexpectedly long".to_string());
    }
    if value
        .iter()
        .any(|byte| !(0x20..=0x7e).contains(byte) || *byte == b'\\')
    {
        return Err("MSYS shared id contains an unsupported character".to_string());
    }
    String::from_utf8(value.to_vec())
        .map_err(|error| format!("MSYS shared id is not valid UTF-8: {error}"))
}

#[cfg(all(test, windows))]
pub(crate) fn installed_runtime_shared_id(dll: &Path) -> Result<String, String> {
    let bytes = std::fs::read(dll)
        .map_err(|error| format!("read {} for MSYS shared id: {error}", dll.display()))?;
    parse_shared_id_blob(&bytes)
}

#[cfg(all(test, windows))]
fn wide_utf16(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Test mirror of the shim's installation key: canonical `\??\...` path hashed
/// with `RtlUpcaseUnicodeChar` and `hash = c + (hash << 6) + (hash << 16) - hash`.
#[cfg(all(test, windows))]
pub(crate) fn installation_key_for_runtime(dll: &Path) -> Result<String, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    let canonical = std::fs::canonicalize(dll)
        .map_err(|error| format!("canonicalize {}: {error}", dll.display()))?;
    let canonical = canonical.to_string_lossy();
    let normalized = if let Some(rest) = canonical.strip_prefix(r"\\?\UNC\") {
        format!(r"\??\UNC\{rest}")
    } else if let Some(rest) = canonical.strip_prefix(r"\\?\") {
        format!(r"\??\{rest}")
    } else if let Some(rest) = canonical.strip_prefix(r"\\") {
        format!(r"\??\UNC\{rest}")
    } else {
        format!(r"\??\{canonical}")
    };
    let ntdll_name = wide_utf16("ntdll.dll");
    let ntdll = unsafe { GetModuleHandleW(ntdll_name.as_ptr()) };
    let address = unsafe { GetProcAddress(ntdll, b"RtlUpcaseUnicodeChar\0".as_ptr()) }
        .ok_or_else(|| "resolve RtlUpcaseUnicodeChar".to_string())?;
    let upcase: unsafe extern "system" fn(u16) -> u16 = unsafe { std::mem::transmute(address) };
    let mut hash: u64 = 0;
    for unit in normalized.encode_utf16() {
        let value = unsafe { upcase(unit) } as u64;
        hash = value
            .wrapping_add(hash << 6)
            .wrapping_add(hash << 16)
            .wrapping_sub(hash);
    }
    Ok(format!("{hash:016x}"))
}

#[cfg(all(test, windows))]
pub(crate) fn installed_runtime_root(dll: &Path) -> Result<String, String> {
    let shared_id = installed_runtime_shared_id(dll)?;
    let key = installation_key_for_runtime(dll)?;
    Ok(format!("{shared_id}-{key}"))
}

#[cfg(all(test, windows))]
pub(crate) fn installed_runtime_native_root(dll: &Path) -> Result<String, String> {
    Ok(format!(
        r"\BaseNamedObjects\{}",
        installed_runtime_root(dll)?
    ))
}

/// Stage the exact shim under `staging_root` and bind it to one workspace SID.
/// The directory gets a protected DACL: host full control, the target's
/// ordinary reader SID read/execute, and an explicit deny on mutation/delete.
pub(crate) fn stage_for_workspace(
    staging_root: &Path,
    source_dll: &Path,
    workspace_sid: &str,
    reader_sid: &str,
) -> Result<StagedShim, String> {
    if workspace_sid.trim().is_empty() || reader_sid.trim().is_empty() {
        return Err("MSYS shim staging requires non-empty workspace and reader SIDs".to_string());
    }
    let source_hash = sha256_file(source_dll)?;
    if PINNED_SHIM_SHA256.is_empty() {
        return Err(
            "MSYS shim pinned hash is unavailable; build the shim before enabling msys-compat-shim"
                .to_string(),
        );
    }
    if !source_hash.eq_ignore_ascii_case(PINNED_SHIM_SHA256) {
        return Err(format!(
            "MSYS shim source hash {source_hash} does not match the pinned build hash {PINNED_SHIM_SHA256}"
        ));
    }
    let directory = staging_root.join(workspace_directory_name(workspace_sid));
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("create MSYS shim staging {}: {error}", directory.display()))?;

    let dll_path = directory.join(SHIM_DLL_NAME);
    let needs_copy = match sha256_file(&dll_path) {
        Ok(existing) => existing != source_hash,
        Err(_) => true,
    };
    if needs_copy {
        std::fs::copy(source_dll, &dll_path).map_err(|error| {
            format!(
                "copy MSYS shim {} to {}: {error}",
                source_dll.display(),
                dll_path.display()
            )
        })?;
    }
    let sidecar = directory.join(SHIM_SIDECAR_NAME);
    std::fs::write(&sidecar, workspace_sid.as_bytes()).map_err(|error| {
        format!(
            "write MSYS shim workspace sidecar {}: {error}",
            sidecar.display()
        )
    })?;

    apply_protected_dacl(&directory, reader_sid)?;

    let staged_hash = sha256_file(&dll_path)?;
    if staged_hash != source_hash {
        return Err("staged MSYS shim bytes changed during staging".to_string());
    }
    Ok(StagedShim {
        dll_path,
        sha256: staged_hash,
        workspace_sid: workspace_sid.to_string(),
    })
}

pub(crate) fn verify_artifact(
    staged: &StagedShim,
    expected_workspace_sid: &str,
) -> Result<(), String> {
    if staged.workspace_sid != expected_workspace_sid {
        return Err("MSYS shim was staged for a different workspace".to_string());
    }
    let actual = sha256_file(&staged.dll_path)?;
    if actual != staged.sha256 {
        return Err("MSYS shim hash does not match the staged artifact".to_string());
    }
    let directory = staged
        .dll_path
        .parent()
        .ok_or_else(|| "staged MSYS shim has no parent directory".to_string())?;
    let sidecar = directory.join(SHIM_SIDECAR_NAME);
    let bound = std::fs::read_to_string(&sidecar)
        .map_err(|error| format!("read MSYS shim sidecar {}: {error}", sidecar.display()))?;
    if bound.trim() != expected_workspace_sid {
        return Err("MSYS shim sidecar is bound to a different workspace".to_string());
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn verify_and_inject(
    process: windows_sys::Win32::Foundation::HANDLE,
    staged: &StagedShim,
    workspace_sid: &str,
) -> Result<(), String> {
    verify_artifact(staged, workspace_sid)?;
    windows::verify_target_workspace_sid(process, workspace_sid)?;
    windows::verify_target_architecture(process)?;
    windows::inject_suspended(process, &staged.dll_path)
}

#[cfg(not(windows))]
pub(crate) fn verify_and_inject(
    _process: *mut std::ffi::c_void,
    _staged: &StagedShim,
    _workspace_sid: &str,
) -> Result<(), String> {
    Err("MSYS compatibility shim injection requires Windows".to_string())
}

#[cfg(windows)]
fn apply_protected_dacl(path: &Path, reader_sid: &str) -> Result<(), String> {
    windows::apply_protected_dacl(path, reader_sid)
}

#[cfg(not(windows))]
fn apply_protected_dacl(_path: &Path, _reader_sid: &str) -> Result<(), String> {
    Err("MSYS compatibility shim staging requires Windows".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tampered_source_shim_is_rejected_before_staging() {
        if PINNED_SHIM_SHA256.is_empty() {
            return;
        }
        let source = source_dll_path().expect("read the pinned MSYS shim artifact");
        let directory =
            std::env::temp_dir().join(format!("cdw-msys-shim-tamper-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let tampered = directory.join(SHIM_DLL_NAME);
        let mut bytes = std::fs::read(&source).unwrap();
        bytes.push(0);
        std::fs::write(&tampered, bytes).unwrap();

        let error = stage_for_workspace(
            &directory,
            &tampered,
            "S-1-5-21-1-2-3-4",
            "S-1-5-21-1-2-3-4",
        )
        .unwrap_err();
        assert!(
            error.contains("does not match the pinned build hash"),
            "unexpected staging error: {error}"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn missing_source_shim_is_rejected_before_staging() {
        let directory =
            std::env::temp_dir().join(format!("cdw-msys-shim-missing-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let missing = directory.join(SHIM_DLL_NAME);
        let error = stage_for_workspace(
            &directory,
            &missing,
            "S-1-5-21-1-2-3-4",
            "S-1-5-21-1-2-3-4",
        )
        .unwrap_err();
        assert!(
            error.contains("open") && error.contains(SHIM_DLL_NAME),
            "unexpected staging error: {error}"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[cfg(windows)]
    #[test]
    fn staged_shim_tampering_is_detected_before_injection() {
        if PINNED_SHIM_SHA256.is_empty() {
            return;
        }
        let source = source_dll_path().expect("read the pinned MSYS shim artifact");
        let directory =
            std::env::temp_dir().join(format!("cdw-msys-shim-tamper-staged-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let staged = stage_for_workspace(
            &directory,
            &source,
            "S-1-5-21-1-2-3-4",
            "S-1-5-21-9-9-9-9",
        )
        .unwrap();
        verify_artifact(&staged, "S-1-5-21-1-2-3-4").expect("freshly staged shim verifies");

        let mut bytes = std::fs::read(&staged.dll_path).unwrap();
        bytes.push(0);
        std::fs::write(&staged.dll_path, bytes).unwrap();
        let error = verify_artifact(&staged, "S-1-5-21-1-2-3-4").unwrap_err();
        assert!(
            error.contains("hash does not match"),
            "unexpected tamper error: {error}"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[cfg(windows)]
    #[test]
    fn native_process_passes_architecture_check() {
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        windows::verify_target_architecture(unsafe { GetCurrentProcess() })
            .expect("the host process matches the host native architecture");
    }

    #[cfg(windows)]
    #[test]
    fn wow64_target_is_rejected_before_injection() {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::HANDLE;

        let Some(syswow64) = std::env::var_os("SystemRoot")
            .map(|root| PathBuf::from(root).join("SysWOW64/cmd.exe"))
            .filter(|path| path.is_file())
        else {
            return;
        };
        let mut child = std::process::Command::new(syswow64)
            .args(["/c", "ping -n 60 127.0.0.1 >nul"])
            .spawn()
            .expect("spawn a WOW64 process");
        let handle = child.as_raw_handle() as HANDLE;
        let result = windows::verify_target_architecture(handle);
        let _ = child.kill();
        let _ = child.wait();
        let error = result.expect_err("a WOW64 target must be rejected");
        assert!(
            error.contains("architecture mismatch"),
            "unexpected architecture error: {error}"
        );
    }

    fn git_msys_dll() -> PathBuf {
        PathBuf::from(r"C:\Program Files\Git\usr\bin\msys-2.0.dll")
    }

    #[test]
    fn shared_id_parser_accepts_other_runtime_identities() {
        assert_eq!(
            parse_shared_id_blob(b"%%% MSYS shared id: msys-2.0S6\nEND").unwrap(),
            "msys-2.0S6"
        );
        assert_eq!(
            parse_shared_id_blob(b"%%% MSYS shared id: cygwin1S6\nEND").unwrap(),
            "cygwin1S6"
        );
        assert_eq!(
            parse_shared_id_blob(b"%%% MSYS shared id: msys-2.0S5-2026-10-24 20:17\n")
                .unwrap(),
            "msys-2.0S5-2026-10-24 20:17"
        );
    }

    #[test]
    fn shared_id_parser_rejects_unverifiable_blobs() {
        assert!(parse_shared_id_blob(b"no marker here").is_err());
        assert!(parse_shared_id_blob(b" shared id: \n").is_err());
        assert!(parse_shared_id_blob(b" shared id: bad\\id\n").is_err());
        assert!(parse_shared_id_blob(b" shared id: bad\x01id\n").is_err());
        let long = format!(" shared id: {}\n", "a".repeat(101));
        assert!(parse_shared_id_blob(long.as_bytes()).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn installed_git_runtime_namespace_matches_the_runtime_blob() {
        let dll = git_msys_dll();
        if !dll.is_file() {
            return;
        }
        let shared_id = installed_runtime_shared_id(&dll).unwrap();
        assert!(!shared_id.is_empty());
        assert!(shared_id.chars().all(|character| character.is_ascii()));
        assert!(!shared_id.contains('\\'));
        assert_eq!(
            installation_key_for_runtime(&dll).unwrap(),
            "1888ae32e00d56aa",
            "installation key must match winsup/cygwin hash_path_name"
        );
        assert_eq!(
            installed_runtime_root(&dll).unwrap(),
            format!("{shared_id}-1888ae32e00d56aa")
        );
        assert_eq!(
            installed_runtime_native_root(&dll).unwrap(),
            format!(r"\BaseNamedObjects\{shared_id}-1888ae32e00d56aa")
        );
    }

    #[cfg(windows)]
    #[test]
    fn multiple_installed_runtimes_get_distinct_roots() {
        let git = git_msys_dll();
        let msys64 = PathBuf::from(r"C:\msys64\usr\bin\msys-2.0.dll");
        if !git.is_file() || !msys64.is_file() {
            return;
        }
        let git_root = installed_runtime_root(&git).unwrap();
        let msys64_root = installed_runtime_root(&msys64).unwrap();
        assert!(
            !installed_runtime_shared_id(&msys64).unwrap().is_empty(),
            "msys64 runtime shared id must be discoverable"
        );
        assert_eq!(
            installation_key_for_runtime(&msys64).unwrap(),
            "dd50a72ab4668b33"
        );
        assert_ne!(
            git_root, msys64_root,
            "separate installations must not share an object directory"
        );
    }

    #[cfg(windows)]
    #[test]
    fn shim_artifact_does_not_embed_a_fixed_namespace() {
        let Ok(shim) = source_dll_path() else {
            return;
        };
        let bytes = std::fs::read(&shim).unwrap();
        assert!(
            !bytes
                .windows(b"msys-2.0S5".len())
                .any(|window| window == b"msys-2.0S5"),
            "the shim must discover the runtime shared id instead of embedding one"
        );
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::{c_void, OsStr};
    use std::mem::zeroed;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, HANDLE, HLOCAL, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSidToSidW, SetEntriesInAclW, SetNamedSecurityInfoW,
        DENY_ACCESS, EXPLICIT_ACCESS_W, GRANT_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID,
        TRUSTEE_IS_UNKNOWN,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenRestrictedSids, ACL, DACL_SECURITY_INFORMATION, NO_INHERITANCE,
        PROTECTED_DACL_SECURITY_INFORMATION, PSID, SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        TOKEN_GROUPS, TOKEN_QUERY,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ALL_ACCESS, FILE_APPEND_DATA, FILE_DELETE_CHILD, FILE_GENERIC_EXECUTE,
        FILE_GENERIC_READ, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA, WRITE_DAC,
        WRITE_OWNER,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::System::Memory::{
        VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
    };
    use windows_sys::Win32::System::Threading::{
        CreateRemoteThread, GetCurrentProcess, GetExitCodeThread, OpenProcessToken,
        WaitForSingleObject,
    };

    const ERROR_SUCCESS: u32 = 0;

    fn wide(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn wide_str(value: &str) -> Vec<u16> {
        OsStr::new(value)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn last_error(operation: &str) -> String {
        format!("{operation} failed with Win32 error {}", unsafe {
            GetLastError()
        })
    }

    pub(super) fn apply_protected_dacl(path: &Path, reader_sid: &str) -> Result<(), String> {
        let path_wide = crate::paths::windows_filesystem_wide(path).map_err(|error| error.to_string())?;
        let host_sid = crate::sandbox_account::current_process_user_sid()
            .map_err(|error| format!("resolve host user SID: {error}"))?;
        let host_wide = wide_str(&host_sid);
        let reader_wide = wide_str(reader_sid);
        let mut host_psid: PSID = null_mut();
        let mut reader_psid: PSID = null_mut();
        unsafe {
            if ConvertStringSidToSidW(host_wide.as_ptr(), &mut host_psid) == 0 {
                return Err(last_error("ConvertStringSidToSidW(host)"));
            }
            if ConvertStringSidToSidW(reader_wide.as_ptr(), &mut reader_psid) == 0 {
                LocalFree(host_psid as HLOCAL);
                return Err(last_error("ConvertStringSidToSidW(reader)"));
            }
            let mut entries: [EXPLICIT_ACCESS_W; 3] = zeroed();
            entries[0].grfAccessPermissions = FILE_ALL_ACCESS;
            entries[0].grfAccessMode = GRANT_ACCESS;
            entries[0].grfInheritance = SUB_CONTAINERS_AND_OBJECTS_INHERIT;
            entries[0].Trustee.TrusteeForm = TRUSTEE_IS_SID;
            entries[0].Trustee.TrusteeType = TRUSTEE_IS_UNKNOWN;
            entries[0].Trustee.ptstrName = host_psid as *mut u16;

            entries[1].grfAccessPermissions = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
            entries[1].grfAccessMode = GRANT_ACCESS;
            entries[1].grfInheritance = SUB_CONTAINERS_AND_OBJECTS_INHERIT;
            entries[1].Trustee.TrusteeForm = TRUSTEE_IS_SID;
            entries[1].Trustee.TrusteeType = TRUSTEE_IS_UNKNOWN;
            entries[1].Trustee.ptstrName = reader_psid as *mut u16;

            entries[2].grfAccessPermissions = DELETE
                | FILE_DELETE_CHILD
                | WRITE_DAC
                | WRITE_OWNER
                | FILE_WRITE_DATA
                | FILE_APPEND_DATA
                | FILE_WRITE_EA
                | FILE_WRITE_ATTRIBUTES;
            entries[2].grfAccessMode = DENY_ACCESS;
            entries[2].grfInheritance = NO_INHERITANCE;
            entries[2].Trustee.TrusteeForm = TRUSTEE_IS_SID;
            entries[2].Trustee.TrusteeType = TRUSTEE_IS_UNKNOWN;
            entries[2].Trustee.ptstrName = reader_psid as *mut u16;

            let mut acl: *mut ACL = null_mut();
            let result =
                SetEntriesInAclW(entries.len() as u32, entries.as_ptr(), null_mut(), &mut acl);
            if result != ERROR_SUCCESS {
                LocalFree(host_psid as HLOCAL);
                LocalFree(reader_psid as HLOCAL);
                return Err(format!("SetEntriesInAclW failed with Win32 error {result}"));
            }
            let result = SetNamedSecurityInfoW(
                path_wide.as_ptr() as *mut u16,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                acl,
                null_mut(),
            );
            LocalFree(acl as HLOCAL);
            LocalFree(host_psid as HLOCAL);
            LocalFree(reader_psid as HLOCAL);
            if result != ERROR_SUCCESS {
                return Err(format!(
                    "SetNamedSecurityInfoW({}) failed with Win32 error {result}",
                    path.display()
                ));
            }
        }
        Ok(())
    }

    pub(super) fn verify_target_workspace_sid(
        process: HANDLE,
        expected: &str,
    ) -> Result<(), String> {
        let mut token: HANDLE = null_mut();
        unsafe {
            if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
                return Err(last_error("OpenProcessToken(target)"));
            }
            let mut needed = 0u32;
            GetTokenInformation(token, TokenRestrictedSids, null_mut(), 0, &mut needed);
            if needed == 0 {
                CloseHandle(token);
                return Err("target token carries no restricted SIDs".to_string());
            }
            let mut data = vec![0u8; needed as usize];
            if GetTokenInformation(
                token,
                TokenRestrictedSids,
                data.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            ) == 0
            {
                CloseHandle(token);
                return Err(last_error("GetTokenInformation(TokenRestrictedSids)"));
            }
            let groups = &*(data.as_ptr() as *const TOKEN_GROUPS);
            let mut found = false;
            for index in 0..groups.GroupCount {
                let sid = groups.Groups[index as usize].Sid;
                let mut text: *mut u16 = null_mut();
                if ConvertSidToStringSidW(sid, &mut text) != 0 {
                    let length = (0..).take_while(|&offset| *text.add(offset) != 0).count();
                    let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
                    LocalFree(text as HLOCAL);
                    if value == expected {
                        found = true;
                        break;
                    }
                }
            }
            CloseHandle(token);
            if !found {
                return Err(format!(
                    "target token does not carry the expected workspace SID {expected}"
                ));
            }
        }
        Ok(())
    }

    /// The shim is built for the host's architecture. Reject WOW64 targets and
    /// any target whose native machine differs before attempting injection.
    pub(super) fn verify_target_architecture(process: HANDLE) -> Result<(), String> {
        const IMAGE_FILE_MACHINE_UNKNOWN: u16 = 0;
        type IsWow64Process2Fn = unsafe extern "system" fn(HANDLE, *mut u16, *mut u16) -> i32;
        unsafe {
            let kernel32 = GetModuleHandleW(wide_str("kernel32.dll").as_ptr());
            if kernel32.is_null() {
                return Err(last_error("GetModuleHandleW(kernel32.dll)"));
            }
            let address = GetProcAddress(kernel32, b"IsWow64Process2\0".as_ptr())
                .ok_or_else(|| last_error("GetProcAddress(IsWow64Process2)"))?;
            let is_wow64_process2: IsWow64Process2Fn = std::mem::transmute(address);

            let mut target_process_machine = 0u16;
            let mut target_native_machine = 0u16;
            if is_wow64_process2(
                process,
                &mut target_process_machine,
                &mut target_native_machine,
            ) == 0
            {
                return Err(last_error("IsWow64Process2(target)"));
            }
            let mut host_process_machine = 0u16;
            let mut host_native_machine = 0u16;
            if is_wow64_process2(
                GetCurrentProcess(),
                &mut host_process_machine,
                &mut host_native_machine,
            ) == 0
            {
                return Err(last_error("IsWow64Process2(host)"));
            }
            if target_process_machine != IMAGE_FILE_MACHINE_UNKNOWN
                || target_native_machine != host_native_machine
            {
                return Err(format!(
                    "MSYS shim architecture mismatch: target process machine {target_process_machine:#06x}, native machine {target_native_machine:#06x}; host native machine {host_native_machine:#06x}"
                ));
            }
        }
        Ok(())
    }

    pub(super) fn inject_suspended(process: HANDLE, dll_path: &Path) -> Result<(), String> {
        unsafe {
            let kernel32 = GetModuleHandleW(wide_str("kernel32.dll").as_ptr());
            if kernel32.is_null() {
                return Err(last_error("GetModuleHandleW(kernel32.dll)"));
            }
            let load_library = GetProcAddress(kernel32, b"LoadLibraryW\0".as_ptr());
            let load_library =
                load_library.ok_or_else(|| last_error("GetProcAddress(LoadLibraryW)"))?;

            let path_wide = wide(dll_path.as_os_str());
            let bytes = path_wide.len() * std::mem::size_of::<u16>();
            let remote = VirtualAllocEx(
                process,
                null_mut(),
                bytes,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            if remote.is_null() {
                return Err(last_error("VirtualAllocEx"));
            }
            let mut written = 0usize;
            if WriteProcessMemory(
                process,
                remote,
                path_wide.as_ptr() as *const c_void,
                bytes,
                &mut written,
            ) == 0
                || written != bytes
            {
                VirtualFreeEx(process, remote, 0, MEM_RELEASE);
                return Err(last_error("WriteProcessMemory"));
            }
            let start: unsafe extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(load_library);
            let thread =
                CreateRemoteThread(process, null_mut(), 0, Some(start), remote, 0, null_mut());
            if thread.is_null() {
                VirtualFreeEx(process, remote, 0, MEM_RELEASE);
                return Err(last_error("CreateRemoteThread"));
            }
            let wait = WaitForSingleObject(thread, 30_000);
            if wait != WAIT_OBJECT_0 {
                CloseHandle(thread);
                VirtualFreeEx(process, remote, 0, MEM_RELEASE);
                return Err(format!(
                    "LoadLibraryW remote thread did not finish (wait status {wait})"
                ));
            }
            let mut exit_code = 0u32;
            let queried = GetExitCodeThread(thread, &mut exit_code);
            CloseHandle(thread);
            VirtualFreeEx(process, remote, 0, MEM_RELEASE);
            if queried == 0 {
                return Err(last_error("GetExitCodeThread"));
            }
            if exit_code == 0 {
                return Err(
                    "injected MSYS shim rejected the target (DllMain returned FALSE)".to_string(),
                );
            }
        }
        Ok(())
    }
}
