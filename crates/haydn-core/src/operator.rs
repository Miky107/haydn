//! The operator's memory, shared by every project (ADR 0071).
//!
//! What crosses projects is never a fact about code. Only three things do:
//! method lessons (corrections tied to no path), qualified instruments (a
//! verifier with its environment, report format and fault patch, carried
//! with the receipt that qualified it), and the counters that say how often
//! each recurred and in which projects. Counters hold project keys, never
//! names.
//!
//! Promotion is automatic and deterministic. An item moves from the projects
//! to the operator level when the same item, by normalized text or identity
//! digest, appears in two or more distinct project keys, and nothing in it
//! names the repository it came from. The rules are here; reading the
//! projects and writing the files is the caller's.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Result;

pub const LESSONS: &str = "lessons.toml";
pub const INSTRUMENTS: &str = "instruments.toml";
pub const COUNTERS: &str = "counters.toml";
pub const REJECTIONS: &str = "rejections.toml";
/// Instruments a project has qualified, kept in its home until they promote.
pub const PROJECT_INSTRUMENTS: &str = "instruments.toml";

/// The most lines a session start adds.
pub const SESSION_LINES: usize = 5;
const LINE_WIDTH: usize = 300;
const FILE_LIMIT: usize = 512 * 1024;

/// A method lesson in the operator's memory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lesson {
    /// A digest of the normalized text.
    pub id: String,
    pub text: String,
    /// File globs evaluated against the project's tree; the lesson applies
    /// where any matches. Without any it applies everywhere.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applies_when: Vec<String>,
}

/// A verifier that a fault proved able to fail, with what it needs to run.
/// Another command builds these; this is the shape they are stored in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct QualifiedInstrument {
    /// The identity digest; set when the instrument is stored.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// The verifier declaration as the policy states it.
    pub verifier: toml::Table,
    /// The environment the verifier needs, as a Containerfile fragment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// The report format the verifier's output is read as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_format: Option<String>,
    /// The patch that makes the verifier fail, which qualified it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault_patch: Option<String>,
    pub qualification: Qualification,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applies_when: Vec<String>,
}

/// The receipt that qualified an instrument.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Qualification {
    pub receipt: String,
}

/// The fields of a verifier declaration that name a project's own things.
const LOCAL_VERIFIER_FIELDS: &[&str] = &["id", "criterion", "path_prefixes"];

impl QualifiedInstrument {
    /// The digest that names this instrument in every project: its
    /// declaration without the fields local to a project, its environment,
    /// its report format and its fault patch.
    pub fn identity(&self) -> String {
        let mut verifier = self.verifier.clone();
        for field in LOCAL_VERIFIER_FIELDS {
            verifier.remove(*field);
        }
        let canonical = toml::to_string(&verifier).unwrap_or_default();
        let mut digest = Sha256::new();
        for part in [
            Some(canonical.as_str()),
            self.environment.as_deref(),
            self.report_format.as_deref(),
            self.fault_patch.as_deref(),
        ] {
            let part = part.unwrap_or("");
            digest.update(format!("{}:", part.len()));
            digest.update(part.as_bytes());
        }
        hex(&digest.finalize())
    }

    /// Every text the instrument carries, for the checks before it crosses.
    fn texts(&self) -> Vec<String> {
        let mut texts = vec![toml::to_string(&self.verifier).unwrap_or_default()];
        texts.extend(self.environment.clone());
        texts.extend(self.report_format.clone());
        texts.extend(self.fault_patch.clone());
        texts
    }
}

/// What kind of item a counter or a rejection is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Item {
    Lesson,
    Instrument,
}

/// How often an item recurred, and in which projects. Keys only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Counter {
    pub kind: Item,
    pub id: String,
    pub keys: Vec<String>,
}

/// Why an item did not cross.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The text holds a path that exists in the repository it came from.
    Path,
    /// The text holds the repository's name.
    RepositoryName,
    /// The text holds a remote URL.
    RemoteUrl,
}

