//! `run_process_check` and `http_request`: the two read-only local probes.
//!
//! Both existed as schemas with no implementation — the dispatch arm returned
//! `{"registered": true, "available": "deferred-to-later-chunk"}`, which is a
//! *successful* result carrying no answer. A model calling them could not tell the
//! difference between "the process is not running" and "nobody wrote this yet".
//!
//! Together they are how an agent verifies something it started: is the process
//! alive, and is it actually serving. Neither may reach outside the machine —
//! `http_request` is loopback-only by contract, and process inspection is read-only.

use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// Bytes of a response body retained for the model. A probe confirms a server is
/// answering; it is not a download path, and an unbounded body would blow the
/// context window on a single call against a real page.
const MAX_BODY_BYTES: usize = 64 * 1024;

/// Wall-clock ceiling for a loopback request. Loopback either answers fast or is
/// not listening; a long timeout here just converts "nothing is there" into a
/// stalled turn, which is the failure this whole area is being fixed for.
const REQUEST_TIMEOUT_SECS: u64 = 15;

fn string_field(args: &BTreeMap<String, Value>, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

// --- run_process_check -------------------------------------------------------

/// True when `candidate` names the same executable the caller asked about.
///
/// Windows process names are case-insensitive, and models reach for both
/// `node.exe` and `node` despite the schema asking for the extension. Accepting
/// the bare stem costs nothing and removes a failure whose only symptom would be
/// a confident "not running".
fn process_name_matches(candidate: &str, requested: &str) -> bool {
    let candidate = candidate.to_ascii_lowercase();
    let requested = requested.to_ascii_lowercase();
    if candidate == requested {
        return true;
    }
    let stem = candidate.strip_suffix(".exe").unwrap_or(&candidate);
    let requested_stem = requested.strip_suffix(".exe").unwrap_or(&requested);
    stem == requested_stem
}

#[cfg(windows)]
pub(crate) fn enumerate_processes() -> Result<Vec<(u32, String)>, String> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let mut processes = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err("could not snapshot the process list".to_string());
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snapshot, &mut entry);
        while ok != 0 {
            let end = entry
                .szExeFile
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = std::ffi::OsString::from_wide(&entry.szExeFile[..end])
                .to_string_lossy()
                .to_string();
            processes.push((entry.th32ProcessID, name));
            ok = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    Ok(processes)
}

/// Linux: read the name from `/proc/<pid>/exe` first.
///
/// `comm` is the obvious source and the wrong one — the kernel caps it at 15
/// visible bytes (`TASK_COMM_LEN` is 16 including the NUL), so any executable with
/// a longer name is silently truncated and can never match what the caller asked
/// for. The `exe` symlink carries the real path. It needs permission the caller may
/// not have for other users' processes, so `comm` remains the fallback rather than
/// the source.
#[cfg(target_os = "linux")]
fn enumerate_processes() -> Result<Vec<(u32, String)>, String> {
    let mut processes = Vec::new();
    let entries = std::fs::read_dir("/proc").map_err(|error| format!("read /proc: {error}"))?;
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let name = std::fs::read_link(entry.path().join("exe"))
            .ok()
            .and_then(|exe| {
                exe.file_name()
                    .map(|name| name.to_string_lossy().to_string())
            })
            .or_else(|| {
                std::fs::read_to_string(entry.path().join("comm"))
                    .ok()
                    .map(|comm| comm.trim().to_string())
            });
        if let Some(name) = name.filter(|name| !name.is_empty()) {
            processes.push((pid, name));
        }
    }
    Ok(processes)
}

