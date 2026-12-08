//! The short form of the common steps (ADR 0061): open the run, record a
//! criterion and reserve a check without composing a request. Each fills in
//! identifiers and the current revision, then takes the same path as the
//! request it stands for.

use std::path::{Path, PathBuf};

use super::experiments::ArmRef;
use super::*;
use crate::transfer::Ownership;

/// A verifier the policy declares, or a command the repository documents.
pub enum CheckChoice {
    Declared(String),
    /// A declared verifier narrowed to these cases or files with its
    /// report's `select`. The receipt records the narrowing (ADR 0092).
    Selected {
        verifier: String,
        cases: Vec<String>,
    },
    /// A declared verifier run against a kept input (a replay).
    Replay {
        verifier: String,
        input: String,
    },
    Documented {
        verifier: String,
        argv: Vec<String>,
        /// The command reaches a running application over the network.
        network: bool,
        /// The repository file that documents the command.
        source: String,
    },
}

/// The run a command in `directory` means: the one named, else the only
/// open run bound to this checkout and branch.
pub fn current_run(
    context: RunContext<'_>,
    directory: &Path,
    named: Option<String>,
) -> Result<String> {
    find_run(context, directory, named, false)
}

/// The run a read in `directory` means: the open one bound to this checkout
/// and branch, else the one delivered last there.
pub fn latest_run(
    context: RunContext<'_>,
    directory: &Path,
    named: Option<String>,
) -> Result<String> {
    find_run(context, directory, named, true)
}

fn find_run(
    context: RunContext<'_>,
    directory: &Path,
    named: Option<String>,
    reading: bool,
) -> Result<String> {
    match named {
        Some(run) => Ok(run),
        None => super::context::resolve(context, directory, reading),
    }
}

/// Send one transition at the run's current revision.
pub(super) fn submit_now(context: RunContext<'_>, run_id: &str, input: Input) -> Result<Response> {
    // `--if-revision` names the revision the caller saw; a different one
    // writes nothing and answers `stale` (ADR 0097).
    let revision = match context.if_revision {
        Some(revision) => revision.to_owned(),
        None => {
            let records = context.store.read()?;
            let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
            run.revision.to_string()
        }
    };
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id.to_owned()),
        request_id: context.ids.new_id(),
        expected_revision: Some(revision),
        input,
    };
    dispatch(context, request, None, false)
}

/// Open a run on the committed policy of `repository`.
pub fn start_run(
    context: RunContext<'_>,
    repository: &Path,
    scope: Vec<String>,
    instruction_files: Vec<String>,
    kind: Option<crate::kinds::WorkKind>,
    description: Option<String>,
    playbooks: Vec<crate::playbook::Record>,
) -> Result<Response> {
    if context.store.exists()
        && let Ok(open) = current_run(context, repository, None)
    {
        return Ok(refuse(
            Disposition::Conflict,
            format!("run {open} is already open for this checkout and branch"),
        ));
    }
    let base = starting_point(context, repository)?;
    let request = Request::Submit {
        schema_version: 1,
        run_id: None,
        request_id: context.ids.new_id(),
        expected_revision: None,
        input: Input::Open {
            repository: repository.to_owned(),
            baseline: base.clone(),
            policy_ref: base,
            scope,
            instruction_files,
            budgets: Vec::new(),
            deadlines: Vec::new(),
            existing_work: None,
            work_kind: kind,
            description,
            playbooks,
        },
    };
    dispatch(context, request, None, false)
}

/// Admit one slice of parallel work.
#[allow(clippy::too_many_arguments)]
pub fn assign(
    context: RunContext<'_>,
    run_id: &str,
    target: String,
    work_branch: String,
    writes: Vec<String>,
    reads: Vec<String>,
    prerequisites: Vec<String>,
    arm: Option<ArmRef>,
) -> Result<Response> {
    submit_now(
        context,
        run_id,
        Input::Assign {
            target_ref: full_ref(target),
            writes,
            reads,
            resources: Vec::new(),
            prerequisites,
            work_branch: Some(work_branch),
            arm,
        },
    )
}

pub fn retire_assignment(
    context: RunContext<'_>,
    run_id: &str,
    assignment_id: String,
    reason: String,
) -> Result<Response> {
    submit_now(
        context,
        run_id,
        Input::RetireAssignment {
            assignment_id,
            reason,
        },
    )
}

