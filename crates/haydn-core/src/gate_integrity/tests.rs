use super::*;
use crate::repository::RepositoryView;

fn policy() -> Policy {
    Policy::parse(
        r#"
[classes]
ci = [".github/workflows/*.yml", ".gitlab-ci.yml"]
tests = ["tests/**"]
lint-config = ["setup.cfg", "*.toml"]
gate-config = ["gate.json", "gate.conf"]
"#,
    )
    .unwrap()
}

fn change(path: &str, base: &str, candidate: &str) -> Input {
    Input {
        path: path.to_owned(),
        status: "M".to_owned(),
        base: Some(base.to_owned()),
        candidate: Some(candidate.to_owned()),
    }
}

fn relaxed(policy: &Policy, path: &str, base: &str, candidate: &str) -> Vec<Effect> {
    inventory(policy, &[change(path, base, candidate)], Some(&[]))
        .effects
        .into_iter()
        .filter(|effect| effect.kind == "relaxed")
        .collect()
}

#[test]
fn keys_pair_in_yaml_by_path_and_a_raised_timeout_relaxes() {
    let found = relaxed(
        &policy(),
        ".github/workflows/ci.yml",
        "jobs:\n  test:\n    timeout-minutes: 10\n",
        "jobs:\n  test:\n    timeout-minutes: 30\n",
    );
    assert_eq!(found.len(), 1);
    let effect = &found[0];
    assert_eq!(effect.key, "jobs.test.timeout-minutes");
    assert_eq!((effect.old.as_str(), effect.new.as_str()), ("10", "30"));
    assert_eq!(effect.class, "ci");
}

#[test]
fn a_lowered_timeout_or_an_untouched_one_does_not_relax() {
    let ci = ".github/workflows/ci.yml";
    assert!(relaxed(&policy(), ci, "timeout: 30\n", "timeout: 10\n").is_empty());
    assert!(relaxed(&policy(), ci, "timeout: 30\n", "timeout: 30\nname: x\n").is_empty());
}

#[test]
fn keys_pair_in_toml_json_ini_and_plain_lines() {
    let policy = policy();
    let toml = relaxed(
        &policy,
        "pyproject.toml",
        "[tool.cov]\nfail_under = 90\n",
        "[tool.cov]\nfail_under = 70\n",
    );
    assert_eq!(toml[0].key, "tool.cov.fail_under");
    let json = relaxed(
        &policy,
        "gate.json",
        r#"{"coverage":{"threshold":80}}"#,
        r#"{"coverage":{"threshold":50}}"#,
    );
    assert_eq!(json[0].key, "coverage.threshold");
    let ini = relaxed(
        &policy,
        "setup.cfg",
        "[coverage:report]\nfail_under = 85\n",
        "[coverage:report]\nfail_under = 60\n",
    );
    assert_eq!(ini[0].key, "coverage:report.fail_under");
    let plain = relaxed(
        &policy,
        "gate.conf",
        "min-coverage = 90\n",
        "min-coverage = 40\n",
    );
    assert_eq!(plain[0].key, "min-coverage");
    let colon = relaxed(&policy, "gate.conf", "retries: 1\n", "retries: 5\n");
    assert_eq!(colon[0].key, "retries");
}

#[test]
fn direction_comes_from_generic_names_in_any_spelling() {
    let up = |name: &str| direction_of(name, &BTreeMap::new()).map(|found| found.0);
    assert_eq!(up("timeout-minutes"), Some(Direction::Up));
    assert_eq!(up("testTimeout"), Some(Direction::Up));
    assert_eq!(up("max_retries"), Some(Direction::Up));
    assert_eq!(up("max-failures"), Some(Direction::Up));
    assert_eq!(up("coverageThreshold"), Some(Direction::Down));
    assert_eq!(up("fail_under"), Some(Direction::Down));
    assert_eq!(up("min"), Some(Direction::Down));
    assert_eq!(up("allow-failure"), Some(Direction::Truthy));
    assert_eq!(up("administrator"), None);
    assert_eq!(up("name"), None);
}

