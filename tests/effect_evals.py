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

from effect import arms, cli, exposure, fake, home as store, judge, plan as plan_module, report as report_module  # noqa: E402
from effect import runner as runner_module, stats, task as task_format, trace, validate, worktree  # noqa: E402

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


class StatsTests(unittest.TestCase):
    """A known table: 20 tasks; arm a alone fixes 8, arm b alone fixes 2, both fix 5, neither fixes 5."""

    def table(self):
        by_task, index = {}, 0
        for pair, count in (((1, 0), 8), ((0, 1), 2), ((1, 1), 5), ((0, 0), 5)):
            for _ in range(count):
                by_task[index] = [pair]
                index += 1
        return by_task

    def test_the_known_table(self):
        row = stats.paired_binary(self.table(), 10000, 7, "known")
        self.assertEqual((row["pairs"], row["k_a"], row["k_b"], row["discordant"]), (20, 13, 7, 10))
        self.assertAlmostEqual(row["diff"], 0.30)
        self.assertAlmostEqual(row["p"], 2 * 56 / 1024)          # exact McNemar, 8 of 10 one way
        self.assertAlmostEqual(row["mdd"], 8 / 20)               # ten discordant pairs: a lead of 8 is the least that is significant
        self.assertLessEqual(row["lo"], 0.0)                      # the interval reaches 0, as the p-value says
        self.assertTrue(0.45 <= row["hi"] <= 0.65, row["hi"])
        self.assertEqual(row, stats.paired_binary(self.table(), 10000, 7, "known"), "the same seed gives the same interval")

    def test_the_minimum_detectable_difference_needs_enough_discordant_pairs(self):
        for discordant, expected in [(0, None), (4, None), (5, None), (6, 6 / 20), (7, 7 / 20), (10, 8 / 20)]:
            self.assertEqual(stats.minimum_detectable(20, discordant), expected, discordant)

    def test_an_all_one_way_table_has_a_degenerate_interval_above_zero(self):
        row = stats.paired_binary({i: [(1, 0)] for i in range(12)}, 2000, 1, "all")
        self.assertEqual((row["diff"], row["lo"], row["hi"]), (1.0, 1.0, 1.0))

    def test_a_balanced_table_includes_zero(self):
        row = stats.paired_binary({i: [(1, 0) if i < 6 else (0, 1)] for i in range(12)}, 4000, 3, "balanced")
        self.assertEqual(row["diff"], 0.0)
        self.assertTrue(row["lo"] < 0 < row["hi"])
        self.assertEqual(row["p"], 1.0)

    def test_clustering_widens_the_interval(self):
        # The same 12 pairs as 12 tasks, or as 3 tasks of 4 identical pairs each.
        spread = {i: [(1, 0)] * 1 if i < 9 else [(0, 0)] for i in range(12)}
        clustered = {0: [(1, 0)] * 4, 1: [(1, 0)] * 4, 2: [(1, 0)] * 3 + [(0, 0)] * 1, 3: [(0, 0)] * 4}
        width = lambda row: row["hi"] - row["lo"]
        self.assertGreater(width(stats.paired_binary(clustered, 4000, 5, "c")),
                           width(stats.paired_binary(spread, 4000, 5, "c")))

    def test_cost_per_fix_ratio_and_the_arm_that_fixed_nothing(self):
        by_task = {i: (2.0, 1, 1.0, 1) for i in range(5)}      # a costs 2 per fix, b costs 1
        row = stats.cost_ratio(by_task, 2000, 1, "cost")
        self.assertEqual((row["a"], row["b"], row["ratio"]), (2.0, 1.0, 2.0))
        none = stats.cost_ratio({i: (2.0, 0, 1.0, 1) for i in range(5)}, 500, 1, "cost")
        self.assertIsNone(none["ratio"])
        self.assertIsNone(none["lo"])

    def test_paired_mean_of_lines(self):
        row = stats.paired_mean({i: [(10, 4)] for i in range(8)}, 1000, 1, "lines")
        self.assertEqual((row["diff"], row["lo"], row["hi"]), (6.0, 6.0, 6.0))


