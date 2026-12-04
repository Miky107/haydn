//! The SQLite run store: the only crate that links rusqlite.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

use haydn_core::{
    Result,
    artifacts::{
        ArchiveRecord, ArtifactRecord, ArtifactReference, CleanupObligation, CleanupRecord,
        Expiration, RetiredRequest,
    },
    coordinator::{
        ChatApproval, ChatState,
        ports::{Records, RunStore, SessionRecord, Transaction},
    },
    detect::Event,
    store::{
        Compatibility, Maintenance, Migration, Position, Snapshot, StoreBackup, StoreStatus,
        StoreUpgrade, VERSION,
    },
    transfer::{Direction, Ownership, TransferRecord},
};

/// The format this release writes.
pub const FORMAT: u32 = 15;
const APP_ID: i32 = 0x4841_5944;
/// Inspection-only snapshots carry their own marker so no release writes them.
const SNAPSHOT_APP_ID: i32 = 0x4841_5953;
const RELEASE: &str = env!("CARGO_PKG_VERSION");

/// One versioned schema change, applied inside the upgrade transaction.
pub struct Step {
    pub from: u32,
    pub to: u32,
    pub apply: fn(&rusqlite::Transaction) -> rusqlite::Result<()>,
}

pub const MIGRATIONS: &[Step] = &[
    Step {
        from: 1,
        to: 2,
        apply: format_2,
    },
    Step {
        from: 2,
        to: 3,
        apply: format_3,
    },
    Step {
        from: 3,
        to: 4,
        apply: format_4,
    },
    Step {
        from: 4,
        to: 5,
        apply: format_5,
    },
    Step {
        from: 5,
        to: 6,
        apply: format_6,
    },
    Step {
        from: 6,
        to: 7,
        apply: format_7,
    },
    Step {
        from: 7,
        to: 8,
        apply: format_8,
    },
    Step {
        from: 8,
        to: 9,
        apply: format_9,
    },
    Step {
        from: 9,
        to: 10,
        apply: format_10,
    },
    Step {
        from: 10,
        to: 11,
        apply: format_11,
    },
    Step {
        from: 11,
        to: 12,
        apply: format_12,
    },
    Step {
        from: 12,
        to: 13,
        apply: format_13,
    },
    Step {
        from: 13,
        to: 14,
        apply: format_14,
    },
    Step {
        from: 14,
        to: 15,
        apply: format_15,
    },
];

const FORMAT_1: &str = "
    CREATE TABLE runs(id TEXT PRIMARY KEY, state TEXT NOT NULL);
    CREATE TABLE requests(id TEXT PRIMARY KEY, payload TEXT NOT NULL, result TEXT NOT NULL);
    CREATE TABLE events(run_id TEXT NOT NULL, revision INTEGER NOT NULL, kind TEXT NOT NULL,
        state TEXT NOT NULL, PRIMARY KEY(run_id, revision));";

fn format_2(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE store(singleton INTEGER PRIMARY KEY CHECK(singleton=1), id TEXT NOT NULL);
         INSERT INTO store(singleton, id) VALUES (1, lower(hex(randomblob(16))));
         CREATE TABLE migrations(from_format INTEGER PRIMARY KEY, to_format INTEGER NOT NULL,
             release TEXT NOT NULL);
         CREATE TABLE maintenance(singleton INTEGER PRIMARY KEY CHECK(singleton=1),
             operation TEXT NOT NULL, owner TEXT NOT NULL);",
    )
}

/// Ownership handoffs: the last row for a run decides which store owns it.
fn format_3(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE transfers(run_id TEXT NOT NULL, sequence INTEGER NOT NULL,
             direction TEXT NOT NULL CHECK(direction IN ('out', 'in')),
             peer_store TEXT NOT NULL, revision INTEGER NOT NULL, digest TEXT NOT NULL,
             PRIMARY KEY(run_id, sequence));",
    )
}

/// Run pauses, delivery and integration holds and attempt cancellations live in the run state.
/// Their tables are unchanged, but older releases would read those holds as verifier launch
/// holds and drop cancellations, so the format marks stores that may contain them.
fn format_4(_: &rusqlite::Transaction) -> rusqlite::Result<()> {
    Ok(())
}

/// Task revisions, operator decisions and attempt task revisions live in the run state.
/// Older releases would drop them and launch attempts held for a decision.
fn format_5(_: &rusqlite::Transaction) -> rusqlite::Result<()> {
    Ok(())
}

/// Retained artifacts, settled cleanup obligations and archived runs.
fn format_6(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE artifacts(digest TEXT PRIMARY KEY, size INTEGER NOT NULL,
             media_type TEXT NOT NULL, producer TEXT NOT NULL, published_ms INTEGER NOT NULL);
         CREATE TABLE artifact_references(run_id TEXT NOT NULL, role TEXT NOT NULL,
             attempt_id TEXT NOT NULL DEFAULT '', digest TEXT NOT NULL REFERENCES artifacts(digest),
             PRIMARY KEY(run_id, role, attempt_id));
         CREATE INDEX artifact_references_digest ON artifact_references(digest);
         CREATE TABLE cleanups(run_id TEXT NOT NULL, attempt_id TEXT NOT NULL,
             resource TEXT NOT NULL, runtime TEXT NOT NULL, owner TEXT NOT NULL,
             policy TEXT NOT NULL CHECK(policy IN ('remove_owned')),
             disposition TEXT NOT NULL CHECK(disposition IN ('removed', 'absent')),
             preserved TEXT NOT NULL, settled_ms INTEGER NOT NULL,
             PRIMARY KEY(run_id, attempt_id, resource));
         CREATE TABLE archives(run_id TEXT PRIMARY KEY, revision INTEGER NOT NULL,
             archived_ms INTEGER NOT NULL);",
    )
}

/// Policy revisions, nested policy conflicts and the bound workflow live in the run state.
/// Older releases would drop them, and a scope revision there would read only the root
/// policy and admit verifiers that a nested policy withholds.
fn format_7(_: &rusqlite::Transaction) -> rusqlite::Result<()> {
    Ok(())
}

