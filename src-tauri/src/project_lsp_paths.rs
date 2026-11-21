//! Path routing for semantic requests after the session workspace is known.
//! Source access is authorized separately by the service and workspace reader.

use crate::project_lsp_tools::SemanticRequest;
use flint_symbols::{SymbolError, SymbolErrorCode, SymbolTarget};
use std::path::{Path, PathBuf};

/// A target's file path when it names one; symbol-id targets have no path.
pub(crate) fn target_path(target: &SymbolTarget) -> Option<PathBuf> {
    match target {
        SymbolTarget::Position { path, .. } | SymbolTarget::NamePath { path, .. } => {
            Some(path.clone())
        }
        SymbolTarget::SymbolId { .. } => None,
    }
}

/// Every path named by a request, including reference scopes, before conversion.
pub(crate) fn request_paths(request: &SemanticRequest) -> Vec<PathBuf> {
    match request {
        SemanticRequest::Overview(request) => request.queries.iter().map(|query| query.path.clone()).collect(),
        SemanticRequest::Find(_, request) => request.queries.iter().filter_map(|query| query.path.clone()).collect(),
        SemanticRequest::References(request) => request.queries.iter().flat_map(|query| {
            target_path(&query.target).into_iter().chain(query.scope_path.clone())
        }).collect(),
        SemanticRequest::Rename(request) => target_path(&request.target).into_iter().collect(),
    }
}

/// Convert named absolute paths inside the assigned workspace to relative paths.
pub(crate) fn relativize_request(request: &mut SemanticRequest, root: &str) -> Result<(), SymbolError> {
    match request {
        SemanticRequest::Overview(request) => {
            for query in &mut request.queries { query.path = relativize_path(&query.path, root)?; }
        }
        SemanticRequest::Find(_, request) => {
            for query in &mut request.queries {
                if let Some(path) = &mut query.path { *path = relativize_path(path, root)?; }
            }
        }
        SemanticRequest::References(request) => {
            for query in &mut request.queries {
                relativize_target(&mut query.target, root)?;
                if let Some(scope) = &mut query.scope_path { *scope = relativize_path(scope, root)?; }
            }
        }
        SemanticRequest::Rename(request) => relativize_target(&mut request.target, root)?,
    }
    Ok(())
}

fn relativize_target(target: &mut SymbolTarget, root: &str) -> Result<(), SymbolError> {
    if let SymbolTarget::Position { path, .. } | SymbolTarget::NamePath { path, .. } = target {
        *path = relativize_path(path, root)?;
    }
    Ok(())
}

fn relativize_path(path: &Path, root: &str) -> Result<PathBuf, SymbolError> {
    if !path.is_absolute() { return Ok(path.to_path_buf()); }
    let normalized_root = crate::path_safety::normalize(root);
    let normalized = crate::path_safety::normalize(&path.to_string_lossy());
    if !crate::path_safety::is_within(&normalized, &normalized_root) {
        return Err(SymbolError::new(SymbolErrorCode::ToolsDisabled, format!(
            "semantic path is outside the project workspace: {}", path.display()
        )));
    }
    let rest = normalized.strip_prefix(&normalized_root)
        .expect("contained normalized path starts with its root")
        .trim_start_matches(['\\', '/']);
    Ok(PathBuf::from(rest.replace('\\', std::path::MAIN_SEPARATOR_STR)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn project_root() -> PathBuf {
        std::env::temp_dir().join("cd-lsp-path-test-project")
    }

    #[test]
    fn absolute_paths_must_be_inside_the_assigned_workspace() {
        let root = project_root();
        let root_text = root.to_string_lossy();
        assert_eq!(relativize_path(Path::new("src/lib.rs"), &root_text).unwrap(), PathBuf::from("src/lib.rs"));
        assert_eq!(relativize_path(&root.join("src/lib.rs"), &root_text).unwrap(), PathBuf::from("src/lib.rs"));
        assert_eq!(relativize_path(&root, &root_text).unwrap(), PathBuf::new());
        let sibling = root.with_file_name("cd-lsp-path-test-project-other").join("src/lib.rs");
        assert_eq!(relativize_path(&sibling, &root_text).unwrap_err().code, SymbolErrorCode::ToolsDisabled);
    }

    #[test]
    fn reference_target_and_scope_are_both_authorized_and_relativized() {
        let root = project_root();
        let root_text = root.to_string_lossy();
        let mut request = crate::project_lsp_tools::decode("find_references", json!({
            "queries": [{ "target": { "path": root.join("src/lib.rs"), "line": 1, "column": 1 },
                          "scopePath": root.join("src") }]
        })).unwrap();
        assert_eq!(request_paths(&request), vec![root.join("src/lib.rs"), root.join("src")]);
        relativize_request(&mut request, &root_text).unwrap();
        let SemanticRequest::References(request) = request else { panic!("references") };
        assert_eq!(request.queries[0].scope_path.as_deref(), Some(Path::new("src")));
        assert_eq!(target_path(&request.queries[0].target), Some(PathBuf::from("src/lib.rs")));

        let mut outside = crate::project_lsp_tools::decode("find_references", json!({
            "queries": [{ "target": { "path": "src/lib.rs", "line": 1, "column": 1 },
                          "scopePath": root.with_file_name("cd-lsp-path-test-project-other").join("src") }]
        })).unwrap();
        assert!(relativize_request(&mut outside, &root_text).is_err());
    }
}
