//! Refuse WebView2's unauthenticated remote debugger in ordinary Windows
//! releases. Development builds may opt into CDP; packaged release smoke may
//! opt in only against an explicitly disposable, canonical temporary data root.

use std::path::Path;

const BROWSER_ARGS: &str = "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS";
const SMOKE_OPT_IN: &str = "CODE_DWELLER_RELEASE_CDP_SMOKE";
const TEST_ROOT: &str = "CODE_DWELLER_DISPOSABLE_TEST_ROOT";
const APP_DATA_ROOT: &str = "CODE_DWELLER_APP_DATA_ROOT";

fn exposes_cdp(args: &str) -> bool {
    let args = args.to_ascii_lowercase();
    args.contains("--remote-debugging-port") || args.contains("--remote-debugging-pipe")
}

fn disposable_release_smoke_root(data: &Path, test: &Path, temp: &Path) -> bool {
    let (Ok(data), Ok(test), Ok(temp)) = (
        data.canonicalize(),
        test.canonicalize(),
        temp.canonicalize(),
    ) else {
        return false;
    };
    let Some(name) = data.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    // Reject traversal, junctions and symlinks that redirect into real user data.
    data == test
        && data.parent() == Some(temp.as_path())
        && (name.starts_with("cdw-release-webview-")
            || name.starts_with("cdw-release-msys-"))
}

fn explicitly_isolated_release_smoke() -> bool {
    if std::env::var(SMOKE_OPT_IN).as_deref() != Ok("1") {
        return false;
    }
    let (Some(data), Some(test)) = (
        std::env::var_os(APP_DATA_ROOT),
        std::env::var_os(TEST_ROOT),
    ) else {
        return false;
    };
    disposable_release_smoke_root(
        Path::new(&data),
        Path::new(&test),
        &std::env::temp_dir(),
    )
}

fn release_policy(
    development: bool,
    debugger_requested: bool,
    isolated_release_smoke: bool,
) -> Result<(), &'static str> {
    if development || !debugger_requested || isolated_release_smoke {
        return Ok(());
    }
    Err("CDP_RELEASE_DENIED: packaged Code Dweller refuses WebView2 remote debugging outside an isolated release smoke")
}

pub(crate) fn check(config: &tauri::Config) -> Result<(), &'static str> {
    let inherited_debugger = std::env::var_os(BROWSER_ARGS)
        .is_some_and(|args| exposes_cdp(&args.to_string_lossy()));
    let configured_debugger = config
        .app
        .windows
        .iter()
        .filter_map(|window| window.additional_browser_args.as_deref())
        .any(exposes_cdp);
    release_policy(
        cfg!(debug_assertions),
        inherited_debugger || configured_debugger,
        cfg!(feature = "release-cdp-smoke") && explicitly_isolated_release_smoke(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_refuses_inherited_and_baked_cdp_switches() {
        assert!(exposes_cdp("--disable-features=X --remote-debugging-port=9222"));
        assert!(exposes_cdp("--REMOTE-DEBUGGING-PIPE"));
        assert!(!exposes_cdp("--disable-features=X --user-data-dir=C:/temp"));
        assert!(release_policy(false, true, false).is_err());
        assert!(release_policy(false, false, false).is_ok());
        assert!(release_policy(true, true, false).is_ok());
    }

    #[test]
    fn release_test_exception_requires_a_real_disposable_temp_root() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("cdw-release-webview-a1b2");
        std::fs::create_dir(&root).unwrap();
        assert!(disposable_release_smoke_root(&root, &root, temp.path()));
        assert!(release_policy(false, true, true).is_ok());
        let msys = temp.path().join("cdw-release-msys-c3d4");
        std::fs::create_dir(&msys).unwrap();
        assert!(disposable_release_smoke_root(&msys, &msys, temp.path()));
        let unrelated = temp.path().join("user-profile");
        std::fs::create_dir(&unrelated).unwrap();
        assert!(!disposable_release_smoke_root(&unrelated, &unrelated, temp.path()));
        assert!(!disposable_release_smoke_root(&root, &unrelated, temp.path()));
        assert!(!disposable_release_smoke_root(&root, &root, &unrelated));
    }

    #[cfg(windows)]
    #[test]
    fn symlink_cannot_impersonate_disposable_root() {
        let temp = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        let link = temp.path().join("cdw-release-webview-alias");
        if std::os::windows::fs::symlink_dir(external.path(), &link).is_ok() {
            assert!(!disposable_release_smoke_root(&link, &link, temp.path()));
        }
    }
}
