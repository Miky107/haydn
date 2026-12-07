//! Project patterns are installed once per process, before anything redacts,
//! as the binary does at start. The first redaction fixes the rules for the
//! process, so this test owns its process: in the crate's unit-test binary a
//! store write by another test could fix them first.

use haydn_adapters_sqlite::SqliteRunStore;
use haydn_core::Result;
use haydn_core::coordinator::ports::{RunStore, SessionRecord};
use haydn_core::detect::{Event, Observation};
use haydn_core::redact::{Pattern, Rules};

#[test]
fn a_project_pattern_redacts_stored_and_served_records_by_its_name() -> Result<()> {
    haydn_core::redact::install(Rules::default().with_patterns([Pattern {
        name: "acme".into(),
        prefix: "acme_tok-".into(),
        min_length: None,
    }]));
    let secret = format!("{}{}", "acme_tok-", "0123456789abcdefABCDEF");
    let directory = tempfile::tempdir()?;
    let store = SqliteRunStore::new(directory.path().join("state/runs.sqlite3"));
    let tx = store.begin()?;
    tx.save_session_event(&SessionRecord {
        key: "u".to_owned(),
        session: "s".to_owned(),
        run_id: Some("run".to_owned()),
        event: Event {
            observation: Observation::UserTurn {
                text: format!("use {secret}"),
            },
            repo: Some("/r".to_owned()),
            tree: Some("tree".to_owned()),
            at_ms: 10,
        },
    })?;
    tx.commit()?;
    let connection = rusqlite::Connection::open(store.path())?;
    let stored: String =
        connection.query_row("SELECT detail FROM session_events", [], |row| row.get(0))?;
    assert!(!stored.contains(&secret), "{stored}");
    assert!(stored.contains("[redacted:project]"), "{stored}");
    let served = format!("{:?}", store.read()?.run_events("run")?);
    assert!(!served.contains(&secret) && served.contains("[redacted:project]"));
    Ok(())
}
