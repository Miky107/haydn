//! Honest checks (ADR 0092): a receipt says what was proven, never more.
//!
//! Every rule here is a pure function over the case model of
//! [`reports::cases`](crate::reports::cases) and over facts a runner
//! reports. A verifier that prints no case-level report is labelled "case
//! count unknown": the label is a fact on the receipt, never a pass and
//! never a skip. Nothing here knows a language or a test framework.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::reports::cases::{Outcome, Results};

/// The label a receipt carries when its verifier printed no case-level
/// report.
pub const CASE_COUNT_UNKNOWN: &str = "case count unknown";

// ---------------------------------------------------------------------------
// Evidence: zero cases is not green.

/// Whether a case-level result proves anything.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Evidence {
    /// Cases ran, at least as many as on the base for the same selection.
    Sufficient { run: usize },
    /// Nothing was proven.
    NoEvidence { why: NoEvidence },
    /// The verifier printed no case-level report: the count is unknown. It
    /// does not block by itself and is never a pass or a skip.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum NoEvidence {
    /// No case ran.
    ZeroCases,
    /// Fewer cases ran than the same verifier ran on the base tree.
    FewerThanBase { run: usize, base: usize },
    /// Every case that ran is quarantined, so none proves anything.
    OnlyQuarantined,
}

impl Evidence {
    pub fn blocks(&self) -> bool {
        matches!(self, Self::NoEvidence { .. })
    }

    pub fn describe(&self) -> String {
        match self {
            Self::Sufficient { run } => format!("{run} cases ran"),
            Self::Unknown => CASE_COUNT_UNKNOWN.to_owned(),
            Self::NoEvidence {
                why: NoEvidence::ZeroCases,
            } => "no evidence: 0 cases ran".to_owned(),
            Self::NoEvidence {
                why: NoEvidence::FewerThanBase { run, base },
            } => format!("no evidence: {run} cases ran, {base} on the base tree"),
            Self::NoEvidence {
                why: NoEvidence::OnlyQuarantined,
            } => "no evidence: every case that ran is quarantined".to_owned(),
        }
    }
}

/// Judge a case-level result against the same verifier's result on the base
/// tree for the same selection. `None` means the verifier printed none.
pub fn assess(candidate: Option<&Results>, base: Option<&Results>) -> Evidence {
    let Some(candidate) = candidate else {
        return Evidence::Unknown;
    };
    let run = candidate.run_count();
    if run == 0 {
        return Evidence::NoEvidence {
            why: NoEvidence::ZeroCases,
        };
    }
    match base.map(Results::run_count) {
        Some(base) if run < base => Evidence::NoEvidence {
            why: NoEvidence::FewerThanBase { run, base },
        },
        _ => Evidence::Sufficient { run },
    }
}

// ---------------------------------------------------------------------------
// Flaky is computed, not claimed.

/// What the reruns of one failing case show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaseVerdict {
    /// Failed, then passed on a rerun: not green.
    Flaky,
    /// Failed on every attempt.
    Red,
    /// Known to flake and run anyway: tolerated, never counted as a pass.
    Quarantined,
}

/// How many times a case may run: once and one rerun, or three attempts for
/// a quarantined case.
pub fn max_attempts(quarantined: bool) -> usize {
    if quarantined { 3 } else { 2 }
}

/// Settle the cases that failed in `first` against the later attempts of the
/// same cases, oldest first. A case that passes in any later attempt is
/// flaky; one that never does is red. A quarantined case is tolerated
/// either way.
pub fn settle(
    first: &Results,
    reruns: &[Results],
    quarantined: &BTreeSet<String>,
) -> Vec<(String, CaseVerdict)> {
    first
        .failing()
        .into_iter()
        .map(|name| {
            let verdict = if quarantined.contains(&name) {
                CaseVerdict::Quarantined
            } else if reruns
                .iter()
                .any(|rerun| rerun.outcome(&name) == Some(Outcome::Pass))
            {
                CaseVerdict::Flaky
            } else {
                CaseVerdict::Red
            };
            (name, verdict)
        })
        .collect()
}

