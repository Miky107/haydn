//! Export and import of one run between two SQLite stores.
//!
//! Both sides run inside the store's writer transaction, so a handoff is
//! serialized with every state change, including launch claims.

use super::*;
use haydn_adapters_system::pathfs;
use haydn_core::coordinator::{request_run_id, transferable, validate_id};
use haydn_core::transfer::{
    BUNDLE_FORMAT, Bundle, BundleContent, BundleEvent, BundleRequest, StoreIdentity,
    TransferExport, TransferImport, VERSION as TRANSFER_VERSION,
};
use std::collections::BTreeMap;

/// The identity a bundle must name to be imported here; creates the store
/// when it does not exist yet.
pub fn identity(path: &Path) -> Result<StoreIdentity> {
    let mut connection = open(path, Mode::Create)?;
    initialize(&mut connection)?;
    let (app, format) = markers(&connection)?;
    if app != APP_ID || format != FORMAT {
        return Err(refusal(&classify(&connection, app, format)?, format));
    }
    Ok(StoreIdentity {
        schema_version: TRANSFER_VERSION,
        path: path.display().to_string(),
        store_id: store_id(&connection)?.ok_or("run store has no identity")?,
    })
}

fn writer(path: &Path) -> Result<Connection> {
    let mut connection = open(path, Mode::Write)?;
    initialize(&mut connection)?;
    connection.execute_batch("BEGIN IMMEDIATE")?;
    admit(&connection, path)?;
    Ok(connection)
}

/// Seal a run into a bundle addressed to `destination`, record the handoff
/// and write the bundle to `bundle_path`. From the commit on, this store
/// refuses every state change for the run.
pub fn export(
    path: &Path,
    run: &str,
    destination: &str,
    bundle_path: &Path,
) -> Result<TransferExport> {
    validate_id(run)?;
    let connection = writer(path)?;
    let source = store_id(&connection)?.ok_or("run store has no identity")?;
    if destination == source {
        return Err("a run cannot be transferred to the store that holds it".into());
    }
    let state = run_state(&connection, run)?
        .ok_or_else(|| format!("run {run} is not recorded in this store"))?;
    if let Some(archived) = super::archive::archive(&connection, run)? {
        return Err(format!(
            "run {run} was archived at revision {}; it is read-only",
            archived.revision
        )
        .into());
    }
    let handoffs = transfers(&connection, run)?;
    let content = content(&connection, run, &state, &source, destination, &handoffs)?;
    let (recorded, bundle) = match handoffs.last() {
        Some(last) if last.direction == Direction::Out => {
            let bundle = Bundle::seal(BundleContent {
                handoff: last.sequence,
                ..content
            })?;
            // The same handoff may be written again, for a lost bundle file.
            if last.peer_store != destination
                || last.revision != bundle.content.revision
                || last.digest != bundle.seal
            {
                return Err(format!(
                    "run {run} was transferred to store {} at revision {}; \
                     continue it in that store",
                    last.peer_store, last.revision
                )
                .into());
            }
            (false, bundle)
        }
        _ => {
            transferable(run, &state)?;
            let bundle = Bundle::seal(content)?;
            connection.execute(
                "INSERT INTO transfers(run_id, sequence, direction, peer_store, revision, digest)
                 VALUES (?1, ?2, 'out', ?3, ?4, ?5)",
                params![
                    run,
                    bundle.content.handoff,
                    destination,
                    i64::try_from(bundle.content.revision)?,
                    bundle.seal
                ],
            )?;
            (true, bundle)
        }
    };
    write_bundle(bundle_path, &serde_json::to_vec_pretty(&bundle)?)?;
    if let Err(error) = connection.execute_batch("COMMIT") {
        if recorded {
            let _ = pathfs::remove_file(bundle_path);
        }
        return Err(error.into());
    }
    Ok(TransferExport {
        schema_version: TRANSFER_VERSION,
        run_id: run.to_owned(),
        revision: bundle.content.revision.to_string(),
        source_store: source,
        destination_store: destination.to_owned(),
        bundle: bundle_path.display().to_string(),
        seal: bundle.seal,
        recorded,
    })
}

