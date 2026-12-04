"""evals/effect: the effect-evaluation harness, with a fake runner and a tiny
synthetic git repository. No test calls a model."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "evals"))

from effect import task as task_format, validate, worktree  # noqa: E402

PERSON = "Fixture <fixture@example.invalid> 1700000000 +0000"
BUGGY = "def total(prices):\n    return sum(prices[1:])\n"
FIXED = "def total(prices):\n    return sum(prices)\n"
REGRESSION_TEST = ("import unittest\nfrom cart import total\n\n\nclass T(unittest.TestCase):\n"
                   "    def test_empty(self):\n        self.assertEqual(total([]), 0)\n")
HIDDEN_TEST = ("import unittest\nfrom cart import total\n\n\nclass H(unittest.TestCase):\n"
               "    def test_sum(self):\n        self.assertEqual(total([5, 7]), 12)\n")


def git(directory, *args, stdin=None):
    return subprocess.run(["git", "-C", str(directory), *args], input=stdin, capture_output=True, text=True,
                          check=True).stdout.strip()


def commit(repo, message, parent=None):
    """A commit on the current index without any Git identity configuration."""
    tree = git(repo, "write-tree")
    body = f"tree {tree}\n" + (f"parent {parent}\n" if parent else "")
    body += f"author {PERSON}\ncommitter {PERSON}\n\n{message}\n"
    sha = git(repo, "hash-object", "-t", "commit", "-w", "--stdin", stdin=body)
    git(repo, "update-ref", "refs/heads/main", sha)
    return sha


def make_repo(directory):
    """A repository with a buggy base and a later commit that fixes it; the
    later commit is what a worktree must never contain. Returns (path, base, fix patch)."""
    repo = Path(directory) / "cart"
    repo.mkdir(parents=True)
    git(repo, "init", "-q", "-b", "main")
    (repo / "cart.py").write_text(BUGGY)
    (repo / "test_cart.py").write_text(REGRESSION_TEST)
    git(repo, "add", "-A")
    base = commit(repo, "base")
    (repo / "cart.py").write_text(FIXED)
    git(repo, "add", "-A")
    fix = commit(repo, "fix", base)
    patch = subprocess.run(["git", "-C", str(repo), "diff", base, fix], capture_output=True, text=True,
                           check=True).stdout
    git(repo, "reset", "-q", "--hard", base)
    git(repo, "update-ref", "refs/heads/future", fix)
    return repo, base, patch


def task_text(repo, base, **extra):
    fields = {
        "id": "cart-total", "repo": str(repo), "base": base,
        "prompt": "total([5, 7]) returns 7 and should return 12. Fix it.",
        "hidden_test": ["python3", "-m", "unittest", "-q", "hidden_cart"],
        "hidden_files": {"hidden_cart.py": HIDDEN_TEST},
        "regression_tests": [["python3", "-m", "unittest", "-q", "test_cart"]],
    }
    fields.update(extra)
    lines = []
    for key, value in fields.items():
        if key == "hidden_files":
            continue
        lines.append(f"{key} = {json.dumps(value)}")
    if fields.get("hidden_files"):
        lines.append("[hidden_files]")
        lines += [f"{json.dumps(path)} = {json.dumps(text)}" for path, text in fields["hidden_files"].items()]
    return "\n".join(lines) + "\n"


class Fixture(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="effect-test-")).resolve()
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.repo, self.base, self.patch = make_repo(self.tmp / "src")
        self.work = self.tmp / "work"
        self.work.mkdir()

    def write_task(self, directory=None, name="cart-total", **extra):
        directory = Path(directory or self.tmp / "tasks")
        directory.mkdir(exist_ok=True)
        path = directory / f"{name}.toml"
        path.write_text(task_text(self.repo, self.base, id=name, **extra))
        return path


class TaskFormatTests(Fixture):
    def test_a_valid_task_loads(self):
        loaded = task_format.load(self.write_task())
        self.assertEqual((loaded.id, loaded.base), ("cart-total", self.base))
        self.assertEqual(loaded.hidden_test[:3], ("python3", "-m", "unittest"))

    def test_the_format_names_every_problem(self):
        for text, problem in [
            ('id = "x"\n', "missing repo"),
            (task_text(self.repo, "main", id="x"), "commit hash"),
            (task_text(self.repo, self.base, id="x", surprise=1), "unknown key surprise"),
            (task_text(self.repo, self.base, id="other"), "must equal the file name"),
            (task_text(self.repo, self.base, id="x", hidden_test=[]), "hidden_test"),
            (task_text(self.repo, self.base, id="x", noop_expect_exit=0), "noop_expect_exit"),
        ]:
            with self.assertRaises(task_format.TaskError, msg=problem) as raised:
                task_format.parse(text, "x")
            self.assertIn(problem, str(raised.exception))

    def test_the_prompt_may_not_show_the_hidden_test(self):
        for prompt in ("Run python3 -m unittest -q hidden_cart and fix it.", "See hidden_cart.py."):
            with self.assertRaises(task_format.TaskError) as raised:
                task_format.parse(task_text(self.repo, self.base, id="x", prompt=prompt), "x")
            self.assertIn("hidden", str(raised.exception))

    def test_editing_a_task_changes_the_set_hash(self):
        self.write_task()
        before = task_format.task_set_hash(self.tmp / "tasks")
        self.write_task(prompt="A different prompt.")
        self.assertNotEqual(before, task_format.task_set_hash(self.tmp / "tasks"))


class ValidationTests(Fixture):
    def validate(self, **extra):
        return validate.validate(task_format.load(self.write_task(**extra)), self.work)

    def test_a_task_whose_hidden_test_fails_on_the_base_is_accepted(self):
        result = self.validate()
        self.assertTrue(result.ok, result.reason)
        self.assertEqual(result.head, self.base)
        self.assertEqual(result.base_passing, [["python3", "-m", "unittest", "-q", "test_cart"]])

    def test_a_task_whose_hidden_test_passes_on_the_base_is_refused(self):
        passing = HIDDEN_TEST.replace("12", "7")
        result = self.validate(hidden_files={"hidden_cart.py": passing})
        self.assertFalse(result.ok)
        self.assertIn("passes on the base", result.reason)

    def test_a_hidden_test_that_cannot_run_is_refused(self):
        result = self.validate(hidden_test=["no-such-command-xyz"])
        self.assertFalse(result.ok)
        self.assertIn("cannot run", result.reason)

    def test_the_declared_noop_exit_must_match(self):
        self.assertTrue(self.validate(noop_expect_exit=1).ok)
        result = self.validate(noop_expect_exit=2)
        self.assertFalse(result.ok)
        self.assertIn("not the expected 2", result.reason)

    def test_a_failing_regression_test_on_the_base_is_refused(self):
        result = self.validate(regression_tests=[["python3", "-c", "raise SystemExit(3)"]])
        self.assertFalse(result.ok)
        self.assertIn("regression tests fail on the base", result.reason)

    def test_the_worktree_is_cut_off_from_the_fix_and_the_source(self):
        directory = worktree.prepare(self.repo, self.base, self.work, "w")
        self.assertEqual(worktree.head(directory), self.base)
        self.assertEqual(worktree.git(directory, "for-each-ref"), "")
        self.assertEqual(worktree.git(directory, "remote"), "")
        future = git(self.repo, "rev-parse", "future")
        probe = subprocess.run(["git", "-C", str(directory), "cat-file", "-e", future], capture_output=True)
        self.assertNotEqual(probe.returncode, 0, "the later commit must not exist in the worktree")
        self.assertTrue(directory.is_relative_to(self.work))


if __name__ == "__main__":
    unittest.main()
