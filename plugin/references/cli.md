# Haydn commands

Every command prints one JSON document on standard output and exits non-zero with a message on standard error when it refuses. Call the wrapper `scripts/haydn` from the skill directory. Pass each ref, path, and ID as a separate shell argument.

Contents: [output size](#output-size) · [read-only facts](#read-only-facts) · [run state](#run-state) · [performance comparisons](#performance-comparisons) · [operator-only commands](#operator-only-commands) · [gates and host hooks](#gates-and-host-hooks) · [identities](#identities) · [errors](#errors)

## Output size

`check`, `report`, `status`, `continue`, `handoff`, `cases`, `findings`, `experiments`, `budget`, `history`, `runs list`, `attribute`, `preview`, `restrictions`, `scope-review`, `performance report`, `mutants` and `doctor` print a concise result: the scalars, the fields that give the verdict, the blockers and `next_action`, how many entries each omitted list holds (`counts`) and the names of other omitted fields (`omitted`). A concise result has `"summary": true`. Read it first; it is usually all you need.

- `--full` (before or after the command) prints the whole document, as every command printed it before. Use it only for a field the summary left out.
- A document over the policy's output budget (`[output] budget_bytes`, default 4096) is also kept by digest: the summary has `detail: {artifact: "sha256:...", bytes: N}`, and `artifact show --digest DIGEST` reads it back. A document within the budget has no `detail`; `--full` is cheap there.
- `check` shows the last `[output] verifier_tail_lines` (default 40) lines of the verifier's stdout and stderr as `tail`, and `failures`: the SARIF results, JUnit failures or metric units over their bar its report format names. The receipt keeps all of it; `handoff --full` or `artifact show` reads it.
- `report` is Markdown: each `## ` section keeps its first lines in the concise form. `report --full` is the text to paste into a pull request or a ticket.
- `schema NAME-summary` describes a concise result (`haydn version` lists them as `summaries`), `schema NAME-output` the whole document.

## Read-only facts

| Question | Command |
| --- | --- |
| Can this machine run haydn and the repository's verifiers? | `doctor [--repo PATH] [--store PATH]`; each item is `ok`, `warning` or `missing` with a `fix` |
| Which rules, verifiers, and instruction sources apply to a tree? | `discover --repo . --policy-ref REF [--scope PATH]... [--intent TERM] [--instruction-source PATH]...` |
| Where does this project's policy, environment and notes live? Never in the repository: the command prints the project's Haydn home and creates it | `home [--repo PATH] [--json]`; write `policy.toml`, `Containerfile`, `environment.toml` and check scripts there |
| What has been written down about this code, and is it still current? | `notes --repo . [--ref REF] [--query WORDS] [--path PATH]` |
| Record a decision, a trap, a lesson or the user's correction, anchored to the current commit, in the project's home (a correction is also filed for `reflect`) | `notes add [--repo PATH] --id ID --kind decision\|trap\|correction\|lesson [--path PATH]... [--applies-when GLOB]... [--] TEXT` |
| Catch up on a project: each thread's tag (`merged`, `open PR`, `in flight`, `verified, uncommitted`, `reverted`, `planned`), problems, the user's rulings, the next move and what was searched | `recall [--store PATH] [--repo PATH] [--topic WORDS] [--since 7d] [--project KEY]`; `--full` adds each thread's evidence |
| Record a decision, a trap, a lesson or the user's correction, anchored to the current commit, in the project's home (a correction is also filed for `reflect`) | `notes add [--repo PATH] --id ID --kind decision\|trap\|correction\|lesson [--path PATH]... [--applies-when GLOB]... [--] TEXT` |
| What did this run suggest learning, from its events and journal only? | `reflect [--run RUN_UUID] [--store PATH]`; each candidate has evidence pointers and one destination (`prevent`, `trigger`, `playbook`, `operator_memory`) |
| Keep what an agent mined from a transcript, labelled unverified | `reflect add --kind correction\|skill\|failure --source transcript:SESSION_ID [--path PATH]... [--skill NAME] TEXT` |
| Keep the agent's call on a candidate | `reflect record ID --verdict accept\|reject\|backlog --reason TEXT [--proposal FILE]`; writes nothing to the home |
| Write the accepted proposals after the user approves each one | `reflect apply`; writes only to Haydn's home (`$XDG_DATA_HOME/haydn`), never the repository or an installed plugin; the `reflect` skill |
| Did an earlier run try this, and what failed? Searches this repository's recorded tasks, criteria, findings, commands and failing output; `--all-repos` searches every project in the store | `runs search [--repository PATH \| --all-repos] WORDS` |
| Record what you found, with where it came from; a finding needs `--source` (`transcript:SESSION_ID` stays an agent summary until confirmed); `rules list` and `rules add "TEXT" --level L [--check VERIFIER]` keep the project's rules; `check VERIFIER --fault-from COMMIT [--revert]` qualifies a check on a real past mistake | `log --kind finding "TEXT" --source SRC`, `rules list`, `rules add`; see [research and lessons](coordinator.md#research-first-and-lessons-that-become-structure) |
| Is a ticket or specification complete, with proofs and real `path:line` citations | `ticket lint [--repo PATH] [--ref REF] [--spec] [FILE]` (exit 1 on a problem) |
| Record every criterion of a checked ticket or specification | `criterion import [--run RUN_UUID] [--spec] FILE` |
| Which changed files are generated, and does a recorded regeneration match the candidate? | `generated --repo . --base TREE_ID --candidate TREE_ID [--run RUN_UUID --store PATH]` |
| What does a valid review look like? | `schema review` (also `review-schema`) |
| Which contract, commands, and input schemas does this build support? | `version --json`, then `schema NAME` for `review`, `coordinator-request`, or `policy` |
| What will a read command print? | `schema NAME` for `discover-output`, `receipt-verify-output`, `generated-output`, or `validate-review-output` |
| Are a review's cited locations real? | `validate-review --repo . --base TREE_ID --candidate TREE_ID < review.json` |
| What is the state of a run for a candidate? | `handoff --repo . --run RUN_UUID --subject TREE_ID [--store PATH]` |
| Is a portable receipt intact, signed by a trusted key, and is its candidate still current? | `receipt verify FILE [--repo PATH] [--allowed-signers FILE]`, needs no store; see [receipts](receipts.md) |
| What has a run spent, and which deadlines hold? | `budget --run RUN_UUID [--store PATH]` |
| How do a run's design experiments compare? | `experiments --run RUN_UUID [--store PATH]` |
| Which project playbooks apply, and what does a bundled playbook say with their changes? | `playbook list [--kind KIND]`, `playbook show STEM [--kind KIND]`, `playbook check [--kind KIND]` (exit 1 when a change is unanchored), each with `--repo . --policy-ref REF`; see [playbooks](playbooks.md) |
| Record that the run applies a playbook, or propose a change to one | `playbook use FILE [--run RUN_UUID]`; `playbook propose STEM --change after\|before\|replace\|in --anchor TEXT --text TEXT [--file NAME --when SENTENCE]` writes Haydn's home, never the repository |
| Does text meant for a pull request, issue or comment leak anything internal? | `text check FILE\|- [--repo PATH] [--policy-ref REF]`; exits 1 on a finding |

`doctor` through the wrapper also looks for each host executable the plugin supports.

`text check` flags the root policy's `[outbound] internal_terms` as whole words, UUID v4 ids such as haydn run and attempt ids, raw 40-hex shas past `max_shas` (default 1), and paragraphs outside code that read as another language than `[outbound] language` (`en` or `es`). Run it on every body or comment before it leaves the repository, and rewrite what it reports.

`discover` through the wrapper also reads `AGENTS.md`, `CLAUDE.md`, `CLAUDE.local.md`, and `GEMINI.md` at any depth. The core alone reads only tool-neutral sources.

## Run state

`coordinator [--store PATH]` reads one versioned JSON request on standard input. It opens runs, reserves and proposes verifiers, launches and reconciles attempts, arms checkpoints, and inspects state. See [coordinator requests](coordinator.md).

| Question | Command |
| --- | --- |
| Can this build use the store, and is maintenance running? | `store status [--store PATH]` |
| Move the store to this build's format | `store upgrade [--store PATH]` |
| Keep an inspection-only copy | `store backup [--store PATH] --to NEW_PATH` |
| Which runs does the store hold, and where does each stand? | `runs list [--store PATH] [--repository PATH] [--status STATUS] [--subject TREE_ID]` |
| What did a recorded request ask, and what was decided? | `request show [--store PATH] --request-id UUID` |
| Write a portable receipt for an attempt or a delivery, signed with an SSH key when one is configured | `receipt export --run RUN_UUID [--attempt ATTEMPT \| --delivery] [--signing-key KEY \| --unsigned] [--store PATH]`; see [receipts](receipts.md) |
| Hold new work in a run for the operator | `pause [--store PATH] --run RUN_UUID --request-id UUID [--reason TEXT]` |
| Move an assignment's target ref to its commit | `integrate [--store PATH] --run RUN_UUID --assignment ASSIGNMENT_UUID --commit COMMIT --request-id UUID` |
| Stop one attempt: retire a reservation or stop its execution | `cancel [--store PATH] --run RUN_UUID --attempt ATTEMPT_UUID --request-id UUID [runner options]` |
| How did a run reach its current state? | `history [--store PATH] --run RUN_UUID` |
| Open a run for this checkout on its committed policy | `start [--store PATH] [--repo PATH] [--scope PATH]... [--instruction-file NAME]...` |
| Record a behavior delivery must wait for | `criterion add [--store PATH] [--run RUN_UUID] --id ID (--check VERIFIER [--case NAME] [--examples FILE --examples-format gherkin\|csv\|json --expect COLUMN] \| --attest WHO \| --lever ID --property NAME) [--existing] STATEMENT` |
| Bind a broken property's counterexample criterion to a verifier that runs the real code | `criterion bind [--store PATH] [--run RUN_UUID] --id ID --check VERIFIER` |
| Run one check on the working copy and wait for the result | `check [--store PATH] [--run RUN_UUID] VERIFIER [--subject TREE_ID] [--probe-file LOCAL=PATH]... [--network] [--source FILE -- COMMAND ARGS...]` |
| Withdraw a publication admission | `publish revoke [--run RUN_UUID]` |
| Which changed logic do the checks miss? Mutates added lines and runs the check on each | `mutants [--run RUN_UUID] VERIFIER (--path PATH... \| --examples CRITERION) [--base TREE] [--max 8] [--source FILE -- COMMAND ARGS...]`; the result counts `sites`, labels a pass over fewer than `[mutants] min_sites` as `weak: N sites`, and lists the project's open survivors that touch the change |
| Admit a slice of parallel work, or retire it | `assignment add [--run RUN_UUID] --into BRANCH --branch WORK_BRANCH --writes PATH... [--reads PATH]... [--after ID]...`; `assignment retire [--run RUN_UUID] --assignment ID REASON` |
| Mark the run unattended, or end it | `log --kind ruling --quote-last-user-turn --tag unattended\|attended [--run RUN_UUID]`; Haydn copies the user's last turn, you supply no text |
| Pause only when the user asks | `savepoint [--store PATH] [--run RUN_UUID] [--keep FILE]... [--quote-last-user-turn]`; not the operator's `pause` or `checkpoint` |
| Add a node to the run graph | `graph add [--store PATH] [--run RUN_UUID] --kind KIND --estimate N [--id ID] [--after NODE]... [--slot SLOT]... [--reads PATH]... [--writes PATH]... [--family F] [--criterion ID]... [--output OUT]... [--replaces NODE] TITLE` |
| What does the graph hold, what is ready, and is fanning out worth it? | `graph show`, `graph next`, `graph plan`, `graph rules` (each takes `--store` and `--run`) |
| Brief, launch, finish or withdraw a node | `graph packet NODE`; `graph fire NODE --agent ID [--family F]`; `graph done NODE [--commit COMMIT]`; `graph fail NODE REASON [--branch BRANCH]`; `graph retire NODE REASON [--branch BRANCH]` (a branch is saved as a git bundle in Haydn's state; restore it with `git fetch BUNDLE HEAD:BRANCH`) |
| Where does a run stand, and what runs next? | `status [--store PATH] [--run RUN_UUID]` |
| Take a run's own launch and reconcile steps, up to N | `continue [--store PATH] [--run RUN_UUID] [--request-id ID] [--max-transitions N]` |
| Write a journal entry, register a hypothesis, keep one, quote a ruling, or tag an entry so a graph slot or receipt can name it (`--tag request` records the run's request, `--tag intent:CRITERION` on a finding breaks intent) | `log [--store PATH] [--run RUN_UUID] [--kind note\|decision\|finding\|hypothesis\|ruling] [TEXT] [--because WHY] [--instead OTHER] [--tag TAG] [--criterion ID] [--hypothesis ID] [--quote-last-user-turn]` |
| Which review findings does a run hold, and how was each settled? Includes each interrogation's claims, drops and verdicts | `findings [--store PATH] --run RUN_UUID` |
| Break a candidate with adversaries: release their packet, record a return and rerun its claims, release the judge's packet, record the verdicts, run the kept repros, report | `interrogate prepare`, `interrogate record`, `interrogate judge`, `interrogate verdict`, `interrogate verify` (`haydn:interrogate`); `interrogate reproduce` reruns what is still pending, and `interrogate status --subject TREE` says whether a tree may be integrated |
| Which changes fall outside the run's scope, and how can each be resolved? | `scope-review [--store PATH] --run RUN_UUID [--subject TREE_ID]` |
| Propose a restriction that would prevent a recurring error | `propose-restriction [--store PATH] --run RUN_UUID --revision REV --request-id UUID < proposal.json` |
| Which gate changes (relaxed values, bypass markers, project rule hits) does a change make, how much of it was inspected, and which are approved? | `gates inventory [--store PATH] [--run RUN_UUID] [--base REF] [--candidate REF]` |
| How many hunks would each gate rule have flagged in the last commits? | `gates calibrate [--store PATH] [--commits N]` |
| Which restrictions were proposed, here and in other runs of the repository, and was each adopted? | `restrictions [--store PATH] --run RUN_UUID` |
| Which identity must a transfer bundle name to enter this store? | `transfer identity [--store PATH]` |
| What does a catalogued artifact hold, and is its payload intact? | `artifact show [--store PATH] --digest sha256:HEX` |
| Which result did each attempt give each required case, and which failing inputs are kept? | `cases [--store PATH] --run RUN_UUID [--case NAME]` |
| Did the candidate break a case under matched conditions? | `attribute [--store PATH] --run RUN_UUID --case NAME [--verifier ID] [--candidate TREE_ID]` |
| Keep the input that made a case fail | `keep-input [--store PATH] --run RUN_UUID --revision REV --attempt ATTEMPT_UUID --case NAME --input FILE --kind concrete\|seed\|replay_token\|reference --generator NAME [--minimized-from sha256:HEX]` |
| Draft a PR comment, issue comment or ticket update for the operator to approve | `external draft [--store PATH] --run RUN_UUID --revision REV --request-id UUID --target pr_comment\|issue_comment\|ticket_update --target-ref REF [--body-file FILE] [--change N --thread KEY --reply fixed\|disputed --evidence COMMIT\|receipt:ATTEMPT\|path:line]` |
| Record where you published an approved draft | `external record-published [--store PATH] --run RUN_UUID --draft DRAFT_UUID --request-id UUID --body-file FILE --url URL` |
| What do a pull request's head, checks, base checks and open threads show? Records nothing | `change status [--repo PATH] --change OWNER/REPO#N` |
| Which pull requests of a stack can merge in order, and what holds each | `change stack [--repo PATH] --change BOTTOM --change NEXT...` |
| Wait until a pull request's checks finish, at most N minutes | `change watch [--repo PATH] --change N [--minutes 30]` |
| The ordered blockers of a pull request and the one next action; records each look in the run | `change next [--repo PATH] [--store PATH] [--run RUN_UUID] --change N` |
| Allow and record the one rerun a failing check gets on a head | `change rerun [--repo PATH] [--store PATH] [--run RUN_UUID] --change N --check NAME` |
| Reproduce what a review thread claims: a reproduction becomes a red criterion | `change claim [--repo PATH] [--store PATH] [--run RUN_UUID] --change N --thread KEY (--attempt ID \| NAME --source FILE [--probe-file LOCAL=PATH] -- COMMAND...)` |
| Files a check printed between evidence markers, such as screenshots | `evidence [--run RUN_UUID] [--attempt ATTEMPT_UUID] --to NEW_DIR` |
| What did the run verify on its latest tree, and what is open, as Markdown | `report [--run RUN_UUID]` |
| What design signals does a change show: co-change missed, new cross-module coupling, scatter, size crossings, scattered conditionals? Records nothing | `quality signals [--repo PATH] [--store PATH] [--run RUN_UUID] [--base REF] [--candidate REF]` |
| Which files usually change with one path, from the history? | `quality coupling PATH [--repo PATH] [--ref REF]` |
| Which principles does the taste standard hold, and which decided pairs does this project's corpus have? | `taste list [--repo PATH]`; `taste show ID [--path PATH]... [--kind KIND]` |
| File a decided pair that no judo arena recorded | `taste record --principle ID --before COMMIT:PATH:LINE --after COMMIT:PATH:LINE --verdict accepted\|rejected --reason TEXT --source judo-outcome\|ruling\|operator-correction [--words AT --run ID] [--applies GLOB]... [--kind KIND]...` |
| Is a judge calibrated on this project's corpus? Prints the pairs in both orders, then scores the returned verdicts | `taste calibrate --judge MODEL [--verdicts -]` |
| What does a judge read for a judo arena, and where do its two orders go? | `taste judge prepare --experiment E`; `taste judge record --experiment E < verdicts.json` |
| Which shapes did two projects on this device decide the same way? | `taste promote` |
| Record the reviewers, approvals and checks the provider shows for the change request | `external approvals [--store PATH] --run RUN_UUID --request-id UUID --change OWNER/REPO#N` |
| What would a commit, the index, the working tree or a patch need before delivery? | `preview [--store PATH] --run RUN_UUID --request-id UUID (--subject TREE_ID \| --staged \| --working-tree [--include PATH]... \| --patch FILE --base TREE_ID)` |

A refusal naming `store upgrade` means the store predates this build: report it and upgrade only when the operator asks. A store under maintenance keeps state changes pending; retry after it ends. A backup passed as `--store` answers reads but never admits or launches work.

`start`, `criterion add`, `check`, `status` and `continue` take the only run bound to this checkout and branch when `--run` is omitted. `check` snapshots the working copy (tracked changes and untracked files Git does not ignore) without touching the index, reuses an unsettled attempt for the same command and tree, and prints the outcome, the end of each output stream, the criteria and the next action. A criterion proved by a check needs the same command to have failed on another tree, unless it is `--existing`; when the policy declares no verifier, `--check NAME` names the documented command you then run under that name.

`status` reports a run's holds, current attempt, lease and `next_action`. The next action comes from the stored run alone, so the same records give the same action. It names who runs it (`agent` or `operator`), the exact `argv`, and the request for standard input. Its request ID derives from the run, its revision and the step, so run the command exactly as written; running it again replays the recorded response. Run `status` or `continue` instead of sleeping or polling. The lease is renewed by every recorded change and reads `expired` after 30 minutes without one. It is advisory and never moves ownership.

`continue` takes the steps the coordinator owns, launch and reconcile, with the request each `next_action` offers, and stops at the first action for the agent or the operator, at a transferred or archived run, or after `--max-transitions` steps. It reports each transition with its request and response, the `stop` reason, and the final `next_action`. It stops with `repeated` when a step leaves the run and its next action as they were, such as a reconcile still pending, rather than retrying. It never waits, approves, resumes, or lifts a checkpoint. Approved runner options come from the run unless you pass them. Each continuation records its steps and stop under `--request-id`: running it again with the same inputs returns the recorded report, finishes an interrupted one within its original bound, and different inputs under the same ID are an error. `history` lists every recorded continuation and `status` shows the last as `last_continuation`.

`continue` resumes the run of this context only: the project, the worktree and the branch. It prints `resume`, read from the store and never from a transcript: the run's slices grouped by the worktree they run in (`done`, `enabled`, `waiting`, `failed`), its hypotheses with their state, the latest decisions, the user's rulings quoted verbatim with their time, the receipts the working tree already has (do not repeat those checks), and the project's other contexts, one line each. A renamed branch keeps its run while the head the run recorded is an ancestor of the branch's head in the same worktree; otherwise the run is listed under `unbound_here` and named with `--run`. With no run bound, or several, `continue` changes nothing and names the candidates.

A hypothesis is closed by the receipts that follow it: `kept` when its criterion's check (the run's checks when none is named) moved toward green or a declared report improved; otherwise `must_resolve`. A `must_resolve` or `open` hypothesis holds delivery until the candidate no longer holds the paths its work changed (`reverted`) or a decision names it with `log --kind decision TEXT --because WHY --hypothesis ID` (`decided`). A ruling is the user's own words: a hook copies the turns that answer a request of Haydn's, and `log --kind ruling --quote-last-user-turn` marks the last turn; the agent never supplies the text.

A candidate that changes a path outside the run's scope, or a review finding not yet settled, keeps delivery pending; `status` names the hold and its commands. Record the scope check with a `reconcile_scope` request, then read `scope-review`: it groups the out-of-scope changes and gives the resolutions for each group, including the operator's `revise-scope` command. Revert only the run's own changes, never the user's existing work. `findings` lists each finding with its criterion; record it as corrected or unresolved with a `dispose_finding` request. Refuting or deferring one is the operator's `dispose-finding`. See [settle scope and review findings](coordinator.md#settle-scope-and-review-findings).

Haydn never writes outside the repository. To comment on a pull request or issue, or to update a ticket, record the exact body with `external draft` (from `--body-file`, or standard input) and show the operator the `external approve` command that `status` lists under `pending_external_writes`. Once it is approved, publish that exact body with your own tools, then run `external record-published` with the same body file and the URL it landed at. Haydn refuses a body whose digest differs from the approved one, and records a draft's publication once: a second record is a `conflict`, so never publish a draft again. A draft that is still pending stays in `status` until its publication is recorded. Haydn refuses a draft whose body or target ref carries a secret, such as a GitHub, Slack or AWS token, a `Bearer` credential, a private key or a high-entropy value assigned to a secret-named key. The rejection names the kinds without repeating the secret. Remove it and draft again. Receipt output and the `handoff` view show such secrets as `[redacted:<kind>]`.

A root policy may require provider approvals before delivery with `[delivery.external_approvals]`: `min_reviewers` assigned reviewers and `min_approvals` distinct reviewers who approved the change request's current head. Run `external approvals` after pushing the candidate and after each review: it records the provider's head, reviewers and approvals against the tree of that head. Only approvals given on that head count; `stale_approvals` names reviewers whose approval is on an older commit. The `external_approvals` requirement reads `provider_approvals_missing` before any observation, `provider_head_differs` when the provider's head carries a different tree than the candidate (push it, then observe again), `reviewers_unassigned`, or `approvals_missing`, which only a reviewer can settle.

`[delivery.external_checks]` requires named checks before delivery, each as `required = [{ name = "test", producer = "github-actions" }]`: `producer` is the app that reports a check run, or `status` for a commit status. It is met only by the latest `external approvals` observation on the candidate's tree: `external_check_failed`, `external_check_pending` and `external_check_missing` say why not, and the `external_approvals` gate mode covers it.

`external approvals` and `change status` read GitLab through `glab` when the `origin` remote is a GitLab project (its host names GitLab), with a merge request named by its number; the rest of this paragraph is about GitHub. They read GitHub through the `gh` CLI, which keeps its own sign-in: haydn never reads or stores a token and writes nothing to GitHub. Name the change request with `--change` as `OWNER/REPO#N`, `#N`, `N` or its pull request URL; it must be in the repository the local `origin` remote names, so a request for another repository is refused. Only reviews from a repository owner, member or collaborator count as approvals. A latest review of `CHANGES_REQUESTED` withdraws a reviewer's approval, and a `COMMENTED` review changes nothing. The provider's head must be a commit in the local repository, so fetch it first. When `gh` cannot answer, the disposition is `provider_unavailable` with a `reason` (`client_missing`, `unauthenticated`, `change_not_named`, `repository_mismatch`, `change_not_found`, `failed` or `malformed`) and a `detail`; nothing is recorded, so the requirement stays unmet. Report the reason to the operator: only they can install `gh` or run `gh auth login`. `doctor` lists `gh` once the policy asks for approvals.

`propose-restriction` records an advisory proposal; see [coordinator requests](coordinator.md#propose-a-restriction). It never changes the run's policy.

`runs list` reports the next step for each run, or `transferred` when another store owns it. Use it to find a run the user names, not to choose one for them. `request show` recovers a lost response by its request ID. Every request input must be strict JSON: no duplicate or unknown members, no trailing data, valid UTF-8, and integers only up to 9007199254740991.

`savepoint` refuses a tree with uncommitted changes (make the `wip:` commit with git first), stores each `--keep` file by digest in Haydn's home, records the resume point and reads it back from the store alone; it fails when a kept file or the next action is missing, and never pushes or opens a pull request. In an unattended run it needs the user's words from a later turn (`--quote-last-user-turn`). `continue` prints the latest one as `resume.savepoint`.

You may pause a run or cancel an attempt whenever the user asks or the work must stop, and report metered usage with `report_usage` ([budgets and deadlines](coordinator.md#budgets-and-deadlines)); these are not operator commands. A pause holds new reservations, proposals, launches and deliveries until the operator continues it; executions already running keep running, so cancel them by attempt. Cancelling a launched attempt needs the runner options it was approved with. Only the operator resumes a pause, with `checkpoint ... continue` on the pause's hold ID; never try to resume it yourself.

A run has one owning store. After `transfer export` the source keeps a read-only copy and refuses every change to the run; continue it in the store that imported it.

`run archive` makes a settled run read-only: `runs list` then reports it as `archived`. The archive catalogues the run record and each attempt's output as artifacts and removes only the containers that carry the attempt's ownership label. `artifact show` reports a payload as `available`, `missing`, `corrupt`, or `expired`; never repair a missing or corrupt payload yourself. `status` lists `undischarged_cleanups` while an execution's resources are neither removed by recovery nor settled by archive.

`artifact prune` reclaims a payload once every run referencing it has been archived for the retention the root policy declares under `[retention] artifact_days` (30 days by default), and retires those runs' request records; a retired request ID is refused rather than run again. A payload referenced by an unarchived or transferred run stays. It is [operator-only](#operator-only-commands).

`attribute` compares a case's baseline and candidate observations under the same binding, runner and declared inputs. One divergent pair is not a regression: follow `needed`, which asks for repeats of both, a missing observation, or a control. `keep-input` keeps only an input from an attempt that reported the case failed. A seed or replay token stays `replay_qualified` only while the verifier runs under the conditions it failed under. A kept input's `reproduction` stays `unverified` until a replay of it (see [coordinator requests](coordinator.md)) finishes under the subject, runner and binding it was kept from; then it is `reproduced` if the case still fails, else `not_reproduced`.

`preview` evaluates a candidate against the run's receipts and policy without running a verifier or writing the checkout, the index or the object store. Each verify check reports `receipt_applicable`, `run_required`, `fresh_execution_required` (policy wants a new execution; the historical attempt is named), or `indeterminate` (an attempt is pending, or the candidate differs from a receipt only at unresolved paths). `verifier_inputs` lists declared inputs that differ from the policy tree, by role and case. The working tree identifies files as `git add` would, so clean filters, `core.autocrlf`, `core.fileMode` and `core.symlinks` apply; untracked paths count only when named with `--include`. An included directory adds its untracked files in sorted order, skipping ignored ones unless the directory itself is ignored. Unmerged, missing or unreadable paths appear under `unresolved`. The subject manifest and patch are catalogued for `artifact show` under a `preview_id` derived from the run and the request ID, so each preview keeps its own and `status` lists them oldest first; repeating a request ID replaces that preview's references. Preview records nothing else and is not evidence for delivery.

## Performance comparisons

| Step | Command |
| --- | --- |
| Declare a comparison before measuring it | `performance protocol [--store PATH] --run RUN_UUID` with the protocol on standard input |
| Publish one measurement set | `performance record [--store PATH] --run RUN_UUID --comparison ID` with the set on standard input |
| Run the measuring verifier on both trees, alternating the sides, and record each set | `performance run [--store PATH] --run RUN_UUID --comparison ID [--variant NAME] [--phase exploratory\|confirmation] [--subject TREE_ID]` |
| Record what limits the measured path, with the artifact of a separate profiling run | `performance limiter [--store PATH] --run RUN_UUID --comparison ID` with `{"statement": LINE, "evidence": {"kind": "artifact", "digest": D} \| {"kind": "attempt", "attempt_id": ID}}` on standard input |
| Assess the comparisons from their published sets | `performance report [--store PATH] --run RUN_UUID [--comparison ID]` |
| Hold delivery until a comparison's sets are Haydn's | `criterion add --id ID --comparison ID STATEMENT` |

Declare the protocol before taking any data: the outcome, workload and arrival model, correctness check, conditions that must match, measures with their population (`succeeded`, or `finished` for succeeded and failed work), criteria, objective (`speed` on a measure, or `maintenance`), an optional equivalence bound, and, for a confirmation, its budget and `on_rejection` rule (`close`, `promote_next` or `repeat`). The protocol also carries `tuning` (one line per side on its configuration, required; the sides must match unless `configuration_compared`), an optional `measuring` verifier and `samples` (default and least 5 per side), `changed_share_bp` (the share of the measured path the change touches), `end_to_end` (a `micro` and an `end_to_end` measure, each over its own named `series` of latencies) and `noisy_load_per_core_bp` (default 5000). A declared protocol never changes; declare a new comparison ID instead. Rates, ratios and interval bounds are basis points, so 10000 means unchanged and 10500 means +5%.

Each measurement set records every submission, success, failure and timeout, one latency per finished item, the conditions it ran under, the correctness evidence, any maintenance obligations, interval estimates against another set, and `tuned_on` for sets whose results guided the variant. Take a set with the repository's own benchmark method; never invent numbers. `performance run` runs the `measuring` verifier through the runner `check` uses, on the run's baseline tree and on the candidate tree, in the order baseline, candidate, baseline, candidate; its standard output is one such set without `id`, `variant`, `role`, `phase`, `protocol_version`, `subject`, `started_ms`, `finished_ms`, `executed_by` or `execution`, which Haydn fills in. It records the load average and core count at each set's start and end, the runner and the container, and marks the set `executed_by: haydn`. A set from `performance record` is marked `executed_by: agent`; one that claims otherwise is refused. A criterion proved by `--comparison` stays unmet (`comparison_unmeasured`, `comparison_agent_executed`) until Haydn ran every set, unless the protocol is a `rough_estimate`. The set is stored as an artifact and indexed in the run; recording the same ID again with other data is refused.

`performance report` computes every fact from the stored sets. Quote it rather than recomputing:

- A latency measure names its population and the timed-out work it excludes; read it beside the outcome-rate criteria.
- A population is `unknown` when submissions fell short of the intended work, and the report then withholds an independent-arrival claim.
- Criteria stay `pending` with a reason: `population_unknown`, `setup_differs`, `interval_spans_limit`, `payload_unavailable`, and others. Repeat with comparable setup or more data; do not resolve a pending criterion by argument.
- `verdict.result` is exactly one of `faster`, `slower`, `no_measurable_difference` or `inconclusive`; an inconclusive verdict lists every reason (`no_limiter`, `past_amdahl_bound`, `missing_counts`, `noisy_sets_only`, `agent_executed`, and `no_estimate`, `setup_differs`, `correctness_unverified`, `criteria_failed`, `tuning_unstated`). A claimed difference with no recorded `limiter` is inconclusive; so is an improvement beyond `speedup_bound` (the most the changed share allows, `1 / (1 - share)`). With Haydn-run sets the interval is the range of the paired ratios, round by round.
- A Haydn-run set is `noisy` when the load per core at its start or end exceeded the limit. This labels the set; it widens nothing.
- `relevance` states the micro change as a share of the end-to-end path, or that relevance was not measured.
- `preferences` apply the declared objective and equivalence bound; `unresolved` means the interval does not settle it.
- `selection` ranks exploratory variants, applies the confirmation budget and rule, lists variants that `needs_fresh_confirmation` after tuning on confirmation data, and states the strongest supported `claim`. Report that claim, and a rough estimate only when the protocol asked for one.

## Operator-only commands

This is the full list. Every command here but `artifact prune` asks for confirmation at an interactive terminal; `artifact prune` does not ask, but it is irreversible, so it is the operator's too. A model must not run them on the operator's behalf, answer their prompts, or pipe input into them. Present the exact command and wait. Any other command, including `pause`, `cancel` and usage reports, is yours to run.

| Decision | Command |
| --- | --- |
| Admit the agent publishing the run's branch and its draft pull request | `publish admit [--run RUN_UUID]` |
| Attest a criterion a person judges, or drop one | `criterion attest --run RUN_UUID --criterion ID --subject TREE_ID --revision REV --request-id UUID`; `criterion drop --run RUN_UUID --criterion ID --revision REV --request-id UUID --reason TEXT` |
| Approve one reserved attempt and its runner | `approve --run RUN_UUID --attempt ATTEMPT_UUID [--standing USES] [--container-client PATH --container-socket PATH --runner-image sha256:ID] [--runtime container\|process\|auto] [--process-path DIRS]` |
| Remember the runner, so approving needs no runner flags | `setup runner [--repo PATH] [--image IMAGE] [--container-client PATH] [--container-socket PATH] [--tool NAME]... [--path DIR]...` |
| Change the run's allowed paths | `revise-scope --run RUN_UUID --revision REV --request-id UUID (--scope PATH... \| --all) --reason TEXT` |
| Change the requested outcome and criteria | `revise-task --run RUN_UUID --revision REV --request-id UUID --outcome TEXT [--criterion TEXT...] --reason TEXT` |
| Move the run to another policy tree; `--adopt-home` adopts the policy files the home has now, recording them as a new commit of the home | `revise-policy --run RUN_UUID --revision REV --request-id UUID --policy-ref REF [--adopt-home] --reason TEXT` |
| Copy the policy, environment and notes a repository still carries into the home, and adopt them; it deletes nothing | `home import [--repo PATH]` |
| Answer a decision on held work | `decide --run RUN_UUID --decision DECISION_UUID --digest SHA256 --option N --request-id UUID` |
| Continue a pause or control a held checkpoint | `checkpoint --run RUN_UUID --hold HOLD_UUID --revision REV --request-id UUID (continue \| withdraw \| step --attempt ATTEMPT_UUID)` |
| Refute or defer a review finding | `dispose-finding --run RUN_UUID --finding FINDING_ID --criterion PATH --revision REV --request-id UUID (refute --reason TEXT (--attempt ATTEMPT_UUID \| --evaluation EVALUATION_UUID) \| defer --reason TEXT --scope TEXT --revisit TEXT)` |
| Adopt a gate class, a project skip rule or a key direction | `gates propose (--class C --glob G... \| [--class C] --pattern RE --reason TEXT --seed LINE \| --direction NAME=up\|down\|truthy) [--run RUN_UUID] [--commits N]` |
| Approve the gate changes that have no approval | `gates approve [--run RUN_UUID] [--effect ID...] [--base REF] [--candidate REF]` |
| Release a review packet | `evaluate prepare --run RUN_UUID --subject TREE_ID --request-id UUID` |
| Qualify a reviewer on a seeded defect | `evaluate qualify-prepare`, then `evaluate qualify-record --run RUN_UUID --request-id UUID --role ROLE --model MODEL --fixture NAME` (exit 1: missed) |
| Attest an independent review | `evaluate record ... --draft FILE --reviewer-session ID --reviewer-evidence LOCATOR` |
| Attest that an adversary's or judge's return came from a fresh context, when no recorded launch of the role answers for it | `interrogate record` or `interrogate verdict` with `--file FILE --reviewer-session ID --reviewer-evidence LOCATOR` |
| Record delivery of a candidate | `deliver --run RUN_UUID --subject TREE_ID --request-id UUID` |
| Approve the exact body of an outward write | `external approve --run RUN_UUID --draft DRAFT_UUID --digest SHA256 --request-id UUID` |
| Put every drafted reply to the user in one confirmation and record a verdict on each (approved, or rejected and kept as a draft), each by its own text | `external approve-group --run RUN_UUID` |
| Hand a run to another store | `transfer export --run RUN_UUID --to-store STORE_ID --to NEW_PATH` |
| Take a run handed to this store | `transfer import --from BUNDLE_PATH` |
| Close a settled run and clean up its containers | `run archive --run RUN_UUID [--container-client PATH --container-socket PATH]` |
| Reclaim payloads and request records past their retention | `artifact prune [--store PATH]` |

`--standing USES` (1 to 100) also approves that many later attempts of the same verifier in the same run, on the same container runner, without another confirmation: such an attempt is reserved already `approved` and `status` names its `standing_approval` and the uses left. It ends when the verifier, policy tree, run paths or task change; a paused run uses none; a host process never gets one. `revoke-standing --run RUN_UUID` withdraws every one of them. It only narrows authority, so you may run it.

`setup runner` writes the `[runner]` table of the operator's user config (`~/.config/haydn/config.toml`): the container client, socket and image ID, and the directories a host process searches before the system ones (`--tool npm` saves where `npm` is on the operator's `PATH`). `--repo` limits the image and directories to one repository. Flags on `approve` override it.

## Automatic decisions

`continue` approves a reserved attempt for a container runner and records a delivery that meets its policy, without a confirmation. It builds the runner from the `Containerfile` (or `Dockerfile`) in the project's home, with the first of docker or podman that answers, ([environment](environment.md)), or uses the image of `setup runner`. A host process is always approved by the operator. Delivery waits for the operator when the home's policy or environment files differ from the ones the run pinned. Either decision becomes manual with `approval = "manual"` under the root `[verification]` table, `confirmation = "manual"` under `[delivery]`, or `approval` or `delivery = "manual"` under `[automation]` in the operator's user config.

Design signals are findings: only a size crossing holds delivery, until `log --kind decision` names the path. Thresholds are the policy's `[design]` table (`window`, `bulk_commit_files`, `min_support`, `min_confidence`, `module_depth`, `size_threshold`, `size_growth_percent`, `scattered_units`, `decision_score`, `calibration_agreement`, `calibration_min_entries`). The taste corpus, the calibrations and the operator's promoted entries live in Haydn's state directory under `taste/`, keyed by project, never in the repository. A lever tagged `level = "architecture"` is an architecture rule.

## Gates and host hooks

The root `policy.toml` of the project's home sets each delivery gate under `[gates]` (`verification`, `generated`, `findings`, `scope`, `review`, `budgets`, `external_approvals`) to `error` (the default; it blocks), `warning` (reported in `gate_warnings`, preview and deliver, never blocking) or `off`. A `[[gates.verifiers]]` entry (`verifier`, `mode`) sets one verifier's mode; otherwise the class mode applies. A nested policy may only tighten a gate. `deliver` records each warning it passed in `delivery_waivers`; report them.

A run is bound to the checkout and branch it opened in; open it on a branch of its own, and on the default branch run `git switch -c task/NAME` first. A run that did open on the default branch may still switch that checkout to a branch of its own: that is not drift and clears `default_branch`, so do not wave it through at delivery. From any other branch, leaving it (another branch or a detached head) reports `branch_changed`; switch back. The `worktree` gate (default `warning`) covers work on another branch, in another checkout of the repository, or on its default branch; `status` lists it under `worktree`. At `error` it holds delivery, and the pre-tool-use hook denies edits and commits made outside the bound checkout and branch.

The plugin installs host hooks that run `hook stop`, `hook pre-tool-use` and, where the host has it, `hook session-start` with the host's hook JSON on standard input. A stop is held while an `error` gate you can act on is unmet, and the reason names the next action: take it rather than stopping. When the root `[hooks]` table sets `scope_edits` or `undelivered_commits`, an edit outside the run's scope or a `git commit`/`git push` of an undelivered candidate is denied. The guard for commands that destroy work is always on in a Git checkout, with or without a run: a forced push, a remote branch deletion, `git worktree remove --force` and removing the checkout or the home directory are denied; `git reset --hard`, `git clean -f`, `git checkout -- PATH` or `git restore`, `git stash drop` or `clear`, `git branch -D` and a recursive `rm` are decided from the tree, allowed when the checkout holds nothing they would lose (uncommitted changes, untracked files, commits no other ref reaches) and otherwise put to the user (denied where a run bound to the checkout always denied them). Only scratch is exempt: a path from `mktemp` in the same command or under the system temporary directory. Outside every checkout nothing can be recovered from Git, so any other removal there asks too (move it to scratch instead); a variable Haydn cannot resolve is not scratch, and a removal whose path starts with a variable that may be empty and is not guarded (`rm -rf "$DIR/"` against `"${DIR:?}/"`) is denied in every mode, as is the question for `xargs rm` without `-r`. In a run `destructive_commands = false` is the operator's switch for it, and a run in unattended mode turns every question into a denial that names a safe alternative (`git stash push -u`, `git branch BACKUP`, a move to scratch). In the checkout and branch a run is bound to, `publish_admission` (on by default) denies a push or a `gh pr` change the operator has not admitted with `publish admit`; marking ready, merging, closing and reopening are always denied. Commands that reach beyond the checkout (dropping tables, deleting cloud resources or clusters, tearing down infrastructure, publishing a package or release) are put to the user to confirm where the host can ask, and denied where it cannot. `deny_commands = [{ command = "WORDS", reason = "WHAT INSTEAD" }]` adds commands the repository forbids, matched by their leading words (wrappers such as `sudo` or `env` are seen through). Both read the command's words, so they catch slips and are no security boundary. In a run marked unattended, a stop with an unmet criterion is held once per turn with the next action, unless the next step is the user's (approval, draft reply, merge, conflict, operator hold, waiver), which passes with a `systemMessage`. After `plateau_rounds` flat rounds (default 3, 2 to 50) the hook says to attack the premise and never relax a criterion. An edit outside a declared scope is allowed, but delivery lists `side_fix:PATH` until each path has its own assignment, a scope revision or a revert. Without a store, an active run or `[hooks] enabled`, every hook allows. Never work around a denial; report it.

At session start the hook also says what is open: the one run bound to this checkout and branch, with its next action, to continue; otherwise the open runs, for the user to choose; or, in a repository that declares verifiers and has no open run, that a task that changes files starts one. A run is bound only on a branch other than the default one.

The root `[output]` table sets `budget_bytes` (512 to 1048576, default 4096: a document larger than this is also kept by digest) and `verifier_tail_lines` (1 to 1000, default 40: the lines of a verifier's output `check` shows). The root `[handoff]` table sets `after_compactions` and `after_attempts`. The session-start hook records each context compaction against the active run; one the host reports twice within five seconds counts once. Once either count reaches its limit, `status` reports `handoff` (`reason`, `count`, `limit`, and the `haydn handoff` `argv` once the run has an attempt) and the session-start hook adds the same advice to the session's context: run the handoff and continue in a fresh session from its packet.

## Identities

- A **tree ID** is a 40- or 64-character hex Git tree ID. Resolve a ref once with `git rev-parse REF^{tree}`, then use the tree ID so every later fact refers to the same content.
- A **run ID** names one engineering run in the store. Keep it for the whole task.
- A **request ID** is a fresh UUID for every state change. Reuse it with the identical payload only to recover a lost response.
- A **revision** is the run's current revision string. Read it from the latest `inspect` before a state change.
- The **store** defaults to `~/.local/state/haydn`. Pass `--store` whenever the run used another path.

## Errors

- A refusal is evidence. Report it with the command, do not retry with altered inputs to get a different answer, and do not substitute your own judgment for the refused fact.
- `conflict`, `stale`, or a revision mismatch means the run moved. Inspect again and decide from the new state.
- An unsupported language or missing provider is a coverage gap. Report it as such.
