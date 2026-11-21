#![allow(clippy::result_large_err, reason = "Tests exercise the fixed public FlintError contract")]

use flint_core::{expand_word, ErrorCode, ExpansionContext, ExpansionStatus, Span, SubstitutionResult, Word};
use std::collections::BTreeMap;

fn word(raw: &str) -> Word {
    Word {
        raw: raw.into(),
        span: Span {
            start: 0,
            end: raw.len(),
        },
        offsets: Vec::new(),
    }
}

#[test]
fn deterministic_expansion_forms() {
    let mut vars = BTreeMap::from([(String::from("NAME"), String::from("hello world"))]);
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: Some("/home/flint"),
    };
    assert_eq!(
        expand_word(&word("$NAME"), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None }).unwrap().fields,
        vec!["hello".to_string(), "world".to_string()]
    );
    assert_eq!(
        expand_word(&word("\"$NAME\""), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None }).unwrap().fields,
        vec!["hello world".to_string()]
    );
    assert_eq!(
        expand_word(&word("${MISSING:-fallback}"), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None })
            .unwrap()
            .fields,
        vec!["fallback".to_string()]
    );
    assert_eq!(
        expand_word(&word("~/*.rs"), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None }).unwrap().fields,
        vec!["/home/flint/*.rs".to_string()]
    );
    assert!(expand_word(&word("*.rs"), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None }).unwrap().requests_glob);
    assert_eq!(
        expand_word(&word("$((2 + 3 * 4))"), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None })
            .unwrap()
            .fields,
        vec!["14".to_string()]
    );
}

#[test]
fn backslashes_only_escape_language_metacharacters() {
    let mut vars = BTreeMap::new();
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: None,
    };
    let cases = [
        (r"E:\flint_standalone\README.md", r"E:\flint_standalone\README.md"),
        (r"E:\", r"E:\"),
        (r"path\ with\ spaces", "path with spaces"),
        (r#""C:\src\main.rs""#, r"C:\src\main.rs"),
        (
            r#""quote:\" slash:\\ dollar:\$ tick:\` unknown:\q""#,
            "quote:\" slash:\\ dollar:$ tick:` unknown:\\q",
        ),
    ];

    for (raw, expected) in cases {
        assert_eq!(
            expand_word(&word(raw), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None }).unwrap().fields,
            vec![expected.to_string()],
            "input: {raw}"
        );
    }
}

