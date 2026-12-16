---
name: shape
description: "Turn a vague idea into a checked specification with observable criteria. Use for what should we build, unclear requirements, or defining an idea."
---

# Decide what to build

Done when someone else could tell, by observation, whether it was built. Writes no product code. `scripts/haydn` is in this skill's directory. When the session start says this project changes the `shape` playbook, run `scripts/haydn playbook show shape` and follow what it prints instead of the steps below. Steps are guidance, never a checklist to copy or skips to explain. Note what you observe with `scripts/haydn log "text"`.

1. **Read first**: the repository, its documents, notes and tracker.
2. **State what you understand** in a few lines: who has the problem, what happens today (verified) and what you assume. Let the user correct it.
3. **Check the need.** A supported path, or something smaller, may already give the outcome. Show it.
4. **Decide the unknowns**: a question only the user can answer is a `scripts/haydn graph add --kind decision [--parent ID]` node, asked one at a time from `graph next` and answered with `graph decide`; what waits behind it is in fog, not planned. The rest, the one that changes the most first: take the reading the sources support, record it with `scripts/haydn log --kind decision "CHOICE" --because "REASON" --instead "ALTERNATIVE"`, and list it under `## Open questions` so the user can overturn it. Stop when the remaining unknowns would not change what gets built.
5. **Probe the edges** with concrete cases: empty, too much, no permission, partial failure, what must stay as it is. A disagreement about a case is a missing rule.
6. **Settle words.** When a term is ambiguous or used two ways, agree one meaning and keep it with `scripts/haydn glossary add TERM --definition D --avoid ALIAS`. Haydn warns when the run's text uses an avoided alias; it never writes the glossary into the repository.
7. **Write the specification** with these headings, the content in any language: `## Outcome`, `## Who and why`, `## Cases` (event, conditions, expected response), `## Edge cases`, `## Out of scope`, `## Terms`, `## Acceptance criteria`, `## Open questions` (each with its owner). Each criterion is `- ID: observable behavior. Proof: check VERIFIER` (or `check VERIFIER case NAME`, or `attest WHO`), adding `, existing` when it already holds.
8. **Check it**: `scripts/haydn ticket lint --spec FILE` until it reports no problem, then read it cold: `coldread prepare --spec FILE`, give only the packet to a fresh `haydn-investigator`, `coldread record FILE returned.json`, return each difference to the author until `coldread handoff --spec FILE` passes. Then follow `haydn:ticket`: every criterion of the specification ends up in a ticket with the same identifier.
