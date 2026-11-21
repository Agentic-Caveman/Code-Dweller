//! Explicit offline Standalone smoke against an operator-prepared verified component store.
//! FLINT_STAGE3_STATE must point to a disposable writable state root, never an active installation.

use flint_runtime::local_host::{LocalHost, LocalHostOptions};
use flint_symbols::{LanguageKey, SymbolApprovalControl, SymbolCancellation};
use serde_json::{json, Value};

#[tokio::test]
#[ignore = "requires FLINT_STAGE3_STATE with a disposable, verified offline TypeScript component store"]
async fn standalone_shared_facade_all_four_operations() {
    let state_root = std::path::PathBuf::from(std::env::var("FLINT_STAGE3_STATE")
        .expect("FLINT_STAGE3_STATE must point to an independently copied component store"));
    assert!(state_root.join("symbols/components/typescript-language-server").is_dir());
    let workspace = tempfile::Builder::new().prefix("flint-stage3-").tempdir().unwrap();
    std::fs::create_dir(workspace.path().join("typescript")).unwrap();
    std::fs::write(workspace.path().join("typescript/package.json"),
        r#"{"name":"standalone-stage3","private":true,"type":"module"}"#).unwrap();
    std::fs::write(workspace.path().join("typescript/tsconfig.json"),
        r#"{"compilerOptions":{"target":"ES2022","module":"ESNext","moduleResolution":"Bundler","strict":true},"include":["*.ts"]}"#).unwrap();
    let declaration = "export function greeting(name: string): string { return `Hello ${name}`; }\n";
    let caller = "import { greeting } from './shared'; console.log(greeting('test'));\n";
    std::fs::write(workspace.path().join("typescript/shared.ts"), declaration).unwrap();
    std::fs::write(workspace.path().join("typescript/main.ts"), caller).unwrap();

    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().to_path_buf(), state_root,
        noninteractive: true,
    }).await.unwrap();
    let handle = host.runtime().open_project(workspace.path()).await.unwrap();
    let symbols = handle.symbols();
    let status = symbols.activate(vec![LanguageKey::TypeScript]).await.unwrap();
    assert!(status.enabled);

    let overview = symbols.overview(serde_json::from_value(json!({"queries":[
        {"path":"typescript/shared.ts","depth":1,"limit":100}
    ]})).unwrap(), SymbolCancellation::new()).await.unwrap();
    let overview: Value = serde_json::to_value(overview).unwrap();
    assert_eq!(overview["results"][0]["items"][0]["name"], "greeting", "{overview}");

    let found = symbols.find_in_language(LanguageKey::TypeScript,
        serde_json::from_value(json!({"queries":[{
            "namePath":"greeting","path":"typescript/shared.ts","matchMode":"exact",
            "depth":1,"includeBody":false,"limit":100
        }]})).unwrap(), SymbolCancellation::new()).await.unwrap();
    let found: Value = serde_json::to_value(found).unwrap();
    assert_eq!(found["results"][0]["items"][0]["name"], "greeting", "{found}");

    // Open the importing document before testing a workspace-wide reference set.
    let importer = symbols.overview(serde_json::from_value(json!({"queries":[
        {"path":"typescript/main.ts","depth":1,"limit":100}
    ]})).unwrap(), SymbolCancellation::new()).await.unwrap();
    let importer: Value = serde_json::to_value(importer).unwrap();
    assert!(importer["results"][0]["error"].is_null(), "{importer}");
    // Cold TypeScript replied with declaration-only references before its import graph was indexed.
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;

    let references: Value = serde_json::to_value(symbols.references(serde_json::from_value(json!({"queries":[{
            "target":{"path":"typescript/shared.ts","line":1,"column":20},
            "includeDeclaration":true,"contextLines":0,"limit":100
        }]})).unwrap(), SymbolCancellation::new()).await.unwrap()).unwrap();
    assert!(references["results"][0]["items"].as_array().unwrap().len() >= 2, "{references}");

    let plan = symbols.prepare_rename(serde_json::from_value(json!({
        "target":{"path":"typescript/shared.ts","line":1,"column":20},
        "newName":"greetingStage3","previewOnly":true
    })).unwrap(), SymbolCancellation::new()).await.unwrap();
    assert_eq!(plan.files.len(), 2, "{plan:?}");
    let exported = symbols.export_prepared_rename(&plan.plan_id, &plan.plan_hash).await.unwrap();
    assert_eq!(exported.transaction.files.len(), 2);
    assert_eq!(std::fs::read_to_string(workspace.path().join("typescript/shared.ts")).unwrap(), declaration);
    assert_eq!(std::fs::read_to_string(workspace.path().join("typescript/main.ts")).unwrap(), caller);

    let approval = host.symbol_approval_control();
    let (commit, approval_result) = tokio::join!(
        symbols.apply_rename(&plan.plan_id),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let Some(pending) = approval.pending().await.into_iter().next() {
                        return approval.respond(&pending.approval_id, true).await;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }).await.expect("Standalone rename approval was never requested")
        },
    );
    approval_result.unwrap();
    assert_eq!(commit.unwrap().files.len(), 2);
    for path in ["typescript/shared.ts", "typescript/main.ts"] {
        let content = std::fs::read_to_string(workspace.path().join(path)).unwrap();
        assert!(content.contains("greetingStage3"), "{path}: {content}");
        assert!(!content.contains("greeting("), "{path}: {content}");
    }
    symbols.deactivate().await.unwrap();
}
