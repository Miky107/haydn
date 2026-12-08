"""Past fixes as seeded faults: which fixes the current tests catch.

`check VERIFIER --fault-from FIX --revert` brings a fixed mistake back and
asks whether the check notices. `--only PATHSPEC` keeps the tests the fix added
in place (git's own pathspec syntax; Haydn names no directory or language),
a fault counts as detected only when a case that passed on the candidate
failed (a faulted tree that does not build shows nothing), a fix that cannot
be checked is recorded as such, and `report` lists them all.

The cases that run a verifier need a container runner (HAYDN_TEST_RUNNER, as
for the other suites) and skip without one.
"""

import json
import unittest

from report_gates import RUNNER, policy
from research_prevent import Case

# One JUnit case per tests/NAME.case, which passes when code.txt holds the word
# the file names. A BROKEN code.txt does not "build": no case is printed.
CASES = r"""set -u
if grep -q BROKEN code.txt; then echo '<testsuites><testsuite name="s"/></testsuites>'; exit 1; fi
fail=0
echo '<testsuites><testsuite name="s">'
for f in tests/*.case; do
  [ -f "$f" ] || continue
  name=$(basename "$f" .case); want=$(cat "$f")
  if grep -q "$want" code.txt; then echo "<testcase classname=\"c\" name=\"$name\"/>"
  else echo "<testcase classname=\"c\" name=\"$name\"><failure message=\"no\"/></testcase>"; fail=1; fi
done
echo '</testsuite></testsuites>'
exit $fail
"""
SUITE = ("suite", "run.sh", '{ format = "junit" }')
PLAIN = ("plain", "plain.sh", None)
FILES = {
    "run.sh": CASES,
    "plain.sh": "set -eu\ngrep -q line code.txt\n",
    "code.txt": "line\n",
    "tests/keep.case": "line\n",
}
EXCLUDE_TESTS = ":(exclude)tests/"


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class PastFixesCase(Case):
    def history(self):
        """A fix that adds a case and changes code; a later commit leaves the candidate there."""
        self.base = self.commit(policy([SUITE, PLAIN]), files=FILES, branch="task/pf")
        self.run_id = self.json("start", "--store", self.fixture.store)["run_id"]
        self.fix = self.commit_on(
            {"code.txt": "line\nfixed\n", "tests/new.case": "fixed\n"}, "fix the thing")
        return self.run_id

    def qualify(self, verifier, *argv):
        done = self.tool("check", "--store", self.fixture.store, verifier, *argv, check=False)
        return (json.loads(done.stdout) if done.stdout.strip() else None), done


class SeededFixTests(PastFixesCase):
    def test_reverting_the_whole_fix_removes_its_test_and_is_not_detected(self):
        self.history()
        checked, _ = self.qualify("suite", "--fault-from", self.fix, "--revert")
        self.assertEqual(checked["qualification"]["status"], "refused", checked)
        self.assertIn("did not detect", checked["qualification"]["reason"])

    def test_only_keeps_the_fixs_test_and_the_case_that_catches_it_is_named(self):
        self.history()
        checked, done = self.qualify(
            "suite", "--fault-from", self.fix, "--revert", "--only", EXCLUDE_TESTS)
        self.assertEqual(checked["qualification"]["status"], "qualified", checked)
        self.assertEqual(checked["qualification"]["detected_by"], "failed")
        self.assertEqual(checked["qualification"]["caught_by_cases"], ["c::new"])
        self.assertEqual(checked["qualification"]["only"], [EXCLUDE_TESTS])

    def test_a_pathspec_that_selects_nothing_is_not_checkable_and_says_so(self):
        self.history()
        checked, done = self.qualify(
            "suite", "--fault-from", self.fix, "--revert", "--only", "no/such/path")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(checked["qualification"]["status"], "unchecked", checked)
        self.assertIn("selected nothing", checked["qualification"]["reason"])

    def test_a_faulted_tree_that_does_not_build_is_not_detected(self):
        self.history()
        broken = self.commit_on({"code.txt": "line\nfixed\nBROKEN\n"}, "break the build")
        self.commit_on({"code.txt": "line\nfixed\n"}, "mend it")
        checked, _ = self.qualify("suite", "--fault-from", broken)
        self.assertEqual(checked["qualification"]["status"], "refused", checked)
        self.assertIn("without a failing case", checked["qualification"]["reason"])
        self.assertIn("may not build", checked["qualification"]["reason"])
        self.assertNotIn("caught_by_cases", checked["qualification"])

    def test_a_failing_case_that_passed_on_the_candidate_detects_the_fault(self):
        self.history()
        mistake = self.commit_on({"code.txt": "nothing\nfixed\n"}, "lose the line")
        self.commit_on({"code.txt": "line\nfixed\n"}, "restore it")
        checked, _ = self.qualify("suite", "--fault-from", mistake)
        self.assertEqual(checked["qualification"]["status"], "qualified", checked)
        self.assertEqual(checked["qualification"]["caught_by_cases"], ["c::keep"])

    def test_a_check_without_case_results_is_labelled_exit_status(self):
        self.history()
        mistake = self.commit_on({"code.txt": "nothing\n"}, "lose the line")
        self.commit_on({"code.txt": "line\nfixed\n"}, "restore it")
        checked, _ = self.qualify("plain", "--fault-from", mistake)
        self.assertEqual(checked["qualification"]["status"], "qualified", checked)
        self.assertEqual(checked["qualification"]["detected_by"], "exit_status")
        self.assertNotIn("caught_by_cases", checked["qualification"])


