# Project playbooks

A **project playbook** changes a bundled playbook (`bugfix`, `feature`, `refactor`, `performance`, `investigate`, `research`, `shape`, `ticket`, `review-change`, `security`) for one operator, project or repository. It is one Markdown file in pstack's format, so one file works in both tools.

```markdown
---
extends: bugfix
when: a defect in the billing service
---

- **After** "State the failure" Paste the failing request and its response.
- **Before** "Name the first wrong place" Print the owner of the failing module.
- **In** "Fix at the owner" Prefer the smallest module that owns the rule.
- **Replace** "Look for siblings" Look for siblings in the changelog too.
```

`extends` names the bundled stems, comma-separated, or nothing for a standalone playbook. `when` is one sentence naming the requests it serves. Each change is a list item that starts with `**After**`, `**Before**`, `**Replace**` or `**In**` and a straight-quoted run of the bundled step's own words, then its text. A `Replace` with no text removes the step. `In` adds a note to the step.

## Where they live, in the order they apply

Each source applies on top of the previous one.

1. The operator's own, in Haydn's home, for every project.
2. The project's, in Haydn's home, keyed by the project.
3. The repository's `.agents/playbooks/`, read from the pinned policy tree. It is the team's, shared across tools. Haydn never creates, edits or suggests writing it.

## Commands

| Question | Command |
| --- | --- |
| Which playbooks exist, from where, extending what, serving what, at which digest? | `playbook list [--kind KIND] --repo . --policy-ref REF` |
| What does a bundled playbook say with every change applied? | `playbook show STEM [--kind KIND]`: copy its `text`; each change names its source file and line |
| Does every change still anchor? | `playbook check [--kind KIND]`: exit 1 when a change is unanchored, refused, or an `extends` names a stem this version lacks |
| Record that this run applies a playbook | `playbook use FILE [--run RUN_UUID]` |
| Add a change to the project's playbook | `playbook propose STEM --change after\|before\|replace\|in --anchor TEXT --text TEXT [--file NAME --when SENTENCE]` |

`playbook show` is deterministic: never patch a bundled playbook by hand. A change whose anchor matches no step, matches more than one, or names a missing stem is reported as unanchored with its file and line, and is not applied. Quote more of the step to make an anchor unique. After a Haydn release rewrites a step, `check` shows each anchor that no longer matches.

## Selection and records

`start --kind KIND` selects every playbook whose `extends` names that kind's playbook (`bugfix`, `feature`, `refactor`; `perf` is `performance`; `oneliner` has none) and records it in the run; its output carries that kind's playbook as `playbook` (`stem` and `text`, the same text `playbook show` prints with the extensions). A standalone playbook is yours to choose from its `when` in `playbook list`; record the choice with `playbook use FILE`. `report` and a review packet list each playbook the run applied with its source and digest.

## Gates stay

A change may add steps. A `Replace`, or a removal, of a step a delivery gate of the run's kind rests on (`Reproduce it`, `Add the regression test` and `Verify` of `bugfix`; `Fix the criteria`, `Open the run and record every criterion` and `Red, then green` of `feature`; `Pin behavior` and `Verify and evaluate` of `refactor`; `Let Haydn measure` of `performance`) is refused. The refusal prints a `change_digest`. Adopt it by listing the digest under `[playbooks] adopted = [...]` in the `policy.toml` of the project's home (`haydn home`) and moving the run to that policy with `revise-policy --adopt-home`; it applies.

## Proposing from a recurring correction

When a correction recurs on a step of a playbook (`haydn:prevent`), `playbook propose` writes the change into the project's playbook in Haydn's home, checked against the bundled steps, and prints the file. The operator reviews that file as a proposal. It never writes the repository.
