use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub const PROVIDER_ID: &str = "haydn-structural";
pub const METHOD: &str = "tree-sitter-named-functions-v1";
pub const PARSER: &str = "tree-sitter 0.27.2";
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema_version: u32,
    pub operation: Operation,
    pub baseline: String,
    pub candidate: String,
    pub files: Vec<FilePair>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    CompareSyntax,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FilePair {
    pub path: String,
    pub before: Source,
    pub after: Source,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Source {
    Text { text: String },
    Absent,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Dialect {
    Go,
    Java,
    Rust,
    Python,
    #[serde(rename = "javascript")]
    JavaScript,
    #[serde(rename = "typescript")]
    TypeScript,
    Tsx,
    Julia,
    #[serde(rename = "csharp")]
    CSharp,
    Kotlin,
    Swift,
    Php,
    Ruby,
}

impl Dialect {
    pub fn grammar_identity(self) -> (&'static str, &'static str) {
        match self {
            Self::Go => ("tree-sitter-go", "0.25.0"),
            Self::Java => ("tree-sitter-java", "0.23.5"),
            Self::Rust => ("tree-sitter-rust", "0.24.2"),
            Self::Python => ("tree-sitter-python", "0.25.0"),
            Self::JavaScript => ("tree-sitter-javascript", "0.25.0"),
            Self::TypeScript | Self::Tsx => ("tree-sitter-typescript", "0.23.2"),
            Self::Julia => ("tree-sitter-julia", "0.23.1"),
            Self::CSharp => ("tree-sitter-c-sharp", "0.24.0"),
            Self::Kotlin => ("tree-sitter-kotlin-ng", "1.1.0"),
            Self::Swift => ("tree-sitter-swift", "0.7.4"),
            Self::Php => ("tree-sitter-php", "0.25.2"),
            Self::Ruby => ("tree-sitter-ruby", "0.23.1"),
        }
    }

    pub fn for_path(path: &str) -> Option<Self> {
        match Path::new(path).extension()?.to_str()? {
            "go" => Some(Self::Go),
            "java" => Some(Self::Java),
            "rs" => Some(Self::Rust),
            "py" => Some(Self::Python),
            "js" | "mjs" | "cjs" => Some(Self::JavaScript),
            "ts" | "mts" | "cts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "jl" => Some(Self::Julia),
            "cs" => Some(Self::CSharp),
            "kt" | "kts" => Some(Self::Kotlin),
            "swift" => Some(Self::Swift),
            "php" => Some(Self::Php),
            "rb" => Some(Self::Ruby),
            _ => None,
        }
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub schema_version: u32,
    pub provider: Provider,
    pub baseline: String,
    pub candidate: String,
    pub files: Vec<FileReport>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    pub version: String,
    pub method: String,
    pub parser: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileReport {
    pub path: String,
    pub dialect: Option<Dialect>,
    pub grammar: Option<Grammar>,
    pub before: Coverage,
    pub after: Coverage,
    pub facts: Vec<Fact>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Grammar {
    pub package: String,
    pub version: String,
    pub abi_version: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Coverage {
    Parsed,
    Absent,
    SourceUnavailable,
    GrammarUnavailable,
    SyntaxError,
    ParseLimit,
    AnalysisLimit,
}

impl Coverage {
    pub fn comparable(self) -> bool {
        matches!(self, Self::Parsed | Self::Absent)
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Fact {
    FunctionAdded {
        function: Function,
    },
    FunctionRemoved {
        function: Function,
    },
    FunctionSyntaxChanged {
        before: Function,
        after: Function,
    },
    FunctionCorrespondenceUnresolved {
        symbol: Vec<String>,
        before: Vec<Span>,
        after: Vec<Span>,
    },
    CallAdded {
        symbol: Vec<String>,
        call: Call,
    },
    CallRemoved {
        symbol: Vec<String>,
        call: Call,
    },
    CallContextChanged {
        symbol: Vec<String>,
        before: Call,
        after: Call,
    },
    CallCorrespondenceUnresolved {
        symbol: Vec<String>,
        before: Vec<Call>,
        after: Vec<Call>,
    },
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Function {
    pub symbol: Vec<String>,
    pub span: Span,
    pub direct_calls: usize,
    pub control_constructs: usize,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Call {
    pub expression: String,
    pub span: Span,
    pub context: Vec<Context>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Context {
    pub kind: String,
    pub arm: Option<String>,
    pub condition: Option<String>,
}

#[derive(
    Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize, JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct Span {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
    pub end_line: usize,
}
