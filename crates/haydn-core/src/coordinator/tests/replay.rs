use super::*;
use crate::coordinator::{InputKind, KeepInput, Keeping, case_history, keep_input};

const CASES: &str = r#"
schema_version = 1

[[verifications]]
id = "unit"
stage = "verify"
argv = ["make", "test"]
criterion = "CONTRIBUTING.md#tests"

[verifications.case_report]
format = "tap13"
required_cases = ["header", "footer"]
"#;

const FAILING: &str = "TAP version 13\n1..2\nnot ok 1 - header\nok 2 - footer\n";
const PASSING: &str = "TAP version 13\n1..2\nok 1 - header\nok 2 - footer\n";

fn reserve(world: &World, run: &str, request_id: &str, input: Option<&str>) -> Response {
    world.send(
        Request::Submit {
            schema_version: 1,
            run_id: Some(run.into()),
            request_id: request_id.into(),
            expected_revision: Some(world.revision(run)),
            input: Input::Reserve {
                verifier: "unit".into(),
                subject: "main".into(),
                input: input.map(str::to_owned),
                probe: false,
                selection: Vec::new(),
            },
        },
        None,
    )
}

/// Reserve, approve, launch and supervise one attempt that prints `stdout`.
fn run_once(world: &World, run: &str, step: &str, input: Option<&str>, stdout: &str) -> String {
    let reserved = reserve(world, run, &format!("reserve-{step}"), input);
    let Disposition::Reserved(AttemptDecision { attempt_id, .. }) = reserved.disposition else {
        panic!("{}", shown(&reserved));
    };
    approve(
        &world.store,
        &world.clock,
        &Confirm,
        ApprovalTarget {
            run_id: run,
            attempt_id: &attempt_id,
            standing: None,
        },
        &world.backend,
        None,
    )
    .unwrap();
    let exit_code = i32::from(stdout.contains("not ok"));
    *world.backend.exit.borrow_mut() = Some((exit_code, stdout.into()));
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
    if world.supervisor.0.borrow().len() == handoffs {
        return attempt_id;
    }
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

fn kept_view(world: &World, run: &str) -> serde_json::Value {
    let history = case_history(world.context(), run, Some("header")).unwrap();
    let history = serde_json::to_value(history).unwrap();
    history["cases"][0]["kept_inputs"][0].clone()
}

#[test]
fn a_replay_runs_against_the_kept_input_and_judges_only_that_input() {
    let world = World::with_policy(Backend::default(), CASES);
    let run = world.opened(Vec::new(), Vec::new());
    let unknown = format!("sha256:{}", "0".repeat(64));
    assert!(matches!(
        reserve(&world, &run, "unknown", Some(&unknown)).disposition,
        Disposition::Pending(_)
    ));

    let failed = run_once(&world, &run, "first", None, FAILING);
    let kept = keep_input(
        Keeping {
            context: world.context(),
            artifacts: &world.inputs,
        },
        &KeepInput {
            run_id: &run,
            expected_revision: &world.revision(&run),
            attempt_id: &failed,
            case: "header",
            kind: InputKind::Concrete,
            generator: "hand",
            minimized_from: None,
            bytes: b"minimal header",
        },
    )
    .unwrap();
    let digest = serde_json::to_value(&kept).unwrap()["input"]["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(kept_view(&world, &run)["reproduction"], "unverified");

    let replay = run_once(&world, &run, "replay", Some(&digest), FAILING);
    let calls = world.backend.calls.borrow().clone();
    let created = calls.iter().rev().find(|call| call.starts_with("create"));
    assert_eq!(
        created.unwrap().as_str(),
        format!("create {replay} /snapshot make test </snapshot.input").as_str()
    );
    let shown = show_artifact(&world.store, &world.inputs, &digest).unwrap();
    assert!(shown.references.iter().any(|reference| {
        reference.role == crate::artifacts::Role::LaunchInput
            && reference.attempt_id.as_deref() == Some(replay.as_str())
    }));
    let view = kept_view(&world, &run);
    assert_eq!(view["reproduction"], "reproduced");
    assert_eq!(view["replays"].as_array().unwrap().len(), 1);
    assert_eq!(view["replays"][0], replay.as_str());
    let history = case_history(world.context(), &run, Some("header")).unwrap();
    let observed = serde_json::to_value(history).unwrap()["cases"][0]["observations"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(observed, 1, "a replay is not an observation of the subject");

    run_once(&world, &run, "fixed", Some(&digest), PASSING);
    assert_eq!(kept_view(&world, &run)["reproduction"], "not_reproduced");
}

#[test]
fn a_replay_refuses_an_input_the_store_does_not_hold_intact() {
    let world = World::with_policy(Backend::default(), CASES);
    let run = world.opened(Vec::new(), Vec::new());
    let failed = run_once(&world, &run, "first", None, FAILING);
    let kept = keep_input(
        Keeping {
            context: world.context(),
            artifacts: &world.inputs,
        },
        &KeepInput {
            run_id: &run,
            expected_revision: &world.revision(&run),
            attempt_id: &failed,
            case: "header",
            kind: InputKind::Concrete,
            generator: "hand",
            minimized_from: None,
            bytes: b"minimal header",
        },
    )
    .unwrap();
    let digest = serde_json::to_value(&kept).unwrap()["input"]["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    world
        .inputs
        .0
        .borrow_mut()
        .insert(digest.clone(), b"tampered".to_vec());
    run_once(&world, &run, "replay", Some(&digest), FAILING);
    let state = world.state(&run);
    let receipt = state.attempts[1].receipt.as_ref().unwrap();
    assert_eq!(receipt.outcome, Outcome::LaunchUnavailable);
    assert_eq!(kept_view(&world, &run)["reproduction"], "unverified");
}

#[test]
fn a_policy_requiring_containers_leaves_a_passing_process_receipt_unmet() {
    let gated = |required: &str| {
        let policy = format!(
            "{}verifier_inputs = [\"Makefile\"]\n\
             [delivery]\ntarget_ref = \"refs/heads/main\"\n\
             required_verifiers = [\"unit\"]\nindependent_review = false\n\
             [verification]\nisolation = \"{required}\"\n",
            CASES
        );
        let backend = Backend {
            process: true,
            ..Backend::default()
        };
        let world = World::with_policy(backend, &policy);
        let run = world.opened(Vec::new(), Vec::new());
        run_once(&world, &run, "first", None, PASSING);
        let state = world.state(&run);
        let receipt = state.attempts[0].receipt.as_ref().unwrap();
        assert_eq!(
            receipt.isolation,
            Some(crate::isolation::Isolation::Process)
        );
        let view = world.repositories.open(Path::new(ROOT)).unwrap();
        let blockers = super::super::delivery::unmet_criteria(view.as_ref(), &state, "tree");
        serde_json::to_string(&blockers.unwrap()).unwrap()
    };
    assert_eq!(gated("process"), "[]");
    let blockers: serde_json::Value = serde_json::from_str(&gated("container")).unwrap();
    assert_eq!(
        blockers,
        serde_json::json!([{
            "requirement": "unit",
            "reason": "isolation_below_required",
            "hint": crate::gates::hint("isolation_below_required"),
            "isolation": {"required": "container", "observed": "process"},
        }])
    );
}
