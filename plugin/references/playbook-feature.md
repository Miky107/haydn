# Playbook: build a feature

Done when every acceptance criterion has evidence on the candidate tree and the run's gates are met.

1. **Pin and read.** `scripts/haydn review --repo . --base HEAD --candidate HEAD` for the baseline tree; `scripts/haydn discover --repo . --policy-ref TREE` for rules and verifiers. Read each rule you will rely on.
2. **Check the need.** Look for a supported path that already gives the outcome. If one does, show it and stop.
3. **Fix the criteria.** Write each as an observable behavior with the check that would prove it. Include what must stay unchanged. Ask the user only about outcomes the repository and ticket leave open.
4. **Design before editing** when a contract, ownership or module boundary moves: follow [design and tickets](playbook-ticket.md#design). Cheap, reversible choices proceed with the decision written down.
5. **Place the code.** Name the current owner and run `scripts/haydn similar --repo . --base TREE --candidate CANDIDATE` once a first version exists; read each close match before keeping new code.
6. **Open the run** on a task branch, scoped to the paths the design needs.
7. **Red, then green.** For each criterion with a practical test: add it, reserve the verifier on that tree, and see the expected failure. Then implement the smallest slice and verify again. Keep one slice at a time.
8. **Check the neighbors.** `scripts/haydn structural --repo . --base TREE --candidate CANDIDATE` and `scripts/haydn surface --repo . --base TREE --candidate CANDIDATE`: every changed or removed declaration needs its consumers checked.
9. **Review.** Follow the [review playbook](playbook-review.md) on the final candidate.
10. **Report** each criterion with its evidence, then what is unverified and who acts.