/// Learned-restriction proposals live in the run state. Older releases would drop them
/// when they next record the run.
fn format_8(_: &rusqlite::Transaction) -> rusqlite::Result<()> {
    Ok(())
}

/// Kept failing inputs live in the run state, and one attempt may reference several of them.
/// Older releases would drop the inputs and refuse the new artifact role.
fn format_9(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE artifact_references_9(run_id TEXT NOT NULL, role TEXT NOT NULL,
             attempt_id TEXT NOT NULL DEFAULT '', digest TEXT NOT NULL REFERENCES artifacts(digest),
             PRIMARY KEY(run_id, role, attempt_id, digest));
         INSERT INTO artifact_references_9 SELECT run_id, role, attempt_id, digest
             FROM artifact_references;
         DROP TABLE artifact_references;
         ALTER TABLE artifact_references_9 RENAME TO artifact_references;
         CREATE INDEX artifact_references_digest ON artifact_references(digest);",
    )
}

/// Each preview keeps its own artifact references, so earlier previews stay readable.
fn format_10(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE artifact_references_10(run_id TEXT NOT NULL, role TEXT NOT NULL,
             attempt_id TEXT NOT NULL DEFAULT '', preview_id TEXT NOT NULL DEFAULT '',
             digest TEXT NOT NULL REFERENCES artifacts(digest),
             PRIMARY KEY(run_id, role, attempt_id, preview_id, digest));
         INSERT INTO artifact_references_10(rowid, run_id, role, attempt_id, digest)
             SELECT rowid, run_id, role, attempt_id, digest FROM artifact_references;
         DROP TABLE artifact_references;
         ALTER TABLE artifact_references_10 RENAME TO artifact_references;
         CREATE INDEX artifact_references_digest ON artifact_references(digest);",
    )
}

/// Cleanup obligations recorded at allocation, reclaimed payloads and retired requests.
/// An older release would run a retired request again and deliver nothing for an expired
/// payload without saying why.
fn format_11(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE cleanup_obligations(run_id TEXT NOT NULL, attempt_id TEXT NOT NULL,
             runtime TEXT NOT NULL, owner TEXT NOT NULL,
             policy TEXT NOT NULL CHECK(policy IN ('remove_owned')),
             resource TEXT NOT NULL DEFAULT '', snapshot TEXT NOT NULL DEFAULT '',
             recorded_ms INTEGER NOT NULL, PRIMARY KEY(run_id, attempt_id));
         ALTER TABLE cleanups ADD COLUMN snapshot TEXT NOT NULL DEFAULT '';
         CREATE TABLE expirations(digest TEXT PRIMARY KEY REFERENCES artifacts(digest),
             expired_ms INTEGER NOT NULL, retention_ms INTEGER NOT NULL);
         CREATE TABLE retired_requests(id TEXT PRIMARY KEY, run_id TEXT NOT NULL,
             retired_ms INTEGER NOT NULL);",
    )
}

/// Events host hooks report about a session, such as a context compaction.
fn format_12(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE host_events(run_id TEXT NOT NULL,
             kind TEXT NOT NULL CHECK(kind IN ('compaction')), recorded_ms INTEGER NOT NULL);
         CREATE INDEX host_events_run ON host_events(run_id);",
    )
}

/// What host hooks observed about a session: edited paths, loaded skills,
/// launched subagents, stops, reports, assumptions and the detectors'
/// decisions (ADR 0070). Names and paths only; `session` is empty for a
/// record that belongs to a run or a checkout rather than to one session.
fn format_13(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE session_events(seq INTEGER PRIMARY KEY AUTOINCREMENT,
             session TEXT NOT NULL, key TEXT NOT NULL, run_id TEXT, repo TEXT,
             kind TEXT NOT NULL, detail TEXT NOT NULL, tree TEXT, recorded_ms INTEGER NOT NULL,
             UNIQUE(session, key));
         CREATE INDEX session_events_session ON session_events(session, seq);
         CREATE INDEX session_events_run ON session_events(run_id) WHERE run_id IS NOT NULL;
         CREATE INDEX session_events_age ON session_events(recorded_ms);",
    )
}

/// Requests for the user's approval of an operator action, and the answers
/// (ADR 0083). Text of the action, never file content.
fn format_14(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE chat_approvals(id TEXT PRIMARY KEY, digest TEXT NOT NULL, word TEXT NOT NULL,
             summary TEXT NOT NULL, checkout TEXT NOT NULL, tree TEXT NOT NULL, run_id TEXT,
             requested_ms INTEGER NOT NULL,
             state TEXT NOT NULL CHECK(state IN ('pending','approved','refused','used','closed')),
             decided_ms INTEGER, used_ms INTEGER, channel TEXT);
         CREATE INDEX chat_approvals_digest ON chat_approvals(digest);
         CREATE INDEX chat_approvals_run ON chat_approvals(run_id) WHERE run_id IS NOT NULL;",
    )
}

/// The run graph's nodes, the `[graph]` policy, assignment reads and the clock of an
/// integration live in the run state, and journal entries may carry a tag (ADR 0077). Their
/// tables are unchanged, but an older release would drop the graph when it next records the
/// run, and would fire no node a rule prescribed, so the format marks stores that may hold
/// them.
fn format_15(_: &rusqlite::Transaction) -> rusqlite::Result<()> {
    Ok(())
}

mod archive;
mod transfer;
pub use transfer::{export, identity, import};

pub struct SqliteRunStore(PathBuf);

impl SqliteRunStore {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl RunStore for SqliteRunStore {
    fn exists(&self) -> bool {
        self.0.exists()
    }