class WordingTests(unittest.TestCase):
    rules = {"min_pairs": 10}

    def row(self, **extra):
        return {"pairs": 20, "lo": 0.05, "hi": 0.4, **extra}

    def test_a_direction_is_claimed_only_with_its_interval(self):
        self.assertIn("higher fix rate, 95% interval", report_module.wording(self.row(), self.rules))
        self.assertIn("lower fix rate, 95% interval", report_module.wording(self.row(lo=-0.4, hi=-0.05), self.rules))
        self.assertIn("no difference detected", report_module.wording(self.row(lo=-0.1, hi=0.3), self.rules))

    def test_too_few_pairs_or_no_interval_is_no_claim(self):
        for row in (self.row(pairs=3), self.row(lo=None, hi=None)):
            text = report_module.wording(row, self.rules)
            self.assertTrue(text.startswith("no claim"), text)
            for word in ("higher", "lower", "improv", "better"):
                self.assertNotIn(word, text)


class RunnerTests(Fixture):
    def test_the_claude_command_carries_the_arm_plugin_budget_and_model_not_the_prompt(self):
        runner = runner_module.ClaudeRunner("claude")
        request = lambda plugin: runner_module.RunRequest("t", {"name": "x"}, "SECRET PROMPT", self.work, plugin,
                                                           "claude-test-1", runner_module.Budget(1.5), self.tmp / "state")
        full = runner.command(request(self.tmp / "plugin"))
        self.assertEqual(full[full.index("--plugin-dir") + 1], str(self.tmp / "plugin"))
        self.assertEqual(full[full.index("--model") + 1], "claude-test-1")
        self.assertEqual(full[full.index("--max-budget-usd") + 1], "1.5")
        self.assertNotIn("--plugin-dir", runner.command(request(None)))
        self.assertFalse(any("SECRET" in part for part in full), "the prompt goes in on standard input")
        self.assertEqual(runner.environment(request(None))["XDG_STATE_HOME"], str(self.tmp / "state"))


class JudgeTests(Fixture):
    def oracle(self):
        good = {pair["good"] for pair in judge.load_pairs()}
        return lambda rubric, request, a, b: "a" if a in good else "b"

    def test_a_judge_that_separates_the_seeded_pairs_in_both_orders_is_qualified(self):
        record = judge.qualify(self.oracle(), "Prefer the smaller, focused diff.", "oracle")
        self.assertTrue(record["qualified"], record["reasons"])
        self.assertEqual((record["agreement"], record["verdicts_count"]), (1.0, 12))

    def test_a_judge_that_cannot_separate_the_pair_is_not_qualified(self):
        for name, verdict in (("always-a", lambda *_: "a"), ("always-b", lambda *_: "b"), ("ties", lambda *_: "tie")):
            record = judge.qualify(verdict, "rubric", name)
            self.assertFalse(record["qualified"], name)
            self.assertLess(record["agreement"], judge.AGREEMENT)

    def test_the_bar_is_agreement_of_point_eight_over_at_least_six_pairs(self):
        good = {pair["good"] for pair in judge.load_pairs()}
        misses = iter([True] * 3 + [False] * 100)      # wrong on 3 of 12 verdicts: 0.75

        def noisy(rubric, request, a, b):
            right = "a" if a in good else "b"
            return ("b" if right == "a" else "a") if next(misses) else right

        self.assertFalse(judge.qualify(noisy, "r", "noisy")["qualified"])
        misses = iter([True] * 2 + [False] * 100)      # wrong on 2 of 12: 0.83
        self.assertTrue(judge.qualify(noisy, "r", "less-noisy")["qualified"])
        few = judge.qualify(self.oracle(), "r", "few", judge.load_pairs()[:5])
        self.assertFalse(few["qualified"])
        self.assertIn("fewer than 6", few["reasons"][0])

    def test_a_command_judge_reads_json_and_a_broken_command_is_a_tie(self):
        script = self.tmp / "judge.py"
        script.write_text("import json, sys\nd = json.load(sys.stdin)\nprint('a' if len(d['a']) < len(d['b']) else 'b')\n")
        verdict = judge.CommandJudge([sys.executable, str(script)])("r", "q", "short", "much longer text")
        self.assertEqual(verdict, "a")
        self.assertEqual(judge.CommandJudge(["false"])("r", "q", "a", "b"), "tie")


