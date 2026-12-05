# Measuring Haydn's effect

Trigger evals show that a skill opens, and `behavior.py` shows what an agent did in one scenario. Neither shows that the outcome improved. `evals/effect/` is a maintainer tool for that question (ADR 0091): the same tasks run under several arms, hidden tests decide, and the plan is fixed before any data. It ships no tasks and no skill; you write the tasks. Its tests (`tests/effect_evals.py`) use a fake runner and call no model.

**A task** is one TOML file in a directory you choose, `NAME.toml`:

```toml
id = "cart-total"                          # the file stem
repo = "https://example.invalid/cart.git"  # a URL or a local path; nothing is written to it
base = "3f2a9c1"                           # the commit the agent starts from
prompt = "total([5, 7]) returns 7 and should return 12."
hidden_test = ["python3", "-m", "unittest", "-q", "hidden_cart"]   # never shown to the agent
# optional
regression_tests = [["python3", "-m", "unittest", "-q", "test_cart"]]  # must pass on the base
noop_expect_exit = 1                       # the exit the hidden test must give on the base
test_globs = ["tests/**"]                  # what counts as a test file (a default exists)
[hidden_files]                             # written into the worktree only when scoring
"hidden_cart.py" = "import unittest\n..."
```

A task is refused when its hidden test passes on the unmodified base (a no-op run), when it cannot run there, or when the prompt names the hidden command or files.

**Arms**, declared per experiment with `--arm`: `full` (the packaged plugin), `none`, `placebo` (every skill and role body replaced by neutral text of equal length, generated from the real files, frontmatter kept so routing still happens; Haydn's hooks and executables removed), `one-line` (no plugin; the prompt ends with "Make the smallest change that fixes the issue, and nothing more."), `noise:ARM` (a second, independent run of ARM, to measure the noise floor) and `ablation:ID`.

**A run** gets a fresh checkout of the base commit outside every repository (no remote, no other ref, no later commit), a budget cap per run (`--budget-usd`) and a timeout. A run is scored only when its trace is complete: a successful terminal result, no permission denial, every tool call answered. A run that hit its cap is recorded as incomplete, never scored. For arms that run Haydn, the run's own store (`XDG_STATE_HOME` is set per run) says whether a run started and how many checks ran, and the trace says which skills loaded; a run where Haydn was not exercised is reported as "not exercised" and leaves the claim, never counted as a loss.

**Reports** give, per arm, k of n fixed by the hidden tests; per contrast the paired difference with a task-cluster bootstrap interval, the exact McNemar p and the minimum detectable difference from the discordant pairs; cost per verified fix when the runner reports cost; non-test lines changed on pairs both arms fixed; the share of runs that touched test files; and regressions (regression tests that passed on the base and fail after the run). The report says a rate is higher or lower only beside its 95% interval, and otherwise "no difference detected".

By hand:

```sh
python3 scripts/package.py claude                                  # the plugin under test: dist/claude/haydn
python3 evals/effect/cli.py validate --tasks ~/effect-tasks         # format and the no-op control; no model
python3 evals/effect/cli.py plan --name first --tasks ~/effect-tasks --model MODEL \
  --arm full --arm none --arm placebo --arm noise:full --arm one-line \
  --repeats 3 --budget-usd 2                                        # writes the plan to Haydn's home; prints the worst-case spend
python3 evals/effect/cli.py run --plan PLAN_ID --tasks ~/effect-tasks --max-total-usd 300   # spends money: claude -p per run
python3 evals/effect/cli.py report --plan PLAN_ID --tasks ~/effect-tasks
```

`plan` writes before any run: the arms (with the hash of each plugin tree), the task-set hash, the analyzer hash (sha256 over the files of `evals/effect/` in path order), the runner, model and CLI versions, the seed, the decision rules and any judge qualification. `run` refuses when the current hashes differ from the plan, and `report` refuses to make a claim from runs against a different plan. Plans, runs, reports, judge records and built arms live in `$HAYDN_EFFECT_HOME`, else `$XDG_STATE_HOME/haydn/effect`, never in a repository. `run` refuses when the plan's worst-case spend exceeds `--max-total-usd`. The agent can run commands in its throwaway worktree: run on a machine you can afford to lose files on.

**Ablation** is the effect gate for the brevity rewrite. `effect ablate --skill NAME [--section HEADING]` builds a plugin with that skill, or that one section of it, removed, and prints `--arm ablation:ID`. Put it in a plan next to `full`; the report gives `ablation-ID vs full` and states whether the cut lands: only when its fix rate did not fall (point difference of at least 0 and an interval lower bound of at least minus `--ablation-margin`, 5 points by default); with too few discordant pairs to detect a fall that size it says inconclusive. Run it before landing a cut; this repository runs nothing itself.

**Judges.** An LLM rubric, and the taste judge (ADR 0082), must separate seeded good/bad pairs before its verdicts count: `effect qualify --name JUDGE --rubric FILE -- COMMAND ...` shows 6 pairs in both orders (`evals/effect/judge_pairs.json`) to a command that reads the request and two diffs as JSON on stdin and prints `a`, `b` or `tie`, and keeps the record when agreement is at least 0.8 (the rule of `haydn taste calibrate`). `plan --judge JUDGE` records the result with the plan; an unqualified judge's verdicts are advisory only. The harness's own metrics use no judge.
