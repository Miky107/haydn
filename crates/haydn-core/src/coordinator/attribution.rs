//! Per-case history and regression attribution over a run's recorded attempts.
//!
//! Every attempt keeps its own case result, so a retry never hides an earlier
//! failure. Attribution compares the candidate with the baseline only under
//! matched conditions: the same binding, runner and declared input files.

use std::collections::{BTreeMap, BTreeSet};

use super::kept::{KeptView, replay_qualified, reproduction};
use super::*;
use crate::artifacts::digest;
use crate::cases::CaseState;
use crate::repository::TreeEntry;

const VERSION: u32 = 1;

/// Consistent results needed on each side before a difference counts as observed.
const REPEATS: u32 = 2;

/// What `cases` reports.
#[derive(Serialize, JsonSchema)]
pub struct CaseHistory {
    schema_version: u32,
    run_id: String,
    revision: String,
    baseline: String,
    cases: Vec<CaseRecord>,
}

#[derive(Serialize, JsonSchema)]
struct CaseRecord {
    verifier: String,
    case: String,
    observations: Vec<CaseObservation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    kept_inputs: Vec<KeptView>,
}

#[derive(Clone, Serialize, JsonSchema)]
struct CaseObservation {
    /// The attempt's position among the run's attempts, from 1.
    sequence: u32,
    attempt_id: String,
    subject: String,
    role: SubjectRole,
    task_revision: u32,
    runner: Option<String>,
    attempt: AttemptState,
    process: Option<Outcome>,
    result: CaseResult,
    /// Digest of the declared verifier and case input files in the subject.
    /// Absent when the binding declares none, so no comparison can match it.
    inputs: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum SubjectRole {
    Baseline,
    Candidate,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum CaseResult {
    Passed,
    Failed,
    Skipped,
    Todo,
    Ambiguous,
    /// The report ran but did not name the case.
    NotReported,
    /// The attempt has not settled.
    Pending,
    OutcomeUnknown,
    /// The command reached its deadline; no qualified observer tied it to the case.
    DeadlineExceeded,
    /// The command never started.
    NotStarted,
    /// The execution was cancelled or lost before it reported.
    Interrupted,
    ReportUnavailable,
    /// The suite report and the exit status disagree.
    ReportConflictsWithExit,
    /// The binding declares no case report; only the command status is visible.
    SuiteSummaryOnly,
}

impl CaseResult {
    fn usable(self) -> bool {
        matches!(self, Self::Passed | Self::Failed)
    }
}

/// What `attribute` reports.
#[derive(Serialize, JsonSchema)]
pub struct Attribution {
    schema_version: u32,
    run_id: String,
    revision: String,
    case: String,
    verifier: Option<String>,
    baseline: String,
    candidate: Option<String>,
    verdict: Verdict,
    /// A matched candidate attempt reported the case failed.
    candidate_violation_observed: bool,
    /// Results under the conditions of the latest candidate failure.
    baseline_matched: Counts,
    candidate_matched: Counts,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    differences: Vec<Difference>,
    /// `not comparable: KEY FIELDS differ` when the baseline and candidate
    /// results were measured under different keys (ADR 0102).
    #[serde(skip_serializing_if = "Option::is_none")]
    not_comparable: Option<String>,
    needed: Needed,
    observations: Vec<CaseObservation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    NoCaseVisibility,
    NoCandidateObservation,
    CandidateInconclusive,
    CandidatePassed,
    BaselineUnobserved,
    ConditionsUnmatched,
    ExistingFailureMode,
    Intermittent,
    DivergentPair,
    RegressionObserved,
}

/// The distinguishing check still needed, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Needed {
    None,
    ObserveCandidate,
    ObserveBaseline,
    RepeatBoth,
    ControlTrigger,
}

#[derive(Default, Debug, PartialEq, Eq, Serialize, JsonSchema)]
struct Counts {
    passed: u32,
    failed: u32,
}

#[derive(Debug, PartialEq, Eq, Serialize, JsonSchema)]
struct Difference {
    aspect: Aspect,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    paths: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Aspect {
    Binding,
    Runner,
    VerifierInputs,
    InputsUndeclared,
}

/// One observation with the conditions it was made under.
struct Seen<'a> {
    observation: CaseObservation,
    binding: &'a Binding,
    inputs: Option<BTreeMap<String, String>>,
}

impl Seen<'_> {
    fn matches(&self, other: &Seen<'_>) -> bool {
        self.inputs.is_some()
            && self.binding == other.binding
            && self.observation.runner == other.observation.runner
            && self.inputs == other.inputs
    }
}

