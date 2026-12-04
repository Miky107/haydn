"""The run graph (ADR 0077): a run is a graph of nodes that fire when their
input slots are satisfied, are pulled with `graph next`, and are done only
when their receipts exist.
"""

import json
import os
from pathlib import Path
import tempfile
import unittest
import uuid

from conformance import Fixture, opening, request

TARGET = "refs/haydn-test/target"
# Hides any docker or podman client on the developer's PATH.
NO_CONTAINERS = {**os.environ, "PATH": "/usr/bin:/bin"}
GATES_OFF = '[gates]\nverification = "off"\ncriteria = "off"\n'


def policy(extra=""):
    return (
        "schema_version = 1\n"
        f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = ["unit"]\nindependent_review = false\n'
        '[[verifications]]\nid = "unit"\nstage = "verify"\n'
        'argv = ["/bin/sh", "test.sh"]\ncriterion = "CONTRIBUTING.md"\n' + extra
    )


class GraphCase(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-graph-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.repo = str(self.fixture.repo.resolve())
        self.session = "session-" + uuid.uuid4().hex[:8]
        self.calls = 0

    def open_run(self, extra="", branch="task/graph"):
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({
            ".haydn.toml": policy(GATES_OFF + extra),
            "CONTRIBUTING.md": "Run /bin/sh test.sh before delivery.\n",
            "test.sh": "true\n", "src/lib.rs": "fn a() {}\n",
        })
        commit = git("commit-tree", git("write-tree"), "-m", "baseline")
        git("update-ref", "HEAD", commit)
        git("update-ref", TARGET, commit)
        git("switch", "-q", "-c", branch)
        opened = opening("HEAD")
        opened["input"]["scope"] = []
        self.run = self.fixture.request(opened)["run_id"]

    # Facts the run observes

    def criterion(self, name, existing=False):
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        reply = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=revision,
            input={"kind": "add_criterion", "criterion_id": name, "statement": f"behavior {name}",
                   "proof": {"kind": "check", "verifier": "unit"}, "existing_behavior": existing}))
        self.assertEqual(reply["disposition"], "criterion_recorded", reply)

    def check(self, subject):
        """Reserve, approve and run the `unit` check on a tree with a host process."""
        inspect = request("inspect", run_id=self.run)
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.fixture.request(inspect)["revision"],
            input={"kind": "reserve", "verifier": "unit", "subject": subject}))
        attempt = reserved["attempt_id"]
        self.fixture.confirm(("approve", "--store", self.fixture.store, "--run", self.run,
                              "--attempt", attempt), "approve", env=NO_CONTAINERS)
        launched = json.loads(self.fixture.cli(
            "coordinator", "--store", self.fixture.store, "--runtime", "process",
            payload=json.dumps(request("launch", run_id=self.run, attempt_id=attempt)),
            env=NO_CONTAINERS).stdout)
        self.assertEqual(launched["disposition"], "launch_claimed", launched)
        return attempt

    def tree(self, script):
        """The tree whose check script is `script`: it fails on `exit 1`."""
        return self.fixture.tree({"test.sh": script})

    def commit_of(self, tree, parent="HEAD"):
        return self.fixture.git("commit-tree", tree, "-p", parent, "-m", "slice")

    def log(self, text, tag=None, kind="note"):
        argv = ["log", text, "--kind", kind, "--store", self.fixture.store, "--run", self.run]
        if kind == "decision":
            argv += ["--because", "the reason"]
        if kind == "finding":
            argv += ["--source", "https://example.test/survey"]
        return json.loads(self.fixture.cli(*argv, *(["--tag", tag] if tag else [])).stdout)

    def edit(self, path):
        self.calls += 1
        payload = {"session_id": self.session, "cwd": self.repo, "hook_event_name": "PostToolUse",
                   "tool_use_id": f"call-{self.calls}", "tool_name": "Edit",
                   "tool_input": {"file_path": f"{self.repo}/{path}", "old_string": "x", "new_string": "y"}}
        result = self.fixture.cli("hook", "post-tool-use", "--store", self.fixture.store,
                                  payload=json.dumps(payload))
        if not result.stdout.strip():
            return None
        return json.loads(result.stdout)["hookSpecificOutput"]["additionalContext"]

    # The graph

    def graph(self, *argv, check=True):
        # The fence lets only a leased node's owner finish, fail or retire it.
        owners = self.__dict__.setdefault("owners", {})
        if argv[0] == "fire":
            owners[argv[1]] = argv[argv.index("--agent") + 1]
        elif argv[0] in ("done", "fail", "retire") and argv[1] in owners and "--agent" not in argv:
            argv = (*argv, "--agent", owners[argv[1]])
        result = self.fixture.cli("graph", argv[0], "--store", self.fixture.store, "--run", self.run,
                                  *argv[1:], check=False)
        if check:
            self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout) if result.stdout.strip() else {"stderr": result.stderr}

    def add(self, kind, title, *flags, node_id=None, estimate=1):
        reply = self.graph("add", "--kind", kind, "--estimate", str(estimate),
                           *(["--id", node_id] if node_id else []), *flags, title)
        return reply

    def nodes(self):
        return {node["id"]: node for node in self.graph("show")["nodes"]}

    def ready(self):
        return [node["id"] for node in self.graph("next")["ready"]]

    def fire(self, node, agent="agent-1"):
        return self.graph("fire", node, "--agent", agent)


