from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import shlex
import sqlite3
import subprocess
import tempfile
import time
from threading import Event
import unittest
import uuid
from datetime import datetime, timezone

from conformance import Fixture, docker_argv, opening, request

# A verifier bound to a client outside the run's first scope.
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


class ScopeRevisionTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-scope-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(self.folder)
        self.baseline = self.fixture.tree({
            **CLIENT_FILES,
            "producer/item": "original\n",
            "clients/notes": "original\n",
            ".haydn.toml": (
                'schema_version = 1\n[delivery]\ntarget_ref = "refs/haydn-test/target"\n'
                'required_verifiers = ["client-export"]\nindependent_review = false\n' + CLIENT_POLICY
            ),
        })
        self.fixture.git("update-ref", "refs/haydn-test/target", self.baseline)
        self.candidate = self.fixture.tree({"clients/notes": "changed\n"})
        opened = opening(self.baseline)
        opened["input"]["scope"] = ["producer", "clients"]
        self.run = self.fixture.request(opened)["run_id"]

    def state(self):
        return self.fixture.request(request("inspect", run_id=self.run))

    def submit(self, kind, **values):
        return self.fixture.request(request("submit", run_id=self.run, expected_revision=self.state()["revision"],
                                            input={"kind": kind, **values}))

    def revise(self, paths, *, before_confirm=None):
        args = self.fixture.scope_revision_argv(self.run, self.state()["revision"], paths, "Revise the local CSV scope")
        return self.fixture.confirm(args, "revise", before_confirm=before_confirm)

    def reserve(self, runner, subject):
        reserved = self.submit("reserve", verifier="client-export", subject=subject)
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        attempt = reserved["attempt_id"]
        self.assertEqual(self.fixture.approve(self.run, attempt, runner)["disposition"], "approved")
        return attempt

    def starts(self, runner, attempt, since):
        return subprocess.check_output([
            *docker_argv(runner), "events", "--since", since.isoformat(), "--until", datetime.now(timezone.utc).isoformat(),
            "--filter", f"label=org.haydn.attempt={attempt}", "--filter", "event=start", "--format", "{{.Actor.ID}}",
        ], text=True, timeout=10).splitlines()

    def delayed_runner(self, runner, operation):
        entered = self.folder / f"{operation}-entered"
        release = self.folder / f"{operation}-release"
        wrapper = self.folder / f"docker-{operation}-fixture"
        actual = shlex.quote(runner[runner.index("--container-client") + 1])
        wrapper.write_text(
            f"#!/bin/sh\nset -eu\nif [ \"$3\" = container ] && [ \"$4\" = {shlex.quote(operation)} ]; then\n"
            f"  /usr/bin/touch {shlex.quote(str(entered))}\n  count=0\n"
            f"  while [ ! -f {shlex.quote(str(release))} ]; do\n"
            "    [ \"$count\" -lt 150 ] || exit 2\n    count=$((count+1))\n    /bin/sleep 0.05\n  done\nfi\n"
            f"exec {actual} \"$@\"\n",
        )
        wrapper.chmod(0o700)
        delayed = runner.copy()
        delayed[delayed.index("--container-client") + 1] = str(wrapper)
        return delayed, entered, release

    def wait_for_entry(self, entered):
        deadline = time.monotonic() + 6
        while not entered.exists() and time.monotonic() < deadline:
            time.sleep(0.02)
        self.assertTrue(entered.exists(), f"the fixture did not observe {entered.name}")

    def test_requires_an_operator_and_records_one_exact_revision(self):
        initial = self.state()
        rejected = self.submit("revise_scope", scope=["producer"], reason="Keep the producer scope")
        self.assertEqual(rejected["disposition"], "rejected")
        self.assertEqual(self.state(), initial)
        args = self.fixture.scope_revision_argv(self.run, initial["revision"], ["producer"], "Keep the producer scope")
        denied = self.fixture.cli(*args, check=False)
        self.assertNotEqual(denied.returncode, 0)
        self.assertRegex(denied.stderr, r"Request ap-[0-9a-f]{8}")
        stale = self.revise(["producer"], before_confirm=lambda: self.submit("arm_checkpoint", verifier="unrelated"))
        self.assertEqual(stale["disposition"], "stale")
        self.assertEqual(self.state()["scope"], initial["scope"])

        present = self.state()
        decision = str(uuid.uuid4())
        args = self.fixture.scope_revision_argv(self.run, present["revision"], ["producer", "producer/item"],
                                                "Keep the producer scope", decision)
        revised = self.fixture.confirm(args, "revise")
        self.assertEqual(revised["disposition"], "scope_revised", revised)
        self.assertEqual(json.loads(self.fixture.cli(*args).stdout), revised)
        recorded = self.fixture.request(request("inspect", run_id=self.run, request_id=decision))
        self.assertEqual(recorded["decision"], revised)
        entry = revised["scope_revision"]
        self.assertEqual(entry["scope"], ["producer"])
        self.assertEqual(entry["previous_scope"], initial["scope"])
        self.assertEqual(entry["predecessor"], present["revision"])
        self.assertEqual(entry["source"], "local_operator")
        self.assertEqual(entry["reason"], "Keep the producer scope")
        self.assertEqual(self.state()["scope_revisions"], [entry])
        self.assertEqual(self.state()["checkpoints"], present["checkpoints"])
        self.assertEqual(self.revise([])["scope_revision"]["scope"], [])
        self.assertEqual([binding["id"] for binding in self.state()["verifications"]], ["client-export"])

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_narrowing_retires_an_approved_attempt_and_keeps_old_evidence(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        started = datetime.now(timezone.utc)
        finished = self.reserve(runner, self.baseline)
        self.fixture.request(request("launch", run_id=self.run, attempt_id=finished), runner)
        old = self.state()["attempts"][-1]
        self.assertEqual(old["receipt"]["outcome"], "command_succeeded")
        waiting = self.reserve(runner, self.candidate)
        pending = self.state()["attempts"][-1]
        self.assertEqual(pending["scope_at_reservation"], ["producer", "clients"])
        revised = self.revise(["producer"])
        self.assertEqual(revised["scope_revision"]["retired_attempts"], [waiting])
        self.assertEqual(self.state()["attempts"][0], old)
        denied = self.fixture.request(request("launch", run_id=self.run, attempt_id=waiting), runner)
        self.assertEqual(denied["state"], "retired")
        self.assertEqual(self.starts(runner, waiting, started), [])
        handoff = json.loads(self.fixture.cli("handoff", "--store", self.fixture.store,
                                              "--run", self.run, "--subject", self.candidate).stdout)
        self.assertEqual(handoff["verification"]["disposition"], "verification_outside_scope")
        self.assertEqual(handoff["verification"]["paths"], ["clients/notes"])
        self.assertEqual(handoff["delivery"]["disposition"], "delivery_pending")
        blockers = [{k: b[k] for k in ("requirement", "reason")}
                    for b in handoff["delivery"]["evidence"]["blockers"]]
        self.assertIn({"requirement": "scope", "reason": "candidate_outside_run_scope"}, blockers)
        self.assertIn({"requirement": "client-export", "reason": "required_verifier_unavailable"}, blockers)

        self.assertEqual(self.revise(["producer", "clients"])["disposition"], "scope_revised")
        handoff = json.loads(self.fixture.cli("handoff", "--store", self.fixture.store,
                                              "--run", self.run, "--subject", self.baseline).stdout)
        self.assertEqual(handoff["verification"]["checks"][0]["attempt_id"], finished)
        self.assertEqual(handoff["verification"]["checks"][0]["disposition"], "configured_cases_reported_pass")

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_operator_approval_stays_bound_to_the_presented_revision(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        reserved = self.submit("reserve", verifier="client-export", subject=self.candidate)
        attempt = reserved["attempt_id"]
        result = self.fixture.confirm(("approve", "--store", self.fixture.store,
                                       "--run", self.run, "--attempt", attempt, *runner),
                                      "approve", before_confirm=lambda: self.revise(["producer"]))
        self.assertEqual(result["disposition"], "stale")
        recorded = self.state()["attempts"][-1]
        self.assertEqual(recorded["disposition"], "retired")
        self.assertIsNone(recorded["runner"])
        self.assertIsNone(recorded["receipt"])

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_revision_fences_a_claimed_start_and_preserves_a_running_effect(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        started = datetime.now(timezone.utc)
        delayed, creating, release = self.delayed_runner(runner, "create")
        attempt = self.reserve(delayed, self.baseline)
        with self.fixture.launch_client(request("launch", run_id=self.run, attempt_id=attempt), delayed) as child:
            self.wait_for_entry(creating)
            revised = self.revise(["producer"])
            self.assertEqual(revised["scope_revision"]["reconciling_attempts"], [attempt])
            self.assertEqual(self.revise(["producer", "clients"])["disposition"], "scope_revised")
            release.touch()
            self.assertEqual(child.wait(timeout=12), 0)
            self.assertEqual(json.loads(child.stdout.read())["disposition"], "launch_claimed")
        fenced = self.state()["attempts"][-1]
        self.assertEqual(fenced["disposition"], "retired")
        self.assertEqual(fenced["receipt"]["outcome"], "scope_changed_before_start")
        self.assertEqual(self.starts(runner, attempt, started), [])
        containers = subprocess.check_output([
            *docker_argv(runner), "container", "ls", "-aq", "--filter", f"label=org.haydn.attempt={attempt}",
        ], text=True, timeout=10)
        self.assertEqual(containers.splitlines(), [])

        slow = self.fixture.tree({"clients/load.sh": "sleep 5\n" + CLIENT_FILES["clients/load.sh"]})
        delayed, starting, release = self.delayed_runner(runner, "start")
        attempt = self.reserve(delayed, slow)
        with self.fixture.launch_client(request("launch", run_id=self.run, attempt_id=attempt), delayed) as child:
            try:
                self.wait_for_entry(starting)
                container = self.state()["attempts"][-1]["execution"]["execution_id"]
                with sqlite3.connect(self.fixture.store, timeout=0) as competitor:
                    with self.assertRaisesRegex(sqlite3.OperationalError, "locked"):
                        competitor.execute("BEGIN IMMEDIATE")
                prompted = Event()
                with ThreadPoolExecutor(max_workers=1) as pool:
                    revision = pool.submit(self.revise, ["producer"], before_confirm=prompted.set)
                    try:
                        self.assertTrue(prompted.wait(timeout=5), "scope confirmation prompt was unavailable")
                        self.assertEqual(self.state()["scope"], ["clients", "producer"])
                    finally:
                        release.touch()
                    revised = revision.result(timeout=10)
            finally:
                release.touch()
            self.assertEqual(revised["scope_revision"]["reconciling_attempts"], [attempt])
            self.assertEqual(self.state()["attempts"][-1]["disposition"], "running")
            self.assertEqual(child.wait(timeout=12), 0)
        recorded = self.state()["attempts"][-1]
        self.assertEqual(recorded["scope_at_reservation"], ["clients", "producer"])
        self.assertEqual(recorded["receipt"]["provider_execution_id"], container)
        self.assertEqual(recorded["receipt"]["outcome"], "command_succeeded")
        self.assertEqual(self.starts(runner, attempt, started), [container])


if __name__ == "__main__":
    unittest.main(verbosity=2)
