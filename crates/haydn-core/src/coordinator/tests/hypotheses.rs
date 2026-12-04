//! How receipts close a hypothesis (ADR 0079), over attempts the world's
//! ports produce.

use super::*;
use crate::coordinator::Attempt;
use crate::coordinator::hypotheses::{Hypothesis, Verdict, verdict};

use super::finished_run as base;

/// The run's attempts, each a copy of the first with this outcome; `probe`
/// marks one that says nothing about the change.
fn attempts(run: &mut Run, readings: &[(Outcome, bool)]) {
    let original = serde_json::to_value(&run.attempts[0]).unwrap();
    run.attempts = readings
        .iter()
        .enumerate()
        .map(|(index, (outcome, probe))| {
            let mut copy: Attempt = serde_json::from_value(original.clone()).unwrap();
            copy.id = format!("attempt-{index}");
            copy.probe = *probe;
            let receipt = copy.receipt.as_mut().unwrap();
            receipt.outcome = *outcome;
            copy
        })
        .collect();
}

fn hypothesis(attempts: usize, until: Option<usize>) -> Hypothesis {
    Hypothesis {
        id: "H1".into(),
        text: "it improves".into(),
        criterion: Some("C".into()),
        attempts,
        until,
        tree: None,
    }
}

const GREEN: (Outcome, bool) = (Outcome::CommandSucceeded, false);
const RED: (Outcome, bool) = (Outcome::CommandFailed, false);

fn closes(readings: &[(Outcome, bool)], start: usize, until: Option<usize>) -> Verdict {
    let mut run = base();
    attempts(&mut run, readings);
    verdict(&run, &hypothesis(start, until))
}

#[test]
fn a_hypothesis_with_no_receipt_after_it_stays_open() {
    assert_eq!(closes(&[], 0, None), Verdict::Open);
    assert_eq!(closes(&[GREEN, RED], 2, None), Verdict::Open);
}

#[test]
fn a_check_that_moved_toward_green_keeps_it() {
    assert_eq!(
        closes(&[GREEN], 0, None),
        Verdict::Kept,
        "green with nothing before"
    );
    assert_eq!(
        closes(&[RED, GREEN], 1, None),
        Verdict::Kept,
        "red to green"
    );
}

#[test]
fn no_movement_or_a_regression_makes_it_resolve() {
    assert_eq!(
        closes(&[RED], 0, None),
        Verdict::NoProgress,
        "red with nothing before"
    );
    assert_eq!(
        closes(&[RED, RED], 1, None),
        Verdict::NoProgress,
        "red to red"
    );
    assert_eq!(
        closes(&[GREEN, GREEN], 1, None),
        Verdict::NoProgress,
        "green to green"
    );
    assert_eq!(
        closes(&[GREEN, RED], 1, None),
        Verdict::Regression,
        "green to red"
    );
}

#[test]
fn only_the_receipts_of_its_own_unit_of_work_count() {
    // Receipts after the next hypothesis was registered belong to that one.
    let readings = [RED, RED, GREEN];
    assert_eq!(closes(&readings, 1, Some(2)), Verdict::NoProgress);
    assert_eq!(closes(&readings, 2, None), Verdict::Kept);
}

#[test]
fn a_probe_says_nothing_about_the_change() {
    let probe = (Outcome::CommandSucceeded, true);
    assert_eq!(closes(&[RED, probe], 1, None), Verdict::Open);
}

#[test]
fn without_a_named_criterion_the_run_s_checks_decide() {
    let mut run = base();
    attempts(&mut run, &[RED, GREEN]);
    let mut open = hypothesis(1, None);
    open.criterion = None;
    assert_eq!(verdict(&run, &open), Verdict::Kept);
    // A run with no check at all gives a hypothesis nothing to close on.
    run.criteria.clear();
    run.delivery_policy = None;
    assert_eq!(verdict(&run, &open), Verdict::Open);
}

/// Trees by name, each a list of paths with the object they hold.
struct Trees(Vec<(&'static str, Vec<(&'static str, &'static str)>)>);

impl SnapshotReader for Trees {
    fn text_sources(&self, _: &str, _: &[&str]) -> Result<Vec<(String, Option<String>)>> {
        Ok(Vec::new())
    }
}

impl RepositoryView for Trees {
    fn root(&self) -> &Path {
        Path::new(ROOT)
    }
    fn tree(&self, reference: &str) -> Result<String> {
        Ok(reference.into())
    }
    fn entries(&self, tree: &str) -> Result<Vec<TreeEntry>> {
        let (_, files) = self
            .0
            .iter()
            .find(|(name, _)| *name == tree)
            .ok_or("no tree")?;
        Ok(files
            .iter()
            .map(|(path, object)| TreeEntry {
                path: (*path).into(),
                kind: EntryKind::File,
                object: (*object).into(),
            })
            .collect())
    }
    fn blob(&self, _: &str, _: usize) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }
    fn check_ref_name(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn changes(&self, _: &str, _: &str) -> Result<Vec<Change>> {
        Ok(Vec::new())
    }
    fn materialize(&self, _: &str, _: &Path) -> Result<()> {
        Ok(())
    }
}

#[test]
fn a_revert_leaves_none_of_the_changed_paths_at_the_content_the_work_gave_them() {
    let trees = Trees(vec![
        ("before", vec![("a", "o1"), ("b", "o1")]),
        ("after", vec![("a", "o2"), ("b", "o1"), ("c", "o3")]),
        ("reverted", vec![("a", "o1"), ("b", "o1")]),
        ("partly", vec![("a", "o1"), ("b", "o1"), ("c", "o3")]),
        ("reworked", vec![("a", "o4"), ("b", "o1"), ("c", "o5")]),
    ]);
    let mut run = base();
    attempts(&mut run, &[RED]);
    run.attempts[0].subject = "after".into();
    let mut work = hypothesis(0, None);
    work.tree = Some("before".into());
    let reverted = |candidate: &str| {
        crate::coordinator::hypotheses::reverted(&trees, &run, &work, candidate).unwrap()
    };
    assert!(reverted("reverted"), "every changed path is back");
    assert!(
        reverted("reworked"),
        "other content is not the content the work gave"
    );
    assert!(!reverted("after"), "the work itself");
    assert!(
        !reverted("partly"),
        "one changed path still holds the work's content"
    );
    // Work that changed nothing has nothing to revert.
    work.tree = Some("after".into());
    assert!(!crate::coordinator::hypotheses::reverted(&trees, &run, &work, "reverted").unwrap());
    // Before its first receipt there is no work to read.
    work.tree = Some("before".into());
    run.attempts.clear();
    assert!(!crate::coordinator::hypotheses::reverted(&trees, &run, &work, "reverted").unwrap());
}
