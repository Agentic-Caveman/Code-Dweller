//! Generation-scoped JSON-RPC client core over framed stdio.
//!
//! Correlation, cancellation, bounded queueing, and the server-to-client
//! request allowlist follow specification Sections 16.1 through 16.3. A
//! response for an unknown, cancelled, completed, or prior-generation ID is
//! recorded as a diagnostic and ignored; it can never resurrect state.

use crate::error::{SymbolError, SymbolErrorCode};
use crate::framing;
use crate::limits::{
    INITIALIZE_TIMEOUT, MAX_QUEUED_REQUESTS, REFERENCES_TIMEOUT, RENAME_TIMEOUT,
    DOCUMENT_SYMBOLS_TIMEOUT, PREPARE_RENAME_TIMEOUT, SHUTDOWN_TOTAL,
    WORKSPACE_SYMBOLS_TIMEOUT,
};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{oneshot, Mutex, Notify};

#[derive(Clone, Default)]
pub struct SymbolCancellation {
    cancelled: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl SymbolCancellation {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        if !self.cancelled.swap(true, Ordering::AcqRel) {
            self.notify.notify_waiters();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub async fn cancelled(&self) {
        let notified = self.notify.notified();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }
}

/// Default per-kind operation timeouts from specification Section 16.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationKind {
    Initialize,
    DocumentSymbols,
    WorkspaceSymbols,
    References,
    PrepareRename,
    Rename,
    Shutdown,
    Custom,
}

impl OperationKind {
    pub fn default_timeout(self) -> Duration {
        match self {
            Self::Initialize => INITIALIZE_TIMEOUT,
            Self::DocumentSymbols => DOCUMENT_SYMBOLS_TIMEOUT,
            Self::WorkspaceSymbols => WORKSPACE_SYMBOLS_TIMEOUT,
            Self::References => REFERENCES_TIMEOUT,
            Self::PrepareRename => PREPARE_RENAME_TIMEOUT,
            Self::Rename => RENAME_TIMEOUT,
            Self::Shutdown => SHUTDOWN_TOTAL,
            Self::Custom => DOCUMENT_SYMBOLS_TIMEOUT,
        }
    }
}

const DIAGNOSTICS_LIMIT: usize = 256;

struct PendingEntry {
    reply: oneshot::Sender<Result<Value, SymbolError>>,
}

#[derive(Default)]
struct Shared {
    next_id: u64,
    generation: u64,
    pending: HashMap<u64, PendingEntry>,
    diagnostics: VecDeque<String>,
    progress_tokens: Vec<Value>,
    closed_reason: Option<String>,
}

impl Shared {
    fn diagnose(&mut self, message: String) {
        if self.diagnostics.len() == DIAGNOSTICS_LIMIT {
            self.diagnostics.pop_front();
        }
        self.diagnostics.push_back(message);
    }

    /// Fail every pending operation. Used when the transport dies or a new
    /// generation starts: stale responses must never resolve new callers.
    fn fail_all(&mut self, error: SymbolError) {
        for (_, entry) in self.pending.drain() {
            let _ = entry.reply.send(Err(error.clone()));
        }
    }
}

/// Fixed adapter-owned answers to allowlisted server-to-client requests.
type NotificationHandler = Arc<dyn Fn(&str, &Value) + Send + Sync>;

#[derive(Clone)]
pub struct ClientHooks {
    configuration: Arc<dyn Fn() -> Value + Send + Sync>,
    workspace_folders: Arc<dyn Fn() -> Value + Send + Sync>,
    notification: NotificationHandler,
}

impl Default for ClientHooks {
    fn default() -> Self {
        Self {
            configuration: Arc::new(|| json!([])),
            workspace_folders: Arc::new(|| json!([])),
            notification: Arc::new(|_, _| {}),
        }
    }
}

impl ClientHooks {
    pub fn new(
        configuration: Arc<dyn Fn() -> Value + Send + Sync>,
        workspace_folders: Arc<dyn Fn() -> Value + Send + Sync>,
    ) -> Self {
        Self {
            configuration,
            workspace_folders,
            notification: Arc::new(|_, _| {}),
        }
    }

