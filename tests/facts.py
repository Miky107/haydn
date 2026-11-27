"""Facts a reviewer starts from: changes to what verifies a candidate, and
repository notes with their freshness.
"""

import json
from pathlib import Path
import tempfile
import unittest

from conformance import Fixture


class FactTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-facts-")
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.base = self.fixture.tree({
            "src/cart.py": "total = 1\n",
            "tests/cart_test.py": "assert True\n",
            ".github/workflows/ci.yml": "on: push\n",
        })

    def report(self, *argv):
        return json.loads(self.fixture.cli(*argv).stdout)

    def test_removed_tests_and_pipeline_changes_are_listed_and_source_is_not(self):
        (self.fixture.repo / "tests/cart_test.py").unlink()
        self.fixture.git("rm", "-q", "--cached", "tests/cart_test.py")
        candidate = self.fixture.tree({
            "src/cart.py": "total = 2\n",
            ".github/workflows/ci.yml": "on: pull_request\n",
            ".haydn/Dockerfile": "FROM scratch\n",
        })
        report = self.report("integrity", "--base", self.base, "--candidate", candidate)
        leads = {lead["path"]: lead["concern"] for lead in report["leads"]}
        self.assertEqual(leads, {
            "tests/cart_test.py": "test_removed",
            ".github/workflows/ci.yml": "pipeline",
            ".haydn/Dockerfile": "environment",
        })

    def test_a_note_says_whether_its_files_changed_since(self):
        self.assertEqual(self.report("notes", "--ref", self.base)["notes"], [])
        noted = self.fixture.tree({".haydn/notes.toml": (
            '[[note]]\nid = "sum"\ntext = "The total skips nothing."\n'
            f'paths = ["src"]\ntree = "{self.base}"\n'
            '[[note]]\nid = "style"\ntext = "Prefer plain functions."\n')})
        fresh = {note["id"]: note["freshness"] for note in self.report("notes", "--ref", noted)["notes"]}
        self.assertEqual(fresh, {"sum": "unchanged", "style": "unanchored"})
        changed = self.fixture.tree({"src/cart.py": "total = 3\n"})
        report = self.report("notes", "--ref", changed, "--path", "src/cart.py")
        [note] = report["notes"]
        self.assertEqual((note["freshness"], note["changed"], report["omitted"]), ("changed", ["src"], 1))
        self.assertEqual(self.report("notes", "--ref", changed, "--query", "plain functions")["notes"][0]["id"], "style")


if __name__ == "__main__":
    unittest.main()
