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

from effect import arms, exposure, home as store, task as task_format, trace, validate, worktree  # noqa: E402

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


SKILL = ("---\nname: build\ndescription: Entry point for changing code (agrega, arregla).\n---\n\n"
         "# Build and fix\n\nMake the smallest change that meets every criterion — and prove it.\n\n"
         "## Record before you edit\n\n1. On the default branch, `git switch -c task/NAME`.\n\n"
         "```sh\n## not a heading\n```\n\n## Playbook\n\nFollow the playbook; informe: ñandú 日本語.\n")


def make_plugin(directory):
    """A miniature packaged plugin: two skills, a role, a reference, a hook and an executable."""
    root = Path(directory)
    (root / "skills/build/references").mkdir(parents=True)
    (root / "skills/plan").mkdir(parents=True)
    (root / "skills/haydn/scripts").mkdir(parents=True)
    (root / "agents").mkdir()
    (root / "hooks").mkdir()
    (root / "libexec").mkdir()
    (root / "skills/build/SKILL.md").write_text(SKILL, encoding="utf-8")
    (root / "skills/build/references/coordinator.md").write_text("Record criteria.\nNever skip a check.\n")
    (root / "skills/plan/SKILL.md").write_text("---\nname: plan\ndescription: Decide what to build.\n---\n\nInvestigate first.\n")
    (root / "skills/haydn/scripts/haydn").write_text("#!/bin/sh\necho haydn\n")
    (root / "agents/reviewer.md").write_text("---\nname: reviewer\ndescription: Reviews.\n---\nFind regressions.\n")
    (root / "hooks/hooks.json").write_text('{"hooks": {"PreToolUse": []}}\n')
    (root / "libexec/haydn").write_text("binary")
    return root


class TraceTests(unittest.TestCase):
    def test_a_complete_trace_is_complete(self):
        self.assertTrue(trace.completeness(trace.stream(tools=2)).complete)
        self.assertTrue(trace.completeness(trace.stream(tools=0)).complete)

    def test_an_incomplete_trace_is_named(self):
        for lines, reason in [
            (trace.stream(result=None), "missing successful terminal result"),
            (trace.stream(result="error_during_execution"), "missing successful terminal result"),
            (trace.stream(denials=[{"tool_name": "Bash"}]), "permission denied"),
            (trace.stream(tools=2, dangling=True), "missing tool result"),
            (["not json"], "invalid execution JSON"),
            (trace.stream()[:-1] + [json.dumps({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "ghost"}]}}), trace.stream()[-1]], "unmatched tool result"),
        ]:
            result = trace.completeness(lines)
            self.assertFalse(result.complete, reason)
            self.assertEqual(result.reason, reason)

    def test_a_run_stopped_by_its_budget_cap_is_incomplete_and_capped(self):
        result = trace.completeness(trace.stream(result="error_max_budget_usd"))
        self.assertEqual((result.complete, result.capped), (False, True))

    def test_cost_and_skills_are_read_from_the_trace(self):
        lines = trace.stream(tools=3, cost_usd=0.42, skill_names=["build", "red-green"])
        self.assertEqual(trace.cost(lines), 0.42)
        self.assertEqual(trace.skills(lines), ["build", "red-green"])
        self.assertIsNone(trace.cost(trace.stream()))


class ExposureTests(unittest.TestCase):
    def test_a_session_that_did_nothing_with_haydn_was_not_exercised(self):
        self.assertFalse(exposure.measure(trace.stream(tools=3), [])["exercised"])
        self.assertFalse(exposure.measure(trace.stream(tools=3), None)["exercised"])

    def test_a_started_run_a_check_or_a_skill_each_exercise_haydn(self):
        self.assertTrue(exposure.measure(trace.stream(), [{"attempts": 0}])["exercised"])
        self.assertEqual(exposure.measure(trace.stream(), [{"attempts": 2}, {"attempts": 1}])["checks"], 3)
        self.assertEqual(exposure.measure(trace.stream(skill_names=["why"]), [])["skills"], ["why"])


