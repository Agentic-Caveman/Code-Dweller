#[test]
#[ignore = "verify the diagnostic shim does not modify a pre-existing host pipe DACL"]
fn contained_pipe_shim_preserves_external_pipe_acl() {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, LocalFree, INVALID_HANDLE_VALUE},
        Security::Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
            ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
            SE_KERNEL_OBJECT,
        },
        Security::{
            GetTokenInformation, TokenLogonSid, DACL_SECURITY_INFORMATION, SECURITY_ATTRIBUTES,
            TOKEN_GROUPS, TOKEN_QUERY,
        },
        System::{
            Pipes::CreateNamedPipeW,
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    };
    let fixture = fixture(
        "pipe-shim-external",
        &git_executable(),
        ContainmentMode::Contained,
    );
    std::fs::write(fixture.repo.join("pipe-poc-mode.txt"), "native-quiet").unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let driver = fixture.repo.join("pipe-compat-probe.exe");
    let dll = fixture.repo.join("pipe-compat.dll");
    let child = fixture.repo.join("pipe-object-child.exe");
    std::fs::copy(
        source.join("src-tauri/target/pipe-compatibility-poc/pipe-compat-probe.exe"),
        &driver,
    )
    .unwrap();
    std::fs::copy(
        source.join("src-tauri/target/pipe-compatibility-poc/pipe-compat.dll"),
        &dll,
    )
    .unwrap();
    std::fs::copy(std::env::current_exe().unwrap(), &child).unwrap();
    let pipe_name = format!(r"\\.\pipe\cdw-external-{}", uuid::Uuid::new_v4());
    std::fs::write(fixture.repo.join("external-pipe.txt"), &pipe_name).unwrap();
    let sandbox = crate::sandbox_account::load_sandbox_record(&fixture.paths.data_root)
        .unwrap()
        .unwrap()
        .account_sid;
    let host = crate::sandbox_account::current_process_user_sid().unwrap();
    unsafe {
        let mut token = std::ptr::null_mut();
        assert_ne!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token),
            0
        );
        let mut needed = 0;
        GetTokenInformation(token, TokenLogonSid, std::ptr::null_mut(), 0, &mut needed);
        let mut groups = vec![0u8; needed as usize];
        assert_ne!(
            GetTokenInformation(
                token,
                TokenLogonSid,
                groups.as_mut_ptr().cast(),
                needed,
                &mut needed
            ),
            0
        );
        CloseHandle(token);
        let groups = &*groups.as_ptr().cast::<TOKEN_GROUPS>();
        assert_eq!(groups.GroupCount, 1);
        let mut logon = std::ptr::null_mut();
        assert_ne!(ConvertSidToStringSidW(groups.Groups[0].Sid, &mut logon), 0);
        let length = (0..).take_while(|&offset| *logon.add(offset) != 0).count();
        let logon_sid = String::from_utf16_lossy(std::slice::from_raw_parts(logon, length));
        LocalFree(logon.cast());
        // Deliberately permit the existing instance through this exact logon;
        // a denied instance could conceal an unsafe repair implementation.
        let sddl: Vec<u16> = format!("D:P(A;;GA;;;{host})(A;;GA;;;{sandbox})(A;;GA;;;{logon_sid})")
            .encode_utf16()
            .chain([0])
            .collect();
        let mut descriptor = std::ptr::null_mut();
        assert_ne!(
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor,
                std::ptr::null_mut()
            ),
            0
        );
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let pipe: Vec<u16> = pipe_name.encode_utf16().chain([0]).collect();
        let server = CreateNamedPipeW(
            pipe.as_ptr(),
            3 | 0x40000 | 0x80000,
            8,
            2,
            4096,
            4096,
            0,
            &attributes,
        );
        LocalFree(descriptor);
        assert_ne!(
            server,
            INVALID_HANDLE_VALUE,
            "external server creation failed: {}",
            GetLastError()
        );
        let snapshot = || {
            let mut descriptor = std::ptr::null_mut();
            assert_eq!(
                GetSecurityInfo(
                    server,
                    SE_KERNEL_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut descriptor
                ),
                0
            );
            let mut text = std::ptr::null_mut();
            let mut length = 0;
            assert_ne!(
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    descriptor,
                    1,
                    DACL_SECURITY_INFORMATION,
                    &mut text,
                    &mut length
                ),
                0
            );
            let length = (0..).take_while(|&offset| *text.add(offset) != 0).count();
            let result = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
            LocalFree(text.cast());
            LocalFree(descriptor);
            result
        };
        let before = snapshot();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let command = format!("\"{}\" --exact flint_host::flint_windows_release_smoke::pipe_shim_external_instance_child --ignored --nocapture", child.display());
            execute(
                &fixture,
                &driver,
                &[dll.to_str().unwrap(), &command],
                ContainmentMode::Contained,
                Duration::from_secs(30),
            )
        }));
        let after = snapshot();
        CloseHandle(server);
        let output = result.unwrap_or_else(|error| std::panic::resume_unwind(error));
        assert!(output.stdout.contains("EXTERNAL INSTANCE OPENED"));
        assert_eq!(
            before, after,
            "shim changed the DACL of a pre-existing host pipe"
        );
        eprintln!("COMPAT PIPE SHIM external_instance=opened original_host_dacl=unchanged");
    }
}

#[test]
#[ignore = "native child fixture for external pipe DACL preservation"]
fn pipe_shim_external_instance_child() {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE},
        System::Pipes::CreateNamedPipeW,
    };
    let name = std::fs::read_to_string("external-pipe.txt").unwrap();
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    unsafe {
        let server = CreateNamedPipeW(
            name.as_ptr(),
            3 | 0x40000,
            8,
            2,
            4096,
            4096,
            0,
            std::ptr::null(),
        );
        assert_ne!(
            server,
            INVALID_HANDLE_VALUE,
            "existing host pipe instance must be opened to exercise the unmodified fallback: {}",
            GetLastError()
        );
        CloseHandle(server);
    }
    println!("EXTERNAL INSTANCE OPENED");
}
