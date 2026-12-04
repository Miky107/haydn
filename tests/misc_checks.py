"""Small checks at the edges of delivery (ADR 0102), on scripted repositories.

A left debug tag refuses delivery; a failing input shrinks to its failing
line; a "verified" claim without a receipt moves to unverified; measurements
under different keys are not comparable; a full tie goes to the arm with
fewer added lines; a verifier's tier comes from its receipts unless pinned.

The reduction needs a container runner (HAYDN_TEST_RUNNER, as for the other
suites) and is skipped without one. The rest runs verifiers as host processes.
"""

import json
import os
from pathlib import Path
import tempfile
import time
import unittest

from arena import ArenaBase, LOW, NO_CONTAINERS, TARGET
from conformance import Fixture, opening, request, schema_errors
import experiments
from experiments import observation

RUNNER = os.environ.get("HAYDN_TEST_RUNNER")
# Built so the tag never matches this file itself.
TAG = "[DEBUG" + "-"


def delivery_policy(extra="", verifiers=("unit",)):
    text = (
        "schema_version = 1\n[verification]\nisolation = \"process\"\n"
        f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = ["unit"]\n'
        "independent_review = false\n" + extra
    )
    for verifier in verifiers:
        text += (f'[[verifications]]\nid = "{verifier}"\nstage = "verify"\n'
                 f'argv = ["/bin/sh", "{verifier}.sh"]\ncriterion = "CONTRIBUTING.md"\n')
    return text


class Repository:
    """A scripted repository with one open run, verifiers run as host processes."""

    def __init__(self, case, policy, files=None):
        folder = tempfile.TemporaryDirectory()
        case.addCleanup(folder.cleanup)
        self.case = case
        self.fixture = Fixture(folder.name)
        self.files = {".haydn.toml": policy, "CONTRIBUTING.md": "Run the verifier.\n",
                      "src/app.txt": "one\n", "unit.sh": "true\n", **(files or {})}
        self.base_tree = self.fixture.tree(self.files)
        base = self.fixture.git("commit-tree", self.base_tree, "-m", "baseline")
        self.fixture.git("update-ref", TARGET, base)
        self.run_id = self.fixture.request(opening(self.base_tree))["run_id"]

    def json(self, *argv):
        return json.loads(self.fixture.cli(*argv).stdout)

    def send(self, **input):
        revision = self.fixture.request(request("inspect", run_id=self.run_id))["revision"]
        return self.fixture.request(request(
            "submit", run_id=self.run_id, expected_revision=revision, input=input))

    def verify(self, verifier, tree):
        reserved = self.send(kind="reserve", verifier=verifier, subject=tree)
        self.case.assertEqual(reserved["disposition"], "reserved", reserved)
        attempt = reserved["attempt_id"]
        self.fixture.confirm(
            ("approve", "--store", self.fixture.store, "--run", self.run_id, "--attempt", attempt),
            "approve", env=NO_CONTAINERS)
        launch = request("launch", run_id=self.run_id, attempt_id=attempt)
        claimed = json.loads(self.fixture.cli(
            "coordinator", "--store", self.fixture.store, "--runtime", "process",
            payload=json.dumps(launch), env=NO_CONTAINERS).stdout)
        self.case.assertEqual(claimed["disposition"], "launch_claimed", claimed)
        return attempt

    def candidate(self, files):
        return self.fixture.tree(files)

    def handoff(self, tree, *extra):
        return self.json("handoff", "--store", self.fixture.store, "--repo", ".",
                         "--run", self.run_id, "--subject", tree, *extra)

    def status(self):
        return self.json("status", "--store", self.fixture.store, "--run", self.run_id)


def blockers(handoff):
    return [found["requirement"] for found in handoff["delivery"]["evidence"]["blockers"]]


class DebugTagTests(unittest.TestCase):
    def test_a_left_debug_tag_refuses_delivery_and_its_removal_passes(self):
        repo = Repository(self, delivery_policy())
        tagged = f'print("here")  # {TAG}x7]\n'
        left = repo.candidate({"src/app.txt": f"one\n{tagged}"})
        found = [name for name in blockers(repo.handoff(left)) if name.startswith("debug_tag:")]
        self.assertEqual(found, ["debug_tag:src/app.txt:2"])
        clean = repo.candidate({"src/app.txt": "one\ntwo\n"})
        self.assertEqual(
            [name for name in blockers(repo.handoff(clean)) if name.startswith("debug_tag:")], [])

    def test_a_tag_the_change_did_not_add_is_left_alone(self):
        old = f"one\n# {TAG}old]\n"
        repo = Repository(self, delivery_policy(), {"src/app.txt": old})
        edited = repo.candidate({"src/app.txt": old + "two\n"})
        self.assertEqual(
            [name for name in blockers(repo.handoff(edited)) if name.startswith("debug_tag:")], [])

    def test_the_policy_names_the_tag(self):
        repo = Repository(self, delivery_policy('debug_tag = "<TMP-"\n'))
        tree = repo.candidate({"src/app.txt": f"one\n# {TAG}a]\n# <TMP-9]\n"})
        found = [name for name in blockers(repo.handoff(tree)) if name.startswith("debug_tag:")]
        self.assertEqual(found, ["debug_tag:src/app.txt:3"])


