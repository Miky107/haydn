"""Gate integrity (ADR 0093): a change to a gate is found, measured and
approved by digest. A scripted repository with a CI file, a coverage file, a
gate file and tests; the project declares what is a gate, Haydn compares the
same key between the base and the candidate, and a weakening holds delivery
until the user confirms it.
"""

import json
import os
from pathlib import Path
import re
import unittest

from report_gates import ReportCase, policy

CI = "jobs:\n  test:\n    timeout-minutes: 10\n    retries: 1\n    steps:\n      - run: make test\n"
COVERAGE = "[report]\nfail_under = 90\n"
FILES = {
    "ci/pipeline.yml": CI,
    "ci/coverage.toml": COVERAGE,
    "ci/gate.json": '{"retries": 1}\n',
    "tests/test_a.py": "def test_a():\n    assert True\n",
    "src/app.txt": "app\n",
}


class GateCase(ReportCase):
    def setUp(self):
        super().setUp()
        self.base = self.commit(policy([]), files=FILES)
        self.run = self.start()

    def gates(self, *argv, check=True):
        done = self.cli("gates", *argv, "--store", self.fixture.store, check=check)
        return json.loads(done.stdout) if done.returncode == 0 and done.stdout else done

    def declare(self):
        for name, globs in (
            ("ci", ["ci/*.yml"]), ("lint-config", ["ci/*.toml"]),
            ("gate-config", ["ci/gate.json"]), ("tests", ["tests/**"]),
        ):
            args = ["propose", "--class", name]
            for glob in globs:
                args += ["--glob", glob]
            adopted = self.fixture.confirm(
                ("gates", *args, "--store", self.fixture.store), "adopt")
            self.assertTrue(adopted["adopted"], adopted)

    def change(self, files, message="change"):
        git = self.fixture.git
        self.fixture.tree(files)
        commit = git("commit-tree", git("write-tree"), "-p", git("rev-parse", "HEAD"), "-m", message)
        git("update-ref", "HEAD", commit)

    def inventory(self, *extra):
        return self.gates("inventory", *extra)

    def effects(self, found=None):
        return (found or self.inventory())["changes"]

    def approve(self, *extra):
        return self.fixture.confirm(
            ("gates", "approve", "--store", self.fixture.store, *extra), "approve")

    def gate_files(self):
        return sorted(
            str(path.relative_to(self.fixture.repo))
            for path in self.fixture.repo.rglob("*")
            if ".git" not in path.relative_to(self.fixture.repo).parts and path.is_file())


class UndeclaredTests(GateCase):
    def test_without_classes_the_report_says_so_and_looks_for_bypass_markers_only(self):
        self.change({"ci/pipeline.yml": CI.replace("10", "99"), "run.sh": "git push --no-verify\n"})
        found = self.inventory()
        self.assertFalse(found["classes_declared"])
        self.assertIn("gate classes not declared", found["note"])
        self.assertEqual([item["rule"] for item in found["changes"]], ["--no-verify"], found)
        self.assertTrue(found["blocks_delivery"])

    def test_a_commit_message_that_skips_ci_is_a_bypass(self):
        self.change({"src/app.txt": "app 2\n"}, message="tweak\n\n[skip ci]")
        found = self.inventory()
        self.assertEqual([item["class"] for item in found["changes"]], ["commit"], found)


