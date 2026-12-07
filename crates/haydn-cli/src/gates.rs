//! `haydn gates`: gate integrity (ADR 0093). The agent proposes a project's
//! gate classes, rules and key directions, and a change that relaxes or
//! bypasses a gate is recorded with its reason and named as weakened in
//! `status` and `deliver` (ADR 0106).

use std::path::PathBuf;

use clap::{Args, Subcommand};
use haydn_adapters_git::{self as git, gates as files};
use haydn_core::Result;
use haydn_core::coordinator;
use haydn_core::gate_integrity::{self as gate, Approvals, Direction, Effect, Proposal, Rule};
use haydn_core::repository::RepositoryView;
use haydn_core::weakening::{self, Change as Loosened};
use serde::Serialize;

use super::{clock, emit, run_context, run_store};

const COMMITS: usize = 50;

#[derive(Subcommand)]
pub enum Action {
    /// Propose a gate class (`--class C --glob G`), a skip or suppression rule
    /// (`--pattern RE --reason R --seed LINE`) or a key direction
    /// (`--direction NAME=up|down|truthy`) and record it.
    Propose(Propose),
    /// List the gate changes of a run or of the work since the default branch,
    /// how much of it was inspected, and which changes are recorded.
    Inventory(Range),
    /// Count what each rule would have flagged over the last commits.
    Calibrate {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long, default_value_t = COMMITS)]
        commits: usize,
    },
    /// Record the gate changes that are not recorded yet, with the reason:
    /// all of them, or the ones named with `--effect`. With `--run`, the run
    /// names each as weakened.
    Approve {
        #[command(flatten)]
        range: Range,
        /// An effect id from `gates inventory`, or a prefix of at least eight
        /// characters; repeat for several.
        #[arg(long)]
        effect: Vec<String>,
        /// Why the change is right; the report quotes it.
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Args)]
pub struct Propose {
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    #[arg(long)]
    store: Option<PathBuf>,
    #[arg(long)]
    run: Option<String>,
    /// A gate class: tests, ci, lint-config, snapshots or gate-config. With
    /// `--rule`, the class the rule applies to.
    #[arg(long)]
    class: Option<String>,
    /// A path glob of the class; repeat for several.
    #[arg(long)]
    glob: Vec<String>,
    /// A rule over added lines: the regular expression it matches against an
    /// added line of a gate class. With `--reason` and `--seed`.
    #[arg(long, requires_all = ["reason", "seed"])]
    pattern: Option<String>,
    /// Why a match matters.
    #[arg(long)]
    reason: Option<String>,
    /// A line the rule must flag when a patch adds it: the rule's qualification.
    #[arg(long)]
    seed: Option<String>,
    /// A key name and which way changing it relaxes a gate.
    #[arg(long)]
    direction: Option<String>,
    /// Commits to calibrate a rule over.
    #[arg(long, default_value_t = COMMITS)]
    commits: usize,
}

#[derive(Args)]
pub struct Range {
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    #[arg(long)]
    store: Option<PathBuf>,
    /// Measure from this run's baseline.
    #[arg(long, conflicts_with = "base")]
    run: Option<String>,
    /// Measure from this reference; the default branch when neither is given.
    #[arg(long)]
    base: Option<String>,
    /// Measure this reference; the working copy when absent.
    #[arg(long)]
    candidate: Option<String>,
}

pub fn run(action: Action) -> Result<()> {
    match action {
        Action::Propose(arguments) => propose(arguments),
        Action::Inventory(range) => inventory(&range),
        Action::Calibrate {
            repo,
            store,
            commits,
        } => {
            let view = open(&repo, store)?;
            let (policy, _) = gate::home(&view)?;
            let counted = gate::calibrate(&view, &policy, commits)?;
            emit(&Calibrated {
                classes_declared: policy.declared(),
                note: (!policy.declared()).then_some(gate::NOT_DECLARED),
                calibration: counted,
            })
        }
        Action::Approve {
            range,
            effect,
            reason,
        } => approve(&range, &effect, reason.as_deref().unwrap_or_default()),
    }
}

#[derive(Serialize)]
struct Calibrated {
    classes_declared: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'static str>,
    #[serde(flatten)]
    calibration: gate::Calibration,
}

#[derive(Serialize)]
struct Change<'a> {
    id: String,
    approved: bool,
    #[serde(flatten)]
    effect: &'a Effect,
}

#[derive(Serialize)]
struct Report<'a> {
    base: &'a str,
    candidate: &'a str,
    #[serde(flatten)]
    inventory: &'a gate::Inventory,
    changes: Vec<Change<'a>>,
    /// Whether delivery waits for the user.
    blocks_delivery: bool,
}

/// The trees a command measures, and the repository's gate files.
struct Measured {
    view: git::Repository,
    base: String,
    candidate: String,
    approvals: Approvals,
    inventory: gate::Inventory,
}

fn measure(range: &Range) -> Result<Measured> {
    let store = run_store(range.store.clone())?;
    let view = open(&range.repo, range.store.clone())?;
    let base = match (&range.run, &range.base) {
        (Some(run), _) => coordinator::run_baseline(run_context(&store)?, run)?,
        // The project's own tree, not the snapshot that carries its home: the
        // candidate below is the working copy as it is.
        (None, Some(base)) => raw_tree(&view, base)?,
        (None, None) => {
            let default = view
                .checkout()?
                .and_then(|checkout| checkout.default_branch)
                .unwrap_or_else(|| "main".to_owned());
            raw_tree(&view, &default)?
        }
    };
    let candidate = match &range.candidate {
        Some(reference) => raw_tree(&view, reference)?,
        None => haydn_adapters_git::snapshot_working_tree(&range.repo)?,
    };
    let (policy, approvals) = gate::home(&view)?;
    let mut inventory = gate::measure(&view, &policy, &base, &candidate)?;
    if let Some(run) = &range.run {
        inventory.effects.extend(coordinator::case_gate_effects(
            run_context(&store)?,
            run,
            &candidate,
        )?);
    }
    Ok(Measured {
        view,
        base,
        candidate,
        approvals,
        inventory,
    })
}

