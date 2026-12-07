use super::*;

fn document(layer: Layer, file: &str, text: &str) -> Document {
    Document {
        layer,
        file: file.to_owned(),
        path: file.to_owned(),
        text: text.to_owned(),
    }
}

fn playbook(extends: &str, changes: &[&str]) -> String {
    format!(
        "---\nextends: {extends}\nwhen: a request this team serves\n---\n\n# Team\n\n{}\n",
        changes.join("\n")
    )
}

fn texts(composition: &Composition) -> Vec<&str> {
    composition
        .steps
        .iter()
        .map(|step| step.text.as_str())
        .collect()
}

fn position(composition: &Composition, words: &str) -> usize {
    composition
        .steps
        .iter()
        .position(|step| step.text.contains(words))
        .unwrap_or_else(|| panic!("no step has {words:?}"))
}

#[test]
fn the_bundled_playbooks_are_the_skills_of_type_playbook() {
    let listed: toml::Table =
        toml::from_str(include_str!("../../../../plugin/skills.toml")).unwrap();
    let mut declared: Vec<&str> = listed["skills"]
        .as_table()
        .unwrap()
        .iter()
        .filter(|(_, skill)| skill["type"].as_str() == Some("playbook"))
        .map(|(name, _)| name.as_str())
        .collect();
    declared.sort_unstable();
    let mut bundled = stems();
    bundled.sort_unstable();
    assert_eq!(bundled, declared);
    for stem in bundled {
        assert!(
            !bundled_steps(stem).unwrap().is_empty(),
            "{stem} has no steps"
        );
    }
}

#[test]
fn every_gated_lead_still_starts_a_bundled_step() {
    for (kind, stem, leads) in GATED {
        let steps = bundled_steps(stem).unwrap();
        for lead in *leads {
            let found = steps
                .iter()
                .filter(|step| gated(Some(*kind), stem, step))
                .any(|step| step.starts_with(&format!("**{lead}")));
            assert!(found, "no {stem} step starts with {lead:?}");
        }
    }
}

#[test]
fn a_kind_names_the_playbook_it_selects() {
    for kind in WorkKind::ALL {
        if let Some(stem) = kind_stem(kind) {
            assert!(bundled_steps(stem).is_some(), "{stem}");
            assert_eq!(stem_kind(stem), Some(kind));
        }
    }
    assert_eq!(kind_stem(WorkKind::Oneliner), None);
}

#[test]
fn frontmatter_reads_scalars_flow_lists_block_lists_and_comments() {
    let scalar = parse("---\nextends: bugfix, feature # both\nwhen: \"a: b\"\n---\n");
    assert_eq!(scalar.extends, ["bugfix", "feature"]);
    assert_eq!(scalar.when, "a: b");
    let flow = parse("---\nextends: [\"bugfix\", 'feature']\nwhen: x\n---\n");
    assert_eq!(flow.extends, ["bugfix", "feature"]);
    let block = parse("---\nextends:\n  - bugfix\n  # skip\n  - \"feature\"\nwhen: x\n---\n");
    assert_eq!(block.extends, ["bugfix", "feature"]);
    let standalone = parse("---\nextends:\nwhen: x\n---\n");
    assert!(standalone.extends.is_empty());
    let crlf = parse(
        "\u{feff}---\r\nextends: bugfix\r\nwhen: x\r\n---\r\n- **After** \"State the failure\" add\r\n",
    );
    assert_eq!(crlf.extends, ["bugfix"]);
    assert_eq!(crlf.changes.len(), 1);
    assert_eq!(crlf.changes[0].line, 5);
}

#[test]
fn a_playbook_without_when_is_a_problem() {
    let parsed = parse("---\nextends: bugfix\n---\n");
    assert_eq!(parsed.problems[0].kind, ProblemKind::MissingWhen);
    assert_eq!(
        parse("no frontmatter\n").problems[0].kind,
        ProblemKind::MissingWhen
    );
}

