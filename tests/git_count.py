"""Start-up cost (ADR 0101 follow-up): how many git processes one haydn
process starts. `--help` and `--version` start none; a hook event reads the
project's policy at most once and only when something needs it. Counted
through GIT_TRACE, not timed, so the guard does not depend on the machine.
"""

import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time
import unittest

from conformance import BINARY
from egress import IDENTITY, Scene, token
from report_gates import ReportCase

# Measured on this change; a regression guard, so a higher number fails.
# Before it, `--help` started 4 git processes and a hook with no run 4.
HOOK_NO_RUN_MAX = 0  # a read hook with no run starts no git
# A push the gate parses, with a warm project key: the gate's own analysis
# (toplevel, branch, remotes, ref checks) and 3 each for the one policy read
# and the run lookup (toplevel, common dir, key check). Before this change a
# process read the policy at start and again at the gate: 18 on a cold key.
HOOK_GATE_MAX = 15
HOOK_REDACT_MAX = 6  # two secrets in one command: one policy read, 3 more for the run lookup
# A check of a run whose home holds HOME_FILES files: it composes the run's
# snapshots from the project and the home. Before this change each composition
# hashed and read every home file with its own process, found the home again
# each time, and this check started over 430 git processes; it started about 90 while it
# stopped at the reservation. It now runs on to the receipt (a host process, approved
# automatically), which adds the approval, the launch and the receipt: 98 with no home
# file and one more for each.
HOME_FILES = 8
CHECK_MAX = 115


def git_processes(trace):
    """Git processes in a GIT_TRACE file: one `built-in` or `exec` line each."""
    if not trace.exists():
        return 0
    return sum(
        1 for line in trace.read_text(errors="replace").splitlines()
        if " built-in: git " in line or " exec: git " in line
    )


class GitCount(unittest.TestCase):
    def setUp(self):
        self.scene = Scene(self)
        self.trace = self.scene.root / "trace"
        # The first read of a project works out its key and keeps it; the
        # counts below are those of every later process.
        self.gate("prime")

    def traced(self, *argv, payload=None, event=None):
        self.trace.unlink(missing_ok=True)
        env = {**os.environ, **self.scene.env, "GIT_TRACE": str(self.trace)}
        result = subprocess.run(
            [BINARY, *argv], cwd=self.scene.repo, input=payload, text=True,
            capture_output=True, timeout=90, env=env,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        count = git_processes(self.trace)
        if os.environ.get('HAYDN_SHOW_COUNTS'):
            print('git', argv[:2], count)
        return count

    def hook(self, payload, event="pre-tool-use"):
        return self.traced("hook", event, "--store", str(self.scene.store),
                           payload=json.dumps(payload))

    def test_help_and_version_start_no_git(self):
        self.assertEqual(self.traced("--help"), 0)
        self.assertEqual(self.traced("--version"), 0)

    def test_hook_event_with_no_run(self):
        count = self.hook({"cwd": str(self.scene.repo), "session_id": "s1", "tool_use_id": "t1",
                           "tool_name": "Read", "tool_input": {"file_path": "README.md"}})
        self.assertLessEqual(count, HOOK_NO_RUN_MAX, count)

    def gate(self, call):
        return self.hook({"cwd": str(self.scene.repo), "session_id": "s1", "tool_use_id": call,
                          "tool_name": "Bash",
                          "tool_input": {"command": f"git push origin main # {token()}"}})

    def test_hook_event_at_the_egress_gate(self):
        count = self.gate("t2")
        self.assertLessEqual(count, HOOK_GATE_MAX, count)

    def test_two_secrets_cost_no_second_policy_read(self):
        # Two redactions in one process share one read of the policy.
        count = self.hook({"cwd": str(self.scene.repo), "session_id": "s1", "tool_use_id": "t3",
                           "tool_name": "Bash",
                           "tool_input": {"command": f"echo {token('b')} {token('c')}"}})
        self.assertLessEqual(count, HOOK_REDACT_MAX, count)


class CheckCount(ReportCase):
    def test_a_check_reads_each_home_file_once(self):
        toml = (
            'schema_version = 1\n[[verifications]]\nid = "unit"\nstage = "verify"\n'
            'argv = ["/bin/sh", "test.sh"]\ncriterion = "CONTRIBUTING.md"\n'
        )
        # Counted on a host process, whatever runner the machine configures.
        self.config.write_text("", encoding="utf-8")
        files = {f".haydn/levers/count/{number}.txt": f"{number}\n" for number in range(HOME_FILES)}
        self.commit(toml, files={"test.sh": "true\n", **files})
        self.start()
        trace = self.folder / "trace"
        done = self.fixture.cli("check", "--store", self.fixture.store, "unit", check=False,
                                env={**self.env, "GIT_TRACE": str(trace)})
        self.assertEqual(done.returncode, 0, done.stderr)
        count = git_processes(trace)
        if os.environ.get('HAYDN_SHOW_COUNTS'):
            print('git check', count)
        self.assertLessEqual(count, CHECK_MAX, count)


class Wall(unittest.TestCase):
    @unittest.skipUnless(os.environ.get("HAYDN_MEASURE_WALL"), "information only")
    def test_median_wall_time(self):
        scene = Scene(self)
        payload = json.dumps({"cwd": str(scene.repo), "session_id": "s", "tool_use_id": "t",
                              "tool_name": "Read", "tool_input": {"file_path": "README.md"}})
        env = {**os.environ, **scene.env}
        for name, argv, data in (("--help", ["--help"], None),
                                 ("hook", ["hook", "pre-tool-use", "--store", str(scene.store)], payload)):
            times = []
            for _ in range(20):
                start = time.perf_counter()
                subprocess.run([BINARY, *argv], cwd=scene.repo, input=data, text=True,
                               capture_output=True, env=env)
                times.append((time.perf_counter() - start) * 1000)
            print(f"wall {name}: median {statistics.median(times):.1f} ms")


if __name__ == "__main__":
    unittest.main()
