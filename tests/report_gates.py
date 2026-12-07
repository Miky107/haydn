"""Report gates (ADR 0069): a verifier that declares a report format is
compared with its own receipt on the run's base tree. Haydn parses the
formats (metrics, SARIF, JUnit), never the language or tool behind them.

The cases that run a verifier need a container runner (HAYDN_TEST_RUNNER, as
for the other suites) and skip without one.
"""

import difflib
import json
import os
from pathlib import Path
import tempfile
import time
import unittest
import uuid

from conformance import Fixture

TARGET = "refs/haydn-test/target"
POLICY2 = "refs/haydn-test/policy2"
RUNNER = os.environ.get("HAYDN_TEST_RUNNER")

# Three instruments written for this suite. Each reads a plain-text file and
# prints a report in one of the protocol formats; none knows a language.
METRICS = r"""set -eu
if grep -q BROKEN src/code.txt; then echo not-json; exit 0; fi
awk 'BEGIN { printf "{\"schema_version\":1,\"provider\":{\"name\":\"lines\",\"version\":\"1\",\"method\":\"per-line\",\"configuration\":\"default\"},\"files\":[{\"path\":\"src/code.txt\",\"units\":[" }
/^unit / { if (n++) printf ","; printf "{\"symbol\":[\"%s\"],\"span\":{\"start_line\":%d,\"end_line\":%d},\"scores\":{\"cyclomatic\":%d}}", $2, NR, NR, $3 }
END { print "]}]}" }' src/code.txt
"""
SARIF = r"""set -eu
awk 'BEGIN { printf "{\"version\":\"2.1.0\",\"runs\":[{\"tool\":{\"driver\":{\"name\":\"todo-finder\"}},\"results\":[" }
/TODO/ { if (n++) printf ","; printf "{\"ruleId\":\"todo\",\"message\":{\"text\":\"TODO left: %s\"},\"locations\":[{\"physicalLocation\":{\"artifactLocation\":{\"uri\":\"src/code.txt\"},\"region\":{\"startLine\":%d}}}]}", $2, NR }
END { print "]}]}" }' src/code.txt
"""
JUNIT = r"""set -eu
awk 'BEGIN { print "<testsuites><testsuite name=\"cases\">" }
{ body = ""; if ($2 == "fail") body = "<failure message=\"no\"/>"; if ($2 == "skip") body = "<skipped/>";
  printf "<testcase classname=\"suite\" name=\"%s\">%s</testcase>\n", $1, body }
END { print "</testsuite></testsuites>" }' cases.txt
"""
FIXTURE_FILES = {
    "meter.sh": METRICS, "todo.sh": SARIF, "cases.sh": JUNIT,
    "src/code.txt": "unit f 3\nunit g 12\nunit h 14\n",
    "cases.txt": "alpha pass\nbeta pass\ngamma pass\n",
}


def policy(verifiers, extra="", required=()):
    text = (
        "schema_version = 1\n"
        f'[delivery]\ntarget_ref = "{TARGET}"\n'
        f'required_verifiers = {json.dumps(list(required))}\nindependent_review = false\n'
        f"{extra}"
    )
    for name, script, report in verifiers:
        text += (
            f'[[verifications]]\nid = "{name}"\nstage = "verify"\n'
            f'argv = ["/bin/sh", "{script}"]\ncriterion = "CONTRIBUTING.md"\n'
        )
        if report:
            text += f"report = {report}\n"
    return text


METER = ("meter", "meter.sh", '{ format = "metrics", inputs = ["meter.sh"] }')
TODOS = ("todos", "todo.sh", '{ format = "sarif" }')
CASES = ("cases", "cases.sh", '{ format = "junit" }')


def patch(path, old, new):
    return "".join(difflib.unified_diff(
        old.splitlines(True), new.splitlines(True), f"a/{path}", f"b/{path}"))


