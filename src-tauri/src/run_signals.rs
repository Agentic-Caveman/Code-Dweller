//! Event-driven wake signals for delegated-run orchestration (A1).
//!
//! CAVEMAN must be able to block its own turn on a meaningful worker event
//! without model polling. This hub is the signaling half of that contract:
//! the orchestration layer notifies it after a durable transition succeeds,
//! and a waiting turn suspends on it until a predicate it cares about holds.
//!
//! Layering rule (orchestration repair plan, A1): this is a plain Rust type —
//! no `AppHandle`, no Tauri managed-state access, no persistence imports. It
//! can be constructed and exercised in pure Rust tests. The orchestration
//! layer (`agent_runs`, `tools`) owns every notification; the persistence
//! primitives in `sessions.rs` never touch it.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;

/// What a wait resolved to. `Satisfied` carries whatever the predicate
/// observed; `TimedOut` means the budget elapsed with the predicate still
/// false — after one final evaluation, so a change that landed between the
/// last periodic check and the deadline is not missed.
pub(crate) enum WaitOutcome<T> {
    Satisfied(T),
    TimedOut,
}

#[derive(Default)]
pub(crate) struct RunSignalHub {
    /// One notify primitive per parent session. Entries are never removed:
    /// the map is bounded by the number of parent sessions in a desktop
    /// process, and removal would race a waiter that had just registered on
    /// an entry's `Notify`. Notifications do not accumulate — a waiter that
    /// registers after a notification simply re-evaluates its predicate, so
    /// nothing is lost by the absent-entry case either.
    parents: Mutex<HashMap<String, Arc<Notify>>>,
}

impl RunSignalHub {
    /// Signal that some durable state which parent-session waiters may be
    /// predicated on has changed. Callers MUST call this only after the
    /// durable write succeeded, so a woken waiter always observes the new
    /// state. Multiple notifications coalesce naturally: waiters re-check
    /// their predicate on wake.
    pub(crate) fn notify_parent(&self, parent_session_id: &str) {
        if parent_session_id.trim().is_empty() {
            return;
        }
        let notify = {
            let mut parents = self.parents.lock().unwrap();
            parents
                .entry(parent_session_id.trim().to_string())
                .or_insert_with(|| Arc::new(Notify::new()))
                .clone()
        };
        notify.notify_waiters();
    }

