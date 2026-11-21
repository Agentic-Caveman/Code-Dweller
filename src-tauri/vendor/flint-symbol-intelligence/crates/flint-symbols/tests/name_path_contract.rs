use flint_symbols::{disambiguate_overloads, NameMatchMode, NamePath, OverloadCandidate};

#[test]
fn exact_paths_match_final_suffix_and_document_absolute_forms() {
    let full = NamePath::parse("/module/Service/handle").unwrap();
    assert!(NamePath::parse("handle")
        .unwrap()
        .matches(&full, NameMatchMode::Exact));
    assert!(NamePath::parse("Service/handle")
        .unwrap()
        .matches(&full, NameMatchMode::Exact));
    assert!(NamePath::parse("/module/Service/handle")
        .unwrap()
        .matches(&full, NameMatchMode::Exact));
    assert!(!NamePath::parse("/Service/handle")
        .unwrap()
        .matches(&full, NameMatchMode::Exact));
}

#[test]
fn substring_applies_only_to_the_final_segment() {
    let full = NamePath::parse("module/Service/handle_request").unwrap();
    assert!(NamePath::parse("handle")
        .unwrap()
        .matches(&full, NameMatchMode::Substring));
    assert!(!NamePath::parse("Serv")
        .unwrap()
        .matches(&full, NameMatchMode::Substring));
}

#[test]
fn segment_escaping_is_round_trip_and_byte_stable() {
    let path = NamePath::from_segments(false, ["module", "Service/API", "handle~raw"]).unwrap();
    assert_eq!(path.as_str(), "module/Service~1API/handle~0raw");
    assert_eq!(
        NamePath::parse(path.as_str()).unwrap().segments(),
        vec!["module", "Service/API", "handle~raw"]
    );
}

#[test]
fn overload_indices_are_deterministic_across_input_order() {
    let first = vec![
        OverloadCandidate::new("handle", "20:1:method"),
        OverloadCandidate::new("handle", "10:1:method"),
        OverloadCandidate::new("other", "30:1:method"),
    ];
    let second = vec![first[2].clone(), first[0].clone(), first[1].clone()];
    let a = disambiguate_overloads(&first);
    let b = disambiguate_overloads(&second);
    assert_eq!(a, b);
    assert_eq!(a[0].segment, "handle[0]");
    assert_eq!(a[1].segment, "handle[1]");
    assert_eq!(a[2].segment, "other");
}
