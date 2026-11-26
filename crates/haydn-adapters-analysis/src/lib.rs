//! The analysis adapters: the bundled syntax and metric providers and
//! the language-server symbol provider.

pub mod lsp;

use std::{fs, process::Command, time::Duration};

use haydn_analysis::{
    complexity_protocol as metrics,
    ports::{
        MetricIdentity, MetricLocation, MetricProvider, Providers, SyntaxProvider, UnitProvider,
    },
    syntax_protocol as syntax, unit_protocol as units,
};
use serde::{Serialize, de::DeserializeOwned};

use haydn_adapters_system::process;
use haydn_core::Result;

/// The bundled syntax and metric providers, each run as a sibling executable.
pub fn providers() -> Providers<'static> {
    Providers {
        syntax: &TreeSitter,
        metrics: &[&RustCodeAnalysis, &GoAnalysis, &TreeComplexity],
    }
}

struct TreeSitter;

impl SyntaxProvider for TreeSitter {
    fn identity(&self) -> syntax::Provider {
        syntax::Provider {
            id: syntax::PROVIDER_ID.to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            method: syntax::METHOD.to_owned(),
            parser: syntax::PARSER.to_owned(),
        }
    }

    fn dialect(&self, path: &str) -> Option<syntax::Dialect> {
        syntax::Dialect::for_path(path)
    }

    fn grammar(&self, dialect: syntax::Dialect) -> (&'static str, &'static str) {
        dialect.grammar_identity()
    }

    fn compare(&self, request: &syntax::Request) -> Result<syntax::Response> {
        invoke(syntax::PROVIDER_ID, "structural", request)
    }
}

/// The bundled syntax provider's declared-unit extraction.
pub fn units() -> &'static dyn UnitProvider {
    &TreeSitter
}

impl UnitProvider for TreeSitter {
    fn identity(&self) -> syntax::Provider {
        syntax::Provider {
            method: units::METHOD.to_owned(),
            ..SyntaxProvider::identity(self)
        }
    }

    fn dialect(&self, path: &str) -> Option<syntax::Dialect> {
        syntax::Dialect::for_path(path)
    }

    fn grammar(&self, dialect: syntax::Dialect) -> (&'static str, &'static str) {
        dialect.grammar_identity()
    }

    fn extract(&self, request: &units::Request) -> Result<units::Response> {
        invoke(syntax::PROVIDER_ID, "structural", request)
    }
}

struct RustCodeAnalysis;

impl MetricProvider for RustCodeAnalysis {
    fn identity(&self) -> MetricIdentity {
        MetricIdentity {
            provider: metrics::PROVIDER,
            provider_version: metrics::PROVIDER_VERSION,
            method: metrics::METHOD,
            parser: metrics::PARSER,
        }
    }

    fn grammar(&self, dialect: syntax::Dialect) -> Option<&'static str> {
        metrics::grammar_version(dialect)
    }

    fn location(&self) -> MetricLocation {
        MetricLocation::Lines
    }

    fn measure(&self, request: &metrics::Request) -> Result<metrics::Response> {
        invoke(metrics::EXECUTABLE, "complexity", request)
    }
}

struct GoAnalysis;

impl MetricProvider for GoAnalysis {
    fn identity(&self) -> MetricIdentity {
        MetricIdentity {
            provider: metrics::GO_PROVIDER,
            provider_version: metrics::GO_PROVIDER_VERSION,
            method: metrics::GO_METHOD,
            parser: metrics::GO_PARSER,
        }
    }

    fn grammar(&self, dialect: syntax::Dialect) -> Option<&'static str> {
        (dialect == syntax::Dialect::Go).then_some(metrics::GO_PARSER)
    }

    fn location(&self) -> MetricLocation {
        MetricLocation::Bytes
    }

    fn measure(&self, request: &metrics::Request) -> Result<metrics::Response> {
        invoke(metrics::GO_EXECUTABLE, "complexity", request)
    }
}

struct TreeComplexity;

#[derive(Serialize)]
struct MeasureRequest<'a> {
    operation: &'static str,
    #[serde(flatten)]
    request: &'a metrics::Request,
}

impl MetricProvider for TreeComplexity {
    fn identity(&self) -> MetricIdentity {
        MetricIdentity {
            provider: syntax::PROVIDER_ID,
            provider_version: metrics::TREE_PROVIDER_VERSION,
            method: metrics::TREE_METHOD,
            parser: syntax::PARSER,
        }
    }

    fn grammar(&self, dialect: syntax::Dialect) -> Option<&'static str> {
        metrics::tree_grammar(dialect)
    }

    fn location(&self) -> MetricLocation {
        MetricLocation::Bytes
    }

    fn measure(&self, request: &metrics::Request) -> Result<metrics::Response> {
        let request = MeasureRequest {
            operation: "measure_complexity",
            request,
        };
        invoke(syntax::PROVIDER_ID, "complexity", &request)
    }
}

fn invoke<T: DeserializeOwned>(name: &str, kind: &str, request: &impl Serialize) -> Result<T> {
    let executable = std::env::current_exe()?.with_file_name(name);
    if !fs::symlink_metadata(&executable).is_ok_and(|metadata| metadata.is_file()) {
        return Err(format!("bundled {kind} provider is unavailable").into());
    }
    let bytes = serde_json::to_vec(request)?;
    if bytes.len() > syntax::MAX_REQUEST_BYTES {
        return Err(format!("{kind} request exceeded the provider limit").into());
    }
    let mut command = Command::new(executable);
    command.env_clear().current_dir("/");
    let output = process::capture_with_bytes(
        command,
        bytes,
        Duration::from_secs(12),
        syntax::MAX_RESPONSE_BYTES + 1,
        8192,
    )?;
    if output.timed_out || output.stdout.truncated || output.exit_code != Some(0) {
        return Err(format!("bundled {kind} provider did not return a complete response").into());
    }
    Ok(serde_json::from_slice(&output.stdout.bytes)?)
}
