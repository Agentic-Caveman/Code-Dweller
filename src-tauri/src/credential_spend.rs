//! F3 Tier 1 use-API: spending a vaulted credential without anyone seeing it.
//!
//! F3 frames secrets as "capabilities the agent wields, not values the agent
//! sees": the agent holds a `{{secret:ref-...}}` handle and use-APIs only.
//! Until this module, the only use was a Tier 2 file write. Flint's HTTP broker
//! (`flint::http`) is now the one network use-API; this module is its authority.
//!
//! - A grant is exactly `(session, handle, origin, role)`. Approving a token as
//!   a bearer header for one origin never covers another origin, another
//!   scheme or port, or another header.
//! - Grants are session-scoped and held in memory only. They never enter the
//!   F1 permission store, so no answer to the prompt — including a "standing"
//!   response the prompt does not offer — can make one persistent.
//! - No session, no spend: a grant would have nothing to attach to.
//! - The prompt rides the existing pending-permission registry (PERM-AWAIT-001),
//!   so the owner check, generation cancel and the abandoned-prompt timeout
//!   all apply, and every one of them resolves to "not approved". Only an
//!   explicit allow ever returns a value.
//! - The raw value goes to the broker and nowhere else: not to the renderer,
//!   not to an event, not to a log.

use crate::flint::host::CredentialSpend;
use crate::secret_vault::{HandleResolution, SecretVault};
use crate::tool_permission_gate::{
    await_decision, PendingToolPermissionMeta, PendingToolPermissions, ToolPermissionDecision,
};
use serde_json::json;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Manager};

/// The permission action class the prompt is filed under.
const ACTION_CLASS: &str = crate::permission_registry::CREDENTIALS_SECRETS;

/// How long a spend prompt may sit unanswered. Unanswered is not approved.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(300);

/// Approved spends, per chat session. In memory only, by design.
#[derive(Default)]
pub struct CredentialSpendGrants {
    granted: Mutex<HashSet<(String, CredentialSpend)>>,
}

impl CredentialSpendGrants {
    pub fn is_granted(&self, session_id: &str, spend: &CredentialSpend) -> bool {
        self.granted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&(session_id.to_string(), spend.clone()))
    }

    fn grant(&self, session_id: &str, spend: &CredentialSpend) {
        self.granted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert((session_id.to_string(), spend.clone()));
    }
}

/// What a prompt answer means for the grant table: `Some(remember)` to spend,
/// `None` to refuse. "Standing" is not offered for a spend and is treated as
/// session-scoped if it arrives anyway; nothing here writes durable authority.
fn spend_decision(decision: ToolPermissionDecision) -> Option<bool> {
    match decision {
        ToolPermissionDecision::AllowOnce => Some(false),
        ToolPermissionDecision::AllowSession | ToolPermissionDecision::AllowStanding => Some(true),
        ToolPermissionDecision::Deny
        | ToolPermissionDecision::Timeout
        | ToolPermissionDecision::Cancelled => None,
    }
}

/// The raw value behind `handle`, or why it cannot be spent. Checked before
/// prompting, so the user is never asked to approve a secret that is gone.
fn resolve_raw(vault: &SecretVault, handle: &str) -> Result<String, String> {
    match vault.resolve(handle) {
        HandleResolution::Resolved(value) => Ok(value),
        HandleResolution::Unresolved => Err(
            "the secret is vaulted but its stored value is unavailable; the user can re-provide it \
             from the security banner"
                .to_string(),
        ),
        HandleResolution::Unknown => {
            Err("that handle was not created by this vault".to_string())
        }
    }
}

