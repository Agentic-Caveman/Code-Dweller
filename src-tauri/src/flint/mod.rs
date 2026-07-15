//! Flint: Code Dweller's deterministic, first-party agent shell.
//!
//! The interpreter is deliberately batch-only. Unsupported syntax is rejected
//! structurally so the model can rewrite; it never falls through to a weaker
//! external shell lane.

mod ast;
mod builtins;
mod error;
mod executor;
mod expand;
mod io;
mod lexer;
mod manifest;
mod parser;
mod policy;

pub(crate) use error::{FlintError, FlintErrorCode};
pub(crate) use executor::{execute, CommandEvidence};

pub(crate) fn validate(command: &str) -> Result<(), FlintError> {
    parser::parse(command).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::{lexer, parser, policy};

    #[test]
    fn parses_pipeline_and_redirections_with_stable_ids() {
        let script = parser::parse("printf '%s\\n' a b | grep a > out.txt 2>&1").unwrap();
        let pipeline = &script.lists[0].first;
        assert_eq!(pipeline.id, 1);
        assert_eq!(pipeline.commands.len(), 2);
        assert_eq!(pipeline.commands[0].id, 2);
        assert_eq!(pipeline.commands[1].id, 3);
        assert_eq!(pipeline.commands[1].redirections.len(), 2);
    }

    #[test]
    fn operators_inside_quotes_and_substitutions_stay_in_words() {
        let tokens = lexer::lex("echo 'a|b' \"$(printf 'x;y')\" && echo ok").unwrap();
        assert_eq!(
            tokens
                .iter()
                .filter(|token| matches!(token.kind, lexer::TokenKind::Pipe))
                .count(),
            0
        );
        assert_eq!(
            tokens
                .iter()
                .filter(|token| matches!(token.kind, lexer::TokenKind::AndIf))
                .count(),
            1
        );
    }

    #[test]
    fn rare_unimplemented_control_flow_is_structured_rejection() {
        let error = parser::parse("for x in a b; do echo $x; done").unwrap_err();
        assert_eq!(error.construct.as_deref(), Some("for/select control flow"));
        assert!(error.retryable);
    }

    #[test]
    fn here_documents_are_structured_rejection() {
        let error = parser::parse("cat <<EOF").unwrap_err();
        assert_eq!(error.construct.as_deref(), Some("here-documents"));
    }

    #[test]
    fn expanded_command_words_are_gated_again() {
        let error = policy::gate_expanded("schtasks", &[]).unwrap_err();
        assert_eq!(error.code, super::FlintErrorCode::PolicyDenied);
    }

    #[test]
    fn host_io_is_structurally_confined_to_the_broker() {
        let modules = [
            ("ast", include_str!("ast.rs")),
            ("builtins", include_str!("builtins.rs")),
            ("error", include_str!("error.rs")),
            ("executor", include_str!("executor.rs")),
            ("expand", include_str!("expand.rs")),
            ("lexer", include_str!("lexer.rs")),
            ("manifest", include_str!("manifest.rs")),
            ("parser", include_str!("parser.rs")),
            ("policy", include_str!("policy.rs")),
        ];
        let forbidden = [
            "std::fs",
            "tokio::fs",
            "std::net",
            "tokio::net",
            "reqwest::",
        ];
        for (name, source) in modules {
            for pattern in forbidden {
                assert!(
                    !source.contains(pattern),
                    "Flint module {name} bypasses FlintIo via {pattern}"
                );
            }
        }
        assert!(
            !include_str!("builtins.rs").contains(".authorize_"),
            "builtin implementations must consume executor-issued effects"
        );
    }
}
