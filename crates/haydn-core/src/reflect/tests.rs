use super::*;
use crate::detect::{Attached, Detector, FailedAttempt};
use crate::operator::{lesson_id, normalize};

fn record(key: &str, observation: Observation, tree: Option<&str>) -> Recorded {
    Recorded {
        key: key.to_owned(),
        run_bound: true,
        event: Event {
            observation,
            repo: None,
            tree: tree.map(str::to_owned),
            at_ms: 0,
        },
    }
}

fn correction(key: &str, note: &str, repeats: &[&str]) -> Recorded {
    record(
        key,
        Observation::Correction {
            note: note.to_owned(),
            repeats: repeats.iter().map(|id| (*id).to_owned()).collect(),
            doc_rule: None,
            step: None,
        },
        None,
    )
}

fn note(id: &str, text: &str, paths: &[&str]) -> Correction {
    Correction {
        id: id.to_owned(),
        text: text.to_owned(),
        paths: paths.iter().map(|path| (*path).to_owned()).collect(),
    }
}

fn edit(key: &str, path: &str, clock: u32) -> Recorded {
    record(
        key,
        Observation::Edit {
            paths: vec![path.to_owned()],
            attempts: Some(clock),
            agent: None,
        },
        None,
    )
}

fn journal(key: &str, entry: EntryKind, text: &str, tree: &str) -> Recorded {
    record(
        key,
        Observation::Journal {
            entry,
            text: text.to_owned(),
            because: (entry == EntryKind::Decision).then(|| "why".to_owned()),
            instead: None,
            attached: Attached::default(),
            tag: None,
            hypothesis: None,
            source: None,
        },
        Some(tree),
    )
}

fn check(key: &str, attempt: &str, tree: &str) -> Recorded {
    record(
        key,
        Observation::Check {
            verifier: "unit".to_owned(),
            attempt: attempt.to_owned(),
        },
        Some(tree),
    )
}

fn only(facts: &Facts, kind: Kind) -> Vec<Candidate> {
    extract(facts)
        .into_iter()
        .filter(|candidate| candidate.kind == kind)
        .collect()
}

#[test]
fn a_correction_with_paths_goes_to_prevent_with_its_evidence() {
    let facts = Facts {
        events: vec![correction("c1", "n1", &["n0"])],
        notes: vec![note("n1", "Use the path helper.", &["src/paths.rs"])],
        ..Facts::default()
    };
    let [found] = only(&facts, Kind::Correction).try_into().unwrap();
    assert_eq!(found.destination, Destination::Prevent);
    assert_eq!(found.paths, ["src/paths.rs"]);
    assert_eq!(found.evidence, ["event:c1", "note:n1", "note:n0"]);
    assert_eq!(found.lesson.as_deref(), Some("Use the path helper."));
    assert!(found.id.starts_with("rf-") && found.id.len() == 11);
}

#[test]
fn a_correction_without_paths_is_project_judgment() {
    let facts = Facts {
        events: vec![correction("c1", "n1", &[])],
        notes: vec![note("n1", "We write tests first here.", &[])],
        ..Facts::default()
    };
    let [found] = only(&facts, Kind::Correction).try_into().unwrap();
    assert_eq!(found.destination, Destination::Playbook);
}

#[test]
fn a_lesson_another_project_kept_goes_to_the_operators_memory() {
    let mut facts = Facts {
        events: vec![correction("c1", "n1", &[])],
        notes: vec![note("n1", "Ask before  deleting data.", &[])],
        ..Facts::default()
    };
    facts
        .elsewhere
        .insert(normalize("ask before deleting data"));
    let [found] = only(&facts, Kind::Correction).try_into().unwrap();
    assert_eq!(found.destination, Destination::OperatorMemory);
    // A lesson tied to a path never crosses projects.
    facts.notes = vec![note("n1", "Ask before deleting data.", &["src/db.rs"])];
    let [found] = only(&facts, Kind::Correction).try_into().unwrap();
    assert_eq!(found.destination, Destination::Prevent);
}

