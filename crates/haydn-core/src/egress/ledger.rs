//! The egress ledger: one hash-chained line for every send the hook
//! allowed, written before the send and never holding its content
//! (ADR 0101).
//!
//! Each entry holds the hash of the one before it, so an edited, reordered
//! or deleted entry breaks the chain at that place. A segment is one file;
//! a new segment starts when the last one is full and its header keeps the
//! last hash, so dropping old segments to honour retention keeps the rest
//! verifiable. An anchor kept apart from the segments, in Haydn's state,
//! holds the last entry's hash and the entry count, written right after each
//! append, so truncating the tail is found because the ledger no longer
//! reaches it. Whoever can rewrite the segments and the anchor together, or
//! replace both with a fabricated ledger, still cannot be told from a ledger
//! that was never longer: the ledger is forensic, not a boundary against its
//! own owner.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::Result;

/// The hash that precedes the first entry of a ledger.
pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Entries a segment holds before the next one starts.
pub const SEGMENT_ENTRIES: usize = 2048;

/// One segment as stored: its number, the hash it continues from, and its
/// entry lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub index: u32,
    pub prev: String,
    pub lines: Vec<String>,
}

/// Where segments live. An implementation appends durably: an entry is
/// either written whole or not at all.
pub trait LedgerStore {
    /// Every segment, oldest first.
    fn segments(&self) -> Result<Vec<Segment>>;
    /// Append `line` to segment `index`, creating it with `prev` as its
    /// header when it does not exist.
    fn append(&self, index: u32, prev: &str, line: &str) -> Result<()>;
    /// Drop a whole segment, which retention has expired.
    fn remove(&self, index: u32) -> Result<()>;
    /// The anchor, or `None` when none was ever written.
    fn anchor(&self) -> Result<Option<Anchor>>;
    /// Replace the anchor, durably and whole.
    fn set_anchor(&self, anchor: &Anchor) -> Result<()>;
    /// Hold the ledger against another writer until the guard drops, so
    /// two sends cannot both extend the chain from the same entry.
    fn lock(&self) -> Result<Box<dyn std::any::Any>> {
        Ok(Box::new(()))
    }
}

/// The last entry as the ledger's owner last saw it, kept outside the
/// segments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anchor {
    /// How many entries the ledger has ever held: the last one's `seq`.
    pub entries: u64,
    /// The last entry's hash.
    pub hash: String,
}

/// What an entry records about a release the operator confirmed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Release {
    /// The operator's approval, as the chat approval's id.
    pub approval: String,
    /// What the approval covered, as `kind at location`.
    pub findings: Vec<String>,
}

/// What the hook knows when it allows a send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub sink: String,
    pub destination: String,
    pub sha256: String,
    pub bytes: u64,
    pub run: Option<String>,
    pub session: Option<String>,
    /// Which scanners looked, such as `built-in` or `built-in, gitleaks`.
    pub scanned: String,
    pub released: Option<Release>,
}

/// One entry as `egress list` shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Entry {
    pub seq: u64,
    /// UTC, RFC 3339.
    pub at: String,
    pub at_ms: u64,
    pub sink: String,
    pub destination: String,
    pub sha256: String,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub scanned: String,
    /// The finding the operator confirmed for this send, when one was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released: Option<Release>,
    pub prev: String,
    pub hash: String,
}

fn canonical(entry: &Map<String, Value>) -> String {
    // The map keeps its keys sorted, so the text is the same wherever it
    // was written.
    Value::Object(entry.clone()).to_string()
}

