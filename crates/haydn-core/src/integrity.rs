//! Changes that can weaken what verifies a candidate, listed from the two
//! trees and the approved policy. Each is a lead for a reviewer, who asks
//! whether a requirement justifies it; the list judges nothing.

use std::collections::BTreeSet;
use std::path::Path;

use schemars::JsonSchema;
use serde::Serialize;

use crate::Result;
use crate::environment;
use crate::repository::{POLICY, RepositoryView, policy_on_tree};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Concern {
    /// A path an approved verifier declares as its input.
    VerifierInput,
    /// A repository policy file.
    Policy,
    /// The environment verifiers run in.
    Environment,
    /// A continuous integration definition.
    Pipeline,
    /// A file named like a test was deleted.
    TestRemoved,
    /// A file named like a test was modified; compare its expectations.
    TestChanged,
    /// A recorded expected output was modified or deleted.
    ExpectationRewritten,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Lead {
    pub concern: Concern,
    pub path: String,
    /// The Git status letter of the change.
    pub status: String,
}

/// What `integrity` reports.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Integrity {
    pub schema_version: u32,
    pub base: String,
    pub candidate: String,
    pub leads: Vec<Lead>,
    /// Test files and expected outputs are recognized by common path
    /// names, so a repository that names them otherwise is not covered.
    pub coverage: &'static str,
}

pub fn integrity(
    repository: &dyn RepositoryView,
    base: &str,
    candidate: &str,
) -> Result<Integrity> {
    let base = repository.tree(base)?;
    let candidate = repository.tree(candidate)?;
    // The approved policy says what verifies; a candidate cannot hide its inputs.
    let policy = policy_on_tree(repository, &base, &[], &[])?;
    let inputs: BTreeSet<&str> = policy
        .verifications
        .iter()
        .flat_map(|binding| {
            binding
                .case_report
                .iter()
                .flat_map(|report| report.verifier_inputs.iter())
        })
        .map(String::as_str)
        .collect();
    let mut leads = Vec::new();
    for change in repository.changes(&base, &candidate)? {
        let path = Path::new(&change.path);
        let removed = change.status.starts_with('D');
        let added = change.status.starts_with('A');
        let concern = if inputs.iter().any(|input| path.starts_with(input)) {
            Some(Concern::VerifierInput)
        } else if path.file_name().is_some_and(|name| name == POLICY) {
            Some(Concern::Policy)
        } else if environment::owns(path) {
            Some(Concern::Environment)
        } else if pipeline(&change.path) {
            Some(Concern::Pipeline)
        } else if added {
            None
        } else if expectation(path) {
            Some(Concern::ExpectationRewritten)
        } else if test(path) {
            Some(if removed {
                Concern::TestRemoved
            } else {
                Concern::TestChanged
            })
        } else {
            None
        };
        if let Some(concern) = concern {
            leads.push(Lead {
                concern,
                path: change.path,
                status: change.status,
            });
        }
    }
    Ok(Integrity {
        schema_version: 1,
        base,
        candidate,
        leads,
        coverage: "tests and expected outputs are recognized by common path names",
    })
}

fn pipeline(path: &str) -> bool {
    path.starts_with(".github/workflows/")
        || path.starts_with(".circleci/")
        || matches!(
            path,
            ".gitlab-ci.yml" | "Jenkinsfile" | "azure-pipelines.yml"
        )
}

fn expectation(path: &Path) -> bool {
    let named = |part: &str| matches!(part, "__snapshots__" | "snapshots" | "golden" | "testdata");
    path.components()
        .any(|part| part.as_os_str().to_str().is_some_and(named))
        || path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| matches!(extension, "snap" | "golden"))
}

/// A test or test support file, by its path's naming conventions.
pub fn is_test_path(path: &str) -> bool {
    test(Path::new(path))
}

fn test(path: &Path) -> bool {
    let directory = path.parent().is_some_and(|parent| {
        parent.components().any(|part| {
            part.as_os_str().to_str().is_some_and(|part| {
                matches!(part, "test" | "tests" | "spec" | "specs" | "__tests__")
            })
        })
    });
    let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
        return directory;
    };
    let lower = stem.to_ascii_lowercase();
    directory
        || lower.starts_with("test_")
        || ["_test", "_spec", ".test", ".spec"]
            .iter()
            .any(|suffix| lower.ends_with(suffix))
        || stem.ends_with("Test")
        || stem.ends_with("Tests")
        || stem.ends_with("Spec")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_and_expected_outputs_are_recognized_across_naming_styles() {
        for path in [
            "tests/cart.py",
            "src/test/kotlin/CartTest.kt",
            "cart_test.go",
            "test_cart.py",
            "cart.spec.ts",
            "app/__tests__/cart.js",
        ] {
            assert!(test(Path::new(path)), "{path}");
        }
        for path in ["src/cart.py", "latest.txt", "src/attest.rs", "contest/a.rs"] {
            assert!(!test(Path::new(path)), "{path}");
        }
        assert!(expectation(Path::new("ui/__snapshots__/a.snap")));
        assert!(expectation(Path::new("testdata/out.txt")));
        assert!(!expectation(Path::new("src/snapshot.rs")));
    }
}