#[test]
fn changes_are_list_items_outside_fences_with_a_straight_quoted_anchor() {
    let text = "---\nextends: bugfix\nwhen: x\n---\n\n\
        - **After** \"State the failure\": run the linter\n  and the formatter\n\
        1. **Before** \"Name the first wrong place\" note the suspect\n\
        - **Replace** \"Look for earlier work\"\n\
        - **In** \"Verify\" use the CI image\n\
        - **After** “curly” not an anchor\n\
        - **Replace** nothing quoted\n\
        ```\n- **After** \"State the failure\" inside a fence\n```\n\
        **After** \"State the failure\" not a list item\n";
    let parsed = parse(text);
    let verbs: Vec<_> = parsed.changes.iter().map(|c| (c.verb, c.line)).collect();
    assert_eq!(
        verbs,
        [
            (Verb::After, 6),
            (Verb::Before, 8),
            (Verb::Replace, 9),
            (Verb::In, 10)
        ]
    );
    assert_eq!(parsed.changes[0].text, "run the linter and the formatter");
    assert_eq!(parsed.changes[1].text, "note the suspect");
    assert_eq!(parsed.changes[2].text, "");
    assert_eq!(
        parsed
            .problems
            .iter()
            .filter(|problem| problem.kind == ProblemKind::NoAnchor)
            .count(),
        2
    );
}

#[test]
fn a_pstack_format_playbook_composes() {
    let text = playbook(
        "bugfix",
        &[
            "- **After** \"State the failure\" Write the failing command in the ticket.",
            "- **Before** \"Name the first wrong place\": Print the suspect's owner.",
            "- **In** \"Fix at the owner\" Prefer the smallest module.",
            "- **Replace** \"Look for siblings\" Look for siblings in the changelog.",
        ],
    );
    let documents = [document(
        Layer::Repository,
        ".agents/playbooks/team.md",
        &text,
    )];
    let composed = compose("bugfix", None, &documents, &[]).unwrap();
    let bundled = bundled_steps("bugfix").unwrap();
    assert_eq!(composed.steps.len(), bundled.len() + 2);
    assert!(
        composed
            .changes
            .iter()
            .all(|change| change.status == Status::Applied)
    );
    assert_eq!(
        position(&composed, "Write the failing command") + 1,
        position(&composed, "State the failure") + 2
    );
    assert_eq!(
        position(&composed, "Print the suspect's owner") + 1,
        position(&composed, "Name the first wrong place")
    );
    let owner = &composed.steps[position(&composed, "Fix at the owner")];
    assert_eq!(owner.notes[0].text, "Prefer the smallest module.");
    let replaced = &composed.steps[position(&composed, "Look for siblings in the changelog")];
    assert!(
        replaced
            .replaces
            .as_ref()
            .unwrap()
            .contains("Look for siblings")
    );
    assert_eq!(composed.playbooks[0].file, ".agents/playbooks/team.md");
    assert!(
        composed
            .text()
            .contains("[After repository .agents/playbooks/team.md:8]")
    );
    assert!(
        composed
            .text()
            .contains("   In: Prefer the smallest module.")
    );
}

#[test]
fn an_exact_anchor_applies_once() {
    let text = playbook(
        "bugfix",
        &["- **After** \"Name the first wrong place\" add one"],
    );
    let composed = compose(
        "bugfix",
        None,
        &[document(Layer::Project, "a.md", &text)],
        &[],
    )
    .unwrap();
    assert_eq!(composed.changes.len(), 1);
    assert_eq!(composed.changes[0].status, Status::Applied);
    assert_eq!(
        composed
            .steps
            .iter()
            .filter(|s| s.text == "add one")
            .count(),
        1
    );
}

