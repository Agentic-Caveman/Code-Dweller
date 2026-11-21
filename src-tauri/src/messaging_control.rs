//! Backend-owned bridge identities and session routing. No model tool exposes
//! these commands; remote identity comes only from admitted platform messages.
use serde::{Deserialize, Serialize};
use crate::messaging::MessagingBridgeId;
use crate::{commands::{CommandError, CommandResult}, paths::CodeDwellerPaths, sessions};
use std::{collections::HashMap, fs, sync::{LazyLock, Mutex}};
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgePrincipal {
    pub bridge: MessagingBridgeId,
    pub chat_id: String,
    pub sender_id: String,
}

fn route_key(principal: &BridgePrincipal) -> String {
    serde_json::to_string(principal).expect("principal contains serializable strings")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperatorGrant {
    pub bridge: MessagingBridgeId,
    pub sender_id: String,
    #[serde(default)] pub approve_programs: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeRoute {
    pub principal: BridgePrincipal,
    #[serde(default)] pub root_session_id: String,
    pub session_id: String,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionBinding {
    pub bridge: MessagingBridgeId,
    pub session_id: String,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeenMessage { key: String, at: i64 }

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Records {
    #[serde(default)] operation_sequence: u64,
    #[serde(default)] operators: Vec<OperatorGrant>,
    #[serde(default)] routes: Vec<BridgeRoute>,
    #[serde(default)] seen: Vec<SeenMessage>,
    #[serde(default)] delegated_origins: Vec<BridgeRoute>,
    #[serde(default)] completed_delegations: Vec<String>,
    #[serde(default)] session_bindings: Vec<SessionBinding>,
}

#[derive(Clone)]
struct Receipt { route: BridgeRoute, at: i64 }
static RECORD_LOCK: Mutex<()> = Mutex::new(());
static RECEIPTS: LazyLock<Mutex<HashMap<String, Receipt>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn failed(message: impl Into<String>) -> CommandError { CommandError::MessagingFailed(message.into()) }
fn load(paths: &CodeDwellerPaths) -> CommandResult<Records> {
    match fs::read(paths.config.join("messaging-operators.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| failed(format!("Read bridge operators: {error}"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Records::default()),
        Err(error) => Err(failed(format!("Read bridge operators: {error}"))),
    }
}
fn save(paths: &CodeDwellerPaths, records: &Records) -> CommandResult<()> {
    crate::soul_defaults::atomic_write(&paths.config.join("messaging-operators.json"),
        &serde_json::to_vec_pretty(records).map_err(|error| failed(error.to_string()))?)
}
fn grant<'a>(records: &'a Records, principal: &BridgePrincipal) -> Option<&'a OperatorGrant> {
    records.operators.iter().find(|g| g.bridge == principal.bridge && g.sender_id == principal.sender_id)
}
fn binding_matches(records: &Records, route: &BridgeRoute) -> bool {
    records.session_bindings.iter().any(|binding| binding.bridge == route.principal.bridge
        && binding.session_id == route.root_session_id && binding.revision == route.revision)
}

pub(crate) fn session_bindings(paths: &CodeDwellerPaths) -> CommandResult<Vec<SessionBinding>> {
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    Ok(load(paths)?.session_bindings)
}

pub(crate) fn bind_session(paths: &CodeDwellerPaths, bridge: MessagingBridgeId, session_id: &str) -> CommandResult<Vec<SessionBinding>> {
    if !sessions::session_exists(paths, session_id) { return Err(failed("Session not found; bridge tag was not moved")); }
    if sessions::read_agent_run(paths, session_id)?.is_some() { return Err(failed("Connect the bridge to a main conversation, not a worker run")); }
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    let mut records = load(paths)?;
    if records.session_bindings.iter().any(|binding| binding.bridge == bridge && binding.session_id == session_id) {
        return Ok(records.session_bindings);
    }
    records.operation_sequence += 1;
    let revision = records.operation_sequence;
    records.session_bindings.retain(|binding| binding.bridge != bridge);
    records.session_bindings.push(SessionBinding { bridge, session_id: session_id.into(), revision });
    for route in records.routes.iter_mut().filter(|route| route.principal.bridge == bridge) {
        route.session_id = session_id.into();
        route.root_session_id = session_id.into();
        route.revision = revision;
    }
    save(paths, &records)?;
    Ok(records.session_bindings)
}

/// Unlink exactly one bridge's conversation, without touching the bridge
/// account, credentials, allowlists, or other bridges' session bindings.
/// Requiring the session ID prevents an old UI from detaching a bridge that
/// has since been moved to a different conversation.
pub(crate) fn unbind_session(paths: &CodeDwellerPaths, bridge: MessagingBridgeId, session_id: &str) -> CommandResult<Vec<SessionBinding>> {
    if session_id.trim().is_empty() { return Err(failed("A session ID is required to disconnect the bridge tag")); }
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    let mut records = load(paths)?;
    match records.session_bindings.iter().find(|binding| binding.bridge == bridge) {
        None => return Ok(records.session_bindings), // already disconnected
        Some(binding) if binding.session_id != session_id => {
            return Err(failed("The bridge is now connected to a different session; refresh before disconnecting"));
        }
        Some(_) => {}
    }
    records.session_bindings.retain(|binding| binding.bridge != bridge);
    // Existing routes and ingress receipts are denied by binding_matches.
    // A later rebind gets a fresh revision so none of them regain access.
    records.operation_sequence += 1;
    save(paths, &records)?;
    Ok(records.session_bindings)
}

/// Desktop-only: never exposed as a model tool or accepted from remote text.
#[tauri::command]
pub fn messaging_bind_session(app: AppHandle, paths: State<'_, CodeDwellerPaths>, bridge: MessagingBridgeId, session_id: String) -> CommandResult<Vec<SessionBinding>> {
    let bindings = bind_session(paths.inner(), bridge, &session_id)?;
    let _ = app.emit(crate::messaging::MESSAGING_UPDATED_EVENT, ());
    Ok(bindings)
}

/// Session routing only. In particular, do not invoke messaging_disconnect_bridge:
/// that operation logs out the account and removes its stored credentials.
#[tauri::command]
pub fn messaging_unbind_session(app: AppHandle, paths: State<'_, CodeDwellerPaths>, bridge: MessagingBridgeId, session_id: String) -> CommandResult<Vec<SessionBinding>> {
    let bindings = unbind_session(paths.inner(), bridge, &session_id)?;
    let _ = app.emit(crate::messaging::MESSAGING_UPDATED_EVENT, ());
    Ok(bindings)
}

pub(crate) fn run_descends_from(paths: &CodeDwellerPaths, session: &str, ancestor: &str) -> bool {
    let mut current = session.to_string();
    let mut visited = Vec::new();
    for _ in 0..64 {
        if current == ancestor { return true; }
        if visited.contains(&current) { return false; }
        visited.push(current.clone());
        let Ok(Some(run)) = sessions::read_agent_run(paths, &current) else { return false; };
        current = run.parent_session_id;
    }
    false
}

fn may_access_with_ancestry(paths: &CodeDwellerPaths, records: &Records, route: &BridgeRoute, session: &str) -> bool {
    binding_matches(records, route)
        && run_descends_from(paths, session, &route.root_session_id)
}

pub(crate) fn operator_grants(paths: &CodeDwellerPaths) -> CommandResult<Vec<OperatorGrant>> {
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    Ok(load(paths)?.operators)
}

/// Desktop-only grant configuration; never registered as a model tool or
/// accepted as a bridge slash command. Sender admission remains independent.
#[tauri::command]
pub fn messaging_set_operator(paths: State<'_, CodeDwellerPaths>, request: OperatorGrant, enabled: bool) -> CommandResult<Vec<OperatorGrant>> {
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    let mut records = load(paths.inner())?;
    if request.sender_id.is_empty() || !request.sender_id.bytes().all(|c| c.is_ascii_digit()) {
        return Err(failed("Use the human sender's numeric ID (WhatsApp: digits including country code)."));
    }
    records.operators.retain(|g| g.bridge != request.bridge || g.sender_id != request.sender_id);
    if enabled { records.operators.push(request); }
    save(paths.inner(), &records)?;
    Ok(records.operators)
}

/// Called only by authenticated platform ingress, never by test/manual receive
/// IPC. The receipt pins the selected route before the renderer queues a turn.
pub(crate) fn admit(paths: &CodeDwellerPaths, principal: BridgePrincipal, message_id: Option<&str>) -> CommandResult<Option<(String, BridgeRoute)>> {
    crate::messaging::require_admitted_sender(paths, principal.bridge, &principal.sender_id)?;
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    let mut records = load(paths)?;
    let at = chrono::Utc::now().timestamp();
    records.seen.retain(|seen| at - seen.at < 86_400);
    let message_key = message_id.map(|id| format!("{}:{id}", route_key(&principal)));
    if message_key.as_ref().is_some_and(|key| records.seen.iter().any(|seen| &seen.key == key)) { return Ok(None); }
    let binding = records.session_bindings.iter().find(|binding| binding.bridge == principal.bridge)
        .ok_or_else(|| failed(format!("No session connected. In Code Dweller, open the conversation you want and use /{}.", principal.bridge.as_str())))?;
    if !sessions::session_exists(paths, &binding.session_id) {
        return Err(failed(format!("The connected session no longer exists. Use /{} in another Code Dweller session.", principal.bridge.as_str())));
    }
    let route = BridgeRoute { principal, root_session_id: binding.session_id.clone(), session_id: binding.session_id.clone(), revision: binding.revision };
    records.routes.retain(|r| r.principal != route.principal);
    records.routes.push(route.clone());
    // Receipts retain this binding revision even if the desktop later moves the tag.
    if let Some(key) = message_key { records.seen.push(SeenMessage { key, at }); }
    save(paths, &records)?;
    let token = uuid::Uuid::new_v4().to_string();
    let mut receipts = RECEIPTS.lock().map_err(|_| failed("Bridge receipt lock unavailable"))?;
    receipts.retain(|_, receipt| at - receipt.at < 86_400);
    receipts.insert(token.clone(), Receipt { route: route.clone(), at });
    Ok(Some((token, route)))
}

pub(crate) fn verified_route(paths: &CodeDwellerPaths, receipt: &str) -> CommandResult<BridgeRoute> {
    let route = RECEIPTS.lock().map_err(|_| failed("Bridge receipt lock unavailable"))?
        .get(receipt).filter(|r| chrono::Utc::now().timestamp() - r.at < 86_400)
        .map(|r| r.route.clone()).ok_or_else(|| failed("Unknown or expired platform receipt"))?;
    crate::messaging::require_admitted_sender(paths, route.principal.bridge, &route.principal.sender_id)?;
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    if !may_access_with_ancestry(paths, &load(paths)?, &route, &route.session_id) { return Err(failed("The bridge tag moved or access to this session was revoked")); }
    if !sessions::session_exists(paths, &route.session_id) { return Err(failed("Connected session no longer exists. Reconnect the bridge from Code Dweller.")); }
    Ok(route)
}

#[tauri::command]
pub fn messaging_validate_ingress(paths: State<'_, CodeDwellerPaths>, receipt: String) -> CommandResult<BridgeRoute> {
    verified_route(paths.inner(), &receipt)
}

/// A fixed, non-sensitive failure notice can reach an admitted sender even
/// after the selected session was deleted or its operator grant was revoked.
#[tauri::command]
pub fn messaging_report_ingress_error(app: AppHandle, paths: State<'_, CodeDwellerPaths>, receipt: String) -> CommandResult<()> {
    let origin = RECEIPTS.lock().map_err(|_| failed("Bridge receipt lock unavailable"))?.get(&receipt)
        .filter(|r| chrono::Utc::now().timestamp() - r.at < 86_400).map(|r| r.route.clone())
        .ok_or_else(|| failed("Unknown/expired platform receipt"))?;
    crate::messaging::require_admitted_sender(paths.inner(), origin.principal.bridge, &origin.principal.sender_id)?;
    crate::messaging::send_bridge_text(&app, paths.inner(), origin.principal.bridge, &origin.principal.chat_id,
        "Code Dweller could not finish handling or confirming this message. Check /status or /requests before repeating a control command. If the bridge tag moved, send your message again to the newly connected session.",
        &format!("ingress-error:{receipt}"))
}

/// Persistent destinations keep notifications working after a restart or desktop turn.
pub(crate) fn bound_routes(paths: &CodeDwellerPaths) -> CommandResult<Vec<BridgeRoute>> {
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    let records = load(paths)?;
    Ok(records.routes.iter().filter(|route| binding_matches(&records, route)).cloned().collect())
}

pub(crate) fn verify_origin(paths: &CodeDwellerPaths, route: &BridgeRoute) -> CommandResult<()> {
    crate::messaging::require_admitted_sender(paths, route.principal.bridge, &route.principal.sender_id)?;
    if !sessions::session_exists(paths, &route.root_session_id) { return Err(failed("Connected session no longer exists")); }
    if !can_access_session(paths, route, &route.session_id)? { return Err(failed("Session access revoked")); }
    Ok(())
}

pub(crate) fn register_delegation(paths: &CodeDwellerPaths, receipt: &str, run_id: &str) -> CommandResult<()> {
    let parent = verified_route(paths, receipt)?;
    let mut origin = parent.clone();
    origin.session_id = run_id.into();
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    let mut records = load(paths)?;
    records.delegated_origins.retain(|r| r.principal != origin.principal || r.session_id != origin.session_id);
    records.delegated_origins.push(origin);
    save(paths, &records)
}

pub(crate) fn delegated_origins(paths: &CodeDwellerPaths) -> CommandResult<Vec<BridgeRoute>> {
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    let records = load(paths)?;
    Ok(records.delegated_origins.into_iter().filter(|r| !records.completed_delegations.contains(&format!("{}:{}:{}", route_key(&r.principal), r.session_id, r.revision))).collect())
}

pub(crate) fn retire_delegation(paths: &CodeDwellerPaths, origin: &BridgeRoute) -> CommandResult<()> {
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    let mut records = load(paths)?;
    let key = format!("{}:{}:{}", route_key(&origin.principal), origin.session_id, origin.revision);
    if !records.completed_delegations.contains(&key) { records.completed_delegations.push(key); }
    save(paths, &records)
}

pub(crate) fn worker_input(app: &AppHandle, paths: &CodeDwellerPaths, receipt: &str, text: &str, stop: bool) -> CommandResult<String> {
    let route = verified_route(paths, receipt)?;
    let run_id = route.session_id.clone();
    if sessions::read_agent_run(paths, &run_id)?.is_none() { return Err(failed("Selected session is not a delegated run")); }
    let app = app.clone();
    let paths = paths.clone();
    let text = text.to_string();
    let message_id = receipt.to_string();
    let label = if stop { "Stop requested" } else { "Human follow-up queued" };
    let reply = format!("{label} for [{run_id}]. Worker follow-ups use the existing durable worker inbox, not a second main-chat runtime.");
    tauri::async_runtime::spawn(async move {
        let result = async {
            verify_origin(&paths, &route)?;
            if stop { crate::agent_runs::stop_run(&app, &run_id).await?; }
            if !text.is_empty() {
                crate::agent_runs::message_run(&app, &run_id, &text, false,
                    crate::session_inbox::InputKind::Human, None, Some(&message_id), None, None).await?;
            }
            register_delegation(&paths, &message_id, &run_id)?;
            Ok::<_, CommandError>(())
        }.await;
        let response = match result { Ok(()) => format!("Worker [{run_id}] control applied. Use /status {run_id} or /requests for current state."),
            Err(error) => format!("Worker [{run_id}] control may be incomplete: {error:?}. Check /status before retrying.") };
        let _ = crate::messaging_delivery::enqueue(&paths, route, format!("worker-control:{message_id}"), response, None, None);
    });
    Ok(reply)
}

fn session_label(paths: &CodeDwellerPaths, session_id: &str) -> String {
    let data = sessions::session_path(paths, session_id).ok().and_then(|path| sessions::read_session_file(&path).ok())
        .and_then(|data| serde_json::to_value(data).ok());
    let title = data.as_ref().and_then(|data| data.get("title")).and_then(|v| v.as_str())
        .map(str::to_string).unwrap_or_else(|| sessions::session_display_name(paths, session_id));
    let workspace = data.as_ref().and_then(|data| data.get("workspaceRoot")).and_then(|v| v.as_str()).map(str::to_string);
    format!("{title} [{session_id}]\nWorkspace: {}", workspace.as_deref().unwrap_or("Just Chatting / no project selected"))
}

pub(crate) fn can_approve_programs(paths: &CodeDwellerPaths, route: &BridgeRoute) -> CommandResult<bool> {
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    Ok(grant(&load(paths)?, &route.principal).is_some_and(|g| g.approve_programs))
}

pub(crate) fn can_access_session(paths: &CodeDwellerPaths, route: &BridgeRoute, session: &str) -> CommandResult<bool> {
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    Ok(may_access_with_ancestry(paths, &load(paths)?, route, session))
}

pub(crate) fn handle_command(app: &AppHandle, paths: &CodeDwellerPaths, receipt: &str, text: &str) -> CommandResult<Option<String>> {
    let mut args = text.split_whitespace();
    let command = args.next().unwrap_or("").to_ascii_lowercase();
    let reply = match command.as_str() {
        "/interrupt" | "/steer" => {
            let route = verified_route(paths, receipt)?;
            if sessions::read_agent_run(paths, &route.session_id)?.is_none() { return Ok(None); }
            let note = args.collect::<Vec<_>>().join(" ");
            if command == "/steer" && note.is_empty() { return Err(failed("Usage: /steer <guidance>")); }
            worker_input(app, paths, receipt, &note, command == "/interrupt")?
        }
        "/sessions" | "/session" | "/new" | "/discord" | "/telegram" | "/whatsapp" => {
            let route = verified_route(paths, receipt)?;
            format!("{}\nOne session is connected to this bridge. To move its tag, use /{} in the desired Code Dweller desktop session.", session_label(paths, &route.session_id), route.principal.bridge.as_str())
        }
        "/status" => {
            let route = verified_route(paths, receipt)?;
            let session = args.next().unwrap_or(&route.session_id);
            let allowed = {
                let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
                may_access_with_ancestry(paths, &load(paths)?, &route, session)
            };
            if !allowed { return Err(failed("Run/session is outside your access grant")); }
            let run = sessions::read_agent_run(paths, session)?;
            let mut target = route.clone(); target.session_id = session.into();
            let attention = crate::messaging_decisions::attention(app, paths, &target)?;
            let state = if !attention.is_empty() {
                format!("State: waiting for {} decision(s). Use /requests for review and references.", attention.len())
            } else if let Some(run) = run { format!("State: {}\n{}", run.status.as_str(), run.objective) }
            else if crate::inference::has_active_foreground_request(app.state::<crate::inference::InferenceState>().inner(), session) {
                "State: running. /interrupt and /steer are available.".into()
            } else { "State: idle. Send a message to this selected session.".into() };
            format!("{}\n{state}", session_label(paths, session))
        }
        "/help" => "Messaging controls:\n/status\n/requests\n/approve <reference>\n/deny <reference> [reason]\n/dismiss <reference>\n/plan <reference>\n/accept-plan <reference>\n/request-changes <reference> <note>\n/cancel-plan <reference>\n/interrupt [replacement text]\n/steer <text>\n\nMove the connection with /discord, /telegram or /whatsapp in the Code Dweller desktop session you want. Program approval needs a separate desktop grant. Groups and remote software installation are not supported.".into(),
        "/ask" | "/autonomous" | "/fafo" => "Permission mode changes are desktop-only. A messaging allowlist is not administrative authority.".into(),
        "/requests" | "/plan" | "/allow" | "/allow-session" | "/deny" | "/approve" | "/dismiss" | "/accept-plan" | "/request-changes" | "/cancel-plan" => {
            return crate::messaging_decisions::handle_command(app, paths, receipt, text).map(Some);
        }
        _ => { let _ = app; return Ok(None); }
    };
    Ok(Some(reply))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bridge_tags_persist_move_and_revoke_old_receipts() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(temp.path().join("data"), "fixture".into(), temp.path().join("source"));
        paths.ensure_directories().unwrap();
        crate::messaging::seed_bridge_sender_for_test(&paths, "123", true);
        sessions::ensure_session(&paths, "sess-a", "Project A").unwrap();
        sessions::ensure_session(&paths, "sess-b", "Project B").unwrap();
        let principal = BridgePrincipal { bridge: MessagingBridgeId::Telegram, chat_id: "123".into(), sender_id: "123".into() };
        assert!(admit(&paths, principal.clone(), Some("before-tag")).is_err());
        bind_session(&paths, MessagingBridgeId::Telegram, "sess-a").unwrap();
        let (receipt, route) = admit(&paths, principal.clone(), Some("one")).unwrap().unwrap();
        assert_eq!(route.session_id, "sess-a");
        assert_eq!(session_bindings(&paths).unwrap()[0].session_id, "sess-a");
        assert!(verify_origin(&paths, &route).is_ok());
        assert!(verified_route(&paths, "forged-receipt").is_err());
        let child = sessions::create_legacy_run_session_fixture(&paths, "sess-a", "GENERALIST", "child").unwrap();
        let child_id = serde_json::to_value(child).unwrap()["sessionId"].as_str().unwrap().to_string();
        assert!(can_access_session(&paths, &route, &child_id).unwrap());
        assert!(!can_access_session(&paths, &route, "sess-b").unwrap());
        bind_session(&paths, MessagingBridgeId::Telegram, "sess-a").unwrap();
        assert!(verified_route(&paths, &receipt).is_ok());
        bind_session(&paths, MessagingBridgeId::Telegram, "sess-b").unwrap();
        assert!(verified_route(&paths, &receipt).is_err());
        assert!(verify_origin(&paths, &route).is_err());
        assert!(!can_access_session(&paths, &route, &child_id).unwrap());
        assert_eq!(bound_routes(&paths).unwrap()[0].session_id, "sess-b");
        let (_, moved) = admit(&paths, principal.clone(), Some("two")).unwrap().unwrap();
        assert_eq!(moved.session_id, "sess-b");
        assert!(admit(&paths, principal.clone(), Some("two")).unwrap().is_none());
        assert!(!can_access_session(&paths, &moved, "sess-a").unwrap());
        assert!(bind_session(&paths, MessagingBridgeId::Telegram, "missing").is_err());
        assert_eq!(session_bindings(&paths).unwrap()[0].session_id, "sess-b");
        bind_session(&paths, MessagingBridgeId::Discord, "sess-a").unwrap();
        assert_eq!(session_bindings(&paths).unwrap().len(), 2);
        bind_session(&paths, MessagingBridgeId::Telegram, "sess-a").unwrap();
        assert!(verified_route(&paths, &receipt).is_err());
        crate::messaging::seed_bridge_sender_for_test(&paths, "123", false);
        assert!(verify_origin(&paths, &moved).is_err());
    }
    #[test]
    fn unlink_only_selected_session_revokes_ingress_and_replies_without_clearing_other_bridges_or_operator_grants() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(temp.path().join("data"), "fixture".into(), temp.path().join("source"));
        paths.ensure_directories().unwrap();
        crate::messaging::seed_bridge_sender_for_test(&paths, "123", true);
        let account_config = paths.config.join("messaging-bridges.json");
        let account_config_before = fs::read(&account_config).unwrap();
        sessions::ensure_session(&paths, "sess-a", "Project A").unwrap();
        sessions::ensure_session(&paths, "sess-b", "Project B").unwrap();
        bind_session(&paths, MessagingBridgeId::Telegram, "sess-a").unwrap();
        bind_session(&paths, MessagingBridgeId::Discord, "sess-b").unwrap();
        {
            let _lock = RECORD_LOCK.lock().unwrap();
            let mut records = load(&paths).unwrap();
            records.operators.push(OperatorGrant {
                bridge: MessagingBridgeId::Telegram, sender_id: "123".into(), approve_programs: true,
            });
            save(&paths, &records).unwrap();
        }
        let principal = BridgePrincipal {
            bridge: MessagingBridgeId::Telegram, chat_id: "chat".into(), sender_id: "123".into(),
        };
        let (receipt, route) = admit(&paths, principal.clone(), Some("before-unlink")).unwrap().unwrap();
        assert_eq!(bound_routes(&paths).unwrap().len(), 1);
        // A stale UI cannot disconnect a tag moved to a new conversation.
        assert!(unbind_session(&paths, MessagingBridgeId::Telegram, "sess-b").is_err());
        assert!(verified_route(&paths, &receipt).is_ok());
        let bindings = unbind_session(&paths, MessagingBridgeId::Telegram, "sess-a").unwrap();
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].bridge, MessagingBridgeId::Discord);
        assert_eq!(bindings[0].session_id, "sess-b");
        assert!(bound_routes(&paths).unwrap().is_empty());
        assert!(verified_route(&paths, &receipt).is_err());
        assert!(verify_origin(&paths, &route).is_err());
        assert!(!can_access_session(&paths, &route, "sess-a").unwrap());
        assert!(admit(&paths, principal.clone(), Some("after-unlink")).is_err());
        // A session-only unbind must not write to the account configuration,
        // including its authentication state or sender allowlists.
        assert_eq!(fs::read(&account_config).unwrap(), account_config_before);
        assert_eq!(operator_grants(&paths).unwrap().len(), 1);
        assert!(operator_grants(&paths).unwrap()[0].approve_programs);
        // Idempotent retry has no effect on any other bridge.
        assert_eq!(unbind_session(&paths, MessagingBridgeId::Telegram, "sess-a").unwrap().len(), 1);
        // Reconnecting to the same session must never resurrect old receipts.
        bind_session(&paths, MessagingBridgeId::Telegram, "sess-a").unwrap();
        assert!(verified_route(&paths, &receipt).is_err());
        let (_, new_route) = admit(&paths, principal, Some("after-rebind")).unwrap().unwrap();
        assert_ne!(route.revision, new_route.revision);
        assert_eq!(new_route.session_id, "sess-a");
    }
    #[test]
    fn different_senders_cannot_share_a_route() {
        let mut a = BridgePrincipal { bridge: MessagingBridgeId::Whatsapp, chat_id: "chat".into(), sender_id: "alice".into() };
        let key = route_key(&a);
        a.sender_id = "bob".into();
        assert_ne!(key, route_key(&a));
    }
    #[test]
    fn principal_boundaries_cannot_collide() {
        let a = BridgePrincipal { bridge: MessagingBridgeId::Discord, chat_id: "a:b".into(), sender_id: "c".into() };
        let b = BridgePrincipal { bridge: MessagingBridgeId::Discord, chat_id: "a".into(), sender_id: "b:c".into() };
        assert_ne!(route_key(&a), route_key(&b));
    }
    #[test]
    fn legacy_operator_session_grants_do_not_authorize_any_session() {
        let records: Records = serde_json::from_str(r#"{"operators":[{"bridge":"telegram","senderId":"10","allSessions":true,"sessionIds":["desktop"],"approvePrograms":true}]}"#).unwrap();
        let route = BridgeRoute { principal: BridgePrincipal { bridge: MessagingBridgeId::Telegram, chat_id: "10".into(), sender_id: "10".into() }, root_session_id: "desktop".into(), session_id: "desktop".into(), revision: 1 };
        assert!(!binding_matches(&records, &route));
        assert!(grant(&records, &route.principal).unwrap().approve_programs);
    }
}