fn digest(prev: &str, entry: &Map<String, Value>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prev.as_bytes());
    hasher.update(b"\n");
    hasher.update(canonical(entry).as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Append `draft` at `now_ms`; return the entry written. When the newest
/// segment is full, a new one starts and segments whose entries are all
/// older than `retention_ms` go.
pub fn append(
    store: &dyn LedgerStore,
    now_ms: u64,
    retention_ms: u64,
    draft: Draft,
) -> Result<Entry> {
    let _held = store.lock()?;
    let segments = store.segments()?;
    let anchor = store.anchor()?;
    // A ledger that no longer reaches its anchor keeps the anchor as it is,
    // so the next send cannot hide the truncation by extending the chain.
    let anchored = reach(&segments, anchor.as_ref()).is_ok();
    let (seq, prev) = match last(&segments) {
        Some((seq, hash)) => (seq + 1, hash),
        None => (1, GENESIS.to_owned()),
    };
    let rotate = segments
        .last()
        .is_none_or(|segment| segment.lines.len() >= SEGMENT_ENTRIES);
    let index = match segments.last() {
        None => 1,
        Some(segment) if rotate => segment.index + 1,
        Some(segment) => segment.index,
    };
    let mut body = Map::new();
    let mut put = |key: &str, value: Value| body.insert(key.to_owned(), value);
    put("seq", seq.into());
    put("at", rfc3339(now_ms).into());
    put("at_ms", now_ms.into());
    put("sink", draft.sink.into());
    put("destination", draft.destination.into());
    put("sha256", draft.sha256.into());
    put("bytes", draft.bytes.into());
    if let Some(run) = draft.run {
        put("run", run.into());
    }
    if let Some(session) = draft.session {
        put("session", session.into());
    }
    put("scanned", draft.scanned.into());
    if let Some(release) = draft.released {
        put("released", serde_json::to_value(release)?);
    }
    put("prev", prev.clone().into());
    let hash = digest(&prev, &body);
    body.insert("hash".to_owned(), hash.clone().into());
    let line = Value::Object(body).to_string();
    store.append(index, &prev, &line)?;
    if anchored {
        store.set_anchor(&Anchor {
            entries: seq,
            hash: hash.clone(),
        })?;
    }
    if rotate && !segments.is_empty() {
        let horizon = now_ms.saturating_sub(retention_ms);
        for segment in &segments {
            let newest = segment
                .lines
                .iter()
                .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
                .map(|entry| entry.at_ms)
                .max();
            if newest.is_some_and(|at| at < horizon) {
                store.remove(segment.index)?;
            }
        }
    }
    Ok(serde_json::from_str(&line)?)
}

fn last(segments: &[Segment]) -> Option<(u64, String)> {
    segments
        .iter()
        .rev()
        .flat_map(|segment| segment.lines.iter().rev())
        .find_map(|line| serde_json::from_str::<Entry>(line).ok())
        .map(|entry| (entry.seq, entry.hash))
}

/// What the chain does not hold to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tamper {
    /// An entry's content no longer matches its hash: it was edited.
    Edited { seq: u64 },
    /// An entry does not follow the one before it: one was deleted or the
    /// order changed.
    Broken { after: u64, found: u64 },
    /// A segment between two kept ones is missing.
    MissingSegment { index: u32 },
    /// A line is not an entry.
    Malformed { segment: u32, line: usize },
    /// The ledger ends before the anchor: entries at its end were removed.
    Truncated { anchored: u64, found: u64 },
    /// The entry the anchor names is not the one the ledger holds.
    Diverged { seq: u64 },
    /// The ledger holds entries and no anchor does: it was removed.
    Unanchored,
}

impl std::fmt::Display for Tamper {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Edited { seq } => write!(out, "entry {seq} was edited"),
            Self::Broken { after, found } if *found > *after + 1 => write!(
                out,
                "entries after {after} are missing: the next one is {found}"
            ),
            Self::Broken { after, found } => write!(
                out,
                "entry {found} does not follow entry {after}: the order or the content changed"
            ),
            Self::MissingSegment { index } => write!(out, "segment {index} is missing"),
            Self::Malformed { segment, line } => {
                write!(out, "line {line} of segment {segment} is not an entry")
            }
            Self::Truncated { anchored, found } => write!(
                out,
                "the ledger ends at entry {found} but its anchor holds entry {anchored}: the last entries were removed"
            ),
            Self::Diverged { seq } => write!(
                out,
                "entry {seq} is not the one its anchor holds: the ledger was replaced"
            ),
            Self::Unanchored => write!(out, "the ledger has entries but its anchor is missing"),
        }
    }
}

/// How much a verified ledger holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Verified {
    pub segments: usize,
    pub entries: u64,
}