/// Open competing arms of one task as an experiment (ADR 0073).
pub fn open_arena(
    context: RunContext<'_>,
    run_id: &str,
    spec: experiments::ArenaSpec,
) -> Result<Response> {
    submit_now(
        context,
        run_id,
        Input::OpenArena {
            spec: Box::new(spec),
        },
    )
}

/// Add a judgment criterion to an arena before any arm reports.
pub fn add_arena_criterion(
    context: RunContext<'_>,
    run_id: &str,
    experiment_id: String,
    id: String,
    statement: String,
) -> Result<Response> {
    submit_now(
        context,
        run_id,
        Input::AddArenaCriterion {
            experiment_id,
            criterion: experiments::JudgmentCriterion { id, statement },
        },
    )
}

/// An arm is done: record what its tree at `commit` shows.
pub fn report_arena_arm(
    context: RunContext<'_>,
    run_id: &str,
    experiment_id: String,
    arm: String,
    commit: String,
) -> Result<Response> {
    submit_now(
        context,
        run_id,
        Input::ReportArenaArm {
            experiment_id,
            arm,
            commit,
        },
    )
}

/// Record an independent judge's scores.
pub fn judge_arena(
    context: RunContext<'_>,
    run_id: &str,
    experiment_id: String,
    submission: experiments::JudgeSubmission,
) -> Result<Response> {
    submit_now(
        context,
        run_id,
        Input::RecordArenaJudgment {
            experiment_id,
            judge: submission.judge,
            scores: submission.scores,
        },
    )
}

/// Record a judo arena's pairwise judgment, with the judge's standing in the
/// project (ADR 0082).
pub fn judge_pairwise(
    context: RunContext<'_>,
    run_id: &str,
    experiment_id: String,
    returned: experiments::PairwiseReturn,
    standing: crate::taste::Standing,
) -> Result<Response> {
    submit_now(
        context,
        run_id,
        Input::RecordArenaPairwise {
            experiment_id,
            returned,
            standing,
        },
    )
}

/// What a judo arena's pairwise judge reads, in both orders.
pub fn judo_packet(
    context: RunContext<'_>,
    run_id: &str,
    experiment_id: &str,
    standard: &crate::taste::Standard,
    corpus: &crate::taste::Corpus,
) -> Result<experiments::JudoPackets> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    experiments::judo_packets(context, &run, experiment_id, standard, corpus)
}

/// What a decided judo arena's corpus entry is made from.
pub fn judo_outcome(
    context: RunContext<'_>,
    run_id: &str,
    experiment_id: &str,
) -> Result<Option<experiments::JudoFacts>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    experiments::judo_facts(context, &run, experiment_id)
}

/// The locator of one of a run's rulings, from the instant `continue` shows
/// for it. Only a ruling the run quoted verbatim has one: the words are
/// never given again, they are read where the run keeps them.
pub fn ruling_locator(context: RunContext<'_>, run_id: &str, at: &str) -> Result<String> {
    let records = context.store.read()?;
    let held = super::rulings::quoted(records.as_ref(), run_id)?;
    if held
        .iter()
        .any(|ruling| super::rulings::instant(ruling.at_ms) == at)
    {
        return Ok(format!("{run_id}@{at}"));
    }
    let known: Vec<String> = held
        .iter()
        .map(|ruling| super::rulings::instant(ruling.at_ms))
        .collect();
    Err(format!(
        "the run holds no ruling at {at}; name the instant of one the user made{}",
        if known.is_empty() {
            ", and none is quoted yet (`log --kind ruling --quote-last-user-turn`)".to_owned()
        } else {
            format!(": {}", known.join(", "))
        }
    )
    .into())
}

/// Choose the arm that becomes the base.
pub fn decide_arena(
    context: RunContext<'_>,
    run_id: &str,
    experiment_id: String,
    arm: String,
    reason: Option<String>,
) -> Result<Response> {
    submit_now(
        context,
        run_id,
        Input::DecideArena {
            experiment_id,
            arm,
            reason,
        },
    )
}

/// A branch name as the ref it names.
fn full_ref(name: String) -> String {
    if name.starts_with("refs/") {
        name
    } else {
        format!("refs/heads/{name}")
    }
}

