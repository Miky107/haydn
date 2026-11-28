import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import tomllib
import unittest

from conformance import BINARY, Fixture, opening, request, schema_errors


METRIC_POLICY = (
    '[[verifications]]\nid = "score"\nstage = "verify"\n'
    'path_prefixes = ["src/score.workflow"]\nargv = ["/bin/sh", "score.sh"]\n'
    'criterion = "CONTRIBUTING.md#complexity"\n'
    '[verifications.metric_report]\nschema_version = 1\nverifier_inputs = ["score.sh", "score.conf"]\n'
    '[verifications.metric_report.provider]\nname = "workflow-meter"\nversion = "1.2.0"\n'
    'method = "workflow-branches-v1"\nconfiguration = "repository-default"\n'
)

METRIC_SCRIPT = '''set -eu
file=src/score.workflow
bytes=$(wc -c < "$file")
lines=$(wc -l < "$file")
checks=$(awk '/^check / { n++ } END { print n+0 }' "$file")
profile=$(cat score.conf)
if grep -q '^profile alternate$' "$file"; then profile=alternate; fi
if grep -q '^profile invalid-span$' "$file"; then lines=999; fi
printf '{"schema_version":1,"provider":{"name":"workflow-meter","version":"1.2.0",'
printf '"method":"workflow-branches-v1","configuration":"%s"},"files":[{"path":"%s","units":[' "$profile" "$file"
printf '{"symbol":["export"],"span":{"start_byte":0,"end_byte":%s,"start_line":1,"end_line":%s},' "$((bytes-1))" "$lines"
printf '"scores":{"cyclomatic":%s,"cognitive":%s}}]}]}\\n' "$((checks+1))" "$checks"
'''

METRIC_BASE = "workflow export\ncheck ready\ncheck valid\nend\n"
METRIC_CANDIDATE = "workflow export\ncheck ready\nend\n"

def metric_proposal(candidate, verifier="suggested-score"):
    binding, = tomllib.loads(METRIC_POLICY)["verifications"]
    binding["id"] = verifier
    binding["argv"] = shlex.split(candidate["command"])
    return {"kind": "propose", "source": candidate["path"], "binding": binding}


class RepositoryMetricsTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-repo-metrics-")
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.baseline = self.fixture.tree({
            "CONTRIBUTING.md": "# Complexity\nUse the existing workflow meter for the export workflow.\n",
            ".haydn.toml": 'schema_version = 1\n' + METRIC_POLICY,
            "score.sh": METRIC_SCRIPT,
            "score.conf": "repository-default\n",
            "src/score.workflow": METRIC_BASE,
            "src/other.rs": "fn other() { if ready { flush(); } }\n",
        })
        self.candidate = self.fixture.tree({
            # Candidate configuration may propose a different meter. The run keeps the approved binding.
            ".haydn.toml": 'schema_version = 1\n' + METRIC_POLICY.replace('id = "score"', 'id = "new-meter"'),
            "src/score.workflow": METRIC_CANDIDATE,
            "src/other.rs": "fn other() { flush(); }\n",
        })
        open_run = opening(self.baseline)
        open_run["input"]["scope"] = []
        self.run = self.fixture.request(open_run)["run_id"]

    def comparison(self, candidate, *, baseline=None):
        result = self.fixture.cli(
            "complexity", "--base", baseline or self.baseline, "--candidate", candidate,
            "--run", self.run, "--store", self.fixture.store,
        )
        report = json.loads(result.stdout)
        schema = json.loads(self.fixture.cli("schema", "complexity-output").stdout)
        self.assertEqual(schema_errors(report, schema), [])
        return report

    def state(self):
        return self.fixture.request(request("inspect", run_id=self.run))

    def verify(self, tree, runner, verifier="score"):
        return self.launch(self.reserve(tree, {"kind": "reserve", "verifier": verifier}), runner)

    def reserve(self, tree, selection):
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.state()["revision"],
            input={**selection, "subject": tree},
        ))
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        return reserved["attempt_id"]

    def launch(self, attempt, runner):
        self.assertEqual(self.fixture.approve(self.run, attempt, runner)["disposition"], "approved")
        launched = self.fixture.request(
            request("launch", run_id=self.run, attempt_id=attempt), runner,
        )
        self.assertEqual(launched["disposition"], "launch_claimed")
        self.assertEqual(self.state()["attempts"][-1]["receipt"]["outcome"], "command_succeeded")
        return attempt

    def test_discovery_and_comparison_leave_missing_receipts_pending(self):
        discovered = json.loads(self.fixture.cli("discover", "--policy-ref", self.baseline).stdout)
        binding, = discovered["verifications"]
        self.assertEqual(binding["id"], "score")
        self.assertEqual(binding["metric_report"]["provider"]["method"], "workflow-branches-v1")
        state = self.state()
        result = self.comparison(self.candidate)
        self.assertEqual(self.state(), state)
        self.assertEqual(state["attempts"], [])
        selection = result["repository_metric_selection"]
        self.assertEqual(selection["policy_tree"], self.baseline)
        self.assertEqual(selection["bindings"][0]["reason"], "baseline metric receipt missing")
        files = {file["path"]: file for file in result["complexity"]["files"]}
        self.assertEqual(files["src/score.workflow"]["status"], "unsupported_dialect")
        self.assertEqual(files["src/other.rs"]["units"][0]["delta"], {"cyclomatic": -1, "cognitive": -1})
        wrong = self.fixture.cli(
            "complexity", "--base", self.candidate, "--candidate", self.baseline,
            "--run", self.run, "--store", self.fixture.store, check=False,
        )
        self.assertNotEqual(wrong.returncode, 0)
        self.assertIn("selected run does not match", wrong.stderr)

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_prefers_exact_approved_receipts_for_an_unbundled_dialect(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        old = self.verify(self.baseline, runner)
        new = self.verify(self.candidate, runner)
        state = self.state()
        result = self.comparison(self.candidate)
        self.assertEqual(state, self.state())
        selection = result["repository_metric_selection"]
        self.assertEqual(selection["bindings"], [{"verifier": "score", "status": "observed", "paths": ["src/score.workflow"]}])
        files = {file["path"]: file for file in result["complexity"]["files"]}
        observed = files["src/score.workflow"]
        self.assertEqual(observed["source"], "repository_receipts")
        self.assertEqual((observed["before_attempt_id"], observed["after_attempt_id"]), (old, new))
        self.assertEqual(observed["metric_provider"]["method"], "workflow-branches-v1")
        unit, = observed["units"]
        self.assertEqual(unit["before"]["scores"], {"cyclomatic": 3, "cognitive": 2})
        self.assertEqual(unit["after"]["scores"], {"cyclomatic": 2, "cognitive": 1})
        self.assertEqual(unit["delta"], {"cyclomatic": -1, "cognitive": -1})
        self.assertEqual(files["src/other.rs"]["metric_provider"]["method"], "rca-function-local-v1")
        isolated = self.fixture.repo.parent / "haydn"
        shutil.copy2(BINARY, isolated)
        without_syntax = json.loads(subprocess.check_output(
            [isolated, "complexity", "--base", self.baseline, "--candidate", self.candidate,
             "--run", self.run, "--store", self.fixture.store],
            cwd=self.fixture.repo, text=True, timeout=20,
        ))
        self.assertIsNone(without_syntax["structural"])
        independent = {file["path"]: file for file in without_syntax["complexity"]["files"]}
        self.assertEqual(independent["src/score.workflow"], observed)
        self.assertEqual(independent["src/other.rs"]["status"], "structural_coverage_gap")

        alternate = self.fixture.tree({"src/score.workflow": "workflow export\nprofile alternate\nend\n"})
        self.verify(alternate, runner)
        mismatched = self.comparison(alternate)
        self.assertIn("differs from the recorded specification",
                      mismatched["repository_metric_selection"]["bindings"][0]["reason"])
        invalid_span = self.fixture.tree({"src/score.workflow": "workflow export\nprofile invalid-span\nend\n"})
        self.verify(invalid_span, runner)
        ungrounded = self.comparison(invalid_span)
        self.assertIn("invalid or ambiguous function measurement",
                      ungrounded["repository_metric_selection"]["bindings"][0]["reason"])
        changed_input = self.fixture.tree({"score.conf": "new-configuration\n"})
        changed = self.comparison(changed_input)
        self.assertEqual(changed["repository_metric_selection"]["bindings"][0]["reason"], "verifier_inputs_changed")

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_competing_receipts_stay_visible_without_selecting_a_binding(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        self.baseline = self.fixture.tree({
            ".haydn.toml": ('schema_version = 1\n' + METRIC_POLICY
                            + METRIC_POLICY.replace('id = "score"', 'id = "other-score"')),
            "src/score.workflow": METRIC_BASE,
        })
        candidate = self.fixture.tree({"src/score.workflow": METRIC_CANDIDATE})
        self.run = self.fixture.request(opening(self.baseline))["run_id"]
        for verifier in ("score", "other-score"):
            self.verify(self.baseline, runner, verifier)
            self.verify(candidate, runner, verifier)
        result = self.comparison(candidate)
        conflict, = result["repository_metric_selection"]["competing_bindings"]
        self.assertEqual(conflict["path"], "src/score.workflow")
        self.assertEqual({item["verifier"] for item in conflict["observations"]}, {"score", "other-score"})
        measure, = result["complexity"]["files"]
        self.assertEqual(measure["status"], "unsupported_dialect")

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_reuses_discovered_proposal_with_matching_approved_attempts(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        self.fixture.git("rm", "--cached", "--", ".haydn.toml")
        directive = "# Complexity\nRun `/bin/sh score.sh` to measure export complexity.\n"
        self.baseline = self.fixture.tree({
            "CONTRIBUTING.md": directive,
            "src/CONTRIBUTING.md": directive,
            "src/score.workflow": METRIC_BASE,
        })
        candidate = self.fixture.tree({"src/score.workflow": METRIC_CANDIDATE})
        self.run = self.fixture.request(opening(self.baseline))["run_id"]
        discovery = json.loads(self.fixture.cli("discover", "--policy-ref", self.baseline,
                                                 "--intent", "complexity").stdout)
        self.assertEqual(discovery["verifications"], [])
        instructions = {item["path"]: item for item in discovery["command_discovery"]["candidates"]}
        proposal = metric_proposal(instructions["CONTRIBUTING.md"])
        old = self.launch(self.reserve(self.baseline, proposal), runner)
        new = self.reserve(candidate, proposal)
        pending_state = self.state()
        pending = self.comparison(candidate)
        diagnosis, = pending["repository_metric_selection"]["proposals"]
        self.assertEqual(diagnosis["status"], "receipt_unavailable")
        self.assertEqual(diagnosis["after_attempt_id"], new)
        self.assertEqual(self.state(), pending_state)

        self.launch(new, runner)
        state = self.state()
        result = self.comparison(candidate)
        repeated = self.comparison(candidate)
        self.assertEqual(result, repeated)
        self.assertEqual(self.state(), state)
        self.assertEqual(state["verifications"], [])
        file, = result["complexity"]["files"]
        self.assertEqual(file["source"], "proposal_receipts")
        self.assertEqual(file["proposal_source"], "CONTRIBUTING.md")
        self.assertEqual((file["before_attempt_id"], file["after_attempt_id"]), (old, new))
        self.assertEqual(file["units"][0]["delta"], {"cyclomatic": -1, "cognitive": -1})

        # A new approved invocation for the same ID with a different source is a different recipe.
        changed_source = metric_proposal(instructions["src/CONTRIBUTING.md"])
        latest = self.launch(self.reserve(candidate, changed_source), runner)
        mismatch = self.comparison(candidate)
        diagnosis, = mismatch["repository_metric_selection"]["proposals"]
        self.assertEqual(diagnosis["after_attempt_id"], latest)
        self.assertEqual(diagnosis["reason"], "metric proposal differs between snapshots")
        self.assertEqual(mismatch["complexity"]["files"][0]["status"], "unsupported_dialect")

        changed_invocation = metric_proposal(instructions["CONTRIBUTING.md"])
        changed_invocation["binding"]["argv"].append("changed")
        self.launch(self.reserve(candidate, changed_invocation), runner)
        diagnosis, = self.comparison(candidate)["repository_metric_selection"]["proposals"]
        self.assertEqual(diagnosis["reason"], "metric proposal differs between snapshots")

        alternate_runner = runner.copy()
        binary = alternate_runner.index("--container-client") + 1
        copied = self.fixture.repo.parent / "docker-alternate"
        shutil.copy2(alternate_runner[binary], copied)
        alternate_runner[binary] = str(copied)
        self.launch(self.reserve(candidate, proposal), alternate_runner)
        diagnosis, = self.comparison(candidate)["repository_metric_selection"]["proposals"]
        self.assertIn("different or unavailable runner identities", diagnosis["reason"])

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_proposals_leave_declared_metric_authority_intact(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        proposal = metric_proposal({"path": "CONTRIBUTING.md", "command": "/bin/sh score.sh"})
        old = self.launch(self.reserve(self.baseline, proposal), runner)
        new = self.launch(self.reserve(self.candidate, proposal), runner)
        pending = self.comparison(self.candidate)
        diagnostics = pending["repository_metric_selection"]
        observation, = diagnostics["supplemental_proposals"]
        self.assertEqual((observation["before_attempt_id"], observation["after_attempt_id"]), (old, new))
        self.assertEqual(diagnostics["bindings"][0]["status"], "receipt_unavailable")
        by_path = {item["path"]: item for item in pending["complexity"]["files"]}
        self.assertEqual(by_path["src/score.workflow"]["status"], "unsupported_dialect")

        approved_old = self.verify(self.baseline, runner)
        approved_new = self.verify(self.candidate, runner)
        selected = self.comparison(self.candidate)
        file = next(item for item in selected["complexity"]["files"] if item["path"] == "src/score.workflow")
        self.assertEqual(file["source"], "repository_receipts")
        self.assertEqual((file["before_attempt_id"], file["after_attempt_id"]), (approved_old, approved_new))
        self.assertEqual(selected["repository_metric_selection"]["supplemental_proposals"], [observation])


if __name__ == "__main__":
    unittest.main(verbosity=2)
