"""Research first, and lessons that become structure (ADR 0080).

A run of a kind that changes code researches before it acts: findings name
their sources, a detector reminds at the first edit, and delivery wants a
finding recorded before it. A mistake corrected twice calls for a check, a
real past commit qualifies it, the project's rules say how each is
enforced, and a waiver that ends stops holding.

The cases that run a verifier need a container runner (HAYDN_TEST_RUNNER, as
for the other suites) and skip without one.
"""

import json
import re
import unittest

from conformance import Fixture  # noqa: F401  (the suites share one fixture)
from report_gates import FIXTURE_FILES, METER, RUNNER, ReportCase, policy

PROBE = ("probe", "probe.sh", None)
FILES = {
    "probe.sh": "set -eu\ngrep -q good flag.txt\n",
    "flag.txt": "good\n",
    "src/lib.txt": "one\ntwo\nthree\n",
}
RULE = "Build paths with the path helper, never by hand."
DOC_RULE = f'[[rules]]\ntext = "{RULE}"\nlevel = "doc"\n'
NOON = 1_800_000_000_000  # 2027-01-15T08:00:00Z, in milliseconds
DAY = 86_400_000


class Case(ReportCase):
    def setUp(self):
        super().setUp()
        self.session = "session-1"
        self.calls = 0
        # Private notes are kept under the state directory; keep it in the sandbox.
        self.env = {**self.env, "XDG_STATE_HOME": str(self.folder / "state-home")}

    def open(self, kind=None, description=None, extra="", files=None, branch="task/rp"):
        text = policy([PROBE], extra)
        self.base = self.commit(text, files={**FILES, **(files or {})}, branch=branch)
        argv = ["start", "--store", self.fixture.store]
        if kind:
            argv += ["--kind", kind]
        if description:
            argv.append(description)
        self.run_id = self.json(*argv)["run_id"]
        return self.run_id

    def tool(self, *argv, clock=None, payload=None, check=True):
        env = {**self.env, **({"HAYDN_TEST_CLOCK": str(clock)} if clock else {})}
        done = self.fixture.cli(*argv, payload=payload, check=False, env=env)
        if check and done.returncode:
            self.fail(f"{argv[:3]} exited {done.returncode}: {done.stderr}\n{done.stdout[:2000]}")
        return done

    def log(self, *argv, clock=None, check=True):
        return self.tool("log", "--store", self.fixture.store, *argv, clock=clock, check=check)

    def finding(self, text="the retry lives in the client", source="src/lib.txt:2", clock=None):
        return self.log(text, "--kind", "finding", "--source", source, clock=clock)

    def edit(self, path="src/lib.txt", clock=None, session=None):
        """What the host reports after an edit tool ran: the reply, if any."""
        self.calls += 1
        payload = {
            "session_id": session or self.session, "cwd": str(self.fixture.repo),
            "hook_event_name": "PostToolUse", "tool_use_id": f"call-{self.calls}",
            "tool_name": "Edit",
            "tool_input": {"file_path": f"{self.fixture.repo}/{path}", "old_string": "a", "new_string": "b"},
        }
        done = self.tool("hook", "post-tool-use", "--store", self.fixture.store,
                         payload=json.dumps(payload), clock=clock)
        if not done.stdout.strip():
            return None
        return json.loads(done.stdout)["hookSpecificOutput"]["additionalContext"]

    def blockers(self, subject=None):
        handoff = json.loads(self.tool(
            "handoff", "--store", self.fixture.store, "--repo", str(self.fixture.repo),
            "--run", self.run_id, "--subject", subject or self.base).stdout)
        return {
            item["requirement"]: item["reason"]
            for item in handoff["delivery"]["evidence"]["blockers"]
        }

    def note(self, note_id, text, *paths):
        argv = ["notes", "add", "--store", self.fixture.store, "--id", note_id,
                "--kind", "correction", *[a for path in paths for a in ("--path", path)], text]
        return json.loads(self.tool(*argv).stdout)

    def rules(self):
        return json.loads(self.tool("rules", "list", "--store", self.fixture.store).stdout)

    def report(self, clock=None):
        return self.tool("report", "--store", self.fixture.store, clock=clock).stdout

    def commit_on(self, files, message):
        """A commit on the branch, written without running hooks."""
        git = self.fixture.git
        self.fixture.tree(files)
        commit = git("commit-tree", git("write-tree"), "-p", "HEAD", "-m", message)
        git("update-ref", "HEAD", commit)
        return commit


