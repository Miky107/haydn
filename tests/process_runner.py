import json
import os
from pathlib import Path
import tempfile
import unittest

from conformance import Fixture, opening, request, schema_errors


TARGET = "refs/haydn-test/target"
POLICY = "refs/haydn-test/policy"
# Hides any docker or podman client on the developer's PATH.
NO_CONTAINERS = {**os.environ, "PATH": "/usr/bin:/bin"}


def policy(isolation):
    table = f'[verification]\nisolation = "{isolation}"\n' if isolation else ""
    return (
        'schema_version = 1\n'
        f'[delivery]\ntarget_ref = "{TARGET}"\npolicy_ref = "{POLICY}"\n'
        'required_verifiers = ["export"]\nindependent_review = false\n'
        f'{table}'
        '[[verifications]]\nid = "export"\nstage = "verify"\n'
        'argv = ["/bin/sh", "verify.sh"]\ncriterion = "CONTRIBUTING.md"\n'
        '[verifications.case_report]\nformat = "tap13"\nrequired_cases = ["header"]\n'
        'verifier_inputs = ["verify.sh"]\n'
    )


SCRUBBED = 'test -z "${DOCKER_HOST:-}${HAYDN_LEAK:-}"\n'
# The host runtime runs in the developer's environment: their variables reach the check.
DEVELOPER = 'test "$HAYDN_LEAK" = 1 && test "$DOCKER_HOST" = unix:///nowhere\n'
VERIFY = (
    'set -eu\n'
    'test "$(head -n 1 src/export.csv)" = id,total\n'
    '@ENVIRONMENT@'
    'test "$(ulimit -n)" -le 1024\n'
    'touch scratch-only\n'
    "printf 'TAP version 13\\n1..1\\nok 1 - header\\n'\n"
)


