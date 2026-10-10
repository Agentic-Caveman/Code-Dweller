use serde_json::{Map, Value};
use std::fmt;

/// v3 (four-mode plan §11, F1): ordinary sessions carry an explicit
/// backend-owned `workspacePolicy`.
pub const SESSION_SCHEMA_VERSION: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionMigrationError {
    NotAnObject,
    FutureVersion(u32),
    MissingSessionId,
}

impl fmt::Display for SessionMigrationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAnObject => write!(formatter, "session record must be an object"),
            Self::FutureVersion(version) => write!(formatter, "session schema {version} is newer than supported {SESSION_SCHEMA_VERSION}"),
            Self::MissingSessionId => write!(formatter, "session record is missing sessionId"),
        }
    }
}

impl std::error::Error for SessionMigrationError {}

#[derive(Debug, Clone, PartialEq)]
pub struct MigrationOutcome {
    pub value: Value,
    pub changed: bool,
}

fn stable_project_id(workspace_root: &str) -> String {
    let mut hash: u32 = 0x811c9dc5;
    for byte in workspace_root.trim().replace('\\', "/").as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x01000193);
    }
    format!("project-{hash:08x}")
}

fn move_key(object: &mut Map<String, Value>, from: &str, to: &str) -> bool {
    if object.contains_key(to) {
        return false;
    }
    let Some(value) = object.remove(from) else {
        return false;
    };
    object.insert(to.to_string(), value);
    true
}

fn string_value(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key).and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty()).map(str::to_string)
}

/// v2 → v3: give an ordinary session that predates the four-mode policy its
/// explicit compatibility policy (Main OFF / Subagents ON) as data, never as a
/// read-time default. A session with project history (a root, takeover
/// custody, or delegated runs) is recorded as already bound, so its flags stay
/// frozen for that workspace epoch. An existing `workspacePolicy` key — even a
/// future, corrupt, or null one — is never reinterpreted or replaced; delegated
/// runs never own a policy.
fn migrate_workspace_policy_v3(object: &mut Map<String, Value>) -> bool {
    if object.contains_key("workspacePolicy") || object.get("run").is_some_and(|run| !run.is_null()) {
        return false;
    }
    let has_project_history = string_value(object, "workspaceRoot").is_some()
        || string_value(object, "activeTakeoverRunId").is_some()
        || object
            .get("subagentOrdinals")
            .and_then(Value::as_object)
            .is_some_and(|ordinals| !ordinals.is_empty());
    object.insert(
        "workspacePolicy".to_string(),
        crate::workspace_assignment::migrated_compatibility_policy_value(has_project_history),
    );
    true
}

fn normalize_permission_mode(object: &mut Map<String, Value>) -> bool {
    let normalized = object
        .get("permissionMode")
        .and_then(Value::as_str)
        .map(crate::boot::normalize_permission_mode)
        .unwrap_or_else(|| "ask".to_string());
    let changed = object.get("permissionMode").and_then(Value::as_str) != Some(normalized.as_str());
    object.insert("permissionMode".to_string(), Value::String(normalized));
    changed
}

fn migrate_retired_viewport_panel(object: &mut Map<String, Value>) -> bool {
    fn migrate_envelope(value: &mut Value) -> bool {
        let Some(envelope) = value.as_object_mut() else {
            return false;
        };
        let mut changed = false;
        {
            let nested_panels = envelope.get("panels").is_some_and(Value::is_object);
            let panels = if nested_panels {
                envelope
                    .get_mut("panels")
                    .and_then(Value::as_object_mut)
                    .expect("checked object")
            } else {
                &mut *envelope
            };
            if let Some(viewport) = panels.remove("viewport") {
                panels.entry("files".to_string()).or_insert(viewport);
                changed = true;
            }
        }
        if let Some(order) = envelope.get_mut("dockOrder").and_then(Value::as_array_mut) {
            let mut next = Vec::with_capacity(order.len());
            for panel_id in order.iter() {
                let mapped = if panel_id.as_str() == Some("viewport") {
                    Value::String("files".to_string())
                } else {
                    panel_id.clone()
                };
                if !next.contains(&mapped) {
                    next.push(mapped);
                }
            }
            if *order != next {
                *order = next;
                changed = true;
            }
        }
        changed
    }

    let mut changed = false;
    for key in ["panelState", "panels"] {
        if let Some(value) = object.get_mut(key) {
            changed |= migrate_envelope(value);
        }
    }
    changed
}

