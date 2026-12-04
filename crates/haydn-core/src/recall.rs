//! Recall (ADR 0086): catching up on a project from what Haydn recorded and
//! what Git says. Everything here is a pure value: the tag of a thread, the
//! topic filter, the window, the ranking of recurring problems and the rule
//! that decides when a summary taken from a transcript is confirmed. The
//! coordinator gathers the facts at the edge and applies these.
//!
//! Nothing in this module reads a model's opinion, a transcript, or a
//! provider. A thread's tag is computed from run state, publish records and
//! Git, so two readers of the same records agree.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use crate::Result;

/// How far back a recall looks when it is not told.
pub const DEFAULT_WINDOW: &str = "7d";
/// The most problems and capsule bullets a brief holds.
pub const PROBLEMS: usize = 5;
pub const CAPSULE: usize = 5;

/// Where a thread stands. Exactly one holds, and the order of the variants
/// is the order the rules are tried in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Tag {
    /// A later commit on the default branch undid the change.
    Reverted,
    /// The default branch took the change in.
    Merged,
    /// A published change is open.
    OpenPr,
    /// Passing receipts on a working copy that no commit holds.
    VerifiedUncommitted,
    /// The work has commits or edits and no published change.
    InFlight,
    /// A run that has not edited anything yet.
    Planned,
}

impl Tag {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reverted => "reverted",
            Self::Merged => "merged",
            Self::OpenPr => "open_pr",
            Self::VerifiedUncommitted => "verified_uncommitted",
            Self::InFlight => "in_flight",
            Self::Planned => "planned",
        }
    }

    /// The word a count of threads uses.
    pub fn plural(self) -> &'static str {
        match self {
            Self::Reverted => "reverted",
            Self::Merged => "merged",
            Self::OpenPr => "open PR",
            Self::VerifiedUncommitted => "verified, uncommitted",
            Self::InFlight => "in flight",
            Self::Planned => "planned",
        }
    }
}

/// What the records and Git say about one thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// A later commit on the default branch reverts the change.
    pub reverted: bool,
    /// The change's head is reachable from the default branch, or the
    /// default branch holds its whole diff in one commit or its verified tree.
    pub merged: bool,
    /// A published change record names a pull request that is not merged.
    pub published: bool,
    /// Commits the default branch does not hold.
    pub ahead: u32,
    /// The working copy differs from HEAD.
    pub dirty: bool,
    /// A passing receipt is on exactly the working copy as it stands.
    pub verified_working_tree: bool,
}

/// The one tag of a thread.
pub fn tag(facts: &Facts) -> Tag {
    if facts.reverted {
        Tag::Reverted
    } else if facts.merged {
        Tag::Merged
    } else if facts.published {
        Tag::OpenPr
    } else if facts.dirty && facts.verified_working_tree {
        Tag::VerifiedUncommitted
    } else if facts.ahead > 0 || facts.dirty {
        Tag::InFlight
    } else {
        Tag::Planned
    }
}

/// The number of a change reference: `owner/repo#12`, `#12`, `12` or a URL
/// that ends in `/pull/12`.
pub fn change_number(change: &str) -> Option<u64> {
    let tail = change
        .rsplit_once('#')
        .map(|(_, number)| number)
        .or_else(|| change.rsplit_once("/pull/").map(|(_, number)| number))
        .unwrap_or(change);
    let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|number| *number > 0)
}

/// The tag as the brief writes it: `[merged #12]`, `[open PR #12]`,
/// `[in flight BRANCH]`, `[verified, uncommitted]`, `[reverted #12]` or
/// `[planned, not started]`.
pub fn label(tag: Tag, change: Option<&str>, branch: Option<&str>) -> String {
    let number = change
        .and_then(change_number)
        .map(|number| format!(" #{number}"))
        .unwrap_or_default();
    match tag {
        Tag::Merged => format!("[merged{number}]"),
        Tag::Reverted => format!("[reverted{number}]"),
        Tag::OpenPr => format!("[open PR{number}]"),
        Tag::InFlight => match branch {
            Some(branch) => format!("[in flight {branch}]"),
            None => "[in flight]".to_owned(),
        },
        Tag::VerifiedUncommitted => "[verified, uncommitted]".to_owned(),
        Tag::Planned => "[planned, not started]".to_owned(),
    }
}