/// Other unix, macOS included: `ps` is the portable enumerator.
///
/// There is no `/proc` on Darwin, and reading it unconditionally made this probe
/// fail with `read /proc: No such file or directory` — an error naming a Linux path
/// on a machine that has never had one, which sends the reader looking in the wrong
/// place entirely.
#[cfg(all(unix, not(target_os = "linux")))]
fn enumerate_processes() -> Result<Vec<(u32, String)>, String> {
    let output = std::process::Command::new("ps")
        .args(["-Ao", "pid=,comm="])
        .output()
        .map_err(|error| format!("enumerate processes with ps: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "ps exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let mut processes = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let line = line.trim();
        let Some((pid, command)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let Ok(pid) = pid.trim().parse::<u32>() else {
            continue;
        };
        // `ps` reports a full path; the caller asks by executable name.
        let name = command
            .trim()
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(command.trim());
        if !name.is_empty() {
            processes.push((pid, name.to_string()));
        }
    }
    Ok(processes)
}

/// Is a process with this executable name running?
///
/// Returns every match rather than the first: a dev loop routinely has several
/// `node.exe`, and reporting one PID as though it were the answer invites the model
/// to kill or probe the wrong one.
pub(crate) fn run_process_check(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let requested = string_field(args, "name")
        .ok_or_else(|| "run_process_check requires a non-empty `name`".to_string())?;

    let matches: Vec<Value> = enumerate_processes()?
        .into_iter()
        .filter(|(_, name)| process_name_matches(name, &requested))
        .map(|(pid, name)| json!({ "pid": pid, "name": name }))
        .collect();

    // `pid` is the first match, kept for the single-instance case the schema
    // describes; `matches` is the truth when more than one is running.
    Ok(json!({
        "name": requested,
        "running": !matches.is_empty(),
        "count": matches.len(),
        "pid": matches.first().and_then(|entry| entry.get("pid").cloned()),
        "matches": matches,
    }))
}

// --- http_request ------------------------------------------------------------

/// Loopback-only by contract.
///
/// Checked on the parsed host, never on the raw string: `http://127.0.0.1@evil.test/`
/// contains "127.0.0.1" and resolves to `evil.test`. Named hosts other than
/// `localhost` are refused outright rather than resolved, because a name that
/// resolves to a loopback address today can resolve elsewhere on the next call.
fn loopback_host(url: &reqwest::Url) -> Result<(), String> {
    // `host_str` is the parsed authority, so userinfo is already stripped: the host
    // of `http://127.0.0.1@evil.test/` is `evil.test`, not the literal it contains.
    let Some(host) = url.host_str() else {
        return Err("http_request requires a URL with a host".to_string());
    };
    // `[::1]` arrives bracketed from the authority.
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(address) = bare.parse::<std::net::IpAddr>() {
        return if address.is_loopback() {
            Ok(())
        } else {
            Err(format!(
                "http_request is loopback-only; `{host}` is not a loopback address. Use 127.0.0.1, [::1], or localhost."
            ))
        };
    }
    let lowered = host.to_ascii_lowercase();
    if lowered == "localhost" || lowered.ends_with(".localhost") {
        return Ok(());
    }
    // Named hosts are refused rather than resolved. A name that resolves to a
    // loopback address on this call can resolve elsewhere on the next one, so
    // resolution would make the check advisory rather than enforced.
    Err(format!(
        "http_request is loopback-only; `{host}` is not a loopback host. Use 127.0.0.1, [::1], or localhost."
    ))
}

/// Issue a loopback HTTP request and report what came back.
pub(crate) async fn http_request(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let raw_url = string_field(args, "url")
        .ok_or_else(|| "http_request requires a non-empty `url`".to_string())?;
    let url = reqwest::Url::parse(&raw_url).map_err(|error| format!("invalid url: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "http_request supports http and https only; `{}` is not a web scheme",
            url.scheme()
        ));
    }
    loopback_host(&url)?;

    let raw_method = string_field(args, "method")
        .ok_or_else(|| "http_request requires a `method`".to_string())?;
    let method = reqwest::Method::from_bytes(raw_method.to_ascii_uppercase().as_bytes())
        .map_err(|_| format!("unsupported HTTP method `{raw_method}`"))?;

    let mut request = crate::http_client::shared_client()
        .request(method.clone(), url.clone())
        .timeout(std::time::Duration::from_secs(REQUEST_TIMEOUT_SECS));

    if let Some(headers) = args.get("headers").and_then(Value::as_object) {
        for (key, value) in headers {
            let Some(value) = value.as_str() else {
                return Err(format!(
                    "header `{key}` must be a string; nested objects and arrays are not headers"
                ));
            };
            request = request.header(key.as_str(), value);
        }
    }
    if let Some(body) = args.get("body").and_then(Value::as_str) {
        request = request.body(body.to_string());
    }

    let response = request.send().await.map_err(|error| {
        // The overwhelmingly common case is nothing listening on that port. Say so,
        // rather than surfacing a transport error the model will misread as the
        // server having answered badly.
        if error.is_connect() {
            format!("nothing is listening at {url} (connection refused)")
        } else if error.is_timeout() {
            format!("{url} did not answer within {REQUEST_TIMEOUT_SECS}s")
        } else {
            format!("request to {url} failed: {error}")
        }
    })?;

    let status = response.status();
    let mut headers = Map::new();
    for (name, value) in response.headers() {
        if let Ok(value) = value.to_str() {
            headers.insert(name.as_str().to_string(), json!(value));
        }
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("could not read response body: {error}"))?;
    let truncated = bytes.len() > MAX_BODY_BYTES;
    let retained = &bytes[..bytes.len().min(MAX_BODY_BYTES)];

    Ok(json!({
        "url": url.to_string(),
        "method": method.as_str(),
        "status": status.as_u16(),
        "ok": status.is_success(),
        "headers": Value::Object(headers),
        "body": String::from_utf8_lossy(retained),
        "bodyBytes": bytes.len(),
        "truncated": truncated,
    }))
}

// --- watch_file / watch_directory --------------------------------------------

/// These two had no schema at all — name-only entries that would have been handed
/// to a model with an empty argument list. Nothing specified what they should do,
/// so the semantics here are a deliberate choice, recorded rather than assumed:
///
/// **They snapshot, they do not push.** A tool call is request/response; there is
/// no channel for a file-change notification to arrive on, and Flint is batch-only
/// by design. So each call returns the state a later call can be compared against —
/// size, mtime, and a content digest. "Watching" is the model calling twice and
/// noticing the digest moved, which is a thing it can already do.
///
/// A digest rather than a timestamp alone, because mtime lies: a build that
/// rewrites a file with identical bytes bumps mtime, and an editor that restores a
/// mtime hides a real change.
fn file_snapshot(path: &std::path::Path, metadata: &std::fs::Metadata) -> Value {
    let modified_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|delta| delta.as_millis() as u64);
    json!({
        "path": path.to_string_lossy(),
        "exists": true,
        "isDirectory": metadata.is_dir(),
        "sizeBytes": metadata.len(),
        "modifiedMs": modified_ms,
    })
}

