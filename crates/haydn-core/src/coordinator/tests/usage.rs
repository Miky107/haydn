use super::*;

fn tokens(id: &str, limit: u64, verifier: Option<&str>) -> Budget {
    Budget {
        id: id.into(),
        unit: Unit::Tokens,
        limit,
        kind: Kind::Ceiling,
        verifier: verifier.map(Into::into),
    }
}

fn reported(
    world: &World,
    run: &str,
    request_id: &str,
    unit: Unit,
    amount: u64,
    attempt_id: Option<&str>,
) -> Response {
    world.send(
        Request::Submit {
            schema_version: 1,
            run_id: Some(run.into()),
            request_id: request_id.into(),
            expected_revision: None,
            input: Input::ReportUsage {
                unit,
                amount,
                attempt_id: attempt_id.map(Into::into),
            },
        },
        None,
    )
}

fn held(response: &Response) -> Vec<String> {
    let Disposition::UsageRecorded {
        held_budget_ids, ..
    } = &response.disposition
    else {
        panic!("{}", shown(response));
    };
    held_budget_ids.clone()
}

/// The (reported, available, breached) usage of a metered budget.
fn metered(report: &BudgetReport, id: &str) -> (u64, u64, bool) {
    let budget = report
        .budgets
        .iter()
        .find(|budget| budget.declared.budget.id == id)
        .unwrap();
    let Usage::Reported {
        reported,
        available,
        breached,
    } = budget.usage
    else {
        panic!("{id} has no reported usage");
    };
    (reported, available, breached)
}

#[test]
fn a_usage_report_charges_once_per_request_id() {
    let world = World::new(Backend::default());
    let run = world.opened(vec![tokens("tokens", 100, None)], Vec::new());
    assert!(matches!(
        report(&world, &run).budgets[0].usage,
        Usage::Unknown
    ));

    let first = reported(&world, &run, "usage", Unit::Tokens, 40, None);
    let revision = world.revision(&run);
    let replayed = reported(&world, &run, "usage", Unit::Tokens, 40, None);

    assert_eq!(shown(&first), shown(&replayed));
    assert!(held(&first).is_empty());
    assert_eq!(world.revision(&run), revision);
    assert_eq!(metered(&report(&world, &run), "tokens"), (40, 60, false));
}

#[test]
fn a_usage_report_names_a_metered_unit_and_a_known_attempt() {
    let world = World::new(Backend::default());
    let run = world.opened(vec![tokens("tokens", 100, None)], Vec::new());
    let revision = world.revision(&run);

    for refused in [
        reported(&world, &run, "attempts", Unit::Attempts, 1, None),
        reported(&world, &run, "zero", Unit::Tokens, 0, None),
    ] {
        assert!(
            matches!(refused.disposition, Disposition::Rejected(_)),
            "{}",
            shown(&refused)
        );
    }
    let unknown = reported(&world, &run, "unknown", Unit::Tokens, 1, Some("nope"));
    assert!(
        matches!(unknown.disposition, Disposition::Pending(_)),
        "{}",
        shown(&unknown)
    );
    assert_eq!(world.revision(&run), revision);
}

#[test]
fn reported_usage_at_the_ceiling_holds_new_work() {
    let world = World::new(Backend::default());
    let run = world.opened(vec![tokens("tokens", 100, None)], Vec::new());

    let reached = reported(&world, &run, "usage", Unit::Tokens, 120, None);
    assert_eq!(held(&reached), ["tokens"]);
    assert_eq!(metered(&report(&world, &run), "tokens"), (120, 0, true));

    let status = status_of(&world, &run);
    assert_eq!(status["next_action"]["action"], "budget_held");
    assert_eq!(status["next_action"]["budget_ids"][0], "tokens");
    let stopped = continued(&world, &run, 4, Some(world.executor()));
    assert_eq!(stopped["stop"]["reason"], "needs_operator");

    let revision = world.revision(&run);
    let refused = world.reserve(&run, "reserve", "unit");
    let Disposition::BudgetExhausted {
        budget_id, settled, ..
    } = refused.disposition
    else {
        panic!("{}", shown(&refused));
    };
    assert_eq!((budget_id.as_str(), settled), ("tokens", 120));
    assert!(world.state(&run).attempts.is_empty());
    assert_eq!(world.revision(&run), revision);
}

#[test]
fn reported_usage_holds_an_approved_launch() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt_with(vec![tokens("tokens", 10, None)], Vec::new());
    reported(&world, &run, "usage", Unit::Tokens, 10, Some(&attempt));

    let status = status_of(&world, &run);
    assert_eq!(status["next_action"]["action"], "budget_held");
    assert_eq!(status["next_action"]["attempt_id"], attempt.as_str());

    let refused = world.launch(&run, &attempt, Some(world.executor()));
    assert!(
        matches!(refused.disposition, Disposition::BudgetExhausted { .. }),
        "{}",
        shown(&refused)
    );
    assert!(world.backend.calls.borrow().is_empty());
}

#[test]
fn a_verifier_budget_holds_only_its_verifier() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt_with(
        vec![
            tokens("other", 5, Some("lint")),
            tokens("unit", 5, Some("unit")),
        ],
        Vec::new(),
    );

    let recorded = reported(&world, &run, "usage", Unit::Tokens, 7, Some(&attempt));
    assert_eq!(held(&recorded), ["unit"]);
    let report = report(&world, &run);
    assert_eq!(metered(&report, "unit"), (7, 0, true));
    assert!(matches!(
        report
            .budgets
            .iter()
            .find(|budget| budget.declared.budget.id == "other")
            .unwrap()
            .usage,
        Usage::Unknown
    ));
    let status = status_of(&world, &run);
    assert_eq!(status["next_action"]["action"], "budget_held");
    assert_eq!(
        status["next_action"]["budget_ids"].to_string(),
        r#"["unit"]"#
    );
}
