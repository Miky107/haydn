---
name: parallel
description: Use when asked for parallel work, several tickets at once or unattended slices. Disjoint write paths, one worktree each, integrated one at a time.
---

# Build several slices

Done when every criterion is met on the integrated tree, or only the user can move it. When the user asks for parallel work, follow this even for small slices. `scripts/haydn` is in this skill's directory.

1. **Slice** so each part can be shown alone and writes its own paths; record what each needs first. A contract two slices share is fixed before either starts. One slice needs no orchestration.
2. **Start the run** on an integration branch (`git switch -c task/NAME`), `scripts/haydn start --kind feature` (or the kind that is true), and record every criterion (`haydn:red-green`).
3. **Admit** each ready slice: `git branch slice/PART`, then `scripts/haydn assignment add --into task/NAME --branch slice/PART --writes PATH [--after ASSIGNMENT_ID]`. A refusal names the overlap or the pending prerequisite: change the slices or wait.
4. **Isolate**: `git worktree add ../PART slice/PART`, one `haydn-implementer` per worktree, with the criteria, the write paths and the worktree. It edits only those paths, runs `scripts/haydn check VERIFIER` there and commits on its branch.
5. **Judge** each return against its criteria before trusting it (`haydn:evaluate`).
6. **Integrate** one at a time: `git switch --detach` in the run's checkout (Haydn commands there still find the run), then `scripts/haydn integrate --run RUN_UUID --assignment ASSIGNMENT_ID --commit COMMIT --request-id NEW_UUID`. On `target_moved`, rebase the slice on the target, check it again in its worktree and integrate the new commit; on `criteria_unmet`, verify that tree.
7. **Verify the whole**: `git switch` back to the integration branch and `check` the integrated tree. Passing slices do not show that they work together.
8. **Retire** what will not integrate: `scripts/haydn assignment retire --assignment ASSIGNMENT_ID "reason"`. Remove only worktrees you created, once their work is integrated or retired.

Unattended, keep going while the next action is yours. Never relax a criterion to finish; stop at an operator action and say which ([parallel assignments](references/coordinator.md#parallel-assignments)).