#[test]
fn c03_backslash_and_windows_path_contract() {
    let mut vars = BTreeMap::new();
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: None,
    };
    let cases = [
        ("\\(", "("),
        ("\\)", ")"),
        ("\\!", "!"),
        ("\\#", "#"),
        ("\\$", "$"),
        ("\\*", "*"),
        ("\\?", "?"),
        ("\\[", "["),
        ("\\]", "]"),
        ("\\{", "{"),
        ("\\}", "}"),
        ("\\ ", " "),
        ("\\\"", "\""),
        ("\\'", "'"),
        ("\\\\", "\\"),
        ("\\a", "a"),
        (r#"'a\b'"#, r"a\b"),
        (r#""a\b""#, r"a\b"),
        (r#""a\$b""#, "a$b"),
        (r#""a\"b""#, "a\"b"),
        (r#""a\\b""#, r"a\b"),
        (r"C:\foo\bar", r"C:\foo\bar"),
        (r"C:\\foo", r"C:\\foo"),
        (r".\foo", ".foo"),
        (r"..\foo", "..foo"),
        (r"path\with\spaces", "pathwithspaces"),
        (r"foo\ bar", "foo bar"),
        (r"foo\*bar", "foo*bar"),
        (r"foo\(bar\)", "foo(bar)"),
        (r"a\|b", "a|b"),
        (r"a\&b", "a&b"),
        (r"a\;b", "a;b"),
    ];
    for (raw, expected) in cases {
        assert_eq!(
            expand_word(
                &word(raw),
                &mut context,
                &[],
                &mut ExpansionStatus { current: 0, last_substitution: None },
            )
            .unwrap()
            .fields,
            vec![expected.to_string()],
            "input: {raw}"
        );
    }
}

#[test]
fn c20_backslash_separator_provenance_preserves_active_globs() {
    let mut vars = BTreeMap::new();
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: None,
    };
    let escaped = expand_word(
        &word(r"CaseDir\\Alpha\\*.RS"),
        &mut context,
        &[],
        &mut ExpansionStatus { current: 0, last_substitution: None },
    )
    .unwrap();
    assert_eq!(escaped.fields, [r"CaseDir\Alpha\*.RS"]);
    assert_eq!(escaped.fields[0].matches('\\').count(), 2);
    let escaped_star = escaped.fields[0].find('*').unwrap();
    assert!(escaped.glob_masks[0][escaped_star]);
    assert!(escaped.backslash_separator_masks[0]
        .iter()
        .enumerate()
        .filter(|(index, _)| escaped.fields[0].chars().nth(*index) == Some('\\'))
        .all(|(_, is_separator)| !*is_separator));

    let quoted_windows = expand_word(
        &word(r"'C:\CaseDir\Alpha\'*.RS"),
        &mut context,
        &[],
        &mut ExpansionStatus { current: 0, last_substitution: None },
    )
    .unwrap();
    assert!(quoted_windows.fields[0].contains('\\'));
    let quoted_star = quoted_windows.fields[0].find('*').unwrap();
    assert!(quoted_windows.glob_masks[0][quoted_star]);
    assert!(quoted_windows.backslash_separator_masks[0]
        .iter()
        .enumerate()
        .filter(|(index, _)| quoted_windows.fields[0].chars().nth(*index) == Some('\\'))
        .all(|(_, is_separator)| *is_separator));
}

#[test]
fn c04_field_splitting_preserves_mixed_quote_provenance() {
    let cases = [
        ("\"pre \"$X", "a b", vec!["pre a", "b"]),
        ("$X\" post\"", "a b", vec!["a", "b post"]),
        ("\"pre \"$X\" post\"", "a b", vec!["pre a", "b post"]),
        ("$X", "", Vec::<&str>::new()),
        ("\"$X\"", "", vec![""]),
        ("$X", " ", Vec::<&str>::new()),
        ("\"$X\"", " ", vec![" "]),
        ("pre$X", " ", vec!["pre"]),
        ("$X\"post\"", " ", vec!["post"]),
    ];
    for (raw, value, expected) in cases {
        let mut variables = BTreeMap::from([(String::from("X"), value.into())]);
        let mut context = ExpansionContext {
            variables: &mut variables,
            home: None,
        };
        let actual = expand_word(
            &word(raw),
            &mut context,
            &[],
            &mut ExpansionStatus { current: 0, last_substitution: None },
        )
        .unwrap()
        .fields;
        assert_eq!(actual, expected, "input: {raw}, X={value:?}");
    }

    for value in ["a\u{00a0}b", "a\u{2003}b", "a\u{3000}b"] {
        let mut variables = BTreeMap::from([(String::from("X"), value.into())]);
        let mut context = ExpansionContext {
            variables: &mut variables,
            home: None,
        };
        let actual = expand_word(
            &word("$X"),
            &mut context,
            &[],
            &mut ExpansionStatus { current: 0, last_substitution: None },
        )
        .unwrap()
        .fields;
        assert_eq!(actual, vec!["a", "b"], "Unicode whitespace value: {value:?}");
    }

    let mut variables = BTreeMap::new();
    let mut context = ExpansionContext {
        variables: &mut variables,
        home: None,
    };
    let mixed = expand_word(
        &word("\"pre \"$(printf 'a b')"),
        &mut context,
        &spliced(&["a b\n"]),
        &mut ExpansionStatus { current: 0, last_substitution: None },
    )
    .unwrap();
    assert_eq!(mixed.fields, vec!["pre a", "b"]);
}

#[test]
fn expansion_errors_are_typed() {
    let mut vars = BTreeMap::new();
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: None,
    };
    assert_eq!(
        expand_word(&word("$((1/0))"), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None }).unwrap_err().code,
        ErrorCode::ArithmeticError
    );
    assert_eq!(
        expand_word(&word("$((9223372036854775807+1))"), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None })
            .unwrap_err()
            .code,
        ErrorCode::ArithmeticError
    );
}

fn spliced(substitutions: &[&str]) -> Vec<SubstitutionResult> {
    substitutions
        .iter()
        .map(|stdout| SubstitutionResult {
            stdout: stdout.to_string(),
            status: 0,
        })
        .collect()
}

