use super::assignments::submit;
use super::*;
use crate::coordinator::LogEntry;
use crate::graph::{Kind, Output, Proposal, Slot};

fn proposal(id: &str, kind: Kind) -> Proposal {
    Proposal {
        id: Some(id.into()),
        kind,
        title: format!("{id} title"),
        after: Vec::new(),
        slots: Vec::new(),
        reads: Vec::new(),
        writes: Vec::new(),
        family: None,
        estimate: 1,
        outputs: Vec::new(),
        replaces: None,
        origin: None,
    }
}

/// Every call is a new request: a replayed one would answer from the record.
fn step(world: &World, run: &str, request_id: &str, input: Input) -> Response {
    static CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    submit(world, run, &format!("{request_id}-{call}"), input)
}

fn add(world: &World, run: &str, node: Proposal) -> Response {
    let request_id = format!("add-{}", node.id.clone().unwrap_or_default());
    step(world, run, &request_id, Input::GraphAdd { node })
}

fn fire(world: &World, run: &str, node: &str, agent: &str) -> Response {
    step(
        world,
        run,
        &format!("fire-{node}-{agent}"),
        Input::GraphFire {
            node: node.into(),
            agent: agent.into(),
            family: None,
        },
    )
}

fn done(world: &World, run: &str, node: &str) -> Response {
    step(
        world,
        run,
        &format!("done-{node}-{}", world.revision(run)),
        Input::GraphDone {
            node: node.into(),
            commit: None,
        },
    )
}

fn log(world: &World, run: &str, text: &str, tag: &str) {
    crate::coordinator::record_log(
        world.context(),
        std::path::Path::new(ROOT),
        Some(run.to_owned()),
        LogEntry {
            kind: crate::detect::EntryKind::Finding,
            text: Some(text.into()),
            because: None,
            instead: None,
            tag: Some(tag.into()),
            criterion: None,
            hypothesis: None,
            quote_last_user_turn: false,
            source: Some("https://example.test/finding".into()),
        },
        &|_| None,
    )
    .unwrap();
}

fn refusal(response: &Response) -> (String, Vec<String>) {
    let Disposition::GraphRefused(ref refusal) = response.disposition else {
        panic!("{}", shown(response));
    };
    (refusal.reason.clone(), refusal.missing.clone())
}

fn changed(response: &Response) -> (crate::graph::State, Vec<String>) {
    let Disposition::GraphChanged(ref change) = response.disposition else {
        panic!("{}", shown(response));
    };
    (change.state.unwrap(), change.newly_enabled.clone())
}

fn nodes(world: &World, run: &str) -> Vec<crate::graph::Node> {
    world.state(run).graph
}

#[test]
fn a_node_fires_only_when_every_slot_is_satisfied_and_the_agent_is_recorded() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    assert_eq!(
        changed(&add(&world, &run, proposal("a", Kind::Research))).0,
        crate::graph::State::Enabled
    );
    let mut waits = proposal("b", Kind::Research);
    waits.after = vec!["a".into()];
    waits.slots = vec![Slot::Entry { tag: "go".into() }];
    assert_eq!(
        changed(&add(&world, &run, waits)).0,
        crate::graph::State::Dormant
    );

    let (reason, missing) = refusal(&fire(&world, &run, "b", "agent-1"));
    assert!(reason.contains("dormant"));
    assert_eq!(missing, ["node a is done", "a journal entry tagged go"]);

    let fired = fire(&world, &run, "a", "agent-1");
    assert_eq!(changed(&fired).0, crate::graph::State::Fired);
    assert!(matches!(
        nodes(&world, &run)[0].progress,
        crate::graph::Progress::Fired { ref agent, .. } if agent == "agent-1"
    ));
    // The journal says which agent took it.
    let events = world
        .store
        .read()
        .unwrap()
        .session_events(None, Some(&run), None)
        .unwrap();
    assert!(
        events
            .iter()
            .any(|record| matches!(&record.event.observation,
        crate::detect::Observation::Journal { text, tag: Some(tag), .. }
            if text.contains("agent-1") && tag == "fired:a"))
    );
    assert!(
        refusal(&fire(&world, &run, "a", "agent-2"))
            .0
            .contains("already fired")
    );

    // Finishing a, and entering the tag, enables b.
    log(&world, &run, "a found it", "a");
    let finished = done(&world, &run, "a");
    assert_eq!(changed(&finished), (crate::graph::State::Done, Vec::new()));
    log(&world, &run, "go", "go");
    assert_eq!(
        crate::coordinator::next(world.context(), &run)
            .unwrap()
            .ready[0]
            .id,
        "b"
    );
}

