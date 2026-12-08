"""Haydn's home (ADR 0071): no Haydn file in a repository, the import of the
files a repository still carries, and the operator's memory across projects.
"""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from conformance import Fixture, opening

POLICY = (
    'schema_version = 1\n[delivery]\ntarget_ref = "refs/heads/main"\nrequired_verifiers = ["unit"]\n'
    'independent_review = false\n[[verifications]]\nid = "unit"\nstage = "verify"\n'
    'argv = ["/bin/sh", "test.sh"]\ncriterion = "README.md"\n'
)


def commit_files(fixture, files):
    """Commit the files as the repository's history, with no Haydn home involved."""
    for name, content in files.items():
        path = fixture.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
        fixture.git("add", "--", name)
    person = "Fixture <fixture@example.invalid> 0 +0000"
    tree = fixture.git("write-tree")
    body = f"tree {tree}\nauthor {person}\ncommitter {person}\n\nfixture\n"
    commit = subprocess.run(
        ["/usr/bin/git", "-C", fixture.repo, "hash-object", "-t", "commit", "-w", "--stdin"],
        input=body, text=True, capture_output=True, check=True).stdout.strip()
    fixture.git("symbolic-ref", "HEAD", "refs/heads/main")
    fixture.git("update-ref", "HEAD", commit)
    return commit


class Projects:
    """Several repositories on one device: one Haydn data directory between them."""

    def __init__(self, case):
        self.folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-home-")
        case.addCleanup(self.folder.cleanup)
        self.data = Path(self.folder.name) / "data"
        self.state = Path(self.folder.name) / "state"
        self.env = {"XDG_DATA_HOME": str(self.data), "XDG_STATE_HOME": str(self.state)}

    def project(self, name, files):
        directory = Path(self.folder.name) / name
        directory.mkdir()
        fixture = Fixture(directory)
        # Fixture points the process at its own data directory; this device has one.
        os.environ["XDG_DATA_HOME"] = str(self.data)
        fixture.repo.rename(directory / name)
        fixture.repo = directory / name
        commit_files(fixture, files)
        return fixture


