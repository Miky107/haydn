import json
import os
import socket
import subprocess
import tempfile
import time
import unittest
import uuid
from pathlib import Path

from conformance import BINARY, Fixture, opening, request, schema_errors
import places


POLICY = """schema_version = 1

[[verifications]]
id = "unit"
stage = "verify"
argv = ["/bin/sh", "test.sh"]
criterion = "CONTRIBUTING.md"
"""


class ContinueTests(unittest.TestCase):
    """`continue --run` with the clock pinned per invocation through HAYDN_TEST_CLOCK."""

    def setUp(self):
        # The runner mounts snapshots from the home directory.
        folder = places.temporary()
        self.addCleanup(folder.cleanup)
        self.directory = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.tree = self.fixture.tree({
            ".haydn.toml": POLICY, "CONTRIBUTING.md": "Verify with /bin/sh test.sh.\n",
            "test.sh": "sleep 2\n", "src/lib.rs": "fn a() {}\n",
        })
        self.schema = json.loads(self.fixture.cli("schema", "continue-output").stdout)
        self.path = {}

    def env(self, clock):
        return {**os.environ, **self.path, "HAYDN_TEST_CLOCK": str(clock)}

    def responding_client(self):
        """Put first on PATH a container client that answers `version`, so the
        test does not depend on whether the machine has one."""
        directory = self.directory / "client"
        directory.mkdir()
        client = directory / "docker"
        client.write_text("#!/bin/sh\nexit 0\n")
        client.chmod(0o755)
        self.path = {"PATH": f"{directory}{os.pathsep}{os.environ.get('PATH', '')}"}

    def at(self, clock, *argv, payload=None, check=True):
        return subprocess.run(
            [BINARY, "--full", *argv], cwd=self.fixture.repo, input=payload, text=True,
            capture_output=True, check=check, timeout=90, env=self.env(clock),
        )

    def send(self, clock, payload):
        result = self.at(clock, "coordinator", "--store", self.fixture.store, payload=json.dumps(payload))
        return json.loads(result.stdout)

    def proceed(self, clock, run, limit=8, *runner):
        result = self.at(clock, "continue", "--store", self.fixture.store, "--run", run, "--request-id", str(uuid.uuid4()),
                         "--max-transitions", str(limit), *runner)
        report = json.loads(result.stdout)
        self.assertEqual(schema_errors(report, self.schema), [])
        self.assertLessEqual(len(report["transitions"]), limit)
        return report

    def status(self, clock, run):
        return json.loads(self.at(clock, "status", "--store", self.fixture.store, "--run", run).stdout)

    def run_as_written(self, clock, command):
        """Run a next action's command exactly as written."""
        self.assertEqual(command["argv"][0], "haydn")
        argv = command["argv"][1:]
        if command["actor"] == "operator":
            return self.fixture.apply(argv,
                                        env=self.env(clock))
        return json.loads(self.at(clock, *argv, payload=json.dumps(command["stdin"])).stdout)

    def reserve(self, clock, run):
        revision = self.send(clock, request("inspect", run_id=run))["revision"]
        return self.send(clock, request("submit", run_id=run, expected_revision=revision, input={
            "kind": "reserve", "verifier": "unit", "subject": self.tree}))["attempt_id"]

    def approve(self, clock, run, attempt, runner):
        return self.fixture.apply(("approve", "--store", self.fixture.store, "--run", run,
                                     "--attempt", attempt, *runner), env=self.env(clock))

    def fake_runner(self):
        path = places.socket_path(self)
        listener = socket.socket(socket.AF_UNIX)
        self.addCleanup(listener.close)
        listener.bind(str(path))
        return ["--container-client", "/bin/sh", "--container-socket", str(path),
                "--runner-image", "sha256:" + "0" * 64]

    def test_it_stops_at_once_for_the_agent_and_at_a_reserved_attempt(self):
        # A policy that requires a container leaves the agent to define its environment.
        self.responding_client()
        tree = self.fixture.tree({".haydn.toml": POLICY + '[verification]\nisolation = "container"\n'})
        run = self.send(1_000, opening(tree))["run_id"]
        selecting = self.proceed(1_000, run)
        self.assertEqual(selecting["transitions"], [])
        self.assertEqual(selecting["stop"], {"reason": "needs_agent"})
        self.assertEqual(selecting["next_action"]["action"], "select_verifier")
        self.assertEqual(selecting["next_action"], self.status(1_000, run)["next_action"])

        attempt = self.reserve(1_000, run)
        revision = self.status(1_000, run)["revision"]
        approving = self.proceed(1_000, run)
        self.assertEqual((approving["transitions"], approving["stop"]),
                         ([], {"reason": "needs_agent"}))
        self.assertEqual(approving["next_action"]["action"], "define_environment")
        after = self.status(1_000, run)
        self.assertEqual((after["revision"], after["current_attempt"]["disposition"]),
                         (revision, "reserved"))
        self.assertEqual(after["current_attempt"]["attempt_id"], attempt)

    def test_a_held_checkpoint_is_reached_and_left_to_the_operator(self):
        run = self.send(1_000, opening(self.tree))["run_id"]
        attempt = self.reserve(1_000, run)
        revision = self.send(1_000, request("inspect", run_id=run))["revision"]
        hold = self.send(1_000, request("submit", run_id=run, expected_revision=revision,
                                        input={"kind": "arm_checkpoint"}))["checkpoint_id"]
        self.approve(1_000, run, attempt, self.fake_runner())

        report = self.proceed(1_000, run)
        self.assertEqual([step["action"] for step in report["transitions"]], ["launch"])
        self.assertEqual(report["transitions"][0]["response"]["disposition"], "checkpoint_held")
        self.assertEqual(report["stop"], {"reason": "needs_operator"})
        held = report["next_action"]
        self.assertEqual((held["action"], held["hold_ids"]), ("checkpoint_held", [hold]))
        self.assertEqual(self.proceed(1_000, run)["transitions"], [], "the hold is never lifted")
        self.assertEqual(self.status(1_000, run)["holds"][0]["state"], "held")

        continued = self.run_as_written(1_000, held["commands"][1])
        self.assertEqual(continued["disposition"], "continued", continued)
        self.assertEqual(self.status(1_000, run)["next_action"]["action"], "launch")

    def test_status_commands_run_as_written(self):
        run = self.send(1_000, opening(self.tree))["run_id"]
        selecting = self.status(1_000, run)["next_action"]["command"]
        self.assertEqual(selecting, self.status(1_000, run)["next_action"]["command"])
        self.assertNotIn("REQUEST_UUID", json.dumps(selecting))
        selecting["stdin"]["input"] = {"kind": "reserve", "verifier": "unit", "subject": self.tree}
        reserved = self.run_as_written(1_000, selecting)
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        self.assertEqual(self.run_as_written(1_000, selecting), reserved, "a repeat replays")

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_it_launches_and_reconciles_until_the_candidate_is_verified(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        run = self.send(1_000, opening(self.tree))["run_id"]
        attempt = self.reserve(1_000, run)
        self.approve(1_000, run, attempt, runner)
        offered = self.status(1_000, run)["next_action"]["command"]["stdin"]["request_id"]

        bounded = self.proceed(1_000, run, 1)
        self.assertEqual([step["action"] for step in bounded["transitions"]], ["launch"])
        self.assertEqual(bounded["transitions"][0]["request_id"], offered)
        self.assertEqual(bounded["transitions"][0]["response"]["disposition"], "launch_claimed")
        # The launch may already have recorded the receipt.
        report = bounded
        self.assertEqual(report["stop"]["reason"], {
            "reconcile_attempt": "transition_limit", "verified": "verified",
        }[report["next_action"]["action"]])

        deadline = time.monotonic() + 60
        while report["next_action"]["action"] == "reconcile_attempt":
            report = self.proceed(1_000, run)
            steps = [step["action"] for step in report["transitions"]]
            self.assertTrue(steps and set(steps) == {"reconcile_attempt"}, report)
            if report["stop"]["reason"] != "repeated":
                break
            self.assertEqual(report["transitions"][-1]["response"]["disposition"], "pending")
            self.assertEqual(report["next_action"]["action"], "reconcile_attempt")
            self.assertLess(time.monotonic(), deadline, report)
            time.sleep(0.2)
        self.assertEqual(report["stop"], {"reason": "verified"})
        self.assertEqual(report["next_action"]["action"], "verified")
        self.assertEqual(self.proceed(1_000, run)["transitions"], [])

    def test_a_transferred_run_takes_no_step(self):
        run = self.send(1_000, opening(self.tree))["run_id"]
        other = self.directory / "other" / "runs.sqlite3"
        destination = json.loads(self.at(1_000, "transfer", "identity", "--store", other).stdout)["store_id"]
        self.fixture.apply((
            "transfer", "export", "--store", self.fixture.store, "--run", run,
            "--to-store", destination, "--to", self.directory / "run.bundle",
        ), env=self.env(1_000))
        report = self.proceed(1_000, run)
        self.assertEqual((report["transitions"], report["stop"]), ([], {"reason": "transferred"}))
        self.assertEqual(report["next_action"]["store_id"], destination)

    def test_the_same_records_and_clock_give_the_same_report(self):
        run = self.send(1_000, opening(self.tree))["run_id"]
        argv = ("continue", "--store", self.fixture.store, "--run", run, "--request-id", "c", "--max-transitions", "3")
        self.assertEqual(self.at(5_000, *argv).stdout, self.at(5_000, *argv).stdout)

    def test_a_bound_below_one_and_an_unknown_run_are_errors(self):
        run = self.send(1_000, opening(self.tree))["run_id"]
        zero = self.at(1_000, "continue", "--store", self.fixture.store, "--run", run, "--request-id", str(uuid.uuid4()),
                       "--max-transitions", "0", check=False)
        self.assertNotEqual(zero.returncode, 0)
        missing = self.at(1_000, "continue", "--store", self.fixture.store, "--run", str(uuid.uuid4()), "--request-id", "c",
                          "--max-transitions", "1", check=False)
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("not recorded", missing.stderr)


if __name__ == "__main__":
    unittest.main()