#[test]
fn command_substitution_output_is_spliced_with_bash_quoting_semantics() {
    let mut vars = BTreeMap::new();
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: None,
    };
    // Unquoted output is field-split and glob-marked.
    let expanded = expand_word(&word("$(printf 'a b')"), &mut context, &spliced(&["a b\n"]), &mut ExpansionStatus { current: 0, last_substitution: None }).unwrap();
    assert_eq!(expanded.fields, vec!["a", "b"]);
    assert!(!expanded.requests_glob);
    // Quoted output stays one field, newlines intact after trailing trim.
    let expanded = expand_word(
        &word("\"$(printf 'a b')\""),
        &mut context,
        &spliced(&["a b\n"]),
        &mut ExpansionStatus { current: 0, last_substitution: None },
    )
    .unwrap();
    assert_eq!(expanded.fields, vec!["a b"]);
    assert!(!expanded.requests_glob);
    // Joined into an ordinary word.
    let expanded = expand_word(
        &word("pre$(printf mid)post"),
        &mut context,
        &spliced(&["mid\n"]),
        &mut ExpansionStatus { current: 0, last_substitution: None },
    )
    .unwrap();
    assert_eq!(expanded.fields, vec!["premidpost"]);
    // ALL trailing newlines are stripped, matching bash.
    let expanded = expand_word(
        &word("[$(printf 'x\n\n\n')]"),
        &mut context,
        &spliced(&["x\n\n\n"]),
        &mut ExpansionStatus { current: 0, last_substitution: None },
    )
    .unwrap();
    assert_eq!(expanded.fields, vec!["[x]"]);
    // Empty output: quoted yields one empty field, while an unquoted expansion
    // contributes zero fields under the C04 provenance contract.
    let expanded = expand_word(&word("\"$(printf '')\""), &mut context, &spliced(&[""]), &mut ExpansionStatus { current: 0, last_substitution: None }).unwrap();
    assert_eq!(expanded.fields, vec![""]);
    let expanded = expand_word(&word("$(printf '')"), &mut context, &spliced(&[""]), &mut ExpansionStatus { current: 0, last_substitution: None }).unwrap();
    assert!(expanded.fields.is_empty());
    // Two substitutions splice in scan order.
    let expanded = expand_word(
        &word("$(printf a)$(printf b)"),
        &mut context,
        &spliced(&["a\n", "b\n"]),
        &mut ExpansionStatus { current: 0, last_substitution: None },
    )
    .unwrap();
    assert_eq!(expanded.fields, vec!["ab"]);
}

#[test]
fn single_quotes_suppress_every_expansion_including_substitution() {
    let mut vars = BTreeMap::from([(String::from("NAME"), String::from("val"))]);
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: None,
    };
    assert_eq!(
        expand_word(&word("'$NAME'"), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None }).unwrap().fields,
        vec!["$NAME"]
    );
    assert_eq!(
        expand_word(&word("'$(printf x)'"), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None })
            .unwrap()
            .fields,
        vec!["$(printf x)"]
    );
    // Escaped dollars stay literal, quoted or not.
    assert_eq!(
        expand_word(&word(r"\$(printf_x)"), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None })
            .unwrap()
            .fields,
        vec!["$(printf_x)"]
    );
    assert_eq!(
        expand_word(&word(r#""\$(printf x)""#), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None })
            .unwrap()
            .fields,
        vec!["$(printf x)"]
    );
}

#[test]
fn command_substitution_scanner_extracts_balanced_bodies_in_order() {
    use flint_core::command_substitutions;
    assert_eq!(
        command_substitutions("$(printf x)").unwrap(),
        vec!["printf x"]
    );
    assert_eq!(
        command_substitutions("pre$(echo a)b$(echo c)").unwrap(),
        vec!["echo a", "echo c"]
    );
    // Nested substitution stays INSIDE one body.
    assert_eq!(
        command_substitutions("$(echo $(printf deep))").unwrap(),
        vec!["echo $(printf deep)"]
    );
    // Inner quotes, pipes, and separators stay inside one body.
    assert_eq!(
        command_substitutions("$(printf 'a b' | tr a z && echo done)").unwrap(),
        vec!["printf 'a b' | tr a z && echo done"]
    );
    // Arithmetic is not a substitution.
    assert_eq!(command_substitutions("$((1+2))").unwrap(), Vec::<String>::new());
    // Single quotes suppress; double quotes carry; escapes defeat.
    assert_eq!(command_substitutions("'$(x)'").unwrap(), Vec::<String>::new());
    assert_eq!(command_substitutions(r"\$(x)").unwrap(), Vec::<String>::new());
    assert_eq!(command_substitutions("\"$(x)\"").unwrap(), vec!["x"]);
    // Unclosed substitution refuses honestly.
    let error = command_substitutions("$(printf x").unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidExpansion);
}

