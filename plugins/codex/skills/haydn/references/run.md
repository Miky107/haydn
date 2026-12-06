# Working with a run

## Resume a run

Follow the run playbook (`playbook.md`) from start to delivery.

1. The commands below use the only run bound to this checkout and branch; pass `--run RUN_UUID` for another. Take that ID from the user or from the latest output. If it is ambiguous, ask. Do not pick the most recent run on your own; `scripts/haydn runs list` shows the runs a store holds so the user can choose. Use `--store FILE.sqlite3` if the run used a non-default store; a new store must be a `.sqlite3` file.
2. Run `scripts/haydn status`, or `scripts/haydn continue` to take the run's own launch and reconcile steps first. Follow its `next_action` as described below.
3. For one exact candidate tree, `scripts/haydn handoff --repo . --run RUN_UUID --subject TREE_ID` adds context: recorded verifications, evaluations, delivery status, scope revision, and outstanding attempts. Each receipt names the tree it applies to. A receipt for another tree is not evidence for this one. `scripts/haydn preview --run RUN_UUID --request-id UUID --working-tree` (or `--staged`, `--subject TREE_ID`, `--patch FILE --base TREE_ID`) shows which checks an uncommitted candidate would still need, without running them.
4. `scripts/haydn request show --request-id UUID` recovers a lost response; `scripts/haydn artifact show --digest sha256:HEX` reads an archived artifact.
5. Report what is still pending as described in [Report status to people](#report-status-to-people). Keep the run ID, candidate tree and evidence IDs for the next agent or a handoff.

## Report status to people

Write a status for a person as one line that says the state, what is missing, and who acts next, followed by at most five bullets. Leave out internal identifiers such as run, attempt, request and evidence UUIDs and raw shas; name the candidate by its branch or change instead. Give the identifiers only to another agent, or when the person asks for them.

Never call a candidate green, passing or verified without naming the exact tree and the command that ran on it, or the receipt that records it. A run on another tree, a local run, or an earlier answer is not that evidence; say that the check is pending instead.

## Never wait by sleeping

When you would wait for a run to move on, never sleep, sleep in a loop, poll on a timer, or use `watch`. Run `scripts/haydn continue` or `scripts/haydn status`, and follow the `next_action`:

- `actor: agent`: run `argv` with `stdin` as the request, exactly as written. Its request ID is already filled in; replace only an upper-case placeholder such as `VERIFIER_ID` with the value it names.
- `actor: operator`: the command needs the user's confirmation. Run it yourself and put its request to the user in the chat (`cli.md#commands-the-user-confirms`). Then run `status` again.
- `transferred`: continue in the store that owns the run.
- `archived`: the run is read-only; report it and take no further step.

`continue` launches and reconciles on its own, at most N steps, and stops at the first action that needs you or the user. Its `stop` says why. `repeated` means a step changed nothing, such as an observation still pending: report it and run `continue` again later; never retry in a loop. `continue` never approves, resumes, or lifts a checkpoint.

`status` reports the same next action for the same records. Its `lease` is advisory: an `expired` lease means no change was recorded for a while. Report it; it does not stop you.

## Commands the user confirms

The command reference (`cli.md#commands-the-user-confirms`) lists them. Run them yourself, never answer their prompts or pipe input into them. Where the host reports the user's answers, the first run refuses with an `ap-` request: put it, with its "What it authorizes:" summary, to the user in the chat, then run the same command again. Where it does not, the refusal says so: tell the user and stop. If `command -v haydn` is missing or `haydn --version` does not report this plugin's version, replace the leading `haydn` with the absolute path of this skill's `scripts/haydn`. Keep `--store` if the run uses one.

You may still `pause` a run, `cancel` an attempt, read `history`, and report usage with `report_usage` yourself. Assign parallel work with `assign`, `integrate` its commit, and `retire_assignment` when `status` reports `assignment_held` (parallel assignments (`coordinator.md#parallel-assignments`)).

## Comment or update a ticket only through a draft

Before you post a pull request comment, an issue comment or a ticket update, record its exact body with `scripts/haydn external draft` and run the `external approve` command that `status` lists, or `external approve-group` to approve every reply in one confirmation (`haydn:ship`); the user decides in the chat. Publish only after approval, with your own tools and the exact approved body, then record the URL with `external record-published` (the command reference (`cli.md#run-state`)). Never publish a draft twice. Never put a credential in a draft: haydn refuses it. When the policy requires provider approvals, run `external approvals --change OWNER/REPO#N` after you push the candidate and after each review; only approvals on the current head count. It reads GitHub through `gh`; on `provider_unavailable`, tell the user the `reason` instead of retrying.

## Propose a restriction for a recurring error

When the same error recurs, propose the restriction that would prevent it with `scripts/haydn propose-restriction` (coordinator requests (`coordinator.md#propose-a-restriction`)). The proposal is advisory. Adopt it with `revise-policy` for its candidate policy; the user confirms in the chat.