/// The tree a run's changes are measured from.
pub fn run_baseline(context: RunContext<'_>, run_id: &str) -> Result<String> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    Ok(run.baseline)
}

/// What `rehome_base` says when it moved the base.
#[derive(Serialize)]
pub struct BaseRehomed {
    pub from: String,
    pub to: String,
    pub message: String,
}

/// The definition of the environment `tree` defines: what an attempt records.
fn definition_of(repository: &dyn RepositoryView, policy_tree: &str, tree: &str) -> Option<String> {
    crate::environment::environment(repository, policy_tree, tree)
        .ok()
        .flatten()
        .map(|defined| defined.definition)
}

/// Make the run's base be measured in the home environment the candidate is:
/// `rehomed` is the base's project composed with the home as it stands now.
/// When its environment differs from the one the base carries, the base
/// becomes it, so the receipts measured in the old one stop counting and
/// the next check of the base runs again; a base and a candidate are never
/// compared across environments. Returns what moved, once.
pub fn rehome_base(
    context: RunContext<'_>,
    run_id: &str,
    rehomed: &str,
) -> Result<Option<BaseRehomed>> {
    let (repository, run) = {
        let records = context.store.read()?;
        let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
        (repository_for_run(context.repositories, &run)?, run)
    };
    if run.cancelled.is_some() || rehomed == run.baseline {
        return Ok(None);
    }
    let was = definition_of(repository.as_ref(), &run.policy_tree, &run.baseline);
    let now = definition_of(repository.as_ref(), &run.policy_tree, rehomed);
    if was == now || !repository.same_project(&run.baseline, rehomed)? {
        return Ok(None);
    }
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("run disappeared")?;
    let from = std::mem::replace(&mut run.baseline, rehomed.to_owned());
    record_run(tx.as_ref(), context.clock, &mut run, "base_rehomed")?;
    tx.commit()?;
    Ok(Some(BaseRehomed {
        message: format!(
            "the home's environment changed ({} to {}), so Haydn measures the run's base again in it: its receipts from the old one no longer count for comparisons",
            was.as_deref().map_or("none", short_digest),
            now.as_deref().map_or("none", short_digest),
        ),
        from,
        to: rehomed.to_owned(),
    }))
}

fn short_digest(digest: &str) -> &str {
    let digest = digest.strip_prefix("sha256:").unwrap_or(digest);
    &digest[..digest.len().min(12)]
}

/// The checkout of `run`'s repository that holds `directory`, whose working
/// copy a check there is about; the run's own checkout otherwise.
pub fn working_checkout(
    context: RunContext<'_>,
    run_id: &str,
    directory: &Path,
) -> Result<PathBuf> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let here = context
        .repositories
        .open(directory)
        .and_then(|repository| repository.checkout())
        .ok()
        .flatten();
    Ok(match (here, &run.checkout) {
        (Some(here), Some(bound)) if here.common_dir == bound.common_dir => here.path,
        _ => run.repository,
    })
}

/// The ref a new run starts from: the delivery target when the checkout is
/// already ahead of it, as on a branch with an open change, so the whole
/// change is measured and the target's policy governs it. `HEAD` otherwise.
fn starting_point(context: RunContext<'_>, directory: &Path) -> Result<String> {
    let head = "HEAD".to_owned();
    let repository = context.repositories.open(directory)?;
    let Ok(tree) = repository.tree(&head) else {
        return Ok(head);
    };
    let delivery = |tree: &str| {
        crate::repository::policy_on_tree(repository.as_ref(), tree, &[], &[])
            .ok()
            .and_then(|policy| policy.delivery)
    };
    let Some(policy) = delivery(&tree) else {
        return Ok(head);
    };
    let target = policy.target_ref;
    Ok(match repository.tree(&target) {
        Ok(there) if there != tree && delivery(&there).is_some() => target,
        _ => head,
    })
}

pub fn add_criterion(
    context: RunContext<'_>,
    run_id: &str,
    criterion_id: String,
    statement: String,
    proof: Proof,
    existing_behavior: bool,
    ruling: bool,
) -> Result<Response> {
    submit_now(
        context,
        run_id,
        Input::AddCriterion {
            criterion_id,
            statement,
            proof,
            existing_behavior,
            ruling,
        },
    )
}