/// Reads declared input files from subject trees, once per tree.
pub(super) struct Trees {
    view: Box<dyn RepositoryView>,
    entries: BTreeMap<String, Vec<TreeEntry>>,
}

impl Trees {
    pub(super) fn open(repositories: &dyn RepositoryProvider, run: &Run) -> Result<Self> {
        Ok(Self {
            view: repository_for_run(repositories, run)?,
            entries: BTreeMap::new(),
        })
    }

    /// The object of every file under the binding's declared inputs for `case`.
    pub(super) fn inputs(
        &mut self,
        tree: &str,
        binding: &Binding,
        case: &str,
    ) -> Result<Option<BTreeMap<String, String>>> {
        let Some(report) = &binding.case_report else {
            return Ok(None);
        };
        let declared: Vec<&String> = report
            .verifier_inputs
            .iter()
            .chain(report.case_inputs.get(case).into_iter().flatten())
            .collect();
        if declared.is_empty() {
            return Ok(None);
        }
        if !self.entries.contains_key(tree) {
            let entries = self.view.entries(tree)?;
            self.entries.insert(tree.to_owned(), entries);
        }
        Ok(Some(
            self.entries[tree]
                .iter()
                .filter(|entry| {
                    declared
                        .iter()
                        .any(|input| Path::new(&entry.path).starts_with(input))
                })
                .map(|entry| (entry.path.clone(), entry.object.clone()))
                .collect(),
        ))
    }
}

pub(super) fn fingerprint(inputs: &BTreeMap<String, String>) -> Result<String> {
    Ok(digest(&serde_json::to_vec(inputs)?))
}

/// Every attempt's result for each named case, with the inputs kept for it.
pub fn case_history(
    context: RunContext<'_>,
    run_id: &str,
    case: Option<&str>,
) -> Result<CaseHistory> {
    let run = read_run(context, run_id)?;
    let mut trees = Trees::open(context.repositories, &run)?;
    let mut cases = Vec::new();
    for (verifier, name) in declared_cases(&run) {
        if case.is_some_and(|wanted| wanted != name) {
            continue;
        }
        let seen = observe(&run, &mut trees, verifier, name)?;
        let latest = seen.last();
        let kept_inputs = run
            .kept_inputs
            .iter()
            .filter(|input| input.verifier == verifier && input.case == name)
            .map(|input| {
                let replays: Vec<&Attempt> = run
                    .attempts
                    .iter()
                    .filter(|attempt| {
                        attempt.binding.id == verifier
                            && attempt.input.as_ref() == Some(&input.digest)
                    })
                    .collect();
                let results = replays.iter().map(|attempt| {
                    let result = classify(attempt, name);
                    let decided = (attempt.disposition == AttemptState::Finished
                        && result.usable())
                    .then_some(result == CaseResult::Failed);
                    (*attempt, decided)
                });
                KeptView {
                    replay_qualified: replay_qualified(input, latest.map(current_conditions)),
                    reproduction: reproduction(input, results),
                    replays: replays.iter().map(|attempt| attempt.id.clone()).collect(),
                    input: input.clone(),
                }
            })
            .collect();
        cases.push(CaseRecord {
            verifier: verifier.to_owned(),
            case: name.to_owned(),
            observations: seen.into_iter().map(|seen| seen.observation).collect(),
            kept_inputs,
        });
    }
    Ok(CaseHistory {
        schema_version: VERSION,
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        baseline: run.baseline.clone(),
        cases,
    })
}

