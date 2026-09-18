//! F3 diagnostic: isolate which parameter of the runner-side
//! CreateProcessAsUserW call fails with ERROR_INVALID_PARAMETER (87).
//!
//! Each variant calls CreateProcessAsUserW with a minimal, valid setup
//! and prints the result. The first variant that succeeds (or the last
//! that fails) pinpoints the offending parameter.

fn main() {
    unsafe {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{
            CloseHandle, GetLastError, HANDLE,
        };
        use windows_sys::Win32::System::Threading::{
            CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken,
            PROCESS_INFORMATION, STARTUPINFOEXW, STARTUPINFOW,
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
            EXTENDED_STARTUPINFO_PRESENT, STARTF_USESTDHANDLES,
            ResumeThread, WaitForSingleObject,
        };
        use windows_sys::Win32::Security::{
            TOKEN_ASSIGN_PRIMARY, TOKEN_QUERY, TOKEN_USER,
        };

        // 1. Open the process token with the rights CreateProcessAsUserW needs.
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            println!(
                "V0 token open failed: {}",
                GetLastError()
            );
            return;
        }
        println!("token ok = {:p}", token);

        // 2. Build a minimal command line.
        let cmd: Vec<u16> = "cmd.exe /c exit 0"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let cwd_wide: Vec<u16> = "C:\\".encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        // An empty-but-valid environment block (single null-terminator for
        // CREATE_UNICODE_ENVIRONMENT is acceptable when the block is "empty").
        let empty_env: [u16; 1] = [0];

        // 3. Probe the variants.
        macro_rules! probe {
            ($name:expr, $call:expr) => {{
                let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
                let ok = $call(&mut pi);
                if ok == 0 {
                    println!("{} FAILED: {}", $name, GetLastError());
                } else {
                    WaitForSingleObject(pi.hProcess, 10000);
                    ResumeThread(pi.hThread);
                    CloseHandle(pi.hProcess);
                    CloseHandle(pi.hThread);
                    println!("{} OK (pid={})", $name, pi.dwProcessId);
                }
            }};
        }

        // Variant A: plain STARTUPINFOW, no flags, no env, no cwd.
        probe!(
            "A plain",
            &|pi: &mut PROCESS_INFORMATION| -> i32 {
                let mut cmd = cmd.clone();
                let mut si: STARTUPINFOW = std::mem::zeroed();
                si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
                CreateProcessAsUserW(
                    token,
                    std::ptr::null(),
                    cmd.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    CREATE_NO_WINDOW | CREATE_SUSPENDED,
                    std::ptr::null(),
                    std::ptr::null(),
                    &si as *const STARTUPINFOW,
                    pi,
                ) as i32
            }
        );

        // Variant B: plain STARTUPINFOW with USESTDHANDLES + null stdio.
        probe!(
            "B stdnull",
            &|pi: &mut PROCESS_INFORMATION| -> i32 {
                let mut cmd = cmd.clone();
                let mut si: STARTUPINFOW = std::mem::zeroed();
                si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
                si.dwFlags = STARTF_USESTDHANDLES;
                CreateProcessAsUserW(
                    token,
                    std::ptr::null(),
                    cmd.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    CREATE_NO_WINDOW | CREATE_SUSPENDED,
                    std::ptr::null(),
                    std::ptr::null(),
                    &si as *const STARTUPINFOW,
                    pi,
                ) as i32
            }
        );

        // Variant C: extended STARTUPINFOEXW, no attr list, no flags.
        probe!(
            "C ext",
            &|pi: &mut PROCESS_INFORMATION| -> i32 {
                let mut cmd = cmd.clone();
                let mut si: STARTUPINFOEXW = std::mem::zeroed();
                si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
                CreateProcessAsUserW(
                    token,
                    std::ptr::null(),
                    cmd.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    CREATE_NO_WINDOW | CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT,
                    std::ptr::null(),
                    std::ptr::null(),
                    &si as *const STARTUPINFOEXW as *const STARTUPINFOW,
                    pi,
                ) as i32
            }
        );

        // Variant D: extended + USESTDHANDLES + null stdio.
        probe!(
            "D extstdnull",
            &|pi: &mut PROCESS_INFORMATION| -> i32 {
                let mut cmd = cmd.clone();
                let mut si: STARTUPINFOEXW = std::mem::zeroed();
                si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
                si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                CreateProcessAsUserW(
                    token,
                    std::ptr::null(),
                    cmd.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    CREATE_NO_WINDOW | CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT,
                    std::ptr::null(),
                    std::ptr::null(),
                    &si as *const STARTUPINFOEXW as *const STARTUPINFOW,
                    pi,
                ) as i32
            }
        );

        // Variant E: extended + Unicode env (empty block = single null).
        probe!(
            "F unicode-env",
            &|pi: &mut PROCESS_INFORMATION| -> i32 {
                let mut cmd = cmd.clone();
                let mut si: STARTUPINFOEXW = std::mem::zeroed();
                si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
                CreateProcessAsUserW(
                    token,
                    std::ptr::null(),
                    cmd.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
                    empty_env.as_ptr() as *const _,
                    std::ptr::null(),
                    &si as *const STARTUPINFOEXW as *const STARTUPINFOW,
                    pi,
                ) as i32
            }
        );

        // Variant G: everything the runner passes: extended + env + cwd +
        // USESTDHANDLES + real stdio (use stdout handle as a stand-in).
        probe!(
            "G full",
            &|pi: &mut PROCESS_INFORMATION| -> i32 {
                let mut cmd = cmd.clone();
                let mut si: STARTUPINFOEXW = std::mem::zeroed();
                si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
                si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                let out = std::io::stdout().as_raw_handle() as HANDLE;
                si.StartupInfo.hStdOutput = out;
                CreateProcessAsUserW(
                    token,
                    std::ptr::null(),
                    cmd.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT
                        | EXTENDED_STARTUPINFO_PRESENT,
                    empty_env.as_ptr() as *const _,
                    cwd_wide.as_ptr(),
                    &si as *const STARTUPINFOEXW as *const STARTUPINFOW,
                    pi,
                ) as i32
            }
        );

        CloseHandle(token);
        println!("--- probe complete ---");
    }
}
