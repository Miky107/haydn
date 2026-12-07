import json
import os
import socket
import subprocess
import tempfile
import unittest
import uuid
from pathlib import Path

from conformance import BINARY, Fixture, docker_argv, opening, request, schema_errors


POLICY = """schema_version = 1

[[verifications]]
id = "unit"
stage = "verify"
argv = ["/bin/sh", "test.sh"]
criterion = "CONTRIBUTING.md"
"""
LEASE_MS = 30 * 60 * 1000


class StatusTests(unittest.TestCase):
    """`status --run` with the clock pinned per invocation through HAYDN_TEST_CLOCK."""

    def setUp(self):
        # The runner mounts snapshots from the home directory.
        folder = tempfile.TemporaryDirectory(dir=Path.home())
        self.addCleanup(folder.cleanup)
        self.directory = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.tree = self.fixture.tree({
            ".haydn.toml": POLICY, "CONTRIBUTING.md": "Verify with /bin/sh test.sh.\n",
            "test.sh": "sleep 2\n", "src/lib.rs": "fn a() {}\n",
        })
        self.schema = json.loads(self.fixture.cli("schema", "status-output").stdout)

    def env(self, clock, path=None):
        if path is None:
            # A container client that responds, so approval offers its flags.
            path = self.directory / "bin"
            path.mkdir(exist_ok=True)
            (path / "docker").write_text("#!/bin/sh\nexit 0\n")
            (path / "docker").chmod(0o755)
            path = f"{path}{os.pathsep}{os.environ['PATH']}"
        return {**os.environ, "HAYDN_TEST_CLOCK": str(clock), "PATH": path}

    def at(self, clock, *argv, payload=None, check=True, path=None):
        return subprocess.run(
            [BINARY, "--full", *argv], cwd=self.fixture.repo, input=payload, text=True,
            capture_output=True, check=check, timeout=90, env=self.env(clock, path),
        )

    def send(self, clock, payload, runner=()):
        result = self.at(clock, "coordinator", "--store", self.fixture.store, *runner,
                         payload=json.dumps(payload))
        return json.loads(result.stdout)

    def status(self, clock, run, store=None):
        result = self.at(clock, "status", "--store", store or self.fixture.store, "--run", run)
        report = json.loads(result.stdout)
        self.assertEqual(schema_errors(report, self.schema), [])
        return report

    def follow(self, clock, command, **replacements):
        """Run a next action's command as written, with its placeholders filled in."""
        def fill(text):
            for placeholder, value in {"REQUEST_UUID": str(uuid.uuid4()), **replacements}.items():
                text = text.replace(placeholder, value)
            return text

        self.assertEqual(command["argv"][0], "haydn")
        argv = [fill(argument) for argument in command["argv"][1:]]
        self.assertEqual(command["actor"], "agent")
        if command.get("stdin") is None:
            return json.loads(self.at(clock, *argv).stdout)
        payload = fill(json.dumps(command["stdin"]))
        return json.loads(self.at(clock, *argv, payload=payload).stdout)

    def runner(self):
        path = self.directory / "runner.sock"
        listener = socket.socket(socket.AF_UNIX)
        self.addCleanup(listener.close)
        listener.bind(str(path))
        return {"CONTAINER_CLIENT": "/bin/sh", "CONTAINER_SOCKET": str(path),
                "RUNNER_IMAGE": "sha256:" + "0" * 64}

    def test_without_a_container_runtime_approval_offers_a_host_process(self):
        run = self.send(1_000, opening(self.tree))["run_id"]
        selecting = self.status(1_000, run)["next_action"]
        self.follow(1_000, selecting["command"], VERIFIER_ID="unit", SUBJECT_TREE=self.tree)
        empty = self.directory / "empty"
        empty.mkdir()
        result = self.at(1_000, "status", "--store", self.fixture.store, "--run", run,
                         path=str(empty))
        approving = json.loads(result.stdout)["next_action"]
        self.assertEqual(approving["action"], "await_approval")
        self.assertEqual(approving["command"]["argv"][-2:], ["--runtime", "process"])
        self.assertFalse(any(flag.startswith("--docker") for flag in approving["command"]["argv"]))

    def test_each_next_action_carries_the_command_that_takes_it(self):
        run = self.send(1_000, opening(self.tree))["run_id"]
        store = str(self.fixture.store)

        selecting = self.status(1_000, run)["next_action"]
        self.assertEqual(selecting["action"], "select_verifier")
        self.assertEqual(selecting["verifiers"], ["unit"])
        self.assertEqual(selecting["command"]["argv"], ["haydn", "coordinator", "--store", store])
        self.assertEqual(selecting["command"]["stdin"]["expected_revision"], "1")
        reserved = self.follow(1_000, selecting["command"], VERIFIER_ID="unit", SUBJECT_TREE=self.tree)
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        attempt = reserved["attempt_id"]

        # A container client responds and the candidate defines no environment: the agent writes it.
        defining = self.status(1_000, run)["next_action"]
        self.assertEqual(defining["action"], "define_environment")
        self.assertEqual((defining["attempt_id"], defining["command"]["actor"]), (attempt, "agent"))
        runner = self.runner()
        approving = {"actor": "agent", "argv": [
            "haydn", "approve", "--store", store, "--run", run, "--attempt", attempt,
            "--container-client", "CONTAINER_CLIENT", "--container-socket", "CONTAINER_SOCKET",
            "--runner-image", "RUNNER_IMAGE"]}
        approved = self.follow(1_000, approving, **runner)
        self.assertEqual(approved["disposition"], "approved", approved)

        launching = self.status(1_000, run)["next_action"]
        self.assertEqual(launching["action"], "launch")
        self.assertEqual(launching["attempt_id"], attempt)
        self.assertEqual(launching["command"]["argv"], [
            "haydn", "coordinator", "--store", store,
            "--container-client", os.path.realpath(runner["CONTAINER_CLIENT"]),
            "--container-socket", os.path.realpath(runner["CONTAINER_SOCKET"]),
            "--runner-image", runner["RUNNER_IMAGE"],
        ])
        self.assertEqual(launching["command"]["stdin"]["operation"], "launch")

        revision = self.send(1_000, request("inspect", run_id=run))["revision"]
        hold = self.send(1_000, request("submit", run_id=run, expected_revision=revision,
                                        input={"kind": "arm_checkpoint"}))["checkpoint_id"]
        armed = self.status(1_000, run)
        self.assertEqual(armed["next_action"]["action"], "launch")
        self.assertEqual((armed["holds"][0]["state"], armed["holds"][0]["blocks_current_attempt"]),
                         ("armed", False))
        reached = self.follow(1_000, armed["next_action"]["command"])
        self.assertEqual(reached["disposition"], "checkpoint_held", reached)
        report = self.status(1_000, run)
        held = report["next_action"]
        self.assertEqual(held["action"], "checkpoint_held")
        self.assertEqual(held["hold_ids"], [hold])
        self.assertEqual([command["argv"][-1] for command in held["commands"]], [attempt, "continue"])
        self.assertTrue(all(command["actor"] == "agent" for command in held["commands"]))
        self.assertEqual(report["holds"][0]["checkpoint_id"], hold)
        self.assertTrue(report["holds"][0]["blocks_current_attempt"])
        continued = self.follow(1_000, held["commands"][1])
        self.assertEqual(continued["disposition"], "continued", continued)
        self.assertEqual(self.status(1_000, run)["next_action"]["action"], "launch")

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_an_attempt_launched_and_finished_asks_for_reconcile_then_interpretation(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        options = dict(zip(runner[::2], runner[1::2]))
        run = self.send(1_000, opening(self.tree))["run_id"]
        revision = self.send(1_000, request("inspect", run_id=run))["revision"]
        attempt = self.send(1_000, request("submit", run_id=run, expected_revision=revision, input={
            "kind": "reserve", "verifier": "unit", "subject": self.tree}))["attempt_id"]
        self.fixture.apply(("approve", "--store", self.fixture.store, "--run", run,
                              "--attempt", attempt, *runner), env=self.env(1_000))

        launching = self.status(1_000, run)["next_action"]
        self.assertEqual(launching["command"]["argv"][4:], [
            "--container-client", os.path.realpath(options["--container-client"]),
            "--container-socket", os.path.realpath(options["--container-socket"]),
            "--runner-image", options["--runner-image"],
        ])
        launch = {**launching["command"]["stdin"], "request_id": str(uuid.uuid4())}
        with self.fixture.launch_client(launch, runner) as client:
            self.fixture.running_container(run, docker_argv(runner))
            running = self.status(1_000, run)["next_action"]
            self.assertEqual(running["action"], "reconcile_attempt", running)
            self.assertEqual(running["command"]["argv"], launching["command"]["argv"])
            self.assertEqual(running["command"]["stdin"]["operation"], "reconcile")
            self.assertEqual(json.loads(client.stdout.read())["disposition"], "launch_claimed")
            client.wait(timeout=60)

        action = self.status(1_000, run)["next_action"]
        if action["action"] == "reconcile_attempt":
            self.follow(1_000, action["command"])
            action = self.status(1_000, run)["next_action"]
        self.assertEqual(action["action"], "verified", action)
        self.assertEqual(action["subject"], self.tree)

    def test_the_same_records_and_clock_give_the_same_report(self):
        run = self.send(1_000, opening(self.tree))["run_id"]
        first = self.at(5_000, "status", "--store", self.fixture.store, "--run", run).stdout
        self.assertEqual(self.at(5_000, "status", "--store", self.fixture.store, "--run", run).stdout, first)
        later = self.status(LEASE_MS * 9, run)
        self.assertEqual(later["next_action"], json.loads(first)["next_action"])

    def test_the_lease_is_current_until_it_expires_against_the_clock(self):
        run = self.send(1_000, opening(self.tree))["run_id"]
        current = self.status(1_000 + LEASE_MS - 1, run)["lease"]
        self.assertEqual(current, {"state": "current", "renewed_at_ms": 1_000,
                                   "expires_at_ms": 1_000 + LEASE_MS,
                                   "observed_at_ms": 1_000 + LEASE_MS - 1})
        self.assertEqual(self.status(1_000 + LEASE_MS, run)["lease"]["state"], "expired")
        self.assertEqual(self.status(999, run)["lease"],
                         {"state": "clock_behind", "renewed_at_ms": 1_000, "observed_at_ms": 999})

        renewal = 1_000 + 2 * LEASE_MS
        revision = self.send(renewal, request("inspect", run_id=run))["revision"]
        self.send(renewal, request("submit", run_id=run, expected_revision=revision,
                                   input={"kind": "arm_checkpoint"}))
        renewed = self.status(renewal + 1, run)["lease"]
        self.assertEqual((renewed["state"], renewed["renewed_at_ms"]), ("current", renewal))

    def test_a_transferred_run_names_its_new_owner_and_holds_no_lease(self):
        run = self.send(1_000, opening(self.tree))["run_id"]
        other = self.directory / "other" / "runs.sqlite3"
        destination = json.loads(self.at(1_000, "transfer", "identity", "--store", other).stdout)["store_id"]
        self.fixture.apply((
            "transfer", "export", "--store", self.fixture.store, "--run", run,
            "--to-store", destination, "--to", self.directory / "run.bundle",
        ), env=self.env(1_000))

        report = self.status(1_000, run)
        self.assertEqual(report["next_action"], {
            "action": "transferred", "store_id": destination, "revision": report["revision"],
        })
        self.assertEqual(report["lease"], {"state": "released"})
        self.fixture.apply(("transfer", "import", "--store", other, "--from", self.directory / "run.bundle"), env=self.env(2_000))
        imported = self.status(2_000, run, store=other)
        self.assertEqual(imported["next_action"]["action"], "select_verifier")
        self.assertEqual(imported["lease"]["state"], "current")

    def test_an_unknown_run_is_an_error(self):
        self.send(1_000, opening(self.tree))
        missing = self.at(1_000, "status", "--store", self.fixture.store,
                          "--run", str(uuid.uuid4()), check=False)
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("not recorded", missing.stderr)


if __name__ == "__main__":
    unittest.main()
