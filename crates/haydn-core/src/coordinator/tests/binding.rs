//! Which run a command or a hook belongs to: the checkout and branch a run
//! opened in, never the path alone; a run whose commits are on the default
//! branch is over; a session keeps working the run it names.
//!
//! The repository is a small graph of commits, refs and checkouts, so each
//! case is the ligare sequence in miniature: a run landed, its local branch
//! deleted, a new branch cut from the default branch, a run opened in a
//! sibling worktree.

use std::collections::BTreeSet;

use super::*;
use crate::coordinator::context::resolve;
use crate::coordinator::{HookEvent, HookVerdict, Observer, follow, hook, retire_ended_runs};
use crate::coordinator::{load_run, record_run};
use crate::detect::{Event, Observation};
use crate::hygiene::GitFacts;
use crate::worktree::Checkout;

const MAIN: &str = "/main";
const SIBLING: &str = "/sibling";

mod sweep;

/// Commits (child to parents), refs and checkouts (path to branch).
#[derive(Default)]
struct Graph {
    parents: BTreeMap<String, Vec<String>>,
    refs: BTreeMap<String, String>,
    checkouts: BTreeMap<PathBuf, String>,
    /// The common directory of a checkout of another repository; the others share `/common`.
    commons: BTreeMap<PathBuf, PathBuf>,
    /// Paths that no longer exist on disk.
    gone: BTreeSet<PathBuf>,
    /// Commits whose changes the default branch holds without having their
    /// commits, as after a squash merge.
    squashed: BTreeSet<String>,
}

impl Graph {
    /// `path` is a checkout of a repository of its own, on `branch`.
    fn foreign(&mut self, path: &str, branch: &str) {
        self.switch(path, branch);
        self.commons
            .insert(path.into(), PathBuf::from(format!("{path}/.git")));
    }

    fn commit(&mut self, name: &str, parent: Option<&str>) {
        self.parents
            .insert(name.into(), parent.map(str::to_owned).into_iter().collect());
    }

    fn set(&mut self, reference: &str, commit: &str) {
        self.refs.insert(reference.into(), commit.into());
    }

    fn delete(&mut self, reference: &str) {
        self.refs.remove(reference);
    }

    fn switch(&mut self, path: &str, branch: &str) {
        self.checkouts.insert(path.into(), branch.into());
    }

    fn resolve(&self, name: &str) -> Option<String> {
        self.refs
            .get(name)
            .cloned()
            .or_else(|| self.parents.contains_key(name).then(|| name.to_owned()))
    }

    fn reaches(&self, ancestor: &str, descendant: &str) -> bool {
        let mut pending = vec![descendant.to_owned()];
        while let Some(commit) = pending.pop() {
            if commit == ancestor {
                return true;
            }
            pending.extend(self.parents.get(&commit).cloned().unwrap_or_default());
        }
        false
    }

    fn checkout_at(&self, path: &Path) -> Option<Checkout> {
        let (root, branch) = self
            .checkouts
            .iter()
            .filter(|(root, _)| path.starts_with(root))
            .max_by_key(|(root, _)| root.components().count())?;
        Some(Checkout {
            path: root.clone(),
            branch: Some(branch.clone()),
            default_branch: Some("main".into()),
            common_dir: self
                .commons
                .get(root)
                .cloned()
                .unwrap_or_else(|| PathBuf::from("/common")),
            head: self.refs.get(&format!("refs/heads/{branch}")).cloned(),
        })
    }
}

#[derive(Clone, Default)]
struct Git(Rc<RefCell<Graph>>);

impl RepositoryProvider for Git {
    fn nearest_directory(&self, path: &Path) -> Option<PathBuf> {
        let graph = self.0.borrow();
        path.ancestors()
            .find(|directory| !graph.gone.contains(*directory))
            .map(Path::to_path_buf)
    }

    fn open(&self, path: &Path) -> Result<Box<dyn RepositoryView>> {
        let graph = self.0.borrow();
        if graph.gone.contains(path) {
            return Err("no such directory".into());
        }
        let root = graph.checkout_at(path).ok_or("not a repository")?.path;
        Ok(Box::new(View {
            graph: self.0.clone(),
            root,
        }))
    }
}

struct View {
    graph: Rc<RefCell<Graph>>,
    root: PathBuf,
}

