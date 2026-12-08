"""An attempt whose container never ran settles, and cancel needs no runner flags.

PROD, 0.8.3 (2026-12-06): a `check` killed while it prepared its container left the attempt
running with no execution identity. Reconcile answered pending for ever, `continue` stopped as
`repeated`, and `cancel` recorded the cancellation without settling the attempt. The fake client
below holds or loses the container the killed launch was creating.

PROD, 0.7.0: the container failed at create ("failed to create shim task", exit code 127)
and stayed `created`; after `docker rm` the runtime said "No such container". Reconcile
answered pending both times, every new check was refused as "another attempt is still
running", and the run was abandoned. A fake container client reproduces both answers.
"""

import json
import os
import signal
from pathlib import Path
import socket
import stat
import subprocess
import tempfile
import time
import unittest
import uuid

from conformance import BINARY, Fixture, opening, request

POLICY = """schema_version = 1

[[verifications]]
id = "unit"
stage = "verify"
argv = ["/bin/sh", "test.sh"]
criterion = "CONTRIBUTING.md"
"""

CONTAINER = "ab" * 32
IMAGE = "sha256:" + "0" * 64
CREATED = (
    '{"Status":"created","ExitCode":127,"StartedAt":"0001-01-01T00:00:00Z",'
    '"Error":"failed to create shim task: OCI runtime create failed: exec: no such file"}'
)
RUNNING = '{"Status":"running","ExitCode":0,"StartedAt":"2026-12-05T10:00:00Z","Error":""}'

# The files beside the script say what the engine answers; `calls.log` records what it was asked.
ENGINE = r"""#!/bin/sh
d=$(dirname "$0")
echo "$*" >> "$d/calls.log"
case "$3 $4" in
"image inspect") echo null ;;
"volume create") [ -f "$d/hang_volume" ] && { touch "$d/hanging"; sleep 60; }; exit 0 ;;
"volume inspect") echo "Error: No such volume: x" >&2; exit 1 ;;
"container create")
  real=
  for a in "$@"; do case "$a" in org.haydn.attempt=*) echo "${a#org.haydn.attempt=}" > "$d/attempt"; real=1;; esac; done
  [ -n "$real" ] && [ -f "$d/hang_create" ] && { touch "$d/hanging"; sleep 60; }
  echo %(id)s ;;
"container start") [ -f "$d/hang.start" ] && { touch "$d/hanging"; sleep 60; }; [ -f "$d/start.err" ] && { cat "$d/start.err" >&2; exit 1; }; exit 0 ;;
"container wait") sleep 4 ;;
"container inspect")
  [ -f "$d/gone" ] && { echo "Error response from daemon: No such container: x" >&2; exit 1; }
  label=$([ -f "$d/label" ] && cat "$d/label" || cat "$d/attempt")
  echo "{\"Id\":\"%(id)s\",\"Image\":\"%(image)s\",\"Config\":{\"Labels\":{\"org.haydn.attempt\":\"$label\"}},\"State\":$(cat "$d/state")}" ;;
"container rm") [ -f "$d/gone" ] && { echo "Error response from daemon: No such container: x" >&2; exit 1; }; echo "$*" >> "$d/removed" ;;
"container kill") touch "$d/killed" ;;
esac
""" % {"id": CONTAINER, "image": IMAGE}


# How long a test waits for a background launch to reach the fake engine.
# With the suites run two per core, 15 s was not always enough on the CI
# runner; the wait ends as soon as it is reached.
START_WAIT = 60

