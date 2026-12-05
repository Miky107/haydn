"""Work kinds (ADR 0072): a run declares what the work is at `start`, and
Haydn derives delivery gates from that kind, read from receipts alone. A run
without a kind keeps the gates every run has.

The cases that run a verifier need a container runner (HAYDN_TEST_RUNNER, as
for the other suites) and skip without one.
"""

import json
import unittest

from report_gates import (
    CASES, FIXTURE_FILES, METER, RUNNER, ReportCase, patch, policy,
)

PROBE = ("probe", "probe.sh", None)
FILES = {
    **FIXTURE_FILES,
    "probe.sh": "set -eu\ngrep -q good flag.txt\n",
    "flag.txt": "bad\n",
    "notes.txt": "one\n",
    "big.txt": "".join(f"line {n}\n" for n in range(1, 31)),
}


def rewrite(count):
    """The first COUNT lines of big.txt, changed."""
    lines = [f"line {n}\n" for n in range(1, 31)]
    return "".join(
        f"changed {n}\n" if n <= count else line for n, line in enumerate(lines, 1))


class KindCase(ReportCase):
    def setUp(self):
        super().setUp()
        self.configure("manual")

    def open(self, verifiers=(PROBE,), kind=None, description=None, review=False,
             extra="", required=(), delivery="manual", files=None, branch="task/reports"):
        self.configure(delivery)
        text = policy(list(verifiers), extra, required)
        if review:
            text = text.replace("independent_review = false", "independent_review = true")
        self.base = self.commit(text, files={**FILES, **(files or {})}, branch=branch)
        argv = ["start", "--store", self.fixture.store]
        if kind:
            argv += ["--kind", kind]
        if description:
            argv.append(description)
        run = self.json(*argv)["run_id"]
        if kind and kind != "oneliner":
            # These kinds research first (ADR 0080): a sourced finding before any edit.
            self.cli("log", "--store", self.fixture.store, "the flag decides the probe",
                     "--kind", "finding", "--source", "flag.txt:1")
        return run

    def attempt(self, verifier, *extra):
        """Run a check; a failing command is a result, not an error."""
        done = self.fixture.cli(
            "check", "--store", self.fixture.store, verifier, *extra,
            check=False, env=self.env)
        self.assertTrue(done.stdout, done.stderr)
        return json.loads(done.stdout)

    def on_base(self, verifier):
        return self.attempt(verifier, "--subject", self.base)

    def blockers(self, run, checked):
        """What the delivery preview of the candidate lists as holding it."""
        subject = checked["attempt"]["subject"]
        handoff = self.json(
            "handoff", "--store", self.fixture.store, "--repo", str(self.fixture.repo),
            "--run", run, "--subject", subject)
        return [
            (item["requirement"], item["reason"])
            for item in handoff["delivery"]["evidence"]["blockers"]
        ]

    def delivered(self, checked):
        return checked["stop"]["reason"] == "delivered"


