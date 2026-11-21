use flint_core::{
    CanonicalProjectIdentity, FileEncoding, FileIdentity, LineEnding, MutationKind, MutationPath,
    MutationSourceClass, WorkspaceMutationEventV2,
};
use flint_symbols::{
    CacheMetadata, CacheState, Completeness, FindReferencesRequest, FindSymbolRequest,
    IncompleteReason, LanguageKey, MatchMode, NormalizedSymbol, OverviewRequest,
    RenameSymbolRequest, SourcePosition, SourceRange, SymbolError, SymbolErrorCode, SymbolKind,
    SymbolSteerKind, SymbolTarget,
};
use serde_json::json;
use std::path::PathBuf;

fn project() -> CanonicalProjectIdentity {
    CanonicalProjectIdentity {
        schema_version: 1,
        project_id: "proj_8c9f".into(),
        canonical_root: PathBuf::from("C:/work/flint"),
    }
}

fn file_identity(hash: &str) -> FileIdentity {
    FileIdentity {
        schema_version: 1,
        sha256: Some(hash.into()),
        byte_len: 42,
        modified_identity: Some("mtime:1".into()),
        encoding: FileEncoding::Utf8,
        line_ending: LineEnding::Lf,
    }
}

#[test]
fn project_and_mutation_v2_json_are_stable_camel_case() {
    let event = WorkspaceMutationEventV2 {
        schema_version: 2,
        project: project(),
        epoch: 7,
        operation_id: "op-7".into(),
        source_class: MutationSourceClass::Command,
        paths: vec![MutationPath {
            path: PathBuf::from("src/lib.rs"),
            kind: MutationKind::Modified,
            before: Some(file_identity("before")),
            after: Some(file_identity("after")),
            renamed_from: None,
        }],
        transaction_id: Some("txn-1".into()),
        complete: true,
    };

    assert_eq!(
        serde_json::to_value(&event).unwrap(),
        json!({
            "schemaVersion": 2,
            "project": {
                "schemaVersion": 1,
                "projectId": "proj_8c9f",
                "canonicalRoot": "C:/work/flint"
            },
            "epoch": 7,
            "operationId": "op-7",
            "sourceClass": "command",
            "paths": [{
                "path": "src/lib.rs",
                "kind": "modified",
                "before": {
                    "schemaVersion": 1,
                    "sha256": "before",
                    "byteLen": 42,
                    "modifiedIdentity": "mtime:1",
                    "encoding": "utf8",
                    "lineEnding": "lf"
                },
                "after": {
                    "schemaVersion": 1,
                    "sha256": "after",
                    "byteLen": 42,
                    "modifiedIdentity": "mtime:1",
                    "encoding": "utf8",
                    "lineEnding": "lf"
                },
                "renamedFrom": null
            }],
            "transactionId": "txn-1",
            "complete": true
        })
    );
    let round_trip: WorkspaceMutationEventV2 =
        serde_json::from_value(serde_json::to_value(event).unwrap()).unwrap();
    assert_eq!(round_trip.epoch, 7);
}

#[test]
fn mutation_kinds_match_the_normative_v2_wire_names() {
    assert_eq!(serde_json::to_value(MutationKind::Removed).unwrap(), json!("removed"));
    assert_eq!(
        serde_json::to_value(MutationKind::CoverageLost).unwrap(),
        json!("coverage_lost")
    );
}

#[test]
fn opaque_and_name_path_targets_use_public_camel_case_fields() {
    assert_eq!(
        serde_json::to_value(flint_symbols::SymbolTarget::SymbolId {
            symbol_id: "sym_v1_fixture".into(),
        })
        .unwrap(),
        json!({"symbolId": "sym_v1_fixture"})
    );
    assert_eq!(
        serde_json::to_value(flint_symbols::SymbolTarget::NamePath {
            path: std::path::PathBuf::from("src/lib.rs"),
            name_path: "Service/run".into(),
        })
        .unwrap(),
        json!({"path": "src/lib.rs", "namePath": "Service/run"})
    );
}

