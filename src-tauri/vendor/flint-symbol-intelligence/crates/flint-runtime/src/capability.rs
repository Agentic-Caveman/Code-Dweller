use std::path::Path;
use flint_core::{ErrorCode, FlintError, Steer};
use sha2::{Digest, Sha256};
use std::io::Read;

pub(crate) fn verify_digest(executable: &Path, expected: &str, command: &str) -> Result<(), FlintError> {
    require_absolute(executable)?;
    let mut file = std::fs::File::open(executable).map_err(|error| {
        FlintError::new(
            ErrorCode::CapabilitySpawnFailed,
            format!("{}: {error}", executable.display()),
        )
        .construct("executable")
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| {
            FlintError::new(ErrorCode::CapabilitySpawnFailed, error.to_string())
                .construct("executable")
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let observed = format!("{:x}", hasher.finalize());
    if observed != expected {
        return Err(FlintError::new(
            ErrorCode::CapabilityDrift,
            format!("capability digest drift for {command}"),
        )
        .construct("executable")
        .with_steer(Steer::new("reverify_capability").detail("command", command)));
    }
    Ok(())
}

pub fn require_absolute(path: &Path) -> Result<(), flint_core::FlintError> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(flint_core::FlintError::new(
            flint_core::ErrorCode::InvalidPath,
            "capability executable must be absolute",
        ))
    }
}
