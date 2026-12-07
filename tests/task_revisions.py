"""Task revisions, stale-revision holds and operator decision digests (ADR 0028).

Only the local operator revises the task or answers a decision, through the
terminal confirmation. Work reserved for an earlier task revision is held until
the operator keeps or retires it.
"""

import json
from pathlib import Path
import socket
import tempfile
import unittest
import uuid

from conformance import Fixture, opening, request, schema_errors

TARGET = "refs/haydn-test/target"
POLICY = (
    "schema_version = 1\n"
    f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = []\nindependent_review = false\n'
    '[[verifications]]\nid = "check"\nstage = "verify"\n'
    'argv = ["/bin/sh", "verify.sh"]\ncriterion = "CONTRIBUTING.md"\n'
)


class TaskRevisionTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-task-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(self.folder)
        self.baseline = self.fixture.tree({
            ".haydn.toml": POLICY,
            "CONTRIBUTING.md": "Run /bin/sh verify.sh before delivery.\n",
            "verify.sh": "printf 'covered\\n'\n",
            "src/export.csv": "id,total\n",
        })
        self.fixture.git("update-ref", TARGET, self.baseline)
        self.candidate = self.fixture.tree({"src/export.csv": "id,total\n1,3\n"})
        self.run = self.fixture.request(opening(self.baseline))["run_id"]
        runner_socket = socket.socket(socket.AF_UNIX)
        self.addCleanup(runner_socket.close)
        runner_socket.bind(str(self.folder / "runner.sock"))
        # Approval only needs a reachable runner identity; held launches never run it.
        self.runner = ("--container-client", "/bin/sh", "--container-socket", str(self.folder / "runner.sock"),
                       "--runner-image", "sha256:" + "0" * 64)

    def inspect(self):
        return self.fixture.request(request("inspect", run_id=self.run))

    def submit(self, kind, **inputs):
        return self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.inspect()["revision"],
            input={"kind": kind, **inputs},
        ))

    def reserve(self):
        reserved = self.submit("reserve", verifier="check", subject=self.candidate)
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        attempt = reserved["attempt_id"]
        self.assertEqual(self.fixture.approve(self.run, attempt, self.runner)["disposition"], "approved")
        return attempt

    def launch(self, attempt):
        return self.fixture.request(request("launch", run_id=self.run, attempt_id=attempt), self.runner)

    def revise_args(self, outcome, request_id=None):
        return ("revise-task", "--store", self.fixture.store, "--run", self.run,
                "--revision", self.inspect()["revision"], "--request-id", request_id or str(uuid.uuid4()),
                "--outcome", outcome, "--criterion", "Totals lead the export",
                "--reason", "The requester wants totals first")

    def revise(self, outcome):
        return self.fixture.confirm(self.revise_args(outcome), "revise")

    def decide_args(self, decision, digest, option, request_id=None):
        return ("decide", "--store", self.fixture.store, "--run", self.run, "--decision", decision,
                "--digest", digest, "--option", str(option), "--request-id", request_id or str(uuid.uuid4()))

    def decide(self, decision, digest, option, request_id=None):
        return self.fixture.confirm(self.decide_args(decision, digest, option, request_id), "decide")

    def answer(self, decision, digest, option, request_id=None):
        return json.loads(self.fixture.cli(*self.decide_args(decision, digest, option, request_id)).stdout)

    def status(self):
        return json.loads(self.fixture.cli("status", "--store", self.fixture.store, "--run", self.run).stdout)

    def test_only_the_local_operator_revises_the_task(self):
        initial = self.inspect()
        rejected = self.submit("revise_task", outcome="Export totals first", criteria=[], reason="agent")
        self.assertEqual(rejected["disposition"], "rejected")
        self.assertEqual(self.inspect(), initial)
        refused = self.fixture.cli(*self.revise_args("Export totals first"), check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertRegex(refused.stderr, r"Request ap-[0-9a-f]{8}")

        args = self.revise_args("Export totals first")
        revised = self.fixture.confirm(args, "revise")
        self.assertEqual(revised["disposition"], "task_revised", revised)
        entry = revised["task_revision"]
        self.assertEqual((entry["number"], entry["source"]), (1, "local_operator"))
        self.assertEqual((entry["previous_outcome"], entry["outcome"]), (None, "Export totals first"))
        self.assertEqual(entry["criteria"], ["Totals lead the export"])
        self.assertEqual(entry["predecessor"], initial["revision"])
        self.assertIsNone(revised["decision"])
        self.assertEqual(json.loads(self.fixture.cli(*args).stdout), revised)
        self.assertEqual(self.inspect()["task_revisions"], [entry])
        unchanged = self.fixture.cli(*self.revise_args("Export totals first"))
        self.assertEqual(json.loads(unchanged.stdout)["disposition"], "unchanged")

    def test_kept_work_launches_under_the_current_revision(self):
        attempt = self.reserve()
        revised = self.revise("Export totals first")
        self.assertEqual(revised["task_revision"]["held_attempts"], [attempt])
        decision = revised["decision"]
        self.assertEqual((decision["state"], decision["attempt_ids"]), ("pending", [attempt]))
        self.assertEqual([option["choice"] for option in decision["options"]], ["keep", "retire"])

        held = self.launch(attempt)
        self.assertEqual(held["disposition"], "revision_held", held)
        self.assertEqual((held["task_revision"], held["decision_id"]), (0, decision["id"]))
        self.assertEqual(self.inspect()["next"], "revision_held")
        status = self.status()
        self.assertEqual(status["status"], "revision_held")
        action = status["next_action"]
        self.assertEqual((action["action"], action["digest"]), ("revision_held", decision["digest"]))
        self.assertEqual([command["actor"] for command in action["commands"]], ["operator", "operator"])
        self.assertEqual(action["commands"][0]["argv"][1], "decide")
        self.assertEqual(self.status()["next_action"], action)
        proceeded = json.loads(self.fixture.cli(
            "continue", "--store", self.fixture.store, "--run", self.run, "--request-id", "c",
            "--max-transitions", "3").stdout)
        self.assertEqual((proceeded["transitions"], proceeded["stop"]), ([], {"reason": "needs_operator"}))
        self.assertEqual(proceeded["next_action"]["action"], "revision_held")
        delivery = json.loads(self.fixture.cli(
            "deliver", "--store", self.fixture.store, "--run", self.run, "--subject", self.candidate,
            "--request-id", str(uuid.uuid4())).stdout)
        self.assertIn(("task_revision", "operator_decision_pending"),
                      [(b["requirement"], b["reason"]) for b in delivery["evidence"]["blockers"]])

        answer = self.submit("decide", decision_id=decision["id"], digest=decision["digest"], option=1)
        self.assertEqual(answer["disposition"], "rejected")
        refused = self.fixture.cli(*self.decide_args(decision["id"], decision["digest"], 1), check=False)
        self.assertNotEqual(refused.returncode, 0)
        # Answers that settle nothing new are reported without the terminal.
        stale = self.answer(decision["id"], "0" * 64, 1)
        self.assertEqual(stale["disposition"], "stale")

        request_id = str(uuid.uuid4())
        kept = self.decide(decision["id"], decision["digest"], 1, request_id)
        self.assertEqual((kept["disposition"], kept["choice"], kept["attempt_ids"]),
                         ("decision_settled", "keep", [attempt]))
        self.assertEqual(self.answer(decision["id"], decision["digest"], 1, request_id), kept)
        self.assertEqual(self.answer(decision["id"], decision["digest"], 1)["disposition"], "decision_settled")
        self.assertEqual(self.answer(decision["id"], decision["digest"], 2)["disposition"], "conflict")
        self.assertEqual(self.inspect()["attempts"][0]["task_revision"], 1)
        self.assertNotEqual(self.launch(attempt)["disposition"], "revision_held")

    def test_retired_work_frees_the_run_and_a_changed_premise_is_asked_again(self):
        attempt = self.reserve()
        first = self.revise("Export totals first")["decision"]
        second = self.revise("Export ids first")["decision"]
        late = self.answer(first["id"], first["digest"], 1)
        self.assertEqual(late["disposition"], "stale")
        self.assertIn(second["id"], late["reason"])
        decisions = {decision["id"]: decision for decision in self.inspect()["decisions"]}
        self.assertEqual(decisions[first["id"]]["state"], "superseded")
        self.assertEqual(decisions[first["id"]]["replacement_id"], second["id"])

        retired = self.decide(second["id"], second["digest"], 2)
        self.assertEqual((retired["disposition"], retired["choice"]), ("decision_settled", "retire"))
        launch = self.launch(attempt)
        self.assertEqual((launch["disposition"], launch["state"]), ("attempt_already_disposed", "retired"))
        self.assertNotEqual(self.status()["next_action"]["action"], "revision_held")
        fresh = self.reserve()
        self.assertEqual(self.inspect()["attempts"][-1]["task_revision"], 2)
        self.assertNotEqual(self.launch(fresh)["disposition"], "revision_held")

    def test_outputs_match_their_published_schemas(self):
        attempt = self.reserve()
        revised = self.revise("Export totals first")
        outputs = {
            "revise-task": revised,
            "decide": self.decide(revised["decision"]["id"], revised["decision"]["digest"], 1),
        }
        published = json.loads(self.fixture.cli("version", "--json").stdout)["outputs"]
        names = {entry["command"]: entry["name"] for entry in published}
        for command, output in outputs.items():
            schema = json.loads(self.fixture.cli("schema", names[command]).stdout)
            self.assertEqual(schema_errors(output, schema), [], command)
            self.assertNotEqual(schema_errors({}, schema), [], command)
        self.revise("Export ids first")
        held = self.launch(attempt)
        coordinator = json.loads(self.fixture.cli("schema", "coordinator-output").stdout)
        self.assertEqual(schema_errors(held, coordinator), [])
        status = json.loads(self.fixture.cli("schema", names["status"]).stdout)
        self.assertEqual(schema_errors(self.status(), status), [])


if __name__ == "__main__":
    unittest.main()