class Experiment(Fixture):
    """Tasks over one synthetic repository, a miniature plugin, and a home. Two
    tasks keep the suite fast; `Six` is for the tests that need an interval."""
    TASKS = ["t1", "t2"]
    UNFIXED = None          # the one task even the full arm does not fix

    def setUp(self):
        super().setUp()
        self.plugin = make_plugin(self.tmp / "package")
        self.home = self.tmp / "home"
        self.tasks = self.tmp / "tasks"
        for name in self.TASKS:
            self.write_task(self.tasks, name)
        self.output = []

    def exercised(self):
        return fake.Behavior(self.patch, cost=1.0, skills=("build",), haydn_runs=[{"attempts": 1}])

    def behaviors(self):
        """full fixes every task but UNFIXED, exercising Haydn; none fixes the first two."""
        fix = lambda cost: fake.Behavior(self.patch, cost=cost)
        table = {}
        for name in self.TASKS:
            patch = None if name == self.UNFIXED else self.patch
            table[(name, "full")] = fake.Behavior(patch, cost=1.0, skills=("build",), haydn_runs=[{"attempts": 1}])
            table[(name, "full-noise")] = table[(name, "full")]
        for name in self.TASKS[:2]:
            table[(name, "none")] = fix(1.0)
        return table

    def cli(self, *argv, runner=None):
        return cli.main(["--home", str(self.home), *argv], runner=runner, out=self.output.append)

    def plan(self, arms=("full", "none"), extra=(), runner=None):
        argv = ["plan", "--name", "demo", "--tasks", str(self.tasks), "--model", "m-1", "--budget-usd", "2",
                "--repeats", "1", "--seed", "11", "--min-pairs", "5", "--package", str(self.plugin), *extra]
        for arm in arms:
            argv += ["--arm", arm]
        status = self.cli(*argv, runner=runner or fake.FakeRunner(self.behaviors()))
        self.assertEqual(status, 0, self.output)
        return sorted((self.home / "plans").glob("*.json"))[-1].stem

    def run_plan(self, plan_id, runner):
        return self.cli("run", "--plan", plan_id, "--tasks", str(self.tasks), "--max-total-usd", "100",
                        "--package", str(self.plugin), runner=runner)

    def run_all(self, behaviors=None, arms=("full", "none")):
        plan_id = self.plan(arms=arms)
        runner = fake.FakeRunner(behaviors if behaviors is not None else self.behaviors())
        self.assertEqual(self.run_plan(plan_id, runner), 0, self.output)
        return plan_id, runner

    def stored_report(self, plan_id):
        self.report(plan_id)
        return json.loads((self.home / "reports" / plan_id / "report.json").read_text())

    def report(self, plan_id, *extra):
        self.output.clear()
        status = self.cli("report", "--plan", plan_id, "--tasks", str(self.tasks), *extra)
        return status, "\n".join(self.output)