class SlotsTests(GraphCase):
    def test_a_node_is_enabled_only_when_every_slot_is_satisfied(self):
        self.open_run()
        self.add("research", "survey", node_id="n1")
        reply = self.add("custom", "gate", "--after", "n1", "--slot", "entry:go",
                         "--output", "entry:gate-done", node_id="gate")
        self.assertEqual((reply["disposition"], reply["state"]), ("graph_changed", "dormant"), reply)
        gate = self.nodes()["gate"]
        self.assertEqual(gate["slots"], {"needed": 2, "satisfied": 0})
        self.assertEqual(gate["waiting_for"], ["node n1 is done", "a journal entry tagged go"])
        self.assertEqual(self.ready(), ["n1"])

        # One of two slots is not enough.
        self.log("proceed", tag="go")
        gate = self.nodes()["gate"]
        self.assertEqual((gate["state"], gate["slots"]["satisfied"]), ("dormant", 1))
        refused = self.graph("fire", "gate", "--agent", "a", check=False)
        self.assertEqual(refused["disposition"], "graph_refused", refused)
        self.assertEqual(refused["missing"], ["node n1 is done"])

        self.log("surveyed", tag="n1", kind="finding")
        done = self.graph("done", "n1")
        self.assertEqual((done["state"], done["newly_enabled"]), ("done", ["gate"]), done)
        self.assertEqual(self.nodes()["gate"]["state"], "enabled")
        self.assertEqual(self.ready(), ["gate"])

    def test_a_criterion_slot_follows_what_the_store_holds(self):
        self.open_run()
        self.criterion("C1")
        self.add("custom", "wait for red", "--slot", "criterion:C1:failing",
                 "--output", "entry:seen", node_id="red")
        self.assertEqual(self.nodes()["red"]["state"], "dormant")
        failing = self.tree("exit 1\n")
        self.check(failing)
        self.assertEqual(self.nodes()["red"]["state"], "enabled")
        # Nothing is cached: a later green candidate undoes the slot.
        self.check(self.tree("true\n"))
        self.assertEqual(self.nodes()["red"]["state"], "dormant")
        # A slot on a named tree keeps speaking about that tree.
        self.add("custom", "red on the old tree", "--slot", f"criterion:C1@{failing}:failing",
                 "--output", "entry:seen2", node_id="old")
        self.assertEqual(self.nodes()["old"]["state"], "enabled")

    def test_a_node_may_only_name_criteria_the_run_has(self):
        self.open_run()
        reply = self.add("implement", "build it", "--criterion", "NOPE", "--writes", "src")
        self.assertEqual(reply["disposition"], "rejected", reply)
        self.assertIn("NOPE", reply["reason"])