impl SnapshotReader for View {
    fn text_sources(&self, tree: &str, paths: &[&str]) -> Result<Vec<(String, Option<String>)>> {
        crate::repository::text_sources(self, tree, paths)
    }
}

impl RepositoryView for View {
    fn root(&self) -> &Path {
        &self.root
    }
    fn tree(&self, reference: &str) -> Result<String> {
        match reference.starts_with("refs/") {
            true if self.graph.borrow().refs.contains_key(reference) => Ok("tree".into()),
            true => Err("no such ref".into()),
            false => Ok("tree".into()),
        }
    }
    fn entries(&self, _: &str) -> Result<Vec<TreeEntry>> {
        Ok(Vec::new())
    }
    fn blob(&self, _: &str, _: usize) -> Result<Vec<u8>> {
        Err("no blobs".into())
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
    fn commit(&self, reference: &str) -> Result<String> {
        self.graph
            .borrow()
            .resolve(reference)
            .ok_or_else(|| "no such commit".into())
    }
    fn checkout(&self) -> Result<Option<Checkout>> {
        Ok(self.graph.borrow().checkout_at(&self.root))
    }
    fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool> {
        let graph = self.graph.borrow();
        let both = graph.resolve(ancestor).zip(graph.resolve(descendant));
        let (ancestor, descendant) = both.ok_or("no such commit")?;
        Ok(graph.reaches(&ancestor, &descendant))
    }
    fn merged_into(&self, default: &str) -> Result<BTreeSet<String>> {
        let graph = self.graph.borrow();
        let tip = graph.resolve(default).ok_or("no such commit")?;
        Ok(graph
            .refs
            .iter()
            .filter(|(name, commit)| {
                (name.starts_with("refs/heads/") || name.starts_with("refs/remotes/"))
                    && graph.reaches(commit, &tip)
            })
            .map(|(name, _)| name.clone())
            .collect())
    }
    fn merges_to_nothing(&self, default: &str, branch: &str) -> Result<bool> {
        let graph = self.graph.borrow();
        let both = graph.resolve(default).zip(graph.resolve(branch));
        let (default, branch) = both.ok_or("no such commit")?;
        Ok(graph.reaches(&branch, &default) || graph.squashed.contains(&branch))
    }
    fn facts(&self, _: bool) -> Result<GitFacts> {
        let graph = self.graph.borrow();
        let mut facts = GitFacts::default();
        for name in graph.refs.keys() {
            if let Some(branch) = name.strip_prefix("refs/heads/") {
                facts.branches.insert(branch.to_owned());
            } else if let Some(remote) = name.strip_prefix("refs/remotes/") {
                facts.remote_branches.insert(remote.to_owned());
            }
        }
        for (path, branch) in &graph.checkouts {
            if graph.gone.contains(path) {
                continue;
            }
            facts.worktrees.insert(path.clone());
            facts.checked_out.insert(branch.clone());
        }
        Ok(facts)
    }
}

/// A repository where `task/a` was cut from `main` at `c0`, got `c1`, and
/// where run A was opened in `/main` on it.
struct Ligare {
    world: World,
    git: Git,
    a: String,
    /// How often the working copy of each directory changed.
    edits: RefCell<BTreeMap<PathBuf, u32>>,
}

impl Ligare {
    fn new() -> Self {
        Self::with_policy(&delivering_policy())
    }

    fn with_policy(policy: &str) -> Self {
        let world = World::with_policy(Backend::default(), policy);
        world.backend.running.set(true);
        let git = Git::default();
        {
            let mut graph = git.0.borrow_mut();
            graph.commit("c0", None);
            graph.commit("c1", Some("c0"));
            graph.set("refs/heads/main", "c0");
            graph.set("refs/heads/task/a", "c0");
            graph.switch(MAIN, "task/a");
        }
        let (a, _) = world.approved_attempt();
        let me = Self {
            world,
            git,
            a,
            edits: RefCell::default(),
        };
        me.bind(&me.a, MAIN, "task/a", "c0");
        me
    }

    /// Record that `run` opened in `path` on `branch` at `head`.
    fn bind(&self, run: &str, path: &str, branch: &str, head: &str) {
        self.bind_in(run, path, branch, head, "/common");
    }