#[test]
fn a_project_extends_the_table_and_cannot_shrink_it() {
    let extra = BTreeMap::from([("max-flaky".to_owned(), Direction::Up)]);
    assert_eq!(
        direction_of("max_flaky", &extra).map(|found| found.0),
        Some(Direction::Up)
    );
    let shrink = Policy::parse("[directions]\ntimeout = \"down\"\n");
    assert!(shrink.unwrap_err().to_string().contains("never shrink"));
}

#[test]
fn allow_failure_relaxes_when_it_becomes_true_and_not_when_it_becomes_false() {
    let policy = policy();
    assert_eq!(
        relaxed(
            &policy,
            "gate.json",
            r#"{"allow_failure":false}"#,
            r#"{"allow_failure":true}"#
        )
        .len(),
        1
    );
    assert_eq!(
        relaxed(&policy, "gate.json", "{}", r#"{"allow_failure":true}"#).len(),
        1
    );
    assert!(
        relaxed(
            &policy,
            "gate.json",
            r#"{"allow_failure":true}"#,
            r#"{"allow_failure":false}"#
        )
        .is_empty()
    );
}

#[test]
fn removing_a_threshold_relaxes_and_removing_retries_does_not() {
    let policy = policy();
    let gone = relaxed(&policy, "gate.conf", "threshold = 80\n", "name = x\n");
    assert_eq!(
        (gone[0].old.as_str(), gone[0].new.as_str()),
        ("80", "(removed)")
    );
    assert!(relaxed(&policy, "gate.conf", "retries = 3\n", "name = x\n").is_empty());
}

#[test]
fn values_in_different_units_are_unreadable_not_guessed() {
    assert_eq!(
        judge(Direction::Up, true, Some("30s"), Some("1m")),
        Verdict::Unreadable
    );
    assert_eq!(
        judge(Direction::Up, true, Some("30s"), Some("90s")),
        Verdict::Relaxed
    );
    assert_eq!(
        judge(Direction::Up, true, Some("30"), Some("${{ x }}")),
        Verdict::Unreadable
    );
}

fn bypasses(policy: &Policy, path: &str, added: &str) -> Vec<String> {
    inventory(
        policy,
        &[change(path, "name: x\n", &format!("name: x\n{added}\n"))],
        Some(&[]),
    )
    .effects
    .into_iter()
    .filter(|effect| effect.kind == "bypass")
    .map(|effect| effect.rule)
    .collect()
}

#[test]
fn each_generic_bypass_marker_is_found_in_an_added_line() {
    let policy = policy();
    let ci = ".github/workflows/ci.yml";
    assert_eq!(
        bypasses(&policy, ci, "continue-on-error: true"),
        ["continue-on-error: true"]
    );
    assert_eq!(
        bypasses(&policy, ci, "allow_failure: true"),
        ["allow_failure: true"]
    );
    assert_eq!(
        bypasses(&policy, ci, "run: git commit --no-verify"),
        ["--no-verify"]
    );
    assert_eq!(bypasses(&policy, ci, "run: make test || true"), ["|| true"]);
    assert!(bypasses(&policy, ci, "continue-on-error: false").is_empty());
}

#[test]
fn a_line_in_a_gate_file_that_asks_a_secret_scanner_to_skip_it_is_a_bypass() {
    let policy = policy();
    assert_eq!(
        bypasses(
            &policy,
            "tests/config.rs",
            "let key = \"x\"; // gitleaks:allow"
        ),
        ["gitleaks:allow"]
    );
    assert_eq!(
        bypasses(&policy, "tests/config.rs", "# NoSecret"),
        ["nosecret"]
    );
}

#[test]
fn or_true_counts_only_in_a_ci_class_file() {
    let policy = policy();
    assert!(bypasses(&policy, "tests/run.sh", "make test || true").is_empty());
}

#[test]
fn a_marker_already_in_the_base_is_not_added() {
    let policy = policy();
    let found = inventory(
        &policy,
        &[change(
            ".gitlab-ci.yml",
            "allow_failure: true\n",
            "allow_failure: true\nname: y\n",
        )],
        Some(&[]),
    );
    assert!(found.effects.is_empty());
}

#[test]
fn skip_ci_in_a_commit_message_is_a_bypass() {
    let messages = [
        "fix: thing\n\n[skip ci]".to_owned(),
        "chore: [CI SKIP] again".to_owned(),
    ];
    let found = inventory(&policy(), &[], Some(&messages));
    assert_eq!(found.effects.len(), 2);
    assert!(
        found
            .effects
            .iter()
            .all(|effect| effect.class == COMMIT_CLASS)
    );
}

#[test]
fn without_declared_classes_only_the_generic_markers_are_looked_for() {
    let none = Policy::default();
    let found = inventory(
        &none,
        &[
            change("run.sh", "a\n", "a\nrun --no-verify\nmake || true\n"),
            change("README.md", "a\n", "a\nuse --no-verify never\n"),
            change("ci.yml", "timeout: 10\n", "timeout: 99\n"),
        ],
        Some(&[]),
    );
    assert!(!found.classes_declared);
    assert!(found.note.as_deref().unwrap().contains(NOT_DECLARED));
    let rules: Vec<_> = found
        .effects
        .iter()
        .map(|effect| effect.rule.as_str())
        .collect();
    assert_eq!(rules, ["--no-verify"]);
    assert!(
        found
            .effects
            .iter()
            .all(|effect| effect.class == UNCLASSIFIED)
    );
}

#[test]
fn a_file_that_does_not_parse_is_uninspected_never_clean() {
    let found = inventory(
        &policy(),
        &[change("gate.json", "{\"timeout\": 1}", "{\"timeout\": 99")],
        Some(&[]),
    );
    assert_eq!(found.files[0].inspected, 0);
    assert!(
        found.files[0]
            .uninspected
            .as_deref()
            .unwrap()
            .contains("unparseable as JSON")
    );
    assert_eq!(found.coverage.uninspected_files, 1);
    assert!(!found.summary.contains("every hunk was inspected"));
    assert!(found.summary.contains("partial"));
}

#[test]
fn added_lines_of_an_unparseable_file_are_still_scanned() {
    let found = inventory(
        &policy(),
        &[change(
            ".github/workflows/ci.yml",
            "a: 1\n",
            "a: [1\ncontinue-on-error: true\n",
        )],
        Some(&[]),
    );
    assert_eq!(found.effects.len(), 1);
    assert_eq!(found.coverage.uninspected_files, 1);
}

#[test]
fn an_unreadable_file_and_missing_messages_make_coverage_partial() {
    let mut binary = change("tests/blob.bin", "x", "y");
    binary.candidate = None;
    let found = inventory(&policy(), &[binary], None);
    assert_eq!(found.coverage.hunks, 1);
    assert_eq!(found.coverage.inspected, 0);
    assert!(found.summary.contains("commit messages not read"));
    assert!(
        found
            .summary
            .starts_with("no gate change found in what was inspected")
    );
}

#[test]
fn full_coverage_may_say_nothing_was_found() {
    let found = inventory(
        &policy(),
        &[change("tests/a.txt", "a\n", "a\nb\n")],
        Some(&[]),
    );
    assert_eq!(found.coverage.hunks, 1);
    assert_eq!(found.coverage.inspected, 1);
    assert_eq!(
        found.summary,
        "no gate change found; every hunk was inspected"
    );
}

#[test]
fn files_outside_every_declared_class_are_not_gate_files() {
    let found = inventory(
        &policy(),
        &[change("src/main.rs", "a\n", "a\n--no-verify\n")],
        Some(&[]),
    );
    assert!(found.files.is_empty() && found.effects.is_empty());
}

#[test]
fn hunks_are_runs_of_changed_lines_with_candidate_line_numbers() {
    let found = hunks("a\nb\nc\nd\ne\n", "a\nB\nc\nd\ne\nf\n");
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].added, [(2, "B".to_owned())]);
    assert_eq!(found[0].removed, 1);
    assert_eq!(found[1].added, [(6, "f".to_owned())]);
    assert!(hunks("same\n", "same\n").is_empty());
}

