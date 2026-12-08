# Design cases

Each case: when it applies, what to do, and the command that gives the fact. Use the command's answer, not a recollection.

- **A contract, owner or module boundary moves.** Compare two designs on the same scenarios (event, conditions, expected response, observable check), including compatibility, migration and rollback. Keep the scenarios to verify after implementation. A choice that is hard to reverse gets an independent `haydn-designer` proposal; decide, record the decision with its reason and disclose it in the report.
- **Where new code goes.** Find the current owner of the rule first: grep, the host's find-references or an ast-grep or semgrep rule for code of the same shape, its callers and its boundaries. Extend the owner when it fits; a new file needs a responsibility of its own and a consumer; a new module names what it hides and the dependencies it adds.
- **Several plausible shapes and no evidence yet to choose.** Build two or three small versions, each as an assignment (`coordinator.md#parallel-assignments`) in its own worktree, against the same criteria and checks. Compare their results and their size, keep one, and take only what the others proved. Retire the rest.
- **A new abstraction or pattern.** Name the variation it must support and compare it with the direct solution on the same cases. No such variation, no abstraction.
- **Callers must tell values or states apart.** Name one wrong call that matters, check whether existing types or validation already stop it, and compare the smallest representation that does.
- **Moving a decision into a pure function.** Check that reads still happen when they must, that effects stay with their owner, and what happens after a failure halfway.
- **Two words for one thing, or one word for two.** Settle the meaning in the glossary, with the code names it maps to.
- **How much care a change needs.** Size it by the contracts and consumers it touches (`haydn:impact`), not by its line count. A one-line change to a default can need a compatibility check.
- **Splitting the work.** Slices that each show an outcome on their own, with explicit prerequisites; preparatory refactors first; wide mechanical changes as expand, migrate, remove.
- **A decision that will persist.** Propose an ADR when it is costly to reverse or its reasoning would be lost, with the alternatives and their consequences.
