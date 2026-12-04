"""Honest checks (ADR 0092): a receipt says what was proven, never more.
Every rule is stated over a case-level result, so these suites drive it with
small scripts that print the same cases in Haydn's metrics format, in JUnit
and in LCOV; none knows a language or a test framework.

The cases that run a verifier need a container runner (HAYDN_TEST_RUNNER, as
for the other suites) and skip without one.
"""

import json
import subprocess
import time
import unittest

from report_gates import RUNNER, ReportCase, patch
from work_kinds import FILES, KindCase

# The same cases.txt ("name outcome" per line) as JUnit and as metrics. A word
# after the script is a case to run alone, so `select = ["{case}"]` narrows it.
JUNIT = r"""set -u
awk -v wanted="$*" 'BEGIN { print "<testsuites><testsuite name=\"cases\">" }
wanted != "" && index(" " wanted " ", " " $1 " ") == 0 { next }
{ body = ""; if ($2 == "fail") body = "<failure message=\"no\"/>"; if ($2 == "skip") body = "<skipped/>";
  printf "<testcase classname=\"suite\" name=\"%s\">%s</testcase>\n", $1, body }
END { print "</testsuite></testsuites>" }' cases.txt
if grep -q ' fail' cases.txt; then exit 1; fi
"""
METRICS = r"""set -u
awk 'BEGIN { printf "{\"schema_version\":1,\"provider\":{\"name\":\"lines\",\"version\":\"1\",\"method\":\"per-line\",\"configuration\":\"default\"},\"cases\":[" }
{ if (n++) printf ","; printf "{\"name\":\"suite::%s\",\"outcome\":\"%s\"}", $1, $2 }
END { print "]}" }' cases.txt
if grep -q ' fail' cases.txt; then exit 1; fi
"""
# Fails on its own the first time and passes whenever it is handed a case.
FLAKY = r"""set -u
if [ $# -gt 0 ]; then
  echo '<testsuites><testsuite name="s"><testcase classname="c" name="wobbly"/></testsuite></testsuites>'
  exit 0
fi
echo '<testsuites><testsuite name="s"><testcase classname="c" name="wobbly"><failure message="no"/></testcase><testcase classname="c" name="steady"/></testsuite></testsuites>'
exit 1
"""
# One case, `new`, that is real or vacuous; `old` always passes.
REAL = r"""set -u
new=""
if [ -f new.txt ]; then
  if grep -q done impl.txt; then new='<testcase classname="c" name="new"/>'; else new='<testcase classname="c" name="new"><failure message="no"/></testcase>'; fi
fi
echo "<testsuites><testsuite name=\"s\"><testcase classname=\"c\" name=\"old\"/>$new</testsuite></testsuites>"
"""
VACUOUS = r"""set -u
new=""
if [ -f new.txt ]; then new='<testcase classname="c" name="new"/>'; fi
echo "<testsuites><testsuite name=\"s\"><testcase classname=\"c\" name=\"old\"/>$new</testsuite></testsuites>"
"""
# The report is printed only when app.sh runs: a mutant that breaks it prints
# no case at all.
GUARDED = r"""set -u
sh app.sh || exit 1
echo '<testsuites><testsuite name="s"><testcase classname="c" name="a"/></testsuite></testsuites>'
"""
# A tool that reads cases.txt, and one that never looks at it.
HONEST = r"""set -u
n=$(wc -l < cases.txt | tr -d ' ')
echo "<testsuites><testsuite name=\"s\">"
i=0
while [ "$i" -lt "$n" ]; do echo "<testcase classname=\"c\" name=\"c$i\"/>"; i=$((i+1)); done
echo "</testsuite></testsuites>"
[ "$n" -gt 0 ]
"""
DEAF = r"""echo '<testsuites><testsuite name="s"><testcase classname="c" name="a"/></testsuite></testsuites>'
"""
COVERAGE = r"""set -u
printf 'TN:\nSF:code.txt\nDA:1,1\nDA:2,0\nDA:3,0\nDA:4,0\nDA:5,0\nDA:6,0\nend_of_record\n'
"""

SCRIPTS = {
    "junit.sh": JUNIT, "metrics.sh": METRICS, "flaky.sh": FLAKY, "real.sh": REAL,
    "vacuous.sh": VACUOUS, "guarded.sh": GUARDED, "honest.sh": HONEST, "deaf.sh": DEAF,
    "cover.sh": COVERAGE,
    "cases.txt": "alpha pass\nbeta pass\ngamma pass\n",
    "impl.txt": "todo\n", "app.sh": "x=1\n", "code.txt": "one\n",
}


