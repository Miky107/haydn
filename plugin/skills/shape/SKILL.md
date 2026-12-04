---
name: shape
description: Turn a vague idea into a checked specification with observable criteria. Use for what should we build, unclear requirements, or defining an idea.
---

# Decide what to build

Done when someone else could tell, by observation, whether it was built. Writes no product code. `scripts/haydn` is in this skill's directory. Steps are guidance, never a checklist to copy or skips to explain. Note what you observe with `scripts/haydn log "text"`.

1. **Read first**: the repository, its documents, notes and tracker.
2. **State what you understand** in a few lines: who has the problem, what happens today (verified) and what you assume. Let the user correct it.
3. **Check the need.** A supported path, or something smaller, may already give the outcome. Show it.
4. **Decide the unknowns**, the one that changes the most first: take the reading the sources support, record it with `scripts/haydn log --kind decision "CHOICE" --because "REASON" --instead "ALTERNATIVE"`, and list it under `## Open questions` so the user can overturn it. Stop when the remaining unknowns would not change what gets built.
5. **Probe the edges** with concrete cases: empty, too much, no permission, partial failure, what must stay as it is. A disagreement about a case is a missing rule.
6. **Settle words.** When a term is ambiguous or used two ways, agree one meaning and add it to the repository's glossary (the existing one, else `docs/GLOSSARY.md`) with the code names it maps to. Propose the edit; do not rewrite their documents.
7. **Write the specification** with these headings, the content in any language: `## Outcome`, `## Who and why`, `## Cases` (event, conditions, expected response), `## Edge cases`, `## Out of scope`, `## Terms`, `## Acceptance criteria`, `## Open questions` (each with its owner). Each criterion is `- ID: observable behavior. Proof: check VERIFIER` (or `check VERIFIER case NAME`, or `attest WHO`), adding `, existing` when it already holds.
8. **Check it**: `scripts/haydn ticket lint --spec FILE` until it reports no problem. Then follow `haydn:ticket`: every criterion of the specification ends up in a ticket with the same identifier.
