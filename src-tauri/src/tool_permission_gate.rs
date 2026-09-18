//! PERM-AWAIT-001 pending tool-permission registry.
//!
//! When a normal chat tool call hits the permission boundary the backend must
//! pause that exact tool call, surface a prompt, and only resume once the user
//! decides. This module owns the await/resume primitive: a registry of pending
//! permission requests keyed by `permissionId`, each holding a `oneshot`
//! responder so the blocked tool call can be woken with the user's decision.
//!
//! The registry is deliberately free of any `AppHandle`/Tauri coupling so the
//! await/resume behaviour can be unit-tested on its own.

use std::{collections::HashMap, sync::Mutex, time::Duration};

use tokio::sync::oneshot;

/// Default time we keep an abandoned permission prompt open before treating it
/// as a denial. Ten minutes matches the behaviour described in PERM-AWAIT-001.
pub const DEFAULT_TOOL_PERMISSION_TIMEOUT_SECS: u64 = 600;

/// The terminal state of a pending tool-permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolPermissionDecision {
    AllowOnce,
    AllowSession,
    AllowStanding,
    Deny,
    Timeout,
    Cancelled,
}

/// Resolution payload delivered back to the paused tool call after the broker
/// has applied the selected permission semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPermissionOutcome {
    pub decision: ToolPermissionDecision,
    pub context: Option<String>,
    pub broker_decision: Option<String>,
    pub broker_success: bool,
    pub broker_degraded: bool,
    pub broker_reason: Option<String>,
}

impl ToolPermissionOutcome {
    pub fn simple(decision: ToolPermissionDecision) -> Self {
        Self {
            decision,
            context: None,
            broker_decision: None,
            broker_success: true,
            broker_degraded: false,
            broker_reason: None,
        }
    }
}

impl ToolPermissionDecision {
    /// Whether the pending tool call should resume and execute.
    pub fn is_allow(self) -> bool {
        matches!(
            self,
            Self::AllowOnce | Self::AllowSession | Self::AllowStanding
        )
    }

    /// Stable identifier used in events and typed denial results.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AllowOnce => "allow",
            Self::AllowSession => "session",
            Self::AllowStanding => "standing",
            Self::Deny => "deny",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
        }
    }

    /// Map a frontend permission decision string onto a tool decision.
    pub fn from_response_decision(decision: &str) -> Option<Self> {
        match decision {
            "allow" => Some(Self::AllowOnce),
            "session" => Some(Self::AllowSession),
            "standing" => Some(Self::AllowStanding),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

/// Metadata captured for a pending permission request so the blocked tool call
/// can be resumed safely once a decision arrives. `tool_name`, `action_class`
/// and `created_at` are retained as part of the pending-request record for
/// diagnostics/forensics; resume itself keys on `tool_call_id`.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct PendingToolPermissionMeta {
    pub permission_id: String,
    /// Inference request id (generation) this tool call belongs to. Used to
    /// resolve every waiter for a generation when it is cancelled/stopped.
    pub request_id: Option<String>,
    /// Chat session that owns this prompt. `None` is reserved for legacy or
    /// non-chat callers and never matches a named session.
    pub session_id: Option<String>,
    pub tool_call_id: String,
    pub tool_name: String,
    pub action_class: String,
    pub created_at: String,
}

struct PendingEntry {
    meta: PendingToolPermissionMeta,
    responder: oneshot::Sender<ToolPermissionOutcome>,
}

/// Outcome of responding to a permission request from the renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RespondOutcome {
    /// The waiter was resolved with the given decision.
    Resolved {
        tool_call_id: String,
        outcome: ToolPermissionOutcome,
    },
    /// No pending request matched the id (stale or already resolved/unknown).
    Unknown,
    /// The pending request existed but the blocked tool call had already gone
    /// away (timed out/cancelled) before the response arrived.
    AlreadyResolved,
}

/// Registry of pending tool-permission requests awaiting a user decision.
#[derive(Default)]
pub struct PendingToolPermissions {
    inner: Mutex<HashMap<String, PendingEntry>>,
}

impl PendingToolPermissions {
    /// Register a pending permission request and return the receiver the
    /// blocked tool call awaits. The entry is keyed by `meta.permission_id`.
    pub fn register(
        &self,
        meta: PendingToolPermissionMeta,
    ) -> oneshot::Receiver<ToolPermissionOutcome> {
        let (responder, receiver) = oneshot::channel();
        let mut inner = self.inner.lock().unwrap();
        inner.insert(meta.permission_id.clone(), PendingEntry { meta, responder });
        receiver
    }

