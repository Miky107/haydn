use super::*;

fn approve_standing(world: &World, run: &str, attempt: &str, uses: u32) -> Result<Response> {
    approve(
        &world.store,
        &world.clock,
        &Confirm,
        ApprovalTarget {
            run_id: run,
            attempt_id: attempt,
            standing: Some((uses, "grant".into())),
        },
        &world.backend,
        None,
    )
}

fn reserved(world: &World, run: &str, request: &str) -> String {
    let response = world.reserve(run, request, "unit");
    let Disposition::Reserved(AttemptDecision { attempt_id, .. }) = response.disposition else {
        panic!("{}", shown(&response));
    };
    attempt_id
}

/// Settle the latest attempt so another can be reserved.
fn finish(world: &World, run: &str, attempt: &str, request: &str) {
    world.send(
        Request::Cancel {
            schema_version: 1,
            run_id: run.into(),
            request_id: request.into(),
            attempt_id: attempt.into(),
        },
        None,
    );
}

fn latest(world: &World, run: &str) -> AttemptState {
    world.state(run).attempts.last().unwrap().disposition
}

#[test]
fn one_confirmation_approves_later_attempts_up_to_its_uses() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let first = reserved(&world, &run, "first");
    approve_standing(&world, &run, &first, 1).unwrap();
    finish(&world, &run, &first, "cancel-first");

    let second = reserved(&world, &run, "second");
    assert!(latest(&world, &run) == AttemptState::Approved);
    let state = world.state(&run);
    let attempt = state.attempts.last().unwrap();
    assert_eq!(attempt.standing_approval.as_deref(), Some("grant"));
    assert_eq!(attempt.runner, state.attempts[0].runner);
    finish(&world, &run, &second, "cancel-second");

    reserved(&world, &run, "third");
    assert!(latest(&world, &run) == AttemptState::Reserved);
}

#[test]
fn a_revoked_standing_approval_approves_nothing_more() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let first = reserved(&world, &run, "first");
    approve_standing(&world, &run, &first, 5).unwrap();
    finish(&world, &run, &first, "cancel-first");
    revoke_standing(world.context(), &run).unwrap();

    reserved(&world, &run, "second");
    assert!(latest(&world, &run) == AttemptState::Reserved);
}

#[test]
fn a_standing_approval_has_a_bounded_number_of_uses() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let first = reserved(&world, &run, "first");
    for uses in [0, 101] {
        let Err(error) = approve_standing(&world, &run, &first, uses) else {
            panic!("{uses} uses were accepted");
        };
        assert!(error.to_string().contains("1 to 100"), "{error}");
    }
    assert!(latest(&world, &run) == AttemptState::Reserved);
}

#[test]
fn a_host_process_is_approved_one_attempt_at_a_time() {
    let world = World::new(Backend {
        process: true,
        ..Backend::default()
    });
    let run = world.opened(Vec::new(), Vec::new());
    let first = reserved(&world, &run, "first");
    let Err(error) = approve_standing(&world, &run, &first, 2) else {
        panic!("a host process was granted a standing approval");
    };
    assert!(error.to_string().contains("container"), "{error}");
    assert!(latest(&world, &run) == AttemptState::Reserved);
}
