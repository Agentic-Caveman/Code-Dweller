#![allow(
    clippy::result_large_err,
    reason = "FlintError's exact public fields are fixed by the foundation API contract"
)]

pub mod ast;
pub mod error;
pub mod expand;
pub mod mutation;
pub mod lexer;
pub mod parser;
pub mod project;
pub mod steer;

pub use ast::*;
pub use error::{ErrorCode, FlintError, IoFailure};
pub use expand::{
    command_substitutions, expand_word, ExpansionStatus, ExpandedWord, ExpansionContext,
    SubstitutionResult,
};
pub use mutation::{MutationKind, MutationPath, MutationSourceClass, WorkspaceMutationEventV2};
pub use project::{CanonicalProjectIdentity, FileEncoding, FileIdentity, LineEnding,
};
pub use parser::{check, parse, validate_foundation};
pub use steer::Steer;
