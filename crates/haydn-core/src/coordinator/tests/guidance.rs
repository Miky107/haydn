//! Each trigger of the table (`crate::triggers`) is told on its condition,
//! once for the run, by whichever agent-facing output comes first, and not
//! without the condition.

use super::*;
use crate::coordinator::{
    HookEvent, HookVerdict, LogEntry, Observed, Observer, hook, note_for, record_log,
};
use crate::detect::EntryKind as Entry;
use crate::triggers::NEW_FACT;

const FAILING: &str = "not ok";

const TWO_SCOPES: &str = r#"
schema_version = 1

[[verifications]]
id = "api"
stage = "verify"
argv = ["make", "api"]
criterion = "CONTRIBUTING.md#api"
path_prefixes = ["crates/api"]

[[verifications]]
id = "web"
stage = "verify"
argv = ["make", "web"]
criterion = "CONTRIBUTING.md#web"
path_prefixes = ["crates/web"]

[[generated]]
id = "schemas"
outputs = ["schemas"]
sources = ["crates/api"]
argv = ["make", "schemas"]
"#;

/// Bind the run to the task branch the hooks work on.
fn bound(world: &World, run: &str) {
    world.repositories.0.bound.set(true);
    let mut state = world.state(run);
    state.checkout = Some(task_checkout());
    save(world, run, &state);
}

fn attempt(world: &World, run: &str, step: &str, stdout: &str) -> String {
    let reserved = world.reserve(run, &format!("reserve-{step}"), "unit");
    let Disposition::Reserved(AttemptDecision { attempt_id, .. }) = reserved.disposition else {
        panic!("{}", shown(&reserved));
    };
    approve(
        &world.store,
        &world.clock,
        ApprovalTarget {
            run_id: run,
            attempt_id: &attempt_id,
        },
        &world.backend,
        None,
    )
    .unwrap();
    *world.backend.exit.borrow_mut() = Some((i32::from(stdout.contains("not ok")), stdout.into()));
    let handoffs = world.supervisor.0.borrow().len();
    world.send(
        Request::Launch {
            schema_version: 1,
            run_id: run.into(),
            request_id: format!("launch-{step}"),
            attempt_id: attempt_id.clone(),
        },
        Some(world.executor()),
    );
    assert_ne!(world.supervisor.0.borrow().len(), handoffs);
    let handoff = world.supervisor.0.borrow().last().unwrap().2.clone();
    supervise(
        world.context(),
        run,
        &attempt_id,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();
    attempt_id
}

/// Declare the criterion `id`, proved by the check `verifier`.
fn criterion(world: &World, run: &str, id: &str, verifier: &str) {
    let mut state = world.state(run);
    state.criteria.push(
        serde_json::from_value(serde_json::json!({
            "id": id, "statement": "it holds",
            "proof": {"kind": "check", "verifier": verifier}
        }))
        .unwrap(),
    );
    save(world, run, &state);
}

fn save(world: &World, run: &str, state: &Run) {
    world
        .store
        .0
        .borrow_mut()
        .runs
        .insert(run.into(), serde_json::to_string(state).unwrap());
}

fn log(world: &World, run: &str, kind: Entry, text: &str, tag: Option<&str>) {
    record_log(
        world.context(),
        Path::new(ROOT),
        Some(run.to_owned()),
        LogEntry {
            kind,
            text: Some(text.into()),
            because: None,
            instead: None,
            tag: tag.map(str::to_owned),
            criterion: None,
            hypothesis: None,
            quote_last_user_turn: false,
            source: None,
            agent: None,
        },
        &|_| Some("t1".into()),
    )
    .unwrap();
}

fn guidance(world: &World, run: &str) -> Vec<String> {
    let status = status_of(world, run);
    status["guidance"]
        .as_array()
        .map(|said| {
            said.iter()
                .map(|text| text.as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn observer<'a>(
    world: &'a World,
    working_tree: &'a dyn Fn(&Path) -> Option<String>,
) -> Observer<'a> {
    Observer {
        clock: &world.clock,
        session: Some("s"),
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
    }
}

fn hooked(world: &World, event: &HookEvent) -> HookVerdict {
    let tree = |_: &Path| Some("t1".to_owned());
    hook(
        &world.store,
        &world.repositories,
        &Options,
        None,
        Path::new(ROOT),
        event,
        &observer(world, &tree),
    )
    .unwrap()
}

fn edit(path: &str) -> HookEvent {
    HookEvent::Observe(Observed::Edited(vec![PathBuf::from(ROOT).join(path)]))
}

fn advised(verdict: HookVerdict) -> String {
    match verdict {
        HookVerdict::Advise(said) => said,
        other => panic!("expected advice, got {other:?}"),
    }
}

#[test]
fn two_failed_attempts_with_nothing_learned_between_them_are_told_once() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    criterion(&world, &run, "C", "unit");
    attempt(&world, &run, "one", FAILING);
    assert!(guidance(&world, &run).is_empty(), "one failure is not two");
    attempt(&world, &run, "two", FAILING);

    let told = guidance(&world, &run);
    assert_eq!(told, [NEW_FACT]);
    assert!(guidance(&world, &run).is_empty(), "told once for the run");
    let again = continued(&world, &run, 8, None);
    assert!(again.get("guidance").is_none(), "{again}");
}

#[test]
fn continue_carries_what_status_has_not_told() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    criterion(&world, &run, "C", "unit");
    attempt(&world, &run, "one", FAILING);
    attempt(&world, &run, "two", FAILING);

    let report = continued(&world, &run, 1, None);
    assert_eq!(report["guidance"][0], NEW_FACT, "{report}");
    assert!(guidance(&world, &run).is_empty());
}

#[test]
fn a_log_between_the_failures_is_a_new_fact() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    criterion(&world, &run, "C", "unit");
    attempt(&world, &run, "one", FAILING);
    log(
        &world,
        &run,
        Entry::Note,
        "both assumed the cache is cold",
        None,
    );
    attempt(&world, &run, "two", FAILING);
    assert!(guidance(&world, &run).is_empty());
}

