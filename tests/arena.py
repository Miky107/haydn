"""Competing arms (ADR 0073): arms of one task are filtered by the run's
recorded criteria on their own trees, measured against the shared base,
scored by an independent judge, and chosen with both rankings on the record.

The suite runs verifiers with the process runtime, so it needs no container
engine. Instruments are shell scripts over plain text; none knows a language.
"""

import json
import os
import tempfile
import unittest
import uuid

from conformance import Fixture, opening, request, schema_errors

# Hides any docker or podman client on the developer's PATH.
NO_CONTAINERS = {**os.environ, "PATH": "/usr/bin:/bin"}
TARGET = "refs/haydn-test/target"

POLICY = """schema_version = 1
[verification]
isolation = "process"
[[verifications]]
id = "gate"
stage = "verify"
argv = ["/bin/sh", "gate.sh"]
criterion = "CONTRIBUTING.md"
[[verifications]]
id = "meter"
stage = "verify"
argv = ["/bin/sh", "meter.sh"]
criterion = "CONTRIBUTING.md"
report = { format = "metrics" }
"""

GATE = "grep -q GOOD src/code.txt\n"
METER = r"""set -eu
awk 'BEGIN { printf "{\"schema_version\":1,\"provider\":{\"name\":\"lines\",\"version\":\"1\",\"method\":\"per-line\",\"configuration\":\"default\"},\"files\":[{\"path\":\"src/code.txt\",\"units\":[" }
/^unit / { if (n++) printf ","; printf "{\"symbol\":[\"%s\"],\"span\":{\"start_line\":%d,\"end_line\":%d},\"scores\":{\"cyclomatic\":%d}}", $2, NR, NR, $3 }
END { print "]}]}" }' src/code.txt
"""
BASE = "unit f 3\nunit g 12\nunit h 14\n"
# GOOD makes the gate pass; the units set what the meter reports.
LOW = "GOOD\nunit f 3\nunit g 5\nunit h 4\n"
HIGH = "GOOD\nunit f 3\nunit g 9\nunit h 8\n"
FAILS = "unit f 3\nunit g 5\nunit h 4\n"

AUTHOR = "author-family"
JUDGE = {"family": "judge-family", "session": "session-1", "evidence": "transcript://judge"}


def scored(packet, by_label, default=3):
    """A judge's submission: every owed score, from `by_label[label]` or a default."""
    return {"judge": JUDGE, "scores": [
        {"label": owed["label"], "item": owed["item"],
         "score": by_label.get(owed["label"], default), "reason": f"weighed {owed['item']}"}
        for owed in packet["owed"]
    ]}