class UncheckedFixTests(PastFixesCase):
    def test_a_patch_that_does_not_apply_is_recorded_not_checkable(self):
        self.history()
        self.commit_on({"code.txt": "line\nchanged later\n"}, "rewrite the fixed line")
        self.write("code.txt", "line\nchanged later\n")
        checked, done = self.qualify("suite", "--fault-from", self.fix, "--revert")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(checked["qualification"]["status"], "unchecked", checked)
        self.assertEqual(checked["qualification"]["fault_from"], self.fix)
        self.assertIn("does not apply", checked["qualification"]["reason"])
        self.assertNotIn("qualified", {checked["qualification"]["status"]})

    def test_a_merge_commit_is_not_checkable(self):
        self.history()
        git = self.fixture.git
        side = git("commit-tree", git("rev-parse", "HEAD^{tree}"), "-p", "HEAD~1", "-m", "side")
        merge = git("commit-tree", git("rev-parse", "HEAD^{tree}"), "-p", "HEAD", "-p", side, "-m", "merge")
        checked, done = self.qualify("suite", "--fault-from", merge, "--revert")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(checked["qualification"]["status"], "unchecked", checked)
        self.assertIn("merge commit", checked["qualification"]["reason"])


class PastFixesReportTests(PastFixesCase):
    def test_the_report_lists_caught_not_caught_unknown_and_not_checkable_fixes(self):
        self.history()
        self.log("make every past fix show", "--kind", "note", "--tag", "target")
        caught, _ = self.qualify("suite", "--fault-from", self.fix, "--revert", "--only", EXCLUDE_TESTS)
        self.assertEqual(caught["qualification"]["status"], "qualified", caught)
        self.qualify("suite", "--fault-from", self.fix, "--revert")
        self.qualify("suite", "--fault-from", self.fix, "--revert", "--only", "no/such/path")
        report = self.report()
        self.assertIn("## Past fixes", report)
        section = report.split("## Past fixes", 1)[1].split("\n## ", 1)[0]
        self.assertIn("make every past fix show", section)
        self.assertIn("not checkable", section)
        self.assertIn("selected nothing", section)

    def test_each_disposition_is_counted_and_named_by_commit_and_case(self):
        self.history()
        mistake = self.commit_on({"code.txt": "nothing\nfixed\n"}, "lose the line")
        self.commit_on({"code.txt": "line\nfixed\n"}, "restore it")
        self.qualify("suite", "--fault-from", mistake)
        self.qualify("suite", "--fault-from", self.fix, "--revert")
        self.qualify("plain", "--fault-from", mistake)
        self.qualify("suite", "--fault-from", self.fix, "--revert", "--only", "no/such/path")
        section = self.report().split("## Past fixes", 1)[1].split("\n## ", 1)[0]
        self.assertIn(f"`{mistake[:12]}`", section)
        self.assertIn("c::keep", section)
        for word in ("caught", "not caught", "case unknown", "not checkable"):
            self.assertIn(word, section)

    def test_a_run_with_no_past_fix_has_no_section(self):
        self.history()
        self.assertNotIn("Past fixes", self.report())


if __name__ == "__main__":
    unittest.main()
