//! Serving local files to the browser without giving it the filesystem.
//!
//! Opening a page you just built should be as easy as `file:///E:/…/page.html`,
//! and `file://` is exactly what the browser must never have: it is a local
//! execution context, and one navigation away from the rest of the machine. The
//! trust boundary in [`super::trust`] refuses it and stays refusing it.
//!
//! So the file is not handed to the browser at all. Code Dweller authorizes a
//! *scope* — one directory it is allowed to read — mints an opaque route id for
//! it, and serves that scope over a loopback HTTP server it owns. The browser
//! receives `http://127.0.0.1:<port>/<route>/page.html`, which is ordinary web
//! content by the boundary's existing rules. Nothing about the boundary moves.
//!
//! Where the authority comes from:
//!
//! - A file inside the project root is already inside the approved scope, so it
//!   opens with no prompt, and the scope is the project root — a page can load
//!   `../shared/style.css` the way it would on disk.
//! - A file outside it is a new scope, and goes through the same permission
//!   broker every other protected action uses. There is no second permission
//!   system here; the prompt is the prompt you already know. The scope granted
//!   is the file's own directory, not its ancestry.
//!
//! What the server will not do:
//!
//! - Resolve anything outside a registered scope. Every request is canonicalized
//!   and checked with [`crate::path_safety::contains`], which resolves symlinks
//!   and junctions before comparing, so `..`, encoded traversal, and a link
//!   pointing out of the directory all land on the same refusal.
//! - Answer a method other than GET or HEAD. An HTTP request can never become a
//!   filesystem write, because nothing in this file opens a file for writing.
//! - List a directory, or serve a route id it did not mint. Route ids are 128
//!   bits of randomness: unguessable, and meaningless once revoked.
//!
//! Navigating does not widen anything. A page may link where it likes; if the
//! target is not inside a registered scope the server answers 404, and the
//! authority the browser holds is unchanged.

use crate::commands::{CommandError, CommandResult};
use crate::paths::CodeDwellerPaths;
use crate::path_safety;
use crate::permissions::PermissionBrokerState;
use crate::tool_permission_gate::{
    await_decision, PendingToolPermissionMeta, PendingToolPermissions, ToolPermissionDecision,
};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Manager};
use uuid::Uuid;

/// The action class the permission broker keys a local-content grant on. It is
/// its own class so approving one never quietly approves a tool call, and so a
/// standing grant reads as what it is.
pub(crate) const ACTION_CLASS: &str = crate::permission_registry::READ;
const GRANT_PREFIX: &str = "browser-local-content";

/// How long a prompt may sit unanswered before the open gives up.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(300);

/// Live scopes, capped so a session cannot accumulate authority indefinitely by
/// opening file after file.
const MAX_SCOPES: usize = 32;

const ISOLATED_HTML_CSP: &str = concat!(
    "sandbox allow-scripts; ",
    "default-src http://127.0.0.1:* data: blob:; ",
    "script-src http://127.0.0.1:* 'unsafe-inline' 'unsafe-eval'; ",
    "style-src http://127.0.0.1:* 'unsafe-inline'; ",
    "img-src http://127.0.0.1:* data: blob:; ",
    "font-src http://127.0.0.1:* data:; ",
    "media-src http://127.0.0.1:* data: blob:; ",
    "connect-src 'none'; form-action 'none'; object-src 'none'; ",
    "base-uri 'none'; frame-src 'none'; worker-src 'none'"
);
const PREVIEW_SHELL_CSP: &str = concat!(
    "default-src 'none'; frame-src http://127.0.0.1:*; style-src 'unsafe-inline'; ",
    "connect-src 'none'; form-action 'none'; object-src 'none'; base-uri 'none'"
);

/// One directory the browser may read, and the opaque id it is reached by.
#[derive(Debug, Clone)]
struct Scope {
    /// Canonicalized. Every request is compared against this, never against
    /// what the caller originally typed.
    root: PathBuf,
    granted_at: String,
    sandbox_html: bool,
    /// Logical browser/session that owns this route. Routes are not shared
    /// across browser panes even when they authorize the same directory.
    owner: Option<String>,
}

enum ResolvedRequest {
    File { path: PathBuf, sandbox_html: bool },
    Preview { iframe_src: String },
}

#[derive(Default)]
struct RegistryInner {
    /// route id → scope. The id is the only thing the browser ever sees.
    routes: HashMap<String, Scope>,
}

/// The registry and its server. Managed state; one per app.
#[derive(Default)]
pub struct LocalContentState {
    inner: Arc<Mutex<RegistryInner>>,
    port: OnceLock<u16>,
}

/// What the caller gets back: the URL to navigate to, and the scope it belongs
/// to, so the pane can revoke it later.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorizedRoute {
    pub url: String,
    pub route_id: String,
    /// The directory the browser may now read. Shown to the user so an
    /// authorization is never invisible.
    pub scope_root: String,
    pub prompted: bool,
}

impl LocalContentState {
    fn routes(&self) -> Arc<Mutex<RegistryInner>> {
        Arc::clone(&self.inner)
    }

    /// Reuse the route for a scope already authorized, so opening a second page
    /// in the same directory does not mint a second id or ask again.
    fn existing_route(
        &self,
        root: &Path,
        sandbox_html: bool,
        owner: Option<&str>,
    ) -> Option<String> {
        let inner = self.inner.lock().ok()?;
        inner
            .routes
            .iter()
            .find(|(_, scope)| {
                scope.root == root
                    && scope.sandbox_html == sandbox_html
                    && scope.owner.as_deref() == owner
            })
            .map(|(id, _)| id.clone())
    }

    #[cfg(test)]
    fn insert(&self, root: PathBuf) -> String {
        self.insert_with_policy(root, false, None)
    }

    #[cfg(test)]
    fn insert_isolated_preview(&self, root: PathBuf) -> String {
        self.insert_with_policy(root, true, None)
    }

    fn insert_for_owner(&self, root: PathBuf, owner: Option<&str>) -> String {
        self.insert_with_policy(root, false, owner)
    }