#[test]
fn the_concurrency_limit_stops_a_fourth_launch() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    for id in ["a", "b", "c", "d"] {
        add(&world, &run, proposal(id, Kind::Research));
    }
    let report = crate::coordinator::next(world.context(), &run).unwrap();
    assert_eq!(report.ready.len(), 3);
    assert_eq!(report.held.len(), 1);
    for (id, agent) in [("a", "1"), ("b", "2"), ("c", "3")] {
        assert_eq!(
            changed(&fire(&world, &run, id, agent)).0,
            crate::graph::State::Fired
        );
    }
    let (reason, _) = refusal(&fire(&world, &run, "d", "4"));
    assert!(
        reason.contains("held back") && reason.contains("concurrency_limit"),
        "{reason}"
    );
    // A failed node frees its place.
    step(
        &world,
        &run,
        "fail-a",
        Input::GraphFail {
            node: "a".into(),
            reason: "the agent gave up".into(),
        },
    );
    assert_eq!(
        changed(&fire(&world, &run, "d", "4")).0,
        crate::graph::State::Fired
    );
}

#[test]
fn done_is_refused_with_the_missing_receipts_and_a_claim_does_not_count() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let mut node = proposal("a", Kind::Custom);
    node.outputs = vec![
        Output::Entry {
            tag: "first".into(),
        },
        Output::Entry {
            tag: "second".into(),
        },
    ];
    add(&world, &run, node);
    fire(&world, &run, "a", "x");
    // A worker saying it is finished, under another tag, is not a receipt.
    log(&world, &run, "all done, trust me", "claim");
    let (_, missing) = refusal(&done(&world, &run, "a"));
    assert_eq!(
        missing,
        [
            "a journal entry tagged first",
            "a journal entry tagged second"
        ]
    );
    log(&world, &run, "one", "first");
    let (_, missing) = refusal(&done(&world, &run, "a"));
    assert_eq!(missing, ["a journal entry tagged second"]);
    log(&world, &run, "two", "second");
    assert_eq!(
        changed(&done(&world, &run, "a")).0,
        crate::graph::State::Done
    );
    assert!(matches!(
        done(&world, &run, "a").disposition,
        Disposition::Unchanged(_)
    ));
}

#[test]
fn a_node_needs_criteria_the_run_has() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let mut node = proposal("a", Kind::Implement);
    node.outputs = vec![Output::Criterion { id: "NOPE".into() }];
    let response = add(&world, &run, node);
    let Disposition::Rejected(ref rejection) = response.disposition else {
        panic!("{}", shown(&response));
    };
    assert!(rejection.reason.contains("NOPE"), "{}", rejection.reason);
}

