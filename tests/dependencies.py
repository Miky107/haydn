import json
import os
from pathlib import Path
import tempfile
import unittest

from conformance import Fixture, opening, request, schema_errors


GRAPH_SPEC = {
    "schema_version": 1,
    "provider": {"name": "fixture-build", "version": "1", "method": "configured-edges-v1",
                 "configuration": "workspace-profiles"},
    "verifier_inputs": ["graph.sh"],
}

GRAPH_SCRIPT = r"""set -eu
awk '
function finish() {
    if (!edges) printf "],\"edges\":["
    printf "]}"
}
BEGIN {
    printf "{\"schema_version\":1,\"provider\":{\"name\":\"fixture-build\",\"version\":\"1\",\"method\":\"configured-edges-v1\",\"configuration\":\"workspace-profiles\"},\"graphs\":["
}
$1 == "scope" {
    if (graphs++) { finish(); printf "," }
    printf "{\"scope\":{\"configuration\":\"%s\",\"query\":\"%s\",\"relation\":\"%s\"},\"coverage\":\"%s\",\"vertices\":[", $2, $3, $4, $5
    vertices = edges = 0
}
$1 == "vertex" {
    if (vertices++) printf ","
    printf "{\"id\":\"%s\",\"sources\":[\"%s\"]}", $2, $3
}
$1 == "edge" {
    if (!edges++) printf "],\"edges\":["
    else printf ","
    line = ($4 == "invalid" ? 999 : NR)
    printf "{\"from\":\"%s\",\"to\":\"%s\",\"path\":\"src/graph.txt\",\"span\":{\"start_byte\":%d,\"end_byte\":%d,\"start_line\":%d,\"end_line\":%d}}", $2, $3, offset, offset+length($0), line, line
}
$1 == "transition" {
    scope = "{\"configuration\":\"%s\",\"query\":\"workspace\",\"relation\":\"configured_dependency\"}"
    crossing = "{\"from\":{\"scope\":" scope ",\"vertex\":\"%s\"},\"to\":{\"scope\":" scope ",\"vertex\":\"%s\"},\"path\":\"src/graph.txt\",\"span\":{\"start_byte\":%d,\"end_byte\":%d,\"start_line\":%d,\"end_line\":%d}}"
    crossings = crossings (count++ ? "," : "") sprintf(crossing, $2, $3, $4, $5, offset, offset+length($0), NR, NR)
}
{ offset += length($0)+1 }
END {
    if (graphs) finish()
    printf "]"
    if (count) printf ",\"transitions\":[%s]", crossings
    printf "}\n"
}
' src/graph.txt
"""

GRAPH_POLICY = (
    '[[verifications]]\nid = "graph"\nstage = "verify"\n'
    'argv = ["/bin/sh", "graph.sh"]\ncriterion = "CONTRIBUTING.md#architecture"\n'
    '[verifications.dependency_report]\nschema_version = 1\nverifier_inputs = ["graph.sh"]\n'
    '[verifications.dependency_report.provider]\nname = "fixture-build"\nversion = "1"\n'
    'method = "configured-edges-v1"\nconfiguration = "workspace-profiles"\n'
)

CASE_POLICY = (
    '[[verifications]]\nid = "consumer-cases"\nstage = "verify"\n'
    'argv = ["/bin/sh", "verify.sh"]\ncriterion = "CONTRIBUTING.md#architecture"\n'
    '[verifications.case_report]\nformat = "tap13"\nverifier_inputs = ["verify.sh"]\n'
    'required_cases = ["legacy", "test-only", "unqualified", "neighbor", "ordering", "replacement"]\n'
    '[verifications.case_report.case_inputs]\n'
    'legacy = ["src/consumer.cfg", "src/graph.txt"]\ntest-only = ["src/consumer.cfg"]\n'
    'unqualified = ["src/consumer.cfg"]\nneighbor = ["src/bridge.cfg"]\n'
    'ordering = ["src/orderer.cfg"]\nreplacement = ["src/alternate.cfg", "src/graph.txt"]\n'
    '[verifications.case_report.case_configurations]\n'
    'legacy = ["production"]\ntest-only = ["test"]\nneighbor = ["production"]\n'
    'ordering = ["production"]\nreplacement = ["production"]\n'
)

