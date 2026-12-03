"""Facts a reviewer starts from: changes to what verifies a candidate, and
repository notes with their freshness.
"""

import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest import mock

from conformance import Fixture


class FactTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-facts-")
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        # Private notes go to Haydn's state directory; keep each test's own.
        self.state = Path(folder.name) / "state-home"
        patched = mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.state)})
        patched.start()
        self.addCleanup(patched.stop)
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


    def test_an_added_note_is_anchored_and_trace_finds_it(self):
        git = self.fixture.git
        notes = Path(self.fixture.repo) / ".haydn/notes.toml"
        def commit(tree, message, *parent):
            git("update-ref", "HEAD", git("commit-tree", tree, *parent, "-m", message))
        files = {"src/cart.py": "total = 1\n", "README.md": "See cart.py.\n"}
        commit(self.fixture.tree(files), "feat: add the cart (#12)")
        added = json.loads(self.fixture.cli(
            "notes", "add", "--shared", "--id", "why", "--kind", "correction", "--path", "src",
            "Totals include refunds.").stdout)
        self.assertEqual(added["earlier_corrections"], [])
        again = json.loads(self.fixture.cli(
            "notes", "add", "--shared", "--id", "again", "--kind", "correction",
            "--path", "src/cart.py", "Refunds again.").stdout)
        self.assertEqual(again["earlier_corrections"], ["why"])
        noted = self.fixture.tree({**files, ".haydn/notes.toml": notes.read_text(encoding="utf-8")})
        commit(noted, "docs: note refunds", "-p", "HEAD")
        report = self.report("notes", "--ref", "HEAD")
        self.assertEqual([note["freshness"] for note in report["notes"]], ["unchanged", "unchanged"])
        traced = json.loads(self.fixture.cli("trace", "--path", "src/cart.py").stdout)
        self.assertEqual([c["changes"] for c in traced["commits"] if c.get("changes")], [[12]])
        self.assertEqual([note["id"] for note in traced["notes"]], ["why", "again"])
        self.assertEqual(traced["citations"][0]["path"], "README.md")


    def test_a_shared_note_is_read_where_it_was_written_before_any_commit(self):
        git = self.fixture.git
        git("update-ref", "HEAD", git("commit-tree", self.base, "-m", "base"))
        added = self.fixture.cli("notes", "add", "--shared", "--id", "why", "--kind", "trap",
                                 "--path", "src", "Totals skip nothing.")
        [warning] = added.stderr.splitlines()
        self.assertIn(str(self.fixture.repo.resolve() / ".haydn/notes.toml"), warning)
        self.assertIn("does not ignore", warning)
        self.assertEqual(json.loads(added.stdout)["source"], "shared")
        report = self.report("notes")
        self.assertEqual(([note["id"] for note in report["notes"]], report["shared_from"]),
                         (["why"], "working_directory"))
        self.assertEqual(report["notes"][0]["freshness"], "unchanged")
        # Another reference is a tree, never this checkout.
        other = self.report("notes", "--ref", self.base)
        self.assertEqual((other["notes"], other["shared_from"]), ([], "none"))

    def test_a_shared_note_only_in_the_tree_is_still_read(self):
        git = self.fixture.git
        noted = self.fixture.tree({".haydn/notes.toml": (
            f'[[note]]\nid = "sum"\ntext = "The total skips nothing."\npaths = ["src"]\n'
            f'tree = "{self.base}"\n')})
        git("update-ref", "HEAD", git("commit-tree", noted, "-m", "noted"))
        (self.fixture.repo / ".haydn/notes.toml").unlink()
        report = self.report("notes")
        self.assertEqual(([note["id"] for note in report["notes"]], report["shared_from"]),
                         (["sum"], "tree"))


    def test_a_private_note_is_read_at_once_in_every_worktree_and_stays_out_of_the_checkout(self):
        git = self.fixture.git
        git("update-ref", "refs/heads/main", git("commit-tree", self.base, "-m", "base"))
        git("symbolic-ref", "HEAD", "refs/heads/main")
        added = self.fixture.cli("notes", "add", "--id", "why", "--kind", "correction",
                                 "--path", "src", "Totals include refunds.")
        self.assertEqual(added.stderr, "")
        added = json.loads(added.stdout)
        self.assertEqual(added["source"], "private")
        self.assertTrue(Path(added["file"]).is_relative_to(self.state / "haydn" / "notes"))
        self.assertFalse((self.fixture.repo / ".haydn").exists())
        self.assertEqual(git("status", "--porcelain", "--untracked-files=all"), "")
        linked = self.fixture.repo.parent / "linked"
        git("worktree", "add", "-q", "-b", "other", str(linked), "main")
        for repo in (self.fixture.repo, linked):
            report = self.report("notes", "--repo", str(repo))
            self.assertEqual(
                [(n["id"], n["source"], n["freshness"]) for n in report["notes"]],
                [("why", "private", "unchanged")], repo)
            self.assertEqual(report["shared_from"], "none")
        # A correction kept privately still counts when the next one is shared.
        again = json.loads(self.fixture.cli(
            "notes", "add", "--repo", str(linked), "--shared", "--id", "again",
            "--kind", "correction", "--path", "src/cart.py", "Refunds again.").stdout)
        self.assertEqual(again["earlier_corrections"], ["why"])
        traced = json.loads(self.fixture.cli("trace", "--path", "src/cart.py").stdout)
        self.assertEqual([note["id"] for note in traced["notes"]], ["why"])

    def test_a_shared_note_in_an_ignoring_repository_warns_nothing(self):
        git = self.fixture.git
        ignoring = self.fixture.tree({".gitignore": ".haydn/notes.toml\n"})
        git("update-ref", "HEAD", git("commit-tree", ignoring, "-m", "ignore notes"))
        added = self.fixture.cli("notes", "add", "--shared", "--id", "why", "--kind", "trap",
                                 "Totals skip nothing.")
        self.assertEqual(added.stderr, "")
        self.assertEqual([note["id"] for note in self.report("notes")["notes"]], ["why"])


    def test_environment_facts_read_what_the_repository_declares(self):
        tree = self.fixture.tree({
            ".github/workflows/ci.yml": (
                "jobs:\n  test:\n    container: node:24-bookworm\n    services:\n"
                "      db:\n        image: postgres:17\n    steps:\n"
                "      - uses: actions/setup-python@v5\n        with:\n          python-version: '3.12'\n"),
            ".nvmrc": "24\n",
            "go.mod": "module x\n\ngo 1.27\n",
            "compose.yaml": "services:\n  cache:\n    image: redis:8\n",
        })
        facts = self.report("environment", "facts", "--ref", tree)
        self.assertEqual([f["name"] for f in facts["images"]], ["node:24-bookworm"])
        self.assertEqual(sorted(f["name"] for f in facts["services"]), ["postgres:17", "redis:8"])
        tools = {(f["name"], f["version"]) for f in facts["tools"]}
        self.assertTrue({("node", "24"), ("go", "1.27"), ("python", "3.12")} <= tools, tools)

    def test_mentions_name_the_documents_a_change_touches(self):
        candidate = self.fixture.tree({"src/cart.py": "total = 2\n", "README.md": "Totals live in `src/cart.py`.\n"})
        report = self.report("mentions", "--base", self.base, "--candidate", candidate)
        [mention] = report["mentions"]
        self.assertEqual((mention["changed"], mention["document"], mention["document_changed"]),
                         ("src/cart.py", "README.md", True))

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
