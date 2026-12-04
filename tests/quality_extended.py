"""Test strength that is tracked across runs (ADR 0099): duplicate pairs,
mutation survivors that stay open until killed or resolved, site counts,
acceptance examples that check nothing, the adapter shell and the rejected
attempts kept as bundles.

The cases that run a verifier need a container runner (HAYDN_TEST_RUNNER, as
for the other suites) and skip without one.
"""

import json
import os
import unittest

from arena import ArenaBase
from conformance import request
from levers import DRIVER, FILES as LEVER_FILES, GUARDED, policy as lever_policy
from report_gates import RUNNER, ReportCase, policy
from run_graph import GraphCase

UNIT = ("unit", "test.sh", None)
DUPS = ("dups", "dups.sh", '{ format = "duplicates" }')


def pairs(*items):
    return json.dumps({
        "schema_version": 1, "tool": {"name": "dup", "version": "1"},
        "pairs": [{"a": {"path": a, "start_line": sa, "end_line": ea},
                   "b": {"path": b, "start_line": sb, "end_line": eb},
                   "size": {"unit": "lines", "value": size}}
                  for (a, sa, ea), (b, sb, eb), size in items],
    }) + "\n"


def lines(count, prefix):
    return "".join(f"{prefix} {n}\n" for n in range(count))