/// Whether the ledger's tail reaches `anchor`: it holds the entry the anchor
/// names, with its hash, and may hold later ones (an append that was
/// interrupted before the anchor moved).
fn reach(segments: &[Segment], anchor: Option<&Anchor>) -> std::result::Result<(), Tamper> {
    let tail = last(segments);
    let Some(anchor) = anchor else {
        return match tail {
            Some(_) => Err(Tamper::Unanchored),
            None => Ok(()),
        };
    };
    let Some((found, _)) = tail else {
        return Err(Tamper::Truncated {
            anchored: anchor.entries,
            found: 0,
        });
    };
    if found < anchor.entries {
        return Err(Tamper::Truncated {
            anchored: anchor.entries,
            found,
        });
    }
    let held = segments
        .iter()
        .flat_map(|segment| &segment.lines)
        .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
        .find(|entry| entry.seq == anchor.entries);
    match held {
        Some(entry) if entry.hash == anchor.hash => Ok(()),
        _ => Err(Tamper::Diverged {
            seq: anchor.entries,
        }),
    }
}

/// Recompute the chain and check that it reaches `anchor`. The oldest kept
/// segment may start anywhere, so retention can drop what came before it;
/// everything after must link.
pub fn verify(
    segments: &[Segment],
    anchor: Option<&Anchor>,
) -> std::result::Result<Verified, Tamper> {
    let mut entries = 0;
    let mut running: Option<(u64, String)> = None;
    let mut previous_index: Option<u32> = None;
    for segment in segments {
        if let Some(before) = previous_index
            && segment.index != before + 1
        {
            return Err(Tamper::MissingSegment { index: before + 1 });
        }
        previous_index = Some(segment.index);
        match &running {
            Some((seq, hash)) if segment.prev != *hash => {
                return Err(Tamper::Broken {
                    after: *seq,
                    found: seq + 1,
                });
            }
            None if segment.index == 1 && segment.prev != GENESIS => {
                return Err(Tamper::Broken { after: 0, found: 1 });
            }
            _ => {}
        }
        let mut link = segment.prev.clone();
        for (number, line) in segment.lines.iter().enumerate() {
            let malformed = Tamper::Malformed {
                segment: segment.index,
                line: number + 1,
            };
            let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(line) else {
                return Err(malformed);
            };
            let Some(Value::String(stored)) = map.remove("hash") else {
                return Err(malformed);
            };
            let Some(seq) = map.get("seq").and_then(Value::as_u64) else {
                return Err(malformed);
            };
            let prev = map.get("prev").and_then(Value::as_str).unwrap_or_default();
            if let Some((before, _)) = &running
                && seq != before + 1
            {
                return Err(Tamper::Broken {
                    after: *before,
                    found: seq,
                });
            }
            if prev != link {
                return Err(Tamper::Broken {
                    after: running.as_ref().map_or(0, |(seq, _)| *seq),
                    found: seq,
                });
            }
            if digest(prev, &map) != stored {
                return Err(Tamper::Edited { seq });
            }
            link = stored.clone();
            running = Some((seq, stored));
            entries += 1;
        }
    }
    reach(segments, anchor)?;
    Ok(Verified {
        segments: segments.len(),
        entries,
    })
}

/// The entries, oldest first, of one run and no older than `since_ms`.
pub fn list(segments: &[Segment], run: Option<&str>, since_ms: Option<u64>) -> Vec<Entry> {
    segments
        .iter()
        .flat_map(|segment| &segment.lines)
        .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
        .filter(|entry| run.is_none_or(|run| entry.run.as_deref() == Some(run)))
        .filter(|entry| since_ms.is_none_or(|since| entry.at_ms >= since))
        .collect()
}

