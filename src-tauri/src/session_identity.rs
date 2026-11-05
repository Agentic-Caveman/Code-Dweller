use crate::commands::{CommandError, CommandResult};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OwnerIdentity {
    pub session_id: String,
    pub project_id: Option<String>,
    pub request_id: Option<String>,
    pub run_id: Option<String>,
    pub subagent_id: Option<String>,
    pub server_id: Option<String>,
    /// B2: for run-owned records, the parent (CAVEMAN) session the run was
    /// delegated from. This is routing/identity metadata, not ownership: the
    /// permission itself remains owned by `session_id` (the run session).
    /// Written only by trusted backend code; absent on records from before
    /// the field existed and on non-run records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedEventEnvelope<T> {
    pub message_id: String,
    pub correlation_id: String,
    pub causation_id: Option<String>,
    pub owner: OwnerIdentity,
    pub occurred_at: String,
    pub payload: T,
}

pub fn require_session_id(session_id: Option<&str>) -> CommandResult<String> {
    let session_id = session_id
        .map(str::trim)
        .filter(|session_id| !session_id.is_empty())
        .ok_or_else(|| CommandError::InvalidInput("sessionId is required".to_string()))?;
    Ok(session_id.to_string())
}

#[cfg(test)]
mod tests {
    use super::{require_session_id, OwnerIdentity};
    use crate::commands::CommandError;

    #[test]
    fn owner_identity_serializes_stable_keys() {
        let owner = OwnerIdentity {
            session_id: "session-a".into(),
            project_id: Some("project-a".into()),
            request_id: Some("request-a".into()),
            run_id: None,
            subagent_id: None,
            server_id: None,
            parent_session_id: None,
        };
        let value = serde_json::to_value(owner).unwrap();
        assert_eq!(value["sessionId"], "session-a");
        assert_eq!(value["projectId"], "project-a");
        assert_eq!(value["requestId"], "request-a");
    }

    /// B2: the routing field is additive. Records persisted before it existed
    /// (without `parentSessionId`) still deserialize, and the field round-trips.
    #[test]
    fn parent_session_id_is_backward_compatible() {
        let legacy = serde_json::json!({
            "sessionId": "session-a",
            "projectId": null,
            "requestId": null,
            "runId": null,
            "subagentId": null,
            "serverId": null,
        });
        let owner: OwnerIdentity = serde_json::from_value(legacy).unwrap();
        assert_eq!(owner.parent_session_id, None);

        let owner = OwnerIdentity {
            session_id: "run-session".into(),
            project_id: None,
            request_id: None,
            run_id: Some("run-session".into()),
            subagent_id: Some("run-session".into()),
            server_id: None,
            parent_session_id: Some("caveman-session".into()),
        };
        let value = serde_json::to_value(&owner).unwrap();
        assert_eq!(value["parentSessionId"], "caveman-session");
        let round: OwnerIdentity = serde_json::from_value(value).unwrap();
        assert_eq!(round.parent_session_id.as_deref(), Some("caveman-session"));
    }

    #[test]
    fn blank_session_owner_is_rejected() {
        assert!(matches!(
            require_session_id(Some("  ")),
            Err(CommandError::InvalidInput(_))
        ));
        assert!(matches!(
            require_session_id(None),
            Err(CommandError::InvalidInput(_))
        ));
    }
}