def declare(name, argv, report=None, extra=""):
    text = (f'[[verifications]]\nid = "{name}"\nstage = "verify"\n'
            f"argv = {json.dumps(argv)}\ncriterion = \"CONTRIBUTING.md\"\n")
    if report:
        text += f"report = {report}\n"
    return text + extra


def sh(name, script, report=None, extra=""):
    return declare(name, ["/bin/sh", script], report, extra)


def toml(*verifiers, extra="", required=()):
    from report_gates import TARGET
    return (
        "schema_version = 1\n"
        f'[delivery]\ntarget_ref = "{TARGET}"\n'
        f"required_verifiers = {json.dumps(list(required))}\nindependent_review = false\n"
        f"{extra}" + "".join(verifiers)
    )


JUNIT_SELECT = '{ format = "junit", select = ["{case}"] }'


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class HonestCase(KindCase):
    def open(self, *verifiers, kind=None, extra="", required=(), files=None, **rest):
        self.configure(rest.pop("delivery", "manual"))
        text = toml(*verifiers, extra=extra, required=required)
        self.base = self.commit(text, files={**FILES, **SCRIPTS, **(files or {})})
        argv = ["start", "--store", self.fixture.store]
        if kind:
            argv += ["--kind", kind]
        return self.json(*argv)["run_id"]

    def reasons(self, run, checked):
        return [reason for _, reason in self.blockers(run, checked)]


class EvidenceTests(HonestCase):
    def test_metrics_and_junit_give_identical_verdicts(self):
        self.open(
            sh("junit", "junit.sh", '{ format = "junit" }'),
            sh("metrics", "metrics.sh", '{ format = "metrics" }'),
        )
        self.criterion("J", "junit", "no_regression")
        self.criterion("M", "metrics", "no_regression")
        self.write("cases.txt", "alpha pass\nbeta fail\ngamma pass\n")
        verdicts = {}
        for name in ("junit", "metrics"):
            report = self.attempt(name)["report"]
            verdicts[name] = (
                report["regression"], report["gate_met"], report["status"],
                json.dumps(report["regressions"], sort_keys=True), report["debts"],
            )
        self.assertTrue(verdicts["junit"][0], verdicts)
        self.assertEqual(verdicts["junit"], verdicts["metrics"])

    def test_zero_cases_is_no_evidence_not_a_pass(self):
        run = self.open(sh("junit", "junit.sh", '{ format = "junit" }'))
        self.criterion("J", "junit", None)
        self.write("cases.txt", "")
        checked = self.attempt("junit")
        self.assertIn("no_evidence", self.reasons(run, checked), checked)
        self.assertNotEqual(self.states()["J"], "met")

    def test_fewer_cases_than_the_base_is_no_evidence(self):
        run = self.open(sh("junit", "junit.sh", '{ format = "junit" }'))
        self.criterion("J", "junit", None)
        self.write("cases.txt", "alpha pass\n")
        self.assertIn("no_evidence", self.reasons(run, self.attempt("junit")))

    def test_a_verifier_without_a_case_report_is_labelled_not_blocked(self):
        run = self.open(sh("plain", "deaf.sh"))
        self.criterion("P", "plain", None)
        checked = self.attempt("plain")
        self.assertIn("case count unknown", json.dumps(checked))
        self.assertNotIn("no_evidence", self.reasons(run, checked))


