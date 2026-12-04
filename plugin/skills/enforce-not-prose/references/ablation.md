# Prove a prune with an ablation

Run this only when the user asks. It spends model calls; Haydn runs nothing here by itself and ships no tasks.

Conditions, on the same tasks and model:

- **A, full text**: the agent text as it is: arm `none`.
- **B, pruned**: the prune applied: arm `text:pruned=DIR`.
- **C, pruned plus enforcement**: the prune and the checks that replace what it deleted: arm `text:enforced=DIR`.

A text arm's DIR holds one `TASK-ID.patch` per task (a unified diff of the agent text, and for C the checks); a task without one runs unchanged. The patch is applied before the run and is never scored as the agent's change.

Before any run:

1. Write the prune rule down: a claim or file is dropped when the pruned arm's pass rate is within the margin you set of A's. Fix the margin, the task list, the model, the repeats and the seed.
2. Preregister them: `evals/effect/cli.py plan ... --arm none --arm text:pruned=DIR --arm text:enforced=DIR2` writes the plan, bound to a hash (patches included), and runs nothing. Each text arm is contrasted with A. For Haydn's own skills, `--arm ablation:ID` takes an arm built by `evals/effect/cli.py ablate --skill NAME [--section HEADING]`.
3. Qualify the judge on seeded good and bad pairs (`evals/effect/cli.py qualify`). The judge sees each result alone: no branch names, SHAs or notes, and the arm order is shuffled.
4. Only then `evals/effect/cli.py run`, with a spending ceiling, and `report`.

Not run with a model: the arms are tested with the scripted runner only.
