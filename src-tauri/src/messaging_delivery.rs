//! Exact-destination delivery and recovery. A lost provider acknowledgment can
//! duplicate a notification, but never an execution or approval operation.
use crate::{commands::{CommandError, CommandResult}, paths::CodeDwellerPaths,
    messaging_control::{self, BridgeRoute}, messaging_decisions};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs, sync::Mutex, thread, time::Duration};
use tauri::{AppHandle, Manager};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Delivery {
    key: String, origin: BridgeRoute, text: String,
    review_reference: Option<String>, review_command: Option<String>,
    created_at: i64, next_at: i64, attempts: u32, sent: bool,
    #[serde(default)] scopes: Option<Vec<String>>,
}
static QUEUE_LOCK: Mutex<()> = Mutex::new(());
fn failed(text: impl Into<String>) -> CommandError { CommandError::MessagingFailed(text.into()) }
fn load(paths: &CodeDwellerPaths) -> CommandResult<Vec<Delivery>> {
    match fs::read(paths.config.join("messaging-delivery.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| failed(format!("Read bridge delivery queue: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(failed(format!("Read bridge delivery queue: {e}"))),
    }
}
fn save(paths: &CodeDwellerPaths, queue: &[Delivery]) -> CommandResult<()> {
    crate::soul_defaults::atomic_write(&paths.config.join("messaging-delivery.json"),
        &serde_json::to_vec(queue).map_err(|e| failed(e.to_string()))?)
}
fn retry_delay(attempt: u32) -> i64 { match attempt { 1 => 1, 2 => 5, 3 => 30, _ => 300 } }
fn insert(queue: &mut Vec<Delivery>, entry: Delivery, now: i64) -> CommandResult<bool> {
    queue.retain(|d| now - d.created_at < 86_400);
    if queue.iter().any(|d| d.key == entry.key) { return Ok(false); }
    if queue.iter().filter(|d| !d.sent && d.origin.principal == entry.origin.principal).count() >= 100 {
        return Err(failed("Bridge delivery queue is full; resolve delivery from the desktop"));
    }
    queue.push(entry); Ok(true)
}
pub(crate) fn enqueue(paths: &CodeDwellerPaths, origin: BridgeRoute, key: String, text: String,
    review_reference: Option<String>, review_command: Option<String>) -> CommandResult<()> {
    enqueue_scoped(paths, origin, key, text, review_reference, review_command, None)
}

pub(crate) fn enqueue_scoped(paths: &CodeDwellerPaths, origin: BridgeRoute, key: String, text: String,
    review_reference: Option<String>, review_command: Option<String>, scopes: Option<Vec<String>>) -> CommandResult<()> {
    messaging_control::verify_origin(paths, &origin)?;
    let _guard = QUEUE_LOCK.lock().map_err(|_| failed("Delivery lock unavailable"))?;
    let mut queue = load(paths)?;
    let now = chrono::Utc::now().timestamp();
    let before = queue.len();
    let inserted = insert(&mut queue, Delivery { key, origin, text, review_reference, review_command,
        created_at: now, next_at: now, attempts: 0, sent: false, scopes }, now)?;
    if inserted || queue.len() != before { save(paths, &queue)?; }
    Ok(())
}

pub(crate) fn notify_status(app: &AppHandle, session_id: &str, source: &str, text: &str) {
    let paths = app.state::<CodeDwellerPaths>();
    for origin in messaging_control::watched_routes().into_iter().filter(|r| r.session_id == session_id) {
        let key = format!("{source}:{}", serde_json::to_string(&origin.principal).unwrap_or_default());
        if let Err(error) = enqueue(paths.inner(), origin, key, text.into(), None, None) {
            eprintln!("[messaging] status enqueue failed: {error:?}");
        }
    }
}

fn pump(app: &AppHandle, paths: &CodeDwellerPaths) -> CommandResult<()> {
    let pending = {
        let _guard = QUEUE_LOCK.lock().map_err(|_| failed("Delivery lock unavailable"))?;
        let now = chrono::Utc::now().timestamp();
        // Keep ordering within a destination: an older retry prevents later
        // parts/replies from overtaking the context they belong to.
        let mut destinations = Vec::new();
        let mut queue = load(paths)?;
        let before = queue.len(); queue.retain(|d| now - d.created_at < 86_400);
        if before != queue.len() { save(paths, &queue)?; }
        queue.into_iter().filter(|d| !d.sent)
            .filter(|d| {
                if destinations.contains(&d.origin.principal) { return false; }
                destinations.push(d.origin.principal.clone()); d.next_at <= now
            }).collect::<Vec<_>>()
    };
    for delivery in pending {
        let allowed = messaging_control::verify_origin(paths, &delivery.origin).is_ok()
            && delivery.scopes.as_ref().is_none_or(|ids| ids.iter().all(|id| messaging_control::can_access_session(paths, &delivery.origin, id).unwrap_or(false)))
            && (delivery.review_command.as_deref() != Some("/sessions") || delivery.scopes.is_some())
            && messaging_decisions::review_delivery_allowed(app, paths, &delivery.origin,
                delivery.review_reference.as_deref(), delivery.review_command.as_deref(), &delivery.text);
        let sent = allowed && crate::messaging::send_bridge_text(app, paths,
            delivery.origin.principal.bridge, &delivery.origin.principal.chat_id,
            &format!("[{}]\n{}", delivery.origin.session_id, delivery.text), &delivery.key).is_ok();
        if sent {
            if let Some(id) = &delivery.review_reference { messaging_decisions::mark_reviewed(id, &delivery.origin.principal); }
            if let Some(command) = &delivery.review_command {
                messaging_decisions::delivered_reviews(&delivery.origin.principal, command, &delivery.text);
            }
        }
        let _guard = QUEUE_LOCK.lock().map_err(|_| failed("Delivery lock unavailable"))?;
        let mut queue = load(paths)?;
        if let Some(entry) = queue.iter_mut().find(|d| d.key == delivery.key) {
            entry.sent = sent || !allowed;
            entry.attempts += 1;
            entry.next_at = chrono::Utc::now().timestamp() + retry_delay(entry.attempts);
        }
        save(paths, &queue)?;
    }
    Ok(())
}

pub(crate) fn start(app: &AppHandle) {
    let app = app.clone();
    thread::spawn(move || {
        let mut observed: HashMap<String, Vec<String>> = HashMap::new();
        loop {
            if app.state::<crate::messaging::MessagingRuntimeState>().delivery_stopped() { break; }
            let paths = app.state::<CodeDwellerPaths>();
            let mut origins = messaging_control::watched_routes();
            let delegated = messaging_control::delegated_origins(paths.inner()).unwrap_or_default();
            origins.extend(delegated.iter().cloned());
            let active_keys = origins.iter().filter_map(|r| serde_json::to_string(r).ok()).collect::<Vec<_>>();
            observed.retain(|key, _| active_keys.contains(key));
            for origin in origins {
                if messaging_control::verify_origin(paths.inner(), &origin).is_err() { continue; }
                let route_key = serde_json::to_string(&origin).unwrap_or_default();
                if delegated.iter().any(|d| d.session_id == origin.session_id) {
                    if let Ok(Some(run)) = crate::sessions::read_agent_run(paths.inner(), &origin.session_id) {
                        let key = format!("run-state:{route_key}:{}", run.status.as_str());
                        if matches!(run.status, crate::sessions::RunStatus::ReadyForReview | crate::sessions::RunStatus::Completed | crate::sessions::RunStatus::Failed | crate::sessions::RunStatus::Stopped | crate::sessions::RunStatus::TakenOver) {
                            let text = format!("{} [{}]: {}\n{}", run.display_name, origin.session_id, run.status.as_str(), run.objective);
                            if enqueue(paths.inner(), origin.clone(), key, text, None, None).is_ok() && run.status.is_terminal() {
                                let _ = messaging_control::retire_delegation(paths.inner(), &origin);
                            }
                        }
                    }
                }
                match messaging_decisions::attention(&app, paths.inner(), &origin) {
                    Ok(attention) => {
                        let ids = attention.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
                        for (id, text) in attention {
                            let key = format!("attention:{route_key}:{id}");
                            if let Err(error) = enqueue(paths.inner(), origin.clone(), key, text, Some(id), None) {
                                eprintln!("[messaging] attention enqueue failed: {error:?}");
                            }
                        }
                        if let Some(previous) = observed.insert(route_key.clone(), ids.clone()) {
                            for id in previous.into_iter().filter(|id| !ids.contains(id)) {
                                let _ = enqueue(paths.inner(), origin.clone(), format!("closed:{route_key}:{id}"),
                                    format!("Decision [{id}] is no longer pending. It was resolved, cancelled, or changed. Use /requests or /status for current state."), None, None);
                            }
                        }
                    }
                    Err(error) => eprintln!("[messaging] attention query failed: {error:?}"),
                }
            }
            if let Err(error) = pump(&app, paths.inner()) { eprintln!("[messaging] delivery recovery failed: {error:?}"); }
            thread::sleep(Duration::from_secs(2));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn item(key: &str) -> Delivery {
        Delivery { key: key.into(), origin: BridgeRoute {
            principal: messaging_control::BridgePrincipal { bridge: crate::messaging::MessagingBridgeId::Telegram, chat_id: "10".into(), sender_id: "10".into() },
            private_session_id: "p".into(), session_id: "p".into(), revision: 1,
        }, text: "review".into(), review_reference: None, review_command: None, created_at: 0, next_at: 0, attempts: 0, sent: false, scopes: None }
    }
    #[test]
    fn retry_keeps_one_logical_notification_and_enforces_retention_capacity() {
        let mut queue = vec![];
        assert!(insert(&mut queue, item("a"), 0).unwrap());
        assert!(!insert(&mut queue, item("a"), 1).unwrap());
        for i in 1..100 { insert(&mut queue, item(&i.to_string()), 1).unwrap(); }
        assert!(insert(&mut queue, item("overflow"), 1).is_err());
        assert!(insert(&mut queue, item("after-expiry"), 86_400).unwrap());
        assert_eq!(queue.len(), 1);
        assert_eq!([retry_delay(1), retry_delay(2), retry_delay(3), retry_delay(4)], [1, 5, 30, 300]);
    }
}
