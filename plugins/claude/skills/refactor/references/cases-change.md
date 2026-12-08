# Change cases

Each case: when it applies, what to do, and the command that gives the fact.

- **A behavior changes and others must stay.** List the observables consumers rely on (`haydn:impact`) and check them next to the new criterion: one criterion for the change, `--existing` criteria for what must stay.
- **A published or shared interface.** Check its promise even when a consumer query finds no caller here: something outside the repository may use it. Keep its promise; a break needs a migration and a recorded decision, with its reason, that the report discloses.
- **Configuration selects the behavior.** Verify under the configuration that actually resolves the changed path, and say which configurations were not run.
- **Retries, ordering or partial failure.** Find the retry owner on the whole path; a retry in two layers multiplies calls. Check the failure at the point the criterion names: before acceptance, after acceptance with a lost answer, halfway.
- **Data or messages cross a release.** Check old producers with new consumers and the reverse, and stored or queued work from the previous version.
- **A test expectation changes.** Tie each rewritten assertion or snapshot to an approved behavior change; for what must stay, check against the old expectation. `git diff BASE -- PATH` on the test and expected-output files shows each one that changed.
- **The check itself changes** (runner, case selection, fixtures). A passing new suite says nothing about a case it skipped: run the old check, or one of the same property, on the candidate.
- **A new test.** Derive the expected value from the contract, never from the code under test; see it fail for the right reason before trusting it. Never assert a behavior you know is wrong to make a test pass around it: report the defect, and fix it only within the task.
- **Mixed refactor and behavior change.** Separate them when attribution matters; otherwise verify both the new case and the old default on the final candidate.
- **Generated files.** Change the source or generator, regenerate, and check with the `generated.ID` verifier; never edit outputs by hand.
- **The same failure again after a fix.** Do not retry the same idea: list what both attempts assumed and test that assumption (`attribute` for a case's history).
- **A check that creates resources.** Know how they are cleaned up before running it, and report cleanup apart from the result.
- **Test strength.** `scripts/haydn mutants VERIFIER` breaks the lines the change adds (a comparison, a condition, a boolean), runs the check on each and checks the candidate again last. A mutant in `survived` names changed logic no case covers: add the case and run it again. A mutant that does not build, times out or follows a failing unmutated copy is counted apart, never as killed.
