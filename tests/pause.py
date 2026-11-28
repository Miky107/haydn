"""Run pauses, attempt cancellation and delivery checkpoints (ADRs 0042, 0050 and 0024).

An agent may pause a run or cancel an attempt through the CLI. Only the local operator
continues a pause or a reached checkpoint, through the terminal confirmation.
"""

import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import unittest
import uuid

from conformance import Fixture, docker_argv, opening, request, schema_errors

TARGET = "refs/haydn-test/target"
POLICY = (
    "schema_version = 1\n"
    f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = []\nindependent_review = false\n'
    '[[verifications]]\nid = "check"\nstage = "verify"\n'
    'argv = ["/bin/sh", "verify.sh"]\ncriterion = "CONTRIBUTING.md"\n'
)


class PauseTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-pause-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(self.folder)
        self.baseline = self.fixture.tree({
            ".haydn.toml": POLICY,
            "CONTRIBUTING.md": "Run /bin/sh verify.sh before delivery.\n",
            "verify.sh": "if grep -q slow src/export.csv; then sleep 30; fi\nprintf 'covered\\n'\n",
            "src/export.csv": "id,total\n",
        })
        self.fixture.git("update-ref", TARGET, self.baseline)
        self.candidate = self.fixture.tree({"src/export.csv": "id,total\n1,3\n"})
        self.run = self.fixture.request(opening(self.baseline))["run_id"]
        runner_socket = socket.socket(socket.AF_UNIX)
        self.addCleanup(runner_socket.close)
        runner_socket.bind(str(self.folder / "runner.sock"))
        # Approval only needs a reachable runner identity; launches that reach a hold never run it.
        self.runner = ("--container-client", "/bin/sh", "--container-socket", str(self.folder / "runner.sock"),
                       "--runner-image", "sha256:" + "0" * 64)

    def inspect(self):
        return self.fixture.request(request("inspect", run_id=self.run))

    def submit(self, kind, **inputs):
        return self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.inspect()["revision"],
            input={"kind": kind, **inputs},
        ))

    def reserve(self, runner=None):
        reserved = self.submit("reserve", verifier="check", subject=self.candidate)
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        attempt = reserved["attempt_id"]
        approved = self.fixture.approve(self.run, attempt, runner or self.runner)
        self.assertEqual(approved["disposition"], "approved")
        return attempt

    def pause(self, request_id=None, reason=None):
        argv = ["pause", "--store", self.fixture.store, "--run", self.run,
                "--request-id", request_id or str(uuid.uuid4())]
        if reason:
            argv += ["--reason", reason]
        return json.loads(self.fixture.cli(*argv).stdout)

    def cancel(self, attempt, runner=(), request_id=None):
        return json.loads(self.fixture.cli(
            "cancel", "--store", self.fixture.store, "--run", self.run, "--attempt", attempt,
            "--request-id", request_id or str(uuid.uuid4()), *runner,
        ).stdout)

    def deliver_args(self):
        return ("deliver", "--store", self.fixture.store, "--run", self.run,
                "--subject", self.candidate, "--request-id", str(uuid.uuid4()))

    def deliver(self):
        return json.loads(self.fixture.cli(*self.deliver_args()).stdout)

    def checkpoint_args(self, hold, action):
        return ("checkpoint", "--store", self.fixture.store, "--run", self.run, "--hold", hold,
                "--revision", self.inspect()["revision"], "--request-id", str(uuid.uuid4()), action)

    def checkpoints(self):
        return {hold["id"]: hold for hold in self.inspect()["checkpoints"]}

    def test_a_pause_holds_new_work_until_the_operator_continues_it(self):
        attempt = self.reserve()
        pause_id = str(uuid.uuid4())
        reason = "Inspect the CSV export before more work runs."
        paused = self.pause(pause_id, reason)
        self.assertEqual(paused["disposition"], "paused")
        self.assertEqual(paused["held_attempt_ids"], [attempt])
        self.assertEqual(paused["active_attempt_ids"], [])
        hold = paused["hold_id"]
        self.assertEqual(self.pause(pause_id, reason), paused)
        state = self.inspect()
        self.assertEqual(state["next"], "paused")
        self.assertEqual(state["checkpoints"][0]["transition"], "pause")
        self.assertEqual(state["checkpoints"][0]["state"], "held")
        listed = json.loads(self.fixture.cli("runs", "list", "--store", self.fixture.store).stdout)
        self.assertEqual({run["run_id"]: run["status"] for run in listed["runs"]}[self.run], "paused")
        status = json.loads(self.fixture.cli("status", "--store", self.fixture.store, "--run", self.run).stdout)
        self.assertEqual(status["next_action"]["action"], "paused")
        self.assertEqual(status["next_action"]["hold_ids"], [hold])
        self.assertEqual([command["actor"] for command in status["next_action"]["commands"]], ["operator"])
        self.assertEqual(status["next_action"]["commands"][0]["argv"][-1], "continue")
        self.assertEqual(status["holds"][0]["transition"], "pause")

        admission = self.submit("reserve", verifier="check", subject=self.candidate)
        self.assertEqual(admission["disposition"], "transition_held")
        self.assertEqual(admission["boundary"], "admission")
        self.assertEqual(admission["checkpoint_ids"], [hold])
        proposal = self.submit(
            "propose", source="CONTRIBUTING.md", subject=self.candidate,
            binding={"id": "other", "stage": "verify", "argv": ["/bin/sh", "verify.sh"],
                     "criterion": "CONTRIBUTING.md"},
        )
        self.assertEqual(proposal["boundary"], "admission")
        launch = self.fixture.request(request("launch", run_id=self.run, attempt_id=attempt), self.runner)
        self.assertEqual(launch["disposition"], "checkpoint_held")
        self.assertEqual(launch["checkpoint_ids"], [hold])
        delivery = self.deliver()
        self.assertEqual(delivery["disposition"], "transition_held")
        self.assertEqual((delivery["boundary"], delivery["subject"]), ("delivery", self.candidate))
        self.assertEqual(self.inspect()["deliveries"], [])

        # Resuming is terminal-only: the coordinator JSON and a non-terminal CLI are refused.
        resumed = self.submit("control_checkpoint", hold_id=hold, control={"action": "continue"})
        self.assertEqual(resumed["disposition"], "rejected")
        refused = self.fixture.cli(*self.checkpoint_args(hold, "continue"), check=False)
        self.assertNotEqual(refused.returncode, 0)
        refused = self.fixture.cli(*self.checkpoint_args(hold, "withdraw"), check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertEqual(self.checkpoints()[hold]["state"], "held")
        withdrawn = self.fixture.confirm(self.checkpoint_args(hold, "withdraw"), "confirm")
        self.assertEqual(withdrawn["disposition"], "conflict")

        continued = self.fixture.confirm(self.checkpoint_args(hold, "continue"), "confirm")
        self.assertEqual(continued["disposition"], "continued")
        self.assertEqual(self.checkpoints()[hold]["state"], "released")
        self.assertNotEqual(self.inspect()["next"], "paused")
        delivered = self.fixture.confirm(self.deliver_args(), "deliver")
        self.assertEqual(delivered["disposition"], "local_delivery_recorded")
        history = json.loads(self.fixture.cli("history", "--store", self.fixture.store,
                                              "--run", self.run).stdout)
        events = [(revision["event"], revision["next"]) for revision in history["revisions"]]
        self.assertIn(("paused", "paused"), events)
        self.assertIn("checkpoint_released", [event for event, _ in events])

    def test_cancelling_a_reservation_retires_it_for_fresh_admission(self):
        attempt = self.reserve()
        cancel_id = str(uuid.uuid4())
        cancelled = self.cancel(attempt, request_id=cancel_id)
        self.assertEqual(cancelled["disposition"], "cancellation_recorded")
        self.assertEqual(cancelled["state"], "retired")
        self.assertEqual(cancelled["stop"], {"state": "retired"})
        self.assertEqual(self.cancel(attempt, request_id=cancel_id), cancelled)
        self.assertEqual(self.cancel(attempt)["disposition"], "attempt_already_disposed")
        launch = self.fixture.request(request("launch", run_id=self.run, attempt_id=attempt), self.runner)
        self.assertEqual(launch["disposition"], "attempt_already_disposed")
        self.assertEqual(launch["state"], "retired")
        self.assertEqual(self.inspect()["attempts"][0]["cancellation"]["request_id"], cancel_id)
        self.assertEqual(self.cancel("missing")["disposition"], "pending")
        self.assertNotEqual(self.reserve(), attempt)

    def test_a_delivery_checkpoint_is_reached_once_and_spares_other_transitions(self):
        rejected = self.submit("arm_checkpoint", transition="pause")
        self.assertEqual(rejected["disposition"], "rejected")
        rejected = self.submit("arm_checkpoint", transition="delivery", verifier="check")
        self.assertEqual(rejected["disposition"], "rejected")
        reason = "Compare the delivered CSV with the target before recording it."
        hold = self.submit("arm_checkpoint", transition="delivery", reason=reason)["checkpoint_id"]
        armed = self.checkpoints()[hold]
        self.assertEqual((armed["transition"], armed["state"]), ("delivery", "armed"))
        attempt = self.reserve()
        launch = self.fixture.request(request("launch", run_id=self.run, attempt_id=attempt), self.runner)
        self.assertNotEqual(launch["disposition"], "checkpoint_held")

        held = self.deliver()
        self.assertEqual(held["disposition"], "transition_held")
        self.assertEqual((held["boundary"], held["subject"], held["checkpoint_ids"]),
                         ("delivery", self.candidate, [hold]))
        reached = self.checkpoints()[hold]
        self.assertEqual((reached["state"], reached["reached_at_subject"]), ("held", self.candidate))
        revision = self.inspect()["revision"]
        again = self.deliver()
        self.assertEqual(again["checkpoint_ids"], [hold])
        self.assertEqual(self.inspect()["revision"], revision)
        self.assertEqual(self.inspect()["deliveries"], [])
        stepped = self.fixture.cli(*self.checkpoint_args(hold, "step"), "--attempt", attempt, check=False)
        self.assertNotEqual(stepped.returncode, 0)

        self.assertEqual(self.fixture.confirm(self.checkpoint_args(hold, "continue"), "confirm")["disposition"],
                         "continued")
        delivered = self.fixture.confirm(self.deliver_args(), "deliver")
        self.assertEqual(delivered["disposition"], "local_delivery_recorded")

    def test_an_integration_checkpoint_is_armed_without_holding_delivery(self):
        hold = self.submit("arm_checkpoint", transition="integration")["checkpoint_id"]
        armed = self.checkpoints()[hold]
        self.assertEqual((armed["transition"], armed["state"]), ("integration", "armed"))
        delivered = self.fixture.confirm(self.deliver_args(), "deliver")
        self.assertEqual(delivered["disposition"], "local_delivery_recorded")
        self.assertEqual(self.checkpoints()[hold]["state"], "armed")
        withdrawn = self.fixture.confirm(self.checkpoint_args(hold, "withdraw"), "confirm")
        self.assertEqual(withdrawn["disposition"], "withdrawn")

    def test_pause_and_cancel_outputs_match_their_published_schemas(self):
        attempt = self.reserve()
        outputs = {
            "pause": self.pause(reason="Hold for inspection."),
            "cancel": self.cancel(attempt),
        }
        published = json.loads(self.fixture.cli("version", "--json").stdout)["outputs"]
        names = {entry["command"]: entry["name"] for entry in published}
        for command, output in outputs.items():
            schema = json.loads(self.fixture.cli("schema", names[command]).stdout)
            self.assertEqual(schema_errors(output, schema), [], command)
            self.assertNotEqual(schema_errors({}, schema), [], command)
        held = self.deliver()
        coordinator = json.loads(self.fixture.cli("schema", names["deliver"]).stdout)
        self.assertEqual(schema_errors(held, coordinator), [])

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_cancelling_a_running_attempt_requests_its_stop(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        self.candidate = self.fixture.tree({"src/export.csv": "id,total\nslow,1\n"})
        attempt = self.reserve(runner)
        docker = docker_argv(runner)
        with self.fixture.launch_client(request("launch", run_id=self.run, attempt_id=attempt), runner) as client:
            _, container, _ = self.fixture.running_container(self.run, docker)
            try:
                paused = self.pause()
                self.assertEqual((paused["held_attempt_ids"], paused["active_attempt_ids"]), ([], [attempt]))
                cancelled = self.cancel(attempt, runner)
                self.assertEqual(cancelled["state"], "running")
                self.assertEqual(cancelled["stop"], {"state": "acknowledged", "execution_id": container})
                self.assertEqual(json.loads(client.stdout.read())["disposition"], "launch_claimed")
            finally:
                subprocess.run([*docker, "container", "rm", "--force", container],
                               capture_output=True, timeout=5)
        finished = self.inspect()["attempts"][0]
        self.assertEqual(finished["disposition"], "finished", finished)
        self.assertEqual(finished["receipt"]["outcome"], "cancelled")
        self.assertEqual(finished["cancellation"]["stop"]["state"], "acknowledged")
        self.assertEqual(self.inspect()["next"], "paused")

if __name__ == "__main__":
    unittest.main()
