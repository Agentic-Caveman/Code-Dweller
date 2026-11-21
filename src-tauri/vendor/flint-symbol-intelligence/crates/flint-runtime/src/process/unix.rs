//! Unix process ownership invariant. The implementation lives at the common
//! `process::run` choke point so no other runtime module can launch a process.

use std::path::Path;

pub const OWNERSHIP_INVARIANT: &str =
    "every spawned child belongs to the Flint-owned process group";

#[cfg(not(windows))]
pub(crate) fn disk_space_kib(_path: &Path) -> Result<(u64, u64, u64), std::io::Error> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "disk-space queries are not implemented for this platform",
    ))
}