#[test]
fn an_anchor_may_quote_the_words_of_a_step_without_its_markdown() {
    let text = playbook(
        "bugfix",
        &["- **After** \"Reproduce it with the repository's verifier\" add one"],
    );
    let composed = compose(
        "bugfix",
        None,
        &[document(Layer::Project, "a.md", &text)],
        &[],
    )
    .unwrap();
    assert_eq!(composed.changes[0].status, Status::Applied);
}

#[test]
fn a_missing_anchor_is_reported_and_not_applied() {
    let text = playbook("bugfix", &["- **After** \"A step nobody wrote\" add one"]);
    let composed = compose(
        "bugfix",
        None,
        &[document(Layer::Project, "a.md", &text)],
        &[],
    )
    .unwrap();
    assert_eq!(composed.steps.len(), bundled_steps("bugfix").unwrap().len());
    let change = &composed.changes[0];
    assert_eq!(change.status, Status::Unanchored);
    let problem = change.problem.as_ref().unwrap();
    assert_eq!(problem.kind, ProblemKind::NotFound);
    assert_eq!(problem.line, Some(8));
}

#[test]
fn an_ambiguous_anchor_is_reported_and_not_applied() {
    let text = playbook("bugfix", &["- **After** \"scripts/haydn\" add one"]);
    let composed = compose(
        "bugfix",
        None,
        &[document(Layer::Project, "a.md", &text)],
        &[],
    )
    .unwrap();
    assert_eq!(composed.steps.len(), bundled_steps("bugfix").unwrap().len());
    assert_eq!(
        composed.changes[0].problem.as_ref().unwrap().kind,
        ProblemKind::Ambiguous
    );
}

#[test]
fn a_missing_stem_is_reported_by_check_and_leaves_the_others_alone() {
    let text = playbook(
        "bugfix, gone",
        &["- **After** \"State the failure\" add one"],
    );
    let documents = [document(Layer::Project, "a.md", &text)];
    let report = check(&documents, None, &[]);
    assert!(!report.ok);
    assert_eq!(
        report.playbooks[0].problems[0].kind,
        ProblemKind::UnknownStem
    );
    assert!(compose("gone", None, &documents, &[]).is_none());
    assert_eq!(
        compose("bugfix", None, &documents, &[]).unwrap().steps[1].text,
        "add one"
    );
}

#[test]
fn a_change_that_anchors_in_another_stem_belongs_to_that_stem() {
    let text = playbook(
        "bugfix, refactor",
        &["- **After** \"Say what improves\" add one"],
    );
    let documents = [document(Layer::Project, "a.md", &text)];
    let bug = compose("bugfix", None, &documents, &[]).unwrap();
    assert!(bug.changes.is_empty());
    assert_eq!(bug.steps.len(), bundled_steps("bugfix").unwrap().len());
    let refactor = compose("refactor", None, &documents, &[]).unwrap();
    assert_eq!(refactor.changes[0].status, Status::Applied);
    assert!(check(&documents, None, &[]).ok);
}

#[test]
fn a_change_in_a_standalone_playbook_has_no_base() {
    let text = playbook("", &["- **After** \"State the failure\" add one"]);
    let documents = [document(Layer::Project, "a.md", &text)];
    let report = check(&documents, None, &[]);
    assert_eq!(report.playbooks[0].problems[0].kind, ProblemKind::NoBase);
}

#[test]
fn each_change_form_has_its_effect() {
    let text = playbook(
        "refactor",
        &[
            "- **After** \"Subtract first\" after-text",
            "- **Before** \"Subtract first\" before-text",
            "- **Replace** \"Measure\" replaced-text",
            "- **Replace** \"Expectations stay\"",
            "- **In** \"Find the consumers\" in-text",
        ],
    );
    let composed = compose(
        "refactor",
        None,
        &[document(Layer::Project, "a.md", &text)],
        &[],
    )
    .unwrap();
    assert!(
        composed.changes.iter().all(|c| c.status == Status::Applied),
        "{:?}",
        composed.changes
    );
    let steps = texts(&composed);
    let subtract = position(&composed, "**Subtract first.**");
    assert_eq!(steps[subtract - 1], "before-text");
    assert_eq!(steps[subtract + 1], "after-text");
    assert!(steps.contains(&"replaced-text"));
    assert!(!steps.iter().any(|s| s.starts_with("**Measure**")));
    assert!(
        !steps
            .iter()
            .any(|s| s.starts_with("**Expectations stay.**"))
    );
    assert_eq!(
        composed.steps[position(&composed, "**Find the consumers**")].notes[0].text,
        "in-text"
    );
    assert_eq!(
        composed.steps.iter().map(|s| s.n).collect::<Vec<_>>(),
        (1..=composed.steps.len()).collect::<Vec<_>>()
    );
}

