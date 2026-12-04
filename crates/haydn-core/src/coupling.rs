//! Logical coupling from history (Gall, Hajek and Jazayeri 1998): files
//! that keep changing in the same commit belong together, whatever the
//! language says. The input is the list of files each commit changed, so
//! Haydn needs no parser and no analyzer, only Git's own log.
//!
//! Every function here is a pure computation over that list.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What one commit changed. Merge commits never reach this type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitFiles {
    pub id: String,
    pub message: String,
    pub files: Vec<String>,
}

/// The policy values of the coupling signals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Thresholds {
    /// Commits read from the history, newest first.
    pub window: usize,
    /// A commit that changes more files than this is a bulk change (a
    /// rename, a format run, a release) and says nothing about coupling.
    pub bulk_files: usize,
    /// Commits a pair must share to count as a partner.
    pub min_support: u32,
    /// Share of one file's commits that also touch the partner, in
    /// thousandths so the policy stays comparable.
    pub min_confidence_milli: u32,
    /// Directory components that name a module.
    pub module_depth: usize,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            window: 500,
            bulk_files: 30,
            min_support: 5,
            min_confidence_milli: 600,
            module_depth: 1,
        }
    }
}

/// A file that usually changes with another.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct Partner {
    pub path: String,
    /// Commits in which both changed.
    pub support: u32,
    /// The share of the file's commits that also touched the partner.
    pub confidence: f64,
}

/// How often each file, and each pair of files, changed in one commit.
#[derive(Debug, Default)]
pub struct Coupling {
    changes: BTreeMap<String, u32>,
    pairs: BTreeMap<(String, String), u32>,
    /// Commits that counted after the bulk filter.
    pub commits: usize,
    /// Commits dropped for touching more files than the bulk limit.
    pub bulk_skipped: usize,
}

impl Coupling {
    /// Count `history` (newest first), reading at most `window` commits and
    /// skipping bulk ones.
    pub fn from_history(history: &[CommitFiles], thresholds: &Thresholds) -> Self {
        let mut coupling = Self::default();
        for commit in history.iter().take(thresholds.window) {
            let files: BTreeSet<&str> = commit.files.iter().map(String::as_str).collect();
            if files.len() > thresholds.bulk_files {
                coupling.bulk_skipped += 1;
                continue;
            }
            coupling.commits += 1;
            let files: Vec<&str> = files.into_iter().collect();
            for (index, first) in files.iter().enumerate() {
                *coupling.changes.entry((*first).to_owned()).or_default() += 1;
                for second in &files[index + 1..] {
                    *coupling
                        .pairs
                        .entry(((*first).to_owned(), (*second).to_owned()))
                        .or_default() += 1;
                }
            }
        }
        coupling
    }

    /// The commits in which `path` changed.
    pub fn changes_of(&self, path: &str) -> u32 {
        self.changes.get(path).copied().unwrap_or_default()
    }

    /// The commits in which both files changed.
    pub fn support(&self, first: &str, second: &str) -> u32 {
        let key = if first <= second {
            (first.to_owned(), second.to_owned())
        } else {
            (second.to_owned(), first.to_owned())
        };
        self.pairs.get(&key).copied().unwrap_or_default()
    }

    /// Of the commits that changed `of`, the share that also changed `with`.
    pub fn confidence(&self, of: &str, with: &str) -> f64 {
        match self.changes_of(of) {
            0 => 0.0,
            changes => f64::from(self.support(of, with)) / f64::from(changes),
        }
    }

    /// Every file that changed with `path` at least `min_support` times,
    /// strongest first, whatever its confidence.
    pub fn partners(&self, path: &str, min_support: u32) -> Vec<Partner> {
        let mut found: BTreeMap<&str, u32> = BTreeMap::new();
        for ((first, second), support) in &self.pairs {
            if *support < min_support {
                continue;
            }
            if first == path {
                found.insert(second, *support);
            } else if second == path {
                found.insert(first, *support);
            }
        }
        let mut partners: Vec<Partner> = found
            .into_iter()
            .map(|(other, support)| Partner {
                path: other.to_owned(),
                support,
                confidence: self.confidence(path, other),
            })
            .collect();
        partners.sort_by(|a, b| {
            b.confidence
                .total_cmp(&a.confidence)
                .then(b.support.cmp(&a.support))
                .then_with(|| a.path.cmp(&b.path))
        });
        partners
    }