    pub fn with_notification_handler(
        mut self,
        notification: NotificationHandler,
    ) -> Self {
        self.notification = notification;
        self
    }
}

pub struct LspClient<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    shared: Arc<Mutex<Shared>>,
    writer: Arc<Mutex<W>>,
    reader_owner: Arc<ReaderOwner>,
    _read_type: std::marker::PhantomData<fn() -> R>,
}

// The reader owns shared protocol state itself, so its Arc reference count
// cannot identify the final client handle. Keep a separate lifetime guard.
struct ReaderOwner(tokio::task::AbortHandle);

impl Drop for ReaderOwner {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl<R, W> Clone for LspClient<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            writer: Arc::clone(&self.writer),
            reader_owner: Arc::clone(&self.reader_owner),
            _read_type: std::marker::PhantomData,
        }
    }
}

impl<R, W> LspClient<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    /// Start the reader loop. Exactly one reader task correlates frames to
    /// pending operations and services the server-request allowlist.
    pub fn start(read: R, write: W, hooks: ClientHooks) -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let writer = Arc::new(Mutex::new(write));
        let reader = tokio::spawn(reader_loop(
            read,
            Arc::clone(&shared),
            Arc::clone(&writer),
            hooks,
        ));
        Self {
            shared,
            writer,
            reader_owner: Arc::new(ReaderOwner(reader.abort_handle())),
            _read_type: std::marker::PhantomData,
        }
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), SymbolError> {
        let message = match params {
            Value::Null => json!({"jsonrpc": "2.0", "method": method}),
            other => json!({"jsonrpc": "2.0", "method": method, "params": other}),
        };
        let mut writer = self.writer.lock().await;
        framing::write_message(&mut *writer, &message).await
    }

    /// Send one request with the kind's default timeout. Queue overflow is
    /// `symbol_server_busy` and never evicts an existing operation.
    pub async fn request(
        &self,
        kind: OperationKind,
        method: &str,
        params: Value,
    ) -> Result<Value, SymbolError> {
        self.request_with_timeout(kind.default_timeout(), method, params)
            .await
    }

    pub async fn request_with_timeout(
        &self,
        timeout: Duration,
        method: &str,
        params: Value,
    ) -> Result<Value, SymbolError> {
        self.request_with_cancellation(timeout, method, params, &SymbolCancellation::new())
            .await
    }

    pub async fn request_with_cancellation(
        &self,
        timeout: Duration,
        method: &str,
        params: Value,
        cancellation: &SymbolCancellation,
    ) -> Result<Value, SymbolError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        let id = {
            let mut shared = self.shared.lock().await;
            if shared.closed_reason.is_some() {
                return Err(SymbolError::new(
                    SymbolErrorCode::ServerCrashed,
                    shared.closed_reason.clone().unwrap_or_else(|| "transport closed".into()),
                ));
            }
            if shared.pending.len() >= MAX_QUEUED_REQUESTS + crate::limits::MAX_CONCURRENT_READS {
                return Err(SymbolError::new(
                    SymbolErrorCode::ServerBusy,
                    format!(
                        "session already has {} active or queued requests",
                        MAX_QUEUED_REQUESTS + crate::limits::MAX_CONCURRENT_READS
                    ),
                ));
            }
            // IDs increase monotonically across generations; an old
            // generation's IDs can never be reissued.
            shared.next_id += 1;
            let id = shared.next_id;
            shared.pending.insert(id, PendingEntry { reply: reply_tx });
            id
        };
        let message = match params {
            Value::Null => json!({"jsonrpc": "2.0", "id": id, "method": method}),
            other => json!({"jsonrpc": "2.0", "id": id, "method": method, "params": other}),
        };
        {
            let mut writer = self.writer.lock().await;
            if let Err(error) = framing::write_message(&mut *writer, &message).await {
                self.shared.lock().await.pending.remove(&id);
                return Err(error);
            }
        }
        tokio::select! {
            reply = reply_rx => match reply {
            Ok(result) => result,
            Err(_) => {
                // The entry was removed by the reader: transport death or a
                // generation change resolved this caller another way.
                Err(SymbolError::new(
                    SymbolErrorCode::ServerUnhealthy,
                    "request dropped by the session",
                ))
            }},
            _ = tokio::time::sleep(timeout) => {
                // Remove the entry so a late response is diagnosed, then send
                // $/cancelRequest for the in-flight work.
                self.shared.lock().await.pending.remove(&id);
                let _ = self.notify("$/cancelRequest", json!({"id": id})).await;
                Err(SymbolError::new(
                    SymbolErrorCode::RequestTimedOut,
                    format!("{method} timed out after {} ms", timeout.as_millis()),
                ))
            },
            _ = cancellation.cancelled() => {
                self.shared.lock().await.pending.remove(&id);
                let _ = self.notify("$/cancelRequest", json!({"id": id})).await;
                Err(SymbolError::new(
                    SymbolErrorCode::RequestCancelled,
                    format!("{method} was cancelled"),
                ))
            },
        }
    }

    /// Begin a new server generation: pending operations fail immediately,
    /// and responses from the old generation become diagnostics.
    pub async fn restart_generation(&self) -> u64 {
        let mut shared = self.shared.lock().await;
        shared.generation += 1;
        shared.fail_all(SymbolError::new(
            SymbolErrorCode::ServerCrashed,
            "server generation changed",
        ));
        shared.generation
    }

    pub async fn diagnostics(&self) -> Vec<String> {
        self.shared.lock().await.diagnostics.iter().cloned().collect()
    }

    /// Snapshot of bounded protocol diagnostics (late responses, denials).
    pub async fn diagnostics_snapshot(&self) -> Vec<String> {
        self.diagnostics().await
    }

    /// Graceful shutdown within the 7-second total budget: `shutdown`
    /// request, then the `exit` notification.
    pub async fn shutdown(self) -> Result<(), SymbolError> {
        let result = self
            .request(OperationKind::Shutdown, "shutdown", Value::Null)
            .await;
        if let Err(error) = &result {
            if error.code != SymbolErrorCode::RequestTimedOut
                && error.code != SymbolErrorCode::ServerCrashed
                && error.code != SymbolErrorCode::ServerUnhealthy
            {
                return Err(error.clone());
            }
        }
        self.notify("exit", Value::Null).await
    }
}

