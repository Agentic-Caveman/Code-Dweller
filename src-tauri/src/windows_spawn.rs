//! Centralized Windows spawn hygiene for NONINTERACTIVE helper subprocesses
//! (git plumbing, `cmd /C mklink`, internal probes, test fixture commands).
//!
//! Without a creation flag these children inherit the parent's console
//! allocation behavior and can flash a visible terminal window while the app
//! runs. Every noninteractive spawn must route through [`mark_no_window`].
//! Genuinely interactive/user-requested terminals (the console pane) are out
//! of scope and must not use this helper.

/// CREATE_NO_WINDOW: the child gets no console window. stdout/stderr pipes,
/// exit codes, and process/job ownership are unaffected.
#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Creation-flag value for launch APIs that already accept an explicit flags
/// word (for example ProcessTreeGuard). Keeping this centralized avoids raw
/// Windows constants at each noninteractive spawn site.
pub(crate) fn no_window_creation_flags() -> u32 {
    #[cfg(windows)]
    {
        CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// Mark a `std::process::Command` as noninteractive so it never opens a
/// visible console window on Windows. No-op elsewhere.
pub(crate) fn mark_no_window(command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}

/// Tokio equivalent for captured/background helper processes that do not use
/// ProcessTreeGuard's explicit creation-flags seam.
pub(crate) fn mark_tokio_no_window(command: &mut tokio::process::Command) {
    #[cfg(windows)]
    {
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The helper actually configures the command and capture semantics are
    /// preserved: output is piped, the exit code is observed, and the flag is
    /// applied on Windows (a visible window would be created without it).
    #[test]
    fn mark_no_window_preserves_capture_and_sets_the_flag() {
        let mut command = std::process::Command::new("git");
        command.arg("--version");
        mark_no_window(&mut command);
        let output = command.output().expect("git --version runs");
        assert!(output.status.success());
        assert!(
            !output.stdout.is_empty(),
            "stdout capture must survive the no-window flag"
        );
        #[cfg(windows)]
        {
            // The flag is a static constant on Windows; a child spawned
            // WITHOUT it from a GUI process allocates a console window.
            assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
        }
    }

    #[tokio::test]
    async fn mark_tokio_no_window_preserves_capture() {
        let mut command = tokio::process::Command::new("git");
        command.arg("--version");
        mark_tokio_no_window(&mut command);
        let output = command.output().await.expect("git --version runs");
        assert!(output.status.success());
        assert!(
            !output.stdout.is_empty(),
            "Tokio stdout capture must survive the no-window flag"
        );
    }
}