fn inventory(range: &Range) -> Result<()> {
    let found = measure(range)?;
    let changes: Vec<Change<'_>> = found
        .inventory
        .effects
        .iter()
        .map(|effect| Change {
            id: effect.id(),
            approved: found.approvals.covers(effect),
            effect,
        })
        .collect();
    let blocks_delivery = changes.iter().any(|change| !change.approved);
    emit(&Report {
        base: &found.base,
        candidate: &found.candidate,
        inventory: &found.inventory,
        changes,
        blocks_delivery,
    })
}

fn approve(range: &Range, named: &[String], reason: &str) -> Result<()> {
    let found = measure(range)?;
    let mut open: Vec<&Effect> = gate::unapproved(&found.approvals, &found.inventory.effects);
    if !named.is_empty() {
        let mut chosen = Vec::new();
        for name in named {
            let mut matches = open
                .iter()
                .filter(|effect| name.len() >= 8 && effect.id().starts_with(name.as_str()));
            match (matches.next(), matches.next()) {
                (Some(effect), None) => chosen.push(*effect),
                (None, _) => {
                    return Err(format!("no unrecorded gate change has the id {name}").into());
                }
                _ => return Err(format!("{name} names more than one gate change").into()),
            }
        }
        open = chosen;
    }
    if open.is_empty() {
        return emit(&serde_json::json!({
            "approved": [],
            "message": "no gate change is left to record",
            "coverage": found.inventory.summary,
        }));
    }
    let mut approvals = found.approvals.clone();
    let covered: Vec<Effect> = open.iter().map(|effect| (*effect).clone()).collect();
    approvals.approve(&covered, clock()?.now_ms(), reason);
    let home = found.view.home()?;
    home.write(files::APPROVALS_FILE, approvals.to_text()?.as_bytes())?;
    home.record(files::APPROVALS_FILE, "feat: record gate changes")?;
    if let Some(run) = &range.run {
        let changes: Vec<Loosened> = covered
            .iter()
            .map(|effect| Loosened::GateChange {
                kind: effect.kind.clone(),
                subject: effect.describe(),
            })
            .collect();
        let store = run_store(range.store.clone())?;
        let context = run_context(&store)?;
        coordinator::record_weakenings(
            context.store,
            context.clock,
            run,
            weakening::weakenings(&changes, reason),
            "gate_changes_recorded",
        )?;
    }
    emit(&serde_json::json!({
        "approved": covered.iter().map(|effect| serde_json::json!({
            "id": effect.id(), "class": effect.class, "change": effect.describe(),
        })).collect::<Vec<_>>(),
        "coverage": found.inventory.summary,
    }))
}

fn propose(arguments: Propose) -> Result<()> {
    let view = open(&arguments.repo, arguments.store.clone())?;
    let (current, _) = gate::home(&view)?;
    let proposal = match (&arguments.pattern, &arguments.direction, &arguments.class) {
        (Some(pattern), None, _) => Proposal::Rule {
            rule: Rule {
                id: String::new(),
                pattern: pattern.clone(),
                reason: arguments.reason.clone().unwrap_or_default(),
                class: arguments.class.clone(),
            },
            seed: arguments.seed.clone().unwrap_or_default(),
        },
        (None, Some(spec), None) => {
            let (name, way) = spec
                .split_once('=')
                .ok_or("--direction takes NAME=up, NAME=down or NAME=truthy")?;
            let direction = match way {
                "up" => Direction::Up,
                "down" => Direction::Down,
                "truthy" => Direction::Truthy,
                _ => return Err("a direction is up, down or truthy".into()),
            };
            Proposal::Direction {
                name: name.to_owned(),
                direction,
            }
        }
        (None, None, Some(class)) => Proposal::Class {
            class: class.clone(),
            globs: arguments.glob.clone(),
        },
        _ => {
            return Err("propose one thing: --class with --glob, --pattern, or --direction".into());
        }
    };
    let adopted = gate::propose(&view, &current, &proposal, arguments.commits)?;
    let text = adopted.text.clone();
    let home = view.home()?;
    match &adopted.rule {
        Some(rule) => {
            let mut table = home
                .read(haydn_core::home::POLICY_FILE)?
                .unwrap_or_default();
            table.push_str(&files::policy_entry(rule));
            home.write(haydn_core::home::POLICY_FILE, table.as_bytes())?;
            home.record(haydn_core::home::POLICY_FILE, "feat: adopt a gate rule")?;
        }
        None => {
            home.write(files::POLICY_FILE, adopted.policy.to_text()?.as_bytes())?;
            home.record(files::POLICY_FILE, "feat: adopt gate classes")?;
        }
    }
    emit(&serde_json::json!({ "adopted": true, "proposal": text }))
}

/// The tree a reference's commit leaves, without the home's files.
fn raw_tree(view: &git::Repository, reference: &str) -> Result<String> {
    view.recent_steps(reference, 1)?
        .into_iter()
        .next()
        .map(|step| step.tree)
        .ok_or_else(|| format!("{reference} names no commit").into())
}

/// The repository at `repo`, with the gate files an older release kept beside
/// the run store carried into its home.
fn open(repo: &std::path::Path, store: Option<PathBuf>) -> Result<git::Repository> {
    let store = run_store(store)?;
    let view = git::Repository::open(repo)?;
    view.carry_over_gates_from(&store.path().with_file_name("gates"))?;
    Ok(view)
}
