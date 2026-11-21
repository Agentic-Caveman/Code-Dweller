//! Conversation-bound references to the existing decision authorities. The
//! mapping is intentionally process-local: restart expires old waiter aliases.
use crate::{commands::{CommandError, CommandResult}, paths::CodeDwellerPaths,
    messaging_control::{self, BridgePrincipal, BridgeRoute}, flint_host::{self, ProgramPrompt},
    permissions::{self, PermissionBrokerState, PermissionRespondInput, PermissionResponseDecision},
    plan_gate::{PendingPlanDecisions, PlanDecision, PlanRespondOutcome}};
use serde::Serialize;
use std::{collections::HashMap, fs, sync::{LazyLock, Mutex}};
use tauri::{AppHandle, Manager};

#[derive(Debug, Clone, Serialize)]
enum Target {
    Program(ProgramPrompt),
    DesktopRequired { id: String, session: String, description: String },
    Permission { id: String, session: String, description: String },
    Plan { id: String, session: String, revision: u32, markdown: String },
}
#[derive(Clone)]
struct Reference { principal: BridgePrincipal, target: Target, reviewed: bool, at: i64 }
static REFERENCES: LazyLock<Mutex<HashMap<String, Reference>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
// Serializes remote decisions; underlying authorities arbitrate desktop races.
static RESOLVE_LOCK: Mutex<()> = Mutex::new(());

fn failed(text: impl Into<String>) -> CommandError { CommandError::MessagingFailed(text.into()) }
fn target_session(target: &Target) -> Option<&str> {
    match target {
        Target::Program(p) => p.session_id.as_deref(),
        Target::Permission { session, .. } | Target::Plan { session, .. } | Target::DesktopRequired { session, .. } => Some(session),
    }
}
fn identity(target: &Target) -> String { serde_json::to_string(target).expect("decision serializes") }
fn reference_matches(reference: &Reference, principal: &BridgePrincipal, current: &Target) -> bool {
    reference.principal == *principal && identity(&reference.target) == identity(current)
}

fn permission_supported(action: &str) -> bool {
    permissions::grant_key_definition(action).is_some_and(|d| d.kind == crate::permission_registry::PermissionKind::Capability
        || d.key == crate::permission_registry::UNCONTAINED_EXECUTION)
        || crate::permission_registry::migrate_legacy_capability(action).is_some()
}

fn pending(app: &AppHandle, paths: &CodeDwellerPaths, route: &BridgeRoute) -> CommandResult<Vec<Target>> {
    let mut targets = Vec::new();
    for program in flint_host::refresh_program_prompts(app, false) {
        if let Some(session) = program.session_id.as_deref() {
            if messaging_control::can_access_session(paths, route, session)? {
                if messaging_control::can_approve_programs(paths, route)? {
                    targets.push(Target::Program(program));
                } else {
                    targets.push(Target::DesktopRequired { id: program.request_id.clone(), session: session.into(),
                        description: format!("Program {} needs desktop authorization. Your sender grant does not allow installation-wide program approval. The desktop owner can resolve it or explicitly grant program approval in Messaging Bridges.", program.command) });
                }
            }
        }
    }
    for p in app.state::<PermissionBrokerState>().pending_views() {
        let Some(session) = p.session_id else { continue; };
        if !messaging_control::can_access_session(paths, route, &session)? { continue; }
        if permission_supported(&p.action_type) {
            targets.push(Target::Permission { id: p.request_id, session, description: p.description });
        } else {
            targets.push(Target::DesktopRequired { id: p.request_id, session,
                description: format!("Protected or unclassified permission ({}) requires desktop review. {}", p.action_type, p.description) });
        }
    }
    for meta in app.state::<PendingPlanDecisions>().pending_metas() {
        let Some(session) = meta.session_id else { continue; };
        if !messaging_control::can_access_session(paths, route, &session)? { continue; }
        let markdown = fs::read_to_string(crate::plan_gate::plans_dir(paths).join(format!("{}.md", meta.plan_id)))
            .map_err(|_| failed("Plan review content unavailable; use the desktop"))?;
        targets.push(Target::Plan { id: meta.plan_id, session, revision: meta.revision, markdown });
    }
    Ok(targets)
}

