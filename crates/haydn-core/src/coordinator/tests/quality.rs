//! Test strength across runs (ADR 0099), over the world's ports.

use super::*;
use crate::coordinator::quality as held;
use crate::detect::{EntryKind as Kind, Event};
use crate::quality::{Mutation, Resolution, Sites, Survivor, anchor_of, survivor_id};

/// The mock tree's `Makefile` holds the line `true` under `test:`.
fn survivor(path: &str) -> Survivor {
    let (anchor, anchor_lines) = anchor_of("\ttrue");
    Survivor {
        id: survivor_id(path, &anchor, "true → false", 0),
        path: path.into(),
        anchor,
        anchor_lines,
        operator: "true → false".into(),
        occurrence: 0,
        line: 2,
        before: "true".into(),
        after: "false".into(),
    }
}

fn result(run: &str, survivors: Vec<Survivor>, killed: Vec<String>) -> Mutation {
    Mutation {
        run: run.into(),
        verifier: "unit".into(),
        sites: Sites {
            mutated: survivors.len() + killed.len(),
            killed: killed.len(),
            survived: survivors.len(),
            failed_to_build: 0,
        },
        survivors,
        killed,
    }
}

fn record(world: &World, run: &str, result: Mutation) -> held::Survey {
    held::record_mutation(world.context(), run, "tree", "tree", result)
        .unwrap()
        .expect("the mock repository has a project key")
}

#[test]
fn a_survivor_stays_open_in_a_second_run_and_closes_when_a_later_run_kills_it() {
    let world = World::new(Backend::default());
    let first = world.opened(Vec::new(), Vec::new());
    let held = survivor("Makefile");
    let one = record(
        &world,
        &first,
        result(&first, vec![held.clone()], Vec::new()),
    );
    assert_eq!((one.open_elsewhere, one.resolved.len()), (1, 0));
    // The same project, a later result, still passing on it: still open once.
    let two = record(
        &world,
        &first,
        result(&first, vec![held.clone()], Vec::new()),
    );
    assert_eq!(two.open_elsewhere, 1);
    // A later run's mutants kills it.
    let later = record(
        &world,
        &first,
        result(&first, Vec::new(), vec![held.id.clone()]),
    );
    assert_eq!(later.open_elsewhere, 0);
    assert_eq!(
        later
            .resolved
            .iter()
            .map(|done| (done.id.as_str(), done.how))
            .collect::<Vec<_>>(),
        vec![(held.id.as_str(), Resolution::Killed)]
    );
    // Coming back reopens it.
    let again = record(&world, &first, result(&first, vec![held], Vec::new()));
    assert_eq!(again.open_elsewhere, 1);
}

#[test]
fn a_decision_naming_the_survivor_resolves_it_as_equivalent() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let held = survivor("Makefile");
    record(&world, &run, result(&run, vec![held.clone()], Vec::new()));
    let tx = world.store.begin().unwrap();
    tx.save_session_event(&super::super::ports::SessionRecord {
        key: "journal:decision:1".into(),
        session: String::new(),
        run_id: Some(run.clone()),
        event: Event {
            observation: crate::detect::Observation::Journal {
                entry: Kind::Decision,
                text: format!("{} cannot be told apart from its mutation", held.id),
                because: Some("both branches return the same value".into()),
                instead: None,
                attached: crate::detect::Attached::default(),
                tag: None,
                hypothesis: None,
                source: None,
            },
            repo: None,
            tree: None,
            at_ms: 1,
        },
    })
    .unwrap();
    tx.commit().unwrap();
    let closed = record(&world, &run, result(&run, Vec::new(), Vec::new()));
    assert_eq!(closed.open_elsewhere, 0);
    assert_eq!(closed.resolved.len(), 1);
    assert_eq!(closed.resolved[0].how, Resolution::Equivalent);
    assert_eq!(
        closed.resolved[0].reason.as_deref(),
        Some("both branches return the same value")
    );
    // Equivalent stays closed when the same survivor is seen again.
    let still = record(&world, &run, result(&run, vec![held], Vec::new()));
    assert_eq!(still.open_elsewhere, 0);
}

#[test]
fn a_survivor_whose_region_no_longer_exists_is_resolved_as_deleted() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    // `removed.txt` is not in the candidate: its region does not exist.
    let gone = survivor("removed.txt");
    let closed = record(&world, &run, result(&run, vec![gone], Vec::new()));
    assert_eq!(closed.open_elsewhere, 0);
    assert_eq!(closed.resolved.len(), 1);
    assert_eq!(closed.resolved[0].how, Resolution::Deleted);
}

#[test]
fn a_rejected_attempt_is_a_bundle_artifact_linked_from_the_run_once() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let payloads = Payloads::default();
    let bytes = b"# v2 git bundle\n";
    let link = || {
        held::link_bundle(
            world.context(),
            &payloads,
            &run,
            &held::Rejected {
                subject: "node:n1",
                base: "base-commit",
                head: "head-commit",
                reason: "the approach was wrong",
            },
            bytes,
        )
        .unwrap()
    };
    let bundle = link();
    assert_eq!(bundle.digest, crate::artifacts::digest(bytes));
    assert_eq!(
        (
            bundle.base.as_str(),
            bundle.head.as_str(),
            bundle.reason.as_str()
        ),
        ("base-commit", "head-commit", "the approach was wrong")
    );
    assert_eq!(payloads.get(&bundle.digest, 1024).unwrap().unwrap(), bytes);
    // The store catalogues it under the run, so retention applies.
    let tables = world.store.0.borrow();
    assert!(
        tables
            .references
            .iter()
            .any(|reference| reference.run_id == run && reference.role == Role::Bundle)
    );
    assert!(tables.artifacts.contains_key(&bundle.digest));
    drop(tables);
    // Linking the same attempt again keeps one bundle.
    assert_eq!(link(), bundle);
    assert_eq!(held::bundles(world.context(), &run).unwrap(), [bundle]);
}

#[test]
fn an_adapter_change_needs_a_driver_check_among_the_criteria() {
    let policy = format!(
        "{POLICY_TEXT}\n[quality]\nadapters = [\"adapters/**\"]\n\n[[verifications]]\nid = \"drive\"\nstage = \"verify\"\nargv = [\"make\", \"drive\"]\ncriterion = \"CONTRIBUTING.md#tests\"\nlever = {{ kind = \"driver\", covers = [\"adapters/**\"], feature = {{ reach = \"r\", drive = \"d\", expect = \"e\" }} }}\n"
    );
    let world = World::with_policy(Backend::default(), &policy);
    let run = world.opened(Vec::new(), Vec::new());
    let mut state = world.state(&run);
    assert_eq!(state.quality.adapters, ["adapters/**"]);
    assert!(!held::has_application_check(&state));
    state.criteria = serde_json::from_value(serde_json::json!([
        {"id": "unit", "statement": "units pass", "proof": {"kind": "check", "verifier": "unit"}}
    ]))
    .unwrap();
    assert!(
        !held::has_application_check(&state),
        "a unit check runs no artifact"
    );
    state.criteria = serde_json::from_value(serde_json::json!([
        {"id": "app", "statement": "the app works", "proof": {"kind": "check", "verifier": "drive"}}
    ]))
    .unwrap();
    assert!(held::has_application_check(&state));
}