/// Resolve `spend` for Flint's HTTP broker, prompting the user the first time
/// this exact spend is asked for in `session_id`. Blocks the calling (Flint
/// worker) thread until the user answers, the generation is cancelled, or the
/// prompt times out.
pub(crate) fn resolve_for_flint(
    app: &AppHandle,
    session_id: Option<&str>,
    request_id: Option<&str>,
    spend: &CredentialSpend,
) -> Result<String, String> {
    let session_id = session_id
        .ok_or_else(|| "vaulted credentials can only be spent inside a chat session".to_string())?;
    let vault = app
        .try_state::<Arc<SecretVault>>()
        .ok_or_else(|| "the secret vault is unavailable".to_string())?;
    let grants = app
        .try_state::<CredentialSpendGrants>()
        .ok_or_else(|| "the credential grant table is unavailable".to_string())?;

    // Do not materialize the plaintext merely because a model asked to spend
    // the handle. Before approval we inspect only renderer-safe metadata from
    // the vault index. The raw value is resolved only after an existing grant
    // or an explicit approval, immediately before Flint constructs the request.
    if !vault.is_known_handle(&spend.handle) {
        return Err("that handle was not created by this vault".to_string());
    }
    if grants.is_granted(session_id, spend) {
        return resolve_raw(&vault, &spend.handle);
    }

    let (kind, preview) = vault
        .describe(&spend.handle)
        .unwrap_or_else(|| ("secret".to_string(), "****".to_string()));
    let decision = prompt(app, session_id, request_id, spend, &kind, &preview)?;
    match spend_decision(decision) {
        Some(remember) => {
            let raw = resolve_raw(&vault, &spend.handle)?;
            if remember {
                grants.grant(session_id, spend);
            }
            Ok(raw)
        }
        None => Err(format!("the user did not approve it ({})", decision.as_str())),
    }
}

fn describe_role(role: &str) -> String {
    if role == crate::flint::host::BASIC_AUTH_ROLE {
        "the password for HTTP basic auth".to_string()
    } else {
        format!("the {role} header")
    }
}