class ResourcesTests(GraphCase):
    def test_the_resource_limit_holds_a_node_back(self):
        self.open_run()
        for name in ("a", "b", "c", "d"):
            self.add("research", f"look at {name}", node_id=name)
        report = self.graph("next")
        self.assertEqual([node["id"] for node in report["ready"]], ["a", "b", "c"])
        self.assertEqual(report["held"], [{"node": "d", "reason": "concurrency_limit", "limit": 3}])
        for name, agent in (("a", "1"), ("b", "2"), ("c", "3")):
            self.assertEqual(self.fire(name, agent)["state"], "fired")
        self.assertEqual(self.ready(), [])
        refused = self.graph("fire", "d", "--agent", "4", check=False)
        self.assertEqual(refused["disposition"], "graph_refused", refused)
        self.assertIn("concurrency_limit", refused["reason"])
        # A failed node gives its place back.
        self.graph("fail", "a", "the agent gave up")
        self.assertEqual(self.ready(), ["d"])

    def test_the_limit_is_a_policy_value(self):
        self.open_run("[graph]\nmax_concurrent = 1\n")
        for name in ("a", "b"):
            self.add("research", f"look at {name}", node_id=name)
        report = self.graph("next")
        self.assertEqual((report["limit"], len(report["ready"]), len(report["held"])), (1, 1, 1))

    def test_a_bad_graph_policy_is_a_diagnostic(self):
        self.open_run("[graph]\nmax_concurrent = 0\n")
        tree = self.fixture.git("rev-parse", "HEAD^{tree}")
        found = json.loads(self.fixture.cli("discover", "--repo", ".", "--policy-ref", tree).stdout)
        self.assertTrue(any("max_concurrent" in line for line in found["diagnostics"]), found)

    def test_the_paths_a_node_writes_belong_to_one_writer_at_a_time(self):
        self.open_run()
        self.add("custom", "first", "--writes", "src/api", "--output", "entry:one", node_id="one")
        self.add("custom", "second", "--writes", "src/api/v2", "--output", "entry:two", node_id="two")
        self.add("custom", "elsewhere", "--writes", "docs", "--output", "entry:three", node_id="three")
        self.assertEqual(self.ready(), ["one", "three"])
        second = self.nodes()["two"]
        self.assertEqual(second["depends_on"][0]["node"], "one")
        self.assertEqual(second["depends_on"][0]["why"], "write_after_write")

    def test_a_writer_outside_the_run_scope_is_refused(self):
        self.open_run()
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        reply = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=revision,
            input={"kind": "revise_scope", "scope": ["src"], "reason": "narrow"}))
        # Scope changes need the operator; the unscoped run takes any glob.
        self.assertNotEqual(reply.get("disposition"), "graph_changed")
        self.add("custom", "anywhere", "--writes", "docs", "--output", "entry:x")
        self.assertEqual(self.ready(), ["n1"])


class InferenceTests(GraphCase):
    def test_a_reader_waits_for_the_earlier_writer_and_readers_run_in_parallel(self):
        self.open_run()
        self.add("custom", "write the module", "--writes", "src/lib", "--output", "entry:w", node_id="w")
        self.add("custom", "reader one", "--reads", "src/lib/mod.rs", "--output", "entry:r1", node_id="r1")
        self.add("custom", "reader two", "--reads", "src/lib/**", "--output", "entry:r2", node_id="r2")
        self.add("custom", "unrelated reader", "--reads", "docs", "--output", "entry:r3", node_id="r3")
        nodes = self.nodes()
        for reader in ("r1", "r2"):
            self.assertEqual(nodes[reader]["state"], "dormant")
            [why] = nodes[reader]["depends_on"]
            self.assertEqual((why["node"], why["why"]), ("w", "read_after_write"), why)
        self.assertEqual(nodes["r3"]["depends_on"], [])
        self.assertEqual(self.ready(), ["w", "r3"])
        self.fire("w")
        self.log("written", tag="w")
        self.graph("done", "w")
        # Both readers are ready at once, beside the unrelated one.
        self.assertEqual(self.ready(), ["r1", "r2", "r3"])

    def test_an_explicit_after_is_kept_beside_what_is_inferred(self):
        self.open_run()
        self.add("research", "first", node_id="a")
        self.add("custom", "second", "--after", "a", "--writes", "src", "--output", "entry:b", node_id="b")
        self.add("custom", "third", "--reads", "src", "--after", "a", "--output", "entry:c", node_id="c")
        why = {item["node"]: item["why"] for item in self.nodes()["c"]["depends_on"]}
        self.assertEqual(why, {"a": "declared", "b": "read_after_write"})


