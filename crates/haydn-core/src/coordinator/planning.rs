//! Planning facts a run keeps in its journal (ADR 0100): the design record
//! and the cold read of a ticket or a specification. The rules are pure and
//! live in [`crate::design`] and [`crate::coldread`]; this module reads the
//! run and the journal into them and writes the facts back as tagged notes.

use super::ports::SessionRecord;
use super::*;
use crate::coldread::{self, Difference, Document, Packet, Returned};
use crate::design;
use crate::detect::{Attached, EntryKind, Event, Observation};

/// A journal entry of the run: its tag, text and time.
struct Tagged {
    tag: String,
    text: String,
    at_ms: u64,
}

fn tagged(records: &dyn Records, run: &Run) -> Result<Vec<Tagged>> {
    let mut found = Vec::new();
    for record in records.session_events(None, Some(&run.id), None)? {
        if record.run_id.as_deref() != Some(run.id.as_str()) {
            continue;
        }
        if let Observation::Journal {
            text,
            tag: Some(tag),
            ..
        } = record.event.observation
        {
            found.push(Tagged {
                tag,
                text,
                at_ms: record.event.at_ms,
            });
        }
    }
    Ok(found)
}

fn texts(entries: &[Tagged], tag: &str) -> Vec<String> {
    entries
        .iter()
        .filter(|entry| entry.tag == tag)
        .map(|entry| entry.text.clone())
        .collect()
}

/// The design record the run's journal holds.
pub(super) fn design_record(records: &dyn Records, run: &Run) -> Result<design::Record> {
    let entries = tagged(records, run)?;
    Ok(design::record(
        &texts(&entries, design::BOUNDARY_TAG),
        &texts(&entries, design::SEAMS_TAG),
    ))
}

/// Why a criterion must wait for the design's seams, when it must.
pub(super) fn seams_refusal(records: &dyn Records, run: &Run) -> Result<Option<&'static str>> {
    let record = design_record(records, run)?;
    Ok(design::seams_missing(run.kind, &record).then_some(design::SEAMS_REFUSAL))
}

fn note(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &Run,
    tag: &str,
    text: String,
) -> Result<()> {
    let now = context.clock.now_ms();
    tx.save_session_event(&SessionRecord {
        key: format!("journal:note:{}:{tag}:{now}", run.id),
        session: String::new(),
        run_id: Some(run.id.clone()),
        event: Event {
            observation: Observation::Journal {
                entry: EntryKind::Note,
                text,
                because: None,
                instead: None,
                tag: Some(tag.to_owned()),
                attached: Attached::default(),
                hypothesis: None,
                source: None,
            },
            repo: None,
            tree: None,
            at_ms: now,
        },
    })?;
    Ok(())
}

fn load(context: RunContext<'_>, run_id: &str) -> Result<Run> {
    let records = context.store.read()?;
    Ok(load_run(records.as_ref(), run_id)?.ok_or("unknown run")?)
}

/// What the design record says, and whether the run waits for seams.
#[derive(Serialize)]
pub struct DesignState {
    pub run_id: String,
    pub moves_boundary: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seams: Option<String>,
    /// Criteria are refused until the seams are named.
    pub awaiting_seams: bool,
}

/// Record the design: whether it moves a boundary, and where the tests
/// attach. Either may come in a later call; the newest of each counts.
pub fn record_design(
    context: RunContext<'_>,
    run_id: &str,
    moves_boundary: Option<bool>,
    seams: Option<String>,
) -> Result<DesignState> {
    let run = load(context, run_id)?;
    if moves_boundary.is_none() && seams.is_none() {
        return Err("record whether the design moves a boundary (`--moves-boundary` or `--keeps-boundaries`), its `--seams`, or both".into());
    }
    if let Some(seams) = &seams
        && (seams.trim().is_empty()
            || seams.chars().count() > 500
            || seams.chars().any(char::is_control))
    {
        return Err("seams are 1 to 500 printable characters".into());
    }
    let tx = context.store.begin()?;
    if let Some(moves) = moves_boundary {
        note(
            context,
            tx.as_ref(),
            &run,
            design::BOUNDARY_TAG,
            design::boundary_text(moves).to_owned(),
        )?;
    }
    if let Some(seams) = seams {
        note(context, tx.as_ref(), &run, design::SEAMS_TAG, seams)?;
    }
    let record = design_record(tx.as_ref(), &run)?;
    tx.commit()?;
    Ok(DesignState {
        run_id: run.id.clone(),
        awaiting_seams: design::seams_missing(run.kind, &record),
        moves_boundary: record.moves_boundary,
        seams: record.seams,
    })
}

#[derive(Serialize)]
pub struct Prepared {
    pub run_id: String,
    /// Whether this document needs a cold read before it is handed off.
    pub required: bool,
    /// Send this to a fresh reader, whole and nothing else, and name its
    /// `brief` hash in the delegation.
    pub packet: Packet,
}