#[test]
fn a_correction_whose_note_is_gone_still_names_its_evidence() {
    let facts = Facts {
        events: vec![correction("c1", "gone", &[])],
        ..Facts::default()
    };
    let [found] = only(&facts, Kind::Correction).try_into().unwrap();
    assert_eq!(found.evidence, ["event:c1", "note:gone"]);
    assert!(found.lesson.is_none());
}

#[test]
fn a_detector_firing_names_its_detector_and_routes_by_it() {
    let spoke = |detector| {
        record(
            "d",
            Observation::Decision {
                detector,
                scope: "t".to_owned(),
            },
            None,
        )
    };
    for (detector, name, destination, skill) in [
        (
            Detector::MissingEvaluation,
            "missing_evaluation",
            Destination::Trigger,
            Some("evaluate"),
        ),
        (
            Detector::CitedWithoutLoading,
            "cited_without_loading",
            Destination::Trigger,
            None,
        ),
        (
            Detector::AttackThePremise,
            "attack_the_premise",
            Destination::Prevent,
            None,
        ),
        (
            Detector::UnrecordedChoice,
            "unrecorded_choice",
            Destination::Trigger,
            Some("principle-state-assumptions"),
        ),
        (
            Detector::StaleReport,
            "stale_report",
            Destination::Trigger,
            Some("haydn"),
        ),
        (
            Detector::EditWithoutRun,
            "edit_without_run",
            Destination::Trigger,
            Some("build"),
        ),
    ] {
        let facts = Facts {
            events: vec![spoke(detector)],
            ..Facts::default()
        };
        let [found] = only(&facts, Kind::DetectorFiring).try_into().unwrap();
        assert_eq!(found.detector.as_deref(), Some(name));
        assert_eq!(found.destination, destination, "{name}");
        assert_eq!(found.skill.as_deref(), skill, "{name}");
        assert_eq!(found.evidence, ["event:d"]);
    }
}

#[test]
fn a_detector_this_release_does_not_know_routes_to_a_skill_the_agent_names() {
    assert_eq!(
        route_detector("research_first"),
        (Destination::Trigger, Some("principle-research-first"))
    );
    assert_eq!(
        route_detector("repeated_correction"),
        (Destination::Prevent, None)
    );
    assert_eq!(
        route_detector("something_new"),
        (Destination::Trigger, None)
    );
}

#[test]
fn a_generic_delegation_is_read_from_the_launch() {
    let launch = |key, subagent_type: Option<&str>| {
        record(
            key,
            Observation::Agent {
                subagent_type: subagent_type.map(str::to_owned),
                model: None,
                call: None,
            },
            None,
        )
    };
    let facts = Facts {
        events: vec![
            launch("a1", None),
            launch("a2", Some("general-purpose")),
            launch("a3", Some("haydn-reviewer")),
            launch("a4", Some("Explore")),
        ],
        ..Facts::default()
    };
    let found = only(&facts, Kind::DetectorFiring);
    assert_eq!(
        found
            .iter()
            .map(|candidate| candidate.evidence[0].as_str())
            .collect::<Vec<_>>(),
        ["event:a1", "event:a2"]
    );
    assert!(
        found
            .iter()
            .all(|c| c.detector.as_deref() == Some("generic_delegate")
                && c.destination == Destination::Trigger)
    );
    // Without a bound run the detector would not have spoken.
    let mut unbound = launch("a5", None);
    unbound.run_bound = false;
    let facts = Facts {
        events: vec![unbound],
        ..Facts::default()
    };
    assert!(only(&facts, Kind::DetectorFiring).is_empty());
}

fn failing(id: &str, ordinal: u32) -> FailedAttempt {
    FailedAttempt {
        ordinal,
        id: id.to_owned(),
    }
}