class Quality(ReportCase):
    def mutants(self, *argv):
        done = self.cli("mutants", "--store", self.fixture.store, *argv)
        return json.loads(done.stdout)

    def survivors(self, report):
        return sorted(item["id"] for item in report["survived"])

    def open_ids(self, report):
        return sorted(item["id"] for item in report["open_survivors"])


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class DuplicateTests(Quality):
    BASE = {
        "dups.sh": "cat dups.json\n",
        "dups.json": pairs((("src/a.txt", 1, 10), ("src/b.txt", 1, 10), 10)),
        "src/a.txt": lines(12, "a"), "src/b.txt": lines(12, "a"),
        "src/c.txt": lines(12, "c"), "src/d.txt": lines(12, "d"),
    }

    def test_an_old_pair_passes_and_a_new_one_in_the_change_fails(self):
        self.commit(policy([DUPS]), files=self.BASE)
        self.start()
        # The old pair moves down and its file is edited on those lines.
        self.write("src/a.txt", "inserted\n" + lines(12, "a"))
        self.write("dups.json", pairs((("src/a.txt", 2, 11), ("src/b.txt", 1, 10), 10)))
        old = self.check("dups")["report"]
        self.assertEqual(old["status"], "compared", old)
        self.assertFalse(old["regression"], old)
        self.assertEqual(old["delta"]["old"]["count"], 1)
        self.assertEqual(old["delta"]["new"]["count"], 0)

        # A new pair on lines the change touches blocks.
        self.write("src/c.txt", lines(12, "d"))
        self.write("dups.json", pairs(
            (("src/a.txt", 2, 11), ("src/b.txt", 1, 10), 10),
            (("src/c.txt", 1, 10), ("src/d.txt", 1, 10), 10)))
        new = self.check("dups")["report"]
        self.assertTrue(new["regression"], new)
        self.assertEqual(new["regressions"]["items"][0]["reason"], "new_duplicate")
        self.assertEqual(new["delta"]["new"]["count"], 1)

    def test_a_new_pair_away_from_the_change_is_reported_and_never_blocks(self):
        self.commit(policy([DUPS]), files=self.BASE)
        self.start()
        self.write("src/a.txt", lines(11, "a") + "edited\n")
        self.write("dups.json", pairs(
            (("src/a.txt", 1, 5), ("src/b.txt", 1, 5), 5),
            (("src/c.txt", 1, 10), ("src/d.txt", 1, 10), 10)))
        report = self.check("dups")["report"]
        self.assertFalse(report["regression"], report)
        self.assertEqual(report["delta"]["new"]["count"], 2)


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class SurvivorTests(Quality):
    FILES = {"app.sh": "limit = 1\n", "test.sh": 'grep -q "limit = 1" app.sh\n'}
    WORK = "limit = 1\nready = true\nenabled = true\n"

    def begin(self, extra=""):
        self.commit(policy([UNIT], extra=extra, required=["unit"]), files=self.FILES)
        self.run_id = self.start()
        self.write("app.sh", self.WORK)

    def test_a_survivor_stays_open_in_the_next_run_and_closes_when_a_later_run_kills_it(self):
        self.begin()
        first = self.mutants("--path", "app.sh", "unit")
        self.assertEqual(len(first["survived"]), 2, first)
        ids = self.survivors(first)
        self.assertEqual(self.open_ids(first), ids)
        second = self.mutants("--path", "app.sh", "unit")
        self.assertEqual(self.open_ids(second), ids)
        self.assertEqual(self.survivors(second), ids)
        self.assertEqual(second["resolved"], [])

        # A later test kills both: they close, automatically.
        self.write("test.sh", 'grep -q "ready = true" app.sh && grep -q "enabled = true" app.sh\n')
        third = self.mutants("--path", "app.sh", "unit")
        self.assertEqual(third["survived"], [], third)
        self.assertEqual(sorted(item["id"] for item in third["resolved"]), ids)
        self.assertEqual({item["how"] for item in third["resolved"]}, {"killed"})
        self.assertEqual(third["open_survivors"], [])

    def test_a_survivor_keeps_its_id_when_its_line_moves(self):
        self.begin()
        first = self.mutants("--path", "app.sh", "unit")
        self.write("app.sh", "# a note\n# another\n" + self.WORK)
        moved = self.mutants("--path", "app.sh", "unit")
        self.assertEqual(self.survivors(moved), self.survivors(first))
        self.assertEqual(moved["resolved"], [])

    def test_a_survivor_is_closed_by_an_equivalent_decision_naming_it(self):
        self.begin()
        first = self.mutants("--path", "app.sh", "unit")
        flagged, kept = self.survivors(first)
        self.cli("log", f"{flagged} is equivalent: the flag is read nowhere", "--kind", "decision",
                 "--because", "nothing observes it", "--store", self.fixture.store,
                 "--run", self.run_id)
        again = self.mutants("--path", "app.sh", "unit")
        self.assertEqual([(item["id"], item["how"]) for item in again["resolved"]],
                         [(flagged, "equivalent")], again)
        self.assertEqual(self.open_ids(again), [kept])
        self.assertIn("nothing observes it", json.dumps(again["resolved"]))

    def test_a_survivor_is_closed_when_its_region_is_deleted(self):
        self.begin()
        first = self.mutants("--path", "app.sh", "unit")
        self.assertEqual(len(first["survived"]), 2, first)
        self.write("app.sh", "limit = 1\nready = true\n")
        again = self.mutants("--path", "app.sh", "unit")
        self.assertEqual([item["how"] for item in again["resolved"]], ["deleted"], again)
        self.assertEqual(len(self.open_ids(again)), 1)

    def test_a_run_over_few_sites_is_labeled_weak(self):
        self.begin()
        report = self.mutants("--path", "app.sh", "unit")
        self.assertEqual(report["sites"], {
            "mutated": 2, "killed": 0, "survived": 2, "failed_to_build": 0}, report)
        self.assertEqual(report["weak"], "weak: 2 sites")

    def test_the_minimum_is_the_repositorys_to_set(self):
        self.begin(extra="[mutants]\nmin_sites = 2\n")
        self.assertNotIn("weak", self.mutants("--path", "app.sh", "unit"))


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class ExampleTests(Quality):
    CASES = "input,double\n1,2\n2,4\n"
    # Only the first row is checked: the second example checks nothing.
    SCRIPT = "awk -F, 'NR == 2 && $2 != $1 * 2 { bad = 1 } END { exit bad }' cases.csv\n"

    def test_an_example_whose_expected_value_can_change_and_still_pass_is_reported(self):
        self.commit(policy([UNIT], required=["unit"]),
                    files={"cases.csv": self.CASES, "test.sh": self.SCRIPT})
        self.start()
        added = self.cli(
            "criterion", "add", "--store", self.fixture.store, "--id", "doubles", "--check", "unit",
            "--examples", "cases.csv", "--examples-format", "csv", "--expect", "double",
            "doubling is exact")
        self.assertEqual(json.loads(added.stdout)["disposition"], "criterion_recorded", added.stdout)
        report = self.mutants("--examples", "doubles")
        self.assertEqual([item["row"] for item in report["checked"]], [2], report)
        self.assertEqual([item["row"] for item in report["unchecked"]], [3], report)
        self.assertEqual(report["unchecked"][0]["criterion"], "doubles")


