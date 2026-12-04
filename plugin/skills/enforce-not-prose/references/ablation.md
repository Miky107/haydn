# Prove a prune with an ablation

Run this only when the user asks. It spends model calls; Haydn runs nothing here by itself and ships no tasks.

Conditions, on the same tasks and model:

- **A, full text**: the agent text as it is.
- **B, domain only**: only the files for the area the tasks touch.
- **C, minimal root**: the root file with the judgment claims, nothing else.

Before any run:

1. Write the prune rule down: a claim or file is dropped when the pruned arm's pass rate is within the margin you set of A's. Fix the margin, the task list, the model, the repeats and the seed.
2. Preregister them: `evals/effect/cli.py plan ... --arm full --arm ablation:ID` writes the plan, bound to a hash, and runs nothing. For Haydn's own skills, `evals/effect/cli.py ablate --skill NAME [--section HEADING]` builds the arm with that skill or section removed.
3. Qualify the judge on seeded good and bad pairs (`evals/effect/cli.py qualify`). The judge sees each result alone: no branch names, SHAs or notes, and the arm order is shuffled.
4. Only then `evals/effect/cli.py run`, with a spending ceiling, and `report`.

A project's own agent text is not a plugin skill: its arms are worktree variants the task format must express. That mapping is not verified here.
