//! Levers (ADR 0075): instruments the agent builds, registered as verifiers.
//! A lever declares what it is and which repository paths its behavior
//! covers; a qualification records the digest of those paths, so a later
//! change to one of them makes the qualification stale.
//!
//! Everything here is a pure function of the declaration and a tree listing:
//! nothing reads a file or runs a process, and nothing knows a language.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::repository::TreeEntry;

/// What the instrument is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A script that inspects the repository and exits non-zero on a wrong result.
    Check,
    /// A driver that runs the application as a user would and captures evidence.
    Driver,
    /// A formal model or property of the behavior the paths cover.
    Formal,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Driver => "driver",
            Self::Formal => "formal",
        }
    }
}

/// What the lever guards, for the report and for a rules table: an
/// `architecture` lever enforces a structural rule (a layering, a hexagonal
/// boundary, an ownership rule) rather than one behavior. The tool that
/// checks it is the agent's; Haydn knows only the tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Architecture,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Architecture => "architecture",
        }
    }
}

/// One entry of a driver's feature map: how a user reaches the feature, how
/// the driver operates it, and the observable end state that proves it works.
/// The verifier is the feature: its receipt is the feature's receipt.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Feature {
    /// How a user reaches the feature.
    pub reach: String,
    /// How the driver operates it.
    pub drive: String,
    /// The observable end state that proves it works: what a reviewer looks
    /// for in the captured evidence.
    pub expect: String,
}

/// `lever = { kind = "...", covers = [...] }` on a verifier. Part of the
/// verifier a receipt records, so a receipt made under another declaration
/// never matches this one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub kind: Kind,
    /// Repository paths whose behavior the lever verifies: exact paths,
    /// directories, or globs with `*` (within a directory), `**` (across
    /// directories) and `?`.
    pub covers: Vec<String>,
    /// A driver's feature: required for `driver`, refused for the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature: Option<Feature>,
    /// A formal lever's declared properties (ADR 0087): the names its
    /// report gives a status to. Only `formal` carries them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<String>,
    /// The name under which a formal lever prints its chart between the
    /// evidence markers, for the person who decides. Only `formal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chart: Option<String>,
    /// What the lever guards, when it enforces a structural rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<Level>,
}

const FIELD: usize = 1000;
const COVERS: usize = 64;
const PROPERTIES: usize = 32;

