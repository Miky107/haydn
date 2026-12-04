---
name: enforce-not-prose
description: Use when editing AGENTS.md, rules, skills or spec docs, or when prose states a rule a check could enforce.
---

# Enforce, don't narrate

Done when every claim in the agent text in scope is classified, and what a check can hold is held by one. The scope is this run's work, never the whole repository. `scripts/haydn` is in this skill's directory.

1. **Declare the text.** `scripts/haydn text propose` shows what is declared. If nothing is, look for AGENTS.md, CLAUDE.md, rule directories, skills and spec or architecture docs, then `text propose --glob G...` asks the user to confirm them in the chat. Haydn declares none itself.
2. **Take the scope.** `scripts/haydn text inventory` lists only the agent-text files the run touched, that name a path it touched, or that a session opened, with their size and how often each was opened. When it says reads are not reported by this host, say so in the report. Read each file in it; do not go beyond it.
3. **Classify each claim** of a file you edit or rely on, as the baseline has it: `scripts/haydn text classify FILE:LINE --class C --reason TEXT`.
   - `restates`: the code, a type or a test already says it. Delete it.
   - `enforceable`: a check could hold it. Build the check (`haydn:prevent`; an instrument is a `haydn:lever`), qualify it with `check ID --fault PATCH`, classify with `--check ID`, then delete the line.
   - `judgment`: taste, a tradeoff, what to ask. Keep it, shorter.
4. **Deliver.** A deleted enforceable line holds delivery until its cited check is qualified. Restating lines go without a citation; unclassified deletions are reported, not held. `scripts/haydn report` ends with "Enforced, not narrated": what was converted, deleted as restating, kept as judgment, and in-scope files never opened.

Proving that a prune earned its place is optional and costs money: [ablation](references/ablation.md).
