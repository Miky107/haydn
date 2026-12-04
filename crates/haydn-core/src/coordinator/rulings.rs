//! Human rulings, verbatim (ADR 0079). A host hook copies the user's own
//! words; Haydn stores them with a time, bound to the run of the context,
//! and quotes them wherever it cites a ruling. The agent never supplies the
//! text: it can only mark the user's last turn as a ruling.
//!
//! Only two things are kept: the user's last turn in the context, replaced
//! by the next, and the turns that answer a request of Haydn's, which are
//! those that arrive while the run waits for the operator. A conversation
//! is never stored.

use std::path::Path;

use super::chat_approval::Reply;
use super::observe::place;
use super::ports::{Clock, RunnerOptions, SessionRecord};
use super::status::{Actor, next_action};
use super::*;
use crate::detect::{Event, Observation, RulingSource};
use crate::transfer::Ownership;

/// The longest turn kept, in characters. A longer one is not kept at all,
/// because a quote must be the whole of what the user said.
const TURN_LIMIT: usize = 4000;

/// Record what `reply` says in the context of `cwd`. Nothing is kept when no
/// run is bound there.
pub(super) fn capture(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    runner: &dyn RunnerOptions,
    store_path: Option<&Path>,
    clock: &dyn Clock,
    cwd: &Path,
    reply: &Reply,
) -> Result<()> {
    if !store.exists() {
        return Ok(());
    }
    let tx = store.begin()?;
    let Some(place) = place(tx.as_ref(), repositories, cwd)? else {
        return Ok(());
    };
    let Some(run) = place.run else {
        return Ok(());
    };
    let now = clock.now_ms();
    // An item the reviewer could not verify is the user's to accept.
    let asking = awaits_the_operator(tx.as_ref(), &run, runner, store_path)?
        || super::evaluation::cannot_verify_open(tx.as_ref(), &run)?;
    let record = |key: String, observation: Observation| SessionRecord {
        key,
        session: String::new(),
        run_id: Some(run.id.clone()),
        event: Event {
            observation,
            repo: place.repo.clone(),
            tree: None,
            at_ms: now,
        },
    };
    match reply {
        Reply::Message(text) => {
            let kept = if text.chars().count() <= TURN_LIMIT {
                text.clone()
            } else {
                String::new()
            };
            tx.replace_session_event(&record(
                "user-turn".to_owned(),
                Observation::UserTurn { text: kept.clone() },
            ))?;
            if asking && !kept.is_empty() {
                // The same key as `log --quote-last-user-turn`, so a turn is
                // quoted once.
                tx.save_session_event(&record(
                    format!("ruling:{now}"),
                    Observation::Ruling {
                        text: kept,
                        source: RulingSource::Approval,
                        asked: None,
                        tag: None,
                    },
                ))?;
            }
        }
        Reply::Questions(answers) => {
            if asking {
                for (index, (asked, text)) in answers.iter().enumerate() {
                    if text.trim().is_empty() || text.chars().count() > TURN_LIMIT {
                        continue;
                    }
                    tx.save_session_event(&record(
                        format!("ruling:{now}:{index}"),
                        Observation::Ruling {
                            text: text.clone(),
                            source: RulingSource::Approval,
                            asked: Some(asked.clone()),
                            tag: None,
                        },
                    ))?;
                }
            }
        }
    }
    tx.commit()
}

/// The run's next step is one only a person can take: an approval, a
/// confirmation, an attestation.
fn awaits_the_operator(
    records: &dyn Records,
    run: &Run,
    runner: &dyn RunnerOptions,
    store: Option<&Path>,
) -> Result<bool> {
    let ownership = Ownership::from_records(&records.transfers(&run.id)?);
    let next = next_action(records, run, &ownership, runner, store)?;
    Ok(next
        .commands()
        .iter()
        .any(|command| matches!(command.actor, Actor::Operator)))
}

/// The user's last turn in the run, as the hook recorded it, and when it was
/// said. The agent supplies no part of it.
pub(super) fn last_turn(records: &dyn Records, run: &str) -> Result<(String, u64)> {
    let record = records
        .session_events(None, Some(run), None)?
        .into_iter()
        .rev()
        .find(|record| {
            record.run_id.as_deref() == Some(run)
                && matches!(record.event.observation, Observation::UserTurn { .. })
        })
        .ok_or("no user turn is recorded for this run; the host's prompt hook records it")?;
    let at_ms = record.event.at_ms;
    let Observation::UserTurn { text } = record.event.observation else {
        unreachable!("filtered above")
    };
    if text.is_empty() {
        return Err("the user's last turn is too long to quote".into());
    }
    Ok((text, at_ms))
}

/// The rulings a run holds, oldest first.
pub(super) struct Quoted {
    pub at_ms: u64,
    pub source: RulingSource,
    pub text: String,
    pub asked: Option<String>,
    /// What the agent said the ruling is about; `unattended` and `attended`
    /// set the mode of the run (ADR 0089).
    pub tag: Option<String>,
}

pub(super) fn quoted(records: &dyn Records, run: &str) -> Result<Vec<Quoted>> {
    Ok(records
        .session_events(None, Some(run), None)?
        .into_iter()
        .filter(|record| record.run_id.as_deref() == Some(run))
        .filter_map(|record| match record.event.observation {
            Observation::Ruling {
                text,
                source,
                asked,
                tag,
            } => Some(Quoted {
                at_ms: record.event.at_ms,
                source,
                text,
                asked,
                tag,
            }),
            _ => None,
        })
        .collect())
}

/// A time in Unix milliseconds as an ISO 8601 instant in UTC.
pub(super) fn instant(at_ms: u64) -> String {
    let seconds = at_ms / 1000;
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let shifted = i64::try_from(days).unwrap_or(0) + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_part + 2) / 5 + 1;
    let month = if month_part < 10 {
        month_part + 3
    } else {
        month_part - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// The rulings as the report quotes them: the user's words in a quotation
/// block, never restated.
pub(super) fn section(rulings: &[Quoted]) -> String {
    use std::fmt::Write as _;
    if rulings.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n## Rulings, in the user's words\n\n");
    for ruling in rulings {
        let asked = ruling.asked.as_ref().map_or_else(String::new, |question| {
            format!(", answering \"{question}\"")
        });
        let tag = ruling
            .tag
            .as_ref()
            .map_or_else(String::new, |tag| format!(", {tag}"));
        let _ = writeln!(
            out,
            "- {} ({}{tag}{asked}):",
            instant(ruling.at_ms),
            ruling.source.as_str()
        );
        for line in ruling.text.lines() {
            let _ = writeln!(out, "  > {line}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instant_is_iso_8601_in_utc() {
        assert_eq!(instant(0), "1970-01-01T00:00:00Z");
        assert_eq!(instant(1_000_000_000_000), "2001-09-09T01:46:40Z");
        assert_eq!(instant(1_709_164_800_000), "2024-02-29T00:00:00Z");
        assert_eq!(instant(1_796_346_123_456), "2026-12-04T01:02:03Z");
    }
}