/// An item that appeared in two projects and was refused, by digest alone:
/// what was refused is not kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rejection {
    pub kind: Item,
    pub id: String,
    pub reason: Reason,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LessonsFile {
    #[serde(default)]
    lesson: Vec<Lesson>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstrumentsFile {
    #[serde(default)]
    instrument: Vec<QualifiedInstrument>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CountersFile {
    #[serde(default)]
    counter: Vec<Counter>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RejectionsFile {
    #[serde(default)]
    rejected: Vec<Rejection>,
}

/// The four files of the operator's memory, as text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Texts {
    pub lessons: Option<String>,
    pub instruments: Option<String>,
    pub counters: Option<String>,
    pub rejections: Option<String>,
}

/// The operator's memory.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Memory {
    pub lessons: Vec<Lesson>,
    pub instruments: Vec<QualifiedInstrument>,
    pub counters: Vec<Counter>,
    pub rejections: Vec<Rejection>,
}

fn read<T: Default + for<'a> Deserialize<'a>>(text: &Option<String>, label: &str) -> Result<T> {
    match text {
        None => Ok(T::default()),
        Some(text) if text.len() > FILE_LIMIT => Err(format!("{label} exceeds 512 KiB").into()),
        Some(text) => Ok(toml::from_str(text).map_err(|error| format!("{label}: {error}"))?),
    }
}

impl Memory {
    pub fn parse(texts: &Texts) -> Result<Self> {
        Ok(Self {
            lessons: read::<LessonsFile>(&texts.lessons, LESSONS)?.lesson,
            instruments: read::<InstrumentsFile>(&texts.instruments, INSTRUMENTS)?.instrument,
            counters: read::<CountersFile>(&texts.counters, COUNTERS)?.counter,
            rejections: read::<RejectionsFile>(&texts.rejections, REJECTIONS)?.rejected,
        })
    }

    /// The files, each only when it has something to say.
    pub fn render(&self) -> Result<Texts> {
        fn text<T: Serialize>(empty: bool, value: &T) -> Result<Option<String>> {
            Ok((!empty).then(|| toml::to_string(value)).transpose()?)
        }
        Ok(Texts {
            lessons: text(
                self.lessons.is_empty(),
                &LessonsFile {
                    lesson: self.lessons.clone(),
                },
            )?,
            instruments: text(
                self.instruments.is_empty(),
                &InstrumentsFile {
                    instrument: self.instruments.clone(),
                },
            )?,
            counters: text(
                self.counters.is_empty(),
                &CountersFile {
                    counter: self.counters.clone(),
                },
            )?,
            rejections: text(
                self.rejections.is_empty(),
                &RejectionsFile {
                    rejected: self.rejections.clone(),
                },
            )?,
        })
    }

    /// How many projects have met an item.
    pub fn recurrence(&self, kind: Item, id: &str) -> usize {
        self.counters
            .iter()
            .find(|counter| counter.kind == kind && counter.id == id)
            .map_or(0, |counter| counter.keys.len())
    }

    fn count(&mut self, kind: Item, id: &str, keys: &BTreeSet<&str>) {
        let index = match self
            .counters
            .iter()
            .position(|counter| counter.kind == kind && counter.id == id)
        {
            Some(index) => index,
            None => {
                self.counters.push(Counter {
                    kind,
                    id: id.to_owned(),
                    keys: Vec::new(),
                });
                self.counters.len() - 1
            }
        };
        let counter = &mut self.counters[index];
        for key in keys {
            if !counter.keys.iter().any(|known| known == key) {
                counter.keys.push((*key).to_owned());
            }
        }
        counter.keys.sort();
    }

    fn settled(&self, kind: Item, id: &str) -> bool {
        let kept = match kind {
            Item::Lesson => self.lessons.iter().any(|lesson| lesson.id == id),
            Item::Instrument => self.instruments.iter().any(|item| item.id == id),
        };
        kept || self
            .rejections
            .iter()
            .any(|rejection| rejection.kind == kind && rejection.id == id)
    }
}

/// What the repository a project came from contains, read on this device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// The repository's directory name.
    pub name: String,
    /// Every tracked path.
    pub tracked: BTreeSet<String>,
    /// Every remote URL.
    pub remotes: Vec<String>,
}

/// A lesson one project holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub text: String,
    pub applies_when: Vec<String>,
}

/// What one project offers the operator's memory.
#[derive(Clone, Debug)]
pub struct Project {
    pub key: String,
    /// The key is a root commit, the same in every clone. A key derived from
    /// a directory does not identify the project, so it does not count.
    pub countable: bool,
    /// `None` when the repository cannot be read on this device now; its
    /// items wait.
    pub facts: Option<Facts>,
    pub lessons: Vec<Candidate>,
    pub instruments: Vec<QualifiedInstrument>,
    /// What the project's own history says of the notes it served, by note
    /// id: `true` when later commits reinforced one and none contradicted
    /// it, `false` when one was contradicted. A note served with no verdict
    /// either way is absent: neutral is not negative.
    pub outcomes: BTreeMap<String, bool>,
}