fn alias(principal: &BridgePrincipal, target: Target) -> CommandResult<String> {
    let mut references = REFERENCES.lock().map_err(|_| failed("Decision reference lock unavailable"))?;
    let at = chrono::Utc::now().timestamp();
    references.retain(|_, r| at - r.at < 86_400);
    if let Some((id, _)) = references.iter().find(|(_, r)| reference_matches(r, principal, &target)) { return Ok(id.clone()); }
    let id = loop {
        let candidate = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        if !references.contains_key(&candidate) { break candidate; }
    };
    references.insert(id.clone(), Reference { principal: principal.clone(), target, reviewed: false, at });
    Ok(id)
}

fn review(target: &Target, id: &str) -> String {
    match target {
        Target::Program(p) => format!("Program {} approval [{id}]\nSession: {}\n{}\nPath: {}\nSHA-256: {}\nScope: installation-wide; other sessions using this program may resume.\n/approve {id}\n/deny {id} <reason> (permanent program denial)\n/dismiss {id}\nMissing/unreadable programs require desktop repair.",
            p.command, p.session_id.as_deref().unwrap_or("unknown"), p.detail,
            p.path.as_deref().unwrap_or("not found"), p.sha256.as_deref().unwrap_or("unavailable")),
        Target::Permission { session, description, .. } => format!("Permission [{id}]\nSession: {session}\n{description}\n/approve {id} (once)\n/allow-session {id}\n/deny {id}"),
        Target::DesktopRequired { session, description, .. } => format!("Desktop action required [{id}]\nSession: {session}\n{description}\n/interrupt can stop your selected session; /requests recovers current state."),
        Target::Plan { session, revision, .. } => format!("Plan review [{id}]\nSession: {session} · revision {revision}\nRead the full plan with /plan {id}\n/accept-plan {id}\n/request-changes {id} <note>\n/cancel-plan {id}"),
    }
}

pub(crate) fn summaries(app: &AppHandle, paths: &CodeDwellerPaths, route: &BridgeRoute) -> CommandResult<Vec<(String, String)>> {
    pending(app, paths, route)?.into_iter().map(|target| {
        let id = alias(&route.principal, target.clone())?;
        Ok((id.clone(), review(&target, &id)))
    }).collect()
}

/// Called only after complete provider delivery, not when text is generated.
pub(crate) fn mark_reviewed(id: &str, principal: &BridgePrincipal) {
    if let Ok(mut refs) = REFERENCES.lock() {
        if let Some(reference) = refs.get_mut(id).filter(|r| r.principal == *principal && matches!(r.target, Target::Program(_))) { reference.reviewed = true; }
    }
}

pub(crate) fn delivered_reviews(principal: &BridgePrincipal, command: &str, text: &str) {
    if let Ok(mut refs) = REFERENCES.lock() {
        for (id, reference) in refs.iter_mut().filter(|(_, r)| r.principal == *principal) {
            let full_review = match &reference.target {
                Target::Program(_) => command == "/requests" && text.contains(&review(&reference.target, id)),
                Target::Plan { markdown, .. } => command == format!("/plan {id}") && text == format!("Plan [{id}]\n{markdown}"),
                Target::Permission { .. } | Target::DesktopRequired { .. } => false,
            };
            if full_review { reference.reviewed = true; }
        }
    }
}

pub(crate) fn review_delivery_allowed(app: &AppHandle, paths: &CodeDwellerPaths, route: &BridgeRoute, reference_id: Option<&str>, command: Option<&str>, text: &str) -> bool {
    let included = REFERENCES.lock().map(|refs| refs.iter().filter(|(id, reference)| reference.principal == route.principal &&
        (reference_id == Some(id.as_str()) || (command == Some("/requests") && text.contains(&review(&reference.target, id)))
            || command == Some(format!("/plan {id}").as_str())))
        .map(|(_, reference)| reference.target.clone()).collect::<Vec<_>>()).unwrap_or_default();
    if included.is_empty() {
        return reference_id.is_none() && (text.starts_with("Could not process that command:")
            || command.is_none_or(|cmd| !cmd.starts_with("/plan ") && (cmd != "/requests" || text == "No pending decisions in the connected session.")));
    }
    let Ok(current) = pending(app, paths, route) else { return false; };
    included.iter().all(|target| current.iter().any(|candidate| identity(candidate) == identity(target)))
}