fn digest_of(file: &mut std::fs::File) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let count = file.read(&mut buffer).map_err(|error| format!("read watch snapshot: {error}"))?;
        if count == 0 { break; }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn resolved_target(
    args: &BTreeMap<String, Value>,
    paths: &crate::paths::CodeDwellerPaths,
) -> Result<std::path::PathBuf, String> {
    let raw = string_field(args, "path")
        .ok_or_else(|| "a non-empty `path` is required".to_string())?;
    let candidate = std::path::PathBuf::from(&raw);
    Ok(if candidate.is_absolute() {
        candidate
    } else {
        paths.source_root.join(candidate)
    })
}

/// Snapshot one file. Call again later and compare `digest` to detect a change.
pub(crate) fn watch_file(
    args: &BTreeMap<String, Value>,
    paths: &crate::paths::CodeDwellerPaths,
    host: &dyn crate::flint::host::FlintHost,
) -> Result<Value, String> {
    let target = resolved_target(args, paths)?;
    let mut file = match crate::flint::search::open_read(host, &target) {
        Ok(file) => file,
        Err(error) if error.io_failure == Some(crate::flint::IoFailure::NotFound) => {
            return Ok(json!({ "path": target.to_string_lossy(), "exists": false }));
        }
        Err(error) => return Err(error.to_string()),
    };
    let metadata = file.metadata().map_err(|error| format!("{}: {error}", target.display()))?;
    if metadata.is_dir() {
        return Err(format!(
            "{} is a directory; use watch_directory",
            target.display()
        ));
    }
    let mut snapshot = file_snapshot(&target, &metadata);
    if let Some(object) = snapshot.as_object_mut() {
        object.insert("digest".to_string(), json!(digest_of(&mut file)?));
    }
    Ok(snapshot)
}

