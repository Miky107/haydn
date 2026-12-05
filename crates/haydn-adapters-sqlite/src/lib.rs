//! The SQLite run store: the only crate that links rusqlite.

use haydn_adapters_system::pathfs;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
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
pub const FORMAT: u32 = 20;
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
    Step {
        from: 15,
        to: 16,
        apply: format_16,
    },
    Step {
        from: 16,
        to: 17,
        apply: format_17,
    },
    Step {
        from: 17,
        to: 18,
        apply: format_18,
    },
    Step {
        from: 18,
        to: 19,
        apply: format_19,
    },
    Step {
        from: 19,
        to: 20,
        apply: format_20,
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

/// The flaky-case ledger (ADR 0092): per verifier and case name, how often a
/// case failed and then passed on a rerun, kept in Haydn's home beside the
/// run store. It is no run's state and no run exports it.
fn format_16(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE case_ledger(verifier TEXT NOT NULL, case_name TEXT NOT NULL,
             flaky INTEGER NOT NULL, first_ms INTEGER NOT NULL, last_ms INTEGER NOT NULL,
             PRIMARY KEY(verifier, case_name));",
    )
}

/// Leases on fired graph nodes and integration slots live in the run state, and the owner's
/// renewals are `heartbeat` session events (ADR 0097). Their tables are unchanged, but an older
/// release would drop a lease when it next records the run, and would read a heartbeat as an
/// unknown record, so the format marks stores that may hold them.
fn format_17(_: &rusqlite::Transaction) -> rusqlite::Result<()> {
    Ok(())
}

/// Mutation results and survivor resolutions are project records in the event
/// table, kept until resolved rather than pruned with other unbound records, and a
/// rejected attempt's git bundle is an artifact under the `bundle` role (ADR 0099).
/// An older release would prune the records and refuse the role, so the format marks
/// stores that may hold them.
fn format_18(_: &rusqlite::Transaction) -> rusqlite::Result<()> {
    Ok(())
}

/// Run graph nodes of the kinds `expand`, `migrate`, `contract` and `decision` live in the
/// run state, and a decision's answer and a migration's id with them (ADR 0100). Their tables
/// are unchanged, but an older release would fail to read a run holding a kind it does not
/// know, so the format marks stores that may hold them.
fn format_19(_: &rusqlite::Transaction) -> rusqlite::Result<()> {
    Ok(())
}

/// A cancelled run (ADR 0103) lives in the run state, and a session's note that its start
/// already told something is a new kind of session event. Their tables are unchanged, but an
/// older release would drop the cancellation when it next records the run, reopening it, and
/// would fail to read the new event kind, so the format marks stores that may hold them.
fn format_20(_: &rusqlite::Transaction) -> rusqlite::Result<()> {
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

/// What the ledger knows of one case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerEntry {
    pub verifier: String,
    pub case: String,
    /// How many times it failed and then passed on a rerun.
    pub flaky: u64,
    pub first_ms: u64,
    pub last_ms: u64,
}

impl SqliteRunStore {
    /// Record that `case` of `verifier` was flaky at `at_ms`.
    pub fn record_flaky(&self, verifier: &str, case: &str, at_ms: u64) -> Result<LedgerEntry> {
        let mut connection = open(&self.0, Mode::Create)?;
        initialize(&mut connection)?;
        connection.execute_batch("BEGIN IMMEDIATE")?;
        admit(&connection, &self.0)?;
        connection.execute(
            "INSERT INTO case_ledger(verifier, case_name, flaky, first_ms, last_ms)
             VALUES (?1, ?2, 1, ?3, ?3)
             ON CONFLICT(verifier, case_name)
             DO UPDATE SET flaky = flaky + 1, last_ms = excluded.last_ms",
            params![verifier, case, i64::try_from(at_ms)?],
        )?;
        let entry = ledger_entry(&connection, verifier, case)?;
        connection.execute_batch("COMMIT")?;
        entry.ok_or_else(|| "the ledger lost the entry it just wrote".into())
    }

    /// Every case the ledger holds, most often flaky first.
    pub fn ledger(&self) -> Result<Vec<LedgerEntry>> {
        if !self.0.exists() {
            return Ok(Vec::new());
        }
        let connection = open(&self.0, Mode::Read)?;
        let (app, format) = markers(&connection)?;
        if app != APP_ID || format != FORMAT {
            return Ok(Vec::new());
        }
        let mut statement = connection.prepare(
            "SELECT verifier, case_name, flaky, first_ms, last_ms FROM case_ledger
             ORDER BY flaky DESC, verifier, case_name",
        )?;
        let rows = statement.query_map([], ledger_row)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }
}