fn content(
    connection: &Connection,
    run: &str,
    state: &str,
    source: &str,
    destination: &str,
    handoffs: &[TransferRecord],
) -> Result<BundleContent> {
    let mut statement = connection
        .prepare("SELECT revision, kind, state FROM events WHERE run_id=?1 ORDER BY revision")?;
    let events = statement
        .query_map([run], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|(revision, kind, state)| {
            Ok(BundleEvent {
                revision: u64::try_from(revision)?,
                kind,
                state,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let last = events
        .last()
        .ok_or_else(|| format!("run {run} has no recorded history"))?;
    if last.state != state {
        return Err(format!("run {run} history does not end at its current record").into());
    }
    let revision = last.revision;
    let mut statement =
        connection.prepare("SELECT id, payload, result FROM requests ORDER BY id")?;
    let mut requests = Vec::new();
    for row in statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })? {
        let (request_id, payload, result) = row?;
        if request_run_id(&payload, &result)?.as_deref() == Some(run) {
            requests.push(BundleRequest {
                request_id,
                payload,
                result,
            });
        }
    }
    let mut statement = connection.prepare(
        "SELECT recorded_ms FROM host_events WHERE run_id=?1 AND kind='compaction'
         ORDER BY recorded_ms",
    )?;
    let compactions = statement
        .query_map([run], |row| row.get::<_, i64>(0))?
        .map(|recorded| Ok(u64::try_from(recorded?)?))
        .collect::<Result<Vec<_>>>()?;
    Ok(BundleContent {
        format: BUNDLE_FORMAT,
        run_id: run.to_owned(),
        source_store: source.to_owned(),
        destination_store: destination.to_owned(),
        handoff: handoffs.last().map_or(1, |last| last.sequence + 1),
        revision,
        events,
        requests,
        compactions,
    })
}

/// Write a new private file next to its final name, then move it into
/// place without replacing anything.
fn write_bundle(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let mut file = tempfile::Builder::new()
        .prefix(".haydn-transfer")
        .permissions(fs::Permissions::from_mode(0o600))
        .tempfile_in(parent)?;
    io::Write::write_all(&mut file, bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|error| error.error)?;
    pathfs::open(parent)?.sync_all()?;
    Ok(())
}

/// Admit a bundle addressed to this store and take ownership of its run.
pub fn import(path: &Path, bytes: &[u8]) -> Result<TransferImport> {
    let bundle = Bundle::open(bytes)?;
    let content = &bundle.content;
    let run = content.run_id.as_str();
    validate_id(run)?;
    let mut connection = open(path, Mode::Create)?;
    initialize(&mut connection)?;
    connection.execute_batch("BEGIN IMMEDIATE")?;
    admit(&connection, path)?;
    let own = store_id(&connection)?.ok_or("run store has no identity")?;
    if content.destination_store != own {
        return Err(format!(
            "transfer bundle is addressed to store {}, not this store ({own})",
            content.destination_store
        )
        .into());
    }
    if content.source_store == own {
        return Err("transfer bundle came from this store".into());
    }
    let handoffs = transfers(&connection, run)?;
    if let Some(last) = handoffs.last() {
        if content.handoff <= last.sequence {
            return Err(format!(
                "this store already recorded handoff {} of run {run}; the bundle carries \
                 handoff {} and is stale",
                last.sequence, content.handoff
            )
            .into());
        }
        if last.direction != Direction::Out || last.peer_store != content.source_store {
            return Err(format!(
                "run {run} is owned here; only the store it was handed to can return it"
            )
            .into());
        }
    } else if run_state(&connection, run)?.is_some() {
        return Err(format!("run {run} is already recorded in this store").into());
    }
    let last = content
        .events
        .last()
        .ok_or("transfer bundle has no history")?;
    transferable(run, &last.state)?;

    let mut existing = connection
        .prepare("SELECT revision, kind, state FROM events WHERE run_id=?1 ORDER BY revision")?;
    let existing = existing
        .query_map([run], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if existing.len() > content.events.len()
        || existing.iter().zip(&content.events).any(|(have, event)| {
            u64::try_from(have.0).ok() != Some(event.revision)
                || have.1 != event.kind
                || have.2 != event.state
        })
    {
        return Err(format!(
            "run {run} history in this store does not lead to the bundle's history"
        )
        .into());
    }
    let mut events_added = 0u32;
    for event in &content.events[existing.len()..] {
        connection.execute(
            "INSERT INTO events(run_id, revision, kind, state) VALUES (?1, ?2, ?3, ?4)",
            params![run, i64::try_from(event.revision)?, event.kind, event.state],
        )?;
        events_added += 1;
    }
    let mut requests_added = 0u32;
    for request in &content.requests {
        validate_id(&request.request_id)?;
        if request_run_id(&request.payload, &request.result)?.as_deref() != Some(run) {
            return Err(format!(
                "request {} in the bundle does not belong to run {run}",
                request.request_id
            )
            .into());
        }
        let recorded: Option<(String, String)> = connection
            .query_row(
                "SELECT payload, result FROM requests WHERE id=?1",
                [&request.request_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match recorded {
            Some((payload, result)) if payload == request.payload && result == request.result => {}
            Some(_) => {
                return Err(format!(
                    "request {} is recorded differently in this store",
                    request.request_id
                )
                .into());
            }
            None => {
                connection.execute(
                    "INSERT INTO requests(id, payload, result) VALUES (?1, ?2, ?3)",
                    params![request.request_id, request.payload, request.result],
                )?;
                requests_added += 1;
            }
        }
    }
    merge_compactions(&connection, run, &content.compactions)?;
    connection.execute(
        "INSERT INTO runs(id, state) VALUES (?1, ?2)
         ON CONFLICT(id) DO UPDATE SET state=excluded.state",
        params![run, last.state],
    )?;
    connection.execute(
        "INSERT INTO transfers(run_id, sequence, direction, peer_store, revision, digest)
         VALUES (?1, ?2, 'in', ?3, ?4, ?5)",
        params![
            run,
            content.handoff,
            content.source_store,
            i64::try_from(content.revision)?,
            bundle.seal
        ],
    )?;
    connection.execute_batch("COMMIT")?;
    Ok(TransferImport {
        schema_version: TRANSFER_VERSION,
        run_id: run.to_owned(),
        revision: content.revision.to_string(),
        source_store: content.source_store.clone(),
        store_id: own,
        seal: bundle.seal.clone(),
        events_added,
        requests_added,
    })
}

/// Record the bundle's compactions this store lacks. A run that returns
/// carries the ones it left with, so each timestamp is added only as many
/// times as the bundle holds more of it than the store.
fn merge_compactions(connection: &Connection, run: &str, carried: &[u64]) -> Result<()> {
    let mut wanted = BTreeMap::<u64, usize>::new();
    for recorded in carried {
        *wanted.entry(*recorded).or_default() += 1;
    }
    for (recorded, wanted) in wanted {
        let recorded = i64::try_from(recorded)?;
        let held: i64 = connection.query_row(
            "SELECT count(*) FROM host_events
             WHERE run_id=?1 AND kind='compaction' AND recorded_ms=?2",
            params![run, recorded],
            |row| row.get(0),
        )?;
        for _ in held..i64::try_from(wanted)? {
            connection.execute(
                "INSERT INTO host_events(run_id, kind, recorded_ms) VALUES (?1, 'compaction', ?2)",
                params![run, recorded],
            )?;
        }
    }
    Ok(())
}

fn run_state(connection: &Connection, run: &str) -> Result<Option<String>> {
    Ok(connection
        .query_row("SELECT state FROM runs WHERE id=?1", [run], |row| {
            row.get(0)
        })
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::DirBuilder;
    use std::os::unix::fs::DirBuilderExt;

    const FORMAT_1_STORE: &str = include_str!("../../../tests/fixtures/store-format-1.sql");
    /// Opened, with no attempt: free to move.
    const OPEN: &str = "8ec86011-94eb-4fb4-8c8a-028bfdaa469b";
    /// Holds an approved attempt: settles here first.
    const APPROVED: &str = "9746617b-e80f-4c14-9cc5-5f646985707e";

    /// One "machine": a private state directory holding one store.
    fn machine(root: &Path, name: &str) -> PathBuf {
        let state = root.join(name);
        DirBuilder::new().mode(0o700).create(&state).unwrap();
        state.join("runs.sqlite3")
    }

    fn source(root: &Path) -> Result<PathBuf> {
        let path = machine(root, "a");
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        Connection::open(&path)?.execute_batch(FORMAT_1_STORE)?;
        upgrade(&path)?;
        Ok(path)
    }

    #[test]
    fn a_run_moves_once_and_the_source_stops_changing_it() -> Result<()> {
        let root = tempfile::tempdir()?;
        let a = source(root.path())?;
        let b = machine(root.path(), "b");
        let a_id = identity(&a)?.store_id;
        let b_id = identity(&b)?.store_id;
        assert_ne!(a_id, b_id);
        let bundle = root.path().join("run.bundle");

        let exported = export(&a, OPEN, &b_id, &bundle)?;
        assert!(exported.recorded);
        assert_eq!(exported.revision, "1");
        let source_store = SqliteRunStore::new(a.clone());
        let tx = source_store.begin()?;
        let refused = tx.save_run(OPEN, 2, "proposed", "{}").unwrap_err();
        assert!(refused.to_string().contains("transferred"), "{refused}");
        drop(tx);

        // A lost bundle file can be written again; nothing new is recorded.
        let again = root.path().join("again.bundle");
        let repeated = export(&a, OPEN, &b_id, &again)?;
        assert!(!repeated.recorded);
        assert_eq!(fs::read(&again)?, fs::read(&bundle)?);
        let elsewhere = export(&a, OPEN, "other", &root.path().join("x.bundle"));
        assert!(elsewhere.is_err());

        let bytes = fs::read(&bundle)?;
        let imported = import(&b, &bytes)?;
        assert_eq!((imported.events_added, imported.requests_added), (1, 1));
        let destination = SqliteRunStore::new(b.clone());
        assert_eq!(
            destination.read()?.run_state(OPEN)?,
            source_store.read()?.run_state(OPEN)?
        );
        let stale = import(&b, &bytes).unwrap_err();
        assert!(stale.to_string().contains("stale"), "{stale}");
        let wrong = import(&a, &bytes).unwrap_err();
        assert!(wrong.to_string().contains("addressed"), "{wrong}");

        // The destination owns the run now and may hand it back.
        let tx = destination.begin()?;
        let state = tx.run_state(OPEN)?.unwrap();
        tx.save_run(OPEN, 2, "noted", &state)?;
        tx.commit()?;
        let back = root.path().join("back.bundle");
        export(&b, OPEN, &a_id, &back)?;
        let returned = import(&a, &fs::read(&back)?)?;
        assert_eq!((returned.events_added, returned.requests_added), (1, 0));
        let tx = source_store.begin()?;
        tx.save_run(OPEN, 3, "noted", &state)?;
        tx.commit()?;
        let handoffs = source_store.read()?.transfers(OPEN)?;
        assert_eq!(
            handoffs
                .iter()
                .map(|record| record.sequence)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(Ownership::from_records(&handoffs), Ownership::Local);
        // The first bundle cannot bring the run into b a second time.
        let replay = import(&b, &bytes).unwrap_err();
        assert!(replay.to_string().contains("stale"), "{replay}");
        Ok(())
    }

    #[test]
    fn the_compaction_count_moves_with_the_run_and_returns_without_doubling() -> Result<()> {
        let root = tempfile::tempdir()?;
        let a = source(root.path())?;
        let b = machine(root.path(), "b");
        let (a_id, b_id) = (identity(&a)?.store_id, identity(&b)?.store_id);
        let source_store = SqliteRunStore::new(a.clone());
        let compact = |store: &SqliteRunStore, recorded_ms| -> Result<()> {
            let tx = store.begin()?;
            tx.save_compaction(OPEN, recorded_ms)?;
            tx.commit()
        };
        for recorded_ms in [100, 200, 200] {
            compact(&source_store, recorded_ms)?;
        }
        let bundle = root.path().join("run.bundle");
        export(&a, OPEN, &b_id, &bundle)?;
        let carried: Bundle = serde_json::from_slice(&fs::read(&bundle)?)?;
        assert_eq!(carried.content.compactions, [100, 200, 200]);

        import(&b, &fs::read(&bundle)?)?;
        let destination = SqliteRunStore::new(b.clone());
        assert_eq!(destination.read()?.compactions(OPEN)?, 3);

        compact(&destination, 300)?;
        let back = root.path().join("back.bundle");
        export(&b, OPEN, &a_id, &back)?;
        import(&a, &fs::read(&back)?)?;
        assert_eq!(source_store.read()?.compactions(OPEN)?, 4);
        assert_eq!(destination.read()?.compactions(OPEN)?, 4);
        Ok(())
    }

    #[test]
    fn an_approved_attempt_and_a_changed_bundle_do_not_move() -> Result<()> {
        let root = tempfile::tempdir()?;
        let a = source(root.path())?;
        let b = machine(root.path(), "b");
        let b_id = identity(&b)?.store_id;
        let bundle = root.path().join("run.bundle");
        let refused = export(&a, APPROVED, &b_id, &bundle).unwrap_err();
        assert!(refused.to_string().contains("approved"), "{refused}");
        assert!(!bundle.exists());
        let store = SqliteRunStore::new(a.clone());
        assert!(store.read()?.transfers(APPROVED)?.is_empty());

        export(&a, OPEN, &b_id, &bundle)?;
        let text = fs::read_to_string(&bundle)?.replace("\"revision\": 1", "\"revision\": 2");
        let error = import(&b, text.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("seal"), "{error}");
        let doubled = fs::read_to_string(&bundle)?.replacen('{', "{\"seal\":\"x\",", 1);
        let error = import(&b, doubled.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("duplicate"), "{error}");
        assert!(SqliteRunStore::new(b).read()?.run_state(OPEN)?.is_none());
        Ok(())
    }
}