class PlanTests(Experiment):
    def test_the_plan_binds_arms_tasks_analyzer_runner_and_rules(self):
        plan = plan_module.load(self.home, self.plan(arms=("full", "none", "placebo", "noise:full")))
        self.assertEqual([arm["name"] for arm in plan["arms"]], ["full", "none", "placebo", "full-noise"])
        self.assertEqual(plan["tasks"]["hash"], task_format.task_set_hash(self.tasks))
        self.assertEqual(plan["analyzer_hash"], store.analyzer_hash())
        self.assertEqual(plan["runner"], {"name": "fake", "version": "fake-1"})
        self.assertEqual(plan["model"], "m-1")
        self.assertIn("benefit", plan["decision"])
        self.assertEqual([c["role"] for c in plan["contrasts"]], ["effect", "control", "noise"])
        self.assertEqual(set(plan["task_validation"]), set(self.TASKS))

    def test_planning_refuses_a_task_whose_hidden_test_passes_on_the_base(self):
        self.write_task(self.tasks, "t7", hidden_files={"hidden_cart.py": HIDDEN_TEST.replace("12", "7")})
        status = self.cli("plan", "--name", "d", "--tasks", str(self.tasks), "--arm", "none", "--model", "m",
                          "--budget-usd", "1", "--package", str(self.plugin), runner=fake.FakeRunner())
        self.assertEqual(status, 2)
        self.assertIn("t7", "\n".join(self.output))
        self.assertFalse((self.home / "plans").exists())

    def test_a_plan_cannot_be_edited_under_its_id(self):
        plan_id = self.plan()
        path = self.home / "plans" / f"{plan_id}.json"
        path.write_text(path.read_text().replace('"m-1"', '"m-2"'))
        with self.assertRaises(ValueError):
            plan_module.load(self.home, plan_id)

    def test_a_judge_record_is_kept_with_the_plan(self):
        judge.save(self.home, judge.qualify(lambda *_: "a", "rubric", "lazy"))
        plan = plan_module.load(self.home, self.plan(arms=("none",), extra=("--judge", "lazy")))
        self.assertEqual([(j["name"], j["qualified"]) for j in plan["judges"]], [("lazy", False)])
        self.assertIn("not qualified", "\n".join(self.output))


class Six(Experiment):
    """Six tasks: full fixes five of them, none fixes two."""
    TASKS = ["t1", "t2", "t3", "t4", "t5", "t6"]
    UNFIXED = "t6"


