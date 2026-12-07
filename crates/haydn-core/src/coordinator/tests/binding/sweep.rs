//! A session start closes the runs that are over or abandoned in every
//! repository of the store, not only its own: the repository is gone, the
//! work ended (its branch is gone, or the default branch holds it, whole
//! or squashed), the checkout is gone and the run idle for 7 days, or the
//! run idle for 7 days in any state. Nothing is deleted.

use super::*;
use crate::coordinator::Shelf;
use crate::coordinator::ports::SessionRecord;
use crate::lease::{Lease as NodeLease, Lock};

/// What a message names of a run's identifier.
fn short(id: &str) -> &str {
    &id[..id.len().min(8)]
}

const DAY: u64 = 24 * 60 * 60 * 1000;
const HOUR: u64 = 60 * 60 * 1000;
/// The repository the session starts in, which holds no run.
const HERE: &str = "/here";
/// Another repository, with its checkout at its root.
const OTHER: &str = "/other";

impl Ligare {
    /// Another repository, `path`, with a run open on `branch` cut from
    /// `main` at c0.
    fn elsewhere(&self, request: &str, path: &str, branch: &str) -> String {
        {
            let mut graph = self.git.0.borrow_mut();
            graph.foreign(path, branch);
            graph.set(&format!("refs/heads/{branch}"), "c0");
        }
        let run = self.another(request);
        self.bind_in(&run, path, branch, "c0", &format!("{path}/.git"));
        run
    }

    /// A session starts in a repository of its own that holds no run.
    fn sweep(&self) -> Option<String> {
        self.git.0.borrow_mut().foreign(HERE, "main");
        retire_ended_runs(self.context(), None, Path::new(HERE)).unwrap()
    }

    /// `days` days after the runs were last touched.
    fn later(&self, days: u64) {
        self.world.set_clock(1_000 + days * DAY);
    }

    /// Run `a` is over and said so already, so what follows is about the others.
    fn without_a(&self) {
        let tx = self.world.store.begin().unwrap();
        let mut found = load_run(tx.as_ref(), &self.a).unwrap().unwrap();
        found.cancelled = Some(crate::coordinator::hygiene::Cancelled {
            reason: "set aside".into(),
            at_ms: 1_000,
        });
        record_run(tx.as_ref(), &self.world.clock, &mut found, "run_cancelled").unwrap();
        tx.commit().unwrap();
    }

    fn closed(&self, run: &str) -> bool {
        self.cancelled(run).is_some()
    }

    /// The run's attempt is in `state`, as another process left it.
    fn attempt_is(&self, run: &str, state: AttemptState) {
        let tx = self.world.store.begin().unwrap();
        let mut found = load_run(tx.as_ref(), run).unwrap().unwrap();
        found.attempts[0].disposition = state;
        record_run(tx.as_ref(), &self.world.clock, &mut found, "test_state").unwrap();
        tx.commit().unwrap();
    }

    fn lock(&self, run: &str, lease: NodeLease) {
        let tx = self.world.store.begin().unwrap();
        let mut found = load_run(tx.as_ref(), run).unwrap().unwrap();
        found.locks.push(Lock {
            target: "main".into(),
            lease,
        });
        record_run(tx.as_ref(), &self.world.clock, &mut found, "test_lock").unwrap();
        tx.commit().unwrap();
    }
}

#[test]
fn a_run_whose_repository_is_gone_is_closed_and_named() {
    let ligare = Ligare::new();
    let run = ligare.elsewhere("other", OTHER, "task/x");
    let kept = ligare.elsewhere("kept", "/kept", "task/y");
    {
        let mut graph = ligare.git.0.borrow_mut();
        graph.gone.insert(OTHER.into());
        graph.gone.insert(format!("{OTHER}/.git").into());
    }
    let said = ligare.sweep().expect("a closed run is said");
    assert!(said.contains(short(&run)), "{said}");
    assert!(said.contains("other"), "its repository is named: {said}");
    assert!(said.contains("repository no longer exists"), "{said}");
    assert!(!said.contains(short(&kept)), "{said}");
    let reason = ligare.cancelled(&run).expect("closed");
    assert!(reason.contains("repository no longer exists"), "{reason}");
    assert!(!ligare.closed(&kept));
    assert_eq!(ligare.sweep(), None, "said once");
}