    fn strong(&self, path: &str, thresholds: &Thresholds) -> Vec<Partner> {
        let floor = f64::from(thresholds.min_confidence_milli) / 1000.0;
        self.partners(path, thresholds.min_support)
            .into_iter()
            .filter(|partner| partner.confidence >= floor)
            .collect()
    }

    /// Commits in which any file of module `first` changed with any file of
    /// module `second`.
    fn between(&self, first: &str, second: &str, depth: usize) -> u32 {
        self.pairs
            .iter()
            .filter(|((a, b), _)| {
                let (a, b) = (module_of(a, depth), module_of(b, depth));
                (a == first && b == second) || (a == second && b == first)
            })
            .map(|(_, support)| *support)
            .sum()
    }
}

/// A file the change touches whose strong partner it leaves untouched.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct CoChangeMissed {
    pub path: String,
    pub partner: String,
    pub support: u32,
    pub confidence: f64,
}

impl CoChangeMissed {
    pub fn finding(&self) -> String {
        format!(
            "{} usually changes with {}; {} is untouched (together in {} commits, {:.0}% of the changes to {})",
            self.path,
            self.partner,
            self.partner,
            self.support,
            self.confidence * 100.0,
            self.path
        )
    }
}

/// For each touched file, its strong partners that the change leaves alone.
/// A partner that no longer exists in the candidate (`present` says so) is
/// not owed a change.
pub fn co_change_missed(
    coupling: &Coupling,
    touched: &[String],
    present: &dyn Fn(&str) -> bool,
    thresholds: &Thresholds,
) -> Vec<CoChangeMissed> {
    let touched: BTreeSet<&str> = touched.iter().map(String::as_str).collect();
    let mut missed = Vec::new();
    for path in &touched {
        for partner in coupling.strong(path, thresholds) {
            if !touched.contains(partner.path.as_str()) && present(&partner.path) {
                missed.push(CoChangeMissed {
                    path: (*path).to_owned(),
                    partner: partner.path,
                    support: partner.support,
                    confidence: partner.confidence,
                });
            }
        }
    }
    missed
}

/// The module a path belongs to: its first `depth` directories. A file
/// above that depth is its own module, named `.`.
pub fn module_of(path: &str, depth: usize) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() <= depth || depth == 0 {
        return ".".to_owned();
    }
    parts[..depth].join("/")
}

/// Two modules a change makes move together though history never did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct NewCoupling {
    pub modules: [String; 2],
    /// A touched file in each module.
    pub files: [String; 2],
}

impl NewCoupling {
    pub fn finding(&self) -> String {
        format!(
            "{} and {} change together here (for example {} and {}); history shows no coupling between these modules",
            self.modules[0], self.modules[1], self.files[0], self.files[1]
        )
    }
}

/// The module pairs the change touches together that never changed
/// together in the history.
pub fn new_cross_module(
    coupling: &Coupling,
    touched: &[String],
    thresholds: &Thresholds,
) -> Vec<NewCoupling> {
    let mut by_module: BTreeMap<String, &str> = BTreeMap::new();
    for path in touched {
        by_module
            .entry(module_of(path, thresholds.module_depth))
            .or_insert(path);
    }
    let modules: Vec<(&String, &&str)> = by_module.iter().collect();
    let mut found = Vec::new();
    for (index, (first, first_file)) in modules.iter().enumerate() {
        for (second, second_file) in &modules[index + 1..] {
            if coupling.between(first, second, thresholds.module_depth) == 0 {
                found.push(NewCoupling {
                    modules: [(*first).clone(), (*second).clone()],
                    files: [(**first_file).to_owned(), (**second_file).to_owned()],
                });
            }
        }
    }
    found
}

/// How widely a change spreads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Scatter {
    /// The criterion the commits name, or `None` for the whole change.
    pub criterion: Option<String>,
    pub files: usize,
    pub modules: usize,
}

/// The scatter of each group of changed files.
pub fn scatter(criterion: Option<&str>, files: &[String], depth: usize) -> Scatter {
    let unique: BTreeSet<&String> = files.iter().collect();
    let modules: BTreeSet<String> = unique.iter().map(|path| module_of(path, depth)).collect();
    Scatter {
        criterion: criterion.map(str::to_owned),
        files: unique.len(),
        modules: modules.len(),
    }
}