#[test]
fn a_criterion_that_failed_twice_with_edits_between_goes_to_prevent_on_those_paths() {
    let facts = Facts {
        events: vec![
            edit("e0", "src/a.rs", 0),
            edit("e1", "src/b.rs", 1),
            edit("e2", "src/c.rs", 2),
        ],
        criteria: vec![CriterionFacts {
            id: "C1".to_owned(),
            met: false,
            failed: vec![failing("a1", 1), failing("a2", 2)],
        }],
        ..Facts::default()
    };
    let [found] = only(&facts, Kind::RepeatedFailure).try_into().unwrap();
    assert_eq!(found.destination, Destination::Prevent);
    // Only the edit made after the first failure and before the second.
    assert_eq!(found.paths, ["src/c.rs"]);
    assert_eq!(
        found.evidence,
        ["criterion:C1", "receipt:a1", "receipt:a2", "event:e2"]
    );
}

#[test]
fn failures_without_edits_between_them_or_a_single_failure_are_not_candidates() {
    let criteria = |failed| {
        vec![CriterionFacts {
            id: "C1".to_owned(),
            met: false,
            failed,
        }]
    };
    let none_between = Facts {
        events: vec![edit("e0", "src/a.rs", 3)],
        criteria: criteria(vec![failing("a1", 1), failing("a2", 2)]),
        ..Facts::default()
    };
    assert!(only(&none_between, Kind::RepeatedFailure).is_empty());
    let once = Facts {
        events: vec![edit("e0", "src/a.rs", 1)],
        criteria: criteria(vec![failing("a1", 1)]),
        ..Facts::default()
    };
    assert!(only(&once, Kind::RepeatedFailure).is_empty());
}

#[test]
fn a_check_the_kind_required_names_the_playbook_that_should_have_steered() {
    let facts = Facts {
        shortfalls: vec![
            (
                "kind:bugfix".to_owned(),
                "bugfix_not_red_to_green".to_owned(),
            ),
            (
                "kind:feature:C2".to_owned(),
                "feature_not_red_first".to_owned(),
            ),
            ("kind:perf".to_owned(), "perf_not_measured".to_owned()),
            (
                "kind:refactor:unit".to_owned(),
                "refactor_not_on_both_trees".to_owned(),
            ),
        ],
        ..Facts::default()
    };
    let found = only(&facts, Kind::MissingCheck);
    assert_eq!(
        found.iter().map(|c| c.skill.as_deref()).collect::<Vec<_>>(),
        [
            Some("bugfix"),
            Some("feature"),
            Some("performance"),
            Some("refactor")
        ]
    );
    assert!(found.iter().all(|c| c.destination == Destination::Trigger));
    assert_eq!(found[0].evidence, ["requirement:kind:bugfix"]);
}

#[test]
fn a_failed_change_that_was_undone_is_a_reverted_hypothesis() {
    let mut results = BTreeMap::new();
    results.insert("a1".to_owned(), CheckResult::Failed);
    let facts = Facts {
        events: vec![
            journal("j0", EntryKind::Note, "start", "T0"),
            edit("e1", "src/a.rs", 0),
            check("k1", "a1", "T1"),
            journal("j2", EntryKind::Note, "back", "T0"),
        ],
        results,
        ..Facts::default()
    };
    let [found] = only(&facts, Kind::RevertedHypothesis).try_into().unwrap();
    assert_eq!(found.destination, Destination::Playbook);
    assert_eq!(
        found.evidence,
        ["event:k1", "receipt:a1", "event:j0", "event:j2", "tree:T0"]
    );
    assert!(only(&facts, Kind::RevertedDecision).is_empty());
}

#[test]
fn a_passing_check_between_is_not_a_reverted_hypothesis() {
    let mut results = BTreeMap::new();
    results.insert("a1".to_owned(), CheckResult::Passed);
    let facts = Facts {
        events: vec![
            journal("j0", EntryKind::Note, "start", "T0"),
            check("k1", "a1", "T1"),
            journal("j2", EntryKind::Note, "back", "T0"),
        ],
        results,
        ..Facts::default()
    };
    assert!(only(&facts, Kind::RevertedHypothesis).is_empty());
}

