//! Backend-owned bridge identities and session routing. No model tool exposes
//! these commands; remote identity comes only from admitted platform messages.
use serde::{Deserialize, Serialize};
use crate::messaging::MessagingBridgeId;
use crate::{commands::{CommandError, CommandResult}, paths::CodeDwellerPaths, sessions};
use std::{collections::HashMap, fs, sync::{LazyLock, Mutex}};
use tauri::{AppHandle, Manager, State};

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
    #[serde(default)] pub session_ids: Vec<String>,
    #[serde(default)] pub all_sessions: bool,
    #[serde(default)] pub approve_programs: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeRoute {
    pub principal: BridgePrincipal,
    pub private_session_id: String,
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
    #[serde(default)] owned_sessions: Vec<(BridgePrincipal, String)>,
}

#[derive(Clone)]
struct Receipt { route: BridgeRoute, at: i64, watching: bool, reply_scopes: Vec<String> }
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
fn may_access(records: &Records, route: &BridgeRoute, session: &str) -> bool {
    records.routes.iter().any(|r| r.principal == route.principal && r.private_session_id == session)
        || grant(records, &route.principal)
        .is_some_and(|g| g.all_sessions || g.session_ids.iter().any(|id| id == session))
        || records.owned_sessions.iter().any(|(principal, id)| principal == &route.principal && id == session)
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
    let mut current = session.to_string();
    let mut visited = Vec::new();
    for _ in 0..64 {
        if may_access(records, route, &current) { return true; }
        if visited.contains(&current) { return false; }
        visited.push(current.clone());
        let Ok(Some(run)) = sessions::read_agent_run(paths, &current) else { return false; };
        current = run.parent_session_id;
    }
    false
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
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    let mut records = load(paths)?;
    let at = chrono::Utc::now().timestamp();
    records.seen.retain(|seen| at - seen.at < 86_400);
    let message_key = message_id.map(|id| format!("{}:{id}", route_key(&principal)));
    if message_key.as_ref().is_some_and(|key| records.seen.iter().any(|seen| &seen.key == key)) { return Ok(None); }
    let route = match records.routes.iter().find(|r| r.principal == principal) {
        Some(route) => route.clone(),
        None => {
            let session_id = format!("sess-bridge-{}", uuid::Uuid::new_v4());
            sessions::ensure_session(paths, &session_id, &format!("{} · {}", principal.bridge.label(), principal.sender_id))?;
            let route = BridgeRoute { principal, private_session_id: session_id.clone(), session_id, revision: 1 };
            records.routes.push(route.clone());
            records.owned_sessions.push((route.principal.clone(), route.private_session_id.clone()));
            route
        }
    };
    // Route recovery is an explicit command; never redirect submitted work.
    if let Some(key) = message_key { records.seen.push(SeenMessage { key, at }); }
    save(paths, &records)?;
    let token = uuid::Uuid::new_v4().to_string();
    let mut receipts = RECEIPTS.lock().map_err(|_| failed("Bridge receipt lock unavailable"))?;
    receipts.retain(|_, receipt| at - receipt.at < 86_400);
    receipts.insert(token.clone(), Receipt { route: route.clone(), at, watching: false, reply_scopes: Vec::new() });
    Ok(Some((token, route)))
}

pub(crate) fn verified_route(paths: &CodeDwellerPaths, receipt: &str) -> CommandResult<BridgeRoute> {
    let route = RECEIPTS.lock().map_err(|_| failed("Bridge receipt lock unavailable"))?
        .get(receipt).filter(|r| chrono::Utc::now().timestamp() - r.at < 86_400)
        .map(|r| r.route.clone()).ok_or_else(|| failed("Unknown or expired platform receipt"))?;
    crate::messaging::require_admitted_sender(paths, route.principal.bridge, &route.principal.sender_id)?;
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    if !may_access_with_ancestry(paths, &load(paths)?, &route, &route.session_id) { return Err(failed("Access to this session was revoked")); }
    if !sessions::session_exists(paths, &route.session_id) { return Err(failed("Selected session no longer exists. Use /session new.")); }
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
        "Code Dweller could not finish handling or confirming this message. Check /status or /requests before repeating a control command. If session access changed, use /session bridge or /session new. No fallback session was used.",
        &format!("ingress-error:{receipt}"))
}

#[tauri::command]
pub fn messaging_watch_session(paths: State<'_, CodeDwellerPaths>, receipt: String, active: bool) -> CommandResult<()> {
    verified_route(paths.inner(), &receipt)?;
    let mut receipts = RECEIPTS.lock().map_err(|_| failed("Bridge receipt lock unavailable"))?;
    if let Some(entry) = receipts.get_mut(&receipt) { entry.watching = active; }
    Ok(())
}

pub(crate) fn watched_routes() -> Vec<BridgeRoute> {
    RECEIPTS.lock().map(|receipts| {
        let mut routes = Vec::new();
        for entry in receipts.values().filter(|r| r.watching) {
            if !routes.iter().any(|r: &BridgeRoute| r.principal == entry.route.principal && r.session_id == entry.route.session_id) {
                routes.push(entry.route.clone());
            }
        }
        routes
    }).unwrap_or_default()
}