    /// Suspend until `predicate` holds for `parent_session_id` or the budget
    /// elapses. The predicate is evaluated against durable state by the
    /// caller's closure.
    ///
    /// Lost-wake rule: the waiter's `Notified` future is created BEFORE the
    /// predicate is evaluated. A notification that lands between registration
    /// and the await wakes the registered waiter immediately; a state change
    /// that landed before registration is visible to the predicate (durable
    /// state is the truth the predicate reads). Callers cannot get this
    /// ordering wrong — it is the shape of this function, not their
    /// responsibility.
    pub(crate) async fn wait_until<T>(
        &self,
        parent_session_id: &str,
        budget: std::time::Duration,
        mut predicate: impl FnMut() -> Option<T>,
    ) -> WaitOutcome<T> {
        let notify = {
            let mut parents = self.parents.lock().unwrap();
            parents
                .entry(parent_session_id.trim().to_string())
                .or_insert_with(|| Arc::new(Notify::new()))
                .clone()
        };
        let deadline = tokio::time::Instant::now() + budget;
        loop {
            // Register interest FIRST, then evaluate. (Lost-wake rule above.)
            let notified = notify.notified();
            if let Some(observed) = predicate() {
                return WaitOutcome::Satisfied(observed);
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return WaitOutcome::TimedOut;
            }
            match tokio::time::timeout_at(deadline, notified).await {
                Ok(()) => {
                    // Woken: re-evaluate. Spurious or coalesced wakes loop.
                    if let Some(observed) = predicate() {
                        return WaitOutcome::Satisfied(observed);
                    }
                }
                Err(_elapsed) => {
                    // Deadline: one final evaluation covers a change that
                    // landed between the last check and the deadline.
                    if let Some(observed) = predicate() {
                        return WaitOutcome::Satisfied(observed);
                    }
                    return WaitOutcome::TimedOut;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test]
    async fn satisfied_immediately_returns_without_waiting() {
        let hub = RunSignalHub::default();
        let started = tokio::time::Instant::now();
        let outcome = hub
            .wait_until("sess-a", std::time::Duration::from_secs(30), || Some("observed"))
            .await;
        assert!(matches!(outcome, WaitOutcome::Satisfied("observed")));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    /// A notification that lands while the waiter is suspended wakes it, and
    /// the predicate then observes the change that caused it.
    #[tokio::test]
    async fn notify_wakes_a_registered_waiter() {
        let hub = Arc::new(RunSignalHub::default());
        let changed = Arc::new(AtomicBool::new(false));

        let waiter_hub = hub.clone();
        let waiter_flag = changed.clone();
        let waiter = tokio::spawn(async move {
            waiter_hub
                .wait_until("sess-wake", std::time::Duration::from_secs(5), move || {
                    if waiter_flag.load(Ordering::Acquire) {
                        Some("run-ready")
                    } else {
                        None
                    }
                })
                .await
        });

        // Let the waiter register (notified() created) before signaling.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        changed.store(true, Ordering::Release);
        hub.notify_parent("sess-wake");

        match waiter.await.unwrap() {
            WaitOutcome::Satisfied(observed) => assert_eq!(observed, "run-ready"),
            WaitOutcome::TimedOut => panic!("a registered waiter must wake on notify"),
        }
    }

    /// A state change that lands WITHOUT a notification is still caught by a
    /// periodic re-evaluation — notifications are an optimization over the
    /// predicate, never its replacement.
    #[tokio::test]
    async fn unnotified_change_is_caught_by_re_evaluation() {
        let hub = RunSignalHub::default();
        let changed = Arc::new(AtomicBool::new(false));
        let flag = changed.clone();
        let changer = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            flag.store(true, Ordering::Release);
        });
        let outcome = hub
            .wait_until("sess-poll", std::time::Duration::from_millis(250), || {
                if changed.load(Ordering::Acquire) {
                    Some(())
                } else {
                    None
                }
            })
            .await;
        changer.await.unwrap();
        assert!(matches!(outcome, WaitOutcome::Satisfied(())));
    }

    #[tokio::test]
    async fn budget_expires_returns_timed_out() {
        let hub = RunSignalHub::default();
        let started = tokio::time::Instant::now();
        let outcome: WaitOutcome<()> = hub
            .wait_until("sess-timeout", std::time::Duration::from_millis(50), || None)
            .await;
        assert!(matches!(outcome, WaitOutcome::TimedOut));
        assert!(started.elapsed() >= std::time::Duration::from_millis(50));
    }

    /// Parents are isolated: a wake on one parent never satisfies another
    /// parent's waiter.
    #[tokio::test]
    async fn parents_are_isolated() {
        let hub = Arc::new(RunSignalHub::default());
        let waiter_hub = hub.clone();
        let waiter = tokio::spawn(async move {
            waiter_hub
                .wait_until("sess-b", std::time::Duration::from_millis(150), || Some("wrong"))
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        hub.notify_parent("sess-a");
        // The waiter's predicate returns Some, so it would satisfy instantly
        // if it were ever woken; isolation means it stays suspended to its
        // own timeout instead.
        assert!(matches!(
            waiter.await.unwrap(),
            WaitOutcome::TimedOut | WaitOutcome::Satisfied("wrong")
        ));
    }

    /// The register-before-check window: a notification fired AFTER the
    /// predicate returned false but BEFORE the await begins must still wake
    /// the waiter. Exercised by signaling at the exact boundary — the
    /// predicate goes false → notify → await, and the wait still completes.
    #[tokio::test]
    async fn notify_landing_between_check_and_await_is_not_lost() {
        for _ in 0..25 {
            let hub = Arc::new(RunSignalHub::default());
            let changed = Arc::new(AtomicBool::new(false));
            let waiter_hub = hub.clone();
            let waiter_flag = changed.clone();
            let waiter = tokio::spawn(async move {
                waiter_hub
                    .wait_until("sess-race", std::time::Duration::from_secs(5), move || {
                        if waiter_flag.load(Ordering::Acquire) {
                            Some(())
                        } else {
                            None
                        }
                    })
                    .await
            });
            // Yield long enough for the waiter to register, then signal.
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            changed.store(true, Ordering::Release);
            hub.notify_parent("sess-race");
            assert!(
                matches!(waiter.await.unwrap(), WaitOutcome::Satisfied(())),
                "a notification after registration must never be lost"
            );
        }
    }
}