#[test]
fn a_decision_made_and_then_undone_is_a_reverted_decision() {
    let facts = Facts {
        events: vec![
            journal("j0", EntryKind::Note, "start", "T0"),
            journal("j1", EntryKind::Decision, "keep the flag", "T1"),
            journal("j2", EntryKind::Finding, "found", "T0"),
        ],
        ..Facts::default()
    };
    let [found] = only(&facts, Kind::RevertedDecision).try_into().unwrap();
    assert_eq!(found.destination, Destination::Playbook);
    assert!(found.summary.contains("keep the flag"));
    assert_eq!(
        found.evidence,
        ["event:j1", "event:j0", "event:j2", "tree:T0"]
    );
}

#[test]
fn a_tree_that_never_left_or_never_came_back_is_no_revert() {
    let steady = Facts {
        events: vec![
            journal("j0", EntryKind::Note, "a", "T0"),
            journal("j1", EntryKind::Decision, "d", "T0"),
            journal("j2", EntryKind::Note, "b", "T0"),
        ],
        ..Facts::default()
    };
    assert!(extract(&steady).is_empty());
    let moved = Facts {
        events: vec![
            journal("j0", EntryKind::Note, "a", "T0"),
            journal("j1", EntryKind::Decision, "d", "T1"),
            journal("j2", EntryKind::Note, "b", "T2"),
        ],
        ..Facts::default()
    };
    assert!(extract(&moved).is_empty());
}

#[test]
fn extraction_is_the_same_each_time_and_lists_a_candidate_once() {
    let facts = Facts {
        events: vec![correction("c1", "n1", &[]), correction("c1", "n1", &[])],
        notes: vec![note("n1", "Say it plainly.", &[])],
        ..Facts::default()
    };
    let first = extract(&facts);
    assert_eq!(first.len(), 1);
    assert_eq!(first, extract(&facts));
}

#[test]
fn a_mined_candidate_is_unverified_and_points_at_its_session() {
    let none = BTreeSet::new();
    let found = mined(
        Mined::Correction,
        "Always run the linter first.",
        "transcript:s-12",
        &[],
        None,
        &none,
    )
    .unwrap();
    assert!(found.unverified);
    assert_eq!(found.evidence[0], "transcript:s-12");
    assert_eq!(found.destination, Destination::Playbook);
    let skill = mined(
        Mined::Skill,
        "no one loaded prevent",
        "transcript:s-12",
        &[],
        Some("prevent"),
        &none,
    )
    .unwrap();
    assert_eq!(
        (skill.destination, skill.skill.as_deref()),
        (Destination::Trigger, Some("prevent"))
    );
    let failure = mined(
        Mined::Failure,
        "lint kept failing",
        "transcript:s-12",
        &["src/a.rs".into()],
        None,
        &none,
    )
    .unwrap();
    assert_eq!(failure.destination, Destination::Prevent);
    for bad in [
        mined(Mined::Correction, "x", "s-12", &[], None, &none),
        mined(
            Mined::Correction,
            "x",
            "transcript:bad id",
            &[],
            None,
            &none,
        ),
        mined(Mined::Skill, "x", "transcript:s", &[], None, &none),
        mined(Mined::Failure, "x", "transcript:s", &[], None, &none),
        mined(Mined::Correction, "  ", "transcript:s", &[], None, &none),
    ] {
        assert!(bad.is_err());
    }
}

fn candidate(destination: Destination, skill: Option<&str>) -> Candidate {
    let mut candidate = Candidate::new(
        Kind::Correction,
        None,
        "the user corrected: x".to_owned(),
        vec!["event:c".to_owned()],
        destination,
    );
    candidate.skill = skill.map(str::to_owned);
    candidate.lesson = Some("A lesson.".to_owned());
    candidate
}

