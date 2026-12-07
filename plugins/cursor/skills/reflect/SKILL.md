---
name: reflect
description: "Use at the end of a run, after the user corrects you, or to reflect. Turn what went wrong into improvements Haydn records."
---

# Reflect on a run

Done when every candidate has a verdict and each accepted proposal applied. `scripts/haydn` is in this skill's directory.

1. **List the candidates**: `scripts/haydn reflect`. They come from the run's events and journal, never from a transcript, each with evidence pointers and one destination: `prevent` (a check could enforce it), `trigger` (a skill should have fired), `playbook` (judgment about this codebase), `operator_memory` (the same lesson met in two projects).
2. **Mine a transcript** only through a subagent of your own, and record what it finds with `scripts/haydn reflect add --kind correction|skill|failure --source transcript:SESSION_ID TEXT`. Haydn labels it unverified; the user sees that.
3. **Judge each candidate.** Keep what would still hold in six months and change what a future agent does. Reject a one-off with the reason. Backlog what a check could enforce once someone writes it.
4. **Write one proposal file per kept candidate**, then `scripts/haydn reflect record ID --verdict accept --reason WHY --proposal FILE` (`--verdict reject|backlog` need no file):
   - `trigger`: `query = "what a user would say"`, and `skill = "NAME"` when the candidate names none.
   - `prevent`: `text = "the rule"`; add `level` and `check` for a rule a check enforces, or neither for a rule written down until one does; `fault_from = "COMMIT"` when a commit shows the mistake.
   - `playbook`: frontmatter `extends:` and `when:`, then changes such as `- **After** "words of a step" text`.
   - `operator_memory`: no file; the lesson crosses as it recurred.
5. **Apply**: `scripts/haydn reflect apply` prints Accepted, Rejected and Backlog and writes each accepted proposal.

Haydn writes only to its home and the run: proposed rules (adopt them with `scripts/haydn rules list`), project playbooks, lessons for the operator's memory and trigger patches for the Haydn maintainer. It never edits the repository or an installed plugin. A rejected or backlogged proposal stays unwritten.
