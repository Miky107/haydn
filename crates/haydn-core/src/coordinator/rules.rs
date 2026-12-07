//! Research first, and lessons that become structure (ADR 0080): the
//! delivery gate that wants a sourced finding before the first edit, the
//! project's table of rules, the recording of corrections, and the waivers
//! that end.

use std::fmt::Write as _;
use std::path::Path;

use super::observe::researched;
use super::report_gate::{Standing, standing_of};
use super::*;
use crate::detect::{Event, Observation};
use crate::lessons::{self, Level, Rule};

/// Delivery requirement and reasons of the research gate.
pub(super) const RESEARCH: &str = "kind:research";
pub(super) const RESEARCH_MISSING: &str = "research_missing";
pub(super) const RESEARCH_LATE: &str = "research_after_edit";
/// Reasons a rule a correction restated is not enforced yet.
pub(super) const RULE_NOT_RAISED: &str = "rule_not_raised";
pub(super) const RULE_UNQUALIFIED: &str = "rule_unqualified";

/// A rule an agent proposed in this run. Adopting it into the project's
/// policy is the operator's, by the policy's own path.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct RuleProposal {
    pub rule: Rule,
    pub at_ms: u64,
}

/// The operator's decision that a rule need not be raised, until a day.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct RuleWaiver {
    pub rule: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
    pub at_ms: u64,
}

/// Whether a waiver that ends at `expires_ms` still holds. A reading that
/// knows no time keeps every waiver: only the paths that read the clock
/// (delivery, `report`) apply the end.
pub(super) fn live(run: &Run, expires_ms: Option<u64>) -> bool {
    match (expires_ms, run.as_of_ms.get()) {
        (Some(end), Some(now)) => now < end,
        _ => true,
    }
}

/// One rule of the effective table and where it comes from.
pub(super) struct Entry<'a> {
    pub rule: &'a Rule,
    pub proposed: bool,
}

/// The policy's rules, each replaced by a later proposal of the same text,
/// then the proposals that restate nothing.
pub(super) fn table(run: &Run) -> Vec<Entry<'_>> {
    let mut entries: Vec<Entry<'_>> = run
        .rules
        .iter()
        .map(|rule| Entry {
            rule,
            proposed: false,
        })
        .collect();
    for proposal in &run.rule_proposals {
        let id = proposal.rule.id();
        match entries.iter_mut().find(|entry| entry.rule.id() == id) {
            Some(entry) => {
                *entry = Entry {
                    rule: &proposal.rule,
                    proposed: true,
                }
            }
            None => entries.push(Entry {
                rule: &proposal.rule,
                proposed: true,
            }),
        }
    }
    entries
}

/// The rule of the table that says `text`.
pub(super) fn find<'a>(run: &'a Run, text: &str) -> Option<Entry<'a>> {
    let id = lessons::rule_id(text);
    table(run).into_iter().find(|entry| entry.rule.id() == id)
}

/// How well the instrument that enforces a rule was shown to catch a fault,
/// and the attempt of that fault.
fn standing(
    run: &Run,
    repository: &dyn crate::repository::RepositoryView,
    check: &str,
) -> Result<(Standing, Option<String>)> {
    standing_of(run, repository, check)
}

/// What a correction's text restates: the rule of the table, when it is
/// only written down.
pub(super) fn doc_only_rule(run: &Run, text: &str) -> Option<String> {
    find(run, text)
        .filter(|entry| entry.rule.level == Level::Doc)
        .map(|entry| entry.rule.id())
}

/// A correction note, recorded for the detectors.
#[derive(Debug, Serialize)]
pub struct Corrected {
    pub recorded: bool,
    /// `run` when a run is bound, else `checkout`.
    pub filed_under: &'static str,
    /// The earlier corrections that say the same on the same paths.
    pub repeats: Vec<String>,
    /// The rule the correction restates when nothing enforces it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc_only_rule: Option<String>,
}