#[test]
fn a_target_names_the_arena_once() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    assert!(guidance(&world, &run).is_empty());
    log(
        &world,
        &run,
        Entry::Note,
        "halve the latency",
        Some("target"),
    );

    let told = guidance(&world, &run);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("haydn:arena"), "{told:?}");
    assert!(!told[0].contains("haydn:performance"), "{told:?}");
    assert!(guidance(&world, &run).is_empty());
}

#[test]
fn a_tag_other_than_target_tells_nothing() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    log(&world, &run, Entry::Note, "the request", Some("request"));
    log(&world, &run, Entry::Note, "a note", None);
    assert!(guidance(&world, &run).is_empty());
}

#[test]
fn a_weakening_tells_the_rule_once() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let mut state = world.state(&run);
    state.weakenings.push(crate::weakening::Weakening {
        kind: crate::weakening::Kind::Waiver,
        subject: "rule".into(),
        reason: "it cannot hold here".into(),
    });
    save(&world, &run, &state);

    let told = guidance(&world, &run);
    assert!(told[0].contains("weakened check"), "{told:?}");
    assert!(guidance(&world, &run).is_empty());
}

#[test]
fn open_criteria_over_disjoint_paths_name_the_parallel_skill() {
    let world = World::with_policy(Backend::default(), TWO_SCOPES);
    let run = world.opened(Vec::new(), Vec::new());
    criterion(&world, &run, "A", "api");
    assert!(guidance(&world, &run).is_empty(), "one criterion");
    criterion(&world, &run, "B", "web");

    let told = guidance(&world, &run);
    assert!(told[0].contains("haydn:parallel"), "{told:?}");
    assert!(guidance(&world, &run).is_empty());
}

#[test]
fn a_single_correction_is_left_to_the_repeated_correction_detector() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    bound(&world, &run);
    crate::coordinator::record_correction(
        world.context(),
        Path::new(ROOT),
        "N1".into(),
        "never do that",
        Vec::new(),
    )
    .unwrap();

    assert!(
        guidance(&world, &run).is_empty(),
        "the detector that names `haydn:prevent` speaks when a correction is said twice"
    );
}