class AdapterTests(Quality):
    def delivery_blockers(self, subject):
        evidence = self.fixture.request(request(
            "inspect", run_id=self.run_id, delivery_subject=subject))["evidence"]
        return {item["requirement"]: item["reason"] for item in evidence["blockers"]}

    def candidate(self, path, text):
        self.write(path, text)
        self.fixture.git("add", "-A")
        tree = self.fixture.git("write-tree")
        return self.fixture.git("commit-tree", tree, "-p", "HEAD", "-m", "change")

    def begin(self):
        self.commit(
            lever_policy([GUARDED, DRIVER], extra='[quality]\nadapters = ["src/**"]\n'),
            files=LEVER_FILES, branch="task/adapter")
        self.run_id = self.start()

    def test_an_adapter_change_without_an_application_check_is_named_at_delivery(self):
        self.begin()
        self.criterion("guarded", "guard", None)
        commit = self.candidate("src/app.txt", "good enough\n")
        blockers = self.delivery_blockers(commit)
        self.assertEqual(blockers.get("application_check"), "adapter_unchecked", blockers)

    def test_a_criterion_proved_by_a_driver_lever_meets_it(self):
        self.begin()
        self.criterion("guarded", "guard", None)
        self.criterion("screen", "driver", None)
        commit = self.candidate("src/app.txt", "good enough\n")
        self.assertNotIn("application_check", self.delivery_blockers(commit))

    def test_a_change_outside_the_adapters_needs_no_application_check(self):
        self.begin()
        self.criterion("guarded", "guard", None)
        commit = self.candidate("docs/notes.txt", "more notes\n")
        self.assertNotIn("application_check", self.delivery_blockers(commit))


def refs(fixture):
    return fixture.git("for-each-ref", "--format=%(refname) %(objectname)")


class Restored:
    """What a bundle holds, read with the native command that restores it."""

    def restore(self, fixture, bundle, branch):
        self.assertTrue(os.path.isfile(bundle["file"]), bundle)
        self.assertEqual(bundle["restore"], f"git fetch {bundle['file']} HEAD:BRANCH")
        fixture.git("fetch", "-q", bundle["file"], f"HEAD:refs/heads/{branch}")
        self.assertEqual(fixture.git("rev-parse", branch), bundle["head"])
        self.assertTrue(bundle["base"])


class NodeBundleTests(GraphCase, Restored):
    def test_a_retired_node_leaves_a_bundle_that_git_restores_and_no_ref(self):
        self.open_run()
        git = self.fixture.git
        self.add("custom", "approach one", "--output", "entry:result", node_id="one")
        self.fire("one")
        commit = self.commit_of(self.fixture.tree({"src/lib.rs": "fn a() { tried(); }\n"}))
        git("update-ref", "refs/heads/work-one", commit)
        before = refs(self.fixture)
        failed = self.graph("fail", "one", "the premise was wrong", "--branch", "work-one")
        self.assertEqual(failed["disposition"], "graph_changed", failed)
        self.assertEqual(refs(self.fixture), before, "bundling adds no ref")
        bundle = self.nodes()["one"]["bundle"]
        self.assertEqual(bundle["head"], commit, bundle)
        self.assertEqual(bundle["reason"], "the premise was wrong")
        self.restore(self.fixture, bundle, "restored-one")
        self.assertIn("tried()", git("show", "restored-one:src/lib.rs"))


class ArenaBundleTests(ArenaBase, Restored):
    def test_a_losing_arena_branch_leaves_a_bundle_that_git_restores_and_no_ref(self):
        self.two_passing_arms()
        for arm, info in self.arms.items():
            self.fixture.git("update-ref", f"refs/heads/work-{arm}", info["commit"])
        self.judge({"cache-first": 5, "stream-first": 2})
        before = refs(self.fixture)
        decided = json.loads(self.fixture.cli(
            "arena", "decide", "--store", self.fixture.store, "--run", self.run_id,
            "--experiment", self.experiment, "--arm", "cache-first").stdout)
        self.assertEqual(decided["disposition"], "arena", decided)
        self.assertEqual(refs(self.fixture), before, "bundling adds no ref")
        arms = {arm["arm"]: arm for arm in self.status()["arms"]}
        self.assertNotIn("bundle", arms["cache-first"])
        bundle = arms["stream-first"]["bundle"]
        self.assertEqual(bundle["head"], self.arms["stream-first"]["commit"])
        self.assertTrue(bundle["subject"].endswith("/stream-first"), bundle)
        self.restore(self.fixture, bundle, "restored-arm")
        self.assertEqual(self.fixture.git("rev-parse", "restored-arm^{tree}"),
                         self.arms["stream-first"]["tree"])


if __name__ == "__main__":
    unittest.main()
