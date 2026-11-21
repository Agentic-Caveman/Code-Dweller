use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceEvent {
    pub execution_id: String,
    pub sequence: u64,
    pub kind: String,
    pub fields: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationIdentity {
    pub id: String,
    pub parent_id: Option<String>,
}

impl OperationIdentity {
    pub fn new(id: impl Into<String>, parent_id: Option<String>) -> Self {
        Self {
            id: id.into(),
            parent_id,
        }
    }

    pub fn child(&self, component: impl AsRef<str>) -> Self {
        Self::new(
            format!("{}/{}", self.id, component.as_ref()),
            Some(self.id.clone()),
        )
    }

    pub fn attach(&self, event: &mut EvidenceEvent) {
        event.fields.insert("operationId".into(), Value::String(self.id.clone()));
        event.fields.insert(
            "parentOperationId".into(),
            self.parent_id.clone().map(Value::String).unwrap_or(Value::Null),
        );
    }
}
