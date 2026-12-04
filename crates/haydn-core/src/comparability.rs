//! The key two measured numbers share when they may be compared (ADR 0102).
//!
//! A number measured on a larger budget, in another environment, by another
//! evaluator or with another model says nothing about a number measured
//! elsewhere. Every comparison Haydn makes (`measure`, `attribute`, the
//! arena and the effect harness) builds one [`Key`] per side and asks
//! [`Key::compare`]; a mismatch is labeled and counts as no evidence.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What a measurement was taken under. A field a side does not know stays
/// `None`; it matches only another `None`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Key {
    /// The time or runs the measurement was allowed, such as `timeout=900s`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<String>,
    /// A hash of the environment the measurement ran in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// A hash of the evaluator or verifier that produced the number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluator: Option<String>,
    /// The model, when one produced or judged the number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// The fields two keys differ in, in a fixed order; empty when they match.
pub fn differing(left: &Key, right: &Key) -> Vec<&'static str> {
    [
        ("budget", left.budget != right.budget),
        ("environment", left.environment != right.environment),
        ("evaluator", left.evaluator != right.evaluator),
        ("model", left.model != right.model),
    ]
    .into_iter()
    .filter_map(|(field, differs)| differs.then_some(field))
    .collect()
}

impl Key {
    /// Whether numbers under `self` and `other` may be compared, and if not,
    /// the label that says why.
    pub fn compare(&self, other: &Key) -> Result<(), NotComparable> {
        let fields = differing(self, other);
        if fields.is_empty() {
            Ok(())
        } else {
            Err(NotComparable { fields })
        }
    }
}

/// Two measurements whose keys differ; it is never evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotComparable {
    pub fields: Vec<&'static str>,
}

impl NotComparable {
    /// `not comparable: environment, evaluator differ`.
    pub fn label(&self) -> String {
        format!("not comparable: {} differ", self.fields.join(", "))
    }
}

impl std::fmt::Display for NotComparable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(environment: &str) -> Key {
        Key {
            budget: Some("timeout=60s".into()),
            environment: Some(environment.into()),
            evaluator: Some("sha256:eval".into()),
            model: None,
        }
    }

    #[test]
    fn equal_keys_compare() {
        assert!(key("sha256:a").compare(&key("sha256:a")).is_ok());
    }

    #[test]
    fn different_environments_are_not_comparable_and_the_label_names_the_field() {
        let error = key("sha256:a").compare(&key("sha256:b")).unwrap_err();
        assert_eq!(error.label(), "not comparable: environment differ");
    }

    #[test]
    fn every_differing_field_is_named_in_a_fixed_order() {
        let mut other = key("sha256:b");
        other.budget = Some("timeout=900s".into());
        other.model = Some("m".into());
        assert_eq!(
            key("sha256:a").compare(&other).unwrap_err().label(),
            "not comparable: budget, environment, model differ"
        );
    }

    #[test]
    fn an_unknown_field_matches_only_another_unknown_one() {
        let mut known = key("sha256:a");
        let mut unknown = key("sha256:a");
        unknown.evaluator = None;
        assert!(known.compare(&unknown).is_err());
        known.evaluator = None;
        assert!(known.compare(&unknown).is_ok());
    }
}
