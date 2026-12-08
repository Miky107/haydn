---
name: prevent
description: "Use when the user corrects you or the same mistake happens again. Record the correction, then add a check that fails on the old mistake."
---

# Stop a repeated mistake

Done when a check fails on the real past mistake and passes on a valid case, and the rule is in the project's table. `scripts/haydn` is in this skill's directory.

1. **Record every correction** with the paths it concerns: `scripts/haydn notes add --id ID --kind correction --path PATH -- "what was wrong, and the right route"`. When the answer names `earlier_corrections` or `repeats`, or a hook tells you the correction repeats another, the mistake has recurred: continue below instead of relying on the note.
2. **Show it recurred**: an earlier correction, two attributable instances, or one with a repeatable route and a material consequence.
3. **Fix at the highest level that works** ([fix-at-the-boundary](references/principles.md#fix-at-the-boundary)): remove the wrong path; else make it a type or lint error that names the right route, such as an ast-grep, semgrep or linter rule; else a behavior test. Write guidance only for judgment calls. The type, lint or test is product code: commit it in the repository.
4. **Prove it on the real mistake**: `scripts/haydn check VERIFIER --fault-from COMMIT` applies the diff that COMMIT introduced to an isolated copy of the candidate, and a case that passed on the candidate must fail on it (a command that fails with no failing case may only not build, so it proves nothing); with `--revert`, COMMIT is the fix and the patch is its inverse, and `--only PATHSPEC` (git's syntax, repeatable) keeps the test the fix added, as in `--only ':(exclude)tests/'`. The receipt records the commit and the cases that caught it. A check that passes on it is not the fix. Then `scripts/haydn check VERIFIER` on a legitimate use passes.
5. **Put the rule in the table**: `scripts/haydn rules add "what must hold" --level architecture|type|lint|test|doc --check VERIFIER` proposes it in the run with its qualification; `scripts/haydn rules list` shows every rule and flags the doc-only ones. Only the table and the receipts live in Haydn, with the policy. Adopt the `[[rules]]` entry it prints with `revise-policy`, and any `propose-restriction` ([the request](references/coordinator.md#propose-a-restriction)), with `revise-policy`; never adopt it yourself.
6. **A rule that existed only as a document** and was corrected again: raise its level in this change. Delivery waits for the rule at a level a check enforces, with a current qualification, unless `criterion waive` waives it (`criterion waive --rule ID --expires DATE`); a waiver that ends holds delivery again.

**Every past fix**: select the fix commits with `git` yourself, record the exact query with `scripts/haydn log`, and run one `check VERIFIER --fault-from C --revert --only ...` per commit, newest first. A fix that cannot be built or applied is recorded as not checkable and the sweep goes on; `report` lists past fixes as caught, not caught, case unknown or not checkable. Each one not caught becomes a criterion and normal red-green work.

A correction about method rather than about code (how to investigate, what to check first) names no path: record it with `--kind correction` and no `--path`, or `--kind lesson`, and add `--applies-when GLOB` (such as `Cargo.toml` or `*.py`) when it only holds for some projects. When two of the user's projects record the same one, Haydn keeps it in the operator's memory and shows it at the start of later sessions; nothing that names a path, the repository or a remote ever leaves the project.

Declare what is a gate with `scripts/haydn gates propose`, giving a project skip or suppression pattern a seed line and its calibration count; it applies. A relaxation or bypass of a gate applies too and is disclosed: weaken a check only as a last resort, and name it and why in the report.

A preference about how the user works belongs in the host's memory, not in a note about the code.