#[test]
fn a_node_with_dependents_is_replaced_not_retired_and_the_replacement_owes_the_same() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let mut old = proposal("a", Kind::Custom);
    old.outputs = vec![Output::Entry {
        tag: "result".into(),
    }];
    add(&world, &run, old);
    let mut after = proposal("b", Kind::Research);
    after.after = vec!["a".into()];
    add(&world, &run, after);
    let retire = |id: &str, node: &str| {
        step(
            &world,
            &run,
            id,
            Input::GraphRetire {
                node: node.into(),
                reason: "not needed".into(),
            },
        )
    };
    let (reason, waiting) = refusal(&retire("r1", "a"));
    assert!(reason.contains("--replaces"));
    assert_eq!(waiting, ["b"]);

    fire(&world, &run, "a", "x");
    step(
        &world,
        &run,
        "fail-a",
        Input::GraphFail {
            node: "a".into(),
            reason: "wrong approach".into(),
        },
    );
    // Replanning adds a node; it cannot owe less.
    let mut next = proposal("c", Kind::Custom);
    next.replaces = Some("a".into());
    next.outputs = vec![Output::Entry {
        tag: "other".into(),
    }];
    add(&world, &run, next);
    let graph = nodes(&world, &run);
    assert!(graph[2].outputs.contains(&Output::Entry {
        tag: "result".into()
    }));
    assert!(matches!(
        graph[0].progress,
        crate::graph::Progress::Retired { .. }
    ));
    // b now waits for c.
    fire(&world, &run, "c", "y");
    log(&world, &run, "the result", "result");
    log(&world, &run, "the other", "other");
    assert_eq!(changed(&done(&world, &run, "c")).1, ["b"]);
}

#[test]
fn a_paused_run_launches_nothing() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    add(&world, &run, proposal("a", Kind::Research));
    world.send(
        Request::Pause {
            schema_version: 1,
            run_id: run.clone(),
            request_id: "pause".into(),
            reason: None,
        },
        None,
    );
    let report = crate::coordinator::next(world.context(), &run).unwrap();
    assert!(report.ready.is_empty());
    let held = fire(&world, &run, "a", "x");
    assert!(
        matches!(held.disposition, Disposition::TransitionHeld { .. }),
        "{}",
        shown(&held)
    );
}

#[test]
fn only_a_rule_may_claim_an_origin() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let mut node = proposal("a", Kind::Research);
    node.origin = Some("finding_breaks_intent:intent:C1".into());
    add(&world, &run, node);
    assert_eq!(nodes(&world, &run)[0].origin, None);
}

#[test]
fn the_graph_survives_a_round_trip_through_the_store() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let mut node = proposal("a", Kind::Implement);
    node.outputs = vec![Output::Review];
    node.writes = vec!["src".into()];
    add(&world, &run, node);
    let shown = crate::coordinator::show_graph(world.context(), &run).unwrap();
    assert_eq!(shown.nodes.len(), 1);
    assert_eq!(shown.nodes[0].writes, ["src"]);
    let plan = crate::coordinator::plan(world.context(), &run).unwrap();
    assert_eq!(plan.plan.work, 1);
}

#[test]
fn the_framing_appears_once_the_graph_plans_more_work_than_the_policy_allows() {
    use crate::coordinator::resume::{framing, plan};
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    assert!(plan(&world.state(&run)).is_none(), "no nodes, no plan");
    let node = |id: &str, estimate: u32, after: &[&str]| Proposal {
        estimate,
        after: after.iter().map(|id| (*id).to_owned()).collect(),
        ..proposal(id, Kind::Research)
    };
    let limit = world.state(&run).work_kind_limits.framing_above_t1;
    let first = add(&world, &run, node("a", limit, &[]));
    assert!(
        matches!(first.disposition, Disposition::GraphChanged(_)),
        "{}",
        shown(&first)
    );
    let at_threshold = world.state(&run);
    assert_eq!(
        plan(&at_threshold).map(|found| found.t1),
        Some(u64::from(limit))
    );
    assert!(
        framing(&at_threshold).is_none(),
        "work at the threshold is not framed"
    );

    add(&world, &run, node("b", 3, &["a"]));
    let above = world.state(&run);
    let found = plan(&above).expect("the graph has a plan");
    assert_eq!(
        (found.nodes, found.t1, found.t_inf, found.order.as_slice()),
        (
            2,
            u64::from(limit) + 3,
            u64::from(limit) + 3,
            ["a".to_owned(), "b".to_owned()].as_slice()
        )
    );
    let text = framing(&above).expect("work above the threshold is framed");
    assert!(
        text.contains(&format!(
            "Scope: 2 nodes, T1 = {}, T∞ = {}.",
            limit + 3,
            limit + 3
        )),
        "{text}"
    );
    assert!(text.contains("Critical path: a → b."), "{text}");
}
