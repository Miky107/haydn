# Playbook: build a feature

Done when every acceptance criterion has evidence on the candidate tree and the run's gates are met.

1. **Pin and read.** `scripts/haydn review --repo . --base HEAD --candidate HEAD` for the baseline tree; `scripts/haydn discover --repo . --policy-ref TREE` for rules and verifiers. Read each rule you will rely on.
   Read the [notes](notes.md) about the paths you expect to touch.
2. **Check the need.** Look for a supported path that already gives the outcome. If one does, show it and stop.
3. **Fix the criteria.** Read the ticket, its comments and the product documents it cites, and list every behavior they require, including limits, errors, permissions and what must stay unchanged. Give each the check or person that would prove it. Ask the user only about outcomes these sources leave open.
4. **Design before editing** when a contract, ownership or module boundary moves: follow [design and tickets](playbook-ticket.md#design). Cheap, reversible choices proceed with the decision written down.
5. **Place the code.** Name the current owner and run `scripts/haydn similar --repo . --base TREE --candidate CANDIDATE` once a first version exists; read each close match before keeping new code.
6. **Open the run** on a task branch, scoped to the paths the design needs, and [record every criterion](coordinator.md#acceptance-criteria) before editing. A criterion that lives only in this conversation or a document does not hold delivery.
7. **Red, then green.** For each criterion with a practical test: add it, reserve the verifier on that tree, and see the expected failure. Then implement the smallest slice and verify again. Keep one slice at a time.
8. **Check the neighbors and the docs** (`mentions`), and how strong the tests are with `mutants` on the changed logic. `scripts/haydn structural --repo . --base TREE --candidate CANDIDATE` and `scripts/haydn surface --repo . --base TREE --candidate CANDIDATE`: every changed or removed declaration needs its consumers checked.
9. **Review.** Follow the [review playbook](playbook-review.md) on the final candidate.
10. **Report** each criterion with its evidence, then what is unverified and who acts. Record as a [note](notes.md) a decision or trap the code does not show.