fn rule() -> Rule {
    Rule {
        id: "skip-decorator".to_owned(),
        pattern: r"^\s*@skip\b".to_owned(),
        reason: "a skipped test checks nothing".to_owned(),
        class: Some("tests".to_owned()),
    }
}

#[test]
fn a_project_rule_flags_an_added_match_in_its_class_only() {
    let mut policy = policy();
    policy.rules.push(rule());
    let hit = inventory(
        &policy,
        &[change("tests/a.py", "x\n", "x\n@skip\n")],
        Some(&[]),
    );
    assert_eq!(hit.effects.len(), 1);
    assert_eq!(hit.effects[0].rule, "rule:skip-decorator");
    let elsewhere = inventory(
        &policy,
        &[change(".gitlab-ci.yml", "x\n", "x\n@skip\n")],
        Some(&[]),
    );
    assert!(elsewhere.effects.is_empty());
}

#[test]
fn a_rule_is_qualified_by_a_seeded_patch() {
    let mut proposed = policy();
    proposed.rules.push(rule());
    assert!(qualify(&proposed, &rule(), "@skip").is_ok());
    let blind = qualify(&proposed, &rule(), "@xfail")
        .unwrap_err()
        .to_string();
    assert!(blind.contains("does not flag"), "{blind}");
    let broad = Rule {
        pattern: ".*".to_owned(),
        ..rule()
    };
    proposed.rules[0] = broad.clone();
    let noisy = qualify(&proposed, &broad, "@skip").unwrap_err().to_string();
    assert!(noisy.contains("unrelated added line"), "{noisy}");
}