/// Bind a counterexample criterion to the verifier that reproduces it on
/// the real code (ADR 0087).
pub fn bind_criterion(
    context: RunContext<'_>,
    run_id: &str,
    criterion_id: String,
    verifier: String,
) -> Result<Response> {
    submit_now(
        context,
        run_id,
        Input::BindCriterion {
            criterion_id,
            verifier,
        },
    )
}

/// Reserve `check` on `subject`, reusing an unsettled attempt for the same
/// check and tree, and retiring an unlaunched one for anything else.
pub fn reserve_check(
    context: RunContext<'_>,
    run_id: &str,
    check: CheckChoice,
    subject: &str,
    probe: bool,
) -> Result<Response> {
    let (subject, latest) = {
        let records = context.store.read()?;
        let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
        if matches!(
            Ownership::from_records(&records.transfers(run_id)?),
            Ownership::Transferred { .. }
        ) {
            return Ok(reject("another store owns the run"));
        }
        let subject = repository_for_run(context.repositories, &run)?.tree(subject)?;
        let latest = run
            .attempts
            .last()
            .filter(|attempt| !attempt.disposition.settled())
            .map(|attempt| {
                let same = attempt.subject == subject
                    && match &check {
                        CheckChoice::Declared(verifier) => {
                            attempt.binding.id == *verifier
                                && attempt.selection.is_empty()
                                && attempt.input.is_none()
                        }
                        CheckChoice::Selected { verifier, cases } => {
                            attempt.binding.id == *verifier
                                && attempt.selection == *cases
                                && attempt.input.is_none()
                        }
                        CheckChoice::Replay { verifier, input } => {
                            attempt.binding.id == *verifier && attempt.input.as_ref() == Some(input)
                        }
                        CheckChoice::Documented { argv, .. } => attempt.binding.argv == *argv,
                    };
                let idle = matches!(
                    attempt.disposition,
                    AttemptState::Reserved | AttemptState::Approved
                );
                (attempt.id.clone(), same, idle, run.revision.to_string())
            });
        (subject, latest)
    };
    if let Some((attempt_id, same, idle, revision)) = latest {
        if same {
            return Ok(Disposition::Reserved(AttemptDecision {
                run_id: run_id.to_owned(),
                attempt_id,
                decided_revision: revision,
            })
            .into());
        }
        if !idle {
            return Ok(refuse(
                Disposition::Pending,
                "another attempt is still running; run `continue` until it settles",
            ));
        }
        cancel(
            context,
            run_id.to_owned(),
            attempt_id,
            context.ids.new_id(),
            None,
        )?;
    }
    let input = match check {
        CheckChoice::Declared(verifier) => Input::Reserve {
            verifier,
            subject,
            input: None,
            probe,
            selection: Vec::new(),
        },
        CheckChoice::Selected { verifier, cases } => Input::Reserve {
            verifier,
            subject,
            input: None,
            probe,
            selection: cases,
        },
        CheckChoice::Replay { verifier, input } => Input::Reserve {
            verifier,
            subject,
            input: Some(input),
            probe,
            selection: Vec::new(),
        },
        CheckChoice::Documented {
            verifier,
            argv,
            source,
            network,
        } => Input::Propose {
            binding: Binding {
                id: verifier,
                stage: "verify".to_owned(),
                path_prefixes: Vec::new(),
                argv,
                criterion: source.clone(),
                case_report: None,
                report: None,
                lever: None,
                regeneration: None,
                fresh_execution: false,
                resources: network.then(|| crate::isolation::Resources {
                    network: Some(true),
                    ..Default::default()
                }),
            },
            source,
            subject,
            probe,
        },
    };
    submit_now(context, run_id, input)
}

/// How much of each output stream a short report keeps, from its end.
const TAIL: usize = 3_000;

