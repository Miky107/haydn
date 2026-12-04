//! Competing arms of one task (ADR 0073). An arena is a design experiment
//! whose alternatives are whole implementations: each arm is an assignment
//! with its own worktree, verified on its own tree. Haydn filters the arms
//! by the run's recorded criteria, measures the ones that remain against
//! the shared base, records an independent judge's scores, and puts both
//! rankings next to each other. The agent chooses; Haydn refuses a choice
//! that overrides a ranking without a reason.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::validation::text;
use super::{
    ArmRole, ConclusionBasis, Experiment, ExperimentArm, ExperimentConclusion, ExperimentEffects,
    ExperimentObservation, ExperimentProtocol, ExperimentState, ObservedOutcome, observation,
};
use crate::Result;
use crate::coordinator::assignments::AssignmentState;
use crate::coordinator::ports::{RunContext, Transaction};
use crate::coordinator::response::{Disposition, Response, refuse, reject};
use crate::coordinator::{Run, criteria, record_run, report_gate, repository_for_run, validate_id};
use crate::limits::{Budget, Kind, Unit};
use crate::reports::Totals;

mod judo;
pub use judo::{JudoFacts, JudoPackets, JudoSpec, Pairwise, PairwiseReturn};
pub(in crate::coordinator) use judo::{
    facts as judo_facts, packets as judo_packets, record as record_pairwise,
};

/// Judgment criteria the agent may add beyond the recorded criteria and reports.
pub const MAX_JUDGMENT: usize = 4;
/// The scale a judge scores on, inclusive.
pub const SCORE_MIN: u8 = 1;
pub const SCORE_MAX: u8 = 5;
/// Two arms disagree on an item when their scores are this far apart.
const DISAGREEMENT: u8 = 2;
/// The arms diverge when at least this share of the items, in quarters, is disagreed.
const DIVERGENT_QUARTERS: usize = 3;
/// Reports each arm may make before the experiment's attempts ceiling stops them.
const REPORTS_PER_ARM: u64 = 3;

/// The arm an assignment works.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ArmRef {
    pub experiment_id: String,
    pub arm: String,
}

/// What `open_arena` declares: the task every arm attempts and who writes the arms.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArenaSpec {
    /// The design decision the arms compete on.
    pub decision: String,
    /// The task every arm attempts, in the words each arm receives.
    pub task: String,
    /// Two by default; a third needs `third_arm_reason`, more need `user_request`.
    pub arms: Vec<ArenaArmSpec>,
    /// The model family that writes the arms. The judge must come from another.
    pub author_family: String,
    /// What no instrument measures, such as readability at the call site.
    /// Zero to four; more can be added until an arm reports.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub judgment: Vec<JudgmentCriterion>,
    /// Why a third arm is worth its cost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub third_arm_reason: Option<String>,
    /// The user's words asking for more than three arms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_request: Option<String>,
    /// Makes this a judo arena: which arm holds the implementation that
    /// exists and which the alternative that would replace it (ADR 0082).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judo: Option<JudoSpec>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArenaArmSpec {
    pub id: String,
    /// The approach this arm takes, without naming who writes it.
    pub description: String,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JudgmentCriterion {
    pub id: String,
    pub statement: String,
}

/// The independent judge, as it describes itself. Haydn compares the family
/// with the author's and records the rest, never interpreting it.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JudgeAttestation {
    pub family: String,
    /// Opaque identifier of the session that judged.
    pub session: String,
    /// Opaque locator for that session's transcript or output.
    pub evidence: String,
}

/// What the judge returns to `haydn arena judge`.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JudgeSubmission {
    pub judge: JudgeAttestation,
    pub scores: Vec<ArenaScore>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArenaScore {
    /// The neutral label the packet gave the arm.
    pub label: String,
    /// The rubric item's id, such as `criterion:CRITERION_ID`.
    pub item: String,
    pub score: u8,
    /// Why, in the judge's words. A measured item's reason weighs the receipts.
    pub reason: String,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Judgment {
    pub judge: JudgeAttestation,
    pub scores: Vec<ArenaScore>,
    pub recorded_at_ms: u64,
}

/// One arena as the run records it, keyed by its experiment.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Arena {
    pub experiment_id: String,
    pub author_family: String,
    pub arms: Vec<ArenaArm>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub judgment: Vec<JudgmentCriterion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub third_arm_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_request: Option<String>,
    /// The criteria and reports as they stood when the first arm reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen: Option<Vec<RubricItem>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scored: Option<Judgment>,
    /// Judgments an arm's later report made stale.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub superseded: Vec<Judgment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ArenaDecision>,
    /// The two arms of a judo arena, as declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judo: Option<JudoSpec>,
    /// A judo arena's pairwise judgment in both orders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairwise: Option<Pairwise>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct ArenaArm {
    pub id: String,
    /// What the judge sees instead of the arm's id.
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<ArmReport>,
}

/// What the arm's own tree showed when it reported.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct ArmReport {
    pub commit: String,
    pub tree: String,
    pub reported_at_ms: u64,
    /// The experiment attempt that registered this report.
    pub attempt_id: String,
    pub filter: Filter,
    pub measured: Vec<MeasuredReport>,
    /// The lines the arm's tree adds net of those it removes against the
    /// shared base; the tiebreak between arms that tie otherwise (ADR 0102).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_added_lines: Option<i64>,
}

/// The hard filter: every recorded criterion met on the arm's own tree.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Filter {
    pub passed: bool,
    pub unmet: Vec<Unmet>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Unmet {
    pub item: String,
    pub reason: String,
}