async fn reader_loop<R, W>(
    read: R,
    shared: Arc<Mutex<Shared>>,
    writer: Arc<Mutex<W>>,
    hooks: ClientHooks,
) where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let mut reader = framing::FramedReader::new(read);
    loop {
        let frame = match reader.read_frame().await {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(error) => {
                // Fatal protocol violation: cancel affected requests, stop
                // correlating, and record sanitized evidence.
                let mut shared = shared.lock().await;
                shared.closed_reason = Some(error.message.clone());
                shared.fail_all(error);
                return;
            }
        };
        let message = match framing::decode_message(&frame) {
            Ok(message) => message,
            Err(error) => {
                let mut shared = shared.lock().await;
                shared.closed_reason = Some(error.message.clone());
                shared.fail_all(error);
                return;
            }
        };
        if dispatch(message, &shared, &writer, &hooks).await.is_err() {
            let mut shared = shared.lock().await;
            let reason = "language server transport write failed";
            shared.closed_reason = Some(reason.into());
            shared.fail_all(SymbolError::new(SymbolErrorCode::ServerCrashed, reason));
            return;
        }
    }
    let mut shared = shared.lock().await;
    if shared.closed_reason.is_none() {
        shared.closed_reason = Some("transport reached end of stream".into());
    }
    shared.fail_all(SymbolError::new(
        SymbolErrorCode::ServerCrashed,
        "server closed the transport",
    ));
}

