//! The bundled syntax provider's second operation: the declared functions
//! and types of one tree, each with its surface signature and a normalized
//! shape for near-duplicate search.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::syntax_protocol::{Coverage, Dialect, Grammar, Provider, Source, Span};

pub const METHOD: &str = "tree-sitter-declared-units-v1";
/// Consecutive node kinds hashed into one shingle of a unit's shape.
pub const SHINGLE: usize = 4;
/// How a unit's shape is derived from its syntax tree.
pub const NORMALIZATION: &str = "pre-order tree-sitter node kinds of the unit, comments dropped, \
     identifier and literal text abstracted to their node kind; distinct windows of 4 kinds, \
     each hashed with 32-bit FNV-1a";

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema_version: u32,
    pub operation: Operation,
    pub tree: String,
    pub files: Vec<File>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    ExtractUnits,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub path: String,
    pub source: Source,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub schema_version: u32,
    pub provider: Provider,
    pub tree: String,
    pub files: Vec<FileUnits>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileUnits {
    pub path: String,
    pub dialect: Option<Dialect>,
    pub grammar: Option<Grammar>,
    pub coverage: Coverage,
    pub units: Vec<Unit>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnitKind {
    Function,
    Type,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Unit {
    pub symbol: Vec<String>,
    pub kind: UnitKind,
    pub span: Span,
    /// Declared public by the dialect's own rule; never true inside a function.
    pub exported: bool,
    /// Declaration tokens without function or class bodies and comments,
    /// separated by one space where the source had any gap.
    pub signature: String,
    /// 64-bit FNV-1a of the unit's exact syntax, token text included.
    pub digest: String,
    /// Node kinds in the normalized sequence; zero for types.
    pub size: usize,
    /// Sorted distinct shingle hashes of the normalized sequence; empty for types.
    pub shape: Vec<u32>,
}