/// Record the ticket or specification a run's criteria came from, or that
/// it hands off, as it stands. Delivery waits for its cold read when the
/// work needs one. The newest record of a path is the one that counts.
pub fn record_document(
    context: RunContext<'_>,
    run_id: &str,
    text: &str,
    kind: Document,
    path: &str,
) -> Result<()> {
    let run = load(context, run_id)?;
    let held = coldread::Registered {
        hash: Packet::seal(text).hash().to_owned(),
        document: kind,
        path: path.to_owned(),
    };
    let tx = context.store.begin()?;
    note(
        context,
        tx.as_ref(),
        &run,
        coldread::DOCUMENT_TAG,
        held.text(),
    )?;
    tx.commit()?;
    Ok(())
}

/// What delivery still waits for in the run's documents, as requirement,
/// reason and a hint that names the command.
pub(super) fn cold_reads_unmet(
    records: &dyn Records,
    repository: &dyn crate::repository::RepositoryView,
    run: &Run,
    tree: &str,
) -> Result<Vec<(String, &'static str, String)>> {
    let entries = tagged(records, run)?;
    let mut latest: Vec<coldread::Registered> = Vec::new();
    for entry in entries
        .iter()
        .filter(|entry| entry.tag == coldread::DOCUMENT_TAG)
    {
        if let Some(held) = coldread::Registered::parse(&entry.text) {
            latest.retain(|other| other.path != held.path);
            latest.push(held);
        }
    }
    // A document on the candidate tree that is no longer what was read cold
    // holds delivery whatever the old read said.
    let mut changed = Vec::new();
    latest.retain(|held| {
        let on_tree = held
            .path
            .strip_prefix(&format!("{}/", repository.root().to_string_lossy()))
            .and_then(|relative| {
                repository
                    .text_sources(tree, &[relative])
                    .ok()?
                    .into_iter()
                    .find_map(|(_, text)| text)
            });
        let moved = coldread::required(run.kind, held.document)
            && on_tree.is_some_and(|text| Packet::seal(&text).hash() != held.hash);
        if moved {
            changed.push(held.clone());
        }
        !moved
    });
    let read = |hash: &str| latest_read(&entries, hash).map(|(_, differences)| differences);
    let ruled = |hash: &str, n: usize| {
        let tag = coldread::ruled_tag(hash, n);
        entries.iter().any(|entry| entry.tag == tag)
    };
    let changed = changed.into_iter().map(|held| {
        let spec = if held.document == Document::Spec { " --spec" } else { "" };
        let path = held.path;
        (
            format!("kind:cold_read:{path}"),
            "cold_read_changed",
            format!("{path} changed since its cold read: read it cold again with `haydn coldread prepare{spec} {path}`, then `haydn coldread record {path} returned.json`"),
        )
    });
    Ok(changed
        .chain(coldread::pending(run.kind, &latest, &read, &ruled)
        .into_iter()
        .map(|pending| {
            let path = pending.document.path;
            let spec = if pending.document.document == Document::Spec {
                " --spec"
            } else {
                ""
            };
            match pending.unresolved {
                None => (
                    format!("kind:cold_read:{path}"),
                    "cold_read_missing",
                    format!("{path} has no cold read as it stands: `haydn coldread prepare{spec} {path}`, give the packet to a fresh reader, then `haydn coldread record {path} returned.json`"),
                ),
                Some(left) => (
                    format!("kind:cold_read:{path}"),
                    "cold_read_differences",
                    format!("the cold read of {path} differs from the criteria ({}): fix the document and read it again with `haydn coldread prepare{spec} {path}`, or have the user rule with `haydn coldread rule --difference N {path}`", left.join(", ")),
                ),
            }
        }))
        .collect())
}

/// The packet for the fresh reader, sealed with its hash. It also records
/// the document as the run's handoff document.
pub fn prepare_cold_read(
    context: RunContext<'_>,
    run_id: &str,
    document: &str,
    kind: Document,
    path: &str,
) -> Result<Prepared> {
    record_document(context, run_id, document, kind, path)?;
    let run = load(context, run_id)?;
    Ok(Prepared {
        run_id: run.id.clone(),
        required: coldread::required(run.kind, kind),
        packet: Packet::seal(document),
    })
}

#[derive(Serialize)]
pub struct ReadRecorded {
    pub run_id: String,
    pub packet: String,
    /// What the reader said it would build, for the author to compare.
    pub build: String,
    /// Each goes back to the author; the handoff waits for them.
    pub differences: Vec<Difference>,
}

fn open_criteria(run: &Run) -> Vec<(String, String)> {
    run.criteria
        .iter()
        .filter(|criterion| criterion.dropped.is_none())
        .map(|criterion| (criterion.id.clone(), criterion.statement.clone()))
        .collect()
}

