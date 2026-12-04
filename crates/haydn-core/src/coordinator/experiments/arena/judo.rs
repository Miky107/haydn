//! Code judo (ADR 0082): an arena of two arms, the implementation that
//! exists and an alternative a signal or a reviewer suggested. Both arms
//! pass the same recorded criteria or one is out before anyone judges
//! (the arena's hard filter, receipts on each arm's own tree). The
//! simplicity delta is measured from the reports both arms produced. The
//! pairwise judge reads the two diffs in both orders; when the orders
//! disagree the result is a tie. A judge that is not calibrated for the
//! project cannot adopt the alternative alone.

use super::*;
use crate::reports::{Format, metrics};
use crate::review::Packet;
use crate::signals::{self, SimplicityDelta};
use crate::taste::{self, Adoption, Corpus, Order, Preferred, Side, Standard, Standing};

/// The two arms of a judo arena: what exists and what would replace it.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JudoSpec {
    /// The arm that holds the implementation as it is.
    pub current: String,
    /// The arm that holds the simpler formulation.
    pub alt: String,
}

/// What the pairwise judge returns, per order.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OrderVerdict {
    pub order: Order,
    pub preferred: Preferred,
    pub reason: String,
}

/// What `haydn taste judge record` reads from the judge.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PairwiseReturn {
    /// As in an arena judgment: the family is compared with the author's.
    pub judge: JudgeAttestation,
    /// The model that judged; its calibration is the project's record for it.
    pub model: String,
    /// The principle that decided, from the standard.
    pub principle: String,
    /// The judge's reason, in its words.
    pub reason: String,
    /// One verdict for the A/B order and one for B/A.
    pub orders: Vec<OrderVerdict>,
}

/// The pairwise judgment as the arena records it.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Pairwise {
    pub model: String,
    pub principle: String,
    pub reason: String,
    pub orders: Vec<OrderVerdict>,
    /// Both orders, combined: a disagreement is a tie.
    pub preference: Side,
    /// Whether the project's record says this judge may stand alone, and
    /// why or why not.
    pub standing: Standing,
    /// Reported beside the preference; never a verdict by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simplicity: Option<SimplicityDelta>,
    pub adoption: Adoption,
    pub standard_version: u32,
    pub recorded_at_ms: u64,
}

/// A judo arena names two declared arms.
pub(super) fn validate(spec: &ArenaSpec) -> std::result::Result<(), String> {
    let Some(judo) = &spec.judo else {
        return Ok(());
    };
    if spec.arms.len() != 2 {
        return Err(
            "a judo arena has exactly two arms: the current implementation and the alternative"
                .to_owned(),
        );
    }
    let declared = |id: &str| spec.arms.iter().any(|arm| arm.id == id);
    if judo.current == judo.alt || !declared(&judo.current) || !declared(&judo.alt) {
        return Err(
            "`judo` names the two declared arms: one as `current`, the other as `alt`".to_owned(),
        );
    }
    Ok(())
}

/// Why the alternative cannot be the base, or `None` when it may.
pub(super) fn refusal(arena: &Arena, arm: &str) -> Option<String> {
    let judo = arena.judo.as_ref()?;
    if arm != judo.alt {
        return None;
    }
    let Some(pairwise) = &arena.pairwise else {
        return Some(
            "this is a judo arena: the alternative becomes the base only after the pairwise judgment (`haydn taste judge prepare`, then `record`)".to_owned(),
        );
    };
    match pairwise.adoption {
        Adoption::Adopt => None,
        Adoption::AdvisoryOnly => Some(format!(
            "the judge prefers the alternative but is not calibrated here ({}), so its preference is advisory and nothing deterministic supports it: the simplicity delta must show the alternative no worse on every measure and better on one",
            pairwise.standing.reason
        )),
        Adoption::Keep => Some(match pairwise.preference {
            Side::Tie => {
                "the judge's two orders disagreed, which is a tie: the current implementation stays"
                    .to_owned()
            }
            _ => "the judge preferred the current implementation: it stays".to_owned(),
        }),
    }
}