/// Record that the correction note `note` was written, with the earlier
/// corrections it repeats. A repeat, or a restated rule that is only
/// documented, is what the detectors speak of at the next edit.
pub fn record_correction(
    context: RunContext<'_>,
    directory: &Path,
    note: String,
    text: &str,
    repeats: Vec<String>,
) -> Result<Corrected> {
    let repository = context.repositories.open(directory).ok();
    let repo = repository
        .as_ref()
        .map(|repository| repository.root().to_string_lossy().into_owned());
    let run = if context.store.exists() {
        super::porcelain::current_run(context, directory, None).ok()
    } else {
        None
    };
    let doc_rule = match &run {
        Some(id) => {
            let records = context.store.read()?;
            load_run(records.as_ref(), id)?.and_then(|run| doc_only_rule(&run, text))
        }
        None => None,
    };
    let tx = context.store.begin()?;
    let recorded = tx.save_session_event(&ports::SessionRecord {
        key: format!("correction:{note}"),
        session: String::new(),
        run_id: run.clone(),
        event: Event {
            observation: Observation::Correction {
                note,
                repeats: repeats.clone(),
                doc_rule: doc_rule.clone(),
                step: crate::playbook::step_named(text),
            },
            repo,
            tree: None,
            at_ms: context.clock.now_ms(),
        },
    })?;
    tx.commit()?;
    Ok(Corrected {
        recorded,
        filed_under: if run.is_some() { "run" } else { "checkout" },
        repeats,
        doc_only_rule: doc_rule,
    })
}

/// What research first leaves unmet for a run: the finding with a source
/// must exist, and be recorded before the run's first edit. A oneliner is
/// exempt, and so is a run that declared no kind.
pub(super) fn research_shortfall(records: &dyn Records, run: &Run) -> Result<Option<&'static str>> {
    if !run.kind.is_some_and(crate::detect::researches_first) {
        return Ok(None);
    }
    let found = researched(records, run)?;
    let first_edit = records
        .run_events(&run.id)?
        .into_iter()
        .filter(|record| matches!(record.event.observation, Observation::Edit { .. }))
        .map(|record| record.event.at_ms)
        .min();
    Ok(match (found.first(), first_edit) {
        (None, _) => Some(RESEARCH_MISSING),
        (Some(first), Some(edit)) if first.at_ms >= edit => Some(RESEARCH_LATE),
        _ => None,
    })
}

/// The rules a correction restated while they were only documented, which
/// the change must now enforce: each is unmet until the table holds it at a
/// level a check enforces, with a current qualification, or the operator
/// waives it.
pub(super) fn rule_shortfalls(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    run: &Run,
) -> Result<Vec<(String, &'static str)>> {
    let mut owed: Vec<String> = Vec::new();
    for record in records.run_events(&run.id)? {
        if let Observation::Correction {
            doc_rule: Some(rule),
            ..
        } = record.event.observation
            && !owed.contains(&rule)
        {
            owed.push(rule);
        }
    }
    let mut unmet = Vec::new();
    for id in owed {
        let waived = run
            .rule_waivers
            .iter()
            .any(|waiver| waiver.rule == id && live(run, waiver.expires_ms));
        let Some(entry) = table(run).into_iter().find(|entry| entry.rule.id() == id) else {
            continue;
        };
        if waived {
            continue;
        }
        let requirement = format!("rule:{id}");
        if !entry.rule.level.enforced() {
            unmet.push((requirement, RULE_NOT_RAISED));
            continue;
        }
        let Some(check) = entry.rule.check.as_deref() else {
            unmet.push((requirement, RULE_UNQUALIFIED));
            continue;
        };
        let current = match repository_for_run(repositories, run) {
            Ok(repository) => standing(run, repository.as_ref(), check)?.0 == Standing::Current,
            Err(_) => false,
        };
        if !current {
            unmet.push((requirement, RULE_UNQUALIFIED));
        }
    }
    Ok(unmet)
}

/// Record a rule an agent proposes: its text, how it is enforced, and the
/// check that enforces it with the qualification it holds.
pub(super) fn propose(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    text: String,
    level: Level,
    check: Option<String>,
) -> Result<Response> {
    let mut rule = Rule {
        text: text.trim().to_owned(),
        level,
        check,
        qualification: None,
        gate: None,
    };
    if let Some(problem) = rule.problem() {
        return Ok(reject(problem));
    }
    if let Some(check) = &rule.check {
        if !run.bindings.iter().any(|binding| binding.id == *check) {
            let declared: Vec<&str> = run.bindings.iter().map(|b| b.id.as_str()).collect();
            return Ok(reject(format!(
                "the policy declares no verifier {check:?}; declared: {}",
                declared.join(", ")
            )));
        }
        let repository = repository_for_run(context.repositories, run)?;
        let (standing, attempt) = standing(run, repository.as_ref(), check)?;
        if standing == Standing::Current {
            rule.qualification = attempt;
        }
    }
    let id = rule.id();
    run.rule_proposals
        .retain(|proposal| proposal.rule.id() != id);
    run.rule_proposals.push(RuleProposal {
        rule,
        at_ms: context.clock.now_ms(),
    });
    record_run(tx, context.clock, run, "rule_proposed")?;
    Ok(Disposition::RuleRecorded {
        run_id: run.id.clone(),
        rule: id,
        decided_revision: run.revision.to_string(),
    }
    .into())
}

