"""Taste is a standard, signals and a calibrated judge (ADR 0082).

Design signals come from a scripted Git history and from the metric reports a
run already gated; they are findings, and only a size crossing holds
delivery, until a decision names the path. A judo arena compares the
implementation that exists with an alternative: both pass the same criteria
or one is out, the pairwise judge reads both orders, and a judge that is not
calibrated for the project cannot adopt the alternative alone.

The suite runs verifiers with the process runtime, so it needs no container
engine. Instruments are shell scripts over plain text; none knows a language.
Commits are made with plumbing (`commit-tree`), as the other suites do.
"""

import json
import os
import subprocess
import tempfile
import unittest
import uuid
from pathlib import Path

from conformance import Fixture, opening, request, schema_errors

# Hides any docker or podman client on the developer's PATH.
NO_CONTAINERS = {**os.environ, "PATH": "/usr/bin:/bin"}
TARGET = "refs/haydn-test/target"

POLICY = f"""schema_version = 1
[delivery]
target_ref = "{TARGET}"
required_verifiers = []
independent_review = false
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
report = {{ format = "metrics" }}
"""
GATE = "grep -q GOOD src/code.txt\n"
METER = r"""set -eu
awk 'BEGIN { printf "{\"schema_version\":1,\"provider\":{\"name\":\"lines\",\"version\":\"1\",\"method\":\"per-line\",\"configuration\":\"default\"},\"files\":[{\"path\":\"src/code.txt\",\"units\":[" }
/^unit / { if (n++) printf ","; printf "{\"symbol\":[\"%s\"],\"span\":{\"start_line\":%d,\"end_line\":%d},\"scores\":{\"cyclomatic\":%d}}", $2, NR, NR, $3 }
END { print "]}]}" }' src/code.txt
"""
BASE_CODE = "GOOD\nunit a 2\nunit b 3\nunit c 1\nunit d 4\n"
# The special case spread: the same branch added to three units.
SPREAD = "GOOD\nunit a 3\nunit b 4\nunit c 2\nunit d 4\n"
# The alternative: one unit takes the case, the rest are untouched.
CENTRAL = "GOOD\nunit a 4\nunit b 3\nunit c 1\nunit d 4\n"

AUTHOR = "author-family"
JUDGE = {"family": "judge-family", "session": "session-1", "evidence": "transcript://judge"}
MODEL = "judge-one"


def rule_text(n):
    return f"rule {n}\n"