#[test]
fn a_trigger_proposal_needs_a_query_and_the_skill_it_is_for() {
    let named = candidate(Destination::Trigger, Some("evaluate"));
    let parsed =
        Proposal::parse(&named, "query = \"have someone else judge this change\"").unwrap();
    assert_eq!(
        parsed,
        Proposal::Trigger {
            skill: "evaluate".to_owned(),
            query: "have someone else judge this change".to_owned()
        }
    );
    assert!(
        Proposal::parse(
            &named,
            "skill = \"build\"\nquery = \"have someone else judge this\""
        )
        .is_err()
    );
    let open = candidate(Destination::Trigger, None);
    assert!(Proposal::parse(&open, "query = \"have someone else judge this\"").is_err());
    assert!(
        Proposal::parse(
            &open,
            "skill = \"Bad Name\"\nquery = \"have someone else judge this\""
        )
        .is_err()
    );
    assert!(Proposal::parse(&open, "skill = \"parallel\"\nquery = \"short\"").is_err());
    assert!(
        Proposal::parse(
            &open,
            "skill = \"parallel\"\nquery = \"two\\nlines are not one query\""
        )
        .is_err()
    );
    assert!(
        Proposal::parse(
            &open,
            "skill = \"parallel\"\nquery = \"split this work across agents\"\nextra = 1"
        )
        .is_err()
    );
}

#[test]
fn the_trigger_patch_adds_the_query_to_the_skills_should_list() {
    let patch = trigger_patch("evaluate", "have someone else judge this").unwrap();
    let value: serde_json::Value = serde_json::from_str(&patch).unwrap();
    assert_eq!(
        value,
        serde_json::json!([{"op": "add", "path": "/evaluate/should/-", "value": "have someone else judge this"}])
    );
}

#[test]
fn a_rule_proposal_is_a_rule_with_a_check_or_a_backlog_item() {
    let prevent = candidate(Destination::Prevent, None);
    let rule = Proposal::parse(
        &prevent,
        "text = \"Build paths with the helper.\"\nlevel = \"lint\"\ncheck = \"path-lint\"\nfault_from = \"abc1234\"",
    )
    .unwrap();
    assert!(matches!(
        rule,
        Proposal::Rule(RuleProposal { check: Some(_), .. })
    ));
    assert!(Proposal::parse(&prevent, "text = \"Wait for the queue.\"").is_ok());
    for bad in [
        "text = \"x\"\nlevel = \"lint\"",
        "text = \"x\"\nlevel = \"doc\"\ncheck = \"c\"",
        "text = \"x\"\ncheck = \"c\"",
        "text = \"x\"\nlevel = \"strict\"\ncheck = \"c\"",
        "text = \"x\"\nfault_from = \"nothex!\"",
        "text = \"  \"",
        "level = \"doc\"",
    ] {
        assert!(Proposal::parse(&prevent, bad).is_err(), "{bad}");
    }
}

const PLAYBOOK: &str = "---\nextends: bugfix\nwhen: a defect in the billing service\n---\n\n- **After** \"State the failure\" Paste the failing request.\n- **Replace** \"Look for siblings\"\n";

#[test]
fn a_playbook_proposal_is_anchored_changes_to_a_bundled_playbook() {
    let playbook = candidate(Destination::Playbook, None);
    assert!(matches!(
        Proposal::parse(&playbook, PLAYBOOK).unwrap(),
        Proposal::Playbook { .. }
    ));
    for bad in [
        "- **After** \"State the failure\" text",
        "---\nwhen: x\n---\n- **After** \"A\" b",
        "---\nextends: nope\nwhen: x\n---\n- **After** \"A\" b",
        "---\nextends: bugfix\n---\n- **After** \"A\" b",
        "---\nextends: bugfix\nwhen: x\n---\n",
        "---\nextends: bugfix\nwhen: x\n---\n- **After** State the failure text",
        "---\nextends: bugfix\nwhen: x\n---\n- **Around** \"A\" text",
        "---\nextends: bugfix\nwhen: x\n---\n- **After** \"A\"",
        "---\nextends: bugfix\nwhen: x\n---\nA paragraph is not a change.",
    ] {
        assert!(Proposal::parse(&playbook, bad).is_err(), "{bad}");
    }
}

#[test]
fn the_operators_memory_takes_no_proposal_text() {
    let lesson = candidate(Destination::OperatorMemory, None);
    assert!(Proposal::parse(&lesson, "anything").is_err());
}

