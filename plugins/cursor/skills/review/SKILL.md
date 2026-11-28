---
name: review
description: Reviews a change, branch, diff or pull request for intent, weakened checks, risk, design, security and performance, with findings tied to exact locations. Use when asked to review, audit, check a PR, assess security or performance, or measure whether something got faster (revisa, audita, seguridad, rendimiento). Reports findings and edits nothing unless asked.
---

# Review

A finding names an exact location, the condition that triggers it and its consequence.

These steps are yours to follow with or without the tool. Where a step names a `scripts/haydn` command and it cannot run (not a Git repository, no commit, no executable), do the step with your own tools and mark that evidence as unrecorded.

`scripts/haydn` is in this skill's own directory. Before choosing, run `scripts/haydn extension list --repo . --policy-ref HEAD`; a team playbook that covers the request comes first, read with `extension show`.

| The request | Playbook |
| --- | --- |
| Review a branch, diff or pull request | [review](#playbook-review-a-change) |
| Authentication, authorization, secrets, input handling, dependencies | [security](#playbook-security-of-a-change) |
| Faster, cheaper, or a performance claim | [performance](#playbook-performance) |

Follow the matching playbook before you act: it is a section of this skill (also a file under `references/`). Copy its steps into your task list, and mark each with its evidence or why it does not apply. [Review cases](#review-cases) say what to do in common situations and which command gives each fact. [Principles](#engineering-principles) apply to all of them; [roles](references/roles.md) say when to delegate.

When a finding is about what a user sees, [check the running application](#checking-the-running-application) instead of inferring it.

For a run that requires independent review, follow the packet contract in the review playbook.

## Playbook: review a change

Done when each criterion has a verdict with evidence and every finding names condition and effect.

1. **Pin** base and candidate; read the rules from the base tree.
2. **State the intent** from the ticket and commits. List each required behavior and compare it with the run's criteria in `status`; a requirement with no criterion is a finding. Group the changes; list groups nothing explains.
3. **Facts first**: `structural`, `surface`, `similar`, `complexity`, `packages`, `generated`, `mentions`, and `dependencies` where rules exist. Report coverage gaps.
4. **Gate integrity first.** Run `scripts/haydn integrity --repo . --base BASE_TREE --candidate CANDIDATE_TREE`, read every lead, and also look inside the diff for skipped tests, loosened assertions, new suppressions and raised timeouts, which paths cannot show. Each needs a reason tied to an approved requirement; without one it is a finding.
5. **Then risk**: data and migration safety, concurrency and retries, trust boundaries ([security](#playbook-security-of-a-change)), consumers and compatibility, and failure paths.
6. **Then design**: an unneeded abstraction or file, a second implementation of an existing rule, a responsibility in the wrong owner.
7. **Prove findings** with a run: write the failing test in a temporary file and run `scripts/haydn check VERIFIER --probe-file LOCAL=PATH`, which leaves the checkout alone. For a consequential change, also give an [adversary](references/roles.md) the candidate and criteria. An unproved concern is a hypothesis with the check that would settle it.
8. **Validate locations** with `validate-review`, record an independent review when the policy requires it, and report findings by consequence. No style findings without a repository rule.

### Fact commands

- `structural --base BASE_TREE --candidate CANDIDATE_TREE [--run RUN_UUID]`: changed functions and calls. With a run, `repository_syntax` adds the units an approved repository syntax provider reported, and `reconciliation` shows where it and the bundled extraction agree or conflict. A conflict or an `outside_coverage` silence is a coverage gap, not evidence that a unit is absent.
- `complexity --base BASE_TREE --candidate CANDIDATE_TREE [--run RUN_UUID]`: per-function complexity. Apply thresholds only to the method and scope the repository approved, and cite the method and coverage.
- `dependencies --base BASE_TREE --candidate CANDIDATE_TREE --run RUN_UUID`: dependency rules, witnesses, and affected consumers. Use `case_selection` to find existing cases. Resolve the run's scope before requesting a case marked `outside_scope`. A witness crosses configurations only through reported transitions into a rule's `transition_configurations`; read its `crossings`, and keep `transition_scope_missing` unresolved.
- `packages --base BASE_TREE --candidate CANDIDATE_TREE`: packages added, removed, upgraded, downgraded, or re-sourced in changed lockfiles, and lockfiles that changed without their manifest. Lock entries show what resolution selected, not what is installed or used at runtime; cite the reported coverage gaps when a finding depends on either.
- `generated --base BASE_TREE --candidate CANDIDATE_TREE [--run RUN_UUID]`: changed files that the policy's `[[generated]]` declarations own or read. `hand_edited_output` means an owned output changed without its sources: ask for the change in the sources or generator instead. `regeneration_required` means the outputs must be regenerated; only the `generated.ID` verifier's receipt on the exact candidate shows they were, never the diff alone. When a declaration has `regions` markers, `maintained_region` is an edit outside the generated regions and needs no regeneration; `region: unresolved` means the markers did not pair up, so treat it as a hand edit.
- `definitions`: for C or C++ symbols, the operator runs the lookup with an approved clangd image.
- `surface --base BASE_TREE --candidate CANDIDATE_TREE`: exported declarations added, removed, re-signed or (un)exported. Visibility is declared, not resolved; files whose coverage is not `parsed` or `absent` have no surface facts.
- `similar --base BASE_TREE --candidate CANDIDATE_TREE`: existing functions whose normalized shape scores at or above the threshold against each new or changed function. A match is a lead to an owner, not ownership: read its contract, callers and tests before suggesting reuse, and keep a shared-ownership claim unsupported when the requirements are independent. No match holds only for the reported `scope`; a different structure, `omitted_files` or `incomplete` files can hide the owner, so search further before claiming none exists. A match with `baseline: unchanged` existed before the change. When the baseline policy declares `[[owners]]`, `registry` resolves each owner on the candidate and a subject's `owners` names the contracts governing its path, even when the capped search missed the owner; a `stale_path`, `stale_symbol` or `uncovered` owner, or an `unavailable` registry, is a gap to report, not a resolved owner. `surface` marks a changed declaration's `owners` the same way.

Then read the changed contracts, nearby implementations, and affected callers.

### Write, validate and settle findings

#### Write the findings

1. Get the shape with `scripts/haydn review-schema`.
2. Put each finding and each coverage gap in that shape. Cite exact source ranges on the pinned trees.
3. Validate: send the document on standard input to `scripts/haydn validate-review --repo . --base BASE_TREE --candidate CANDIDATE_TREE`.
4. For each validation error, read the cited source again and fix the location. If you cannot support a finding, move it to coverage gaps. Do not drop it silently.

#### Independent review for a run

When the run's policy requires an independent review, follow [the packet contract](references/review-assignment.md):

1. The operator releases the packet with `evaluate prepare`.
2. Start a fresh, read-only `haydn-reviewer` subagent with only the `assignment`. Do not share your own findings or the implementer's report. A host without subagents gives it the role in [reviewer.md](references/reviewer.md).
3. Record the return with `evaluate record`. Only the operator can attest independence.

Do this before you share your own review, so the reviewer stays unanchored.

#### Settle the findings

Each finding of an observed review holds delivery as `finding:FINDING_ID`. When `status` names them, or after you fix the code, run `scripts/haydn findings --run RUN_UUID` for each finding's criterion and state. Record a fix as `corrected` on the later candidate, checked by a successful attempt or a clean review of it; record a finding you cannot settle as `unresolved` with the reason. Both are `dispose_finding` requests ([settle scope and review findings](references/coordinator.md#settle-scope-and-review-findings)). Refuting or deferring a finding is the operator's `dispose-finding` command: show it and wait. A later candidate that changes the finding's path again makes its disposition stale.

## Playbook: security of a change

Done when each affected rule has an observed allow and deny case, or is reported unverified.

1. **Name the boundary**: who calls, with which identity, on which resource, and which effect must be refused.
2. **Trace untrusted input** to where it is interpreted: queries, commands, paths, templates, deserializers, and model prompts and outputs.
3. **Check the effect, not the response.** A denied request must leave no state, job or output behind; include deferred work.
4. **Allow and deny** under matched conditions, through the real entry point.
5. **Secrets and data**: nothing new in logs, errors, receipts or fixtures; no new destination for data without approval.
6. **Dependencies**: `scripts/haydn packages --repo . --base TREE --candidate CANDIDATE`; a new or re-sourced package needs a reason and its install behavior.
7. **Report** exploitable findings with the path and a bounded demonstration in the repository's own tests. Never probe a system you were not authorized to test.

## Playbook: performance

Done when a declared comparison supports the claim, or the claim is withdrawn.

1. **Declare before measuring**: outcome, start and end of the timed work, workload, how correct work is observed, metric and limit. `scripts/haydn performance protocol --run RUN_UUID`.
2. **Measure the baseline** under named conditions: inputs, cache state, concurrency, hardware.
3. **Find the limit.** Profile or count work; state what bounds the result before changing code.
4. **One change per measurement.** Record each set with `performance record`.
5. **Count failures too**: errors, timeouts and unsent work change what a latency means.
6. **Confirm the winner** with fresh runs before claiming it.
7. **Quote** `scripts/haydn performance report --run RUN_UUID --comparison ID`, no stronger than its `claim`.
8. Weigh the cost: a simpler candidate within the limits wins.

## Review cases

Each case: when it applies, what to do, and the command that gives the fact.

- **The diff is large or mixed.** Group changes by purpose and list groups no requirement explains (`scope-review` in a run); one unexplained group is a finding.
- **A second implementation of a rule.** `similar` finds code of the same shape; compare both routes before calling it duplication, and check that reuse fits the caller's contract.
- **Logic moved, so complexity dropped.** Trace each decision from the same caller before and after: it stayed, moved to another owner, or moved into data. `complexity` shows the number, not where the decision went.
- **Readability.** Judge from the caller: does the name say what happens, and could a likely change be made in one place?
- **Access control.** Check who may do what through the real entry point, allowed and denied, not only the policy text ([security](#playbook-security-of-a-change)).
- **Errors and logs.** Follow what an error writes: the caller's answer, logs, stores, exports. Secrets and personal data must not reach a destination that may not hold them.
- **External checks.** `change status` gives each check, its producer and whether it also fails on the base; only the producer the policy names counts.
- **Dependencies changed.** `packages` lists versions and sources; check installation, build and runtime effects and the advisories for the versions selected.
- **A performance concern.** Name the work that changed and the smallest check that tells the alternatives apart; a latency claim needs repeated comparable measurements ([performance](#playbook-performance)).
- **Documentation.** `mentions` lists documents citing changed files; check each example and claim against the product, and fix the owning document.
- **Findings disagree.** Compare subject, inputs and how each was observed; run the case that decides it, or keep both with their scope.
- **A finding is only suspected.** Make it fail: a test, a request, a mutant. Unproved, it is a hypothesis with the check that would settle it.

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

## Checking the running application

Use this when a criterion is about what a user of the application sees: a request and its answer, a command and its output, a screen. A unit test is not that observation.

### Choose the scenario

Name the route, command or view; the starting state and its data; the input and, for a screen, the viewport and how it is operated (keyboard, pointer); and the observable result. Add one neighboring case that must stay as it was.

### Write the check

1. Reuse the project's end-to-end tooling and fixtures when it has them.
2. Write a script under `.haydn/` that starts the application and anything it needs inside the container ([services](references/environment.md#services-the-tests-need)), waits until it answers, drives it as the user would, and exits non-zero on the first wrong result, printing what it saw.
3. Listen on `127.0.0.1` only; there is no network. Replace an outside service with the repository's own fake, and say that you did.
4. A browser needs a headless build in the image (Debian's `chromium` package works under these limits), run with `--no-sandbox --disable-dev-shm-usage` and its profile under `/tmp`. Give it at least 1024 MiB and 512 processes.
5. Prove it fails before your change, then `check NAME --source FILE -- sh .haydn/SCRIPT`.

### What it proves

- Read results from what the user can observe: status, body, output, rendered text or roles. A framework call that forces a click or dispatches an event does not show the control is reachable.
- Files written in the container are discarded with it. To show one, such as a screenshot, print it into the output between `HAYDN-EVIDENCE-BEGIN NAME` and `HAYDN-EVIDENCE-END` lines as base64, then `scripts/haydn evidence --to NEW_DIR` writes it out to look at. Each output stream keeps 256 KiB, so keep images small. Never claim to have seen a screen you did not render.
- For a screen, check what the criterion is about: appearance in a named state (a screenshot), names and roles (the accessibility tree), or the result of the interaction. Operate it as the user would, by keyboard when keyboard use is in question, and check that focus is visible and not hidden.
- An action with side effects, such as an export or an email, is proved by its effect tied to that action: the file it produced, the message in the repository's fake, not a confirmation banner.
- State the conditions not exercised: browsers, sizes, permissions, data.

### A live application

When the criterion is about a deployment you cannot run in the container (staging, a logged-in flow, a device), write the same kind of script against its URL and run it with `scripts/haydn check NAME --network --source FILE -- COMMAND`. The run gets the network, so it is never approved automatically: show the operator the `approve` command `status` gives and wait. The receipt records the open network and the tree; say which deployment and version the check reached, because the tree alone does not show what is deployed. Never put credentials in the script; use what the operator provides in the environment of the approval.