class FlakyTests(HonestCase):
    def test_a_case_that_passes_on_the_rerun_is_flaky_and_not_green(self):
        run = self.open(sh("flaky", "flaky.sh", JUNIT_SELECT))
        self.criterion("F", "flaky", None)
        checked = self.attempt("flaky")
        honest = json.dumps(checked)
        self.assertIn("flaky", honest.lower(), checked)
        self.assertIn("wobbly", honest)
        self.assertIn("flaky_case", self.reasons(run, checked))
        self.assertNotEqual(self.states()["F"], "met")
        again = self.attempt("flaky")
        self.assertIn("flaky_case", self.reasons(run, again))

    def test_a_case_that_fails_twice_is_red(self):
        self.open(sh("junit", "junit.sh", JUNIT_SELECT))
        self.criterion("J", "junit", None)
        self.write("cases.txt", "alpha pass\nbeta fail\ngamma pass\n")
        checked = self.attempt("junit")
        self.assertEqual(checked["honest"]["rerun"]["standing"], "red", checked)
        self.assertNotEqual(self.states()["J"], "met")

    def test_quarantine_is_the_operators_alone(self):
        self.open(sh("flaky", "flaky.sh", JUNIT_SELECT))
        arguments = ("quarantine", "--store", self.fixture.store, "--verifier", "flaky",
                     "--case", "wobbly", "--reason", "tracked elsewhere")
        piped = self.cli(*arguments, check=False)
        self.assertNotEqual(piped.returncode, 0)
        done = self.fixture.confirm(arguments, "quarantine", env=self.env)
        self.assertEqual(done["disposition"], "report_recorded", done)


class CauseTests(HonestCase):
    def test_a_missing_binary_is_environment_not_failed(self):
        run = self.open(declare("tool", ["/opt/haydn-no-such-tool", "--run"]))
        self.criterion("T", "tool", None)
        checked = self.attempt("tool")
        text = json.dumps(checked)
        self.assertIn("environment", text, checked)
        self.assertIn("launch", text, checked)
        self.assertIn("environment_cause", self.reasons(run, checked))

    def test_a_silent_sleeping_verifier_is_killed_as_hung(self):
        # Resources come from the environment the run declares.
        self.configure("manual")
        image = dict(zip(*[iter(json.loads(RUNNER))] * 2))["--runner-image"]
        client = json.loads(RUNNER)[json.loads(RUNNER).index("--container-client") + 1]
        subprocess.check_call([client, "tag", image, "haydn-test-base:local"])
        files = {
            ".haydn/Dockerfile": "FROM haydn-test-base:local\n",
            ".haydn/environment.toml": "files = []\n[resources]\nhang_seconds = 10\ntimeout_seconds = 300\n",
            "quiet.sh": "sleep 120\n",
        }
        self.open(sh("quiet", "quiet.sh"), files=files)
        self.criterion("Q", "quiet", None)
        started = time.monotonic()
        checked = self.attempt("quiet")
        self.assertLess(time.monotonic() - started, 100)
        self.assertEqual(checked["attempt"]["outcome"], "hung", checked)


class VacuousTests(HonestCase):
    def fault_impl(self, verifier):
        text = patch("impl.txt", self.read("impl.txt"), "nothing\n")
        (self.folder / "null.patch").write_text(text, encoding="utf-8")
        done = self.cli("check", "--store", self.fixture.store, verifier,
                        "--fault", str(self.folder / "null.patch"), check=False)
        return json.loads(done.stdout)

    def prepare(self, kind, script, **rest):
        run = self.open(sh("unit", script, '{ format = "junit" }'), kind=kind,
                        files={"cases.txt": "alpha pass\n"}, **rest)
        self.criterion("U", "unit", None)
        self.on_base("unit")
        self.write("impl.txt", "done\n")
        self.write("new.txt", "a new case\n")
        return run

    def test_a_vacuous_new_test_blocks_a_feature_run(self):
        run = self.prepare("feature", "vacuous.sh")
        checked = self.attempt("unit")
        self.assertIn("new_test_unproven", self.reasons(run, checked))
        self.fault_impl("unit")
        checked = self.attempt("unit")
        self.assertIn("vacuous_new_test", self.reasons(run, checked))

    def test_a_new_test_that_fails_under_the_fault_does_not_block(self):
        run = self.prepare("feature", "real.sh")
        self.attempt("unit")
        self.fault_impl("unit")
        reasons = self.reasons(run, self.attempt("unit"))
        self.assertNotIn("vacuous_new_test", reasons)
        self.assertNotIn("new_test_unproven", reasons)

    def test_a_refactor_run_is_not_asked_for_a_fault(self):
        run = self.prepare("refactor", "vacuous.sh")
        reasons = self.reasons(run, self.attempt("unit"))
        self.assertNotIn("vacuous_new_test", reasons)
        self.assertNotIn("new_test_unproven", reasons)