/// What the latest attempt observed, trimmed to what decides the next step,
/// with the run's criteria. `request show` and `status` hold the rest.
pub fn latest_observation(context: RunContext<'_>, run_id: &str) -> Result<serde_json::Value> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let Some(attempt) = run.attempts.last() else {
        return Ok(serde_json::Value::Null);
    };
    let mut receipt = attempt.receipt.clone();
    if let Some(receipt) = &mut receipt {
        receipt.redact();
    }
    let exit = receipt.as_ref().and_then(|receipt| receipt.exit());
    let tail = |output: &crate::output::ReceiptOutput| {
        let text = output.text.as_str();
        let mut start = text.len().saturating_sub(TAIL);
        while !text.is_char_boundary(start) {
            start += 1;
        }
        text[start..].to_owned()
    };
    Ok(serde_json::json!({
        "check": attempt.binding.id,
        "attempt_id": attempt.id,
        "subject": attempt.subject,
        "state": attempt.disposition,
        "isolation": attempt.isolation(),
        "outcome": receipt.as_ref().map(|receipt| &receipt.outcome),
        "exit_code": exit.map(|exit| exit.exit_code),
        "stdout_tail": exit.and_then(|exit| exit.stdout.as_ref()).map(tail),
        "stderr_tail": exit.and_then(|exit| exit.stderr.as_ref()).map(tail),
        "criteria": super::criteria::states(&run),
    }))
}

/// A report section after a blank line, when it has any text.
/// The target the run records (`haydn log --tag target`), the newest entry.
fn recorded_target(records: &dyn Records, run: &str) -> Option<String> {
    use crate::detect::{EntryKind, Observation};
    records
        .run_events(run)
        .ok()?
        .into_iter()
        .filter(|record| record.run_id.as_deref() == Some(run))
        .filter_map(|record| match record.event.observation {
            Observation::Journal {
                entry,
                text,
                tag: Some(tag),
                ..
            } if entry != EntryKind::Ruling && tag == "target" => Some(text),
            _ => None,
        })
        .next_back()
}

fn push_section(out: &mut String, section: &str) {
    if !section.is_empty() {
        out.push('\n');
        out.push_str(section);
    }
}

/// What `check` shows of the latest attempt's output instead of all of it
/// (ADR 0081): the last lines of each stream, and the lines that mark a
/// failure in the format the verifier declares, so the output that matters
/// is never lost to a long run's scroll. The receipt keeps everything.
pub fn attempt_excerpt(
    context: RunContext<'_>,
    run_id: &str,
    tail_lines: usize,
    bars: &crate::reports::Bars,
) -> Result<Option<serde_json::Value>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let Some(attempt) = run.attempts.last() else {
        return Ok(None);
    };
    let Some(mut receipt) = attempt.receipt.clone() else {
        return Ok(None);
    };
    receipt.redact();
    let Some(exit) = receipt.exit() else {
        return Ok(None);
    };
    let tail = |output: &Option<crate::output::ReceiptOutput>| {
        output
            .as_ref()
            .map(|output| crate::concise::tail_lines(&output.text, tail_lines))
    };
    let mut failures = Vec::new();
    if let (Some(binding), Some(stdout)) = (&attempt.binding.report, &exit.stdout) {
        failures.extend(crate::reports::failure_lines(
            binding.format,
            &stdout.text,
            bars,
        ));
    }
    if let Some(report) = &exit.case_report {
        failures.extend(
            report
                .cases
                .iter()
                .filter(|case| case.disposition == crate::cases::CaseState::Failed)
                .map(|case| format!("case {} failed", case.name)),
        );
    }
    const LISTED: usize = 20;
    let more = failures.len().saturating_sub(LISTED);
    failures.truncate(LISTED);
    if more > 0 {
        failures.push(format!("… {more} more in the receipt"));
    }
    Ok(Some(serde_json::json!({
        "tail": {"stdout": tail(&exit.stdout), "stderr": tail(&exit.stderr)},
        "failures": failures,
    })))
}

/// Each acceptance criterion and whether a receipt on the candidate shows it
/// met; one without a receipt reads as unverified, with or without a check.
fn criteria_section(out: &mut String, records: &dyn Records, run: &Run) -> Result<()> {
    use std::fmt::Write as _;
    let criteria = super::criteria::states(run);
    let rulings = super::rulings::quoted(records, &run.id)?;
    if criteria.is_empty() {
        return Ok(());
    }
    writeln!(out, "\n## Acceptance criteria\n")?;
    for criterion in criteria {
        let value = serde_json::to_value(&criterion)?;
        let state = value["state"].as_str().unwrap_or_default();
        let mark = if state == "met" { "x" } else { " " };
        let reason = if state == "met" || state == "dropped" {
            if state == "dropped" {
                " (dropped)".to_owned()
            } else {
                String::new()
            }
        } else {
            format!(" — {}", state.replace('_', " "))
        };
        writeln!(
            out,
            "- [{mark}] {}: {}{reason}",
            value["id"].as_str().unwrap_or_default(),
            value["statement"].as_str().unwrap_or_default()
        )?;
        // The user's own words that approved the rule, never restated.
        if let Some(at) = value["ruling"].as_str()
            && let Some(ruling) = rulings
                .iter()
                .find(|ruling| super::rulings::instant(ruling.at_ms) == at)
        {
            writeln!(out, "  Approved by the user ({at}):")?;
            for line in ruling.text.lines() {
                writeln!(out, "  > {line}")?;
            }
        }
    }
    Ok(())
}