#[test]
fn unclosed_substitution_refuses_rather_than_truncating() {
    let mut vars = BTreeMap::new();
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: None,
    };
    let error = expand_word(&word("$(printf x"), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None }).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidExpansion);
    // A substitution found in the word with no executed output is refused —
    // never silently expanded to empty text.
    let error = expand_word(&word("$(printf x)"), &mut context, &[], &mut ExpansionStatus { current: 0, last_substitution: None }).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidExpansion);
}

#[test]
fn status_flows_through_expansion_like_bash() {
    let mut vars = BTreeMap::new();
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: None,
    };
    // `$?` reads the status the command was seeded with.
    let mut status = ExpansionStatus { current: 7, last_substitution: None };
    assert_eq!(
        expand_word(&word("$?"), &mut context, &[], &mut status)
            .unwrap()
            .fields,
        vec!["7"]
    );
    // A substitution updates the status AT SPLICE TIME: `$?` later in the
    // same word sees the substitution's exit status, `$?` in the prefix
    // would have seen the old one.
    let mut status = ExpansionStatus { current: 1, last_substitution: None };
    let expanded = expand_word(
        &word("$(printf a)$?"),
        &mut context,
        &[SubstitutionResult {
            stdout: "a\n".into(),
            status: 0,
        }],
        &mut status,
    )
    .unwrap();
    assert_eq!(expanded.fields, vec!["a0"]);
}

#[test]
fn braced_special_parameters_route_like_bare_ones() {
    let mut vars = BTreeMap::new();
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: None,
    };
    let mut status = ExpansionStatus { current: 3, last_substitution: None };
    assert_eq!(
        expand_word(&word("${?}"), &mut context, &[], &mut status)
            .unwrap()
            .fields,
        vec!["3"]
    );
    assert_eq!(
        expand_word(&word("${1}"), &mut context, &[], &mut status)
            .unwrap()
            .fields,
        Vec::<String>::new()
    );
    // Braced unmodelled forms refuse with the same honesty as bare ones.
    let error = expand_word(&word("${0}"), &mut context, &[], &mut status).unwrap_err();
    assert_eq!(error.code, ErrorCode::UnsupportedConstruct);
}

#[test]
fn expansion_error_after_normalized_backtick_preserves_original_span() {
    let script = flint_core::parse("echo `true`$0").unwrap();
    let word = &script.lists[0].first.commands[0].words[1];
    let mut vars = BTreeMap::new();
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: None,
    };
    let mut status = ExpansionStatus {
        current: 0,
        last_substitution: None,
    };
    let substitutions = [SubstitutionResult {
        stdout: String::new(),
        status: 0,
    }];
    let error = expand_word(word, &mut context, &substitutions, &mut status).unwrap_err();
    assert_eq!(error.code, ErrorCode::UnsupportedConstruct);
    assert_eq!(error.span, Some(Span { start: 11, end: 13 }));
}