/// What one pass did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub promoted: Vec<(Item, String)>,
    pub rejected: Vec<(Item, String, Reason)>,
    /// Items in two projects that wait for a repository to be readable.
    pub deferred: usize,
    /// Lessons that would pass the operator's budget. They are not settled:
    /// each is tried again once there is room.
    pub over_budget: Vec<String>,
    /// The lessons' size after the pass crossed 80% of the budget.
    pub warning: Option<String>,
}

/// The characters the operator's lessons hold, which the budget counts.
pub fn lesson_chars(memory: &Memory) -> usize {
    memory
        .lessons
        .iter()
        .map(|lesson| lesson.text.chars().count())
        .sum()
}

/// The qualified instruments a project's home holds, from its
/// [`PROJECT_INSTRUMENTS`] file.
pub fn parse_held(text: &str) -> Result<Vec<QualifiedInstrument>> {
    Ok(read::<InstrumentsFile>(&Some(text.to_owned()), PROJECT_INSTRUMENTS)?.instrument)
}

/// The text of a lesson as it is compared: lowercase, whitespace collapsed,
/// without a final full stop.
pub fn normalize(text: &str) -> String {
    let lowered = text.to_lowercase();
    let words: Vec<&str> = lowered.split_whitespace().collect();
    words.join(" ").trim_end_matches('.').to_owned()
}

/// The id of a lesson: a digest of its normalized text.
pub fn lesson_id(text: &str) -> String {
    hex(&Sha256::digest(normalize(text).as_bytes()))
}

fn hex(digest: &[u8]) -> String {
    digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Why `text` may not leave the repository `facts` describes, if it may not.
pub fn refusal(text: &str, facts: &Facts) -> Option<Reason> {
    let lowered = text.to_lowercase();
    if has_remote(text, &facts.remotes) {
        return Some(Reason::RemoteUrl);
    }
    if facts.name.chars().count() >= 3 && lowered.contains(&facts.name.to_lowercase()) {
        return Some(Reason::RepositoryName);
    }
    if tokens(text).any(|token| names_a_path(token, &facts.tracked)) {
        return Some(Reason::Path);
    }
    None
}

fn has_remote(text: &str, remotes: &[String]) -> bool {
    // The address without its scheme, user and `.git`: how people write it.
    let bare = |url: &str| {
        let url = url.trim().trim_end_matches('/').trim_end_matches(".git");
        let url = url.split_once("://").map_or(url, |(_, rest)| rest);
        url.split_once('@')
            .map_or(url, |(_, rest)| rest)
            .to_lowercase()
    };
    let lowered = text.to_lowercase();
    remotes
        .iter()
        .map(|remote| bare(remote))
        .filter(|remote| !remote.is_empty())
        .any(|remote| lowered.contains(&remote))
        || text.contains("://")
        || tokens(text).any(|token| {
            // user@host:path, as Git writes an SSH remote.
            token
                .split_once('@')
                .is_some_and(|(user, rest)| !user.is_empty() && rest.contains(':'))
        })
}

fn tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || "`'\"()[]{}<>,;".contains(c))
        .map(|token| token.trim_end_matches(['.', ':', '!', '?']))
        .filter(|token| !token.is_empty())
}

fn names_a_path(token: &str, tracked: &BTreeSet<String>) -> bool {
    // A patch writes `a/PATH` and `b/PATH` for the two sides.
    let token = token.trim_start_matches("./");
    [
        Some(token),
        token.strip_prefix("a/"),
        token.strip_prefix("b/"),
    ]
    .into_iter()
    .flatten()
    .any(|token| names_a_tracked_path(token, tracked))
}

fn names_a_tracked_path(token: &str, tracked: &BTreeSet<String>) -> bool {
    let file_like = token.contains('/')
        || token
            .find('.')
            .is_some_and(|dot| dot > 0 && dot + 1 < token.len());
    if !file_like {
        return false;
    }
    let directory = format!("{}/", token.trim_end_matches('/'));
    tracked.contains(token)
        || tracked.iter().any(|path| path.starts_with(&directory))
        || (!token.contains('/')
            && tracked
                .iter()
                .any(|path| path.rsplit('/').next() == Some(token)))
}

