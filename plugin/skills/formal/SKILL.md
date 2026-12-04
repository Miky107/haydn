---
name: formal
description: Use when work touches concurrency, retries, state machines, parsers or unsafe code and the risk is worth it. Model one property and qualify it by faults.
---

# Model one property

For concurrency, retries, state machines, parsers and unsafe code, tests reach least where a bug costs most. This is never mandatory: use it when the work touches such logic and you judge the risk worth it. `scripts/haydn` is in this skill's directory.

1. **Pick one property** where a bug costs most and tests reach least: no lost update, a retry that terminates, a state that cannot be reached, an input the parser must reject.
2. **Pick the tool that fits.** TLA+, Lean, an SMT verifier, or property-based tests on the real code: whichever the repository or ecosystem already uses (`haydn:principle-research-first`). Haydn knows none of them. The model must exit non-zero when the property fails and say why.
3. **Keep it close to the code.** A model that drifts from the code proves nothing. Name the code the model abstracts, and cover that path.
4. **Register it** as a lever (`haydn:lever`): `lever = { kind = "formal", covers = ["PATHS/THE/MODEL/ABSTRACTS"] }`, files under `levers/ID/` in the project's home (the run sees `.haydn/levers/ID/`). Run `scripts/haydn check ID`.
5. **Qualify each property** with `scripts/haydn check ID --fault PATCH`, a patch that breaks it: drop the lock, remove the retry bound, add the forbidden transition. The model must fail on each. This is the equivalent of mutations for a model; a property no patch can break is a tautology.
6. **Keep it fresh.** A change to a covered path reads `lever_stale`; qualify again.

Report the property, the tool, which faults it caught, and what the model leaves out (sizes, fairness, anything abstracted away).