/// Lines each arm changes against the base, and the metrics reports its
/// own tree produced, as the simplicity of that arm.
fn simplicity_of(
    run: &Run,
    tree: &str,
    repository: &dyn crate::repository::RepositoryView,
) -> Option<signals::Simplicity> {
    let lines = crate::kinds::size(repository, &run.baseline, tree)
        .ok()?
        .lines;
    for binding in &run.bindings {
        if binding.report.as_ref().map(|report| report.format) != Some(Format::Metrics) {
            continue;
        }
        let candidate = report_gate::candidate(run, &binding.id, tree)?;
        let base = report_gate::base_of(run, &candidate.binding)?;
        let (Ok(base), Ok(candidate)) = (
            report_gate::report_text(base).map(metrics::parse),
            report_gate::report_text(candidate).map(metrics::parse),
        ) else {
            continue;
        };
        if let (Ok(base), Ok(candidate)) = (base, candidate) {
            return Some(signals::simplicity(
                lines,
                &base,
                &candidate,
                &run.design.decision_score,
            ));
        }
    }
    None
}

/// The simplicity delta of the alternative beside the current implementation,
/// from the reports each arm's tree produced.
fn delta_of(context: RunContext<'_>, run: &Run, arena: &Arena) -> Option<SimplicityDelta> {
    let judo = arena.judo.as_ref()?;
    let repository = repository_for_run(context.repositories, run).ok()?;
    let tree = |id: &str| {
        arena
            .arms
            .iter()
            .find(|arm| arm.id == id)?
            .report
            .as_ref()
            .map(|report| report.tree.clone())
    };
    let current = simplicity_of(run, &tree(&judo.current)?, repository.as_ref())?;
    let alternative = simplicity_of(run, &tree(&judo.alt)?, repository.as_ref())?;
    Some(signals::delta(current, alternative))
}

/// Why an arm cannot be judged: it did not report, or it is out.
fn out_before_judging(arena: &Arena) -> Option<String> {
    for arm in &arena.arms {
        let Some(report) = &arm.report else {
            return Some(format!("arm {} has not reported", arm.id));
        };
        if !report.filter.passed {
            let unmet: Vec<&str> = report
                .filter
                .unmet
                .iter()
                .map(|unmet| unmet.item.as_str())
                .collect();
            return Some(format!(
                "arm {} is out before judging: it does not meet {} on its own tree. An arm that fails a recorded criterion is not compared",
                arm.id,
                unmet.join(", ")
            ));
        }
    }
    None
}