/// `ms` since the Unix epoch as an RFC 3339 UTC time.
pub fn rfc3339(ms: u64) -> String {
    let seconds = ms / 1000;
    let days = i64::try_from(seconds / 86_400).unwrap_or(0);
    let rest = seconds % 86_400;
    // Days since 1970-01-01 to a civil date (Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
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

/// The milliseconds since the Unix epoch of an RFC 3339 UTC time such as
/// `2026-12-01T00:00:00Z`; `None` for any other text.
pub fn parse_rfc3339(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    if bytes.len() != 20 || !text.ends_with('Z') || bytes[10] != b'T' {
        return None;
    }
    let number = |from: usize, to: usize| -> Option<i64> { text.get(from..to)?.parse().ok() };
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if bytes[4] != b'-' || bytes[7] != b'-' || bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second;
    u64::try_from(seconds).ok().map(|seconds| seconds * 1000)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[derive(Default)]
    struct Memory(RefCell<Vec<Segment>>, RefCell<Option<Anchor>>);

    impl Memory {
        fn check(&self) -> std::result::Result<Verified, Tamper> {
            verify(&self.segments().unwrap(), self.1.borrow().as_ref())
        }
    }

    impl LedgerStore for Memory {
        fn segments(&self) -> Result<Vec<Segment>> {
            Ok(self.0.borrow().clone())
        }
        fn append(&self, index: u32, prev: &str, line: &str) -> Result<()> {
            let mut segments = self.0.borrow_mut();
            match segments.iter_mut().find(|segment| segment.index == index) {
                Some(segment) => segment.lines.push(line.to_owned()),
                None => segments.push(Segment {
                    index,
                    prev: prev.to_owned(),
                    lines: vec![line.to_owned()],
                }),
            }
            Ok(())
        }
        fn remove(&self, index: u32) -> Result<()> {
            self.0.borrow_mut().retain(|segment| segment.index != index);
            Ok(())
        }
        fn anchor(&self) -> Result<Option<Anchor>> {
            Ok(self.1.borrow().clone())
        }
        fn set_anchor(&self, anchor: &Anchor) -> Result<()> {
            *self.1.borrow_mut() = Some(anchor.clone());
            Ok(())
        }
    }

    fn draft(destination: &str) -> Draft {
        Draft {
            sink: "push".into(),
            destination: destination.into(),
            sha256: "ab".repeat(32),
            bytes: 10,
            run: Some("run1".into()),
            session: Some("s1".into()),
            scanned: "built-in".into(),
            released: None,
        }
    }

    fn filled(count: u64) -> Memory {
        let store = Memory::default();
        for n in 0..count {
            append(&store, 1_000 + n, u64::MAX, draft(&format!("origin/b{n}"))).unwrap();
        }
        store
    }

    #[test]
    fn entries_chain_and_verify() {
        let store = filled(4);
        let segments = store.segments().unwrap();
        assert_eq!(
            store.check(),
            Ok(Verified {
                segments: 1,
                entries: 4
            })
        );
        let entries = list(&segments, None, None);
        assert_eq!(entries[0].prev, GENESIS);
        assert_eq!(entries[1].prev, entries[0].hash);
        assert_eq!(entries[0].at, "1970-01-01T00:00:01Z");
        assert_eq!(list(&segments, Some("other"), None), []);
        assert_eq!(list(&segments, None, Some(1_002)).len(), 2);
        // The ledger never holds content: only its hash and size.
        assert!(segments[0].lines[0].contains("\"bytes\":10"));
    }

    #[test]
    fn an_edit_is_found_at_its_entry() {
        let store = filled(4);
        let mut segments = store.segments().unwrap();
        segments[0].lines[1] = segments[0].lines[1].replace("origin/b1", "origin/zz");
        assert_eq!(verify(&segments, None), Err(Tamper::Edited { seq: 2 }));
    }

    #[test]
    fn a_reorder_and_a_deletion_break_the_chain() {
        let store = filled(4);
        let mut swapped = store.segments().unwrap();
        swapped[0].lines.swap(1, 2);
        assert!(matches!(verify(&swapped, None), Err(Tamper::Broken { .. })));
        let mut deleted = store.segments().unwrap();
        deleted[0].lines.remove(1);
        assert_eq!(
            verify(&deleted, None),
            Err(Tamper::Broken { after: 1, found: 3 })
        );
        let mut first = store.segments().unwrap();
        first[0].lines.remove(0);
        assert!(verify(&first, None).is_err());
        let mut garbage = store.segments().unwrap();
        garbage[0].lines.push("not json".into());
        assert!(matches!(
            verify(&garbage, None),
            Err(Tamper::Malformed { .. })
        ));
    }

    #[test]
    fn a_new_segment_keeps_the_last_hash_and_retention_drops_old_ones() {
        let store = Memory::default();
        for n in 0..SEGMENT_ENTRIES as u64 + 1 {
            append(&store, 1_000 + n, u64::MAX, draft("origin/main")).unwrap();
        }
        let segments = store.segments().unwrap();
        assert_eq!(segments.len(), 2);
        let last_of_first: Entry =
            serde_json::from_str(&segments[0].lines[SEGMENT_ENTRIES - 1]).unwrap();
        assert_eq!(segments[1].prev, last_of_first.hash);
        assert!(store.check().is_ok());
        // A missing middle segment is found; a dropped oldest one is not.
        let mut dropped_first = segments.clone();
        dropped_first.remove(0);
        assert!(verify(&dropped_first, store.1.borrow().as_ref()).is_ok());
        for n in 0..SEGMENT_ENTRIES as u64 + 1 {
            append(&store, 10_000_000 + n, 5_000, draft("origin/main")).unwrap();
        }
        let after = store.segments().unwrap();
        assert!(
            after.iter().all(|segment| segment.index != 1),
            "{}",
            after.len()
        );
        assert!(verify(&after, store.1.borrow().as_ref()).is_ok());
        let mut hole = after.clone();
        hole[1].index += 1;
        assert_eq!(
            verify(&hole, None),
            Err(Tamper::MissingSegment {
                index: after[0].index + 1
            })
        );
    }

    #[test]
    fn deleting_the_last_entry_is_found_through_the_anchor() {
        let store = filled(4);
        assert!(store.check().is_ok());
        // The shortened chain is whole by itself; only the anchor tells.
        let mut cut = store.segments().unwrap();
        cut[0].lines.pop();
        assert_eq!(
            verify(&cut, store.1.borrow().as_ref()),
            Err(Tamper::Truncated {
                anchored: 4,
                found: 3
            })
        );
        // Every entry gone, the file removed, is a truncation as well.
        assert_eq!(
            verify(&[], store.1.borrow().as_ref()),
            Err(Tamper::Truncated {
                anchored: 4,
                found: 0
            })
        );
        // A ledger whose anchor was deleted is flagged, an empty one is not.
        assert_eq!(
            verify(&store.segments().unwrap(), None),
            Err(Tamper::Unanchored)
        );
        assert!(verify(&[], None).is_ok());
    }

    #[test]
    fn a_replaced_tail_and_an_interrupted_append_are_told_apart() {
        let store = filled(3);
        // A whole fabricated chain of the same length verifies on its own;
        // the anchor holds the real last hash.
        let other = Memory::default();
        for n in 0..3 {
            append(&other, 7_000 + n, u64::MAX, draft("origin/else")).unwrap();
        }
        assert_eq!(
            verify(&other.segments().unwrap(), store.1.borrow().as_ref()),
            Err(Tamper::Diverged { seq: 3 })
        );
        // An append that wrote its entry and died before the anchor moved
        // leaves the ledger ahead of the anchor, which is not tampering.
        let anchor = store.1.borrow().clone();
        append(&store, 5_000, u64::MAX, draft("origin/late")).unwrap();
        assert!(verify(&store.segments().unwrap(), anchor.as_ref()).is_ok());
    }

    #[test]
    fn a_send_after_a_truncation_does_not_move_the_anchor_over_it() {
        let store = filled(4);
        let anchored = store.1.borrow().clone();
        store.0.borrow_mut()[0].lines.pop();
        append(&store, 8_000, u64::MAX, draft("origin/after")).unwrap();
        assert_eq!(*store.1.borrow(), anchored);
        assert!(store.check().is_err());
    }

    #[test]
    fn a_release_is_recorded_without_its_content() {
        let store = Memory::default();
        let mut released = draft("origin/main");
        released.released = Some(Release {
            approval: "ap-1234abcd".into(),
            findings: vec!["github_token at src/a.rs:3".into()],
        });
        let entry = append(&store, 5, u64::MAX, released).unwrap();
        assert_eq!(entry.released.unwrap().approval, "ap-1234abcd");
        assert!(store.check().is_ok());
    }

    #[test]
    fn times_are_utc() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_781_000_000_000), "2026-06-09T10:13:20Z");
        assert_eq!(rfc3339(951_782_400_000), "2000-02-29T00:00:00Z");
        for ms in [0, 951_782_400_000, 1_781_000_000_000] {
            assert_eq!(parse_rfc3339(&rfc3339(ms)), Some(ms));
        }
        assert_eq!(parse_rfc3339("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("yesterday"), None);
    }
}
