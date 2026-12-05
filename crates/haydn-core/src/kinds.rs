//! The kind of work a run declares at `start` (ADR 0072). The kind selects
//! delivery gates that are read from receipts alone; Haydn does not copy
//! playbook steps into the run. A run without a kind keeps the gates every
//! run has.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::reports::lines;
use crate::repository::RepositoryView;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkKind {
    Bugfix,
    Feature,
    Refactor,
    Perf,
    Oneliner,
}

impl WorkKind {
    pub const ALL: [WorkKind; 5] = [
        Self::Bugfix,
        Self::Feature,
        Self::Refactor,
        Self::Perf,
        Self::Oneliner,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bugfix => "bugfix",
            Self::Feature => "feature",
            Self::Refactor => "refactor",
            Self::Perf => "perf",
            Self::Oneliner => "oneliner",
        }
    }

    /// Whether an arena base of this kind of work must be interrogated
    /// before it is chosen (ADR 0076). A oneliner is too small to stage an
    /// adversary pass; a run without a kind keeps the gates it always had.
    pub fn requires_interrogation(self) -> bool {
        self != Self::Oneliner
    }
}

/// The refusal for a description given without a kind: the command that is
/// accepted, with the description in it, and the kinds there are.
pub fn kind_required(description: &str) -> String {
    let quoted = format!("'{}'", description.replace('\'', "'\\''"));
    let kinds: Vec<&str> = WorkKind::ALL.iter().map(|kind| kind.as_str()).collect();
    format!(
        "a description goes with a kind; run `haydn start --kind oneliner {quoted}` (kinds: {})",
        kinds.join(", ")
    )
}

/// What a `oneliner` may change before it is refused at delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// The most files a oneliner may touch.
    #[serde(default = "Limits::files")]
    pub oneliner_max_files: u32,
    /// The most lines a oneliner may change.
    #[serde(default = "Limits::lines")]
    pub oneliner_max_lines: u32,
    /// The total work (T1 of the run graph's plan) above which a run gets
    /// a framing block (ADR 0079).
    #[serde(default = "Limits::framing")]
    pub framing_above_t1: u32,
}

impl Limits {
    fn files() -> u32 {
        1
    }

    fn lines() -> u32 {
        10
    }

    fn framing() -> u32 {
        10
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            oneliner_max_files: Self::files(),
            oneliner_max_lines: Self::lines(),
            framing_above_t1: Self::framing(),
        }
    }
}

/// A short statement of what the oneliner changes.
pub fn description(text: &str) -> std::result::Result<(), &'static str> {
    if text.trim().is_empty() || text.chars().count() > 200 || text.chars().any(char::is_control) {
        return Err("a description takes 1 to 200 printable characters");
    }
    Ok(())
}

/// How much a candidate changes against its base.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Size {
    pub files: u32,
    pub lines: u32,
}

/// The files and lines `candidate` changes against `base`. A file that is not
/// text, or is too large to read, has no countable lines and counts as
/// beyond any limit.
pub fn size(repository: &dyn RepositoryView, base: &str, candidate: &str) -> Result<Size> {
    const READ: usize = 1024 * 1024;
    let objects = |tree: &str| -> Result<BTreeMap<String, (bool, String)>> {
        Ok(repository
            .entries(tree)?
            .into_iter()
            .map(|entry| (entry.path.clone(), (entry.is_regular(), entry.object)))
            .collect())
    };
    let (before, after) = (objects(base)?, objects(candidate)?);
    let text = |object: &str| {
        repository
            .blob(object, READ)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
    };
    let mut size = Size::default();
    for path in before
        .keys()
        .chain(after.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let (old, new) = (before.get(path), after.get(path));
        if old == new {
            continue;
        }
        size.files = size.files.saturating_add(1);
        let lines = match (old, new) {
            (Some((true, old)), Some((true, new))) => match (text(old), text(new)) {
                (Some(old), Some(new)) => lines::churn(&old, &new),
                _ => u32::MAX,
            },
            (None, Some((true, new))) | (Some((true, new)), None) => {
                text(new).map_or(u32::MAX, |text| lines::churn("", &text))
            }
            // A link, a mode or a submodule has no lines to count.
            _ => 1,
        };
        size.lines = size.lines.saturating_add(lines);
    }
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_one_file_and_ten_lines() {
        let limits = Limits::default();
        assert_eq!(
            (limits.oneliner_max_files, limits.oneliner_max_lines),
            (1, 10)
        );
        assert!(limits.is_default());
    }

    #[test]
    fn a_description_is_short_printable_text() {
        assert!(description("typo in the error message").is_ok());
        assert!(description("  ").is_err());
        assert!(description(&"x".repeat(201)).is_err());
        assert!(description("two\nlines").is_err());
    }
}