/// Compare the candidate's results for a case with the baseline's under matched conditions.
pub fn attribute(
    context: RunContext<'_>,
    run_id: &str,
    case: &str,
    verifier: Option<&str>,
    candidate: Option<&str>,
) -> Result<Attribution> {
    let run = read_run(context, run_id)?;
    let mut trees = Trees::open(context.repositories, &run)?;
    let declaring: BTreeSet<&str> = declared_cases(&run)
        .into_iter()
        .filter(|(id, name)| *name == case && verifier.is_none_or(|wanted| wanted == *id))
        .map(|(id, _)| id)
        .collect();
    let mut report = Attribution {
        schema_version: VERSION,
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        case: case.to_owned(),
        verifier: verifier.map(str::to_owned),
        baseline: run.baseline.clone(),
        candidate: None,
        verdict: Verdict::NoCaseVisibility,
        candidate_violation_observed: false,
        baseline_matched: Counts::default(),
        candidate_matched: Counts::default(),
        differences: Vec::new(),
        not_comparable: None,
        needed: Needed::None,
        observations: Vec::new(),
    };
    let verifier = match declaring.len() {
        0 => return Ok(report),
        1 => declaring.into_iter().next().unwrap_or_default(),
        _ => {
            return Err(
                format!("several verifiers declare case {case}; name one with --verifier").into(),
            );
        }
    };
    report.verifier = Some(verifier.to_owned());
    let seen = observe(&run, &mut trees, verifier, case)?;
    let candidate = match candidate {
        Some(reference) => Some(trees.view.tree(reference)?),
        None => seen
            .iter()
            .rev()
            .find(|seen| seen.observation.role == SubjectRole::Candidate)
            .map(|seen| seen.observation.subject.clone()),
    };
    if candidate.as_deref() == Some(run.baseline.as_str()) {
        return Err("the candidate is the run's baseline; name another subject".into());
    }
    report.candidate = candidate.clone();
    let (baseline, candidate): (Vec<&Seen>, Vec<&Seen>) = seen
        .iter()
        .filter(|seen| {
            seen.observation.subject == run.baseline
                || Some(&seen.observation.subject) == candidate.as_ref()
        })
        .partition(|seen| seen.observation.role == SubjectRole::Baseline);
    report.observations = seen
        .iter()
        .filter(|seen| {
            seen.observation.role == SubjectRole::Baseline
                || Some(&seen.observation.subject) == report.candidate.as_ref()
        })
        .map(|seen| seen.observation.clone())
        .collect();
    let judged = judge(&baseline, &candidate);
    report.verdict = judged.verdict;
    report.needed = judged.needed;
    report.candidate_violation_observed = judged.candidate.failed > 0;
    report.baseline_matched = judged.baseline;
    report.candidate_matched = judged.candidate;
    report.differences = judged.differences;
    report.not_comparable = judged.not_comparable;
    Ok(report)
}

struct Judgement {
    verdict: Verdict,
    needed: Needed,
    baseline: Counts,
    candidate: Counts,
    differences: Vec<Difference>,
    not_comparable: Option<String>,
}

/// What a case result was observed under: the instrument (command and
/// declared input files) and the runner it ran on.
fn seen_key(seen: &Seen) -> Result<crate::comparability::Key> {
    let binding = serde_json::to_vec(seen.binding)?;
    Ok(crate::comparability::Key {
        budget: None,
        environment: seen.observation.runner.clone(),
        evaluator: Some(match &seen.inputs {
            Some(inputs) => format!("{}:{}", digest(&binding), fingerprint(inputs)?),
            None => digest(&binding),
        }),
        model: None,
    })
}