    fn insert_isolated_preview_for_owner(
        &self,
        root: PathBuf,
        owner: Option<&str>,
    ) -> String {
        self.insert_with_policy(root, true, owner)
    }

    fn insert_with_policy(
        &self,
        root: PathBuf,
        sandbox_html: bool,
        owner: Option<&str>,
    ) -> String {
        let route_id = new_route_id();
        if let Ok(mut inner) = self.inner.lock() {
            if inner.routes.len() >= MAX_SCOPES {
                // Oldest first: a long session should not be able to hold the
                // whole disk open one directory at a time.
                let oldest = inner
                    .routes
                    .iter()
                    .min_by(|left, right| left.1.granted_at.cmp(&right.1.granted_at))
                    .map(|(id, _)| id.clone());
                if let Some(id) = oldest {
                    inner.routes.remove(&id);
                }
            }
            inner.routes.insert(
                route_id.clone(),
                Scope {
                    root,
                    granted_at: chrono::Local::now().to_rfc3339(),
                    sandbox_html,
                    owner: owner.map(str::to_string),
                },
            );
        }
        route_id
    }

    /// Drop every scope. Called when the pane closes: authority should not
    /// outlive the thing that asked for it.
    #[cfg(test)]
    pub fn revoke_all(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.routes.clear();
        }
    }

    /// Revoke only the scopes owned by one browser/session. Independent panes
    /// must never tear down each other's local-content authority.
    pub fn revoke_owner(&self, owner: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            inner
                .routes
                .retain(|_, scope| scope.owner.as_deref() != Some(owner));
        }
    }

    #[cfg(test)]
    pub fn scope_count(&self) -> usize {
        self.inner.lock().map(|inner| inner.routes.len()).unwrap_or(0)
    }
}

/// 128 bits of randomness, hex. Unguessable is the point: the route id is the
/// only thing standing between a page on 127.0.0.1 and a scope it was not
/// granted.
fn new_route_id() -> String {
    let left = Uuid::new_v4().simple().to_string();
    left
}

fn effective_browser_workspace_root(
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
    target: &Path,
) -> CommandResult<PathBuf> {
    let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) else {
        return Ok(paths.source_root.clone());
    };
    let persisted_root = crate::sessions::session_workspace_root(paths, session_id)?;
    // A rootless session stays rootless for an external local file. A file
    // inside the app project is the first project-scoped browser operation and
    // may bind Main isolation to the source root.
    let requested_root = persisted_root.or_else(|| {
        path_safety::contains(&paths.source_root, target)
            .then(|| paths.source_root.to_string_lossy().to_string())
    });
    if let Some(root) = requested_root.as_deref() {
        crate::workspace_assignment::bind_session_for_project_operation(
            paths,
            session_id,
            Some(root),
            crate::workspace_assignment::ProjectOperation::MainTurn,
        )?;
    }
    match crate::workspace_assignment::resolve_effective_workspace(paths, session_id, None)? {
        crate::workspace_assignment::EffectiveWorkspace::Assigned(resolved) => {
            Ok(PathBuf::from(resolved.effective_root))
        }
        crate::workspace_assignment::EffectiveWorkspace::Rootless
        | crate::workspace_assignment::EffectiveWorkspace::NotApplicable => {
            Ok(requested_root.map(PathBuf::from).unwrap_or_else(|| paths.source_root.clone()))
        }
        crate::workspace_assignment::EffectiveWorkspace::Unassigned(reason) => {
            Err(CommandError::BrowserFailed(format!(
                "browser workspace is not assigned ({reason:?})"
            )))
        }
    }
}

/// Authorize a local file and return the URL to open it by.
pub(crate) async fn authorize(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    requested: &str,
    session_id: Option<&str>,
) -> CommandResult<AuthorizedRoute> {
    authorize_with_policy(app, paths, requested, session_id, false).await
}

pub(crate) async fn authorize_isolated_preview(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    requested: &str,
    session_id: Option<&str>,
) -> CommandResult<AuthorizedRoute> {
    authorize_with_policy(app, paths, requested, session_id, true).await
}

/// The one authoritative decision about how much filesystem a local-content
/// route may read. Called before any route id is minted, so a route's authority
/// is fixed by the operation that created it rather than by anything the page
/// can later ask for.
///
/// An isolated HTML preview is scoped to the directory that actually holds the
/// artifact. That is a *filesystem capability* limit, not a browser policy: the
/// route physically cannot serve a byte outside that directory even if the page
/// learns its own route id and asks for one directly. The CSP/sandbox wrapper is
/// defense in depth on top of this, not a substitute for it.
///
/// Every other local open keeps the pre-existing behavior: inside the effective
/// workspace the scope is that workspace, outside it the file's own directory.
fn scope_root_for(
    target: &Path,
    workspace_root: &Path,
    in_project: bool,
    sandbox_html: bool,
) -> CommandResult<PathBuf> {
    if sandbox_html {
        let parent = target
            .parent()
            .ok_or_else(|| CommandError::BrowserFailed("file has no directory".into()))?;
        return parent
            .canonicalize()
            .map_err(|error| CommandError::BrowserFailed(format!("scope: {error}")));
    }
    if in_project {
        return Ok(workspace_root
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.to_path_buf()));
    }
    let parent = target
        .parent()
        .ok_or_else(|| CommandError::BrowserFailed("file has no directory".into()))?;
    parent
        .canonicalize()
        .map_err(|error| CommandError::BrowserFailed(format!("scope: {error}")))
}