pub(in crate::coordinator) fn record(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    experiment_id: &str,
    returned: PairwiseReturn,
    standing: Standing,
) -> Result<Response> {
    let index = match open_arena(run, experiment_id) {
        Ok(index) => index,
        Err(response) => return Ok(*response),
    };
    let arena = &run.arenas[index];
    let Some(judo) = arena.judo.clone() else {
        return Ok(reject(
            "the arena is not a judo arena: open it with `haydn arena open --judo CURRENT:ALT`",
        ));
    };
    if arena.pairwise.is_some() {
        return Ok(refuse(
            Disposition::Conflict,
            "the arms already have a pairwise judgment",
        ));
    }
    if let Some(why) = out_before_judging(arena) {
        return Ok(refuse(Disposition::Pending, why));
    }
    for (field, value, limit) in [
        ("model", returned.model.as_str(), 100),
        ("principle", returned.principle.as_str(), 100),
        ("reason", returned.reason.as_str(), 500),
    ] {
        if let Err(error) = bounded(field, value, limit) {
            return Ok(reject(error));
        }
    }
    let given = |order: Order| {
        returned
            .orders
            .iter()
            .filter(|verdict| verdict.order == order)
            .count()
    };
    if returned.orders.len() != 2 || given(Order::Ab) != 1 || given(Order::Ba) != 1 {
        return Ok(reject(
            "the judge returns one verdict for the A/B order and one for the B/A order, no more and no fewer",
        ));
    }
    for verdict in &returned.orders {
        if let Err(error) = bounded("an order's reason", &verdict.reason, 500) {
            return Ok(reject(error));
        }
    }
    let preferred = |order: Order| {
        returned
            .orders
            .iter()
            .find(|verdict| verdict.order == order)
            .map_or(Preferred::Tie, |verdict| verdict.preferred)
    };
    let preference = taste::combine(preferred(Order::Ab), preferred(Order::Ba));
    let simplicity = delta_of(context, run, &run.arenas[index]);
    let corroborated = simplicity
        .as_ref()
        .is_some_and(SimplicityDelta::corroborates);
    let adoption = taste::adoption(preference, standing.calibrated, corroborated);
    // The pairwise result is the arena's judgment: the preferred arm scores
    // highest on every rubric item, a tie scores the arms alike.
    let arena = &run.arenas[index];
    let (current, alt) = (judo.current.as_str(), judo.alt.as_str());
    let label = |id: &str| {
        arena
            .arms
            .iter()
            .find(|arm| arm.id == id)
            .map(|arm| arm.label.clone())
            .unwrap_or_default()
    };
    let points = |arm: &str| match (preference, arm == alt) {
        (Side::Tie, _) => 3,
        (Side::Alternative, true) | (Side::Current, false) => SCORE_MAX,
        _ => SCORE_MIN,
    };
    let scores: Vec<ArenaScore> = [current, alt]
        .into_iter()
        .flat_map(|arm| {
            items(run, arena).into_iter().map({
                let label = label(arm);
                let score = points(arm);
                let reason = format!(
                    "pairwise judgment on {} in both orders: {}",
                    returned.principle,
                    match preference {
                        Side::Tie => "a tie",
                        Side::Current => "the current implementation is preferred",
                        Side::Alternative => "the alternative is preferred",
                    }
                );
                move |item| ArenaScore {
                    label: label.clone(),
                    item: item.id,
                    score,
                    reason: reason.clone(),
                }
            })
        })
        .collect();
    let record = Pairwise {
        model: returned.model.clone(),
        principle: returned.principle.clone(),
        reason: returned.reason.clone(),
        orders: returned.orders.clone(),
        preference,
        standing,
        simplicity,
        adoption,
        standard_version: Standard::seeded()
            .map(|standard| standard.version)
            .unwrap_or_default(),
        recorded_at_ms: context.clock.now_ms(),
    };
    run.arenas[index].pairwise = Some(record);
    let response = record_judgment(context, tx, run, experiment_id, returned.judge, scores)?;
    if !matches!(response.disposition, Disposition::Arena(_)) {
        run.arenas[index].pairwise = None;
    }
    Ok(response)
}

// ------------------------------------------------------------- the packets

/// What the pairwise judge reads for one order. The arms are `first` and
/// `second`, never named; there is no trajectory in it, only the request,
/// the criteria and the changes.
#[derive(Serialize, JsonSchema)]
pub struct JudoOrder {
    pub order: Order,
    pub request: String,
    pub criteria: Vec<CriterionLine>,
    /// The standard as it holds for these paths, each principle with the
    /// project's decided pairs that override it here.
    pub rubric: Vec<taste::Effective>,
    pub first: Packet,
    pub second: Packet,
}

#[derive(Serialize, JsonSchema)]
pub struct CriterionLine {
    pub id: String,
    pub statement: String,
}

/// What `haydn taste judge prepare` prints.
#[derive(Serialize, JsonSchema)]
pub struct JudoPackets {
    pub schema_version: u32,
    pub experiment_id: String,
    pub standard_version: u32,
    /// What the judge returns for each order.
    pub instructions: String,
    pub orders: Vec<JudoOrder>,
    /// Reported to the agent, not to the judge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simplicity: Option<SimplicityDelta>,
}

