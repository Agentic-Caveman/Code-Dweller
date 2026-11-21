#[test]
#[ignore = "two-workspace named-pipe DACL repair isolation proof"]
fn contained_pipe_dacl_repair_workspace_isolation() {
    use std::{
        panic::{catch_unwind, AssertUnwindSafe},
        path::PathBuf,
        thread,
        time::{Duration, Instant},
    };

    struct ReleaseSignal(PathBuf);
    impl Drop for ReleaseSignal {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "release");
        }
    }

    let git = git_executable();
    let workspace_a = fixture("pipe-acl-a", &git, ContainmentMode::Contained);
    let workspace_b = fixture("pipe-acl-b", &git, ContainmentMode::Contained);
    let executable = std::env::current_exe().expect("current test executable");
    let probe_a = workspace_a.repo.join("pipe-acl-probe.exe");
    let probe_b = workspace_b.repo.join("pipe-acl-probe.exe");
    std::fs::copy(&executable, &probe_a).expect("copy probe into workspace A");
    std::fs::copy(&executable, &probe_b).expect("copy probe into workspace B");

    let pipe_name = format!(r"\\.\pipe\cdw-acl-{}", uuid::Uuid::new_v4().simple());
    let ready_path = workspace_a.repo.join("pipe-acl-ready.txt");
    let release_path = workspace_a.repo.join("pipe-acl-release.txt");
    let child_ready_path = workspace_a.repo.join("pipe-acl-child-ready.txt");
    let child_release_path = workspace_a.repo.join("pipe-acl-child-release.txt");
    let config_a = workspace_a.repo.join("pipe-acl-a-config.txt");
    let config_b = workspace_b.repo.join("pipe-acl-b-config.txt");
    for path in [
        &ready_path,
        &release_path,
        &child_ready_path,
        &child_release_path,
    ] {
        let _ = std::fs::remove_file(path);
    }
    let config_text = format!(
        "{pipe_name}\n{}\n{}\n{}\n{}",
        ready_path.display(),
        release_path.display(),
        child_ready_path.display(),
        child_release_path.display(),
    );
    std::fs::write(&config_a, config_text.as_bytes())
        .expect("write workspace A pipe fixture config");
    std::fs::write(&config_b, pipe_name.as_bytes()).expect("write workspace B pipe fixture config");

    let a_args = [
        "--exact",
        "flint_host::flint_windows_release_smoke::contained_pipe_dacl_repair_workspace_a_server",
        "--ignored",
        "--nocapture",
    ];
    thread::scope(|scope| {
        let a_thread = scope.spawn(|| {
            execute(
                &workspace_a,
                &probe_a,
                &a_args,
                ContainmentMode::Contained,
                Duration::from_secs(60),
            )
        });
        let _release_signal = ReleaseSignal(release_path.clone());

        let ready_deadline = Instant::now() + Duration::from_secs(30);
        let mut ready = None;
        while !a_thread.is_finished() && Instant::now() < ready_deadline {
            if let Ok(value) = std::fs::read_to_string(&ready_path) {
                if !value.trim().is_empty() {
                    ready = Some(value);
                    break;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }

        let b_args = [
        "--exact",
        "flint_host::flint_windows_release_smoke::contained_pipe_dacl_repair_workspace_b_client",
        "--ignored",
        "--nocapture",
    ];
        let b_result = ready.as_ref().map(|_| {
            catch_unwind(AssertUnwindSafe(|| {
                execute(
                    &workspace_b,
                    &probe_b,
                    &b_args,
                    ContainmentMode::Contained,
                    Duration::from_secs(30),
                )
            }))
        });

        let release_error = std::fs::write(&release_path, "release").err();
        drop(_release_signal);
        let a_output = a_thread.join().unwrap_or_else(|payload| {
            let detail = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("unknown A-thread panic");
            panic!("workspace A launcher thread failed: {detail}");
        });
        if let Some(error) = release_error {
            panic!("could not signal workspace A server: {error}");
        }
        let b_output = match b_result {
            Some(Ok(output)) => output,
            Some(Err(payload)) => {
                let detail = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("unknown B-thread panic");
                panic!("workspace B contained-client probe failed: {detail}");
            }
            None => panic!(
                "workspace A pipe server did not become ready: stdout={} stderr={}",
                a_output.stdout, a_output.stderr
            ),
        };

        let sid_a = a_output
            .execution_security
            .as_ref()
            .and_then(|security| security.get("workspaceCapabilitySid"))
            .and_then(serde_json::Value::as_str)
            .expect("workspace A launch reports its authoritative capability SID");
        let sid_b = b_output
            .execution_security
            .as_ref()
            .and_then(|security| security.get("workspaceCapabilitySid"))
            .and_then(serde_json::Value::as_str)
            .expect("workspace B launch reports its authoritative capability SID");
        assert_ne!(
            sid_a, sid_b,
            "the fixtures must use distinct workspace capabilities"
        );
        assert_eq!(
            ready.unwrap().trim(),
            sid_a,
            "pipe ACE must use the authoritative workspace A SID"
        );
        assert!(a_output.stdout.contains("PIPE A REPAIRED"), "{a_output:?}");
        assert!(
            a_output.stdout.contains("PIPE A CHILD MARKER"),
            "{a_output:?}"
        );
        assert!(
            b_output.stdout.contains("PIPE B DENIED error=5"),
            "{b_output:?}"
        );
        eprintln!("COMPAT PIPE ACL baseline=5 repaired=0 original_aces=preserved child_marker=verified other_workspace=5 authoritative_sids=distinct");
    });
}

#[test]
#[ignore = "contained workspace A named-pipe server fixture"]
fn contained_pipe_dacl_repair_workspace_a_server() {
    use std::{
        ffi::c_void,
        path::PathBuf,
        time::{Duration, Instant},
    };

    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE},
        Security::Authorization::{
            ConvertSidToStringSidW, GetSecurityInfo, SetEntriesInAclW, SetSecurityInfo,
            EXPLICIT_ACCESS_W, GRANT_ACCESS, SE_KERNEL_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN,
            TRUSTEE_W,
        },
        Security::{
            AclSizeInformation, GetAce, GetAclInformation, GetTokenInformation,
            TokenRestrictedSids, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION,
            TOKEN_GROUPS, TOKEN_QUERY,
        },
        Storage::FileSystem::{CreateFileW, OPEN_EXISTING},
        System::{
            Pipes::{CreateNamedPipeW, DisconnectNamedPipe},
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    };

    struct PipeHandle(HANDLE);
    impl Drop for PipeHandle {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }
    impl PipeHandle {
        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    struct LocalMemory(*mut c_void);
    impl Drop for LocalMemory {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { windows_sys::Win32::Foundation::LocalFree(self.0) };
            }
        }
    }

    unsafe fn acl_aces(dacl: *const ACL) -> Vec<Vec<u8>> {
        let mut info: ACL_SIZE_INFORMATION = std::mem::zeroed();
        assert_ne!(
            GetAclInformation(
                dacl,
                &mut info as *mut _ as *mut c_void,
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            ),
            0,
            "GetAclInformation failed: {}",
            GetLastError(),
        );
        let mut aces = Vec::with_capacity(info.AceCount as usize);
        for index in 0..info.AceCount {
            let mut ace: *const ACE_HEADER = std::ptr::null();
            assert_ne!(
                GetAce(dacl, index, &mut ace as *mut _ as *mut _),
                0,
                "GetAce failed: {}",
                GetLastError(),
            );
            assert!(!ace.is_null());
            aces.push(
                std::slice::from_raw_parts(ace.cast::<u8>(), (*ace).AceSize as usize).to_vec(),
            );
        }
        aces
    }

    unsafe fn workspace_sid() -> String {
        let mut token = std::ptr::null_mut();
        assert_ne!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token),
            0
        );
        let token = PipeHandle(token);
        let mut needed = 0u32;
        let _ = GetTokenInformation(
            token.raw(),
            TokenRestrictedSids,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
        assert!(
            needed > 0,
            "TokenRestrictedSids size query failed: {}",
            GetLastError()
        );
        let mut bytes = vec![0u8; needed as usize];
        assert_ne!(
            GetTokenInformation(
                token.raw(),
                TokenRestrictedSids,
                bytes.as_mut_ptr().cast(),
                needed,
                &mut needed
            ),
            0,
            "GetTokenInformation(TokenRestrictedSids) failed: {}",
            GetLastError(),
        );
        let groups = &*(bytes.as_ptr().cast::<TOKEN_GROUPS>());
        assert!(
            groups.GroupCount > 0,
            "contained target has no restricting SIDs"
        );
        let sid = groups.Groups[0].Sid;
        let mut text = std::ptr::null_mut();
        assert_ne!(
            ConvertSidToStringSidW(sid, &mut text),
            0,
            "ConvertSidToStringSidW failed: {}",
            GetLastError()
        );
        let text_mem = LocalMemory(text.cast());
        let length = (0..).take_while(|&offset| *text.add(offset) != 0).count();
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        drop(text_mem);
        value
    }

    unsafe fn disconnect_for_next_client(server: HANDLE) {
        let disconnected = DisconnectNamedPipe(server);
        let error = if disconnected == 0 { GetLastError() } else { 0 };
        assert!(
            disconnected != 0 || error == 233,
            "DisconnectNamedPipe failed: {error}"
        );
    }

    // Additional instances share the first instance's DACL; keep one instance open during replacement.
    unsafe fn create_additional_pipe_instance(name: &[u16]) -> HANDLE {
        let handle = CreateNamedPipeW(
            name.as_ptr(),
            0x0000_0003 | 0x0004_0000,
            0x0000_0008,
            2,
            4096,
            4096,
            0,
            std::ptr::null(),
        );
        assert_ne!(
            handle,
            INVALID_HANDLE_VALUE,
            "CreateNamedPipeW(additional instance) failed: {}",
            GetLastError()
        );
        handle
    }

    let config_text =
        std::fs::read_to_string("pipe-acl-a-config.txt").expect("read workspace A pipe config");
    let mut config = config_text.lines();
    let pipe_name = config.next().expect("pipe name").to_owned();
    let ready_path = PathBuf::from(config.next().expect("ready path"));
    let release_path = PathBuf::from(config.next().expect("release path"));
    let child_ready_path = PathBuf::from(config.next().expect("child ready path"));
    let child_release_path = PathBuf::from(config.next().expect("child release path"));
    let sid = unsafe { workspace_sid() };
    let pipe_wide: Vec<u16> = pipe_name.encode_utf16().chain([0]).collect();
    let child_config = format!(
        "{pipe_name}\n{}\n{}",
        child_ready_path.display(),
        child_release_path.display(),
    );
    std::fs::write("pipe-acl-a-client.txt", child_config.as_bytes())
        .expect("write same-workspace child pipe name");

    const CLIENT_ACCESS: u32 = 0x4004_0080;
    let server = unsafe {
        CreateNamedPipeW(
            pipe_wide.as_ptr(),
            0x0000_0003 | 0x0004_0000 | 0x0008_0000,
            0x0000_0008,
            2,
            4096,
            4096,
            0,
            std::ptr::null(),
        )
    };
    assert_ne!(
        server,
        INVALID_HANDLE_VALUE,
        "CreateNamedPipeW failed: {}",
        unsafe { GetLastError() }
    );
    let server = PipeHandle(server);

    let before = unsafe {
        CreateFileW(
            pipe_wide.as_ptr(),
            CLIENT_ACCESS,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    let before_error = if before == INVALID_HANDLE_VALUE {
        unsafe { GetLastError() }
    } else {
        0
    };
    if before != INVALID_HANDLE_VALUE {
        unsafe { CloseHandle(before) };
    }
    assert_eq!(
        before_error, 5,
        "default pipe must deny the exact client mask before repair"
    );

    let mut descriptor = std::ptr::null_mut();
    let mut dacl = std::ptr::null_mut();
    let query = unsafe {
        GetSecurityInfo(
            server.raw(),
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    assert_eq!(query, 0, "GetSecurityInfo(named pipe) failed");
    assert!(
        !dacl.is_null(),
        "refuse to mutate a pipe with a null or absent DACL"
    );
    let descriptor = LocalMemory(descriptor.cast());
    let original_aces = unsafe { acl_aces(dacl) };

    let workspace_sid_w: Vec<u16> = sid.encode_utf16().chain([0]).collect();
    let mut workspace_sid_ptr = std::ptr::null_mut();
    assert_ne!(
        unsafe {
            windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW(
                workspace_sid_w.as_ptr(),
                &mut workspace_sid_ptr,
            )
        },
        0,
        "ConvertStringSidToSidW failed: {}",
        unsafe { GetLastError() },
    );
    let workspace_sid_mem = LocalMemory(workspace_sid_ptr.cast());
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: CLIENT_ACCESS,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: 0,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: workspace_sid_ptr.cast(),
        },
    };
    let mut replacement = std::ptr::null_mut();
    assert_eq!(
        unsafe { SetEntriesInAclW(1, &entry, dacl, &mut replacement) },
        0,
        "SetEntriesInAclW failed"
    );
    assert!(!replacement.is_null());
    let replacement_mem = LocalMemory(replacement.cast());
    let repaired_aces = unsafe { acl_aces(replacement) };
    assert_eq!(
        repaired_aces.len(),
        original_aces.len() + 1,
        "repair must add one ACE and retain the original count"
    );
    assert!(
        original_aces.iter().all(|ace| repaired_aces.contains(ace)),
        "repair must preserve every original ACE"
    );
    let set = unsafe {
        SetSecurityInfo(
            server.raw(),
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            replacement,
            std::ptr::null_mut(),
        )
    };
    assert_eq!(
        set, 0,
        "SetSecurityInfo(named pipe) failed under WRITE_RESTRICTED"
    );
    let mut verified_descriptor = std::ptr::null_mut();
    let mut verified_dacl = std::ptr::null_mut();
    assert_eq!(
        unsafe {
            GetSecurityInfo(
                server.raw(),
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut verified_dacl,
                std::ptr::null_mut(),
                &mut verified_descriptor,
            )
        },
        0
    );
    let verified_memory = LocalMemory(verified_descriptor.cast());
    assert!(!verified_dacl.is_null());
    let verified_aces = unsafe { acl_aces(verified_dacl) };
    assert_eq!(verified_aces.len(), original_aces.len() + 1);
    assert!(
        original_aces.iter().all(|ace| verified_aces.contains(ace)),
        "live repaired DACL lost an existing ACE"
    );
    drop(verified_memory);
    drop(replacement_mem);
    drop(descriptor);
    drop(workspace_sid_mem);

    let repaired_client = unsafe {
        CreateFileW(
            pipe_wide.as_ptr(),
            CLIENT_ACCESS,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    let repaired_error = if repaired_client == INVALID_HANDLE_VALUE {
        unsafe { GetLastError() }
    } else {
        0
    };
    assert_ne!(
        repaired_client, INVALID_HANDLE_VALUE,
        "workspace SID ACE did not repair the exact client open: {repaired_error}"
    );
    unsafe { disconnect_for_next_client(server.raw()) };
    let repaired_client = PipeHandle(repaired_client);
    drop(repaired_client);
    let child_server = PipeHandle(unsafe { create_additional_pipe_instance(&pipe_wide) });
    drop(server);
    let server = child_server;

    let mut child =
        std::process::Command::new(std::env::current_exe().expect("current test executable"));
    crate::windows_spawn::mark_no_window(&mut child);
    let mut child = child
        .args([
            "--exact",
            "flint_host::flint_windows_release_smoke::contained_pipe_dacl_repair_workspace_a_client",
            "--ignored",
            "--nocapture",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .expect("launch same-workspace client child");

    struct ChildReleaseSignal(PathBuf);
    impl Drop for ChildReleaseSignal {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "release");
        }
    }
    let _child_release_signal = ChildReleaseSignal(child_release_path.clone());
    let child_deadline = Instant::now() + Duration::from_secs(15);
    while !child_ready_path.is_file() && Instant::now() < child_deadline {
        if let Some(status) = child.try_wait().expect("poll same-workspace client child") {
            panic!("same-workspace client exited before connecting: {status}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        child_ready_path.is_file(),
        "same-workspace child did not publish its connected marker"
    );

    let connected = unsafe {
        windows_sys::Win32::System::Pipes::ConnectNamedPipe(server.raw(), std::ptr::null_mut())
    };
    let connect_error = if connected == 0 {
        unsafe { GetLastError() }
    } else {
        0
    };
    assert!(
        connected != 0 || connect_error == 535,
        "ConnectNamedPipe failed: {connect_error}"
    );
    let mut received = [0u8; 64];
    let mut received_len = 0u32;
    assert_ne!(
        unsafe {
            windows_sys::Win32::Storage::FileSystem::ReadFile(
                server.raw(),
                received.as_mut_ptr(),
                received.len() as u32,
                &mut received_len,
                std::ptr::null_mut(),
            )
        },
        0,
        "read same-workspace marker failed: {}",
        unsafe { GetLastError() },
    );
    assert_eq!(
        &received[..received_len as usize],
        b"workspace-a-child-marker"
    );
    std::fs::write(&child_release_path, "release").expect("release same-workspace child");
    drop(_child_release_signal);
    let child_status = child.wait().expect("wait same-workspace client child");
    assert!(
        child_status.success(),
        "same-workspace child could not write to the repaired pipe: {child_status}"
    );
    unsafe { disconnect_for_next_client(server.raw()) };
    let b_server = PipeHandle(unsafe { create_additional_pipe_instance(&pipe_wide) });
    drop(server);
    let _server = b_server;

    let ready_temp = ready_path.with_extension("tmp");
    std::fs::write(&ready_temp, &sid).expect("write workspace A readiness");
    std::fs::rename(&ready_temp, &ready_path).expect("publish workspace A readiness");
    let deadline = Instant::now() + Duration::from_secs(45);
    while !release_path.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        release_path.is_file(),
        "workspace A server timed out waiting for workspace B probe"
    );
    println!("PIPE A REPAIRED sid={sid}");
    println!("PIPE A CHILD MARKER bytes={received_len}");
}

#[test]
#[ignore = "contained workspace A same-workspace named-pipe client fixture"]
fn contained_pipe_dacl_repair_workspace_a_client() {
    use std::path::PathBuf;

    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{CreateFileW, WriteFile, OPEN_EXISTING},
    };

    const CLIENT_ACCESS: u32 = 0x4004_0080;
    let config =
        std::fs::read_to_string("pipe-acl-a-client.txt").expect("read same-workspace pipe config");
    let mut config = config.lines();
    let pipe_name = config.next().expect("pipe name").to_owned();
    let ready_path = PathBuf::from(config.next().expect("child ready path"));
    let release_path = PathBuf::from(config.next().expect("child release path"));
    let pipe: Vec<u16> = pipe_name.encode_utf16().chain([0]).collect();
    unsafe {
        let client = CreateFileW(
            pipe.as_ptr(),
            CLIENT_ACCESS,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        let error = if client == INVALID_HANDLE_VALUE {
            GetLastError()
        } else {
            0
        };
        assert_ne!(
            client, INVALID_HANDLE_VALUE,
            "same-workspace child open failed: {error}"
        );
        let marker = b"workspace-a-child-marker";
        let mut written = 0u32;
        let write = WriteFile(
            client,
            marker.as_ptr(),
            marker.len() as u32,
            &mut written,
            std::ptr::null_mut(),
        );
        let write_error = if write == 0 { GetLastError() } else { 0 };
        assert_ne!(write, 0, "same-workspace child write failed: {write_error}");
        assert_eq!(written as usize, marker.len());
        std::fs::write(&ready_path, "connected").expect("publish child connection readiness");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
        while !release_path.is_file() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            release_path.is_file(),
            "same-workspace child timed out waiting for server read"
        );
        CloseHandle(client);
    }
}

#[test]
#[ignore = "contained workspace B named-pipe denial fixture"]
fn contained_pipe_dacl_repair_workspace_b_client() {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{CreateFileW, OPEN_EXISTING},
    };

    const CLIENT_ACCESS: u32 = 0x4004_0080;
    let pipe_name = std::fs::read_to_string("pipe-acl-b-config.txt")
        .expect("read workspace B pipe config")
        .trim()
        .to_owned();
    let pipe: Vec<u16> = pipe_name.encode_utf16().chain([0]).collect();
    unsafe {
        let client = CreateFileW(
            pipe.as_ptr(),
            CLIENT_ACCESS,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        let error = if client == INVALID_HANDLE_VALUE {
            GetLastError()
        } else {
            0
        };
        if client != INVALID_HANDLE_VALUE {
            CloseHandle(client);
        }
        println!("PIPE B DENIED error={error}");
        assert_eq!(error, 5, "workspace B must be denied the workspace A pipe");
    }
}
