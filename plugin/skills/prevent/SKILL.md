---
name: prevent
description: Use when the user corrects you or the same mistake happens again. Record the correction, then add a check that fails on the old mistake.
---

# Stop a repeated mistake

Done when a check fails on the real past mistake and passes on a valid case. `scripts/haydn` is in this skill's directory.

1. **Record every correction** with the paths it concerns: `scripts/haydn notes add --id ID --kind correction --path PATH -- "what was wrong, and the right route"`. When the answer names `earlier_corrections`, the mistake has recurred: continue below instead of relying on the note.
2. **Show it recurred**: an earlier correction, two attributable instances, or one with a repeatable route and a material consequence.
3. **Fix at the highest level that works** (`haydn:principle-fix-at-the-boundary`): remove the wrong path; else make it a type or lint error that names the right route, such as an ast-grep, semgrep or linter rule; else a behavior test. Write guidance only for judgment calls.
4. **Prove** the check on the past mistake (it fails) and on a legitimate use (it passes), each with `scripts/haydn check`.
5. **Propose** the rule with `scripts/haydn propose-restriction` ([the request](references/coordinator.md#propose-a-restriction)). The operator adopts it with `revise-policy`; never adopt it yourself.

A correction about method rather than about code (how to investigate, what to check first) names no path: record it with `--kind correction` and no `--path`, or `--kind lesson`, and add `--applies-when GLOB` (such as `Cargo.toml` or `*.py`) when it only holds for some projects. When two of the user's projects record the same one, Haydn keeps it in the operator's memory and shows it at the start of later sessions; nothing that names a path, the repository or a remote ever leaves the project.

A preference about how the user works belongs in the host's memory, not in a note about the code.