class ProcessRunner(unittest.TestCase):
    def verify(self, isolation, runtime="process"):
        with tempfile.TemporaryDirectory() as directory:
            fixture = Fixture(directory)
            baseline = fixture.tree({
                "CONTRIBUTING.md": "Run the export verifier before delivering.\n",
                ".haydn.toml": policy(isolation), "verify.sh": VERIFY.replace(
                    "@ENVIRONMENT@", SCRUBBED if runtime == "process" else DEVELOPER),
                "src/export.csv": "total,id\n",
            })
            candidate = fixture.tree({"src/export.csv": "id,total\n"})
            (fixture.repo / "src/export.csv").write_text("untracked-worktree-content\n")
            fixture.git("update-ref", TARGET, baseline)
            fixture.git("update-ref", POLICY, baseline)
            opened = opening(TARGET)
            opened["input"]["policy_ref"] = POLICY
            run = fixture.request(opened)["run_id"]
            inspect = request("inspect", run_id=run)
            reserved = fixture.request(request(
                "submit", run_id=run, expected_revision=fixture.request(inspect)["revision"],
                input={"kind": "reserve", "verifier": "export", "subject": candidate},
            ))
            attempt = reserved["attempt_id"]
            outputs = {}
            outputs["approve"] = fixture.apply(
                ("approve", "--store", fixture.store, "--run", run, "--attempt", attempt,
                 *(("--runtime", "process") if runtime == "process" else ())),
                env=NO_CONTAINERS,
            )
            launch = request("launch", run_id=run, attempt_id=attempt)
            claimed = json.loads(fixture.cli(
                "coordinator", "--store", fixture.store, "--runtime", runtime,
                payload=json.dumps(launch),
                env={**NO_CONTAINERS, "HAYDN_LEAK": "1", "DOCKER_HOST": "unix:///nowhere"},
            ).stdout)
            self.assertEqual(claimed["disposition"], "launch_claimed", claimed)
            receipt = fixture.request(inspect)["attempts"][-1]["receipt"]
            outputs["status"] = json.loads(
                fixture.cli("status", "--store", fixture.store, "--run", run).stdout)
            outputs["history"] = json.loads(
                fixture.cli("history", "--store", fixture.store, "--run", run).stdout)
            outputs["discover"] = json.loads(fixture.cli(
                "discover", "--repo", ".", "--policy-ref", baseline, env=NO_CONTAINERS,
            ).stdout)
            preview = fixture.request(request("inspect", run_id=run, delivery_subject=candidate))
            self.assertFalse((fixture.repo / "scratch-only").exists())
            self.assertEqual((fixture.repo / "src/export.csv").read_text(),
                             "untracked-worktree-content\n")
            published = json.loads(fixture.cli("version", "--json").stdout)["outputs"]
            for entry in (entry for entry in published if entry["command"] in outputs):
                schema = json.loads(fixture.cli("schema", entry["name"]).stdout)
                self.assertEqual(schema_errors(outputs[entry["command"]], schema), [], entry["name"])
            return outputs, receipt, preview["evidence"]["blockers"]

    def assert_enforcement_is_honest(self, enforcement):
        controls = {control["control"]: control for control in enforcement["controls"]}
        self.assertEqual(
            [control["control"] for control in enforcement["controls"]],
            ["cpu_time", "memory", "open_files", "processes", "network"], enforcement)
        for control in controls.values():
            # A control the platform could not apply says so, and never claims a limit.
            self.assertEqual(
                control["detail"].startswith("not enforced"), not control["enforced"], control)
            self.assertEqual(control["enforced"] and control["control"] != "network",
                             "limit" in control, control)
        for kind in ("cpu_time", "open_files"):
            self.assertTrue(controls[kind]["enforced"], controls[kind])
        self.assertLessEqual(controls["open_files"]["limit"], 1024)

    def test_verification_runs_as_a_host_process_without_docker(self):
        outputs, receipt, blockers = self.verify(None)
        approval = outputs["approve"]
        self.assertEqual(approval["disposition"], "approved", approval)
        self.assertEqual(approval["runner"], "process:host")
        self.assertEqual(approval["isolation"], "process")
        self.assertEqual(approval["warning"]["code"], "container_isolation_recommended")
        self.assertEqual(approval["warning"]["reason"], "process_requested")
        self.assertEqual(receipt["isolation"], "process", receipt)
        self.assertEqual((receipt["runner"], receipt["exit_code"]), ("process:host", 0), receipt)
        self.assertEqual(receipt["outcome"], "command_succeeded", receipt)
        self.assert_enforcement_is_honest(receipt["enforcement"])
        self.assertEqual(outputs["status"]["current_attempt"]["isolation"], "process")
        steps = [step for revision in outputs["history"]["revisions"]
                 for step in revision["attempts"]]
        self.assertEqual(steps[-1]["isolation"], "process")
        readiness = outputs["discover"]["verification_runtime"]
        self.assertFalse(readiness["container_runtime_responded"])
        self.assertNotIn("warning", readiness)
        self.assertEqual(blockers, [])

    def test_the_default_runtime_is_a_host_process_in_the_developers_environment(self):
        outputs, receipt, blockers = self.verify(None, runtime="host")
        approval = outputs["approve"]
        self.assertEqual(approval["disposition"], "approved", approval)
        self.assertEqual(approval["runner"], "process:developer")
        self.assertEqual(approval["isolation"], "process")
        self.assertNotIn("warning", approval)
        self.assertEqual(receipt["isolation"], "process", receipt)
        self.assertEqual(receipt["runner"], "process:developer", receipt)
        self.assertEqual(receipt["outcome"], "command_succeeded", receipt)
        network = [c for c in receipt["enforcement"]["controls"] if c["control"] == "network"]
        self.assertFalse(network[0]["enforced"], network)
        self.assertEqual(blockers, [])

    def test_a_policy_requiring_containers_leaves_a_process_receipt_unmet(self):
        _, receipt, blockers = self.verify("container")
        self.assertEqual(receipt["outcome"], "command_succeeded", receipt)
        self.assertEqual(blockers, [{
            "requirement": "export", "reason": "isolation_below_required",
            "hint": blockers[0]["hint"],
            "isolation": {"required": "container", "observed": "process"},
        }])
        self.assertIn("stronger runner", blockers[0]["hint"])


if __name__ == "__main__":
    unittest.main()