class IntervalTests(Six):
    def test_the_report_gives_k_of_n_intervals_and_the_minimum_detectable_difference(self):
        plan_id, runner = self.run_all(arms=("full", "none", "placebo", "noise:full"))
        self.assertEqual(len(runner.calls), 6 * 4)
        self.assertEqual(len(set(runner.calls)), 24)
        status, text = self.report(plan_id)
        self.assertEqual(status, 0, text)
        self.assertIn("full: fixed 5 of 6 scored", text)
        self.assertIn("none: fixed 2 of 6 scored", text)
        self.assertIn("full vs none (effect)", text)
        self.assertIn("minimum detectable difference", text)
        report = json.loads((self.home / "reports" / plan_id / "report.json").read_text())
        effect = next(c for c in report["contrasts"] if c["role"] == "effect")
        fix = effect["fix_rate"]
        self.assertEqual((fix["k_a"], fix["k_b"], fix["pairs"], fix["a_only"]), (5, 2, 6, 3))
        self.assertGreater(fix["lo"], 0)
        self.assertIn("higher fix rate, 95% interval", effect["verdict"])
        self.assertEqual(next(c for c in report["contrasts"] if c["role"] == "control")["b"], "placebo")
        self.assertEqual(next(c for c in report["contrasts"] if c["role"] == "noise")["fix_rate"]["discordant"], 0)
        for line in text.splitlines():             # a direction never appears without its interval
            if "higher" in line or "lower" in line:
                self.assertIn("95% interval", line)
            self.assertNotIn("improv", line.lower())

    def test_an_incomplete_trace_is_not_scored(self):
        behaviors = self.behaviors()
        behaviors[("t3", "none")] = fake.Behavior(self.patch, shape="dangling")    # would have fixed t3
        behaviors[("t4", "none")] = fake.Behavior(self.patch, shape="capped", cost=2.0)
        behaviors[("t5", "none")] = fake.Behavior(shape="denied")
        plan_id, _ = self.run_all(behaviors)
        records = {(r["task"], r["arm"]): r for r in report_module.load_records(self.home, plan_id)}
        dangling = records[("t3", "none")]
        self.assertEqual((dangling["scored"], dangling["incomplete_reason"]), (False, "missing tool result"))
        self.assertNotIn("fixed", dangling)
        self.assertEqual(records[("t4", "none")]["incomplete_reason"], "budget cap reached")
        self.assertTrue(records[("t4", "none")]["capped"])
        self.assertEqual(records[("t5", "none")]["incomplete_reason"], "permission denied")
        text = self.report(plan_id)[1]
        self.assertIn("none: fixed 2 of 3 scored", text)
        self.assertIn("incomplete, not scored: 1 budget cap reached, 1 missing tool result, 1 permission denied", text)
        self.assertIn("3 pairs with an unscored run", text)

    def test_an_unexercised_full_run_is_not_exercised_and_not_a_loss(self):
        behaviors = self.behaviors()
        behaviors[("t4", "full")] = fake.Behavior()                       # Haydn never started, nothing fixed
        plan_id, _ = self.run_all(behaviors)
        report = self.stored_report(plan_id)
        full = next(a for a in report["arms"] if a["arm"] == "full")
        self.assertEqual((full["exposure"]["exercised"], full["exposure"]["not_exercised"]), (5, 1))
        effect = next(c for c in report["contrasts"] if c["role"] == "effect")
        self.assertEqual(effect["dropped"]["not_exercised"], 1)
        self.assertEqual(effect["fix_rate"]["pairs"], 5, "the unexercised pair leaves the claim")
        self.assertEqual(effect["fix_rate"]["k_a"], 4)
        self.assertEqual(effect["fix_rate_all_runs"]["pairs"], 6, "the descriptive line keeps it, labelled as such")
        text = self.report(plan_id)[1]
        self.assertIn("not exercised in 1", text)
        self.assertIn("1 pairs where Haydn was not exercised", text)
        self.assertIn("descriptive, all scored pairs including unexercised Haydn runs", text)
        self.assertNotIn("lost", text)

    def test_a_cut_that_loses_fixes_does_not_land(self):
        self.cli("ablate", "--skill", "plan", "--package", str(self.plugin))
        plan_id = self.plan(arms=("full", "ablation:plan"), extra=("--ablation-margin", "1.0"))
        behaviors = {(t, "full"): self.exercised() for t in self.TASKS}
        behaviors.update({(t, "ablation-plan"): fake.Behavior(haydn_runs=[{"attempts": 1}]) for t in self.TASKS})
        self.run_plan(plan_id, fake.FakeRunner(behaviors))
        text = self.stored_report(plan_id)["contrasts"][0]["ablation"]
        self.assertTrue(text.startswith("the cut does not land"), text)


