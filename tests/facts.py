"""Facts a reviewer starts from: the project's notes with their freshness, and a
ticket checked against a tree.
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

    def test_an_added_note_is_anchored(self):
        git = self.fixture.git
        files = {"src/cart.py": "total = 1\n", "README.md": "See cart.py.\n"}
        git("update-ref", "HEAD", git("commit-tree", git("write-tree"), "-m", "feat: add the cart (#12)"))
        self.fixture.tree(files)
        added = json.loads(self.fixture.cli(
            "notes", "add", "--id", "why", "--kind", "correction", "--path", "src",
            "Totals include refunds.").stdout)
        self.assertEqual(added["earlier_corrections"], [])
        again = json.loads(self.fixture.cli(
            "notes", "add", "--id", "again", "--kind", "correction",
            "--path", "src/cart.py", "Refunds again.").stdout)
        self.assertEqual(again["earlier_corrections"], ["why"])
        report = self.report("notes", "--ref", "HEAD")
        self.assertEqual([note["freshness"] for note in report["notes"]], ["unchanged", "unchanged"])

    def test_a_note_lives_in_the_home_and_never_in_the_checkout(self):
        git = self.fixture.git
        git("update-ref", "refs/heads/main", git("commit-tree", git("write-tree"), "-m", "base"))
        git("symbolic-ref", "HEAD", "refs/heads/main")
        added = self.fixture.cli("notes", "add", "--id", "why", "--kind", "correction",
                                 "--path", "src", "Totals include refunds.")
        self.assertEqual(added.stderr, "")
        added = json.loads(added.stdout)
        self.assertTrue(Path(added["file"]).is_relative_to(self.fixture.data / "haydn" / "repos"))
        self.assertFalse((self.fixture.repo / ".haydn").exists())
        self.assertEqual(git("status", "--porcelain", "--untracked-files=all"), "")
        linked = self.fixture.repo.parent / "linked"
        git("worktree", "add", "-q", "-b", "other", str(linked), "main")
        for repo in (self.fixture.repo, linked):
            report = self.report("notes", "--repo", str(repo))
            self.assertEqual([(n["id"], n["freshness"]) for n in report["notes"]],
                             [("why", "unchanged")], repo)
        # A note in the home keeps counting the next correction.
        again = json.loads(self.fixture.cli(
            "notes", "add", "--repo", str(linked), "--id", "again",
            "--kind", "correction", "--path", "src/cart.py", "Refunds again.").stdout)
        self.assertEqual(again["earlier_corrections"], ["why"])

    def test_a_note_does_not_move_the_policy_a_run_pins(self):
        git = self.fixture.git
        git("update-ref", "HEAD", git("commit-tree", self.base, "-m", "base"))
        before = self.fixture.pinned(git("rev-parse", "HEAD^{tree}"))
        self.fixture.cli("notes", "add", "--id", "why", "--kind", "trap", "Totals skip nothing.")
        self.assertEqual(self.fixture.pinned(git("rev-parse", "HEAD^{tree}")), before)

    def test_a_lesson_names_no_path_and_a_correction_may(self):
        git = self.fixture.git
        git("update-ref", "HEAD", git("commit-tree", git("write-tree"), "-m", "base"))
        refused = self.fixture.cli("notes", "add", "--id", "l", "--kind", "lesson", "--path", "src",
                                   "Read the failing test first.", check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("path", refused.stderr)
        added = self.fixture.cli("notes", "add", "--id", "l", "--kind", "lesson",
                                 "--applies-when", "*.py", "Read the failing test first.")
        self.assertEqual(json.loads(added.stdout)["note"], "l")

    def test_a_ticket_is_checked_against_the_tree(self):
        ticket = ("## Outcome\nTotals.\n## Current behavior\nSee `src/cart.py:1`.\n## Scope\nsrc\n"
                  "## Acceptance criteria\n- A1: the total includes refunds. Proof: check unit\n"
                  "## Blocked by\nNone.\n## Decisions and risks\nNone.\n")
        good = self.fixture.cli("ticket", "lint", "--ref", self.base, payload=ticket)
        self.assertEqual(json.loads(good.stdout)["criteria"][0]["proof"], {"kind": "check", "verifier": "unit"}, good.stdout)
        bad = self.fixture.cli("ticket", "lint", "--ref", self.base, check=False,
                               payload=ticket.replace("cart.py:1", "cart.py:40").replace(" Proof: check unit", ""))
        self.assertEqual(bad.returncode, 1)
        problems = " ".join(p["problem"] for p in json.loads(bad.stdout)["problems"])
        self.assertIn("line 40 does not exist", problems)
        self.assertIn("Proof:", problems)


if __name__ == "__main__":
    unittest.main()