class SourceTests(Case):
    """Findings name where they came from."""

    def test_a_finding_needs_a_source(self):
        self.open(kind="bugfix")
        refused = self.log("the retry lives in the client", "--kind", "finding", check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("a finding needs its source", refused.stderr)
        self.assertIn("--source", refused.stderr)

    def test_a_source_has_the_shape_of_a_pull_request_commit_url_or_line(self):
        self.open(kind="bugfix")
        head = self.fixture.git("rev-parse", "HEAD")
        for source in ("acme/tool#12", "https://example.org/issues/3", "src/lib.txt:3", head[:10], head):
            with self.subTest(source=source):
                logged = json.loads(self.finding(source=source).stdout)
                self.assertEqual(logged["kind"], "finding")
                self.assertEqual(logged["filed_under"], "run")

    def test_a_source_that_is_nothing_is_refused_naming_the_shapes(self):
        self.open(kind="bugfix")
        for source in ("my memory", "acme#1", "src/lib.txt", "src/lib.txt:0", "../x:1", "https://"):
            with self.subTest(source=source):
                refused = self.log("text", "--kind", "finding", "--source", source, check=False)
                self.assertNotEqual(refused.returncode, 0)
                self.assertIn("owner/repo#N", refused.stderr)

    def test_a_commit_that_does_not_exist_is_refused(self):
        self.open(kind="bugfix")
        refused = self.log("text", "--kind", "finding", "--source", "deadbeefcafe", check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("does not exist", refused.stderr)

    def test_a_line_must_exist_on_the_current_tree(self):
        self.open(kind="bugfix")
        missing = self.log("text", "--kind", "finding", "--source", "src/none.txt:1", check=False)
        self.assertIn("not a file of the current tree", missing.stderr)
        beyond = self.log("text", "--kind", "finding", "--source", "src/lib.txt:99", check=False)
        self.assertIn("has 3 line(s)", beyond.stderr)
        self.assertNotEqual(beyond.returncode, 0)

    def test_a_source_belongs_to_a_finding(self):
        self.open(kind="bugfix")
        refused = self.log("text", "--kind", "note", "--source", "src/lib.txt:1", check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("applies to `--kind finding`", refused.stderr)

    def test_the_report_lists_what_was_researched_before_what_improved(self):
        self.open(kind="bugfix")
        self.finding("the retry lives in the client", "src/lib.txt:2")
        report = self.report()
        self.assertIn("## Researched", report)
        self.assertIn("- the retry lives in the client — src/lib.txt:2", report)
        self.assertLess(report.index("## Researched"), report.index("Nothing was checked"))


class ResearchFirstTests(Case):
    def test_the_first_edit_of_a_bugfix_says_to_research_first_once(self):
        self.open(kind="bugfix")
        reminder = self.edit()
        self.assertIn("research first: PRs, history, comments, docs, web", reminder)
        self.assertIn("haydn log --kind finding --source", reminder)
        self.assertNotIn("research first", self.edit() or "")

    def test_every_kind_but_a_oneliner_is_reminded(self):
        for kind in ("feature", "refactor", "perf"):
            with self.subTest(kind=kind):
                self.open(kind=kind, branch=f"task/{kind}")
                self.session = f"session-{kind}"
                self.assertIn("research first", self.edit() or "")
        self.open(kind="oneliner", description="typo in the error message", branch="task/one")
        self.session = "session-one"
        self.assertIsNone(self.edit())

    def test_a_sourced_finding_before_the_edit_silences_it(self):
        self.open(kind="bugfix")
        self.finding()
        self.assertNotIn("research first", self.edit() or "")

    def test_a_run_without_a_kind_is_not_reminded(self):
        self.open()
        self.assertIsNone(self.edit())


class ResearchGateTests(Case):
    def test_a_bugfix_without_a_finding_is_refused_naming_the_requirement(self):
        self.open(kind="bugfix")
        self.assertEqual(self.blockers().get("kind:research"), "research_missing")

    def test_a_finding_before_the_first_edit_meets_it(self):
        self.open(kind="feature")
        self.edit(clock=NOON)
        self.finding(clock=NOON - 5_000)
        self.assertNotIn("kind:research", self.blockers())

    def test_a_finding_recorded_after_the_first_edit_meets_it_too(self):
        # Delivery needs the research recorded, never its order.
        self.open(kind="refactor")
        self.edit(clock=NOON)
        self.assertEqual(self.blockers().get("kind:research"), "research_missing")
        self.finding(clock=NOON + 5_000)
        self.assertNotIn("kind:research", self.blockers())

    def test_research_before_the_run_opened_counts(self):
        # The finding is logged at the checkout, before any run exists.
        self.base = self.commit(policy([PROBE]), files=FILES)
        self.tool("log", "--store", self.fixture.store, "the retry lives in the client",
                  "--kind", "finding", "--source", "src/lib.txt:1", clock=NOON - 5_000)
        self.run_id = self.json("start", "--store", self.fixture.store, "--kind", "perf")["run_id"]
        self.edit(clock=NOON)
        self.assertNotIn("kind:research", self.blockers())

    def test_a_oneliner_is_exempt(self):
        self.open(kind="oneliner", description="typo in the error message")
        self.edit(clock=NOON)
        self.assertNotIn("kind:research", self.blockers())

    def test_a_run_without_a_kind_keeps_its_gates(self):
        self.open()
        self.assertNotIn("kind:research", self.blockers())


class RecurrenceTests(Case):
    def test_the_second_correction_injects_prevent_naming_both(self):
        self.open()
        first = self.note("c1", "Never build the path by hand.", "src")
        self.assertEqual(first["repeats"], [])
        self.assertIsNone(self.edit())
        second = self.note("c2", "never  build the path by hand", "src/lib.txt")
        self.assertEqual(second["repeats"], ["c1"])
        reminder = self.edit()
        self.assertIn("`c2`", reminder)
        self.assertIn("`c1`", reminder)
        self.assertIn("haydn:prevent", reminder)
        self.assertIn("--fault-from", reminder)
        self.assertIsNone(self.edit())

    def test_a_repeat_about_a_playbook_step_proposes_the_change_to_the_playbook(self):
        self.open()
        self.note("c1", "You skipped Reproduce it again.", "src")
        self.assertIsNone(self.edit())
        self.note("c2", "you skipped  reproduce it again", "src/lib.txt")
        reminder = self.edit()
        self.assertIn("haydn:prevent", reminder)
        self.assertIn('haydn playbook propose bugfix --change replace --anchor "Reproduce it"', reminder)

    def test_a_repeat_that_names_no_step_does_not_mention_the_playbooks(self):
        self.open()
        self.note("c1", "Never build the path by hand.", "src")
        self.note("c2", "Never build the path by hand.", "src/lib.txt")
        self.assertNotIn("playbook propose", self.edit())

    def test_another_text_or_other_paths_are_not_a_repeat(self):
        self.open()
        self.note("c1", "Never build the path by hand.", "src")
        self.assertEqual(self.note("c2", "Always close the file.", "src")["repeats"], [])
        self.assertEqual(self.note("c3", "Never build the path by hand.", "docs")["repeats"], [])


class RuleTableTests(Case):
    def rule_id(self):
        return self.rules()["rules"][0]["id"]

    def test_the_table_lists_the_policys_rules_and_flags_the_doc_only(self):
        self.open(extra=DOC_RULE)
        table = self.rules()
        self.assertEqual(table["doc_only"], 1)
        self.assertEqual(
            [(r["text"], r["level"], r["source"], r["doc_only"]) for r in table["rules"]],
            [(RULE, "doc", "policy", True)])
        self.assertIn("doc-only", self.report())

    def test_a_rule_at_an_enforced_level_needs_its_check(self):
        self.open()
        refused = self.tool("rules", "add", "--store", self.fixture.store, "--level", "lint", "x", check=False)
        self.assertIn("--check VERIFIER", refused.stdout + refused.stderr)
        unknown = self.tool("rules", "add", "--store", self.fixture.store, "--level", "lint",
                            "--check", "nothing", "x")
        self.assertIn("declares no verifier", unknown.stdout)

    def test_a_rule_is_proposed_in_the_run_with_the_entry_that_adopts_it(self):
        self.open()
        added = json.loads(self.tool(
            "rules", "add", "--store", self.fixture.store, "--level", "test",
            "--check", "probe", "Flags stay good.").stdout)
        self.assertEqual(added["response"]["disposition"], "rule_recorded", added)
        self.assertIn('[[rules]]\ntext = "Flags stay good."\nlevel = "test"\ncheck = "probe"', added["adopt"])
        [rule] = self.rules()["rules"]
        self.assertEqual((rule["source"], rule["level"], rule["check"]), ("proposed", "test", "probe"))
        self.assertIn("Flags stay good.", self.report())

    def test_the_policys_rules_are_read_from_its_table_and_a_bad_one_is_a_diagnostic(self):
        tree = self.commit(policy([PROBE], DOC_RULE + '[[rules]]\ntext = "x"\nlevel = "lint"\n'))
        found = json.loads(self.cli("discover", "--repo", ".", "--policy-ref", tree).stdout)
        self.assertEqual([rule["text"] for rule in found["rules"]], [RULE])
        self.assertTrue(any("--check VERIFIER" in line for line in found["diagnostics"]), found)


class DocOnlyRepeatTests(Case):
    def test_a_correction_that_restates_a_doc_only_rule_blocks_until_it_is_raised(self):
        self.open(extra=DOC_RULE)
        corrected = self.note("c1", RULE, "src")
        self.assertEqual(corrected["correction"]["doc_only_rule"], self.rules()["rules"][0]["id"])
        reminder = self.edit()
        self.assertIn("this rule existed and nothing enforced it: raise its level in this change", reminder)
        rule = self.rules()["rules"][0]["id"]
        self.assertEqual(self.blockers().get(f"rule:{rule}"), "rule_not_raised")
        # Raising it to a level a check enforces is not enough without a
        # qualification: the check must have caught the real mistake.
        self.tool("rules", "add", "--store", self.fixture.store, "--level", "lint",
                  "--check", "probe", RULE)
        self.assertEqual(self.blockers().get(f"rule:{rule}"), "rule_unqualified")

    def test_a_text_that_restates_no_rule_owes_nothing(self):
        self.open(extra=DOC_RULE)
        corrected = self.note("c1", "Close the file.", "src")
        self.assertNotIn("doc_only_rule", corrected["correction"])
        self.assertFalse([r for r in self.blockers() if r.startswith("rule:")])

    def waive(self, *extra, clock=NOON):
        rule = self.rules()["rules"][0]["id"]
        argv = ("criterion", "waive", "--store", self.fixture.store, "--rule", rule,
                "--reason", "the lint lands next week", *extra)
        return self.fixture.apply(argv, env={**self.env, "HAYDN_TEST_CLOCK": str(clock)})

    def test_a_waiver_applies_when_the_command_runs_and_the_run_names_it(self):
        self.open(extra=DOC_RULE)
        self.note("c1", RULE, "src")
        rule = self.rules()["rules"][0]["id"]
        self.assertEqual(self.blockers().get(f"rule:{rule}"), "rule_not_raised")
        waived = self.tool("criterion", "waive", "--store", self.fixture.store, "--rule", rule,
                           "--reason", "easier", check=False)
        self.assertEqual(waived.returncode, 0, waived.stderr)
        self.assertEqual(json.loads(waived.stdout)["disposition"], "rule_recorded", waived.stdout)
        self.assertNotIn(f"rule:{rule}", self.blockers())
        status = json.loads(self.tool("status", "--store", self.fixture.store).stdout)
        self.assertEqual([item["kind"] for item in status["weakened"]], ["waiver"], status)

    def test_an_expired_waiver_applies_the_gate_again(self):
        self.open(extra=DOC_RULE)
        self.note("c1", RULE, "src")
        rule = self.rules()["rules"][0]["id"]
        day = "2027-01-20"
        waived = self.waive("--expires", day)
        self.assertEqual(waived["disposition"], "rule_recorded", waived)
        key = f"rule:{rule}"
        later = lambda days: NOON + days * DAY  # noqa: E731
        self.assertNotIn(key, self.blockers_at(later(1)))
        # The report lists a waiver about to end, then one that ended.
        self.assertIn("expires on 2027-01-20", self.report(clock=later(4)))
        self.assertEqual(self.blockers_at(later(5)).get(key), "rule_not_raised")
        self.assertIn("expired on 2027-01-20", self.report(clock=later(6)))

    def test_a_waiver_without_an_end_keeps_holding(self):
        self.open(extra=DOC_RULE)
        self.note("c1", RULE, "src")
        rule = self.rules()["rules"][0]["id"]
        self.waive()
        self.assertNotIn(f"rule:{rule}", self.blockers_at(NOON + 400 * DAY))

    def blockers_at(self, clock):
        handoff = json.loads(self.tool(
            "handoff", "--store", self.fixture.store, "--repo", str(self.fixture.repo),
            "--run", self.run_id, "--subject", self.base, clock=clock).stdout)
        return {i["requirement"]: i["reason"] for i in handoff["delivery"]["evidence"]["blockers"]}

    def test_a_waiver_must_end_after_today_and_in_a_date_form(self):
        self.open(extra=DOC_RULE)
        self.note("c1", RULE, "src")
        rule = self.rules()["rules"][0]["id"]
        argv = ("criterion", "waive", "--store", self.fixture.store, "--rule", rule, "--reason", "r")
        past = self.tool(*argv, "--expires", "2020-01-01", clock=NOON, check=False)
        self.assertEqual(json.loads(past.stdout)["disposition"], "rejected", past.stdout)
        self.assertIn("must expire after today", past.stdout)
        soon = self.tool(*argv, "--expires", "soon", clock=NOON, check=False)
        self.assertNotEqual(soon.returncode, 0)


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class QualifyFromHistoryTests(Case):
    """A check is qualified on a mistake the repository really made."""

    def history(self):
        self.open()
        self.mistake = self.commit_on({"flag.txt": "bad\n"}, "break the flag")
        self.fix = self.commit_on({"flag.txt": "good\n"}, "fix the flag")
        self.unrelated = self.commit_on({"src/lib.txt": "one\nTWO\nthree\n"}, "shout")
        # The candidate is the working copy: the flag is good, the file as it began.
        self.write("src/lib.txt", FILES["src/lib.txt"])
        return self.run_id

    def qualify(self, *argv):
        done = self.tool("check", "--store", self.fixture.store, "probe", *argv, check=False)
        return (json.loads(done.stdout) if done.stdout.strip() else None), done

    def test_the_diff_a_commit_introduced_qualifies_the_check_and_is_recorded(self):
        self.history()
        checked, done = self.qualify("--fault-from", self.mistake)
        self.assertEqual(checked["qualification"]["status"], "qualified", checked)
        self.assertEqual(checked["qualification"]["fault_from"], self.mistake)
        self.assertNotIn("revert", checked["qualification"])

    def test_the_inverse_of_a_fixing_commit_qualifies_it_too(self):
        self.history()
        checked, _ = self.qualify("--fault-from", self.fix, "--revert")
        self.assertEqual(checked["qualification"]["status"], "qualified", checked)
        self.assertEqual(checked["qualification"]["fault_from"], self.fix)
        self.assertTrue(checked["qualification"]["revert"])

    def test_a_commit_the_check_does_not_notice_does_not_qualify_it(self):
        self.history()
        checked, done = self.qualify("--fault-from", self.unrelated)
        self.assertEqual(checked["qualification"]["status"], "refused", checked)
        self.assertIn("did not detect", checked["qualification"]["reason"])

    def test_a_commit_that_does_not_exist_is_refused_before_anything_runs(self):
        self.history()
        _, done = self.qualify("--fault-from", "deadbeefcafe")
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("does not exist", done.stderr)

    def test_a_qualified_check_makes_the_raised_rule_enforced(self):
        self.history()
        self.note("c1", RULE, "src")
        self.qualify("--fault-from", self.mistake)
        self.tool("rules", "add", "--store", self.fixture.store, "--level", "test",
                  "--check", "probe", RULE)
        [rule] = self.rules()["rules"]
        self.assertEqual(rule["standing"], "current")
        self.assertIsNotNone(rule["qualification"])
        self.assertFalse([r for r in self.blockers() if r.startswith("rule:")])


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class DebtWaiverExpiryTests(Case):
    """A waiver of a touched unit's debt ends like a rule's does."""

    def test_an_expired_waiver_makes_the_unit_owe_improvement_again(self):
        self.commit(policy([METER]), files=FIXTURE_FILES)
        self.base = self.fixture.git("rev-parse", "HEAD^{tree}")
        self.run_id = self.start()
        self.criterion("C1", "meter", "boy_scout")
        self.write("src/code.txt", "unit f 3\nunit g 12 \nunit h 14\n")
        checked = self.check("meter")
        debt = checked["report"]["debts"][0]["id"]
        subject = checked["attempt"]["subject"]
        waived = self.fixture.apply((
            "criterion", "waive", "--store", self.fixture.store, "--verifier", "meter",
            "--debt", debt, "--reason", "g is rewritten in the next task", "--expires", "2027-01-20",
        ), env={**self.env, "HAYDN_TEST_CLOCK": str(NOON)})
        self.assertEqual(waived["disposition"], "report_recorded", waived)
        before = self.blockers_for(subject, NOON + DAY)
        self.assertEqual(before.get("criterion:C1"), "report_unqualified", before)
        after = self.blockers_for(subject, NOON + 6 * DAY)
        self.assertEqual(after.get("criterion:C1"), "report_debt", after)
        self.assertIn("expired on 2027-01-20", self.report(clock=NOON + 6 * DAY))

    def test_status_and_the_stop_hook_judge_the_end_as_delivery_does(self):
        self.commit(policy([METER]), files=FIXTURE_FILES)
        self.base = self.fixture.git("rev-parse", "HEAD^{tree}")
        self.run_id = self.start()
        self.criterion("C1", "meter", "boy_scout")
        self.write("src/code.txt", "unit f 3\nunit g 12 \nunit h 14\n")
        checked = self.check("meter")
        debt = checked["report"]["debts"][0]["id"]
        self.fixture.apply((
            "criterion", "waive", "--store", self.fixture.store, "--verifier", "meter",
            "--debt", debt, "--reason", "g is rewritten in the next task", "--expires", "2027-01-20",
        ), env={**self.env, "HAYDN_TEST_CLOCK": str(NOON)})

        def standing(clock):
            status = json.loads(self.tool(
                "status", "--store", self.fixture.store, "--run", self.run_id, clock=clock).stdout)
            [criterion] = [c for c in status["criteria"] if c["id"] == "C1"]
            return criterion["state"]

        def stopped(clock):
            payload = {"session_id": self.session, "cwd": str(self.fixture.repo),
                       "hook_event_name": "Stop", "stop_hook_active": False}
            done = self.tool("hook", "stop", "--store", self.fixture.store,
                             payload=json.dumps(payload), clock=clock)
            return json.loads(done.stdout).get("reason", "")

        self.assertEqual(standing(NOON + DAY), "report_unqualified")
        self.assertEqual(standing(NOON + 6 * DAY), "report_debt")
        self.assertIn("`C1`: report unqualified", stopped(NOON + DAY))
        self.assertIn("`C1`: report debt", stopped(NOON + 6 * DAY))

    def blockers_for(self, subject, clock):
        handoff = json.loads(self.tool(
            "handoff", "--store", self.fixture.store, "--repo", str(self.fixture.repo),
            "--run", self.run_id, "--subject", subject, clock=clock).stdout)
        return {i["requirement"]: i["reason"] for i in handoff["delivery"]["evidence"]["blockers"]}


class FaultFromArgumentTests(Case):
    def test_revert_needs_a_commit_and_a_commit_excludes_a_patch_file(self):
        self.open()
        alone = self.tool("check", "--store", self.fixture.store, "probe", "--revert", check=False)
        self.assertNotEqual(alone.returncode, 0)
        both = self.tool("check", "--store", self.fixture.store, "probe", "--fault-from", "HEAD",
                         "--fault", "x.patch", check=False)
        self.assertNotEqual(both.returncode, 0)
        self.assertTrue(re.search(r"cannot be used with", both.stderr), both.stderr)


if __name__ == "__main__":
    unittest.main()
