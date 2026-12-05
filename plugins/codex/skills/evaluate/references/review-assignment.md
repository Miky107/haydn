# Independent review of a released packet

An independent review is a review written from a pinned packet by someone who has not seen the implementer's reasoning. Haydn releases the packet, validates the returned review against the packet's sources, and records it. Haydn does not know who wrote the review. Independence is a fact that the operator attests to, not something Haydn infers.

## 1. Release the packet

The operator selects the run and the exact candidate tree and releases the packet from a local interactive terminal. Use the same store as the run.

```sh
scripts/haydn evaluate prepare --run RUN_UUID --subject CANDIDATE_TREE --request-id REQUEST_UUID
```

The packet carries a `brief` line with its sha256. Pass the packet to the reviewer verbatim and set `model` on the launch: `evaluate record` accepts a review whose launch event carries that hash as independent, and marks any other `not independent: brief altered or missing`. A re-review round (`round`, `previous`, `fix_changes`) marks every previous finding; `evaluate record` prints the round's `protocol` with its blocking findings, notes, cannot-verify items and next step. Rounds 4 and 5 need the operator's `continue`.

A reviewer role is qualified once per role, model and role files: `evaluate qualify-prepare` prints a packet with a seeded defect, and `evaluate qualify-record --run RUN_UUID --request-id UUID --role ROLE --model MODEL --fixture NAME < return.json` exits 1 when the reviewer missed it. An unqualified reviewer's empty review is not approval.

The output contains an `assignment` object with an `assignment_id`, the pinned baseline and candidate trees, the scope, the approved criteria, the sources, and a `review_schema`.

When the run has driver levers (`haydn:drive`), the packet also carries `features`: each feature's expected end state, the driver's receipt and its captured evidence with digests. The reviewer returns one `verdicts` entry per feature in `review`. A driver's criterion is met only when its receipt passes and an attested review says `matches` for the very evidence it judged; new evidence needs a new packet.

## 2. Hand the packet to a fresh reviewer

Start a reviewer that has none of the current conversation:

- Use the host's subagent feature with the packaged `haydn-reviewer` role when the host loads it. Otherwise start a general-purpose subagent and give it the role text from reviewer.md (`reviewer.md`).
- Give it the `assignment` object and nothing else. Do not include the implementer's report, plan, diff summary, or opinions.
- Limit it to reading. It must not edit files or run commands that change the repository.

When the host cannot start a fresh, read-only context, say so. The review can still be recorded, but only as an ordinary review.

## 3. Record the return

The reviewer returns one JSON object:

```json
{"schema_version":1,"assignment_id":"ASSIGNMENT_UUID","review":{"findings":[],"coverage_gaps":[]}}
```

Record it as an ordinary review by passing it on standard input:

```sh
scripts/haydn evaluate record --run RUN_UUID --request-id NEW_REQUEST_UUID < return.json
```

Record it with an attestation only when the operator can point to the actual reviewer session and evidence of what it received. Save the return to a file and run the command in an interactive terminal, where the operator confirms the attestation:

```sh
scripts/haydn evaluate record --run RUN_UUID --request-id NEW_REQUEST_UUID --draft return.json \
  --reviewer-session SESSION_ID --reviewer-evidence EVIDENCE_LOCATOR [--reviewer-ref ROLE_DIGEST]
```

- `--reviewer-session` is an opaque identifier of the session that wrote the review, such as the subagent's session or transcript ID.
- `--reviewer-evidence` locates the evidence of its inputs and tools, such as a transcript path.
- `--reviewer-ref` is an optional label, for example the SHA-256 of the role file. Haydn records it and never interprets it.

An ordinary review records `independence: unverified`. A policy that requires an independent review keeps delivery blocked with `review_independence_unverified` until an attested review is recorded. Never claim independence because a role name was used.

## 4. Recover and compare

- Use a fresh request ID for every new release or record. Replay the same request ID and payload to recover a lost response.
- A packet whose release response was lost can be released again as a new assignment.
- A scope revision retires pending assignments.
- Inspect the run with `verification_subject` set to the candidate to read the recorded review. Compare it with the implementer's evidence only after it is recorded.
