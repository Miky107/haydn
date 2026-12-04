use super::assignments::{admitted, retire, submit};
use super::*;
use crate::checkpoint::{Control, Transition};
use crate::coordinator::ports::Refs;

/// Refs in memory. A commit names itself; `ancestors` lists the
/// (ancestor, descendant) pairs; `racer` moves a ref just before a swap.
#[derive(Default)]
struct FakeRefs {
    refs: RefCell<BTreeMap<String, String>>,
    ancestors: RefCell<Vec<(String, String)>>,
    checked_out: RefCell<Vec<String>>,
    racer: RefCell<Option<(String, String)>>,
}

impl FakeRefs {
    fn with_target(commit: &str) -> Self {
        let refs = Self::default();
        refs.set(TARGET, commit);
        refs
    }

    fn set(&self, reference: &str, commit: &str) {
        self.refs
            .borrow_mut()
            .insert(reference.into(), commit.into());
    }

    fn get(&self, reference: &str) -> String {
        self.refs.borrow()[reference].clone()
    }

    fn descends(&self, ancestor: &str, descendant: &str) {
        self.ancestors
            .borrow_mut()
            .push((ancestor.into(), descendant.into()));
    }
}

impl Refs for FakeRefs {
    fn commit(&self, _: &Path, revision: &str) -> Result<Option<String>> {
        if revision.starts_with("refs/") {
            return Ok(self.refs.borrow().get(revision).cloned());
        }
        Ok((revision != "missing").then(|| revision.to_owned()))
    }

    fn is_ancestor(&self, _: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
        Ok(self
            .ancestors
            .borrow()
            .contains(&(ancestor.into(), descendant.into())))
    }

    fn checked_out(&self, _: &Path, reference: &str) -> Result<bool> {
        Ok(self
            .checked_out
            .borrow()
            .iter()
            .any(|held| held == reference))
    }

    fn compare_and_swap(&self, _: &Path, reference: &str, new: &str, old: &str) -> Result<bool> {
        if let Some((reference, commit)) = self.racer.borrow_mut().take() {
            self.set(&reference, &commit);
        }
        let mut refs = self.refs.borrow_mut();
        if refs.get(reference).map(String::as_str) != Some(old) {
            return Ok(false);
        }
        refs.insert(reference.into(), new.into());
        Ok(true)
    }
}

const TARGET: &str = "refs/heads/integration";

/// Trees named after their commits; `changes` maps (base, candidate)
/// trees to the paths between them.
struct Commits {
    shared: Rc<Tree>,
    changes: RefCell<BTreeMap<(String, String), Vec<String>>>,
}

impl Commits {
    fn new(world: &World) -> Rc<Self> {
        Rc::new(Self {
            shared: world.repositories.0.clone(),
            changes: RefCell::default(),
        })
    }

    fn change(&self, base: &str, candidate: &str, paths: &[&str]) {
        self.changes.borrow_mut().insert(
            (format!("tree-{base}"), format!("tree-{candidate}")),
            paths.iter().map(|path| (*path).into()).collect(),
        );
    }
}

struct CommitProvider(Rc<Commits>);

impl RepositoryProvider for CommitProvider {
    fn open(&self, _: &Path) -> Result<Box<dyn RepositoryView>> {
        Ok(Box::new(CommitView(self.0.clone())))
    }
}

struct CommitView(Rc<Commits>);

impl SnapshotReader for CommitView {
    fn text_sources(&self, tree: &str, paths: &[&str]) -> Result<Vec<(String, Option<String>)>> {
        self.0.shared.text_sources(tree, paths)
    }
}