    /// `bind`, in the repository whose objects live in `common`.
    fn bind_in(&self, run: &str, path: &str, branch: &str, head: &str, common: &str) {
        let tx = self.world.store.begin().unwrap();
        let mut state = load_run(tx.as_ref(), run).unwrap().unwrap();
        state.repository = PathBuf::from(path);
        state.checkout = Some(Checkout {
            path: PathBuf::from(path),
            branch: Some(branch.to_owned()),
            default_branch: Some("main".to_owned()),
            common_dir: PathBuf::from(common),
            head: Some(head.to_owned()),
        });
        record_run(tx.as_ref(), &self.world.clock, &mut state, "test_bound").unwrap();
        tx.commit().unwrap();
    }

    /// Another run with an approved attempt, opened through the same repository.
    fn another(&self, request: &str) -> String {
        self.world
            .approved_attempt_as(
                request,
                &format!("reserve-{request}"),
                Vec::new(),
                Vec::new(),
            )
            .0
    }

    /// A's commit is pushed and fast-forwarded into `main`; the local branch goes.
    fn land(&self, keep_remote: bool) {
        let mut graph = self.git.0.borrow_mut();
        graph.set("refs/heads/task/a", "c1");
        graph.set("refs/heads/main", "c1");
        graph.set("refs/remotes/origin/main", "c1");
        if keep_remote {
            graph.set("refs/remotes/origin/task/a", "c1");
        }
        graph.delete("refs/heads/task/a");
    }

    /// The session cuts `branch` from the default branch in `/main`.
    fn cut(&self, branch: &str) {
        let mut graph = self.git.0.borrow_mut();
        let tip = graph.refs["refs/heads/main"].clone();
        graph.set(&format!("refs/heads/{branch}"), &tip);
        graph.switch(MAIN, branch);
    }

    fn context(&self) -> RunContext<'_> {
        RunContext {
            store: &self.world.store,
            repositories: &self.git,
            ids: &self.world.ids,
            clock: &self.world.clock,
            if_revision: None,
            edge: None,
        }
    }

    fn resolved(&self, path: &str) -> std::result::Result<String, String> {
        resolve(self.context(), Path::new(path), false).map_err(|error| error.to_string())
    }

    /// Why the run was cancelled, when it was.
    fn cancelled(&self, run: &str) -> Option<String> {
        self.world
            .state(run)
            .cancelled
            .map(|cancelled| cancelled.reason)
    }

    fn stop(&self, session: &str, path: &str) -> HookVerdict {
        let working_tree = |dir: &Path| {
            let edits = self.edits.borrow().get(dir).copied().unwrap_or(0);
            Some(format!("tree-{}-{edits}", dir.display()))
        };
        stop_at(
            &self.world,
            &self.git,
            &working_tree,
            session,
            Path::new(path),
        )
    }

    /// The working copy of `path` changes.
    fn edit(&self, path: &str) {
        *self.edits.borrow_mut().entry(path.into()).or_default() += 1;
    }

    /// The host reports that `session` ran `command`, which printed `output`.
    fn ran(&self, session: &str, command: &str, output: &str) {
        self.ran_in(session, MAIN, command, output);
    }

    /// `ran`, with the host's session standing in `path`.
    fn ran_in(&self, session: &str, path: &str, command: &str, output: &str) {
        follow(
            &self.world.store,
            &self.git,
            &self.world.clock,
            session,
            Path::new(path),
            command,
            output,
        )
        .unwrap();
    }
}

/// The host's stop in `session`, with `repositories` and the working copies `working_tree` reads.
pub(super) fn stop_at(
    world: &World,
    repositories: &dyn RepositoryProvider,
    working_tree: &dyn Fn(&Path) -> Option<String>,
    session: &str,
    path: &Path,
) -> HookVerdict {
    let event = HookEvent::Stop {
        active: false,
        delegated: false,
        reply: None,
    };
    event_at(world, repositories, working_tree, session, path, &event)
}

/// The host's `event` in `session`, with `repositories` and the working copies `working_tree` reads.
fn event_at(
    world: &World,
    repositories: &dyn RepositoryProvider,
    working_tree: &dyn Fn(&Path) -> Option<String>,
    session: &str,
    path: &Path,
    event: &HookEvent,
) -> HookVerdict {
    let observer = Observer {
        clock: &world.clock,
        session: Some(session),
        call: None,
        working_tree,
        playbooks: &|_| Vec::new(),
        agent: None,
        model: None,
        runner: &Options,
        store_path: None,
        conflicts: &|_| Vec::new(),
        transcript: &|| None,
        reads: false,
        egress: None,
        archival: None,
    };
    hook(
        &world.store,
        repositories,
        &Options,
        None,
        path,
        event,
        &observer,
    )
    .unwrap()
}

