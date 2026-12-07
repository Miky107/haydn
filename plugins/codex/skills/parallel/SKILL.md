---
name: parallel
description: "Use when asked for parallel work, several tickets at once or unattended slices. Plan a run graph, pull ready nodes, land them one at a time."
---

# Build several slices

Done when every criterion is met on the integrated tree, or only the user can move it. When the user asks for parallel work, follow this even for small slices. `scripts/haydn` is in this skill's directory.

1. **Start** on an integration branch (`git switch -c task/NAME`), `scripts/haydn start --kind feature` (or the kind that is true), record every criterion (`haydn:red-green`) and the request: `scripts/haydn log --tag request "TEXT"`.
2. **Plan the graph**, one node per unit of work: `scripts/haydn graph add --kind implement --estimate N --writes PATH --reads PATH --criterion ID "title"`. Kinds: research, design, implement, check, review, interrogate, integrate, fix. A reader waits for earlier writers of its paths, inferred; `--after NODE` and `--slot criterion:ID:passing` add others. The estimate is your size guess.
3. **Check work and span**: `scripts/haydn graph plan`. When it recommends `sequential`, build in one worktree without orchestration.
4. **Pull**: `scripts/haydn graph next` lists the enabled nodes resources allow, critical path first, plus nodes the rules prescribed (a red criterion, a stale qualification, an intent finding). For each: `git branch slice/NODE`, `git worktree add ../NODE slice/NODE`, `scripts/haydn graph fire NODE --agent ID`, then one `haydn-implementer` given `scripts/haydn graph packet NODE`. The packet holds only the request, the node's input slots and its paths. Fire grants a lease; the session that fired it renews it by working (`graph heartbeat NODE --agent ID` when idle). `graph done`, `fail` and `retire` need `--agent ID`, the owner's.
5. **Mark done only through `scripts/haydn graph done NODE --agent ID [--commit COMMIT]`**. It refuses and names the missing receipts; a worker's "done" is a claim (`haydn:evaluate`). On failure, `graph fail NODE "reason"`, then replan: `graph add --replaces NODE` or `graph retire`. A replacement owes its predecessor's receipts; never lower them.
6. **Land** done nodes with one `haydn-integrator`, which integrates them one at a time, verifies the integrated tree and fires the integrate node. On `target_moved` it rebases and checks again.
7. **Reclaim**: `graph next` lists orphaned nodes. `graph reclaim NODE` returns one past its grace (`--dry-run` first); start the next owner from the old worktree it names, which is never deleted.
8. **Repeat** from `graph next` until nothing is enabled or dormant. Remove only worktrees you created, once their work is integrated or retired.

Unattended, follow `haydn:autonomy`: keep going while the next action is yours. Long plans print a framing (done, scope, rigor, order) in `report` and once in the chat: read it and keep working; it never waits for an answer. A new context resumes with `continue`, from the store. Never relax a criterion to finish; stop only at the user's step (marking ready, merging) and say which ([parallel assignments](references/coordinator.md#parallel-assignments)).
