"""`haydn text check` lints text meant for third parties against the root
policy's `[outbound]` table and exits 1 when it finds anything."""

import json
from pathlib import Path
import tempfile
import unittest

from conformance import Fixture, schema_errors

RUN_ID = "6f1c2a0e-3b4d-4e5f-8a6b-7c8d9e0f1a2b"
SHA = "0123456789abcdef0123456789abcdef01234567"
OTHER_SHA = "89abcdef0123456789abcdef0123456789abcdef"


class TextCheckTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.folder = Path(folder.name)
        self.schema = json.loads(self.fixture.cli("schema", "text-check-output").stdout)

    def policy(self, outbound):
        return self.fixture.tree({".haydn.toml": "schema_version = 1\n" + outbound})

    def check(self, tree, text, *source):
        result = self.fixture.cli(
            "text", "check", *(source or ("-",)), "--policy-ref", tree,
            payload=None if source else text, check=False,
        )
        report = json.loads(result.stdout)
        self.assertEqual(schema_errors(report, self.schema), [], report)
        self.assertEqual(result.returncode, 0 if report["clean"] else 1, result.stderr)
        return [(f["kind"], f["line"], f["text"]) for f in report["findings"]]

    def test_terms_ids_and_shas_are_reported_by_line(self):
        tree = self.policy('[outbound]\ninternal_terms = ["Fleet DB", "uvz"]\nmax_shas = 1\n')
        body = (
            "Moves the export off the fleet db.\n"
            f"Tracked in haydn run {RUN_ID}.\n"
            f"Based on {SHA}; supersedes {OTHER_SHA}.\n"
            "The uvzone module is untouched.\n"
        )
        self.assertEqual(self.check(tree, body), [
            ("internal_term", 1, "fleet db"),
            ("haydn_id", 2, RUN_ID),
            ("sha", 3, OTHER_SHA),
        ])
        file = self.folder / "body.md"
        file.write_text(body, encoding="utf-8")
        self.assertEqual(len(self.check(tree, None, str(file))), 3)
        self.assertEqual(self.check(tree, "Moves the export to a new table.\n"), [])

    def test_prose_in_another_language_is_reported_outside_code(self):
        tree = self.policy('[outbound]\nlanguage = "es"\n')
        spanish = "Este cambio mueve la exportación a una tabla nueva y no toca los datos.\n"
        english = "This change moves the export to a new table and it is not breaking.\n"
        self.assertEqual(self.check(tree, spanish), [])
        self.assertEqual(
            [finding[:2] for finding in self.check(tree, f"{spanish}\n{english}")],
            [("language", 3)],
        )
        fenced = f"{spanish}\n```\n$ cargo test\nthe tests of this crate are all passing and it is fine\n```\n"
        self.assertEqual(self.check(tree, fenced), [])

    def test_ids_are_reported_without_an_outbound_policy(self):
        tree = self.policy("")
        self.assertEqual([f[0] for f in self.check(tree, f"See {RUN_ID} and {SHA}.\n")], ["haydn_id"])

    def test_a_nested_policy_cannot_declare_outbound(self):
        tree = self.fixture.tree({
            ".haydn.toml": "schema_version = 1\n",
            "web/.haydn.toml": 'schema_version = 1\n[outbound]\ninternal_terms = ["x"]\n',
        })
        discovery = json.loads(self.fixture.cli("discover", "--repo", ".", "--policy-ref", tree).stdout)
        self.assertTrue(any("outbound" in line for line in discovery["diagnostics"]), discovery)


if __name__ == "__main__":
    unittest.main()