/// Whether `globs` select anything of `tracked`; no glob selects everything.
pub fn applies(globs: &[String], tracked: &[String]) -> bool {
    globs.is_empty()
        || globs
            .iter()
            .any(|glob| tracked.iter().any(|path| glob_matches(glob, path)))
}

/// A glob against a path: `*` and `?` stay within a path segment, `**` crosses
/// them. A glob without a `/` matches a file name at any depth.
pub fn glob_matches(glob: &str, path: &str) -> bool {
    fn go(glob: &[u8], text: &[u8]) -> bool {
        match glob.split_first() {
            None => text.is_empty(),
            Some((b'*', rest)) if rest.first() == Some(&b'*') => {
                let rest = rest[1..].strip_prefix(b"/").unwrap_or(&rest[1..]);
                (0..=text.len()).any(|skip| go(rest, &text[skip..]))
            }
            Some((b'*', rest)) => {
                let limit = text.iter().position(|b| *b == b'/').unwrap_or(text.len());
                (0..=limit).any(|skip| go(rest, &text[skip..]))
            }
            Some((b'?', rest)) => text
                .split_first()
                .is_some_and(|(byte, tail)| *byte != b'/' && go(rest, tail)),
            Some((byte, rest)) => text
                .split_first()
                .is_some_and(|(next, tail)| next == byte && go(rest, tail)),
        }
    }
    let target = if glob.contains('/') {
        path
    } else {
        path.rsplit('/').next().unwrap_or(path)
    };
    go(glob.as_bytes(), target.as_bytes())
}

/// One promotion pass over every project this device knows. Counters grow
/// with every sighting; an item crosses when it has been seen in two or more
/// countable projects and no source repository forbids it.
pub fn sync(memory: &mut Memory, projects: &[Project], budget: usize) -> Report {
    let mut report = Report::default();
    let mut lessons: BTreeMap<String, Vec<(&Project, &Candidate)>> = BTreeMap::new();
    let mut instruments: BTreeMap<String, Vec<(&Project, &QualifiedInstrument)>> = BTreeMap::new();
    for project in projects {
        for candidate in &project.lessons {
            lessons
                .entry(lesson_id(&candidate.text))
                .or_default()
                .push((project, candidate));
        }
        for instrument in &project.instruments {
            instruments
                .entry(instrument.identity())
                .or_default()
                .push((project, instrument));
        }
    }
    for (id, sources) in lessons {
        let keys = countable_keys(sources.iter().map(|(project, _)| *project));
        memory.count(Item::Lesson, &id, &keys);
        if memory.settled(Item::Lesson, &id)
            || !crate::memory::promotion_ready(keys.len(), reinforced(&sources))
        {
            continue;
        }
        let text = &sources[0].1.text;
        let facts: Vec<Option<&Facts>> = sources
            .iter()
            .map(|(project, _)| project.facts.as_ref())
            .collect();
        match decide(&[text.as_str()], &facts) {
            Decision::Refuse(reason) => {
                reject(memory, &mut report, Item::Lesson, id, reason);
            }
            Decision::Wait => report.deferred += 1,
            Decision::Cross => {
                let text = text.trim().to_owned();
                let adding = text.chars().count();
                if let crate::memory::Budget::Refuse { .. } =
                    crate::memory::budget(lesson_chars(memory), adding, budget)
                {
                    report.over_budget.push(id);
                    continue;
                }
                memory.lessons.push(Lesson {
                    id: id.clone(),
                    text,
                    applies_when: union(sources.iter().map(|(_, c)| c.applies_when.as_slice())),
                });
                report.promoted.push((Item::Lesson, id));
            }
        }
    }
    for (id, sources) in instruments {
        let keys = countable_keys(sources.iter().map(|(project, _)| *project));
        memory.count(Item::Instrument, &id, &keys);
        if memory.settled(Item::Instrument, &id) || keys.len() < 2 {
            continue;
        }
        let record: Vec<(&QualifiedInstrument, Option<&Facts>)> = sources
            .iter()
            .map(|(project, instrument)| (*instrument, project.facts.as_ref()))
            .collect();
        match promote_instrument(memory, &record) {
            Decision::Refuse(reason) => {
                reject(memory, &mut report, Item::Instrument, id, reason);
            }
            Decision::Wait => report.deferred += 1,
            Decision::Cross => report.promoted.push((Item::Instrument, id)),
        }
    }
    let held = lesson_chars(memory);
    if let crate::memory::Budget::Warn { projected, limit } = crate::memory::budget(held, 0, budget)
    {
        report.warning = Some(format!(
            "the operator's lessons hold {projected} of {limit} characters"
        ));
    }
    report
}

