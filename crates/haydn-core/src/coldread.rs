//! The cold read (ADR 0100). Before a ticket or a specification of a
//! feature or a shape is handed off, a fresh reader gets only the document
//! and says what it would build and which criteria it found. Haydn compares
//! that list with the criteria the run recorded, and every missing, extra or
//! reworded one goes back to the author. Whether the reader understood is
//! the reader's report; what differs is computed.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::kinds::WorkKind;

/// What a document is, for deciding whether it needs a cold read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Document {
    /// A technical ticket.
    Ticket,
    /// A specification from the shape playbook.
    Spec,
}

/// A specification is shaped work and always takes a cold read. A ticket
/// takes one when the run is a feature. A bugfix, a refactor, a perf run, a
/// oneliner and a run with no kind need none.
pub fn required(kind: Option<WorkKind>, document: Document) -> bool {
    match document {
        Document::Spec => true,
        Document::Ticket => kind == Some(WorkKind::Feature),
    }
}

/// The hash a packet carries. BRIDGE: this is the review protocol's rule
/// (`protocol::packet_hash`: `sha256:` and the hex digest of the packet
/// bytes), which is in flight on task/review-protocol. When it lands, this
/// one function calls it.
pub fn packet_hash(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

/// What the fresh reader receives: the document, the question, and the hash
/// of both on the `brief` line. The delegation must carry the hash.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Packet {
    pub brief: String,
    pub ask: &'static str,
    pub document: String,
}

const ASK: &str = "Read only the document. Return JSON: {\"build\": \"what you would build, in your own words\", \"criteria\": [{\"id\": \"...\", \"statement\": \"...\"}]} listing every acceptance criterion you found, as written.";

impl Packet {
    pub fn seal(document: &str) -> Self {
        let mut packet = Self {
            brief: String::new(),
            ask: ASK,
            document: document.to_owned(),
        };
        // The hash covers everything else, so it follows the content.
        let bytes = serde_json::to_vec(&packet).unwrap_or_default();
        packet.brief = format!("haydn-packet {}", packet_hash(&bytes));
        packet
    }

    pub fn hash(&self) -> &str {
        self.brief.strip_prefix("haydn-packet ").unwrap_or_default()
    }
}

/// What the reader returned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Returned {
    pub build: String,
    pub criteria: Vec<Line>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub id: String,
    pub statement: String,
}

/// How the reader's list differs from the recorded criteria.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "difference", rename_all = "snake_case")]
pub enum Difference {
    /// A recorded criterion the reader did not find.
    Missing { id: String },
    /// A criterion the reader found that the run does not hold.
    Extra { id: String },
    /// The reader found the identifier with other words.
    Reworded {
        id: String,
        recorded: String,
        read: String,
    },
}

impl Difference {
    /// A short, stable name.
    pub fn key(&self) -> String {
        match self {
            Self::Missing { id } => format!("missing:{id}"),
            Self::Extra { id } => format!("extra:{id}"),
            Self::Reworded { id, .. } => format!("reworded:{id}"),
        }
    }
}

/// Words, not layout: case, runs of whitespace and a final full stop do not
/// make a criterion a different one.
fn same_words(statement: &str) -> String {
    statement
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches('.')
        .to_lowercase()
}

/// The differences between the recorded `(id, statement)` criteria and
/// what the reader found: recorded order first, then the extras.
pub fn compare(recorded: &[(String, String)], returned: &[Line]) -> Vec<Difference> {
    let read: BTreeMap<&str, &str> = returned
        .iter()
        .map(|line| (line.id.as_str(), line.statement.as_str()))
        .collect();
    let mut found = Vec::new();
    for (id, statement) in recorded {
        match read.get(id.as_str()) {
            None => found.push(Difference::Missing { id: id.clone() }),
            Some(heard) if same_words(heard) != same_words(statement) => {
                found.push(Difference::Reworded {
                    id: id.clone(),
                    recorded: statement.clone(),
                    read: (*heard).to_owned(),
                });
            }
            Some(_) => {}
        }
    }
    for line in returned {
        if !recorded.iter().any(|(id, _)| *id == line.id) {
            found.push(Difference::Extra {
                id: line.id.clone(),
            });
        }
    }
    found
}

