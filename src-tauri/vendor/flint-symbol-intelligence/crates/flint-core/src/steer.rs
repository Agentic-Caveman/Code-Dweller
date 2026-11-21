use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Steer {
    pub kind: String,
    pub command: Option<String>,
    pub details: BTreeMap<String, String>,
}

impl Steer {
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            command: None,
            details: BTreeMap::new(),
        }
    }

    pub fn command(mut self, command: impl Into<String>) -> Self {
        self.command = Some(command.into());
        self
    }

    pub fn detail(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.details.insert(key.into(), value.into());
        self
    }
}
