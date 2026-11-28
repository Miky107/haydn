---
name: plan
description: Understands code and decides what to build - investigates how and why something works, designs changes, and writes or splits technical tickets with observable acceptance criteria. Use when asked how or why something works, how we should design or add support for something, to plan, specify, estimate scope, write or review a ticket or issue to choose a library, approach or technique, or which of two sources is right (documentation, mocks), or to settle a vague idea about what to build (investiga, diseña, planifica, define una idea, qué librería, compara opciones, documentación, ticket, historia), or before a change whose approach is open. Changes no product code; use build for that.
---

# Understand and plan

Produce an answer, a design or tickets that rest on what the repository and its documents actually say.

These steps are yours to follow with or without the tool. Where a step names a `scripts/haydn` command and it cannot run (not a Git repository, no commit, no executable), do the step with your own tools and mark that evidence as unrecorded.

`scripts/haydn` is in this skill's own directory. Before choosing, run `scripts/haydn extension list --repo . --policy-ref HEAD`; a team playbook that covers the request comes first, read with `extension show`.

| The request | Playbook |
| --- | --- |
| How or why something works | [investigation](#playbook-answer-how-or-why) |
| Which library, approach or technique; sources that disagree; does it already exist | [research](#playbook-research-before-choosing) |
| A vague idea, "what should we build", requirements to settle | [shape](#playbook-decide-what-to-build) |
| Design, plan, specify, split or write tickets | [design and tickets](#playbook-design-and-write-technical-tickets) |

Follow the matching playbook before you act: it is a section of this skill (also a file under `references/`). Copy its steps into your task list, and mark each with its evidence or why it does not apply. [Design cases](#design-cases) say what to do in common situations and which command gives each fact. [Principles](#engineering-principles) apply to all of them; [roles](references/roles.md) say when to delegate.

Comment on or update a ticket only through a draft the operator approves, as the haydn skill describes.

## Playbook: answer how or why

Done when the answer cites the tree it examined and marks what is inference.

1. **Pin** every repository the question touches with `review`; report any you cannot pin. Read its [notes](references/notes.md) about the area.
2. **Trace the real path** from the entry point through conditions to effects, reading with `read-source`. Follow configuration that selects behavior.
3. **For why**, start with `scripts/haydn trace --repo . --path PATH` (add `--lines FIRST,LAST`): the commits that changed it with the change requests they name, notes and citing documents. Read those commits, decisions and discussions (`change status --change N` for a pull request's threads). Quote what authors wrote; mark your reading of it as inference.
4. **Settle disputes with a run** when static reading leaves two explanations and a check is authorized; otherwise name the check.
5. **Answer first**, then the path with file and line, then gaps. Change nothing.

### Start with these commands

Run them before you read source files or delegate. Without them nothing ties your answer to a version of the code.

For **each** repository the question touches, from its directory:

1. `scripts/haydn review --repo . --base HEAD --candidate HEAD` returns its tree ID.
2. `scripts/haydn discover --repo . --policy-ref TREE_ID` returns its rules and verifiers.

When you delegate, give each helper the repository path, the tree ID, and `read-source` and `structural` as the commands to use. If a command refuses (no commit yet, not a Git repository), report the refusal, continue by reading files, and mark those findings as unpinned.

### Fact commands

| Question | Command |
| --- | --- |
| What changed between a good and a bad tree? | `review` (files) and `structural` (functions and calls) |
| Did complexity move where the failure is? | `complexity --base TREE --candidate TREE` |
| Which dependency rules or consumers are affected? | `dependencies --base TREE --candidate TREE --run RUN_UUID` |
| Did a locked package version or source change? | `packages --base TREE --candidate TREE` |
| Which command does the repository use to test this? | `discover --policy-ref TREE --scope PATH --intent test` |
| What does the file say on that tree? | `read-source --tree TREE --path PATH` |

All commands take `--repo .`. See [the command reference](references/cli.md) for flags.

`structural` covers Go, Java, JavaScript, Python, Rust, and TypeScript. For other languages it reports a coverage gap; read the source instead and say that the structural fact is missing.

## Playbook: research before choosing

Done when the choice rests on cited sources, and what is still assumed has the check that would settle it.

1. **Check whether anything needs building.** The outcome may already exist: find the supported entry point, run it, and compare it with the request. If it meets the request, report it with the tree and stop; carry into design only what it cannot meet.
2. **Local first**: the code and its tests, `scripts/haydn trace --path PATH` for how it got here, `scripts/haydn runs search WORDS` for earlier runs that tried something similar and what failed, the [notes](references/notes.md), the repository's decisions. Pin the tree with `review` and cite `path:line`.
3. **Primary sources** for anything outside the repository: the documentation for the version in use (read it from the lockfile with `packages`), the specification, the source code of the dependency. A blog post or an answer is a lead, not a source.
4. **Name the claim each source makes and its scope**: version, configuration, conditions. A mock shows how the caller handles a simulated answer; the provider's documentation shows what it promises; only a run of the real thing shows what it does.
5. **When sources disagree**, find the case that tells them apart and run it with `check`, or keep the claim unresolved and say which observation would settle it. Never pick the convenient one.
6. **When only an experiment can decide**, run a [bounded experiment](references/coordinator.md#design-experiments): the decision, the alternatives under the same conditions, a control, and a limit on effort.
7. **Report** what each source established, the decision it supports, and the assumptions still open. Record a durable finding with `notes add --kind decision`.

## Playbook: decide what to build

Done when someone else could tell, by observation, whether it was built. Writes no product code.

1. **Read before asking**: the repository, its documents, notes and tracker. Do not ask what they answer.
2. **State what you understand** in a few lines: who has the problem, what happens today (verified) and what you assume. Let the user correct it.
3. **Check the need.** A supported path may already give the outcome, or something smaller may. Show it.
4. **Ask one question at a time**, the one whose answer changes the most, with your recommendation and what it implies. Stop when the remaining unknowns would not change what gets built.
5. **Probe the edges** with concrete cases: empty, too much, no permission, partial failure, what must stay as it is. A disagreement about a case is a missing rule.
6. **Settle words.** When a term is ambiguous or used two ways, agree one meaning and add it to the repository's glossary (the existing one, else `docs/GLOSSARY.md`), with the code names it maps to. Propose the edit; do not rewrite their documents.
7. **Write the specification** with these headings, the content in any language: `## Outcome`, `## Who and why`, `## Cases` (event, conditions, expected response), `## Edge cases`, `## Out of scope`, `## Terms`, `## Acceptance criteria`, `## Open questions` (each with its owner). Each criterion is `- ID: observable behavior. Proof: check VERIFIER` (or `check VERIFIER case NAME`, or `attest WHO`), adding `, existing` when it already holds.
8. **Check it**: `scripts/haydn ticket lint --spec FILE` until it reports no problem. Then follow design and tickets: every criterion of the specification ends up in a ticket with the same identifier.

## Playbook: design and write technical tickets

Done when another agent could implement each ticket without this conversation.

### Understand

1. **Five answers before anything else**: who is affected, what happens now (verified), what should happen, why now, and how anyone will see it is done.
2. **Scope**: what is out, which systems and contracts it touches, ordering constraints, the smallest version that delivers value, and failure and recovery.
3. **Read the code** before asking technical questions, and cite it. Search the tracker for an existing ticket first.
4. Ask one question at a time, only when the repository and the ticket cannot answer, with a recommendation.

### Design

5. Compare at least two shapes when a contract, ownership or boundary moves. Judge them on the same scenarios: event, conditions, expected response, observable check. Cover compatibility, migration and rollback where a scenario depends on them.
6. For a costly or irreversible choice, get an independent proposal from a [designer](references/roles.md) and the user's approval before editing.
7. When only an experiment can settle it, run a [bounded experiment](references/coordinator.md#design-experiments).
8. Record the decision, rejected alternatives and open assumptions. Propose an ADR when the choice persists.

### Slice

9. Cut vertical slices: each is demonstrable on its own, fits one session, and states what blocks it. Put preparatory refactors first. A wide mechanical change is expand, migrate, remove.
10. Write each ticket with these section headings as they are, in any language for the content:

```markdown
### Outcome
Who sees what change.
### Current behavior
Verified, with file and line on tree TREE.
### Scope
Paths that may change. Out of scope: ...
### Acceptance criteria
- A1: observable behavior. Proof: check VERIFIER (or check VERIFIER case NAME, or attest WHO)
- A2: behavior that must stay unchanged. Proof: check VERIFIER, existing
### Blocked by
Tickets or contracts that must exist first.
### Decisions and risks
Chosen design, rejected options, rollback.
```

    When the ticket is picked up, `scripts/haydn criterion import TICKET.md` records each acceptance line as a run criterion with the same identifier and proof.

11. Check each criterion can fail: say what observation would show it unmet. A criterion no check or person can settle is rewritten. Then `scripts/haydn ticket lint --ref TREE FILE` until it reports no problem: every section, a proof for each criterion, every cited `path:line` on the tree.
12. **Publish** through a [draft](references/cli.md#run-state) the operator approves. When tickets are implemented in parallel, declare each one's written paths as an [assignment](references/coordinator.md#parallel-assignments).

### Pin before you design

Run these commands first, once for each repository the change touches. A new repository with no commit has no tree to pin: say so, take the rules from the repositories it must fit with, and run `discover` on it after its first commit.

1. Pin the baseline: `scripts/haydn review --repo . --base BASE_REF --candidate BASE_REF` returns its tree ID. Use that tree ID from here on.
2. Run `scripts/haydn discover --repo . --policy-ref BASE_TREE --scope PATH` for each area the change touches. Add `--intent TERM` (for example `test`, `lint`, `build`) to narrow the search.
3. Read each cited rule and instruction with `scripts/haydn read-source --repo . --tree BASE_TREE --path PATH`. Quote the rule you rely on. A rule you did not read does not constrain the design, and a rule you only remember is not evidence.

## Design cases

Each case: when it applies, what to do, and the command that gives the fact. Use the command's answer, not a recollection.

- **A contract, owner or module boundary moves.** Compare two designs on the same scenarios (event, conditions, expected response, observable check), including compatibility, migration and rollback. Keep the scenarios to verify after implementation. A choice that is hard to reverse gets an independent [designer](references/roles.md) and the user's approval.
- **Where new code goes.** Find the current owner of the rule first: `similar` for code of the same shape, `structural` and `dependencies` for callers and boundaries. Extend the owner when it fits; a new file needs a responsibility of its own and a consumer; a new module names what it hides and the dependencies it adds.
- **Several plausible shapes and no evidence yet to choose.** Build two or three small versions, each as an [assignment](references/coordinator.md#parallel-assignments) in its own worktree, against the same criteria and checks. Compare their results and their size, keep one, and take only what the others proved. Retire the rest.
- **A new abstraction or pattern.** Name the variation it must support and compare it with the direct solution on the same cases. No such variation, no abstraction.
- **Callers must tell values or states apart.** Name one wrong call that matters, check whether existing types or validation already stop it, and compare the smallest representation that does.
- **Moving a decision into a pure function.** Check that reads still happen when they must, that effects stay with their owner, and what happens after a failure halfway.
- **Two words for one thing, or one word for two.** Settle the meaning in the glossary, with the code names it maps to.
- **How much care a change needs.** Size it by the contracts and consumers it touches (`surface`, `dependencies`, `mentions`), not by its line count. A one-line change to a default can need a compatibility check.
- **Splitting the work.** Slices that each show an outcome on their own, with explicit prerequisites; preparatory refactors first; wide mechanical changes as expand, migrate, remove.
- **A decision that will persist.** Propose an ADR when it is costly to reverse or its reasoning would be lost, with the alternatives and their consequences.

## Engineering principles

Apply the one that can change a decision, and say what it changed. A principle never replaces a repository rule: rules come from the pinned policy tree.

### Understand

- **Say what you assume.** When a request admits more than one reading, name the readings before editing. When they lead to different outcomes that the repository and its documents do not settle, ask one question with your recommendation and wait; take the reading yourself only when the outcomes are the same. Push back when a simpler way gives the same outcome.

### Design

- **Subtract first.** Before adding a file, module, interface or dependency, show that an existing owner cannot do it. `similar` finds code with the same shape; it is a lead, not proof.
- **One owner per rule.** Find where the decision is already made and extend that owner. A new unit needs a distinct responsibility or a real consumer.
- **Name the data first.** State the types and invalid states before the control flow. Make the wrong call fail at the boundary that claims to prevent it.
- **Decide with values, act at the edge.** Prefer a repeatable decision over explicit inputs, with effects applied by their current owner. Check that moving a read or write keeps order and failure behavior.
- **A pattern needs a scenario.** Name the variation the abstraction must support, and compare it with the direct solution on the same cases.
- **Readable at the call site.** Judge an extraction from its caller: does the name say what happens, and can a likely change be made in one place?

### Change

- **Smallest change that meets the criteria.** Every changed group traces to a requirement; an unexplained one is reverted or approved.
- **Preserve what consumers rely on**, including consumers outside the repository. No local caller does not mean no consumer.
- **Migrate callers, then delete** the old route in the same change when you own both.

### Evidence

- **Prove it on the real artifact.** "It compiles", a mock, or your own report is not the observation the criterion asks for.
- **A test must be able to fail.** See it fail for the expected reason on the baseline, or against a deliberate fault, before trusting it. Never derive the expected value with the code under test.
- **Never weaken a check to pass it.** A deleted or skipped test, a rewritten expectation, a raised timeout or a new suppression is a change to explain, tied to an approved requirement.
- **Explain a number** before quoting it: what limits it, and that it measured the work you think it did.
- **Unknown is a result.** Say what is unverified and which check would settle it.

### Work

- **Research what can change the choice**: the repository's code, tests, history and decisions first, then the primary source for external behavior.
- **A repeated attempt needs a new fact.** If two fixes sharing one assumption fail, test the assumption.
- **Fix recurring mistakes at their boundary** with a type, a check or a verifier before adding a reminder.