class HomeTests(unittest.TestCase):
    def setUp(self):
        self.projects = Projects(self)
        self.env = self.projects.env

    def cli(self, fixture, *argv, **kwargs):
        return fixture.cli(*argv, env=self.env, **kwargs)

    def test_the_home_is_named_by_the_project_and_its_root_commit(self):
        fixture = self.projects.project("shop", {"README.md": "x\n"})
        root = fixture.git("rev-list", "--max-parents=0", "HEAD")
        report = json.loads(self.cli(fixture, "home", "--json").stdout)
        self.assertEqual(report["key"], root)
        self.assertEqual(report["key_source"], "root_commit")
        self.assertEqual(Path(report["directory"]), self.projects.data / "haydn/repos" / f"shop-{root}")
        self.assertEqual(self.cli(fixture, "home").stdout.strip(), report["directory"])
        # The repository gained nothing.
        self.assertEqual(fixture.git("status", "--porcelain", "--untracked-files=all"), "")

    def test_a_clone_under_another_name_shares_the_home(self):
        fixture = self.projects.project("shop", {"README.md": "x\n"})
        clone = Path(self.projects.folder.name) / "elsewhere"
        subprocess.run(["/usr/bin/git", "clone", "-q", fixture.repo, clone], check=True)
        here = json.loads(self.cli(fixture, "home", "--json").stdout)
        there = json.loads(subprocess.run(
            [fixture_binary(), "home", "--json"], cwd=clone, text=True, capture_output=True, check=True,
            env={**os.environ, **self.env}).stdout)
        self.assertEqual((here["key"], here["directory"]), (there["key"], there["directory"]))

    def test_a_rewritten_history_is_a_new_project(self):
        fixture = self.projects.project("shop", {"README.md": "x\n"})
        before = json.loads(self.cli(fixture, "home", "--json").stdout)["key"]
        fixture.git("update-ref", "HEAD", commit_files(fixture, {"README.md": "rewritten\n"}))
        root = fixture.git("rev-list", "--max-parents=0", "HEAD")
        self.assertNotEqual(root, before)
        self.assertEqual(json.loads(self.cli(fixture, "home", "--json").stdout)["key"], root)

    def test_a_repository_that_still_carries_haydn_files_is_imported_not_edited(self):
        fixture = self.projects.project("shop", {
            "README.md": "Run test.sh.\n", "test.sh": "true\n", ".haydn.toml": POLICY,
            ".haydn/environment.toml": "files = []\n",
            ".haydn/notes.toml": '[[note]]\nid = "kept"\nkind = "trap"\ntext = "Totals skip nothing."\n',
        })
        doctor = json.loads(self.cli(fixture, "doctor", "--store", fixture.store).stdout)
        [legacy] = [item for item in doctor["items"] if item["name"] == "legacy-files"]
        self.assertEqual(legacy["state"], "warning")
        self.assertIn("home import", legacy["fix"])
        before = fixture.git("status", "--porcelain", "--untracked-files=all")
        imported = fixture.apply(("home", "import"), env={**os.environ, **self.env})
        self.assertIn("policy.toml", imported["imported"])
        self.assertIn("environment.toml", imported["imported"])
        self.assertEqual(imported["notes_merged"], 1)
        self.assertTrue(imported["adopted_commit"])
        # Nothing was deleted or written in the repository.
        self.assertEqual(fixture.git("status", "--porcelain", "--untracked-files=all"), before)
        self.assertTrue((fixture.repo / ".haydn.toml").exists())
        home = Path(imported["directory"])
        self.assertEqual((home / "policy.toml").read_text(encoding="utf-8"), POLICY)
        # The operator deletes the repository's copies; the policy still applies from the home.
        fixture.git("rm", "-q", "-r", ".haydn.toml", ".haydn")
        self.assertEqual(fixture.git("status", "--porcelain", "--untracked-files=all").count(".haydn"), 3)
        found = json.loads(self.cli(fixture, "discover", "--repo", ".", "--policy-ref", "HEAD").stdout)
        self.assertEqual([v["id"] for v in found["verifications"]], ["unit"], found)
        notes = json.loads(self.cli(fixture, "notes").stdout)
        self.assertEqual([note["id"] for note in notes["notes"]], ["kept"])
        # Importing again finds nothing left to import.
        again = json.loads(self.cli(fixture, "home", "import").stdout)
        self.assertEqual(again["imported"], [])

    def test_lever_files_a_repository_carries_are_imported_into_the_home(self):
        fixture = self.projects.project("shop", {
            "README.md": "x\n", ".haydn.toml": POLICY,
            ".haydn/levers/guard/check.sh": "test -f README.md\n",
            ".haydn/levers/guard/fixtures/a.txt": "a\n",
        })
        imported = fixture.apply(("home", "import"), env={**os.environ, **self.env})
        self.assertIn("levers/guard/check.sh", imported["imported"])
        self.assertIn("levers/guard/fixtures/a.txt", imported["imported"])
        home = Path(imported["directory"])
        self.assertEqual((home / "levers/guard/check.sh").read_text(encoding="utf-8"), "test -f README.md\n")
        fixture.git("rm", "-q", "-r", ".haydn.toml", ".haydn")
        self.assertFalse((fixture.repo / ".haydn").exists())
        snapshot = fixture.git("ls-tree", "-r", "--name-only", self.cli(fixture, "home", "tree").stdout.strip())
        self.assertIn(".haydn/levers/guard/check.sh", snapshot.splitlines())

    def test_an_import_applies_when_it_runs_without_a_terminal(self):
        fixture = self.projects.project("shop", {"README.md": "x\n", ".haydn.toml": POLICY})
        done = subprocess.run(
            [fixture_binary(), "home", "import"], cwd=fixture.repo, text=True, capture_output=True,
            stdin=subprocess.DEVNULL, env={**os.environ, **self.env})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertTrue((Path(self.cli(fixture, "home").stdout.strip()) / "policy.toml").exists())

    def test_a_policy_written_in_the_home_is_a_proposal_until_it_is_adopted(self):
        fixture = self.projects.project("shop", {"README.md": "x\n", "test.sh": "true\n"})
        home = Path(self.cli(fixture, "home").stdout.strip())
        (home / "policy.toml").write_text(POLICY, encoding="utf-8")
        pinned = json.loads(self.cli(fixture, "discover", "--repo", ".", "--policy-ref", "HEAD").stdout)
        self.assertEqual(pinned["verifications"], [])
        working = json.loads(self.cli(
            fixture, "discover", "--repo", ".", "--policy-ref", "HEAD::home=working").stdout)
        self.assertEqual([v["id"] for v in working["verifications"]], ["unit"])