/// What the cases of a settled check add up to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    Green,
    Flaky,
    Red,
}

pub fn standing(verdicts: &[(String, CaseVerdict)]) -> Standing {
    if verdicts.iter().any(|(_, v)| *v == CaseVerdict::Red) {
        Standing::Red
    } else if verdicts.iter().any(|(_, v)| *v == CaseVerdict::Flaky) {
        Standing::Flaky
    } else {
        Standing::Green
    }
}

/// Passing cases the result may be credited with: a quarantined case that
/// passed this time is still not a pass.
pub fn credited_passes(results: &Results, quarantined: &BTreeSet<String>) -> usize {
    results
        .names()
        .filter(|name| results.outcome(name) == Some(Outcome::Pass) && !quarantined.contains(*name))
        .count()
}

/// Evidence after quarantine: when every case that ran is quarantined, none
/// proves anything.
pub fn assess_with_quarantine(
    candidate: Option<&Results>,
    base: Option<&Results>,
    quarantined: &BTreeSet<String>,
) -> Evidence {
    let evidence = assess(candidate, base);
    match (&evidence, candidate) {
        (Evidence::Sufficient { .. }, Some(results))
            if !quarantined.is_empty()
                && results
                    .names()
                    .filter(|name| results.outcome(name).is_some_and(Outcome::ran))
                    .all(|name| quarantined.contains(name)) =>
        {
            Evidence::NoEvidence {
                why: NoEvidence::OnlyQuarantined,
            }
        }
        _ => evidence,
    }
}

/// The argv a rerun of the failing cases runs, when the verifier says how to
/// select cases: its own argv and the selector once per case, `{case}`
/// replaced by the name. `None` reruns the whole verifier.
pub fn selected_argv(argv: &[String], select: &[String], cases: &[String]) -> Option<Vec<String>> {
    if select.is_empty() || cases.is_empty() {
        return None;
    }
    let mut selected = argv.to_vec();
    for case in cases {
        selected.extend(select.iter().map(|word| word.replace("{case}", case)));
    }
    Some(selected)
}

// ---------------------------------------------------------------------------
// "Could not run" is not "failed".

/// Why a check did not pass.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// The change is what the check judged.
    Diff,
    /// The check could not run or could not finish: a missing binary, the
    /// network, quota or disk. It proves nothing about the change.
    Environment { proof: Proof, detail: String },
}

/// How an environment cause is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Proof {
    /// Certain, from the runner: the command could not be executed, the
    /// image or pull failed, or there was no space.
    Launch,
    /// Inferred from generic markers in the output, and only when the
    /// verifier produced no case-level result. Confirm it on another runner.
    Output,
}

/// What a runner and a receipt let Haydn say about why a check did not run.
#[derive(Debug, Default)]
pub struct Facts<'a> {
    /// The runner could not start the command, and why.
    pub launch_failure: Option<&'a str>,
    /// The command's exit status, when it ran.
    pub exit_code: Option<i32>,
    /// The verifier printed a case-level result.
    pub case_results: bool,
    /// The output the command left, from both streams.
    pub output: &'a str,
}

/// The operating system's own error messages, which every language's
/// runtime passes through unchanged. They are generic markers, not output
/// formats of any tool.
const MARKERS: [&str; 12] = [
    "command not found",
    "no such file or directory",
    "permission denied",
    "connection refused",
    "could not resolve host",
    "temporary failure in name resolution",
    "network is unreachable",
    "connection timed out",
    "no space left on device",
    "disk quota exceeded",
    "cannot allocate memory",
    "too many open files",
];

