use super::*;

pub(super) fn submit(world: &World, run: &str, request_id: &str, input: Input) -> Response {
    world.send(
        Request::Submit {
            schema_version: 1,
            run_id: Some(run.into()),
            request_id: request_id.into(),
            expected_revision: Some(world.revision(run)),
            input,
        },
        None,
    )
}

pub(super) fn assign(
    world: &World,
    run: &str,
    request_id: &str,
    writes: &[&str],
    prerequisites: &[&str],
) -> Response {
    submit(
        world,
        run,
        request_id,
        Input::Assign {
            target_ref: "refs/heads/integration".into(),
            writes: writes.iter().map(|path| (*path).into()).collect(),
            reads: Vec::new(),
            resources: Vec::new(),
            prerequisites: prerequisites.iter().map(|id| (*id).into()).collect(),
            work_branch: None,
            arm: None,
        },
    )
}

pub(super) fn admitted(world: &World, run: &str, request_id: &str, writes: &[&str]) -> String {
    let response = assign(world, run, request_id, writes, &[]);
    let Disposition::AssignmentAdmitted(ref decision) = response.disposition else {
        panic!("{}", shown(&response));
    };
    decision.assignment_id.clone()
}

pub(super) fn retire(world: &World, run: &str, request_id: &str, assignment: &str) -> Response {
    submit(
        world,
        run,
        request_id,
        Input::RetireAssignment {
            assignment_id: assignment.into(),
            reason: "superseded".into(),
        },
    )
}

#[test]
fn disjoint_assignments_are_admitted_and_overlapping_ones_wait() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let parser = admitted(&world, &run, "a", &["src/parser"]);
    admitted(&world, &run, "b", &["src/render"]);

    let nested = assign(&world, &run, "c", &["src/parser/lexer.rs"], &[]);
    let Disposition::AssignmentNotAdmitted(ref refusal) = nested.disposition else {
        panic!("{}", shown(&nested));
    };
    assert_eq!(refusal.overlaps.len(), 1);
    assert_eq!(refusal.overlaps[0].assignment_id, parser);
    assert_eq!(refusal.overlaps[0].paths, ["src/parser/lexer.rs"]);
    assert_eq!(
        world.state(&run).assignments.len(),
        2,
        "a refusal records nothing"
    );

    assert!(matches!(
        retire(&world, &run, "d", &parser).disposition,
        Disposition::AssignmentRetired(_)
    ));
    admitted(&world, &run, "e", &["src/parser/lexer.rs"]);
}

#[test]
fn an_assignment_that_reads_what_active_work_writes_waits_for_it() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let parser = admitted(&world, &run, "a", &["src/parser"]);
    let read = |request_id: &str, reads: &[&str], writes: &[&str]| {
        submit(
            &world,
            &run,
            request_id,
            Input::Assign {
                target_ref: "refs/heads/integration".into(),
                writes: writes.iter().map(|path| (*path).into()).collect(),
                reads: reads.iter().map(|path| (*path).into()).collect(),
                resources: Vec::new(),
                prerequisites: Vec::new(),
                work_branch: None,
                arm: None,
            },
        )
    };
    let waiting = read("b", &["src/parser/**/*.rs"], &["docs"]);
    let Disposition::AssignmentNotAdmitted(ref refusal) = waiting.disposition else {
        panic!("{}", shown(&waiting));
    };
    assert_eq!(refusal.pending_writers.len(), 1);
    assert_eq!(refusal.pending_writers[0].assignment_id, parser);
    assert!(refusal.overlaps.is_empty());
    // Readers of unrelated paths, and several readers of the same ones, go.
    for (id, reads) in [("c", "src/render"), ("d", "src/render")] {
        assert!(matches!(
            read(id, &[reads], &[&format!("out/{id}")]).disposition,
            Disposition::AssignmentAdmitted(_)
        ));
    }
    assert!(matches!(
        retire(&world, &run, "e", &parser).disposition,
        Disposition::AssignmentRetired(_)
    ));
    assert!(matches!(
        read("f", &["src/parser/**/*.rs"], &["docs"]).disposition,
        Disposition::AssignmentAdmitted(_)
    ));
}

#[test]
fn a_glob_that_leaves_the_repository_is_not_read() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let refused = submit(
        &world,
        &run,
        "a",
        Input::Assign {
            target_ref: "refs/heads/integration".into(),
            writes: vec!["src".into()],
            reads: vec!["../secrets".into()],
            resources: Vec::new(),
            prerequisites: Vec::new(),
            work_branch: None,
            arm: None,
        },
    );
    assert!(matches!(refused.disposition, Disposition::Rejected(_)));
}

#[test]
fn an_assignment_waits_for_the_results_it_consumes() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let schema = admitted(&world, &run, "a", &["schema"]);

    let waiting = assign(&world, &run, "b", &["src"], &[&schema]);
    let Disposition::AssignmentNotAdmitted(ref refusal) = waiting.disposition else {
        panic!("{}", shown(&waiting));
    };
    assert_eq!(refusal.pending_prerequisites, std::slice::from_ref(&schema));

    assert!(matches!(
        assign(&world, &run, "c", &["src"], &["missing"]).disposition,
        Disposition::Rejected(_)
    ));
    retire(&world, &run, "d", &schema);
    assert!(matches!(
        assign(&world, &run, "e", &["src"], &[&schema]).disposition,
        Disposition::Rejected(_)
    ));
}

#[test]
fn retiring_twice_is_unchanged_and_unknown_assignments_are_pending() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let id = admitted(&world, &run, "a", &["src"]);
    assert!(matches!(
        retire(&world, &run, "b", &id).disposition,
        Disposition::AssignmentRetired(_)
    ));
    assert!(matches!(
        retire(&world, &run, "c", &id).disposition,
        Disposition::Unchanged(_)
    ));
    assert!(matches!(
        retire(&world, &run, "d", "nobody").disposition,
        Disposition::Pending(_)
    ));
}

#[test]
fn an_assignment_writes_only_inside_the_run_scope() {
    let world = World::new(Backend::default());
    let opened = world.send(
        Request::Submit {
            schema_version: 1,
            run_id: None,
            request_id: "open".into(),
            expected_revision: None,
            input: Input::Open {
                repository: ROOT.into(),
                baseline: "main".into(),
                policy_ref: "main".into(),
                scope: vec!["src".into()],
                instruction_files: Vec::new(),
                budgets: Vec::new(),
                deadlines: Vec::new(),
                existing_work: None,
                work_kind: None,
                description: None,
                playbooks: Vec::new(),
            },
        },
        None,
    );
    let Disposition::Accepted { ref run_id, .. } = opened.disposition else {
        panic!("{}", shown(&opened));
    };
    let outside = assign(&world, run_id, "a", &["src/lib.rs", "docs"], &[]);
    let Disposition::Rejected(ref rejection) = outside.disposition else {
        panic!("{}", shown(&outside));
    };
    assert_eq!(rejection.paths.as_deref(), Some(&["docs".to_owned()][..]));
    assert!(matches!(
        assign(&world, run_id, "b", &[], &[]).disposition,
        Disposition::Rejected(_)
    ));
}