/// The criterion a commit message names with a `Criterion: ID` trailer.
pub fn named_criterion(message: &str) -> Option<String> {
    message.lines().rev().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        if !key.trim().eq_ignore_ascii_case("criterion") {
            return None;
        }
        let value = value.trim();
        (!value.is_empty() && !value.contains(char::is_whitespace)).then(|| value.to_owned())
    })
}

/// The scatter of a change commit by commit: one entry per criterion the
/// commits name, and one `None` entry for the commits that name none, or
/// the whole change when none names any.
pub fn scatter_of_change(changes: &[CommitFiles], depth: usize) -> Vec<Scatter> {
    let mut named: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut unnamed: Vec<String> = Vec::new();
    for commit in changes {
        match named_criterion(&commit.message) {
            Some(id) => named.entry(id).or_default().extend(commit.files.clone()),
            None => unnamed.extend(commit.files.clone()),
        }
    }
    if named.is_empty() {
        return vec![scatter(None, &unnamed, depth)];
    }
    let mut out: Vec<Scatter> = named
        .iter()
        .map(|(id, files)| scatter(Some(id), files, depth))
        .collect();
    if !unnamed.is_empty() {
        out.push(scatter(None, &unnamed, depth));
    }
    out
}

/// The work kind a conventional commit subject names, as a word of
/// `WorkKind`; `None` when the subject follows no such convention.
pub fn kind_of_subject(message: &str) -> Option<&'static str> {
    let subject = message.lines().next()?;
    let head = subject.split([':', '(', '!']).next()?.trim();
    match head {
        "fix" => Some("bugfix"),
        "feat" => Some("feature"),
        "refactor" => Some("refactor"),
        "perf" => Some("perf"),
        _ => None,
    }
}

/// The median of the scatter, in files and modules, of the history's
/// commits of one work kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Median {
    pub commits: usize,
    pub files: usize,
    pub modules: usize,
}

/// The median scatter of the history's commits whose subject names `kind`;
/// every commit when the kind is unknown or no commit names it.
pub fn median(history: &[CommitFiles], kind: Option<&str>, thresholds: &Thresholds) -> Median {
    let usable = |commit: &&CommitFiles| {
        !commit.files.is_empty() && commit.files.len() <= thresholds.bulk_files
    };
    let all: Vec<&CommitFiles> = history
        .iter()
        .take(thresholds.window)
        .filter(usable)
        .collect();
    let of_kind: Vec<&CommitFiles> = all
        .iter()
        .copied()
        .filter(|commit| kind.is_some() && kind_of_subject(&commit.message) == kind)
        .collect();
    let chosen = if of_kind.is_empty() { all } else { of_kind };
    let mut files: Vec<usize> = chosen.iter().map(|commit| commit.files.len()).collect();
    let mut modules: Vec<usize> = chosen
        .iter()
        .map(|commit| scatter(None, &commit.files, thresholds.module_depth).modules)
        .collect();
    files.sort_unstable();
    modules.sort_unstable();
    let middle = |values: &[usize]| values.get(values.len() / 2).copied().unwrap_or_default();
    Median {
        commits: chosen.len(),
        files: middle(&files),
        modules: middle(&modules),
    }
}

/// What `haydn quality coupling PATH` prints.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Partners {
    pub schema_version: u32,
    pub path: String,
    pub reference: String,
    /// Commits counted after the bulk filter, and commits dropped by it.
    pub commits: usize,
    pub bulk_skipped: usize,
    /// Commits in which the path changed.
    pub changes: u32,
    pub partners: Vec<PartnerLine>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct PartnerLine {
    #[serde(flatten)]
    pub partner: Partner,
    /// Support and confidence both reach the policy's thresholds.
    pub strong: bool,
}

