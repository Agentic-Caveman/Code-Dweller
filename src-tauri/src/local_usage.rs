//! Durable local llama.cpp usage. The provider ledger records frontier passes;
//! local runtime cache timings must survive application restart as well.
//! Keep both ledgers separate, then combine their normalized buckets in the
//! per-session HUD projection. This ledger never changes model context.

use crate::paths::CodeDwellerPaths;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalUsageRecord {
    pub schema_version: u32,
    pub usage_record_id: String,
    pub session_id: String,
    pub request_id: String,
    pub step_index: u32,
    pub model_id: String,
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub cache_reported: bool,
    pub completed_at: String,
}

pub const LOCAL_USAGE_SCHEMA_VERSION: u32 = 1;

pub fn ledger_path(paths: &CodeDwellerPaths, session_id: &str) -> io::Result<PathBuf> {
    // Reuse the frontier ledger's strict opaque session-key validation.
    crate::frontier_usage::ledger_path(paths, session_id)?;
    Ok(paths.sessions.join(format!("{session_id}.local-usage-v1.jsonl")))
}

pub fn append_pass(paths: &CodeDwellerPaths, record: &LocalUsageRecord) -> io::Result<()> {
    let path = ledger_path(paths, &record.session_id)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut line = serde_json::to_string(record).map_err(io::Error::other)?;
    line.push('\n');
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    file.flush()?;
    file.sync_all()
}

#[derive(Default)]
pub struct LedgerLoadResult {
    pub records: Vec<LocalUsageRecord>,
    pub recovered_truncated_line: bool,
}

/// Read the full durable history. Duplicate pass identities are replaced,
/// never added. A malformed *interior* record is an error, not a fabricated
/// partial lifetime total. A crash-truncated final line can be skipped while
/// preserving all earlier completed records, and is explicitly reported.
pub fn load_ledger(paths: &CodeDwellerPaths, session_id: &str) -> io::Result<LedgerLoadResult> {
    let path = ledger_path(paths, session_id)?;
    let reader = match File::open(&path) {
        Ok(file) => BufReader::new(file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(error) => return Err(error),
    };
    let lines: Vec<String> = reader.lines().collect::<io::Result<_>>()?;
    let mut result = LedgerLoadResult::default();
    let mut index: HashMap<String, usize> = HashMap::new();
    let last_nonempty = lines.iter().rposition(|line| !line.trim().is_empty());
    for (line_no, line) in lines.iter().enumerate() {
        if line.trim().is_empty() { continue; }
        let record: LocalUsageRecord = match serde_json::from_str(line) {
            Ok(record) => record,
            Err(error) if Some(line_no) == last_nonempty => {
                result.recovered_truncated_line = true;
                eprintln!("[LocalUsage] truncated final record in {}: {error}", path.display());
                break;
            }
            Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData,
                format!("local usage ledger {} line {}: {error}", path.display(), line_no + 1))),
        };
        if record.schema_version != LOCAL_USAGE_SCHEMA_VERSION
            || record.session_id != session_id
            || record.usage_record_id != format!("{}:{}", record.request_id, record.step_index)
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData,
                format!("invalid local usage record at {} line {}", path.display(), line_no + 1)));
        }
        if let Some(at) = index.get(&record.usage_record_id).copied() {
            result.records[at] = record;
        } else {
            index.insert(record.usage_record_id.clone(), result.records.len());
            result.records.push(record);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> CodeDwellerPaths {
        let root = std::env::temp_dir().join(format!("cd-local-usage-{}", uuid::Uuid::new_v4()));
        CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.join("src"))
    }

    fn record(session: &str, request: &str, step: u32, input: u64) -> LocalUsageRecord {
        LocalUsageRecord {
            schema_version: LOCAL_USAGE_SCHEMA_VERSION,
            usage_record_id: format!("{request}:{step}"),
            session_id: session.to_string(), request_id: request.to_string(), step_index: step,
            model_id: "local-gguf".into(), uncached_input_tokens: input,
            cache_read_tokens: 100, cache_write_tokens: 0, output_tokens: 10,
            cache_reported: true, completed_at: "2026-10-25T10:00:00Z".into(),
        }
    }

    #[test]
    fn local_steps_survive_reopen_and_duplicate_step_replaces_prior_value() {
        let paths = paths();
        let first = record("sess-local", "req-1", 0, 20);
        append_pass(&paths, &first).unwrap();
        let mut corrected = first.clone();
        corrected.uncached_input_tokens = 30;
        append_pass(&paths, &corrected).unwrap();
        append_pass(&paths, &record("sess-local", "req-1", 1, 40)).unwrap();
        let loaded = load_ledger(&paths, "sess-local").unwrap();
        assert_eq!(loaded.records.len(), 2);
        assert_eq!(loaded.records[0].uncached_input_tokens, 30);
        assert_eq!(loaded.records[1].step_index, 1);
        assert!(!loaded.recovered_truncated_line);
        assert!(load_ledger(&paths, "another-session").unwrap().records.is_empty());
        std::fs::remove_dir_all(paths.data_root).unwrap();
    }

    #[test]
    fn malformed_interior_is_an_error_and_crash_trailing_line_is_visible() {
        let paths = paths();
        let first = record("sess-local", "req-1", 0, 20);
        append_pass(&paths, &first).unwrap();
        let path = ledger_path(&paths, "sess-local").unwrap();
        {
            let mut f = OpenOptions::new().append(true).open(&path).unwrap();
            writeln!(f, "{{\"incomplete\":").unwrap();
        }
        let loaded = load_ledger(&paths, "sess-local").unwrap();
        assert_eq!(loaded.records.len(), 1);
        assert!(loaded.recovered_truncated_line);
        append_pass(&paths, &record("sess-local", "req-2", 0, 40)).unwrap();
        assert!(load_ledger(&paths, "sess-local").is_err());
        assert!(ledger_path(&paths, "../escaped").is_err());
        std::fs::remove_dir_all(paths.data_root).unwrap();
    }
}