#[test]
fn a_policy_rejects_unknown_classes_bad_patterns_and_undeclared_rule_classes() {
    assert!(Policy::parse("[classes]\nweird = [\"x\"]\n").is_err());
    assert!(
        Policy::parse(
            "[classes]\ntests = [\"x\"]\n[[rules]]\nid = \"a\"\npattern = \"(\"\nreason = \"r\"\n"
        )
        .is_err()
    );
    assert!(Policy::parse("[classes]\ntests = [\"x\"]\n[[rules]]\nid = \"a\"\npattern = \"a\"\nreason = \"r\"\nclass = \"ci\"\n").is_err());
}

#[test]
fn the_policy_round_trips_through_its_text() {
    let mut policy = policy();
    policy
        .directions
        .insert("max-flaky".to_owned(), Direction::Up);
    assert_eq!(Policy::parse(&policy.to_text().unwrap()).unwrap(), policy);
}

#[test]
fn globs_cross_segments_only_with_double_stars() {
    let glob = |glob: &str, path: &str| glob_regex(glob).unwrap().is_match(path);
    assert!(glob("tests/**", "tests/a/b.py"));
    assert!(glob("*.toml", "crates/x/Cargo.toml"));
    assert!(glob(".github/workflows/*.yml", ".github/workflows/ci.yml"));
    assert!(!glob(
        ".github/workflows/*.yml",
        ".github/workflows/sub/ci.yml"
    ));
    assert!(!glob("tests/*", "tests/a/b.py"));
    assert!(glob("**/snap/*.snap", "a/b/snap/x.snap"));
}

fn effect(file: &str, key: &str, old: &str, new: &str) -> Effect {
    Effect {
        kind: "relaxed".to_owned(),
        class: "ci".to_owned(),
        file: file.to_owned(),
        key: key.to_owned(),
        old: old.to_owned(),
        new: new.to_owned(),
        line: String::new(),
        rule: String::new(),
        why: String::new(),
    }
}

#[test]
fn an_approval_covers_exactly_the_effects_it_listed() {
    let first = effect("ci.yml", "timeout", "10", "30");
    let mut approvals = Approvals::default();
    approvals.approve(std::slice::from_ref(&first), 1, "");
    assert!(approvals.covers(&first));
    // The same key relaxed further, another key, and another file are new effects.
    assert!(!approvals.covers(&effect("ci.yml", "timeout", "10", "60")));
    assert!(!approvals.covers(&effect("ci.yml", "retries", "1", "9")));
    assert!(!approvals.covers(&effect("other.yml", "timeout", "10", "30")));
    let mut in_another_class = first.clone();
    in_another_class.class = "tests".to_owned();
    assert!(!approvals.covers(&in_another_class));
}