pub(super) fn held_for(verdict: HookVerdict) -> String {
    match verdict {
        HookVerdict::Block(reason) => reason,
        other => panic!("expected a hold, got {other:?}"),
    }
}

#[test]
fn a_branch_cut_from_the_default_branch_after_a_run_landed_is_not_its_rename() {
    let ligare = Ligare::new();
    ligare.land(true);
    ligare.cut("task/b");
    let refused = ligare.resolved(MAIN).unwrap_err();
    assert!(refused.contains("no run is open"), "{refused}");
}

#[test]
fn a_branch_whose_old_name_is_alive_on_a_remote_is_not_its_rename() {
    let ligare = Ligare::new();
    // A committed c1 and pushed it; the local name is gone, the remote one is not,
    // and the default branch never took the work in.
    {
        let mut graph = ligare.git.0.borrow_mut();
        graph.set("refs/remotes/origin/task/a", "c1");
        graph.set("refs/heads/task/b", "c1");
        graph.delete("refs/heads/task/a");
        graph.switch(MAIN, "task/b");
    }
    let refused = ligare.resolved(MAIN).unwrap_err();
    assert!(refused.contains("no run is open"), "{refused}");
}

#[test]
fn a_renamed_branch_whose_old_name_is_gone_everywhere_keeps_its_run() {
    let ligare = Ligare::new();
    {
        let mut graph = ligare.git.0.borrow_mut();
        graph.set("refs/heads/task/renamed", "c1");
        graph.delete("refs/heads/task/a");
        graph.switch(MAIN, "task/renamed");
    }
    assert_eq!(ligare.resolved(MAIN).unwrap(), ligare.a);
}

#[test]
fn a_run_whose_commits_are_on_the_default_branch_binds_nothing() {
    let ligare = Ligare::new();
    ligare.git.0.borrow_mut().set("refs/heads/task/a", "c1");
    assert_eq!(ligare.resolved(MAIN).unwrap(), ligare.a, "not landed yet");
    ligare.land(false);
    ligare.git.0.borrow_mut().set("refs/heads/task/a", "c1");
    ligare.git.0.borrow_mut().switch(MAIN, "task/a");
    let refused = ligare.resolved(MAIN).unwrap_err();
    assert!(refused.contains("no run is open"), "{refused}");
}

#[test]
fn a_fresh_run_whose_head_is_its_base_has_not_landed() {
    let ligare = Ligare::new();
    // The branch was cut from the default branch and holds nothing yet: its
    // head is the run's base, and both are on the default branch.
    assert_eq!(ligare.resolved(MAIN).unwrap(), ligare.a);
    assert_eq!(
        retire_ended_runs(ligare.context(), None, Path::new(MAIN)).unwrap(),
        None
    );
    assert_eq!(ligare.cancelled(&ligare.a), None);
}

#[test]
fn a_landed_run_is_retired_once_with_a_message_and_nothing_is_deleted() {
    let ligare = Ligare::new();
    let open = ligare.another("second");
    ligare.bind(&open, SIBLING, "task/open", "c0");
    {
        let mut graph = ligare.git.0.borrow_mut();
        graph.set("refs/heads/task/open", "c0");
    }
    ligare.land(true);
    ligare.cut("task/b");
    let said = retire_ended_runs(ligare.context(), None, Path::new(MAIN))
        .unwrap()
        .expect("a landed run is told once");
    assert!(
        said.contains(&ligare.a) && said.contains("task/a"),
        "{said}"
    );
    assert!(said.contains("on main"), "{said}");
    assert!(said.contains("Nothing was deleted"), "{said}");
    assert!(!said.contains(&open), "{said}");
    assert_eq!(
        retire_ended_runs(ligare.context(), None, Path::new(MAIN)).unwrap(),
        None,
        "said once"
    );
    let reason = ligare.cancelled(&ligare.a).expect("retired");
    assert!(reason.contains("its commits are on main"), "{reason}");
    assert_eq!(ligare.cancelled(&open), None);
}

