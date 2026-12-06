---
name: autonomy
description: "Use when the user is away, asks you to keep going, or the work will run long. Work until done; stop only at the user's action."
---

# Work unattended

Done when every criterion is met, or the next action is only the user's and you have said which. `scripts/haydn` is in this skill's directory.

1. **Mark it.** When the user says they are away or to keep going, record their words: `scripts/haydn log --kind ruling --quote-last-user-turn --tag unattended`. Haydn copies the turn; you supply no text. `--tag attended`, or a request to pause, ends it.
2. **Drive to the criteria.** You own the exit condition. Each round: the smallest change, `scripts/haydn check`, keep it or discard it.
3. **Do not stop early.** A Stop with an unmet criterion and no pending user action is held once per turn, and the hold names your next action (`scripts/haydn continue`, or `scripts/haydn graph next` on the integration branch). Take it. A Stop passes, with a message naming it, when the next step is the user's: an approval, a draft reply to post, a merge, a conflict to rebase, an operator hold or a waiver.
4. **On a plateau, attack the premise.** After `plateau_rounds` flat rounds (`[hooks]`, default 3) Haydn says so. List what the attempts assumed, test that assumption and try another hypothesis. Never relax a criterion, skip a check or widen a tolerance to finish. A recorded target (`haydn:red-green`) is pursued, never a reason to stop.
5. **Keep side fixes separate.** An edit outside the run's scope is allowed, but delivery refuses `side_fix:PATH` until each path has one of: its own assignment or run on its own branch, a recorded scope revision with a reason, or a revert.
6. **Pause only when asked.** Make the `wip:` commit with git, then `scripts/haydn savepoint [--keep FILE]... [--quote-last-user-turn]`. It refuses a dirty tree, keeps each file by digest and reads the resume point back. It never pushes and never opens a pull request. In unattended mode it needs the user's quoted words from a later turn. It is not the operator's `pause` or `checkpoint`.
7. **Wake without polling.** Haydn never polls. Use the host's loop or scheduled wakeup: `scripts/haydn change watch --change N` for CI, `scripts/haydn graph next` for graph nodes, otherwise a heartbeat of 20 minutes or more.

When you stop at the user's action, say which and give the link or command.