/// The partners of `path`, at most `limit`, strongest first.
pub fn partners_of(
    coupling: &Coupling,
    path: &str,
    reference: &str,
    thresholds: &Thresholds,
    limit: usize,
) -> Partners {
    let floor = f64::from(thresholds.min_confidence_milli) / 1000.0;
    Partners {
        schema_version: 1,
        path: path.to_owned(),
        reference: reference.to_owned(),
        commits: coupling.commits,
        bulk_skipped: coupling.bulk_skipped,
        changes: coupling.changes_of(path),
        partners: coupling
            .partners(path, 1)
            .into_iter()
            .take(limit)
            .map(|partner| PartnerLine {
                strong: partner.support >= thresholds.min_support && partner.confidence >= floor,
                partner,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(files: &[&str]) -> CommitFiles {
        CommitFiles {
            id: "c".into(),
            message: String::new(),
            files: files.iter().map(|file| (*file).to_owned()).collect(),
        }
    }

    fn repeated(files: &[&str], times: usize) -> Vec<CommitFiles> {
        (0..times).map(|_| commit(files)).collect()
    }

    #[test]
    fn support_is_commits_together_and_confidence_is_the_share_of_the_first_file() {
        let mut history = repeated(&["a", "b"], 6);
        history.extend(repeated(&["a"], 4));
        history.extend(repeated(&["b"], 1));
        let coupling = Coupling::from_history(&history, &Thresholds::default());
        assert_eq!(coupling.support("a", "b"), 6);
        assert_eq!(coupling.support("b", "a"), 6);
        assert_eq!(coupling.changes_of("a"), 10);
        assert!((coupling.confidence("a", "b") - 0.6).abs() < 1e-9);
        // The share is of the first file's commits, so it is not symmetric.
        assert!((coupling.confidence("b", "a") - 6.0 / 7.0).abs() < 1e-9);
        let partners = coupling.partners("a", 5);
        assert_eq!(partners.len(), 1);
        assert_eq!(partners[0].path, "b");
        assert_eq!(partners[0].support, 6);
    }

    #[test]
    fn a_pair_below_the_support_is_no_partner() {
        let coupling = Coupling::from_history(&repeated(&["a", "b"], 4), &Thresholds::default());
        assert!(coupling.partners("a", 5).is_empty());
        assert_eq!(coupling.partners("a", 4).len(), 1);
    }

    #[test]
    fn bulk_commits_count_for_nothing() {
        let names: Vec<String> = (0..31).map(|n| format!("f{n}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut history = repeated(&refs, 10);
        history.extend(repeated(&["a", "b"], 2));
        let coupling = Coupling::from_history(&history, &Thresholds::default());
        assert_eq!(coupling.bulk_skipped, 10);
        assert_eq!(coupling.commits, 2);
        assert_eq!(coupling.changes_of("f0"), 0);
        assert_eq!(coupling.support("a", "b"), 2);
        // A commit with exactly the limit still counts.
        let edge: Vec<&str> = refs[..30].to_vec();
        let kept = Coupling::from_history(&[commit(&edge)], &Thresholds::default());
        assert_eq!(kept.commits, 1);
    }

    #[test]
    fn only_the_window_is_read() {
        let mut history = repeated(&["a", "b"], 3);
        history.extend(repeated(&["a", "c"], 10));
        let thresholds = Thresholds {
            window: 3,
            ..Thresholds::default()
        };
        let coupling = Coupling::from_history(&history, &thresholds);
        assert_eq!(coupling.support("a", "b"), 3);
        assert_eq!(coupling.support("a", "c"), 0);
    }

    #[test]
    fn a_missed_partner_is_found_only_when_strong_and_untouched() {
        let mut history = repeated(&["src/rule.x", "docs/rule.md"], 6);
        history.extend(repeated(&["src/rule.x"], 3));
        let coupling = Coupling::from_history(&history, &Thresholds::default());
        let always = |_: &str| true;
        let thresholds = Thresholds::default();
        let missed = co_change_missed(&coupling, &["src/rule.x".into()], &always, &thresholds);
        assert_eq!(missed.len(), 1);
        assert_eq!(missed[0].partner, "docs/rule.md");
        assert!(missed[0].finding().contains("usually changes with"));
        // Touching the partner too leaves nothing missed.
        let both = ["src/rule.x".to_owned(), "docs/rule.md".to_owned()];
        assert!(co_change_missed(&coupling, &both, &always, &thresholds).is_empty());
        // A partner the candidate deleted is not owed a change.
        let gone = |path: &str| path != "docs/rule.md";
        assert!(co_change_missed(&coupling, &["src/rule.x".into()], &gone, &thresholds).is_empty());
        // 6 of 9 is 0.67; with 5 of 9 (0.55) it falls below 0.6.
        let mut weak = repeated(&["x", "y"], 5);
        weak.extend(repeated(&["x"], 4));
        let coupling = Coupling::from_history(&weak, &thresholds);
        assert!(co_change_missed(&coupling, &["x".into()], &always, &thresholds).is_empty());
    }

    #[test]
    fn a_new_cross_module_coupling_is_one_history_never_saw() {
        let history = repeated(&["core/a", "core/b"], 6);
        let coupling = Coupling::from_history(&history, &Thresholds::default());
        let thresholds = Thresholds::default();
        let found = new_cross_module(
            &coupling,
            &["core/a".into(), "web/page".into(), "core/b".into()],
            &thresholds,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].modules, ["core".to_owned(), "web".to_owned()]);
        // History that moved the two modules together makes the pair familiar.
        let mut seen = repeated(&["core/a", "web/page"], 1);
        seen.extend(history);
        let coupling = Coupling::from_history(&seen, &thresholds);
        assert!(
            new_cross_module(
                &coupling,
                &["core/b".into(), "web/other".into()],
                &thresholds
            )
            .is_empty()
        );
        // One module is no cross-module change.
        assert!(
            new_cross_module(&coupling, &["core/a".into(), "core/b".into()], &thresholds)
                .is_empty()
        );
    }

    #[test]
    fn a_module_is_a_directory_prefix_of_the_policy_depth() {
        assert_eq!(module_of("a/b/c.x", 1), "a");
        assert_eq!(module_of("a/b/c.x", 2), "a/b");
        assert_eq!(module_of("a/c.x", 2), ".");
        assert_eq!(module_of("top.x", 1), ".");
    }

    #[test]
    fn scatter_counts_files_and_modules_per_named_criterion() {
        let changes = vec![
            CommitFiles {
                id: "1".into(),
                message: "feat: a\n\nCriterion: c1".into(),
                files: vec!["x/a".into(), "x/b".into()],
            },
            CommitFiles {
                id: "2".into(),
                message: "feat: b\n\nCriterion: c2".into(),
                files: vec!["x/a".into(), "y/c".into(), "z/d".into()],
            },
        ];
        let scatter = scatter_of_change(&changes, 1);
        assert_eq!(scatter.len(), 2);
        assert_eq!(
            scatter[0],
            super::scatter(Some("c1"), &["x/a".into(), "x/b".into()], 1)
        );
        assert_eq!((scatter[0].files, scatter[0].modules), (2, 1));
        assert_eq!((scatter[1].files, scatter[1].modules), (3, 3));
        // Without a named criterion the whole change is one group.
        let plain = vec![commit(&["x/a", "y/b"]), commit(&["x/a"])];
        let whole = scatter_of_change(&plain, 1);
        assert_eq!(whole.len(), 1);
        assert_eq!(whole[0].criterion, None);
        assert_eq!((whole[0].files, whole[0].modules), (2, 2));
    }

    #[test]
    fn the_median_is_of_the_same_work_kind_when_history_names_it() {
        let mut history = Vec::new();
        for files in [1, 1, 2] {
            history.push(CommitFiles {
                id: "f".into(),
                message: "fix(x): y".into(),
                files: (0..files).map(|n| format!("d/{n}")).collect(),
            });
        }
        for files in [8, 9, 10] {
            history.push(CommitFiles {
                id: "g".into(),
                message: "feat: z".into(),
                files: (0..files).map(|n| format!("d{n}/f")).collect(),
            });
        }
        let thresholds = Thresholds::default();
        let fixes = median(&history, Some("bugfix"), &thresholds);
        assert_eq!((fixes.commits, fixes.files, fixes.modules), (3, 1, 1));
        let features = median(&history, Some("feature"), &thresholds);
        assert_eq!((features.commits, features.files), (3, 9));
        // No commit names a refactor, so every commit counts.
        let refactors = median(&history, Some("refactor"), &thresholds);
        assert_eq!(refactors.commits, 6);
    }

    #[test]
    fn a_criterion_is_named_by_a_trailer_only() {
        assert_eq!(
            named_criterion("x\n\nCriterion: login"),
            Some("login".into())
        );
        assert_eq!(named_criterion("x\n\ncriterion:   a-b"), Some("a-b".into()));
        assert_eq!(named_criterion("criterion is nice"), None);
        assert_eq!(named_criterion("Criterion: two words"), None);
    }
}
