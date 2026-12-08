## Haydn

This repository uses Haydn for engineering facts. When a question has an
answer Haydn can compute, run the command and use its JSON instead of
inferring the answer. `haydn` must be on `PATH`; see the Haydn README.

- Start with `haydn version --json`. It lists every command this build
  supports, the schemas of its structured inputs, and the schemas of the
  read commands' outputs. `haydn COMMAND --help` gives the arguments, and
  `haydn schema NAME` gives one schema.
- Rules, verifiers, and instruction sources that apply to a change:
  `haydn discover --repo . --policy-ref REF --instruction-file AGENTS.md`.
- Pin a ref to its Git tree ID with `git rev-parse REF^{tree}`, and use
  tree IDs, not refs, in later commands. Read exact source on a tree with
  `git show TREE_ID:PATH`, and see what changed with `git diff --stat
  TREE_ID TREE_ID`.
- What the team noted about the code: `haydn notes --repo . --path PATH`.
- To wait for a run, never sleep, poll or `watch`: run `haydn continue --run
  RUN_UUID --request-id NEW_UUID --max-transitions N` or `haydn status
  --run RUN_UUID`, and
  follow its `next_action`.
- Before reporting review findings, check every cited location with
  `haydn validate-review --repo . --base TREE_ID --candidate TREE_ID`,
  passing the draft on standard input.

- A recurring error: propose a restriction with `haydn propose-restriction`
  and list proposals with `haydn restrictions`. A proposal is advisory;
  adopt it with `revise-policy`.

Report a status to a person as one line (state, what is missing, who
acts), then only the points they need, in plain words: no IDs, commands, receipts
or Haydn's internal names unless they ask. Never call a change green or
passing unless a receipt records the check passing on that exact tree.

Every command prints one JSON document, concise by default; `--full`
or `artifact show --digest` gives the rest. A refusal is evidence: report it
with its message, and do not retry with different inputs to get past it.

Every operator command (`approve`, `deliver`, `revise-policy` and the others
`haydn COMMAND --help` lists) is yours to run, and it applies: Haydn asks the
user nothing and never has you ask them to approve, confirm or run anything.
A change that weakens how the work is judged (a dropped criterion, a waiver, a
relaxed gate) applies too; the report names each with its reason, and a run
with one is never plain "verified". Marking a change ready, merging, closing
and reopening are the user's: leave the change a draft and say so in the
report. `artifact prune` cannot be undone: run it only when the user asks.
