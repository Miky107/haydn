---
name: ticket
description: "Design a change and write or split technical tickets another agent could carry out alone. Use to plan, specify, estimate scope or write tickets."
---

# Design and write technical tickets

Done when another agent could implement each ticket without this conversation. `scripts/haydn` is in this skill's directory. When the session start says this project changes the `ticket` playbook, run `scripts/haydn playbook show ticket` and follow what it prints instead of the steps below. Steps are guidance, never a checklist to copy or skips to explain. Note what you observe with `scripts/haydn log "text"`.

1. **Five answers first**: who is affected, what happens now (verified), what should happen, why now, and how anyone will see it is done.
2. **Scope**: what is out, which systems and contracts it touches (`haydn:impact`), ordering constraints, the smallest version that delivers value, failure and recovery.
3. **Read first**: the rules (`scripts/haydn discover --repo . --policy-ref HEAD --scope PATH`, then read each cited rule), the code, and the tracker for an existing ticket. Decide what they leave open: a choice you can make, `scripts/haydn log --kind decision`; a question that must be asked, a `graph add --kind decision` node, asked one at a time from `graph next`. Work behind an unanswered one is in fog: not planned, not sized.
4. **Design** when a contract, owner or boundary moves (`haydn:design`). Record the decision, the rejected alternatives and the open assumptions. A boundary that moves: name the seams before the tests (`scripts/haydn design record --moves-boundary --seams WHERE`), show them to the user, then check the proposed edges (`design check --proposed FILE`).
5. **Slice vertically**: each slice is demonstrable alone, fits one session and states what blocks it. Preparatory refactors first; a change to an interface others use is `expand`, one `migrate` per consumer, then `contract` (`graph add --kind ...  --migration ID`).
6. **Write each ticket** with these headings as they are, the content in any language:

```markdown
## Outcome
## Current behavior
Verified, with path:line on commit COMMIT.
## Scope
Paths that may change. Out of scope: ...
## Acceptance criteria
- A1: observable behavior. Proof: check VERIFIER (or check VERIFIER case NAME, or attest WHO)
- A2: behavior that must stay unchanged. Proof: check VERIFIER, existing
## Blocked by
## Decisions and risks
```

7. **Check each criterion can fail**: say which observation would show it unmet; rewrite one that no check or person can settle. Then `scripts/haydn ticket lint --ref HEAD FILE` until it reports no problem.
8. **Cold read** a ticket of feature work before handoff: `scripts/haydn coldread prepare FILE`, give the packet, and only that, to a fresh `haydn-investigator` that names its hash, `coldread record FILE returned.json`, and send every difference back to the author. `coldread handoff FILE` must pass. `criterion import` and `coldread prepare` record the document, and delivery waits for its cold read.
9. **Publish** only through a draft (`external draft`, as the `haydn:haydn` skill describes). For parallel implementation, declare each ticket's written paths (`haydn:parallel`).

When a ticket is picked up, `scripts/haydn criterion import TICKET.md` records each acceptance line as a run criterion with the same identifier and proof. [Design cases](references/cases-design.md) cover common situations.