class RelaxedValueTests(GateCase):
    def setUp(self):
        super().setUp()
        self.declare()

    def test_a_raised_timeout_blocks_until_it_is_confirmed(self):
        self.change({"ci/pipeline.yml": CI.replace("10", "30")})
        found = self.inventory()
        [effect] = found["changes"]
        self.assertEqual(
            (effect["file"], effect["key"], effect["old"], effect["new"]),
            ("ci/pipeline.yml", "jobs.test.timeout-minutes", "10", "30"))
        self.assertTrue(found["blocks_delivery"])
        self.assertFalse(effect["approved"])
        approved = self.approve()
        self.assertEqual(len(approved["approved"]), 1, approved)
        after = self.inventory()
        self.assertFalse(after["blocks_delivery"], after)
        self.assertTrue(after["changes"][0]["approved"])

    def test_a_lowered_coverage_minimum_blocks(self):
        self.change({"ci/coverage.toml": COVERAGE.replace("90", "60")})
        [effect] = self.effects()
        self.assertEqual((effect["key"], effect["old"], effect["new"]), ("report.fail_under", "90", "60"))

    def test_a_tightened_value_does_not_block(self):
        self.change({
            "ci/pipeline.yml": CI.replace("10", "5"),
            "ci/coverage.toml": COVERAGE.replace("90", "95"),
        })
        found = self.inventory()
        self.assertEqual(found["changes"], [])
        self.assertFalse(found["blocks_delivery"])
        self.assertIn("every hunk was inspected", found["summary"])

    def test_continue_on_error_added_blocks(self):
        self.change({"ci/pipeline.yml": CI.replace("steps:", "continue-on-error: true\n    steps:")})
        [effect] = self.effects()
        self.assertEqual((effect["kind"], effect["rule"]), ("bypass", "continue-on-error: true"))

    def test_an_unparseable_gate_file_is_listed_as_uninspected_not_clean(self):
        self.change({"ci/gate.json": '{"retries": 9'})
        found = self.inventory()
        [broken] = [file for file in found["files"] if file["path"] == "ci/gate.json"]
        self.assertIn("unparseable as JSON", broken["uninspected"])
        self.assertEqual(found["coverage"]["uninspected_files"], 1)
        self.assertNotIn("every hunk was inspected", found["summary"])
        self.assertIn("partial", found["summary"])

    def test_an_approval_stops_covering_a_new_effect_in_the_same_class(self):
        self.change({"ci/pipeline.yml": CI.replace("10", "30")})
        self.approve()
        self.change({"ci/pipeline.yml": CI.replace("10", "30").replace("retries: 1", "retries: 4")})
        found = self.inventory()
        states = {item["key"]: item["approved"] for item in found["changes"]}
        self.assertEqual(states, {
            "jobs.test.timeout-minutes": True, "jobs.test.retries": False}, found)
        self.assertTrue(found["blocks_delivery"])
        # The same key relaxed further is a different effect too.
        self.change({"ci/pipeline.yml": CI.replace("10", "300")})
        found = self.inventory()
        [effect] = [item for item in found["changes"] if item["key"].endswith("timeout-minutes")]
        self.assertFalse(effect["approved"], found)