class ArenaBase(unittest.TestCase):
    # The kind of work the run declares at open; none keeps the gates it always had.
    KIND = None

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        files = {
            ".haydn.toml": POLICY, "CONTRIBUTING.md": "Run gate.sh and meter.sh.\n",
            "gate.sh": GATE, "meter.sh": METER, "src/code.txt": BASE,
        }
        self.base_tree = self.fixture.tree(files)
        self.base = self.fixture.git("commit-tree", self.base_tree, "-m", "baseline")
        self.fixture.git("update-ref", TARGET, self.base)
        opened = opening(self.base_tree)
        if self.KIND:
            opened["input"]["work_kind"] = self.KIND
            if self.KIND == "oneliner":
                opened["input"]["description"] = "a one-line change"
        self.run_id = self.fixture.request(opened)["run_id"]
        self.arms = {}

    # -- plumbing ---------------------------------------------------------

    def send(self, **input):
        revision = self.fixture.request(request("inspect", run_id=self.run_id))["revision"]
        return self.fixture.request(request(
            "submit", run_id=self.run_id, expected_revision=revision, input=input))

    def criterion(self, identifier="gate-holds"):
        done = self.send(kind="add_criterion", criterion_id=identifier,
                         statement="The gate holds on the tree",
                         proof={"kind": "check", "verifier": "gate"}, existing_behavior=True)
        self.assertEqual(done["disposition"], "criterion_recorded", done)

    def verify(self, verifier, tree):
        reserved = self.send(kind="reserve", verifier=verifier, subject=tree)
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        attempt = reserved["attempt_id"]
        self.fixture.confirm(
            ("approve", "--store", self.fixture.store, "--run", self.run_id, "--attempt", attempt),
            "approve", env=NO_CONTAINERS)
        launch = request("launch", run_id=self.run_id, attempt_id=attempt)
        claimed = json.loads(self.fixture.cli(
            "coordinator", "--store", self.fixture.store, "--runtime", "process",
            payload=json.dumps(launch), env=NO_CONTAINERS).stdout)
        self.assertEqual(claimed["disposition"], "launch_claimed", claimed)

    def commit_arm(self, code):
        """A commit on the base with `code` as src/code.txt; its tree and id."""
        self.fixture.git("read-tree", self.base_tree)
        tree = self.fixture.tree({"src/code.txt": code})
        commit = self.fixture.git("commit-tree", tree, "-p", self.base, "-m", "arm")
        return commit, tree

    def open_arena(self, arms=("cache-first", "stream-first"), **changes):
        spec = {
            "decision": "How the digest reader consumes its input",
            "task": "Make the reader stay within the read limit",
            "arms": [{"id": arm, "description": f"Approach {arm}"} for arm in arms],
            "author_family": AUTHOR,
            "judgment": [{"id": "readable", "statement": "The call site reads plainly"}],
        }
        spec.update(changes)
        opened = self.send(kind="open_arena", spec=spec)
        if opened["disposition"] == "arena":
            self.experiment = opened["experiment_id"]
        return opened

    def admit(self, arm, branch=None):
        branch = branch or f"work-{arm}"
        done = self.send(kind="assign", target_ref=TARGET, writes=["src"], work_branch=branch,
                         arm={"experiment_id": self.experiment, "arm": arm})
        self.assertEqual(done["disposition"], "assignment_admitted", done)
        return done["assignment_id"]

    def work(self, arm, code, measured=True):
        """The arm's assignment, its commit, and the receipts its tree earns."""
        assignment = self.admit(arm)
        commit, tree = self.commit_arm(code)
        self.verify("gate", tree)
        if measured:
            self.verify("meter", tree)
            compared = self.send(kind="compare_report", verifier="meter", subject=tree)
            self.assertEqual(compared["disposition"], "report_recorded", compared)
        self.arms[arm] = {"assignment": assignment, "commit": commit, "tree": tree}
        return commit

    def report_arm(self, arm):
        return self.send(kind="report_arena_arm", experiment_id=self.experiment, arm=arm,
                         commit=self.arms[arm]["commit"])

    def baseline_receipts(self):
        self.verify("meter", self.base_tree)

    def status(self):
        report = json.loads(self.fixture.cli(
            "experiments", "--store", self.fixture.store, "--run", self.run_id).stdout)
        schema = json.loads(self.fixture.cli("schema", "experiments-output").stdout)
        self.assertEqual(schema_errors(report, schema), [])
        return next(item for item in report["experiments"] if item["id"] == self.experiment)["arena"]

    def packet(self):
        done = self.fixture.cli("arena", "packet", "--store", self.fixture.store,
                                "--run", self.run_id, "--experiment", self.experiment)
        packet = json.loads(done.stdout)
        schema = json.loads(self.fixture.cli("schema", "arena-packet-output").stdout)
        self.assertEqual(schema_errors(packet, schema), [])
        return packet

    def labels(self):
        return {arm["arm"]: arm["label"] for arm in self.status()["arms"]}

    def judge(self, by_arm, default=3, **changes):
        packet = self.packet()
        labels = self.labels()
        submission = scored(packet, {labels[arm]: score for arm, score in by_arm.items()}, default)
        submission.update(changes)
        return self.send(kind="record_arena_judgment", experiment_id=self.experiment,
                         judge=submission["judge"], scores=submission["scores"])

    def decide(self, arm, reason=None):
        return self.send(kind="decide_arena", experiment_id=self.experiment, arm=arm,
                         **({"reason": reason} if reason else {}))

    def two_passing_arms(self):
        self.criterion()
        self.baseline_receipts()
        self.open_arena()
        self.work("cache-first", LOW)
        self.work("stream-first", HIGH)
        for arm in ("cache-first", "stream-first"):
            self.assertEqual(self.report_arm(arm)["disposition"], "arena")


