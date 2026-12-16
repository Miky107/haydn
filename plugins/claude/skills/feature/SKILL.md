---
name: feature
description: "Build new or changed behavior against recorded acceptance criteria, red before green. Use to implement or add a feature, endpoint, option or command."
---

# Build a feature

Done when every acceptance criterion has evidence on the candidate tree and the run's gates are met. `scripts/haydn` is in this skill's directory. When the session start says this project changes the `feature` playbook, run `scripts/haydn playbook show feature` and follow what it prints instead of the steps below. Steps are guidance, never a checklist to copy or skips to explain. Note what you observe with `scripts/haydn log "text"`. Open the run with `scripts/haydn start --kind feature`: delivery needs each criterion's check to fail before it passes.

1. **Read the rules and notes**: `scripts/haydn discover --repo . --policy-ref HEAD` for rules and verifiers, and read each rule you will rely on; `scripts/haydn notes --repo . --path PATH` for the paths you expect to touch.
2. **Check the need.** Look for a supported path that already gives the outcome, researching before you act ([research-first](references/principles.md#research-first)). If one does, show it and stop.
3. **Fix the criteria.** Read the ticket, its comments and the documents it cites; list every behavior they require, including limits, errors, permissions and what must stay unchanged, each with the check or person that would prove it. Where they leave a reversible outcome open, choose it and record it with `scripts/haydn log --kind decision` ([state-assumptions](references/principles.md#state-assumptions)).
4. **Design before editing** when a contract, owner or module boundary moves (`haydn:design`).
5. **Place the code** with its current owner; every line answers a criterion ([smallest-change](references/principles.md#smallest-change)). Before keeping new code, search for code that already does it: grep for its names and messages, or a structural rule (ast-grep, semgrep) for its shape, and read each close match ([subtract-first](references/principles.md#subtract-first)).
6. **Open the run and record every criterion** before editing (`haydn:red-green`). A criterion that lives only in this conversation does not hold delivery.
7. **Red, then green**, one slice at a time, each with the same `check` failing and then passing. Each new case must also fail under a null-implementation patch (the unit does nothing): `scripts/haydn check VERIFIER --fault PATCH`. A new case that still passes is `vacuous_new_test`, and one the faulted run did not report is `new_test_unproven`. An empty or smaller case count is `no_evidence`, a case that passes on the rerun is FLAKY, and neither is green.
8. **Check the neighbors**: every changed or removed declaration, output or default needs its consumers checked (`haydn:impact`). grep the documentation for the names and files you changed and fix each example that stopped being true. Test strength with `scripts/haydn mutants VERIFIER`, and, with an LCOV report, 80% patch coverage of the added lines.
9. **Evaluate** the final candidate (`haydn:evaluate`); for a consequential change, `haydn:interrogate`.
10. **Report** each criterion with its receipt, then what is unverified and who acts. Record a decision or trap the code does not show with `scripts/haydn notes add`.

[Change cases](references/cases-change.md) cover preserved behavior, configurations, retries, releases, generated files and changed tests.
