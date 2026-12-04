"""Levers (ADR 0075): instruments the agent builds, registered as verifiers.

A lever declares what it is and the repository paths it covers. Its
qualification (`check --fault`) records the digest of those paths, so a
candidate that changes one needs the lever qualified again. A driver's
evidence is judged by an independent reviewer: the criterion is met only
when the receipt passes and the verdict says it matches.

The declaration cases need nothing. The cases that run a verifier need a
container runner (HAYDN_TEST_RUNNER, as for the other suites) and are skipped
without one: StalenessTests, DriverTests and FormalTests.
"""

import json
import os
import unittest
import uuid

from conformance import Fixture, submit_review
from report_gates import RUNNER, ReportCase, patch

# A check lever: it fails when the app file is not "good".
GUARD = 'test "$(cat src/app.txt)" = good\n'

# A driver for a pretend application whose state is src/app.txt. It prints
# what a user would see between the evidence markers and exits 0 even when
# the screen shows an error, which is exactly what a reviewer must catch.
DRIVE = r"""set -eu
state=$(cat src/app.txt)
case "$state" in
  broken) echo "driver: the app did not start" >&2; exit 1 ;;
  silent-error) screen="Error: 500 internal server error" ;;
  *) screen="Status: OK items=3" ;;
esac
echo "HAYDN-EVIDENCE-BEGIN screen.txt"
printf '%s\n' "$screen" | base64
echo "HAYDN-EVIDENCE-END"
"""

# A formal model of a retry state machine: transitions are lines `from to`;
# the property is that the state `dead` is unreachable from `start`.
MODEL = r"""set -eu
awk '
  /^[a-z]+ [a-z]+$/ { next_of[$1] = next_of[$1] " " $2; seen["start"] = 1 }
  END {
    queue[0] = "start"; head = 0; tail = 1; visited["start"] = 1
    while (head < tail) {
      node = queue[head++]
      n = split(next_of[node], targets, " ")
      for (i = 1; i <= n; i++) if (!(targets[i] in visited)) { visited[targets[i]] = 1; queue[tail++] = targets[i] }
    }
    if ("dead" in visited) { print "property violated: dead is reachable from start"; exit 1 }
    print "property holds: dead is unreachable from start"
  }' spec/retry.txt
"""

SPEC = "start trying\ntrying retrying\nretrying trying\ntrying done\n"

FEATURE = (
    '{ reach = "open the home screen", drive = "load / and read the status line", '
    'expect = "The screen reads Status: OK and lists 3 items" }'
)


def policy(verifiers, extra=""):
    text = (
        "schema_version = 1\n"
        '[delivery]\ntarget_ref = "refs/haydn-test/target"\n'
        "required_verifiers = []\nindependent_review = false\n"
        f"{extra}"
    )
    for name, script, lever in verifiers:
        text += (
            f'[[verifications]]\nid = "{name}"\nstage = "verify"\n'
            f'argv = ["/bin/sh", ".haydn/levers/{name}/{script}"]\n'
            f'criterion = "CONTRIBUTING.md"\nlever = {lever}\n'
        )
    return text


GUARDED = ("guard", "check.sh", '{ kind = "check", covers = ["src/**"] }')
DRIVER = (
    "driver", "drive.sh",
    f'{{ kind = "driver", covers = ["src/**"], feature = {FEATURE} }}',
)
MODELLED = ("retry", "model.sh", '{ kind = "formal", covers = ["spec/**"] }')

FILES = {
    ".haydn/levers/guard/check.sh": GUARD,
    ".haydn/levers/driver/drive.sh": DRIVE,
    ".haydn/levers/retry/model.sh": MODEL,
    "src/app.txt": "good\n",
    "spec/retry.txt": SPEC,
    "docs/notes.txt": "notes\n",
}


class LeverCase(ReportCase):
    def commit(self, toml, files=None, branch="task/levers"):
        return super().commit(toml, files=FILES if files is None else files, branch=branch)

    def lever(self, verifier, *extra):
        return self.check(verifier, *extra)

    def qualify(self, verifier, path, new, name="fault.patch"):
        done = self.fault(verifier, path, new, name)
        return json.loads(done.stdout), done.returncode

    def existing(self, identifier, verifier):
        return self.cli(
            "criterion", "add", "--store", self.fixture.store, "--id", identifier,
            "--check", verifier, "--existing", f"{verifier} holds")