class ArenaCase(ArenaBase):
    # -- the cases --------------------------------------------------------

    def test_an_arm_that_misses_a_recorded_criterion_is_out_and_cannot_be_the_base(self):
        self.criterion()
        self.baseline_receipts()
        self.open_arena()
        self.work("cache-first", LOW)
        self.work("stream-first", FAILS)
        self.assertEqual(self.report_arm("cache-first")["verdict"], "awaiting_arms")
        self.assertEqual(self.report_arm("stream-first")["verdict"], "awaiting_judgment")

        arena = self.status()
        arms = {arm["arm"]: arm for arm in arena["arms"]}
        self.assertTrue(arms["cache-first"]["report"]["filter"]["passed"])
        out = arms["stream-first"]["report"]["filter"]
        self.assertFalse(out["passed"])
        self.assertEqual([unmet["item"] for unmet in out["unmet"]], ["criterion:gate-holds"])
        self.assertEqual([entry["arm"] for entry in arena["rankings"]["measured"]], ["cache-first"])

        judged = self.judge({"cache-first": 3, "stream-first": 5})
        self.assertEqual(judged["verdict"], "choose", judged)
        refused = self.decide("stream-first", "the judge preferred it")
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("did not meet every recorded criterion", refused["reason"])
        chosen = self.decide("cache-first")
        self.assertEqual(chosen["disposition"], "arena", chosen)
        self.assertEqual(chosen["verdict"], "decided")

    def test_agreeing_rankings_make_the_top_arm_the_base_and_only_it_integrates(self):
        self.two_passing_arms()
        before = self.status()
        self.assertEqual(before["verdict"], "awaiting_judgment")
        measures = {entry["measure"]: entry for entry in before["measures"]}
        worst = measures["meter: worst cyclomatic"]
        self.assertEqual(worst["better"], "lower")
        self.assertEqual({value["arm"]: value["rank"] for value in worst["values"]},
                         {"cache-first": 1, "stream-first": 2})

        self.judge({"cache-first": 5, "stream-first": 2})
        arena = self.status()
        self.assertEqual(arena["agreement"], {"state": "agree", "top": "cache-first"})
        self.assertEqual(arena["verdict"], "choose")

        arm = self.arms["cache-first"]
        blocked = json.loads(self.fixture.cli(
            "integrate", "--store", self.fixture.store, "--run", self.run_id,
            "--assignment", arm["assignment"], "--commit", arm["commit"],
            "--request-id", str(uuid.uuid4())).stdout)
        self.assertEqual(blocked["disposition"], "integration_blocked", blocked)
        self.assertEqual(blocked["blocker"]["kind"], "arena_undecided")

        decided = self.decide("cache-first")
        self.assertEqual(decided["disposition"], "arena", decided)
        arena = self.status()
        self.assertEqual(arena["decision"]["arm"], "cache-first")
        self.assertEqual(arena["decision"]["overrode"], "none")
        self.assertNotIn("reason", arena["decision"])
        loser = self.arms["stream-first"]
        retired = json.loads(self.fixture.cli(
            "integrate", "--store", self.fixture.store, "--run", self.run_id,
            "--assignment", loser["assignment"], "--commit", loser["commit"],
            "--request-id", str(uuid.uuid4())).stdout)
        self.assertEqual(retired["disposition"], "conflict", retired)
        self.assertIn("retired", retired["reason"])

    def test_disagreeing_rankings_need_the_reason_for_the_override_on_the_record(self):
        self.two_passing_arms()
        self.judge({"cache-first": 2, "stream-first": 5})
        arena = self.status()
        self.assertEqual(arena["agreement"], {
            "state": "disagree", "measured_top": "cache-first", "judgment_top": "stream-first"})
        self.assertIn("haydn log --kind decision", arena["next"])
        self.assertEqual(arena["rankings"]["measured"][0]["arm"], "cache-first")
        self.assertEqual(arena["rankings"]["judgment"][0]["arm"], "stream-first")

        silent = self.decide("stream-first")
        self.assertEqual(silent["disposition"], "rejected", silent)
        self.assertIn("haydn log --kind decision", silent["reason"])
        self.assertNotIn("decision", self.status())

        reason = "The measured win comes from a split the call site cannot follow"
        decided = self.decide("stream-first", reason)
        self.assertEqual(decided["disposition"], "arena", decided)
        arena = self.status()
        self.assertEqual(arena["decision"]["arm"], "stream-first")
        self.assertEqual(arena["decision"]["reason"], reason)
        self.assertEqual(arena["decision"]["overrode"], "measured")
        self.assertEqual(arena["agreement"]["state"], "disagree")
        self.assertEqual(arena["verdict"], "decided")

    def test_a_rubric_item_recorded_after_an_arm_reports_is_refused(self):
        self.criterion()
        self.baseline_receipts()
        self.open_arena()
        added = self.send(kind="add_arena_criterion", experiment_id=self.experiment,
                          criterion={"id": "boundary", "statement": "The boundary sits at the edge"})
        self.assertEqual(added["disposition"], "arena", added)
        self.work("cache-first", LOW)
        self.assertEqual(self.report_arm("cache-first")["disposition"], "arena")

        late = self.send(kind="add_arena_criterion", experiment_id=self.experiment,
                         criterion={"id": "naming", "statement": "Names say what happens"})
        self.assertEqual(late["disposition"], "conflict", late)
        self.assertIn("fixed", late["reason"])
        criterion = self.send(kind="add_criterion", criterion_id="late",
                              statement="A criterion recorded after a result",
                              proof={"kind": "check", "verifier": "gate"})
        self.assertEqual(criterion["disposition"], "conflict", criterion)
        rubric = [item["id"] for item in self.status()["rubric"]]
        self.assertEqual(rubric, ["criterion:gate-holds", "report:meter",
                                  "judgment:readable", "judgment:boundary"])

    def test_no_arm_passing_and_disagreement_everywhere_asks_for_a_reframe(self):
        self.criterion()
        self.baseline_receipts()
        self.open_arena()
        self.work("cache-first", FAILS)
        self.work("stream-first", FAILS + "unit extra 1\n")
        for arm in ("cache-first", "stream-first"):
            self.report_arm(arm)
        judged = self.judge({"cache-first": 5, "stream-first": 1})
        self.assertEqual(judged["verdict"], "reframe", judged)
        arena = self.status()
        self.assertEqual(arena["divergence"]["divergent"], True)
        self.assertEqual(arena["rankings"]["judgment"], [])
        self.assertIn("Rewrite", arena["next"])
        refused = self.decide("cache-first", "least bad")
        self.assertEqual(refused["disposition"], "conflict", refused)

    def test_no_arm_passing_without_divergence_lets_the_arms_report_again(self):
        self.criterion()
        self.baseline_receipts()
        self.open_arena()
        self.work("cache-first", FAILS)
        self.work("stream-first", FAILS + "unit extra 1\n")
        for arm in ("cache-first", "stream-first"):
            self.report_arm(arm)
        judged = self.judge({}, default=3)
        self.assertEqual(judged["verdict"], "no_arm_passes", judged)
        self.assertFalse(self.status()["divergence"]["divergent"])

        fixed, tree = self.commit_arm(LOW)
        self.verify("gate", tree)
        self.arms["cache-first"].update(commit=fixed, tree=tree)
        again = self.report_arm("cache-first")
        self.assertEqual(again["verdict"], "awaiting_judgment", again)
        arena = self.status()
        self.assertEqual(len(arena["superseded_judgments"]), 1)
        self.assertNotIn("judge", arena)

    def test_a_judge_of_the_authors_family_or_with_missing_scores_is_refused(self):
        self.two_passing_arms()
        same = self.judge({}, judge={**JUDGE, "family": f" {AUTHOR.upper()} "})
        self.assertEqual(same["disposition"], "rejected", same)
        self.assertIn("same model family", same["reason"])
        packet = self.packet()
        labels = self.labels()
        submission = scored(packet, {labels["cache-first"]: 4})
        short = self.send(kind="record_arena_judgment", experiment_id=self.experiment,
                          judge=submission["judge"], scores=submission["scores"][:-1])
        self.assertEqual(short["disposition"], "rejected", short)
        self.assertIn("every arm on every item", short["reason"])
        outside = dict(submission["scores"][0], score=9)
        range_ = self.send(kind="record_arena_judgment", experiment_id=self.experiment,
                           judge=submission["judge"], scores=[outside, *submission["scores"][1:]])
        self.assertEqual(range_["disposition"], "rejected", range_)
        self.assertEqual(self.judge({})["disposition"], "arena")
        twice = self.judge({})
        self.assertEqual(twice["disposition"], "conflict", twice)

    def test_the_judges_packet_shows_arms_by_label_and_never_by_author(self):
        self.two_passing_arms()
        packet = self.packet()
        text = json.dumps(packet)
        for hidden in ("cache-first", "stream-first", AUTHOR, "work-cache-first",
                       self.arms["cache-first"]["commit"], self.arms["cache-first"]["tree"],
                       self.arms["cache-first"]["assignment"], self.run_id):
            self.assertNotIn(hidden, text)
        self.assertEqual(sorted(arm["label"] for arm in packet["arms"]), ["A", "B"])
        self.assertEqual(len(packet["owed"]), 2 * len(packet["rubric"]))
        self.assertEqual(packet["scale"], {"min": 1, "max": 5})
        for arm in packet["arms"]:
            self.assertTrue(arm["filter"]["passed"])
            self.assertEqual(arm["measured"][0]["verifier"], "meter")

    def test_a_third_arm_needs_a_reason_and_more_need_the_users_request(self):
        self.criterion()
        three = ("one", "two", "three")
        plain = self.open_arena(arms=three)
        self.assertEqual(plain["disposition"], "rejected", plain)
        reasoned = self.open_arena(arms=three, third_arm_reason="Two shapes share a failure mode")
        self.assertEqual(reasoned["disposition"], "arena", reasoned)
        four = ("one", "two", "three", "four")
        refused = self.open_arena(arms=four, third_arm_reason="Two shapes share a failure mode")
        self.assertEqual(refused["disposition"], "rejected", refused)
        asked = self.open_arena(arms=four, user_request="Try four shapes")
        self.assertEqual(asked["disposition"], "arena", asked)
        one = self.open_arena(arms=("only",))
        self.assertEqual(one["disposition"], "rejected", one)
        extra = self.open_arena(judgment=[
            {"id": f"j{index}", "statement": "Reads plainly"} for index in range(5)])
        self.assertEqual(extra["disposition"], "rejected", extra)

    def test_arms_of_one_arena_may_overlap_and_other_work_may_not(self):
        self.criterion()
        self.open_arena()
        self.admit("cache-first")
        self.admit("stream-first")
        other = self.send(kind="assign", target_ref=TARGET, writes=["src"], work_branch="elsewhere")
        self.assertEqual(other["disposition"], "assignment_not_admitted", other)
        twice = self.send(kind="assign", target_ref=TARGET, writes=["src"], work_branch="again",
                          arm={"experiment_id": self.experiment, "arm": "cache-first"})
        self.assertEqual(twice["disposition"], "rejected", twice)
        unbranched = self.send(kind="assign", target_ref=TARGET, writes=["src"],
                               arm={"experiment_id": self.experiment, "arm": "stream-first"})
        self.assertEqual(unbranched["disposition"], "rejected", unbranched)

    def test_an_arm_reports_only_through_the_arena_and_only_with_an_assignment(self):
        self.criterion()
        self.open_arena()
        commit, _ = self.commit_arm(LOW)
        self.arms["cache-first"] = {"commit": commit}
        unassigned = self.report_arm("cache-first")
        self.assertEqual(unassigned["disposition"], "rejected", unassigned)
        self.assertIn("haydn assignment add --arm", unassigned["reason"])
        manual = self.send(kind="admit_experiment_attempt", experiment_id=self.experiment,
                           arm="cache-first")
        self.assertEqual(manual["disposition"], "conflict", manual)