    /// Test-only compatibility helper for the old unscoped registry tests.
    #[cfg(test)]
    pub fn respond(&self, permission_id: &str, outcome: ToolPermissionOutcome) -> RespondOutcome {
        self.respond_for_session(permission_id, None, outcome)
    }

    /// Resolve only when the response carries the exact owner session. A
    /// missing owner matches only an explicitly unscoped pending entry; it
    /// never borrows a named chat's prompt.
    pub fn respond_for_session(
        &self,
        permission_id: &str,
        session_id: Option<&str>,
        outcome: ToolPermissionOutcome,
    ) -> RespondOutcome {
        let entry = {
            let mut inner = self.inner.lock().unwrap();
            let matches = inner
                .get(permission_id)
                .is_some_and(|entry| same_session(entry.meta.session_id.as_deref(), session_id));
            if !matches {
                return RespondOutcome::Unknown;
            }
            inner.remove(permission_id)
        };
        match entry {
            Some(entry) => {
                let tool_call_id = entry.meta.tool_call_id.clone();
                match entry.responder.send(outcome.clone()) {
                    Ok(()) => RespondOutcome::Resolved {
                        tool_call_id,
                        outcome,
                    },
                    Err(_) => RespondOutcome::AlreadyResolved,
                }
            }
            None => RespondOutcome::Unknown,
        }
    }

    /// Returns the immutable owner of a pending prompt. `Some(None)` denotes
    /// an explicitly unscoped prompt; `None` denotes an unknown/stale id.
    pub fn owner_session_id(&self, permission_id: &str) -> Option<Option<String>> {
        self.inner
            .lock()
            .unwrap()
            .get(permission_id)
            .map(|entry| entry.meta.session_id.clone())
    }

    /// Resolve every pending waiter tied to a generation request as cancelled.
    /// Returns the number of waiters that were resolved. This is what keeps the
    /// backend from hanging when a generation is stopped mid-prompt.
    pub fn cancel_request(&self, request_id: &str) -> usize {
        let drained: Vec<PendingEntry> = {
            let mut inner = self.inner.lock().unwrap();
            let ids: Vec<String> = inner
                .iter()
                .filter(|(_, entry)| entry.meta.request_id.as_deref() == Some(request_id))
                .map(|(id, _)| id.clone())
                .collect();
            ids.iter().filter_map(|id| inner.remove(id)).collect()
        };
        let count = drained.len();
        for entry in drained {
            let _ = entry.responder.send(ToolPermissionOutcome::simple(
                ToolPermissionDecision::Cancelled,
            ));
        }
        count
    }

    /// Drop a pending entry without resolving it (used after timeout cleanup).
    pub fn remove(&self, permission_id: &str) -> Option<PendingToolPermissionMeta> {
        let mut inner = self.inner.lock().unwrap();
        inner.remove(permission_id).map(|entry| entry.meta)
    }

    /// Whether a pending request with this id is currently registered.
    pub fn contains(&self, permission_id: &str) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.contains_key(permission_id)
    }

    /// Number of pending requests (primarily for tests/diagnostics).
    #[allow(dead_code)]
    pub fn pending_count(&self) -> usize {
        let inner = self.inner.lock().unwrap();
        inner.len()
    }

    /// Whether any pending prompt belongs to `session_id`. This is the A2
    /// wake predicate input: a run sitting on an unanswered permission prompt
    /// is a meaningful event for a parent blocked in `wait_agent`.
    pub fn has_pending_for_session(&self, session_id: &str) -> bool {
        let inner = self.inner.lock().unwrap();
        inner
            .values()
            .any(|entry| same_session(entry.meta.session_id.as_deref(), Some(session_id)))
    }
}

fn same_session(expected: Option<&str>, requested: Option<&str>) -> bool {
    match (
        expected.filter(|value| !value.trim().is_empty()),
        requested.filter(|value| !value.trim().is_empty()),
    ) {
        (Some(expected), Some(requested)) => expected == requested,
        (None, None) => true,
        _ => false,
    }
}

