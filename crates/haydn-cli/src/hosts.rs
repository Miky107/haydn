//! What each host's package delivers of the hook events (ADR 0105), read from
//! the table the package build records from `plugin/hosts/capabilities.json`.
//! The table names the hosts; this code does not (ADR 0051).

use haydn_core::doctor::Capabilities;

/// The table the plugin ships, which `scripts/package.py` copies into every
/// package and `scripts/validate-packages.py` checks against the hook wiring.
const TABLE: &str = include_str!("../../../plugin/hosts/capabilities.json");

pub struct Table(serde_json::Value);

impl Table {
    pub fn shipped() -> Self {
        Self(serde_json::from_str(TABLE).unwrap_or_default())
    }

    /// The events the host named `name` in the table delivers.
    pub fn events(&self, name: &str) -> Option<Vec<String>> {
        self.0["hosts"][name]["events"].as_array().map(|events| {
            events
                .iter()
                .filter_map(|event| event.as_str().map(str::to_owned))
                .collect()
        })
    }

    /// The arguments that make a host executable serve its settings, when the
    /// host asks for its plugin hooks to be trusted before it runs them.
    pub fn serve_arguments(&self, executable: &str) -> Option<Vec<String>> {
        self.0["hosts"].as_object()?.values().find_map(|row| {
            let serve = row["trust_hooks"]["serve"].as_array()?;
            (row["executable"] == executable).then(|| {
                serve
                    .iter()
                    .filter_map(|argument| argument.as_str().map(str::to_owned))
                    .collect()
            })
        })
    }

    /// The row for a host executable and the version it printed: the row whose
    /// `executable` matches and whose `major_min` and `major_max` hold the
    /// version's major number.
    fn named(&self, executable: &str, version: &str) -> Option<String> {
        let major = version
            .split(|character: char| !character.is_ascii_digit())
            .find(|part| !part.is_empty())
            .and_then(|part| part.parse::<u64>().ok());
        self.0["hosts"].as_object()?.iter().find_map(|(name, row)| {
            let bound = |key: &str| row[key].as_u64();
            let fits = match major {
                Some(major) => {
                    bound("major_min").is_none_or(|min| major >= min)
                        && bound("major_max").is_none_or(|max| major <= max)
                }
                None => bound("major_min").is_none() && bound("major_max").is_none(),
            };
            (row["executable"] == executable && fits).then(|| name.clone())
        })
    }
}

impl Capabilities for Table {
    fn of(&self, executable: &str, version: &str) -> Option<(String, Vec<String>)> {
        let name = self.named(executable, version)?;
        let events = self.events(&name)?;
        Some((name, events))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_is_named_by_its_executable_and_a_versioned_one_by_its_major_version() {
        let table = Table(serde_json::json!({"hosts": {
            "plain": {"executable": "tool", "events": ["stop"]},
            "old": {"executable": "split", "major_max": 1, "events": ["stop"]},
            "new": {"executable": "split", "major_min": 2, "events": ["stop", "prompt"]},
        }}));
        assert_eq!(table.of("tool", "tool 0.9").unwrap().0, "plain");
        assert_eq!(table.of("split", "1.14.2").unwrap().0, "old");
        assert_eq!(table.of("split", "split 2.0.0").unwrap().0, "new");
        assert!(table.of("split", "none").is_none());
        assert!(table.of("unknown", "1").is_none());
    }

    #[test]
    fn a_host_that_wants_its_hooks_trusted_says_how_to_reach_its_settings() {
        let table = Table(serde_json::json!({"hosts": {
            "asks": {"executable": "tool", "trust_hooks": {"serve": ["serve", "--stdio"]}},
            "plain": {"executable": "other"},
        }}));
        assert_eq!(
            table.serve_arguments("tool"),
            Some(vec!["serve".to_owned(), "--stdio".to_owned()])
        );
        assert_eq!(table.serve_arguments("other"), None);
        assert_eq!(table.serve_arguments("unknown"), None);
        assert!(
            Table::shipped().0["hosts"]
                .as_object()
                .unwrap()
                .values()
                .any(|row| row["trust_hooks"].is_object())
        );
    }

    #[test]
    fn every_row_of_the_shipped_table_names_events_the_hooks_know() {
        let table = Table::shipped();
        let known = haydn_core::enforcement::EVENTS.to_vec();
        let rows = table.0["hosts"].as_object().unwrap();
        assert!(!rows.is_empty());
        for (name, row) in rows {
            if let Some(executable) = row["executable"].as_str() {
                let version = row["major_min"].as_u64().unwrap_or(1).to_string();
                assert_eq!(table.of(executable, &version).unwrap().0, *name);
            }
            for event in table.events(name).unwrap() {
                assert!(known.contains(&event.as_str()), "{name}: {event}");
            }
        }
    }
}
