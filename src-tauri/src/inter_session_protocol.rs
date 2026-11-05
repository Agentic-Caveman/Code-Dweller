use crate::session_identity::OwnerIdentity;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InterSessionEnvelope {
    pub message_id: String,
    pub source_session_id: String,
    pub target_session_id: String,
    pub correlation_id: String,
    pub causation_id: Option<String>,
    pub kind: String,
    pub payload: Value,
    pub sent_at: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ResourceClaimLease {
    pub claim_id: String,
    pub project_id: String,
    pub owner: OwnerIdentity,
    pub paths: Vec<String>,
    pub mode: String,
    pub base_revision: String,
    pub expires_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtocolValidationError {
    Missing(&'static str),
    SameSession,
    EmptyPaths,
}

impl fmt::Display for ProtocolValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(field) => write!(formatter, "{field} is required"),
            Self::SameSession => write!(formatter, "source and target sessions must differ"),
            Self::EmptyPaths => write!(formatter, "resource claim must contain at least one path"),
        }
    }
}

impl std::error::Error for ProtocolValidationError {}

impl InterSessionEnvelope {
    pub fn validate(&self) -> Result<(), ProtocolValidationError> {
        if self.message_id.trim().is_empty() { return Err(ProtocolValidationError::Missing("messageId")); }
        if self.source_session_id.trim().is_empty() { return Err(ProtocolValidationError::Missing("sourceSessionId")); }
        if self.target_session_id.trim().is_empty() { return Err(ProtocolValidationError::Missing("targetSessionId")); }
        if self.source_session_id == self.target_session_id { return Err(ProtocolValidationError::SameSession); }
        if self.correlation_id.trim().is_empty() { return Err(ProtocolValidationError::Missing("correlationId")); }
        if self.kind.trim().is_empty() { return Err(ProtocolValidationError::Missing("kind")); }
        if self.sent_at.trim().is_empty() { return Err(ProtocolValidationError::Missing("sentAt")); }
        Ok(())
    }
}

impl ResourceClaimLease {
    pub fn validate(&self) -> Result<(), ProtocolValidationError> {
        if self.claim_id.trim().is_empty() { return Err(ProtocolValidationError::Missing("claimId")); }
        if self.project_id.trim().is_empty() { return Err(ProtocolValidationError::Missing("projectId")); }
        if self.owner.session_id.trim().is_empty() { return Err(ProtocolValidationError::Missing("owner.sessionId")); }
        if self.paths.is_empty() || self.paths.iter().any(|path| path.trim().is_empty()) { return Err(ProtocolValidationError::EmptyPaths); }
        if self.mode.trim().is_empty() { return Err(ProtocolValidationError::Missing("mode")); }
        if self.base_revision.trim().is_empty() { return Err(ProtocolValidationError::Missing("baseRevision")); }
        if self.expires_at.trim().is_empty() { return Err(ProtocolValidationError::Missing("expiresAt")); }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{InterSessionEnvelope, ProtocolValidationError, ResourceClaimLease};
    use crate::session_identity::OwnerIdentity;
    use serde_json::{json, Value};

    fn owner() -> OwnerIdentity {
        OwnerIdentity { session_id: "session-a".into(), project_id: Some("project-a".into()), request_id: None, run_id: None, subagent_id: None, server_id: None, parent_session_id: None }
    }

    #[test]
    fn envelope_is_data_only_and_round_trips() {
        let envelope = InterSessionEnvelope { message_id: "message-1".into(), source_session_id: "session-a".into(), target_session_id: "session-b".into(), correlation_id: "corr-1".into(), causation_id: None, kind: "status".into(), payload: json!({ "text": "hello" }), sent_at: "2026-08-09T00:00:00Z".into() };
        envelope.validate().unwrap();
        let value = serde_json::to_value(&envelope).unwrap();
        assert_eq!(value["sourceSessionId"], "session-a");
        assert_eq!(serde_json::from_value::<InterSessionEnvelope>(value).unwrap(), envelope);
    }

    #[test]
    fn envelope_rejects_self_delivery() {
        let envelope = InterSessionEnvelope { message_id: "message-1".into(), source_session_id: "session-a".into(), target_session_id: "session-a".into(), correlation_id: "corr-1".into(), causation_id: None, kind: "status".into(), payload: Value::Null, sent_at: "now".into() };
        assert_eq!(envelope.validate(), Err(ProtocolValidationError::SameSession));
    }

    #[test]
    fn resource_claim_round_trips_and_requires_paths() {
        let lease = ResourceClaimLease { claim_id: "claim-1".into(), project_id: "project-a".into(), owner: owner(), paths: vec!["src/lib.rs".into()], mode: "exclusive".into(), base_revision: "git:abc".into(), expires_at: "2026-08-09T01:00:00Z".into() };
        lease.validate().unwrap();
        let value = serde_json::to_value(&lease).unwrap();
        assert_eq!(value["owner"]["sessionId"], "session-a");
        assert_eq!(serde_json::from_value::<ResourceClaimLease>(value).unwrap(), lease);
        let empty = ResourceClaimLease { paths: vec![], ..lease };
        assert_eq!(empty.validate(), Err(ProtocolValidationError::EmptyPaths));
    }
}