class ArmTests(Fixture):
    def setUp(self):
        super().setUp()
        self.plugin = make_plugin(self.tmp / "plugin")

    def test_placebo_bodies_have_equal_length_and_keep_the_names(self):
        placebo = self.tmp / "placebo"
        arms.placebo(self.plugin, placebo)
        for original in arms.bodies(self.plugin):
            twin = placebo / original.relative_to(self.plugin)
            head, body = arms.split(original.read_text(encoding="utf-8"))
            twin_head, twin_body = arms.split(twin.read_text(encoding="utf-8"))
            self.assertEqual(head, twin_head, f"{original.name}: frontmatter is kept")
            self.assertEqual(len(body), len(twin_body))
            self.assertEqual(len(body.encode()), len(twin_body.encode()))
            self.assertEqual(body.count("\n"), twin_body.count("\n"))
            if body.strip():
                self.assertNotEqual(body, twin_body)
        self.assertIn("name: build", (placebo / "skills/build/SKILL.md").read_text())
        self.assertNotIn("smallest", (placebo / "skills/build/SKILL.md").read_text())

    def test_placebo_is_deterministic_and_cannot_run_haydn(self):
        first, second = self.tmp / "p1", self.tmp / "p2"
        arms.placebo(self.plugin, first)
        arms.placebo(self.plugin, second)
        self.assertEqual(store.tree_hash(first), store.tree_hash(second))
        self.assertFalse((first / "libexec").exists())
        self.assertFalse((first / "skills/haydn/scripts").exists())
        self.assertEqual(json.loads((first / "hooks/hooks.json").read_text()), {"hooks": {}})
        self.assertTrue((self.plugin / "libexec/haydn").exists(), "the real plugin is not touched")

    def test_ablating_a_skill_removes_it_and_a_section_removes_only_that_section(self):
        removed = arms.ablate(self.plugin, self.tmp / "no-plan", "plan")
        self.assertGreater(removed, 0)
        self.assertFalse((self.tmp / "no-plan/skills/plan").exists())
        self.assertTrue((self.tmp / "no-plan/skills/build").exists())
        arms.ablate(self.plugin, self.tmp / "no-section", "build", "Record before you edit")
        text = (self.tmp / "no-section/skills/build/SKILL.md").read_text(encoding="utf-8")
        self.assertNotIn("git switch", text)
        self.assertNotIn("not a heading", text, "the section includes its fenced code")
        self.assertIn("## Playbook", text)
        self.assertIn("# Build and fix", text)
        with self.assertRaises(arms.ArmError):
            arms.ablate(self.plugin, self.tmp / "x", "build", "No such heading")
        with self.assertRaises(arms.ArmError):
            arms.ablate(self.plugin, self.tmp / "y", "nothing")

    def test_arm_specs_pin_the_plugin_and_noise_follows_its_arm(self):
        specs = arms.resolve(["full", "none", "placebo", "one-line", "noise:full"], self.plugin, self.tmp / "home")
        by_name = {spec["name"]: spec for spec in specs}
        self.assertEqual(by_name["full"]["plugin_hash"], store.tree_hash(self.plugin))
        self.assertEqual(by_name["full-noise"]["plugin_hash"], by_name["full"]["plugin_hash"])
        self.assertTrue(by_name["full-noise"]["haydn"])
        self.assertFalse(by_name["placebo"]["haydn"])
        self.assertIsNone(by_name["none"]["plugin_hash"])
        self.assertEqual(arms.final_prompt(by_name["one-line"], "Fix it."), "Fix it.\n\n" + arms.ONE_LINE)
        self.assertEqual(arms.final_prompt(by_name["none"], "Fix it."), "Fix it.")
        with self.assertRaises(arms.ArmError):
            arms.resolve(["noise:full"], self.plugin, self.tmp / "home")

    def test_a_changed_plugin_no_longer_matches_its_arm(self):
        specs = arms.resolve(["full", "placebo"], self.plugin, self.tmp / "home")
        (self.plugin / "skills/plan/SKILL.md").write_text("---\nname: plan\ndescription: x.\n---\nChanged.\n")
        with self.assertRaises(arms.ArmError):
            arms.plugin_dir(specs[0], self.plugin, self.tmp / "home")
        self.assertNotEqual(arms.placebo_hash(self.plugin), specs[1]["plugin_hash"])


if __name__ == "__main__":
    unittest.main()
