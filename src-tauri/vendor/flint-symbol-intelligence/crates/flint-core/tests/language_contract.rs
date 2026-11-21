use flint_core::{check, parse, ErrorCode, RedirectionKind};

#[test]
fn foundation_language_contract() {
    let empty = parse("").unwrap();
    assert!(empty.lists.is_empty());
    let script =
        parse("echo 'hello world' | cat && printf ok; echo E:\\src\\main.rs\n# comment\ntrue")
            .unwrap();
    assert_eq!(script.lists.len(), 3);
    assert_eq!(script.id, 1);
    assert!(
        script.lists[0].first.commands[0].span.start < script.lists[0].first.commands[1].span.end
    );
    assert_eq!(
        script.lists[0].first.commands[0].words[1].raw,
        "'hello world'"
    );
    assert_eq!(script.lists[0].first.commands[0].id, 4);
    let redirs = parse("cat 2>&1 >out >>log <input").unwrap().lists[0]
        .first
        .commands[0]
        .redirections
        .clone();
    assert_eq!(redirs.len(), 4);
    assert_eq!(redirs[0].kind, RedirectionKind::DuplicateOutput);
    assert_eq!(redirs[0].fd, Some(2));
    assert_eq!(redirs[1].kind, RedirectionKind::Write);
    assert_eq!(redirs[2].kind, RedirectionKind::Append);
    assert_eq!(redirs[3].kind, RedirectionKind::Read);
}

#[test]
fn unquoted_windows_path_may_end_in_a_backslash() {
    let script = parse(r"cat E:\").expect("a trailing native separator is literal");
    assert_eq!(
        script.lists[0].first.commands[0].words[1].raw,
        r"E:\"
    );
}

#[test]
fn foundation_rejects_unsupported_constructs() {
    for script in [
        "if true; then echo x; fi",
        "echo x &",
        // An unclosed substitution must refuse, never truncate.
        "echo $(printf x",
    ] {
        let error = check(script).unwrap_err();
        assert!(matches!(
            error.code,
            ErrorCode::UnsupportedConstruct | ErrorCode::ParseError
        ));
    }
    // Command substitution IS foundation language now, suppressed or escaped
    // or live.
    assert!(check("echo '$(pwd)' \"\\$(pwd)\"").is_ok());
    assert!(check("echo $(pwd)").is_ok());
    assert!(check("echo $(printf 'a b' | sort)").is_ok());
    assert!(check("echo $(true && printf ok)").is_ok());
    assert!(check("echo \"pre$(printf mid)post\"").is_ok());
}

#[test]
fn c08_backticks_normalize_to_the_existing_substitution_contract() {
    let active = check("echo `printf nested`").unwrap();
    assert_eq!(
        active.lists[0].first.commands[0].words[1].raw,
        "$(printf nested)"
    );

    let quoted = check("echo '`printf literal`'").unwrap();
    assert_eq!(
        quoted.lists[0].first.commands[0].words[1].raw,
        "'`printf literal`'"
    );

    let escaped = check(r"echo \`printf literal\`").unwrap();
    assert_eq!(
        escaped.lists[0].first.commands[0]
            .words
            .iter()
            .map(|word| word.raw.as_str())
            .collect::<Vec<_>>(),
        vec!["echo", r"\`printf", r"literal\`"]
    );

    let double_quoted = check(r#"echo "`printf nested`""#).unwrap();
    assert_eq!(
        double_quoted.lists[0].first.commands[0].words[1].raw,
        r#""$(printf nested)""#
    );

    let attached = check(r#"echo "pre `printf mid`post""#).unwrap();
    assert_eq!(
        attached.lists[0].first.commands[0].words[1].raw,
        r#""pre $(printf mid)post""#
    );

    let nested = check(r#"echo `echo "$(printf deep)"`"#).unwrap();
    assert_eq!(
        nested.lists[0].first.commands[0].words[1].raw,
        r#"$(echo "$(printf deep)")"#
    );

    let quoted_hash = check(r#"echo " # `printf nested`""#).unwrap();
    assert_eq!(
        quoted_hash.lists[0].first.commands[0].words[1].raw,
        r#"" # $(printf nested)""#
    );

    let error = check("echo `printf x").unwrap_err();
    assert_eq!(error.code, ErrorCode::ParseError);
    assert_eq!(error.message, "unterminated backtick command substitution");
    assert_eq!(error.span.unwrap().start, 5);
}

#[test]
fn c08_backticks_in_top_level_comments_are_inert_and_spans_stay_source_based() {
    let script = check("echo before # ignored `\necho `printf after`").unwrap();
    assert_eq!(script.lists.len(), 2);
    assert_eq!(
        script.lists[1].first.commands[0].words[1].raw,
        "$(printf after)"
    );

    let source = "echo `true`; echo after";
    let script = parse(source).unwrap();
    let first = &script.lists[0].first.commands[0];
    assert_eq!(first.words[1].span.start, 5);
    assert_eq!(first.words[1].span.end, 11);
    let second = &script.lists[1].first.commands[0];
    let start = source.find("echo after").unwrap();
    assert_eq!(second.span.start, start);
    assert_eq!(second.span.end, source.len());
    assert_eq!(second.words[0].span.start, start);
}

#[test]
fn c02_negation_and_redirect_forms_are_accepted() {
    assert!(check("! true").is_ok());
    assert!(check("true 2>err 2>>append &>both 2>&1").is_ok());
    assert!(check("printf x 1>&2").is_ok());
    assert!(check("cat 0<&-").is_ok());
    assert!(check("echo x 3>&1").is_err());
    assert!(check("cat 0<&1").is_err());

    let script = check("! true 2>err 2>>append &>both 2>&1").unwrap();
    let pipeline = &script.lists[0].first;
    assert!(pipeline.negated);
    assert_eq!(pipeline.commands[0].redirections.len(), 4);
    assert_eq!(pipeline.commands[0].redirections[2].kind, RedirectionKind::WriteBoth);
}

#[test]
fn c03_escaped_shell_tokens_remain_argv_text() {
    let script = parse(r"echo \| \& \; \( \) \#").unwrap();
    let command = &script.lists[0].first.commands[0];
    let words: Vec<&str> = command.words.iter().map(|word| word.raw.as_str()).collect();
    assert_eq!(words, vec!["echo", r"\|", r"\&", r"\;", r"\(", r"\)", r"\#"]);

    let find = parse(r"find . \( -name '*.rs' \)").unwrap();
    let words: Vec<&str> = find.lists[0].first.commands[0]
        .words
        .iter()
        .map(|word| word.raw.as_str())
        .collect();
    assert_eq!(words, vec!["find", ".", r"\(", "-name", "'*.rs'", r"\)"]);

    let windows = parse(r"echo C:\Program Files\x").unwrap();
    let words: Vec<&str> = windows.lists[0].first.commands[0]
        .words
        .iter()
        .map(|word| word.raw.as_str())
        .collect();
    assert_eq!(words, vec!["echo", r"C:\Program", r"Files\x"]);
    assert_eq!(parse("echo # comment").unwrap().lists[0].first.commands[0].words.len(), 1);
}