impl RepositoryView for CommitView {
    fn root(&self) -> &Path {
        Path::new(ROOT)
    }
    fn tree(&self, reference: &str) -> Result<String> {
        Ok(format!("tree-{reference}"))
    }
    fn entries(&self, tree: &str) -> Result<Vec<TreeEntry>> {
        self.0.shared.entries(tree)
    }
    fn blob(&self, object: &str, limit: usize) -> Result<Vec<u8>> {
        self.0.shared.blob(object, limit)
    }
    fn check_ref_name(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn changes(&self, base: &str, candidate: &str) -> Result<Vec<Change>> {
        let changes = self.0.changes.borrow();
        let paths = changes
            .get(&(base.to_owned(), candidate.to_owned()))
            .cloned()
            .unwrap_or_default();
        Ok(paths
            .into_iter()
            .map(|path| Change {
                status: "M".into(),
                path,
            })
            .collect())
    }
    fn materialize(&self, tree: &str, target: &Path) -> Result<()> {
        self.0.shared.materialize(tree, target)
    }
}

fn integrate(
    world: &World,
    commits: &Rc<Commits>,
    refs: &FakeRefs,
    run: &str,
    request_id: &str,
    assignment: &str,
    commit: &str,
) -> Response {
    let provider = CommitProvider(commits.clone());
    let context = RunContext {
        repositories: &provider,
        ..world.context()
    };
    super::super::integrate(context, refs, run, assignment, commit, request_id, None).unwrap()
}

fn blocker(response: &Response) -> serde_json::Value {
    let Disposition::IntegrationBlocked(ref refusal) = response.disposition else {
        panic!("{}", shown(response));
    };
    serde_json::to_value(&refusal.blocker).unwrap()
}

#[test]
fn integration_swaps_the_target_from_the_commit_it_checked() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let id = admitted(&world, &run, "a", &["src/parser"]);
    let commits = Commits::new(&world);
    let refs = FakeRefs::with_target("base");
    refs.descends("base", "work");
    commits.change("base", "work", &["src/parser/lexer.rs"]);

    let integrated = integrate(&world, &commits, &refs, &run, "i", &id, "work");
    let Disposition::Integrated(ref integration) = integrated.disposition else {
        panic!("{}", shown(&integrated));
    };
    assert_eq!(integration.previous.as_deref(), Some("base"));
    assert_eq!(refs.get(TARGET), "work");
    assert_eq!(
        shown(&integrate(&world, &commits, &refs, &run, "i", &id, "work")),
        shown(&integrated),
        "the same request replays its result"
    );
    assert!(matches!(
        integrate(&world, &commits, &refs, &run, "j", &id, "work").disposition,
        Disposition::Unchanged(_)
    ));
    assert!(matches!(
        retire(&world, &run, "k", &id).disposition,
        Disposition::Conflict(_)
    ));
}

#[test]
fn a_moved_target_refuses_the_swap() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let id = admitted(&world, &run, "a", &["src"]);
    let commits = Commits::new(&world);
    let refs = FakeRefs::with_target("base");
    commits.change("base", "work", &["src/lib.rs"]);

    let diverged = integrate(&world, &commits, &refs, &run, "i", &id, "work");
    assert_eq!(blocker(&diverged)["kind"], "target_moved");
    assert_eq!(blocker(&diverged)["target_commit"], "base");

    refs.descends("base", "work");
    *refs.racer.borrow_mut() = Some((TARGET.into(), "user".into()));
    let raced = integrate(&world, &commits, &refs, &run, "j", &id, "work");
    assert_eq!(blocker(&raced)["target_commit"], "user");
    assert_eq!(
        refs.get(TARGET),
        "user",
        "the lost swap leaves the ref alone"
    );

    refs.checked_out.borrow_mut().push(TARGET.into());
    let checked_out = integrate(&world, &commits, &refs, &run, "k", &id, "work");
    assert_eq!(blocker(&checked_out)["kind"], "target_checked_out");
}

#[test]
fn work_from_an_older_task_revision_does_not_integrate() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let id = admitted(&world, &run, "a", &["src"]);
    revise_task(&world, &run, "revise", "export totals first");
    let commits = Commits::new(&world);
    let refs = FakeRefs::with_target("base");
    refs.descends("base", "work");
    commits.change("base", "work", &["src/lib.rs"]);

    let held = integrate(&world, &commits, &refs, &run, "i", &id, "work");
    assert_eq!(blocker(&held)["kind"], "revision_held");
    assert_eq!(refs.get(TARGET), "base");

    let next = &status_of(&world, &run)["next_action"];
    assert_eq!(next["action"], "assignment_held");
    assert_eq!(next["assignment_id"], id.as_str());
    assert_eq!(
        next["commands"][0]["stdin"]["input"]["kind"],
        "retire_assignment"
    );
}