class MutantTests(HonestCase):
    def test_a_non_compiling_mutant_is_not_counted_as_killed(self):
        self.open(sh("unit", "guarded.sh", '{ format = "junit" }'))
        self.write("app.sh", "x=1\nready=true\n$ready\n")
        report = json.loads(self.cli(
            "mutants", "--store", self.fixture.store, "--path", "app.sh", "unit").stdout)
        statuses = {m["status"] for m in report["mutants"]} if "mutants" in report else set()
        flat = json.dumps(report)
        self.assertIn("non_compiling", flat, report)
        self.assertNotIn("killed", statuses, report)
        self.assertEqual(report["tally"]["killed"], 0, report)
        self.assertGreaterEqual(report["tally"]["non_compiling"], 1, report)


class CoverageTests(HonestCase):
    def test_lcov_under_80_blocks_and_only_the_operator_waives_it(self):
        self.open(sh("cover", "cover.sh", '{ format = "lcov" }'))
        self.criterion("C", "cover", "boy_scout")
        self.write("code.txt", "one\ntwo\nthree\nfour\nfive\nsix\n")
        report = self.attempt("cover")["report"]
        self.assertEqual([debt["id"] for debt in report["debts"]], ["lcov:patch"], report)
        self.assertEqual(self.states()["C"], "report_debt")
        piped = self.cli(
            "criterion", "waive", "--store", self.fixture.store, "--verifier", "cover",
            "--debt", "lcov:patch", "--reason", "generated", check=False)
        self.assertNotEqual(piped.returncode, 0)
        self.assertEqual(self.states()["C"], "report_debt")
        self.fixture.confirm((
            "criterion", "waive", "--store", self.fixture.store, "--verifier", "cover",
            "--debt", "lcov:patch", "--reason", "the added lines are generated",
        ), "waive", env=self.env)
        self.assertNotEqual(self.states()["C"], "report_debt")


class QualificationTests(HonestCase):
    def tool_error(self, script):
        self.open(sh("unit", script, '{ format = "junit", inputs = ["cases.txt"] }'))
        done = self.cli("check", "--store", self.fixture.store, "unit", "--tool-error",
                        check=False)
        self.assertTrue(done.stdout, done.stderr)
        return json.loads(done.stdout)

    def test_tool_error_must_fail(self):
        # An instrument that reads its inputs fails when they are emptied.
        qualified = self.tool_error("honest.sh")["qualification"]
        self.assertEqual(qualified["status"], "qualified", qualified)
        self.assertEqual([c["case"] for c in qualified["cases"]], ["tool_error"])

    def test_an_instrument_that_passes_with_nothing_to_read_is_refused(self):
        qualification = self.tool_error("deaf.sh")["qualification"]
        self.assertEqual(qualification["status"], "refused", qualification)

    def test_control_and_threshold_cases_are_listed_on_the_receipt(self):
        self.open(sh("unit", "junit.sh", '{ format = "junit" }'))
        fault = self.fixture.repo.parent / "fault.patch"
        fault.write_text(patch("cases.txt", self.read("cases.txt"),
                               "alpha fail\nbeta pass\ngamma pass\n"), encoding="utf-8")
        done = self.cli("check", "--store", self.fixture.store, "unit", "--fault", str(fault),
                        "--control", "clean", check=False)
        qualified = json.loads(done.stdout)["qualification"]
        self.assertEqual(sorted(c["case"] for c in qualified["cases"]), ["control", "fault"])
        self.assertEqual(sorted(qualified["cases_ran"] and
                                [c["case"] if isinstance(c, dict) else c
                                 for c in qualified["cases_ran"]]), ["control", "fault"])


class NarrowingTests(HonestCase):
    def test_a_narrowed_receipt_does_not_satisfy_a_criterion(self):
        run = self.open(sh("junit", "junit.sh", JUNIT_SELECT),
                        files={"cases.txt": "alpha pass\nbeta fail\ngamma pass\n"})
        self.criterion("J", "junit", None)
        self.on_base("junit")
        self.write("cases.txt", "alpha pass\nbeta pass\ngamma pass\n")
        narrowed = self.attempt("junit", "--select", "alpha")
        self.assertIn("alpha", json.dumps(narrowed.get("attempt", {}).get("selection", narrowed)))
        self.assertNotEqual(self.states()["J"], "met")
        self.assertIn("criterion_narrowed", self.reasons(run, narrowed))
        self.attempt("junit")
        self.assertEqual(self.states()["J"], "met")


if __name__ == "__main__":
    unittest.main()