#[test]
fn an_after_with_nothing_to_add_is_reported() {
    let text = playbook("bugfix", &["- **After** \"State the failure\""]);
    let documents = [document(Layer::Project, "a.md", &text)];
    let composed = compose("bugfix", None, &documents, &[]).unwrap();
    assert_eq!(
        composed.changes[0].problem.as_ref().unwrap().kind,
        ProblemKind::EmptyChange
    );
    assert!(!check(&documents, None, &[]).ok);
}

#[test]
fn layers_apply_in_order_and_each_on_top_of_the_previous() {
    let operator = playbook(
        "bugfix",
        &[
            "- **After** \"State the failure\" from-operator",
            "- **In** \"Reproduce it\" operator-note",
        ],
    );
    let project = playbook(
        "bugfix",
        &[
            "- **After** \"State the failure\" from-project",
            "- **Replace** \"Look for earlier work\" project-replaces",
        ],
    );
    let repository = playbook(
        "bugfix",
        &[
            "- **After** \"State the failure\" from-repository",
            "- **Replace** \"Look for earlier work\" repository-replaces",
        ],
    );
    // Given out of order on purpose.
    let documents = [
        document(Layer::Repository, ".agents/playbooks/z.md", &repository),
        document(Layer::Operator, "operator/b.md", &operator),
        document(Layer::Project, "project/a.md", &project),
    ];
    let composed = compose("bugfix", None, &documents, &[]).unwrap();
    let steps = texts(&composed);
    let at = position(&composed, "State the failure");
    assert_eq!(
        &steps[at + 1..at + 4],
        ["from-operator", "from-project", "from-repository"]
    );
    assert_eq!(
        composed
            .playbooks
            .iter()
            .map(|p| p.layer)
            .collect::<Vec<_>>(),
        [Layer::Operator, Layer::Project, Layer::Repository]
    );
    assert!(steps.contains(&"repository-replaces"));
    assert!(!steps.contains(&"project-replaces"));
    assert_eq!(
        composed.changes.iter().map(|c| c.layer).collect::<Vec<_>>(),
        [
            Layer::Operator,
            Layer::Operator,
            Layer::Project,
            Layer::Project,
            Layer::Repository,
            Layer::Repository
        ]
    );
}

#[test]
fn files_of_one_layer_apply_by_name() {
    let (b, a) = (
        playbook("bugfix", &["- **After** \"State the failure\" from-b"]),
        playbook("bugfix", &["- **After** \"State the failure\" from-a"]),
    );
    let documents = [
        document(Layer::Project, "b.md", &b),
        document(Layer::Project, "a.md", &a),
    ];
    let composed = compose("bugfix", None, &documents, &[]).unwrap();
    let at = position(&composed, "State the failure");
    assert_eq!(&texts(&composed)[at + 1..at + 3], ["from-a", "from-b"]);
}

