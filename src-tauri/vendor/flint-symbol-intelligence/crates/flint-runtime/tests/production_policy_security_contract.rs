use flint_runtime::{HostPolicyConfig, PolicyProfile};
#[cfg(windows)]
use flint_runtime::{PolicyEngine, PolicyDecision, AuthorizationRequest};

#[tokio::test]
#[cfg(windows)]
async fn windows_case_alias_cannot_rewrite_control_plane() {
    let project=tempfile::tempdir().unwrap(); let state=tempfile::tempdir().unwrap();
    let policy=HostPolicyConfig::load(PolicyProfile::Operator,None,project.path(),state.path()).unwrap();
    for name in ["CAPABILITIES-V1.JSON", "Evidence/new.jsonl", "GrAnTs/new.json"] {
        let decision=policy.evaluate(AuthorizationRequest::FileWrite {execution_id:"test".into(),path:state.path().join(name)}).await.unwrap();
        assert!(matches!(decision,PolicyDecision::Deny {..}),"case alias {name}: {decision:?}");
    }
}

#[test]
fn restricted_profile_rejects_explicit_widening_and_bad_modes() {
    let project=tempfile::tempdir().unwrap(); let state=tempfile::tempdir().unwrap(); let area=tempfile::tempdir().unwrap();
    let file=area.path().join("rules.toml");
    for bytes in [
        "schema_version=1\n[filesystem]\nmode='os'\n[network]\nmode='deny'\n[process]\nmode='granted-only'\n",
        "schema_version=1\n[filesystem]\nmode='roots'\n[network]\nmode='allow'\n[process]\nmode='granted-only'\n",
        "schema_version=1\n[filesystem]\nmode='roots'\n[network]\nmode='deny'\n[process]\nmode='ambient-path'\n",
    ] {
        std::fs::write(&file,bytes).unwrap();
        assert!(HostPolicyConfig::load(PolicyProfile::Locked,Some(&file),project.path(),state.path()).is_err());
    }
}

#[test]
fn unreadable_or_oversize_explicit_policy_does_not_fall_back() {
    let project=tempfile::tempdir().unwrap(); let state=tempfile::tempdir().unwrap(); let area=tempfile::tempdir().unwrap();
    let file=area.path().join("rules.toml");
    assert!(HostPolicyConfig::load(PolicyProfile::Operator,Some(&file),project.path(),state.path()).is_err());
    std::fs::write(&file,vec![b' ';1024*1024+1]).unwrap();
    assert!(HostPolicyConfig::load(PolicyProfile::Operator,Some(&file),project.path(),state.path()).is_err());
}

#[test]
fn effective_policy_inspection_obeys_public_camel_case_contract() {
    let project=tempfile::tempdir().unwrap(); let state=tempfile::tempdir().unwrap();
    let policy=HostPolicyConfig::load(PolicyProfile::TrustedWorkspace,None,project.path(),state.path()).unwrap();
    let value=serde_json::to_value(policy).unwrap();
    assert!(value["filesystem"]["readRoots"].is_array(),"{value}");
    assert!(value["filesystem"].get("read_roots").is_none(),"{value}");
}