class SelfAuditTests(unittest.TestCase):
    def test_a_verified_claim_without_a_receipt_moves_to_unverified(self):
        repo = Repository(self, delivery_policy())
        tree = repo.candidate({"src/app.txt": "one\ntwo\n"})
        receipt = repo.verify("unit", tree)
        repo.send(kind="add_criterion", criterion_id="works", statement="It works",
                  proof={"kind": "check", "verifier": "unit"}, existing_behavior=True)
        audit = Path(repo.fixture.repo).parent / "audit.json"
        audit.write_text(json.dumps({
            "asked": ["make it work"], "done": ["changed app.txt"],
            "verified": [{"claim": "unit passes", "receipt": receipt},
                         {"claim": "it is fast", "receipt": "no-such-attempt"}],
            "unverified": [], "skipped": [],
        }))
        checked = repo.handoff(tree, "--audit", str(audit))["audit"]
        self.assertEqual([item["claim"] for item in checked["verified"]], ["unit passes"])
        moved = checked["unverified"][0]
        self.assertEqual(moved["claim"], "it is fast")
        self.assertIn("no receipt of this run", moved["marked"])


class ComparabilityTests(experiments.ExperimentTests):
    def test_two_measurements_with_different_environment_hashes_are_not_comparable(self):
        key = {"budget": "timeout=60s", "environment": "sha256:aaa", "evaluator": "sha256:eee"}
        run = self.open_run()
        experiment = self.experiment(run, key=key)
        same = self.observe(1_100, run, experiment, "whole", observation("satisfied", key=key))
        other = self.observe(1_200, run, experiment, "incremental", observation(
            "satisfied", key={**key, "environment": "sha256:bbb"}))
        self.assertTrue(same["comparable"])
        self.assertFalse(other["comparable"])
        self.assertEqual(other["not_comparable"], "not comparable: environment differ")
        self.assertFalse(other["qualifying"])
        report = self.report(1_300, run)
        self.assertFalse(report["experiments"][0]["comparison"]["comparable"])

    def test_an_observation_without_a_key_does_not_match_a_declared_one(self):
        run = self.open_run()
        experiment = self.experiment(run, key={"environment": "sha256:aaa"})
        bare = self.observe(1_100, run, experiment, "whole", observation("satisfied"))
        self.assertEqual(bare["not_comparable"], "not comparable: environment differ")


class TiebreakTests(ArenaBase):
    def test_a_tie_is_broken_by_fewer_added_lines(self):
        self.criterion()
        self.baseline_receipts()
        self.open_arena()
        self.work("cache-first", LOW + "# a comment\n# another\n")
        self.work("stream-first", LOW)
        for arm in ("cache-first", "stream-first"):
            self.assertEqual(self.report_arm(arm)["disposition"], "arena")
        self.judge({"cache-first": 4, "stream-first": 4})
        arena = self.status()
        self.assertEqual(arena["agreement"], {"state": "agree", "top": "stream-first"})
        self.assertEqual(arena["tiebreak"]["winner"], "stream-first")
        lines = dict((arm, count) for arm, count in arena["tiebreak"]["net_added_lines"])
        self.assertLess(lines["stream-first"], lines["cache-first"])
        self.assertIn("tiebreak decided", arena["next"])
        self.assertEqual(self.decide("stream-first")["disposition"], "arena")

    def test_a_criterion_that_separates_the_arms_is_no_tie(self):
        self.criterion()
        self.baseline_receipts()
        self.open_arena()
        self.work("cache-first", LOW + "# a comment\n")
        self.work("stream-first", LOW)
        for arm in ("cache-first", "stream-first"):
            self.report_arm(arm)
        self.judge({"cache-first": 5, "stream-first": 4})
        self.assertNotIn("tiebreak", self.status())