#[test]
fn a_later_effect_in_the_class_needs_its_own_confirmation() {
    let first = effect("ci.yml", "timeout", "10", "30");
    let second = effect("ci.yml", "retries", "1", "9");
    let mut approvals = Approvals::default();
    approvals.approve(std::slice::from_ref(&first), 1, "");
    let both = [first.clone(), second.clone()];
    let open = unapproved(&approvals, &both);
    assert_eq!(open, [&second]);
    approvals.approve(std::slice::from_ref(&second), 2, "");
    assert!(unapproved(&approvals, &both).is_empty());
}

#[test]
fn an_approval_whose_record_was_edited_covers_nothing() {
    let first = effect("ci.yml", "timeout", "10", "30");
    let second = effect("ci.yml", "retries", "1", "9");
    let mut approvals = Approvals::default();
    approvals.approve(std::slice::from_ref(&first), 1, "");
    approvals.approvals[0].effects.push(second.id());
    assert!(!approvals.covers(&second));
    assert!(!approvals.covers(&first));
}

#[test]
fn a_matched_line_binds_the_approval_to_its_text() {
    let line = |text: &str| Effect {
        kind: "bypass".to_owned(),
        class: "ci".to_owned(),
        file: "ci.yml".to_owned(),
        key: String::new(),
        old: String::new(),
        new: String::new(),
        line: text.to_owned(),
        rule: "--no-verify".to_owned(),
        why: String::new(),
    };
    let mut approvals = Approvals::default();
    approvals.approve(&[line("git push --no-verify")], 1, "");
    assert!(approvals.covers(&line("git push --no-verify")));
    assert!(!approvals.covers(&line("git commit --no-verify")));
}

#[test]
fn approvals_round_trip_and_a_quarantine_is_an_effect_like_any_other() {
    let quarantine = Effect::quarantine("tests/a.py", "test_a", "pass -> skip");
    let mut approvals = Approvals::default();
    approvals.approve(std::slice::from_ref(&quarantine), 7, "");
    let again = Approvals::parse(&approvals.to_text().unwrap()).unwrap();
    assert_eq!(again, approvals);
    assert!(again.covers(&quarantine));
}

#[test]
fn an_acceptance_keeps_its_reason_and_an_older_file_without_one_still_reads() {
    let first = effect("ci.yml", "timeout", "10", "30");
    let mut approvals = Approvals::default();
    approvals.approve(std::slice::from_ref(&first), 1, "the job was flaky");
    assert_eq!(approvals.reason_for(&first), Some("the job was flaky"));
    let older = "[[approvals]]\nclass = \"ci\"\ndigest = \"d\"\neffects = []\nat_ms = 1\n";
    assert!(
        Approvals::parse(older).unwrap().approvals[0]
            .reason
            .is_empty()
    );
}

struct Stub {
    policy: &'static str,
    approvals: Option<String>,
    files: Vec<(&'static str, &'static str, &'static str)>,
}

impl crate::repository::SnapshotReader for Stub {
    fn text_sources(&self, tree: &str, paths: &[&str]) -> Result<Vec<(String, Option<String>)>> {
        Ok(paths
            .iter()
            .map(|path| {
                let found = self.files.iter().find(|file| file.0 == *path);
                let text = found.map(|file| if tree == "base" { file.1 } else { file.2 });
                ((*path).to_owned(), text.map(str::to_owned))
            })
            .collect())
    }
}

impl RepositoryView for Stub {
    fn root(&self) -> &std::path::Path {
        std::path::Path::new("/stub")
    }
    fn tree(&self, reference: &str) -> Result<String> {
        Ok(reference.to_owned())
    }
    fn entries(&self, _: &str) -> Result<Vec<crate::repository::TreeEntry>> {
        Ok(Vec::new())
    }
    fn blob(&self, _: &str, _: usize) -> Result<Vec<u8>> {
        Err("none".into())
    }
    fn check_ref_name(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn changes(&self, _: &str, _: &str) -> Result<Vec<crate::repository::Change>> {
        Ok(self
            .files
            .iter()
            .map(|file| crate::repository::Change {
                status: "M".to_owned(),
                path: file.0.to_owned(),
            })
            .collect())
    }
    fn materialize(&self, _: &str, _: &std::path::Path) -> Result<()> {
        Ok(())
    }
    fn gate_policy(&self) -> Result<Option<String>> {
        Ok(Some(self.policy.to_owned()))
    }
    fn gate_approvals(&self) -> Result<Option<String>> {
        Ok(self.approvals.clone())
    }
}

fn stub() -> Stub {
    Stub {
        policy: "[classes]\nci = [\"ci.yml\"]\n",
        approvals: None,
        files: vec![("ci.yml", "timeout: 10\n", "timeout: 30\n")],
    }
}

#[test]
fn delivery_holds_a_class_with_an_unapproved_effect_and_names_it() {
    let held = holds(&stub(), "base", "candidate", &[]).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].0, "gate:ci");
    assert!(
        held[0].1.contains("ci.yml: timeout 10 -> 30"),
        "{}",
        held[0].1
    );
}