#[test]
fn braced_parameter_defaults_and_length_follow_the_embedded_contract() {
    let mut vars = BTreeMap::from([
        (String::from("EMPTY"), String::new()),
        (String::from("ASCII"), String::from("abc")),
        (String::from("UNICODE"), String::from("é")),
        (String::from("SPACES"), String::from("a b")),
        (String::from("Y"), String::from("expanded")),
    ]);
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: None,
    };

    assert_eq!(
        expand_word(
            &word("${MISSING:-fallback}"),
            &mut context,
            &[],
            &mut ExpansionStatus {
                current: 0,
                last_substitution: None,
            },
        )
        .unwrap()
        .fields,
        vec!["fallback"]
    );
    assert_eq!(
        expand_word(
            &word("${EMPTY:-fallback}"),
            &mut context,
            &[],
            &mut ExpansionStatus {
                current: 0,
                last_substitution: None,
            },
        )
        .unwrap()
        .fields,
        vec!["fallback"]
    );
    assert_eq!(
        expand_word(
            &word("${ASCII:+present}"),
            &mut context,
            &[],
            &mut ExpansionStatus {
                current: 0,
                last_substitution: None,
            },
        )
        .unwrap()
        .fields,
        vec!["present"]
    );
    assert_eq!(
        expand_word(
            &word("${EMPTY:+present}"),
            &mut context,
            &[],
            &mut ExpansionStatus {
                current: 0,
                last_substitution: None,
            },
        )
        .unwrap()
        .fields,
        Vec::<String>::new()
    );

    for (raw, expected) in [
        ("${#MISSING}", "0"),
        ("${#EMPTY}", "0"),
        ("${#ASCII}", "3"),
        ("${#UNICODE}", "1"),
        ("${#SPACES}", "3"),
        ("\"${#SPACES}\"", "3"),
    ] {
        assert_eq!(
            expand_word(
                &word(raw),
                &mut context,
                &[],
                &mut ExpansionStatus {
                    current: 0,
                    last_substitution: None,
                },
            )
            .unwrap()
            .fields,
            vec![expected],
            "input: {raw}"
        );
    }

    // Replacement words are not recursively expanded; the outer quote
    // controls splitting and glob eligibility.
    assert_eq!(
        expand_word(
            &word("${MISSING:-$Y}"),
            &mut context,
            &[],
            &mut ExpansionStatus {
                current: 0,
                last_substitution: None,
            },
        )
        .unwrap()
        .fields,
        vec!["$Y"]
    );
    assert_eq!(
        expand_word(
            &word("${MISSING:-a b}"),
            &mut context,
            &[],
            &mut ExpansionStatus {
                current: 0,
                last_substitution: None,
            },
        )
        .unwrap()
        .fields,
        vec!["a", "b"]
    );
    assert_eq!(
        expand_word(
            &word("\"${MISSING:-a b}\""),
            &mut context,
            &[],
            &mut ExpansionStatus {
                current: 0,
                last_substitution: None,
            },
        )
        .unwrap()
        .fields,
        vec!["a b"]
    );
    assert_eq!(
        expand_word(
            &word("'${MISSING:-a b}'"),
            &mut context,
            &[],
            &mut ExpansionStatus {
                current: 0,
                last_substitution: None,
            },
        )
        .unwrap()
        .fields,
        vec!["${MISSING:-a b}"]
    );

    let expanded = expand_word(
        &word("${MISSING:-*.rs}"),
        &mut context,
        &[],
        &mut ExpansionStatus {
            current: 0,
            last_substitution: None,
        },
    )
    .unwrap();
    assert_eq!(expanded.fields, vec!["*.rs"]);
    assert!(expanded.requests_glob);
    let expanded = expand_word(
        &word("\"${MISSING:-*.rs}\""),
        &mut context,
        &[],
        &mut ExpansionStatus {
            current: 0,
            last_substitution: None,
        },
    )
    .unwrap();
    assert_eq!(expanded.fields, vec!["*.rs"]);
    assert!(!expanded.requests_glob);
}

#[test]
fn braced_assignment_mutates_left_to_right_without_changing_status() {
    let mut vars = BTreeMap::new();
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: None,
    };
    let mut status = ExpansionStatus {
        current: 7,
        last_substitution: None,
    };
    let expanded = expand_word(
        &word("${X:=one}:$X $?"),
        &mut context,
        &[],
        &mut status,
    )
    .unwrap();
    assert_eq!(expanded.fields, vec!["one:one", "7"]);
    assert_eq!(vars.get("X").map(String::as_str), Some("one"));
    assert_eq!(status.current, 7);
    assert_eq!(status.last_substitution, None);

    let mut vars = BTreeMap::new();
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: None,
    };
    let expanded = expand_word(
        &word("${X:=one}${X:=two}$X"),
        &mut context,
        &[],
        &mut ExpansionStatus {
            current: 0,
            last_substitution: None,
        },
    )
    .unwrap();
    assert_eq!(expanded.fields, vec!["oneoneone"]);
    assert_eq!(vars.get("X").map(String::as_str), Some("one"));
}