impl Binding {
    /// Why this declaration is unusable, naming the field to fix.
    pub fn validate(&self, verifier: &str) -> Result<()> {
        if self.covers.is_empty() || self.covers.len() > COVERS {
            return Err(format!(
                "lever of {verifier} lists 1 to {COVERS} `covers` paths: the repository paths its behavior verifies"
            )
            .into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for pattern in &self.covers {
            if !valid_pattern(pattern) {
                return Err(format!(
                    "lever of {verifier} covers `{pattern}`, which is not a repository-relative path or glob; write it without a leading `/`, `..` or control characters"
                )
                .into());
            }
            if !seen.insert(pattern) {
                return Err(format!(
                    "lever of {verifier} lists `{pattern}` twice in `covers`; remove one"
                )
                .into());
            }
        }
        self.validate_formal(verifier)?;
        match (&self.kind, &self.feature) {
            (Kind::Driver, None) => Err(format!(
                "lever of {verifier} is a driver and needs `feature = {{ reach, drive, expect }}`: the feature map entry its evidence is judged against"
            )
            .into()),
            (Kind::Check | Kind::Formal, Some(_)) => Err(format!(
                "lever of {verifier} has a `feature`, which only a `driver` carries; remove it or set kind = \"driver\""
            )
            .into()),
            (_, Some(feature)) => {
                for (name, value) in [
                    ("reach", &feature.reach),
                    ("drive", &feature.drive),
                    ("expect", &feature.expect),
                ] {
                    if value.trim().is_empty()
                        || value.chars().count() > FIELD
                        || value.chars().any(|c| c.is_control() && c != '\n')
                    {
                        return Err(format!(
                            "lever of {verifier}: feature `{name}` takes 1 to {FIELD} printable characters"
                        )
                        .into());
                    }
                }
                Ok(())
            }
            (_, None) => Ok(()),
        }
    }

    fn validate_formal(&self, verifier: &str) -> Result<()> {
        if self.kind != Kind::Formal {
            if !self.properties.is_empty() || self.chart.is_some() {
                return Err(format!(
                    "lever of {verifier} declares `properties` or a `chart`, which only a `formal` lever carries; remove them or set kind = \"formal\""
                )
                .into());
            }
            return Ok(());
        }
        if self.properties.len() > PROPERTIES {
            return Err(
                format!("lever of {verifier} declares at most {PROPERTIES} properties").into(),
            );
        }
        let mut seen = std::collections::BTreeSet::new();
        for name in &self.properties {
            if !valid_name(name) {
                return Err(format!(
                    "lever of {verifier} declares property `{name}`; a name is 1 to 64 letters, digits, '.', '-' and '_', and does not start with '.'"
                )
                .into());
            }
            if !seen.insert(name) {
                return Err(format!(
                    "lever of {verifier} lists property `{name}` twice; remove one"
                )
                .into());
            }
        }
        if let Some(chart) = &self.chart
            && (!valid_name(chart) || chart.ends_with(COUNTEREXAMPLE))
        {
            return Err(format!(
                "lever of {verifier} names its chart `{chart}`; a name is 1 to 64 letters, digits, '.', '-' and '_', and does not end in `{COUNTEREXAMPLE}`"
            )
            .into());
        }
        Ok(())
    }

    /// Whether this lever's verdict comes from judging captured evidence.
    pub fn judged(&self) -> bool {
        self.feature.is_some()
    }

    /// The digest of the paths the lever covers and of the lever's own
    /// files (see [`snapshot_directory`]), with their objects, in a tree; and how
    /// many files `covers` selects. A changed, added or removed file changes
    /// the digest, so changing the instrument stales its qualification as
    /// changing what it verifies does.
    pub fn coverage(&self, verifier: &str, entries: &[TreeEntry]) -> Coverage {
        let own = snapshot_directory(verifier);
        let selected = |entry: &TreeEntry| {
            self.covers
                .iter()
                .any(|pattern| matches(pattern, &entry.path))
        };
        let files = entries.iter().filter(|entry| selected(entry)).count();
        let mut covered: Vec<(&str, &str)> = entries
            .iter()
            .filter(|entry| selected(entry) || matches(&own, &entry.path))
            .map(|entry| (entry.path.as_str(), entry.object.as_str()))
            .collect();
        covered.sort_unstable();
        let mut text = String::new();
        for (path, object) in &covered {
            text.push_str(&format!("{path}={object}\n"));
        }
        // The covered code alone, without the lever's own files: a change to
        // this digest is a change to what the model abstracts.
        let mut code = String::new();
        for (path, object) in covered.iter().filter(|(path, _)| !matches(&own, path)) {
            code.push_str(&format!("{path}={object}\n"));
        }
        Coverage {
            digest: format!("{:x}", Sha256::digest(text.as_bytes())),
            code: format!("{:x}", Sha256::digest(code.as_bytes())),
            files,
        }
    }
}

/// The suffix of the evidence name under which a formal lever prints the
/// counterexample of one broken property: `PROPERTY.counterexample`.
pub const COUNTEREXAMPLE: &str = ".counterexample";

/// The evidence name of `property`'s counterexample.
pub fn counterexample_name(property: &str) -> String {
    format!("{property}{COUNTEREXAMPLE}")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// The covered files of a tree, as one digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coverage {
    pub digest: String,
    /// The digest of the covered paths without the lever's own files.
    pub code: String,
    pub files: usize,
}

/// Where a lever keeps its own files (scripts, models, fixtures): a
/// directory of the project's Haydn home (ADR 0071), never of the repository.
/// Every writer of lever files goes through this one function.
pub fn directory(verifier: &str) -> String {
    format!("{}/{verifier}", crate::home::LEVERS)
}

/// Where a run sees those files: the path the home places them at in a
/// snapshot, which is what a verifier's command names and what a covered
/// digest reads.
pub fn snapshot_directory(verifier: &str) -> String {
    crate::home::placement(&directory(verifier)).unwrap_or_else(|| directory(verifier))
}

pub(crate) fn valid_pattern(pattern: &str) -> bool {
    !pattern.is_empty()
        && pattern.len() <= 300
        && !pattern.starts_with('/')
        && !pattern.chars().any(char::is_control)
        && !pattern.split('/').any(|part| part == "..")
}

/// Whether `pattern` selects `path`: a glob, or a directory that holds it.
pub fn matches(pattern: &str, path: &str) -> bool {
    let wild = pattern.contains(['*', '?']);
    if !wild {
        let directory = pattern.trim_end_matches('/');
        return path == directory
            || path
                .strip_prefix(directory)
                .is_some_and(|rest| rest.starts_with('/'));
    }
    glob(pattern.as_bytes(), path.as_bytes())
}

fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => {
            if let Some(rest) = rest.strip_prefix(b"*") {
                // `**` crosses directories; `**/` also matches no directory.
                let rest = rest.strip_prefix(b"/").unwrap_or(rest);
                (0..=text.len()).any(|skip| glob(rest, &text[skip..]))
            } else {
                let limit = text.iter().position(|&b| b == b'/').unwrap_or(text.len());
                (0..=limit).any(|skip| glob(rest, &text[skip..]))
            }
        }
        Some((b'?', rest)) => match text.split_first() {
            Some((&byte, tail)) if byte != b'/' => glob(rest, tail),
            _ => false,
        },
        Some((&byte, rest)) => match text.split_first() {
            Some((&found, tail)) if found == byte => glob(rest, tail),
            _ => false,
        },
    }
}