#[test]
fn an_integration_checkpoint_holds_the_swap_until_the_operator_continues() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let id = admitted(&world, &run, "a", &["src"]);
    submit(
        &world,
        &run,
        "arm",
        Input::ArmCheckpoint {
            transition: Transition::Integration,
            verifier: None,
            reason: None,
        },
    );
    let commits = Commits::new(&world);
    let refs = FakeRefs::with_target("base");
    refs.descends("base", "work");
    commits.change("base", "work", &["src/lib.rs"]);

    let held = integrate(&world, &commits, &refs, &run, "i", &id, "work");
    let Disposition::TransitionHeld {
        ref checkpoint_ids, ..
    } = held.disposition
    else {
        panic!("{}", shown(&held));
    };
    assert_eq!(refs.get(TARGET), "base");
    let next = &status_of(&world, &run)["next_action"];
    assert_eq!(next["action"], "integration_held");
    assert_eq!(next["commands"][0]["actor"], "operator");

    super::super::control_checkpoint(
        world.context(),
        &Confirm,
        run.clone(),
        checkpoint_ids[0].clone(),
        world.revision(&run),
        "continue".into(),
        Control::Continue,
    )
    .unwrap();
    assert!(matches!(
        integrate(&world, &commits, &refs, &run, "j", &id, "work").disposition,
        Disposition::Integrated(_)
    ));
}

#[test]
fn changes_reaching_active_work_record_a_conflict_on_both_sides() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let parser = admitted(&world, &run, "a", &["src/parser"]);
    let render = admitted(&world, &run, "b", &["src/render"]);
    let commits = Commits::new(&world);
    let refs = FakeRefs::with_target("base");
    refs.descends("base", "work");
    commits.change("base", "work", &["src/parser/a.rs", "src/render/b.rs"]);

    let conflict = integrate(&world, &commits, &refs, &run, "i", &parser, "work");
    assert_eq!(blocker(&conflict)["kind"], "conflict");
    assert_eq!(blocker(&conflict)["paths"][0], "src/render/b.rs");
    let other = integrate(&world, &commits, &refs, &run, "j", &render, "work");
    assert_eq!(blocker(&other)["assignment_ids"][0], parser.as_str());
    assert_eq!(
        status_of(&world, &run)["next_action"]["action"],
        "assignment_held"
    );

    retire(&world, &run, "k", &parser);
    commits.change("base", "fixed", &["src/render/b.rs"]);
    refs.descends("base", "fixed");
    assert!(matches!(
        integrate(&world, &commits, &refs, &run, "l", &render, "fixed").disposition,
        Disposition::Integrated(_)
    ));
    assert!(matches!(
        integrate(&world, &commits, &refs, &run, "m", &parser, "work").disposition,
        Disposition::Conflict(_)
    ));
}

#[test]
fn changes_outside_the_declared_writes_do_not_integrate() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let id = admitted(&world, &run, "a", &["src"]);
    let commits = Commits::new(&world);
    let refs = FakeRefs::with_target("base");
    refs.descends("base", "work");
    commits.change("base", "work", &["src/lib.rs", "docs/notes.md"]);

    let outside = integrate(&world, &commits, &refs, &run, "i", &id, "work");
    assert_eq!(blocker(&outside)["kind"], "outside_writes");
    assert_eq!(blocker(&outside)["paths"][0], "docs/notes.md");
    assert!(matches!(
        integrate(&world, &commits, &refs, &run, "j", &id, "missing").disposition,
        Disposition::Rejected(_)
    ));
}

#[test]
fn a_commit_short_of_the_required_verifiers_does_not_integrate() {
    let policy = format!(
        "{POLICY_TEXT}\n[delivery]\ntarget_ref = \"{TARGET}\"\n\
         required_verifiers = [\"unit\"]\nindependent_review = false\n"
    );
    let world = World::with_policy(Backend::default(), &policy);
    let run = world.opened(Vec::new(), Vec::new());
    let id = admitted(&world, &run, "a", &["src"]);
    let commits = Commits::new(&world);
    let refs = FakeRefs::with_target("base");
    refs.descends("base", "work");
    commits.change("base", "work", &["src/lib.rs"]);

    let unmet = integrate(&world, &commits, &refs, &run, "i", &id, "work");
    let blocker = blocker(&unmet);
    assert_eq!(blocker["kind"], "criteria_unmet");
    assert_eq!(blocker["subject"], "tree-work");
    assert_eq!(blocker["blockers"][0]["requirement"], "unit");
    assert_eq!(
        refs.get(TARGET),
        "base",
        "the target stays until the criteria hold"
    );
}