pub(in crate::coordinator) fn packets(
    context: RunContext<'_>,
    run: &Run,
    experiment_id: &str,
    standard: &Standard,
    corpus: &Corpus,
) -> Result<JudoPackets> {
    let arena = arena_of(run, experiment_id).ok_or("no arena has this experiment id")?;
    let judo = arena.judo.as_ref().ok_or(
        "the arena is not a judo arena: open it with `haydn arena open --judo CURRENT:ALT`",
    )?;
    if let Some(why) = out_before_judging(arena) {
        return Err(why.into());
    }
    let repository = repository_for_run(context.repositories, run)?;
    let tree_of = |id: &str| {
        arena
            .arms
            .iter()
            .find(|arm| arm.id == id)
            .and_then(|arm| arm.report.as_ref())
            .map(|report| report.tree.clone())
            .ok_or_else(|| format!("arm {id} has not reported"))
    };
    let (current_tree, alt_tree) = (tree_of(&judo.current)?, tree_of(&judo.alt)?);
    let paths: Vec<&str> = crate::coordinator::evaluation::review_criteria_paths(run)
        .into_iter()
        .collect();
    let diff = |tree: &str| -> Result<Packet> {
        let packet = Packet::prepare(
            repository.as_ref(),
            &run.baseline,
            tree,
            &run.policy_tree,
            &run.scope,
            &paths,
            Vec::new(),
        )?;
        if serde_json::to_vec(&packet)?.len() > 256 * 1024 {
            return Err("an arm's diff exceeds 256 KiB: use a narrower scope".into());
        }
        Ok(packet)
    };
    let mut changed: Vec<String> = Vec::new();
    for tree in [&current_tree, &alt_tree] {
        for change in repository.changes(&run.baseline, tree)? {
            if !changed.contains(&change.path) {
                changed.push(change.path);
            }
        }
    }
    let kind = run.kind.map(|kind| kind.as_str());
    let rubric = taste::effective(standard, corpus, &changed, kind);
    let request = run
        .task_revisions
        .last()
        .map(|revision| revision.outcome_text().to_owned())
        .or_else(|| {
            run.experiments
                .iter()
                .find(|experiment| experiment.id == experiment_id)
                .map(|experiment| experiment.protocol.question.clone())
        })
        .unwrap_or_default();
    let criteria: Vec<CriterionLine> = criteria::statements(run)
        .into_iter()
        .map(|(id, statement)| CriterionLine { id, statement })
        .collect();
    let (current_diff, alt_diff) = (diff(&current_tree)?, diff(&alt_tree)?);
    let order = |order: Order, first: &Packet, second: &Packet| -> Result<JudoOrder> {
        Ok(JudoOrder {
            order,
            request: request.clone(),
            criteria: criteria
                .iter()
                .map(|line| CriterionLine {
                    id: line.id.clone(),
                    statement: line.statement.clone(),
                })
                .collect(),
            rubric: rubric.clone(),
            first: first.clone(),
            second: second.clone(),
        })
    };
    Ok(JudoPackets {
        schema_version: 1,
        experiment_id: experiment_id.to_owned(),
        standard_version: standard.version,
        instructions: "Prefer one of the two changes, `first` or `second`, or none (`tie`): which one a maintainer of this codebase would rather own, judged by the rubric (a decided pair listed under a principle outranks the standard's question inside its paths) and by whether it meets the criteria and keeps the behavior the request asks for. Name the principle that decided. Return one verdict per order, {\"judge\":{\"family\":\"YOUR_MODEL_FAMILY\",\"session\":\"SESSION\",\"evidence\":\"WHERE_YOUR_OUTPUT_LIVES\"},\"model\":\"YOUR_MODEL\",\"principle\":\"ID\",\"reason\":\"WHY\",\"orders\":[{\"order\":\"AB\",\"preferred\":\"first|second|tie\",\"reason\":\"WHY\"},{\"order\":\"BA\",\"preferred\":\"first|second|tie\",\"reason\":\"WHY\"}]}, to `haydn taste judge record`. Read the orders separately; do not try to tell which change is which.".to_owned(),
        orders: vec![
            order(Order::Ab, &current_diff, &alt_diff)?,
            order(Order::Ba, &alt_diff, &current_diff)?,
        ],
        simplicity: delta_of(context, run, arena),
    })
}

