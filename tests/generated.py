import json
import os
from pathlib import Path
import tempfile
import unittest

from conformance import Fixture, opening, request, schema_errors


TARGET = "refs/haydn-test/target"
GENERATOR = """import sys
from pathlib import Path

out = Path(sys.argv[1]) / "client" / "generated"
out.mkdir(parents=True, exist_ok=True)
columns = Path("api/columns.csv").read_text().strip().split(",")
(out / "columns.py").write_text(
    "# Generated from api/columns.csv by tools/gen.py.\\n" f"COLUMNS = {columns!r}\\n"
)
"""
POLICY = (
    'schema_version = 1\n'
    f'[delivery]\ntarget_ref = "{TARGET}"\n'
    'required_verifiers = ["generated.client"]\nindependent_review = false\n'
    '[[generated]]\nid = "client"\noutputs = ["client/generated"]\n'
    'sources = ["api", "tools/gen.py"]\n'
    'argv = ["/bin/sh", "-c", "python3 tools/gen.py /tmp/out && cd /tmp/out '
    '&& find client/generated -type f | sort | xargs sha256sum"]\n'
)


def generated(columns):
    return "# Generated from api/columns.csv by tools/gen.py.\n" f"COLUMNS = {columns!r}\n"


class Generated(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(dir=Path.home())
        self.fixture = Fixture(self.directory.name)
        self.baseline = self.fixture.tree({
            ".haydn.toml": POLICY,
            "CONTRIBUTING.md": "Change the CSV client through api/columns.csv and tools/gen.py.\n",
            "tools/gen.py": GENERATOR,
            "api/columns.csv": "id,total\n",
            "client/generated/columns.py": generated(["id", "total"]),
            "client/reader.py": "from client.generated.columns import COLUMNS\n",
        })
        self.unrelated = self.fixture.tree({"CONTRIBUTING.md": "Reword.\n"})
        self.hand_edit = self.fixture.tree({
            "client/generated/columns.py": generated(["id", "total", "note"]),
        })
        self.stale = self.fixture.tree({
            "api/columns.csv": "id,total,note\n",
            "client/generated/columns.py": generated(["id", "total"]),
        })
        self.regenerated = self.fixture.tree({
            "client/generated/columns.py": generated(["id", "total", "note"]),
        })
        self.leftover = self.fixture.tree({"client/generated/old.py": "OLD = True\n"})
        self.fixture.git("update-ref", TARGET, self.baseline)

    def tearDown(self):
        self.directory.cleanup()

    def report(self, *argv, schema):
        result = json.loads(self.fixture.cli(*argv).stdout)
        published = json.loads(self.fixture.cli("schema", schema).stdout)
        self.assertEqual(schema_errors(result, published), [], schema)
        return result

    def generated(self, candidate, *run):
        return self.report(
            "generated", "--base", self.baseline, "--candidate", candidate, *run,
            schema="generated-output",
        )

    def test_policy_declares_generated_outputs_and_their_verifier(self):
        discover = json.loads(self.fixture.cli("discover", "--policy-ref", self.baseline).stdout)
        declaration, = discover["generated"]
        self.assertEqual(declaration["outputs"], ["client/generated"])
        verifier, = discover["verifications"]
        self.assertEqual(verifier["id"], "generated.client")
        self.assertEqual(verifier["criterion"], ".haydn.toml#generated.client")
        self.assertEqual(verifier["path_prefixes"], ["api", "client/generated", "tools/gen.py"])
        self.assertEqual(verifier["regeneration"], {"format": "sha256sum", "outputs": ["client/generated"]})
        self.assertEqual(discover["diagnostics"], [])
        schema = json.loads(self.fixture.cli("schema", "policy").stdout)
        self.assertIn("generated", schema["properties"])

        overlap = POLICY + '[[generated]]\nid = "nested"\noutputs = ["client"]\nsources = ["api"]\nargv = ["true"]\n'
        forged = POLICY + (
            '[[verifications]]\nid = "forged"\nstage = "verify"\nargv = ["true"]\n'
            'criterion = "CONTRIBUTING.md"\n'
            '[verifications.regeneration]\nformat = "sha256sum"\noutputs = ["client"]\n'
        )
        for text, message in ((overlap, "overlapping outputs"), (forged, "regeneration belongs")):
            with self.subTest(message=message):
                tree = self.fixture.tree({".haydn.toml": text})
                rejected = json.loads(self.fixture.cli("discover", "--policy-ref", tree).stdout)
                self.assertEqual(rejected["verifications"], [])
                self.assertIn(message, rejected["diagnostics"][0])

    def test_review_classifies_hand_edits_and_source_changes(self):
        hand = self.report(
            "review", "--base", self.baseline, "--candidate", self.hand_edit, schema="review-output",
        )["generated"]
        self.assertEqual(hand["changes"], [{
            "path": "client/generated/columns.py", "status": "M",
            "declaration": "client", "role": "generated_output",
        }])
        self.assertEqual(hand["findings"], [{
            "declaration": "client", "kind": "hand_edited_output",
            "paths": ["client/generated/columns.py"],
        }])
        source = self.generated(self.regenerated)
        self.assertEqual(source["policy_tree"], self.baseline)
        self.assertEqual(source["regenerations"], [])
        self.assertEqual(
            [(change["path"], change["role"]) for change in source["changes"]],
            [("api/columns.csv", "generation_source"), ("client/generated/columns.py", "generated_output")],
        )
        self.assertEqual(source["findings"], [{
            "declaration": "client", "kind": "regeneration_required", "paths": ["api/columns.csv"],
        }])
        review = json.loads(self.fixture.cli(
            "review", "--base", self.baseline, "--candidate", self.unrelated,
        ).stdout)
        self.assertEqual(review["generated"], {"changes": [], "findings": []})

    def test_regions_separate_maintained_edits_from_generated_ones(self):
        policy = POLICY + '[generated.regions]\nbegin = "BEGIN GENERATED"\nend = "END GENERATED"\n'

        def mixed(manual, columns):
            return f"{manual}\n# BEGIN GENERATED\nCOLUMNS = {columns!r}\n# END GENERATED\n"

        base = self.fixture.tree({
            ".haydn.toml": policy,
            "api/columns.csv": "id,total\n",
            "client/generated/columns.py": mixed("def total(): ...", ["id", "total"]),
        })
        discover = json.loads(self.fixture.cli("discover", "--policy-ref", base).stdout)
        self.assertEqual(discover["verifications"][0]["regeneration"]["regions"], {
            "begin": "BEGIN GENERATED", "end": "END GENERATED",
        })
        cases = {
            "manual": (mixed("def total(): return 0", ["id", "total"]), "maintained_region", "maintained", []),
            "stale": (mixed("def total(): ...", ["id"]), "generated_output", "generated", ["hand_edited_output"]),
            "unbalanced": ("# BEGIN GENERATED\n", "generated_output", "unresolved", ["hand_edited_output"]),
        }
        for name, (text, role, region, findings) in cases.items():
            with self.subTest(name=name):
                candidate = self.fixture.tree({"client/generated/columns.py": text})
                result = self.report(
                    "generated", "--base", base, "--candidate", candidate, schema="generated-output",
                )
                change, = result["changes"]
                self.assertEqual((change["role"], change["region"]), (role, region))
                self.assertEqual([finding["kind"] for finding in result["findings"]], findings)
        broken = policy.replace('end = "END GENERATED"', 'end = "GENERATED"')
        rejected = json.loads(self.fixture.cli(
            "discover", "--policy-ref", self.fixture.tree({".haydn.toml": broken}),
        ).stdout)
        self.assertIn("must not contain each other", rejected["diagnostics"][0])

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_regeneration_on_the_exact_candidate_decides_the_required_check(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        fixture = self.fixture
        setup = opening(TARGET)
        setup["input"]["scope"] = []
        run = fixture.request(setup)["run_id"]
        selected = ("--run", run, "--store", str(fixture.store))

        def state():
            return fixture.request(request("inspect", run_id=run))

        def blockers(subject):
            preview = fixture.request(request("inspect", run_id=run, delivery_subject=subject))
            return {block["requirement"]: block["reason"] for block in preview["evidence"]["blockers"]}

        pending, = self.generated(self.regenerated, *selected)["regenerations"]
        self.assertEqual(pending["status"], "receipt_missing")
        self.assertEqual(blockers(self.regenerated), {"generated.client": "receipt_missing"})
        for subject, status, states in (
            (self.regenerated, "regenerated_outputs_match", {"client/generated/columns.py": "matches"}),
            (self.stale, "regenerated_outputs_differ", {"client/generated/columns.py": "differs"}),
            (self.hand_edit, "regenerated_outputs_differ", {"client/generated/columns.py": "differs"}),
            (self.leftover, "regenerated_outputs_differ", {
                "client/generated/columns.py": "matches", "client/generated/old.py": "not_regenerated",
            }),
        ):
            with self.subTest(status=status, states=states):
                reserved = fixture.request(request(
                    "submit", run_id=run, expected_revision=state()["revision"],
                    input={"kind": "reserve", "verifier": "generated.client", "subject": subject},
                ))
                attempt = reserved["attempt_id"]
                self.assertEqual(fixture.approve(run, attempt, runner)["disposition"], "approved")
                fixture.request(request("launch", run_id=run, attempt_id=attempt), runner)
                receipt = state()["attempts"][-1]["receipt"]
                self.assertEqual(receipt["outcome"], "command_succeeded", receipt)
                check, = self.generated(subject, *selected)["regenerations"]
                self.assertEqual((check["status"], check["attempt_id"]), (status, attempt))
                self.assertEqual({output["path"]: output["state"] for output in check["outputs"]}, states)
                inspected = fixture.request(request("inspect", run_id=run, verification_subject=subject))
                self.assertEqual(inspected["checks"][0]["disposition"], status)
                expected = {} if status == "regenerated_outputs_match" else {"generated.client": status}
                self.assertEqual(blockers(subject), expected)


if __name__ == "__main__":
    unittest.main()