#[test]
fn a_run_whose_branch_is_gone_everywhere_is_closed_in_another_repository() {
    let ligare = Ligare::new();
    let run = ligare.elsewhere("other", OTHER, "task/x");
    ligare.git.0.borrow_mut().delete("refs/heads/task/x");
    ligare.git.0.borrow_mut().switch(OTHER, "task/elsewhere");
    let said = ligare.sweep().expect("said");
    assert!(
        said.contains(short(&run)) && said.contains("other"),
        "{said}"
    );
    let reason = ligare.cancelled(&run).expect("closed");
    assert!(reason.contains("task/x no longer exists"), "{reason}");
}

#[test]
fn a_run_whose_commits_are_ancestors_of_the_default_branch_is_closed_in_another_repository() {
    let ligare = Ligare::new();
    let run = ligare.elsewhere("other", OTHER, "task/x");
    {
        let mut graph = ligare.git.0.borrow_mut();
        graph.set("refs/heads/task/x", "c1");
        graph.set("refs/heads/main", "c1");
    }
    let said = ligare.sweep().expect("said");
    assert!(said.contains("whose commits are already on main"), "{said}");
    assert!(
        said.contains(short(&run)) && said.contains("other"),
        "{said}"
    );
    let reason = ligare.cancelled(&run).expect("closed");
    assert!(reason.contains("its commits are on main"), "{reason}");
}

#[test]
fn a_squash_merged_run_is_closed_and_one_with_unmerged_work_stays_open() {
    let ligare = Ligare::new();
    let squashed = ligare.elsewhere("squashed", OTHER, "task/squashed");
    let wip = ligare.elsewhere("wip", "/wip", "task/wip");
    {
        let mut graph = ligare.git.0.borrow_mut();
        // Both made a commit that is not an ancestor of main; main took
        // the changes of the first as a squash of its own.
        graph.commit("s1", Some("c0"));
        graph.commit("w1", Some("c0"));
        graph.set("refs/heads/task/squashed", "s1");
        graph.set("refs/heads/task/wip", "w1");
        graph.set("refs/heads/main", "c2");
        graph.commit("c2", Some("c0"));
        graph.squashed.insert("s1".into());
    }
    let said = ligare.sweep().expect("said");
    assert!(said.contains(short(&squashed)), "{said}");
    assert!(!said.contains(short(&wip)), "{said}");
    let reason = ligare.cancelled(&squashed).expect("closed");
    assert!(reason.contains("already on main"), "{reason}");
    assert!(!ligare.closed(&wip), "unmerged work stays open");
}

#[test]
fn a_run_with_no_commit_beyond_its_base_has_not_landed_whatever_a_merge_would_add() {
    let ligare = Ligare::new();
    let fresh = ligare.elsewhere("fresh", OTHER, "task/fresh");
    ligare.git.0.borrow_mut().squashed.insert("c0".into());
    assert_eq!(ligare.sweep(), None);
    assert!(!ligare.closed(&fresh));
}

/// A run opened in worktree `/wt` of the repository at `/proj`, which is gone.
fn without_checkout(ligare: &Ligare) -> String {
    {
        let mut graph = ligare.git.0.borrow_mut();
        graph.foreign("/proj", "main");
        graph.set("refs/heads/task/wt", "c0");
        graph.switch("/wt", "task/wt");
        graph.commons.insert("/wt".into(), "/proj/.git".into());
        graph.gone.insert("/wt".into());
    }
    let run = ligare.another("wt");
    ligare.bind_in(&run, "/wt", "task/wt", "c0", "/proj/.git");
    run
}

#[test]
fn a_run_whose_checkout_is_gone_is_closed_after_seven_idle_days_and_not_after_six() {
    let ligare = Ligare::new();
    let run = without_checkout(&ligare);
    ligare.later(6);
    assert_eq!(ligare.sweep(), None, "six days is not enough");
    assert!(!ligare.closed(&run));
    // The check stands for an hour; a day later the run is looked at again.
    ligare.later(7);
    let said = ligare.sweep().expect("seven days is");
    assert!(
        said.contains(short(&run)) && said.contains("proj"),
        "{said}"
    );
    let reason = ligare.cancelled(&run).expect("closed");
    assert!(
        reason.contains("checkout /wt is gone") && reason.contains("idle 7 days"),
        "{reason}"
    );
}

#[test]
fn a_run_in_a_checkout_that_exists_is_not_closed_for_a_missing_checkout() {
    let ligare = Ligare::new();
    let run = ligare.elsewhere("other", OTHER, "task/x");
    ligare.later(6);
    assert_eq!(ligare.sweep(), None);
    assert!(!ligare.closed(&run));
}

