//! PERF/HANG-HTTP-001: one shared `reqwest::Client` + explicit network timeouts.
//!
//! The generation / streaming / subscription / embeddings paths used to call
//! `reqwest::Client::new()` per request. That recreated the connection pool and
//! TLS config on every call (defeating keep-alive) and configured no timeouts,
//! so a half-open / stalled connection could leave the request hanging on
//! "generating…" forever.
//!
//! This module owns one process-wide pooled client (cheap to reuse — a
//! `reqwest::Client` is `Arc` internally) plus the timeout constants. The client
//! sets only `connect_timeout`, which is safe for streaming: it bounds
//! connection establishment, never the streamed response body. Callers layer the
//! remaining policy on top:
//!   * non-streaming requests add a per-request `.timeout(HTTP_REQUEST_TIMEOUT)`;
//!   * streaming read loops enforce `STREAM_IDLE_TIMEOUT` per chunk in their
//!     `tokio::select!` so a stalled stream aborts with a surfaced error while a
//!     stream that is actively delivering chunks is never interrupted.
//!
//! Construction is intentionally boring: no retries, no proxies, no per-host
//! tuning — just a pooled client with a connect timeout.

use std::sync::OnceLock;
use std::time::Duration;

/// Max time to establish a TCP + TLS connection before failing. Safe for
/// streaming because it bounds only connection setup, not the streamed body.
pub(crate) const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Whole-round-trip timeout for NON-streaming requests (auxiliary completion,
/// embeddings). Never applied to a streaming send, which would truncate the
/// stream mid-flight.
pub(crate) const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Maximum gap between streamed chunks before a stalled / half-open stream is
/// aborted. Re-armed on every chunk, so it cannot fire while data is actively
/// arriving — only when the connection goes silent.
pub(crate) const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// The process-wide shared HTTP client. Every use site reuses this one pooled
/// client (and its keep-alive connections and TLS config) rather than building a
/// fresh client per request.
pub(crate) fn shared_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .build()
            // A builder failure here means the TLS backend could not initialize;
            // fall back to a default client so generation still functions rather
            // than panicking at startup.
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

/// Build a one-shot client whose pool cannot contain a connection from an
/// earlier request. Used only for the bounded ChatGPT subscription reconnect
/// after a pre-response transport failure.
pub(crate) fn fresh_connection_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .pool_max_idle_per_host(0)
        // The application owns the one permitted replay. Do not let this fresh
        // attempt add reqwest's protocol-NACK retries on top of it.
        .retry(reqwest::retry::never())
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    // The whole point is one reused, pooled client: repeated calls must return
    // the same instance, not rebuild a client (and its connection pool) per call.
    #[test]
    fn shared_client_is_a_single_reused_instance() {
        assert!(std::ptr::eq(shared_client(), shared_client()));
    }

    // Connect bounds setup only; non-streaming round-trips get the longer request
    // budget; the stream idle gap is the most generous (a slow model may pause
    // between tokens). These relationships keep the timeouts internally coherent.
    #[test]
    fn timeout_constants_are_ordered_and_nonzero() {
        assert!(HTTP_CONNECT_TIMEOUT > Duration::ZERO);
        assert!(HTTP_REQUEST_TIMEOUT >= HTTP_CONNECT_TIMEOUT);
        assert!(STREAM_IDLE_TIMEOUT >= HTTP_REQUEST_TIMEOUT);
    }

    #[test]
    fn fresh_connection_client_can_be_built_without_touching_the_shared_pool() {
        fresh_connection_client().expect("fresh one-shot HTTP client should build");
        assert!(std::ptr::eq(shared_client(), shared_client()));
    }
}
