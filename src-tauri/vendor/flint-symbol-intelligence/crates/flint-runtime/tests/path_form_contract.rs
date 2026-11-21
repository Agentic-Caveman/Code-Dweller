//! Spec §14.1 / §14.1.1 — canonical form is for deciding, not for executing.
//!
//! These assertions exist because the failure they guard against is invisible at the
//! call site. On Windows a process launched with a canonical (`\\?\`) working
//! directory *starts normally*; the child then fails to resolve relative paths and
//! reports something unrelated — Node raises `EISDIR ... lstat 'E:'`, Bun claims
//! `node_modules` is corrupt. Neither blames the caller, and the spawn's own return
//! value is `Ok`.
//!
//! So the property has to be asserted against **observed child behavior**, not
//! against the argument that was passed in. A conversion that silently does nothing
//! passes every test that only inspects its input.

use flint_runtime::process::{
    host_execution_form, is_canonical_extended_length, validate_spec, ProcessSpec, ProcessStdin,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const PROBE_ENV: &str = "FLINT_CWD_PROBE";
const OBSERVED_CWD: &str = "FLINT_OBSERVED_CWD=";
const RELATIVE_READ: &str = "FLINT_RELATIVE_READ=";
const MARKER_NAME: &str = "flint-probe-marker.txt";
const MARKER_BODY: &str = "resolved-from-cwd";

fn spec_with_cwd(cwd: PathBuf) -> ProcessSpec {
    let executable = if cfg!(windows) {
        PathBuf::from(r"C:\Windows\System32\cmd.exe")
    } else {
        PathBuf::from("/bin/sh")
    };
    ProcessSpec {
        executable,
        args: Vec::new(),
        cwd,
        environment: BTreeMap::new(),
        stdin: ProcessStdin::Closed,
    }
}

/// A conversion that returns its input unchanged satisfies every signature and every
/// argument-inspecting test, and fixes nothing. Pin that it actually converts.
#[test]
fn conversion_is_not_a_no_op_on_a_real_canonical_path() {
    let dir = tempfile::tempdir().unwrap();
    let canonical = std::fs::canonicalize(dir.path()).unwrap();

    if cfg!(windows) {
        assert!(is_canonical_extended_length(&canonical), "fs::canonicalize no longer yields the extended-length form on this platform; this contract needs revisiting, not deleting: {}", canonical.display());
        assert_ne!(
            host_execution_form(&canonical),
            canonical,
            "host_execution_form left a canonical path unchanged"
        );
    }
    assert!(!is_canonical_extended_length(&host_execution_form(
        &canonical
    )));
}

/// Converting must change the spelling and nothing else. If it can ever land on a
/// different directory, containment decided one thing and the OS did another.
#[test]
fn conversion_preserves_the_target_directory() {
    let dir = tempfile::tempdir().unwrap();
    let canonical = std::fs::canonicalize(dir.path()).unwrap();
    let executed = host_execution_form(&canonical);
    assert_eq!(
        std::fs::canonicalize(&executed).unwrap(),
        canonical,
        "converted path resolves to a different directory"
    );
}

/// Fail closed at the choke point. Every spawn implementation builds a `ProcessSpec`
/// first, whatever launch API it later chooses — including a raw `CreateProcess`
/// call, which neither rejects nor sanitizes the canonical form.
#[test]
fn validate_spec_rejects_a_canonical_working_directory() {
    let dir = tempfile::tempdir().unwrap();
    let canonical = std::fs::canonicalize(dir.path()).unwrap();

    let converted = validate_spec(&spec_with_cwd(host_execution_form(&canonical)));
    assert!(
        converted.is_ok(),
        "converted cwd must validate: {converted:?}"
    );

    if cfg!(windows) {
        let error =
            validate_spec(&spec_with_cwd(canonical)).expect_err("canonical cwd must be rejected");
        assert_eq!(error.code, flint_core::ErrorCode::InvalidPath);
        assert_eq!(error.construct.as_deref(), Some("cwd"));
        assert_eq!(
            error.steer.as_ref().map(|steer| steer.kind.as_str()),
            Some("convert_to_host_execution_form")
        );
    }
}

/// The one that has teeth: launch a real child and read back what it *observed*.
///
/// The child resolves a relative path, which is the operation that actually breaks —
/// the cwd string alone can look fine while relative resolution is already dead.
#[test]
fn spawned_child_observes_a_usable_working_directory() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(MARKER_NAME), MARKER_BODY).unwrap();
    let canonical = std::fs::canonicalize(dir.path()).unwrap();

    let output = Command::new(std::env::current_exe().unwrap())
        .args(["cwd_probe_child", "--exact", "--nocapture"])
        .env(PROBE_ENV, "1")
        .current_dir(host_execution_form(&canonical))
        .output()
        .expect("probe child failed to launch");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let field = |prefix: &str| {
        stdout
            .lines()
            .find_map(|line| line.trim().strip_prefix(prefix).map(str::to_string))
            .unwrap_or_else(|| {
                panic!("probe did not report {prefix}\n--- child stdout ---\n{stdout}")
            })
    };

    let observed = field(OBSERVED_CWD);
    assert!(
        !is_canonical_extended_length(Path::new(&observed)),
        "child observed a canonical extended-length working directory: {observed}"
    );
    assert_eq!(
        field(RELATIVE_READ),
        MARKER_BODY,
        "child could not resolve a relative path against its working directory"
    );
}

/// Re-invoked as a child by the test above; an inert no-op during a normal run.
#[test]
fn cwd_probe_child() {
    if std::env::var(PROBE_ENV).is_err() {
        return;
    }
    let cwd = std::env::current_dir().expect("child has no working directory");
    println!("{OBSERVED_CWD}{}", cwd.display());
    match std::fs::read_to_string(Path::new(".").join(MARKER_NAME)) {
        Ok(body) => println!("{RELATIVE_READ}{}", body.trim()),
        Err(error) => println!("{RELATIVE_READ}<unresolved: {error}>"),
    }
}