#[test]
fn a_replace_of_a_gated_step_is_refused_unless_adopted() {
    let text = playbook(
        "bugfix",
        &[
            "- **Replace** \"Add the regression test\" write it later",
            "- **After** \"Add the regression test\" also add a fuzz case",
            "- **In** \"Add the regression test\" name it after the ticket",
            "- **Replace** \"Look for siblings\" a step no gate rests on",
        ],
    );
    let documents = [document(Layer::Project, "a.md", &text)];
    let composed = compose("bugfix", None, &documents, &[]).unwrap();
    let statuses: Vec<_> = composed.changes.iter().map(|c| c.status).collect();
    assert_eq!(
        statuses,
        [
            Status::Refused,
            Status::Applied,
            Status::Applied,
            Status::Applied
        ]
    );
    let steps = texts(&composed);
    assert!(!steps.contains(&"write it later"));
    assert!(steps.contains(&"also add a fuzz case"));
    let refused = &composed.changes[0];
    assert_eq!(refused.problem.as_ref().unwrap().kind, ProblemKind::Refused);
    let digest = refused.change_digest.clone().unwrap();
    assert!(!check(&documents, None, &[]).ok);

    let adopted = compose("bugfix", None, &documents, std::slice::from_ref(&digest)).unwrap();
    assert_eq!(adopted.changes[0].status, Status::Applied);
    assert!(texts(&adopted).contains(&"write it later"));
    assert!(check(&documents, None, &[digest]).ok);
}

#[test]
fn a_removal_of_a_gated_step_is_refused_too() {
    let text = playbook("bugfix", &["- **Replace** \"Reproduce it\""]);
    let composed = compose(
        "bugfix",
        None,
        &[document(Layer::Project, "a.md", &text)],
        &[],
    )
    .unwrap();
    assert_eq!(composed.changes[0].status, Status::Refused);
    assert!(
        composed
            .steps
            .iter()
            .any(|s| s.text.starts_with("**Reproduce it**"))
    );
}

#[test]
fn the_gates_are_those_of_the_runs_kind() {
    let text = playbook(
        "bugfix",
        &["- **Replace** \"Add the regression test\" later"],
    );
    let documents = [document(Layer::Project, "a.md", &text)];
    // A oneliner has no failing-first gate, so no bugfix step is protected.
    let oneliner = compose("bugfix", Some(WorkKind::Oneliner), &documents, &[]).unwrap();
    assert_eq!(oneliner.changes[0].status, Status::Applied);
    // The kind's gates protect the steps of its own playbook only.
    let other = compose("bugfix", Some(WorkKind::Feature), &documents, &[]).unwrap();
    assert_eq!(other.changes[0].status, Status::Applied);
    let kept = compose("bugfix", Some(WorkKind::Bugfix), &documents, &[]).unwrap();
    assert_eq!(kept.changes[0].status, Status::Refused);
}

#[test]
fn a_playbook_with_no_numbered_steps_has_each_paragraph_and_list_item_as_a_step() {
    let body = [
        "First paragraph",
        "continues here.",
        "",
        "- an item",
        "- another",
        "",
        "# Heading",
        "",
        "Last.",
    ];
    assert_eq!(
        steps_of(&body),
        [
            "First paragraph continues here.",
            "an item",
            "another",
            "Last."
        ]
    );
}

#[test]
fn numbered_steps_swallow_their_continuations() {
    let body = [
        "Intro.",
        "",
        "1. **One** first",
        "   line",
        "2) **Two**",
        "",
        "```",
        "3. not a step",
        "```",
        "",
        "Trailing paragraph.",
    ];
    assert_eq!(steps_of(&body), ["**One** first line", "**Two**"]);
}

#[test]
fn a_kind_selects_the_playbooks_that_extend_its_stem() {
    let extending = playbook("bugfix", &[]);
    let other = playbook("feature", &[]);
    let standalone = playbook("", &[]);
    let documents = [
        document(Layer::Repository, "r.md", &extending),
        document(Layer::Operator, "o.md", &other),
        document(Layer::Project, "p.md", &standalone),
    ];
    let chosen: Vec<_> = selected(&documents, WorkKind::Bugfix)
        .into_iter()
        .map(|d| d.file.as_str())
        .collect();
    assert_eq!(chosen, ["r.md"]);
    assert!(selected(&documents, WorkKind::Oneliner).is_empty());
    let listed = list(&documents, Some(WorkKind::Bugfix));
    assert_eq!(
        listed
            .iter()
            .map(|l| (l.file.as_str(), l.selected))
            .collect::<Vec<_>>(),
        [("o.md", false), ("p.md", false), ("r.md", true)]
    );
    assert!(listed[1].extends.is_empty());
    assert_eq!(listed[1].when, "a request this team serves");
}

