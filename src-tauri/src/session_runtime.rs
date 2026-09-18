use crate::{
    commands::{CommandError, CommandResult},
    session_identity::{require_session_id, OwnerIdentity},
};
use std::{
    collections::{HashMap, HashSet},
    sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex},
};
use tokio::sync::Notify;

#[derive(Debug)]
pub struct RequestCancellation {
    cancelled: AtomicBool,
    preserve_plan: AtomicBool,
    notify: Notify,
}

impl RequestCancellation {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            preserve_plan: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn cancel_preserving_plan(&self) {
        self.preserve_plan.store(true, Ordering::SeqCst);
        self.cancel();
    }

    pub fn preserves_plan(&self) -> bool {
        self.preserve_plan.load(Ordering::SeqCst)
    }

    pub async fn wait_cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        self.notify.notified().await;
    }
}

#[derive(Debug, Clone)]
pub struct SessionRuntime {
    pub owner: OwnerIdentity,
    pub foreground_request_id: Option<String>,
    pub background_run_ids: HashSet<String>,
    pub request_ids: HashSet<String>,
}

#[derive(Debug, Clone)]
pub struct ForegroundLease {
    pub owner: OwnerIdentity,
    pub cancellation: Arc<RequestCancellation>,
}

#[derive(Debug, Default)]
struct RegistryInner {
    sessions: HashMap<String, SessionRuntime>,
    requests: HashMap<String, ForegroundLease>,
}

#[derive(Debug, Default)]
pub struct SessionRuntimeRegistry {
    inner: Mutex<RegistryInner>,
}

#[allow(dead_code)]
impl SessionRuntimeRegistry {
    pub fn register_foreground(&self, owner: OwnerIdentity) -> CommandResult<ForegroundLease> {
        let session_id = require_session_id(Some(&owner.session_id))?;
        let request_id = require_request_id(owner.request_id.as_deref())?;
        let mut inner = self.inner.lock().map_err(|_| registry_lock_error())?;
        if inner.requests.contains_key(&request_id) {
            return Err(CommandError::InferenceFailed(format!("request already active: {request_id}")));
        }
        if inner
            .sessions
            .get(&session_id)
            .and_then(|session| session.foreground_request_id.as_deref())
            .is_some()
        {
            // §14 SESSION_REQUEST_CONFLICT — typed so the caller can say which
            // session is busy instead of reporting a generic inference failure.
            return Err(CommandError::SessionRequestConflict(format!(
                "session already has an active foreground request: {session_id}"
            )));
        }
        let mut owner = owner;
        owner.session_id = session_id.clone();
        owner.request_id = Some(request_id.clone());
        let lease = ForegroundLease { owner: owner.clone(), cancellation: Arc::new(RequestCancellation::new()) };
        inner.requests.insert(request_id.clone(), lease.clone());
        let session = inner.sessions.entry(session_id).or_insert_with(|| SessionRuntime {
            owner: owner.clone(),
            foreground_request_id: None,
            background_run_ids: HashSet::new(),
            request_ids: HashSet::new(),
        });
        session.owner = owner;
        session.foreground_request_id = Some(request_id.clone());
        session.request_ids.insert(request_id);
        Ok(lease)
    }

    pub fn request_owner(&self, request_id: &str) -> Option<OwnerIdentity> {
        self.inner.lock().ok()?.requests.get(request_id).map(|lease| lease.owner.clone())
    }

    pub fn request_cancellation(&self, request_id: &str) -> Option<Arc<RequestCancellation>> {
        self.inner.lock().ok()?.requests.get(request_id).map(|lease| lease.cancellation.clone())
    }