#[test]
fn a_run_idle_for_seven_days_is_closed_in_any_state_and_six_days_is_not() {
    let ligare = Ligare::new();
    // An approved attempt that was never launched: the run is at `launch`.
    let run = ligare.elsewhere("other", OTHER, "task/x");
    ligare.later(6);
    assert_eq!(ligare.sweep(), None);
    ligare.later(7);
    let said = ligare.sweep().expect("said");
    assert!(
        said.contains(short(&run)) && said.contains("other"),
        "{said}"
    );
    let reason = ligare.cancelled(&run).expect("closed");
    assert!(reason.contains("idle 7 days"), "{reason}");
}

#[test]
fn a_session_event_is_activity_for_the_idle_period() {
    let ligare = Ligare::new();
    ligare.without_a();
    let run = ligare.elsewhere("other", OTHER, "task/x");
    ligare.later(6);
    let tx = ligare.world.store.begin().unwrap();
    tx.save_session_event(&SessionRecord {
        key: "e1".into(),
        session: "s".into(),
        run_id: Some(run.clone()),
        event: Event {
            observation: Observation::Brief { topic: "t".into() },
            repo: None,
            tree: None,
            at_ms: 1_000 + 6 * DAY,
        },
    })
    .unwrap();
    tx.commit().unwrap();
    ligare.later(8);
    assert_eq!(ligare.sweep(), None, "touched two days ago");
    assert!(!ligare.closed(&run));
}

#[test]
fn a_run_that_holds_a_live_attempt_or_a_live_lease_is_never_closed() {
    let ligare = Ligare::new();
    let running = ligare.elsewhere("running", OTHER, "task/a");
    let unknown = ligare.elsewhere("unknown", "/unknown", "task/b");
    let leased = ligare.elsewhere("leased", "/leased", "task/c");
    let orphaned = ligare.elsewhere("orphaned", "/orphaned", "task/d");
    ligare.attempt_is(&running, AttemptState::Running);
    ligare.attempt_is(&unknown, AttemptState::OutcomeUnknown);
    ligare.later(30);
    let now = 1_000 + 30 * DAY;
    ligare.lock(&leased, NodeLease::new("agent", now - 1_000, HOUR, None));
    ligare.lock(
        &orphaned,
        NodeLease::new("agent", now - 29 * DAY, HOUR, None),
    );
    // All four are abandoned for 30 days; their branches are gone too.
    for (branch, path) in [
        ("a", OTHER),
        ("b", "/unknown"),
        ("c", "/leased"),
        ("d", "/orphaned"),
    ] {
        let mut graph = ligare.git.0.borrow_mut();
        graph.delete(&format!("refs/heads/task/{branch}"));
        graph.switch(path, "task/else");
    }
    let said = ligare.sweep().expect("one is closed");
    for held in [&running, &unknown, &leased] {
        assert!(!said.contains(short(held)), "{said}");
        assert!(!ligare.closed(held));
    }
    assert!(ligare.closed(&orphaned), "an orphaned lease holds nothing");
}

/// A run that passed its check with nothing left to do: `verified`.
fn verified_run(ligare: &Ligare) {
    let attempt = ligare.world.state(&ligare.a).attempts[0].id.clone();
    // The check runs where the run opened, then the run is back in its checkout.
    ligare.bind(&ligare.a, ROOT, "task/a", "c0");
    ligare.world.backend.running.set(false);
    finish(&ligare.world, &ligare.a, &attempt);
    ligare.bind(&ligare.a, MAIN, "task/a", "c0");
}

#[test]
fn a_settled_run_is_archived_with_its_reason_and_any_other_is_cancelled() {
    let ligare = Ligare::with_policy(POLICY_TEXT);
    verified_run(&ligare);
    let state = ligare.world.state(&ligare.a);
    let status = crate::coordinator::runs::RunStatus::of(
        &state,
        &crate::transfer::Ownership::from_records(&[]),
        false,
    );
    assert!(
        matches!(
            status,
            crate::coordinator::runs::RunStatus::Verified
                | crate::coordinator::runs::RunStatus::Delivered
        ),
        "the fixture settles the run"
    );
    let open = ligare.elsewhere("not-settled", OTHER, "task/open");
    // Both are over: their branches are gone everywhere.
    ligare.git.0.borrow_mut().delete("refs/heads/task/a");
    ligare.git.0.borrow_mut().switch(MAIN, "task/else");
    ligare.git.0.borrow_mut().delete("refs/heads/task/open");
    ligare.git.0.borrow_mut().switch(OTHER, "task/else");
    let payloads = Payloads::default();
    let shelf = Shelf {
        artifacts: &payloads,
        stager: &ligare.world.stager,
    };
    ligare.git.0.borrow_mut().foreign(HERE, "main");
    let said = retire_ended_runs(ligare.context(), Some(shelf), Path::new(HERE))
        .unwrap()
        .expect("said");
    assert!(said.contains("archived 1 run"), "{said}");
    assert!(said.contains("cancelled 1 run"), "{said}");
    let records = ligare.world.store.read().unwrap();
    assert!(records.archive(&ligare.a).unwrap().is_some(), "archived");
    assert_eq!(ligare.cancelled(&ligare.a), None, "not cancelled");
    assert!(ligare.closed(&open));
    assert!(records.archive(&open).unwrap().is_none());
    let reason = records
        .events(&ligare.a)
        .unwrap()
        .into_iter()
        .find_map(|(_, event, _)| event.strip_prefix("archived: ").map(str::to_owned))
        .expect("the archive keeps its reason");
    assert!(reason.contains("task/a no longer exists"), "{reason}");
    assert!(!payloads.0.borrow().is_empty(), "outputs are kept");
}