/// A duration such as `36h`, `7d` or `2w`, in milliseconds. Minutes are `m`.
pub fn duration(text: &str) -> Result<u64> {
    let bad = || format!("{text:?} is not a duration; use a number and h, d or w, such as 7d");
    let text = text.trim();
    let unit = text.chars().last().ok_or_else(bad)?;
    let number: u64 = text[..text.len() - unit.len_utf8()]
        .parse()
        .map_err(|_| bad())?;
    let each = match unit {
        'm' => 60_000,
        'h' => 3_600_000,
        'd' => 86_400_000,
        'w' => 7 * 86_400_000,
        _ => return Err(bad().into()),
    };
    match number.checked_mul(each) {
        Some(0) | None => Err(bad().into()),
        Some(span) => Ok(span),
    }
}

/// A time in Unix milliseconds as an ISO 8601 instant in UTC.
pub fn instant(at_ms: u64) -> String {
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

/// The words a topic filters by. An empty topic keeps everything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Topic(Vec<String>);

impl Topic {
    pub fn new(text: Option<&str>) -> Self {
        Self(
            text.unwrap_or_default()
                .split_whitespace()
                .map(str::to_lowercase)
                .collect(),
        )
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn words(&self) -> &[String] {
        &self.0
    }

    /// Every word occurs in the text or in one of the paths, so a word that
    /// names a path finds the work that touched it.
    pub fn matches(&self, text: &str, paths: &[String]) -> bool {
        let text = text.to_lowercase();
        let paths: Vec<String> = paths.iter().map(|path| path.to_lowercase()).collect();
        self.0.iter().all(|word| {
            text.contains(word.as_str()) || paths.iter().any(|path| path.contains(word))
        })
    }
}

/// What a filter kept and what it left out, so "nothing" is a scoped claim.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Kept {
    pub kept: usize,
    pub left_out: usize,
}

impl Kept {
    pub fn add(&mut self, kept: bool) {
        if kept {
            self.kept += 1;
        } else {
            self.left_out += 1;
        }
    }
}

/// The window a recall looks at, in Unix milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub since_ms: u64,
    pub until_ms: u64,
}

impl Window {
    pub fn ending(now_ms: u64, span_ms: u64) -> Self {
        Self {
            since_ms: now_ms.saturating_sub(span_ms),
            until_ms: now_ms,
        }
    }

    pub fn holds(&self, at_ms: u64) -> bool {
        at_ms >= self.since_ms
    }
}

/// The kinds of recurring problem, in the order that breaks a tie in count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemKind {
    /// A correction the user gave again.
    RepeatedCorrection,
    /// A criterion's check failed more than once with edits between.
    FailedTwice,
    /// A fix a later commit reverted.
    RevertedFix,
    /// A hypothesis nothing has settled.
    UnresolvedHypothesis,
    /// A finding nobody has disposed of.
    OpenFinding,
}

impl ProblemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RepeatedCorrection => "repeated_correction",
            Self::FailedTwice => "failed_twice",
            Self::RevertedFix => "reverted_fix",
            Self::UnresolvedHypothesis => "unresolved_hypothesis",
            Self::OpenFinding => "open_finding",
        }
    }
}

/// One recurring problem and how often it came back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub kind: ProblemKind,
    pub count: usize,
    pub text: String,
    /// The runs it was seen in.
    pub runs: Vec<String>,
}

/// At most [`PROBLEMS`] problems, the most frequent first; a tie is broken by
/// kind and then by text, so one record always ranks the same way.
pub fn rank(mut problems: Vec<Problem>) -> Vec<Problem> {
    problems.retain(|problem| problem.count > 0);
    problems.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then(a.kind.cmp(&b.kind))
            .then_with(|| a.text.cmp(&b.text))
    });
    problems.truncate(PROBLEMS);
    problems
}

/// The text of a lesson as it is compared: lowercase, whitespace collapsed,
/// without a final full stop. This is the one function that says two
/// corrections are the same lesson (ADR 0080 and ADR 0071 define it for the
/// operator's memory); recall asks it and defines nothing of its own.
pub fn lesson_text(text: &str) -> String {
    let lowered = text.to_lowercase();
    let words: Vec<&str> = lowered.split_whitespace().collect();
    words.join(" ").trim_end_matches('.').to_owned()
}

/// A note as recall reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Correction {
    pub id: String,
    pub text: String,
    pub paths: Vec<String>,
}

fn overlap(a: &[String], b: &[String]) -> bool {
    // Two corrections about no path repeat each other.
    (a.is_empty() && b.is_empty())
        || a.iter().any(|own| {
            b.iter()
                .any(|other| Path::new(other).starts_with(own) || Path::new(own).starts_with(other))
        })
}