    fn read(&self) -> Result<Box<dyn Records>> {
        let connection = open(&self.0, Mode::Read)?;
        let (app, format) = markers(&connection)?;
        if !matches!(app, APP_ID | SNAPSHOT_APP_ID) || !(1..=FORMAT).contains(&format) {
            return Err(refusal(&classify(&connection, app, format)?, format).into());
        }
        Ok(Box::new(Session(connection)))
    }

    fn begin(&self) -> Result<Box<dyn Transaction>> {
        let mut connection = open(&self.0, Mode::Create)?;
        initialize(&mut connection)?;
        connection.execute_batch("BEGIN IMMEDIATE")?;
        admit(&connection, &self.0)?;
        Ok(Box::new(Session(connection)))
    }
}

struct Session(Connection);

impl Records for Session {
    fn run_state(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .0
            .query_row("SELECT state FROM runs WHERE id=?1", [id], |row| row.get(0))
            .optional()?)
    }

    fn request(&self, id: &str) -> Result<Option<(String, String)>> {
        Ok(self
            .0
            .query_row(
                "SELECT payload, result FROM requests WHERE id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    fn requests(&self) -> Result<Vec<(String, String, String)>> {
        let mut statement = self
            .0
            .prepare("SELECT id, payload, result FROM requests ORDER BY id")?;
        Ok(statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn runs(&self) -> Result<Vec<(String, String)>> {
        let mut statement = self.0.prepare("SELECT id, state FROM runs ORDER BY id")?;
        Ok(statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn events(&self, run: &str) -> Result<Vec<(i64, String, String)>> {
        let mut statement = self.0.prepare(
            "SELECT revision, kind, state FROM events WHERE run_id=?1 ORDER BY revision",
        )?;
        Ok(statement
            .query_map([run], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn transfers(&self, run: &str) -> Result<Vec<TransferRecord>> {
        transfers(&self.0, run)
    }

    fn store_id(&self) -> Result<Option<String>> {
        store_id(&self.0)
    }

    fn artifact(&self, digest: &str) -> Result<Option<ArtifactRecord>> {
        archive::artifact(&self.0, digest)
    }

    fn artifact_references(&self, digest: &str) -> Result<Vec<ArtifactReference>> {
        archive::references(&self.0, digest)
    }

    fn previews(&self, run: &str) -> Result<Vec<ArtifactReference>> {
        archive::previews(&self.0, run)
    }

    fn archive(&self, run: &str) -> Result<Option<ArchiveRecord>> {
        archive::archive(&self.0, run)
    }

    fn cleanups(&self, run: &str) -> Result<Vec<CleanupRecord>> {
        archive::cleanups(&self.0, run)
    }

    fn obligations(&self, run: &str) -> Result<Vec<CleanupObligation>> {
        archive::obligations(&self.0, run)
    }

    fn artifacts(&self) -> Result<Vec<ArtifactRecord>> {
        archive::artifacts(&self.0)
    }

    fn expiration(&self, digest: &str) -> Result<Option<Expiration>> {
        archive::expiration(&self.0, digest)
    }

    fn retired(&self, id: &str) -> Result<Option<RetiredRequest>> {
        archive::retired(&self.0, id)
    }

    fn compactions(&self, run: &str) -> Result<u32> {
        if !table(&self.0, "host_events")? {
            return Ok(0);
        }
        let count: i64 = self.0.query_row(
            "SELECT count(*) FROM host_events WHERE run_id=?1 AND kind='compaction'",
            [run],
            |row| row.get(0),
        )?;
        Ok(u32::try_from(count)?)
    }

    fn session_events(
        &self,
        session: Option<&str>,
        run: Option<&str>,
        repo: Option<&str>,
    ) -> Result<Vec<SessionRecord>> {
        if !table(&self.0, "session_events")? {
            return Ok(Vec::new());
        }
        let mut statement = self.0.prepare_cached(
            "SELECT key, session, run_id, repo, detail, tree, recorded_ms FROM session_events
             WHERE session=?1 OR (?1 IS NULL AND run_id=?2) OR (session='' AND run_id=?2) OR (session='' AND run_id IS NULL AND repo=?3)
             ORDER BY seq",
        )?;
        let rows = statement.query_map(params![session, run, repo], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?;
        let mut records = Vec::new();
        for row in rows {
            let (key, session, run_id, repo, detail, tree, at) = row?;
            // A record a newer release wrote in a shape this one does not know is skipped.
            let Ok(observation) = serde_json::from_str(&detail) else {
                continue;
            };
            records.push(SessionRecord {
                key,
                session,
                run_id,
                event: Event {
                    observation,
                    repo,
                    tree,
                    at_ms: u64::try_from(at)?,
                },
            });
        }
        Ok(records)
    }

    fn run_events(&self, run: &str) -> Result<Vec<SessionRecord>> {
        if !table(&self.0, "session_events")? {
            return Ok(Vec::new());
        }
        let mut statement = self.0.prepare_cached(
            "SELECT key, session, run_id, repo, detail, tree, recorded_ms FROM session_events
             WHERE run_id=?1
                OR (kind='model' AND session IN (SELECT session FROM session_events WHERE run_id=?1))
             ORDER BY seq",
        )?;
        let rows = statement.query_map([run], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?;
        let mut records = Vec::new();
        for row in rows {
            let (key, session, run_id, repo, detail, tree, at) = row?;
            let Ok(observation) = serde_json::from_str(&detail) else {
                continue;
            };
            records.push(SessionRecord {
                key,
                session,
                run_id,
                event: Event {
                    observation,
                    repo,
                    tree,
                    at_ms: u64::try_from(at)?,
                },
            });
        }
        Ok(records)
    }

    fn chat_approvals(&self) -> Result<Vec<ChatApproval>> {
        if !table(&self.0, "chat_approvals")? {
            return Ok(Vec::new());
        }
        let mut statement = self.0.prepare_cached(
            "SELECT id, digest, word, summary, checkout, tree, run_id, requested_ms, state,
                    decided_ms, used_ms, channel FROM chat_approvals ORDER BY requested_ms, id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, Option<i64>>(9)?,
                row.get::<_, Option<i64>>(10)?,
                row.get::<_, Option<String>>(11)?,
            ))
        })?;
        let mut found = Vec::new();
        for row in rows {
            let (
                id,
                digest,
                word,
                summary,
                checkout,
                tree,
                run_id,
                requested,
                state,
                decided,
                used,
                channel,
            ) = row?;
            let Some(state) = ChatState::parse(&state) else {
                continue;
            };
            found.push(ChatApproval {
                id,
                digest,
                word,
                summary,
                checkout,
                tree,
                run_id,
                requested_ms: u64::try_from(requested)?,
                state,
                decided_ms: decided.map(u64::try_from).transpose()?,
                used_ms: used.map(u64::try_from).transpose()?,
                channel,
            });
        }
        Ok(found)
    }

    fn last_compaction_ms(&self, run: &str) -> Result<Option<u64>> {
        if !table(&self.0, "host_events")? {
            return Ok(None);
        }
        let last: Option<i64> = self.0.query_row(
            "SELECT max(recorded_ms) FROM host_events WHERE run_id=?1 AND kind='compaction'",
            [run],
            |row| row.get(0),
        )?;
        Ok(last.map(u64::try_from).transpose()?)
    }
}

fn table(connection: &Connection, name: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name=?1",
        [name],
        |row| row.get::<_, i64>(0),
    )? != 0)
}

fn store_id(connection: &Connection) -> Result<Option<String>> {
    if !table(connection, "store")? {
        return Ok(None);
    }
    Ok(connection
        .query_row("SELECT id FROM store", [], |row| row.get(0))
        .optional()?)
}

fn position(connection: &Connection) -> Result<Position> {
    let count = |table: &str| -> Result<u32> {
        let rows: i64 =
            connection.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })?;
        Ok(u32::try_from(rows)?)
    };
    Ok(Position {
        runs: count("runs")?,
        requests: count("requests")?,
        events: count("events")?,
    })
}

fn snapshot(connection: &Connection) -> Result<Option<Snapshot>> {
    if !table(connection, "snapshot")? {
        return Ok(None);
    }
    Ok(connection
        .query_row(
            "SELECT source, source_store, source_format, release, runs, requests, events
             FROM snapshot",
            [],
            |row| {
                Ok(Snapshot {
                    source: row.get(0)?,
                    source_store: row.get(1)?,
                    source_format: row.get(2)?,
                    release: row.get(3)?,
                    position: Position {
                        runs: row.get(4)?,
                        requests: row.get(5)?,
                        events: row.get(6)?,
                    },
                })
            },
        )
        .optional()?)
}

fn maintenance(connection: &Connection, path: &Path) -> Result<Option<Maintenance>> {
    if !table(connection, "maintenance")? {
        return Ok(None);
    }
    let Some((operation, owner)) = connection
        .query_row("SELECT operation, owner FROM maintenance", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?
    else {
        return Ok(None);
    };
    Ok(Some(Maintenance {
        operation,
        owner,
        active: maintenance_held(path)?,
    }))
}

fn lock_path(path: &Path) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(".maintenance");
    PathBuf::from(name)
}

/// Take the maintenance lock, waiting for another maintenance owner. The
/// operating system releases it when the owner exits.
fn maintenance_lock(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(lock_path(path))?;
    file.lock()?;
    Ok(file)
}

/// Whether a live maintenance owner holds the lock.
fn maintenance_held(path: &Path) -> Result<bool> {
    let file = match File::open(lock_path(path)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Every recorded row in key order, compared across an upgrade.
#[derive(PartialEq)]
struct History {
    runs: Vec<(String, String)>,
    requests: Vec<(String, String, String)>,
    events: Vec<(String, i64, String, String)>,
}

impl History {
    fn read(connection: &Connection) -> Result<Self> {
        let mut runs = connection.prepare("SELECT id, state FROM runs ORDER BY id")?;
        let mut requests =
            connection.prepare("SELECT id, payload, result FROM requests ORDER BY id")?;
        let mut events = connection.prepare(
            "SELECT run_id, revision, kind, state FROM events ORDER BY run_id, revision",
        )?;
        Ok(Self {
            runs: runs
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?,
            requests: requests
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?,
            events: events
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<rusqlite::Result<_>>()?,
        })
    }

    fn position(&self) -> Position {
        Position {
            runs: u32::try_from(self.runs.len()).unwrap_or(u32::MAX),
            requests: u32::try_from(self.requests.len()).unwrap_or(u32::MAX),
            events: u32::try_from(self.events.len()).unwrap_or(u32::MAX),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use haydn_core::detect::Observation;

    const FORMAT_1_STORE: &str = include_str!("../../../tests/fixtures/store-format-1.sql");
    const RUN: &str = "9746617b-e80f-4c14-9cc5-5f646985707e";

    fn private(directory: &Path) -> PathBuf {
        let state = directory.join("state");
        DirBuilder::new().mode(0o700).create(&state).unwrap();
        state.join("runs.sqlite3")
    }

    /// A store written by the release before format 2.
    fn format_1(directory: &Path) -> Result<PathBuf> {
        let path = private(directory);
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        Connection::open(&path)?.execute_batch(FORMAT_1_STORE)?;
        Ok(path)
    }

    fn history(path: &Path) -> Result<History> {
        History::read(&open(path, Mode::Read)?)
    }

    #[test]
    fn run_event_and_request_share_the_commit_boundary() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = SqliteRunStore::new(directory.path().join("state/runs.sqlite3"));
        for commit in [false, true] {
            let tx = store.begin()?;
            tx.save_run("run", 1, "opened", "state")?;
            tx.save_request("request", "payload", "result")?;
            if commit {
                tx.commit()?;
            } else {
                drop(tx);
            }
            let records = store.read()?;
            assert_eq!(
                records.run_state("run")?.as_deref(),
                commit.then_some("state")
            );
            assert_eq!(records.request("request")?.is_some(), commit);
            assert_eq!(history(store.path())?.events.len(), usize::from(commit));
        }
        Ok(())
    }

    #[test]
    fn a_new_store_is_current_durable_and_in_wal() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = SqliteRunStore::new(directory.path().join("state/runs.sqlite3"));
        store.begin()?.commit()?;
        let status = status(store.path())?;
        assert_eq!(status.compatibility, Compatibility::Current);
        assert_eq!(status.format, Some(FORMAT));
        assert_eq!(status.journal_mode.as_deref(), Some("wal"));
        assert!(status.store_id.is_some_and(|id| id.len() == 32));
        let connection = open(store.path(), Mode::Write)?;
        let synchronous: i64 =
            connection.pragma_query_value(None, "synchronous", |row| row.get(0))?;
        assert_eq!(synchronous, 2);
        Ok(())
    }

    #[test]
    fn upgrade_carries_a_format_1_store_forward() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = format_1(directory.path())?;
        let store = SqliteRunStore::new(path.clone());
        let before = history(&path)?;
        let state = store.read()?.run_state(RUN)?;
        assert!(state.is_some());
        assert_eq!(
            status(&path)?.compatibility,
            Compatibility::UpgradeAvailable
        );
        let refused = store.begin().err().unwrap().to_string();
        assert!(refused.contains("store upgrade"), "{refused}");

        let upgraded = upgrade(&path)?;
        assert_eq!((upgraded.from_format, upgraded.to_format), (1, FORMAT));
        assert_eq!(upgraded.applied.len(), MIGRATIONS.len());
        assert_eq!(upgraded.records, before.position());
        assert_eq!(
            upgraded.records,
            Position {
                runs: 2,
                requests: 6,
                events: 6
            }
        );
        assert!(history(&path)? == before);
        assert_eq!(store.read()?.run_state(RUN)?, state);
        let status = status(&path)?;
        assert_eq!(status.compatibility, Compatibility::Current);
        assert_eq!(status.store_id.as_deref(), Some(upgraded.store_id.as_str()));
        assert_eq!(status.journal_mode.as_deref(), Some("wal"));
        assert_eq!(status.migrations, upgraded.applied);

        let again = upgrade(&path)?;
        assert!(again.applied.is_empty());
        assert_eq!(again.store_id, upgraded.store_id);
        let tx = store.begin()?;
        tx.save_run(RUN, 6, "opened", "next")?;
        tx.commit()?;
        assert_eq!(store.read()?.run_state(RUN)?.as_deref(), Some("next"));
        Ok(())
    }

    #[test]
    fn a_failed_migration_leaves_format_1_intact() -> Result<()> {
        fn drops_history(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
            format_2(tx)?;
            tx.execute("DELETE FROM events WHERE revision=1", [])?;
            Ok(())
        }
        fn fails(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
            format_2(tx)?;
            tx.execute_batch("SELECT * FROM missing")
        }
        let directory = tempfile::tempdir()?;
        let path = format_1(directory.path())?;
        let before = history(&path)?;
        for apply in [drops_history, fails] {
            let steps = [Step {
                from: 1,
                to: 2,
                apply,
            }];
            assert!(upgrade_with(&path, &steps).is_err());
            let status = status(&path)?;
            assert_eq!(status.format, Some(1));
            assert_eq!(status.store_id, None);
            assert!(status.migrations.is_empty());
            assert!(history(&path)? == before);
        }
        Ok(())
    }

    #[test]
    fn a_new_store_must_name_a_sqlite3_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let state = directory.path().join("state");
        let error = SqliteRunStore::new(state.join("haydn"))
            .begin()
            .err()
            .unwrap();
        assert!(error.to_string().contains("state/haydn/runs.sqlite3"));
        assert!(!state.exists());
        let error = transfer::identity(&state.join("haydn")).err().unwrap();
        assert!(error.to_string().contains(".sqlite3 file"));
        SqliteRunStore::new(state.join("haydn/runs.sqlite3")).begin()?;
        assert!(state.join("haydn/runs.sqlite3").is_file());
        Ok(())
    }

    #[test]
    fn newer_and_foreign_stores_are_refused_and_left_intact() -> Result<()> {
        for (app, format, compatibility) in [
            (APP_ID, FORMAT + 1, Compatibility::Newer),
            (0x1234, 1, Compatibility::Foreign),
        ] {
            let directory = tempfile::tempdir()?;
            let path = format_1(directory.path())?;
            let connection = Connection::open(&path)?;
            connection.pragma_update(None, "application_id", app)?;
            connection.pragma_update(None, "user_version", format)?;
            drop(connection);
            let bytes = fs::read(&path)?;
            let store = SqliteRunStore::new(path.clone());
            assert_eq!(status(&path)?.compatibility, compatibility);
            assert!(upgrade(&path).is_err());
            assert!(store.begin().is_err());
            assert!(store.read().is_err());
            assert!(backup(&path, &directory.path().join("state/copy")).is_err());
            assert_eq!(fs::read(&path)?, bytes);
        }
        Ok(())
    }

    #[test]
    fn an_archive_catalogues_artifacts_and_closes_the_run() -> Result<()> {
        use haydn_core::artifacts::{CleanupDisposition, CleanupPolicy, Role};
        let directory = tempfile::tempdir()?;
        let store = SqliteRunStore::new(directory.path().join("state/runs.sqlite3"));
        let digest = format!("sha256:{}", "a".repeat(64));
        let record = ArtifactRecord {
            digest: digest.clone(),
            size: 2,
            media_type: "application/json".into(),
            producer: "haydn".into(),
            published_ms: 7,
        };
        let cleanup = CleanupRecord {
            run_id: "run".into(),
            attempt_id: "attempt".into(),
            resource: "execution".into(),
            runtime: "docker:socket".into(),
            owner: "owner".into(),
            policy: CleanupPolicy::RemoveOwned,
            disposition: CleanupDisposition::Removed,
            preserved: vec!["replacement".into()],
            snapshot: Some("/tmp/snapshot".into()),
            settled_ms: 8,
        };
        let tx = store.begin()?;
        tx.save_run("run", 1, "opened", "state")?;
        for (role, attempt_id) in [(Role::RunRecord, None), (Role::Stdout, Some("attempt"))] {
            tx.save_artifact(
                &record,
                &ArtifactReference {
                    run_id: "run".into(),
                    role,
                    attempt_id: attempt_id.map(Into::into),
                    preview_id: None,
                    digest: digest.clone(),
                },
            )?;
        }
        tx.save_cleanup(&cleanup)?;
        tx.save_archive(&ArchiveRecord {
            run_id: "run".into(),
            revision: 1,
            archived_ms: 9,
        })?;
        tx.commit()?;

        let records = store.read()?;
        assert_eq!(records.artifact(&digest)?, Some(record));
        let references = records.artifact_references(&digest)?;
        assert_eq!(references.len(), 2);
        assert_eq!(references[1].attempt_id.as_deref(), Some("attempt"));
        assert_eq!(records.cleanups("run")?, [cleanup]);
        assert_eq!(
            records.archive("run")?.map(|archive| archive.revision),
            Some(1)
        );
        drop(records);
        let refused = store.begin()?.save_run("run", 2, "late", "next");
        assert!(refused.unwrap_err().to_string().contains("read-only"));
        Ok(())
    }

    #[test]
    fn one_attempt_keeps_several_failing_inputs() -> Result<()> {
        use haydn_core::artifacts::Role;
        let directory = tempfile::tempdir()?;
        let store = SqliteRunStore::new(directory.path().join("state/runs.sqlite3"));
        let tx = store.begin()?;
        tx.save_run("run", 1, "opened", "state")?;
        for digest in ["a", "b", "a"].map(|hex| format!("sha256:{}", hex.repeat(64))) {
            let record = ArtifactRecord {
                digest: digest.clone(),
                size: 1,
                media_type: "application/octet-stream".into(),
                producer: "fuzzer".into(),
                published_ms: 7,
            };
            let reference = ArtifactReference {
                run_id: "run".into(),
                role: Role::FailingInput,
                attempt_id: Some("attempt".into()),
                preview_id: None,
                digest,
            };
            tx.save_artifact(&record, &reference)?;
        }
        tx.commit()?;
        let records = store.read()?;
        let [reference] = records
            .artifact_references(&format!("sha256:{}", "b".repeat(64)))?
            .try_into()
            .map_err(|_| "expected one reference")?;
        assert_eq!(reference.role, Role::FailingInput);
        assert_eq!(
            records
                .artifact_references(&format!("sha256:{}", "a".repeat(64)))?
                .len(),
            1
        );
        Ok(())
    }

    #[test]
    fn format_10_keeps_each_preview_and_the_earlier_reference() -> Result<()> {
        use haydn_core::artifacts::Role;
        let directory = tempfile::tempdir()?;
        let path = format_1(directory.path())?;
        upgrade_with(&path, &MIGRATIONS[..8])?;
        let digest = |byte: &str| format!("sha256:{}", byte.repeat(64));
        open(&path, Mode::Write)?.execute_batch(&format!(
            "INSERT INTO artifacts VALUES ('{0}', 1, 'text/x-diff', 'haydn', 1);
             INSERT INTO artifact_references(run_id, role, digest) VALUES ('{RUN}', 'patch', '{0}');",
            digest("a")
        ))?;
        let store = SqliteRunStore::new(path.clone());
        let earlier = store.read()?.artifact_references(&digest("a"))?;
        assert_eq!(earlier[0].preview_id, None);

        assert_eq!(upgrade(&path)?.to_format, FORMAT);
        assert_eq!(store.read()?.artifact_references(&digest("a"))?, earlier);
        let tx = store.begin()?;
        for (byte, preview) in [("c", "second"), ("b", "first"), ("c", "second")] {
            let record = ArtifactRecord {
                digest: digest(byte),
                size: 1,
                media_type: "text/x-diff".into(),
                producer: "haydn".into(),
                published_ms: 2,
            };
            let reference = ArtifactReference {
                run_id: RUN.into(),
                role: Role::Patch,
                attempt_id: None,
                preview_id: Some(preview.into()),
                digest: digest(byte),
            };
            tx.save_artifact(&record, &reference)?;
        }
        tx.commit()?;
        let previews: Vec<_> = store
            .read()?
            .previews(RUN)?
            .into_iter()
            .map(|reference| (reference.preview_id, reference.digest))
            .collect();
        assert_eq!(
            previews,
            [
                (None, digest("a")),
                (Some("second".into()), digest("c")),
                (Some("first".into()), digest("b")),
            ]
        );
        Ok(())
    }

    #[test]
    fn format_11_records_obligations_expirations_and_retired_requests() -> Result<()> {
        use haydn_core::artifacts::{CleanupObligation, CleanupPolicy, Role};
        let directory = tempfile::tempdir()?;
        let path = format_1(directory.path())?;
        upgrade_with(&path, &MIGRATIONS[..9])?;
        let digest = format!("sha256:{}", "a".repeat(64));
        open(&path, Mode::Write)?.execute_batch(&format!(
            "INSERT INTO cleanups VALUES ('{RUN}', 'attempt', 'execution', 'docker', 'owner',
                 'remove_owned', 'absent', '[]', 1);"
        ))?;
        let store = SqliteRunStore::new(path.clone());
        let records = store.read()?;
        assert_eq!(records.cleanups(RUN)?[0].snapshot, None);
        assert!(records.obligations(RUN)?.is_empty());
        assert_eq!(records.expiration(&digest)?, None);
        assert_eq!(records.retired("request")?, None);
        drop(records);

        assert_eq!(upgrade(&path)?.to_format, FORMAT);
        let mut obligation = CleanupObligation {
            run_id: RUN.into(),
            attempt_id: "next".into(),
            runtime: "docker".into(),
            owner: "owner".into(),
            policy: CleanupPolicy::RemoveOwned,
            resource: None,
            snapshot: None,
            recorded_ms: 2,
        };
        let record = ArtifactRecord {
            digest: digest.clone(),
            size: 1,
            media_type: "text/plain".into(),
            producer: "haydn".into(),
            published_ms: 2,
        };
        let reference = ArtifactReference {
            run_id: RUN.into(),
            role: Role::Stdout,
            attempt_id: Some("next".into()),
            preview_id: None,
            digest: digest.clone(),
        };
        let expiration = Expiration {
            digest: digest.clone(),
            expired_ms: 5,
            retention_ms: 3,
        };
        let tx = store.begin()?;
        tx.save_obligation(&obligation)?;
        obligation.resource = Some("execution".into());
        obligation.snapshot = Some("/tmp/snapshot".into());
        tx.save_obligation(&obligation)?;
        tx.save_artifact(&record, &reference)?;
        tx.save_expiration(&expiration)?;
        tx.save_request("request", "{}", "{}")?;
        tx.retire_request(&RetiredRequest {
            request_id: "request".into(),
            run_id: RUN.into(),
            retired_ms: 5,
        })?;
        tx.commit()?;
        let records = store.read()?;
        assert_eq!(records.obligations(RUN)?, [obligation]);
        assert_eq!(records.artifacts()?, std::slice::from_ref(&record));
        assert_eq!(records.expiration(&digest)?, Some(expiration));
        assert_eq!(records.request("request")?, None);
        assert!(records.requests()?.iter().all(|(id, _, _)| id != "request"));
        assert_eq!(
            records
                .retired("request")?
                .map(|retired| retired.retired_ms),
            Some(5)
        );
        drop(records);
        let tx = store.begin()?;
        tx.save_artifact(&record, &reference)?;
        tx.commit()?;
        assert_eq!(store.read()?.expiration(&digest)?, None);
        Ok(())
    }

    #[test]
    fn maintenance_fences_state_changes_while_its_owner_lives() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = SqliteRunStore::new(directory.path().join("state/runs.sqlite3"));
        store.begin()?.commit()?;
        open(store.path(), Mode::Write)?
            .execute("INSERT INTO maintenance VALUES (1, 'backup', 'owner')", [])?;
        let owner = maintenance_lock(store.path())?;
        let refused = store.begin().err().unwrap().to_string();
        assert!(refused.contains("under maintenance"), "{refused}");
        assert!(status(store.path())?.maintenance.unwrap().active);
        drop(owner);
        let stale = status(store.path())?.maintenance.unwrap();
        assert!(!stale.active);
        store.begin()?.commit()?;
        upgrade(store.path())?;
        assert_eq!(status(store.path())?.maintenance, None);
        Ok(())
    }

    fn record(
        session: &str,
        key: &str,
        run: Option<&str>,
        observation: Observation,
    ) -> SessionRecord {
        SessionRecord {
            key: key.to_owned(),
            session: session.to_owned(),
            run_id: run.map(str::to_owned),
            event: Event {
                observation,
                repo: Some("/r".to_owned()),
                tree: Some("tree".to_owned()),
                at_ms: 10,
            },
        }
    }

    #[test]
    fn a_run_reads_the_records_of_every_session_filed_under_it() -> Result<()> {
        use haydn_core::detect::Observation::Agent;
        let directory = tempfile::tempdir()?;
        let store = SqliteRunStore::new(directory.path().join("state/runs.sqlite3"));
        let agent = || Agent {
            subagent_type: Some("haydn-adversary".to_owned()),
            model: None,
            call: None,
        };
        let tx = store.begin()?;
        tx.save_session_event(&record("s1", "a1", Some("run"), agent()))?;
        tx.save_session_event(&record("s2", "a2", Some("run"), agent()))?;
        tx.save_session_event(&record("s1", "a3", Some("other"), agent()))?;
        tx.save_session_event(&record("s1", "a4", None, agent()))?;
        tx.commit()?;
        let keys: Vec<String> = store
            .read()?
            .run_events("run")?
            .into_iter()
            .map(|found| format!("{}:{}", found.session, found.key))
            .collect();
        assert_eq!(keys, ["s1:a1", "s2:a2"]);
        assert!(store.read()?.run_events("missing")?.is_empty());
        Ok(())
    }

    #[test]
    fn session_events_record_once_per_key_and_read_back_in_order() -> Result<()> {
        use haydn_core::detect::Observation::{Edit, Report, Skill};
        let directory = tempfile::tempdir()?;
        let store = SqliteRunStore::new(directory.path().join("state/runs.sqlite3"));
        let edit = Edit {
            paths: vec!["a.rs".to_owned()],
            attempts: None,
            agent: None,
        };
        let tx = store.begin()?;
        assert!(tx.save_session_event(&record("s1", "t1", None, edit.clone()))?);
        assert!(!tx.save_session_event(&record("s1", "t1", None, edit.clone()))?);
        assert!(tx.save_session_event(&record("s2", "t1", None, edit.clone()))?);
        assert!(tx.save_session_event(&record(
            "s1",
            "t2",
            Some("run"),
            Skill {
                name: "haydn:build".to_owned()
            }
        ))?);
        assert!(tx.save_session_event(&record("", "r1", Some("run"), Report))?);
        tx.commit()?;
        let records = store.read()?;
        let kinds = |session, run| -> Result<Vec<String>> {
            Ok(records
                .session_events(session, run, None)?
                .iter()
                .map(|found| format!("{}:{}", found.session, found.key))
                .collect())
        };
        assert_eq!(kinds(Some("s1"), None)?, ["s1:t1", "s1:t2"]);
        assert_eq!(kinds(Some("s1"), Some("run"))?, ["s1:t1", "s1:t2", ":r1"]);
        assert_eq!(kinds(Some("s3"), Some("run"))?, [":r1"]);
        assert!(kinds(Some("s3"), None)?.is_empty());
        // Without a session, a run's records are those of every session bound to it.
        assert_eq!(kinds(None, Some("run"))?, ["s1:t2", ":r1"]);
        // Unbound records of a checkout that belong to no session.
        let tx = store.begin()?;
        tx.save_session_event(&record("", "a1", None, Report))?;
        tx.commit()?;
        let found = store.read()?.session_events(Some("s3"), None, Some("/r"))?;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].event.tree.as_deref(), Some("tree"));
        // Pruning forgets old unbound records and keeps a run's.
        let tx = store.begin()?;
        tx.prune_session_events(11)?;
        tx.commit()?;
        assert_eq!(kinds(Some("s1"), Some("run"))?, ["s1:t2", ":r1"]);
        Ok(())
    }

