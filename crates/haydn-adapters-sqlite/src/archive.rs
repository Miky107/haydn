//! Rows for retained artifacts, settled cleanups and archived runs. Stores older than format 4
//! hold none.

use super::*;
use haydn_core::artifacts::{CleanupDisposition, CleanupPolicy, Role};

pub(super) fn artifact(connection: &Connection, digest: &str) -> Result<Option<ArtifactRecord>> {
    if !table(connection, "artifacts")? {
        return Ok(None);
    }
    let row = connection
        .query_row(
            "SELECT size, media_type, producer, published_ms FROM artifacts WHERE digest=?1",
            [digest],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()?;
    row.map(|(size, media_type, producer, published_ms)| {
        Ok(ArtifactRecord {
            digest: digest.to_owned(),
            size: u64::try_from(size)?,
            media_type,
            producer,
            published_ms: u64::try_from(published_ms)?,
        })
    })
    .transpose()
}

pub(super) fn references(connection: &Connection, digest: &str) -> Result<Vec<ArtifactReference>> {
    select_references(
        connection,
        "WHERE digest=?1 ORDER BY run_id, role, attempt_id, 4",
        digest,
    )
}

/// A run's preview references, in the order they were first recorded.
pub(super) fn previews(connection: &Connection, run: &str) -> Result<Vec<ArtifactReference>> {
    select_references(
        connection,
        "WHERE run_id=?1 AND role IN ('subject_manifest', 'patch') ORDER BY rowid",
        run,
    )
}

fn select_references(
    connection: &Connection,
    filter: &str,
    value: &str,
) -> Result<Vec<ArtifactReference>> {
    if !table(connection, "artifact_references")? {
        return Ok(Vec::new());
    }
    let previewed: i64 = connection.query_row(
        "SELECT count(*) FROM pragma_table_info('artifact_references') WHERE name='preview_id'",
        [],
        |row| row.get(0),
    )?;
    // Stores older than format 8 keep one preview, without an identifier.
    let preview_id = if previewed == 0 { "''" } else { "preview_id" };
    let mut statement = connection.prepare(&format!(
        "SELECT run_id, role, attempt_id, {preview_id}, digest FROM artifact_references {filter}"
    ))?;
    let rows = statement
        .query_map([value], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(run_id, role, attempt_id, preview_id, digest)| {
            Ok(ArtifactReference {
                run_id,
                role: Role::parse(&role)?,
                attempt_id: (!attempt_id.is_empty()).then_some(attempt_id),
                preview_id: (!preview_id.is_empty()).then_some(preview_id),
                digest,
            })
        })
        .collect()
}

pub(super) fn archive(connection: &Connection, run: &str) -> Result<Option<ArchiveRecord>> {
    if !table(connection, "archives")? {
        return Ok(None);
    }
    let row = connection
        .query_row(
            "SELECT revision, archived_ms FROM archives WHERE run_id=?1",
            [run],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?;
    row.map(|(revision, archived_ms)| {
        Ok(ArchiveRecord {
            run_id: run.to_owned(),
            revision: u64::try_from(revision)?,
            archived_ms: u64::try_from(archived_ms)?,
        })
    })
    .transpose()
}

pub(super) fn cleanups(connection: &Connection, run: &str) -> Result<Vec<CleanupRecord>> {
    if !table(connection, "cleanups")? {
        return Ok(Vec::new());
    }
    // Stores older than format 11 record no snapshot.
    let snapshot = if column(connection, "cleanups", "snapshot")? {
        "snapshot"
    } else {
        "''"
    };
    let mut statement = connection.prepare(&format!(
        "SELECT attempt_id, resource, runtime, owner, disposition, preserved, settled_ms,
             {snapshot}
         FROM cleanups WHERE run_id=?1 ORDER BY attempt_id, resource"
    ))?;
    let rows = statement
        .query_map([run], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, String>(7)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(
            |(
                attempt_id,
                resource,
                runtime,
                owner,
                disposition,
                preserved,
                settled_ms,
                snapshot,
            )| {
                Ok(CleanupRecord {
                    run_id: run.to_owned(),
                    attempt_id,
                    resource,
                    runtime,
                    owner,
                    policy: CleanupPolicy::RemoveOwned,
                    disposition: CleanupDisposition::parse(&disposition)?,
                    preserved: serde_json::from_str::<Vec<String>>(&preserved)?,
                    snapshot: (!snapshot.is_empty()).then_some(snapshot),
                    settled_ms: u64::try_from(settled_ms)?,
                })
            },
        )
        .collect()
}

pub(super) fn save_artifact(
    connection: &Connection,
    record: &ArtifactRecord,
    reference: &ArtifactReference,
) -> Result<()> {
    connection.execute(
        "INSERT OR IGNORE INTO artifacts(digest, size, media_type, producer, published_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            record.digest,
            i64::try_from(record.size)?,
            record.media_type,
            record.producer,
            i64::try_from(record.published_ms)?
        ],
    )?;
    // Publishing the bytes again revives a payload retention reclaimed.
    connection.execute("DELETE FROM expirations WHERE digest=?1", [&record.digest])?;
    if matches!(reference.role, Role::SubjectManifest | Role::Patch) {
        connection.execute(
            "DELETE FROM artifact_references
             WHERE run_id=?1 AND role=?2 AND attempt_id=?3 AND preview_id=?4 AND digest<>?5",
            params![
                reference.run_id,
                reference.role.as_str(),
                reference.attempt_id.as_deref().unwrap_or_default(),
                reference.preview_id.as_deref().unwrap_or_default(),
                reference.digest
            ],
        )?;
    }
    connection.execute(
        "INSERT OR IGNORE INTO artifact_references(run_id, role, attempt_id, preview_id, digest)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            reference.run_id,
            reference.role.as_str(),
            reference.attempt_id.as_deref().unwrap_or_default(),
            reference.preview_id.as_deref().unwrap_or_default(),
            reference.digest
        ],
    )?;
    Ok(())
}

pub(super) fn save_cleanup(connection: &Connection, record: &CleanupRecord) -> Result<()> {
    connection.execute(
        "INSERT INTO cleanups(run_id, attempt_id, resource, runtime, owner, policy, disposition,
             preserved, settled_ms, snapshot)
         VALUES (?1, ?2, ?3, ?4, ?5, 'remove_owned', ?6, ?7, ?8, ?9)",
        params![
            record.run_id,
            record.attempt_id,
            record.resource,
            record.runtime,
            record.owner,
            record.disposition.as_str(),
            serde_json::to_string(&record.preserved)?,
            i64::try_from(record.settled_ms)?,
            record.snapshot.as_deref().unwrap_or_default()
        ],
    )?;
    Ok(())
}

