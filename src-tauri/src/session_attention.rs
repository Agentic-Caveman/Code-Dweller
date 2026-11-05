use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    session_identity::{require_session_id, OwnedEventEnvelope, OwnerIdentity},
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tauri::{AppHandle, Emitter};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AttentionKind {
    WorkCompleted,
    WorkWaiting,
    WorkFailed,
    PermissionRequired,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionRecord {
    pub attention_id: String,
    pub owner: OwnerIdentity,
    pub kind: AttentionKind,
    pub title: String,
    pub body_preview: String,
    pub target_panel: Option<String>,
    pub created_at: String,
    pub read_at: Option<String>,
    pub resolved_at: Option<String>,
}

#[allow(dead_code)]
pub fn append_attention(
    paths: &CodeDwellerPaths,
    record: AttentionRecord,
) -> CommandResult<AttentionRecord> {
    Ok(append_attention_with_status(paths, record)?.0)
}

/// Appends one owner record and reports whether this call created it. The
/// boolean lets event publishers suppress duplicate refresh events during
/// restart replay while retaining the idempotent record result.
pub(crate) fn append_attention_with_status(
    paths: &CodeDwellerPaths,
    mut record: AttentionRecord,
) -> CommandResult<(AttentionRecord, bool)> {
    let session_id = require_session_id(Some(&record.owner.session_id))?;
    let attention_id = record.attention_id.trim();
    if attention_id.is_empty() {
        return Err(CommandError::InvalidInput(
            "attentionId is required".to_string(),
        ));
    }
    record.owner.session_id = session_id.clone();
    record.attention_id = attention_id.to_string();
    record.body_preview = record.body_preview.chars().take(240).collect();
    crate::sessions::mutate_session_attention(paths, &session_id, |records| {
        if let Some(existing) = records
            .iter()
            .find(|existing| existing.attention_id == record.attention_id)
        {
            return Ok((existing.clone(), false));
        }
        records.push(record.clone());
        Ok((record.clone(), true))
    })
}

pub fn mark_attention_read(
    paths: &CodeDwellerPaths,
    session_id: &str,
    attention_id: &str,
) -> CommandResult<bool> {
    let session_id = require_session_id(Some(session_id))?;
    let attention_id = attention_id.trim();
    if attention_id.is_empty() {
        return Err(CommandError::InvalidInput(
            "attentionId is required".to_string(),
        ));
    }
    crate::sessions::mutate_session_attention(paths, &session_id, |records| {
        let Some(record) = records.iter_mut().find(|record| {
            record.attention_id == attention_id && record.owner.session_id == session_id
        }) else {
            return Ok(false);
        };
        if record.read_at.is_some() {
            return Ok(false);
        }
        record.read_at = Some(Local::now().to_rfc3339());
        Ok(true)
    })
}

/// Resolves an owner-scoped attention record. A caller can only resolve a
/// record belonging to the supplied session; mismatched or unknown IDs are a
/// no-op. The updated record is returned so event publishers can deliver the
/// terminal state to the owner session without a second read/modify race.
pub(crate) fn resolve_attention_with_record(
    paths: &CodeDwellerPaths,
    session_id: &str,
    attention_id: &str,
) -> CommandResult<Option<AttentionRecord>> {
    let session_id = require_session_id(Some(session_id))?;
    let attention_id = attention_id.trim();
    if attention_id.is_empty() {
        return Err(CommandError::InvalidInput(
            "attentionId is required".to_string(),
        ));
    }
    crate::sessions::mutate_session_attention(paths, &session_id, |records| {
        let Some(record) = records.iter_mut().find(|record| {
            record.attention_id == attention_id && record.owner.session_id == session_id
        }) else {
            return Ok(None);
        };
        if record.resolved_at.is_none() {
            record.resolved_at = Some(Local::now().to_rfc3339());
        }
        Ok(Some(record.clone()))
    })
}

pub fn list_unread_attention(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Vec<AttentionRecord>> {
    let session_id = require_session_id(Some(session_id))?;
    Ok(crate::sessions::read_session_attention(paths, &session_id)?
        .into_iter()
        .filter(|record| {
            record.owner.session_id == session_id
                && record.read_at.is_none()
                && record.resolved_at.is_none()
        })
        .collect())
}

#[tauri::command]
pub fn session_attention_list(
    paths: tauri::State<'_, CodeDwellerPaths>,
    session_id: String,
) -> CommandResult<Vec<AttentionRecord>> {
    list_unread_attention(paths.inner(), &session_id)
}

/// Batched form of [`session_attention_list`] for seeding every known session at
/// once.
///
/// The chat surface seeds unread state across the whole session list, which it
/// used to do with one invoke per session. On a long-lived install that is a
/// fan-out of hundreds of concurrent IPC round-trips -- observed at 216 sessions
/// -- re-issued every time the session list is rebuilt. The per-session reads are
/// cheap; the round-trips were not.
///
/// An unreadable session yields an empty list rather than failing the batch: the
/// per-session call sites already tolerated that individually, and one session
/// deleted mid-refresh must not blank out attention state for all the others.
#[tauri::command]
pub fn session_attention_list_many(
    paths: tauri::State<'_, CodeDwellerPaths>,
    session_ids: Vec<String>,
) -> CommandResult<HashMap<String, Vec<AttentionRecord>>> {
    Ok(list_unread_attention_many(paths.inner(), session_ids))
}

pub fn list_unread_attention_many(
    paths: &CodeDwellerPaths,
    session_ids: Vec<String>,
) -> HashMap<String, Vec<AttentionRecord>> {
    let mut listed = HashMap::with_capacity(session_ids.len());
    for session_id in session_ids {
        let records = list_unread_attention(paths, &session_id).unwrap_or_default();
        listed.insert(session_id, records);
    }
    listed
}

#[tauri::command]
pub fn session_attention_read(
    paths: tauri::State<'_, CodeDwellerPaths>,
    session_id: String,
    attention_id: String,
) -> CommandResult<bool> {
    mark_attention_read(paths.inner(), &session_id, &attention_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn test_paths(label: &str) -> (tempfile::TempDir, CodeDwellerPaths) {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"),
            format!("attention-{label}"),
            root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        (root, paths)
    }

    fn seed_session(paths: &CodeDwellerPaths, session_id: &str) {
        let path = paths.sessions.join(format!("{session_id}.json"));
        let raw = serde_json::json!({
            "sessionId": session_id,
            "createdAt": "2026-08-09T00:00:00Z",
            "updatedAt": "2026-08-09T00:00:00Z",
            "messages": [],
            "title": "Attention test",
            "interactionMode": "caveman"
        });
        fs::write(path, serde_json::to_string(&raw).unwrap()).unwrap();
    }

    fn owner(session_id: &str) -> OwnerIdentity {
        OwnerIdentity {
            session_id: session_id.to_string(),
            project_id: None,
            request_id: Some("request-a".to_string()),
            run_id: None,
            subagent_id: None,
            server_id: None,
            parent_session_id: None,
        }
    }

    fn record(session_id: &str, attention_id: &str) -> AttentionRecord {
        AttentionRecord {
            attention_id: attention_id.to_string(),
            owner: owner(session_id),
            kind: AttentionKind::WorkCompleted,
            title: "Completed".to_string(),
            body_preview: "done".to_string(),
            target_panel: Some("agents".to_string()),
            created_at: "2026-08-09T00:00:00Z".to_string(),
            read_at: None,
            resolved_at: None,
        }
    }

    #[test]
    fn append_is_idempotent_and_bounds_unicode_preview() {
        let (_root, paths) = test_paths("idempotent");
        seed_session(&paths, "sess-a");
        let mut input = record("sess-a", "attention-a");
        input.body_preview = "🙂".repeat(300);

        let first = append_attention(&paths, input.clone()).unwrap();
        assert_eq!(first.body_preview.chars().count(), 240);
        let replay = append_attention(&paths, input).unwrap();
        assert_eq!(replay, first);
        assert_eq!(list_unread_attention(&paths, "sess-a").unwrap(), vec![first]);
    }

    #[test]
    fn batched_listing_matches_per_session_listing_and_tolerates_unknown_sessions() {
        let (_root, paths) = test_paths("batch");
        seed_session(&paths, "sess-a");
        seed_session(&paths, "sess-b");
        let a = append_attention(&paths, record("sess-a", "attention-a")).unwrap();
        let b = append_attention(&paths, record("sess-b", "attention-b")).unwrap();

        let listed = list_unread_attention_many(
            &paths,
            vec![
                "sess-a".to_string(),
                "sess-b".to_string(),
                // A session deleted mid-refresh must not blank out the others.
                "sess-missing".to_string(),
            ],
        );

        assert_eq!(listed.len(), 3);
        assert_eq!(listed["sess-a"], vec![a]);
        assert_eq!(listed["sess-b"], vec![b]);
        assert!(listed["sess-missing"].is_empty());
        // The batch is a pure fan-in: each entry equals its per-session result.
        for session_id in ["sess-a", "sess-b"] {
            assert_eq!(listed[session_id], list_unread_attention(&paths, session_id).unwrap());
        }
    }

    #[test]
    fn append_status_distinguishes_first_delivery_from_replay() {
        let (_root, paths) = test_paths("status");
        seed_session(&paths, "sess-a");
        let input = record("sess-a", "attention-status");

        let (first, first_new) = append_attention_with_status(&paths, input.clone()).unwrap();
        let (replay, replay_new) = append_attention_with_status(&paths, input).unwrap();

        assert!(first_new);
        assert!(!replay_new);
        assert_eq!(first, replay);
    }

    #[test]
    fn read_acknowledgement_is_scoped_to_the_owner_session() {
        let (_root, paths) = test_paths("read-scope");
        seed_session(&paths, "sess-a");
        seed_session(&paths, "sess-b");
        append_attention(&paths, record("sess-a", "attention-a")).unwrap();
        append_attention(&paths, record("sess-b", "attention-b")).unwrap();

        assert!(mark_attention_read(&paths, "sess-a", "attention-a").unwrap());
        assert!(list_unread_attention(&paths, "sess-a").unwrap().is_empty());
        assert_eq!(list_unread_attention(&paths, "sess-b").unwrap().len(), 1);
    }

    #[test]
    fn resolution_is_scoped_and_removes_permission_attention_from_unread() {
        let (_root, paths) = test_paths("resolve");
        seed_session(&paths, "sess-a");
        seed_session(&paths, "sess-b");
        append_attention(&paths, record("sess-a", "permission-a")).unwrap();
        append_attention(&paths, record("sess-b", "permission-b")).unwrap();

        assert!(resolve_attention_with_record(&paths, "sess-a", "permission-a")
            .unwrap()
            .is_some());
        assert!(list_unread_attention(&paths, "sess-a").unwrap().is_empty());
        assert_eq!(list_unread_attention(&paths, "sess-b").unwrap().len(), 1);
        assert!(resolve_attention_with_record(&paths, "sess-b", "permission-a")
            .unwrap()
            .is_none());
    }

    #[test]
    fn missing_or_unreadable_owner_does_not_create_an_attention_record() {
        let (_root, paths) = test_paths("write-failure");
        assert!(append_attention(&paths, record("sess-missing", "attention-missing")).is_err());

        let target = paths.sessions.join("sess-broken.json");
        fs::create_dir_all(&target).unwrap();
        assert!(append_attention(&paths, record("sess-broken", "attention-broken")).is_err());
    }
}

// ---------------------------------------------------------------------------
// Attention events.
//
// These lived in the workflow coordinator only because it was the first thing
// that raised attention. Attention itself is a session concern, so the event
// belongs next to the record it carries.
// ---------------------------------------------------------------------------

pub(crate) const SESSION_ATTENTION_UPDATED_EVENT: &str = "session-attention-updated";

pub(crate) fn session_attention_envelope(
    record: &AttentionRecord,
) -> OwnedEventEnvelope<AttentionRecord> {
    OwnedEventEnvelope {
        message_id: record.attention_id.clone(),
        correlation_id: record
            .owner
            .request_id
            .clone()
            .unwrap_or_else(|| record.attention_id.clone()),
        causation_id: record.owner.run_id.clone(),
        owner: record.owner.clone(),
        occurred_at: record.created_at.clone(),
        payload: record.clone(),
    }
}


pub(crate) fn emit_session_attention_updated(
    app: &AppHandle,
    record: &AttentionRecord,
) -> CommandResult<()> {
    app.emit(
        SESSION_ATTENTION_UPDATED_EVENT,
        session_attention_envelope(record),
    )
    .map_err(|error| crate::commands::CommandError::EventEmitFailed(error.to_string()))
}