#[test]
fn a_verdict_is_recorded_with_its_reason_and_replaces_the_one_before() {
    let mut ledger = Ledger::new("run-1");
    let playbook = candidate(Destination::Playbook, None);
    assert!(
        ledger
            .record(&playbook, Verdict::Accept, "why", None)
            .is_err()
    );
    assert!(ledger.record(&playbook, Verdict::Reject, "", None).is_err());
    assert!(
        ledger
            .record(&playbook, Verdict::Reject, "one-off", Some(PLAYBOOK))
            .is_err()
    );
    ledger
        .record(&playbook, Verdict::Reject, "one-off", None)
        .unwrap();
    assert_eq!(ledger.pending().count(), 0);
    ledger
        .record(
            &playbook,
            Verdict::Accept,
            "holds for years",
            Some(PLAYBOOK),
        )
        .unwrap();
    assert_eq!(ledger.entries.len(), 1);
    assert_eq!(ledger.pending().count(), 1);
    ledger.settle(&playbook.id, State::Applied { at: "p".to_owned() });
    assert_eq!(ledger.pending().count(), 0);
    assert!(
        ledger
            .record(&playbook, Verdict::Reject, "changed my mind", None)
            .is_err()
    );
}

#[test]
fn a_lesson_that_recurred_is_accepted_without_a_proposal() {
    let mut ledger = Ledger::new("run-1");
    let lesson = candidate(Destination::OperatorMemory, None);
    ledger
        .record(&lesson, Verdict::Accept, "two projects", None)
        .unwrap();
    assert_eq!(ledger.pending().count(), 1);
}

#[test]
fn the_presentation_has_accepted_rejected_and_backlog_sections() {
    let mut ledger = Ledger::new("run-1");
    let first = candidate(Destination::Playbook, None);
    let mut second = candidate(Destination::Trigger, Some("evaluate"));
    second.evidence = vec!["event:z".to_owned()];
    second.id = "rf-22222222".to_owned();
    let mut third = candidate(Destination::Prevent, None);
    third.id = "rf-33333333".to_owned();
    third.summary = "a check could enforce this".to_owned();
    ledger
        .record(&first, Verdict::Accept, "will hold", Some(PLAYBOOK))
        .unwrap();
    ledger
        .record(&second, Verdict::Reject, "a one-off", None)
        .unwrap();
    ledger
        .record(&third, Verdict::Backlog, "needs a lint first", None)
        .unwrap();
    let text = presentation(&ledger);
    let at = |title: &str| text.find(title).unwrap();
    assert!(at("## Accepted") < at("## Rejected") && at("## Rejected") < at("## Backlog"));
    assert!(text.contains("Problem: the user corrected: x"));
    assert!(text.contains("an anchored change to this project's playbook"));
    assert!(text.contains("rf-22222222: a one-off"));
    assert!(text.contains("a check could enforce this"));
    let entry = ledger.entry(&first.id).unwrap();
    let asked = confirmation(entry, "/home/x/playbooks/reflect.md");
    assert!(asked.contains(&first.id) && asked.contains("/home/x/playbooks/reflect.md"));
    assert!(!asked.contains('\n'));
}

#[test]
fn pending_rules_are_written_in_the_policys_shape_and_replaced_when_restated() {
    let first = RuleProposal {
        text: "Build paths with the helper.".to_owned(),
        level: Some("lint".to_owned()),
        check: Some("path-lint".to_owned()),
        fault_from: None,
    };
    let written = add_rule(None, "rf-1", &first).unwrap();
    assert!(written.contains("[[rules]]") && written.contains("level = \"lint\""));
    let restated = RuleProposal {
        level: Some("type".to_owned()),
        text: "build paths   with the helper".to_owned(),
        ..first.clone()
    };
    let again = add_rule(Some(&written), "rf-1", &restated).unwrap();
    assert_eq!(again.lines().filter(|line| *line == "[[rules]]").count(), 1);
    assert!(again.contains("level = \"type\""));
    let backlog = RuleProposal {
        text: "Never edit generated files.".to_owned(),
        level: None,
        check: None,
        fault_from: Some("abc1234".to_owned()),
    };
    let both = add_rule(Some(&again), "rf-2", &backlog).unwrap();
    assert!(both.contains("[[backlog]]") && both.contains("fault_from = \"abc1234\""));
}