#[test]
fn an_edit_of_a_declared_output_names_impact_in_the_hook_once() {
    let world = World::with_policy(Backend::default(), TWO_SCOPES);
    let run = world.opened(Vec::new(), Vec::new());
    bound(&world, &run);

    assert_eq!(
        hooked(&world, &edit("crates/web/lib.rs")),
        HookVerdict::Allow
    );
    let said = advised(hooked(&world, &edit("schemas/api.json")));
    assert!(
        said.contains("haydn:impact") && said.contains(&run),
        "{said}"
    );
    assert_eq!(
        hooked(&world, &edit("schemas/web.json")),
        HookVerdict::Allow,
        "told once for the run"
    );
    assert!(guidance(&world, &run).is_empty());
}

#[test]
fn a_target_is_told_by_the_first_output_and_not_again_by_the_others() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    bound(&world, &run);
    log(&world, &run, Entry::Note, "all of it", Some("target"));

    let said = advised(hooked(&world, &edit("a.rs")));
    assert!(said.contains("haydn:arena"), "{said}");
    assert!(guidance(&world, &run).is_empty());
    let noted = note_for(
        &world.store,
        &world.repositories,
        &world.clock,
        Path::new(ROOT),
    );
    assert_eq!(noted, None);
}

#[test]
fn a_shell_hook_note_carries_what_is_due() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    bound(&world, &run);
    assert_eq!(
        note_for(
            &world.store,
            &world.repositories,
            &world.clock,
            Path::new(ROOT)
        ),
        None
    );
    log(&world, &run, Entry::Note, "all of it", Some("target"));
    let note = note_for(
        &world.store,
        &world.repositories,
        &world.clock,
        Path::new(ROOT),
    )
    .unwrap();
    assert!(note.contains("haydn:arena"), "{note}");
    assert_eq!(
        note_for(
            &world.store,
            &world.repositories,
            &world.clock,
            Path::new(ROOT)
        ),
        None
    );
}

#[test]
fn a_blocked_stop_says_what_is_due_and_marks_it_told() {
    let world = World::with_policy(Backend::default(), &delivering_policy());
    world.backend.running.set(true);
    let (run, _) = world.approved_attempt();
    bound(&world, &run);
    log(&world, &run, Entry::Note, "all of it", Some("target"));

    let stop = HookEvent::Stop {
        active: false,
        delegated: false,
        reply: None,
    };
    let HookVerdict::Block(reason) = hooked(&world, &stop) else {
        panic!("the unmet gates hold the stop");
    };
    assert!(
        reason.contains("unmet delivery gates") && reason.contains("haydn:arena"),
        "{reason}"
    );
    assert!(guidance(&world, &run).is_empty(), "the hold told it");
}

#[test]
fn a_blocked_stop_names_what_is_unmet_and_scripts_no_reasoning() {
    let world = World::with_policy(Backend::default(), &delivering_policy());
    let run = world.opened(Vec::new(), Vec::new());
    bound(&world, &run);
    criterion(&world, &run, "C", "unit");
    attempt(&world, &run, "one", FAILING);
    attempt(&world, &run, "two", FAILING);

    let stop = HookEvent::Stop {
        active: false,
        delegated: false,
        reply: None,
    };
    let HookVerdict::Block(reason) = hooked(&world, &stop) else {
        panic!("the unmet gates hold the stop");
    };
    assert!(reason.contains("Next action"), "{reason}");
    assert!(
        !reason.contains("assumed") && !reason.contains("a new fact"),
        "a hold does not script how to think: {reason}"
    );
    // The hold did not spend it: the next output still carries it, short.
    let told = guidance(&world, &run);
    assert_eq!(told, [NEW_FACT]);
    assert!(NEW_FACT.len() < 140, "one short sentence: {NEW_FACT}");
}

/// `hooked`, with the working tree `tree` stands for.
fn hooked_on(world: &World, event: &HookEvent, tree: &str) -> HookVerdict {
    let at = |_: &Path| Some(tree.to_owned());
    hook(
        &world.store,
        &world.repositories,
        &Options,
        None,
        Path::new(ROOT),
        event,
        &observer(world, &at),
    )
    .unwrap()
}

