use serde::{Deserialize, Serialize};

pub type NodeId = u64;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Script {
    pub id: NodeId,
    pub lists: Vec<AndOrList>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AndOrList {
    pub id: NodeId,
    pub first: Pipeline,
    pub rest: Vec<(AndOrOp, Pipeline)>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AndOrOp {
    And,
    Or,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Pipeline {
    pub id: NodeId,
    pub negated: bool,
    pub commands: Vec<SimpleCommand>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SimpleCommand {
    pub id: NodeId,
    pub words: Vec<Word>,
    pub redirections: Vec<Redirection>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Word {
    pub raw: String,
    pub span: Span,
    #[serde(skip, default)]
    pub offsets: Vec<usize>,
}

impl Word {
    pub fn span_at(&self, at: usize, len: usize) -> Span {
        if self.offsets.is_empty() {
            Span {
                start: self.span.start + at,
                end: self.span.start + at + len,
            }
        } else {
            let start = self.offsets.get(at).copied().unwrap_or(self.span.start + at);
            let end = self
                .offsets
                .get(at + len)
                .copied()
                .unwrap_or_else(|| self.span.start + at + len);
            Span { start, end }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Redirection {
    pub fd: Option<u32>,
    pub kind: RedirectionKind,
    pub target: Word,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RedirectionKind {
    Read,
    Write,
    Append,
    WriteBoth,
    DuplicateInput,
    DuplicateOutput,
}