/// What the run shows about its latest candidate, for people: what was
/// verified, how, and what is still open. Every line comes from records.
pub fn report(context: RunContext<'_>, run_id: &str) -> Result<String> {
    use std::fmt::Write as _;
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let mut out = String::new();
    if let Some(kind) = run.kind {
        match &run.description {
            Some(description) => writeln!(out, "Kind: {} ({description})\n", kind.as_str())?,
            None => writeln!(out, "Kind: {}\n", kind.as_str())?,
        }
    }
    out.push_str(&super::playbook::report_text(&run));
    let now = context.clock.now_ms();
    run.as_of_ms.set(Some(now));
    out.push_str(&super::observe::researched_text(
        records.as_ref(),
        &run,
        context.repositories.open(&run.repository).ok().as_deref(),
    )?);
    let Some(subject) = super::unmet::latest_subject(&run).map(str::to_owned) else {
        // Interrogation reruns are probes: they leave no candidate, but they have a story.
        out.push_str("Nothing was checked in this run yet.\n");
        push_section(
            &mut out,
            &super::report_gate::past_fixes_text(
                &run,
                recorded_target(records.as_ref(), &run.id).as_deref(),
            ),
        );
        criteria_section(&mut out, records.as_ref(), &run)?;
        if let Some(text) = super::evaluation::independence_text(&run, None) {
            writeln!(out, "\n## Independent review\n\n{text}")?;
        }
        out.push_str(&super::interrogation::report_text(&run));
        push_section(&mut out, &super::rules::report_text(&run, now));
        out.push_str(&super::observe::journal(
            records.as_ref(),
            &run.id,
            context.repositories.open(&run.repository).ok().as_deref(),
        )?);
        out.push_str(&super::resume::sections(
            records.as_ref(),
            &run,
            None,
            None,
        )?);
        return Ok(out);
    };
    let short = |tree: &str| tree.chars().take(12).collect::<String>();
    out.push_str(&super::signals::section(
        records.as_ref(),
        context.repositories,
        &run,
        &subject,
    ));
    out.push_str(&super::report_gate::improved_text(&run, &subject));
    let levers = super::lever_gate::report_text(&run, &subject);
    if !levers.is_empty() {
        writeln!(out, "## {}", levers.trim_end())?;
        out.push('\n');
    }
    if let Ok(view) = super::repository_for_run(context.repositories, &run)
        && let Ok(text) = crate::gate_integrity::report_text(
            view.as_ref(),
            &run.baseline,
            &subject,
            &super::honest_gate::case_effects(&run, &subject),
        )
    {
        out.push_str(&text);
    }
    if let Ok(view) = repository_for_run(context.repositories, &run) {
        out.push_str(&super::quality::report_text(
            records.as_ref(),
            view.as_ref(),
            &run,
            &subject,
        ));
    }
    push_section(
        &mut out,
        &super::report_gate::past_fixes_text(
            &run,
            recorded_target(records.as_ref(), &run.id).as_deref(),
        ),
    );
    writeln!(out, "## Verification\n")?;
    writeln!(out, "Candidate tree `{}`.\n", short(&subject))?;
    // The latest result of each check on this tree.
    let mut seen = Vec::new();
    let mut lines = Vec::new();
    for attempt in run.attempts.iter().rev() {
        if attempt.subject != subject || attempt.input.is_some() || seen.contains(&&attempt.binding)
        {
            continue;
        }
        let Some(receipt) = &attempt.receipt else {
            continue;
        };
        seen.push(&attempt.binding);
        let outcome = serde_json::to_value(receipt.outcome)?;
        let isolation = attempt
            .isolation()
            .map(|isolation| serde_json::to_value(isolation).map(|value| value.to_string()))
            .transpose()?
            .unwrap_or_default();
        let exit = receipt
            .exit()
            .map(|exit| format!(", exit {}", exit.exit_code))
            .unwrap_or_default();
        lines.push(format!(
            "- `{}`: {}{exit}, {} (`{}`)",
            attempt.binding.argv.join(" "),
            outcome.as_str().unwrap_or("unknown").replace('_', " "),
            isolation.trim_matches('"'),
            attempt.binding.id,
        ));
    }
    lines.reverse();
    if lines.is_empty() {
        writeln!(out, "No check finished on this tree.")?;
    }
    for line in lines {
        writeln!(out, "{line}")?;
    }
    criteria_section(&mut out, records.as_ref(), &run)?;
    push_section(&mut out, &super::rules::report_text(&run, now));
    let open: Vec<String> = super::unmet::unmet(&run)
        .into_iter()
        .filter(|unmet| unmet.gate != crate::gates::GateClass::Criteria)
        .map(|unmet| {
            format!(
                "- {}: {} ({})",
                unmet.requirement,
                unmet.reason.replace('_', " "),
                if unmet.agent {
                    "the agent can settle it"
                } else {
                    "needs a person"
                }
            )
        })
        .collect();
    let findings = super::findings::open_findings(&run);
    if !open.is_empty() || !findings.is_empty() {
        writeln!(out, "\n## Still open\n")?;
        for line in open {
            writeln!(out, "{line}")?;
        }
        for (found, unresolved) in findings {
            writeln!(
                out,
                "- finding {} in `{}`: {}{}",
                found.id,
                found.finding.path(),
                found.finding.title(),
                if unresolved { " (unresolved)" } else { "" }
            )?;
        }
    }
    if let Some(text) = super::evaluation::independence_text(&run, Some(&subject)) {
        writeln!(out, "\n## Independent review\n\n{text}")?;
    }
    out.push_str(&super::interrogation::report_text(&run));
    out.push_str(&super::babysit_run::report_text(&run));
    let repository = repository_for_run(context.repositories, &run).ok();
    out.push_str(&super::observe::journal(
        records.as_ref(),
        &run.id,
        repository.as_deref(),
    )?);
    out.push_str(&super::resume::sections(
        records.as_ref(),
        &run,
        repository.as_deref(),
        Some(&subject),
    )?);
    out.push_str(&super::agent_text::report_text(
        records.as_ref(),
        context.repositories,
        &run,
        &subject,
    )?);
    if super::unmet::delivered(&run) {
        writeln!(out, "\nDelivery of this tree is recorded.")?;
    }
    Ok(out)
}