#[test]
fn the_digest_follows_the_text() {
    let a = document(Layer::Project, "a.md", "x");
    let b = document(Layer::Project, "a.md", "y");
    assert_ne!(a.digest(), b.digest());
    assert!(a.digest().starts_with("sha256:"));
    assert_eq!(
        a.digest(),
        document(Layer::Operator, "other.md", "x").digest()
    );
}

#[test]
fn check_fails_after_a_bundled_step_changes() {
    // The same playbook against the bundle as shipped, then against a bundle
    // whose release rewrote the step the change anchors on.
    let text = playbook(
        "bugfix",
        &["- **After** \"Name the first wrong place\" Print the owner."],
    );
    let documents = [document(Layer::Project, "a.md", &text)];
    assert!(check(&documents, None, &[]).ok);

    let (_, shipped) = BUNDLED.iter().find(|(stem, _)| *stem == "bugfix").unwrap();
    let rewritten = shipped.replace("Name the first wrong place", "Locate the origin");
    assert_ne!(&rewritten, shipped);
    let other = [("bugfix", rewritten.as_str())];
    let after = check_in(Bundle(&other), &documents, None, &[]);
    assert!(!after.ok);
    let problem = &after.playbooks[0].problems[0];
    assert_eq!(problem.kind, ProblemKind::NotFound);
    assert_eq!(problem.line, Some(8));
    let composed = compose_in(Bundle(&other), "bugfix", None, &documents, &[]).unwrap();
    assert_eq!(composed.changes[0].status, Status::Unanchored);
    assert!(!texts(&composed).contains(&"Print the owner."));
    // A bundle without the stem is reported too.
    let gone = check_in(Bundle(&[]), &documents, None, &[]);
    assert_eq!(gone.playbooks[0].problems[0].kind, ProblemKind::UnknownStem);
}

#[test]
fn render_change_writes_the_list_item_pstack_reads() {
    let item = render_change(Verb::After, "State  the failure", "add\none");
    assert_eq!(item, "- **After** \"State the failure\" add one");
    let parsed = parse(&format!("---\nextends: bugfix\nwhen: x\n---\n{item}\n"));
    assert_eq!(parsed.changes[0].anchor, "State the failure");
    assert_eq!(parsed.changes[0].text, "add one");
}

#[test]
fn a_kinds_playbook_is_the_text_show_prints_with_the_extensions() {
    let team = document(
        Layer::Repository,
        ".agents/playbooks/team.md",
        &playbook(
            "bugfix",
            &["- **After** \"State the failure\" Paste the request."],
        ),
    );
    let (stem, text) = for_kind(WorkKind::Bugfix, std::slice::from_ref(&team), &[]).unwrap();
    assert_eq!(stem, "bugfix");
    let shown = compose("bugfix", Some(WorkKind::Bugfix), &[team], &[]).unwrap();
    assert_eq!(text, shown.text());
    assert!(text.contains("State the failure") && text.contains("Paste the request."));
    let (_, plain) = for_kind(WorkKind::Bugfix, &[], &[]).unwrap();
    assert!(!plain.contains("Paste the request."));
    assert_eq!(for_kind(WorkKind::Oneliner, &[], &[]), None);
    for kind in [WorkKind::Feature, WorkKind::Refactor, WorkKind::Perf] {
        assert!(for_kind(kind, &[], &[]).is_some(), "{kind:?}");
    }
}
