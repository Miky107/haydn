use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::syntax_protocol::{Dialect, Span};

pub const VERSION: u32 = 1;
pub const EXECUTABLE: &str = "haydn-complexity";
pub const PROVIDER: &str = "rust-code-analysis";
pub const PROVIDER_VERSION: &str = "0.0.25";
pub const METHOD: &str = "rca-function-local-v1";
pub const PARSER: &str = "tree-sitter 0.20.9";
pub const GO_EXECUTABLE: &str = "haydn-go-complexity";
pub const GO_PROVIDER: &str = "gocyclo+gocognit";
pub const GO_PROVIDER_VERSION: &str = "gocyclo 0.6.0; gocognit 1.3.0";
pub const GO_METHOD: &str = "go-function-recursion-in-file-v1";
pub const GO_PARSER: &str = "go/parser go1.27.4";

pub fn grammar_version(dialect: Dialect) -> Option<&'static str> {
    match dialect {
        Dialect::Go | Dialect::Java => None,
        Dialect::Rust => Some("tree-sitter-rust 0.20.3"),
        Dialect::Python => Some("tree-sitter-python 0.20.2"),
        Dialect::JavaScript => Some("tree-sitter-javascript 0.20.0"),
        Dialect::TypeScript | Dialect::Tsx => Some("tree-sitter-typescript 0.20.1"),
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema_version: u32,
    pub baseline: String,
    pub candidate: String,
    pub files: Vec<FileInput>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileInput {
    pub path: String,
    pub dialect: Dialect,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub schema_version: u32,
    pub baseline: String,
    pub candidate: String,
    pub provider: String,
    pub provider_version: String,
    pub method: String,
    pub parser: String,
    pub files: Vec<FileOutput>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileOutput {
    pub path: String,
    pub dialect: Dialect,
    pub grammar: String,
    pub before: Option<Observation>,
    pub after: Option<Observation>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Observation {
    Measured { units: Vec<Unit> },
    SyntaxError,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Unit {
    pub name: String,
    pub start_line: usize,
    pub end_line: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
    pub scores: Scores,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contributions: Vec<Contribution>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Contribution {
    pub construct: String,
    pub increment: u32,
    pub nesting: u32,
    pub byte: usize,
    pub line: usize,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scores {
    pub cyclomatic: u32,
    pub cognitive: u32,
}