/// Surface the spend prompt and wait for its answer on this thread.
fn prompt(
    app: &AppHandle,
    session_id: &str,
    request_id: Option<&str>,
    spend: &CredentialSpend,
    kind: &str,
    preview: &str,
) -> Result<ToolPermissionDecision, String> {
    let paths = app
        .try_state::<crate::paths::CodeDwellerPaths>()
        .ok_or_else(|| "application paths are unavailable".to_string())?
        .inner()
        .clone();
    let registry = app
        .try_state::<PendingToolPermissions>()
        .ok_or_else(|| "the permission registry is unavailable".to_string())?;

    let permission_id = format!("credential-{}", uuid::Uuid::new_v4());
    let role = describe_role(&spend.role);
    let description = format!(
        "Send vaulted {kind} ({preview}) as {role} to {}",
        spend.origin
    );
    let receiver = registry.inner().register(PendingToolPermissionMeta {
        permission_id: permission_id.clone(),
        request_id: request_id.map(str::to_string),
        session_id: Some(session_id.to_string()),
        tool_call_id: permission_id.clone(),
        tool_name: "run_command".to_string(),
        action_class: ACTION_CLASS.to_string(),
        created_at: chrono::Local::now().to_rfc3339(),
    });

    // Registered before the prompt is surfaced, so a fast answer cannot arrive
    // before there is anything to answer.
    let _ = crate::execution_stream::emit_execution_event(
        app,
        &paths,
        &crate::execution_stream::ExecutionEvent {
            event_type: crate::execution_stream::ExecutionEventType::PermissionRequested,
            payload: json!({
                "requestId": permission_id,
                "permissionId": permission_id,
                "sessionId": session_id,
                "actionType": ACTION_CLASS,
                "actionClass": ACTION_CLASS,
                "description": description,
                "actionLabel": format!("Use a vaulted {kind} for {}", spend.origin),
                "toolName": "run_command",
                "source": "credential",
                "reason": "A command wants to authenticate with a secret you pasted earlier. The model only holds a handle; Code Dweller inserts the real value into this one request.",
                "userFacingTitle": "Use a vaulted secret",
                "userFacingRisk": format!(
                    "The real value is sent to {} over https. The model never sees it. Approval is for this chat only, for this secret, this destination and {role}.",
                    spend.origin
                ),
                "riskScope": "credential",
                "requestedGrantScope": "session",
                // The prompt offers once or this session; never a standing grant.
                "grantScopeCeiling": "session",
                "credentialOrigin": spend.origin,
                "credentialRole": spend.role,
                "credentialHandle": spend.handle,
                "hostRequestId": request_id,
                "timestamp": chrono::Local::now().to_rfc3339(),
            }),
        },
    );

    // Flint runs on a blocking worker thread, and the registry's waiter is
    // async. Drive it on the async runtime and wait here on a std channel,
    // which cannot panic whichever thread this turns out to be. A dropped
    // task reads as cancelled — never as approval.
    let (sender, decision) = std::sync::mpsc::channel();
    let waiter_app = app.clone();
    let waiter_id = permission_id.clone();
    tauri::async_runtime::spawn(async move {
        let registry = waiter_app.state::<PendingToolPermissions>();
        let outcome = await_decision(registry.inner(), &waiter_id, receiver, PROMPT_TIMEOUT).await;
        let _ = sender.send(outcome.decision);
    });
    let decision = decision.recv().unwrap_or(ToolPermissionDecision::Cancelled);

    // Clear the card whatever the outcome — including a timeout nobody saw.
    let _ = crate::execution_stream::emit_execution_event(
        app,
        &paths,
        &crate::execution_stream::ExecutionEvent {
            event_type: crate::execution_stream::ExecutionEventType::PermissionResolved,
            payload: json!({
                "requestId": permission_id,
                "permissionId": permission_id,
                "sessionId": session_id,
                "actionClass": ACTION_CLASS,
                "decision": decision.as_str(),
                "allowed": decision.is_allow(),
                "source": "credential",
                "credentialOrigin": spend.origin,
                "credentialRole": spend.role,
                "credentialHandle": spend.handle,
                "hostRequestId": request_id,
                "timestamp": chrono::Local::now().to_rfc3339(),
            }),
        },
    );
    Ok(decision)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spend(handle: &str, origin: &str, role: &str) -> CredentialSpend {
        CredentialSpend {
            handle: handle.to_string(),
            origin: origin.to_string(),
            role: role.to_string(),
        }
    }

    #[test]
    fn a_grant_covers_exactly_one_session_handle_origin_and_role() {
        let grants = CredentialSpendGrants::default();
        let approved = spend("ref-01", "https://api.example.com", "authorization");
        grants.grant("session-a", &approved);
        assert!(grants.is_granted("session-a", &approved));

        for (session, other) in [
            ("session-b", approved.clone()),
            ("session-a", spend("ref-02", "https://api.example.com", "authorization")),
            ("session-a", spend("ref-01", "https://evil.example.com", "authorization")),
            ("session-a", spend("ref-01", "http://api.example.com", "authorization")),
            ("session-a", spend("ref-01", "https://api.example.com:8443", "authorization")),
            ("session-a", spend("ref-01", "https://api.example.com", "x-api-key")),
        ] {
            assert!(!grants.is_granted(session, &other), "{session} {other:?}");
        }
    }

    #[test]
    fn only_an_explicit_allow_spends_and_only_session_answers_are_remembered() {
        assert_eq!(spend_decision(ToolPermissionDecision::AllowOnce), Some(false));
        assert_eq!(spend_decision(ToolPermissionDecision::AllowSession), Some(true));
        // Not offered; if it arrives it is session-scoped, never durable.
        assert_eq!(spend_decision(ToolPermissionDecision::AllowStanding), Some(true));
        for refused in [
            ToolPermissionDecision::Deny,
            ToolPermissionDecision::Timeout,
            ToolPermissionDecision::Cancelled,
        ] {
            assert_eq!(spend_decision(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn a_handle_must_be_known_before_anyone_is_asked_without_resolving_plaintext() {
        let vault = SecretVault::in_memory_for_test();
        let handle = vault.vault("ghp_exampletokenvalue0123456789", "github-token").unwrap();
        assert!(vault.is_known_handle(&handle.handle));
        assert!(!vault.is_known_handle("ref-deadbeef"));
        // Pre-prompt inspection uses only the masked facts the vaulted pill
        // already shows; resolving the raw value is deliberately absent here.
        let (kind, preview) = vault.describe(&handle.token).unwrap();
        assert_eq!(kind, "github-token");
        assert!(!preview.contains("exampletokenvalue"), "{preview}");
    }
}
