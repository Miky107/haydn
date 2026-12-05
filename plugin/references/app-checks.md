# Checking the running application

Use this when a criterion is about what a user of the application sees: a request and its answer, a command and its output, a screen. A unit test is not that observation.

## Choose the scenario

Name the route, command or view; the starting state and its data; the input and, for a screen, the viewport and how it is operated (keyboard, pointer); and the observable result. Add one neighboring case that must stay as it was.

## Write the check

1. Reuse the project's end-to-end tooling and fixtures when it has them.
2. Write a script in the project's home (`scripts/haydn home`; the run sees it as `.haydn/NAME`) that starts the application and anything it needs inside the container (services (`environment.md#services-the-tests-need`)), waits until it answers, drives it as the user would, and exits non-zero on the first wrong result, printing what it saw.
3. Listen on `127.0.0.1` only; there is no network. Replace an outside service with the repository's own fake, and say that you did.
4. A browser needs a headless build in the image (Debian's `chromium` package works under these limits), run with `--no-sandbox --disable-dev-shm-usage` and its profile under `/tmp`. Give it at least 1024 MiB and 512 processes.
5. Prove it fails before your change, then `check NAME --source FILE -- sh .haydn/SCRIPT`.

## What it proves

- Read results from what the user can observe: status, body, output, rendered text or roles. A framework call that forces a click or dispatches an event does not show the control is reachable.
- Files written in the container are discarded with it. To show one, such as a screenshot, print it into the output between `HAYDN-EVIDENCE-BEGIN NAME` and `HAYDN-EVIDENCE-END` lines as base64, then `scripts/haydn evidence --to NEW_DIR` writes it out to look at. Each output stream keeps 256 KiB, so keep images small. Never claim to have seen a screen you did not render.
- For a screen, check what the criterion is about: appearance in a named state (a screenshot), names and roles (the accessibility tree), or the result of the interaction. Operate it as the user would, by keyboard when keyboard use is in question, and check that focus is visible and not hidden.
- An action with side effects, such as an export or an email, is proved by its effect tied to that action: the file it produced, the message in the repository's fake, not a confirmation banner.
- State the conditions not exercised: browsers, sizes, permissions, data.

## A live application

When the criterion is about a deployment you cannot run in the container (staging, a logged-in flow, a device), write the same kind of script against its URL and run it with `scripts/haydn check NAME --network --source FILE -- COMMAND`. The run gets the network, so it is never approved automatically: show the operator the `approve` command `status` gives and wait. The receipt records the open network and the tree; say which deployment and version the check reached, because the tree alone does not show what is deployed. Never put credentials in the script; use what the operator provides in the environment of the approval.
