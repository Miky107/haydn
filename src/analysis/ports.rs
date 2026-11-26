use schemars::JsonSchema;
use serde::Serialize;

use crate::{
    Result, complexity_protocol as metrics, syntax_protocol as syntax, unit_protocol as units,
};

use super::definitions::{DefinitionInput, DefinitionObservation};
use super::symbols::{SymbolInput, SymbolObservation};

pub trait SnapshotReader {
    fn text_sources(&self, tree: &str, paths: &[&str]) -> Result<Vec<(String, Option<String>)>>;
}

pub trait DefinitionProvider {
    fn resolve(&self, input: &DefinitionInput<'_>) -> Result<DefinitionObservation>;
}

/// A language server's document symbols for one source file.
pub trait SymbolLister {
    fn list(&self, input: &SymbolInput<'_>) -> Result<SymbolObservation>;
}

pub trait SyntaxProvider {
    fn identity(&self) -> syntax::Provider;
    fn dialect(&self, path: &str) -> Option<syntax::Dialect>;
    fn grammar(&self, dialect: syntax::Dialect) -> (&'static str, &'static str);
    fn compare(&self, request: &syntax::Request) -> Result<syntax::Response>;
}

/// The syntax provider's declared-unit extraction for one tree.
pub trait UnitProvider {
    fn identity(&self) -> syntax::Provider;
    fn dialect(&self, path: &str) -> Option<syntax::Dialect>;
    fn grammar(&self, dialect: syntax::Dialect) -> (&'static str, &'static str);
    fn extract(&self, request: &units::Request) -> Result<units::Response>;
}

pub trait MetricProvider {
    fn identity(&self) -> MetricIdentity;
    fn grammar(&self, dialect: syntax::Dialect) -> Option<&'static str>;
    fn location(&self) -> MetricLocation;
    fn measure(&self, request: &metrics::Request) -> Result<metrics::Response>;
}

/// A bundled metric provider, as reports name it.
#[derive(Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct MetricIdentity {
    pub provider: &'static str,
    pub provider_version: &'static str,
    pub method: &'static str,
    pub parser: &'static str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MetricLocation {
    Lines,
    Bytes,
}

pub struct Providers<'a> {
    pub syntax: &'a dyn SyntaxProvider,
    pub metrics: &'a [&'a dyn MetricProvider],
}