/// The tag of the note that records a run's document: the ticket or
/// specification its criteria came from, or that it hands off.
pub const DOCUMENT_TAG: &str = "coldread:doc";

/// A document the run recorded, as it stood: its packet hash, what it is
/// and where it was read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registered {
    pub hash: String,
    pub document: Document,
    pub path: String,
}

impl Registered {
    pub fn text(&self) -> String {
        let word = match self.document {
            Document::Ticket => "ticket",
            Document::Spec => "spec",
        };
        format!("{} {word} {}", self.hash, self.path)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, ' ');
        let (hash, word, path) = (parts.next()?, parts.next()?, parts.next()?);
        let document = match word {
            "ticket" => Document::Ticket,
            "spec" => Document::Spec,
            _ => return None,
        };
        Some(Self {
            hash: hash.to_owned(),
            document,
            path: path.to_owned(),
        })
    }
}

/// A recorded document whose cold read is not settled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub document: Registered,
    /// `None` when no cold read of it as it stands was recorded; else the
    /// differences neither fixed nor ruled.
    pub unresolved: Option<Vec<String>>,
}

/// The documents delivery waits for: each recorded document that needs a
/// cold read for this kind of work and has none, or has a read whose
/// differences are neither resolved nor ruled. `read` gives the differences
/// of the latest read of a hash; `ruled` says whether the user accepted the
/// `n`th of them.
pub fn pending(
    kind: Option<WorkKind>,
    documents: &[Registered],
    read: &dyn Fn(&str) -> Option<Vec<String>>,
    ruled: &dyn Fn(&str, usize) -> bool,
) -> Vec<Pending> {
    documents
        .iter()
        .filter(|held| required(kind, held.document))
        .filter_map(|held| {
            let unresolved = match read(&held.hash) {
                None => None,
                Some(differences) => {
                    let accepted: Vec<usize> = (1..=differences.len())
                        .filter(|n| ruled(&held.hash, *n))
                        .collect();
                    let left = unresolved(&differences, &accepted);
                    if left.is_empty() {
                        return None;
                    }
                    Some(left)
                }
            };
            Some(Pending {
                document: held.clone(),
                unresolved,
            })
        })
        .collect()
}

/// The journal tags a cold read uses, for a packet hash.
pub fn read_tag(hash: &str) -> String {
    format!("coldread:{hash}:read")
}

/// The tag of the ruling that accepts the `n`th difference of a read, from
/// 1.
pub fn ruled_tag(hash: &str, n: usize) -> String {
    format!("coldread:{hash}:ruled:{n}")
}