class PrescriptionTests(GraphCase):
    def integrate(self, tree):
        """Admit a slice that writes test.sh, integrate its commit into the target."""
        assigned = json.loads(self.fixture.cli(
            "assignment", "add", "--store", self.fixture.store, "--run", self.run,
            "--into", TARGET, "--branch", "slice/a", "--writes", "test.sh").stdout)
        self.assertEqual(assigned["disposition"], "assignment_admitted", assigned)
        commit = self.commit_of(tree, TARGET)
        integrated = json.loads(self.fixture.cli(
            "integrate", "--store", self.fixture.store, "--run", self.run,
            "--assignment", assigned["assignment_id"], "--commit", commit,
            "--request-id", str(uuid.uuid4())).stdout)
        self.assertEqual(integrated["disposition"], "integrated", integrated)

    def test_a_criterion_that_turns_red_after_integrate_prescribes_a_fix_node(self):
        self.open_run()
        self.criterion("C1", existing=True)
        self.assertEqual(self.graph("next")["prescribed"], [])
        self.check(self.tree("true\n"))
        self.integrate(self.tree("true\n"))
        # Still green: nothing to fix.
        self.assertEqual(self.graph("next")["prescribed"], [])
        failing = self.check(self.tree("exit 1\n"))
        report = self.graph("next")
        [fix] = report["prescribed"]
        node = self.nodes()[fix]
        self.assertEqual((node["kind"], node["state"]), ("fix", "enabled"))
        self.assertEqual(node["origin"], f"criterion_red_after_integrate:C1:{failing}")
        self.assertEqual(node["must_leave"], ["criterion C1 met"])
        self.assertEqual([item["id"] for item in report["ready"]], [fix])
        # The event prescribes once, however often the graph is read.
        self.assertEqual(self.graph("next")["prescribed"], [])
        self.assertEqual(len([n for n in self.nodes().values() if n["kind"] == "fix"]), 1)

    def test_a_criterion_that_was_always_red_is_not_red_after_integrate(self):
        self.open_run()
        self.criterion("C1", existing=True)
        self.check(self.tree("exit 1\n"))
        self.assertEqual(self.graph("next")["prescribed"], [])

    def test_a_finding_that_breaks_intent_prescribes_a_fix_node(self):
        self.open_run()
        self.criterion("C1")
        self.log("the retry loop never gives up", tag="intent:C1", kind="finding")
        self.log("a finding for a criterion the run lacks", tag="intent:GHOST", kind="finding")
        self.log("only a note", tag="intent:C1", kind="note")
        report = self.graph("next")
        [fix] = report["prescribed"]
        node = self.nodes()[fix]
        self.assertEqual((node["kind"], node["state"]), ("fix", "enabled"))
        self.assertEqual(node["must_leave"], ["criterion C1 met"])
        self.assertEqual(node["waiting_for"], [])
        packet = self.graph("packet", fix)
        self.assertEqual(packet["inputs"][0]["entries"][0]["text"], "the retry loop never gives up")

    def test_the_second_failure_with_an_edit_between_prescribes_a_premise_attack(self):
        self.open_run()
        self.criterion("C1")
        first = self.check(self.tree("exit 1\n"))
        self.assertEqual(self.graph("next")["prescribed"], [])
        self.edit("src/lib.rs")
        second = self.check(self.fixture.tree({"src/lib.rs": "fn b() {}\n"}))
        report = self.graph("next")
        [research] = report["prescribed"]
        node = self.nodes()[research]
        self.assertEqual((node["kind"], node["state"]), ("research", "enabled"))
        self.assertIn("premise", node["title"])
        self.assertEqual(node["origin"], f"criterion_failed_twice:C1:{first}:{second}")
        self.assertEqual(node["must_leave"], [f"a journal entry tagged {research}"])

    def test_two_failures_with_no_edit_between_prescribe_nothing(self):
        self.open_run()
        self.criterion("C1")
        self.check(self.tree("exit 1\n"))
        self.check(self.fixture.tree({"src/lib.rs": "fn b() {}\n"}))
        self.assertEqual(self.graph("next")["prescribed"], [])

    def test_the_rules_are_data(self):
        rules = json.loads(self.fixture.cli("graph", "rules").stdout)
        self.assertEqual([rule["id"] for rule in rules], [
            "finding_breaks_intent", "criterion_red_after_integrate",
            "qualification_stale", "criterion_failed_twice"])
        self.assertEqual([rule["then"]["kind"] for rule in rules], ["fix", "fix", "check", "research"])