class DeclarationTests(KindCase):
    """Declaring a kind needs no container."""

    def test_status_and_report_show_the_kind(self):
        self.open(kind="oneliner", description="typo in the error message")
        status = self.status()
        self.assertEqual(status["kind"], "oneliner", status)
        self.assertEqual(status["description"], "typo in the error message")
        report = self.cli("report", "--store", self.fixture.store).stdout
        self.assertIn("Kind: oneliner (typo in the error message)", report)

    def test_a_run_without_a_kind_shows_none(self):
        self.open()
        self.assertNotIn("kind", self.status())

    def test_every_kind_is_accepted_and_others_refused(self):
        for kind in ("bugfix", "feature", "refactor", "perf"):
            self.open(kind=kind, branch=f"task/{kind}")
            self.assertEqual(self.status()["kind"], kind)
        self.commit(policy([PROBE]), files=FILES, branch="task/other")
        refused = self.cli("start", "--store", self.fixture.store, "--kind", "chore", check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("possible values", refused.stderr)

    def test_a_oneliner_says_what_it_changes(self):
        self.commit(policy([PROBE]), files=FILES)
        refused = self.json("start", "--store", self.fixture.store, "--kind", "oneliner")
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("haydn start --kind oneliner", json.dumps(refused))

    def test_a_description_without_a_kind_is_refused(self):
        self.commit(policy([PROBE]), files=FILES)
        refused = self.json("start", "--store", self.fixture.store, "typo in the error's text")
        self.assertEqual(refused["disposition"], "rejected", refused)
        # PROD L3943: the refusal shows the form it accepts, with the agent's own words in it.
        self.assertEqual(
            refused["reason"],
            "a description goes with a kind; run `haydn start --kind oneliner 'typo in the error'\\''s text'`"
            " (kinds: bugfix, feature, refactor, perf, oneliner)",
        )


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class BugfixTests(KindCase):
    def test_a_check_that_failed_on_the_base_and_passes_on_the_candidate_delivers(self):
        run = self.open(kind="bugfix", delivery="automatic")
        self.criterion("B", "probe", None)
        self.assertFalse(self.on_base("probe")["attempt"]["outcome"] == "command_succeeded")
        self.write("flag.txt", "good\n")
        fixed = self.attempt("probe")
        self.assertTrue(self.delivered(fixed), fixed)
        self.assertEqual(self.status()["kind"], "bugfix")

    def test_a_check_never_run_on_the_base_does_not_show_the_defect(self):
        run = self.open(kind="bugfix")
        self.criterion("B", "probe", None)
        self.write("flag.txt", "good\n")
        green = self.attempt("probe")
        self.assertIn(("kind:bugfix", "bugfix_not_red_to_green"), self.blockers(run, green))

    def test_a_failure_on_an_earlier_candidate_is_not_a_failure_on_the_base(self):
        run = self.open(kind="bugfix")
        self.criterion("B", "probe", None)
        self.write("flag.txt", "worse\n")
        self.attempt("probe")
        self.write("flag.txt", "good\n")
        green = self.attempt("probe")
        blockers = self.blockers(run, green)
        # The criterion itself is met, since its check did fail once...
        self.assertNotIn("criterion:B", [item[0] for item in blockers])
        # ...but the bugfix gate asks for the base tree.
        self.assertIn(("kind:bugfix", "bugfix_not_red_to_green"), blockers)

    def test_behavior_that_already_held_is_no_defect(self):
        run = self.open(kind="bugfix", files={"flag.txt": "good\n"})
        self.cli(
            "criterion", "add", "--store", self.fixture.store, "--id", "B",
            "--check", "probe", "--existing", "holds already")
        self.on_base("probe")
        self.write("notes.txt", "two\n")
        green = self.attempt("probe")
        self.assertIn(("kind:bugfix", "bugfix_not_red_to_green"), self.blockers(run, green))


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class FeatureTests(KindCase):
    def test_each_criterion_failed_before_it_passed_and_delivers(self):
        self.open(kind="feature", delivery="automatic")
        self.criterion("F", "probe", None)
        self.on_base("probe")
        self.write("flag.txt", "good\n")
        done = self.attempt("probe")
        self.assertTrue(self.delivered(done), done)

    def test_a_criterion_that_never_failed_holds_the_feature(self):
        run = self.open(kind="feature", files={"flag.txt": "good\n"})
        self.criterion("F", "probe", None)
        green = self.attempt("probe")
        self.assertIn(("kind:feature:F", "feature_not_red_first"), self.blockers(run, green))

    def test_a_feature_needs_its_behavior_recorded(self):
        run = self.open(kind="feature", files={"flag.txt": "good\n"})
        green = self.attempt("probe")
        self.assertIn(("kind:feature", "feature_needs_criteria"), self.blockers(run, green))


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class RefactorTests(KindCase):
    def refactor(self, **kwargs):
        run = self.open((CASES,), kind="refactor", **kwargs)
        self.criterion("R", "cases", None)
        return run

    def qualify(self):
        qualified = self.fault("cases", "cases.txt", "alpha fail\nbeta pass\ngamma pass\n")
        self.assertEqual(qualified.returncode, 0, qualified.stderr)

    def test_the_same_checks_on_both_trees_with_unchanged_outcomes_deliver(self):
        self.refactor(delivery="automatic")
        self.qualify()
        self.write("notes.txt", "reworded\n")
        done = self.attempt("cases")
        self.assertTrue(self.delivered(done), done)

    def test_a_plain_check_must_pass_on_the_base_too(self):
        run = self.open((PROBE,), kind="refactor", files={"flag.txt": "good\n"})
        self.criterion("R", "probe", None)
        self.write("notes.txt", "reworded\n")
        checked = self.attempt("probe")
        self.assertIn(("kind:refactor:probe", "refactor_not_on_both_trees"),
                      self.blockers(run, checked))
        self.on_base("probe")
        again = self.attempt("probe")
        self.assertNotIn(("kind:refactor:probe", "refactor_not_on_both_trees"),
                         self.blockers(run, again))

    def test_a_changed_test_outcome_is_not_a_refactor(self):
        run = self.refactor(files={"cases.txt": "alpha pass\nbeta pass\ngamma fail\n"})
        self.qualify()
        self.write("cases.txt", "alpha pass\nbeta pass\ngamma pass\n")
        checked = self.attempt("cases")
        self.assertIn(("kind:refactor:cases", "refactor_outcomes_changed"),
                      self.blockers(run, checked))

    def test_a_refactor_needs_checks(self):
        run = self.open((PROBE,), kind="refactor", files={"flag.txt": "good\n"})
        self.write("notes.txt", "reworded\n")
        checked = self.attempt("probe")
        self.assertIn(("kind:refactor", "refactor_needs_checks"), self.blockers(run, checked))

    def test_the_boy_scout_gate_holds_a_refactor(self):
        run = self.refactor()
        # No instrument was ever shown to catch a fault.
        self.write("notes.txt", "reworded\n")
        checked = self.attempt("cases")
        self.assertIn(("kind:refactor:cases", "report_unqualified"), self.blockers(run, checked))


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class PerfTests(KindCase):
    def test_a_perf_change_without_a_measurement_is_held(self):
        run = self.open(kind="perf", files={"flag.txt": "good\n"})
        self.write("notes.txt", "faster\n")
        checked = self.attempt("probe")
        self.assertIn(("kind:perf", "perf_not_measured"), self.blockers(run, checked))

    def test_the_same_check_run_alike_on_both_trees_is_a_measurement(self):
        run = self.open(kind="perf", files={"flag.txt": "good\n"})
        for _ in range(2):
            self.on_base("probe")
        self.write("notes.txt", "faster\n")
        once = self.attempt("probe")
        self.assertIn(("kind:perf", "perf_not_measured"), self.blockers(run, once))
        twice = self.attempt("probe")
        self.assertNotIn("kind:perf", [item[0] for item in self.blockers(run, twice)])


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class OnelinerTests(KindCase):
    def test_a_small_change_delivers_without_an_evaluation(self):
        self.open(kind="oneliner", description="typo in the notes", review=True,
                  delivery="automatic", files={"flag.txt": "good\n"})
        self.write("notes.txt", "won\n")
        done = self.attempt("probe")
        self.assertTrue(self.delivered(done), done)

    def test_the_same_change_needs_the_evaluation_without_the_kind(self):
        run = self.open(review=True, files={"flag.txt": "good\n"})
        self.write("notes.txt", "won\n")
        checked = self.attempt("probe")
        self.assertIn(("independent_review", "review_missing"), self.blockers(run, checked))

    def test_more_than_ten_lines_is_refused_with_the_way_out(self):
        run = self.open(kind="oneliner", description="rename a thing", files={"flag.txt": "good\n"})
        self.write("big.txt", rewrite(11))
        checked = self.attempt("probe")
        blockers = self.blockers(run, checked)
        self.assertIn(("kind:oneliner", "oneliner_too_large"), blockers)
        handoff = self.json(
            "handoff", "--store", self.fixture.store, "--repo", str(self.fixture.repo),
            "--run", run, "--subject", checked["attempt"]["subject"])
        hint = next(
            item["hint"] for item in handoff["delivery"]["evidence"]["blockers"]
            if item["reason"] == "oneliner_too_large")
        self.assertIn("11 changed lines", hint)
        self.assertIn("haydn start --kind", hint)

    def test_ten_lines_in_one_file_is_still_a_oneliner(self):
        run = self.open(kind="oneliner", description="rename a thing", files={"flag.txt": "good\n"})
        self.write("big.txt", rewrite(10))
        checked = self.attempt("probe")
        self.assertNotIn("kind:oneliner", [item[0] for item in self.blockers(run, checked)])

    def test_a_second_file_is_refused(self):
        run = self.open(kind="oneliner", description="rename a thing", files={"flag.txt": "good\n"})
        self.write("big.txt", rewrite(1))
        self.write("notes.txt", "two\n")
        checked = self.attempt("probe")
        self.assertIn(("kind:oneliner", "oneliner_too_large"), self.blockers(run, checked))

    def test_the_limit_is_a_policy_value(self):
        run = self.open(
            kind="oneliner", description="rename a thing", files={"flag.txt": "good\n"},
            extra="[work_kinds]\noneliner_max_lines = 20\noneliner_max_files = 2\n")
        self.write("big.txt", rewrite(15))
        self.write("notes.txt", "two\n")
        checked = self.attempt("probe")
        self.assertNotIn("kind:oneliner", [item[0] for item in self.blockers(run, checked)])

    def test_a_run_without_a_kind_may_change_as_much_as_it_likes(self):
        run = self.open(files={"flag.txt": "good\n"})
        self.write("big.txt", rewrite(25))
        self.write("notes.txt", "two\n")
        checked = self.attempt("probe")
        self.assertNotIn("kind:oneliner", [item[0] for item in self.blockers(run, checked)])

    def test_the_boy_scout_gate_still_holds_a_oneliner(self):
        run = self.open(
            (METER,), kind="oneliner", description="tune a unit", required=["meter"])
        self.write("src/code.txt", "unit f 4\nunit g 12\nunit h 14\n")
        checked = self.attempt("meter")
        self.assertIn(("meter", "report_regressed"), self.blockers(run, checked))


if __name__ == "__main__":
    unittest.main()