pub(crate) fn verify_origin(paths: &CodeDwellerPaths, route: &BridgeRoute) -> CommandResult<()> {
    crate::messaging::require_admitted_sender(paths, route.principal.bridge, &route.principal.sender_id)?;
    if !can_access_session(paths, route, &route.session_id)? { return Err(failed("Session access revoked")); }
    Ok(())
}

pub(crate) fn register_delegation(paths: &CodeDwellerPaths, receipt: &str, run_id: &str) -> CommandResult<()> {
    let parent = verified_route(paths, receipt)?;
    let mut origin = parent.clone();
    origin.private_session_id = parent.session_id.clone();
    origin.session_id = run_id.into();
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    let mut records = load(paths)?;
    records.operation_sequence += 1;
    origin.revision = records.operation_sequence;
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

pub(crate) fn select(paths: &CodeDwellerPaths, receipt: &str, target: &str) -> CommandResult<String> {
    // Authorization is freshly derived, while retaining the admitted principal
    // even if the previous target was deleted (explicit recovery is allowed).
    let pinned = RECEIPTS.lock().map_err(|_| failed("Bridge receipt lock unavailable"))?.get(receipt)
        .map(|r| r.route.clone()).ok_or_else(|| failed("Unknown platform receipt"))?;
    crate::messaging::require_admitted_sender(paths, pinned.principal.bridge, &pinned.principal.sender_id)?;
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    let mut records = load(paths)?;
    let index = records.routes.iter().position(|r| r.principal == pinned.principal).ok_or_else(|| failed("Route not found"))?;
    let mut route = records.routes[index].clone();
    let session = match target {
        "new" => {
            let id = format!("sess-bridge-{}", uuid::Uuid::new_v4());
            sessions::ensure_session(paths, &id, &format!("{} · {}", route.principal.bridge.label(), route.principal.sender_id))?;
            route.private_session_id = id.clone(); id
        }
        "bridge" => route.private_session_id.clone(),
        id if may_access_with_ancestry(paths, &records, &route, id) => id.to_string(),
        _ => return Err(failed("Session access is not granted. Configure operator access in the desktop app.")),
    };
    if !sessions::session_exists(paths, &session) { return Err(failed("Session not found; route was not changed")); }
    route.session_id = session.clone(); route.revision += 1;
    if target == "new" { records.owned_sessions.push((route.principal.clone(), session.clone())); }
    records.routes[index] = route;
    save(paths, &records)?;
    Ok(format!("Future messages will use:\n{}\nRunning work keeps its original destination.", session_label(paths, &session)))
}

pub(crate) fn list_sessions(paths: &CodeDwellerPaths, receipt: &str) -> CommandResult<String> {
    let route = verified_route(paths, receipt)?;
    let (text, scopes) = session_catalog(paths, &route)?;
    if let Some(entry) = RECEIPTS.lock().map_err(|_| failed("Receipt lock unavailable"))?.get_mut(receipt) { entry.reply_scopes = scopes; }
    Ok(text)
}

pub(crate) fn reply_scopes(receipt: &str) -> Vec<String> {
    RECEIPTS.lock().ok().and_then(|receipts| receipts.get(receipt).map(|r| r.reply_scopes.clone())).unwrap_or_default()
}

pub(crate) fn current_route(paths: &CodeDwellerPaths, captured: &BridgeRoute) -> CommandResult<BridgeRoute> {
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    load(paths)?.routes.into_iter().find(|r| r.principal == captured.principal).ok_or_else(|| failed("Conversation route unavailable"))
}

fn session_catalog(paths: &CodeDwellerPaths, route: &BridgeRoute) -> CommandResult<(String, Vec<String>)> {
    verify_origin(paths, route)?;
    let _guard = RECORD_LOCK.lock().map_err(|_| failed("Bridge record lock unavailable"))?;
    let records = load(paths)?;
    let scopes = sessions::scan_sessions(paths).into_iter().filter(|s| may_access_with_ancestry(paths, &records, route, &s.session_id))
        .map(|s| s.session_id).collect::<Vec<_>>();
    let labels = scopes.iter().map(|id| session_label(paths, id)).collect::<Vec<_>>();
    Ok((format!("Accessible sessions:\n\n{}\n\n/session use <session-id>", labels.join("\n\n")), scopes))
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
        "/sessions" => list_sessions(paths, receipt)?,
        "/new" => select(paths, receipt, "new")?,
        "/session" => {
            let sub = args.next();
            match sub {
                None => session_label(paths, &verified_route(paths, receipt)?.session_id),
                Some("use") => select(paths, receipt, args.next().ok_or_else(|| failed("Usage: /session use <session-id>"))?)?,
                Some("new" | "bridge") => select(paths, receipt, sub.unwrap())?,
                Some("desktop") => "Use /sessions, then /session use <session-id>. Desktop focus is not a remote target.".into(),
                _ => "Usage: /session, /session use <session-id>, /session bridge, /session new".into(),
            }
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
        "/help" => "Messaging controls:\n/sessions\n/session use <session-id>\n/session new | bridge\n/status\n/requests\n/approve <reference>\n/deny <reference> [reason]\n/dismiss <reference>\n/plan <reference>\n/accept-plan <reference>\n/request-changes <reference> <note>\n/cancel-plan <reference>\n/interrupt [replacement text]\n/steer <text>\n\nOnly granted sessions can be selected. Program approval needs a separate desktop grant. Groups and remote software installation are not supported.".into(),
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
    fn admission_is_not_operator_authority_and_grants_are_sender_specific() {
        let route = BridgeRoute { principal: BridgePrincipal { bridge: MessagingBridgeId::Telegram, chat_id: "10".into(), sender_id: "10".into() }, private_session_id: "private".into(), session_id: "private".into(), revision: 1 };
        let mut records = Records::default();
        records.routes.push(route.clone());
        assert!(may_access(&records, &route, "private"));
        assert!(!may_access(&records, &route, "desktop"));
        records.operators.push(OperatorGrant { bridge: MessagingBridgeId::Telegram, sender_id: "20".into(), session_ids: vec!["desktop".into()], all_sessions: true, approve_programs: true });
        assert!(!may_access(&records, &route, "desktop"));
        records.operators[0].sender_id = "10".into();
        records.operators[0].all_sessions = false;
        assert!(may_access(&records, &route, "desktop"));
        assert!(!may_access(&records, &route, "another"));
        records.operators.clear();
        assert!(!may_access(&records, &route, "desktop"));
        let mut forged_origin = route.clone(); forged_origin.private_session_id = "desktop".into();
        assert!(!may_access(&records, &forged_origin, "desktop"));
    }

    #[test]
    fn persisted_admission_pins_routes_rejects_redelivery_and_rechecks_revocation() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(temp.path().join("data"), "fixture".into(), temp.path().join("source"));
        paths.ensure_directories().unwrap();
        crate::messaging::seed_bridge_sender_for_test(&paths, "123", true);
        let principal = BridgePrincipal { bridge: MessagingBridgeId::Telegram, chat_id: "123".into(), sender_id: "123".into() };
        let (receipt, old_route) = admit(&paths, principal.clone(), Some("message-1")).unwrap().unwrap();
        let child = sessions::create_legacy_run_session_fixture(&paths, &old_route.session_id, "GENERALIST", "child fixture").unwrap();
        let child_id = serde_json::to_value(child).unwrap()["sessionId"].as_str().unwrap().to_string();
        assert!(can_access_session(&paths, &old_route, &child_id).unwrap());
        assert!(run_descends_from(&paths, &child_id, &old_route.session_id));
        sessions::ensure_session(&paths, "sess-other-project", "Other project").unwrap();
        let other_child = sessions::create_legacy_run_session_fixture(&paths, "sess-other-project", "GENERALIST", "other child").unwrap();
        let other_id = serde_json::to_value(other_child).unwrap()["sessionId"].as_str().unwrap().to_string();
        assert!(!can_access_session(&paths, &old_route, &other_id).unwrap());
        {
            let _guard = RECORD_LOCK.lock().unwrap();
            let mut records = load(&paths).unwrap();
            records.operators.push(OperatorGrant { bridge: MessagingBridgeId::Telegram, sender_id: "123".into(),
                session_ids: vec!["sess-other-project".into()], all_sessions: false, approve_programs: false });
            save(&paths, &records).unwrap();
        }
        assert!(can_access_session(&paths, &old_route, &other_id).unwrap());
        {
            let _guard = RECORD_LOCK.lock().unwrap();
            let mut records = load(&paths).unwrap(); records.operators.clear(); save(&paths, &records).unwrap();
        }
        let mut delivery_origin = old_route.clone(); delivery_origin.session_id = other_id.clone();
        delivery_origin.private_session_id = "sess-other-project".into();
        assert!(!can_access_session(&paths, &delivery_origin, &other_id).unwrap());
        assert!(admit(&paths, principal.clone(), Some("message-1")).unwrap().is_none());
        select(&paths, &receipt, "new").unwrap();
        assert_eq!(verified_route(&paths, &receipt).unwrap().session_id, old_route.session_id);
        let (_, new_route) = admit(&paths, principal.clone(), Some("message-2")).unwrap().unwrap();
        assert_ne!(new_route.session_id, old_route.session_id);
        assert!(load(&paths).unwrap().seen.iter().any(|seen| seen.key.ends_with(":message-1")));
        assert!(admit(&paths, principal, Some("message-1")).unwrap().is_none());
        assert!(verified_route(&paths, "forged").is_err());
        crate::messaging::seed_bridge_sender_for_test(&paths, "123", false);
        assert!(verified_route(&paths, &receipt).is_err());
    }
}
