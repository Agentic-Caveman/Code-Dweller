//! Semantic dispatch after the caller has bound project authority and checked opt-in.
//! This module cannot install components or choose a project. Rename writes are
//! mediated by the backend after the runtime returns its exact transaction.
use flint_symbols::project::ProjectSymbols;
use flint_symbols::{FindReferencesRequest, FindSymbolRequest, LanguageKey, OverviewRequest,
    RenameSymbolRequest, SymbolCancellation, SymbolError, SymbolErrorCode};
use serde_json::{json, Value};

pub(crate) const TOOL_NAMES: [&str; 4] = [
    "get_symbols_overview", "find_symbol", "find_references", "rename_symbol",
];

#[derive(Debug)]
pub(crate) enum SemanticRequest {
    Overview(OverviewRequest),
    Find(Option<LanguageKey>, FindSymbolRequest),
    References(FindReferencesRequest),
    Rename(RenameSymbolRequest),
}

fn invalid(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::RequestInvalid, message)
}

fn fields(value: &Value, allowed: &[&str]) -> Result<(), SymbolError> {
    let object = value.as_object().ok_or_else(|| invalid("arguments must be an object"))?;
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(invalid(format!("unknown semantic argument: {key}")));
        }
    }
    Ok(())
}

/// Decode before starting or waking a server. Defaults match Flint's MCP surface.
/// Explicit language selection makes pathless lookups unambiguous in mixed projects.
pub(crate) fn decode(name: &str, mut args: Value) -> Result<SemanticRequest, SymbolError> {
    if name == "rename_symbol" {
        fields(&args, &["target", "newName"])?;
        args.as_object_mut().expect("checked object").insert("previewOnly".into(), json!(true));
        let request: RenameSymbolRequest = serde_json::from_value(args).map_err(|e| invalid(e.to_string()))?;
        request.validate()?;
        return Ok(SemanticRequest::Rename(request));
    }
    if !TOOL_NAMES.contains(&name) { return Err(invalid("unknown semantic tool")); }
    let allowed: &[&str] = if name == "find_symbol" { &["queries", "language"] } else { &["queries"] };
    fields(&args, allowed)?;
    let language = match args.as_object_mut().expect("checked object").remove("language") {
        Some(value) => Some(serde_json::from_value::<LanguageKey>(value).map_err(|e| invalid(e.to_string()))?),
        None => None,
    };
    let queries = args.get_mut("queries").and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("queries must be an array"))?;
    let max = if name == "find_references" { 32 } else { 64 };
    if queries.is_empty() || queries.len() > max { return Err(invalid(format!("queries must contain 1 to {max} entries"))); }
    for query in queries {
        let (allowed, defaults): (&[&str], Value) = match name {
            "get_symbols_overview" => (&["path", "depth", "kinds", "limit", "cursor"], json!({"depth":1,"limit":100})),
            "find_symbol" => (&["namePath", "path", "matchMode", "depth", "includeBody", "kinds", "limit", "cursor"],
                json!({"matchMode":"exact","depth":1,"includeBody":false,"limit":100})),
            _ => (&["target", "includeDeclaration", "scopePath", "contextLines", "limit", "cursor"],
                json!({"includeDeclaration":false,"contextLines":0,"limit":100})),
        };
        fields(query, allowed)?;
        let object = query.as_object_mut().expect("checked object");
        for (key, value) in defaults.as_object().expect("literal object") {
            object.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    match name {
        "get_symbols_overview" => {
            let request: OverviewRequest = serde_json::from_value(args).map_err(|e| invalid(e.to_string()))?;
            request.validate()?;
            Ok(SemanticRequest::Overview(request))
        }
        "find_symbol" => {
            let request: FindSymbolRequest = serde_json::from_value(args).map_err(|e| invalid(e.to_string()))?;
            request.validate()?;
            Ok(SemanticRequest::Find(language, request))
        }
        _ => {
            let request: FindReferencesRequest = serde_json::from_value(args).map_err(|e| invalid(e.to_string()))?;
            request.validate()?;
            Ok(SemanticRequest::References(request))
        }
    }
}

impl SemanticRequest {
    pub(crate) async fn execute(self, symbols: &ProjectSymbols, cancellation: SymbolCancellation) -> Result<Value, SymbolError> {
        let value = match self {
            Self::Overview(request) => serde_json::to_value(symbols.overview(request, cancellation).await?),
            Self::Find(Some(language), request) => serde_json::to_value(symbols.find_in_language(language, request, cancellation).await?),
            Self::Find(None, request) => serde_json::to_value(symbols.find(request, cancellation).await?),
            Self::References(request) => serde_json::to_value(symbols.references(request, cancellation).await?),
            Self::Rename(request) => serde_json::to_value(symbols.prepare_rename(request, cancellation).await?),
        };
        value.map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_project_workspace_search_retains_explicit_language() {
        for language in ["rust", "typescript"] {
            let SemanticRequest::Find(Some(selected), request) = decode("find_symbol", json!({
                "language":language,"queries":[{"namePath":"greeting"}]
            })).unwrap() else { panic!("explicit language was lost") };
            assert_eq!(serde_json::to_value(selected).unwrap(), json!(language));
            assert!(request.queries[0].path.is_none());
            assert_eq!(request.queries[0].limit, 100);
        }
    }

    #[test]
    fn semantic_tool_surface_restores_automatic_rename() {
        assert_eq!(
            TOOL_NAMES.as_slice(),
            &["get_symbols_overview", "find_symbol", "find_references", "rename_symbol"]
        );
        let args = json!({"target":{"path":"src/lib.rs","line":1,"column":8},"newName":"renamed"});
        let SemanticRequest::Rename(request) = decode("rename_symbol", args.clone()).unwrap() else {
            panic!("rename_symbol must decode as a rename request")
        };
        assert!(request.preview_only);
        for field in ["previewOnly", "apply", "approved", "root", "policy"] {
            let mut forged = args.clone();
            forged[field] = json!(false);
            assert!(decode("rename_symbol", forged).is_err(), "accepted {field}");
        }
    }

    #[test]
    fn rejects_unknown_tool_authority_arguments_and_languages() {
        assert!(decode("apply_rename", json!({})).is_err());
        assert!(decode("get_symbols_overview", json!({"root":"elsewhere","queries":[{"path":"a.rs"}]})).is_err());
        assert!(decode("find_symbol", json!({"language":"bash","queries":[{"namePath":"a"}]})).is_err());
        assert!(decode("find_symbol", json!({"queries":[{"namePath":"a","policy":"operator"}]})).is_err());
    }

    #[test]
    fn validates_batch_and_operation_limits_before_server_use() {
        assert!(decode("get_symbols_overview", json!({"queries":[]})).is_err());
        assert!(decode("get_symbols_overview", json!({"queries":[{"path":"a.rs","depth":5}]})).is_err());
        assert!(decode("find_references", json!({"queries":vec![json!({});33]})).is_err());
        assert!(decode("find_symbol", json!({"queries":[{"namePath":"a","limit":201}]})).is_err());
    }
}