/// What a driver's evidence is judged against, as the review packet names it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Expectation {
    /// The driver verifier, which is the feature.
    pub feature: String,
    pub reach: String,
    pub drive: String,
    pub expect: String,
}

/// The reviewer's verdict on one feature's evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The evidence shows the expected end state.
    Matches,
    /// The evidence shows something else, such as an error screen.
    DoesNotMatch,
    /// The evidence does not settle it.
    CannotTell,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Matches => "matches",
            Self::DoesNotMatch => "does_not_match",
            Self::CannotTell => "cannot_tell",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::EntryKind;
    // `EntryKind::File` stands for any regular file in these cases.

    fn entry(path: &str, object: &str) -> TreeEntry {
        TreeEntry {
            path: path.into(),
            kind: EntryKind::File,
            object: object.into(),
        }
    }

    fn lever(covers: &[&str]) -> Binding {
        Binding {
            kind: Kind::Check,
            covers: covers.iter().map(|c| (*c).to_owned()).collect(),
            feature: None,
            properties: Vec::new(),
            chart: None,
            level: None,
        }
    }

    #[test]
    fn a_lever_may_say_it_enforces_an_architecture_rule() {
        let parsed: Binding =
            toml::from_str("kind = \"check\"\ncovers = [\"domain/**\"]\nlevel = \"architecture\"")
                .unwrap();
        assert_eq!(parsed.level, Some(Level::Architecture));
        assert!(parsed.validate("domain-imports-no-adapter").is_ok());
        // The tag is part of what a receipt matches, and is optional.
        assert_ne!(parsed, lever(&["domain/**"]));
        assert!(
            toml::from_str::<Binding>("kind = \"check\"\ncovers = [\"a\"]\nlevel = \"style\"")
                .is_err()
        );
    }

    #[test]
    fn globs_stay_inside_a_directory_until_doubled() {
        assert!(matches("src/*.txt", "src/a.txt"));
        assert!(!matches("src/*.txt", "src/deep/a.txt"));
        assert!(matches("src/**/*.txt", "src/deep/er/a.txt"));
        assert!(matches("src/**/*.txt", "src/a.txt"));
        assert!(matches("a?c", "abc"));
        assert!(!matches("a?c", "a/c"));
    }

    #[test]
    fn a_plain_path_covers_itself_and_what_it_holds() {
        assert!(matches("src", "src/a.txt"));
        assert!(matches("src/", "src/a.txt"));
        assert!(matches("src/a.txt", "src/a.txt"));
        assert!(!matches("src", "srcs/a.txt"));
    }

    #[test]
    fn coverage_changes_with_a_covered_file_only() {
        let lever = lever(&["src/**"]);
        let before = lever.coverage("v", &[entry("src/a", "1"), entry("docs/x", "1")]);
        let elsewhere = lever.coverage("v", &[entry("src/a", "1"), entry("docs/x", "2")]);
        let edited = lever.coverage("v", &[entry("src/a", "2"), entry("docs/x", "1")]);
        let added = lever.coverage("v", &[entry("src/a", "1"), entry("src/b", "1")]);
        assert_eq!(before, elsewhere);
        assert_ne!(before.digest, edited.digest);
        assert_ne!(before.digest, added.digest);
        assert_eq!(before.files, 1);
    }

    #[test]
    fn a_levers_files_live_in_the_home_and_a_run_sees_them_under_haydn() {
        assert_eq!(directory("guard"), "levers/guard");
        assert_eq!(snapshot_directory("guard"), ".haydn/levers/guard");
    }

    #[test]
    fn the_levers_own_files_are_covered_too() {
        let lever = lever(&["src/**"]);
        let own = ".haydn/levers/v/drive.sh";
        let before = lever.coverage("v", &[entry("src/a", "1"), entry(own, "1")]);
        let edited = lever.coverage("v", &[entry("src/a", "1"), entry(own, "2")]);
        let other = lever.coverage("v", &[entry("src/a", "1"), entry(".haydn/levers/w/x", "2")]);
        assert_ne!(before.digest, edited.digest);
        assert_eq!(before.files, 1, "the count is of `covers` alone");
        assert_eq!(
            lever.coverage("v", &[entry("src/a", "1")]).digest,
            other.digest
        );
    }

    #[test]
    fn a_driver_needs_its_feature_and_the_others_refuse_one() {
        let feature = Feature {
            reach: "open /".into(),
            drive: "click go".into(),
            expect: "the list shows one row".into(),
        };
        let mut driver = lever(&["src"]);
        driver.kind = Kind::Driver;
        assert!(
            driver
                .validate("d")
                .unwrap_err()
                .to_string()
                .contains("feature")
        );
        driver.feature = Some(feature.clone());
        driver.validate("d").unwrap();
        let mut check = lever(&["src"]);
        check.feature = Some(feature);
        assert!(
            check
                .validate("c")
                .unwrap_err()
                .to_string()
                .contains("driver")
        );
    }

    #[test]
    fn the_code_digest_ignores_the_levers_own_files() {
        let lever = lever(&["src/**"]);
        let own = ".haydn/levers/v/model.tla";
        let before = lever.coverage("v", &[entry("src/a", "1"), entry(own, "1")]);
        let model_edit = lever.coverage("v", &[entry("src/a", "1"), entry(own, "2")]);
        let code_edit = lever.coverage("v", &[entry("src/a", "2"), entry(own, "1")]);
        assert_eq!(before.code, model_edit.code);
        assert_ne!(before.digest, model_edit.digest);
        assert_ne!(before.code, code_edit.code);
    }

    #[test]
    fn only_a_formal_lever_declares_properties_and_a_chart() {
        let mut formal = lever(&["src"]);
        formal.kind = Kind::Formal;
        formal.properties = vec!["no-lost-update".into(), "retry.terminates".into()];
        formal.chart = Some("states.mmd".into());
        formal.validate("m").unwrap();
        let mut check = lever(&["src"]);
        check.properties = vec!["x".into()];
        assert!(
            check
                .validate("c")
                .unwrap_err()
                .to_string()
                .contains("formal")
        );
        check.properties.clear();
        check.chart = Some("c.mmd".into());
        assert!(check.validate("c").is_err());
    }

    #[test]
    fn a_property_name_is_safe_unique_and_distinct_from_the_chart() {
        let mut formal = lever(&["src"]);
        formal.kind = Kind::Formal;
        for bad in ["", ".hidden", "has space", "a/b"] {
            formal.properties = vec![bad.into()];
            assert!(formal.validate("m").is_err(), "{bad:?}");
        }
        formal.properties = vec!["a".into(), "a".into()];
        assert!(formal.validate("m").is_err());
        formal.properties = vec!["a".into()];
        formal.chart = Some("a.counterexample".into());
        assert!(formal.validate("m").is_err());
        assert_eq!(counterexample_name("a"), "a.counterexample");
    }

    #[test]
    fn covers_must_be_repository_relative() {
        for bad in ["", "/etc", "../x", "a/../b"] {
            assert!(lever(&[bad]).validate("v").is_err(), "{bad}");
        }
        assert!(lever(&[]).validate("v").is_err());
        assert!(lever(&["a", "a"]).validate("v").is_err());
    }
}