/// One report verifier's comparison with the shared base, as the arm's tree gave it.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct MeasuredReport {
    pub verifier: String,
    #[serde(flatten)]
    pub result: MeasuredResult,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MeasuredResult {
    Compared {
        /// Worse than the base by the format's rule.
        regression: bool,
        regressions: usize,
        /// What touched units still owe against the bars.
        debts: usize,
        worst_touched: Vec<WorstTouched>,
        units_improved: usize,
        results_fixed: usize,
        cases_added: usize,
        cases_fixed: usize,
        totals: Totals,
    },
    /// The gate could not compare the arm with the base.
    Incomparable { reason: String },
    /// Nobody compared this arm's receipt with the base yet.
    NotCompared,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct WorstTouched {
    pub score: String,
    pub before: f64,
    pub after: f64,
}

/// A rubric item: where it comes from says what proves it.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct RubricItem {
    /// `criterion:ID`, `report:VERIFIER` or `judgment:ID`.
    pub id: String,
    pub kind: ItemKind,
    pub statement: String,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// A criterion the run recorded; the receipts prove it.
    Criterion,
    /// A report a verifier declares; its delta against the base is the evidence.
    Report,
    /// Nothing measures it; only the judge's reasoning scores it.
    Judgment,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct ArenaDecision {
    pub arm: String,
    pub decided_at_ms: u64,
    pub measured_top: Option<String>,
    pub judgment_top: Option<String>,
    /// What the choice overrode; `none` when it followed every ranking there is.
    pub overrode: Overrode,
    /// Required when the choice is not the top of every ranking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Overrode {
    None,
    Measured,
    Judgment,
    Both,
}

// ---------------------------------------------------------------- status

/// What `haydn experiments` shows for an experiment that is an arena.
#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ArenaStatus {
    pub verdict: Verdict,
    /// What to do next.
    pub next: String,
    /// Fixed at the first arm's report; later additions are refused.
    pub rubric_frozen: bool,
    pub rubric: Vec<RubricItem>,
    pub arms: Vec<ArmView>,
    /// Per measure, how the arms that passed the filter rank.
    pub measures: Vec<MeasureRanking>,
    /// Measures a passing arm lacks, so they rank nothing.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unranked: Vec<String>,
    /// The two rankings side by side, among arms that passed the filter.
    pub rankings: Rankings,
    pub agreement: Agreement,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub divergence: Option<Divergence>,
    /// Set when the arms tied on every criterion and every key metric and
    /// the one with fewer net added lines won.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tiebreak: Option<Tiebreak>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub judge: Option<JudgeAttestation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub superseded_judgments: Vec<Judgment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<ArenaDecision>,
    /// A judo arena's arms and its pairwise judgment (ADR 0082).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub judo: Option<JudoSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairwise: Option<Pairwise>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Not every arm has reported.
    AwaitingArms,
    /// Every arm reported; an independent judge has not scored them.
    AwaitingJudgment,
    /// Judged, and at least one arm passed the filter: choose the base.
    Choose,
    /// Judged, and no arm passed the filter: fix the arms and report again.
    NoArmPasses,
    /// No arm passed and the arms disagree on nearly every item: the task was
    /// under-specified. Rewrite it and open a new arena.
    Reframe,
    Decided,
    /// The experiment was concluded without a decision.
    Abandoned,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ArmView {
    pub arm: String,
    pub label: String,
    pub description: String,
    pub assignment_id: Option<String>,
    pub report: Option<ArmReport>,
    pub scores: Vec<ArenaScore>,
    pub judge_total: Option<u32>,
    /// Rank among arms that passed the filter; ties share a rank.
    pub measured_rank: Option<u32>,
    pub judgment_rank: Option<u32>,
    /// The commits of the arm, kept as a git bundle once it lost (ADR 0099).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<crate::quality::Bundle>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct MeasureRanking {
    pub measure: String,
    pub better: Better,
    pub values: Vec<MeasureValue>,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Better {
    Lower,
    Higher,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct MeasureValue {
    pub arm: String,
    pub value: f64,
    pub rank: u32,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Rankings {
    /// Absent when no report verifier measured every arm that passed.
    pub measured: Option<Vec<Ranked>>,
    /// Absent until a judge scored the arms.
    pub judgment: Option<Vec<Ranked>>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Ranked {
    pub arm: String,
    pub rank: u32,
    /// The sum of per-measure ranks (lower is better) or of judge scores (higher is better).
    pub score: u32,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Agreement {
    /// No judgment yet, or no arm passed the filter.
    Pending,
    /// Both rankings have the same single top arm.
    Agree { top: String },
    Disagree {
        measured_top: Option<String>,
        judgment_top: Option<String>,
    },
    /// No instrument measured the arms, so the judgment ranks alone.
    JudgmentOnly { top: Option<String> },
}

/// The tie the deletion tiebreak settled: fewer net added lines wins.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Tiebreak {
    pub winner: String,
    /// Each tied arm's net added lines.
    pub net_added_lines: Vec<(String, i64)>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Divergence {
    pub items: usize,
    /// Items on which the arms' scores are two or more apart.
    pub disagreed: usize,
    pub divergent: bool,
}

fn normalized(family: &str) -> String {
    family.trim().to_lowercase()
}

/// Letters in an order derived from the experiment, so the label says nothing about the arm.
fn labels(experiment_id: &str, arms: &[ArenaArmSpec]) -> BTreeMap<String, String> {
    let mut keyed: Vec<(String, &str)> = arms
        .iter()
        .map(|arm| {
            let digest = Sha256::digest(format!("{experiment_id}:{}", arm.id).as_bytes());
            (format!("{digest:x}"), arm.id.as_str())
        })
        .collect();
    keyed.sort();
    keyed
        .into_iter()
        .enumerate()
        .map(|(index, (_, id))| {
            let letter = char::from(b'A' + (index % 26) as u8);
            (id.to_owned(), letter.to_string())
        })
        .collect()
}

pub(in crate::coordinator) fn arena_of<'a>(run: &'a Run, experiment_id: &str) -> Option<&'a Arena> {
    run.arenas
        .iter()
        .find(|arena| arena.experiment_id == experiment_id)
}

/// The experiment of the arena that froze its rubric and is still undecided.
pub(in crate::coordinator) fn rubric_frozen_by(run: &Run) -> Option<&str> {
    run.arenas
        .iter()
        .filter(|arena| arena.frozen.is_some() && arena.decision.is_none())
        .find(|arena| {
            run.experiments.iter().any(|experiment| {
                experiment.id == arena.experiment_id
                    && experiment.state != ExperimentState::Concluded
            })
        })
        .map(|arena| arena.experiment_id.as_str())
}

/// Whether the arena chose this arm, which is what lets its assignment integrate.
pub(in crate::coordinator) fn chose(run: &Run, arm: &ArmRef) -> bool {
    arena_of(run, &arm.experiment_id)
        .and_then(|arena| arena.decision.as_ref())
        .is_some_and(|decision| decision.arm == arm.arm)
}

/// Why an assignment cannot be admitted as `arm`, or the nothing that lets it.
pub(in crate::coordinator) fn arm_admission(run: &Run, arm: &ArmRef) -> Option<String> {
    let Some(arena) = arena_of(run, &arm.experiment_id) else {
        return Some("no arena has this experiment id".to_owned());
    };
    if arena.decision.is_some() {
        return Some("the arena already decided".to_owned());
    }
    if !arena.arms.iter().any(|declared| declared.id == arm.arm) {
        return Some("the arena declares no such arm".to_owned());
    }
    run.assignments
        .iter()
        .any(|assignment| {
            assignment.state == AssignmentState::Active && assignment.arm.as_ref() == Some(arm)
        })
        .then(|| "the arm already has an active assignment".to_owned())
}

fn assignment_of<'a>(run: &'a Run, arena: &Arena, arm: &str) -> Option<&'a str> {
    let wanted = ArmRef {
        experiment_id: arena.experiment_id.clone(),
        arm: arm.to_owned(),
    };
    run.assignments
        .iter()
        .find(|assignment| {
            assignment.state == AssignmentState::Active && assignment.arm.as_ref() == Some(&wanted)
        })
        .map(|assignment| assignment.id.as_str())
}

/// The criteria the run records and the reports its verifiers declare, now.
fn live_items(run: &Run) -> Vec<RubricItem> {
    let criteria = criteria::open_statements(run)
        .into_iter()
        .map(|(id, statement)| RubricItem {
            id: format!("criterion:{id}"),
            kind: ItemKind::Criterion,
            statement,
        });
    let reports = run
        .bindings
        .iter()
        .filter_map(|binding| binding.report.as_ref().map(|report| (binding, report)))
        .map(|(binding, report)| RubricItem {
            id: format!("report:{}", binding.id),
            kind: ItemKind::Report,
            statement: format!(
                "{} {} report against the base: what got worse, what a touched unit still owes, and the totals",
                binding.id,
                report.format.as_str()
            ),
        });
    criteria.chain(reports).collect()
}

fn items(run: &Run, arena: &Arena) -> Vec<RubricItem> {
    let fixed = arena.frozen.clone().unwrap_or_else(|| live_items(run));
    fixed
        .into_iter()
        .chain(arena.judgment.iter().map(|item| RubricItem {
            id: format!("judgment:{}", item.id),
            kind: ItemKind::Judgment,
            statement: item.statement.clone(),
        }))
        .collect()
}

fn reported(arena: &Arena) -> impl Iterator<Item = (&ArenaArm, &ArmReport)> {
    arena
        .arms
        .iter()
        .filter_map(|arm| arm.report.as_ref().map(|report| (arm, report)))
}

fn passing(arena: &Arena) -> Vec<&ArenaArm> {
    reported(arena)
        .filter(|(_, report)| report.filter.passed)
        .map(|(arm, _)| arm)
        .collect()
}

/// Competition ranking: equal values share the best rank among them.
fn rank_by<K: Clone>(values: &[(K, f64)], better: Better) -> Vec<(K, u32)> {
    values
        .iter()
        .map(|(key, value)| {
            let ahead = values
                .iter()
                .filter(|(_, other)| match better {
                    Better::Lower => other < value,
                    Better::Higher => other > value,
                })
                .count();
            (key.clone(), ahead as u32 + 1)
        })
        .collect()
}

fn ranked(scores: Vec<(String, u32)>, better: Better) -> Vec<Ranked> {
    let values: Vec<(String, f64)> = scores
        .iter()
        .map(|(arm, score)| (arm.clone(), f64::from(*score)))
        .collect();
    let mut ranks: Vec<Ranked> = rank_by(&values, better)
        .into_iter()
        .zip(scores)
        .map(|((arm, rank), (_, score))| Ranked { arm, rank, score })
        .collect();
    ranks.sort_by(|left, right| (left.rank, &left.arm).cmp(&(right.rank, &right.arm)));
    ranks
}

/// The arms ranked first.
fn leaders(ranking: &[Ranked]) -> BTreeSet<&str> {
    ranking
        .iter()
        .filter(|entry| entry.rank == 1)
        .map(|entry| entry.arm.as_str())
        .collect()
}

/// The deletion tiebreak: arms that share first place in every ranking there
/// is, and score alike on every judged item, are told apart by the net lines
/// they add; the fewest wins. Nothing is decided when the leaders differ
/// between rankings, when any leader lacks a count, or when the fewest is shared.
fn tiebreak(
    arena: &Arena,
    judgment: Option<&Judgment>,
    measured: Option<&[Ranked]>,
    judged: Option<&[Ranked]>,
) -> Option<Tiebreak> {
    // A judo arena's tie keeps the current implementation (ADR 0082); that stays.
    if arena.judo.is_some() {
        return None;
    }
    let (judgment, judged) = (judgment?, judged?);
    let tied = leaders(judged);
    if tied.len() < 2 || measured.is_some_and(|ranking| leaders(ranking) != tied) {
        return None;
    }
    let labelled: Vec<(&ArenaArm, &str)> = arena
        .arms
        .iter()
        .filter(|arm| tied.contains(arm.id.as_str()))
        .map(|arm| (arm, arm.label.as_str()))
        .collect();
    let items: BTreeSet<&str> = judgment
        .scores
        .iter()
        .map(|score| score.item.as_str())
        .collect();
    let score_of = |label: &str, item: &str| {
        judgment
            .scores
            .iter()
            .find(|score| score.label == label && score.item == item)
            .map(|score| score.score)
    };
    if labelled.len() < 2 {
        return None;
    }
    let alike = items.iter().all(|item| {
        let first = score_of(labelled[0].1, item);
        labelled
            .iter()
            .all(|(_, label)| score_of(label, item) == first)
    });
    if !alike {
        return None;
    }
    let mut counts = Vec::new();
    for (arm, _) in &labelled {
        counts.push((arm.id.clone(), arm.report.as_ref()?.net_added_lines?));
    }
    let fewest = counts.iter().map(|(_, lines)| *lines).min()?;
    let mut winners = counts.iter().filter(|(_, lines)| *lines == fewest);
    let winner = winners.next()?.0.clone();
    winners.next().is_none().then_some(Tiebreak {
        winner,
        net_added_lines: counts,
    })
}

/// Give the tiebreak's winner first place alone, in a ranking it led.
fn settle(ranking: &mut [Ranked], winner: &str) {
    for entry in ranking.iter_mut().filter(|entry| entry.rank == 1) {
        if entry.arm != winner {
            entry.rank = 2;
        }
    }
}

/// The one arm ranked first, or none when two share the rank.
fn top(ranking: &[Ranked]) -> Option<String> {
    let first: Vec<&Ranked> = ranking.iter().filter(|entry| entry.rank == 1).collect();
    (first.len() == 1).then(|| first[0].arm.clone())
}

fn measures_of(report: &ArmReport) -> BTreeMap<String, (Better, f64)> {
    let mut found = BTreeMap::new();
    for measured in &report.measured {
        let MeasuredResult::Compared {
            regressions,
            debts,
            totals,
            ..
        } = &measured.result
        else {
            continue;
        };
        let verifier = &measured.verifier;
        found.insert(
            format!("{verifier}: regressions"),
            (Better::Lower, *regressions as f64),
        );
        found.insert(format!("{verifier}: debts"), (Better::Lower, *debts as f64));
        for (name, value) in &totals.lower {
            found.insert(format!("{verifier}: {name}"), (Better::Lower, *value));
        }
        for (name, value) in &totals.higher {
            found.insert(format!("{verifier}: {name}"), (Better::Higher, *value));
        }
    }
    found
}

type Measures = BTreeMap<String, (Better, f64)>;

struct Measurement {
    rankings: Vec<MeasureRanking>,
    unranked: Vec<String>,
    overall: Option<Vec<Ranked>>,
}

/// Rank every measure all passing arms have, then rank the arms by the sum of ranks.
fn measure(arena: &Arena) -> Measurement {
    let arms = passing(arena);
    let per_arm: Vec<(&ArenaArm, Measures)> = arms
        .iter()
        .filter_map(|arm| {
            arm.report
                .as_ref()
                .map(|report| (*arm, measures_of(report)))
        })
        .collect();
    let names: BTreeSet<&String> = per_arm.iter().flat_map(|(_, found)| found.keys()).collect();
    let mut rankings = Vec::new();
    let mut unranked = Vec::new();
    let mut sums: BTreeMap<String, u32> = arms.iter().map(|arm| (arm.id.clone(), 0)).collect();
    for name in names {
        let have: Vec<(&ArenaArm, (Better, f64))> = per_arm
            .iter()
            .filter_map(|(arm, found)| found.get(name).map(|entry| (*arm, *entry)))
            .collect();
        if have.len() != per_arm.len() {
            unranked.push(name.clone());
            continue;
        }
        let better = have[0].1.0;
        let values: Vec<(String, f64)> = have
            .iter()
            .map(|(arm, (_, value))| (arm.id.clone(), *value))
            .collect();
        let ranks = rank_by(&values, better);
        for (arm, rank) in &ranks {
            *sums.entry(arm.clone()).or_default() += rank;
        }
        rankings.push(MeasureRanking {
            measure: name.clone(),
            better,
            values: ranks
                .into_iter()
                .zip(values)
                .map(|((arm, rank), (_, value))| MeasureValue { arm, value, rank })
                .collect(),
        });
    }
    let overall = (!rankings.is_empty()).then(|| ranked(sums.into_iter().collect(), Better::Lower));
    Measurement {
        rankings,
        unranked,
        overall,
    }
}

fn totals_of(arena: &Arena, judgment: &Judgment) -> BTreeMap<String, u32> {
    let mut totals: BTreeMap<String, u32> = BTreeMap::new();
    for arm in &arena.arms {
        for score in judgment
            .scores
            .iter()
            .filter(|score| score.label == arm.label)
        {
            *totals.entry(arm.id.clone()).or_default() += u32::from(score.score);
        }
    }
    totals
}

fn divergence(run: &Run, arena: &Arena, judgment: &Judgment) -> Divergence {
    let items = items(run, arena);
    let disagreed = items
        .iter()
        .filter(|item| {
            let scores: Vec<u8> = judgment
                .scores
                .iter()
                .filter(|score| score.item == item.id)
                .map(|score| score.score)
                .collect();
            match (scores.iter().max(), scores.iter().min()) {
                (Some(high), Some(low)) => high - low >= DISAGREEMENT,
                _ => false,
            }
        })
        .count();
    Divergence {
        items: items.len(),
        disagreed,
        divergent: !items.is_empty() && disagreed * 4 >= items.len() * DIVERGENT_QUARTERS,
    }
}

pub(in crate::coordinator) fn status(
    run: &Run,
    arena: &Arena,
    experiment: &Experiment,
) -> ArenaStatus {
    let mut measurement = measure(arena);
    let judged = arena.scored.as_ref();
    let all_reported = arena.arms.iter().all(|arm| arm.report.is_some());
    let survivors: BTreeSet<String> = passing(arena).iter().map(|arm| arm.id.clone()).collect();
    let mut judgment = judged.map(|judgment| {
        let totals = totals_of(arena, judgment);
        ranked(
            totals
                .into_iter()
                .filter(|(arm, _)| survivors.contains(arm))
                .collect(),
            Better::Higher,
        )
    });
    let divergence = judged.map(|judgment| divergence(run, arena, judgment));
    let tiebreak = tiebreak(
        arena,
        judged,
        measurement.overall.as_deref(),
        judgment.as_deref(),
    );
    if let Some(found) = &tiebreak {
        if let Some(ranking) = measurement.overall.as_deref_mut() {
            settle(ranking, &found.winner);
        }
        if let Some(ranking) = judgment.as_deref_mut() {
            settle(ranking, &found.winner);
        }
    }
    let measured_top = measurement.overall.as_deref().and_then(top);
    let judgment_top = judgment.as_deref().and_then(top);
    let agreement = match (&judgment, &measurement.overall) {
        (None, _) => Agreement::Pending,
        _ if survivors.is_empty() => Agreement::Pending,
        (Some(_), None) => Agreement::JudgmentOnly {
            top: judgment_top.clone(),
        },
        (Some(_), Some(_)) => match (&measured_top, &judgment_top) {
            (Some(left), Some(right)) if left == right => Agreement::Agree { top: left.clone() },
            _ => Agreement::Disagree {
                measured_top: measured_top.clone(),
                judgment_top: judgment_top.clone(),
            },
        },
    };
    let none_pass = all_reported && judged.is_some() && survivors.is_empty();
    let verdict = if arena.decision.is_some() {
        Verdict::Decided
    } else if none_pass && divergence.as_ref().is_some_and(|found| found.divergent) {
        Verdict::Reframe
    } else if none_pass {
        Verdict::NoArmPasses
    } else if experiment.state == ExperimentState::Concluded {
        Verdict::Abandoned
    } else if !all_reported {
        Verdict::AwaitingArms
    } else if judged.is_none() {
        Verdict::AwaitingJudgment
    } else {
        Verdict::Choose
    };
    let next = match verdict {
        Verdict::AwaitingArms => {
            "Verify each arm in its own worktree, then `haydn arena report` it.".to_owned()
        }
        Verdict::AwaitingJudgment => {
            "Give `haydn arena packet` to a judge from another model family and record its scores with `haydn arena judge`.".to_owned()
        }
        Verdict::Choose if tiebreak.is_some() => "The arms tied on every criterion and key metric; the one with fewer net added lines won (the tiebreak decided). Choose it with `haydn arena decide`, or record why another.".to_owned(),
        Verdict::Choose => match &agreement {
            Agreement::Disagree { .. } => "The rankings disagree: choose an arm that passed the filter, record `haydn log --kind decision` with the reason for overriding the other ranking, and pass that reason to `haydn arena decide --because`.".to_owned(),
            _ => "Choose an arm that passed the filter with `haydn arena decide`, then integrate its assignment.".to_owned(),
        },
        Verdict::NoArmPasses => "No arm met every recorded criterion: fix the arms and report them again, or conclude the experiment.".to_owned(),
        Verdict::Reframe => "The arms disagree on nearly every item and none passed: the task was under-specified. Rewrite it and open a new arena.".to_owned(),
        Verdict::Decided => "Integrate the chosen arm's assignment; port grafts from the others by hand and verify again.".to_owned(),
        Verdict::Abandoned => "The experiment was concluded without a decision.".to_owned(),
    };
    let measured_rank = |arm: &str| {
        measurement
            .overall
            .as_ref()
            .and_then(|ranks| ranks.iter().find(|entry| entry.arm == arm))
            .map(|entry| entry.rank)
    };
    let judgment_rank = |arm: &str| {
        judgment
            .as_ref()
            .and_then(|ranks| ranks.iter().find(|entry| entry.arm == arm))
            .map(|entry| entry.rank)
    };
    let totals = judged.map(|judgment| totals_of(arena, judgment));
    ArenaStatus {
        verdict,
        next,
        rubric_frozen: arena.frozen.is_some(),
        rubric: items(run, arena),
        arms: arena
            .arms
            .iter()
            .map(|arm| ArmView {
                arm: arm.id.clone(),
                label: arm.label.clone(),
                description: experiment
                    .arm(&arm.id)
                    .map(|declared| declared.description.clone())
                    .unwrap_or_default(),
                assignment_id: assignment_of(run, arena, &arm.id).map(str::to_owned),
                report: arm.report.clone(),
                scores: judged
                    .map(|judgment| {
                        judgment
                            .scores
                            .iter()
                            .filter(|score| score.label == arm.label)
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default(),
                judge_total: totals
                    .as_ref()
                    .and_then(|totals| totals.get(&arm.id).copied()),
                measured_rank: survivors
                    .contains(&arm.id)
                    .then(|| measured_rank(&arm.id))
                    .flatten(),
                judgment_rank: survivors
                    .contains(&arm.id)
                    .then(|| judgment_rank(&arm.id))
                    .flatten(),
                bundle: run
                    .bundles
                    .iter()
                    .find(|bundle| {
                        bundle.subject == format!("arm:{}/{}", arena.experiment_id, arm.id)
                    })
                    .cloned(),
            })
            .collect(),
        measures: measurement.rankings,
        unranked: measurement.unranked,
        rankings: Rankings {
            measured: measurement.overall,
            judgment,
        },
        agreement,
        divergence,
        tiebreak,
        judge: judged.map(|judgment| judgment.judge.clone()),
        superseded_judgments: arena.superseded.clone(),
        decision: arena.decision.clone(),
        judo: arena.judo.clone(),
        pairwise: arena.pairwise.clone(),
    }
}

// ---------------------------------------------------------------- packet

/// What the judge reads: the arms by neutral label, never by id, branch or author.
#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ArenaPacket {
    pub schema_version: u32,
    pub experiment_id: String,
    pub decision: String,
    pub task: String,
    pub scale: Scale,
    pub rubric: Vec<RubricItem>,
    pub arms: Vec<PacketArm>,
    /// Every score the judge owes: one per label and item.
    pub owed: Vec<Owed>,
    pub instructions: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Scale {
    pub min: u8,
    pub max: u8,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct PacketArm {
    pub label: String,
    pub filter: Filter,
    pub measured: Vec<MeasuredReport>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Owed {
    pub label: String,
    pub item: String,
}

pub(in crate::coordinator) fn packet(run: &Run, experiment_id: &str) -> Result<ArenaPacket> {
    let arena = arena_of(run, experiment_id).ok_or("no arena has this experiment id")?;
    let experiment = run
        .experiments
        .iter()
        .find(|experiment| experiment.id == experiment_id)
        .ok_or("the arena's experiment is missing")?;
    if arena.arms.iter().any(|arm| arm.report.is_none()) {
        return Err("every arm reports before a judge reads them".into());
    }
    let rubric = items(run, arena);
    let mut arms: Vec<PacketArm> = reported(arena)
        .map(|(arm, report)| PacketArm {
            label: arm.label.clone(),
            filter: report.filter.clone(),
            measured: report.measured.clone(),
        })
        .collect();
    arms.sort_by(|left, right| left.label.cmp(&right.label));
    let owed = arms
        .iter()
        .flat_map(|arm| {
            rubric.iter().map(|item| Owed {
                label: arm.label.clone(),
                item: item.id.clone(),
            })
        })
        .collect();
    Ok(ArenaPacket {
        schema_version: 1,
        experiment_id: experiment_id.to_owned(),
        decision: experiment.protocol.decision.clone(),
        task: experiment.protocol.question.clone(),
        scale: Scale {
            min: SCORE_MIN,
            max: SCORE_MAX,
        },
        rubric,
        arms,
        owed,
        instructions: format!(
            "Score every arm on every item from {SCORE_MIN} (worst) to {SCORE_MAX} (best) with a reason. For `criterion` and `report` items the receipts above are evidence, not the answer: weigh them against what they miss, for example a lower number reached by an unreadable split. For `judgment` items read the arm's code and reason. Judge the arms by label only; do not try to tell who wrote them. Submit {{\"judge\":{{\"family\":\"YOUR_MODEL_FAMILY\",\"session\":\"SESSION\",\"evidence\":\"WHERE_YOUR_OUTPUT_LIVES\"}},\"scores\":[{{\"label\":\"A\",\"item\":\"ITEM_ID\",\"score\":N,\"reason\":\"WHY\"}}]}} to `haydn arena judge`."
        ),
    })
}

// ---------------------------------------------------------------- steps

/// What an arena step did.
#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ArenaStep {
    pub run_id: String,
    pub experiment_id: String,
    pub step: StepKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arm: Option<String>,
    pub verdict: Verdict,
    pub decided_revision: String,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Opened,
    CriterionRecorded,
    ArmReported,
    Judged,
    Decided,
}

fn step(run: &Run, experiment_id: &str, kind: StepKind, arm: Option<String>) -> Response {
    let verdict = arena_of(run, experiment_id)
        .zip(
            run.experiments
                .iter()
                .find(|found| found.id == experiment_id),
        )
        .map_or(Verdict::AwaitingArms, |(arena, experiment)| {
            status(run, arena, experiment).verdict
        });
    Disposition::Arena(ArenaStep {
        run_id: run.id.clone(),
        experiment_id: experiment_id.to_owned(),
        step: kind,
        arm,
        verdict,
        decided_revision: run.revision.to_string(),
    })
    .into()
}

fn bounded(field: &str, value: &str, limit: usize) -> std::result::Result<(), String> {
    if value.trim().is_empty()
        || value.chars().count() > limit
        || value.chars().any(char::is_control)
    {
        return Err(format!("{field} takes 1 to {limit} characters"));
    }
    Ok(())
}

fn judgment_criteria(
    existing: usize,
    added: &[JudgmentCriterion],
) -> std::result::Result<(), String> {
    if existing + added.len() > MAX_JUDGMENT {
        return Err(format!(
            "an arena takes at most {MAX_JUDGMENT} judgment criteria; the recorded criteria and the verifiers' reports carry the rest"
        ));
    }
    for (index, item) in added.iter().enumerate() {
        validate_id(&item.id).map_err(|_| "a judgment criterion needs an identifier".to_owned())?;
        bounded("a judgment criterion", &item.statement, 500)?;
        if added[..index].iter().any(|other| other.id == item.id) {
            return Err(format!("duplicate judgment criterion {}", item.id));
        }
    }
    Ok(())
}

pub(in crate::coordinator) fn open(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    spec: ArenaSpec,
) -> Result<Response> {
    for (field, value, limit) in [
        ("decision", spec.decision.as_str(), 2_000),
        ("task", spec.task.as_str(), 2_000),
        ("author_family", spec.author_family.as_str(), 100),
    ] {
        if let Err(error) = bounded(field, value, limit) {
            return Ok(reject(error));
        }
    }
    if spec.arms.len() < 2 {
        return Ok(reject("an arena has at least two arms"));
    }
    for (index, arm) in spec.arms.iter().enumerate() {
        if validate_id(&arm.id).is_err() {
            return Ok(reject("an arm needs an identifier"));
        }
        if spec.arms[..index].iter().any(|other| other.id == arm.id) {
            return Ok(reject(format!("duplicate arm {}", arm.id)));
        }
        if let Err(error) = text("arm description", &arm.description) {
            return Ok(reject(error.to_string()));
        }
    }
    match spec.arms.len() {
        2 => {}
        3 => {
            if spec
                .third_arm_reason
                .as_deref()
                .is_none_or(|reason| bounded("third_arm_reason", reason, 500).is_err())
            {
                return Ok(reject(
                    "two arms are the default: state in `third_arm_reason` why a third is worth its cost",
                ));
            }
        }
        _ => {
            if spec
                .user_request
                .as_deref()
                .is_none_or(|request| bounded("user_request", request, 500).is_err())
            {
                return Ok(reject(
                    "more than three arms only when the user asks: quote the request in `user_request`",
                ));
            }
        }
    }
    if let Err(error) = judgment_criteria(0, &spec.judgment) {
        return Ok(reject(error));
    }
    if let Err(error) = judo::validate(&spec) {
        return Ok(reject(error));
    }
    let protocol = ExperimentProtocol {
        decision: spec.decision,
        question: spec.task,
        distinguishing_observation: "Each arm's receipts against the recorded criteria and reports, then an independent judge's scores".to_owned(),
        constraints: Vec::new(),
        conditions: vec!["every arm is verified on its own tree against the same recorded criteria and the same base".to_owned()],
        key: None,
        arms: spec
            .arms
            .iter()
            .map(|arm| ExperimentArm {
                id: arm.id.clone(),
                role: ArmRole::Alternative,
                description: arm.description.clone(),
                conditions: None,
            })
            .collect(),
        effects: ExperimentEffects::ReadOnly,
        inputs: Vec::new(),
        outputs: Vec::new(),
        reused_checks: Vec::new(),
        budgets: vec![Budget {
            id: "reports".to_owned(),
            unit: Unit::Attempts,
            kind: Kind::Ceiling,
            limit: spec.arms.len() as u64 * REPORTS_PER_ARM,
            verifier: None,
        }],
        deadlines: Vec::new(),
        stop_condition: "A decision is recorded, or the experiment is concluded".to_owned(),
        cleanup: "Retire the arms that lost and remove their worktrees".to_owned(),
    };
    let response = super::open(context, tx, run, protocol)?;
    let experiment_id = match &response.disposition {
        Disposition::ExperimentOpened(opened) => opened.experiment_id.clone(),
        _ => return Ok(response),
    };
    let names = labels(&experiment_id, &spec.arms);
    run.arenas.push(Arena {
        experiment_id: experiment_id.clone(),
        author_family: spec.author_family.trim().to_owned(),
        arms: spec
            .arms
            .iter()
            .map(|arm| ArenaArm {
                id: arm.id.clone(),
                label: names[&arm.id].clone(),
                report: None,
            })
            .collect(),
        judgment: spec.judgment,
        third_arm_reason: spec.third_arm_reason,
        user_request: spec.user_request,
        frozen: None,
        scored: None,
        superseded: Vec::new(),
        decision: None,
        judo: spec.judo,
        pairwise: None,
    });
    record_run(tx, context.clock, run, "arena_opened")?;
    Ok(step(run, &experiment_id, StepKind::Opened, None))
}

/// The arena and its experiment, when both are open to changes.
fn open_arena(run: &Run, experiment_id: &str) -> std::result::Result<usize, Box<Response>> {
    let Some(index) = run
        .arenas
        .iter()
        .position(|arena| arena.experiment_id == experiment_id)
    else {
        return Err(Box::new(refuse(
            Disposition::Pending,
            "no arena has this experiment id",
        )));
    };
    if run.arenas[index].decision.is_some() {
        return Err(Box::new(refuse(
            Disposition::Conflict,
            "the arena already decided",
        )));
    }
    let concluded = run.experiments.iter().any(|experiment| {
        experiment.id == experiment_id && experiment.state == ExperimentState::Concluded
    });
    if concluded {
        return Err(Box::new(refuse(
            Disposition::Conflict,
            "the arena's experiment is concluded",
        )));
    }
    Ok(index)
}

pub(in crate::coordinator) fn add_criterion(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    experiment_id: &str,
    criterion: JudgmentCriterion,
) -> Result<Response> {
    let index = match open_arena(run, experiment_id) {
        Ok(index) => index,
        Err(response) => return Ok(*response),
    };
    let arena = &run.arenas[index];
    if let Some(arm) = reported(arena).next().map(|(arm, _)| arm.id.clone()) {
        return Ok(refuse(
            Disposition::Conflict,
            format!(
                "the rubric is fixed: arm {arm} has reported, and an item recorded after that could be chosen to fit a result"
            ),
        ));
    }
    let added = [criterion];
    if let Err(error) = judgment_criteria(arena.judgment.len(), &added) {
        return Ok(reject(error));
    }
    let [criterion] = added;
    if arena.judgment.iter().any(|item| item.id == criterion.id) {
        return Ok(refuse(
            Disposition::Conflict,
            "the arena already has a judgment criterion with this identifier",
        ));
    }
    run.arenas[index].judgment.push(criterion);
    record_run(tx, context.clock, run, "arena_criterion_recorded")?;
    Ok(step(run, experiment_id, StepKind::CriterionRecorded, None))
}

fn measured_of(run: &Run, tree: &str) -> Vec<MeasuredReport> {
    run.bindings
        .iter()
        .filter(|binding| binding.report.is_some())
        .map(|binding| MeasuredReport {
            verifier: binding.id.clone(),
            result: match report_gate::latest(run, &binding.id, tree) {
                None => MeasuredResult::NotCompared,
                Some(gate) => match &gate.result {
                    report_gate::GateResult::Incomparable { reason, .. } => {
                        MeasuredResult::Incomparable {
                            reason: reason.clone(),
                        }
                    }
                    report_gate::GateResult::Compared { evaluation } => MeasuredResult::Compared {
                        regression: evaluation.regression,
                        regressions: evaluation.regressions.count,
                        debts: evaluation.debts.count,
                        worst_touched: evaluation
                            .improved
                            .worst_touched
                            .iter()
                            .map(|worst| WorstTouched {
                                score: worst.score.clone(),
                                before: worst.before,
                                after: worst.after,
                            })
                            .collect(),
                        units_improved: evaluation.improved.units_improved,
                        results_fixed: evaluation.improved.results_fixed,
                        cases_added: evaluation.improved.cases_added,
                        cases_fixed: evaluation.improved.cases_fixed,
                        totals: evaluation.totals.clone(),
                    },
                },
            },
        })
        .collect()
}

pub(in crate::coordinator) fn report_arm(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    experiment_id: &str,
    arm: &str,
    commit: &str,
) -> Result<Response> {
    let index = match open_arena(run, experiment_id) {
        Ok(index) => index,
        Err(response) => return Ok(*response),
    };
    let arena = &run.arenas[index];
    if !arena.arms.iter().any(|declared| declared.id == arm) {
        return Ok(reject("the arena declares no such arm"));
    }
    if arena.scored.is_some() {
        let experiment = run
            .experiments
            .iter()
            .find(|experiment| experiment.id == experiment_id)
            .ok_or("the arena's experiment is missing")?;
        if status(run, arena, experiment).verdict != Verdict::NoArmPasses {
            return Ok(refuse(
                Disposition::Conflict,
                "the arms are judged: a report now would change what the judge scored",
            ));
        }
    }
    if assignment_of(run, arena, arm).is_none() {
        return Ok(reject(format!(
            "arm {arm} has no active assignment: admit it with `haydn assignment add --arm {experiment_id}:{arm}`"
        )));
    }
    let view = repository_for_run(context.repositories, run)?;
    let Ok(tree) = view.tree(commit) else {
        return Ok(reject("the commit does not exist"));
    };
    let admitted = super::admit(context, tx, run, experiment_id, arm)?;
    let attempt_id = match &admitted.disposition {
        Disposition::ExperimentAttemptAdmitted(admission) => admission.attempt_id.clone(),
        _ => return Ok(admitted),
    };
    // The report is a snapshot of the receipts as they are now: the judge
    // reads what the arm showed when it reported, and a later receipt needs
    // a later report.
    let frozen = match &run.arenas[index].frozen {
        Some(frozen) => frozen.clone(),
        None => live_items(run),
    };
    let recorded: BTreeSet<&str> = frozen.iter().map(|item| item.id.as_str()).collect();
    let unmet: Vec<Unmet> = criteria::unmet(run, Some(&tree))
        .filter(|(item, _)| recorded.contains(item.as_str()))
        .map(|(item, reason)| Unmet {
            item,
            reason: reason.to_owned(),
        })
        .collect();
    let filter = Filter {
        passed: unmet.is_empty(),
        unmet,
    };
    let measured = measured_of(run, &tree);
    let net_added = crate::reports::lines::net(view.as_ref(), &run.baseline, &tree).ok();
    let protocol_conditions = run
        .experiments
        .iter()
        .find(|experiment| experiment.id == experiment_id)
        .map(|experiment| experiment.protocol.conditions.clone())
        .ok_or("the arena's experiment is missing")?;
    let observed = observation::record(
        context.clock,
        tx,
        run,
        experiment_id,
        &attempt_id,
        ExperimentObservation {
            outcome: if filter.passed {
                ObservedOutcome::Satisfied
            } else {
                ObservedOutcome::Violated
            },
            observed: format!(
                "arm {arm} at {commit}: {}",
                if filter.passed {
                    "every recorded criterion is met on its tree".to_owned()
                } else {
                    format!("{} recorded criteria unmet on its tree", filter.unmet.len())
                }
            ),
            conditions: protocol_conditions,
            key: None,
            writes: Vec::new(),
            effects: Vec::new(),
            evidence: vec![format!("tree {tree}")],
            stop_condition_met: false,
        },
    )?;
    if !matches!(
        observed.disposition,
        Disposition::ExperimentAttemptRecorded(_)
    ) {
        return Ok(observed);
    }
    let now = context.clock.now_ms();
    let arena = &mut run.arenas[index];
    arena.frozen.get_or_insert(frozen);
    if let Some(stale) = arena.scored.take() {
        arena.superseded.push(stale);
    }
    if let Some(slot) = arena.arms.iter_mut().find(|declared| declared.id == arm) {
        slot.report = Some(ArmReport {
            commit: commit.to_owned(),
            tree,
            reported_at_ms: now,
            attempt_id,
            filter,
            measured,
            net_added_lines: net_added,
        });
    }
    record_run(tx, context.clock, run, "arena_arm_reported")?;
    Ok(step(
        run,
        experiment_id,
        StepKind::ArmReported,
        Some(arm.to_owned()),
    ))
}

pub(in crate::coordinator) fn record_judgment(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    experiment_id: &str,
    judge: JudgeAttestation,
    scores: Vec<ArenaScore>,
) -> Result<Response> {
    let index = match open_arena(run, experiment_id) {
        Ok(index) => index,
        Err(response) => return Ok(*response),
    };
    let arena = &run.arenas[index];
    let waiting: Vec<&str> = arena
        .arms
        .iter()
        .filter(|arm| arm.report.is_none())
        .map(|arm| arm.id.as_str())
        .collect();
    if !waiting.is_empty() {
        return Ok(refuse(
            Disposition::Pending,
            format!("arms still to report: {}", waiting.join(", ")),
        ));
    }
    if arena.scored.is_some() {
        return Ok(refuse(Disposition::Conflict, "the arms are already judged"));
    }
    for (field, value, limit) in [
        ("judge family", judge.family.as_str(), 100),
        ("judge session", judge.session.as_str(), 200),
        ("judge evidence", judge.evidence.as_str(), 500),
    ] {
        if let Err(error) = bounded(field, value, limit) {
            return Ok(reject(error));
        }
    }
    if normalized(&judge.family) == normalized(&arena.author_family) {
        return Ok(reject(
            "the judge comes from the same model family as the arms' author: an independent judge is from another",
        ));
    }
    let owed: BTreeSet<(String, String)> = arena
        .arms
        .iter()
        .flat_map(|arm| {
            items(run, arena)
                .into_iter()
                .map(move |item| (arm.label.clone(), item.id))
        })
        .collect();
    let mut given = BTreeSet::new();
    for score in &scores {
        if !(SCORE_MIN..=SCORE_MAX).contains(&score.score) {
            return Ok(reject(format!(
                "a score is from {SCORE_MIN} to {SCORE_MAX}"
            )));
        }
        if let Err(error) = bounded("a score's reason", &score.reason, 500) {
            return Ok(reject(error));
        }
        let key = (score.label.clone(), score.item.clone());
        if !owed.contains(&key) {
            return Ok(reject(format!(
                "no arm labelled {} has the item {}",
                score.label, score.item
            )));
        }
        if !given.insert(key) {
            return Ok(reject(format!(
                "arm {} is scored twice on {}",
                score.label, score.item
            )));
        }
    }
    if let Some((label, item)) = owed.difference(&given).next() {
        return Ok(reject(format!(
            "the judge scores every arm on every item: arm {label} lacks {item}"
        )));
    }
    let now = context.clock.now_ms();
    run.arenas[index].scored = Some(Judgment {
        judge,
        scores,
        recorded_at_ms: now,
    });
    let arena = &run.arenas[index];
    let verdict = run
        .experiments
        .iter()
        .find(|experiment| experiment.id == experiment_id)
        .map(|experiment| status(run, arena, experiment).verdict);
    // A reframe ends the experiment: the task changes, so the next arena is a new one.
    if verdict == Some(Verdict::Reframe) {
        let conclusion = ExperimentConclusion {
            finding: "No arm met the recorded criteria and the arms disagree on nearly every item: the task was under-specified".to_owned(),
            preferred_arm: None,
            basis: Vec::new(),
            assumptions: Vec::new(),
            unresolved: vec!["Rewrite the task and open a new arena".to_owned()],
            pending_criteria: Vec::new(),
        };
        let concluded = observation::conclude(context.clock, tx, run, experiment_id, conclusion)?;
        if !matches!(concluded.disposition, Disposition::ExperimentConcluded(_)) {
            run.arenas[index].scored = None;
            return Ok(concluded);
        }
    }
    record_run(tx, context.clock, run, "arena_judged")?;
    Ok(step(run, experiment_id, StepKind::Judged, None))
}

pub(in crate::coordinator) fn decide(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    experiment_id: &str,
    arm: &str,
    reason: Option<String>,
) -> Result<Response> {
    let index = match open_arena(run, experiment_id) {
        Ok(index) => index,
        Err(response) => return Ok(*response),
    };
    let arena = &run.arenas[index];
    let experiment = run
        .experiments
        .iter()
        .find(|experiment| experiment.id == experiment_id)
        .ok_or("the arena's experiment is missing")?;
    let shown = status(run, arena, experiment);
    match shown.verdict {
        Verdict::Choose => {}
        Verdict::AwaitingArms | Verdict::AwaitingJudgment => {
            return Ok(refuse(Disposition::Pending, shown.next));
        }
        _ => return Ok(refuse(Disposition::Conflict, shown.next)),
    }
    let Some(chosen) = arena.arms.iter().find(|declared| declared.id == arm) else {
        return Ok(reject("the arena declares no such arm"));
    };
    let Some(report) = &chosen.report else {
        return Ok(reject("the arm has not reported"));
    };
    if !report.filter.passed {
        return Ok(reject(format!(
            "arm {arm} did not meet every recorded criterion on its tree; only arms that did can be the base"
        )));
    }
    // The base is integrated as it stands, so a kind of work that asks for an
    // interrogation gets one of this tree before the choice is recorded.
    if run
        .kind
        .is_some_and(crate::kinds::WorkKind::requires_interrogation)
        && let Err(reason) = crate::coordinator::interrogation::cleared(run, &report.tree)
    {
        return Ok(refuse(
            Disposition::Conflict,
            format!(
                "arm {arm} cannot be the base yet: {reason}. To clear it, {}",
                crate::coordinator::interrogation::clearance_hint(reason)
            ),
        ));
    }
    if let Some(why) = judo::refusal(arena, arm) {
        return Ok(reject(why));
    }
    let measured_top = shown.rankings.measured.as_deref().and_then(top);
    let judgment_top = shown.rankings.judgment.as_deref().and_then(top);
    let follows_measured =
        shown.rankings.measured.is_none() || measured_top.as_deref() == Some(arm);
    let follows_judgment = judgment_top.as_deref() == Some(arm);
    let overrode = match (follows_measured, follows_judgment) {
        (true, true) => Overrode::None,
        (false, true) => Overrode::Measured,
        (true, false) => Overrode::Judgment,
        (false, false) => Overrode::Both,
    };
    let reason = reason.map(|reason| reason.trim().to_owned());
    if overrode != Overrode::None {
        match reason.as_deref() {
            Some(reason) if bounded("the reason", reason, 500).is_ok() => {}
            _ => {
                return Ok(reject(
                    "the choice is not the top of every ranking: record `haydn log --kind decision` with the reason for overriding the other ranking and pass it as `reason`",
                ));
            }
        }
    }
    let attempt_id = report.attempt_id.clone();
    let finding = match &reason {
        Some(reason) => format!(
            "Arm {arm} is the base; it overrides the {} ranking: {reason}",
            match overrode {
                Overrode::Measured => "measured",
                Overrode::Judgment => "judgment",
                _ => "measured and judgment",
            }
        ),
        None => format!("Arm {arm} is the base; the measured and judgment rankings agree"),
    };
    let concluded = observation::conclude(
        context.clock,
        tx,
        run,
        experiment_id,
        ExperimentConclusion {
            finding,
            preferred_arm: Some(arm.to_owned()),
            basis: vec![ConclusionBasis::Attempt { attempt_id }],
            assumptions: Vec::new(),
            unresolved: Vec::new(),
            pending_criteria: Vec::new(),
        },
    )?;
    if !matches!(concluded.disposition, Disposition::ExperimentConcluded(_)) {
        return Ok(concluded);
    }
    let losers: Vec<String> = run.arenas[index]
        .arms
        .iter()
        .filter(|declared| declared.id != arm)
        .filter_map(|declared| assignment_of(run, &run.arenas[index], &declared.id))
        .map(str::to_owned)
        .collect();
    for assignment in losers {
        crate::coordinator::assignments::retire(
            context.clock,
            tx,
            run,
            &assignment,
            format!("arena {experiment_id} chose arm {arm}"),
        )?;
    }
    let now = context.clock.now_ms();
    run.arenas[index].decision = Some(ArenaDecision {
        arm: arm.to_owned(),
        decided_at_ms: now,
        measured_top,
        judgment_top,
        overrode,
        reason,
    });
    record_run(tx, context.clock, run, "arena_decided")?;
    Ok(step(
        run,
        experiment_id,
        StepKind::Decided,
        Some(arm.to_owned()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(id: &str) -> ArenaArmSpec {
        ArenaArmSpec {
            id: id.to_owned(),
            description: "approach".to_owned(),
        }
    }

    fn tied(net: [Option<i64>; 2], b_score: u8) -> (Arena, Judgment) {
        let report = |net| ArmReport {
            commit: "c".into(),
            tree: "t".into(),
            reported_at_ms: 0,
            attempt_id: "a".into(),
            filter: Filter {
                passed: true,
                unmet: Vec::new(),
            },
            measured: Vec::new(),
            net_added_lines: net,
        };
        let arm = |id: &str, label: &str, net| ArenaArm {
            id: id.into(),
            label: label.into(),
            report: Some(report(net)),
        };
        let arena = Arena {
            experiment_id: "e".into(),
            author_family: "f".into(),
            arms: vec![arm("one", "A", net[0]), arm("two", "B", net[1])],
            judgment: Vec::new(),
            third_arm_reason: None,
            user_request: None,
            frozen: None,
            scored: None,
            superseded: Vec::new(),
            decision: None,
            judo: None,
            pairwise: None,
        };
        let score = |label: &str, score| ArenaScore {
            label: label.into(),
            item: "criterion:c".into(),
            score,
            reason: String::new(),
        };
        let judgment = Judgment {
            judge: JudgeAttestation {
                family: "g".into(),
                session: "s".into(),
                evidence: "e".into(),
            },
            scores: vec![score("A", 4), score("B", b_score)],
            recorded_at_ms: 0,
        };
        (arena, judgment)
    }

    fn judged_ranking(arena: &Arena, judgment: &Judgment) -> Vec<Ranked> {
        ranked(
            totals_of(arena, judgment).into_iter().collect(),
            Better::Higher,
        )
    }

    #[test]
    fn a_tie_on_every_criterion_goes_to_the_arm_with_fewer_net_added_lines() {
        let (arena, judgment) = tied([Some(30), Some(12)], 4);
        let ranking = judged_ranking(&arena, &judgment);
        let found = tiebreak(&arena, Some(&judgment), None, Some(&ranking)).unwrap();
        assert_eq!(found.winner, "two");
        let mut settled = ranking;
        settle(&mut settled, "two");
        assert_eq!(top(&settled).as_deref(), Some("two"));
    }

    #[test]
    fn no_tiebreak_when_a_criterion_separates_the_arms_or_the_lines_tie_or_are_unknown() {
        let (arena, judgment) = tied([Some(30), Some(12)], 3);
        let ranking = judged_ranking(&arena, &judgment);
        assert!(tiebreak(&arena, Some(&judgment), None, Some(&ranking)).is_none());
        for net in [[Some(5), Some(5)], [Some(5), None]] {
            let (arena, judgment) = tied(net, 4);
            let ranking = judged_ranking(&arena, &judgment);
            assert!(tiebreak(&arena, Some(&judgment), None, Some(&ranking)).is_none());
        }
    }

    #[test]
    fn equal_values_share_the_best_rank() {
        let values = [("a", 1.0), ("b", 1.0), ("c", 3.0)];
        let lower: Vec<u32> = rank_by(&values, Better::Lower)
            .into_iter()
            .map(|(_, rank)| rank)
            .collect();
        let higher: Vec<u32> = rank_by(&values, Better::Higher)
            .into_iter()
            .map(|(_, rank)| rank)
            .collect();
        assert_eq!(lower, [1, 1, 3]);
        assert_eq!(higher, [2, 2, 1]);
    }

    #[test]
    fn a_tie_at_the_top_has_no_top_arm() {
        let tied = ranked(vec![("a".into(), 4), ("b".into(), 4)], Better::Higher);
        assert_eq!(top(&tied), None);
        let clear = ranked(vec![("a".into(), 4), ("b".into(), 5)], Better::Higher);
        assert_eq!(top(&clear).as_deref(), Some("b"));
    }

    #[test]
    fn labels_are_distinct_letters_that_do_not_follow_declaration_order() {
        let arms = [spec("one"), spec("two"), spec("three")];
        let given = labels("experiment", &arms);
        let mut letters: Vec<&String> = given.values().collect();
        letters.sort();
        assert_eq!(letters, ["A", "B", "C"]);
        assert_eq!(given, labels("experiment", &arms));
        let orders: BTreeSet<Vec<String>> = (0..16)
            .map(|index| {
                let given = labels(&format!("experiment-{index}"), &arms);
                arms.iter().map(|arm| given[&arm.id].clone()).collect()
            })
            .collect();
        assert!(orders.len() > 1, "{orders:?}");
    }

    #[test]
    fn families_compare_without_case_or_padding() {
        assert_eq!(normalized(" Alpha "), normalized("alpha"));
        assert_ne!(normalized("alpha"), normalized("beta"));
    }
}