/// The corrections that say the same lesson on overlapping paths, once each,
/// counted by how many times the user gave them.
pub fn repeated_corrections(notes: &[Correction]) -> Vec<Problem> {
    let mut groups: BTreeMap<String, Vec<&Correction>> = BTreeMap::new();
    for note in notes {
        let group = groups.entry(lesson_text(&note.text)).or_default();
        group.push(note);
    }
    let mut found = Vec::new();
    for (text, group) in groups {
        // Within one text, the notes that share a path form one repetition.
        let mut clusters: Vec<Vec<&Correction>> = Vec::new();
        for note in group {
            match clusters
                .iter_mut()
                .find(|cluster| cluster.iter().any(|own| overlap(&own.paths, &note.paths)))
            {
                Some(cluster) => cluster.push(note),
                None => clusters.push(vec![note]),
            }
        }
        for cluster in clusters.into_iter().filter(|cluster| cluster.len() > 1) {
            found.push(Problem {
                kind: ProblemKind::RepeatedCorrection,
                count: cluster.len(),
                text: text.clone(),
                runs: Vec::new(),
            });
        }
    }
    found
}

/// How many times a criterion's check failed with an edit between one
/// failure and the next. `failed` holds the ordinals of its failed attempts,
/// `edits` the number of attempts the run held at each edit (the run's own
/// clock). One failure alone, or failures with no edit between, count 0.
pub fn failures_with_edits_between(failed: &[u32], edits: &[u32]) -> usize {
    let mut failed = failed.to_vec();
    failed.sort_unstable();
    let mut counted = 0usize;
    let mut previous: Option<u32> = None;
    for ordinal in failed {
        match previous {
            Some(before) if edits.iter().any(|&at| at > before && at <= ordinal) => {
                counted += if counted == 0 { 2 } else { 1 };
                previous = Some(ordinal);
            }
            _ => previous = Some(ordinal),
        }
    }
    counted
}

/// The source of a finding that an agent took from a transcript.
pub const TRANSCRIPT: &str = "transcript:";
/// What recall and the report call such a finding until it is confirmed.
pub const UNVERIFIED: &str = "agent summary, unverified";

/// The session a transcript source names, when it is one.
pub fn transcript_session(source: &str) -> Option<&str> {
    source
        .strip_prefix(TRANSCRIPT)
        .filter(|session| !session.is_empty())
}

/// A transcript source, stored as given like a URL: `transcript:` and the
/// session's identifier, without spaces or control characters.
pub fn transcript_source(source: &str) -> std::result::Result<&str, String> {
    let bad = |reason: &str| {
        format!("the source {source:?} {reason}; a transcript source is transcript:SESSION_ID")
    };
    let session = source
        .strip_prefix(TRANSCRIPT)
        .ok_or_else(|| bad("is not a transcript"))?;
    if session.is_empty()
        || session.chars().count() > 200
        || session.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(bad(
            "needs a session identifier of 1 to 200 characters without spaces",
        ));
    }
    Ok(source)
}

