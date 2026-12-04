"""Gate integrity (ADR 0093): a change to a gate is found, measured and
approved by digest. A scripted repository with a CI file, a coverage file, a
gate file and tests; the project declares what is a gate, Haydn compares the
same key between the base and the candidate, and a weakening holds delivery
until the user confirms it.
"""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import unittest

from report_gates import RUNNER, ReportCase, policy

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
        # Haydn's home: the project's gate files live under the data directory.
        self.data = self.folder / "data"
        self.env["XDG_DATA_HOME"] = str(self.data)
        previous = os.environ.get("XDG_DATA_HOME")
        os.environ["XDG_DATA_HOME"] = str(self.data)
        self.addCleanup(
            lambda: os.environ.__setitem__("XDG_DATA_HOME", previous)
            if previous is not None else os.environ.pop("XDG_DATA_HOME", None))
        self.base = self.commit(self.policy_text(), files={**FILES, **self.extra_files})
        self.run = self.start()

    extra_files = {}

    def policy_text(self):
        return policy([])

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


CASES = r"""set -u
skipped=""
[ -f skip.flag ] && skipped="<skipped/>"
echo "<testsuites><testsuite name=\"s\"><testcase classname=\"c\" name=\"alpha\">$skipped</testcase><testcase classname=\"c\" name=\"beta\"/></testsuite></testsuites>"
"""


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class CaseEffectTests(GateCase):
    """The case model's gate changes (ADR 0093 section 4): a case that passed
    on the base tree and is skipped on the candidate."""

    extra_files = {"cases.sh": CASES}

    def policy_text(self):
        return policy([("cases", "cases.sh", '{ format = "junit" }')])

    def test_a_case_skipped_since_the_base_is_a_gate_change_until_it_is_approved(self):
        self.declare()
        self.assertEqual(self.effects(self.inventory("--run", self.run)), [])
        (self.fixture.repo / "skip.flag").write_text("x\n", encoding="utf-8")
        self.cli("check", "--store", self.fixture.store, "cases")
        found = self.effects(self.inventory("--run", self.run))
        self.assertEqual(
            [(item["kind"], item["key"]) for item in found], [("quarantine", "c::alpha")], found)
        self.assertIn("skipped on the candidate", found[0]["line"])
        self.assertFalse(found[0]["approved"])
        self.approve("--run", self.run)
        self.assertTrue(all(item["approved"] for item in self.effects(
            self.inventory("--run", self.run))))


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
    REASON = "a skipped test checks nothing"
    PROPOSE = ("--class", "tests", "--pattern", r"^\s*@skip\b", "--reason", REASON)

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
        self.assertEqual(effect["kind"], "pattern")
        self.assertRegex(effect["rule"], r"^rule:[0-9a-f]{12}$")
        self.assertEqual((effect["line"], effect["why"]), ("@skip", self.REASON))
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


class HomeTests(GateCase):
    """The gate files live in the project's home, and the rules in its table."""

    def home(self):
        [home] = (self.data / "haydn" / "repos").glob("*")
        return home

    def adopt_rule(self):
        self.declare()
        return self.fixture.confirm(
            ("gates", "propose", *ProjectRuleTests.PROPOSE, "--seed", "@skip",
             "--store", self.fixture.store), "adopt")

    def test_nothing_is_written_into_the_repository(self):
        before = self.gate_files()
        self.adopt_rule()
        self.change({"ci/pipeline.yml": CI.replace("10", "30")})
        self.inventory()
        self.approve()
        self.gates("calibrate")
        self.assertEqual(sorted(set(self.gate_files()) - set(before)), [])
        self.assertEqual(self.fixture.git("status", "--porcelain"), "")
        self.assertFalse((Path(self.fixture.store).parent / "gates").exists(),
                         "nothing is kept beside the run store any more")

    def test_classes_approvals_and_the_rule_are_in_the_home(self):
        self.adopt_rule()
        self.change({"ci/pipeline.yml": CI.replace("10", "30")})
        self.approve()
        home = self.home()
        classes = (home / "gates.toml").read_text()
        self.assertIn("ci/*.yml", classes)
        self.assertNotIn("[[rules]]", classes)
        policy = (home / "policy.toml").read_text()
        self.assertIn("[[rules]]", policy)
        self.assertIn(ProjectRuleTests.REASON, policy)
        self.assertIn("[rules.gate]", policy)
        self.assertIn('level = "lint"', policy)
        self.assertTrue((home / "gate-approvals.toml").is_file())
        committed = self.fixture.git  # the repository's history is untouched
        self.assertEqual(committed("log", "--format=%s", "-1"), "change")

    def test_an_approval_is_not_part_of_the_pinned_policy(self):
        """Approving changes the home's state, never the snapshot a run is pinned to."""
        self.declare()
        self.change({"ci/pipeline.yml": CI.replace("10", "30")})

        def pinned():
            return self.cli("discover", "--repo", ".", "--policy-ref", "HEAD").stdout
        before = pinned()
        self.approve()
        self.assertEqual(before, pinned())

    def legacy_directory(self):
        common = Path(self.fixture.git("rev-parse", "--git-common-dir"))
        common = (self.fixture.repo / common).resolve()
        digest = hashlib.sha256(str(common).encode()).hexdigest()[:16]
        return Path(self.fixture.store).parent / "gates" / f"{common.parent.name}-{digest}"

    def test_files_kept_beside_the_store_are_carried_into_the_home_with_their_approvals(self):
        self.declare()
        self.change({"ci/pipeline.yml": CI.replace("10", "30")})
        self.approve()
        home = self.home()
        approvals = (home / "gate-approvals.toml").read_text()
        # What the previous release kept, where it kept it.
        legacy = self.legacy_directory()
        legacy.mkdir(parents=True)
        (legacy / "gate-approvals.toml").write_text(approvals)
        (legacy / "gates.toml").write_text(
            '[classes]\nci = ["ci/*.yml"]\ntests = ["tests/**"]\n\n'
            '[[rules]]\nid = "skip-marker"\npattern = "^\\\\s*@skip"\n'
            'reason = "a skipped test checks nothing"\nclass = "tests"\n')
        shutil.rmtree(self.data)
        found = self.inventory()
        self.assertTrue(found["classes_declared"], found)
        [change] = found["changes"]
        self.assertTrue(change["approved"], "the approval survived the move")
        self.assertFalse(found["blocks_delivery"])
        home = self.home()
        self.assertIn("[rules.gate]", (home / "policy.toml").read_text())
        self.assertIn("gate-seed:migrated", (home / "policy.toml").read_text())
        # The carried rule now flags a new match, and a second read changes nothing.
        self.change({"tests/test_a.py": "@skip\n"})
        flagged = [item for item in self.inventory()["changes"] if item["kind"] == "pattern"]
        self.assertEqual(len(flagged), 1, flagged)
        self.assertEqual((home / "policy.toml").read_text().count("[[rules]]"), 1)
        self.assertTrue(legacy.is_dir(), "the old files are left where they were")


if __name__ == "__main__":
    os.environ.setdefault("HAYDN_TEST_BINARY", "target/debug/haydn")
    unittest.main()
