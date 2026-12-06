//! A criterion that names a verifier no policy declares says which one, and
//! the step that declares it, instead of leaving the run to "identify or bind
//! the verifier".

use super::binding::{held_for, stop_at};
use super::*;
use crate::coordinator::{Proof, add_criterion, bind_criterion, undeclared_check};

const UNDECLARED: &str = "fortran-contract";

fn check(verifier: &str) -> Proof {
    Proof::Check {
        verifier: verifier.into(),
        case: None,
        require: None,
        examples: None,
    }
}

fn add(world: &World, run: &str, verifier: &str) -> Response {
    add_criterion(
        world.context(),
        run,
        "contract".into(),
        "the contract holds".into(),
        check(verifier),
        false,
        false,
    )
    .unwrap()
}

/// A repository whose policy declares no verifier at all.
fn bare() -> World {
    World::with_policy(Backend::default(), "schema_version = 1\n")
}

#[test]
fn a_check_naming_a_verifier_the_policy_lacks_is_refused_with_the_step_that_declares_it() {
    let world = World::with_policy(Backend::default(), &delivering_policy());
    let run = world.opened(Vec::new(), Vec::new());
    let refused = shown(&add(&world, &run, UNDECLARED));
    assert!(refused.contains(UNDECLARED), "{refused}");
    assert!(refused.contains("declared: unit"), "{refused}");
    assert!(refused.contains("[[verifications]]"), "{refused}");
    assert!(
        refused.contains("haydn revise-policy --adopt-home"),
        "{refused}"
    );
    assert!(world.state(&run).criteria.is_empty());
}

#[test]
fn binding_a_criterion_to_a_verifier_the_policy_lacks_names_it_and_the_step() {
    let world = World::with_policy(Backend::default(), &delivering_policy());
    let run = world.opened(Vec::new(), Vec::new());
    let refused = shown(
        &bind_criterion(world.context(), &run, "contract".into(), UNDECLARED.into()).unwrap(),
    );
    assert!(refused.contains(UNDECLARED), "{refused}");
    assert!(refused.contains("[[verifications]]"), "{refused}");
    assert!(
        refused.contains("haydn revise-policy --adopt-home"),
        "{refused}"
    );
}

#[test]
fn a_policy_that_declares_none_still_lets_a_documented_command_take_the_name() {
    // The contract the references state: `criterion add --check NAME`, then
    // `check NAME --source FILE -- COMMAND`. It is answered, not refused.
    let world = bare();
    let run = world.opened(Vec::new(), Vec::new());
    let recorded = add(&world, &run, UNDECLARED);
    assert!(matches!(
        recorded.disposition,
        Disposition::CriterionRecorded { .. }
    ));
    let note = undeclared_check(world.context(), &run, &check(UNDECLARED))
        .unwrap()
        .expect("the name is not declared");
    assert!(note.contains(UNDECLARED), "{note}");
    assert!(
        note.contains(&format!(
            "haydn check {UNDECLARED} --source FILE -- COMMAND"
        )),
        "{note}"
    );
    assert!(note.contains("[[verifications]]"), "{note}");
    assert!(note.contains("haydn revise-policy --adopt-home"), "{note}");
}

#[test]
fn a_declared_verifier_or_an_attestation_needs_no_note() {
    let world = World::with_policy(Backend::default(), &delivering_policy());
    let run = world.opened(Vec::new(), Vec::new());
    assert_eq!(
        undeclared_check(world.context(), &run, &check("unit")).unwrap(),
        None
    );
    let attest = Proof::Attestation { by: "me".into() };
    assert_eq!(
        undeclared_check(world.context(), &run, &attest).unwrap(),
        None
    );
}

#[test]
fn a_stop_names_the_undeclared_verifier_a_criterion_waits_for() {
    let world = bare();
    let run = world.opened(Vec::new(), Vec::new());
    add(&world, &run, UNDECLARED);
    let held = held_for(stop_at(
        &world,
        &world.repositories,
        &|_| Some("t1".into()),
        "s",
        Path::new(ROOT),
    ));
    assert!(!held.contains("identify or bind"), "{held}");
    assert!(
        held.contains(&format!("`{UNDECLARED}` is not a verifier")),
        "{held}"
    );
    assert!(
        held.contains(&format!(
            "haydn check {UNDECLARED} --source FILE -- COMMAND"
        )),
        "{held}"
    );
}