/// Classify a check that did not pass. `None` when it passed.
pub fn classify(facts: &Facts<'_>) -> Option<Cause> {
    if let Some(detail) = facts.launch_failure {
        return Some(Cause::Environment {
            proof: Proof::Launch,
            detail: detail.to_owned(),
        });
    }
    if facts.exit_code.is_none_or(|code| code == 0) {
        return None;
    }
    if facts.case_results {
        return Some(Cause::Diff);
    }
    // The shell's own statuses for a command it could not execute or find.
    if let Some(code @ (126 | 127)) = facts.exit_code {
        return Some(Cause::Environment {
            proof: Proof::Output,
            detail: format!("exit status {code}: a command was not executable or not found"),
        });
    }
    let lowered = facts.output.to_lowercase();
    match MARKERS.iter().find(|marker| lowered.contains(*marker)) {
        Some(marker) => Some(Cause::Environment {
            proof: Proof::Output,
            detail: format!("the output says {marker:?}"),
        }),
        None => Some(Cause::Diff),
    }
}

impl Cause {
    pub fn is_environment(&self) -> bool {
        matches!(self, Self::Environment { .. })
    }

    /// What the agent does next.
    pub fn advice(&self) -> Option<&'static str> {
        match self {
            Self::Diff => None,
            Self::Environment {
                proof: Proof::Launch,
                ..
            } => Some("the check could not run here; fix the environment and run it again"),
            Self::Environment {
                proof: Proof::Output,
                ..
            } => Some(
                "the output suggests the environment, which is inferred, not certain: confirm it on another runner",
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Hung processes.

/// The policy values of the hang rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HangPolicy {
    /// How long output may stay still while the CPU idles.
    pub seconds: u32,
    /// The CPU the process tree may use over that time and still be idle,
    /// in thousandths of one CPU.
    pub milli_cpu: u32,
}

impl HangPolicy {
    pub const SECONDS: u32 = 300;
    pub const MILLI_CPU: u32 = 100;

    pub const DEFAULT: Self = Self {
        seconds: Self::SECONDS,
        milli_cpu: Self::MILLI_CPU,
    };
}

/// Decides, from samples, that a process tree hung: its output did not
/// grow and its CPU use stayed under the threshold for the whole window.
#[derive(Debug)]
pub struct HangWatch {
    policy: HangPolicy,
    /// When the current quiet window began, the output length and the
    /// cumulative CPU then.
    window: Option<(u64, u64, u64)>,
    cpu_high: u64,
}

impl HangWatch {
    pub fn new(policy: HangPolicy) -> Self {
        Self {
            policy,
            window: None,
            cpu_high: 0,
        }
    }

    /// Take one sample: `now_ms` on any monotonic clock, the bytes of output
    /// so far and the CPU milliseconds the tree has used in all. `true` when
    /// the process hung.
    pub fn sample(&mut self, now_ms: u64, output_len: u64, cpu_ms: u64) -> bool {
        // A child that exited takes its CPU time out of the total.
        self.cpu_high = self.cpu_high.max(cpu_ms);
        let cpu = self.cpu_high;
        let (start, length, started_cpu) = *self.window.get_or_insert((now_ms, output_len, cpu));
        if output_len != length {
            self.window = Some((now_ms, output_len, cpu));
            return false;
        }
        let quiet_ms = now_ms.saturating_sub(start);
        if quiet_ms < u64::from(self.policy.seconds) * 1000 {
            return false;
        }
        // Used CPU against the CPU the threshold allows over the window.
        let used = cpu.saturating_sub(started_cpu);
        let allowed = quiet_ms * u64::from(self.policy.milli_cpu) / 1000;
        if used <= allowed {
            return true;
        }
        // Busy: the window slides, so a process that stops later is caught.
        self.window = Some((now_ms, output_len, cpu));
        false
    }
}

// ---------------------------------------------------------------------------
// Vacuous new tests.

/// The cases the change adds: present on the candidate, absent on the base.
pub fn added_cases(base: &Results, candidate: &Results) -> Vec<String> {
    candidate
        .names()
        .filter(|name| base.outcome(name).is_none())
        .map(str::to_owned)
        .collect()
}

/// Why a new case is not shown to test anything.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Vacuous {
    pub case: String,
    pub why: VacuousWhy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VacuousWhy {
    /// It still passes with the unit under test doing nothing.
    StillPasses,
    /// The faulted run did not report it, so it was not shown to fail.
    NotReported,
}

/// The new cases that did not fail under a null-implementation fault. A case
/// that skipped under it did not fail either.
pub fn vacuous(added: &[String], faulted: &Results) -> Vec<Vacuous> {
    added
        .iter()
        .filter_map(|case| {
            let why = match faulted.outcome(case) {
                Some(outcome) if outcome.failing() => return None,
                Some(_) => VacuousWhy::StillPasses,
                None => VacuousWhy::NotReported,
            };
            Some(Vacuous {
                case: case.clone(),
                why,
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Valid mutants.

/// What one mutant showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MutantStatus {
    /// The check failed on the mutant and passed on the unmutated copy.
    Killed,
    /// The check passed on the mutant: changed logic no case covers.
    Survived,
    /// The mutant did not build or load, so it says nothing about the tests.
    NonCompiling,
    /// The mutant ran out of time.
    TimedOut,
    /// A failure counts as a kill only when the unmutated copy passed in the
    /// same sandbox; this one did not, or was not run.
    Invalid,
    /// No site of the change is reached by any case.
    Uncovered,
}

/// What the runs of one mutant and of the unmutated copy showed.
#[derive(Debug, Clone, Copy)]
pub struct MutantRun {
    pub mutant_failed: bool,
    pub timed_out: bool,
    /// The mutant could not be built: the check ended without a case-level
    /// result, with a launch-level failure or an exit that is no test
    /// failure. The caller decides from the runner's facts.
    pub did_not_build: bool,
    /// The unmutated copy passed in the same sandbox. `None`: not run.
    pub control_passed: Option<bool>,
}

pub fn mutant_status(run: &MutantRun) -> MutantStatus {
    if run.timed_out {
        return MutantStatus::TimedOut;
    }
    if run.did_not_build {
        return MutantStatus::NonCompiling;
    }
    if !run.mutant_failed {
        return MutantStatus::Survived;
    }
    match run.control_passed {
        Some(true) => MutantStatus::Killed,
        _ => MutantStatus::Invalid,
    }
}

/// A mutation score that never hides what it did not measure.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct MutantTally {
    pub killed: usize,
    pub survived: usize,
    pub non_compiling: usize,
    pub timed_out: usize,
    pub invalid: usize,
    pub uncovered: usize,
}

impl MutantTally {
    pub fn add(&mut self, status: MutantStatus) {
        match status {
            MutantStatus::Killed => self.killed += 1,
            MutantStatus::Survived => self.survived += 1,
            MutantStatus::NonCompiling => self.non_compiling += 1,
            MutantStatus::TimedOut => self.timed_out += 1,
            MutantStatus::Invalid => self.invalid += 1,
            MutantStatus::Uncovered => self.uncovered += 1,
        }
    }

    /// Killed over killed and survived, in percent. Mutants that could not
    /// be judged and sites no case reaches stay out of the quotient and are
    /// reported beside it, never folded in.
    pub fn score(&self) -> Option<f64> {
        let judged = self.killed + self.survived;
        (judged > 0).then(|| self.killed as f64 * 100.0 / judged as f64)
    }

    /// The bar on uncovered sites: none on touched units.
    pub fn uncovered_clear(&self) -> bool {
        self.uncovered == 0
    }
}

// ---------------------------------------------------------------------------
// Wider qualification.

/// The cases a qualification may run (ADR 0075 required only the first).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QualCase {
    /// A violation: the check must fail.
    #[default]
    Fault,
    /// No violation: the check must pass.
    Control,
    /// The verifier's own command or input is broken: the check must fail.
    ToolError,
    /// A change just under the threshold: the check must pass.
    BelowThreshold,
}

impl QualCase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fault => "fault",
            Self::Control => "control",
            Self::ToolError => "tool_error",
            Self::BelowThreshold => "below_threshold",
        }
    }

    pub fn expects(self) -> &'static str {
        match self {
            Self::Fault | Self::ToolError => "fail",
            Self::Control | Self::BelowThreshold => "pass",
        }
    }
}