async fn authorize_with_policy(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    requested: &str,
    session_id: Option<&str>,
    sandbox_html: bool,
) -> CommandResult<AuthorizedRoute> {
    let resolution = path_safety::resolve_with_execution_path(Path::new(requested));
    let target = resolution.execution_path;
    if !target.is_file() {
        return Err(CommandError::BrowserFailed(format!(
            "not a file: {}",
            target.display()
        )));
    }

    // Inside the authoritative effective workspace the scope is that workspace
    // itself: for Main isolation this is M, not the persisted project root R.
    // Outside it, the scope is the file's own directory and nothing above it.
    let workspace_root = effective_browser_workspace_root(paths, session_id, &target)?;
    let in_project = path_safety::contains(&workspace_root, &target);
    // The isolation decision is made before the route exists, never after.
    let sandbox_html = sandbox_html && content_type_for(&target).starts_with("text/html");
    let scope_root = scope_root_for(&target, &workspace_root, in_project, sandbox_html)?;

    let state = app
        .try_state::<LocalContentState>()
        .ok_or_else(|| CommandError::BrowserFailed("local content registry unavailable".into()))?;

    // An already-authorized scope needs no second approval and no second id.
    let owner = session_id.map(str::trim).filter(|value| !value.is_empty());
    let existing = state
        .inner()
        .existing_route(&scope_root, sandbox_html, owner);
    let mut prompted = false;
    if existing.is_none() && !in_project {
        prompted = request_scope_permission(app, paths, &scope_root, session_id).await?;
    }

    let route_id = match existing {
        Some(id) => id,
        None if sandbox_html => state
            .inner()
            .insert_isolated_preview_for_owner(scope_root.clone(), owner),
        None => state.inner().insert_for_owner(scope_root.clone(), owner),
    };

    let port = ensure_server(app).await?;
    let relative = target
        .strip_prefix(&scope_root)
        .map_err(|_| CommandError::BrowserFailed("file left its own scope".into()))?;
    let encoded = encode_relative_path(relative);
    let preview = if sandbox_html { "?__cd_preview=1" } else { "" };

    Ok(AuthorizedRoute {
        url: format!("http://127.0.0.1:{port}/{route_id}/{encoded}{preview}"),
        route_id,
        scope_root: scope_root.to_string_lossy().to_string(),
        prompted,
    })
}

/// Put a new scope through the permission broker every other protected action
/// already uses. Returns whether the user was actually prompted.
async fn request_scope_permission(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    scope_root: &Path,
    session_id: Option<&str>,
) -> CommandResult<bool> {
    let broker = app
        .try_state::<PermissionBrokerState>()
        .ok_or_else(|| CommandError::BrowserFailed("permission broker unavailable".into()))?;
    let registry = app
        .try_state::<PendingToolPermissions>()
        .ok_or_else(|| CommandError::BrowserFailed("permission registry unavailable".into()))?;

    let grant_key = format!("{GRANT_PREFIX}:{}", scope_root.to_string_lossy());
    if broker
        .inner()
        .check_standing(paths, &grant_key, session_id)
        .unwrap_or(None)
        .is_some()
    {
        return Ok(false);
    }

    let permission_id = format!("localcontent-{}", Uuid::new_v4());
    let description = format!(
        "Serve local files from {} to the Code Dweller browser (read-only)",
        scope_root.display()
    );
    broker.inner().register_pending(
        permission_id.clone(),
        ACTION_CLASS.to_string(),
        grant_key,
        session_id.map(str::to_string),
        description.clone(),
    );
    let receiver = registry.inner().register(PendingToolPermissionMeta {
        permission_id: permission_id.clone(),
        request_id: None,
        session_id: session_id.map(str::to_string),
        tool_call_id: permission_id.clone(),
        tool_name: "browser_open_local".to_string(),
        action_class: ACTION_CLASS.to_string(),
        created_at: chrono::Local::now().to_rfc3339(),
    });

    // Registered before the prompt is surfaced, so a fast answer cannot arrive
    // before there is anything to answer.
    let _ = crate::execution_stream::emit_execution_event(
        app,
        paths,
        &crate::execution_stream::ExecutionEvent {
            event_type: crate::execution_stream::ExecutionEventType::PermissionRequested,
            payload: serde_json::json!({
                "requestId": permission_id,
                "permissionId": permission_id,
                "sessionId": session_id,
                "actionType": ACTION_CLASS,
                "actionClass": ACTION_CLASS,
                "description": description,
                "toolName": "browser_open_local",
                "source": "browser",
                "reason": "The browser is only ever given a directory Code Dweller serves for it, never the filesystem.",
                "requestedGrantScope": "once",
                "userFacingTitle": "Open local files in the browser",
                "userFacingRisk": "Read-only. The browser can read files in this folder and nothing else.",
                "riskScope": "read",
                "timestamp": chrono::Local::now().to_rfc3339(),
            }),
        },
    );

    let outcome = await_decision(registry.inner(), &permission_id, receiver, PROMPT_TIMEOUT).await;
    match outcome.decision {
        ToolPermissionDecision::AllowOnce
        | ToolPermissionDecision::AllowSession
        | ToolPermissionDecision::AllowStanding => Ok(true),
        other => Err(CommandError::BrowserFailed(format!(
            "opening local content was not approved ({})",
            other.as_str()
        ))),
    }
}

// ---------------------------------------------------------------------------
// The server
// ---------------------------------------------------------------------------

/// Start the loopback server on first use and return its port.
///
/// Bound to 127.0.0.1 on an ephemeral port: never a fixed one, never a routable
/// address. Nothing off this machine can reach it, and nothing on it can reach
/// a scope without a route id.
async fn ensure_server(app: &AppHandle) -> CommandResult<u16> {
    let state = app
        .try_state::<LocalContentState>()
        .ok_or_else(|| CommandError::BrowserFailed("local content registry unavailable".into()))?;
    if let Some(port) = state.port.get() {
        return Ok(*port);
    }

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|error| CommandError::BrowserFailed(format!("local content server: {error}")))?;
    let port = listener
        .local_addr()
        .map_err(|error| CommandError::BrowserFailed(format!("local content server: {error}")))?
        .port();
    let _ = state.port.set(port);

    let routes = state.inner().routes();
    tauri::async_runtime::spawn(async move {
        loop {
            let Ok((stream, peer)) = listener.accept().await else {
                continue;
            };
            // Belt and braces: the socket is bound to loopback, and a request
            // that somehow arrives from elsewhere is dropped without a read.
            if !peer.ip().is_loopback() {
                continue;
            }
            let routes = Arc::clone(&routes);
            tauri::async_runtime::spawn(async move {
                let _ = serve_connection(stream, routes).await;
            });
        }
    });
    Ok(port)
}

