import json
import os
from pathlib import Path
import tempfile
import unittest

from conformance import Fixture, opening, request, schema_errors


SYNTAX_POLICY = (
    '[[verifications]]\nid = "units"\nstage = "verify"\n'
    'path_prefixes = ["src/app.py"]\nargv = ["/bin/sh", "units.sh"]\n'
    'criterion = "CONTRIBUTING.md#structure"\n'
    '[verifications.syntax_report]\nschema_version = 1\nverifier_inputs = ["units.sh"]\n'
    '[verifications.syntax_report.provider]\nname = "repo-units"\nversion = "2.0.0"\n'
    'method = "python-declarations-v1"\nconfiguration = "repository-default"\n'
)

# The repository's provider replays the inventory its own tooling wrote.
SYNTAX_SCRIPT = "set -eu\ncat src/app.units.json\n"

SOURCE = "def run():\n    return {}\n\n\nclass Box:\n    def open(self):\n        return 2\n"


def span(start, end, first, last):
    return {"start_byte": start, "end_byte": end, "start_line": first, "end_line": last}


def receipt(units, configuration="repository-default"):
    return json.dumps({
        "schema_version": 1,
        "provider": {"name": "repo-units", "version": "2.0.0",
                     "method": "python-declarations-v1", "configuration": configuration},
        "files": [{"path": "src/app.py", "coverage": "parsed",
                   "units": [{"symbol": symbol, "span": at} for symbol, at in units]}],
    })


RUN = (["run"], span(0, 23, 1, 2))
BOX = (["Box"], span(26, 73, 5, 7))
OPEN = (["Box", "open"], span(41, 73, 6, 7))


class RepositorySyntaxTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-repo-syntax-")
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.baseline = self.fixture.tree({
            "CONTRIBUTING.md": "# Structure\nUse the repository unit inventory.\n",
            ".haydn.toml": "schema_version = 1\n" + SYNTAX_POLICY,
            "units.sh": SYNTAX_SCRIPT,
            "src/app.py": SOURCE.format(1),
            "src/app.units.json": receipt([RUN, BOX, OPEN]),
        })
        self.candidate = self.fixture.tree({
            "src/app.py": SOURCE.format(3),
            "src/app.units.json": receipt([RUN, (["Crate"], BOX[1]), OPEN]),
        })
        open_run = opening(self.baseline)
        open_run["input"]["scope"] = []
        self.run = self.fixture.request(open_run)["run_id"]

    def comparison(self, candidate):
        result = self.fixture.cli(
            "structural", "--base", self.baseline, "--candidate", candidate,
            "--run", self.run, "--store", self.fixture.store,
        )
        report = json.loads(result.stdout)
        schema = json.loads(self.fixture.cli("schema", "structural-output").stdout)
        self.assertEqual(schema_errors(report, schema), [])
        return report

    def state(self):
        return self.fixture.request(request("inspect", run_id=self.run))

    def verify(self, tree, runner):
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.state()["revision"],
            input={"kind": "reserve", "verifier": "units", "subject": tree},
        ))
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        attempt = reserved["attempt_id"]
        self.assertEqual(self.fixture.approve(self.run, attempt, runner)["disposition"], "approved")
        launched = self.fixture.request(request("launch", run_id=self.run, attempt_id=attempt), runner)
        self.assertEqual(launched["disposition"], "launch_claimed")
        self.assertEqual(self.state()["attempts"][-1]["receipt"]["outcome"], "command_succeeded")
        return attempt

    def test_policy_declares_the_pinned_provider_and_missing_receipts_stay_pending(self):
        discovered = json.loads(self.fixture.cli("discover", "--policy-ref", self.baseline).stdout)
        binding, = discovered["verifications"]
        self.assertEqual(binding["syntax_report"]["provider"]["name"], "repo-units")
        plain = json.loads(self.fixture.cli(
            "structural", "--base", self.baseline, "--candidate", self.candidate).stdout)
        self.assertNotIn("repository_syntax", plain)
        state = self.state()
        result = self.comparison(self.candidate)
        self.assertEqual(self.state(), state)
        evidence = result["repository_syntax"]
        self.assertEqual(evidence["selection"]["bindings"][0]["reason"],
                         "baseline syntax receipt missing")
        self.assertEqual((evidence["files"], evidence["reconciliation"]), ([], []))
        two_formats = SYNTAX_POLICY + (
            '[verifications.metric_report]\nschema_version = 1\nverifier_inputs = ["units.sh"]\n'
            '[verifications.metric_report.provider]\nname = "m"\nversion = "1"\n'
            'method = "m"\nconfiguration = "m"\n'
        )
        invalid = self.fixture.tree({".haydn.toml": "schema_version = 1\n" + two_formats})
        refused = self.fixture.cli("discover", "--policy-ref", invalid, check=False)
        self.assertIn("one report format", refused.stdout + refused.stderr)

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_admitted_receipts_reconcile_with_the_bundled_units(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        old = self.verify(self.baseline, runner)
        new = self.verify(self.candidate, runner)
        evidence = self.comparison(self.candidate)["repository_syntax"]
        self.assertEqual(evidence["selection"]["bindings"],
                         [{"verifier": "units", "status": "observed", "paths": ["src/app.py"]}])
        observed, = evidence["files"]
        self.assertEqual((observed["before_attempt_id"], observed["after_attempt_id"]), (old, new))
        self.assertEqual((observed["source"], observed["before_coverage"], observed["after_coverage"]),
                         ("repository_receipt", "parsed", "parsed"))
        self.assertEqual({tuple(item["symbol"]): item["change"] for item in observed["units"]},
                         {("Box",): "removed", ("Crate",): "added", ("run",): "changed"})
        reconciled, = evidence["reconciliation"]
        before, after = reconciled["before"], reconciled["after"]
        self.assertEqual({item["observer"]["source"] for item in before["observers"]},
                         {"bundled_units", "repository_receipt"})
        self.assertEqual(sorted(item["symbol"] for item in before["agreed"]),
                         [["Box"], ["Box", "open"], ["run"]])
        self.assertEqual((before["partial"], before["conflicts"]), ([], []))
        self.assertEqual(sorted(item["symbol"] for item in after["agreed"]),
                         [["Box", "open"], ["run"]])
        conflict, = after["conflicts"]
        self.assertEqual(conflict["reasons"], ["symbol_differs"])
        self.assertEqual(sorted(item["symbol"] for item in conflict["observations"]),
                         [["Box"], ["Crate"]])

        alternate = self.fixture.tree({
            "src/app.py": SOURCE.format(4),
            "src/app.units.json": receipt([RUN, BOX, OPEN], configuration="strict"),
        })
        self.verify(alternate, runner)
        mismatched = self.comparison(alternate)["repository_syntax"]
        self.assertIn("differs from the recorded specification",
                      mismatched["selection"]["bindings"][0]["reason"])
        outside = self.fixture.tree({
            "src/app.py": SOURCE.format(5),
            "src/app.units.json": receipt([RUN, (["Box"], span(26, 999, 5, 7))]),
        })
        self.verify(outside, runner)
        ungrounded = self.comparison(outside)["repository_syntax"]
        self.assertIn("outside the recorded source", ungrounded["selection"]["bindings"][0]["reason"])
        changed = self.comparison(self.fixture.tree({"units.sh": SYNTAX_SCRIPT + "\n"}))
        self.assertEqual(changed["repository_syntax"]["selection"]["bindings"][0]["reason"],
                         "verifier_inputs_changed")


if __name__ == "__main__":
    unittest.main()