fn judge(baseline: &[&Seen], candidate: &[&Seen]) -> Judgement {
    let mut judgement = Judgement {
        verdict: Verdict::NoCandidateObservation,
        needed: Needed::ObserveCandidate,
        baseline: Counts::default(),
        candidate: Counts::default(),
        differences: Vec::new(),
        not_comparable: None,
    };
    if candidate.is_empty() {
        return judgement;
    }
    let Some(reference) = usable(candidate)
        .into_iter()
        .rev()
        .find(|seen| seen.observation.result == CaseResult::Failed)
    else {
        judgement.verdict = if usable(candidate).is_empty() {
            Verdict::CandidateInconclusive
        } else {
            judgement.needed = Needed::None;
            Verdict::CandidatePassed
        };
        return judgement;
    };
    let count = |side: &[&Seen]| {
        let mut counts = Counts::default();
        for seen in usable(side)
            .into_iter()
            .filter(|seen| seen.matches(reference))
        {
            match seen.observation.result {
                CaseResult::Passed => counts.passed += 1,
                _ => counts.failed += 1,
            }
        }
        counts
    };
    judgement.candidate = count(candidate);
    judgement.baseline = count(baseline);
    if reference.inputs.is_none() {
        judgement.candidate = Counts {
            passed: 0,
            failed: 1,
        };
    }
    let (base, cand) = (&judgement.baseline, &judgement.candidate);
    let matched = base.passed + base.failed;
    (judgement.verdict, judgement.needed) = if usable(baseline).is_empty() {
        (Verdict::BaselineUnobserved, Needed::ObserveBaseline)
    } else if matched == 0 {
        let latest = usable(baseline).into_iter().last();
        judgement.differences = latest.map_or_else(Vec::new, |base| differences(base, reference));
        judgement.not_comparable = latest
            .and_then(|base| seen_key(base).ok().zip(seen_key(reference).ok()))
            .and_then(|(base, cand)| base.compare(&cand).err())
            .map(|error| error.label());
        (Verdict::ConditionsUnmatched, Needed::ObserveBaseline)
    } else if (base.passed > 0 && base.failed > 0) || (cand.passed > 0) {
        (Verdict::Intermittent, Needed::ControlTrigger)
    } else if base.passed == 0 {
        (Verdict::ExistingFailureMode, Needed::None)
    } else if base.passed >= REPEATS && cand.failed >= REPEATS {
        (Verdict::RegressionObserved, Needed::None)
    } else {
        (Verdict::DivergentPair, Needed::RepeatBoth)
    };
    judgement
}

fn usable<'s, 'b>(side: &[&'s Seen<'b>]) -> Vec<&'s Seen<'b>> {
    side.iter()
        .copied()
        .filter(|seen| seen.observation.result.usable())
        .collect()
}

fn differences(baseline: &Seen, candidate: &Seen) -> Vec<Difference> {
    let mut found = Vec::new();
    let mut add = |aspect, paths| found.push(Difference { aspect, paths });
    if baseline.binding != candidate.binding {
        add(Aspect::Binding, Vec::new());
    }
    if baseline.observation.runner != candidate.observation.runner {
        add(Aspect::Runner, Vec::new());
    }
    match (&baseline.inputs, &candidate.inputs) {
        (Some(base), Some(cand)) if base != cand => {
            let paths: BTreeSet<&String> = base
                .iter()
                .chain(cand)
                .filter(|(path, object)| {
                    base.get(*path) != Some(object) || cand.get(*path) != Some(object)
                })
                .map(|(path, _)| path)
                .collect();
            add(Aspect::VerifierInputs, paths.into_iter().cloned().collect());
        }
        (Some(_), Some(_)) => {}
        _ => add(Aspect::InputsUndeclared, Vec::new()),
    }
    found
}

fn read_run(context: RunContext<'_>, run_id: &str) -> Result<Run> {
    if !context.store.exists() {
        return Err("run store does not exist".into());
    }
    let records = context.store.read()?;
    Ok(load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?)
}

