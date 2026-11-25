use std::fs::{self, DirBuilder, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

use crate::{
    Result,
    coordinator::ports::{Records, RunStore, Transaction},
};

const FORMAT: i32 = 1;
const APP_ID: i32 = 0x4841_5944;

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
        Ok(Box::new(Session(connect(&self.0, false)?)))
    }

    fn begin(&self) -> Result<Box<dyn Transaction>> {
        let connection = connect(&self.0, true)?;
        connection.execute_batch("BEGIN IMMEDIATE")?;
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
}

impl Transaction for Session {
    fn save_run(&self, id: &str, revision: i64, event: &str, state: &str) -> Result<()> {
        let connection = &self.0;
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
        self.0.execute(
            "INSERT INTO requests(id, payload, result) VALUES (?1, ?2, ?3)",
            params![id, payload, result],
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

fn connect(path: &Path, write: bool) -> Result<Connection> {
    let parent = path
        .parent()
        .ok_or("store path requires a containing directory")?;
    if write && !parent.exists() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    if !fs::symlink_metadata(parent)?.is_dir()
        || fs::metadata(parent)?.permissions().mode() & 0o077 != 0
    {
        return Err("store requires a private containing directory".into());
    }
    if write && !path.exists() {
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)
        {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err("store requires a private regular file".into());
    }
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let mut conn = Connection::open_with_flags(path, flags)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    if write {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let app: i32 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let format: i32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if app == 0 && format == 0 {
            let tables: i64 =
                tx.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?;
            if tables != 0 {
                return Err("existing unrecognized SQLite store".into());
            }
            tx.execute_batch(
                "CREATE TABLE runs(id TEXT PRIMARY KEY, state TEXT NOT NULL);
                 CREATE TABLE requests(id TEXT PRIMARY KEY, payload TEXT NOT NULL, result TEXT NOT NULL);
                 CREATE TABLE events(run_id TEXT NOT NULL, revision INTEGER NOT NULL, kind TEXT NOT NULL,
                     state TEXT NOT NULL, PRIMARY KEY(run_id, revision));"
            )?;
            tx.pragma_update(None, "application_id", APP_ID)?;
            tx.pragma_update(None, "user_version", FORMAT)?;
        } else if app != APP_ID || format != FORMAT {
            return Err("unsupported Haydn store format".into());
        }
        tx.commit()?;
    } else {
        let app: i32 = conn.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let format: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if app != APP_ID || format != FORMAT {
            return Err("unsupported Haydn store format".into());
        }
    }
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;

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
            let connection = connect(store.path(), false)?;
            let events: i64 =
                connection.query_row("SELECT count(*) FROM events", [], |row| row.get(0))?;
            assert_eq!(events, i64::from(commit));
        }
        Ok(())
    }
}