/// Propose a rule in the run: the agent's own, which adopts nothing.
pub fn propose_rule(
    context: RunContext<'_>,
    run_id: &str,
    text: String,
    level: Level,
    check: Option<String>,
) -> Result<Response> {
    let revision = {
        let records = context.store.read()?;
        load_run(records.as_ref(), run_id)?
            .ok_or("unknown run")?
            .revision
            .to_string()
    };
    dispatch(
        context,
        Request::Submit {
            schema_version: 1,
            run_id: Some(run_id.to_owned()),
            request_id: context.ids.new_id(),
            expected_revision: Some(revision),
            input: Input::ProposeRule { text, level, check },
        },
        None,
        false,
    )
}

/// One row of `haydn rules list`.
#[derive(Serialize)]
pub struct RuleLine {
    pub id: String,
    pub text: String,
    pub level: Level,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// The attempt that showed the check catches a fault.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qualification: Option<String>,
    /// What a gate rule matches (ADR 0093); Haydn's scan enforces it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate: Option<crate::lessons::GateMatch>,
    /// `policy`, or `proposed` in this run and not adopted yet.
    pub source: &'static str,
    /// Only written down: nothing fails when it is broken.
    pub doc_only: bool,
    /// How the enforcing check stands now, when the rule has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standing: Option<Standing>,
}

#[derive(Serialize)]
pub struct RulesView {
    pub schema_version: u32,
    pub run_id: String,
    pub rules: Vec<RuleLine>,
    pub doc_only: usize,
    /// What the operator adds to the project's policy, the one Haydn keeps in
    /// its home, to adopt the proposed rules.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub adopt: String,
}

/// The table of rules as the run sees it.
pub fn rules_view(context: RunContext<'_>, run_id: &str) -> Result<RulesView> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let repository = repository_for_run(context.repositories, &run).ok();
    let mut rules = Vec::new();
    let mut adopt = String::new();
    for entry in table(&run) {
        let rule = entry.rule;
        let standing = match (&rule.check, &repository) {
            (Some(check), Some(repository)) => standing(&run, repository.as_ref(), check)
                .ok()
                .map(|(s, _)| s),
            _ => None,
        };
        if entry.proposed {
            adopt.push_str(&policy_block(rule));
        }
        rules.push(RuleLine {
            id: rule.id(),
            text: rule.text.clone(),
            level: rule.level,
            check: rule.check.clone(),
            qualification: rule.qualification.clone(),
            gate: rule.gate.clone(),
            source: if entry.proposed { "proposed" } else { "policy" },
            doc_only: rule.level == Level::Doc,
            standing,
        });
    }
    let doc_only = rules.iter().filter(|rule| rule.doc_only).count();
    Ok(RulesView {
        schema_version: 1,
        run_id: run.id,
        rules,
        doc_only,
        adopt,
    })
}

/// The `[[rules]]` entry that adopts `rule` into the policy the project's
/// home keeps.
pub fn policy_block(rule: &Rule) -> String {
    let mut block = format!(
        "[[rules]]\ntext = {}\nlevel = \"{}\"\n",
        toml_string(&rule.text),
        rule.level
    );
    if let Some(check) = &rule.check {
        let _ = writeln!(block, "check = {}", toml_string(check));
    }
    if let Some(attempt) = &rule.qualification {
        let _ = writeln!(block, "qualification = {}", toml_string(attempt));
    }
    if let Some(gate) = &rule.gate {
        block.push_str("\n[rules.gate]\n");
        if let Some(class) = &gate.class {
            let _ = writeln!(block, "class = {}", toml_string(class));
        }
        let _ = writeln!(block, "pattern = {}", toml_string(&gate.pattern));
        if let Some(seed) = &gate.seed {
            let _ = writeln!(block, "seed = {}", toml_string(seed));
        }
    }
    block.push('\n');
    block
}

fn toml_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

