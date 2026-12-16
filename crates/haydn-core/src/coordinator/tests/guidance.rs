//! Each trigger of the table (`crate::triggers`) is told on its condition,
//! once for the run, by whichever agent-facing output comes first, and not
//! without the condition.

use super::*;
use crate::coordinator::{LogEntry, record_log};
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