pub(crate) fn attention(app: &AppHandle, paths: &CodeDwellerPaths, route: &BridgeRoute) -> CommandResult<Vec<(String, String)>> {
    pending(app, paths, route)?.into_iter().filter(|target| target_session(target)
        .is_some_and(|session| messaging_control::run_descends_from(paths, session, &route.session_id)))
        .map(|target| { let id = alias(&route.principal, target.clone())?; Ok((id.clone(), review(&target, &id))) }).collect()
}

pub(crate) fn handle_command(app: &AppHandle, paths: &CodeDwellerPaths, receipt: &str, text: &str) -> CommandResult<String> {
    let route = messaging_control::verified_route(paths, receipt)?;
    let mut words = text.split_whitespace();
    let command = words.next().unwrap_or("").to_ascii_lowercase();
    if command == "/requests" {
        let views = summaries(app, paths, &route)?;
        return Ok(if views.is_empty() { "No pending decisions in the connected session.".into() }
            else { views.into_iter().map(|(_, text)| text).collect::<Vec<_>>().join("\n\n") });
    }
    let id = words.next().ok_or_else(|| failed("Use /requests, then provide the exact reference from its message."))?;
    let reference = REFERENCES.lock().map_err(|_| failed("Decision reference lock unavailable"))?.get(id).cloned()
        .ok_or_else(|| failed("Unknown/expired reference. Use /requests."))?;
    if reference.principal != route.principal { return Err(failed("This reference belongs to a different sender or conversation")); }
    if !target_session(&reference.target).is_some_and(|session| messaging_control::can_access_session(paths, &route, session).unwrap_or(false)) {
        return Err(failed("Access to this decision was revoked"));
    }
    let _guard = RESOLVE_LOCK.lock().map_err(|_| failed("Decision resolution lock unavailable"))?;
    let current = pending(app, paths, &route)?.into_iter().find(|target| identity(target) == identity(&reference.target))
        .ok_or_else(|| failed("Decision closed or changed. Use /requests for its current state."))?;
    let note = words.collect::<Vec<_>>().join(" ");
    if command == "/plan" {
        return match current { Target::Plan { markdown, .. } => Ok(format!("Plan [{id}]\n{markdown}")), _ => Err(failed("This is not a plan request")) };
    }
    let resolved = match &current {
        Target::DesktopRequired { .. } => return Err(failed("This request requires a desktop owner or an explicit program-approval grant.")),
        Target::Program(p) => {
            if !messaging_control::can_approve_programs(paths, &route)? { return Err(failed("Program approval is not granted")); }
            if !reference.reviewed { return Err(failed("Full executable review has not been delivered. Use /requests.")); }
            if !matches!(command.as_str(), "/approve" | "/deny" | "/dismiss") { return Err(failed("Use /approve, /deny, or /dismiss for a program")); }
            flint_host::resolve_reviewed_program(app.clone(), paths, p, command.trim_start_matches('/'), Some(&note))?
        }
        Target::Permission { id: request_id, session, .. } => {
            let decision = match command.as_str() { "/approve" | "/allow" => PermissionResponseDecision::Allow,
                "/allow-session" => PermissionResponseDecision::Session, "/deny" => PermissionResponseDecision::Deny,
                _ => return Err(failed("Use /approve, /allow-session or /deny for a permission")) };
            permissions::permission_respond(app.clone(), app.state(), app.state(), app.state(), PermissionRespondInput {
                request_id: request_id.clone(), session_id: Some(session.clone()), decision, context: (!note.is_empty()).then_some(note),
            })?.success
        }
        Target::Plan { id: plan_id, session, revision, .. } => {
            if !reference.reviewed && command == "/accept-plan" { return Err(failed("Fetch the complete plan with /plan <reference> before accepting.")); }
            let decision = match command.as_str() { "/accept-plan" => PlanDecision::Accepted,
                "/request-changes" if !note.is_empty() => PlanDecision::Rejected { note: Some(note) },
                "/cancel-plan" => PlanDecision::Cancelled,
                _ => return Err(failed("Use /accept-plan, /request-changes <reference> <note>, or /cancel-plan")) };
            matches!(app.state::<PendingPlanDecisions>().respond_for_session_revision(plan_id, session, Some(*revision), decision), PlanRespondOutcome::Resolved(_))
        }
    };
    let event = crate::execution_stream::ExecutionEvent {
        event_type: crate::execution_stream::ExecutionEventType::SlashRuntimeEvent,
        payload: serde_json::json!({
            "phase": if resolved { "state_changed" } else { "refused" }, "transport": "bridge",
            "command": command, "canonicalCommand": command, "sessionId": target_session(&current),
            "operatorId": route.principal.sender_id, "bridgeConversationId": route.principal.chat_id,
            "allowed": true, "outcome": if resolved { "decision_resolved" } else { "already_resolved" },
            "metadata": { "bridge": route.principal.bridge, "reference": id },
        }),
    };
    if resolved {
        if let Target::Plan { id, session, revision, .. } = &current {
            crate::messaging_delivery::notify_status(app, session, &format!("plan-resolved:{id}:{revision}"),
                "The plan decision was resolved. Use /status for the owning session's current state.");
        }
    }
    let recorded = crate::execution_stream::emit_execution_event(app, paths, &event).is_ok();
    let mut reply = if resolved { format!("Decision [{id}] resolved. The owning session will continue according to that decision.") }
        else { format!("Decision [{id}] has already closed; no action repeated.") };
    if !recorded { reply.push_str(" Local runtime evidence could not be recorded; check the desktop logs."); }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn references_bind_sender_chat_and_plan_revision() {
        let principal = BridgePrincipal { bridge: crate::messaging::MessagingBridgeId::Discord, sender_id: "123".into(), chat_id: "chat".into() };
        let target = Target::Plan { id: "plan".into(), session: "session".into(), revision: 1, markdown: "review".into() };
        let reference = Reference { principal: principal.clone(), target: target.clone(), reviewed: true, at: 0 };
        assert!(reference_matches(&reference, &principal, &target));
        let mut other = principal.clone(); other.sender_id = "456".into();
        assert!(!reference_matches(&reference, &other, &target));
        other = principal.clone(); other.chat_id = "elsewhere".into();
        assert!(!reference_matches(&reference, &other, &target));
        let changed = Target::Plan { id: "plan".into(), session: "session".into(), revision: 2, markdown: "review".into() };
        assert!(!reference_matches(&reference, &principal, &changed));
    }
    #[test]
    fn a_plan_summary_cannot_mark_a_full_plan_as_reviewed() {
        let principal = BridgePrincipal { bridge: crate::messaging::MessagingBridgeId::Telegram, sender_id: "plan-test".into(), chat_id: "chat".into() };
        let target = Target::Plan { id: "plan".into(), session: "session".into(), revision: 1, markdown: "full plan".into() };
        let id = alias(&principal, target.clone()).unwrap();
        mark_reviewed(&id, &principal);
        assert!(!REFERENCES.lock().unwrap()[&id].reviewed);
        delivered_reviews(&principal, "/requests", &review(&target, &id));
        assert!(!REFERENCES.lock().unwrap()[&id].reviewed);
        delivered_reviews(&principal, &format!("/plan {id}"), &format!("Plan [{id}]\nfull plan"));
        assert!(REFERENCES.lock().unwrap()[&id].reviewed);
    }
    #[test]
    fn protected_policy_and_unknown_permissions_require_desktop_review() {
        assert!(permission_supported("run"));
        assert!(permission_supported("uncontained_execution"));
        assert!(permission_supported("write|cwd:workspace|cmd:edit"));
        assert!(permission_supported("action:read-file"));
        assert!(!permission_supported("permission_control_mutation"));
        assert!(!permission_supported("protected:code-dweller-config"));
        assert!(!permission_supported("host_persistence"));
        assert!(!permission_supported("unknown_future_action"));
    }
}