class InterrogatedBaseCase(ArenaBase):
    """A base is interrogated before it is chosen, when the run's kind asks for it (ADR 0076)."""
    KIND = "feature"

    def interrogate(self, action, *extra, payload=None):
        done = self.fixture.cli(
            "interrogate", action, "--store", self.fixture.store, "--run", self.run_id, *extra,
            payload=None if payload is None else json.dumps(payload))
        return json.loads(done.stdout)

    def interrogated(self, tree):
        """Two adversaries find nothing to break in `tree`."""
        prepared = self.interrogate("prepare", "--subject", tree)
        for slot in (1, 2):
            self.interrogate("record", payload={
                "schema_version": 1, "interrogation_id": prepared["interrogation_id"],
                "slot": slot, "findings": []})
        return prepared

    def agreed(self):
        self.two_passing_arms()
        self.judge({"cache-first": 5, "stream-first": 2})
        self.assertEqual(self.status()["verdict"], "choose")

    def test_a_base_nobody_interrogated_is_not_chosen_and_nothing_is_recorded(self):
        self.agreed()
        refused = self.decide("cache-first")
        self.assertEqual(refused["disposition"], "conflict", refused)
        self.assertIn("interrogation_missing", refused["reason"])
        self.assertIn("haydn interrogate prepare", refused["reason"])
        self.assertEqual(self.status()["verdict"], "choose", "the arena still waits for the choice")
        self.assertNotIn("decision", self.status())
        arm = self.arms["cache-first"]
        blocked = json.loads(self.fixture.cli(
            "integrate", "--store", self.fixture.store, "--run", self.run_id,
            "--assignment", arm["assignment"], "--commit", arm["commit"],
            "--request-id", str(uuid.uuid4())).stdout)
        self.assertEqual(blocked["blocker"]["kind"], "arena_undecided")

    def test_the_base_is_chosen_once_its_tree_is_interrogated_and_judged(self):
        self.agreed()
        tree = self.arms["cache-first"]["tree"]
        first = self.interrogate("prepare", "--subject", tree)
        for slot in (1, 2):
            self.interrogate("record", payload={
                "schema_version": 1, "interrogation_id": first["interrogation_id"],
                "slot": slot, "findings": []})
            refused = self.decide("cache-first") if slot == 1 else None
            if refused:
                self.assertIn("interrogation_incomplete", refused["reason"], refused)
        chosen = self.decide("cache-first")
        self.assertEqual(chosen["disposition"], "arena", chosen)
        self.assertEqual(chosen["verdict"], "decided")

    def test_an_interrogation_of_the_other_arm_does_not_clear_this_base(self):
        self.agreed()
        self.interrogated(self.arms["stream-first"]["tree"])
        refused = self.decide("cache-first")
        self.assertEqual(refused["disposition"], "conflict", refused)
        self.assertIn("interrogation_missing", refused["reason"])


class UninterrogatedKindsCase(ArenaBase):
    KIND = "oneliner"

    def test_a_oneliner_chooses_its_base_without_an_interrogation(self):
        self.two_passing_arms()
        self.judge({"cache-first": 5, "stream-first": 2})
        self.assertEqual(self.decide("cache-first")["disposition"], "arena")


if __name__ == "__main__":
    unittest.main()