/// The largest request head we will read. A request line and a few headers is
/// all this server needs; anything larger is not a browser asking for a file.
const MAX_HEAD_BYTES: usize = 8 * 1024;

async fn serve_connection(
    mut stream: tokio::net::TcpStream,
    routes: Arc<Mutex<RegistryInner>>,
) -> std::io::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut head = Vec::new();
    let mut buffer = [0u8; 2048];
    loop {
        let read = stream.read(&mut buffer).await?;
        if read == 0 {
            return Ok(());
        }
        head.extend_from_slice(&buffer[..read]);
        if head.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if head.len() > MAX_HEAD_BYTES {
            return write_status(&mut stream, 431, "Request Header Fields Too Large").await;
        }
    }

    let text = String::from_utf8_lossy(&head).to_string();
    let mut lines = text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_ascii_uppercase();
    let raw_target = parts.next().unwrap_or_default();

    // Read-only by construction. Nothing below this line opens a file for
    // writing, and a method that implies one is refused before parsing.
    if method != "GET" && method != "HEAD" {
        return write_status(&mut stream, 405, "Method Not Allowed").await;
    }

    // A page served from elsewhere cannot reach a scope by resolving a hostname
    // to 127.0.0.1: the Host header has to be the loopback literal we bound.
    let host_ok = lines
        .clone()
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.eq_ignore_ascii_case("host"))
        .all(|(_, value)| {
            let host = value.trim();
            host.starts_with("127.0.0.1") || host.starts_with("localhost")
        });
    if !host_ok {
        return write_status(&mut stream, 403, "Forbidden").await;
    }

    let preview = raw_target
        .split_once('?')
        .map(|(_, query)| query.split('&').any(|part| part == "__cd_preview=1"))
        .unwrap_or(false);
    let path = raw_target.split(['?', '#']).next().unwrap_or_default();
    let Some(resolved) = resolve_request_with_preview(path, &routes, preview) else {
        return write_status(&mut stream, 404, "Not Found").await;
    };
    let (resolved, sandbox_html) = match resolved {
        ResolvedRequest::File { path, sandbox_html } => (path, sandbox_html),
        ResolvedRequest::Preview { iframe_src } => return write_preview(&mut stream, &iframe_src).await,
    };

    let body = match std::fs::read(&resolved) {
        Ok(bytes) => bytes,
        Err(_) => return write_status(&mut stream, 404, "Not Found").await,
    };
    let content_type = content_type_for(&resolved);
    let csp = artifact_csp_header(sandbox_html, content_type);
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{csp}\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    if method == "GET" {
        stream.write_all(&body).await?;
    }
    stream.flush().await
}