/// Every (verifier, case) a binding of the run names, in order.
fn declared_cases(run: &Run) -> BTreeSet<(&str, &str)> {
    run.bindings
        .iter()
        .chain(run.attempts.iter().map(|attempt| &attempt.binding))
        .filter_map(|binding| Some((binding.id.as_str(), binding.case_report.as_deref()?)))
        .flat_map(|(id, report)| {
            report
                .required_cases()
                .iter()
                .map(move |name| (id, name.as_str()))
        })
        .collect()
}

fn observe<'a>(
    run: &'a Run,
    trees: &mut Trees,
    verifier: &str,
    case: &str,
) -> Result<Vec<Seen<'a>>> {
    let mut seen = Vec::new();
    for (index, attempt) in run.attempts.iter().enumerate() {
        if attempt.binding.id != verifier || attempt.input.is_some() {
            continue;
        }
        let inputs = trees.inputs(&attempt.subject, &attempt.binding, case)?;
        seen.push(Seen {
            observation: CaseObservation {
                sequence: u32::try_from(index + 1)?,
                attempt_id: attempt.id.clone(),
                subject: attempt.subject.clone(),
                role: if attempt.subject == run.baseline {
                    SubjectRole::Baseline
                } else {
                    SubjectRole::Candidate
                },
                task_revision: attempt.task_revision,
                runner: attempt.runner.clone(),
                attempt: attempt.disposition,
                process: attempt.receipt.as_ref().map(|receipt| receipt.outcome),
                result: classify(attempt, case),
                inputs: inputs.as_ref().map(fingerprint).transpose()?,
            },
            binding: &attempt.binding,
            inputs,
        });
    }
    Ok(seen)
}

/// The conditions a replay of a seed or token would run under now.
fn current_conditions<'a>(seen: &'a Seen<'a>) -> (&'a Binding, Option<&'a str>, Option<&'a str>) {
    (
        seen.binding,
        seen.observation.runner.as_deref(),
        seen.observation.inputs.as_deref(),
    )
}