#[test]
fn normalized_symbol_and_completeness_json_match_public_schema() {
    let symbol: NormalizedSymbol = serde_json::from_value(json!({
        "symbolId": "sym_v1_example",
        "name": "handle",
        "namePath": "Service/handle",
        "kind": "method",
        "language": "rust",
        "path": "src/service.rs",
        "range": {
            "start": { "line": 12, "column": 1 },
            "end": { "line": 20, "column": 2 }
        },
        "selectionRange": {
            "start": { "line": 12, "column": 8 },
            "end": { "line": 12, "column": 14 }
        },
        "containerName": "Service",
        "children": [],
        "body": null,
        "external": false
    }))
    .unwrap();
    assert_eq!(symbol.kind, SymbolKind::Method);
    assert_eq!(symbol.language, LanguageKey::Rust);
    assert_eq!(symbol.selection_range.start.line, 12);
    assert_eq!(
        serde_json::to_value(&symbol).unwrap()["namePath"],
        "Service/handle"
    );

    let completeness = Completeness {
        complete: false,
        incomplete_reasons: vec![
            IncompleteReason::ResultLimit,
            IncompleteReason::BodyTruncated,
        ],
    };
    assert_eq!(
        serde_json::to_value(completeness).unwrap(),
        json!({"complete": false, "incompleteReasons": ["result_limit", "body_truncated"]})
    );
}

#[test]
fn requests_enforce_normative_cardinality_and_scalar_limits() {
    let overview: OverviewRequest = serde_json::from_value(json!({
        "queries": [{"path":"src/lib.rs","depth":4,"limit":200,"cursor":null}]
    }))
    .unwrap();
    overview.validate().unwrap();

    let find: FindSymbolRequest = serde_json::from_value(json!({
        "queries": [{
            "namePath":"Service/handle",
            "path":"src",
            "matchMode":"substring",
            "depth":1,
            "includeBody":false,
            "limit":50,
            "cursor":null
        }]
    }))
    .unwrap();
    assert_eq!(find.queries[0].match_mode, MatchMode::Substring);
    find.validate().unwrap();

    let refs: FindReferencesRequest = serde_json::from_value(json!({
        "queries": [{
            "target":{"path":"src/service.rs","line":12,"column":8},
            "includeDeclaration":false,
            "scopePath":"src",
            "contextLines":10,
            "limit":500,
            "cursor":null
        }]
    }))
    .unwrap();
    refs.validate().unwrap();

    let rename = RenameSymbolRequest {
        target: SymbolTarget::Position {
            path: PathBuf::from("src/service.rs"),
            line: 12,
            column: 8,
        },
        new_name: "x".repeat(512),
        preview_only: false,
    };
    rename.validate().unwrap();
    let too_long = RenameSymbolRequest {
        new_name: "x".repeat(513),
        ..rename
    };
    assert_eq!(
        too_long.validate().unwrap_err().code,
        SymbolErrorCode::RenameNotValid
    );
}

#[test]
fn stable_error_and_steer_codes_are_snake_case() {
    let error = SymbolError::new(
        SymbolErrorCode::AddressStale,
        "symbol address belongs to an earlier generation",
    )
    .with_steer(SymbolSteerKind::RepeatSymbolDiscovery);
    let value = serde_json::to_value(error).unwrap();
    assert_eq!(value["code"], "symbol_address_stale");
    assert_eq!(value["steer"]["kind"], "repeat_symbol_discovery");
}

#[test]
fn source_ranges_are_one_based_and_cache_metadata_is_serializable() {
    let range = SourceRange {
        start: SourcePosition { line: 1, column: 1 },
        end: SourcePosition { line: 1, column: 2 },
    };
    range.validate().unwrap();
    assert!(SourcePosition { line: 0, column: 1 }.validate().is_err());

    let cache = CacheMetadata {
        state: CacheState::Hit,
        source_evidence_id: Some("ev-source".into()),
    };
    assert_eq!(serde_json::to_value(cache).unwrap()["state"], "hit");
}