CASE_SCRIPT = """set -eu
printf 'TAP version 13\\n1..6\\n'
failed=0
if test "$(cat src/consumer.cfg)" = consumer && grep -q '^edge consumer db$' src/graph.txt; then
    printf 'ok 1 - legacy\\n'
else
    printf 'not ok 1 - legacy\\n'
    failed=1
fi
printf 'ok 2 - test-only\\nok 3 - unqualified\\nok 4 - neighbor\\nok 5 - ordering\\n'
if test "$(cat src/alternate.cfg)" = alternate && grep -q '^edge alternate db$' src/graph.txt; then
    printf 'ok 6 - replacement\\n'
else
    printf 'ok 6 - replacement # SKIP provider not registered\\n'
fi
exit "$failed"
"""

CLIENT_POLICY = (
    '[[verifications]]\nid = "client-export"\nstage = "verify"\n'
    'path_prefixes = ["clients"]\nargv = ["/bin/sh", "clients/check.sh"]\n'
    'criterion = "clients/CONTRIBUTING.md#format"\n'
    '[verifications.case_report]\nformat = "tap13"\nverifier_inputs = ["clients/check.sh"]\n'
    'required_cases = ["legacy header"]\n'
    '[verifications.case_report.case_inputs]\n"legacy header" = ["clients/load.sh", "producer/header"]\n'
    '[verifications.case_report.case_configurations]\n"legacy header" = ["production"]\n'
)

CLIENT_FILES = {
    "clients/CONTRIBUTING.md": "# Format\nThe client requires the id,total header.\n",
    "clients/load.sh": 'IFS= read -r header\ntest "$header" = id,total\n',
    "clients/check.sh": (
        "set -eu\nprintf 'TAP version 13\\n1..1\\n'\n"
        "if /bin/sh clients/load.sh < producer/header; then\n"
        "    printf 'ok 1 - legacy header\\n'\n"
        "else\n    printf 'not ok 1 - legacy header\\n'\n    exit 1\nfi\n"
    ),
    "producer/header": "id,total\n",
}


def graph(configuration, edges, *, query="workspace", relation="configured_dependency", coverage="complete",
          extra_vertices=()):
    vertices = (
        ("domain", "src/domain.cfg"), ("bridge", "src/bridge.cfg"),
        ("alternate", "src/alternate.cfg"), ("db", "src/db.cfg"),
        ("consumer", "src/consumer.cfg"), ("orderer", "src/orderer.cfg"),
    ) + extra_vertices
    return (f"scope {configuration} {query} {relation} {coverage}\n"
            + "".join(f"vertex {name} {path}\n" for name, path in vertices)
            + "".join(f"edge {' '.join(pair)}\n" for pair in edges))


def rule(id, configuration, reach="transitive", *, query="workspace", exceptions="[]", transitions="[]"):
    return (
        f'[[dependency_rules]]\nid = "{id}"\nverifier = "graph"\n'
        f'criterion = "CONTRIBUTING.md#architecture"\nfrom = "domain"\nto = "db"\nreach = "{reach}"\n'
        f'except_edges = {exceptions}\ntransition_configurations = {transitions}\n'
        f'[dependency_rules.scope]\nconfiguration = "{configuration}"\nquery = "{query}"\n'
        'relation = "configured_dependency"\n'
    )


class DependencyTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-graph-")
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.files = {
            "CONTRIBUTING.md": "# Architecture\nThe domain may not depend on the database in the specified profiles.\n",
            "graph.sh": GRAPH_SCRIPT,
            **{f"src/{name}.cfg": f"{name}\n"
               for name in ("domain", "bridge", "alternate", "db", "consumer", "orderer")},
        }
        configured_vertices = (("bridge@target", "src/bridge.cfg"), ("bridge@exec", "src/bridge.cfg"))
        disconnected = [("domain", "bridge@target"), ("bridge@exec", "db")]
        self.old_graph = (
            graph("production", [("domain", "bridge"), ("bridge", "db"), ("consumer", "db")])
            + graph("test", [("domain", "bridge")])
            + graph("test", [("bridge", "db")], query="other")
            + graph("partial", [("domain", "bridge")], coverage="partial")
            + graph("new", [("domain", "bridge")])
            + graph("production", [("orderer", "db")], relation="ordering")
            + graph("isolated", [])
            + graph("configured-instances", disconnected, extra_vertices=configured_vertices)
            + graph("lost-coverage", [("domain", "bridge"), ("bridge", "db")])
        )
        self.new_graph = (
            graph("production", [("domain", "alternate"), ("alternate", "db"), ("db", "alternate")])
            + graph("test", [("domain", "bridge")])
            + graph("test", [("bridge", "db")], query="other")
            + graph("partial", [("domain", "bridge"), ("bridge", "db")], coverage="partial")
            + graph("new", [("domain", "bridge"), ("bridge", "db")])
            + graph("production", [("orderer", "db")], relation="ordering")
            + graph("isolated", [])
            + graph("configured-instances", disconnected + [("bridge@target", "bridge@exec")],
                    extra_vertices=configured_vertices)
            + graph("lost-coverage", [("domain", "bridge")], coverage="partial")
        )
        self.policy = (
            'schema_version = 1\n' + GRAPH_POLICY
            + rule("production-reach", "production")
            + rule("direct-only", "production", "direct")
            + rule("excepted", "production", exceptions='[["bridge","db"],["alternate","db"]]')
            + rule("test-workspace", "test")
            + rule("test-other-query", "test", query="other")
            + rule("partial-introduction", "partial")
            + rule("complete-introduction", "new")
            + rule("configured-instances", "configured-instances")
            + rule("lost-coverage", "lost-coverage")
        )

    def open(self, declared=True):
        files = {**self.files, "src/graph.txt": self.old_graph}
        if declared:
            files[".haydn.toml"] = self.policy
        self.baseline = self.fixture.tree(files)
        changes = {"src/graph.txt": self.new_graph, "src/db.cfg": "db changed\n"}
        if declared:
            changes[".haydn.toml"] = self.policy.replace('id = "production-reach"', 'id = "candidate-rule"')
        self.candidate = self.fixture.tree(changes)
        opened = opening(self.baseline)
        opened["input"]["scope"] = []
        self.run = self.fixture.request(opened)["run_id"]

    def compare(self, target=None, *, full=False):
        flags = ["--full"] if full else []
        result = json.loads(self.fixture.cli(
            "dependencies", "--base", self.baseline, "--candidate", target or self.candidate,
            "--run", self.run, "--store", self.fixture.store, *flags,
        ).stdout)
        schema = json.loads(self.fixture.cli("schema", "dependencies-output").stdout)
        self.assertEqual(schema_errors(result, schema), [])
        return result

    def state(self):
        return self.fixture.request(request("inspect", run_id=self.run))

    def execute(self, tree, runner, selection=None, *, outcome="command_succeeded"):
        selected = selection or {"kind": "reserve", "verifier": "graph"}
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.state()["revision"],
            input={**selected, "subject": tree},
        ))
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        attempt = reserved["attempt_id"]
        self.assertEqual(self.fixture.approve(self.run, attempt, runner)["disposition"], "approved")
        self.fixture.request(request("launch", run_id=self.run, attempt_id=attempt), runner)
        self.assertEqual(self.state()["attempts"][-1]["receipt"]["outcome"], outcome)
        return attempt

    def test_discovers_approved_rules_and_keeps_unobserved_evidence_pending(self):
        self.open()
        state = self.state()
        discover = json.loads(self.fixture.cli("discover", "--policy-ref", self.baseline).stdout)
        self.assertEqual([item["id"] for item in discover["verifications"]], ["graph"])
        self.assertEqual(len(discover["dependency_rules"]), 9)
        pending = self.compare()
        self.assertEqual(pending["disposition"], "dependency_evidence_pending")
        result, = pending["reports"]
        self.assertEqual(result["reason"], "baseline dependency receipt missing")
        self.assertEqual(result["pending_rules"], discover["dependency_rules"])
        self.assertEqual(self.state(), state)

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_rule_witnesses_scope_completeness_and_old_consumers(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        self.open()
        first = self.execute(self.baseline, runner)
        last = self.execute(self.candidate, runner)
        state = self.state()
        result = self.compare()
        self.assertEqual(result, self.compare())
        self.assertEqual(self.state(), state)
        self.assertEqual(result["disposition"], "dependency_evidence_observed")
        report, = result["reports"]
        self.assertEqual((report["before_attempt_id"], report["after_attempt_id"]), (first, last))
        observed = report["comparison"]
        by_rule = {entry["rule"]["id"]: entry for entry in observed["rules"]}
        production = by_rule["production-reach"]
        self.assertNotIn("candidate-rule", by_rule)
        self.assertEqual(production["disposition"], "existing")
        for side, intermediate, source in (
            ("before", "bridge", self.old_graph), ("after", "alternate", self.new_graph),
        ):
            path = production[side]["path"]
            self.assertEqual([(edge["from"], edge["to"]) for edge in path], [("domain", intermediate), (intermediate, "db")])
            for edge in path:
                span = edge["span"]
                self.assertEqual(source.encode()[span["start_byte"]:span["end_byte"]].decode(),
                                 f"edge {edge['from']} {edge['to']}")
        for id in ("direct-only", "excepted", "test-workspace", "test-other-query"):
            self.assertEqual(by_rule[id]["disposition"], "clear_within_reported_scope")
        self.assertEqual(by_rule["partial-introduction"]["disposition"], "introduction_unresolved")
        self.assertEqual(by_rule["partial-introduction"]["before"]["reason"], "partial_graph_coverage")
        self.assertEqual(by_rule["complete-introduction"]["disposition"], "introduced")
        instances = by_rule["configured-instances"]
        self.assertEqual(instances["before"]["status"], "clear")
        self.assertEqual(instances["disposition"], "introduced")
        self.assertEqual([edge["to"] for edge in instances["after"]["path"]],
                         ["bridge@target", "bridge@exec", "db"])
        lost = by_rule["lost-coverage"]
        self.assertEqual(lost["before"]["status"], "violation")
        self.assertEqual(lost["disposition"], "unresolved")
        self.assertEqual(lost["after"]["reason"], "partial_graph_coverage")
        graphs = {(item["scope"]["configuration"], item["scope"]["relation"]): item for item in observed["graphs"]}
        changes = graphs[("production", "configured_dependency")]
        consumers = {item["vertex"]: item for item in changes["impact"]["consumers"]}
        self.assertEqual(consumers["consumer"]["before"]["via"]["to"], "db")
        self.assertIsNone(consumers["consumer"]["after"])
        self.assertEqual(consumers["domain"]["before"]["via"]["to"], "bridge")
        self.assertEqual(consumers["domain"]["after"]["via"]["to"], "alternate")
        self.assertEqual(graphs[("production", "ordering")]["impact"]["consumers"], [])
        self.assertNotIn("before", changes)
        full = self.compare(full=True)["reports"][0]["comparison"]
        self.assertTrue(all(item.get("before") and item.get("after") for item in full["graphs"]))

        invalid = self.fixture.tree({
            "src/graph.txt": graph("production", [("domain", "db", "invalid")]),
        })
        self.execute(invalid, runner)
        failure, = self.compare(invalid)["reports"]
        self.assertEqual(failure["status"], "receipt_unavailable")
        self.assertIn("evidence span", failure["reason"])
        self.assertEqual(len(failure["pending_rules"]), 9)

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_reuses_graph_proposal_as_evidence(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        self.open(declared=False)
        selection = graph_proposal()
        before = self.execute(self.baseline, runner, selection)
        after = self.execute(self.candidate, runner, selection)
        result, = self.compare()["reports"]
        self.assertEqual((result["before_attempt_id"], result["after_attempt_id"]), (before, after))
        self.assertEqual(result["proposal_source"], "CONTRIBUTING.md")
        self.assertEqual(result["comparison"]["rules"], [])
        self.assertTrue(result["comparison"]["graphs"])

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_matches_removed_and_added_consumers_to_approved_cases(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        ordering = graph("production", [("orderer", "db")], relation="ordering")
        self.baseline = self.fixture.tree({
            **self.files,
            "src/graph.txt": graph("production", [("bridge", "consumer"), ("consumer", "db")]) + ordering,
            "verify.sh": CASE_SCRIPT,
            ".haydn.toml": 'schema_version = 1\n' + GRAPH_POLICY + CASE_POLICY,
        })
        self.candidate = self.fixture.tree({
            "src/graph.txt": graph("production", [("bridge", "consumer"), ("alternate", "db")])
                    + graph("production", [], relation="ordering"),
        })
        opened = opening(self.baseline)
        opened["input"]["scope"].append("verify.sh")
        self.run = self.fixture.request(opened)["run_id"]
        self.execute(self.baseline, runner)
        self.execute(self.candidate, runner)

        def impacts(target=None):
            comparison = self.compare(target)["reports"][0]["comparison"]
            configured, ordering = comparison["graphs"]
            self.assertEqual(ordering["scope"]["relation"], "ordering")
            self.assertEqual(ordering["impact"]["consumers"], [])
            impact = configured["impact"]
            self.assertEqual((impact["before_roots"], impact["after_roots"]), ([], []))
            return {item["vertex"]: item for item in impact["consumers"]}

        result = impacts()
        consumer = result["consumer"]
        self.assertEqual(consumer["before"]["basis"], "changed_edge_source")
        self.assertEqual(consumer["before"]["via"]["path"], "src/graph.txt")
        self.assertIsNone(consumer["after"])
        self.assertIsNone(result["alternate"]["before"])
        self.assertEqual(result["bridge"]["before"]["distance"], 2)
        self.assertEqual(result["bridge"]["before"]["via"]["to"], "consumer")
        legacy, unqualified = consumer["case_selection"]["candidates"]
        self.assertEqual((legacy["case"], legacy["profile_match"]), ("legacy", "declared_match"))
        self.assertEqual((unqualified["case"], unqualified["profile_match"]),
                         ("unqualified", "configuration_unconfirmed"))
        self.assertEqual(legacy["matched_sources"], {"before": ["src/consumer.cfg"], "after": []})
        self.assertEqual(legacy["execution"]["after"]["status"], "current_receipt_required")

        selection = {"kind": "reserve", "verifier": "consumer-cases"}
        before = self.execute(self.baseline, runner, selection)
        after = self.execute(self.candidate, runner, selection, outcome="command_failed")
        state = self.state()
        result = impacts()
        legacy = result["consumer"]["case_selection"]["candidates"][0]
        self.assertEqual(legacy["execution"], {
            "before": {"attempt_id": before, "status": "passed"},
            "after": {"attempt_id": after, "status": "failed"},
        })
        replacement, = result["alternate"]["case_selection"]["candidates"]
        self.assertEqual(replacement["matched_sources"], {"before": [], "after": ["src/alternate.cfg"]})
        self.assertEqual(replacement["execution"]["before"]["status"], "skipped")
        self.assertEqual(replacement["execution"]["after"]["status"], "passed")
        self.assertEqual(state, self.state())

        altered = self.fixture.tree({"verify.sh": "# changed verifier input\n" + CASE_SCRIPT})
        self.execute(altered, runner)
        changed = self.execute(altered, runner, selection, outcome="command_failed")
        legacy = impacts(altered)["consumer"]["case_selection"]["candidates"][0]
        self.assertEqual(legacy["execution"]["after"], {
            "attempt_id": changed, "status": "verifier_inputs_changed",
        })

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_unchanged_edge_source_requires_comparable_complete_graphs_for_impact(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        selector = (GRAPH_SCRIPT
                    .replace("awk '", "selected=$(cat src/profile.txt)\nawk -v selected=\"$selected\" '", 1)
                    .replace("$2, $3, $4, $5", '$2, $3, $4, (selected == "limited" ? "partial" : $5)', 1)
                    .replace('$1 == "edge" {', '$1 == "edge" && selected == "baseline" {', 1))
        self.baseline = self.fixture.tree({
            **self.files, "graph.sh": selector,
            "src/graph.txt": graph("production", [("consumer", "db")]),
            "src/profile.txt": "baseline\n",
            ".haydn.toml": 'schema_version = 1\n' + GRAPH_POLICY,
        })
        self.candidate = self.fixture.tree({"src/profile.txt": "candidate\n"})
        limited = self.fixture.tree({"src/profile.txt": "limited\n"})
        self.run = self.fixture.request(opening(self.baseline))["run_id"]
        for tree in (self.baseline, self.candidate, limited):
            self.execute(tree, runner)

        complete, = self.compare()["reports"][0]["comparison"]["graphs"]
        consumer, = complete["impact"]["consumers"]
        self.assertEqual(consumer["before"]["basis"], "complete_graph_delta")
        self.assertEqual(consumer["case_selection"], {"status": "unmapped", "candidates": []})
        partial, = self.compare(limited)["reports"][0]["comparison"]["graphs"]
        self.assertEqual(partial["after_coverage"], "partial")
        self.assertEqual(partial["observed_only_before"], complete["observed_only_before"])
        self.assertEqual(partial["impact"]["consumers"], [])

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_discovers_dependent_module_check_without_granting_reservation(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        vertices = (("client-export", "clients/load.sh"), ("producer", "producer/header"))
        self.baseline = self.fixture.tree({
            **self.files, **CLIENT_FILES,
            "graph.sh": GRAPH_SCRIPT.replace("src/graph.txt", "producer/graph.txt"),
            "producer/graph.txt": graph("production", [("client-export", "producer")], extra_vertices=vertices),
            ".haydn.toml": 'schema_version = 1\n' + GRAPH_POLICY + CLIENT_POLICY,
        })
        self.candidate = self.fixture.tree({
            "producer/header": "id,amount\n",
            "producer/graph.txt": graph("production", [], extra_vertices=vertices),
        })
        replacement_policy = self.fixture.tree({".haydn.toml": 'schema_version = 1\n' + GRAPH_POLICY})
        policy_ref = "refs/haydn-test/review-policy"
        self.fixture.git("update-ref", policy_ref, self.baseline)
        (self.fixture.repo / ".haydn.toml").write_text('schema_version = 1\n' + GRAPH_POLICY)
        selection = {"kind": "reserve", "verifier": "client-export"}

        def open_for(scope):
            opened = opening(self.baseline)
            opened["input"]["scope"] = scope
            opened["input"]["policy_ref"] = policy_ref
            self.run = self.fixture.request(opened)["run_id"]
            self.execute(self.baseline, runner)
            self.execute(self.candidate, runner)

        def selected_case():
            graph_report, = self.compare()["reports"][0]["comparison"]["graphs"]
            affected, = graph_report["impact"]["consumers"]
            self.assertEqual(affected["vertex"], "client-export")
            self.assertEqual(affected["before"]["via"]["to"], "producer")
            self.assertIsNone(affected["after"])
            case, = affected["case_selection"]["candidates"]
            self.assertEqual((case["case"], case["verifier"], case["criterion"]),
                             ("legacy header", "client-export", "clients/CONTRIBUTING.md#format"))
            return case

        def submit(selection):
            return self.fixture.request(request(
                "submit", run_id=self.run, expected_revision=self.state()["revision"],
                input={**selection, "subject": self.candidate},
            ))

        open_for(["producer"])
        before = self.state()
        narrow = selected_case()
        self.assertEqual(narrow["run_binding"], "outside_scope")
        self.assertEqual(narrow["execution"], {
            side: {"status": "scope_review_required", "attempt_id": None} for side in ("before", "after")
        })
        denied = submit(selection)
        self.assertEqual(denied["disposition"], "pending")
        self.assertIn("outside the selected run scope", denied["reason"])
        proposal = submit({"kind": "propose", "source": "CONTRIBUTING.md", "binding": {
            "id": "client-export", "stage": "verify", "argv": ["/bin/sh", "clients/check.sh"],
            "criterion": "CONTRIBUTING.md", "path_prefixes": ["producer"],
        }})
        self.assertEqual(proposal["disposition"], "conflict")
        self.assertEqual(self.state(), before)

        revision = self.fixture.confirm(self.fixture.scope_revision_argv(
            self.run, before["revision"], ["producer", "clients"], "Check the affected CSV client",
        ), "revise", before_confirm=lambda: self.fixture.git("update-ref", policy_ref, replacement_policy))
        self.assertEqual(revision["disposition"], "scope_revised")
        revised = self.state()
        self.assertEqual(revised["run_id"], before["run_id"])
        self.assertEqual(revised["policy_tree"], self.baseline)
        self.assertEqual(self.fixture.git("rev-parse", policy_ref), replacement_policy)
        self.assertEqual(revised["attempts"], before["attempts"])
        self.assertEqual(selected_case()["run_binding"], "bound")
        passed = self.execute(self.baseline, runner, selection)
        failed = self.execute(self.candidate, runner, selection, outcome="command_failed")
        broad = selected_case()
        self.assertEqual(broad["execution"], {
            "before": {"status": "passed", "attempt_id": passed},
            "after": {"status": "failed", "attempt_id": failed},
        })

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_follows_only_covered_configuration_transitions(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        split = graph("target", [("domain", "bridge")]) + graph("exec", [("bridge", "db")])
        self.baseline = self.fixture.tree({
            **self.files, "src/graph.txt": split,
            ".haydn.toml": 'schema_version = 1\n' + GRAPH_POLICY
            + rule("crosses-to-exec", "target", transitions='["exec"]')
            + rule("target-only", "target")
            + rule("crosses-to-host", "target", transitions='["host"]'),
        })
        self.candidate = self.fixture.tree({
            "src/graph.txt": split + "transition target bridge exec bridge\ntransition target bridge host bridge\n",
        })
        opened = opening(self.baseline)
        opened["input"]["scope"] = []
        self.run = self.fixture.request(opened)["run_id"]
        self.execute(self.baseline, runner)
        self.execute(self.candidate, runner)
        comparison = self.compare()["reports"][0]["comparison"]
        by_rule = {entry["rule"]["id"]: entry for entry in comparison["rules"]}
        crossed = by_rule["crosses-to-exec"]
        self.assertEqual((crossed["before"]["status"], crossed["disposition"]), ("clear", "introduced"))
        self.assertEqual([(edge["from"], edge["to"]) for edge in crossed["after"]["path"]],
                         [("domain", "bridge"), ("bridge", "db")])
        crossing, = crossed["after"]["crossings"]
        self.assertEqual(crossing["at"], 1)
        self.assertEqual((crossing["transition"]["from"]["scope"]["configuration"],
                          crossing["transition"]["to"]["scope"]["configuration"]), ("target", "exec"))
        self.assertEqual(by_rule["target-only"]["disposition"], "clear_within_reported_scope")
        host = by_rule["crosses-to-host"]
        self.assertEqual((host["after"]["reason"], host["disposition"]), ("transition_scope_missing", "unresolved"))
        self.assertNotIn("transitions_only_before", comparison)
        self.assertEqual([item["to"]["scope"]["configuration"] for item in comparison["transitions_only_after"]],
                         ["exec", "host"])
        direct = self.fixture.tree({".haydn.toml": 'schema_version = 1\n' + GRAPH_POLICY
                                    + rule("direct", "target", "direct", transitions='["exec"]')})
        refused = self.fixture.cli("discover", "--policy-ref", direct, check=False)
        self.assertIn("transition configurations", refused.stdout + refused.stderr)


def graph_proposal():
    return {"kind": "propose", "source": "CONTRIBUTING.md", "binding": {
        "id": "suggested-graph", "stage": "verify", "argv": ["/bin/sh", "graph.sh"],
        "criterion": "CONTRIBUTING.md#architecture", "dependency_report": GRAPH_SPEC,
    }}


if __name__ == "__main__":
    unittest.main(verbosity=2)
