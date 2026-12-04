//! Report protocols (ADR 0069): the formats a verifier's output can carry
//! and the delta between the reports of two trees. Haydn knows these
//! formats, not the languages or tools that produce them.
//!
//! Everything here is a pure function of report text: nothing reads a file
//! or runs a process.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Result;

pub mod junit;
pub mod metrics;
pub mod sarif;
mod xml;

/// How many entries of a delta list a result shows; the count is always exact.
const LISTED: usize = 50;

/// The format a verifier's stdout carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// Haydn's `metric_report` v1: scores per unit.
    Metrics,
    /// SARIF 2.1.0: analyzer results.
    Sarif,
    /// JUnit XML: test cases.
    Junit,
}

impl Format {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Metrics => "metrics",
            Self::Sarif => "sarif",
            Self::Junit => "junit",
        }
    }
}

/// `report = { format = "..." }` on a verifier. The binding is part of the
/// verifier a receipt records, so a receipt made under another format or
/// command is never compared with this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub format: Format,
}

/// A parsed report.
#[derive(Debug)]
pub enum Report {
    Metrics(metrics::Report),
    Sarif(sarif::Report),
    Junit(junit::Report),
}

pub fn parse(format: Format, text: &str) -> Result<Report> {
    Ok(match format {
        Format::Metrics => Report::Metrics(metrics::parse(text)?),
        Format::Sarif => Report::Sarif(sarif::parse(text)?),
        Format::Junit => Report::Junit(junit::parse(text)?),
    })
}

/// What the candidate's report shows against the base's.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Comparison {
    pub delta: Delta,
    /// Whether the candidate is worse than the base by the format's rule.
    pub regression: bool,
    /// What made it worse; empty when `regression` is false.
    pub regressions: Listing<Regression>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(tag = "format", rename_all = "snake_case")]
pub enum Delta {
    Metrics(metrics::Delta),
    Sarif(sarif::Delta),
    Junit(junit::Delta),
}

/// One reason a candidate is worse than its base.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Regression {
    /// The unit, finding or case.
    pub key: String,
    pub reason: String,
    pub detail: String,
}

impl Regression {
    pub(crate) fn new(
        key: impl Into<String>,
        reason: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            key: key.into(),
            reason: reason.into(),
            detail: detail.into(),
        }
    }
}

/// A list a result shows in part: `count` is exact, `items` the first few.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Listing<T> {
    pub count: usize,
    pub items: Vec<T>,
}

impl<T> Listing<T> {
    pub(crate) fn new(mut items: Vec<T>) -> Self {
        let count = items.len();
        items.truncate(LISTED);
        Self { count, items }
    }
}

/// Compare the candidate's report with the base's. `Err` says why they
/// cannot be compared; it is never a quiet "no regression".
pub fn compare(base: &Report, candidate: &Report) -> std::result::Result<Comparison, String> {
    let (delta, regressions) = match (base, candidate) {
        (Report::Metrics(base), Report::Metrics(candidate)) => {
            let (delta, regressions) = metrics::compare(base, candidate)?;
            (Delta::Metrics(delta), regressions)
        }
        (Report::Sarif(base), Report::Sarif(candidate)) => {
            let (delta, regressions) = sarif::compare(base, candidate)?;
            (Delta::Sarif(delta), regressions)
        }
        (Report::Junit(base), Report::Junit(candidate)) => {
            let (delta, regressions) = junit::compare(base, candidate);
            (Delta::Junit(delta), regressions)
        }
        _ => return Err("the two reports are in different formats".to_owned()),
    };
    Ok(Comparison {
        delta,
        regression: !regressions.is_empty(),
        regressions: Listing::new(regressions),
    })
}

/// Parse both sides' stdout as `format` and compare them. The reason names
/// the side that failed, so the verifier or its command can be fixed.
pub fn compare_text(
    format: Format,
    base: &str,
    candidate: &str,
) -> std::result::Result<Comparison, String> {
    let base = parse(format, base).map_err(|error| {
        format!(
            "the base receipt does not parse as {}: {error}",
            format.as_str()
        )
    })?;
    let candidate = parse(format, candidate).map_err(|error| {
        format!(
            "the candidate receipt does not parse as {}: {error}",
            format.as_str()
        )
    })?;
    compare(&base, &candidate)
}