/// Compare what the reader found with the criteria the run holds, and keep
/// the differences against the hash of the document it read.
pub fn record_cold_read(
    context: RunContext<'_>,
    run_id: &str,
    document: &str,
    returned: &Returned,
) -> Result<ReadRecorded> {
    let run = load(context, run_id)?;
    let hash = Packet::seal(document).hash().to_owned();
    let differences = coldread::compare(&open_criteria(&run), &returned.criteria);
    let keys: Vec<String> = differences.iter().map(Difference::key).collect();
    let tx = context.store.begin()?;
    note(
        context,
        tx.as_ref(),
        &run,
        &coldread::read_tag(&hash),
        keys.join(";"),
    )?;
    tx.commit()?;
    Ok(ReadRecorded {
        run_id: run.id.clone(),
        packet: hash,
        build: returned.build.clone(),
        differences,
    })
}

/// The latest read of the document and the differences of it.
fn latest_read(entries: &[Tagged], hash: &str) -> Option<(u64, Vec<String>)> {
    let tag = coldread::read_tag(hash);
    entries
        .iter()
        .rev()
        .find(|entry| entry.tag == tag)
        .map(|entry| {
            (
                entry.at_ms,
                entry
                    .text
                    .split(';')
                    .filter(|key| !key.is_empty())
                    .map(str::to_owned)
                    .collect(),
            )
        })
}

#[derive(Serialize)]
pub struct Handoff {
    pub run_id: String,
    pub packet: String,
    pub required: bool,
    /// The document may be handed off.
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Differences neither fixed in the document nor ruled on.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unresolved: Vec<String>,
}

/// Whether the document may be handed off: it needs no cold read, or its
/// latest read left no difference that is neither resolved nor ruled.
/// Changing the document changes its hash, so an old read does not count.
pub fn cold_read_handoff(
    context: RunContext<'_>,
    run_id: &str,
    document: &str,
    kind: Document,
) -> Result<Handoff> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let hash = Packet::seal(document).hash().to_owned();
    let required = coldread::required(run.kind, kind);
    let done = |ok, reason: Option<String>, unresolved: Vec<String>| Handoff {
        run_id: run.id.clone(),
        packet: hash.clone(),
        required,
        ok,
        reason,
        unresolved,
    };
    if !required {
        return Ok(done(true, None, Vec::new()));
    }
    let entries = tagged(records.as_ref(), &run)?;
    let Some((_, differences)) = latest_read(&entries, &hash) else {
        return Ok(done(
            false,
            Some("no cold read of this document as it stands: `coldread prepare` it, give the packet to a fresh reader and `coldread record` what it returns".to_owned()),
            Vec::new(),
        ));
    };
    let ruled: Vec<usize> = (1..=differences.len())
        .filter(|n| {
            entries
                .iter()
                .any(|entry| entry.tag == coldread::ruled_tag(&hash, *n))
        })
        .collect();
    let unresolved = coldread::unresolved(&differences, &ruled);
    if unresolved.is_empty() {
        return Ok(done(true, None, unresolved));
    }
    Ok(done(
        false,
        Some("the reader's list differs from the recorded criteria: fix each in the document and read it cold again, or have the user rule on it".to_owned()),
        unresolved,
    ))
}

#[derive(Serialize)]
pub struct Ruled {
    pub run_id: String,
    pub packet: String,
    pub difference: String,
}

/// Accept the `n`th difference of the document's latest read on the user's
/// ruling, which must come after the read. Haydn copies the ruling's words;
/// the agent supplies none.
pub fn rule_on_difference(
    context: RunContext<'_>,
    run_id: &str,
    document: &str,
    n: usize,
) -> Result<Ruled> {
    let run = load(context, run_id)?;
    let hash = Packet::seal(document).hash().to_owned();
    let tx = context.store.begin()?;
    let entries = tagged(tx.as_ref(), &run)?;
    let (read_at, differences) = latest_read(&entries, &hash)
        .ok_or("no cold read of this document as it stands; record one first")?;
    let Some(key) = n.checked_sub(1).and_then(|at| differences.get(at)) else {
        return Err(format!(
            "the read has {} differences; {n} is not one",
            differences.len()
        )
        .into());
    };
    let ruling = tx
        .session_events(None, Some(&run.id), None)?
        .into_iter()
        .rev()
        .find_map(|record| match record.event.observation {
            Observation::Ruling { text, .. }
                if record.run_id.as_deref() == Some(run.id.as_str())
                    && record.event.at_ms >= read_at =>
            {
                Some(text)
            }
            _ => None,
        })
        .ok_or("no ruling since the read: ask the user, then record the answer with `haydn log --kind ruling --quote-last-user-turn`")?;
    let quoted: String = ruling.chars().take(400).collect();
    note(
        context,
        tx.as_ref(),
        &run,
        &coldread::ruled_tag(&hash, n),
        format!("ruled by the user on {key}: {quoted}"),
    )?;
    tx.commit()?;
    Ok(Ruled {
        run_id: run.id.clone(),
        packet: hash,
        difference: key.clone(),
    })
}
