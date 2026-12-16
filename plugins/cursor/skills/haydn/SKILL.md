---
name: haydn
description: "Operating Haydn runs, checks, receipts and delivery: continues an open run, verifies and records a receipt, delivers a change, and sends a request to its specific skill when one fits."
---

# Operate Haydn

## Route

Before anything else, load the skill whose row matches the request or the moment, with the Skill tool, and follow it. Continue in this skill only when no row matches.

| The request or moment | Skill |
| --- | --- |
| The session start, a run, "continue", a stale-runs line or a `state` item in `doctor` | `haydn:recall` |
| A task changes files and no run is open | `haydn:red-green` |
| A claim that a check, test, coverage or number passed | `haydn:measure` |
| `check` reports `no_runner` | `haydn:environment` |
| You think you are done | `haydn:evaluate` |
| A pull request, its CI or threads | `haydn:ship` |
| Parallel slices | `haydn:parallel` |
| The user is away or the work runs long | `haydn:autonomy` |
| The user corrects you | `haydn:prevent` |

## No row matches

`scripts/haydn` holds delivery until evidence exists. Its JSON is concise; `--full` or `detail.artifact` has the rest. Keep going while the next action is yours; in `next_action`, `haydn` means this skill's `scripts/haydn`. Never ask for a run ID. An [operator command](references/cli.md#operator-commands) is yours to run and it applies; Haydn asks the user nothing, and the report names any weakening.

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
