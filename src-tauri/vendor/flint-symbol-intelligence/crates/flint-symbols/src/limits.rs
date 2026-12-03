//! Normative limits for symbol intelligence operations.
//!
//! Every bound here has a typed terminal outcome when exceeded; nothing in the
//! symbol engine grows without a tested ceiling.

use crate::error::{SymbolError, SymbolErrorCode};
use std::time::Duration;

/// Batched query count for overview and find requests.
pub const MAX_QUERIES_READ: usize = 64;
/// Batched query count for reference requests.
pub const MAX_QUERIES_REFERENCES: usize = 32;

/// Hierarchy depth range (0 = direct children only).
pub const MIN_DEPTH: u32 = 0;
pub const MAX_DEPTH: u32 = 4;

/// `get_symbols_overview` limit defaults to 100 and is capped at 200.
pub const DEFAULT_OVERVIEW_LIMIT: u32 = 100;
pub const MAX_OVERVIEW_LIMIT: u32 = 200;
/// `find_symbol` limit defaults to 50 and is capped at 200.
pub const DEFAULT_FIND_LIMIT: u32 = 50;
pub const MAX_FIND_LIMIT: u32 = 200;
/// `find_references` limit defaults to 100 and is capped at 500.
pub const DEFAULT_REFERENCES_LIMIT: u32 = 100;
pub const MAX_REFERENCES_LIMIT: u32 = 500;

/// Reference context lines default to 2 and are capped at 10.
pub const DEFAULT_CONTEXT_LINES: u32 = 2;
pub const MAX_CONTEXT_LINES: u32 = 10;

/// One extracted symbol body is limited to 32 KiB before explicit truncation.
pub const BODY_LIMIT_BYTES: usize = 32 * 1024;
/// One serialized model-facing result is limited to 256 KiB.
pub const RESULT_LIMIT_BYTES: usize = 256 * 1024;

/// The per-project symbol-address registry caps at 50,000 handles or 64 MiB.
pub const HANDLE_REGISTRY_MAX_ENTRIES: usize = 50_000;
pub const HANDLE_REGISTRY_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Queued outbound requests per language session; overflow is
/// `symbol_server_busy` and never evicts an existing operation.
pub const MAX_QUEUED_REQUESTS: usize = 64;
/// Concurrent read requests per language.
pub const MAX_CONCURRENT_READS: usize = 8;
/// Bounded stderr ring per active session.
pub const STDERR_RING_BYTES: usize = 1024 * 1024;
/// Progress-token registry bound.
pub const MAX_PROGRESS_TOKENS: usize = 128;

/// Default operation limits from specification Section 16.2. Hosts may lower
/// them; raising them is bounded by policy and recorded in evidence.
pub const SPAWN_TIMEOUT: Duration = Duration::from_secs(10);
pub const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
/// One readiness wait, not a deadline for the lifetime of the indexer.
pub const INDEXING_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
pub const DOCUMENT_SYMBOLS_TIMEOUT: Duration = Duration::from_secs(30);
pub const WORKSPACE_SYMBOLS_TIMEOUT: Duration = Duration::from_secs(45);
pub const REFERENCES_TIMEOUT: Duration = Duration::from_secs(60);
pub const PREPARE_RENAME_TIMEOUT: Duration = Duration::from_secs(30);
pub const RENAME_TIMEOUT: Duration = Duration::from_secs(60);
pub const SHUTDOWN_TOTAL: Duration = Duration::from_secs(7);

pub(crate) fn validate_depth(depth: u32) -> Result<(), SymbolError> {
    if depth > MAX_DEPTH {
        return Err(SymbolError::new(
            SymbolErrorCode::RequestInvalid,
            format!("depth must be between {MIN_DEPTH} and {MAX_DEPTH}"),
        ));
    }
    Ok(())
}

pub(crate) fn validate_limit(limit: u32, max: u32) -> Result<(), SymbolError> {
    if limit == 0 || limit > max {
        return Err(SymbolError::new(
            SymbolErrorCode::RequestInvalid,
            format!("limit must be between 1 and {max}"),
        ));
    }
    Ok(())
}