#[test]
fn braced_replacement_words_do_not_become_command_substitutions() {
    use flint_core::command_substitutions;

    assert_eq!(
        command_substitutions("${MISSING:=$(printf two)}").unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn advanced_braced_affixes_are_explicitly_refused() {
    let mut vars = BTreeMap::new();
    let mut context = ExpansionContext {
        variables: &mut vars,
        home: None,
    };
    let error = expand_word(
        &word("${X%.txt}"),
        &mut context,
        &[],
        &mut ExpansionStatus {
            current: 0,
            last_substitution: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::UnsupportedConstruct);
    assert_eq!(error.construct.as_deref(), Some("braced-affix"));
}

#[test]
fn c06_braced_variable_names_are_ascii_identifiers() {
    let mut vars = BTreeMap::from([
        (String::from("X"), String::from("upper")),
        (String::from("x"), String::from("lower")),
        (String::from("_"), String::from("underscore")),
        (String::from("_X"), String::from("prefixed")),
        (String::from("X1"), String::from("numbered")),
        (String::from("abc_123"), String::from("mixed")),
        (String::from("1X"), String::from("must-not-leak")),
        (String::from("é"), String::from("must-not-leak")),
    ]);
    let expand = |raw: &str, variables: &mut BTreeMap<String, String>| {
        let mut context = ExpansionContext {
            variables,
            home: None,
        };
        expand_word(
            &word(raw),
            &mut context,
            &[],
            &mut ExpansionStatus {
                current: 7,
                last_substitution: None,
            },
        )
    };

    for (raw, expected) in [
        ("${X}", "upper"),
        ("${x}", "lower"),
        ("${_}", "underscore"),
        ("${_X}", "prefixed"),
        ("${X1}", "numbered"),
        ("${abc_123}", "mixed"),
        ("${#X}", "5"),
        ("${MISSING:-word}", "word"),
        ("${X:+present}", "present"),
    ] {
        assert_eq!(
            expand(raw, &mut vars).unwrap().fields,
            vec![expected],
            "raw={raw}"
        );
    }

    assert_eq!(expand("${?}", &mut vars).unwrap().fields, vec!["7"]);
    assert_eq!(expand("${#}", &mut vars).unwrap().fields, vec!["0"]);
    for raw in ["${@}", "${*}", "${1}", "${9}"] {
        assert!(expand(raw, &mut vars).unwrap().fields.is_empty(), "raw={raw}");
    }
    for raw in ["${0}", "${-}"] {
        assert_eq!(
            expand(raw, &mut vars).unwrap_err().code,
            ErrorCode::UnsupportedConstruct,
            "raw={raw}"
        );
    }
    assert_eq!(
        expand("${X/Y}", &mut vars).unwrap_err().code,
        ErrorCode::UnsupportedConstruct
    );

    for raw in [
        "${1X}",
        "${X-Y}",
        "${X.Y}",
        "${X Y}",
        "${X:}",
        "${X!}",
        "${10}",
        "${}",
        "${ }",
        "${::}",
        "${foo bar}",
        "${é}",
        "${变量}",
        "\"${1X}\"",
    ] {
        let before = vars.clone();
        let error = expand(raw, &mut vars).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidExpansion, "raw={raw}");
        assert_eq!(error.message, "invalid variable name", "raw={raw}");
        assert_eq!(vars, before, "invalid expansion mutated state: {raw}");
    }

    for raw in ["${1X:=value}", "${X-Y:=value}", "${:=value}"] {
        let before = vars.clone();
        let error = expand(raw, &mut vars).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidExpansion, "raw={raw}");
        assert_eq!(vars, before, "invalid := mutated state: {raw}");
    }

    assert_eq!(
        expand("'${1X}'", &mut vars).unwrap().fields,
        vec!["${1X}"]
    );
    assert_eq!(
        expand("${VALID:=value}", &mut vars).unwrap().fields,
        vec!["value"]
    );
    assert_eq!(vars.get("VALID").map(String::as_str), Some("value"));
}

#[test]
fn c07_arithmetic_contract_is_checked_i64() {
    let mut vars = BTreeMap::new();
    let expand = |raw: &str, variables: &mut BTreeMap<String, String>| {
        let mut context = ExpansionContext {
            variables,
            home: None,
        };
        expand_word(
            &word(raw),
            &mut context,
            &[],
            &mut ExpansionStatus {
                current: 0,
                last_substitution: None,
            },
        )
    };
    for (expression, expected) in [
        ("1 + 2", "3"),
        ("5 - 2", "3"),
        ("3 * 4", "12"),
        ("8 / 2", "4"),
        ("7 % 3", "1"),
        ("1 + 2 * 3", "7"),
        ("8 / 4 + 1", "3"),
        ("10 - 2 * 3", "4"),
        ("8 / 4 / 2", "1"),
        ("16 / 4 / 2", "2"),
        ("10 - 3 - 2", "5"),
        ("20 % 7 % 3", "0"),
        ("(1 + 2) * 3", "9"),
        ("8 / (4 / 2)", "4"),
        ("((2 + 3) * 4)", "20"),
        ("-1", "-1"),
        ("+1", "1"),
        ("-(1 + 2)", "-3"),
        ("1 * -2", "-2"),
        ("--1", "1"),
        ("+-1", "-1"),
        ("010 + 2", "12"),
        ("  1\t+\n2  ", "3"),
        ("9223372036854775807", "9223372036854775807"),
        ("-9223372036854775807 - 1", "-9223372036854775808"),
    ] {
        let raw = format!("$(({expression}))");
        assert_eq!(
            expand(&raw, &mut vars).unwrap().fields,
            vec![expected],
            "expression={expression}"
        );
    }

    assert_eq!(
        expand("\"$((1 + 2))\"", &mut vars).unwrap().fields,
        vec!["3"]
    );
    assert_eq!(
        expand("pre$((1 + 2))post", &mut vars).unwrap().fields,
        vec!["pre3post"]
    );

    for (expression, message) in [
        ("1 / 0", "division by zero"),
        ("1 % 0", "division by zero"),
        ("9223372036854775807 + 1", "arithmetic overflow"),
        ("-9223372036854775807 - 2", "arithmetic overflow"),
        ("9223372036854775808", "arithmetic overflow"),
        ("(-9223372036854775807 - 1) / -1", "arithmetic overflow"),
        ("1 +", "expected integer"),
        ("* 2", "expected integer"),
        ("1 2", "invalid arithmetic expression"),
        ("1 & 2", "invalid arithmetic expression"),
    ] {
        let raw = format!("$(({expression}))");
        let error = expand(&raw, &mut vars).unwrap_err();
        assert_eq!(error.code, ErrorCode::ArithmeticError, "expression={expression}");
        assert_eq!(error.message, message, "expression={expression}");
    }

    let unmatched = expand("$(((1 + 2))", &mut vars).unwrap_err();
    assert!(matches!(
        unmatched.code,
        ErrorCode::ArithmeticError | ErrorCode::InvalidExpansion
    ));

    let mut variable_vars = BTreeMap::from([
        (String::from("X"), String::from("3")),
        (String::from("Y"), String::from("2")),
        (String::from("NEGATIVE"), String::from("-4")),
        (String::from("LEADING_ZERO"), String::from("08")),
        (String::from("MAX"), String::from("9223372036854775807")),
        (String::from("EXPRESSION"), String::from("1 + 2")),
        (String::from("WHITESPACE"), String::from(" 3 ")),
        (String::from("BAD"), String::from("abc")),
        (String::from("EMPTY"), String::new()),
    ]);
    assert_eq!(
        expand("$((X + 1))", &mut variable_vars)
            .unwrap()
            .fields,
        vec!["4"]
    );
    assert_eq!(
        expand("$((X * 2))", &mut variable_vars)
            .unwrap()
            .fields,
        vec!["6"]
    );
    assert_eq!(
        expand("$((X + Y))", &mut variable_vars)
            .unwrap()
            .fields,
        vec!["5"]
    );
    assert_eq!(
        expand("$((NEGATIVE + 1))", &mut variable_vars)
            .unwrap()
            .fields,
        vec!["-3"]
    );
    assert_eq!(
        expand("$((LEADING_ZERO + 1))", &mut variable_vars)
            .unwrap()
            .fields,
        vec!["9"]
    );
    for name in ["EXPRESSION", "WHITESPACE", "BAD", "EMPTY", "MISSING"] {
        let raw = format!("$(({name} + 1))");
        let error = expand(&raw, &mut variable_vars).unwrap_err();
        assert_eq!(error.code, ErrorCode::ArithmeticError, "raw={raw}");
        assert_eq!(
            error.message,
            format!("unsupported arithmetic expression: {name}"),
            "raw={raw}"
        );
    }
    let overflow = expand("$((MAX + 1))", &mut variable_vars).unwrap_err();
    assert_eq!(overflow.code, ErrorCode::ArithmeticError);
    assert_eq!(overflow.message, "arithmetic overflow");
    for raw in ["$(( $X + 1 ))", "$(( ${X} + 1 ))"] {
        assert_eq!(
            expand(raw, &mut variable_vars).unwrap_err().code,
            ErrorCode::ArithmeticError,
            "raw={raw}"
        );
    }
}
