//! Where a project's gate policy and approvals live (ADR 0093, ADR 0071): its
//! home. The classes and key directions are `gates.toml`, which the snapshot
//! a run is pinned to carries as `.haydn/gates.toml`, so a candidate's edit to
//! it is a policy proposal. Gate rules are entries of the policy's `[[rules]]`
//! table. The approvals are state, `gate-approvals.toml`: they change without
//! the policy changing and are never pinned.
//!
//! Before the home held them they lived in `gates/<repository>-<digest>/`
//! beside the run store; the first read carries them over.

use haydn_adapters_system::pathfs;
use std::path::{Path, PathBuf};

use haydn_core::Result;
use haydn_core::lessons::Rule;
use haydn_core::notes::private_directory;

use haydn_adapters_system::config;

use super::Repository;

/// The classes and key directions.
pub const POLICY_FILE: &str = "gates.toml";
/// The user's approvals of gate changes.
pub const APPROVALS_FILE: &str = haydn_core::home::GATE_APPROVALS_FILE;
/// Where the files lived beside the run store.
const LEGACY_DIRECTORY: &str = "gates";

/// The gate rules of a policy file's text: the `[[rules]]` entries that carry
/// a gate match. Other entries and fields are the policy reader's to judge.
pub fn rules(policy: Option<&str>) -> Result<Vec<Rule>> {
    let Some(text) = policy else {
        return Ok(Vec::new());
    };
    let document: toml::Table = toml::from_str(text).map_err(|error| format!("policy: {error}"))?;
    let Some(entries) = document.get("rules").and_then(toml::Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for entry in entries {
        if entry.get("gate").is_none() {
            continue;
        }
        let rule: Rule = entry
            .clone()
            .try_into()
            .map_err(|error| format!("policy: a gate rule: {error}"))?;
        found.push(rule);
    }
    Ok(found)
}

/// The table entry for a rule an old policy held. It was qualified when the
/// user adopted it; its seed was not kept.
fn migrated(entry: &toml::Value) -> Option<Rule> {
    let text = |key: &str| {
        entry
            .get(key)
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
    };
    Some(Rule {
        text: text("reason")?,
        level: haydn_core::lessons::Level::Lint,
        check: None,
        qualification: Some("gate-seed:migrated".to_owned()),
        gate: Some(haydn_core::lessons::GateMatch {
            class: text("class"),
            pattern: text("pattern")?,
            seed: None,
        }),
    })
}

impl Repository {
    /// Where an older release kept this repository's gate files under `root`.
    pub fn legacy_gate_directory(&self, root: &Path) -> Result<PathBuf> {
        Ok(root.join(private_directory(&self.common_dir()?)))
    }

    /// Carry gate files an older release kept beside the run store into the
    /// home, once: a file the home already has is never replaced, and the old
    /// files are left where they are. Returns whether anything moved.
    pub fn carry_over_gates_from(&self, root: &Path) -> Result<bool> {
        let old = self.legacy_gate_directory(root)?;
        let (policy, approvals) = (old.join(POLICY_FILE), old.join(APPROVALS_FILE));
        let home = self.home()?;
        let mut moved = false;
        if policy.is_file() && home.read(POLICY_FILE)?.is_none() {
            let text = pathfs::read_to_string(&policy)?;
            let mut legacy: toml::Table =
                toml::from_str(&text).map_err(|error| format!("{}: {error}", policy.display()))?;
            let old_rules = match legacy.remove("rules") {
                Some(toml::Value::Array(entries)) => entries,
                _ => Vec::new(),
            };
            home.write(POLICY_FILE, toml::to_string(&legacy)?.as_bytes())?;
            let mut table = home
                .read(haydn_core::home::POLICY_FILE)?
                .unwrap_or_default();
            let known = rules(Some(&table))?;
            let mut added = false;
            for rule in old_rules.iter().filter_map(migrated) {
                if known.iter().any(|found| found.id() == rule.id()) {
                    continue;
                }
                if !table.is_empty() && !table.ends_with('\n') {
                    table.push('\n');
                }
                table.push_str(&policy_entry(&rule));
                added = true;
            }
            if added {
                home.write(haydn_core::home::POLICY_FILE, table.as_bytes())?;
            }
            moved = true;
        }
        if approvals.is_file() && home.read(APPROVALS_FILE)?.is_none() {
            home.write(
                APPROVALS_FILE,
                pathfs::read_to_string(&approvals)?.as_bytes(),
            )?;
            moved = true;
        }
        Ok(moved)
    }

    /// The same, from where the default run store keeps them.
    pub(super) fn carry_over_gates(&self) -> Result<bool> {
        match config::state_dir() {
            Ok(state) => self.carry_over_gates_from(&state.join(LEGACY_DIRECTORY)),
            Err(_) => Ok(false),
        }
    }
}

/// A rule as the `[[rules]]` entry that adopts it.
pub fn policy_entry(rule: &Rule) -> String {
    let mut text = format!(
        "\n[[rules]]\ntext = {}\nlevel = \"{}\"\n",
        quoted(&rule.text),
        rule.level
    );
    if let Some(attempt) = &rule.qualification {
        text.push_str(&format!("qualification = {}\n", quoted(attempt)));
    }
    if let Some(gate) = &rule.gate {
        text.push_str("\n[rules.gate]\n");
        if let Some(class) = &gate.class {
            text.push_str(&format!("class = {}\n", quoted(class)));
        }
        text.push_str(&format!("pattern = {}\n", quoted(&gate.pattern)));
        if let Some(seed) = &gate.seed {
            text.push_str(&format!("seed = {}\n", quoted(seed)));
        }
    }
    text
}

fn quoted(text: &str) -> String {
    toml::Value::String(text.to_owned()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_table_entries_with_a_gate_match_are_gate_rules() {
        let policy = r#"
[[rules]]
text = "write tests"
level = "doc"

[[rules]]
text = "a skipped test checks nothing"
level = "lint"
qualification = "gate-seed:abc"

[rules.gate]
class = "tests"
pattern = "^@skip"
seed = "@skip"
"#;
        let found = rules(Some(policy)).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].gate.as_ref().unwrap().class.as_deref(),
            Some("tests")
        );
        assert!(rules(None).unwrap().is_empty());
        assert!(rules(Some("not toml [")).is_err());
    }

    #[test]
    fn an_entry_round_trips_through_the_text_that_adopts_it() {
        let entry = migrated(
            &toml::from_str::<toml::Value>(
                "reason = \"a \\\"quoted\\\" reason\"\npattern = \"^\\\\s*@skip\"\nclass = \"tests\"\n",
            )
            .unwrap(),
        )
        .unwrap();
        let found = rules(Some(&policy_entry(&entry))).unwrap();
        assert_eq!(found, [entry]);
    }
}