class MeasureTests(Experiment):
    def test_a_rerun_adds_nothing(self):
        plan_id, runner = self.run_all()
        self.assertEqual(len(runner.calls), 4)
        again = fake.FakeRunner(self.behaviors())
        self.run_plan(plan_id, again)
        self.assertEqual(again.calls, [])

    def test_test_files_regressions_lines_and_cost_are_measured(self):
        behaviors = self.behaviors()
        weaken = self.patch + (
            "diff --git a/test_cart.py b/test_cart.py\n--- a/test_cart.py\n+++ b/test_cart.py\n"
            "@@ -3,5 +3,5 @@\n \n \n class T(unittest.TestCase):\n     def test_empty(self):\n"
            "-        self.assertEqual(total([]), 0)\n+        self.assertEqual(total([]), 0); pass\n")
        behaviors[("t1", "none")] = fake.Behavior(weaken, cost=3.0)
        behaviors[("t2", "none")] = fake.Behavior(self.patch.replace("sum(prices)", "sum(prices) if prices else 1"), cost=3.0)
        plan_id, _ = self.run_all(behaviors)
        records = {(r["task"], r["arm"]): r for r in report_module.load_records(self.home, plan_id)}
        self.assertTrue(records[("t1", "none")]["touched_tests"])
        self.assertEqual(records[("t1", "none")]["nontest_lines"], 2, "test files do not count as non-test lines")
        self.assertFalse(records[("t2", "none")]["touched_tests"])
        self.assertTrue(records[("t2", "none")]["fixed"])
        self.assertEqual(records[("t2", "none")]["regressions"], ["python3 -m unittest -q test_cart"])
        self.assertEqual(records[("t2", "full")]["regressions"], [])
        text = self.report(plan_id)[1]
        self.assertIn("cost $", text)
        self.assertIn("ratio", text)

    def test_cost_is_not_reported_when_the_runner_reports_none(self):
        plan_id, _ = self.run_all({(None, "full"): fake.Behavior(self.patch, haydn_runs=[{"attempts": 1}])})
        self.assertIn("cost per verified fix: not reported", self.report(plan_id)[1])

    def test_the_one_line_arm_adds_its_sentence_to_the_prompt_only(self):
        seen = []

        class Spy(fake.FakeRunner):
            def run(self, request):
                seen.append((request.arm["name"], request.prompt, request.plugin))
                return super().run(request)

        plan_id = self.plan(arms=("none", "one-line"))
        self.assertEqual(self.run_plan(plan_id, Spy()), 0)
        self.assertEqual(len(seen), 4)
        for name, prompt, plugin in seen:
            self.assertEqual(arms.ONE_LINE in prompt, name == "one-line")
            self.assertIsNone(plugin)
            self.assertNotIn("hidden_cart", prompt)

    def test_a_text_arm_patches_the_worktree_and_is_not_scored_as_the_agents_change(self):
        patches = self.tmp / "pruned"
        patches.mkdir()
        for name in self.TASKS:
            (patches / f"{name}.patch").write_text(
                "diff --git a/AGENTS.md b/AGENTS.md\nnew file mode 100644\n--- /dev/null\n+++ b/AGENTS.md\n"
                "@@ -0,0 +1,2 @@\n+Prefer small steps.\n+Run the tests.\n")
        seen = []

        class Spy(fake.FakeRunner):
            def run(self, request):
                seen.append((request.arm["name"], (request.worktree / "AGENTS.md").is_file(), request.plugin))
                return super().run(request)

        arm = f"text:pruned={patches}"
        plan_id = self.plan(arms=("none", arm))
        plan = plan_module.load(self.home, plan_id)
        self.assertEqual(plan["contrasts"], [{"a": "text-pruned", "b": "none", "role": "ablation"}])
        self.assertEqual(plan["arms"][1]["patches_hash"], store.tree_hash(patches))
        self.assertFalse(plan["arms"][1]["haydn"])
        behaviors = {(None, "none"): fake.Behavior(self.patch, cost=1.0), (None, "text-pruned"): fake.Behavior(self.patch, cost=1.0)}
        self.assertEqual(self.run_plan(plan_id, Spy(behaviors)), 0, self.output)
        self.assertEqual(sorted((name, present) for name, present, _ in seen),
                         [("none", False)] * 2 + [("text-pruned", True)] * 2)
        self.assertTrue(all(plugin is None for _, _, plugin in seen))
        records = [json.loads(path.read_text()) for path in (self.home / "runs" / plan_id).glob("*.json")]
        for record in records:
            self.assertNotIn("AGENTS.md", [item["path"] for item in record["files"]], record["arm"])
        self.assertEqual({r["nontest_lines"] for r in records if r["arm"] == "text-pruned"},
                         {r["nontest_lines"] for r in records if r["arm"] == "none"})
        (patches / "t1.patch").write_text("changed\n")
        self.assertNotEqual(self.run_plan(plan_id, Spy(behaviors)), 0)
        self.assertIn("patches behind arm text-pruned", "\n".join(self.output))

    def test_a_cut_is_inconclusive_when_the_discordant_pairs_cannot_detect_a_fall(self):
        self.assertEqual(self.cli("ablate", "--skill", "build", "--section", "Record before you edit",
                                  "--package", str(self.plugin)), 0, self.output)
        plugin = self.home / "ablations/build--record-before-you-edit/plugin"
        self.assertNotIn("git switch", (plugin / "skills/build/SKILL.md").read_text(encoding="utf-8"))
        self.assertIn("git switch", (self.plugin / "skills/build/SKILL.md").read_text(encoding="utf-8"))
        plan_id = self.plan(arms=("full", "ablation:build--record-before-you-edit"))
        plan = plan_module.load(self.home, plan_id)
        self.assertEqual(plan["contrasts"], [{"a": "ablation-build--record-before-you-edit", "b": "full", "role": "ablation"}])
        self.assertEqual(plan["arms"][1]["plugin_hash"], store.tree_hash(plugin))
        same = {(None, "full"): self.exercised(), (None, "ablation-build--record-before-you-edit"): self.exercised()}
        self.assertEqual(self.run_plan(plan_id, fake.FakeRunner(same)), 0)
        text = self.stored_report(plan_id)["contrasts"][0]["ablation"]
        self.assertTrue(text.startswith("inconclusive"), text)