class DeclarationTests(LeverCase):
    """No container runner: what the policy accepts."""

    def discover(self, toml):
        tree = self.commit(toml)
        return json.loads(self.cli("discover", "--repo", ".", "--policy-ref", tree).stdout)

    def test_a_lever_declares_its_kind_and_the_paths_it_covers(self):
        found = self.discover(policy([GUARDED, DRIVER, MODELLED]))
        levers = {binding["id"]: binding["lever"] for binding in found["verifications"]}
        self.assertEqual(levers["guard"], {"kind": "check", "covers": ["src/**"]})
        self.assertEqual(levers["retry"]["kind"], "formal")
        self.assertEqual(levers["driver"]["kind"], "driver")
        self.assertEqual(
            levers["driver"]["feature"]["expect"], "The screen reads Status: OK and lists 3 items")

    def test_a_bad_lever_is_refused_with_the_field_to_fix(self):
        cases = {
            "an unknown kind": ('{ kind = "oracle", covers = ["src"] }', None),
            "no covers": ('{ kind = "check", covers = [] }', "covers"),
            "an escaping path": ('{ kind = "check", covers = ["../x"] }', "repository-relative"),
            "a driver without its feature": ('{ kind = "driver", covers = ["src"] }', "feature"),
            "a feature on a check": (
                f'{{ kind = "check", covers = ["src"], feature = {FEATURE} }}', "only a `driver`"),
        }
        for label, (lever, fragment) in cases.items():
            with self.subTest(label):
                self.fixture.git("symbolic-ref", "HEAD", "refs/heads/main")
                found = self.discover(policy([("guard", "check.sh", lever)]))
                self.assertEqual(found["verifications"], [], found)
                self.assertTrue(found["diagnostics"], found)
                if fragment:
                    self.assertIn(fragment, " ".join(found["diagnostics"]))
                self.fixture.git("switch", "-q", "main")
                self.fixture.git("branch", "-q", "-D", "task/levers")
                # Each case is a new project: its policy goes to the home of its own root.
                self.fixture.git("update-ref", "-d", "refs/heads/main")

    def test_lever_files_live_in_the_home_and_never_in_the_repository(self):
        tree = self.commit(policy([GUARDED, DRIVER, MODELLED]))
        repo = self.fixture.repo
        self.assertFalse((repo / ".haydn").exists())
        self.assertFalse((repo / ".haydn.toml").exists())
        self.assertEqual(self.fixture.git("ls-files").count(".haydn"), 0)
        self.assertEqual(self.fixture.git("status", "--porcelain", "--untracked-files=all"), "")
        home = self.fixture.home()
        self.assertEqual((home / "levers/guard/check.sh").read_text(encoding="utf-8"), GUARD)
        self.assertTrue((home / "levers/driver/drive.sh").is_file())
        self.assertTrue((home / "levers/retry/model.sh").is_file())
        # A run sees them where a verifier's command names them.
        listed = self.fixture.git("ls-tree", "-r", "--name-only", self.fixture.pinned(tree)).splitlines()
        for name in ("guard/check.sh", "driver/drive.sh", "retry/model.sh"):
            self.assertIn(f".haydn/levers/{name}", listed)

    def test_a_lever_cannot_carry_a_report_and_a_second_report(self):
        # A lever is an instrument, not a second report protocol: it combines with `report`.
        toml = policy([GUARDED]).replace(
            'lever = {', 'report = { format = "junit" }\nlever = {')
        found = self.discover(toml)
        self.assertEqual(found["verifications"][0]["report"], {"format": "junit"}, found)
        self.assertEqual(found["verifications"][0]["lever"]["kind"], "check")


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class StalenessTests(LeverCase):
    def test_a_lever_that_was_never_qualified_holds_its_criterion(self):
        self.commit(policy([GUARDED]))
        self.start()
        self.existing("C1", "guard")
        checked = self.lever("guard")
        self.assertEqual(checked["lever"]["qualification"]["status"], "missing", checked)
        self.assertIn("--fault", checked["lever"]["qualification"]["fix"])
        self.assertEqual(self.states()["C1"], "lever_unqualified")

    def test_a_qualification_goes_stale_when_a_covered_path_changes(self):
        self.commit(policy([GUARDED]))
        self.start()
        self.existing("C1", "guard")
        self.lever("guard")
        qualified, code = self.qualify("guard", "src/app.txt", "bad\n")
        self.assertEqual(code, 0, qualified)
        self.assertEqual(qualified["qualification"]["status"], "qualified", qualified)
        self.assertEqual(qualified["qualification"]["detected_by"], "failed")
        self.assertEqual(self.states()["C1"], "met")
        # A covered path changes: the qualification was made on other bytes.
        self.write("src/extra.txt", "a new covered file\n")
        stale = self.lever("guard")["lever"]
        self.assertEqual(stale["qualification"]["status"], "coverage_changed", stale)
        self.assertIn("a covered path changed", stale["qualification"]["fix"])
        self.assertIn("haydn check guard --fault PATCH", stale["qualification"]["fix"])
        self.assertEqual(self.states()["C1"], "lever_stale")
        # The refusal names the command, in the status the agent reads.
        holding = json.dumps(self.status())
        self.assertIn("lever_stale", holding)
        # Requalifying on the new bytes meets it again.
        requalified, code = self.qualify("guard", "src/app.txt", "bad\n", name="again.patch")
        self.assertEqual(code, 0, requalified)
        self.assertEqual(self.states()["C1"], "met")

    def test_an_unchanged_covered_path_stays_qualified(self):
        self.commit(policy([GUARDED]))
        self.start()
        self.existing("C1", "guard")
        self.lever("guard")
        self.qualify("guard", "src/app.txt", "bad\n")
        self.assertEqual(self.states()["C1"], "met")
        # A path the lever does not cover changes, and so does nothing else it covers.
        self.write("docs/notes.txt", "notes, edited\n")
        again = self.lever("guard")["lever"]
        self.assertEqual(again["qualification"]["status"], "current", again)
        self.assertEqual(self.states()["C1"], "met")

    def test_changing_the_levers_own_script_makes_it_stale_too(self):
        self.commit(policy([GUARDED]))
        self.start()
        self.existing("C1", "guard")
        self.lever("guard")
        self.qualify("guard", "src/app.txt", "bad\n")
        # The instrument lives in the project's home, not in the repository.
        self.fixture.write_home("levers/guard/check.sh", GUARD + "# the instrument was edited\n")
        stale = self.lever("guard")["lever"]
        self.assertEqual(stale["qualification"]["status"], "coverage_changed", stale)
        self.assertEqual(self.states()["C1"], "lever_stale")

    def test_an_instrument_that_misses_the_seeded_fault_qualifies_nothing(self):
        self.commit(policy([GUARDED]))
        self.start()
        self.existing("C1", "guard")
        self.lever("guard")
        # The patch changes a file the guard never reads.
        text = patch("docs/notes.txt", self.read("docs/notes.txt"), "different\n")
        (self.folder / "miss.patch").write_text(text, encoding="utf-8")
        done = self.cli(
            "check", "--store", self.fixture.store, "guard", "--fault",
            str(self.folder / "miss.patch"), check=False)
        self.assertNotEqual(done.returncode, 0)
        self.assertEqual(json.loads(done.stdout)["qualification"]["status"], "refused")
        self.assertEqual(self.states()["C1"], "lever_unqualified")


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class DriverTests(LeverCase):
    def judge(self, subject, verdict, note="read the evidence file"):
        """Release the packet, have a reviewer return a verdict, attest it."""
        run = self.status()["run_id"]
        args = lambda action: (  # noqa: E731
            "evaluate", action, "--store", self.fixture.store, "--run", run,
            "--request-id", str(uuid.uuid4()))
        released = self.fixture.confirm(
            (*args("prepare"), "--subject", subject), "review", env=self.env)
        self.assertEqual(released["disposition"], "evaluation_claimed", released)
        review = {
            "findings": [], "coverage_gaps": [],
            "verdicts": [{"feature": "driver", "verdict": verdict, "note": note}],
        }
        recorded = submit_review(
            self.fixture, run, released["evaluation_id"], review, attested=True)
        self.assertEqual(recorded["disposition"], "evaluation_recorded", recorded)
        return released

    def driven(self):
        """A run with a driver criterion, the driver run and qualified; returns its tree."""
        self.commit(policy([DRIVER]))
        self.start()
        self.existing("C1", "driver")
        self.write("src/app.txt", "good, edited\n")
        checked = self.lever("driver")
        self.assertEqual(checked["attempt"]["outcome"], "command_succeeded", checked)
        _, code = self.qualify("driver", "src/app.txt", "broken\n")
        self.assertEqual(code, 0)
        return checked["attempt"]["subject"]

    def test_a_driver_criterion_is_met_only_with_a_receipt_and_a_matching_verdict(self):
        subject = self.driven()
        # The receipt passed and the driver is qualified; nobody has judged the evidence.
        section = self.lever("driver")["lever"]["feature"]
        self.assertEqual(section["receipt"], "passed", section)
        self.assertEqual(section["verdict"], "awaiting_review", section)
        self.assertEqual([item["name"] for item in section["evidence"]], ["screen.txt"])
        self.assertTrue(section["evidence"][0]["digest"].startswith("sha256:"))
        self.assertEqual(self.states()["C1"], "lever_verdict_missing")
        released = self.judge(subject, "matches")
        packet = released["assignment"]["packet"]["features"][0]
        self.assertEqual(packet["feature"], "driver")
        self.assertEqual(packet["expect"], "The screen reads Status: OK and lists 3 items")
        self.assertEqual(packet["outcome"], "command_succeeded")
        self.assertEqual(packet["artifacts"][0]["text"].strip(), "Status: OK items=3")
        self.assertEqual(self.states()["C1"], "met")

    def test_a_clean_exit_over_an_error_screen_is_unmet_and_the_report_shows_both(self):
        self.driven()
        self.write("src/app.txt", "silent-error\n")
        checked = self.lever("driver")
        self.assertEqual(checked["attempt"]["outcome"], "command_succeeded", checked)
        self.qualify("driver", "src/app.txt", "broken\n", name="again.patch")
        subject = checked["attempt"]["subject"]
        self.judge(subject, "does_not_match", "the screen reads Error: 500")
        # The receipt is green, the evidence says otherwise: the criterion is unmet.
        self.assertEqual(self.states()["C1"], "lever_verdict_mismatch")
        report = self.cli("report", "--store", self.fixture.store).stdout
        self.assertIn("receipt passed, verdict does_not_match", report)
        self.assertIn("disagreement", report)
        self.assertIn("does not show the expected end state", report)

    def test_a_reviewer_who_cannot_tell_does_not_meet_it_either(self):
        subject = self.driven()
        self.judge(subject, "cannot_tell", "the screenshot is blank")
        self.assertEqual(self.states()["C1"], "lever_verdict_unclear")

    def test_a_verdict_binds_to_the_evidence_it_judged(self):
        subject = self.driven()
        self.judge(subject, "matches")
        self.assertEqual(self.states()["C1"], "met")
        # Different evidence on a new candidate needs a new verdict.
        self.write("src/app.txt", "good, edited again\n")
        self.lever("driver")
        self.qualify("driver", "src/app.txt", "broken\n", name="again.patch")
        self.assertEqual(self.states()["C1"], "lever_verdict_missing")

    def test_a_failing_driver_is_unverified_whatever_the_reviewer_says(self):
        self.commit(policy([DRIVER]))
        self.start()
        self.existing("C1", "driver")
        self.write("src/app.txt", "broken\n")
        failed = self.lever("driver")
        self.assertEqual(failed["attempt"]["outcome"], "command_failed", failed)
        self.assertEqual(self.states()["C1"], "criterion_unverified")

    def test_a_review_names_only_features_the_packet_holds(self):
        subject = self.driven()
        run = self.status()["run_id"]
        released = self.fixture.confirm((
            "evaluate", "prepare", "--store", self.fixture.store, "--run", run,
            "--request-id", str(uuid.uuid4()), "--subject", subject), "review", env=self.env)
        review = {"findings": [], "coverage_gaps": [], "verdicts": [
            {"feature": "ghost", "verdict": "matches", "note": "invented"}]}
        submission = {
            "schema_version": 1, "assignment_id": released["evaluation_id"], "review": review}
        done = self.cli(
            "evaluate", "record", "--store", self.fixture.store, "--run", run,
            "--request-id", str(uuid.uuid4()), check=False)
        self.assertNotEqual(done.returncode, 0)  # no payload
        done = self.fixture.cli(
            "evaluate", "record", "--store", self.fixture.store, "--run", run,
            "--request-id", str(uuid.uuid4()), payload=json.dumps(submission),
            check=False, env=self.env)
        self.assertNotEqual(done.returncode, 0, done.stdout)
        self.assertIn("not a feature in the review packet", done.stderr)


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class FormalTests(LeverCase):
    def test_a_formal_lever_is_registered_and_qualified_by_a_fault_that_breaks_its_property(self):
        tree = self.commit(policy([MODELLED]))
        found = json.loads(self.cli("discover", "--repo", ".", "--policy-ref", tree).stdout)
        self.assertEqual(found["verifications"][0]["lever"]["kind"], "formal", found)
        self.start()
        self.existing("C1", "retry")
        held = self.lever("retry")
        self.assertEqual(held["attempt"]["outcome"], "command_succeeded", held)
        self.assertIn("property holds", held["attempt"]["stdout_tail"])
        self.assertEqual(self.states()["C1"], "lever_unqualified")
        # The fault adds a transition into `dead`: the model must say so.
        qualified, code = self.qualify("retry", "spec/retry.txt", SPEC + "retrying dead\n")
        self.assertEqual(code, 0, qualified)
        self.assertEqual(qualified["qualification"]["detected_by"], "failed")
        self.assertEqual(self.states()["C1"], "met")
        # A change to the specification is a change to what the model covers.
        self.write("spec/retry.txt", SPEC + "done done\n")
        self.assertEqual(self.lever("retry")["lever"]["qualification"]["status"], "coverage_changed")
        self.assertEqual(self.states()["C1"], "lever_stale")


if __name__ == "__main__":
    unittest.main()