async fn write_status(
    stream: &mut tokio::net::TcpStream,
    code: u16,
    reason: &str,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let body = reason.as_bytes();
    let header = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

async fn write_preview(
    stream: &mut tokio::net::TcpStream,
    iframe_src: &str,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;

    let response = preview_shell_response(iframe_src);
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await
}

/// The preview shell, exactly as it goes on the wire.
///
/// Split out from the write for the same reason
/// [`resolve_request_with_preview`] is split out from the connection: the
/// sandbox wrapper and the policy wrapped around it are the whole of what
/// keeps an auto-opened artifact out of the rest of the machine, so they have
/// to be provable by a test that runs no browser at all. Honoring them is the
/// renderer's job, and that half is covered by the opt-in WebView2 check at
/// the end of this module rather than by anything here.
fn preview_shell_response(iframe_src: &str) -> String {
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><iframe title=\"HTML preview\" sandbox=\"allow-scripts\" referrerpolicy=\"no-referrer\" style=\"position:fixed;inset:0;width:100%;height:100%;border:0\" src=\"{iframe_src}\"></iframe>"
    );
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nContent-Security-Policy: {PREVIEW_SHELL_CSP}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// The policy an artifact response carries, or nothing.
///
/// Only a sandboxed HTML *document* is confined. Its relative assets — the
/// stylesheet and script the page is meant to load — are served as plain
/// assets, because the sandbox and this policy are what confine the document,
/// and repeating the policy per asset would add a way to get it wrong rather
/// than a layer of defense.
fn artifact_csp_header(sandbox_html: bool, content_type: &str) -> String {
    if sandbox_html && content_type.starts_with("text/html") {
        format!("Content-Security-Policy: {ISOLATED_HTML_CSP}\r\n")
    } else {
        String::new()
    }
}

/// Turn a request path into a file inside a registered scope, or nothing.
///
/// Split out from the connection so the boundary is directly testable: this is
/// the function that decides what the browser may read.
fn resolve_request_with_preview(
    path: &str,
    routes: &Arc<Mutex<RegistryInner>>,
    preview: bool,
) -> Option<ResolvedRequest> {
    let trimmed = path.strip_prefix('/')?;
    let (route_id, rest) = match trimmed.split_once('/') {
        Some((route, rest)) => (route, rest),
        // A route with no path is a directory request; this server has no
        // directory listing, and an index would be a guess.
        None => (trimmed, ""),
    };
    let (root, sandbox_html) = {
        let inner = routes.lock().ok()?;
        let scope = inner.routes.get(route_id)?;
        (scope.root.clone(), scope.sandbox_html)
    };

    let mut candidate = root.clone();
    for segment in rest.split('/') {
        if segment.is_empty() {
            continue;
        }
        let decoded = percent_encoding::percent_decode_str(segment)
            .decode_utf8()
            .ok()?
            .to_string();
        // Refuse traversal in the decoded form, which is where it hides:
        // `%2e%2e` and `..%2f` both arrive here as `..`.
        if decoded == ".." || decoded == "." || decoded.contains('\\') || decoded.contains('/') {
            return None;
        }
        candidate.push(decoded);
    }

    // The real check. `contains` canonicalizes both sides, so a symlink or
    // junction pointing out of the scope fails here even though every segment
    // above looked ordinary.
    if !path_safety::contains(&root, &candidate) {
        return None;
    }
    if !candidate.is_file() {
        return None;
    }
    if preview {
        if !sandbox_html || !content_type_for(&candidate).starts_with("text/html") {
            return None;
        }
        let relative = candidate.strip_prefix(&root).ok()?;
        return Some(ResolvedRequest::Preview {
            iframe_src: format!("/{route_id}/{}", encode_relative_path(relative)),
        });
    }
    Some(ResolvedRequest::File {
        path: candidate,
        sandbox_html,
    })
}

fn encode_relative_path(relative: &Path) -> String {
    relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(
                percent_encoding::utf8_percent_encode(
                    &part.to_string_lossy(),
                    percent_encoding::NON_ALPHANUMERIC,
                )
                .to_string(),
            ),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn content_type_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "map" => "application/json; charset=utf-8",
        "txt" | "md" => "text/plain; charset=utf-8",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

/// The fixture the capability boundary is proven against:
///
/// ```text
/// workspace/secret.txt
/// workspace/config/private.json
/// workspace/preview/page.html
/// workspace/preview/assets/app.js
/// workspace/preview/assets/app.css
/// ```
///
/// The secret and the config live *above* the artifact directory, so an
/// isolated preview rooted at `workspace` would serve them and a preview
/// rooted at `workspace/preview` must not. Shared by the deterministic tests
/// and the live WebView2 check, so both probe the same shape.
#[cfg(test)]
struct PreviewFixture {
    _temp: tempfile::TempDir,
    workspace_root: PathBuf,
    page: PathBuf,
}

#[cfg(test)]
impl PreviewFixture {
    fn new() -> Self {
        use std::fs;
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace_root = temp.path().join("workspace");
        let preview_root = workspace_root.join("preview");
        fs::create_dir_all(preview_root.join("assets")).expect("mkdir preview");
        fs::create_dir_all(workspace_root.join("config")).expect("mkdir config");
        fs::write(
            workspace_root.join("secret.txt"),
            "workspace-root-secret-contents",
        )
        .expect("write secret");
        fs::write(
            workspace_root.join("config").join("private.json"),
            "{\"private\":true}",
        )
        .expect("write config");
        let page = preview_root.join("page.html");
        fs::write(&page, "").expect("write page");
        fs::write(
            preview_root.join("assets").join("app.js"),
            "window.relativeAssetLoaded = true;",
        )
        .expect("write js");
        fs::write(
            preview_root.join("assets").join("app.css"),
            "body { color: rgb(1, 2, 3); }",
        )
        .expect("write css");
        let workspace_root = workspace_root.canonicalize().expect("canonicalize");
        Self {
            _temp: temp,
            workspace_root,
            page,
        }
    }

    /// Register the route exactly the way production does: the root comes
    /// from the authoritative scope-selection helper, not from the test.
    fn register_isolated_preview(&self) -> (Arc<Mutex<RegistryInner>>, String) {
        let in_project = path_safety::contains(&self.workspace_root, &self.page);
        let root = scope_root_for(&self.page, &self.workspace_root, in_project, true)
            .expect("isolated preview scope root");
        let routes = Arc::new(Mutex::new(RegistryInner::default()));
        let route_id = "route0123456789".to_string();
        routes.lock().unwrap().routes.insert(
            route_id.clone(),
            Scope {
                root,
                granted_at: "now".to_string(),
                sandbox_html: true,
                owner: None,
            },
        );
        (routes, route_id)
    }
}

/// Raw HTTP at a loopback route, the way a browser asks for it.
#[cfg(test)]
async fn get_route(address: std::net::SocketAddr, path: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::net::TcpStream::connect(address).await.expect("connect");
    stream
        .write_all(
            format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                address.port()
            )
            .as_bytes(),
        )
        .await
        .expect("request");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.expect("response");
    String::from_utf8(response).expect("utf8 response")
}

/// Serve `routes` on a fresh loopback port exactly as `ensure_server` does,
/// and hand back the handle that stops it.
#[cfg(test)]
async fn serve_routes(
    routes: Arc<Mutex<RegistryInner>>,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("route listener");
    let address = listener.local_addr().expect("route address");
    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, peer)) = listener.accept().await else {
                continue;
            };
            if !peer.ip().is_loopback() {
                continue;
            }
            let routes = Arc::clone(&routes);
            tokio::spawn(async move {
                let _ = serve_connection(stream, routes).await;
            });
        }
    });
    (address, handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scope_with(files: &[(&str, &str)]) -> (tempfile::TempDir, Arc<Mutex<RegistryInner>>, String) {
        scope_with_policy(files, false)
    }

    fn scope_with_policy(
        files: &[(&str, &str)],
        sandbox_html: bool,
    ) -> (tempfile::TempDir, Arc<Mutex<RegistryInner>>, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, body) in files {
            let path = dir.path().join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("mkdir");
            }
            fs::write(path, body).expect("write");
        }
        let root = dir.path().canonicalize().expect("canonicalize");
        let routes = Arc::new(Mutex::new(RegistryInner::default()));
        let route_id = "route0123456789".to_string();
        routes.lock().unwrap().routes.insert(
            route_id.clone(),
            Scope {
                root,
                granted_at: "now".to_string(),
                sandbox_html,
                owner: None,
            },
        );
        (dir, routes, route_id)
    }

    #[test]
    fn a_page_and_its_assets_resolve() {
        let (_dir, routes, route) = scope_with(&[
            ("solar-system.html", "<html></html>"),
            ("style.css", "body{}"),
            ("assets/app.js", "export {}"),
        ]);
        for asset in ["solar-system.html", "style.css", "assets/app.js"] {
            assert!(
                resolve_request_with_preview(&format!("/{route}/{asset}"), &routes, false).is_some(),
                "{asset} should resolve"
            );
        }
    }

    #[test]
    fn an_isolated_preview_is_scoped_to_the_artifact_directory_not_the_workspace() {
        let fixture = PreviewFixture::new();
        let in_project = path_safety::contains(&fixture.workspace_root, &fixture.page);
        assert!(in_project, "the fixture page must live inside the workspace");

        // Isolated preview: the artifact's own directory, never the workspace.
        let isolated = scope_root_for(&fixture.page, &fixture.workspace_root, in_project, true)
            .expect("isolated scope root");
        assert_eq!(
            isolated,
            fixture.page.parent().expect("preview dir").canonicalize().unwrap(),
            "an isolated preview must be rooted at the artifact's own directory"
        );
        assert_ne!(
            isolated, fixture.workspace_root,
            "an isolated preview must never inherit workspace-wide read authority"
        );
        assert!(
            !path_safety::contains(&isolated, &fixture.workspace_root.join("secret.txt")),
            "the workspace secret must be outside the isolated capability"
        );
        assert!(
            !path_safety::contains(
                &isolated,
                &fixture.workspace_root.join("config").join("private.json")
            ),
            "workspace config must be outside the isolated capability"
        );

        // Ordinary Browser behavior is unchanged: still the effective workspace.
        let ordinary = scope_root_for(&fixture.page, &fixture.workspace_root, in_project, false)
            .expect("ordinary scope root");
        assert_eq!(
            ordinary, fixture.workspace_root,
            "an ordinary local open keeps its existing workspace-root scope"
        );
    }

    /// The auto-open path wraps an artifact in a sandboxed preview iframe.
    ///
    /// This is the shell a browser is handed for `?__cd_preview=1`, and both
    /// halves of the isolation live in this one string: the `sandbox`
    /// attribute that makes the inner document an opaque origin even though its
    /// URL shares the loopback origin with the shell, and the policy that stops
    /// the shell itself from being a way out. Neither needs a renderer to be
    /// *correct* — the renderer is only asked to honor them, which is what the
    /// opt-in WebView2 check at the end of this module verifies.
    #[test]
    fn the_preview_shell_carries_the_sandbox_and_its_policy() {
        let shell = preview_shell_response("/route0123456789/page.html");
        assert!(shell.starts_with("HTTP/1.1 200 OK\r\n"), "{shell}");
        assert!(shell.contains(r#"sandbox="allow-scripts""#), "{shell}");
        // Without this the frame would hand its URL to the page as a referrer,
        // and the page would learn the opaque route id for its own scope.
        assert!(shell.contains(r#"referrerpolicy="no-referrer""#), "{shell}");
        // The frame points back into the same route, never at the file itself:
        // the document is reachable only as ordinary web content.
        assert!(
            shell.contains(r#"src="/route0123456789/page.html""#),
            "{shell}"
        );
        // The shell may host that frame and nothing else. An unpinned frame-src
        // would let the shell be aimed somewhere the scope decision never saw.
        assert!(shell.contains("frame-src http://127.0.0.1:*"), "{shell}");
        for closed in [
            "default-src 'none'",
            "connect-src 'none'",
            "form-action 'none'",
            "object-src 'none'",
            "base-uri 'none'",
        ] {
            assert!(shell.contains(closed), "preview shell missing {closed}: {shell}");
        }
        assert!(shell.contains("X-Content-Type-Options: nosniff"), "{shell}");
    }

    /// An isolated artifact document is confined by policy, and *nothing* in
    /// that policy names a source outside the loopback route.
    ///
    /// `connect-src 'none'` is what makes "cannot send network requests" true,
    /// but one directive is only as strong as the policy around it: a
    /// permissive `default-src` hands back everything `connect-src` withholds,
    /// and so does `img-src`, `font-src` or `media-src`, each of which a page
    /// can use to exfiltrate. So the check is over the whole policy, directive
    /// by directive, rather than over the one string that happens to read well.
    #[test]
    fn the_isolated_artifact_policy_grants_no_egress() {
        // The header-level sandbox: scripts run, because a previewed artifact
        // that could not run script would not be a preview. Nothing that would
        // grant it more authority — same-origin, top-navigation, forms,
        // popups, downloads — rides along.
        assert!(
            ISOLATED_HTML_CSP.contains("sandbox allow-scripts"),
            "{ISOLATED_HTML_CSP}"
        );
        for closed in [
            "connect-src 'none'",
            "form-action 'none'",
            "object-src 'none'",
            "base-uri 'none'",
            "frame-src 'none'",
            "worker-src 'none'",
        ] {
            assert!(
                ISOLATED_HTML_CSP.contains(closed),
                "the artifact policy must keep {closed}: {ISOLATED_HTML_CSP}"
            );
        }
        // Every source expression in the policy, parsed. The loopback route
        // this server answers on, plus the inline and data/blob forms a
        // single-file artifact legitimately needs, plus `'none'` — which is a
        // restriction, not a grant. An https origin, a wildcard host or a
        // websocket here would be arbitrary egress through a door
        // `connect-src` does not cover.
        let mut directives = 0;
        for directive in ISOLATED_HTML_CSP
            .split(';')
            .map(str::trim)
            .filter(|directive| !directive.is_empty())
        {
            let (name, sources) = directive.split_once(' ').expect("directive and sources");
            if name == "sandbox" {
                assert_eq!(sources, "allow-scripts", "{ISOLATED_HTML_CSP}");
                continue;
            }
            directives += 1;
            for source in sources.split_whitespace() {
                assert!(
                    matches!(
                        source,
                        "http://127.0.0.1:*"
                            | "'unsafe-inline'"
                            | "'unsafe-eval'"
                            | "'none'"
                            | "data:"
                            | "blob:"
                    ),
                    "{name} admits {source}, which is not the loopback route or an inline form: \
                     {ISOLATED_HTML_CSP}"
                );
            }
        }
        assert!(directives >= 8, "the policy lost directives: {ISOLATED_HTML_CSP}");
    }

    /// The isolated preview route serves its own artifact and its own relative
    /// assets, and nothing else in the workspace.
    ///
    /// These are raw requests straight at the route the page owns. They never
    /// pass through a renderer, so no policy string and no page script can be
    /// the reason they pass: this is the filesystem capability boundary, and it
    /// is the boundary a renderer is confined to rather than a substitute for
    /// one. The refused shapes are the ones a page can be talked into — a
    /// sibling, a private config, and the plain and percent-encoded traversals
    /// that resolve to the same files.
    #[tokio::test]
    async fn an_isolated_preview_route_serves_its_own_assets_and_nothing_else() {
        let fixture = PreviewFixture::new();
        let (routes, route) = fixture.register_isolated_preview();
        let (address, server) = serve_routes(routes).await;

        for allowed in ["page.html", "assets/app.js", "assets/app.css"] {
            let response = get_route(address, &format!("/{route}/{allowed}")).await;
            assert!(
                response.starts_with("HTTP/1.1 200 OK"),
                "an isolated preview must still load its own relative asset {allowed}: {response}"
            );
        }
        for denied in [
            "secret.txt",
            "config/private.json",
            "%2e%2e/secret.txt",
            "%2e%2e/config/private.json",
            "..%2fsecret.txt",
            "assets%2f..%2f..%2fsecret.txt",
        ] {
            let attempt = format!("/{route}/{denied}");
            let response = get_route(address, &attempt).await;
            assert!(
                response.starts_with("HTTP/1.1 404"),
                "an isolated preview must refuse workspace content {attempt}: {response}"
            );
            assert!(
                !response.contains("workspace-root-secret-contents")
                    && !response.contains("private"),
                "an isolated preview leaked workspace bytes for {attempt}: {response}"
            );
        }
        server.abort();
    }

    /// The document is served confined; its assets are served plainly; and only
    /// the document is ever wrapped in a preview shell.
    #[tokio::test]
    async fn the_document_is_policy_confined_and_only_the_document_gets_a_preview() {
        let fixture = PreviewFixture::new();
        let (routes, route) = fixture.register_isolated_preview();
        // The frame src is percent-encoded by the resolver, so take it from
        // there rather than restating a path the test would have to guess.
        let Some(ResolvedRequest::Preview { iframe_src }) =
            resolve_request_with_preview(&format!("/{route}/page.html"), &routes, true)
        else {
            panic!("a sandboxed HTML document must resolve to a preview");
        };
        let (address, server) = serve_routes(routes).await;

        let document = get_route(address, &format!("/{route}/page.html")).await;
        assert!(
            document.contains(&format!("Content-Security-Policy: {ISOLATED_HTML_CSP}")),
            "the sandboxed document must carry the isolated policy: {document}"
        );

        // An asset in the same scope is a plain asset. It is reachable only
        // from inside the confined document, so repeating the policy per asset
        // would add a way to get it wrong rather than a layer of defense.
        let asset = get_route(address, &format!("/{route}/assets/app.js")).await;
        assert!(asset.starts_with("HTTP/1.1 200 OK"), "{asset}");
        assert!(
            !asset.contains("Content-Security-Policy:"),
            "an asset needs no policy of its own: {asset}"
        );

        // A preview wrapper around an asset would be a document carrying the
        // isolated policy for no reason, so the preview form is refused.
        let preview_asset = get_route(address, &format!("/{route}/assets/app.js?__cd_preview=1")).await;
        assert!(
            preview_asset.starts_with("HTTP/1.1 404"),
            "only an HTML document may be previewed: {preview_asset}"
        );

        // And the preview form of the document is exactly the generated shell,
        // which ties what is checked above to what is actually served.
        let shell = get_route(address, &format!("/{route}/page.html?__cd_preview=1")).await;
        assert_eq!(
            shell,
            preview_shell_response(&iframe_src),
            "the served preview must be exactly the generated shell"
        );
        server.abort();
    }

    /// A route is a capability for one directory, not a handle on the server.
    ///
    /// Two artifacts in sibling directories is the shape where a scope that
    /// leaked sideways would hand one artifact the other's files, so it is
    /// probed both ways: each route reaches its own page and none of the
    /// other's, and closing one leaves the other standing.
    #[tokio::test]
    async fn a_route_reaches_its_own_scope_and_no_other() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("workspace");
        let state = LocalContentState::default();
        let mut ids = Vec::new();
        for name in ["first", "second"] {
            let dir = workspace.join(name);
            fs::create_dir_all(&dir).expect("mkdir");
            fs::write(dir.join("page.html"), format!("{name} page")).expect("write page");
            fs::write(dir.join("private.txt"), format!("{name} private")).expect("write private");
            // Minted exactly as the isolated-preview lane mints it.
            ids.push(state.insert_isolated_preview(dir.canonicalize().expect("canonicalize")));
        }
        let (address, server) = serve_routes(state.routes()).await;

        for (index, own) in ids.iter().enumerate() {
            let other = &ids[1 - index];
            let mine = get_route(address, &format!("/{own}/page.html")).await;
            assert!(mine.contains("page"), "a route must serve its own artifact: {mine}");
            for attempt in [
                format!("/{own}/{other}/private.txt"),
                format!("/{own}/../{other}/private.txt"),
                format!("/{own}/%2e%2e/{other}/private.txt"),
                format!("/{own}/{other}/page.html"),
            ] {
                let response = get_route(address, &attempt).await;
                assert!(
                    response.starts_with("HTTP/1.1 404"),
                    "{own} must not reach another route's scope via {attempt}: {response}"
                );
                assert!(
                    !response.contains("private") && !response.contains(" page"),
                    "{own} leaked the sibling scope via {attempt}: {response}"
                );
            }
        }

        // Authority is per scope, so closing one artifact does not close a
        // sibling it never shared any with.
        state.routes().lock().unwrap().routes.remove(&ids[0]);
        assert!(
            get_route(address, &format!("/{}/page.html", ids[1]))
                .await
                .starts_with("HTTP/1.1 200 OK"),
            "an unrelated route must survive another route being revoked"
        );
        assert!(
            get_route(address, &format!("/{}/page.html", ids[0]))
                .await
                .starts_with("HTTP/1.1 404"),
            "a revoked route must resolve to nothing"
        );
        server.abort();
    }

    #[test]
    fn traversal_cannot_leave_the_scope() {
        let (dir, routes, route) = scope_with(&[("page.html", "<html></html>")]);
        let outside = dir.path().parent().expect("parent").join("secret.txt");
        fs::write(&outside, "secret").expect("write");

        for attempt in [
            "../secret.txt",
            "..%2fsecret.txt",
            "%2e%2e/secret.txt",
            "%2e%2e%2fsecret.txt",
            "assets/../../secret.txt",
            "./../secret.txt",
        ] {
            assert!(
                resolve_request_with_preview(&format!("/{route}/{attempt}"), &routes, false).is_none(),
                "{attempt} escaped the scope"
            );
        }
        let _ = fs::remove_file(outside);
    }

    #[test]
    fn an_unknown_route_resolves_to_nothing() {
        let (_dir, routes, _route) = scope_with(&[("page.html", "<html></html>")]);
        assert!(resolve_request_with_preview("/not-a-route/page.html", &routes, false).is_none());
        assert!(resolve_request_with_preview("/page.html", &routes, false).is_none());
        assert!(resolve_request_with_preview("/", &routes, false).is_none());
    }

    #[test]
    fn a_revoked_route_stops_resolving() {
        let (_dir, routes, route) = scope_with(&[("page.html", "<html></html>")]);
        assert!(resolve_request_with_preview(&format!("/{route}/page.html"), &routes, false).is_some());
        routes.lock().unwrap().routes.clear();
        assert!(resolve_request_with_preview(&format!("/{route}/page.html"), &routes, false).is_none());
    }

    #[test]
    fn a_directory_is_not_a_file() {
        let (_dir, routes, route) = scope_with(&[("assets/app.js", "export {}")]);
        assert!(resolve_request_with_preview(&format!("/{route}/assets"), &routes, false).is_none());
    }

    #[test]
    fn route_ids_are_unguessable_and_unique() {
        let first = new_route_id();
        let second = new_route_id();
        assert_ne!(first, second);
        assert_eq!(first.len(), 32);
        assert!(first.chars().all(|ch| ch.is_ascii_hexdigit()));
    }

    #[test]
    fn the_scope_cap_evicts_rather_than_growing() {
        let state = LocalContentState::default();
        let dir = tempfile::tempdir().expect("tempdir");
        for index in 0..(MAX_SCOPES + 4) {
            let child = dir.path().join(format!("scope{index}"));
            fs::create_dir_all(&child).expect("mkdir");
            state.insert(child.canonicalize().expect("canonicalize"));
        }
        assert_eq!(state.scope_count(), MAX_SCOPES);
    }

    #[test]
    fn revoking_clears_every_scope() {
        let state = LocalContentState::default();
        let dir = tempfile::tempdir().expect("tempdir");
        state.insert(dir.path().canonicalize().expect("canonicalize"));
        assert_eq!(state.scope_count(), 1);
        state.revoke_all();
        assert_eq!(state.scope_count(), 0);
    }


    #[test]
    fn the_served_url_is_ordinary_web_and_file_urls_still_are_not() {
        // The whole design rests on this: what the browser receives passes the
        // existing boundary unchanged, and the thing it replaces still does not.
        let served: tauri::Url = "http://127.0.0.1:54321/deadbeef/page.html".parse().expect("parse");
        assert!(crate::browser_pane::trust::url_shape_allowed(&served));
        for refused in [
            "file:///E:/project/page.html",
            "file://localhost/E:/project/page.html",
        ] {
            let url: tauri::Url = refused.parse().expect("parse");
            assert!(!crate::browser_pane::trust::url_shape_allowed(&url), "{refused}");
        }
    }

    #[test]
    fn nothing_here_can_write() {
        // A tripwire, not a proof: this lane serves files and must never gain a
        // write path. The needles are assembled from parts so this list does not
        // count itself — the same trap the background-lane suppression test
        // documents.
        let source = include_str!("local_content.rs");
        // Everything before the *first* `#[cfg(test)]`, not before a named
        // module: a marker tied to one module would quietly start protecting
        // the wrong span the moment a test-only block was added above it.
        let module = source
            .split("\n#[cfg(test)]\n")
            .next()
            .unwrap_or_default();
        for forbidden in [
            concat!("fs::", "write"),
            concat!("fs::", "create"),
            concat!("fs::", "remove"),
            concat!("Open", "Options"),
            concat!("File::", "create"),
        ] {
            assert_eq!(
                module.matches(forbidden).count(),
                0,
                "{forbidden} appears outside the tests"
            );
        }
        // And the one read path is the only filesystem call that reaches content.
        assert_eq!(module.matches(concat!("std::fs::", "read")).count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn a_junction_out_of_the_scope_is_refused() {
        // Canonicalization happens before the containment test, so a link whose
        // every path segment looks ordinary still fails.
        let (dir, routes, route) = scope_with(&[("page.html", "<html></html>")]);
        let outside = dir.path().parent().expect("parent").join("cd-outside-scope");
        let _ = fs::create_dir_all(&outside);
        fs::write(outside.join("secret.txt"), "secret").expect("write");
        let link = dir.path().join("link");
        let mut command = std::process::Command::new("cmd");
        crate::windows_spawn::mark_no_window(&mut command);
        let made = command
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .output();
        if made.map(|out| out.status.success()).unwrap_or(false) {
            assert!(resolve_request_with_preview(&format!("/{route}/link/secret.txt"), &routes, false).is_none());
        }
        let _ = fs::remove_dir_all(outside);
    }
}

/// The renderer half of the preview isolation, run against a real WebView2.
///
/// This is the part the deterministic tests in this module cannot reach: every
/// other test here proves what the *server* is willing to hand over, which is
/// the boundary a renderer is confined to. Whether the renderer actually
/// honors the sandbox and the policy is a property of WebView2, and has to be
/// checked in a WebView2.
///
/// It is `#[ignore]`d because it creates a real WebView2 — a browser engine
/// launched by the test suite is exactly what this repository stopped owning in
/// 39abb9bc, so it must never happen during an ordinary `cargo test`. WebView2
/// itself is the OS runtime the app already ships against, not a Chromium this
/// project downloads and launches.
///
///     cargo test --lib -- --ignored live_webview2_enforces_the_preview_sandbox
#[cfg(all(test, windows))]
#[path = "local_content/webview2_check.rs"]
mod webview2_check;