/// What a qualification run showed, whatever the verifier's format.
#[derive(Debug, Clone, Copy, Default)]
pub struct Observed {
    pub command_passed: bool,
    /// The report is worse than the base's.
    pub regressed: bool,
    /// The report is no usable report, or proves nothing.
    pub no_evidence: bool,
    /// Touched units owe something against the bars.
    pub owes: bool,
    /// With a case-level result: whether a case failed that did not fail on
    /// the candidate. `None` when the verifier printed no case-level result,
    /// where only its exit status says anything.
    pub caught: Option<bool>,
}

/// The cases that failed on a seeded-fault tree and did not on the tree it
/// was seeded into (or, lacking that, the run's base): what a fault was
/// caught by. A failing command with none of them shows no test noticed.
pub fn caught_cases(faulted: &Results, reference: Option<&Results>) -> Vec<String> {
    faulted
        .failing()
        .into_iter()
        .filter(|name| {
            !reference.is_some_and(|before| before.outcome(name).is_some_and(Outcome::failing))
        })
        .collect()
}

/// Whether the check behaved as the case demands.
pub fn judge(case: QualCase, seen: &Observed) -> bool {
    match case {
        QualCase::Fault => match seen.caught {
            Some(caught) => caught || seen.regressed,
            None => !seen.command_passed || seen.regressed,
        },
        QualCase::ToolError => !seen.command_passed || seen.no_evidence,
        QualCase::Control => seen.command_passed && !seen.regressed && !seen.no_evidence,
        QualCase::BelowThreshold => {
            seen.command_passed && !seen.regressed && !seen.no_evidence && !seen.owes
        }
    }
}