/// Snapshot a directory's immediate entries. Compare `entriesDigest` across calls
/// to detect an add, remove, or rename without diffing the list by hand.
pub(crate) fn watch_directory(
    args: &BTreeMap<String, Value>,
    paths: &crate::paths::CodeDwellerPaths,
    host: &dyn crate::flint::host::FlintHost,
) -> Result<Value, String> {
    use sha2::{Digest, Sha256};
    let target = resolved_target(args, paths)?;
    let file = match crate::flint::search::open_read(host, &target) {
        Ok(file) => file,
        Err(error) if error.io_failure == Some(crate::flint::IoFailure::NotFound) => {
            return Ok(json!({ "path": target.to_string_lossy(), "exists": false }));
        }
        Err(error) => return Err(error.to_string()),
    };
    let metadata = file.metadata().map_err(|error| format!("{}: {error}", target.display()))?;
    if !metadata.is_dir() {
        return Err(format!("{} is not a directory; use watch_file", target.display()));
    }

    let mut entries: Vec<Value> = Vec::new();
    let tree = crate::flint::search::open_read_tree(host, &target).map_err(|error| error.to_string())?;
    let mut skipped = 0usize;
    // Sorted, so the digest is stable across filesystem enumeration order.
    let mut rows: Vec<(String, u64, Option<u64>, bool)> = Vec::new();
    for entry in tree.read_dir(std::path::Path::new(".")).map_err(|error| error.to_string())? {
        if entry.is_reparse() { skipped += 1; continue; }
        let metadata = match tree.metadata(std::path::Path::new(&entry.file_name())) {
            Ok(metadata) => metadata,
            Err(_) => { skipped += 1; continue; }
        };
        let modified_ms = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|delta| delta.as_millis() as u64);
        rows.push((
            entry.file_name().to_string_lossy().to_string(),
            metadata.len(),
            modified_ms,
            metadata.is_dir(),
        ));
    }
    rows.sort_by(|left, right| left.0.cmp(&right.0));

    let mut hasher = Sha256::new();
    for (name, size, modified_ms, is_dir) in &rows {
        hasher.update(name.as_bytes());
        hasher.update(size.to_le_bytes());
        hasher.update(modified_ms.unwrap_or(0).to_le_bytes());
        hasher.update([u8::from(*is_dir)]);
        entries.push(json!({
            "name": name,
            "sizeBytes": size,
            "modifiedMs": modified_ms,
            "isDirectory": is_dir,
        }));
    }

    Ok(json!({
        "path": target.to_string_lossy(),
        "exists": true,
        "entryCount": entries.len(),
        "complete": skipped == 0,
        "skippedEntryCount": skipped,
        "entriesDigest": format!("{:x}", hasher.finalize()),
        "entries": entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watch_file(args: &BTreeMap<String, Value>, paths: &crate::paths::CodeDwellerPaths) -> Result<Value, String> {
        super::watch_file(args, paths, &crate::flint::host::StandaloneHost::new())
    }

    fn watch_directory(args: &BTreeMap<String, Value>, paths: &crate::paths::CodeDwellerPaths) -> Result<Value, String> {
        super::watch_directory(args, paths, &crate::flint::host::StandaloneHost::new())
    }

    fn args(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.clone()))
            .collect()
    }

    #[test]
    fn process_names_match_with_or_without_the_extension() {
        assert!(process_name_matches("node.exe", "node.exe"));
        assert!(process_name_matches("node.exe", "node"));
        assert!(process_name_matches("NODE.EXE", "node.exe"));
        assert!(process_name_matches("llama-server.exe", "llama-server"));
        assert!(!process_name_matches("node.exe", "nodemon"));
        assert!(!process_name_matches("node.exe", ""));
    }

    /// The probe answers about the real machine. This process is running by
    /// definition, so a check for its own executable must find it — the assertion
    /// a canned `{"registered": true}` could never satisfy.
    #[test]
    fn the_current_process_is_reported_as_running() {
        let exe = std::env::current_exe().expect("current exe");
        let name = exe.file_name().expect("exe file name").to_string_lossy().to_string();
        let result = run_process_check(&args(&[("name", json!(name))])).expect("probe ran");
        assert_eq!(result["running"], json!(true), "own process not found: {result}");
        assert!(result["pid"].as_u64().is_some());
    }

    #[test]
    fn a_process_that_cannot_exist_is_reported_as_not_running() {
        let result = run_process_check(&args(&[("name", json!("definitely-not-a-real-process.exe"))]))
            .expect("probe ran");
        assert_eq!(result["running"], json!(false));
        assert_eq!(result["count"], json!(0));
        assert!(result["pid"].is_null());
    }

    #[test]
    fn a_missing_name_is_an_error_not_an_empty_answer() {
        assert!(run_process_check(&args(&[])).is_err());
        assert!(run_process_check(&args(&[("name", json!("   "))])).is_err());
    }

    #[test]
    fn loopback_is_decided_on_the_parsed_host() {
        let allow = ["http://127.0.0.1:8080/x", "http://localhost:5173", "http://[::1]:9/x", "http://app.localhost:3000"];
        for raw in allow {
            let url = reqwest::Url::parse(raw).unwrap();
            assert!(loopback_host(&url).is_ok(), "should allow {raw}");
        }
        // Userinfo that merely contains a loopback literal resolves elsewhere.
        let deny = ["http://127.0.0.1@example.test/", "http://example.test/", "http://127.0.0.1.example.test/"];
        for raw in deny {
            let url = reqwest::Url::parse(raw).unwrap();
            assert!(loopback_host(&url).is_err(), "should deny {raw}");
        }
    }

    #[tokio::test]
    async fn non_web_schemes_and_external_hosts_are_refused() {
        let external = http_request(&args(&[("url", json!("http://example.test/")), ("method", json!("GET"))])).await;
        assert!(external.unwrap_err().contains("loopback-only"));

        let scheme = http_request(&args(&[("url", json!("file:///C:/windows/win.ini")), ("method", json!("GET"))])).await;
        assert!(scheme.unwrap_err().contains("web scheme"));
    }

    fn probe_paths(root: &std::path::Path) -> crate::paths::CodeDwellerPaths {
        crate::paths::CodeDwellerPaths::from_roots(
            root.to_path_buf(),
            "test".to_string(),
            root.to_path_buf(),
        )
    }

    #[test]
    fn a_file_snapshot_changes_only_when_the_bytes_change() {
        let dir = tempfile::tempdir().unwrap();
        let paths = probe_paths(dir.path());
        let file = dir.path().join("note.txt");
        std::fs::write(&file, b"one").unwrap();

        let args_for = |name: &str| args(&[("path", json!(name))]);
        let first = watch_file(&args_for("note.txt"), &paths).unwrap();
        assert_eq!(first["exists"], json!(true));
        let digest = first["digest"].clone();

        // Rewriting identical bytes must not read as a change, even though the
        // modification time moves.
        std::fs::write(&file, b"one").unwrap();
        assert_eq!(watch_file(&args_for("note.txt"), &paths).unwrap()["digest"], digest);

        std::fs::write(&file, b"two").unwrap();
        assert_ne!(watch_file(&args_for("note.txt"), &paths).unwrap()["digest"], digest);
    }

    #[test]
    fn a_missing_path_is_reported_as_absent_rather_than_failing() {
        let dir = tempfile::tempdir().unwrap();
        let paths = probe_paths(dir.path());
        let result = watch_file(&args(&[("path", json!("nope.txt"))]), &paths).unwrap();
        assert_eq!(result["exists"], json!(false));
    }

    #[test]
    fn snapshot_digest_includes_bytes_beyond_the_first_buffer() {
        let dir = tempfile::tempdir().unwrap();
        let paths = probe_paths(dir.path());
        let file = dir.path().join("large.bin");
        let mut bytes = vec![b'a'; 65537];
        std::fs::write(&file, &bytes).unwrap();
        let input = args(&[("path", json!("large.bin"))]);
        let first = watch_file(&input, &paths).unwrap()["digest"].clone();
        bytes[65536] = b'b';
        std::fs::write(&file, bytes).unwrap();
        assert_ne!(watch_file(&input, &paths).unwrap()["digest"], first);
    }

    #[cfg(windows)]
    #[test]
    fn watch_directory_does_not_follow_an_outside_junction() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspace");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("private.txt"), "private").unwrap();
        let mut junction = std::process::Command::new("cmd.exe");
        crate::windows_spawn::mark_no_window(&mut junction);
        let output = junction.args(["/d", "/c", "mklink", "/J"])
            .arg(root.join("link")).arg(&outside).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let snapshot = watch_directory(&args(&[("path", json!("."))]), &probe_paths(&root)).unwrap();
        assert_eq!(snapshot["entryCount"], 0);
        assert_eq!(snapshot["complete"], false);
        assert_eq!(snapshot["skippedEntryCount"], 1);
        std::fs::remove_dir(root.join("link")).unwrap();
        assert!(outside.join("private.txt").is_file());
    }

    #[test]
    fn a_directory_digest_moves_on_add_remove_and_resize() {
        let dir = tempfile::tempdir().unwrap();
        let paths = probe_paths(dir.path());
        let snapshot = || watch_directory(&args(&[("path", json!("."))]), &paths).unwrap();

        let empty = snapshot()["entriesDigest"].clone();
        std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
        let one = snapshot();
        assert_ne!(one["entriesDigest"], empty);
        assert_eq!(one["entryCount"], json!(1));

        std::fs::write(dir.path().join("a.txt"), b"much longer contents").unwrap();
        assert_ne!(snapshot()["entriesDigest"], one["entriesDigest"]);

        std::fs::remove_file(dir.path().join("a.txt")).unwrap();
        assert_eq!(snapshot()["entriesDigest"], empty);
    }

    #[test]
    fn watch_directory_can_snapshot_an_authorized_volume_root() {
        let cwd = std::env::current_dir().unwrap();
        let root = cwd.ancestors().last().unwrap();
        let snapshot = watch_directory(&args(&[("path", json!(root))]), &probe_paths(root)).unwrap();
        assert_eq!(snapshot["exists"], true);
        assert!(snapshot["entryCount"].as_u64().is_some());
    }

    #[test]
    fn the_two_watch_tools_refuse_each_others_targets() {
        let dir = tempfile::tempdir().unwrap();
        let paths = probe_paths(dir.path());
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("f.txt"), b"x").unwrap();

        assert!(watch_file(&args(&[("path", json!("sub"))]), &paths).unwrap_err().contains("watch_directory"));
        assert!(watch_directory(&args(&[("path", json!("f.txt"))]), &paths).unwrap_err().contains("watch_file"));
    }

    #[tokio::test]
    async fn a_closed_loopback_port_reports_that_nothing_is_listening() {
        // Port 1 on loopback: reserved, never bound by a dev server.
        let result = http_request(&args(&[("url", json!("http://127.0.0.1:1/")), ("method", json!("GET"))])).await;
        let error = result.unwrap_err();
        assert!(error.contains("nothing is listening") || error.contains("did not answer"), "unexpected: {error}");
    }
}