class OperatorTests(unittest.TestCase):
    LESSON = "Read the failing test before changing the code."

    def setUp(self):
        self.projects = Projects(self)
        self.env = self.projects.env
        self.shop = self.projects.project("shop", {"README.md": "x\n", "Cargo.toml": "[package]\n"})
        self.blog = self.projects.project("blog", {"README.md": "y\n", "Cargo.toml": "[package]\n"})

    def cli(self, fixture, *argv, **kwargs):
        return fixture.cli(*argv, env=self.env, **kwargs)

    def note(self, fixture, identifier, text, *extra):
        return self.cli(fixture, "notes", "add", "--id", identifier, "--kind", "lesson", *extra, "--", text)

    def sync(self, fixture):
        return json.loads(self.cli(fixture, "operator", "sync").stdout)

    def start_lines(self, fixture, source="startup"):
        payload = json.dumps({"cwd": str(fixture.repo), "hook_event_name": "SessionStart", "source": source})
        output = self.cli(fixture, "hook", "session-start", "--store", fixture.store, payload=payload).stdout
        if not output.strip():
            return []
        text = json.loads(output)["hookSpecificOutput"]["additionalContext"]
        # The operator's lessons arrive as items of a block that says they are data.
        return [line[2:] for line in text.splitlines() if line.startswith("- haydn lesson")]

    def test_a_lesson_one_project_holds_stays_in_that_project(self):
        self.note(self.shop, "read-first", self.LESSON)
        report = self.sync(self.shop)
        self.assertEqual((report["lessons"], report["promoted"]), (0, 0))
        self.assertEqual(self.start_lines(self.shop), [])

    def test_a_lesson_two_projects_hold_is_promoted_and_reminded_where_it_applies(self):
        self.note(self.shop, "read-first", self.LESSON, "--applies-when", "Cargo.toml")
        self.note(self.blog, "same-idea", "  read the FAILING test before changing the code. ", "--applies-when", "Cargo.toml")
        report = self.sync(self.shop)
        self.assertEqual(report["lessons"], 1, report)
        for fixture in (self.shop, self.blog):
            [line] = self.start_lines(fixture)
            self.assertIn("seen in 2 projects", line)
            self.assertIn("failing test", line.lower())
        # The memory holds counters by key, never a project's name.
        memory = self.projects.data / "haydn/operator"
        text = "".join(path.read_text(encoding="utf-8") for path in memory.glob("*.toml"))
        self.assertNotIn("shop", text)
        self.assertNotIn("blog", text)
        self.assertTrue((memory / ".git").is_dir())

    def test_a_resumed_session_is_not_told_its_lessons_again(self):
        self.note(self.shop, "read-first", self.LESSON, "--applies-when", "Cargo.toml")
        self.note(self.blog, "same-idea", self.LESSON, "--applies-when", "Cargo.toml")
        self.sync(self.shop)
        # A start and a compaction are fresh context; a resume already holds them.
        for source in ("startup", "clear", "compact"):
            self.assertEqual(len(self.start_lines(self.shop, source)), 1, source)
        self.assertEqual(self.start_lines(self.shop, "resume"), [])

    def test_a_lesson_does_not_apply_where_its_files_are_absent(self):
        self.note(self.shop, "a", self.LESSON, "--applies-when", "*.py")
        self.note(self.blog, "b", self.LESSON, "--applies-when", "*.py")
        self.assertEqual(self.sync(self.shop)["lessons"], 1)
        self.assertEqual(self.start_lines(self.shop), [])

    def rejections(self):
        path = self.projects.data / "haydn/operator/rejections.toml"
        return path.read_text(encoding="utf-8") if path.exists() else ""

    def test_a_lesson_that_names_a_project_never_crosses(self):
        text = "Ask the owner of shop before changing the totals."
        self.note(self.shop, "a", text)
        self.note(self.blog, "b", text)
        report = self.sync(self.shop)
        self.assertEqual(report["lessons"], 0, report)
        # The second note's own pass recorded why; only the digest and the reason stay.
        kept = self.rejections()
        self.assertIn("reason", kept)
        self.assertNotIn("Ask the owner", kept)
        memory = self.projects.data / "haydn/operator"
        self.assertNotIn("Ask the owner", "".join(path.read_text(encoding="utf-8") for path in memory.glob("*.toml")))
        self.assertEqual(self.start_lines(self.shop), [])

    def test_a_lesson_that_names_a_path_of_its_repository_never_crosses(self):
        text = "Never edit Cargo.toml by hand."
        self.note(self.shop, "a", text)
        self.note(self.blog, "b", text)
        self.assertEqual(self.sync(self.shop)["lessons"], 0)
        self.assertIn("reason", self.rejections())
        self.assertEqual(self.start_lines(self.blog), [])

    def test_the_session_start_adds_at_most_five_lessons_by_recurrence(self):
        for number in range(7):
            text = f"Method {number}: check the narrow case first."
            self.note(self.shop, f"s{number}", text)
            self.note(self.blog, f"b{number}", text)
        self.sync(self.shop)
        self.assertEqual(len(self.start_lines(self.shop)), 5)

    def test_runs_of_every_project_can_be_searched_from_one(self):
        store = ("--store", self.shop.store)
        for fixture, word in ((self.shop, "zebra"), (self.blog, "quokka")):
            fixture.git("switch", "-q", "-c", "task/search")
            started = json.loads(self.cli(fixture, "start", *store).stdout)
            self.assertEqual(started["disposition"], "accepted", started)
            self.cli(fixture, "criterion", "add", *store, "--id", "k", "--attest", "the owner",
                     f"The {word} totals include refunds")
        # The default is the repository the command runs in.
        here = json.loads(self.cli(self.shop, "runs", "search", *store, "quokka").stdout)
        self.assertEqual(here["runs"], [])
        everywhere = json.loads(self.cli(self.shop, "runs", "search", *store, "--all-repos", "quokka").stdout)
        self.assertEqual(len(everywhere["runs"]), 1, everywhere)
        both = subprocess.run(
            [fixture_binary(), "runs", "search", "--store", self.shop.store, "--all-repos",
             "--repository", str(self.shop.repo), "x"], cwd=self.shop.repo, text=True, capture_output=True,
            env={**os.environ, **self.env})
        self.assertNotEqual(both.returncode, 0)


def fixture_binary():
    import conformance
    return str(conformance.BINARY)


if __name__ == "__main__":
    unittest.main()
