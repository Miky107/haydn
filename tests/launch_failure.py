"""An attempt whose container never ran settles, and cancel needs no runner flags.

PROD, 0.7.0: the container failed at create ("failed to create shim task", exit code 127)
and stayed `created`; after `docker rm` the runtime said "No such container". Reconcile
answered pending both times, every new check was refused as "another attempt is still
running", and the run was abandoned. A fake container client reproduces both answers.
"""

import json
import os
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
"container create")
  for a in "$@"; do case "$a" in org.haydn.attempt=*) echo "${a#org.haydn.attempt=}" > "$d/attempt";; esac; done
  echo %(id)s ;;
"container start") [ -f "$d/start.err" ] && { cat "$d/start.err" >&2; exit 1; }; exit 0 ;;
"container wait") sleep 4 ;;
"container inspect")
  [ -f "$d/gone" ] && { echo "Error response from daemon: No such container: x" >&2; exit 1; }
  label=$([ -f "$d/label" ] && cat "$d/label" || cat "$d/attempt")
  echo "{\"Id\":\"%(id)s\",\"Image\":\"%(image)s\",\"Config\":{\"Labels\":{\"org.haydn.attempt\":\"$label\"}},\"State\":$(cat "$d/state")}" ;;
"container rm") [ -f "$d/gone" ] && { echo "Error response from daemon: No such container: x" >&2; exit 1; }; echo "$*" >> "$d/removed" ;;
"container kill") touch "$d/killed" ;;
esac
""" % {"id": CONTAINER, "image": IMAGE}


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

    def proceed(self):
        result = self.fixture.cli(
            "continue", "--store", self.fixture.store, "--run", self.run_id,
            "--request-id", str(uuid.uuid4()), "--max-transitions", "4")
        return json.loads(result.stdout)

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
        deadline = time.monotonic() + 15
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
        deadline = time.monotonic() + 15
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
        deadline = time.monotonic() + 15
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


if __name__ == "__main__":
    unittest.main()
