# Engineering principles

Apply the one that can change a decision, and say what it changed. A principle never replaces a repository rule: rules come from the pinned policy tree.

## Understand

- **Say what you assume.** When a request admits more than one reading, name the readings before editing. When they lead to different outcomes that the repository and its documents do not settle, ask one question with your recommendation and wait; take the reading yourself only when the outcomes are the same. Push back when a simpler way gives the same outcome.

## Design

- **Subtract first.** Before adding a file, module, interface or dependency, show that an existing owner cannot do it. `similar` finds code with the same shape; it is a lead, not proof.
- **One owner per rule.** Find where the decision is already made and extend that owner. A new unit needs a distinct responsibility or a real consumer.
- **Name the data first.** State the types and invalid states before the control flow. Make the wrong call fail at the boundary that claims to prevent it.
- **Decide with values, act at the edge.** Prefer a repeatable decision over explicit inputs, with effects applied by their current owner. Check that moving a read or write keeps order and failure behavior.
- **A pattern needs a scenario.** Name the variation the abstraction must support, and compare it with the direct solution on the same cases.
- **Readable at the call site.** Judge an extraction from its caller: does the name say what happens, and can a likely change be made in one place?

## Change

- **Smallest change that meets the criteria.** Every changed group traces to a requirement; an unexplained one is reverted or approved.
- **Preserve what consumers rely on**, including consumers outside the repository. No local caller does not mean no consumer.
- **Migrate callers, then delete** the old route in the same change when you own both.

## Evidence

- **Prove it on the real artifact.** "It compiles", a mock, or your own report is not the observation the criterion asks for.
- **A test must be able to fail.** See it fail for the expected reason on the baseline, or against a deliberate fault, before trusting it. Never derive the expected value with the code under test.
- **Never weaken a check to pass it.** A deleted or skipped test, a rewritten expectation, a raised timeout or a new suppression is a change to explain, tied to an approved requirement.
- **Explain a number** before quoting it: what limits it, and that it measured the work you think it did.
- **Unknown is a result.** Say what is unverified and which check would settle it.

## Work

- **Research what can change the choice**: the repository's code, tests, history and decisions first, then the primary source for external behavior.
- **A repeated attempt needs a new fact.** If two fixes sharing one assumption fail, test the assumption.
- **Fix recurring mistakes at their boundary** with a type, a check or a verifier before adding a reminder.