#[test]
fn a_run_with_work_the_default_branch_lacks_is_not_retired() {
    let ligare = Ligare::new();
    {
        let mut graph = ligare.git.0.borrow_mut();
        graph.set("refs/heads/task/a", "c1");
    }
    assert_eq!(
        retire_ended_runs(ligare.context(), None, Path::new(MAIN)).unwrap(),
        None
    );
    assert_eq!(ligare.resolved(MAIN).unwrap(), ligare.a);
}

#[test]
fn a_stop_is_not_held_for_a_run_that_is_not_bound_to_the_checkout() {
    let ligare = Ligare::new();
    // A is open and unmet, on a branch the session left.
    assert!(held_for(ligare.stop("before", MAIN)).contains(&ligare.a));
    ligare.git.0.borrow_mut().set("refs/heads/main", "c0");
    ligare.cut("task/other");
    assert_eq!(ligare.stop("after", MAIN), HookVerdict::Allow);
}

#[test]
fn a_stop_is_not_held_for_a_landed_run() {
    let ligare = Ligare::new();
    ligare.land(true);
    ligare.git.0.borrow_mut().set("refs/heads/task/a", "c1");
    ligare.git.0.borrow_mut().switch(MAIN, "task/a");
    assert_eq!(ligare.stop("s", MAIN), HookVerdict::Allow);
}

/// The ligare sequence after A landed: B opened for another branch in a sibling worktree.
fn with_sibling_run(ligare: &Ligare, head: &str) -> String {
    ligare.land(true);
    ligare.cut("task/b");
    {
        let mut graph = ligare.git.0.borrow_mut();
        graph.set("refs/heads/task/sibling", "c1");
        graph.switch(SIBLING, "task/sibling");
    }
    let b = ligare.another("second");
    ligare.bind(&b, SIBLING, "task/sibling", head);
    b
}

