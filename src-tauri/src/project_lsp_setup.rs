//! Project setup status; component effects still use the existing host broker.
use flint_symbols::{LanguageKey, SymbolCancellation};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SetupPhase {
    Off,
    #[cfg(test)]
    Detecting,
    SetupRequired,
    Ready,
    Blocked,
    Error,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SetupStatus {
    pub state: SetupPhase,
    pub languages: Vec<LanguageKey>,
    pub detail: Option<String>,
}

struct SetupEntry {
    #[cfg(test)]
    id: uuid::Uuid,
    cancellation: SymbolCancellation,
    status: SetupStatus,
    effect_gate: Arc<tokio::sync::Mutex<()>>,
}

#[cfg(test)]
pub(crate) struct SetupTicket {
    id: uuid::Uuid,
    cancellation: SymbolCancellation,
}

#[derive(Clone, Default)]
pub(crate) struct SetupRegistry(Arc<Mutex<BTreeMap<String, SetupEntry>>>);

impl SetupRegistry {
    pub(crate) fn effect_gate(&self, root: &str) -> Result<Arc<tokio::sync::Mutex<()>>, String> {
        let mut entries = self.0.lock().map_err(|_| "project LSP setup lock unavailable")?;
        if entries.len() >= 256 && !entries.contains_key(root) {
            return Err("too many projects have active LSP setup".into());
        }
        Ok(entries.entry(root.to_string()).or_insert_with(|| SetupEntry {
            #[cfg(test)]
            id: uuid::Uuid::new_v4(),
            cancellation: SymbolCancellation::new(),
            status: SetupStatus { state: SetupPhase::SetupRequired, languages: Vec::new(), detail: None },
            effect_gate: Arc::new(tokio::sync::Mutex::new(())),
        }).effect_gate.clone())
    }

    #[cfg(test)]
    pub(crate) fn start(&self, root: &str) -> Result<SetupTicket, String> {
        let gate = self.effect_gate(root)?;
        let mut entries = self.0.lock().map_err(|_| "project LSP setup lock unavailable")?;
        if let Some(old) = entries.remove(root) { old.cancellation.cancel(); }
        let ticket = SetupTicket { id: uuid::Uuid::new_v4(), cancellation: SymbolCancellation::new() };
        entries.insert(root.to_string(), SetupEntry {
            id: ticket.id,
            cancellation: ticket.cancellation.clone(),
            status: SetupStatus { state: SetupPhase::Detecting, languages: Vec::new(), detail: None },
            effect_gate: gate,
        });
        Ok(ticket)
    }

    #[cfg(test)]
    fn update(&self, root: &str, ticket: &SetupTicket, state: SetupPhase, languages: Vec<LanguageKey>, detail: Option<String>) {
        if let Ok(mut entries) = self.0.lock() {
            if let Some(entry) = entries.get_mut(root) {
                if entry.id == ticket.id && !ticket.cancellation.is_cancelled() {
                    entry.status = SetupStatus { state, languages, detail };
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn disable(&self, root: &str) {
        if let Ok(mut entries) = self.0.lock() {
            if let Some(entry) = entries.get_mut(root) {
                entry.cancellation.cancel();
                entry.status = SetupStatus { state: SetupPhase::SetupRequired, languages: Vec::new(), detail: None };
            }
        }
    }

    pub(crate) fn invalidate_all(&self) {
        if let Ok(mut entries) = self.0.lock() {
            for entry in entries.values_mut() {
                entry.cancellation.cancel();
                let languages = if entry.status.state == SetupPhase::Ready {
                    entry.status.languages.clone()
                } else { Vec::new() };
                entry.status = SetupStatus { state: SetupPhase::SetupRequired, languages, detail: None };
            }
        }
    }

    pub(crate) fn snapshot(&self, root: &str, enabled: bool) -> SetupStatus {
        if enabled {
            if let Ok(entries) = self.0.lock() {
                if let Some(entry) = entries.get(root) { return entry.status.clone(); }
            }
        }
        SetupStatus {
            state: if enabled { SetupPhase::SetupRequired } else { SetupPhase::Off },
            languages: Vec::new(),
            detail: None,
        }
    }
}

pub(crate) fn verified_status(paths: &crate::paths::CodeDwellerPaths, root: &str, mut status: SetupStatus) -> SetupStatus {
    if status.state != SetupPhase::Ready && (status.state != SetupPhase::SetupRequired || status.languages.is_empty()) { return status; }
    let project = match std::fs::canonicalize(root) {
        Ok(root) => flint_symbols::project::identity_for(&root),
        Err(error) => { status.state = SetupPhase::Error; status.detail = Some(error.to_string()); return status; }
    };
    let state_root = crate::project_lsp_runtime::component_state_root(paths);
    for &language in &status.languages {
        match flint_supply::symbol_supply::verify_selected_source(&state_root, None, &project, language) {
            Ok(selected) if matches!(selected.source, flint_supply::symbol_supply::SelectedSourceKind::System(_))
                || selected.components.iter().all(|component| component.verified) => {}
            Ok(_) => { status.state = SetupPhase::SetupRequired; status.detail = Some(format!("{language:?} requires verified components.")); return status; }
            Err(error) => { status.state = SetupPhase::Blocked; status.detail = Some(error.message); return status; }
        }
    }
    status.state = SetupPhase::Ready;
    status.detail = None;
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabling_or_reenabling_cannot_publish_an_old_setup_result() {
        let registry = SetupRegistry::default();
        let first = registry.start("project").unwrap();
        assert_eq!(registry.snapshot("project", true).state, SetupPhase::Detecting);
        let second = registry.start("project").unwrap();
        assert!(first.cancellation.is_cancelled());
        registry.update("project", &first, SetupPhase::Ready, Vec::new(), None);
        assert_eq!(registry.snapshot("project", true).state, SetupPhase::Detecting);
        registry.disable("project");
        assert!(second.cancellation.is_cancelled());
        registry.update("project", &second, SetupPhase::Ready, Vec::new(), None);
        assert_eq!(registry.snapshot("project", false).state, SetupPhase::Off);
        assert_eq!(registry.snapshot("project", true).state, SetupPhase::SetupRequired);
    }
}