class LatencyTests(unittest.TestCase):
    POLICY = ("[latency]\nfast_seconds = 1\nmedium_seconds = 60\n"
              '[latency.pins]\npinned = "slow"\n')

    def test_a_fast_verifier_is_classified_from_its_receipts_and_a_pinned_one_keeps_its_tier(self):
        repo = Repository(
            self, delivery_policy(self.POLICY, ("unit", "napper", "pinned")),
            {"napper.sh": "sleep 2\n", "pinned.sh": "true\n"})
        tree = repo.candidate({"src/app.txt": "one\ntwo\n"})
        for verifier in ("unit", "napper", "pinned"):
            repo.verify(verifier, tree)
        status = repo.status()
        tiers = {found["verifier"]: found for found in status["verifiers"]}
        self.assertEqual((tiers["unit"]["tier"], tiers["unit"]["source"]), ("fast", "measured"))
        self.assertEqual((tiers["napper"]["tier"], tiers["napper"]["source"]), ("medium", "measured"))
        self.assertEqual((tiers["pinned"]["tier"], tiers["pinned"]["source"]), ("slow", "pinned"))
        self.assertEqual(tiers["unit"]["receipts"], 1)

    def test_a_verifier_without_receipts_is_unmeasured_and_counts_as_fast(self):
        repo = Repository(self, delivery_policy(self.POLICY))
        tiers = {found["verifier"]: found for found in repo.status()["verifiers"]}
        self.assertEqual((tiers["unit"]["tier"], tiers["unit"]["source"]), ("fast", "unmeasured"))


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class ReduceTests(unittest.TestCase):
    CASE = ('set -eu\nprintf "TAP version 13\\n1..1\\n"\n'
            'if grep -q "^BAD$" "${HAYDN_INPUT:-src/input.txt}"; then echo "not ok 1 - parse"; exit 1; fi\n'
            'echo "ok 1 - parse"\n')

    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-reduce-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.env = {**os.environ, "XDG_CONFIG_HOME": str(self.folder / "config")}
        config = self.folder / "config" / "haydn" / "config.toml"
        config.parent.mkdir(parents=True)
        options = json.loads(RUNNER)
        options = dict(zip(options[::2], options[1::2]))
        config.write_text(
            "[runner]\n"
            f'docker_bin = "{options["--container-client"]}"\n'
            f'docker_socket = "{options["--container-socket"]}"\n'
            f'image = "{options["--runner-image"]}"\n'
            '[automation]\napproval = "automatic"\ndelivery = "manual"\n', encoding="utf-8")
        policy = (
            "schema_version = 1\n"
            f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = ["parse"]\n'
            "independent_review = false\n"
            '[[verifications]]\nid = "parse"\nstage = "verify"\n'
            'argv = ["/bin/sh", "parse.sh"]\ncriterion = "CONTRIBUTING.md"\n'
            '[verifications.case_report]\nformat = "tap13"\nrequired_cases = ["parse"]\n'
            'verifier_inputs = ["parse.sh"]\n')
        tree = self.fixture.tree({".haydn.toml": policy, "CONTRIBUTING.md": "Run parse.\n",
                                  "parse.sh": self.CASE,
                                  "src/input.txt": "".join(
                                      "BAD\n" if n == 17 else f"fine {n}\n" for n in range(1, 41))})
        base = self.fixture.git("commit-tree", tree, "-m", "baseline")
        self.fixture.git("update-ref", TARGET, base)
        self.fixture.git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.git("update-ref", "HEAD", base)
        self.fixture.git("switch", "-q", "-c", "task/reduce")

    def cli(self, *argv):
        done = self.fixture.cli(*argv, check=False, env=self.env)
        if done.returncode:
            self.fail(f"{argv[:2]} exited {done.returncode}: {done.stderr}\n{done.stdout[:2000]}")
        return json.loads(done.stdout)

    def test_a_forty_line_failing_input_shrinks_to_its_failing_line_and_the_original_stays(self):
        store = self.fixture.store
        self.cli("start", "--store", store)
        run = self.cli("status", "--store", store)["run_id"]
        checked = self.cli("check", "--store", store, "parse")
        self.assertEqual(checked["attempt"]["outcome"], "command_failed", checked)
        attempt = checked["attempt"]["attempt_id"]
        revision = self.cli("status", "--store", store)["revision"]
        reduced = self.folder / "reduced.txt"
        original = (self.fixture.repo / "src/input.txt").read_text()
        done = self.cli(
            "keep-input", "--store", store, "--run", run, "--revision", revision,
            "--attempt", attempt, "--case", "parse", "--input", str(self.fixture.repo / "src/input.txt"),
            "--kind", "concrete", "--generator", "test", "--reduce", "--reduced-to", str(reduced))
        self.assertEqual(reduced.read_text(), "BAD\n")
        reduction = done["reduction"]
        self.assertEqual((reduction["lines_before"], reduction["lines_after"]), (40, 1))
        self.assertFalse(reduction["budget_exhausted"])
        self.assertLessEqual(reduction["runs"], reduction["budget"])
        # The original is kept, and still the original bytes.
        self.assertEqual(done["original"]["input"]["digest"], reduction["original_kept"])
        self.assertEqual((self.fixture.repo / "src/input.txt").read_text(), original)
        cases = self.cli("cases", "--store", store, "--run", run)
        kept = {entry["digest"] for entry in cases["cases"][0]["kept_inputs"]} \
            if "cases" in cases and cases["cases"] and "kept_inputs" in cases["cases"][0] else set()
        self.assertTrue(not kept or reduction["original_kept"] in kept)


if __name__ == "__main__":
    unittest.main()