/// Await a registered waiter, applying the abandoned-prompt timeout. On timeout
/// or a dropped responder the entry is cleaned up and a terminal decision is
/// returned so the caller never hangs.
pub async fn await_decision(
    registry: &PendingToolPermissions,
    permission_id: &str,
    receiver: oneshot::Receiver<ToolPermissionOutcome>,
    timeout: Duration,
) -> ToolPermissionOutcome {
    match tokio::time::timeout(timeout, receiver).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(_)) => {
            // Responder dropped without a value: treat as cancelled.
            registry.remove(permission_id);
            ToolPermissionOutcome::simple(ToolPermissionDecision::Cancelled)
        }
        Err(_) => {
            // Prompt abandoned past the timeout window.
            registry.remove(permission_id);
            ToolPermissionOutcome::simple(ToolPermissionDecision::Timeout)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    fn meta(
        permission_id: &str,
        request_id: Option<&str>,
        tool_call_id: &str,
    ) -> PendingToolPermissionMeta {
        PendingToolPermissionMeta {
            permission_id: permission_id.to_string(),
            request_id: request_id.map(str::to_string),
            session_id: None,
            tool_call_id: tool_call_id.to_string(),
            tool_name: "run_command".to_string(),
            action_class: "action:reversible-local".to_string(),
            created_at: "2026-06-07T00:00:00Z".to_string(),
        }
    }

    #[tokio::test]
    async fn response_rejects_a_different_session_owner() {
        let registry = PendingToolPermissions::default();
        let mut pending = meta("perm-owner", Some("req-owner"), "call-owner");
        pending.session_id = Some("session-a".to_string());
        let receiver = registry.register(pending);

        assert_eq!(
            registry.respond_for_session(
                "perm-owner",
                Some("session-b"),
                ToolPermissionOutcome::simple(ToolPermissionDecision::AllowOnce),
            ),
            RespondOutcome::Unknown
        );
        assert!(registry.contains("perm-owner"));

        let outcome = registry.respond_for_session(
            "perm-owner",
            Some("session-a"),
            ToolPermissionOutcome::simple(ToolPermissionDecision::AllowOnce),
        );
        assert!(matches!(outcome, RespondOutcome::Resolved { .. }));
        assert_eq!(receiver.await.unwrap().decision, ToolPermissionDecision::AllowOnce);
    }

    // Requirement 1: a permission-required tool call does not resolve before a
    // response arrives.
    #[tokio::test]
    async fn waiter_stays_pending_until_respond() {
        let registry = Arc::new(PendingToolPermissions::default());
        let receiver = registry.register(meta("perm-1", Some("req-1"), "call-1"));

        let task_registry = registry.clone();
        let handle = tokio::spawn(async move {
            await_decision(&task_registry, "perm-1", receiver, Duration::from_secs(30)).await
        });

        // Give the task a chance to start awaiting; it must NOT be finished
        // because no decision has been delivered yet.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!handle.is_finished(), "waiter resolved before respond");
        assert_eq!(registry.pending_count(), 1);

        let outcome = registry.respond(
            "perm-1",
            ToolPermissionOutcome::simple(ToolPermissionDecision::AllowOnce),
        );
        assert_eq!(
            outcome,
            RespondOutcome::Resolved {
                tool_call_id: "call-1".to_string(),
                outcome: ToolPermissionOutcome::simple(ToolPermissionDecision::AllowOnce),
            }
        );

        let outcome = handle.await.expect("await task panicked");
        assert_eq!(outcome.decision, ToolPermissionDecision::AllowOnce);
        assert_eq!(registry.pending_count(), 0);
    }

    // Requirement 2: allow resumes the exact same tool call (identity preserved).
    #[tokio::test]
    async fn allow_resolves_with_original_tool_call_id() {
        let registry = PendingToolPermissions::default();
        let receiver = registry.register(meta("perm-2", Some("req-2"), "call-2"));
        let outcome = registry.respond(
            "perm-2",
            ToolPermissionOutcome::simple(ToolPermissionDecision::AllowSession),
        );
        match outcome {
            RespondOutcome::Resolved {
                tool_call_id,
                outcome,
            } => {
                assert_eq!(tool_call_id, "call-2");
                assert!(outcome.decision.is_allow());
            }
            other => panic!("expected resolved, got {other:?}"),
        }
        let outcome = receiver.await.expect("responder dropped");
        assert_eq!(outcome.decision, ToolPermissionDecision::AllowSession);
    }

    // Requirement 3: deny resolves the same tool call with a deny decision.
    #[tokio::test]
    async fn deny_resolves_with_deny_decision() {
        let registry = PendingToolPermissions::default();
        let receiver = registry.register(meta("perm-3", Some("req-3"), "call-3"));
        let outcome = registry.respond(
            "perm-3",
            ToolPermissionOutcome {
                decision: ToolPermissionDecision::Deny,
                context: Some("nope".to_string()),
                broker_decision: Some("deny".to_string()),
                broker_success: true,
                broker_degraded: false,
                broker_reason: None,
            },
        );
        assert_eq!(
            outcome,
            RespondOutcome::Resolved {
                tool_call_id: "call-3".to_string(),
                outcome: ToolPermissionOutcome {
                    decision: ToolPermissionDecision::Deny,
                    context: Some("nope".to_string()),
                    broker_decision: Some("deny".to_string()),
                    broker_success: true,
                    broker_degraded: false,
                    broker_reason: None,
                },
            }
        );
        let outcome = receiver.await.expect("responder dropped");
        assert!(!outcome.decision.is_allow());
        assert_eq!(outcome.context.as_deref(), Some("nope"));
    }

    // Requirement 4: unknown/stale permission id returns a typed error and does
    // not affect any in-flight execution.
    #[tokio::test]
    async fn unknown_permission_id_is_reported() {
        let registry = PendingToolPermissions::default();
        let _live = registry.register(meta("perm-live", Some("req-4"), "call-live"));
        let outcome = registry.respond(
            "perm-missing",
            ToolPermissionOutcome::simple(ToolPermissionDecision::AllowOnce),
        );
        assert_eq!(outcome, RespondOutcome::Unknown);
        // The genuine pending request is untouched.
        assert!(registry.contains("perm-live"));
        assert_eq!(registry.pending_count(), 1);
    }

    // Requirement 5: cancelling a generation resolves its pending waiters.
    #[tokio::test]
    async fn cancel_request_resolves_matching_waiters() {
        let registry = PendingToolPermissions::default();
        let a = registry.register(meta("perm-a", Some("gen-1"), "call-a"));
        let b = registry.register(meta("perm-b", Some("gen-1"), "call-b"));
        let c = registry.register(meta("perm-c", Some("gen-2"), "call-c"));

        let resolved = registry.cancel_request("gen-1");
        assert_eq!(resolved, 2);
        assert_eq!(
            a.await.expect("dropped").decision,
            ToolPermissionDecision::Cancelled
        );
        assert_eq!(
            b.await.expect("dropped").decision,
            ToolPermissionDecision::Cancelled
        );
        // Other generations are left alone.
        assert!(registry.contains("perm-c"));
        drop(c);
    }

    // Requirement 6: an abandoned prompt times out as a terminal decision and is
    // cleaned up so the awaiting call never hangs.
    #[tokio::test]
    async fn timeout_resolves_as_timeout() {
        let registry = PendingToolPermissions::default();
        let receiver = registry.register(meta("perm-timeout", Some("req-6"), "call-timeout"));
        let outcome = await_decision(
            &registry,
            "perm-timeout",
            receiver,
            Duration::from_millis(20),
        )
        .await;
        assert_eq!(outcome.decision, ToolPermissionDecision::Timeout);
        assert!(!outcome.decision.is_allow());
        assert_eq!(registry.pending_count(), 0);
    }

    #[tokio::test]
    async fn dropped_responder_resolves_as_cancelled() {
        let registry = PendingToolPermissions::default();
        let receiver = registry.register(meta("perm-drop", Some("req-7"), "call-drop"));
        // Simulate the entry being removed (e.g. forced cleanup) without sending.
        registry.remove("perm-drop");
        let outcome =
            await_decision(&registry, "perm-drop", receiver, Duration::from_secs(30)).await;
        assert_eq!(outcome.decision, ToolPermissionDecision::Cancelled);
    }

    #[test]
    fn decision_mapping_round_trips() {
        assert_eq!(
            ToolPermissionDecision::from_response_decision("allow"),
            Some(ToolPermissionDecision::AllowOnce)
        );
        assert_eq!(
            ToolPermissionDecision::from_response_decision("session"),
            Some(ToolPermissionDecision::AllowSession)
        );
        assert_eq!(
            ToolPermissionDecision::from_response_decision("standing"),
            Some(ToolPermissionDecision::AllowStanding)
        );
        assert_eq!(
            ToolPermissionDecision::from_response_decision("deny"),
            Some(ToolPermissionDecision::Deny)
        );
        assert_eq!(
            ToolPermissionDecision::from_response_decision("bogus"),
            None
        );
    }
}