class LaunchFailure(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-launch-")
        self.addCleanup(folder.cleanup)
        self.directory = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.tree = self.fixture.tree({
            ".haydn.toml": POLICY, "CONTRIBUTING.md": "Verify with /bin/sh test.sh.\n",
            "test.sh": "true\n", "src/lib.rs": "fn a() {}\n",
        })
        self.engine = self.directory / "engine"
        self.engine.mkdir()
        client = self.engine / "docker"
        client.write_text(ENGINE)
        client.chmod(client.stat().st_mode | stat.S_IXUSR)
        listener = socket.socket(socket.AF_UNIX)
        self.addCleanup(listener.close)
        listener.bind(str(self.engine / "s"))
        self.runner = ["--container-client", str(client), "--container-socket",
                       str(self.engine / "s"), "--runner-image", IMAGE]
        self.run_id = self.fixture.request(opening(self.tree))["run_id"]

    def engine_says(self, state=None, **files):
        if state is not None:
            (self.engine / "state").write_text(state)
        for name, content in files.items():
            (self.engine / name.replace("_", ".")).write_text(content)

    def inspect(self):
        return self.fixture.request(request("inspect", run_id=self.run_id))

    def reserve(self):
        reserved = self.fixture.request(request(
            "submit", run_id=self.run_id, expected_revision=self.inspect()["revision"],
            input={"kind": "reserve", "verifier": "unit", "subject": self.tree}))
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        return reserved["attempt_id"]

    def launch(self):
        attempt = self.reserve()
        self.fixture.approve(self.run_id, attempt, self.runner)
        return attempt

    def proceed(self, clock=None):
        result = self.fixture.cli(
            "continue", "--store", self.fixture.store, "--run", self.run_id,
            "--request-id", str(uuid.uuid4()), "--max-transitions", "4",
            env=None if clock is None else {"HAYDN_TEST_CLOCK": str(clock)})
        return json.loads(result.stdout)

    def killed_launch(self, hang):
        """An attempt whose launch was killed while the runtime was `hang` (a file the engine reads)."""
        attempt = self.reserve()
        self.fixture.approve(self.run_id, attempt, self.runner)
        (self.engine / hang).write_text("")
        launch = request("launch", run_id=self.run_id, attempt_id=attempt)
        with self.fixture.launch_client(launch, self.runner):
            deadline = time.monotonic() + START_WAIT
            while not (self.engine / "hanging").exists():
                self.assertLess(time.monotonic(), deadline, "the launch never reached the runtime")
                time.sleep(0.1)
        (self.engine / hang).unlink()
        found = self.attempt(attempt)
        self.assertEqual(found["disposition"], "running", found)
        self.assertNotIn("execution", found, "the killed launch recorded a container")
        return attempt

    def attempt(self, attempt):
        return next(a for a in self.inspect()["attempts"] if a["id"] == attempt)

    def after_the_lease(self):
        """A clock reading past the run's lease, which nothing renews once the launch is gone."""
        return int(time.time() * 1000) + 31 * 60 * 1000

    def assert_a_new_check_can_launch(self, settled):
        again = self.fixture.request(request(
            "submit", run_id=self.run_id, expected_revision=self.inspect()["revision"],
            input={"kind": "reserve", "verifier": "unit", "subject": self.tree}))
        self.assertEqual(again["disposition"], "reserved", again)
        self.assertNotEqual(again["attempt_id"], settled)

    def settle(self, attempt):
        """Continue until the attempt is finished, or fail after a bound."""
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            report = self.proceed()
            found = next(a for a in self.inspect()["attempts"] if a["id"] == attempt)
            if found["disposition"] == "finished":
                return found["receipt"]
            time.sleep(0.3)
        self.fail(f"the attempt never settled: {report['next_action']}")

    def test_a_container_that_failed_to_start_settles_with_the_runtimes_reason(self):
        self.engine_says(CREATED, start_err="failed to create shim task: exit code 127\n")
        attempt = self.launch()
        receipt = self.settle(attempt)
        self.assertEqual(receipt["outcome"], "launch_unavailable", receipt)
        self.assertIn("failed to create shim task", json.dumps(receipt))
        # The container Haydn made is removed once the attempt is settled.
        self.assertIn(CONTAINER, (self.engine / "removed").read_text())
        # A new check is not refused as "another attempt is still running".
        again = self.fixture.request(request(
            "submit", run_id=self.run_id, expected_revision=self.inspect()["revision"],
            input={"kind": "reserve", "verifier": "unit", "subject": self.tree}))
        self.assertEqual(again["disposition"], "reserved", again)
        self.assertNotEqual(again["attempt_id"], attempt)

    def test_a_container_the_runtime_no_longer_holds_settles(self):
        self.engine_says(RUNNING)
        attempt = self.launch()
        deadline = time.monotonic() + START_WAIT
        while not (self.engine / "calls.log").exists() or "container start" not in (
                self.engine / "calls.log").read_text():
            self.assertLess(time.monotonic(), deadline, "the container never started")
            self.proceed()
            time.sleep(0.2)
        (self.engine / "gone").write_text("")
        receipt = self.settle(attempt)
        self.assertEqual(receipt["outcome"], "launch_unavailable", receipt)
        self.assertIn("no such container", json.dumps(receipt).lower())

    def test_a_container_that_is_not_the_attempts_settles_and_is_left_alone(self):
        """The runtime answers for the recorded identity with another attempt's container."""
        self.engine_says(RUNNING)
        attempt = self.launch()
        deadline = time.monotonic() + START_WAIT
        while not (self.engine / "calls.log").exists() or "container start" not in (
                self.engine / "calls.log").read_text():
            self.assertLess(time.monotonic(), deadline, "the container never started")
            self.proceed()
            time.sleep(0.2)
        (self.engine / "label").write_text("another-attempt")
        receipt = self.settle(attempt)
        self.assertEqual(receipt["outcome"], "launch_unavailable", receipt)
        self.assertIn("is not this attempt's", json.dumps(receipt))
        removed = (self.engine / "removed")
        self.assertNotIn(
            CONTAINER, removed.read_text() if removed.exists() else "",
            "a container that is not Haydn's was removed")

    def test_cancel_uses_the_runner_the_attempt_recorded(self):
        self.engine_says(RUNNING)
        attempt = self.launch()
        deadline = time.monotonic() + START_WAIT
        while not (self.engine / "calls.log").exists() or "container start" not in (
                self.engine / "calls.log").read_text():
            self.assertLess(time.monotonic(), deadline, "the container never started")
            self.proceed()
            time.sleep(0.2)
        cancelled = json.loads(self.fixture.cli(
            "cancel", "--store", self.fixture.store, "--run", self.run_id, "--attempt", attempt,
            "--request-id", str(uuid.uuid4())).stdout)
        self.assertEqual(cancelled["disposition"], "cancellation_recorded", cancelled)
        self.assertNotIn("unavailable", json.dumps(cancelled["stop"]), cancelled)
        self.assertTrue((self.engine / "killed").exists(), "the recorded runner was not asked to stop")

    def test_a_launch_killed_before_it_created_a_container_settles_as_never_started(self):
        self.engine_says(gone="")
        attempt = self.killed_launch("hang_volume")
        # While the launch may still be creating its container, continue waits and says so.
        waiting = self.proceed()
        self.assertEqual(waiting["stop"]["reason"], "repeated", waiting)
        self.assertEqual(waiting["next_action"]["action"], "reconcile_attempt", waiting)
        self.assertIn("lease", waiting["transitions"][-1]["response"]["reason"], waiting)
        self.assertEqual(self.attempt(attempt)["disposition"], "running")
        # Once nothing can launch it, the attempt settles as an environment outcome.
        self.proceed(self.after_the_lease())
        found = self.attempt(attempt)
        self.assertEqual(found["disposition"], "finished", found)
        self.assertEqual(found["receipt"]["outcome"], "launch_unavailable", found)
        self.assertIn("recorded a container", json.dumps(found["receipt"]))
        # What the launch may have left behind was released, and the run can check again.
        self.assertIn("rm --force haydn-%s-tree" % attempt, (self.engine / "calls.log").read_text())
        self.assert_a_new_check_can_launch(attempt)

    def test_a_container_the_killed_launch_created_is_adopted_and_observed(self):
        self.engine_says('{"Status":"exited","ExitCode":0,"StartedAt":"2026-12-05T10:00:00Z","Error":""}')
        attempt = self.killed_launch("hang_create")
        self.proceed(self.after_the_lease())
        found = self.attempt(attempt)
        self.assertEqual(found["disposition"], "finished", found)
        self.assertEqual(found["receipt"]["outcome"], "command_succeeded", found)
        self.assertEqual(found["execution"]["execution_id"], CONTAINER, found)
        self.assertIn(CONTAINER, (self.engine / "removed").read_text())
        self.assert_a_new_check_can_launch(attempt)

    def test_cancel_settles_an_attempt_that_recorded_no_container(self):
        self.engine_says(gone="")
        attempt = self.killed_launch("hang_volume")
        cancelled = json.loads(self.fixture.cli(
            "cancel", "--store", self.fixture.store, "--run", self.run_id, "--attempt", attempt,
            "--request-id", str(uuid.uuid4())).stdout)
        self.assertEqual(cancelled["disposition"], "cancellation_recorded", cancelled)
        self.assertEqual(cancelled["state"], "finished", cancelled)
        found = self.attempt(attempt)
        self.assertEqual(found["receipt"]["outcome"], "launch_unavailable", found)
        self.assertIn("cancelled", json.dumps(found["receipt"]))
        self.assert_a_new_check_can_launch(attempt)

    def test_a_created_container_whose_supervisor_died_before_starting_it_settles(self):
        """PROD sibling: the container was recorded `created` and its supervisor never started it."""
        self.engine_says(
            '{"Status":"created","ExitCode":0,"StartedAt":"0001-01-01T00:00:00Z","Error":""}',
            hang_start="")
        attempt = self.reserve()
        self.fixture.approve(self.run_id, attempt, self.runner)
        launch = request("launch", run_id=self.run_id, attempt_id=attempt)
        with self.fixture.launch_client(launch, self.runner):
            deadline = time.monotonic() + START_WAIT
            while not (self.engine / "hanging").exists():
                self.assertLess(time.monotonic(), deadline, "the supervisor never reached the start")
                time.sleep(0.05)
            # Killed while it waits on the runtime's start, before the command ran.
            os.kill(self.attempt(attempt)["execution"]["supervisor_pid"], signal.SIGKILL)
        # Within the run's lease the supervisor may still start it: continue waits and says so.
        waiting = self.proceed()
        self.assertEqual(waiting["stop"]["reason"], "repeated", waiting)
        reason = waiting["transitions"][-1]["response"]["reason"]
        self.assertIn("lease", reason, waiting)
        self.assertIn("cancelled", reason, waiting)
        self.assertEqual(self.attempt(attempt)["disposition"], "running")
        # Once the launch is gone, the attempt settles as an environment outcome and is removed.
        self.proceed(self.after_the_lease())
        found = self.attempt(attempt)
        self.assertEqual(found["disposition"], "finished", found)
        self.assertEqual(found["receipt"]["outcome"], "launch_unavailable", found)
        self.assertIn("before starting the container", json.dumps(found["receipt"]))
        self.assertIn(CONTAINER, (self.engine / "removed").read_text())
        self.assert_a_new_check_can_launch(attempt)


if __name__ == "__main__":
    unittest.main()