/// In how many projects a lesson was reinforced, when any project's history
/// says anything of it; `None` otherwise, and recurrence decides.
fn reinforced(sources: &[(&Project, &Candidate)]) -> Option<usize> {
    let verdicts: Vec<Option<bool>> = sources
        .iter()
        .filter(|(project, _)| project.countable)
        .map(|(project, candidate)| {
            project
                .outcomes
                .get(&crate::memory::note_id(&candidate.text, &[]))
                .copied()
        })
        .collect();
    verdicts.iter().any(Option::is_some).then(|| {
        verdicts
            .iter()
            .filter(|verdict| **verdict == Some(true))
            .count()
    })
}

/// Promote one qualified instrument that two or more projects hold: the
/// `sources` are those holders, each with the facts of its repository. The
/// instrument is stored when none of them forbids it. The first record is
/// the one kept.
pub fn promote_instrument(
    memory: &mut Memory,
    sources: &[(&QualifiedInstrument, Option<&Facts>)],
) -> Decision {
    let Some((first, _)) = sources.first() else {
        return Decision::Wait;
    };
    let texts: Vec<String> = sources.iter().flat_map(|(item, _)| item.texts()).collect();
    let facts: Vec<Option<&Facts>> = sources.iter().map(|(_, facts)| *facts).collect();
    let decision = decide(
        &texts.iter().map(String::as_str).collect::<Vec<_>>(),
        &facts,
    );
    if decision == Decision::Cross {
        let mut stored = (*first).clone();
        stored.id = stored.identity();
        stored.applies_when = union(sources.iter().map(|(item, _)| item.applies_when.as_slice()));
        memory.instruments.push(stored);
    }
    decision
}

/// What the checks before crossing conclude.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Cross,
    Refuse(Reason),
    /// A source repository cannot be read on this device now.
    Wait,
}

fn decide(texts: &[&str], facts: &[Option<&Facts>]) -> Decision {
    for facts in facts.iter().flatten() {
        if let Some(reason) = texts.iter().find_map(|text| refusal(text, facts)) {
            return Decision::Refuse(reason);
        }
    }
    if facts.iter().any(Option::is_none) {
        Decision::Wait
    } else {
        Decision::Cross
    }
}

fn reject(memory: &mut Memory, report: &mut Report, kind: Item, id: String, reason: Reason) {
    memory.rejections.push(Rejection {
        kind,
        id: id.clone(),
        reason,
    });
    report.rejected.push((kind, id, reason));
}

fn countable_keys<'a>(projects: impl Iterator<Item = &'a Project>) -> BTreeSet<&'a str> {
    projects
        .filter(|project| project.countable)
        .map(|project| project.key.as_str())
        .collect()
}

/// The globs of every source; none when any source applies everywhere.
fn union<'a>(globs: impl Iterator<Item = &'a [String]>) -> Vec<String> {
    let mut all = BTreeSet::new();
    for item in globs {
        if item.is_empty() {
            return Vec::new();
        }
        all.extend(item.iter().cloned());
    }
    all.into_iter().collect()
}

