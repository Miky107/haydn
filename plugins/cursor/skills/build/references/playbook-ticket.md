# Playbook: design and write technical tickets

Done when another agent could implement each ticket without this conversation.

## Understand

1. **Five answers before anything else**: who is affected, what happens now (verified), what should happen, why now, and how anyone will see it is done.
2. **Scope**: what is out, which systems and contracts it touches, ordering constraints, the smallest version that delivers value, and failure and recovery.
3. **Read the code** before asking technical questions, and cite it. Search the tracker for an existing ticket first.
4. Ask one question at a time, only when the repository and the ticket cannot answer, with a recommendation.

## Design

5. Compare at least two shapes when a contract, ownership or boundary moves. Judge them on the same scenarios: event, conditions, expected response, observable check. Cover compatibility, migration and rollback where a scenario depends on them.
6. For a costly or irreversible choice, get an independent proposal from a [designer](roles.md) and the user's approval before editing.
7. When only an experiment can settle it, run a [bounded experiment](coordinator.md#design-experiments).
8. Record the decision, rejected alternatives and open assumptions. Propose an ADR when the choice persists.

## Slice

9. Cut vertical slices: each is demonstrable on its own, fits one session, and states what blocks it. Put preparatory refactors first. A wide mechanical change is expand, migrate, remove.
10. Write each ticket with these section headings as they are, in any language for the content:

```markdown
## Outcome
Who sees what change.
## Current behavior
Verified, with file and line on tree TREE.
## Scope
Paths that may change. Out of scope: ...
## Acceptance criteria
- A1: observable behavior. Proof: check VERIFIER (or check VERIFIER case NAME, or attest WHO)
- A2: behavior that must stay unchanged. Proof: check VERIFIER, existing
## Blocked by
Tickets or contracts that must exist first.
## Decisions and risks
Chosen design, rejected options, rollback.
```

    When the ticket is picked up, `scripts/haydn criterion import TICKET.md` records each acceptance line as a run criterion with the same identifier and proof.

11. Check each criterion can fail: say what observation would show it unmet. A criterion no check or person can settle is rewritten. Then `scripts/haydn ticket lint --ref TREE FILE` until it reports no problem: every section, a proof for each criterion, every cited `path:line` on the tree.
12. **Publish** through a [draft](cli.md#run-state) the operator approves. When tickets are implemented in parallel, declare each one's written paths as an [assignment](coordinator.md#parallel-assignments).

## Pin before you design

Run these commands first, once for each repository the change touches. A new repository with no commit has no tree to pin: say so, take the rules from the repositories it must fit with, and run `discover` on it after its first commit.

1. Pin the baseline: `scripts/haydn review --repo . --base BASE_REF --candidate BASE_REF` returns its tree ID. Use that tree ID from here on.
2. Run `scripts/haydn discover --repo . --policy-ref BASE_TREE --scope PATH` for each area the change touches. Add `--intent TERM` (for example `test`, `lint`, `build`) to narrow the search.
3. Read each cited rule and instruction with `scripts/haydn read-source --repo . --tree BASE_TREE --path PATH`. Quote the rule you rely on. A rule you did not read does not constrain the design, and a rule you only remember is not evidence.
