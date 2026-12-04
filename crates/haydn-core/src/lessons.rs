//! Lessons become structure (ADR 0080): what a repeated correction is, the
//! table of rules a project keeps with its policy, and the enforcement level
//! each rule has. Everything here is a pure value; the coordinator reads the
//! run and the journal and applies it.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Result;

/// How a rule is kept, from the weakest to the strongest. A rule that is
/// only written down is kept by whoever reads it; the others fail a check.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// A sentence in a document or a skill.
    Doc,
    /// A behavior test fails when it is broken.
    Test,
    /// A lint or a checker fails when it is broken.
    Lint,
    /// The type system rejects the wrong call.
    Type,
    /// The wrong path does not exist in the owning interface.
    Architecture,
}

impl Level {
    pub const ALL: [Level; 5] = [
        Self::Architecture,
        Self::Type,
        Self::Lint,
        Self::Test,
        Self::Doc,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Doc => "doc",
            Self::Test => "test",
            Self::Lint => "lint",
            Self::Type => "type",
            Self::Architecture => "architecture",
        }
    }

    /// A level a check enforces: every one but `doc`.
    pub fn enforced(self) -> bool {
        self != Self::Doc
    }
}

impl fmt::Display for Level {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One rule of a project's table, as its policy declares it
/// (`[[rules]]` of the policy the project's home keeps).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub text: String,
    pub level: Level,
    /// The verifier that enforces it, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// The attempt whose run showed the check catches the mistake: the
    /// receipt of its qualification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualification: Option<String>,
    /// A rule over the lines a change adds to a gate class (ADR 0093). Haydn's
    /// own scan enforces it, so it needs no verifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<GateMatch>,
}

/// What a gate rule matches: a regular expression over added lines of the
/// files of a gate class, and the line a patch that adds it must be flagged for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GateMatch {
    /// A declared gate class; every declared class when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    pub pattern: String,
    /// The line the qualification flagged. Absent for a rule carried over
    /// from before the table held gate rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
}

impl Rule {
    pub fn id(&self) -> String {
        rule_id(&self.text)
    }

    /// Why the rule is not valid, in words that name the fix.
    pub fn problem(&self) -> Option<String> {
        if self.text.trim().is_empty()
            || self.text.chars().count() > 500
            || self.text.chars().any(char::is_control)
        {
            return Some("a rule's text takes 1 to 500 printable characters".to_owned());
        }
        if let Some(gate) = &self.gate {
            if self.check.is_some() {
                return Some("a gate rule is enforced by Haydn's scan: drop `check`".to_owned());
            }
            if !self.level.enforced() {
                return Some("a gate rule is enforced: use a level above doc".to_owned());
            }
            if let Err(error) = regex::Regex::new(&gate.pattern) {
                return Some(format!("the gate rule's pattern does not compile: {error}"));
            }
            return None;
        }
        match (self.level.enforced(), &self.check) {
            (true, None) => Some(format!(
                "a rule at level {} is enforced by a check: add `--check VERIFIER`, or use level doc",
                self.level
            )),
            (false, Some(_)) => Some(
                "a rule at level doc has no check: drop `--check`, or raise the level".to_owned(),
            ),
            _ => None,
        }
    }
}

/// The identity of a rule: a digest of its normalized text, so restating a
/// rule at another level replaces it.
pub fn rule_id(text: &str) -> String {
    Sha256::digest(crate::operator::normalize(text).as_bytes())[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A day, `YYYY-MM-DD`, as the first millisecond of it in UTC.
pub fn parse_day(text: &str) -> Result<u64> {
    let bad = || format!("{text:?} is not a date; use YYYY-MM-DD");
    let mut parts = text.split('-');
    let (Some(year), Some(month), Some(day), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad().into());
    };
    if year.len() != 4 || month.len() != 2 || day.len() != 2 {
        return Err(bad().into());
    }
    let (year, month, day): (i64, i64, i64) = (
        year.parse().map_err(|_| bad())?,
        month.parse().map_err(|_| bad())?,
        day.parse().map_err(|_| bad())?,
    );
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 28 + i64::from(leap),
        _ => return Err(bad().into()),
    };
    if !(1970..=9999).contains(&year) || day < 1 || day > days {
        return Err(bad().into());
    }
    // Days since 1970-01-01 (Howard Hinnant's civil-days algorithm).
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted.div_euclid(400);
    let year_of_era = shifted - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let since_epoch = era * 146_097 + day_of_era - 719_468;
    u64::try_from(since_epoch * 86_400_000).map_err(|_| bad().into())
}

/// A moment, in milliseconds, as the day it falls on.
pub fn day_of(ms: u64) -> String {
    let days = i64::try_from(ms / 86_400_000).unwrap_or(0) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// How soon a waiver ends counts as about to expire.
pub const SOON_MS: u64 = 7 * 86_400_000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_order_from_the_document_to_the_architecture() {
        assert!(Level::Doc < Level::Test && Level::Test < Level::Lint);
        assert!(Level::Lint < Level::Type && Level::Type < Level::Architecture);
        assert!(!Level::Doc.enforced() && Level::Test.enforced());
        assert_eq!(Level::ALL.map(Level::as_str)[0], "architecture");
    }

    #[test]
    fn a_lesson_is_the_same_whatever_its_case_spacing_or_final_stop() {
        assert_eq!(
            crate::operator::normalize("  Never   call the Parser directly. "),
            "never call the parser directly"
        );
        assert_eq!(
            rule_id("Never call the parser directly"),
            rule_id("never  call the parser directly.")
        );
        assert_ne!(rule_id("a"), rule_id("b"));
    }

    #[test]
    fn a_rule_at_an_enforced_level_needs_its_check() {
        let rule = |level, check: Option<&str>| Rule {
            text: "t".into(),
            level,
            check: check.map(str::to_owned),
            qualification: None,
            gate: None,
        };
        assert!(rule(Level::Doc, None).problem().is_none());
        assert!(rule(Level::Lint, Some("lint")).problem().is_none());
        assert!(
            rule(Level::Lint, None)
                .problem()
                .unwrap()
                .contains("--check")
        );
        assert!(rule(Level::Doc, Some("x")).problem().is_some());
        let blank = Rule {
            text: " ".into(),
            ..rule(Level::Doc, None)
        };
        assert!(blank.problem().is_some());
    }

    #[test]
    fn days_round_trip_through_milliseconds() {
        assert_eq!(parse_day("1970-01-01").unwrap(), 0);
        assert_eq!(parse_day("1970-01-02").unwrap(), 86_400_000);
        assert_eq!(parse_day("2000-03-01").unwrap(), 951_868_800_000);
        for day in ["2024-02-29", "2026-12-04", "2100-03-01", "1999-12-31"] {
            assert_eq!(day_of(parse_day(day).unwrap()), day);
        }
        for bad in [
            "2026-13-01",
            "2026-02-30",
            "26-01-01",
            "2026-1-1",
            "x",
            "2026-01-01-1",
            "2023-02-29",
        ] {
            assert!(parse_day(bad).is_err(), "{bad}");
        }
    }
}