/// Whether a record or a Git fact confirms what a transcript summary says.
/// A summary is confirmed when a store record says the same (a criterion, a
/// ruling or a finding with another source: `store`, compared as lessons are)
/// or when it cites a commit that exists in the repository. A word that is
/// not a commit never confirms anything: `names_a_commit` is Git's answer.
pub fn confirmed(text: &str, store: &[String], names_a_commit: &dyn Fn(&str) -> bool) -> bool {
    let wanted = lesson_text(text);
    store.iter().any(|record| lesson_text(record) == wanted)
        || text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| (7..=40).contains(&word.len()))
            .filter(|word| word.bytes().all(|b| b.is_ascii_hexdigit()))
            .any(names_a_commit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(change: impl FnOnce(&mut Facts)) -> Facts {
        let mut facts = Facts::default();
        change(&mut facts);
        facts
    }

    #[test]
    fn a_thread_that_did_nothing_is_planned() {
        assert_eq!(tag(&Facts::default()), Tag::Planned);
    }

    #[test]
    fn commits_beyond_the_base_with_no_published_change_are_in_flight() {
        assert_eq!(tag(&facts(|f| f.ahead = 2)), Tag::InFlight);
        // Edits nobody committed are still work in flight.
        assert_eq!(tag(&facts(|f| f.dirty = true)), Tag::InFlight);
    }

    #[test]
    fn passing_receipts_on_an_uncommitted_working_copy_are_verified_not_committed() {
        let verified = facts(|f| {
            f.dirty = true;
            f.verified_working_tree = true;
        });
        assert_eq!(tag(&verified), Tag::VerifiedUncommitted);
        // The receipts name the working copy, so a clean one is not that.
        let clean = facts(|f| f.verified_working_tree = true);
        assert_eq!(tag(&clean), Tag::Planned);
        // Commits ahead do not hide work that is also uncommitted.
        let both = facts(|f| {
            f.ahead = 1;
            f.dirty = true;
            f.verified_working_tree = true;
        });
        assert_eq!(tag(&both), Tag::VerifiedUncommitted);
    }

    #[test]
    fn a_published_change_that_is_not_merged_is_an_open_pr() {
        assert_eq!(tag(&facts(|f| f.published = true)), Tag::OpenPr);
        assert_eq!(
            tag(&facts(|f| {
                f.published = true;
                f.ahead = 3;
                f.dirty = true;
            })),
            Tag::OpenPr
        );
    }

    #[test]
    fn a_change_the_default_branch_holds_is_merged_even_with_a_published_record() {
        let merged = facts(|f| {
            f.merged = true;
            f.published = true;
        });
        assert_eq!(tag(&merged), Tag::Merged);
    }

    #[test]
    fn a_reverted_change_is_reverted_though_its_commits_are_on_the_default_branch() {
        let reverted = facts(|f| {
            f.reverted = true;
            f.merged = true;
            f.published = true;
        });
        assert_eq!(tag(&reverted), Tag::Reverted);
    }

    #[test]
    fn labels_are_the_six_tags_and_nothing_else() {
        let change = Some("acme/tool#12");
        assert_eq!(label(Tag::Merged, change, None), "[merged #12]");
        assert_eq!(label(Tag::OpenPr, change, None), "[open PR #12]");
        assert_eq!(label(Tag::Reverted, change, None), "[reverted #12]");
        assert_eq!(
            label(Tag::InFlight, None, Some("task/recall")),
            "[in flight task/recall]"
        );
        assert_eq!(
            label(Tag::VerifiedUncommitted, None, None),
            "[verified, uncommitted]"
        );
        assert_eq!(label(Tag::Planned, None, None), "[planned, not started]");
        // With no pull request, the tag carries no number rather than a made-up one.
        assert_eq!(label(Tag::Merged, None, Some("x")), "[merged]");
    }

    #[test]
    fn change_numbers_are_read_from_each_reference_shape() {
        for (given, wanted) in [
            ("acme/tool#12", Some(12)),
            ("#7", Some(7)),
            ("33", Some(33)),
            ("https://example.org/acme/tool/pull/9", Some(9)),
            ("acme/tool#0", None),
            ("no number", None),
        ] {
            assert_eq!(change_number(given), wanted, "{given}");
        }
    }

    #[test]
    fn durations_name_a_number_and_a_unit() {
        assert_eq!(duration("7d").unwrap(), 7 * 86_400_000);
        assert_eq!(duration("36h").unwrap(), 36 * 3_600_000);
        assert_eq!(duration("2w").unwrap(), 14 * 86_400_000);
        assert_eq!(duration("90m").unwrap(), 90 * 60_000);
        for bad in ["", "d", "7", "0d", "-1d", "7y", "1.5d"] {
            assert!(duration(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_instant_is_iso_8601_in_utc() {
        assert_eq!(instant(0), "1970-01-01T00:00:00Z");
        assert_eq!(instant(1_796_346_123_456), "2026-12-04T01:02:03Z");
    }

    #[test]
    fn the_window_ends_now_and_looks_back() {
        let window = Window::ending(10 * 86_400_000, 7 * 86_400_000);
        assert!(window.holds(3 * 86_400_000));
        assert!(!window.holds(3 * 86_400_000 - 1));
        // A span longer than the history clamps at the epoch.
        assert_eq!(Window::ending(5, 10).since_ms, 0);
    }

    #[test]
    fn a_topic_needs_every_word_in_the_text_or_a_path() {
        let topic = Topic::new(Some("Retry client"));
        assert!(topic.matches("fix the retry loop in the client", &[]));
        assert!(!topic.matches("fix the retry loop", &[]));
        // A word that names a path finds work that touched it.
        assert!(topic.matches("retry loop", &["src/Client/mod.rs".to_owned()]));
        assert!(Topic::new(None).matches("anything", &[]));
        assert!(Topic::new(Some("   ")).is_empty());
    }

    #[test]
    fn a_filter_counts_what_it_kept_and_what_it_left_out() {
        let mut kept = Kept::default();
        for keep in [true, false, false, true, false] {
            kept.add(keep);
        }
        assert_eq!(
            kept,
            Kept {
                kept: 2,
                left_out: 3
            }
        );
    }

    fn problem(kind: ProblemKind, count: usize, text: &str) -> Problem {
        Problem {
            kind,
            count,
            text: text.to_owned(),
            runs: Vec::new(),
        }
    }

    #[test]
    fn problems_rank_by_count_then_kind_and_stop_at_five() {
        let ranked = rank(vec![
            problem(ProblemKind::OpenFinding, 1, "f"),
            problem(ProblemKind::RepeatedCorrection, 3, "c"),
            problem(ProblemKind::RevertedFix, 1, "r"),
            problem(ProblemKind::FailedTwice, 3, "k"),
            problem(ProblemKind::UnresolvedHypothesis, 1, "h"),
            problem(ProblemKind::OpenFinding, 1, "g"),
            problem(ProblemKind::OpenFinding, 0, "never"),
        ]);
        let order: Vec<&str> = ranked.iter().map(|p| p.text.as_str()).collect();
        // Equal counts break by kind, then by text; a count of zero is no problem.
        assert_eq!(order, ["c", "k", "r", "h", "f"]);
        assert_eq!(ranked.len(), PROBLEMS);
    }

    fn correction(id: &str, text: &str, paths: &[&str]) -> Correction {
        Correction {
            id: id.to_owned(),
            text: text.to_owned(),
            paths: paths.iter().map(|path| (*path).to_owned()).collect(),
        }
    }

    #[test]
    fn a_correction_given_again_after_normalization_is_a_recurring_problem() {
        let found = repeated_corrections(&[
            correction("a", "Never hand-build paths.", &["src"]),
            correction("b", "never   hand-build PATHS", &["src/io"]),
            correction("c", "Never hand-build paths", &["docs"]),
            correction("d", "something else", &["src"]),
        ]);
        // `c` is the same text on other paths: it is not a repetition of `a`.
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].count, 2);
        assert_eq!(found[0].text, "never hand-build paths");
        assert_eq!(found[0].kind, ProblemKind::RepeatedCorrection);
        // Two corrections about no path repeat each other.
        let bare = repeated_corrections(&[
            correction("a", "Say the number.", &[]),
            correction("b", "say the number", &[]),
        ]);
        assert_eq!(bare[0].count, 2);
    }

    #[test]
    fn a_check_that_failed_with_edits_between_is_counted_once_per_failure() {
        // Fails at attempts 0 and 2, with an edit after one attempt in between.
        assert_eq!(failures_with_edits_between(&[0, 2], &[1]), 2);
        // A third failure after another edit adds one.
        assert_eq!(failures_with_edits_between(&[0, 2, 4], &[1, 3]), 3);
        // No edit between them is the same attempt retried, not a second idea.
        assert_eq!(failures_with_edits_between(&[0, 2], &[]), 0);
        assert_eq!(failures_with_edits_between(&[0, 2], &[0, 5]), 0);
        assert_eq!(failures_with_edits_between(&[3], &[1, 2]), 0);
        assert_eq!(failures_with_edits_between(&[], &[1]), 0);
    }

    #[test]
    fn a_transcript_source_is_stored_as_given_and_only_in_its_shape() {
        assert_eq!(
            transcript_source("transcript:abc-123"),
            Ok("transcript:abc-123")
        );
        assert_eq!(transcript_session("transcript:abc-123"), Some("abc-123"));
        for bad in ["transcript:", "transcript:a b", "https://x.y", "abc"] {
            assert!(transcript_source(bad).is_err(), "{bad}");
        }
        assert_eq!(transcript_session("transcript:"), None);
        assert_eq!(transcript_session("acme/tool#1"), None);
    }

    #[test]
    fn a_transcript_summary_is_confirmed_by_a_record_or_a_commit_and_by_nothing_else() {
        let nothing = |_: &str| false;
        let text = "the retry lives in the client";
        assert!(!confirmed(text, &[], &nothing));
        // A store record that says the same thing confirms it, as lessons compare.
        assert!(confirmed(
            text,
            &["The retry lives in the client.".to_owned()],
            &nothing
        ));
        assert!(!confirmed(text, &["something else".to_owned()], &nothing));
        // A commit the repository has confirms it; a hex-looking word that is no commit does not.
        let commit = "the retry moved in 1a2b3c4d5e";
        assert!(confirmed(commit, &[], &|word| word == "1a2b3c4d5e"));
        assert!(!confirmed(commit, &[], &nothing));
        assert!(!confirmed("defaced the page", &[], &|_| false));
    }
}
