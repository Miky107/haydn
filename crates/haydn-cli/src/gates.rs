//! `haydn gates`: gate integrity (ADR 0093). The agent proposes a project's
//! gate classes, rules and key directions; the user confirms them; and a
//! change that relaxes or bypasses a gate waits for the user's approval.

use std::path::PathBuf;

use clap::{Args, Subcommand};
use haydn_adapters_system::gates as home;
use haydn_core::Result;
use haydn_core::coordinator;
use haydn_core::gate_integrity::{self as gate, Approvals, Direction, Effect, Proposal, Rule};
use haydn_core::repository::RepositoryView;
use serde::Serialize;

use super::{authorized, clock, emit, repositories, run_context, run_store};

const COMMITS: usize = 50;

#[derive(Subcommand)]
pub enum Action {
    /// Propose a gate class (`--class C --glob G`), a skip or suppression rule
    /// (`--rule ID --pattern RE --reason R --seed LINE`) or a key direction
    /// (`--direction NAME=up|down|truthy`) for the user to confirm.
    Propose(Propose),
    /// List the gate changes of a run or of the work since the default branch,
    /// how much of it was inspected, and which changes the user approved.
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
    /// Ask the user to approve the gate changes that have no approval: all of
    /// them, or the ones named with `--effect`.
    Approve {
        #[command(flatten)]
        range: Range,
        /// An effect id from `gates inventory`, or a prefix of at least eight
        /// characters; repeat for several.
        #[arg(long)]
        effect: Vec<String>,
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
    /// The id of a rule over added lines.
    #[arg(long, requires_all = ["pattern", "reason", "seed"])]
    rule: Option<String>,
    /// The regular expression the rule matches against an added line.
    #[arg(long)]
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
            let store = run_store(store)?;
            let view = repositories(Some(&store))?.open(&repo)?;
            let (policy, _) = gate::home(view.as_ref())?;
            let counted = gate::calibrate(view.as_ref(), &policy, commits)?;
            emit(&Calibrated {
                classes_declared: policy.declared(),
                note: (!policy.declared()).then_some(gate::NOT_DECLARED),
                calibration: counted,
            })
        }
        Action::Approve { range, effect } => approve(&range, &effect),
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
    view: Box<dyn RepositoryView>,
    base: String,
    candidate: String,
    approvals: Approvals,
    inventory: gate::Inventory,
}

fn measure(range: &Range) -> Result<Measured> {
    let store = run_store(range.store.clone())?;
    let view = repositories(Some(&store))?.open(&range.repo)?;
    let base = match (&range.run, &range.base) {
        (Some(run), _) => coordinator::run_baseline(run_context(&store)?, run)?,
        (None, Some(base)) => view.tree(base)?,
        (None, None) => {
            let default = view
                .checkout()?
                .and_then(|checkout| checkout.default_branch)
                .unwrap_or_else(|| "main".to_owned());
            view.tree(&default)?
        }
    };
    let candidate = match &range.candidate {
        Some(reference) => view.tree(reference)?,
        None => haydn_adapters_git::snapshot_working_tree(&range.repo)?,
    };
    let (policy, approvals) = gate::home(view.as_ref())?;
    let mut inventory = gate::measure(view.as_ref(), &policy, &base, &candidate)?;
    inventory
        .effects
        .extend(gate::case_effects(&base, &candidate));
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

fn approve(range: &Range, named: &[String]) -> Result<()> {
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
                    return Err(format!("no unapproved gate change has the id {name}").into());
                }
                _ => return Err(format!("{name} names more than one gate change").into()),
            }
        }
        open = chosen;
    }
    if open.is_empty() {
        return emit(&serde_json::json!({
            "approved": [],
            "message": "no gate change needs an approval",
            "coverage": found.inventory.summary,
        }));
    }
    let text = gate::presentation(&open);
    let store = run_store(range.store.clone())?;
    let confirmed = authorized(&store, clock()?, range.run.as_deref(), |operator| {
        operator.confirm(&text, "approve")
    })?;
    if !confirmed {
        return emit(&serde_json::json!({ "approved": [], "refused": true }));
    }
    let mut approvals = found.approvals.clone();
    let covered: Vec<Effect> = open.iter().map(|effect| (*effect).clone()).collect();
    approvals.approve(&covered, clock()?.now_ms());
    let file = file(found.view.as_ref(), range.store.as_deref(), home::APPROVALS)?;
    home::write(&file, &approvals.to_text()?)?;
    emit(&serde_json::json!({
        "approved": covered.iter().map(|effect| serde_json::json!({
            "id": effect.id(), "class": effect.class, "change": effect.describe(),
        })).collect::<Vec<_>>(),
        "coverage": found.inventory.summary,
    }))
}

fn propose(arguments: Propose) -> Result<()> {
    let store = run_store(arguments.store.clone())?;
    let view = repositories(Some(&store))?.open(&arguments.repo)?;
    let (current, _) = gate::home(view.as_ref())?;
    let proposal = match (&arguments.rule, &arguments.direction, &arguments.class) {
        (Some(id), None, _) => Proposal::Rule {
            rule: Rule {
                id: id.clone(),
                pattern: arguments.pattern.clone().unwrap_or_default(),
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
        _ => return Err("propose one thing: --class with --glob, --rule, or --direction".into()),
    };
    let (next, text) = gate::propose(view.as_ref(), &current, &proposal, arguments.commits)?;
    let confirmed = authorized(&store, clock()?, arguments.run.as_deref(), |operator| {
        operator.confirm(&text, "adopt")
    })?;
    if !confirmed {
        return emit(&serde_json::json!({ "adopted": false, "proposal": text }));
    }
    let file = file(view.as_ref(), arguments.store.as_deref(), home::POLICY)?;
    home::write(&file, &next.to_text()?)?;
    emit(&serde_json::json!({ "adopted": true, "proposal": text }))
}

/// One of the repository's gate files in Haydn's home.
fn file(view: &dyn RepositoryView, store: Option<&std::path::Path>, name: &str) -> Result<PathBuf> {
    let checkout = view
        .checkout()?
        .ok_or("this repository has no checkout to keep gate files for")?;
    let store = run_store(store.map(std::path::Path::to_path_buf))?;
    Ok(home::directory(&home_root(&store), &checkout.common_dir).join(name))
}

/// The directory under which every repository's gate files live.
pub fn home_root(store: &haydn_adapters_sqlite::SqliteRunStore) -> PathBuf {
    store.path().with_file_name("gates")
}