class RefusalTests(Experiment):
    def setUp(self):
        super().setUp()
        self.plan_id = self.plan()

    def test_a_changed_task_set_refuses_run_and_report(self):
        self.assertEqual(self.run_plan(self.plan_id, fake.FakeRunner(self.behaviors())), 0)
        self.write_task(self.tasks, "t1", prompt="A different prompt for the same task.")
        self.output.clear()
        runner = fake.FakeRunner()
        self.assertEqual(self.run_plan(self.plan_id, runner), 2)
        self.assertEqual(runner.calls, [])
        self.assertIn("the task set has changed", "\n".join(self.output))
        status, text = self.report(self.plan_id)
        self.assertEqual(status, 2)
        self.assertIn("task set differs", text)

    def test_a_changed_analyzer_refuses_run_and_report(self):
        original = store.analyzer_hash
        store.analyzer_hash = lambda root=None: "0" * 64
        self.addCleanup(setattr, store, "analyzer_hash", original)
        runner = fake.FakeRunner()
        self.assertEqual(self.run_plan(self.plan_id, runner), 2)
        self.assertEqual(runner.calls, [], "nothing ran")
        self.assertIn("analyzer", "\n".join(self.output))
        self.assertEqual(self.report(self.plan_id)[0], 2)

    def test_the_analyzer_hash_follows_the_harness_files(self):
        copy = self.tmp / "harness"
        shutil.copytree(store.HARNESS, copy, ignore=shutil.ignore_patterns("__pycache__"))
        self.assertEqual(store.analyzer_hash(copy), store.analyzer_hash())
        (copy / "stats.py").write_text((copy / "stats.py").read_text() + "\n# changed\n")
        self.assertNotEqual(store.analyzer_hash(copy), store.analyzer_hash())

    def test_a_changed_plugin_or_runner_refuses_run(self):
        (self.plugin / "skills/plan/SKILL.md").write_text("---\nname: plan\ndescription: x.\n---\nChanged.\n")
        self.assertEqual(self.run_plan(self.plan_id, fake.FakeRunner()), 2)
        self.assertIn("arm full", "\n".join(self.output))
        shutil.rmtree(self.plugin)
        make_plugin(self.plugin)
        self.output.clear()
        self.assertEqual(self.run_plan(self.plan_id, fake.FakeRunner(version="fake-2")), 2)
        self.assertIn("the runner is fake fake-2", "\n".join(self.output))

    def test_runs_made_against_a_different_plan_cannot_support_a_claim(self):
        self.assertEqual(self.run_plan(self.plan_id, fake.FakeRunner(self.behaviors())), 0)
        path = next((self.home / "runs" / self.plan_id).glob("*.json"))
        record = json.loads(path.read_text())
        record["plan_id"] = "0123456789abcdef"
        path.write_text(json.dumps(record))
        status, text = self.report(self.plan_id)
        self.assertEqual(status, 2)
        self.assertIn("made against a different plan", text)

    def test_a_run_needs_a_spend_ceiling_for_the_claude_runner(self):
        status = self.cli("run", "--plan", self.plan_id, "--tasks", str(self.tasks), "--max-total-usd", "1",
                          "--package", str(self.plugin), runner=type("C", (fake.FakeRunner,), {"name": "claude"})())
        self.assertEqual(status, 2)
        self.assertIn("worst-case spend $8.00", "\n".join(self.output))