/// The files an attempt printed between evidence markers, with its subject.
pub fn printed_evidence(
    context: RunContext<'_>,
    run_id: &str,
    attempt_id: Option<&str>,
) -> Result<(String, String, Vec<crate::evidence::Printed>)> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let attempt = match attempt_id {
        Some(id) => run.attempts.iter().find(|attempt| attempt.id == id),
        None => run
            .attempts
            .iter()
            .rev()
            .find(|attempt| attempt.receipt.is_some()),
    }
    .ok_or("no such attempt with a receipt")?;
    let mut receipt = attempt
        .receipt
        .clone()
        .ok_or("the attempt has no receipt yet")?;
    receipt.redact();
    let exit = receipt.exit().ok_or("the attempt produced no output")?;
    let mut text = String::new();
    for output in [&exit.stdout, &exit.stderr].into_iter().flatten() {
        text.push_str(&output.text);
        text.push('\n');
    }
    Ok((
        attempt.id.clone(),
        attempt.subject.clone(),
        crate::evidence::printed(&text),
    ))
}

/// Trees a run of this store verified: a passing check, not a probe, on it.
pub fn verified_trees(context: RunContext<'_>) -> Result<std::collections::BTreeSet<String>> {
    let mut trees = std::collections::BTreeSet::new();
    if !context.store.exists() {
        return Ok(trees);
    }
    let records = context.store.read()?;
    for run in hook::eligible_runs(records.as_ref())? {
        for attempt in &run.attempts {
            let passed = attempt
                .receipt
                .as_ref()
                .is_some_and(|receipt| receipt.outcome == Outcome::CommandSucceeded);
            if passed && !attempt.probe {
                trees.insert(attempt.subject.clone());
            }
        }
    }
    Ok(trees)
}