    pub fn finish_request(&self, owner: &OwnerIdentity) -> CommandResult<()> {
        let request_id = require_request_id(owner.request_id.as_deref())?;
        let mut inner = self.inner.lock().map_err(|_| registry_lock_error())?;
        let Some(lease) = inner.requests.get(&request_id) else {
            return Err(CommandError::InferenceFailed(format!("request is not active: {request_id}")));
        };
        if lease.owner.session_id != owner.session_id || lease.owner.request_id.as_deref() != Some(request_id.as_str()) {
            // §14 SESSION_OWNER_MISMATCH — the identity does not match its
            // owner. §4.1 forbids recovering by reassigning it to the visible
            // session, so this is terminal rather than corrected.
            return Err(CommandError::SessionOwnerMismatch(format!(
                "request {request_id} is owned by {}, not {}",
                lease.owner.session_id, owner.session_id
            )));
        }
        inner.requests.remove(&request_id);
        if let Some(session) = inner.sessions.get_mut(&owner.session_id) {
            session.request_ids.remove(&request_id);
            if session.foreground_request_id.as_deref() == Some(request_id.as_str()) {
                session.foreground_request_id = None;
            }
            if session.request_ids.is_empty() && session.background_run_ids.is_empty() {
                inner.sessions.remove(&owner.session_id);
            }
        }
        Ok(())
    }

    pub fn cancel_request(&self, session_id: &str, request_id: &str) -> bool {
        let Ok(inner) = self.inner.lock() else { return false };
        let Some(lease) = inner.requests.get(request_id) else { return false };
        if lease.owner.session_id != session_id { return false; }
        lease.cancellation.cancel();
        true
    }

    pub fn cancel_session(&self, session_id: &str) -> Vec<String> {
        let Ok(inner) = self.inner.lock() else { return Vec::new() };
        let mut request_ids = inner
            .requests
            .iter()
            .filter(|(_, lease)| lease.owner.session_id == session_id)
            .map(|(request_id, lease)| {
                lease.cancellation.cancel();
                request_id.clone()
            })
            .collect::<Vec<_>>();
        request_ids.sort();
        request_ids
    }

    pub fn remove_session(&self, session_id: &str) -> Vec<String> {
        let request_ids = self.cancel_session(session_id);
        if let Ok(mut inner) = self.inner.lock() {
            for request_id in &request_ids {
                inner.requests.remove(request_id);
            }
            inner.sessions.remove(session_id);
        }
        request_ids
    }
}

fn require_request_id(request_id: Option<&str>) -> CommandResult<String> {
    let request_id = request_id
        .map(str::trim)
        .filter(|request_id| !request_id.is_empty())
        .ok_or_else(|| CommandError::InvalidInput("requestId is required".to_string()))?;
    Ok(request_id.to_string())
}