class Repository(unittest.TestCase):
    """A repository with a scripted history, a run, and the plumbing to drive both."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.state = self.folder / "xdg"
        self.env = {**os.environ, "XDG_STATE_HOME": str(self.state)}
        self.parent = None
        self.arms = {}

    # -- history ----------------------------------------------------------

    def commit(self, message, files):
        """A commit with FILES written and staged on the previous one."""
        self.fixture.tree(files)
        tree = self.fixture.git("write-tree")
        argv = ["commit-tree", tree, "-m", message]
        if self.parent:
            argv[2:2] = ["-p", self.parent]
        self.parent = self.fixture.git(*argv)
        self.fixture.git("update-ref", "refs/heads/main", self.parent)
        self.fixture.git("symbolic-ref", "HEAD", "refs/heads/main")
        return self.parent

    def history(self):
        """Seven commits in which `src/rule.txt` and `docs/rule.md` change together."""
        self.commit("feat: start", {
            ".haydn.toml": POLICY, "CONTRIBUTING.md": "Run gate.sh and meter.sh.\n",
            "gate.sh": GATE, "meter.sh": METER, "src/code.txt": BASE_CODE,
            "src/rule.txt": rule_text(0), "docs/rule.md": "docs 0\n",
        })
        self.commit("feat: a page", {"web/page.txt": "page\n"})
        for n in range(1, 6):
            self.commit(f"feat: rule {n}", {"src/rule.txt": rule_text(n), "docs/rule.md": f"docs {n}\n"})
        self.base = self.parent
        self.base_tree = self.fixture.git("rev-parse", f"{self.base}^{{tree}}")
        self.fixture.git("update-ref", TARGET, self.base)

    # -- the CLI ----------------------------------------------------------

    def cli(self, *argv, payload=None, check=True):
        done = self.fixture.cli(*argv, payload=payload, check=False, env=self.env)
        if check and done.returncode:
            self.fail(f"{argv[:3]} exited {done.returncode}: {done.stderr}\n{done.stdout[:2000]}")
        return done

    def json(self, *argv, payload=None):
        return json.loads(self.cli(*argv, payload=payload).stdout)

    # -- a run ------------------------------------------------------------

    def open_run(self):
        opened = opening(self.base_tree)
        opened["input"]["scope"] = ["src", "docs", "web"]
        self.run_id = self.fixture.request(opened)["run_id"]
        return self.run_id

    def said(self, text="Prefer the plainer formulation here."):
        """The run and the instant of a ruling the user made, whose words that run keeps verbatim."""
        if not getattr(self, "ruling", None):
            # A hook binds a run to a branch other than the default one.
            self.fixture.git("symbolic-ref", "HEAD", "refs/heads/task/said")
            try:
                opened = opening(self.base_tree)
                run = self.fixture.request(opened)["run_id"]
                self.cli("hook", "user-prompt-submit", "--store", self.fixture.store,
                         payload=json.dumps({"cwd": str(self.fixture.repo), "session_id": "s1",
                                             "prompt": text}))
                self.cli("log", "--store", self.fixture.store, "--kind", "ruling",
                         "--quote-last-user-turn")
                held = self.json("continue", "--store", self.fixture.store)["resume"]["rulings"]
            finally:
                self.fixture.git("symbolic-ref", "HEAD", "refs/heads/main")
            self.assertEqual([ruling["text"] for ruling in held], [text])
            self.ruling = (run, held[0]["at"])
        return self.ruling

    def said_args(self):
        run, at = self.said()
        return ["--store", str(self.fixture.store), "--run", run, "--words", at]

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

    def compare(self, tree):
        done = self.send(kind="compare_report", verifier="meter", subject=tree)
        self.assertEqual(done["disposition"], "report_recorded", done)

    def candidate(self, files, message="feat: candidate"):
        """A commit on the base with FILES changed; its tree."""
        self.commit(message, files)
        return self.fixture.git("rev-parse", f"{self.parent}^{{tree}}")

    def signals(self, *extra):
        return self.json("quality", "signals", "--store", self.fixture.store,
                         "--run", self.run_id, *extra)

    def report(self):
        return self.cli("report", "--store", self.fixture.store, "--run", self.run_id).stdout

    def blockers(self, tree):
        handoff = self.json("handoff", "--store", self.fixture.store, "--repo", str(self.fixture.repo),
                            "--run", self.run_id, "--subject", tree)
        return [(item["requirement"], item["reason"], item.get("hint", ""))
                for item in handoff["delivery"]["evidence"]["blockers"]]


class SignalTests(Repository):
    def setUp(self):
        super().setUp()
        self.history()

    def test_co_change_missed_is_reported_and_does_not_block(self):
        tree = self.candidate({"src/rule.txt": "rule 6\n"})
        self.open_run()
        self.criterion()
        self.verify("gate", tree)

        signals = self.signals()
        schema = json.loads(self.cli("schema", "quality-signals-output").stdout)
        self.assertEqual(schema_errors(signals, schema), [])
        missed = signals["co_change_missed"]
        self.assertEqual([(found["path"], found["partner"]) for found in missed],
                         [("src/rule.txt", "docs/rule.md")], signals)
        self.assertGreaterEqual(missed[0]["support"], 5)
        self.assertGreaterEqual(missed[0]["confidence"], 0.6)

        report = self.report()
        self.assertIn("## Design signals", report)
        self.assertIn("usually changes with docs/rule.md; docs/rule.md is untouched", report)
        # Before Improved, never after: the signals are what the reader sees first.
        self.assertTrue(report.index("## Design signals") < report.index("## Verification"))
        self.assertFalse(
            [blocker for blocker in self.blockers(tree) if blocker[0].startswith("design:")],
            self.blockers(tree))

    def test_touching_the_partner_too_leaves_nothing_missed(self):
        tree = self.candidate({"src/rule.txt": "rule 6\n", "docs/rule.md": "docs 6\n"})
        self.open_run()
        self.criterion()
        self.verify("gate", tree)
        self.assertEqual(self.signals()["co_change_missed"], [])

    def test_a_pair_that_history_never_moved_together_is_a_new_cross_module_coupling(self):
        tree = self.candidate({"src/rule.txt": "rule 6\n", "docs/rule.md": "docs 6\n",
                               "web/page.txt": "page 2\n"})
        self.open_run()
        self.criterion()
        self.verify("gate", tree)
        coupled = self.signals()["new_cross_module"]
        pairs = sorted(tuple(found["modules"]) for found in coupled)
        self.assertEqual(pairs, [("docs", "web"), ("src", "web")], coupled)

    def test_the_scatter_is_per_named_criterion_beside_the_history_median(self):
        self.candidate({"src/rule.txt": "rule 6\n"}, "feat: one\n\nCriterion: gate-holds")
        tree = self.candidate({"src/code.txt": SPREAD, "docs/rule.md": "docs 6\n"},
                              "feat: two\n\nCriterion: second")
        self.open_run()
        self.criterion()
        self.verify("gate", tree)
        signals = self.signals()
        by_criterion = {item["criterion"]: item for item in signals["scatter"]}
        self.assertEqual((by_criterion["gate-holds"]["files"], by_criterion["gate-holds"]["modules"]), (1, 1))
        self.assertEqual((by_criterion["second"]["files"], by_criterion["second"]["modules"]), (2, 2))
        self.assertEqual(signals["history_median"]["files"], 2)
        self.assertIn("scatter: criterion second touches 2 files in 2 modules", self.report())

    def test_a_size_crossing_blocks_delivery_until_a_decision_names_the_path(self):
        tree = self.candidate({"src/big.txt": "line\n" * 1200})
        self.open_run()
        self.criterion()
        self.verify("gate", tree)
        held = [blocker for blocker in self.blockers(tree) if blocker[0].startswith("design:")]
        self.assertEqual([(item[0], item[1]) for item in held],
                         [("design:size:src/big.txt", "size_crossing_undecided")], held)
        self.assertIn("src/big.txt", held[0][2])
        self.assertIn("haydn log --kind decision", held[0][2])
        self.assertEqual(
            [item["path"] for item in self.signals()["size"]], ["src/big.txt"])

        # A decision about another path is no decision about this one.
        self.cli("log", "--store", self.fixture.store, "--run", self.run_id, "--kind", "decision",
                 "src/other.txt stays whole", "--because", "generated")
        self.assertTrue([b for b in self.blockers(tree) if b[0].startswith("design:")])
        # A path-naming decision with its reason lifts the hold.
        self.cli("log", "--store", self.fixture.store, "--run", self.run_id, "--kind", "decision",
                 "src/big.txt stays one file", "--because", "it is a table the build reads whole")
        self.assertEqual([b for b in self.blockers(tree) if b[0].startswith("design:")], [])
        self.assertEqual(self.signals()["size_decided"], ["src/big.txt"])

    def test_a_file_under_the_threshold_or_already_over_and_steady_is_not_flagged(self):
        self.candidate({"src/big.txt": "line\n" * 1200}, "feat: big")
        self.fixture.git("update-ref", TARGET, self.parent)
        self.base_tree = self.fixture.git("rev-parse", f"{self.parent}^{{tree}}")
        tree = self.candidate({"src/big.txt": "line\n" * 1250 })
        self.open_run()
        self.criterion()
        self.verify("gate", tree)
        # 1200 to 1250 lines is under 10% growth: not flagged again.
        self.assertEqual(self.signals()["size"], [])
        grown = self.candidate({"src/big.txt": "line\n" * 1400}, "feat: grow")
        self.verify("gate", grown)
        self.assertEqual([item["how"] for item in self.signals("--candidate", grown)["size"]], ["grew"])

    def test_scattered_conditionals_are_reported_from_two_metric_receipts(self):
        tree = self.candidate({"src/code.txt": SPREAD})
        self.open_run()
        self.criterion()
        self.verify("gate", tree)
        self.assertEqual(
            self.signals()["scattered_conditionals"], [],
            "no meter receipts yet: nothing to compare")
        self.assertIn("scattered_conditionals", self.signals()["unavailable"])

        self.verify("meter", self.base_tree)
        self.verify("meter", tree)
        self.compare(tree)
        found = self.signals()["scattered_conditionals"]
        self.assertEqual(len(found), 1, found)
        self.assertEqual(len(found[0]["units"]), 3)
        self.assertIn("a special case spread across 3 units", self.report())
        # A report in a single unit is no spread.
        one = self.candidate({"src/code.txt": "GOOD\nunit a 3\nunit b 3\nunit c 1\nunit d 4\n"},
                             "feat: one unit")
        self.verify("meter", one)
        self.compare(one)
        self.assertEqual(self.signals("--candidate", one)["scattered_conditionals"], [])

    def test_the_coupling_of_one_path_is_listed(self):
        coupling = self.json("quality", "coupling", "src/rule.txt")
        schema = json.loads(self.cli("schema", "quality-coupling-output").stdout)
        self.assertEqual(schema_errors(coupling, schema), [])
        partner = coupling["partners"][0]
        self.assertEqual((partner["path"], partner["support"], partner["strong"]),
                         ("docs/rule.md", 6, True))
        self.assertEqual(coupling["changes"], 6)

    def test_signals_without_a_run_need_the_history_to_read(self):
        self.candidate({"src/rule.txt": "rule 6\n"})
        # The snapshot tree is the project's tree with the home's policy commit.
        candidate = self.cli("home", "tree", "--ref", "HEAD").stdout.strip()
        refused = self.cli("quality", "signals", check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("--base", refused.stderr)
        found = self.json("quality", "signals", "--base", self.base, "--candidate", "HEAD")
        self.assertEqual(found["candidate"], candidate)
        self.assertEqual(found["co_change_missed"][0]["partner"], "docs/rule.md")


class JudoTests(Repository):
    def setUp(self):
        super().setUp()
        self.history()
        self.open_run()
        self.criterion()

    def open_arena(self, **changes):
        spec = {
            "decision": "How the special case is expressed",
            "task": "Handle the new case without branching in three places",
            "arms": [{"id": "current", "description": "The implementation that exists"},
                     {"id": "alt", "description": "One central formulation"}],
            "author_family": AUTHOR,
            "judo": {"current": "current", "alt": "alt"},
        }
        spec.update(changes)
        opened = self.send(kind="open_arena", spec=spec)
        if opened["disposition"] == "arena":
            self.experiment = opened["experiment_id"]
        return opened

    def work(self, arm, code, measured=True):
        branch = f"work-{arm}"
        done = self.send(kind="assign", target_ref=TARGET, writes=["src"], work_branch=branch,
                         arm={"experiment_id": self.experiment, "arm": arm})
        self.assertEqual(done["disposition"], "assignment_admitted", done)
        self.fixture.git("read-tree", self.base_tree)
        tree = self.fixture.tree({"src/code.txt": code})
        commit = self.fixture.git("commit-tree", tree, "-p", self.base, "-m", f"arm {arm}")
        self.verify("gate", tree)
        if measured:
            self.verify("meter", tree)
            self.compare(tree)
        self.arms[arm] = {"commit": commit, "tree": tree}
        self.fixture.git("read-tree", self.base_tree)
        self.fixture.git("checkout-index", "-a", "-f")
        return commit

    def report_arm(self, arm):
        return self.send(kind="report_arena_arm", experiment_id=self.experiment, arm=arm,
                         commit=self.arms[arm]["commit"])

    def two_arms(self, current=SPREAD, alt=CENTRAL, measured=True):
        self.open_arena()
        self.verify("meter", self.base_tree)
        self.work("current", current, measured)
        self.work("alt", alt, measured)
        self.assertEqual(self.report_arm("current")["disposition"], "arena")
        self.assertEqual(self.report_arm("alt")["disposition"], "arena")

    def prepare(self, check=True):
        return self.cli("taste", "judge", "prepare", "--store", self.fixture.store,
                        "--run", self.run_id, "--experiment", self.experiment, check=check)

    def verdicts(self, ab, ba, principle="special-cases", model=MODEL):
        return {
            "judge": JUDGE, "model": model, "principle": principle,
            "reason": "one central formulation removes the branch from three units",
            "orders": [{"order": "AB", "preferred": ab, "reason": "read in A/B"},
                       {"order": "BA", "preferred": ba, "reason": "read in B/A"}],
        }

    def record(self, verdicts):
        return self.json("taste", "judge", "record", "--store", self.fixture.store,
                         "--run", self.run_id, "--experiment", self.experiment,
                         payload=json.dumps(verdicts))

    def arena(self):
        report = json.loads(self.cli(
            "experiments", "--store", self.fixture.store, "--run", self.run_id).stdout)
        return next(item for item in report["experiments"] if item["id"] == self.experiment)["arena"]

    def decide(self, arm, because=None):
        argv = ["arena", "decide", "--store", self.fixture.store, "--run", self.run_id,
                "--experiment", self.experiment, "--arm", arm]
        if because:
            argv += ["--because", because]
        return json.loads(self.cli(*argv).stdout)

    # -- the corpus and the judge's standing ------------------------------

    def entry(self, number, accepted, principle="special-cases", applies=()):
        verdict = "accepted" if accepted else "rejected"
        done = self.json(
            "taste", "record", "--principle", principle,
            "--before", f"{self.base}:src/code.txt:{2 + number}",
            "--after", f"{self.arms['alt']['commit']}:src/code.txt:{2 + number}",
            "--verdict", verdict, "--source", "operator-correction", *self.said_args(),
            "--reason", f"decision number {number} was {verdict} for its own reason",
            *[arg for glob in applies for arg in ("--applies", glob)])
        self.assertTrue(done["recorded"], done)
        return done["id"]

    def calibrated_corpus(self, count=6):
        """`count` decided pairs, half accepted, for a judge to be calibrated on."""
        return [self.entry(n, accepted=n % 2 == 0) for n in range(count)]

    def calibrate(self, answer, model=MODEL):
        """Prepare the packets, answer each, and score the verdicts."""
        prepared = self.json("taste", "calibrate", "--judge", model, "--run", self.run_id)
        schema = json.loads(self.cli("schema", "taste-calibrate-output").stdout)
        self.assertEqual(schema_errors(prepared, schema), [])
        returned = []
        for packet in prepared["packets"]:
            self.assertNotIn("verdict", packet)
            self.assertNotIn("reason", packet)
            returned.append({"entry": packet["entry"], "order": packet["order"],
                             "preferred": answer(packet)})
        return prepared, self.json(
            "taste", "calibrate", "--judge", model, "--run", self.run_id, "--verdicts", "-",
            payload=json.dumps({"verdicts": returned}))

    def faithful(self, entries):
        """A judge that agrees with the recorded verdicts in both orders."""
        accepted = {entry for entry, ok in entries.items() if ok}

        def answer(packet):
            wants_after = packet["entry"] in accepted
            if packet["order"] == "AB":
                return "second" if wants_after else "first"
            return "first" if wants_after else "second"
        return answer

    # -- the cases --------------------------------------------------------

    def test_a_judo_arm_that_fails_a_criterion_is_out_before_judging(self):
        self.two_arms(alt="unit a 2\n")
        arena = self.arena()
        arms = {arm["arm"]: arm for arm in arena["arms"]}
        self.assertTrue(arms["current"]["report"]["filter"]["passed"])
        self.assertFalse(arms["alt"]["report"]["filter"]["passed"])

        refused = self.prepare(check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("arm alt is out before judging", refused.stderr)
        self.assertIn("criterion:gate-holds", refused.stderr)
        # Nothing was judged, so nothing can be recorded.
        recorded = self.record(self.verdicts("second", "first"))
        self.assertEqual(recorded["disposition"], "pending", recorded)
        self.assertIn("out before judging", recorded["reason"])
        self.assertIn(self.decide("alt")["disposition"], ("pending", "rejected"))
        self.assertNotEqual(self.arena()["verdict"], "decided")

    def test_the_judge_reads_the_request_the_criteria_and_both_diffs_in_both_orders(self):
        self.two_arms()
        packets = json.loads(self.prepare().stdout)
        schema = json.loads(self.cli("schema", "taste-judge-prepare-output").stdout)
        self.assertEqual(schema_errors(packets, schema), [])
        self.assertEqual([order["order"] for order in packets["orders"]], ["AB", "BA"])
        ab, ba = packets["orders"]
        self.assertEqual(ab["request"], "Handle the new case without branching in three places")
        self.assertEqual([item["id"] for item in ab["criteria"]], ["gate-holds"])
        self.assertEqual({principle["id"] for principle in ab["rubric"]},
                         {"special-cases", "deep-modules", "simple-design", "not-complected",
                          "fits-codebase", "no-trash", "right-place"})
        # The orders show the same two changes the other way round.
        self.assertEqual(ab["first"], ba["second"])
        self.assertEqual(ab["second"], ba["first"])
        self.assertNotEqual(ab["first"], ab["second"])
        # No trajectory and no arm names: the packet's own words only.
        text = json.dumps(packets)
        for name in ("work-current", "work-alt", AUTHOR):
            self.assertNotIn(name, text)
        self.assertEqual(set(ab), {"order", "request", "criteria", "rubric", "first", "second"})
        # The deterministic delta goes to the agent, never to the judge.
        self.assertIn("simplicity", packets)
        self.assertGreater(packets["simplicity"]["special_cases_removed"], 0)

    def test_disagreeing_orders_give_a_tie(self):
        self.two_arms()
        self.entry(0, True)
        recorded = self.record(self.verdicts("first", "first"))
        self.assertEqual(recorded["disposition"], "arena", recorded)
        pairwise = self.arena()["pairwise"]
        # Preferring whatever is first is position bias, not a preference.
        self.assertEqual(pairwise["preference"], "tie")
        self.assertEqual(pairwise["adoption"], "keep")
        refused = self.decide("alt")
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("tie", refused["reason"])

    def test_an_uncalibrated_judge_cannot_adopt_an_arm_alone(self):
        # Nothing deterministic corroborates it: no reports measure the arms.
        self.two_arms(measured=False)
        recorded = self.record(self.verdicts("second", "first"))
        self.assertEqual(recorded["disposition"], "arena", recorded)
        pairwise = self.arena()["pairwise"]
        self.assertEqual(pairwise["preference"], "alternative")
        self.assertFalse(pairwise["standing"]["calibrated"])
        self.assertIn("never calibrated", pairwise["standing"]["reason"])
        self.assertEqual(pairwise["adoption"], "advisory_only")
        refused = self.decide("alt", "the judge preferred it")
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("not calibrated", refused["reason"])
        self.assertIn("advisory", refused["reason"])
        self.assertNotEqual(self.arena()["verdict"], "decided")
        self.assertEqual(self.decide("current", "keeping what exists")["verdict"], "decided")

    def test_the_simplicity_delta_can_corroborate_an_uncalibrated_judge(self):
        self.two_arms()
        recorded = self.record(self.verdicts("second", "first"))
        self.assertEqual(recorded["disposition"], "arena", recorded)
        pairwise = self.arena()["pairwise"]
        self.assertFalse(pairwise["standing"]["calibrated"])
        delta = pairwise["simplicity"]
        self.assertGreater(delta["special_cases_removed"], 0)
        self.assertLessEqual(delta["decisions"], 0)
        self.assertEqual(pairwise["adoption"], "adopt")

    def test_a_calibrated_judge_adopts_and_the_outcome_becomes_a_corpus_entry(self):
        self.two_arms(measured=False)
        entries = self.calibrated_corpus(6)
        prepared, scored = self.calibrate(self.faithful(dict(zip(entries, [n % 2 == 0 for n in range(6)]))))
        self.assertEqual(prepared["entries"], 6)
        self.assertEqual(len(prepared["packets"]), 12)
        self.assertEqual(scored["scored"]["agreement"], 1.0, scored)
        self.assertTrue(scored["standing"]["calibrated"], scored)

        recorded = self.record(self.verdicts("second", "first"))
        self.assertEqual(recorded["disposition"], "arena", recorded)
        pairwise = self.arena()["pairwise"]
        self.assertTrue(pairwise["standing"]["calibrated"])
        self.assertEqual(pairwise["adoption"], "adopt")
        decided = self.decide("alt", "the formulation removes the branch")
        self.assertEqual(decided["verdict"], "decided", decided)
        # The outcome is filed for the next judgment, with the standard it was decided under.
        entry = self.json("taste", "show", decided["taste_entry"])
        self.assertEqual((entry["verdict"], entry["source"], entry["principle"]),
                         ("accepted", "judo_outcome", "special-cases"))
        self.assertEqual(entry["standard_version"], 1)
        self.assertEqual(entry["before"]["commit"], self.arms["current"]["commit"])
        self.assertEqual(entry["after"]["commit"], self.arms["alt"]["commit"])
        self.assertIn("src/**", entry["applies"]["globs"])
        listed = self.json("taste", "list")
        self.assertEqual(len(listed["entries"]), 7)

    def test_rejecting_the_alternative_files_a_rejected_entry(self):
        self.two_arms()
        self.record(self.verdicts("first", "second"))
        self.assertEqual(self.arena()["pairwise"]["preference"], "current")
        decided = self.decide("current", "the judge preferred what exists")
        self.assertEqual(self.json("taste", "show", decided["taste_entry"])["verdict"], "rejected")

    def test_a_judge_below_the_agreement_or_the_minimum_stays_uncalibrated(self):
        self.two_arms(measured=False)
        entries = self.calibrated_corpus(6)
        everything_after = lambda packet: "second" if packet["order"] == "AB" else "first"
        _, scored = self.calibrate(everything_after)
        # Half of the pairs were rejected, so a judge that always prefers the after agrees on half.
        self.assertAlmostEqual(scored["scored"]["agreement"], 0.5)
        self.assertFalse(scored["standing"]["calibrated"])
        self.assertIn("50%", scored["standing"]["reason"])
        self.assertEqual(len(scored["scored"]["disagreed"]), 3)

    def test_a_judge_calibrated_on_too_few_entries_is_uncalibrated(self):
        self.two_arms(measured=False)
        entries = self.calibrated_corpus(5)
        _, scored = self.calibrate(self.faithful(dict(zip(entries, [n % 2 == 0 for n in range(5)]))))
        self.assertEqual(scored["scored"]["agreement"], 1.0)
        self.assertFalse(scored["standing"]["calibrated"])
        self.assertIn("5 entries", scored["standing"]["reason"])

    def test_a_judge_that_names_an_unknown_principle_or_one_order_is_refused(self):
        self.two_arms()
        unknown = self.cli("taste", "judge", "record", "--store", self.fixture.store,
                           "--run", self.run_id, "--experiment", self.experiment,
                           payload=json.dumps(self.verdicts("second", "first", principle="taste")),
                           check=False)
        self.assertNotEqual(unknown.returncode, 0)
        self.assertIn("special-cases", unknown.stderr)
        once = self.verdicts("second", "first")
        once["orders"] = once["orders"][:1]
        refused = self.record(once)
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("one verdict for the A/B order and one for the B/A order", refused["reason"])

    def test_a_judo_arena_has_exactly_two_arms(self):
        refused = self.open_arena(arms=[{"id": a, "description": "x"} for a in ("current", "alt", "third")],
                                  third_arm_reason="why")
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("exactly two arms", refused["reason"])


class CorpusTests(Repository):
    def setUp(self):
        super().setUp()
        self.history()
        self.alt = self.candidate({"src/code.txt": CENTRAL}, "feat: alternative")

    def record(self, reason, applies=(), kinds=(), principle="special-cases", source="ruling",
               words="said", verdict="rejected", check=True):
        argv = ["taste", "record", "--principle", principle,
                "--before", f"{self.base}:src/rule.txt:1", "--after", f"{self.parent}:src/rule.txt:1",
                "--verdict", verdict, "--reason", reason, "--source", source]
        if words == "said":
            argv += self.said_args()
        elif words:
            argv += ["--store", str(self.fixture.store), "--run", self.said()[0], "--words", words]
        for glob in applies:
            argv += ["--applies", glob]
        for kind in kinds:
            argv += ["--kind", kind]
        return self.cli(*argv, check=check)

    def test_a_corpus_entry_overrides_the_standard_within_its_applicability_and_not_outside_it(self):
        recorded = json.loads(self.record(
            "A table of cases reads plainer than one rule for legacy tariffs",
            applies=["legacy/**"]).stdout)
        entry = recorded["id"]
        inside = self.json("taste", "show", "special-cases", "--path", "legacy/tariffs/a.txt")
        held = inside["principle"]
        self.assertEqual(held["holds"], entry)
        self.assertEqual([item["verdict"] for item in held["entries"]], ["rejected"])
        self.assertEqual(held["question"], "Is there a formulation where this branch disappears?")
        outside = self.json("taste", "show", "special-cases", "--path", "core/a.txt")
        self.assertEqual(outside["principle"]["holds"], "standard")
        self.assertEqual(outside["principle"]["entries"], [])
        other = self.json("taste", "show", "no-trash", "--path", "legacy/tariffs/a.txt")
        self.assertEqual(other["principle"]["holds"], "standard")
        # The work kind narrows it too.
        kinded = json.loads(self.record(
            "Collapsing the branch hid a rule the refactor must keep",
            kinds=["refactor"]).stdout)["id"]
        self.assertEqual(self.json("taste", "show", "special-cases", "--kind", "refactor")
                         ["principle"]["holds"], kinded)
        self.assertEqual(self.json("taste", "show", "special-cases", "--kind", "bugfix")
                         ["principle"]["holds"], "standard")
        self.assertEqual(self.json("taste", "show", entry)["words"], "@".join(self.said()))

    def test_a_ruling_links_to_the_users_words_and_a_source_is_required(self):
        refused = self.record("plainer", words=None, check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("--words", refused.stderr)
        # Words the run does not hold are no ruling, whatever they are called.
        invented = self.cli(
            "taste", "record", "--principle", "no-trash", "--before", f"{self.base}:src/rule.txt:1",
            "--after", f"{self.parent}:src/rule.txt:1", "--verdict", "accepted", "--reason", "x",
            "--source", "ruling", "--store", str(self.fixture.store), "--run", self.said()[0],
            "--words", "2020-01-01T00:00:00Z",
            check=False)
        self.assertNotEqual(invented.returncode, 0)
        self.assertIn("holds no ruling", invented.stderr)
        missing = self.cli(
            "taste", "record", "--principle", "no-trash", "--before", f"{self.base}:src/rule.txt:1",
            "--after", f"{self.parent}:src/rule.txt:1", "--verdict", "accepted", "--reason", "x",
            check=False)
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("--source", missing.stderr)
        again = json.loads(self.record("plainer for tariffs").stdout)
        repeated = json.loads(self.record("plainer for tariffs").stdout)
        self.assertTrue(again["recorded"])
        self.assertFalse(repeated["recorded"])
        self.assertEqual(again["id"], repeated["id"])

    def test_an_entry_names_a_commit_this_repository_has_and_never_carries_much_code(self):
        refused = self.cli(
            "taste", "record", "--principle", "no-trash", "--before", "0123456789abcdef:src/rule.txt:1",
            "--after", f"{self.parent}:src/rule.txt:1", "--verdict", "accepted", "--reason", "x",
            "--source", "judo-outcome", check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("not in this repository", refused.stderr)

    def test_the_standard_lists_its_principles_with_a_version(self):
        listed = self.json("taste", "list")
        self.assertEqual(listed["standard"]["version"], 1)
        self.assertEqual(
            [principle["id"] for principle in listed["standard"]["principles"]],
            ["special-cases", "deep-modules", "simple-design", "not-complected",
             "fits-codebase", "no-trash", "right-place"])
        self.assertEqual(listed["entries"], [])
        missing = self.cli("taste", "show", "nothing", check=False)
        self.assertNotEqual(missing.returncode, 0)

    def test_a_shape_two_projects_decided_the_same_way_is_promoted_without_paths(self):
        reason = "Collapsing the `legacy_flag` branch into the common case in src/x/a.rs"
        self.record(reason)
        # A second project on this device decides the same shape in other words.
        repos = self.fixture.data / "haydn" / "repos"
        first = next(path for path in repos.iterdir() if (path / "taste" / "corpus.toml").exists())
        text = (first / "taste" / "corpus.toml").read_text(encoding="utf-8")
        project = repos / "other-project" / "taste"
        project.mkdir(parents=True)
        (project / "corpus.toml").write_text(
            text.replace("legacy_flag", "old_switch").replace("src/x/a.rs", "lib/y/b.c"),
            encoding="utf-8")
        promoted = self.json("taste", "promote")
        self.assertEqual(len(promoted), 1, promoted)
        self.assertEqual(promoted[0]["projects"], 2)
        self.assertEqual(promoted[0]["principle"], "special-cases")
        self.assertNotIn("legacy_flag", json.dumps(promoted))
        self.assertNotIn("src/", json.dumps(promoted))
        self.assertTrue((self.fixture.data / "haydn" / "operator" / "taste.toml").exists())

    def test_nothing_is_written_inside_the_repository(self):
        self.record("plainer for tariffs")
        self.candidate({"src/big.txt": "line\n" * 1200})
        self.json("quality", "signals", "--base", self.base, "--candidate", "HEAD")
        self.json("quality", "coupling", "src/rule.txt")
        self.cli("taste", "list")
        status = subprocess.run(
            ["/usr/bin/git", "-C", str(self.fixture.repo), "status", "--porcelain", "--ignored",
             "--untracked-files=all"], capture_output=True, text=True, check=True).stdout
        self.assertEqual(status.strip(), "", status)
        stored = sorted(path.name for path in (self.fixture.data / "haydn" / "repos").rglob("taste/*.toml"))
        self.assertIn("corpus.toml", stored)


if __name__ == "__main__":
    unittest.main()