class ReportCase(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-reports-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.env = {**os.environ, "XDG_CONFIG_HOME": str(self.folder / "config")}
        self.config = self.folder / "config" / "haydn" / "config.toml"
        self.config.parent.mkdir(parents=True)
        self.configure("manual")

    def configure(self, delivery):
        """Write the operator config, and let the run deliver when the policy is met or hold it open.

        `continue` records a delivery whose policy is met (ADR 0106). A run that must
        stay open for the next check waits on an independent review, which the
        meters under test do not provide.
        """
        self.holds = delivery == "manual"
        config = self.config
        if RUNNER:
            runner = json.loads(RUNNER)
            options = dict(zip(runner[::2], runner[1::2]))
            text = (
                "[runner]\n"
                f'docker_bin = "{options["--container-client"]}"\n'
                f'docker_socket = "{options["--container-socket"]}"\n'
                f'image = "{options["--runner-image"]}"\n'
            )
        else:
            text = ""
        config.write_text(text, encoding="utf-8")

    def commit(self, toml, files=None, branch="task/reports"):
        if self.holds:
            toml = toml.replace("independent_review = false", "independent_review = true")
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({
            ".haydn.toml": toml, "CONTRIBUTING.md": "Run the meters before delivery.\n",
            **(FIXTURE_FILES if files is None else files),
        })
        # A root commit names the project, so each baseline must be its own root:
        # two made in the same second from the same tree would be one project.
        commit = git("commit-tree", git("write-tree"), "-m", f"baseline {time.time_ns()}")
        git("update-ref", "HEAD", commit)
        git("update-ref", TARGET, commit)
        git("switch", "-q", "-c", branch)
        return git("rev-parse", "HEAD^{tree}")

    def cli(self, *argv, check=True):
        done = self.fixture.cli(*argv, check=False, env=self.env)
        if check and done.returncode:
            self.fail(f"{argv[:3]} exited {done.returncode}: {done.stderr}\n{done.stdout[:2000]}")
        return done

    def json(self, *argv):
        return json.loads(self.cli(*argv).stdout)

    def start(self):
        return self.json("start", "--store", self.fixture.store)["run_id"]

    def check(self, verifier, *extra):
        return self.json("check", "--store", self.fixture.store, verifier, *extra)

    def status(self):
        return self.json("status", "--store", self.fixture.store)

    def criterion(self, identifier, verifier, require):
        return self.cli(
            "criterion", "add", "--store", self.fixture.store, "--id", identifier,
            "--check", verifier, *(("--require", require) if require else ()),
            f"{verifier} holds",
        )

    def states(self):
        return {item["id"]: item["state"] for item in self.status()["criteria"]}

    def write(self, name, text):
        path = self.fixture.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def read(self, name):
        return (self.fixture.repo / name).read_text(encoding="utf-8")

    def fault(self, verifier, path, new, name="fault.patch"):
        """Qualify the verifier with a patch that rewrites PATH to NEW."""
        text = patch(path, self.read(path), new)
        (self.folder / name).write_text(text, encoding="utf-8")
        return self.cli(
            "check", "--store", self.fixture.store, verifier, "--fault",
            str(self.folder / name), check=False)


class DeclarationTests(ReportCase):
    """No container runner: what the policy and the criteria accept."""

    def discover(self, toml):
        tree = self.commit(toml)
        return json.loads(self.cli("discover", "--repo", ".", "--policy-ref", tree).stdout)

    def test_a_verifier_declares_the_format_its_stdout_carries(self):
        found = self.discover(policy([METER, TODOS, CASES]))
        reports = {binding["id"]: binding["report"] for binding in found["verifications"]}
        self.assertEqual(reports, {
            "meter": {"format": "metrics", "inputs": ["meter.sh"]},
            "todos": {"format": "sarif"}, "cases": {"format": "junit"},
        })

    def test_an_unknown_format_or_a_second_report_is_refused_with_its_fix(self):
        unknown = self.discover(policy([("meter", "meter.sh", '{ format = "tap" }')]))
        self.assertEqual(unknown["verifications"], [], unknown)
        self.assertTrue(unknown["diagnostics"], unknown)
        self.fixture.git("switch", "-q", "main")
        self.fixture.git("branch", "-q", "-D", "task/reports")
        # Each declaration is a new project: its policy goes to the home of its own root.
        self.fixture.git("update-ref", "-d", "refs/heads/main")
        both = policy([("meter", "meter.sh", '{ format = "metrics" }')]).replace(
            'report = { format = "metrics" }',
            'report = { format = "metrics" }\n[verifications.case_report]\n'
            'format = "tap13"\nrequired_cases = ["a"]\nverifier_inputs = ["meter.sh"]')
        found = self.discover(both)
        self.assertEqual(found["verifications"], [], found)
        self.assertIn("keep one in [[verifications]]", " ".join(found["diagnostics"]))

    def test_bars_are_the_repositorys_to_set_and_belong_to_the_root_policy(self):
        found = self.discover(policy([METER], extra="[report.bars]\ncrap = 15\nsarif_results = 2\n"))
        self.assertEqual(found["report_bars"], {"crap": 15.0, "sarif_results": 2.0})
        self.fixture.git("switch", "-q", "main")
        self.fixture.git("branch", "-q", "-D", "task/reports")
        # Each declaration is a new project: its policy goes to the home of its own root.
        self.fixture.git("update-ref", "-d", "refs/heads/main")
        invalid = self.discover(policy([METER], extra="[report.bars]\ncrap = -1\n"))
        self.assertTrue(any("at least 0" in line for line in invalid["diagnostics"]), invalid)

    def test_a_condition_needs_a_verifier_that_declares_a_report(self):
        self.commit(policy([METER, ("plain", "meter.sh", None)]))
        self.start()
        refused = json.loads(self.criterion("C1", "plain", "no_regression").stdout)
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("declares `report", refused["reason"])
        accepted = json.loads(self.criterion("C2", "meter", "boy_scout").stdout)
        self.assertEqual(accepted["disposition"], "criterion_recorded", accepted)
        crowded = self.cli(
            "criterion", "add", "--store", self.fixture.store, "--id", "C3", "--check", "meter",
            "--case", "a", "--require", "no_regression", "text", check=False)
        self.assertNotEqual(crowded.returncode, 0)

    def test_a_unit_waiver_is_the_operators_alone(self):
        self.commit(policy([METER]))
        run = self.start()
        revision = self.json("status", "--store", self.fixture.store)["revision"]
        submitted = self.fixture.request({
            "schema_version": 1, "operation": "submit", "run_id": run,
            "request_id": str(uuid.uuid4()), "expected_revision": revision,
            "input": {"kind": "waive_debt", "verifier": "meter", "debt": "x", "reason": "easier"},
        })
        self.assertEqual(submitted["disposition"], "rejected", submitted)
        self.assertIn("haydn criterion waive", submitted["reason"])
        unknown = json.loads(self.cli(
            "criterion", "waive", "--store", self.fixture.store, "--verifier", "meter",
            "--debt", "x", "--reason", "easier").stdout)
        self.assertEqual(unknown["disposition"], "rejected", unknown)
        self.assertIn("owes no debt", unknown["reason"])


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class MetricsTests(ReportCase):
    def test_no_regression_is_compared_with_a_base_the_check_obtains_once(self):
        self.commit(policy([METER]))
        self.start()
        self.write("src/code.txt", "unit f 3\nunit g 11\nunit h 14\n")
        first = self.check("meter")["report"]
        self.assertEqual(first["status"], "compared", first)
        self.assertFalse(first["regression"], first)
        self.assertEqual(first["format"], "metrics")
        self.assertEqual(first["base_source"], "executed")
        self.assertNotEqual(first["base"], first["candidate"])
        self.assertEqual(first["delta"]["changed"]["count"], 1)
        self.write("src/code.txt", "unit f 3\nunit g 10\nunit h 14\n")
        again = self.check("meter")["report"]
        self.assertEqual(again["base_source"], "recorded")
        self.assertEqual(again["base"], first["base"])

    def test_a_score_that_went_up_is_a_regression_and_holds_the_criterion(self):
        self.commit(policy([METER]))
        self.start()
        self.criterion("C1", "meter", "no_regression")
        self.write("src/code.txt", "unit f 4\nunit g 12\nunit h 14\n")
        report = self.check("meter")["report"]
        self.assertTrue(report["regression"], report)
        self.assertEqual(report["regressions"]["items"][0]["reason"], "score_increased")
        self.assertEqual(self.states()["C1"], "report_regressed")

    def test_a_base_that_does_not_parse_is_incomparable_never_no_regression(self):
        self.commit(policy([METER]), files={**FIXTURE_FILES, "src/code.txt": "BROKEN\n"})
        self.start()
        self.write("src/code.txt", "unit f 3\n")
        report = self.check("meter")["report"]
        self.assertEqual(report["status"], "incomparable", report)
        self.assertNotIn("regression", report)
        self.assertIn("base receipt does not parse as metrics", report["reason"])
        self.assertIn("haydn check meter", report["fix"])
        self.criterion("C1", "meter", "no_regression")
        self.assertEqual(self.states()["C1"], "report_incomparable")

    def test_a_changed_format_never_compares_with_the_old_receipt(self):
        self.commit(policy([METER]))
        self.start()
        self.write("src/code.txt", "unit f 3\nunit g 11\nunit h 14\n")
        first = self.check("meter")["report"]
        sarif = policy([("meter", "meter.sh", '{ format = "sarif" }')])
        tree = self.fixture.tree({".haydn.toml": sarif})
        commit = self.fixture.git("commit-tree", tree, "-p", "HEAD", "-m", "format")
        self.fixture.git("update-ref", POLICY2, commit)
        revision = self.status()["revision"]
        self.fixture.apply((
            "revise-policy", "--store", self.fixture.store, "--run", self.status()["run_id"],
            "--revision", revision, "--request-id", str(uuid.uuid4()),
            "--policy-ref", POLICY2, "--reason", "report the instrument as SARIF",
        ), env=self.env)
        second = self.check("meter")["report"]
        self.assertEqual(second["base_source"], "executed", second)
        self.assertNotEqual(second["base"], first["base"])
        self.assertEqual(second["status"], "incomparable", second)
        self.assertIn("does not parse as sarif", second["reason"])

    def test_a_touched_unit_over_the_bar_owes_improvement_until_the_operator_waives_it(self):
        self.commit(policy([METER]))
        self.start()
        self.criterion("C1", "meter", "boy_scout")
        # g (12) is touched and unchanged: over the bar of 10, no better than base.
        self.write("src/code.txt", "unit f 3\nunit g 12 \nunit h 14\n")
        report = self.check("meter")["report"]
        self.assertFalse(report["regression"], report)
        self.assertEqual([debt["unit"] for debt in report["debts"]], ["src/code.txt::g"])
        self.assertFalse(report["gate_met"])
        self.assertIn("haydn criterion waive", report["debts"][0]["waive"])
        self.assertEqual(self.states()["C1"], "report_debt")
        # h (14) is untouched: held to no regression only.
        self.assertNotIn("h", " ".join(debt["unit"] for debt in report["debts"]))
        debt = report["debts"][0]["id"]
        # The waiver applies when the command runs, and the status names it as a weakened check.
        self.assertIsNone(self.status().get("weakened"))
        waived = self.fixture.apply((
            "criterion", "waive", "--store", self.fixture.store, "--verifier", "meter",
            "--debt", debt, "--reason", "g is rewritten in the next task",
        ), env=self.env)
        self.assertEqual(waived["disposition"], "report_recorded", waived)
        self.assertEqual(self.states()["C1"], "report_unqualified")
        [weakening] = self.status()["weakened"]
        self.assertEqual(weakening["kind"], "waiver", weakening)
        self.assertIn("g is rewritten in the next task", weakening["reason"])

    def test_improving_a_touched_unit_meets_the_bar_by_being_better(self):
        self.commit(policy([METER]))
        self.start()
        self.criterion("C1", "meter", "boy_scout")
        self.write("src/code.txt", "unit f 3\nunit g 11\nunit h 14\n")
        report = self.check("meter")["report"]
        self.assertEqual(report["debts"], [], report)
        self.assertEqual(report["improved"]["worst_touched"], [
            {"score": "cyclomatic", "before": 12.0, "after": 11.0}])
        self.write("src/code.txt", "unit f 3\nunit g 10\nunit h 14\n")
        self.assertEqual(self.check("meter")["report"]["debts"], [])

    def test_a_repository_bar_replaces_the_default(self):
        self.commit(policy([METER], extra="[report.bars]\ncyclomatic = 12\n"))
        self.start()
        self.write("src/code.txt", "unit f 3\nunit g 12 \nunit h 14\n")
        self.assertEqual(self.check("meter")["report"]["debts"], [])


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class SarifTests(ReportCase):
    FILES = {**FIXTURE_FILES, "src/code.txt": "alpha\nbeta TODO old\ngamma\n"}

    def test_a_new_result_is_a_regression_and_a_moved_one_is_not(self):
        self.commit(policy([TODOS]), files=self.FILES)
        self.start()
        self.write("src/code.txt", "new line\nalpha\nbeta TODO old\ngamma\n")
        moved = self.check("todos")["report"]
        self.assertFalse(moved["regression"], moved)
        self.assertEqual(moved["delta"]["unchanged"], 1)
        self.write("src/code.txt", "alpha\nbeta TODO old\ngamma TODO fresh\n")
        fresh = self.check("todos")["report"]
        self.assertTrue(fresh["regression"], fresh)
        self.assertEqual(fresh["delta"]["new"]["count"], 1)

    def test_a_result_on_a_changed_line_is_debt_and_a_fixed_one_is_improvement(self):
        self.commit(policy([TODOS]), files=self.FILES)
        self.start()
        self.write("src/code.txt", "alpha\nbeta TODO old now edited\ngamma\n")
        # The TODO's message is unchanged ("old"), so it is the same finding,
        # and its line was touched.
        report = self.check("todos")["report"]
        self.assertFalse(report["regression"], report)
        self.assertEqual(len(report["debts"]), 1, report)
        self.write("src/code.txt", "alpha\nbeta fixed\ngamma\n")
        fixed = self.check("todos")["report"]
        self.assertEqual(fixed["debts"], [])
        self.assertEqual(fixed["improved"]["results_fixed"], 1)


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class JunitTests(ReportCase):
    def test_a_weakened_check_is_a_regression_without_knowing_the_language(self):
        self.commit(policy([CASES]))
        self.start()
        self.write("cases.txt", "alpha pass\nbeta pass\n")
        gone = self.check("cases")["report"]
        self.assertTrue(gone["regression"], gone)
        self.assertEqual(gone["delta"]["disappeared"]["items"], ["suite::gamma"])
        self.write("cases.txt", "alpha pass\nbeta skip\ngamma pass\n")
        skipped = self.check("cases")["report"]
        self.assertTrue(skipped["regression"], skipped)
        self.assertEqual(skipped["regressions"]["items"][0]["reason"], "case_worsened")

    def test_added_cases_are_improvement_and_a_new_skipped_one_is_debt(self):
        self.commit(policy([CASES]))
        self.start()
        self.write("cases.txt", "alpha pass\nbeta pass\ngamma pass\ndelta pass\n")
        added = self.check("cases")["report"]
        self.assertFalse(added["regression"], added)
        self.assertEqual(added["improved"]["cases_added"], 1)
        self.write("cases.txt", "alpha pass\nbeta pass\ngamma pass\ndelta skip\n")
        skipped = self.check("cases")["report"]
        self.assertFalse(skipped["regression"], skipped)
        self.assertEqual([debt["unit"] for debt in skipped["debts"]], ["suite::delta"])


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class QualificationTests(ReportCase):
    def test_a_fault_the_instrument_catches_qualifies_it_and_leaves_the_working_copy(self):
        self.commit(policy([METER]))
        self.start()
        self.criterion("C1", "meter", "no_regression")
        self.write("src/code.txt", "unit f 3\nunit g 11\nunit h 14\n")
        report = self.check("meter")["report"]
        self.assertEqual(report["qualification"]["status"], "missing")
        self.assertIn("--fault PATCH", report["qualification"]["fix"])
        self.assertEqual(self.states()["C1"], "report_unqualified")
        before = self.fixture.git("status", "--porcelain")
        faulted = self.fault("meter", "src/code.txt", "unit f 30\nunit g 11\nunit h 14\n")
        self.assertEqual(faulted.returncode, 0, faulted.stderr)
        qualified = json.loads(faulted.stdout)["qualification"]
        self.assertEqual(qualified["status"], "qualified", qualified)
        self.assertEqual(qualified["detected_by"], "regressed")
        self.assertEqual(self.read("src/code.txt"), "unit f 3\nunit g 11\nunit h 14\n")
        self.assertEqual(self.fixture.git("status", "--porcelain"), before)
        self.assertEqual(self.states()["C1"], "met")
        self.assertEqual(self.check("meter")["report"]["qualification"]["status"], "current")

    def test_a_fault_the_instrument_misses_qualifies_nothing(self):
        self.commit(policy([METER]))
        self.start()
        self.criterion("C1", "meter", "no_regression")
        self.write("src/code.txt", "unit f 3\nunit g 11\nunit h 14\n")
        self.check("meter")
        # A fault in a file the instrument never reads.
        self.write("notes.txt", "one\n")
        (self.folder / "miss.patch").write_text(
            patch("notes.txt", "one\n", "two\n"), encoding="utf-8")
        self.write("notes.txt", "one\n")
        missed = self.cli("check", "--store", self.fixture.store, "meter", "--fault",
                          str(self.folder / "miss.patch"), check=False)
        self.assertNotEqual(missed.returncode, 0)
        result = json.loads(missed.stdout)["qualification"]
        self.assertEqual(result["status"], "refused", result)
        self.assertEqual(result["reason"], "the instrument did not detect the seeded fault")
        self.assertEqual(self.states()["C1"], "report_unqualified")

    def test_a_changed_instrument_makes_its_qualification_stale(self):
        self.commit(policy([METER]))
        self.start()
        self.criterion("C1", "meter", "no_regression")
        self.write("src/code.txt", "unit f 3\nunit g 11\nunit h 14\n")
        self.check("meter")
        self.fault("meter", "src/code.txt", "unit f 30\nunit g 11\nunit h 14\n")
        self.assertEqual(self.states()["C1"], "met")
        # The instrument's declared input changes: the proof no longer holds.
        self.write("meter.sh", METRICS + "# a quieter meter\n")
        stale = self.check("meter")["report"]["qualification"]
        self.assertEqual(stale["status"], "verifier_changed", stale)
        self.assertIn("--fault PATCH", stale["fix"])
        # The numbers of a changed instrument are not the base's either
        # (ADR 0102): the comparison is refused before the qualification.
        self.assertEqual(self.states()["C1"], "report_incomparable")

    def test_a_changed_command_never_reuses_an_old_qualification(self):
        self.commit(policy([METER]), files={**FIXTURE_FILES, "meter2.sh": METRICS})
        self.start()
        self.write("src/code.txt", "unit f 3\nunit g 11\nunit h 14\n")
        self.check("meter")
        self.fault("meter", "src/code.txt", "unit f 30\nunit g 11\nunit h 14\n")
        renamed = policy([("meter", "meter2.sh", '{ format = "metrics", inputs = ["meter.sh"] }')])
        commit = self.fixture.git(
            "commit-tree", self.fixture.tree({".haydn.toml": renamed}), "-p", "HEAD", "-m", "cmd")
        self.fixture.git("update-ref", POLICY2, commit)
        self.fixture.apply((
            "revise-policy", "--store", self.fixture.store, "--run", self.status()["run_id"],
            "--revision", self.status()["revision"], "--request-id", str(uuid.uuid4()),
            "--policy-ref", POLICY2, "--reason", "run the meter from its new name",
        ), env=self.env)
        report = self.check("meter")["report"]
        self.assertEqual(report["qualification"]["status"], "verifier_changed", report)

    def test_a_required_report_verifier_holds_delivery_until_qualified(self):
        self.configure("automatic")
        self.commit(policy([METER], required=["meter"]))
        self.start()
        self.write("src/code.txt", "unit f 3\nunit g 11\nunit h 14\n")
        held = self.check("meter")
        self.assertNotEqual(held["stop"]["reason"], "delivered", held)
        self.assertEqual(held["report"]["qualification"]["status"], "missing", held)
        # Qualifying the instrument lets the run deliver on the spot.
        qualified = json.loads(
            self.fault("meter", "src/code.txt", "unit f 30\nunit g 11\nunit h 14\n").stdout)
        self.assertEqual(qualified["qualification"]["status"], "qualified", qualified)
        self.assertEqual(qualified["stop"]["reason"], "delivered", qualified)


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class RatchetAndReportTests(ReportCase):
    def test_a_later_run_may_not_deliver_worse_than_the_last_delivery(self):
        self.configure("automatic")
        self.commit(policy([METER], required=["meter"]))
        self.start()
        self.write("src/code.txt", "unit f 3\nunit g 9\nunit h 9\n")
        self.fault("meter", "src/code.txt", "unit f 30\nunit g 9\nunit h 9\n")
        delivered = self.check("meter")
        self.assertEqual(delivered["stop"]["reason"], "delivered", delivered)
        # Another run on the same repository starts again from the base,
        # where the worst unit is 14, and leaves one at 10: worse than 9.
        self.write("src/code.txt", "unit f 3\nunit g 10\nunit h 10\n")
        self.fixture.git("switch", "-q", "-c", "task/second")
        self.start()
        again = self.check("meter")
        self.assertNotEqual(again["stop"]["reason"], "delivered", again)
        # The handoff says why: the totals are worse than at the last delivery.
        handoff = self.json(*again["next_action"]["commands"][0]["argv"][1:])
        blockers = handoff["delivery"]["evidence"]["blockers"]
        self.assertEqual(
            [(item["requirement"], item["reason"]) for item in blockers],
            [("ratchet:meter", "report_ratchet_worse")], blockers)
        self.assertIn("worst cyclomatic: 9 -> 10", blockers[0]["hint"])

    def test_the_report_opens_with_what_got_better_then_what_was_waived(self):
        self.commit(policy([METER]))
        self.start()
        self.write("src/code.txt", "unit f 3\nunit g 11\nunit h 14\n")
        self.check("meter")
        text = self.cli("report", "--store", self.fixture.store).stdout
        self.assertIn("## Improved", text)
        self.assertLess(text.index("## Improved"), text.index("## Verification"))
        self.assertIn("worst touched cyclomatic: 12 → 11", text)


if __name__ == "__main__":
    unittest.main()