class SandboxTests(Experiment):
    def snapshot(self, *roots):
        return {str(path): (path.read_bytes() if path.is_file() else None)
                for root in roots for path in sorted(Path(root).rglob("*")) if not path.is_symlink()}

    def test_nothing_is_written_outside_the_home_and_the_throwaway_worktrees(self):
        outside = self.tmp / "outside"
        outside.mkdir()
        fake_home, scratch = outside / "home", outside / "tmp"
        fake_home.mkdir()
        scratch.mkdir()
        guarded = [self.repo, self.plugin, self.tasks, fake_home, scratch]
        before = self.snapshot(*guarded)
        status = lambda: subprocess.run(["git", "-C", str(ROOT), "status", "--porcelain"], capture_output=True,
                                        text=True).stdout
        repo_status = status()
        saved = {key: os.environ.get(key) for key in ("HOME", "XDG_STATE_HOME", "HAYDN_EFFECT_HOME", "TMPDIR")}
        saved_tmp = tempfile.tempdir
        os.environ.update({"HOME": str(fake_home), "TMPDIR": str(scratch)})
        os.environ.pop("XDG_STATE_HOME", None)
        os.environ.pop("HAYDN_EFFECT_HOME", None)
        tempfile.tempdir = str(scratch)

        def restore():
            tempfile.tempdir = saved_tmp
            for key, value in saved.items():
                os.environ.pop(key, None) if value is None else os.environ.__setitem__(key, value)

        self.addCleanup(restore)
        plan_id = self.plan(arms=("full", "none", "placebo"))
        self.assertEqual(self.run_plan(plan_id, fake.FakeRunner(self.behaviors())), 0, self.output)
        self.assertEqual(self.report(plan_id)[0], 0)
        self.assertEqual(self.snapshot(*guarded), before, "the repository, plugin, tasks, HOME and TMPDIR are untouched")
        self.assertEqual(list(scratch.iterdir()), [], "every throwaway worktree is removed")
        self.assertEqual(status(), repo_status, "this repository is untouched")
        for kind in ("plans", "runs", "reports", "arms"):
            self.assertTrue((self.home / kind).is_dir(), kind)

    def test_a_write_outside_the_roots_is_refused(self):
        with self.assertRaises(PermissionError):
            store.write_atomic(self.tmp / "elsewhere.json", "{}", [self.home])
        with self.assertRaises(PermissionError):
            store.write_atomic(self.home / ".." / "escape.json", "{}", [self.home])

    def test_the_clone_fallback_is_also_cut_off_from_the_fix(self):
        directory = self.work / "clone"
        worktree.clone(str(self.repo), self.base, directory)
        self.assertEqual(worktree.head(directory), self.base)
        future = git(self.repo, "rev-parse", "future")
        self.assertNotEqual(subprocess.run(["git", "-C", str(directory), "cat-file", "-e", future],
                                           capture_output=True).returncode, 0)
        self.assertEqual(worktree.git(directory, "remote"), "")

    def test_a_worktree_inside_the_source_repository_is_refused(self):
        with self.assertRaises(worktree.WorktreeError):
            worktree.prepare(self.repo, self.base, self.repo, "inside")


if __name__ == "__main__":
    unittest.main()