pub(super) fn save_archive(connection: &Connection, record: &ArchiveRecord) -> Result<()> {
    connection.execute(
        "INSERT INTO archives(run_id, revision, archived_ms) VALUES (?1, ?2, ?3)",
        params![
            record.run_id,
            i64::try_from(record.revision)?,
            i64::try_from(record.archived_ms)?
        ],
    )?;
    Ok(())
}

fn column(connection: &Connection, table: &str, name: &str) -> Result<bool> {
    let count: i64 = connection.query_row(
        "SELECT count(*) FROM pragma_table_info(?1) WHERE name=?2",
        [table, name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn some(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}

pub(super) fn obligations(connection: &Connection, run: &str) -> Result<Vec<CleanupObligation>> {
    if !table(connection, "cleanup_obligations")? {
        return Ok(Vec::new());
    }
    let mut statement = connection.prepare(
        "SELECT attempt_id, runtime, owner, resource, snapshot, recorded_ms
         FROM cleanup_obligations WHERE run_id=?1 ORDER BY recorded_ms, attempt_id",
    )?;
    let rows = statement
        .query_map([run], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(
            |(attempt_id, runtime, owner, resource, snapshot, recorded_ms)| {
                Ok(CleanupObligation {
                    run_id: run.to_owned(),
                    attempt_id,
                    runtime,
                    owner,
                    policy: CleanupPolicy::RemoveOwned,
                    resource: some(resource),
                    snapshot: some(snapshot),
                    recorded_ms: u64::try_from(recorded_ms)?,
                })
            },
        )
        .collect()
}

pub(super) fn save_obligation(
    connection: &Connection,
    obligation: &CleanupObligation,
) -> Result<()> {
    connection.execute(
        "INSERT INTO cleanup_obligations(run_id, attempt_id, runtime, owner, policy, resource,
             snapshot, recorded_ms)
         VALUES (?1, ?2, ?3, ?4, 'remove_owned', ?5, ?6, ?7)
         ON CONFLICT(run_id, attempt_id) DO UPDATE SET resource=excluded.resource,
             snapshot=excluded.snapshot",
        params![
            obligation.run_id,
            obligation.attempt_id,
            obligation.runtime,
            obligation.owner,
            obligation.resource.as_deref().unwrap_or_default(),
            obligation.snapshot.as_deref().unwrap_or_default(),
            i64::try_from(obligation.recorded_ms)?
        ],
    )?;
    Ok(())
}

pub(super) fn artifacts(connection: &Connection) -> Result<Vec<ArtifactRecord>> {
    if !table(connection, "artifacts")? {
        return Ok(Vec::new());
    }
    let mut statement = connection.prepare(
        "SELECT digest, size, media_type, producer, published_ms FROM artifacts ORDER BY digest",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(digest, size, media_type, producer, published_ms)| {
            Ok(ArtifactRecord {
                digest,
                size: u64::try_from(size)?,
                media_type,
                producer,
                published_ms: u64::try_from(published_ms)?,
            })
        })
        .collect()
}

pub(super) fn expiration(connection: &Connection, digest: &str) -> Result<Option<Expiration>> {
    if !table(connection, "expirations")? {
        return Ok(None);
    }
    let row = connection
        .query_row(
            "SELECT expired_ms, retention_ms FROM expirations WHERE digest=?1",
            [digest],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?;
    row.map(|(expired_ms, retention_ms)| {
        Ok(Expiration {
            digest: digest.to_owned(),
            expired_ms: u64::try_from(expired_ms)?,
            retention_ms: u64::try_from(retention_ms)?,
        })
    })
    .transpose()
}

pub(super) fn save_expiration(connection: &Connection, expiration: &Expiration) -> Result<()> {
    connection.execute(
        "INSERT OR IGNORE INTO expirations(digest, expired_ms, retention_ms) VALUES (?1, ?2, ?3)",
        params![
            expiration.digest,
            i64::try_from(expiration.expired_ms)?,
            i64::try_from(expiration.retention_ms)?
        ],
    )?;
    Ok(())
}

pub(super) fn retired(connection: &Connection, id: &str) -> Result<Option<RetiredRequest>> {
    if !table(connection, "retired_requests")? {
        return Ok(None);
    }
    let row = connection
        .query_row(
            "SELECT run_id, retired_ms FROM retired_requests WHERE id=?1",
            [id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?;
    row.map(|(run_id, retired_ms)| {
        Ok(RetiredRequest {
            request_id: id.to_owned(),
            run_id,
            retired_ms: u64::try_from(retired_ms)?,
        })
    })
    .transpose()
}

pub(super) fn retire_request(connection: &Connection, retired: &RetiredRequest) -> Result<()> {
    connection.execute(
        "INSERT OR IGNORE INTO retired_requests(id, run_id, retired_ms) VALUES (?1, ?2, ?3)",
        params![
            retired.request_id,
            retired.run_id,
            i64::try_from(retired.retired_ms)?
        ],
    )?;
    connection.execute("DELETE FROM requests WHERE id=?1", [&retired.request_id])?;
    Ok(())
}