fn classify(attempt: &Attempt, case: &str) -> CaseResult {
    if attempt.binding.case_report.is_none() {
        return CaseResult::SuiteSummaryOnly;
    }
    let Some(receipt) = &attempt.receipt else {
        return match attempt.disposition {
            AttemptState::OutcomeUnknown => CaseResult::OutcomeUnknown,
            AttemptState::Retired => CaseResult::NotStarted,
            _ => CaseResult::Pending,
        };
    };
    match receipt.outcome {
        Outcome::CommandSucceeded | Outcome::CommandFailed => {}
        Outcome::DeadlineExceeded | Outcome::Hung => return CaseResult::DeadlineExceeded,
        Outcome::Unknown | Outcome::Cancelled => return CaseResult::Interrupted,
        Outcome::LaunchUnavailable
        | Outcome::ScopeChangedBeforeStart
        | Outcome::DeadlineExpiredBeforeStart
        | Outcome::ClockUnresolvedBeforeStart
        | Outcome::CancelledBeforeStart
        | Outcome::TaskRevisedBeforeStart => return CaseResult::NotStarted,
    }
    let report = receipt.exit().and_then(|exit| exit.case_report.as_ref());
    match report {
        None => CaseResult::ReportUnavailable,
        Some(report) if report.disposition == ReportState::Unavailable => {
            CaseResult::ReportUnavailable
        }
        Some(_) if receipt.agreeing_case_report().is_none() => CaseResult::ReportConflictsWithExit,
        Some(report) => match report.case(case) {
            Some(CaseState::Passed) => CaseResult::Passed,
            Some(CaseState::Failed) => CaseResult::Failed,
            Some(CaseState::Skipped) => CaseResult::Skipped,
            Some(CaseState::Todo) => CaseResult::Todo,
            Some(CaseState::Ambiguous) => CaseResult::Ambiguous,
            Some(CaseState::Missing) | None => CaseResult::NotReported,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(text: &str) -> Binding {
        serde_json::from_str(text).unwrap()
    }

    const BINDING: &str = r#"{"id":"export","stage":"verify","path_prefixes":[],
        "argv":["/bin/sh","verify.sh"],"criterion":"CONTRIBUTING.md"}"#;

    fn seen<'a>(
        binding: &'a Binding,
        role: SubjectRole,
        result: CaseResult,
        script: &str,
    ) -> Seen<'a> {
        Seen {
            observation: CaseObservation {
                sequence: 1,
                attempt_id: "a".into(),
                subject: format!("{role:?}"),
                role,
                task_revision: 0,
                runner: Some("docker".into()),
                attempt: AttemptState::Finished,
                process: None,
                result,
                inputs: None,
            },
            binding,
            inputs: Some(BTreeMap::from([("verify.sh".into(), script.into())])),
        }
    }

    fn verdict(baseline: &[Seen], candidate: &[Seen]) -> (Verdict, Needed) {
        let baseline: Vec<&Seen> = baseline.iter().collect();
        let candidate: Vec<&Seen> = candidate.iter().collect();
        let judged = judge(&baseline, &candidate);
        (judged.verdict, judged.needed)
    }

    #[test]
    fn matched_results_decide_the_verdict() {
        use CaseResult::{DeadlineExceeded, Failed, Passed};
        use SubjectRole::{Baseline as B, Candidate as C};
        let binding = binding(BINDING);
        let s = |role, result| seen(&binding, role, result, "v1");
        assert_eq!(
            verdict(&[], &[s(C, DeadlineExceeded)]),
            (Verdict::CandidateInconclusive, Needed::ObserveCandidate)
        );
        assert_eq!(
            verdict(&[s(B, Failed)], &[s(C, Passed)]),
            (Verdict::CandidatePassed, Needed::None)
        );
        assert_eq!(
            verdict(&[s(B, DeadlineExceeded)], &[s(C, Failed)]),
            (Verdict::BaselineUnobserved, Needed::ObserveBaseline)
        );
        assert_eq!(
            verdict(&[s(B, Failed)], &[s(C, Failed)]),
            (Verdict::ExistingFailureMode, Needed::None)
        );
        assert_eq!(
            verdict(&[s(B, Passed)], &[s(C, Failed)]),
            (Verdict::DivergentPair, Needed::RepeatBoth)
        );
        assert_eq!(
            verdict(&[s(B, Passed), s(B, Passed)], &[s(C, Failed), s(C, Failed)]),
            (Verdict::RegressionObserved, Needed::None)
        );
        assert_eq!(
            verdict(&[s(B, Passed), s(B, Failed)], &[s(C, Failed)]),
            (Verdict::Intermittent, Needed::ControlTrigger)
        );
        assert_eq!(
            verdict(&[s(B, Passed)], &[s(C, Failed), s(C, Passed)]),
            (Verdict::Intermittent, Needed::ControlTrigger)
        );
    }

    #[test]
    fn unmatched_conditions_name_their_differences() {
        let binding = binding(BINDING);
        let base = seen(&binding, SubjectRole::Baseline, CaseResult::Passed, "v1");
        let cand = seen(&binding, SubjectRole::Candidate, CaseResult::Failed, "v2");
        let judged = judge(&[&base], &[&cand]);
        assert_eq!(judged.verdict, Verdict::ConditionsUnmatched);
        assert_eq!(
            judged.differences,
            [Difference {
                aspect: Aspect::VerifierInputs,
                paths: vec!["verify.sh".into()],
            }]
        );
        let mut undeclared = seen(&binding, SubjectRole::Candidate, CaseResult::Failed, "v1");
        undeclared.inputs = None;
        undeclared.observation.runner = None;
        let judged = judge(&[&base], &[&undeclared]);
        assert_eq!(judged.verdict, Verdict::ConditionsUnmatched);
        let aspects: Vec<Aspect> = judged.differences.iter().map(|d| d.aspect).collect();
        assert_eq!(aspects, [Aspect::Runner, Aspect::InputsUndeclared]);
    }
}