fn ledger_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<LedgerEntry> {
    let count = |index| row.get::<_, i64>(index).map(|value| value.max(0) as u64);
    Ok(LedgerEntry {
        verifier: row.get(0)?,
        case: row.get(1)?,
        flaky: count(2)?,
        first_ms: count(3)?,
        last_ms: count(4)?,
    })
}

fn ledger_entry(
    connection: &Connection,
    verifier: &str,
    case: &str,
) -> Result<Option<LedgerEntry>> {
    let mut statement = connection.prepare(
        "SELECT verifier, case_name, flaky, first_ms, last_ms FROM case_ledger
         WHERE verifier = ?1 AND case_name = ?2",
    )?;
    let mut rows = statement.query_map(params![verifier, case], ledger_row)?;
    Ok(rows.next().transpose()?)
}

impl RunStore for SqliteRunStore {
    fn exists(&self) -> bool {
        self.0.exists()
    }

    fn read(&self) -> Result<Box<dyn Records>> {
        let connection = open(&self.0, Mode::Read)?;
        let (app, format) = markers(&connection)?;
        if !matches!(app, APP_ID | SNAPSHOT_APP_ID) || !(1..=FORMAT).contains(&format) {
            return Err(refusal(&classify(&connection, app, format)?, format));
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
            let Some(observation) = decode(&detail) else {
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
            let Some(observation) = decode(&detail) else {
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

    fn repo_reads(&self, repo: &str) -> Result<Vec<SessionRecord>> {
        if !table(&self.0, "session_events")? {
            return Ok(Vec::new());
        }
        let mut statement = self.0.prepare_cached(
            "SELECT key, session, run_id, detail, tree, recorded_ms FROM session_events
             WHERE repo=?1 AND kind IN ('read', 'reads_reported') ORDER BY seq",
        )?;
        let rows = statement.query_map([repo], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?;
        let mut records = Vec::new();
        for row in rows {
            let (key, session, run_id, detail, tree, at) = row?;
            let Ok(observation) = serde_json::from_str(&detail) else {
                continue;
            };
            records.push(SessionRecord {
                key,
                session,
                run_id,
                event: Event {
                    observation,
                    repo: Some(repo.to_owned()),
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

fn transfers(connection: &Connection, run: &str) -> Result<Vec<TransferRecord>> {
    if !table(connection, "transfers")? {
        return Ok(Vec::new());
    }
    let mut statement = connection.prepare(
        "SELECT sequence, direction, peer_store, revision, digest FROM transfers
         WHERE run_id=?1 ORDER BY sequence",
    )?;
    let rows = statement
        .query_map([run], |row| {
            Ok((
                row.get::<_, u32>(0)?,
                row.get::<_, String>(1)?,
                row.get(2)?,
                row.get::<_, i64>(3)?,
                row.get(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(sequence, direction, peer_store, revision, digest)| {
            Ok(TransferRecord {
                sequence,
                direction: match direction.as_str() {
                    "out" => Direction::Out,
                    "in" => Direction::In,
                    _ => return Err(format!("unknown transfer direction {direction}").into()),
                },
                peer_store,
                revision: u64::try_from(revision)?,
                digest,
            })
        })
        .collect()
}

/// Refuse a state change for a run this store archived or handed to another store.
fn require_owned(connection: &Connection, run: &str) -> Result<()> {
    if let Some(archived) = archive::archive(connection, run)? {
        return Err(format!(
            "run {run} was archived at revision {}; it is read-only",
            archived.revision
        )
        .into());
    }
    if let Ownership::Transferred { store_id, revision } =
        Ownership::from_records(&transfers(connection, run)?)
    {
        return Err(format!(
            "run {run} was transferred to store {store_id} at revision {revision}; \
             continue it in that store"
        )
        .into());
    }
    Ok(())
}

/// The observation as the store keeps it: every string passes the redactor
/// (ADR 0101), so no record holds a secret whoever wrote it.
fn encode(observation: &haydn_core::detect::Observation) -> Result<String> {
    let mut value = serde_json::to_value(observation)?;
    haydn_core::redact::scrub_value(&mut value);
    Ok(value.to_string())
}

/// A stored observation, redacted again on the way out, so a record an
/// older release wrote with a secret is never served.
fn decode(detail: &str) -> Option<haydn_core::detect::Observation> {
    let mut value: serde_json::Value = serde_json::from_str(detail).ok()?;
    haydn_core::redact::scrub_value(&mut value);
    serde_json::from_value(value).ok()
}

impl Transaction for Session {
    fn save_run(&self, id: &str, revision: i64, event: &str, state: &str) -> Result<()> {
        let connection = &self.0;
        require_owned(connection, id)?;
        connection.execute(
            "INSERT INTO runs(id, state) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET state=excluded.state",
            params![id, state],
        )?;
        connection.execute(
            "INSERT INTO events(run_id, revision, kind, state) VALUES (?1, ?2, ?3, ?4)",
            params![id, revision, event, state],
        )?;
        Ok(())
    }

    fn save_request(&self, id: &str, payload: &str, result: &str) -> Result<()> {
        // A record that is not a coordinator request names no run to fence.
        if let Some(run) = haydn_core::coordinator::request_run_id(payload, result)
            .ok()
            .flatten()
        {
            require_owned(&self.0, &run)?;
        }
        self.0.execute(
            "INSERT INTO requests(id, payload, result) VALUES (?1, ?2, ?3)",
            params![id, payload, result],
        )?;
        Ok(())
    }

    fn save_artifact(&self, record: &ArtifactRecord, reference: &ArtifactReference) -> Result<()> {
        archive::save_artifact(&self.0, record, reference)
    }

    fn save_cleanup(&self, record: &CleanupRecord) -> Result<()> {
        archive::save_cleanup(&self.0, record)
    }

    fn save_obligation(&self, obligation: &CleanupObligation) -> Result<()> {
        require_owned(&self.0, &obligation.run_id)?;
        archive::save_obligation(&self.0, obligation)
    }

    fn save_expiration(&self, expiration: &Expiration) -> Result<()> {
        archive::save_expiration(&self.0, expiration)
    }

    fn retire_request(&self, retired: &RetiredRequest) -> Result<()> {
        archive::retire_request(&self.0, retired)
    }

    fn save_archive(&self, record: &ArchiveRecord) -> Result<()> {
        archive::save_archive(&self.0, record)
    }

    fn save_compaction(&self, run: &str, recorded_ms: u64) -> Result<()> {
        require_owned(&self.0, run)?;
        self.0.execute(
            "INSERT INTO host_events(run_id, kind, recorded_ms) VALUES (?1, 'compaction', ?2)",
            params![run, i64::try_from(recorded_ms)?],
        )?;
        Ok(())
    }

    fn save_session_event(&self, record: &SessionRecord) -> Result<bool> {
        let changed = self.0.execute(
            "INSERT OR IGNORE INTO session_events(session, key, run_id, repo, kind, detail, tree, recorded_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                record.session,
                // The key is made of the entry's words, so it is redacted too.
                haydn_core::redact::redact(&record.key).0,
                record.run_id,
                record.event.repo,
                record.event.observation.kind(),
                encode(&record.event.observation)?,
                record.event.tree,
                i64::try_from(record.event.at_ms)?,
            ],
        )?;
        Ok(changed > 0)
    }

    fn replace_session_event(&self, record: &SessionRecord) -> Result<()> {
        self.0.execute(
            "DELETE FROM session_events WHERE session=?1 AND key=?2",
            params![record.session, haydn_core::redact::redact(&record.key).0],
        )?;
        self.save_session_event(record)?;
        Ok(())
    }

    fn prune_session_events(&self, before_ms: u64) -> Result<()> {
        self.0.execute(
            "DELETE FROM session_events WHERE recorded_ms < ?1 AND run_id IS NULL
               AND kind NOT IN ('mutation', 'survivor_resolved')",
            [i64::try_from(before_ms)?],
        )?;
        Ok(())
    }

    fn save_chat_approval(&self, approval: &ChatApproval) -> Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO chat_approvals(id, digest, word, summary, checkout, tree, run_id,
                 requested_ms, state, decided_ms, used_ms, channel)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                approval.id,
                approval.digest,
                approval.word,
                haydn_core::redact::redact(&approval.summary).0,
                approval.checkout,
                approval.tree,
                approval.run_id,
                i64::try_from(approval.requested_ms)?,
                approval.state.as_str(),
                approval.decided_ms.map(i64::try_from).transpose()?,
                approval.used_ms.map(i64::try_from).transpose()?,
                approval.channel,
            ],
        )?;
        Ok(())
    }

    fn prune_chat_approvals(&self, before_ms: u64) -> Result<()> {
        self.0.execute(
            "DELETE FROM chat_approvals WHERE requested_ms < ?1 AND state IN ('used', 'closed')",
            [i64::try_from(before_ms)?],
        )?;
        Ok(())
    }

    fn commit(self: Box<Self>) -> Result<()> {
        self.0.execute_batch("COMMIT")?;
        Ok(())
    }
}

pub fn default_path() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or("HOME is unavailable")?;
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(home).join(".local/state"));
    if !state.is_absolute() {
        return Err("state directory must be absolute".into());
    }
    Ok(state.join("haydn").join("runs.sqlite3"))
}

/// Report how this release can use the store, without changing it.
pub fn status(path: &Path) -> Result<StoreStatus> {
    let mut status = StoreStatus {
        schema_version: VERSION,
        path: path.display().to_string(),
        compatibility: Compatibility::Missing,
        format: None,
        current_format: FORMAT,
        store_id: None,
        journal_mode: None,
        records: None,
        maintenance: None,
        snapshot: None,
        migrations: Vec::new(),
    };
    if !path.exists() {
        return Ok(status);
    }
    let connection = open(path, Mode::Read)?;
    let (app, format) = markers(&connection)?;
    status.compatibility = classify(&connection, app, format)?;
    if !matches!(app, APP_ID | SNAPSHOT_APP_ID) {
        return Ok(status);
    }
    status.format = Some(format);
    status.journal_mode =
        Some(connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?);
    if status.compatibility == Compatibility::Newer {
        return Ok(status);
    }
    status.records = Some(position(&connection)?);
    status.store_id = store_id(&connection)?;
    status.maintenance = maintenance(&connection, path)?;
    status.snapshot = snapshot(&connection)?;
    if table(&connection, "migrations")? {
        let mut statement = connection.prepare(
            "SELECT from_format, to_format, release FROM migrations ORDER BY from_format",
        )?;
        status.migrations = statement
            .query_map([], |row| {
                Ok(Migration {
                    from_format: row.get(0)?,
                    to_format: row.get(1)?,
                    release: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
    }
    Ok(status)
}

/// Migrate the store to this release's format in one transaction.
pub fn upgrade(path: &Path) -> Result<StoreUpgrade> {
    upgrade_with(path, MIGRATIONS)
}

fn upgrade_with(path: &Path, steps: &[Step]) -> Result<StoreUpgrade> {
    let target = steps.last().map_or(1, |step| step.to);
    let mut connection = open(path, Mode::Write)?;
    // Holding the maintenance lock makes any recorded intent stale.
    let _owner = maintenance_lock(path)?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (app, from) = markers(&tx)?;
    if app != APP_ID || !(1..=target).contains(&from) {
        return Err(refusal(&classify(&tx, app, from)?, from));
    }
    let before = History::read(&tx)?;
    let mut applied = Vec::new();
    let mut format = from;
    while format < target {
        let step = steps
            .iter()
            .find(|step| step.from == format)
            .ok_or_else(|| format!("no supported upgrade from store format {format}"))?;
        (step.apply)(&tx)?;
        tx.execute(
            "INSERT INTO migrations(from_format, to_format, release) VALUES (?1, ?2, ?3)",
            params![step.from, step.to, RELEASE],
        )?;
        applied.push(Migration {
            from_format: step.from,
            to_format: step.to,
            release: RELEASE.into(),
        });
        format = step.to;
    }
    if History::read(&tx)? != before {
        return Err("upgrade would change recorded runs, requests, or events".into());
    }
    let store_id = store_id(&tx)?.ok_or("upgraded store has no identity")?;
    tx.execute("DELETE FROM maintenance", [])?;
    tx.pragma_update(None, "user_version", format)?;
    tx.commit()?;
    wal(&connection)?;
    Ok(StoreUpgrade {
        schema_version: VERSION,
        path: path.display().to_string(),
        store_id,
        from_format: from,
        to_format: format,
        applied,
        records: before.position(),
    })
}

/// Copy the store into an inspection-only snapshot at a new path.
///
/// State changes are fenced while the copy is taken, so it reflects one
/// committed position.
pub fn backup(source: &Path, destination: &Path) -> Result<StoreBackup> {
    let parent = destination
        .parent()
        .ok_or("backup path requires a containing directory")?;
    private_directory(parent, true)?;
    if pathfs::symlink_metadata(destination).is_ok() {
        return Err("backup path already exists".into());
    }
    let mut connection = open(source, Mode::Write)?;
    let _owner = maintenance_lock(source)?;
    let (app, format) = markers(&connection)?;
    if app != APP_ID || !(1..=FORMAT).contains(&format) {
        return Err(refusal(&classify(&connection, app, format)?, format));
    }
    let copy = tempfile::Builder::new()
        .prefix(".haydn-backup")
        .tempfile_in(parent)?;
    let target = copy.path().to_str().ok_or("backup path must be UTF-8")?;
    if format == FORMAT {
        let owner = uuid::Uuid::new_v4().to_string();
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR REPLACE INTO maintenance(singleton, operation, owner) VALUES (1, 'backup', ?1)",
            [&owner],
        )?;
        tx.commit()?;
        let copied = connection.execute("VACUUM INTO ?1", [target]);
        connection.execute("DELETE FROM maintenance WHERE owner=?1", [&owner])?;
        copied?;
    } else {
        // A format 1 store has no maintenance intent; hold its writer lock.
        let mut fence = open(source, Mode::Write)?;
        let held = fence.transaction_with_behavior(TransactionBehavior::Immediate)?;
        connection.execute("VACUUM INTO ?1", [target])?;
        drop(held);
    }
    let snapshot = seal(copy.path(), source)?;
    copy.persist_noclobber(destination)
        .map_err(|error| error.error)?;
    pathfs::open(parent)?.sync_all()?;
    Ok(StoreBackup {
        schema_version: VERSION,
        backup: destination.display().to_string(),
        snapshot,
    })
}

/// Mark a fresh copy inspection-only and record where it came from.
fn seal(path: &Path, source: &Path) -> Result<Snapshot> {
    let mut connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (_, format) = markers(&tx)?;
    let snapshot = Snapshot {
        source: source.display().to_string(),
        source_store: store_id(&tx)?,
        source_format: format,
        position: position(&tx)?,
        release: RELEASE.into(),
    };
    if table(&tx, "maintenance")? {
        tx.execute("DELETE FROM maintenance", [])?;
    }
    tx.execute_batch(
        "CREATE TABLE snapshot(singleton INTEGER PRIMARY KEY CHECK(singleton=1),
             source TEXT NOT NULL, source_store TEXT, source_format INTEGER NOT NULL,
             release TEXT NOT NULL, runs INTEGER NOT NULL, requests INTEGER NOT NULL,
             events INTEGER NOT NULL);",
    )?;
    tx.execute(
        "INSERT INTO snapshot VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            snapshot.source,
            snapshot.source_store,
            snapshot.source_format,
            snapshot.release,
            snapshot.position.runs,
            snapshot.position.requests,
            snapshot.position.events
        ],
    )?;
    tx.pragma_update(None, "application_id", SNAPSHOT_APP_ID)?;
    tx.commit()?;
    connection.pragma_update_and_check(None, "journal_mode", "DELETE", |row| {
        row.get::<_, String>(0)
    })?;
    Ok(snapshot)
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Read,
    Write,
    Create,
}

fn open(path: &Path, mode: Mode) -> Result<Connection> {
    let parent = path
        .parent()
        .ok_or("store path requires a containing directory")?;
    // A directory-like path such as ~/.local/state/haydn would otherwise
    // become a database file and shadow the default store's directory.
    if mode == Mode::Create
        && !path.exists()
        && path
            .extension()
            .is_none_or(|extension| extension != "sqlite3")
    {
        return Err(format!(
            "a new run store must be a .sqlite3 file, for example {}",
            path.join("runs.sqlite3").display()
        )
        .into());
    }
    private_directory(parent, mode == Mode::Create)?;
    if mode == Mode::Create && !path.exists() {
        match pathfs::open_with(
            OpenOptions::new().create_new(true).write(true).mode(0o600),
            path,
        ) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    let metadata = pathfs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err("store requires a private regular file".into());
    }
    let flags = if mode == Mode::Read {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let connection = Connection::open_with_flags(path, flags)?;
    connection.busy_timeout(Duration::from_secs(5))?;
    if mode != Mode::Read {
        connection.pragma_update(None, "synchronous", "FULL")?;
    }
    Ok(connection)
}

fn private_directory(path: &Path, create: bool) -> Result<()> {
    if create && !path.exists() {
        pathfs::create_private_dir(path, true)?;
    }
    if !pathfs::symlink_metadata(path)?.is_dir()
        || pathfs::metadata(path)?.permissions().mode() & 0o077 != 0
    {
        return Err("store requires a private containing directory".into());
    }
    Ok(())
}

/// Create an empty store in the current format, or move a current one to WAL.
fn initialize(connection: &mut Connection) -> Result<()> {
    let (app, format) = markers(connection)?;
    if app == APP_ID && format == FORMAT {
        return wal(connection);
    }
    if app != 0 || format != 0 {
        return Ok(());
    }
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (app, format) = markers(&tx)?;
    if app != 0 || format != 0 || tables(&tx)? != 0 {
        return Ok(());
    }
    tx.execute_batch(FORMAT_1)?;
    for step in MIGRATIONS {
        (step.apply)(&tx)?;
    }
    tx.pragma_update(None, "application_id", APP_ID)?;
    tx.pragma_update(None, "user_version", FORMAT)?;
    tx.commit()?;
    wal(connection)
}

fn wal(connection: &Connection) -> Result<()> {
    let mode: String = connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    if mode != "wal" {
        connection
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))?;
    }
    Ok(())
}

/// Check, inside the writer transaction, that this release may change the
/// store now.
fn admit(connection: &Connection, path: &Path) -> Result<()> {
    let (app, format) = markers(connection)?;
    if app != APP_ID || format != FORMAT {
        return Err(refusal(&classify(connection, app, format)?, format));
    }
    if maintenance(connection, path)?.is_some_and(|intent| intent.active) {
        return Err("run store is under maintenance; state-changing work stays pending".into());
    }
    Ok(())
}

fn refusal(compatibility: &Compatibility, format: u32) -> Box<dyn std::error::Error> {
    match compatibility {
        // Typed, so a hook can tell the agent that nothing is enforced.
        Compatibility::Newer => Box::new(haydn_core::store::StoreNewer {
            format,
            supported: FORMAT,
        }),
        Compatibility::UpgradeAvailable => {
            format!("run store format {format} needs `haydn store upgrade` before it accepts work")
                .into()
        }
        Compatibility::Snapshot => {
            "run store is an inspection-only snapshot; it cannot admit or launch work".into()
        }
        Compatibility::Missing => "no run store exists at this path".into(),
        Compatibility::Foreign | Compatibility::Current => {
            "existing file is not a supported Haydn run store".into()
        }
    }
}

fn classify(connection: &Connection, app: i32, format: u32) -> Result<Compatibility> {
    Ok(match app {
        SNAPSHOT_APP_ID => Compatibility::Snapshot,
        APP_ID if format == FORMAT => Compatibility::Current,
        APP_ID if format > FORMAT => Compatibility::Newer,
        APP_ID if format >= 1 => Compatibility::UpgradeAvailable,
        0 if format == 0 && tables(connection)? == 0 => Compatibility::Missing,
        _ => Compatibility::Foreign,
    })
}

fn markers(connection: &Connection) -> Result<(i32, u32)> {
    let app = connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let format: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    Ok((app, u32::try_from(format).unwrap_or(u32::MAX)))
}

fn tables(connection: &Connection) -> Result<i64> {
    Ok(connection.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?)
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
    let file = pathfs::open_with(
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600),
        lock_path(path),
    )?;
    file.lock()?;
    Ok(file)
}

/// Whether a live maintenance owner holds the lock.
fn maintenance_held(path: &Path) -> Result<bool> {
    let file = match pathfs::open(lock_path(path)) {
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
    use std::fs::DirBuilder;
    use std::os::unix::fs::DirBuilderExt;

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
    fn the_flaky_ledger_counts_by_verifier_and_case() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = SqliteRunStore::new(directory.path().join("state/runs.sqlite3"));
        assert!(store.ledger()?.is_empty());
        store.record_flaky("unit", "parses", 10)?;
        store.record_flaky("unit", "parses", 20)?;
        let other = store.record_flaky("lint", "parses", 30)?;
        assert_eq!((other.flaky, other.first_ms), (1, 30));
        let found = store.ledger()?;
        assert_eq!(found[0].verifier, "unit");
        assert_eq!(
            (found[0].flaky, found[0].first_ms, found[0].last_ms),
            (2, 10, 20)
        );
        assert_eq!(found.len(), 2);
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
            packet_hashes: Vec::new(),
            prompt_reported: false,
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
    fn reads_of_agent_text_are_read_back_by_checkout_and_a_newer_kind_is_skipped() -> Result<()> {
        use haydn_core::detect::Observation::{Read, ReadsReported};
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("state/runs.sqlite3");
        let store = SqliteRunStore::new(path.clone());
        let read = |path: &str| Read {
            path: path.to_owned(),
        };
        let tx = store.begin()?;
        tx.save_session_event(&record("s1", "r1", Some("run"), read("RULES.md")))?;
        tx.save_session_event(&record("s2", "r2", None, read("RULES.md")))?;
        tx.save_session_event(&record("s1", "m", None, ReadsReported))?;
        let mut elsewhere = record("s3", "r3", None, read("other.md"));
        elsewhere.event.repo = Some("/else".to_owned());
        tx.save_session_event(&elsewhere)?;
        // A record of a kind a newer release writes is skipped, not an error.
        tx.save_session_event(&record("s1", "n", None, read("x")))?;
        tx.commit()?;
        rusqlite::Connection::open(&path)?.execute(
            "UPDATE session_events SET detail='{\"kind\":\"from_the_future\"}' WHERE key='n'",
            [],
        )?;
        let kinds: Vec<String> = store
            .read()?
            .repo_reads("/r")?
            .into_iter()
            .map(|found| format!("{}:{}", found.session, found.event.observation.kind()))
            .collect();
        assert_eq!(kinds, ["s1:read", "s2:read", "s1:reads_reported"]);
        Ok(())
    }

    #[test]
    fn a_secret_in_a_session_event_is_never_stored_or_served() -> Result<()> {
        use haydn_core::detect::{EntryKind, Observation};
        let token = format!("{}{}", "ghp_", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6");
        let directory = tempfile::tempdir()?;
        let store = SqliteRunStore::new(directory.path().join("state/runs.sqlite3"));
        let tx = store.begin()?;
        let journal = Observation::Journal {
            entry: EntryKind::Decision,
            text: format!("chose x with {token}"),
            because: Some(format!("token {token}")),
            instead: None,
            attached: Default::default(),
            tag: None,
            hypothesis: None,
            source: Some(format!("log {token}")),
        };
        tx.save_session_event(&record("s", "j", Some("run"), journal))?;
        tx.save_session_event(&record(
            "s",
            "u",
            Some("run"),
            Observation::UserTurn {
                text: format!("use {token}"),
            },
        ))?;
        tx.save_session_event(&record(
            "s",
            "r",
            Some("run"),
            Observation::Ruling {
                text: token.clone(),
                source: haydn_core::detect::RulingSource::Marked,
                asked: Some(token.clone()),
                tag: None,
            },
        ))?;
        tx.commit()?;
        let connection = rusqlite::Connection::open(store.path())?;
        let mut statement = connection.prepare("SELECT detail FROM session_events")?;
        let stored: Vec<String> = statement
            .query_map([], |row| row.get(0))?
            .collect::<std::result::Result<_, rusqlite::Error>>()?;
        assert_eq!(stored.len(), 3);
        assert!(stored.iter().all(|detail| !detail.contains(&token)));
        let served = store.read()?.run_events("run")?;
        assert_eq!(served.len(), 3);
        assert!(format!("{served:?}").contains("[redacted:github_token]"));
        assert!(!format!("{served:?}").contains(&token));
        // A record an older release stored with a secret is redacted on the way out.
        connection.execute(
            "UPDATE session_events SET detail=?1 WHERE key='u'",
            [format!(r#"{{"kind":"user_turn","text":"{token}"}}"#)],
        )?;
        assert!(!format!("{:?}", store.read()?.run_events("run")?).contains(&token));
        Ok(())
    }

    #[test]
    fn a_project_pattern_redacts_stored_and_served_records_by_its_name() -> Result<()> {
        use haydn_core::detect::Observation;
        use haydn_core::redact::{Pattern, Rules};
        // Installed once for this test binary; no other test writes this prefix.
        haydn_core::redact::install(Rules::default().with_patterns([Pattern {
            name: "acme".into(),
            prefix: "acme_tok-".into(),
            min_length: None,
        }]));
        let secret = format!("{}{}", "acme_tok-", "0123456789abcdefABCDEF");
        let directory = tempfile::tempdir()?;
        let store = SqliteRunStore::new(directory.path().join("state/runs.sqlite3"));
        let tx = store.begin()?;
        tx.save_session_event(&record(
            "s",
            "u",
            Some("run"),
            Observation::UserTurn {
                text: format!("use {secret}"),
            },
        ))?;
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
    fn a_replaced_session_event_keeps_only_the_latest_for_its_key() -> Result<()> {
        use haydn_core::detect::Observation::UserTurn;
        let directory = tempfile::tempdir()?;
        let store = SqliteRunStore::new(directory.path().join("state/runs.sqlite3"));
        let turn = |text: &str| {
            record(
                "",
                "user-turn",
                Some("run"),
                UserTurn {
                    text: text.to_owned(),
                },
            )
        };
        let tx = store.begin()?;
        tx.replace_session_event(&turn("first"))?;
        tx.replace_session_event(&turn("second"))?;
        tx.commit()?;
        let found = store.read()?.session_events(None, Some("run"), None)?;
        assert_eq!(found.len(), 1);
        assert!(matches!(
            &found[0].event.observation,
            UserTurn { text } if text == "second"
        ));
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
    fn a_format_14_store_upgrades_and_keeps_its_approvals_table() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = format_1(directory.path())?;
        let steps = &MIGRATIONS[..13];
        let held = upgrade_with(&path, steps)?;
        assert_eq!(held.to_format, 14);
        assert_eq!(status(&path)?.format, Some(14));
        let upgraded = upgrade(&path)?;
        assert_eq!((upgraded.from_format, upgraded.to_format), (14, FORMAT));
        assert_eq!(status(&path)?.format, Some(FORMAT));
        let tx = SqliteRunStore::new(path.clone()).begin()?;
        assert!(tx.chat_approvals()?.is_empty());
        tx.commit()?;
        Ok(())
    }

    #[test]
    fn a_format_15_store_upgrades_to_16_with_an_empty_flaky_ledger() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = format_1(directory.path())?;
        let steps = &MIGRATIONS[..14];
        assert_eq!(upgrade_with(&path, steps)?.to_format, 15);
        let upgraded = upgrade(&path)?;
        assert_eq!((upgraded.from_format, upgraded.to_format), (15, FORMAT));
        let store = SqliteRunStore::new(path);
        assert!(store.ledger()?.is_empty());
        assert_eq!(store.record_flaky("unit", "case", 1)?.flaky, 1);
        Ok(())
    }

    #[test]
    fn a_format_16_store_upgrades_to_17_and_keeps_its_flaky_ledger() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = format_1(directory.path())?;
        let steps = &MIGRATIONS[..15];
        assert_eq!(upgrade_with(&path, steps)?.to_format, 16);
        rusqlite::Connection::open(&path)?.execute(
            "INSERT INTO case_ledger(verifier, case_name, flaky, first_ms, last_ms)
             VALUES ('unit', 'case', 2, 1, 1)",
            [],
        )?;
        let upgraded = upgrade(&path)?;
        assert_eq!((upgraded.from_format, upgraded.to_format), (16, FORMAT));
        assert_eq!(SqliteRunStore::new(path).ledger()?[0].flaky, 2);
        Ok(())
    }

    #[test]
    fn a_format_19_store_upgrades_to_20_and_accepts_runs() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = format_1(directory.path())?;
        let held = upgrade_with(&path, &MIGRATIONS[..18])?;
        assert_eq!(held.to_format, 19);
        let upgraded = upgrade(&path)?;
        assert_eq!((upgraded.from_format, upgraded.to_format), (19, 20));
        let tx = SqliteRunStore::new(path.clone()).begin()?;
        tx.save_run("run", 1, "opened", "state")?;
        tx.commit()?;
        let records = SqliteRunStore::new(path).read()?;
        assert_eq!(records.run_state("run")?.as_deref(), Some("state"));
        Ok(())
    }

    #[test]
    fn a_format_18_store_upgrades_to_19_without_changing_its_tables() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = format_1(directory.path())?;
        upgrade_with(&path, &MIGRATIONS[..17])?;
        assert_eq!(status(&path)?.format, Some(18));
        let upgraded = upgrade(&path)?;
        assert_eq!((upgraded.from_format, upgraded.to_format), (18, FORMAT));
        assert_eq!(status(&path)?.format, Some(FORMAT));
        Ok(())
    }

    #[test]
    fn a_format_17_store_upgrades_to_18_and_keeps_survivors_when_pruning() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = format_1(directory.path())?;
        upgrade_with(&path, &MIGRATIONS[..16])?;
        assert_eq!(status(&path)?.format, Some(17));
        let upgraded = upgrade(&path)?;
        assert_eq!((upgraded.from_format, upgraded.to_format), (17, FORMAT));
        let record = |key: &str, observation: Observation| SessionRecord {
            key: key.into(),
            session: String::new(),
            run_id: None,
            event: Event {
                observation,
                repo: Some("p-key".into()),
                tree: None,
                at_ms: 1,
            },
        };
        let tx = SqliteRunStore::new(path.clone()).begin()?;
        tx.save_session_event(&record("old", Observation::Stop))?;
        tx.save_session_event(&record(
            "mutation",
            Observation::Mutation {
                result: haydn_core::quality::Mutation {
                    run: "r".into(),
                    verifier: "unit".into(),
                    sites: Default::default(),
                    survivors: Vec::new(),
                    killed: Vec::new(),
                },
            },
        ))?;
        tx.prune_session_events(100)?;
        let kept: Vec<String> = tx
            .session_events(None, None, Some("p-key"))?
            .into_iter()
            .map(|held| held.key)
            .collect();
        assert_eq!(kept, ["mutation"]);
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