#[test]
fn a_user_turn_is_held_at_most_once_however_many_detectors_are_due() {
    let world = World::with_policy(Backend::default(), &delivering_policy());
    let run = world.opened(Vec::new(), Vec::new());
    bound(&world, &run);
    criterion(&world, &run, "C", "unit");
    let stop = HookEvent::Stop {
        active: false,
        delegated: false,
        reply: None,
    };
    world.set_clock(1_000);
    hooked_on(&world, &HookEvent::UserTurn("fix it".into()), "t1");
    world.set_clock(2_000);
    // The delivery gates and the missing report are both due: one hold says both.
    let HookVerdict::Block(first) = hooked_on(&world, &stop, "t1") else {
        panic!("the unmet gates hold the stop");
    };
    assert!(
        first.contains("unmet delivery gates") && first.contains("no `haydn report`"),
        "{first}"
    );
    // New work and a new stop in the same turn: nothing holds it again,
    // and the person is told what is pending.
    world.set_clock(3_000);
    let second = hooked_on(&world, &stop, "t2");
    assert!(matches!(second, HookVerdict::Release(_)), "{second:?}");
    world.set_clock(4_000);
    assert_eq!(hooked_on(&world, &stop, "t2"), HookVerdict::Allow);
    // The user's next turn is a new turn: held again.
    world.set_clock(5_000);
    hooked_on(&world, &HookEvent::UserTurn("and more".into()), "t3");
    world.set_clock(6_000);
    assert!(matches!(
        hooked_on(&world, &stop, "t4"),
        HookVerdict::Block(_)
    ));
}

#[test]
fn a_hold_shows_the_clock_of_a_run_that_declares_a_launch_deadline() {
    let stop = HookEvent::Stop {
        active: false,
        delegated: false,
        reply: None,
    };
    // A run without a deadline shows no clock.
    let world = World::with_policy(Backend::default(), &delivering_policy());
    let run = world.opened(Vec::new(), Vec::new());
    bound(&world, &run);
    let HookVerdict::Block(plain) = hooked(&world, &stop) else {
        panic!("the unmet gates hold the stop");
    };
    assert!(!plain.contains("Time:"), "{plain}");
    // One with a launch deadline shows the real time against it.
    let world = World::with_policy(Backend::default(), &delivering_policy());
    let window = crate::limits::Limit::Elapsed {
        duration_ms: 600_000,
    };
    let run = world.opened(
        Vec::new(),
        vec![deadline(
            "window",
            crate::limits::Governs::NewLaunches,
            window,
        )],
    );
    bound(&world, &run);
    let opened = world.clock.now_ms();
    world.set_clock(opened + 125_000);
    let HookVerdict::Block(timed) = hooked(&world, &stop) else {
        panic!("the unmet gates hold the stop");
    };
    assert!(
        timed.contains("Time: elapsed 125s / 600s before new checks stop launching"),
        "{timed}"
    );
    world.set_clock(opened + 700_000);
    let late = hooked_on(&world, &stop, "t2");
    assert!(
        format!("{late:?}").contains("new checks no longer launch"),
        "{late:?}"
    );
}

#[test]
fn a_released_stop_does_not_spend_what_is_due() {
    let world = World::with_policy(Backend::default(), &delivering_policy());
    world.backend.running.set(true);
    let (run, _) = world.approved_attempt();
    bound(&world, &run);
    let stop = HookEvent::Stop {
        active: false,
        delegated: false,
        reply: None,
    };
    assert!(matches!(hooked(&world, &stop), HookVerdict::Block(_)));
    log(&world, &run, Entry::Note, "all of it", Some("target"));
    // The same hold is not repeated, so it passes without the guidance.
    let released = hooked(&world, &stop);
    assert!(matches!(released, HookVerdict::Release(_)), "{released:?}");
    assert!(!format!("{released:?}").contains("haydn:arena"));
    let told = guidance(&world, &run);
    assert!(told[0].contains("haydn:arena"), "{told:?}");
}
