use std::{fs, path::Path};

pub fn allows_workspace(root: &Path, candidate: &Path) -> bool {
    let Ok(root) = fs::canonicalize(root) else {
        return false;
    };
    let Ok(candidate) = crate::filesystem::canonicalize_for_create(candidate) else {
        return false;
    };
    candidate.starts_with(root)
}

pub(crate) fn identity_starts_with(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        // Compare identity components, never execution spellings. Preserve
        // every UTF-16 unit; do not use a lossy path conversion.
        fn fold(unit: u16) -> u16 { if (65..=90).contains(&unit) { unit + 32 } else { unit } }
        let mut parts = path.components();
        root.components().all(|expected| parts.next().map(|actual|
            actual.as_os_str().encode_wide().map(fold).eq(expected.as_os_str().encode_wide().map(fold))).unwrap_or(false))
    }
    #[cfg(not(windows))]
    { path.starts_with(root) }
}