// --------------------------------------------------------------- the facts

/// What the corpus entry of a decided judo arena is made from.
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct JudoFacts {
    pub experiment_id: String,
    pub principle: String,
    pub reason: String,
    /// The arm the arena chose.
    pub chose: String,
    pub adopted: bool,
    pub current_commit: String,
    pub alt_commit: String,
    /// The paths either arm changes against the base, and the first changed
    /// line of each on the alternative's side.
    pub paths: Vec<(String, u32)>,
    pub work_kind: Option<String>,
}

/// The facts of a decided judo arena; `None` when the arena is not judo or
/// not decided.
pub(in crate::coordinator) fn facts(
    context: RunContext<'_>,
    run: &Run,
    experiment_id: &str,
) -> Result<Option<JudoFacts>> {
    let Some(arena) = arena_of(run, experiment_id) else {
        return Ok(None);
    };
    let (Some(judo), Some(decision), Some(pairwise)) =
        (&arena.judo, &arena.decision, &arena.pairwise)
    else {
        return Ok(None);
    };
    let report = |id: &str| {
        arena
            .arms
            .iter()
            .find(|arm| arm.id == id)
            .and_then(|arm| arm.report.as_ref())
    };
    let (Some(current), Some(alt)) = (report(&judo.current), report(&judo.alt)) else {
        return Ok(None);
    };
    let repository = repository_for_run(context.repositories, run)?;
    let lines = crate::reports::lines::between(repository.as_ref(), &run.baseline, &alt.tree)?;
    let mut paths: Vec<(String, u32)> = lines
        .into_iter()
        .map(|(path, ranges)| {
            let first = ranges.first().map_or(1, |range| range.0);
            (path, first)
        })
        .collect();
    if paths.is_empty() {
        for change in repository.changes(&run.baseline, &current.tree)? {
            paths.push((change.path, 1));
        }
    }
    Ok(Some(JudoFacts {
        experiment_id: experiment_id.to_owned(),
        principle: pairwise.principle.clone(),
        reason: pairwise.reason.clone(),
        chose: decision.arm.clone(),
        adopted: decision.arm == judo.alt,
        current_commit: current.commit.clone(),
        alt_commit: alt.commit.clone(),
        paths,
        work_kind: run.kind.map(|kind| kind.as_str().to_owned()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(judo: Option<(&str, &str)>, arms: &[&str]) -> ArenaSpec {
        ArenaSpec {
            decision: "d".into(),
            task: "t".into(),
            arms: arms
                .iter()
                .map(|id| ArenaArmSpec {
                    id: (*id).into(),
                    description: "x".into(),
                })
                .collect(),
            author_family: "family".into(),
            judgment: Vec::new(),
            third_arm_reason: None,
            user_request: None,
            judo: judo.map(|(current, alt)| JudoSpec {
                current: current.into(),
                alt: alt.into(),
            }),
        }
    }

    #[test]
    fn a_judo_arena_has_two_declared_arms_one_current_and_one_alternative() {
        assert!(validate(&spec(None, &["a", "b", "c"])).is_ok());
        assert!(validate(&spec(Some(("a", "b")), &["a", "b"])).is_ok());
        assert!(validate(&spec(Some(("a", "b")), &["a", "b", "c"])).is_err());
        assert!(validate(&spec(Some(("a", "a")), &["a", "b"])).is_err());
        assert!(validate(&spec(Some(("a", "z")), &["a", "b"])).is_err());
    }
}