/// The lines a session start adds: the operator's lessons that apply to a
/// project whose tracked files are `tracked`, the most recurrent first, at
/// most [`SESSION_LINES`].
pub fn session_lines(memory: &Memory, tracked: &[String]) -> Vec<String> {
    let mut applicable: Vec<(usize, &Lesson)> = memory
        .lessons
        .iter()
        .filter(|lesson| applies(&lesson.applies_when, tracked))
        .map(|lesson| (memory.recurrence(Item::Lesson, &lesson.id), lesson))
        .collect();
    applicable.sort_by(|(a, left), (b, right)| b.cmp(a).then_with(|| left.id.cmp(&right.id)));
    applicable
        .into_iter()
        .take(SESSION_LINES)
        .map(|(seen, lesson)| {
            let text: String = lesson.text.split_whitespace().collect::<Vec<_>>().join(" ");
            let text: String = text.chars().take(LINE_WIDTH).collect();
            format!("haydn lesson (seen in {seen} projects): {text}")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(name: &str, tracked: &[&str], remotes: &[&str]) -> Facts {
        Facts {
            name: name.to_owned(),
            tracked: tracked.iter().map(|path| (*path).to_owned()).collect(),
            remotes: remotes.iter().map(|url| (*url).to_owned()).collect(),
        }
    }

    fn project(key: &str, facts: Option<Facts>, lessons: &[&str]) -> Project {
        Project {
            key: key.to_owned(),
            countable: true,
            facts,
            lessons: lessons
                .iter()
                .map(|text| Candidate {
                    text: (*text).to_owned(),
                    applies_when: Vec::new(),
                })
                .collect(),
            instruments: Vec::new(),
            outcomes: BTreeMap::new(),
        }
    }

    fn plain() -> Facts {
        facts("alpha", &["src/lib.rs", "Cargo.toml"], &[])
    }

    const LESSON: &str = "Write the failing check before the change.";

    #[test]
    fn a_lesson_crosses_when_two_projects_hold_it_and_counts_both_keys() {
        let mut memory = Memory::default();
        let report = sync(
            &mut memory,
            &[
                project("k1", Some(plain()), &[LESSON]),
                project(
                    "k2",
                    Some(facts("beta", &["main.py"], &[])),
                    &["write the FAILING check before the change"],
                ),
            ],
            usize::MAX,
        );
        assert_eq!(report.promoted.len(), 1);
        assert_eq!(memory.lessons.len(), 1);
        let id = &memory.lessons[0].id;
        assert_eq!(memory.recurrence(Item::Lesson, id), 2);
        assert_eq!(memory.counters[0].keys, ["k1", "k2"]);
        // A second pass changes nothing.
        let before = memory.clone();
        assert_eq!(
            sync(
                &mut memory,
                &[
                    project("k1", Some(plain()), &[LESSON]),
                    project("k2", Some(plain()), &[LESSON])
                ],
                usize::MAX
            ),
            Report::default()
        );
        assert_eq!(memory, before);
    }

    #[test]
    fn one_project_is_not_enough_and_a_directory_key_does_not_count() {
        let mut memory = Memory::default();
        let mut second = project("dir-1", Some(plain()), &[LESSON]);
        second.countable = false;
        let report = sync(
            &mut memory,
            &[project("k1", Some(plain()), &[LESSON]), second],
            usize::MAX,
        );
        assert_eq!(report, Report::default());
        assert!(memory.lessons.is_empty());
        assert_eq!(memory.counters[0].keys, ["k1"]);
    }

    #[test]
    fn a_lesson_that_names_the_repository_is_refused_and_the_reason_is_kept() {
        let cases = [
            ("Run src/lib.rs first.", Reason::Path),
            ("Edit Cargo.toml before the tests.", Reason::Path),
            ("Keep lib.rs small.", Reason::Path),
            ("Never push to alpha directly.", Reason::RepositoryName),
            (
                "Mirror https://example.com/x before you start.",
                Reason::RemoteUrl,
            ),
            ("Fetch from git@host:org/thing first.", Reason::RemoteUrl),
        ];
        for (text, reason) in cases {
            let mut memory = Memory::default();
            let report = sync(
                &mut memory,
                &[
                    project("k1", Some(plain()), &[text]),
                    project("k2", Some(facts("beta", &[], &[])), &[text]),
                ],
                usize::MAX,
            );
            assert_eq!(report.rejected.len(), 1, "{text}");
            assert_eq!(report.rejected[0].2, reason, "{text}");
            assert!(memory.lessons.is_empty());
            assert_eq!(memory.rejections[0].reason, reason);
            let rendered = memory.render().unwrap();
            assert!(
                !rendered.rejections.unwrap().contains("lib.rs"),
                "text is not kept"
            );
        }
    }

    #[test]
    fn plain_words_and_the_remote_of_the_repository_are_told_apart() {
        let with_remote = facts("alpha", &["tests/a.rs"], &["https://host/o/alpha.git"]);
        assert_eq!(
            refusal("Run the tests and the docs checks.", &with_remote),
            None
        );
        assert_eq!(
            refusal("Use host/o/alpha for it.", &with_remote),
            Some(Reason::RemoteUrl)
        );
        assert_eq!(
            refusal("See tests/ for the cases.", &with_remote),
            Some(Reason::Path)
        );
        assert_eq!(refusal("e.g. like this", &with_remote), None);
    }

    #[test]
    fn an_unreadable_source_makes_the_item_wait_without_a_verdict() {
        let mut memory = Memory::default();
        let report = sync(
            &mut memory,
            &[
                project("k1", Some(plain()), &[LESSON]),
                project("k2", None, &[LESSON]),
            ],
            usize::MAX,
        );
        assert_eq!(report.deferred, 1);
        assert!(memory.lessons.is_empty() && memory.rejections.is_empty());
        let report = sync(
            &mut memory,
            &[
                project("k1", Some(plain()), &[LESSON]),
                project("k2", Some(plain()), &[LESSON]),
            ],
            usize::MAX,
        );
        assert_eq!(report.promoted.len(), 1);
    }

    #[test]
    fn globs_select_files_without_knowing_a_language() {
        let tracked = ["Cargo.toml".to_owned(), "src/app/main.py".to_owned()];
        assert!(applies(&[], &tracked));
        assert!(applies(&["Cargo.toml".into()], &tracked));
        assert!(applies(&["*.py".into()], &tracked));
        assert!(applies(&["src/**/*.py".into()], &tracked));
        assert!(applies(&["src/*/main.py".into()], &tracked));
        assert!(!applies(&["*.rs".into()], &tracked));
        assert!(!applies(&["src/*.py".into()], &tracked));
        assert!(!applies(
            &["go.mod".into(), "package.json".into()],
            &tracked
        ));
        assert!(glob_matches("ma?n.py", "src/main.py"));
    }

    #[test]
    fn a_lesson_applies_where_any_of_its_globs_match_and_keeps_the_widest() {
        let mut one = project("k1", Some(plain()), &[LESSON]);
        one.lessons[0].applies_when = vec!["*.rs".into()];
        let mut two = project("k2", Some(plain()), &[LESSON]);
        two.lessons[0].applies_when = vec!["Cargo.toml".into()];
        let mut memory = Memory::default();
        sync(&mut memory, &[one.clone(), two], usize::MAX);
        assert_eq!(memory.lessons[0].applies_when, ["*.rs", "Cargo.toml"]);
        let mut anywhere = project("k2", Some(plain()), &[LESSON]);
        anywhere.lessons[0].applies_when.clear();
        let mut memory = Memory::default();
        sync(&mut memory, &[one, anywhere], usize::MAX);
        assert!(memory.lessons[0].applies_when.is_empty());
    }

    #[test]
    fn a_session_hears_at_most_five_applicable_lessons_the_most_recurrent_first() {
        let mut memory = Memory::default();
        for number in 0..7 {
            let id = format!("{number:02}");
            memory.lessons.push(Lesson {
                id: id.clone(),
                text: format!("Lesson number {number}."),
                applies_when: if number == 6 {
                    vec!["*.go".into()]
                } else {
                    Vec::new()
                },
            });
            let keys: Vec<String> = (0..=number).map(|key| format!("k{key}")).collect();
            memory.counters.push(Counter {
                kind: Item::Lesson,
                id,
                keys,
            });
        }
        let tracked = ["Cargo.toml".to_owned()];
        let lines = session_lines(&memory, &tracked);
        assert_eq!(lines.len(), 5);
        assert!(lines[0].contains("seen in 6 projects") && lines[0].contains("number 5"));
        assert!(lines.iter().all(|line| !line.contains("number 6")));
        assert!(session_lines(&Memory::default(), &tracked).is_empty());
        assert_eq!(session_lines(&memory, &["main.go".to_owned()]).len(), 5);
    }

    fn instrument(fault: &str) -> QualifiedInstrument {
        let mut verifier = toml::Table::new();
        verifier.insert("id".into(), "unit".into());
        verifier.insert("stage".into(), "verify".into());
        verifier.insert(
            "argv".into(),
            toml::Value::Array(vec!["tool".into(), "check".into()]),
        );
        QualifiedInstrument {
            verifier,
            environment: Some("RUN install-tool\n".into()),
            report_format: Some("junit".into()),
            fault_patch: Some(fault.to_owned()),
            qualification: Qualification {
                receipt: "r1".into(),
            },
            ..QualifiedInstrument::default()
        }
    }

    #[test]
    fn reinforcement_decides_a_lesson_when_history_has_a_verdict_and_recurrence_when_not() {
        let text = "Read the failing test first.";
        let id = crate::memory::note_id(text, &[]);
        let mut one = project("k1", Some(plain()), &[text]);
        let mut two = project("k2", Some(facts("beta", &[], &[])), &[text]);
        // No verdict anywhere: two projects are enough.
        let mut memory = Memory::default();
        assert_eq!(
            sync(&mut memory, &[one.clone(), two.clone()], usize::MAX)
                .promoted
                .len(),
            1
        );
        // One project's history reinforced it and the other's contradicted it:
        // recurrence alone no longer promotes.
        one.outcomes.insert(id.clone(), true);
        two.outcomes.insert(id.clone(), false);
        let mut memory = Memory::default();
        let report = sync(&mut memory, &[one.clone(), two.clone()], usize::MAX);
        assert_eq!((report.promoted.len(), memory.lessons.len()), (0, 0));
        // Reinforced in both, it crosses.
        two.outcomes.insert(id, true);
        let report = sync(&mut memory, &[one, two], usize::MAX);
        assert_eq!(report.promoted.len(), 1);
    }

    #[test]
    fn a_lesson_past_the_operators_budget_waits_and_the_pass_warns_near_it() {
        let text = "Read the failing test first.";
        let size = text.chars().count();
        let one = project("k1", Some(plain()), &[text]);
        let two = project("k2", Some(facts("beta", &[], &[])), &[text]);
        let mut memory = Memory::default();
        let report = sync(&mut memory, &[one.clone(), two.clone()], size - 1);
        assert_eq!(
            (memory.lessons.len(), report.over_budget.len()),
            (0, 1),
            "{report:?}"
        );
        // It is not settled: with room the next pass promotes it.
        let report = sync(&mut memory, &[one.clone(), two.clone()], size + 100);
        assert_eq!((report.promoted.len(), report.over_budget.len()), (1, 0));
        assert!(report.warning.is_none());
        // At 80% the pass says so.
        let report = sync(&mut memory, &[one, two], size + 2);
        assert!(report.warning.unwrap().contains("characters"));
    }

    #[test]
    fn an_instrument_has_one_identity_in_every_project() {
        let mut other = instrument("flip a comparison");
        other.verifier.insert("id".into(), "another-name".into());
        other
            .verifier
            .insert("criterion".into(), "CONTRIBUTING.md".into());
        assert_eq!(instrument("flip a comparison").identity(), other.identity());
        assert_ne!(
            instrument("flip a comparison").identity(),
            instrument("drop a call").identity()
        );
    }

    #[test]
    fn an_instrument_crosses_by_identity_and_round_trips_through_its_file() {
        let mut one = project("k1", Some(plain()), &[]);
        one.instruments = vec![instrument("flip a comparison")];
        let mut two = project("k2", Some(facts("beta", &[], &[])), &[]);
        two.instruments = vec![instrument("flip a comparison")];
        let mut memory = Memory::default();
        let report = sync(&mut memory, &[one, two], usize::MAX);
        assert_eq!(report.promoted.len(), 1);
        let stored = &memory.instruments[0];
        assert_eq!(stored.id, stored.identity());
        let texts = memory.render().unwrap();
        assert_eq!(Memory::parse(&texts).unwrap(), memory);
        assert!(texts.counters.unwrap().contains("k2"));
    }

    #[test]
    fn an_instrument_whose_patch_names_a_path_of_its_source_is_refused() {
        let mut one = project("k1", Some(plain()), &[]);
        one.instruments = vec![instrument("--- a/src/lib.rs\n+++ b/src/lib.rs\n")];
        let mut two = project("k2", Some(facts("beta", &[], &[])), &[]);
        two.instruments = one.instruments.clone();
        let mut memory = Memory::default();
        let report = sync(&mut memory, &[one, two], usize::MAX);
        assert_eq!(report.rejected[0].2, Reason::Path);
        assert!(memory.instruments.is_empty());
    }

    #[test]
    fn a_file_with_an_unknown_field_is_refused_and_a_missing_one_is_empty() {
        let texts = Texts {
            lessons: Some("[[lesson]]\nid = \"a\"\ntext = \"t\"\nextra = 1\n".into()),
            ..Texts::default()
        };
        assert!(Memory::parse(&texts).is_err());
        assert_eq!(Memory::parse(&Texts::default()).unwrap(), Memory::default());
    }
}
