"""Planning (ADR 0100): a plan shows where it is unclear, orders interface
changes safely, checks its vocabulary and architecture as data, and is read
cold before it is handed off.
"""

import json
import os
from pathlib import Path
import tempfile
import unittest
import uuid

from conformance import Fixture, opening, request
from run_graph import GATES_OFF, TARGET, policy


class PlanningCase(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-planning-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.repo = str(self.fixture.repo.resolve())
        # The fixture gives each case a Haydn home of its own, where the
        # glossary lives too.
        self.env = {}
        self.session = "session-" + uuid.uuid4().hex[:8]

    def cli(self, *argv, check=True, payload=None):
        return self.fixture.cli(*argv, check=check, payload=payload, env=self.env)

    def open_run(self, kind=None, extra="", branch="task/planning", gates=GATES_OFF):
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({
            ".haydn.toml": policy(gates + extra),
            "CONTRIBUTING.md": "Run /bin/sh test.sh before delivery.\n",
            "test.sh": "true\n", "src/lib.rs": "fn a() {}\n",
        })
        commit = git("commit-tree", git("write-tree"), "-m", "baseline")
        git("update-ref", "HEAD", commit)
        git("update-ref", TARGET, commit)
        git("switch", "-q", "-c", branch)
        opened = opening("HEAD")
        opened["input"]["scope"] = []
        if kind:
            opened["input"]["work_kind"] = kind
        self.run = self.fixture.request(opened)["run_id"]

    def graph(self, *argv, check=True):
        result = self.cli("graph", argv[0], "--store", self.fixture.store, "--run", self.run,
                          *argv[1:], check=False)
        if check:
            self.assertEqual(result.returncode, 0, result.stderr)
        if not result.stdout.strip():
            return {"stderr": result.stderr}
        return json.loads(result.stdout)

    def add(self, kind, title, *flags, node_id, estimate=1):
        return self.graph("add", "--kind", kind, "--estimate", str(estimate),
                          "--id", node_id, *flags, title)

    def nodes(self):
        return {node["id"]: node for node in self.graph("show")["nodes"]}

    def criterion(self, name, statement=None, check=False):
        return self.cli(
            "criterion", "add", "--store", self.fixture.store, "--run", self.run,
            "--id", name, "--check", "unit", statement or f"behavior {name}", check=check)

    def log_file(self, name, text):
        path = self.folder / name
        path.write_text(text, encoding="utf-8")
        return str(path)


class GlossaryTests(PlanningCase):
    def test_an_avoid_alias_warns_in_a_criterion_and_does_not_block(self):
        self.open_run()
        self.cli("glossary", "add", "workspace", "--definition", "A checkout and its run state.",
                 "--avoid", "project", "--avoid", "work tree")
        # The glossary is a file of the project's home, never of the repository.
        self.assertTrue((self.fixture.home() / "glossary.toml").exists())
        self.assertFalse((Path(self.repo) / "glossary.toml").exists())
        shown = json.loads(self.cli("glossary", "show").stdout)
        self.assertEqual(shown["term"][0]["avoid"], ["project", "work tree"])
        warned = self.criterion("A1", "The Project opens in a fresh work tree")
        self.assertEqual(warned.returncode, 0, warned.stderr)
        self.assertIn('"project" is an avoided alias; use "workspace"', warned.stderr)
        self.assertIn('"work tree" is an avoided alias; use "workspace"', warned.stderr)
        self.assertEqual(json.loads(warned.stdout)["disposition"], "criterion_recorded")
        quiet = self.criterion("A2", "The workspace opens")
        self.assertNotIn("glossary", quiet.stderr)

    def test_the_other_texts_a_run_writes_warn_the_same_way(self):
        self.open_run()
        self.cli("glossary", "add", "workspace", "--definition", "d", "--avoid", "project")
        node = self.cli("graph", "add", "--store", self.fixture.store, "--run", self.run,
                        "--kind", "decision", "--estimate", "1", "--id", "d1", "Which project?")
        self.assertIn("use \"workspace\"", node.stderr)
        logged = self.cli("log", "use the project", "--kind", "decision", "--because", "simple",
                          "--store", self.fixture.store, "--run", self.run)
        self.assertIn("use \"workspace\"", logged.stderr)
        # A commit message, through the host's hook, is advised and let through.
        payload = json.dumps({
            "session_id": self.session, "cwd": self.repo, "hook_event_name": "PreToolUse",
            "tool_use_id": "call-1", "tool_name": "Bash",
            "tool_input": {"command": "git commit -m 'rename the project'"}})
        hooked = self.cli("hook", "pre-tool-use", "--store", self.fixture.store, payload=payload)
        context = json.loads(hooked.stdout)["hookSpecificOutput"]["additionalContext"]
        self.assertIn('use "workspace"', context)
        # No glossary, no warning; no alias, no warning.
        quiet = self.cli("hook", "pre-tool-use", "--store", self.fixture.store,
                         payload=payload.replace("rename the project", "rename it"))
        self.assertEqual(quiet.stdout.strip(), "")


class MigrationTests(PlanningCase):
    def step(self, kind, node):
        return self.add(kind, f"{kind} step", "--migration", "m1", "--output", f"entry:done-{node}",
                        node_id=node)

    def finish(self, node):
        self.graph("fire", node, "--agent", "a")
        self.cli("log", f"{node} finished", "--tag", f"done-{node}", "--store", self.fixture.store,
                 "--run", self.run)
        self.assertEqual(self.graph("done", node, "--agent", "a")["state"], "done")

    def test_contract_refuses_to_fire_with_a_migrate_open_and_fires_after(self):
        self.open_run()
        for node, kind in (("exp", "expand"), ("mv-a", "migrate"), ("mv-b", "migrate"),
                           ("con", "contract")):
            self.step(kind, node)
        # A migration step without its migration is refused.
        bare = self.graph("add", "--kind", "contract", "--estimate", "1", "--id", "x",
                          "--output", "entry:x", "stray", check=False)
        self.assertEqual(bare["disposition"], "rejected", bare)
        self.assertIn("migration", bare["reason"])
        # The order is expand, every migrate, then contract.
        refused = self.graph("fire", "con", "--agent", "a", check=False)
        self.assertEqual(refused["disposition"], "graph_refused", refused)
        self.assertEqual(refused["missing"],
                         ["node exp is done", "node mv-a is done", "node mv-b is done"])
        self.assertEqual({d["node"] for d in self.nodes()["con"]["depends_on"]},
                         {"exp", "mv-a", "mv-b"})
        self.assertEqual(self.nodes()["con"]["depends_on"][0]["why"], "migration")
        self.assertEqual(self.graph("fire", "mv-a", "--agent", "a", check=False)["disposition"],
                         "graph_refused")
        self.finish("exp")
        self.finish("mv-a")
        # One migrate is still open.
        refused = self.graph("fire", "con", "--agent", "a", check=False)
        self.assertEqual(refused["missing"], ["node mv-b is done"])
        self.finish("mv-b")
        self.assertEqual(self.graph("fire", "con", "--agent", "a")["state"], "fired")

    def test_a_migrate_cannot_be_retired_to_unblock_the_contract(self):
        self.open_run()
        self.step("migrate", "mv")
        self.step("contract", "con")
        refused = self.graph("retire", "mv", "gone", check=False)
        self.assertEqual(refused["disposition"], "graph_refused", refused)
        self.assertIn("con", refused["missing"])


class DecisionTests(PlanningCase):
    def decide(self, node, answer="yes", by="operator", check=True):
        return self.graph("decide", node, "--answer", answer, "--by", by, check=check)

    def next(self):
        return self.graph("next")

    def test_next_asks_only_the_frontier_and_an_answer_opens_the_children(self):
        self.open_run()
        self.add("decision", "Which store?", node_id="d1")
        self.add("decision", "Which engine?", "--parent", "d1", node_id="d2")
        self.add("decision", "Which index?", "--parent", "d1", node_id="d3")
        self.add("decision", "Which codec?", "--parent", "d2", node_id="d4")
        asked = [d["id"] for d in self.next()["decisions"]]
        self.assertEqual(asked, ["d1"])
        # A child cannot be answered before its parent.
        early = self.decide("d2", check=False)
        self.assertEqual(early["disposition"], "graph_refused", early)
        self.assertIn("frontier", early["reason"])
        self.decide("d1", "sqlite")
        self.assertEqual([d["id"] for d in self.next()["decisions"]], ["d2", "d3"])
        self.graph("decide", "d2", "--answer", "wal", "--by", "record", "--ref", "ADR-7")
        self.assertEqual(
            self.decide("d3", "btree", by="ruling", check=False)["disposition"], "rejected")
        self.graph("decide", "d3", "--answer", "btree", "--by", "ruling", "--ref", "R1")
        self.assertEqual([d["id"] for d in self.next()["decisions"]], ["d4"])
        answered = self.nodes()["d3"]["answer"]
        self.assertEqual((answered["text"], answered["by"], answered["reference"]),
                         ("btree", "ruling", "R1"))

    def test_a_node_in_fog_is_refused_and_the_plan_counts_it_as_fog(self):
        self.open_run()
        self.criterion("A1")
        self.criterion("A2")
        self.add("decision", "Which store?", node_id="d1")
        self.add("implement", "build on the store", "--after", "d1", "--criterion", "A1",
                 node_id="foggy", estimate=40)
        self.add("implement", "build the rest", "--after", "foggy", "--criterion", "A2",
                 node_id="later", estimate=40)
        self.add("research", "read the docs", node_id="clear", estimate=3)
        shown = self.nodes()
        self.assertEqual(shown["foggy"]["in_fog"], ["d1"])
        self.assertEqual(shown["later"]["in_fog"], ["d1"])
        self.assertNotIn("in_fog", shown["clear"])
        refused = self.graph("fire", "foggy", "--agent", "a", check=False)
        self.assertEqual(refused["disposition"], "graph_refused", refused)
        self.assertIn("in fog", refused["reason"])
        self.assertIn("d1", refused["reason"])
        self.assertEqual(refused["missing"], ["d1"])
        # The plan counts two nodes as fog and plans none of their work.
        planned = self.graph("plan")
        self.assertEqual((planned["clear"], planned["fog"]), (0, 2))
        self.assertEqual({found["node"] for found in planned["in_fog"]}, {"foggy", "later"})
        self.assertEqual(planned["work"], 4)  # the decision and the research, not the 80
        # Answering the decision lifts the fog.
        self.decide("d1", "sqlite")
        lifted = self.graph("plan")
        self.assertEqual((lifted["clear"], lifted["fog"]), (2, 0))
        self.assertEqual(lifted["work"], 83)
        self.assertNotIn("in_fog", self.nodes()["foggy"])
        self.assertEqual(self.graph("fire", "foggy", "--agent", "a")["nodes"], ["foggy"])


class SeamsTests(PlanningCase):
    def test_a_feature_that_moves_a_boundary_refuses_its_first_criterion_until_seams(self):
        self.open_run(kind="feature")
        state = json.loads(self.cli(
            "design", "record", "--store", self.fixture.store, "--run", self.run,
            "--moves-boundary").stdout)
        self.assertTrue(state["awaiting_seams"])
        refused = self.criterion("A1")
        reply = json.loads(refused.stdout)
        self.assertEqual(reply["disposition"], "rejected", reply)
        self.assertIn("seams", reply["reason"])
        state = json.loads(self.cli(
            "design", "record", "--store", self.fixture.store, "--run", self.run,
            "--seams", "the importer port").stdout)
        self.assertFalse(state["awaiting_seams"])
        allowed = json.loads(self.criterion("A1").stdout)
        self.assertEqual(allowed["disposition"], "criterion_recorded", allowed)

    def test_nothing_else_waits_for_seams(self):
        for kind, flags in (("feature", ("--keeps-boundaries",)), ("bugfix", ("--moves-boundary",))):
            with self.subTest(kind=kind):
                self.tearDown_run()
                self.open_run(kind=kind)
                self.cli("design", "record", "--store", self.fixture.store, "--run", self.run, *flags)
                reply = json.loads(self.criterion("A1").stdout)
                self.assertEqual(reply["disposition"], "criterion_recorded", reply)

    def tearDown_run(self):
        # Each case opens its own repository in a fresh folder.
        self.setUp()


class ArchitectureTests(PlanningCase):
    LEVELS = ('[architecture.levels]\n"src/domain/**" = 3\n"src/app/**" = 2\n"src/web/**" = 1\n')

    def check(self, flag, data, ok):
        path = self.log_file(f"{flag}.json", json.dumps(data))
        result = self.cli("design", "check", "--repo", self.repo, f"--{flag}", path, check=False)
        self.assertEqual(result.returncode, 0 if ok else 1, result.stdout + result.stderr)
        return json.loads(result.stdout)

    def test_a_proposed_upward_edge_passes_and_a_downward_one_is_flagged(self):
        self.open_run(extra=self.LEVELS)
        components = [{"name": "importer", "level": 2}]
        upward = {"components": components, "edges": [
            {"from": "src/web/**", "to": "src/domain/**"},
            {"from": "importer", "to": "src/domain/**"}]}
        report = self.check("proposed", upward, ok=True)
        self.assertEqual((report["checked"], report["violations"]), (2, []))
        downward = {"components": components, "edges": [
            {"from": "src/domain/**", "to": "importer"}]}
        report = self.check("proposed", downward, ok=False)
        self.assertEqual(report["violations"], [{
            "from": "src/domain/**", "to": "importer", "from_level": 3, "to_level": 2}])

    def test_an_emitted_edges_file_is_judged_the_same_and_names_its_tool(self):
        self.open_run(extra=self.LEVELS)
        upward = {"tool": "depgraph", "edges": [
            {"from": "src/web/page.rs", "to": "src/domain/model.rs"}]}
        self.assertEqual(self.check("emitted", upward, ok=True)["source"], "tool depgraph")
        downward = {"tool": "depgraph", "edges": [
            {"from": "src/domain/model.rs", "to": "src/web/page.rs"}]}
        report = self.check("emitted", downward, ok=False)
        self.assertEqual(report["violations"][0]["to"], "src/web/page.rs")
        # Edges with no tool are not something Haydn will judge.
        path = self.log_file("anonymous.json", json.dumps({"tool": "", "edges": []}))
        refused = self.cli("design", "check", "--repo", self.repo, "--emitted", path, check=False)
        self.assertNotEqual(refused.returncode, 0)


class ColdReadTests(PlanningCase):
    TICKET = "## Outcome\nA1: the list is sorted.\nA2: errors name the file.\n"

    def setUp(self):
        super().setUp()
        self.ticket = self.log_file("ticket.md", self.TICKET)

    def read(self, criteria):
        path = self.log_file("returned.json", json.dumps({"build": "a sorted list", "criteria": criteria}))
        return json.loads(self.cli(
            "coldread", "record", "--store", self.fixture.store, "--run", self.run,
            self.ticket, path).stdout)

    def handoff(self, *flags):
        result = self.cli("coldread", "handoff", "--store", self.fixture.store, "--run", self.run,
                          *flags, self.ticket, check=False)
        return result.returncode, json.loads(result.stdout)

    def feature_with_criteria(self):
        self.open_run(kind="feature")
        self.criterion("A1", "the list is sorted")
        self.criterion("A2", "errors name the file")

    def test_a_cold_read_missing_a_criterion_holds_the_handoff_until_it_is_resolved(self):
        self.feature_with_criteria()
        packet = json.loads(self.cli("coldread", "prepare", "--store", self.fixture.store,
                                     "--run", self.run, self.ticket).stdout)
        self.assertTrue(packet["required"])
        self.assertTrue(packet["packet"]["brief"].startswith("haydn-packet sha256:"))
        self.assertEqual(packet["packet"]["document"], self.TICKET)
        # No read yet: the handoff waits.
        code, held = self.handoff()
        self.assertEqual(code, 1)
        self.assertIn("no cold read", held["reason"])
        # The reader found one criterion, reworded, and invented another.
        recorded = self.read([{"id": "A1", "statement": "the list is sorted by name"},
                              {"id": "A9", "statement": "extra"}])
        keys = [(d["difference"], d["id"]) for d in recorded["differences"]]
        self.assertEqual(keys, [("reworded", "A1"), ("missing", "A2"), ("extra", "A9")])
        self.assertEqual(recorded["packet"], packet["packet"]["brief"].split()[1])
        code, held = self.handoff()
        self.assertEqual(code, 1)
        self.assertEqual(held["unresolved"], ["reworded:A1", "missing:A2", "extra:A9"])
        # Changing the document changes its hash: the old read no longer counts.
        Path(self.ticket).write_text(self.TICKET + "A3: more.\n")
        self.assertIn("no cold read", self.handoff()[1]["reason"])
        Path(self.ticket).write_text(self.TICKET)
        # A ruling needs the user's words since the read.
        refused = self.cli("coldread", "rule", "--store", self.fixture.store, "--run", self.run,
                           "--difference", "1", self.ticket, check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("no ruling", refused.stderr)
        self.cli("hook", "user-prompt-submit", "--store", self.fixture.store, payload=json.dumps({
            "session_id": self.session, "cwd": self.repo, "hook_event_name": "UserPromptSubmit",
            "prompt": "rewording is fine"}))
        self.cli("log", "--kind", "ruling", "--quote-last-user-turn", "--store", self.fixture.store,
                 "--run", self.run)
        for number in (1, 2, 3):
            self.cli("coldread", "rule", "--store", self.fixture.store, "--run", self.run,
                     "--difference", str(number), self.ticket)
        code, released = self.handoff()
        self.assertEqual((code, released["ok"]), (0, True), released)

    def test_a_clean_read_lets_the_handoff_through(self):
        self.feature_with_criteria()
        recorded = self.read([{"id": "A1", "statement": "The list is sorted."},
                              {"id": "A2", "statement": "errors name the  file"}])
        self.assertEqual(recorded["differences"], [])
        code, released = self.handoff()
        self.assertEqual((code, released["ok"], released["required"]), (0, True, True))

    def test_a_bugfix_needs_no_cold_read_but_a_spec_always_does(self):
        self.open_run(kind="bugfix")
        code, released = self.handoff()
        self.assertEqual((code, released["ok"], released["required"]), (0, True, False))
        code, held = self.handoff("--spec")
        self.assertEqual((code, held["required"]), (1, True))


class DeliveryTests(PlanningCase):
    """The cold read holds delivery for work that came from a document."""

    TICKET = ("## Outcome\nA sorted list.\n## Current behavior\nUnsorted.\n## Scope\nsrc\n"
              "## Acceptance criteria\n"
              "- A1: the list is sorted. Proof: check unit\n"
              "- A2: errors name the file. Proof: check unit\n"
              "## Blocked by\nNothing.\n## Decisions and risks\nNone.\n")

    def open_run(self, kind=None):
        # The criteria gate stays on: delivery is what is under test.
        super().open_run(kind=kind, gates='[gates]\nverification = "off"\n')

    def cold_reads(self, subject=None):
        subject = subject or self.fixture.git("rev-parse", "HEAD^{tree}")
        handoff = json.loads(self.cli(
            "handoff", "--store", self.fixture.store, "--repo", self.repo, "--run", self.run,
            "--subject", subject).stdout)
        return [item for item in handoff["delivery"]["evidence"]["blockers"]
                if item["requirement"].startswith("kind:cold_read:")]

    def import_ticket(self):
        self.ticket = self.log_file("ticket.md", self.TICKET)
        self.import_ticket_file()

    def import_ticket_file(self):
        imported = self.cli("criterion", "import", "--store", self.fixture.store,
                            "--run", self.run, self.ticket, check=False)
        self.assertEqual(imported.returncode, 0, imported.stdout + imported.stderr)

    def read(self, criteria):
        path = self.log_file("returned.json", json.dumps({"build": "x", "criteria": criteria}))
        self.cli("coldread", "record", "--store", self.fixture.store, "--run", self.run,
                 self.ticket, path)

    def test_a_feature_that_imported_a_ticket_is_refused_until_it_is_read_cold(self):
        self.open_run(kind="feature")
        self.import_ticket()
        held = self.cold_reads()
        self.assertEqual([item["reason"] for item in held], ["cold_read_missing"])
        self.assertIn("haydn coldread prepare", held[0]["hint"])
        # A read that missed a criterion still holds delivery, and names the way out.
        self.read([{"id": "A1", "statement": "the list is sorted"}])
        held = self.cold_reads()
        self.assertEqual([item["reason"] for item in held], ["cold_read_differences"])
        self.assertIn("haydn coldread rule", held[0]["hint"])
        self.assertIn("missing:A2", held[0]["hint"])
        # The same document, read cold and found whole, lets delivery through.
        self.read([{"id": "A1", "statement": "The list is sorted"},
                   {"id": "A2", "statement": "errors name the file"}])
        self.assertEqual(self.cold_reads(), [])

    def test_a_document_edited_after_its_cold_read_holds_delivery_again(self):
        self.open_run(kind="feature")
        self.ticket = str(Path(self.repo) / "ticket.md")
        Path(self.ticket).write_text(self.TICKET, encoding="utf-8")
        self.fixture.git("add", "ticket.md")
        self.import_ticket_file()
        self.read([{"id": "A1", "statement": "The list is sorted"},
                   {"id": "A2", "statement": "errors name the file"}])
        # The candidate carries the document as it was read: nothing holds it.
        self.assertEqual(self.cold_reads(self.fixture.git("write-tree")), [])
        # Edited afterwards, the candidate's document is not what was read.
        Path(self.ticket).write_text(self.TICKET + "- A3: new. Proof: check unit\n")
        self.fixture.git("add", "ticket.md")
        held = self.cold_reads(self.fixture.git("write-tree"))
        self.assertEqual([item["reason"] for item in held], ["cold_read_changed"])
        self.assertTrue(held[0]["requirement"].startswith("kind:cold_read:"))
        self.assertIn("changed since its cold read", held[0]["hint"])
        self.assertIn("haydn coldread prepare", held[0]["hint"])
        # Putting it back, or reading the new text cold, lifts the hold.
        Path(self.ticket).write_text(self.TICKET)
        self.fixture.git("add", "ticket.md")
        self.assertEqual(self.cold_reads(self.fixture.git("write-tree")), [])

    def test_a_ticket_recorded_as_the_handoff_document_is_held_the_same_way(self):
        self.open_run(kind="feature")
        self.criterion("A1", "the list is sorted")
        self.ticket = self.log_file("ticket.md", self.TICKET)
        self.assertEqual(self.cold_reads(), [])
        self.cli("coldread", "prepare", "--store", self.fixture.store, "--run", self.run, self.ticket)
        self.assertEqual([item["reason"] for item in self.cold_reads()], ["cold_read_missing"])

    def test_a_bugfix_needs_none_for_its_ticket_but_a_spec_always_does(self):
        self.open_run(kind="bugfix")
        self.import_ticket()
        self.assertEqual(self.cold_reads(), [])
        spec = self.log_file("spec.md", "## Outcome\nx\n")
        self.cli("coldread", "prepare", "--spec", "--store", self.fixture.store, "--run", self.run, spec)
        held = self.cold_reads()
        self.assertEqual(len(held), 1)
        self.assertIn("coldread prepare --spec", held[0]["hint"])


if __name__ == "__main__":
    unittest.main()