    #[test]
    fn a_store_before_format_13_upgrades_with_an_empty_event_record() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = format_1(directory.path())?;
        assert!(
            SqliteRunStore::new(path.clone())
                .read()?
                .session_events(Some("s"), None, None)?
                .is_empty()
        );
        upgrade(&path)?;
        let tx = SqliteRunStore::new(path.clone()).begin()?;
        let edit = haydn_core::detect::Observation::Stop;
        assert!(tx.save_session_event(&record("s", "k", None, edit))?);
        tx.commit()?;
        Ok(())
    }

    #[test]
    fn chat_approvals_round_trip_and_only_closed_ones_are_pruned() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = SqliteRunStore::new(directory.path().join("state/runs.sqlite3"));
        let request = |id: &str, state, at| ChatApproval {
            id: id.into(),
            digest: "d".into(),
            word: "revise".into(),
            summary: "Do it.".into(),
            checkout: "/r".into(),
            tree: "t".into(),
            run_id: Some("run".into()),
            requested_ms: at,
            state,
            decided_ms: (state != ChatState::Pending).then_some(at + 1),
            used_ms: (state == ChatState::Used).then_some(at + 2),
            channel: (state != ChatState::Pending).then(|| "question".to_owned()),
        };
        let tx = store.begin()?;
        let all = [
            request("ap-1", ChatState::Used, 10),
            request("ap-2", ChatState::Pending, 11),
            request("ap-3", ChatState::Closed, 12),
            request("ap-4", ChatState::Approved, 13),
        ];
        for each in &all {
            tx.save_chat_approval(each)?;
        }
        let mut again = all[1].clone();
        again.state = ChatState::Refused;
        tx.save_chat_approval(&again)?;
        tx.commit()?;
        let held = store.read()?.chat_approvals()?;
        assert_eq!(held.len(), 4);
        assert_eq!(held[1], again);
        assert_eq!(held[0], all[0]);
        let tx = store.begin()?;
        tx.prune_chat_approvals(100)?;
        tx.commit()?;
        let kept: Vec<_> = store
            .read()?
            .chat_approvals()?
            .into_iter()
            .map(|a| a.id)
            .collect();
        assert_eq!(kept, ["ap-2", "ap-4"]);
        Ok(())
    }

    #[test]
    fn a_store_before_format_14_upgrades_with_no_approvals() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = format_1(directory.path())?;
        assert!(
            SqliteRunStore::new(path.clone())
                .read()?
                .chat_approvals()?
                .is_empty()
        );
        upgrade(&path)?;
        let tx = SqliteRunStore::new(path.clone()).begin()?;
        assert!(tx.chat_approvals()?.is_empty());
        tx.commit()?;
        Ok(())
    }

    #[test]
    fn a_format_14_store_upgrades_to_15_and_keeps_its_approvals_table() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = format_1(directory.path())?;
        let steps = &MIGRATIONS[..MIGRATIONS.len() - 1];
        let held = upgrade_with(&path, steps)?;
        assert_eq!(held.to_format, 14);
        assert_eq!(status(&path)?.format, Some(14));
        let upgraded = upgrade(&path)?;
        assert_eq!((upgraded.from_format, upgraded.to_format), (14, 15));
        assert_eq!(status(&path)?.format, Some(FORMAT));
        let tx = SqliteRunStore::new(path.clone()).begin()?;
        assert!(tx.chat_approvals()?.is_empty());
        tx.commit()?;
        Ok(())
    }

    #[test]
    fn a_backup_is_an_inspection_only_snapshot() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = format_1(directory.path())?;
        let old = backup(&path, &directory.path().join("state/format-1.sqlite3"))?;
        assert_eq!(old.snapshot.source_format, 1);
        assert_eq!(old.snapshot.source_store, None);
        let upgraded = upgrade(&path)?;
        let destination = directory.path().join("backups/runs.sqlite3");
        let taken = backup(&path, &destination)?;
        assert_eq!(taken.snapshot.source_store, Some(upgraded.store_id));
        assert_eq!(taken.snapshot.position, upgraded.records);
        assert_eq!(
            fs::metadata(&destination)?.permissions().mode() & 0o777,
            0o600
        );
        assert!(backup(&path, &destination).is_err());
        assert_eq!(status(&path)?.maintenance, None);
        let left: Vec<_> = fs::read_dir(directory.path().join("backups"))?.collect();
        assert_eq!(left.len(), 1);

        for (copy, format) in [
            (destination, FORMAT),
            (directory.path().join("state/format-1.sqlite3"), 1),
        ] {
            let restored = SqliteRunStore::new(copy.clone());
            assert!(history(&copy)? == history(&path)?);
            assert!(restored.read()?.run_state(RUN)?.is_some());
            let refused = restored.begin().err().unwrap().to_string();
            assert!(refused.contains("inspection-only"), "{refused}");
            assert!(upgrade(&copy).is_err());
            let status = status(&copy)?;
            assert_eq!(status.compatibility, Compatibility::Snapshot);
            assert_eq!(status.format, Some(format));
            assert_eq!(status.maintenance, None);
            assert_eq!(status.snapshot.unwrap().position, upgraded.records);
        }
        Ok(())
    }
}