/// What the handoff waits for: the differences nobody has ruled on.
/// `ruled` holds the 1-based numbers of the differences a user's ruling
/// accepted. A difference the author fixed in the document is gone from the
/// next read, which has its own hash.
pub fn unresolved(differences: &[String], ruled: &[usize]) -> Vec<String> {
    differences
        .iter()
        .enumerate()
        .filter(|(at, _)| !ruled.contains(&(at + 1)))
        .map(|(_, key)| key.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorded() -> Vec<(String, String)> {
        vec![
            ("A1".to_owned(), "The list is sorted.".to_owned()),
            ("A2".to_owned(), "An empty list says so.".to_owned()),
            ("A3".to_owned(), "Errors name the file.".to_owned()),
        ]
    }

    fn line(id: &str, statement: &str) -> Line {
        Line {
            id: id.to_owned(),
            statement: statement.to_owned(),
        }
    }

    #[test]
    fn a_reader_that_found_every_criterion_as_written_differs_in_nothing() {
        let read = vec![
            line("A1", "the list is  sorted"),
            line("A2", "An empty list says so."),
            line("A3", "Errors name the file"),
        ];
        assert!(compare(&recorded(), &read).is_empty());
    }

    #[test]
    fn missing_extra_and_reworded_criteria_each_go_back_to_the_author() {
        let read = vec![
            line("A1", "The list is sorted by name."),
            line("A3", "Errors name the file."),
            line("A9", "Something new."),
        ];
        let found = compare(&recorded(), &read);
        assert_eq!(
            found.iter().map(Difference::key).collect::<Vec<_>>(),
            vec!["reworded:A1", "missing:A2", "extra:A9"]
        );
        assert!(
            matches!(&found[0], Difference::Reworded { read, .. } if read.ends_with("by name."))
        );
    }

    #[test]
    fn a_spec_always_takes_a_cold_read_and_a_ticket_only_for_a_feature() {
        assert!(required(Some(WorkKind::Bugfix), Document::Spec));
        assert!(required(None, Document::Spec));
        assert!(required(Some(WorkKind::Feature), Document::Ticket));
        for kind in [
            Some(WorkKind::Bugfix),
            Some(WorkKind::Refactor),
            Some(WorkKind::Perf),
            Some(WorkKind::Oneliner),
            None,
        ] {
            assert!(!required(kind, Document::Ticket), "{kind:?}");
        }
    }

    #[test]
    fn the_packet_carries_the_hash_of_the_document_it_holds() {
        let one = Packet::seal("# Ticket\nA1");
        let again = Packet::seal("# Ticket\nA1");
        let other = Packet::seal("# Ticket\nA2");
        assert_eq!(one, again);
        assert_ne!(one.hash(), other.hash());
        assert!(one.hash().starts_with("sha256:"));
        assert_eq!(one.hash().len(), "sha256:".len() + 64);
        // The hash is the review protocol's rule over the packet without it.
        let mut bare = one.clone();
        bare.brief = String::new();
        assert_eq!(one.hash(), packet_hash(&serde_json::to_vec(&bare).unwrap()));
    }

    fn doc(path: &str, hash: &str, document: Document) -> Registered {
        Registered {
            hash: hash.to_owned(),
            document,
            path: path.to_owned(),
        }
    }

    #[test]
    fn a_recorded_document_round_trips_with_a_path_that_has_spaces() {
        let held = doc("my docs/ticket one.md", "sha256:ab", Document::Spec);
        assert_eq!(Registered::parse(&held.text()), Some(held));
        assert_eq!(Registered::parse("sha256:ab other x"), None);
    }

    #[test]
    fn delivery_waits_for_a_read_of_each_document_the_kind_needs() {
        let ticket = doc("t.md", "h1", Document::Ticket);
        let spec = doc("s.md", "h2", Document::Spec);
        let none = |_: &str| None;
        let never = |_: &str, _: usize| false;
        let feature = Some(WorkKind::Feature);
        let held = pending(feature, &[ticket.clone(), spec.clone()], &none, &never);
        assert_eq!(held.len(), 2);
        assert!(held.iter().all(|pending| pending.unresolved.is_none()));
        // A bugfix needs no cold read of its ticket, but its spec does.
        let held = pending(
            Some(WorkKind::Bugfix),
            &[ticket.clone(), spec.clone()],
            &none,
            &never,
        );
        assert_eq!(
            held.iter()
                .map(|p| p.document.path.as_str())
                .collect::<Vec<_>>(),
            ["s.md"]
        );
        // A clean read settles it; differences hold it until ruled.
        let read = |hash: &str| match hash {
            "h1" => Some(Vec::new()),
            "h2" => Some(vec!["missing:A1".to_owned(), "extra:A9".to_owned()]),
            _ => None,
        };
        let held = pending(feature, &[ticket.clone(), spec.clone()], &read, &never);
        assert_eq!(held.len(), 1);
        assert_eq!(
            held[0].unresolved,
            Some(vec!["missing:A1".to_owned(), "extra:A9".to_owned()])
        );
        let one_ruled = |hash: &str, n: usize| hash == "h2" && n == 1;
        let held = pending(feature, &[ticket.clone(), spec.clone()], &read, &one_ruled);
        assert_eq!(held[0].unresolved, Some(vec!["extra:A9".to_owned()]));
        let all = |_: &str, _: usize| true;
        assert!(pending(feature, &[ticket, spec], &read, &all).is_empty());
    }

    #[test]
    fn a_ruling_settles_only_the_difference_it_names() {
        let differences = vec!["missing:A2".to_owned(), "extra:A9".to_owned()];
        assert_eq!(unresolved(&differences, &[]), differences);
        assert_eq!(unresolved(&differences, &[2]), vec!["missing:A2"]);
        assert!(unresolved(&differences, &[1, 2]).is_empty());
        assert!(unresolved(&[], &[]).is_empty());
    }
}