/// Migrate the raw session envelope before typed deserialization. This keeps
/// old renderer/runtime fields from becoming durable state and makes the
/// operation deterministic: applying it twice returns the same JSON.
pub fn migrate_session_value(value: Value) -> Result<MigrationOutcome, SessionMigrationError> {
    let mut object = match value {
        Value::Object(object) => object,
        _ => return Err(SessionMigrationError::NotAnObject),
    };
    let version = object
        .get("schemaVersion")
        .or_else(|| object.get("schema_version"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    if version > SESSION_SCHEMA_VERSION {
        return Err(SessionMigrationError::FutureVersion(version));
    }
    let permission_mode_changed = normalize_permission_mode(&mut object);
    let viewport_panel_changed = migrate_retired_viewport_panel(&mut object);
    if version == SESSION_SCHEMA_VERSION {
        if string_value(&object, "sessionId").is_none() {
            return Err(SessionMigrationError::MissingSessionId);
        }
        return Ok(MigrationOutcome {
            value: Value::Object(object),
            changed: permission_mode_changed || viewport_panel_changed,
        });
    }

    let mut changed = permission_mode_changed || viewport_panel_changed;
    for (from, to) in [
        ("session_id", "sessionId"),
        ("workspace_root", "workspaceRoot"),
        ("project_id", "projectId"),
        ("model_id", "modelId"),
        ("model_route", "modelRoute"),
        ("model_context_max", "modelContextMax"),
        ("activeModelId", "modelId"),
        ("activeModelRoute", "modelRoute"),
        ("panel_state", "panelState"),
    ] {
        changed |= move_key(&mut object, from, to);
    }

    if string_value(&object, "sessionId").is_none() {
        return Err(SessionMigrationError::MissingSessionId);
    }
    if let Some(root) = string_value(&object, "workspaceRoot") {
        if string_value(&object, "projectId").is_none() {
            object.insert("projectId".to_string(), Value::String(stable_project_id(&root)));
            changed = true;
        }
    }

    if !object.contains_key("modelId") {
        let binding_values = object.get("activeModel").or_else(|| object.get("modelBinding")).and_then(|value| {
            let Value::Object(binding) = value else { return None; };
            Some((
                binding.get("modelId").or_else(|| binding.get("id")).and_then(Value::as_str).map(str::to_string),
                binding.get("route").and_then(Value::as_str).map(str::to_string),
            ))
        });
        if let Some((model_id, route)) = binding_values {
            if let Some(model_id) = model_id {
                object.insert("modelId".to_string(), Value::String(model_id.to_string()));
                changed = true;
            }
            if !object.contains_key("modelRoute") {
                if let Some(route) = route {
                    object.insert("modelRoute".to_string(), Value::String(route));
                    changed = true;
                }
            }
        }
    }

    if !object.contains_key("panelState") {
        if let Some(panels) = object.remove("panels") {
            object.insert("panelState".to_string(), panels);
            changed = true;
        }
    } else if object.remove("panels").is_some() {
        changed = true;
    }
    // panel_state is renamed by the legacy-key pass above, so perform the
    // viewport retirement again after every old envelope has converged on
    // panelState.
    changed |= migrate_retired_viewport_panel(&mut object);

    for key in [
        "activeRequestId",
        "activeAssistantMessageId",
        "active_session_id",
        "active_request_id",
        "isStreaming",
        "activeRun",
        "active_run",
    ] {
        if object.remove(key).is_some() {
            changed = true;
        }
    }

    changed |= migrate_workspace_policy_v3(&mut object);

    if object.get("schemaVersion") != Some(&Value::from(SESSION_SCHEMA_VERSION)) || object.remove("schema_version").is_some() {
        object.insert("schemaVersion".to_string(), Value::from(SESSION_SCHEMA_VERSION));
        changed = true;
    }
    Ok(MigrationOutcome { value: Value::Object(object), changed })
}

#[cfg(test)]
mod tests {
    use super::{migrate_session_value, SessionMigrationError, SESSION_SCHEMA_VERSION};
    use serde_json::json;

    #[test]
    fn migrates_root_model_and_transient_fields() {
        let result = migrate_session_value(json!({
            "sessionId": "session-a",
            "workspaceRoot": "C:/repo",
            "messages": [{ "id": "m1" }],
            "activeModelId": "luna.gguf",
            "activeModelRoute": "local",
            "activeRequestId": "stale",
            "isStreaming": true,
        }))
        .unwrap();
        assert!(result.changed);
        assert_eq!(result.value["schemaVersion"], SESSION_SCHEMA_VERSION);
        assert!(result.value["projectId"].as_str().unwrap().starts_with("project-"));
        assert_eq!(result.value["modelId"], "luna.gguf");
        assert!(result.value.get("activeRequestId").is_none());
        assert!(result.value.get("isStreaming").is_none());
        assert_eq!(result.value["messages"][0]["id"], "m1");
    }

    #[test]
    fn preserves_panels_as_session_panel_state_and_is_idempotent() {
        let first = migrate_session_value(json!({
            "sessionId": "session-panels",
            "panels": { "viewport": { "mode": "docked" } },
        }))
        .unwrap();
        assert_eq!(first.value["panelState"]["files"]["mode"], "docked");
        assert!(first.value["panelState"].get("viewport").is_none());
        assert!(first.value.get("panels").is_none());
        let second = migrate_session_value(first.value.clone()).unwrap();
        assert!(!second.changed);
        assert_eq!(second.value, first.value);
    }

    #[test]
    fn current_schema_retires_viewport_panel_without_a_schema_bump() {
        let migrated = migrate_session_value(json!({
            "sessionId": "session-current-panels",
            "schemaVersion": SESSION_SCHEMA_VERSION,
            "permissionMode": "ask",
            "panelState": {
                "panels": {
                    "viewport": { "mode": "docked" },
                    "agents": { "mode": "docked" }
                },
                "dockOrder": ["agents", "viewport", "files"],
                "planDagOpen": false
            }
        }))
        .unwrap();
        assert!(migrated.changed);
        assert_eq!(migrated.value["panelState"]["panels"]["files"]["mode"], "docked");
        assert!(migrated.value["panelState"]["panels"].get("viewport").is_none());
        assert_eq!(
            migrated.value["panelState"]["dockOrder"],
            json!(["agents", "files"])
        );
    }

    #[test]
    fn snake_case_panel_state_retires_viewport_after_legacy_key_migration() {
        let migrated = migrate_session_value(json!({
            "session_id": "session-snake-panels",
            "schema_version": 1,
            "panel_state": {
                "panels": { "viewport": { "mode": "docked" } },
                "dockOrder": ["viewport"],
                "planDagOpen": false
            }
        }))
        .unwrap();
        assert_eq!(
            migrated.value["panelState"],
            json!({
                "panels": { "files": { "mode": "docked" } },
                "dockOrder": ["files"],
                "planDagOpen": false
            })
        );
    }

    #[test]
    fn missing_or_invalid_permission_mode_migrates_to_ask_without_broadening_authority() {
        for value in [
            json!({ "sessionId": "legacy-missing", "schemaVersion": 1 }),
            json!({ "sessionId": "legacy-invalid", "schemaVersion": 1, "permissionMode": "whatever" }),
        ] {
            let result = migrate_session_value(value).unwrap();
            assert_eq!(result.value["permissionMode"], "ask");
            assert!(result.changed);
        }
    }

    #[test]
    fn existing_valid_permission_mode_survives_migration() {
        let result = migrate_session_value(json!({
            "sessionId": "existing-fafo",
            "schemaVersion": 1,
            "permissionMode": "fafo",
        }))
        .unwrap();

        assert_eq!(result.value["permissionMode"], "fafo");
    }

    #[test]
    fn rejects_future_and_malformed_records() {
        assert_eq!(
            migrate_session_value(json!({ "sessionId": "future", "schemaVersion": SESSION_SCHEMA_VERSION + 1 })),
            Err(SessionMigrationError::FutureVersion(SESSION_SCHEMA_VERSION + 1)),
        );
        assert_eq!(migrate_session_value(json!([])), Err(SessionMigrationError::NotAnObject));
        assert_eq!(migrate_session_value(json!({})), Err(SessionMigrationError::MissingSessionId));
    }

    #[test]
    fn session_owned_integration_preserves_messages_and_removes_stale_owner_fields() {
        let result = migrate_session_value(json!({
            "sessionId": "session-restart",
            "messages": [{ "id": "user-1", "content": "keep me" }],
            "activeRequestId": "stale-request",
            "activeAssistantMessageId": "stale-assistant",
            "isStreaming": true,
        }))
        .unwrap();

        assert_eq!(result.value["messages"][0]["id"], "user-1");
        assert!(result.value.get("activeRequestId").is_none());
        assert!(result.value.get("activeAssistantMessageId").is_none());
        assert!(result.value.get("isStreaming").is_none());
        assert_eq!(result.value["schemaVersion"], SESSION_SCHEMA_VERSION);
    }

    /// F1 (four-mode plan §8.1): the v2→v3 step writes the compatibility
    /// policy as explicit data. Absent historical fields never become OFF/OFF.
    #[test]
    fn v2_ordinary_sessions_gain_an_explicit_migrated_compatibility_policy() {
        let rootless = migrate_session_value(json!({ "sessionId": "sess-rootless", "schemaVersion": 2 })).unwrap();
        assert!(rootless.changed);
        let policy = &rootless.value["workspacePolicy"];
        assert_eq!(
            policy["schema"],
            json!(crate::workspace_assignment::WORKSPACE_ASSIGNMENT_SCHEMA_VERSION)
        );
        assert_eq!(policy["isolateMainAgent"], false);
        assert_eq!(policy["isolateMutatingSubagents"], true);
        assert_eq!(policy["revision"], 1);
        assert_eq!(policy["bound"], false, "a rootless session with no history stays pre-bind");
        assert_eq!(policy["provenance"], "migrated_compatibility");
        assert!(policy.get("updatedAt").is_none(), "the migrated policy must be deterministic");

        for (label, value) in [
            ("rooted", json!({ "sessionId": "sess-rooted", "schemaVersion": 2, "workspaceRoot": "C:/repo" })),
            ("custody", json!({ "sessionId": "sess-custody", "schemaVersion": 2, "activeTakeoverRunId": "sess-run" })),
            ("delegated", json!({ "sessionId": "sess-delegated", "schemaVersion": 2, "subagentOrdinals": { "CODING": 2 } })),
        ] {
            let migrated = migrate_session_value(value).unwrap();
            assert_eq!(migrated.value["workspacePolicy"]["bound"], true, "{label}: project history binds the epoch");
            assert_eq!(migrated.value["workspacePolicy"]["isolateMutatingSubagents"], true, "{label}");
        }
    }

    #[test]
    fn workspace_policy_migration_never_reinterprets_existing_or_run_records() {
        let future = json!({ "schema": 99, "somethingNew": true });
        let kept = migrate_session_value(json!({
            "sessionId": "sess-future-policy",
            "schemaVersion": 2,
            "workspaceRoot": "C:/repo",
            "workspacePolicy": future.clone(),
        }))
        .unwrap();
        assert_eq!(kept.value["workspacePolicy"], future);

        let run = migrate_session_value(json!({
            "sessionId": "sess-run",
            "schemaVersion": 2,
            "workspaceRoot": "C:/repo/.worktree",
            "run": { "parentSessionId": "sess-parent" },
        }))
        .unwrap();
        assert!(run.value.get("workspacePolicy").is_none(), "runs capture their parent's policy instead");

        let first = migrate_session_value(json!({ "sessionId": "sess-idempotent", "schemaVersion": 2, "workspaceRoot": "C:/repo" })).unwrap();
        let second = migrate_session_value(first.value.clone()).unwrap();
        assert!(!second.changed);
        assert_eq!(second.value, first.value);
    }

    #[test]
    fn current_schema_sessions_without_a_policy_are_not_silently_defaulted() {
        let result = migrate_session_value(json!({
            "sessionId": "sess-v3-missing",
            "schemaVersion": SESSION_SCHEMA_VERSION,
            "workspaceRoot": "C:/repo",
        }))
        .unwrap();
        assert!(
            result.value.get("workspacePolicy").is_none(),
            "a current-schema record missing its policy is left for typed refusal, not defaulted"
        );
    }
}