#[test]
fn a_settled_run_stays_open_when_nothing_can_archive_it() {
    let ligare = Ligare::with_policy(POLICY_TEXT);
    verified_run(&ligare);
    ligare.git.0.borrow_mut().delete("refs/heads/task/a");
    ligare.git.0.borrow_mut().switch(MAIN, "task/else");
    // No ports to archive through: the run is not cancelled in their place.
    assert_eq!(ligare.sweep(), None);
    assert_eq!(ligare.cancelled(&ligare.a), None);
    assert!(
        ligare
            .world
            .store
            .read()
            .unwrap()
            .archive(&ligare.a)
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_run_in_another_repository_is_looked_at_once_an_hour_and_the_sessions_own_every_time() {
    let ligare = Ligare::new();
    let run = ligare.elsewhere("other", OTHER, "task/x");
    assert_eq!(ligare.sweep(), None, "looked at, nothing to close");
    ligare.git.0.borrow_mut().delete("refs/heads/task/x");
    ligare.git.0.borrow_mut().switch(OTHER, "task/else");
    ligare.world.set_clock(1_000 + 30 * 60 * 1000);
    assert_eq!(ligare.sweep(), None, "looked at half an hour ago");
    assert!(!ligare.closed(&run));
    ligare.world.set_clock(1_000 + HOUR + 1);
    assert!(
        ligare.sweep().is_some(),
        "an hour later it is looked at again"
    );
    assert!(ligare.closed(&run));

    // The session's own repository is read anyway: a branch deleted since
    // the last start is noticed at once.
    let own = ligare.another("own");
    ligare.bind(&own, MAIN, "task/own", "c0");
    ligare.git.0.borrow_mut().set("refs/heads/task/own", "c0");
    assert_eq!(
        retire_ended_runs(ligare.context(), None, Path::new(MAIN)).unwrap(),
        None
    );
    ligare.git.0.borrow_mut().delete("refs/heads/task/own");
    ligare.git.0.borrow_mut().switch(MAIN, "task/else");
    let said = retire_ended_runs(ligare.context(), None, Path::new(MAIN))
        .unwrap()
        .expect("noticed at once");
    assert!(said.contains(short(&own)), "{said}");
}

#[test]
fn what_a_look_leaves_is_not_activity_for_the_idle_period() {
    let ligare = Ligare::new();
    ligare.without_a();
    let run = ligare.elsewhere("other", OTHER, "task/x");
    // Looked at every hour for a week: the looks must not keep it alive.
    for hour in 0..(7 * 24) {
        ligare.world.set_clock(1_000 + hour * HOUR + 1);
        assert_eq!(ligare.sweep(), None, "hour {hour}");
    }
    ligare.later(8);
    assert!(ligare.sweep().is_some());
    assert!(ligare.closed(&run));
}

#[test]
fn a_closed_run_stays_readable_with_its_reason() {
    let ligare = Ligare::new();
    let run = ligare.elsewhere("other", OTHER, "task/x");
    ligare.later(8);
    ligare.sweep().expect("closed");
    let listed = crate::coordinator::list_runs(
        &ligare.world.store,
        &crate::coordinator::RunFilter::default(),
    )
    .unwrap();
    let listed = serde_json::to_value(&listed).unwrap();
    let found = listed["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["run_id"] == run)
        .expect("still listed");
    assert_eq!(found["status"], "cancelled");
    assert!(
        found["closed"].as_str().unwrap().contains("idle 8 days"),
        "{found}"
    );
    let searched = crate::coordinator::search_runs(&ligare.world.store, "idle days", None).unwrap();
    let searched = serde_json::to_value(&searched).unwrap();
    assert!(
        searched["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["run_id"] == run),
        "{searched}"
    );
}