class ProjectRuleTests(GateCase):
    PROPOSE = ("--rule", "skip-marker", "--class", "tests", "--pattern", r"^\s*@skip\b",
               "--reason", "a skipped test checks nothing")

    def setUp(self):
        super().setUp()
        self.declare()

    def propose(self, seed, *extra):
        return ("gates", "propose", *self.PROPOSE, "--seed", seed, "--store", self.fixture.store, *extra)

    def test_a_proposed_rule_is_qualified_confirmed_and_then_flags_a_new_match(self):
        adopted = self.fixture.confirm(self.propose("@skip"), "adopt")
        self.assertTrue(adopted["adopted"])
        self.assertIn("Calibration: it would have flagged 0 line(s)", adopted["proposal"])
        self.change({"tests/test_a.py": "@skip\ndef test_a():\n    assert True\n"})
        [effect] = self.effects()
        self.assertEqual((effect["kind"], effect["rule"]), ("pattern", "rule:skip-marker"))
        self.assertEqual(effect["line"], "@skip")
        self.assertTrue(self.inventory()["blocks_delivery"])

    def test_a_rule_that_misses_its_own_seed_is_not_offered_to_the_user(self):
        refused = self.cli(*self.propose("@xfail"), check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("does not flag", refused.stderr)
        self.change({"tests/test_a.py": "@skip\n"})
        self.assertEqual(self.effects(), [], "an unadopted rule flags nothing")

    def test_calibration_counts_what_a_rule_would_have_flagged_in_history(self):
        self.change({"tests/test_a.py": "@skip\ndef test_a():\n    pass\n"}, message="skip it")
        self.change({"tests/test_b.py": "@skip\ndef test_b():\n    pass\n"}, message="and another")
        adopted = self.fixture.confirm(self.propose("@skip"), "adopt")
        self.assertIn("flagged 2 line(s) in the last", adopted["proposal"], adopted)


class CalibrateTests(GateCase):
    def test_calibrate_counts_hits_over_history(self):
        self.declare()
        self.change({"ci/pipeline.yml": CI + "      - run: git commit --no-verify\n"}, message="one")
        self.change({"ci/pipeline.yml": CI + "      - run: make || true\n"}, message="two")
        self.change({"src/app.txt": "app 2\n"}, message="three [ci skip]")
        counted = self.gates("calibrate", "--commits", "10")
        self.assertEqual(counted["flagged"], {
            "--no-verify": 1, "|| true": 1, "[skip ci]": 1}, counted)
        self.assertEqual(counted["commits"], 4)
        self.assertTrue(counted["classes_declared"])

    def test_calibrate_without_classes_says_so(self):
        counted = self.gates("calibrate")
        self.assertFalse(counted["classes_declared"])
        self.assertEqual(counted["note"], "gate classes not declared")


class DeliveryTests(GateCase):
    def hold(self, subject):
        handoff = self.json(
            "handoff", "--store", self.fixture.store, "--repo", str(self.fixture.repo),
            "--run", self.run, "--subject", subject)
        return {
            item["requirement"]: item
            for item in handoff["delivery"]["evidence"]["blockers"]
            if item["requirement"].startswith("gate:")}

    def test_delivery_names_the_change_until_the_user_approves_it(self):
        self.declare()
        self.change({"ci/pipeline.yml": CI.replace("10", "30")})
        subject = self.fixture.git("rev-parse", "HEAD^{tree}")
        held = self.hold(subject)
        self.assertEqual(list(held), ["gate:ci"], held)
        self.assertEqual(held["gate:ci"]["reason"], "gate_change_unapproved")
        self.assertIn("ci/pipeline.yml: jobs.test.timeout-minutes 10 -> 30", held["gate:ci"]["hint"])
        self.approve("--run", self.run)
        self.assertEqual(self.hold(subject), {})

    def test_a_change_that_weakens_nothing_is_not_held(self):
        self.declare()
        self.change({"src/app.txt": "app 2\n"})
        self.assertEqual(self.hold(self.fixture.git("rev-parse", "HEAD^{tree}")), {})


class ChatApprovalTests(GateCase):
    """`gates approve` with no terminal: the user answers in the chat (ADR 0083)."""

    SESSION = "gate-chat-session"

    def setUp(self):
        super().setUp()
        self.declare()
        self.calls = 0
        self.hook("session-start", "SessionStart", source="startup")
        self.change({
            "ci/pipeline.yml": CI.replace("10", "30"),
            "ci/coverage.toml": COVERAGE.replace("90", "60"),
        })
        self.ids = {
            item["key"]: item["id"] for item in self.inventory()["changes"]}
        self.assertEqual(len(self.ids), 2, self.ids)
        self.timeout = self.ids["jobs.test.timeout-minutes"]
        self.coverage = self.ids["report.fail_under"]

    def hook(self, command, event, **fields):
        self.calls += 1
        payload = {
            "session_id": self.SESSION, "cwd": str(self.fixture.repo),
            "hook_event_name": event, "tool_use_id": f"call-{self.calls}", **fields}
        return self.fixture.cli(
            "hook", command, "--store", self.fixture.store, "--answers",
            payload=json.dumps(payload), env=self.env).stdout

    def user_says(self, request, summary, answer):
        question = f"{request}: may I do this? {summary}"
        return self.hook(
            "post-tool-use", "PostToolUse", tool_name="AskUserQuestion",
            tool_input={"questions": [{"question": question}]},
            tool_response={"questions": [{"question": question}], "answers": {question: answer}})

    def approve_effect(self, effect):
        return self.cli(
            "gates", "approve", "--effect", effect, "--run", self.run,
            "--store", self.fixture.store, check=False)

    def asked(self, result):
        """The request a refused command printed: its id and the summary it quotes."""
        self.assertNotEqual(result.returncode, 0, result.stdout)
        found = re.search(r"Request (ap-[0-9a-f]{8})", result.stderr)
        self.assertTrue(found, result.stderr)
        return found.group(1), re.search(r"What it authorizes: (.*)", result.stderr).group(1)

    def approved(self):
        return {
            item["key"]: item["approved"] for item in self.inventory()["changes"]}

    def test_one_change_is_approved_in_the_chat_and_another_refused(self):
        request, summary = self.asked(self.approve_effect(self.timeout))
        self.assertIn("jobs.test.timeout-minutes 10 -> 30", summary)
        self.assertNotIn("fail_under", summary, "the request names only the change asked about")
        self.user_says(request, summary, f"Approve {request}")
        done = self.approve_effect(self.timeout)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(len(json.loads(done.stdout)["approved"]), 1)
        self.assertEqual(self.approved(), {
            "jobs.test.timeout-minutes": True, "report.fail_under": False})

        request, summary = self.asked(self.approve_effect(self.coverage))
        self.assertIn("report.fail_under 90 -> 60", summary)
        self.user_says(request, summary, f"Deny {request}")
        refused = self.approve_effect(self.coverage)
        self.assertEqual(refused.returncode, 0, refused.stderr)
        self.assertEqual(json.loads(refused.stdout), {"approved": [], "refused": True})
        found = self.inventory()
        self.assertEqual(self.approved(), {
            "jobs.test.timeout-minutes": True, "report.fail_under": False})
        self.assertTrue(found["blocks_delivery"])

    def test_a_half_answer_approves_nothing_and_the_question_is_asked_again(self):
        request, summary = self.asked(self.approve_effect(self.timeout))
        # Without the request's id, and without its summary: neither counts.
        self.user_says(request, summary, "Approve")
        self.hook(
            "post-tool-use", "PostToolUse", tool_name="AskUserQuestion",
            tool_input={"questions": [{"question": f"Shall I go ahead with {request}?"}]},
            tool_response={"answers": {f"Shall I go ahead with {request}?": f"Approve {request}"}})
        again, repeated = self.asked(self.approve_effect(self.timeout))
        self.assertEqual((again, repeated), (request, summary), "the same question is asked again")
        self.assertEqual(self.approved(), {
            "jobs.test.timeout-minutes": False, "report.fail_under": False})
        kept = [path.name for path in (Path(self.fixture.store).parent / "gates").rglob("*")]
        self.assertNotIn("gate-approvals.toml", kept)

    def test_an_answer_for_one_change_does_not_approve_another(self):
        request, summary = self.asked(self.approve_effect(self.timeout))
        self.user_says(request, summary, f"Approve {request}")
        other = self.asked(self.approve_effect(self.coverage))
        self.assertNotEqual(other[0], request)
        self.assertEqual(self.approved(), {
            "jobs.test.timeout-minutes": False, "report.fail_under": False})


class RepositoryTests(GateCase):
    def test_nothing_is_written_into_the_repository(self):
        before = self.gate_files()
        self.declare()
        self.fixture.confirm(
            ("gates", "propose", *ProjectRuleTests.PROPOSE, "--seed", "@skip",
             "--store", self.fixture.store), "adopt")
        self.change({"ci/pipeline.yml": CI.replace("10", "30")})
        self.inventory()
        self.approve()
        self.gates("calibrate")
        after = self.gate_files()
        self.assertEqual(
            sorted(set(after) - set(before)),
            [], "gates wrote files into the checkout")
        self.assertEqual(self.fixture.git("status", "--porcelain"), "")
        state = Path(self.fixture.store).parent / "gates"
        self.assertEqual(
            sorted(path.name for path in state.rglob("*") if path.is_file()),
            ["gate-approvals.toml", "gates.toml"])


if __name__ == "__main__":
    os.environ.setdefault("HAYDN_TEST_BINARY", "target/debug/haydn")
    unittest.main()