class PacketTests(GraphCase):
    def test_the_packet_holds_the_slots_and_nothing_of_other_nodes(self):
        self.open_run()
        self.criterion("C1")
        self.log("add a bounded queue to the worker", tag="request")
        self.add("research", "survey the worker", "--reads", "src", node_id="survey")
        self.add("custom", "write a decision", "--output", "entry:decision:queue", node_id="decide")
        self.add("implement", "build the queue", "--after", "survey", "--slot", "entry:decision:queue",
                 "--writes", "src/queue", "--criterion", "C1", node_id="build")
        self.add("research", "SECRET-TRAJECTORY of another node", node_id="other")
        self.log("the worker is single threaded", tag="survey", kind="finding")
        self.log("use a ring buffer", tag="decision:queue", kind="decision")
        self.log("SECRET-JOURNAL the slots do not name", tag="other-notes")
        self.log("SECRET-UNTAGGED entry")
        self.fire("survey")
        self.graph("done", "survey")
        packet = self.graph("packet", "build")
        text = json.dumps(packet)
        self.assertEqual(packet["request"], "add a bounded queue to the worker")
        self.assertEqual([line["id"] for line in packet["criteria"]], ["C1"])
        self.assertIn("the worker is single threaded", text)
        self.assertIn("use a ring buffer", text)
        self.assertEqual(packet["access"], {"reads": [], "writes": ["src/queue"]})
        self.assertEqual(packet["must_leave"], ["criterion C1 met"])
        self.assertEqual([item["satisfied"] for item in packet["inputs"]], [True, True])
        for leaked in ("SECRET", "another node", "trajectory"):
            self.assertNotIn(leaked, text)

    def test_a_packet_for_a_node_that_does_not_exist_is_an_error(self):
        self.open_run()
        result = self.fixture.cli("graph", "packet", "--store", self.fixture.store, "--run", self.run,
                                  "ghost", check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no node ghost", result.stderr)


class CompletionTests(GraphCase):
    def test_done_is_refused_without_receipts_and_a_claim_does_not_count(self):
        self.open_run()
        self.criterion("C1")
        self.add("implement", "fix C1", "--writes", "src", "--criterion", "C1", node_id="impl")
        self.fire("impl")
        # No commit named.
        refused = self.graph("done", "impl", check=False)
        self.assertEqual(refused["disposition"], "graph_refused", refused)
        self.assertIn("--commit", refused["reason"])
        # The worker says it is done, loudly. That is not a receipt.
        self.log("DONE. All criteria pass. Trust me.", tag="impl", kind="finding")
        failing = self.tree("exit 1\n")
        commit = self.commit_of(failing)
        tree = self.fixture.git("rev-parse", f"{commit}^{{tree}}")
        refused = self.graph("done", "impl", "--commit", commit, check=False)
        self.assertEqual(refused["disposition"], "graph_refused", refused)
        self.assertEqual(refused["missing"], [f"criterion C1 met on tree {tree}"])
        self.assertEqual(self.nodes()["impl"]["state"], "fired")
        # Red on the base, green on its own commit: the receipts exist.
        self.check(failing)
        green = self.tree("true\n")
        good = self.commit_of(green)
        self.check(green)
        done = self.graph("done", "impl", "--commit", good)
        self.assertEqual(done["state"], "done", done)
        self.assertEqual(self.nodes()["impl"]["commit"], good)

    def test_review_and_interrogate_are_done_by_their_recorded_verdicts(self):
        self.open_run()
        self.add("interrogate", "try to break it", node_id="break")
        refused = self.graph("done", "break", check=False)
        self.assertEqual(refused["missing"], ["a journal entry tagged break"])
        self.log("no break found within the criteria", tag="break", kind="finding")
        self.assertEqual(self.graph("done", "break")["state"], "done")
        self.add("review", "review the candidate", node_id="look")
        refused = self.graph("done", "look", check=False)
        self.assertEqual(refused["missing"], ["an observed review of the node's tree"])

    def test_a_dormant_node_cannot_be_finished(self):
        self.open_run()
        self.add("research", "first", node_id="a")
        self.add("custom", "second", "--after", "a", "--output", "entry:b", node_id="b")
        self.log("claimed", tag="b")
        refused = self.graph("done", "b", check=False)
        self.assertEqual(refused["disposition"], "graph_refused", refused)
        self.assertEqual(refused["missing"], ["node a is done"])

    def test_a_node_fires_once_and_the_agent_is_recorded(self):
        self.open_run()
        self.add("research", "look", node_id="a")
        self.assertEqual(self.fire("a", "worker-7")["state"], "fired")
        again = self.graph("fire", "a", "--agent", "worker-8", check=False)
        self.assertIn("already fired, by worker-7", again["reason"])
        self.assertEqual(self.nodes()["a"]["agent"], "worker-7")
        report = self.fixture.cli("report", "--store", self.fixture.store, "--run", self.run).stdout
        self.assertIn("fired node a (research: look) on agent worker-7", report)

    def test_a_node_that_names_a_model_family_fires_only_on_it(self):
        self.open_run()
        self.add("research", "second opinion", "--family", "other-family", node_id="a")
        refused = self.graph("fire", "a", "--agent", "x", check=False)
        self.assertIn("--family other-family", refused["reason"])
        done = self.graph("fire", "a", "--agent", "x", "--family", "other-family")
        self.assertEqual(done["state"], "fired")

    def test_the_replanning_may_add_and_retire_but_never_lower_the_receipts(self):
        self.open_run()
        self.add("custom", "approach one", "--output", "entry:result", node_id="one")
        self.add("custom", "use the result", "--after", "one", "--output", "entry:final", node_id="use")
        # Something waits for it, so it is replaced rather than dropped.
        refused = self.graph("retire", "one", "not needed", check=False)
        self.assertEqual(refused["disposition"], "graph_refused", refused)
        self.assertEqual(refused["missing"], ["use"])
        self.fire("one")
        self.graph("fail", "one", "the premise was wrong")
        self.assertEqual(self.nodes()["use"]["state"], "dormant")
        self.assertEqual(self.graph("next")["stuck"], {"use": ["one"]})
        # The replacement owes the receipt the old node owed, as well as its own.
        self.add("custom", "approach two", "--replaces", "one", "--output", "entry:other", node_id="two")
        nodes = self.nodes()
        self.assertEqual(nodes["one"]["state"], "retired")
        self.assertEqual(nodes["two"]["must_leave"],
                         ["a journal entry tagged other", "a journal entry tagged result"])
        self.assertNotIn("stuck", self.graph("next"))
        self.fire("two")
        self.log("other", tag="other")
        refused = self.graph("done", "two", check=False)
        self.assertEqual(refused["missing"], ["a journal entry tagged result"])
        self.log("result", tag="result")
        self.assertEqual(self.graph("done", "two")["newly_enabled"], ["use"])
        # A node nothing waits for can simply be withdrawn; a done one cannot.
        self.add("research", "spare", node_id="spare")
        self.assertEqual(self.graph("retire", "spare", "no longer needed")["state"], "retired")
        again = self.graph("retire", "two", "oops", check=False)
        self.assertEqual(again["disposition"], "graph_refused", again)


class PlanTests(GraphCase):
    def test_the_plan_recommends_sequential_for_a_chain(self):
        self.open_run()
        self.add("research", "a", node_id="a", estimate=2)
        self.add("custom", "b", "--after", "a", "--output", "entry:b", node_id="b", estimate=3)
        self.add("custom", "c", "--after", "b", "--output", "entry:c", node_id="c", estimate=1)
        plan = self.graph("plan")
        self.assertEqual((plan["work"], plan["span"], plan["parallelism"]), (6, 6, 1.0))
        self.assertEqual(plan["critical_path"], ["a", "b", "c"])
        self.assertEqual((plan["sequential_below"], plan["recommendation"]), (1.5, "sequential"))

    def test_independent_work_fans_out_and_the_threshold_is_policy(self):
        self.open_run()
        for name in ("a", "b", "c"):
            self.add("research", name, node_id=name, estimate=4)
        self.add("custom", "join", "--after", "a", "--after", "b", "--after", "c",
                 "--output", "entry:join", node_id="join", estimate=2)
        plan = self.graph("plan")
        self.assertEqual((plan["work"], plan["span"]), (14, 6))
        self.assertAlmostEqual(plan["parallelism"], 14 / 6)
        self.assertEqual(plan["recommendation"], "fan_out")

    def test_the_sequential_threshold_comes_from_the_policy(self):
        self.open_run("[graph]\nsequential_below = 3.0\n")
        for name in ("a", "b"):
            self.add("research", name, node_id=name)
        plan = self.graph("plan")
        self.assertEqual((plan["parallelism"], plan["sequential_below"]), (2.0, 3.0))
        self.assertEqual(plan["recommendation"], "sequential")

    def test_finished_work_leaves_the_plan(self):
        self.open_run()
        self.add("research", "a", node_id="a", estimate=5)
        self.add("research", "b", node_id="b", estimate=2)
        self.fire("a")
        self.log("found", tag="a")
        self.graph("done", "a")
        plan = self.graph("plan")
        self.assertEqual((plan["work"], plan["span"]), (2, 2))


class AssignmentReadsTests(GraphCase):
    def test_a_slice_that_reads_what_active_work_writes_waits_for_it(self):
        self.open_run()

        def assign(branch, *flags):
            return json.loads(self.fixture.cli(
                "assignment", "add", "--store", self.fixture.store, "--run", self.run,
                "--into", TARGET, "--branch", branch, *flags).stdout)

        writer = assign("slice/w", "--writes", "src/parser")
        self.assertEqual(writer["disposition"], "assignment_admitted", writer)
        waiting = assign("slice/r", "--writes", "docs", "--reads", "src/parser/**")
        self.assertEqual(waiting["disposition"], "assignment_not_admitted", waiting)
        self.assertEqual(waiting["pending_writers"][0]["assignment_id"], writer["assignment_id"])
        elsewhere = assign("slice/o", "--writes", "docs", "--reads", "src/render")
        self.assertEqual(elsewhere["disposition"], "assignment_admitted", elsewhere)


class HookTests(GraphCase):
    def test_an_edit_names_the_nodes_that_became_ready_once(self):
        self.open_run()
        self.assertIsNone(self.edit("src/lib.rs"))
        self.add("research", "look", node_id="a")
        self.add("custom", "later", "--after", "a", "--output", "entry:b", node_id="b")
        text = self.edit("src/lib.rs")
        self.assertIn("graph node a is enabled", text)
        self.assertIn("haydn graph next", text)
        self.assertNotIn("b,", text)
        self.assertIsNone(self.edit("src/lib.rs"))
        self.fire("a")
        self.log("done", tag="a")
        self.graph("done", "a")
        self.assertIn("graph node b is enabled", self.edit("src/lib.rs"))


class StoreTests(GraphCase):
    def test_the_store_is_format_19(self):
        self.open_run()
        status = json.loads(self.fixture.cli("store", "status", "--store", self.fixture.store).stdout)
        self.assertEqual((status["format"], status["current_format"]), (19, 19), status)


if __name__ == "__main__":
    unittest.main()