fn registry_lock_error() -> CommandError {
    CommandError::InferenceFailed("session runtime registry lock poisoned".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_identity::OwnerIdentity;

    fn owner(session_id: &str, request_id: &str) -> OwnerIdentity {
        OwnerIdentity {
            session_id: session_id.to_string(),
            project_id: None,
            request_id: Some(request_id.to_string()),
            run_id: None,
            subagent_id: None,
            server_id: None,
            parent_session_id: None,
        }
    }

    #[test]
    fn simultaneous_sessions_have_independent_foreground_leases() {
        let registry = SessionRuntimeRegistry::default();
        let lease_a = registry.register_foreground(owner("session-a", "request-a")).unwrap();
        let lease_b = registry.register_foreground(owner("session-b", "request-b")).unwrap();

        assert_eq!(registry.request_owner("request-a").unwrap().session_id, "session-a");
        assert_eq!(registry.request_owner("request-b").unwrap().session_id, "session-b");

        registry.finish_request(&lease_a.owner).unwrap();
        assert!(registry.request_owner("request-a").is_none());
        assert!(registry.request_owner("request-b").is_some());
        registry.finish_request(&lease_b.owner).unwrap();
    }

    #[test]
    fn second_foreground_request_for_one_session_is_rejected() {
        let registry = SessionRuntimeRegistry::default();
        let _lease = registry.register_foreground(owner("session-a", "request-a")).unwrap();

        assert!(registry.register_foreground(owner("session-a", "request-a2")).is_err());
    }

    #[test]
    fn active_user_turn_blocks_a_scheduled_pulse_turn_in_the_same_session() {
        let registry = SessionRuntimeRegistry::default();
        let _user = registry.register_foreground(owner("session-a", "user-request")).unwrap();

        let error = registry
            .register_foreground(owner("session-a", "pulse-request"))
            .expect_err("Pulse must not overlap the user's foreground turn");
        assert!(matches!(error, CommandError::SessionRequestConflict(_)));
    }

    #[test]
    fn active_scheduled_pulse_turn_blocks_a_user_turn_in_the_same_session() {
        let registry = SessionRuntimeRegistry::default();
        let _pulse = registry.register_foreground(owner("session-a", "pulse-request")).unwrap();

        let error = registry
            .register_foreground(owner("session-a", "user-request"))
            .expect_err("user turn must not overlap the active Pulse turn");
        assert!(matches!(error, CommandError::SessionRequestConflict(_)));
    }

    #[test]
    fn active_user_turn_blocks_a_scheduled_loop_turn_in_the_same_session() {
        let registry = SessionRuntimeRegistry::default();
        let _user = registry.register_foreground(owner("session-a", "user-request")).unwrap();

        let error = registry
            .register_foreground(owner("session-a", "loop-request"))
            .expect_err("loop must reschedule instead of overlapping the user turn");
        assert!(matches!(error, CommandError::SessionRequestConflict(_)));
    }

    #[test]
    fn two_due_loops_in_one_session_cannot_own_foreground_together() {
        let registry = SessionRuntimeRegistry::default();
        let _loop_a = registry.register_foreground(owner("session-a", "loop-a-request")).unwrap();

        let error = registry
            .register_foreground(owner("session-a", "loop-b-request"))
            .expect_err("second loop must reschedule instead of overlapping");
        assert!(matches!(error, CommandError::SessionRequestConflict(_)));
    }

    #[test]
    fn cancellation_is_registered_before_resource_acquisition() {
        let registry = SessionRuntimeRegistry::default();
        let lease = registry.register_foreground(owner("session-a", "request-a")).unwrap();

        assert!(!lease.cancellation.is_cancelled());
        assert!(registry.cancel_request("session-a", "request-a"));
        assert!(lease.cancellation.is_cancelled());
    }

    #[test]
    fn request_only_cancellation_preserves_plan_only_when_requested() {
        let interrupt = RequestCancellation::new();
        interrupt.cancel_preserving_plan();
        assert!(interrupt.is_cancelled());
        assert!(interrupt.preserves_plan());

        let stop = RequestCancellation::new();
        stop.cancel();
        assert!(stop.is_cancelled());
        assert!(!stop.preserves_plan());
    }

    #[test]
    fn cancelling_one_session_does_not_touch_another() {
        let registry = SessionRuntimeRegistry::default();
        let lease_a = registry.register_foreground(owner("session-a", "request-a")).unwrap();
        let lease_b = registry.register_foreground(owner("session-b", "request-b")).unwrap();

        let cancelled = registry.cancel_session("session-a");

        assert_eq!(cancelled, vec!["request-a".to_string()]);
        assert!(lease_a.cancellation.is_cancelled());
        assert!(!lease_b.cancellation.is_cancelled());
        assert!(registry.request_owner("request-b").is_some());
    }

    #[test]
    fn finishing_with_the_wrong_owner_is_rejected() {
        let registry = SessionRuntimeRegistry::default();
        let _lease = registry.register_foreground(owner("session-a", "request-a")).unwrap();

        assert!(registry.finish_request(&owner("session-b", "request-a")).is_err());
        assert!(registry.request_owner("request-a").is_some());
    }

    #[test]
    fn session_owned_integration_keeps_two_foreground_leases_independent() {
        let registry = SessionRuntimeRegistry::default();
        let lease_a = registry.register_foreground(owner("session-a", "request-a")).unwrap();
        let lease_b = registry.register_foreground(owner("session-b", "request-b")).unwrap();

        assert!(registry.cancel_request("session-a", "request-a"));
        assert!(lease_a.cancellation.is_cancelled());
        assert!(!lease_b.cancellation.is_cancelled());

        registry.finish_request(&lease_a.owner).unwrap();
        assert!(registry.request_owner("request-a").is_none());
        assert!(registry.request_owner("request-b").is_some());
        registry.finish_request(&lease_b.owner).unwrap();
    }
}