fn project(name: &str, key: &str, lessons: &[&str]) -> Sightings {
    lessons.iter().fold(
        Sightings {
            name: name.to_owned(),
            key: key.to_owned(),
            lesson: Vec::new(),
        },
        |sightings, text| sightings.with(text),
    )
}

#[test]
fn a_lesson_met_in_two_projects_is_promoted_with_its_counter() {
    let projects = [
        project("alpha", "aaaa", &["Ask before deleting data."]),
        project("beta", "bbbb", &["ask  before deleting data"]),
        project("gamma", "cccc", &["Only gamma met this."]),
    ];
    let promoted = promote(&projects, None, None).unwrap();
    assert_eq!(promoted.promoted, [lesson_id("ask before deleting data")]);
    assert!(promoted.refused.is_empty());
    assert!(promoted.lessons.contains("Ask before deleting data."));
    assert!(promoted.counters.contains("keys = [\"aaaa\", \"bbbb\"]"));
    assert!(!promoted.lessons.contains("Only gamma"));
    // Promoting again changes nothing.
    let again = promote(&projects, Some(&promoted.lessons), Some(&promoted.counters)).unwrap();
    assert_eq!(
        (again.lessons, again.counters),
        (promoted.lessons, promoted.counters)
    );
}

#[test]
fn a_directory_key_never_counts_toward_promotion() {
    let projects = [
        project("alpha", "aaaa", &["Ask first."]),
        project("beta", "dir-0123456789abcdef", &["Ask first."]),
    ];
    assert!(promote(&projects, None, None).unwrap().promoted.is_empty());
}

#[test]
fn a_lesson_that_names_a_place_stays_in_its_projects() {
    for (text, reason) in [
        ("See https://example.com/doc first.", "it holds a URL"),
        (
            "Read src/config before editing.",
            "it holds something that may name a path",
        ),
        (
            "Edit settings.toml by hand never.",
            "it holds something that may name a path",
        ),
        (
            "Push to git@host:team/tool.git only.",
            "it holds a remote address",
        ),
        (
            "Never touch the alpha service.",
            "it holds a repository's name",
        ),
    ] {
        let projects = [
            project("alpha", "aaaa", &[text]),
            project("beta", "bbbb", &[text]),
        ];
        let promoted = promote(&projects, None, None).unwrap();
        assert!(promoted.promoted.is_empty(), "{text}");
        assert_eq!(promoted.refused.len(), 1, "{text}");
        assert_eq!(promoted.refused[0].reason, reason, "{text}");
    }
}

#[test]
fn the_operators_memory_files_keep_the_homes_shape() {
    let projects = [
        project("alpha", "aaaa", &["Ask first."]),
        project("beta", "bbbb", &["Ask first."]),
    ];
    let promoted = promote(&projects, None, None).unwrap();
    let lessons: toml::Table = toml::from_str(&promoted.lessons).unwrap();
    let lesson = lessons["lesson"][0].as_table().unwrap();
    assert_eq!(lesson["id"].as_str().unwrap(), lesson_id("ask first"));
    assert_eq!(lesson["id"].as_str().unwrap().len(), 32);
    assert!(!lesson.contains_key("applies_when"));
    let counters: toml::Table = toml::from_str(&promoted.counters).unwrap();
    assert_eq!(counters["counter"][0]["kind"].as_str(), Some("lesson"));
}

#[test]
fn normalization_is_the_one_both_branches_define() {
    assert_eq!(
        normalize("  Ask   BEFORE\tdeleting. "),
        "ask before deleting"
    );
    assert_eq!(normalize("Same."), normalize("same"));
}