/// The files `--tool-error` breaks: the instrument's declared inputs, else the
/// words of its command that name a file of the tree. Haydn does not guess
/// further; a verifier that names no file declares its inputs.
pub fn tool_error_targets(
    inputs: &[String],
    argv: &[String],
    tree: &BTreeSet<String>,
) -> Vec<String> {
    let named: Vec<&String> = if inputs.is_empty() {
        argv.iter().skip(1).collect()
    } else {
        inputs.iter().collect()
    };
    let mut found: Vec<String> = named
        .into_iter()
        .filter(|path| tree.contains(*path))
        .cloned()
        .collect();
    found.sort();
    found.dedup();
    found
}

// ---------------------------------------------------------------------------
// Narrowing.

/// A receipt satisfies a criterion only when it ran the verifier as
/// declared: no selection of cases or files narrowed it.
pub fn covers_criterion(selection: &[String]) -> bool {
    selection.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::cases::Case;

    fn results(cases: &[(&str, Outcome)]) -> Results {
        Results::new(
            cases.iter().map(|(name, outcome)| Case {
                name: (*name).to_owned(),
                outcome: *outcome,
            }),
            None,
        )
        .unwrap()
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn zero_cases_is_no_evidence_and_so_is_fewer_than_the_base() {
        let empty = Results::new([], Some(0)).unwrap();
        assert_eq!(
            assess(Some(&empty), None),
            Evidence::NoEvidence {
                why: NoEvidence::ZeroCases
            }
        );
        let base = results(&[("a", Outcome::Pass), ("b", Outcome::Pass)]);
        let fewer = results(&[("a", Outcome::Pass)]);
        assert_eq!(
            assess(Some(&fewer), Some(&base)),
            Evidence::NoEvidence {
                why: NoEvidence::FewerThanBase { run: 1, base: 2 }
            }
        );
        assert_eq!(
            assess(Some(&base), Some(&fewer)),
            Evidence::Sufficient { run: 2 }
        );
        assert!(assess(Some(&fewer), Some(&base)).blocks());
    }

    #[test]
    fn a_skipped_case_is_not_a_case_that_ran() {
        let skipped = results(&[("a", Outcome::Skip)]);
        assert!(assess(Some(&skipped), None).blocks());
    }

    #[test]
    fn no_case_level_report_is_unknown_never_a_pass_or_a_skip() {
        let evidence = assess(None, None);
        assert_eq!(evidence, Evidence::Unknown);
        assert!(!evidence.blocks());
        assert_eq!(evidence.describe(), CASE_COUNT_UNKNOWN);
    }

    #[test]
    fn a_quarantined_case_never_counts_as_a_pass() {
        let run = results(&[("flaky", Outcome::Pass), ("ok", Outcome::Pass)]);
        let quarantined = set(&["flaky"]);
        assert_eq!(credited_passes(&run, &quarantined), 1);
        let only = results(&[("flaky", Outcome::Pass)]);
        assert_eq!(
            assess_with_quarantine(Some(&only), None, &quarantined),
            Evidence::NoEvidence {
                why: NoEvidence::OnlyQuarantined
            }
        );
        assert!(!assess_with_quarantine(Some(&run), None, &quarantined).blocks());
    }

    #[test]
    fn a_case_that_passes_on_the_rerun_is_flaky_and_one_that_fails_twice_is_red() {
        let first = results(&[
            ("a", Outcome::Fail),
            ("b", Outcome::Error),
            ("c", Outcome::Pass),
        ]);
        let rerun = results(&[("a", Outcome::Pass), ("b", Outcome::Fail)]);
        let settled = settle(&first, &[rerun], &BTreeSet::new());
        assert_eq!(
            settled,
            [
                ("a".to_owned(), CaseVerdict::Flaky),
                ("b".to_owned(), CaseVerdict::Red)
            ]
        );
        assert_eq!(standing(&settled), Standing::Red);
        assert_eq!(standing(&settled[..1]), Standing::Flaky);
        assert_eq!(standing(&[]), Standing::Green);
    }

    #[test]
    fn a_failure_with_no_rerun_is_red_and_quarantine_tolerates_it() {
        let first = results(&[("a", Outcome::Fail)]);
        assert_eq!(settle(&first, &[], &BTreeSet::new())[0].1, CaseVerdict::Red);
        let tolerated = settle(&first, &[], &set(&["a"]));
        assert_eq!(tolerated[0].1, CaseVerdict::Quarantined);
        assert_eq!(standing(&tolerated), Standing::Green);
        assert_eq!((max_attempts(false), max_attempts(true)), (2, 3));
    }

    #[test]
    fn a_rerun_runs_only_the_failing_cases_when_the_verifier_selects_them() {
        let argv = ["run".to_owned()];
        let select = ["--only".to_owned(), "{case}".to_owned()];
        let cases = ["a b".to_owned(), "c".to_owned()];
        assert_eq!(
            selected_argv(&argv, &select, &cases).unwrap(),
            ["run", "--only", "a b", "--only", "c"]
        );
        assert_eq!(selected_argv(&argv, &[], &cases), None);
        assert_eq!(selected_argv(&argv, &select, &[]), None);
    }

    fn facts<'a>(output: &'a str, code: i32, cases: bool) -> Facts<'a> {
        Facts {
            exit_code: Some(code),
            case_results: cases,
            output,
            ..Facts::default()
        }
    }

    #[test]
    fn a_launch_failure_is_certainly_the_environment() {
        let cause = classify(&Facts {
            launch_failure: Some("no such executable"),
            ..Facts::default()
        })
        .unwrap();
        assert!(matches!(
            cause,
            Cause::Environment {
                proof: Proof::Launch,
                ..
            }
        ));
        assert_eq!(
            cause.advice(),
            Some("the check could not run here; fix the environment and run it again")
        );
    }

    #[test]
    fn an_environment_marker_is_inferred_only_without_case_results() {
        let inferred = classify(&facts("curl: Could not resolve host: x", 6, false)).unwrap();
        assert!(matches!(
            inferred,
            Cause::Environment {
                proof: Proof::Output,
                ..
            }
        ));
        assert!(inferred.advice().unwrap().contains("another runner"));
        // The same words next to case results are the diff's failure.
        assert_eq!(
            classify(&facts("connection refused", 1, true)),
            Some(Cause::Diff)
        );
        assert_eq!(
            classify(&facts("assertion failed", 1, false)),
            Some(Cause::Diff)
        );
        assert_eq!(classify(&facts("", 0, false)), None);
        // The shell's status for a command it could not run is inferred too.
        assert!(matches!(
            classify(&facts("", 127, false)),
            Some(Cause::Environment {
                proof: Proof::Output,
                ..
            })
        ));
        assert_eq!(classify(&facts("", 127, true)), Some(Cause::Diff));
    }

    #[test]
    fn disk_and_quota_are_environment_causes() {
        for text in ["No space left on device", "Disk quota exceeded"] {
            assert!(classify(&facts(text, 1, false)).unwrap().is_environment());
        }
    }

    const SECOND: u64 = 1000;

    #[test]
    fn a_silent_idle_process_hangs_after_the_window() {
        let mut watch = HangWatch::new(HangPolicy {
            seconds: 10,
            milli_cpu: 100,
        });
        assert!(!watch.sample(0, 5, 0));
        assert!(!watch.sample(9 * SECOND, 5, 10));
        assert!(watch.sample(10 * SECOND, 5, 20));
    }

    #[test]
    fn output_or_cpu_resets_the_window() {
        let policy = HangPolicy {
            seconds: 10,
            milli_cpu: 100,
        };
        let mut watch = HangWatch::new(policy);
        watch.sample(0, 5, 0);
        // Output grew at 9 s: the window starts again.
        assert!(!watch.sample(9 * SECOND, 6, 0));
        assert!(!watch.sample(18 * SECOND, 6, 0));
        assert!(watch.sample(19 * SECOND, 6, 0));
        // A busy process, silent but computing, is not hung.
        let mut busy = HangWatch::new(policy);
        busy.sample(0, 5, 0);
        assert!(!busy.sample(10 * SECOND, 5, 9 * SECOND));
        assert!(!busy.sample(19 * SECOND, 5, 18 * SECOND));
        // Until it goes idle for a whole window.
        assert!(!busy.sample(30 * SECOND, 5, 18 * SECOND));
        assert!(busy.sample(41 * SECOND, 5, 18 * SECOND));
    }

    #[test]
    fn the_defaults_are_five_minutes_and_a_tenth_of_a_cpu() {
        assert_eq!(HangPolicy::DEFAULT.seconds, 300);
        assert_eq!(HangPolicy::DEFAULT.milli_cpu, 100);
    }

    #[test]
    fn a_new_case_that_still_passes_under_the_null_fault_is_vacuous() {
        let base = results(&[("old", Outcome::Pass)]);
        let candidate = results(&[
            ("old", Outcome::Pass),
            ("real", Outcome::Pass),
            ("empty", Outcome::Pass),
            ("gone", Outcome::Pass),
        ]);
        let added = added_cases(&base, &candidate);
        assert_eq!(added, ["empty", "gone", "real"]);
        let faulted = results(&[
            ("old", Outcome::Pass),
            ("real", Outcome::Fail),
            ("empty", Outcome::Pass),
        ]);
        let found = vacuous(&added, &faulted);
        assert_eq!(
            found,
            [
                Vacuous {
                    case: "empty".into(),
                    why: VacuousWhy::StillPasses
                },
                Vacuous {
                    case: "gone".into(),
                    why: VacuousWhy::NotReported
                }
            ]
        );
        assert!(vacuous(&["real".to_owned()], &faulted).is_empty());
    }

    #[test]
    fn mutant_statuses_keep_what_is_not_a_kill_out_of_killed() {
        let run = |failed, timed_out, did_not_build, control| {
            mutant_status(&MutantRun {
                mutant_failed: failed,
                timed_out,
                did_not_build,
                control_passed: control,
            })
        };
        assert_eq!(run(true, false, false, Some(true)), MutantStatus::Killed);
        assert_eq!(run(true, false, false, Some(false)), MutantStatus::Invalid);
        assert_eq!(run(true, false, false, None), MutantStatus::Invalid);
        assert_eq!(
            run(true, false, true, Some(true)),
            MutantStatus::NonCompiling
        );
        assert_eq!(run(true, true, false, Some(true)), MutantStatus::TimedOut);
        assert_eq!(run(false, false, false, Some(true)), MutantStatus::Survived);
    }

    #[test]
    fn the_mutant_score_never_hides_uncovered_sites() {
        let mut tally = MutantTally::default();
        for status in [
            MutantStatus::Killed,
            MutantStatus::Killed,
            MutantStatus::Survived,
            MutantStatus::NonCompiling,
            MutantStatus::TimedOut,
            MutantStatus::Uncovered,
        ] {
            tally.add(status);
        }
        assert!((tally.score().unwrap() - 66.666).abs() < 0.01);
        assert!(!tally.uncovered_clear());
        assert_eq!(tally.non_compiling + tally.timed_out + tally.uncovered, 3);
        assert_eq!(MutantTally::default().score(), None);
        assert!(MutantTally::default().uncovered_clear());
    }

    #[test]
    fn a_fault_with_case_results_is_caught_only_by_a_case_that_did_not_fail_before() {
        let candidate = results(&[("a", Outcome::Pass), ("old", Outcome::Fail)]);
        let faulted = results(&[
            ("a", Outcome::Fail),
            ("old", Outcome::Fail),
            ("b", Outcome::Pass),
        ]);
        assert_eq!(caught_cases(&faulted, Some(&candidate)), ["a"]);
        assert_eq!(caught_cases(&faulted, None), ["a", "old"]);
        // The command failed, but no case did: nothing noticed the fault.
        let silent = Observed {
            caught: Some(false),
            ..Observed::default()
        };
        assert!(!judge(QualCase::Fault, &silent));
        let noticed = Observed {
            caught: Some(true),
            command_passed: true,
            ..Observed::default()
        };
        assert!(judge(QualCase::Fault, &noticed));
    }

    #[test]
    fn each_qualification_case_demands_its_behaviour() {
        let passed = Observed {
            command_passed: true,
            ..Observed::default()
        };
        let failed = Observed::default();
        let regressed = Observed {
            command_passed: true,
            regressed: true,
            ..Observed::default()
        };
        let empty = Observed {
            command_passed: true,
            no_evidence: true,
            ..Observed::default()
        };
        let owing = Observed {
            command_passed: true,
            owes: true,
            ..Observed::default()
        };
        // fault: must fail or regress.
        assert!(judge(QualCase::Fault, &failed));
        assert!(judge(QualCase::Fault, &regressed));
        assert!(!judge(QualCase::Fault, &passed));
        // control: must pass.
        assert!(judge(QualCase::Control, &passed));
        assert!(!judge(QualCase::Control, &failed));
        assert!(!judge(QualCase::Control, &regressed));
        assert!(!judge(QualCase::Control, &empty));
        // tool error: must fail, not pass; an empty report is no pass.
        assert!(judge(QualCase::ToolError, &failed));
        assert!(judge(QualCase::ToolError, &empty));
        assert!(!judge(QualCase::ToolError, &passed));
        // below threshold: must pass and owe nothing.
        assert!(judge(QualCase::BelowThreshold, &passed));
        assert!(!judge(QualCase::BelowThreshold, &owing));
        assert!(!judge(QualCase::BelowThreshold, &failed));
        assert_eq!(QualCase::ToolError.as_str(), "tool_error");
        assert_eq!(QualCase::Control.expects(), "pass");
    }

    #[test]
    fn a_tool_error_breaks_the_declared_inputs_or_the_files_the_command_names() {
        let tree: BTreeSet<String> = ["scripts/run.sh", "src/lib", "conf.toml"]
            .map(str::to_owned)
            .into();
        let argv = ["/bin/sh", "scripts/run.sh", "--all", "missing"].map(str::to_owned);
        assert_eq!(tool_error_targets(&[], &argv, &tree), ["scripts/run.sh"]);
        let inputs = ["conf.toml".to_owned(), "gone".to_owned()];
        assert_eq!(tool_error_targets(&inputs, &argv, &tree), ["conf.toml"]);
        assert!(tool_error_targets(&[], &["tool".to_owned()], &tree).is_empty());
    }

    #[test]
    fn a_narrowed_receipt_does_not_cover_a_criterion() {
        assert!(covers_criterion(&[]));
        assert!(!covers_criterion(&["tests/one.rs".to_owned()]));
    }
}
