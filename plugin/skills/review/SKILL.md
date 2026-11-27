---
name: review
description: Reviews a candidate Git tree against an approved baseline and the repository's rules, with findings validated against exact source locations. Use when the user asks for a code review, a correctness or security review, or an independent review for a Haydn run.
---

# Review a candidate

A review finding is useful when it names an exact location, the condition that triggers the problem, and its consequence. Haydn pins the trees, supplies structural facts, and validates that every cited location exists.

Follow the [review playbook](references/playbook-review.md): intent, facts, gate integrity, risk, design, proof.

## 1. Pin the trees

Resolve the candidate and the approved baseline. Ask when the refs are ambiguous. Run `scripts/haydn review --repo . --base BASE --candidate CANDIDATE` and use the returned tree IDs for every later command.

## 2. Establish the rules

Run `scripts/haydn discover --repo . --policy-ref BASE_TREE` with `--scope PATH` for the changed areas. Read each applicable rule with `read-source --tree BASE_TREE --path PATH`. Rules come from the baseline; a rule changed by the candidate is a proposal to review, not a rule to apply.

## 3. Collect facts about the change

- `structural --base BASE_TREE --candidate CANDIDATE_TREE [--run RUN_UUID]`: changed functions and calls. With a run, `repository_syntax` adds the units an approved repository syntax provider reported, and `reconciliation` shows where it and the bundled extraction agree or conflict. A conflict or an `outside_coverage` silence is a coverage gap, not evidence that a unit is absent.
- `complexity --base BASE_TREE --candidate CANDIDATE_TREE [--run RUN_UUID]`: per-function complexity. Apply thresholds only to the method and scope the repository approved, and cite the method and coverage.
- `dependencies --base BASE_TREE --candidate CANDIDATE_TREE --run RUN_UUID`: dependency rules, witnesses, and affected consumers. Use `case_selection` to find existing cases. Resolve the run's scope before requesting a case marked `outside_scope`. A witness crosses configurations only through reported transitions into a rule's `transition_configurations`; read its `crossings`, and keep `transition_scope_missing` unresolved.
- `packages --base BASE_TREE --candidate CANDIDATE_TREE`: packages added, removed, upgraded, downgraded, or re-sourced in changed lockfiles, and lockfiles that changed without their manifest. Lock entries show what resolution selected, not what is installed or used at runtime; cite the reported coverage gaps when a finding depends on either.
- `generated --base BASE_TREE --candidate CANDIDATE_TREE [--run RUN_UUID]`: changed files that the policy's `[[generated]]` declarations own or read. `hand_edited_output` means an owned output changed without its sources: ask for the change in the sources or generator instead. `regeneration_required` means the outputs must be regenerated; only the `generated.ID` verifier's receipt on the exact candidate shows they were, never the diff alone. When a declaration has `regions` markers, `maintained_region` is an edit outside the generated regions and needs no regeneration; `region: unresolved` means the markers did not pair up, so treat it as a hand edit.
- `definitions`: for C or C++ symbols, the operator runs the lookup with an approved clangd image.
- `surface --base BASE_TREE --candidate CANDIDATE_TREE`: exported declarations added, removed, re-signed or (un)exported. Visibility is declared, not resolved; files whose coverage is not `parsed` or `absent` have no surface facts.
- `similar --base BASE_TREE --candidate CANDIDATE_TREE`: existing functions whose normalized shape scores at or above the threshold against each new or changed function. A match is a lead to an owner, not ownership: read its contract, callers and tests before suggesting reuse, and keep a shared-ownership claim unsupported when the requirements are independent. No match holds only for the reported `scope`; a different structure, `omitted_files` or `incomplete` files can hide the owner, so search further before claiming none exists. A match with `baseline: unchanged` existed before the change. When the baseline policy declares `[[owners]]`, `registry` resolves each owner on the candidate and a subject's `owners` names the contracts governing its path, even when the capped search missed the owner; a `stale_path`, `stale_symbol` or `uncovered` owner, or an `unavailable` registry, is a gap to report, not a resolved owner. `surface` marks a changed declaration's `owners` the same way.

Then read the changed contracts, nearby implementations, and affected callers.

## 4. Write the findings

1. Get the shape with `scripts/haydn review-schema`.
2. Put each finding and each coverage gap in that shape. Cite exact source ranges on the pinned trees.
3. Validate: send the document on standard input to `scripts/haydn validate-review --repo . --base BASE_TREE --candidate CANDIDATE_TREE`.
4. For each validation error, read the cited source again and fix the location. If you cannot support a finding, move it to coverage gaps. Do not drop it silently.

## 5. Independent review for a run

When the run's policy requires an independent review, follow [the packet contract](references/review-assignment.md):

1. The operator releases the packet with `evaluate prepare`.
2. Start a fresh, read-only `haydn-reviewer` subagent with only the `assignment`. Do not share your own findings or the implementer's report. A host without subagents gives it the role in [reviewer.md](references/reviewer.md).
3. Record the return with `evaluate record`. Only the operator can attest independence.

Do this before you share your own review, so the reviewer stays unanchored.

## 6. Settle the findings

Each finding of an observed review holds delivery as `finding:FINDING_ID`. When `status` names them, or after you fix the code, run `scripts/haydn findings --run RUN_UUID` for each finding's criterion and state. Record a fix as `corrected` on the later candidate, checked by a successful attempt or a clean review of it; record a finding you cannot settle as `unresolved` with the reason. Both are `dispose_finding` requests ([settle scope and review findings](references/coordinator.md#settle-scope-and-review-findings)). Refuting or deferring a finding is the operator's `dispose-finding` command: show it and wait. A later candidate that changes the finding's path again makes its disposition stale.

## 7. Report

List findings by severity with the affected contract or consumer, then coverage gaps. Haydn checked the shape and the locations; your report must still support each interpretation with the code and the applicable rule.