#[test]
fn a_session_that_started_a_run_elsewhere_is_held_for_it() {
    let ligare = Ligare::new();
    let b = with_sibling_run(&ligare, "c1");
    // Nothing is bound to /main on task/b, and nothing is followed.
    assert_eq!(ligare.stop("s", MAIN), HookVerdict::Allow);
    ligare.ran(
        "s",
        &format!("haydn start --repo {SIBLING} --kind feature"),
        &format!(r#"{{"disposition":"accepted","run_id":"{b}"}}"#),
    );
    let reason = held_for(ligare.stop("s", MAIN));
    assert!(reason.contains(&b), "{reason}");
    assert!(reason.contains("Next action"), "{reason}");
    // Another session follows nothing.
    assert_eq!(ligare.stop("other", MAIN), HookVerdict::Allow);
}

#[test]
fn a_followed_hold_speaks_once_like_a_bound_one() {
    let ligare = Ligare::new();
    let b = with_sibling_run(&ligare, "c1");
    ligare.ran("s", &format!("haydn continue --run {b}"), "{}");
    assert!(held_for(ligare.stop("s", MAIN)).contains(&b));
    let released = match ligare.stop("s", MAIN) {
        HookVerdict::Release(said) => said,
        other => panic!("{other:?}"),
    };
    assert!(
        released.contains("not ready to deliver") && !released.contains(&b),
        "{released}"
    );
    crate::detect::assert_plain(&released);
    assert_eq!(ligare.stop("s", MAIN), HookVerdict::Allow);
}

#[test]
fn a_followed_hold_is_judged_on_the_followed_checkout_not_the_one_the_session_is_in() {
    let ligare = Ligare::new();
    let b = with_sibling_run(&ligare, "c1");
    ligare.ran("s", &format!("haydn continue --run {b}"), "{}");
    assert!(held_for(ligare.stop("s", MAIN)).contains(&b));
    assert!(matches!(ligare.stop("s", MAIN), HookVerdict::Release(_)));
    // Work in the run's checkout is new work: held again.
    ligare.edit(SIBLING);
    assert!(held_for(ligare.stop("s", MAIN)).contains(&b));
    assert!(matches!(ligare.stop("s", MAIN), HookVerdict::Release(_)));
    // Work where the session stands is not the run's.
    ligare.edit(MAIN);
    assert_eq!(ligare.stop("s", MAIN), HookVerdict::Allow);
}

impl Ligare {
    /// The host reports that `session`, standing in `path`, edited `file`.
    fn edited(&self, session: &str, path: &str, file: &str) -> HookVerdict {
        let working_tree = |dir: &Path| Some(format!("tree-{}", dir.display()));
        event_at(
            &self.world,
            &self.git,
            &working_tree,
            session,
            Path::new(path),
            &HookEvent::Observe(crate::coordinator::Observed::Edited(vec![PathBuf::from(
                file,
            )])),
        )
    }

    /// The user's turn in `session`, standing in `path`.
    fn said(&self, session: &str, path: &str, words: &str) {
        let working_tree = |dir: &Path| Some(format!("tree-{}", dir.display()));
        event_at(
            &self.world,
            &self.git,
            &working_tree,
            session,
            Path::new(path),
            &HookEvent::UserTurn(words.to_owned()),
        );
    }
}

#[test]
fn a_follow_holds_only_while_the_session_still_works_the_run() {
    let ligare = Ligare::new();
    ligare.git.0.borrow_mut().foreign(FOREIGN, "task/x");
    let b = with_sibling_run(&ligare, "c1");
    let tick = |ms| ligare.world.set_clock(ms);
    // The run's checkout has new work at each stop, so a stop that is not
    // held is not held for the follow alone.
    let stop = || {
        ligare.edit(SIBLING);
        ligare.stop("s", MAIN)
    };
    tick(1_000);
    ligare.ran("s", &format!("haydn continue --run {b}"), "{}");
    assert!(held_for(stop()).contains(&b));
    // Work in the run's own checkout keeps it held.
    tick(2_000);
    ligare.edited("s", MAIN, "/sibling/src/lib.rs");
    assert!(held_for(stop()).contains(&b));
    // An edit in another repository: the session works there now.
    tick(3_000);
    ligare.edited("s", MAIN, "/foreign/src/lib.rs");
    assert_eq!(stop(), HookVerdict::Allow);
    // Naming the run again makes it the work in hand.
    tick(4_000);
    ligare.ran("s", &format!("haydn check --run {b}"), "{}");
    assert!(held_for(stop()).contains(&b));
    // A `haydn` command that ran in another repository, naming no run.
    tick(5_000);
    ligare.ran_in("s", FOREIGN, "haydn status", "{}");
    assert_eq!(stop(), HookVerdict::Allow);
    // A `cd` into the run's checkout puts it back.
    tick(6_000);
    ligare.ran_in("s", MAIN, "cd /sibling && haydn status", "{}");
    assert!(held_for(stop()).contains(&b));
    // The user naming the run in a turn puts it back too.
    tick(7_000);
    ligare.edited("s", MAIN, "/foreign/src/lib.rs");
    assert_eq!(stop(), HookVerdict::Allow);
    tick(8_000);
    ligare.said("s", MAIN, &format!("please finish run {b}"));
    assert!(held_for(stop()).contains(&b));
    // Another session's work elsewhere does not move this one.
    tick(9_000);
    ligare.edited("other", MAIN, "/foreign/src/lib.rs");
    assert!(held_for(stop()).contains(&b));
}

#[test]
fn a_run_bound_to_the_checkout_wins_over_a_followed_one() {
    let ligare = Ligare::new();
    let b = with_sibling_run(&ligare, "c1");
    let bound = ligare.another("third");
    ligare.git.0.borrow_mut().set("refs/heads/task/b", "c1");
    ligare.bind(&bound, MAIN, "task/b", "c1");
    ligare.ran("s", &format!("haydn continue --run {b}"), "{}");
    let reason = held_for(ligare.stop("s", MAIN));
    assert!(reason.contains(&bound) && !reason.contains(&b), "{reason}");
}

#[test]
fn the_most_recently_followed_open_run_is_the_one_held() {
    let ligare = Ligare::new();
    let b = with_sibling_run(&ligare, "c1");
    let later = ligare.another("third");
    ligare.bind(&later, SIBLING, "task/sibling", "c1");
    ligare.ran("s", &format!("haydn continue --run {b}"), "{}");
    ligare.world.set_clock(2_000);
    ligare.ran("s", &format!("haydn continue --run {later}"), "{}");
    ligare.world.set_clock(3_000);
    ligare.ran("s", &format!("haydn continue --run {b}"), "{}");
    assert!(held_for(ligare.stop("s", MAIN)).contains(&b));
    // Cancelling it leaves the earlier follow as the one held.
    let tx = ligare.world.store.begin().unwrap();
    let mut state = load_run(tx.as_ref(), &b).unwrap().unwrap();
    state.cancelled = Some(super::super::hygiene::Cancelled {
        reason: "test".into(),
        at_ms: 1,
    });
    record_run(
        tx.as_ref(),
        &ligare.world.clock,
        &mut state,
        "run_cancelled",
    )
    .unwrap();
    tx.commit().unwrap();
    assert!(held_for(ligare.stop("s", MAIN)).contains(&later));
}

#[test]
fn a_followed_run_that_landed_or_is_unknown_holds_nothing() {
    let ligare = Ligare::new();
    // B opened at c0 on a branch that now holds c1, which `main` has: it landed.
    let b = with_sibling_run(&ligare, "c0");
    ligare.ran(
        "s",
        "haydn continue --run 00000000-0000-4000-8000-000000000000",
        "{}",
    );
    assert_eq!(ligare.stop("s", MAIN), HookVerdict::Allow, "unknown run");
    ligare.ran("s", &format!("haydn continue --run {b}"), "{}");
    assert_eq!(ligare.stop("s", MAIN), HookVerdict::Allow, "landed run");
}

#[test]
fn a_run_is_followed_by_the_haydn_command_that_names_it_not_by_other_text() {
    use crate::coordinator::follow::named_runs;
    let id = "6e2e2a85-7a59-48b7-8f24-a9aecc9c90fc";
    let other = "7fde4042-ec9c-4add-b7e8-ba7c343a4bce";
    // A `start` response names the run it opened, whether a host reports it as a string or an object.
    let start = format!(r#"{{"disposition":"accepted","run_id":"{id}"}}"#);
    assert_eq!(named_runs("haydn start --repo ../x", &start), [id]);
    assert_eq!(
        named_runs("cd x && scripts/haydn start --kind bugfix", &start),
        [id]
    );
    // `--run` names one in the command, with a space or an equals sign.
    assert_eq!(
        named_runs(&format!("haydn continue --run {id}"), "{}"),
        [id]
    );
    // A command that only reads a run is a lookup, not work on it: it names
    // no run to follow, so looking into another project never holds a stop.
    for read in [
        "status",
        "report",
        "history",
        "runs list",
        "budget",
        "cases",
    ] {
        assert!(
            named_runs(&format!("haydn {read} --run {id}"), "{}").is_empty(),
            "{read}"
        );
    }
    assert_eq!(
        named_runs(&format!("haydn log --run={other} 'x'"), ""),
        [other]
    );
    // Output of a command that is not a haydn command names nothing.
    assert!(named_runs("cat run.json", &start).is_empty());
    assert!(named_runs("echo haydn start", &start).is_empty());
    // A haydn command other than `start` does not take its run from the output.
    assert!(named_runs("haydn status", &start).is_empty());
    assert!(named_runs("haydn runs list", &start).is_empty());
    assert!(named_runs(&format!("grep {id} notes"), "").is_empty());
}

#[test]
fn a_follow_is_kept_per_session_and_refreshed_by_the_run_named_again() {
    let ligare = Ligare::new();
    let a = ligare.a.clone();
    ligare.ran("s1", &format!("haydn continue --run {a}"), "{}");
    ligare.world.set_clock(5_000);
    ligare.ran("s1", &format!("haydn continue --run {a}"), "{}");
    ligare.ran("s2", &format!("haydn continue --run {a}"), "{}");
    let records = ligare.world.store.read().unwrap();
    let follows = |session: &str| -> Vec<u64> {
        records
            .session_events(Some(session), None, None)
            .unwrap()
            .into_iter()
            .filter(|record| record.session == session)
            .filter_map(|record| match record.event {
                Event {
                    observation: Observation::Follows { .. },
                    at_ms,
                    ..
                } => Some(at_ms),
                _ => None,
            })
            .collect()
    };
    assert_eq!(follows("s1"), [5_000]);
    assert_eq!(follows("s2"), [5_000]);
}

/// A repository's other checkout and a repository of its own, beside `/main`.
const FOREIGN: &str = "/foreign";

impl Ligare {
    /// The host's shell `command` in `path`.
    fn shell(&self, path: &str, command: &str) -> HookVerdict {
        let working_tree = |dir: &Path| Some(format!("tree-{}", dir.display()));
        event_at(
            &self.world,
            &self.git,
            &working_tree,
            "s",
            Path::new(path),
            &HookEvent::Shell {
                command: command.to_owned(),
            },
        )
    }
}

#[test]
fn a_push_in_another_repository_is_not_judged_against_the_run_of_the_session() {
    let ligare = Ligare::new();
    ligare.git.0.borrow_mut().foreign(FOREIGN, "task/x");
    let push = "git push origin HEAD:main";
    assert!(held_for(ligare.shell(MAIN, push)).contains("only a plain push"));
    for command in [
        format!("cd {FOREIGN} && {push} 2>&1 | tail -5"),
        format!("cd ../foreign; {push}"),
        format!("git -C {FOREIGN} push origin HEAD:main"),
        format!("cd {FOREIGN} && git -C . push origin HEAD:main"),
        format!("cd {FOREIGN} && gh pr create --draft"),
    ] {
        assert_eq!(
            ligare.shell(MAIN, &command),
            HookVerdict::Allow,
            "{command}"
        );
    }
}

#[test]
fn a_push_back_into_the_checkout_of_the_run_is_still_judged() {
    let ligare = Ligare::new();
    ligare.git.0.borrow_mut().foreign(FOREIGN, "task/x");
    let push = "git push origin HEAD:main";
    for command in [
        format!("cd {FOREIGN} && cd {MAIN} && {push}"),
        format!("git -C {MAIN} push origin HEAD:main"),
        format!("cd {MAIN} && {push}"),
    ] {
        let reason = held_for(ligare.shell(FOREIGN, &command));
        assert!(reason.contains(&ligare.a), "{command}: {reason}");
    }
    // An unresolvable directory keeps the session's own run in charge.
    assert!(
        held_for(ligare.shell(MAIN, "cd $WHERE && git push origin HEAD:main"))
            .contains("only a plain push")
    );
}

#[test]
fn a_push_is_judged_against_the_run_bound_to_the_checkout_it_acts_in() {
    let ligare = Ligare::new();
    let b = with_sibling_run(&ligare, "c1");
    // The session sits in /main (task/b, no run), and pushes from the sibling run's worktree.
    let reason =
        held_for(ligare.shell(MAIN, &format!("cd {SIBLING} && git push origin HEAD:main")));
    assert!(
        reason.contains(&b) && !reason.contains(&ligare.a),
        "{reason}"
    );
    // A checkout of the repository that no run binds is not gated.
    ligare.git.0.borrow_mut().switch("/unbound", "task/free");
    assert_eq!(
        ligare.shell(SIBLING, "cd /unbound && git push origin HEAD:main"),
        HookVerdict::Allow
    );
}

#[test]
fn a_commit_is_judged_in_the_checkout_it_acts_in() {
    let ligare = Ligare::with_policy(&format!(
        "{}[gates]\nworktree = \"error\"\n",
        delivering_policy()
    ));
    let b = with_sibling_run(&ligare, "c1");
    // The session sits in /main, another checkout of B's repository: a commit
    // there is away from where B lives.
    let reason = held_for(ligare.shell(MAIN, "git commit -m x"));
    assert!(reason.contains(&b), "{reason}");
    // The same session commits in B's own worktree.
    assert_eq!(
        ligare.shell(MAIN, &format!("cd {SIBLING} && git commit -m x")),
        HookVerdict::Allow
    );
    assert_eq!(
        ligare.shell(MAIN, &format!("git -C {SIBLING} commit -m x")),
        HookVerdict::Allow
    );
}

#[test]
fn an_undelivered_run_holds_only_commits_in_its_own_checkout() {
    let ligare = Ligare::with_policy(&format!(
        "{}[hooks]\nundelivered_commits = true\n",
        delivering_policy()
    ));
    let reason = held_for(ligare.shell(MAIN, "git commit -m x"));
    assert!(reason.contains(&ligare.a), "{reason}");
    ligare.git.0.borrow_mut().foreign(FOREIGN, "task/x");
    // A commit in another repository is not the run's.
    assert_eq!(
        ligare.shell(MAIN, &format!("cd {FOREIGN} && git commit -m x")),
        HookVerdict::Allow
    );
}
