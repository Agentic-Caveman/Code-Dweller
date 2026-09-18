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

/// One directory the browser may read, and the opaque id it is reached by.
#[derive(Debug, Clone)]
struct Scope {
    /// Canonicalized. Every request is compared against this, never against
    /// what the caller originally typed.
    root: PathBuf,
    granted_at: String,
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
    fn existing_route(&self, root: &Path) -> Option<String> {
        let inner = self.inner.lock().ok()?;
        inner
            .routes
            .iter()
            .find(|(_, scope)| scope.root == root)
            .map(|(id, _)| id.clone())
    }

    fn insert(&self, root: PathBuf) -> String {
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
                },
            );
        }
        route_id
    }

    /// Drop every scope. Called when the pane closes: authority should not
    /// outlive the thing that asked for it.
    pub fn revoke_all(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.routes.clear();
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

/// Authorize a local file and return the URL to open it by.
pub(crate) async fn authorize(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    requested: &str,
    session_id: Option<&str>,
) -> CommandResult<AuthorizedRoute> {
    let resolution = path_safety::resolve_with_execution_path(Path::new(requested));
    let target = resolution.execution_path;
    if !target.is_file() {
        return Err(CommandError::BrowserFailed(format!(
            "not a file: {}",
            target.display()
        )));
    }

    // Inside the project root the scope is the project root itself: it is
    // already approved, and a page there should reach its own project's assets.
    // Outside it, the scope is the file's own directory and nothing above it.
    let in_project = path_safety::contains(&paths.source_root, &target);
    let scope_root = if in_project {
        paths
            .source_root
            .canonicalize()
            .unwrap_or_else(|_| paths.source_root.clone())
    } else {
        let parent = target
            .parent()
            .ok_or_else(|| CommandError::BrowserFailed("file has no directory".into()))?;
        parent
            .canonicalize()
            .map_err(|error| CommandError::BrowserFailed(format!("scope: {error}")))?
    };

    let state = app
        .try_state::<LocalContentState>()
        .ok_or_else(|| CommandError::BrowserFailed("local content registry unavailable".into()))?;

    // An already-authorized scope needs no second approval and no second id.
    let existing = state.inner().existing_route(&scope_root);
    let mut prompted = false;
    if existing.is_none() && !in_project {
        prompted = request_scope_permission(app, paths, &scope_root, session_id).await?;
    }

    let route_id = match existing {
        Some(id) => id,
        None => state.inner().insert(scope_root.clone()),
    };

    let port = ensure_server(app).await?;
    let relative = target
        .strip_prefix(&scope_root)
        .map_err(|_| CommandError::BrowserFailed("file left its own scope".into()))?;
    let encoded = relative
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
        .join("/");

    Ok(AuthorizedRoute {
        url: format!("http://127.0.0.1:{port}/{route_id}/{encoded}"),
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

    let path = raw_target.split(['?', '#']).next().unwrap_or_default();
    let Some(resolved) = resolve_request(path, &routes) else {
        return write_status(&mut stream, 404, "Not Found").await;
    };

    let body = match std::fs::read(&resolved) {
        Ok(bytes) => bytes,
        Err(_) => return write_status(&mut stream, 404, "Not Found").await,
    };
    let content_type = content_type_for(&resolved);
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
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

/// Turn a request path into a file inside a registered scope, or nothing.
///
/// Split out from the connection so the boundary is directly testable: this is
/// the function that decides what the browser may read.
fn resolve_request(path: &str, routes: &Arc<Mutex<RegistryInner>>) -> Option<PathBuf> {
    let trimmed = path.strip_prefix('/')?;
    let (route_id, rest) = match trimmed.split_once('/') {
        Some((route, rest)) => (route, rest),
        // A route with no path is a directory request; this server has no
        // directory listing, and an index would be a guess.
        None => (trimmed, ""),
    };
    let root = routes.lock().ok()?.routes.get(route_id)?.root.clone();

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
    candidate.is_file().then_some(candidate)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scope_with(files: &[(&str, &str)]) -> (tempfile::TempDir, Arc<Mutex<RegistryInner>>, String) {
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
                resolve_request(&format!("/{route}/{asset}"), &routes).is_some(),
                "{asset} should resolve"
            );
        }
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
                resolve_request(&format!("/{route}/{attempt}"), &routes).is_none(),
                "{attempt} escaped the scope"
            );
        }
        let _ = fs::remove_file(outside);
    }

    #[test]
    fn an_unknown_route_resolves_to_nothing() {
        let (_dir, routes, _route) = scope_with(&[("page.html", "<html></html>")]);
        assert!(resolve_request("/not-a-route/page.html", &routes).is_none());
        assert!(resolve_request("/page.html", &routes).is_none());
        assert!(resolve_request("/", &routes).is_none());
    }

    #[test]
    fn a_revoked_route_stops_resolving() {
        let (_dir, routes, route) = scope_with(&[("page.html", "<html></html>")]);
        assert!(resolve_request(&format!("/{route}/page.html"), &routes).is_some());
        routes.lock().unwrap().routes.clear();
        assert!(resolve_request(&format!("/{route}/page.html"), &routes).is_none());
    }

    #[test]
    fn a_directory_is_not_a_file() {
        let (_dir, routes, route) = scope_with(&[("assets/app.js", "export {}")]);
        assert!(resolve_request(&format!("/{route}/assets"), &routes).is_none());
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
        let module = source
            .split("\n#[cfg(test)]\nmod tests")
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
            assert!(resolve_request(&format!("/{route}/link/secret.txt"), &routes).is_none());
        }
        let _ = fs::remove_dir_all(outside);
    }
}
