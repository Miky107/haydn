---
name: haydn
description: "Operates the haydn CLI: runs, checks, receipts, delivery. Use when the session start names a run or verifiers, to verify and record a receipt, or to deliver a change (continúa, retoma)."
---

# Operate Haydn

`scripts/haydn` holds delivery until evidence exists. Its JSON is concise; `--full` or `detail.artifact` has the rest. Keep going while the next action is yours; in `next_action`, `haydn` means this skill's `scripts/haydn`.

## Triggers

- Before any action: research → [research-first](references/principles.md#research-first).
- The session start, a run, "continue", a stale-runs line or a `state` item in `doctor` → `haydn:recall`. Never ask for a run ID.
- A task changes files and no run is open → `haydn:red-green`.
- A claim that a check, test, coverage or number passed → `haydn:measure`.
- `check` reports `no_runner` → `haydn:environment`.
- You think you are done → `haydn:evaluate`.
- A pull request, its CI or threads → `haydn:ship`.
- A reversible choice → [state-assumptions](references/principles.md#state-assumptions); never ask.
- Parallel slices → `haydn:parallel`. The user is away or the work runs long → `haydn:autonomy`.
- The user corrects you → `haydn:prevent`.
- An [operator command](references/cli.md#operator-commands): run it and it applies; Haydn asks the user nothing, and the report names any weakening.
- Delegate only for its own context, permissions or independence: a `haydn-*` role, which differs in permissions and in what it must not see.

## References

| The need | Reference |
| --- | --- |
| Resume a run, report status, wait | [working with a run](references/run.md), [run playbook](references/playbook.md) |
| Verify step by step, receipts, cases | [verification](references/verify.md) |
| Deliver a verified candidate | [delivery](references/deliver.md) |
| Flags of any command | [the command reference](references/cli.md) |
| Request shapes, budgets, scope, experiments | [coordinator requests](references/coordinator.md) |
| Independent review packet | [review assignment](references/review-assignment.md) |
| Notes about the code | [notes](references/notes.md) |
| Which role to delegate to | [roles](references/roles.md) |
| Receipts, project playbooks | [receipts](references/receipts.md), [playbooks](references/playbooks.md) |

## Report

Write for the user in plain words: what changed, what is verified, what is still pending, and what is only inferred. Leave out ids, commands, receipts, skill and principle names and Haydn's internal names unless the user asks; an agent taking over gets them in a handoff.