#[test]
fn delivery_is_not_held_once_the_exact_effect_is_approved() {
    let mut approvals = Approvals::default();
    approvals.approve(&[effect("ci.yml", "timeout", "10", "30")], 1, "");
    let approved = Stub {
        approvals: Some(approvals.to_text().unwrap()),
        ..stub()
    };
    assert!(
        holds(&approved, "base", "candidate", &[])
            .unwrap()
            .is_empty()
    );
    let mut further = approved;
    further.files[0].2 = "timeout: 99\n";
    assert_eq!(holds(&further, "base", "candidate", &[]).unwrap().len(), 1);
}

#[test]
fn a_policy_that_does_not_parse_is_an_error_not_an_empty_policy() {
    let broken = Stub {
        policy: "[classes]\nbogus = [\"x\"]\n",
        ..stub()
    };
    assert!(holds(&broken, "base", "candidate", &[]).is_err());
}

#[test]
fn the_report_shows_each_change_with_its_approval_state_and_what_it_could_not_read() {
    let text = report_text(&stub(), "base", "candidate", &[]).unwrap();
    assert!(text.starts_with("## Gate changes"), "{text}");
    assert!(
        text.contains("[ci] ci.yml: timeout 10 -> 30 (not recorded yet)"),
        "{text}"
    );
    let quiet = Stub {
        files: vec![("ci.yml", "a: 1\n", "a: 1\nb: 2\n")],
        ..stub()
    };
    // Nothing found, but the commit messages were not read: say so, never "clean".
    let text = report_text(&quiet, "base", "candidate", &[]).unwrap();
    assert!(text.contains("commit messages not read"), "{text}");
}

#[test]
fn a_gate_rule_is_an_entry_of_the_rules_table_and_back() {
    let entry = rule().to_table("@skip");
    assert_eq!(entry.level, crate::lessons::Level::Lint);
    assert!(entry.check.is_none() && entry.problem().is_none());
    assert!(
        entry
            .qualification
            .as_deref()
            .unwrap()
            .starts_with("gate-seed:")
    );
    let back = Rule::from_table(&entry).unwrap();
    assert_eq!(back.id, entry.id());
    assert_eq!((back.pattern, back.class), (rule().pattern, rule().class));
    // The table's own rules, without a gate match, are not gate rules.
    let plain = crate::lessons::Rule {
        gate: None,
        ..entry.clone()
    };
    assert!(Rule::from_table(&plain).is_none());
    let policy = policy().with_rules(&[entry]).unwrap();
    assert_eq!(policy.rules.len(), 1);
}

#[test]
fn a_gate_rule_with_a_check_or_a_bad_pattern_is_refused_by_the_table() {
    let mut entry = rule().to_table("@skip");
    entry.check = Some("lint".to_owned());
    assert!(entry.problem().unwrap().contains("drop `check`"));
    let mut broken = rule().to_table("@skip");
    broken.gate.as_mut().unwrap().pattern = "(".to_owned();
    assert!(broken.problem().unwrap().contains("does not compile"));
}