/// Record a waiver of a rule's escalation: the operator's, bounded in time
/// when `expires_ms` is given.
pub(super) fn waive(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    rule: &str,
    reason: String,
    expires_ms: Option<u64>,
) -> Result<Response> {
    if reason.trim().is_empty()
        || reason.chars().count() > 500
        || reason.chars().any(char::is_control)
    {
        return Ok(reject("a waiver needs a reason of 1 to 500 characters"));
    }
    if let Some(end) = expires_ms
        && end <= context.clock.now_ms()
    {
        return Ok(reject("a waiver must expire after today"));
    }
    if !table(run).iter().any(|entry| entry.rule.id() == rule) {
        return Ok(reject(format!(
            "the table has no rule {rule:?}; list them with `haydn rules list`"
        )));
    }
    run.weakenings.extend(crate::weakening::weakenings(
        &[crate::weakening::Change::Waiver(format!("rule {rule}"))],
        &reason,
    ));
    run.rule_waivers.retain(|waiver| waiver.rule != rule);
    run.rule_waivers.push(RuleWaiver {
        rule: rule.to_owned(),
        reason,
        expires_ms,
        at_ms: context.clock.now_ms(),
    });
    record_run(tx, context.clock, run, "rule_waived")?;
    Ok(Disposition::RuleRecorded {
        run_id: run.id.clone(),
        rule: rule.to_owned(),
        decided_revision: run.revision.to_string(),
    }
    .into())
}

/// The operator's waiver of a rule's escalation, confirmed at the terminal.
pub fn waive_rule(
    context: RunContext<'_>,
    operator: &dyn ports::Operator,
    run_id: String,
    request_id: String,
    rule: String,
    reason: String,
    expires: Option<String>,
) -> Result<Response> {
    validate_id(&request_id)?;
    let expires_ms = expires.as_deref().map(lessons::parse_day).transpose()?;
    let (revision, presentation) = {
        let conn = context.store.read()?;
        let run = load_run(conn.as_ref(), &run_id)?.ok_or("unknown run")?;
        let Some(entry) = table(&run)
            .into_iter()
            .find(|entry| entry.rule.id() == rule)
        else {
            return Ok(reject(format!(
                "the table has no rule {rule:?}; list them with `haydn rules list`"
            )));
        };
        (
            run.revision.to_string(),
            format!(
                "Waive raising a rule's level; nothing then enforces it.\nRepository: {:?}\nRun: {}\nRule: {}\nLevel: {}\nReason: {reason:?}\nExpires: {}",
                run.repository,
                run.id,
                entry.rule.text,
                entry.rule.level,
                expires.as_deref().unwrap_or("never"),
            ),
        )
    };
    operator.require_available()?;
    if !operator.confirm(&presentation, "waive")? {
        return Ok(refuse(Disposition::Declined, "waiver declined"));
    }
    dispatch(
        context,
        Request::Submit {
            schema_version: 1,
            run_id: Some(run_id),
            request_id,
            expected_revision: Some(revision),
            input: Input::WaiveRule {
                rule,
                reason,
                expires_ms,
            },
        },
        None,
        true,
    )
}

/// The report's sections on rules and waivers: rules this run proposed or
/// that are only documented, then waivers that ended or are about to.
pub(super) fn report_text(run: &Run, now: u64) -> String {
    let mut out = String::new();
    let entries = table(run);
    let flagged: Vec<&Entry<'_>> = entries
        .iter()
        .filter(|entry| entry.proposed || entry.rule.level == Level::Doc)
        .collect();
    if !flagged.is_empty() {
        out.push_str("## Rules\n\n");
        for entry in flagged {
            let rule = entry.rule;
            let state = match (&rule.check, rule.level) {
                (_, Level::Doc) => "doc-only: nothing enforces it".to_owned(),
                (Some(check), level) => format!(
                    "{level}, enforced by `{check}`{}",
                    match &rule.qualification {
                        Some(_) => ", qualified",
                        None => ", not qualified yet",
                    }
                ),
                (None, level) => level.to_string(),
            };
            let _ = writeln!(
                out,
                "- {} — {state}{}",
                rule.text,
                if entry.proposed { " (proposed)" } else { "" }
            );
        }
        out.push('\n');
    }
    let mut ending = String::new();
    let waivers = run
        .report_waivers
        .iter()
        .map(|w| (format!("debt {} of `{}`", w.debt, w.verifier), w.expires_ms))
        .chain(run.rule_waivers.iter().map(|w| {
            let text = table(run)
                .into_iter()
                .find(|entry| entry.rule.id() == w.rule)
                .map_or(w.rule.clone(), |entry| entry.rule.text.clone());
            (format!("rule {text}"), w.expires_ms)
        }));
    for (what, expires) in waivers {
        let Some(end) = expires else { continue };
        let day = lessons::day_of(end);
        if end <= now {
            let _ = writeln!(ending, "- {what}: expired on {day}; the gate applies again");
        } else if end - now <= lessons::SOON_MS {
            let _ = writeln!(ending, "- {what}: expires on {day}");
        }
    }
    if !ending.is_empty() {
        out.push_str("## Waivers ending\n\n");
        out.push_str(&ending);
        out.push('\n');
    }
    out
}