async fn dispatch<W>(
    message: Value,
    shared: &Arc<Mutex<Shared>>,
    writer: &Arc<Mutex<W>>,
    hooks: &ClientHooks,
) -> Result<(), ()>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let object = match message.as_object() {
        Some(object) => object,
        None => {
            shared
                .lock()
                .await
                .diagnose("non-object JSON-RPC message ignored".into());
            return Ok(());
        }
    };

    // Response: has id plus result or error, never method.
    if !object.contains_key("method") {
        handle_response(object, shared).await;
        return Ok(());
    }

    let method = object.get("method").and_then(Value::as_str).unwrap_or("");
    if object.contains_key("id") {
        // Server-to-client request: serve the fixed allowlist only.
        let id = object.get("id").cloned().unwrap_or(Value::Null);
        let (result, accepted) = match method {
            "workspace/configuration" => ((hooks.configuration)(), true),
            "workspace/workspaceFolders" => ((hooks.workspace_folders)(), true),
            "window/workDoneProgress/create" => {
                let mut shared = shared.lock().await;
                let token = object.get("params").and_then(|params| params.get("token"));
                if let Some(token) = token.filter(|token| token.is_string() || token.is_i64()) {
                    if shared.progress_tokens.contains(token) {
                        (Value::Null, true)
                    } else if shared.progress_tokens.len() < crate::limits::MAX_PROGRESS_TOKENS {
                        shared.progress_tokens.push(token.clone());
                        (Value::Null, true)
                    } else {
                        (json!({"code": -32603, "message": "progress token registry full"}), false)
                    }
                } else {
                    (json!({"code": -32602, "message": "invalid progress token"}), false)
                }
            }
            "workspace/applyEdit" => {
                shared
                    .lock()
                    .await
                    .diagnose("denied workspace/applyEdit from the server".into());
                (
                    json!({"code": -32601, "message": "applyEdit is denied; Flint owns mutations"}),
                    false,
                )
            }
            "window/showMessageRequest" => {
                shared
                    .lock()
                    .await
                    .diagnose("showMessageRequest answered noninteractively".into());
                (Value::Null, true)
            }
            "client/registerCapability" | "client/unregisterCapability" => {
                shared
                    .lock()
                    .await
                    .diagnose(format!("registration request denied: {method}"));
                (
                    json!({"code": -32601, "message": "no dynamic registrations are allowlisted"}),
                    false,
                )
            }
            other => {
                shared
                    .lock()
                    .await
                    .diagnose(format!("unknown server request ignored: {other}"));
                (
                    json!({"code": -32601, "message": "method not found"}),
                    false,
                )
            }
        };
        let mut response = serde_json::Map::new();
        response.insert("jsonrpc".into(), json!("2.0"));
        response.insert("id".into(), id);
        if accepted {
            response.insert("result".into(), result);
        } else {
            response.insert("error".into(), result);
        }
        let mut writer_guard = writer.lock().await;
        return framing::write_message(&mut *writer_guard, &Value::Object(response))
            .await
            .map_err(|_| ());
    }

    // Notification from the server: bounded bookkeeping only.
    (hooks.notification)(method, object.get("params").unwrap_or(&Value::Null));
    if method == "$/progress"
        && object.get("params").and_then(|params| params.pointer("/value/kind")).and_then(Value::as_str) == Some("end")
    {
        let mut shared = shared.lock().await;
        if let Some(token) = object.get("params").and_then(|params| params.get("token")) {
            shared.progress_tokens.retain(|registered| registered != token);
        }
    }
    Ok(())
}

async fn handle_response(
    object: &serde_json::Map<String, Value>,
    shared: &Arc<Mutex<Shared>>,
) {
    let id = match object.get("id").and_then(Value::as_u64) {
        Some(id) => id,
        None => {
            shared
                .lock()
                .await
                .diagnose("response without a numeric id ignored".into());
            return;
        }
    };
    let mut shared = shared.lock().await;
    let Some(entry) = shared.pending.remove(&id) else {
        shared.diagnose(format!("late or unknown response id {id} discarded"));
        return;
    };
    if let Some(error) = object.get("error") {
        let code = error.get("code").and_then(Value::as_i64).unwrap_or(-32603);
        let text = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("server returned an error")
            .to_string();
        let symbol_code = if code == -32601 || code == -32602 || code == -32700 {
            SymbolErrorCode::ProtocolViolation
        } else {
            SymbolErrorCode::OperationUnsupported
        };
        let _ = entry.reply.send(Err(SymbolError::new(symbol_code, format!("server error {code}: {text}"))));
        return;
    }
    let result = object.get("result").cloned().unwrap_or(Value::Null);
    let _ = entry.reply.send(Ok(result));
}
