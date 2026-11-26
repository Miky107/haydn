# Portable receipts

A portable receipt is one JSON document that records what a run verified or delivered. Anyone with a clone of the repository can check it without the run store.

## Export

`receipt export --run RUN_UUID [--attempt ATTEMPT | --delivery] [--store PATH]`

- With no selector, it writes the latest settled attempt.
- `--attempt` takes an attempt UUID or its 1-based position in the run. An attempt that has not settled has no receipt, so the command refuses it.
- `--delivery` writes the run's latest recorded delivery with every attempt it cites.

The output is canonical: keys are sorted, there is no whitespace and there are no floats, so exporting the same state twice gives identical bytes. Save standard output to a file, then hand that file on. `schema receipt` describes the document.

A verification receipt holds:
- the run: id, revision, store and repository;
- the attempt: the request ids that reserved and launched it;
- the base, candidate and policy trees, and the task revision;
- the verifier: binding, argv and a digest of the binding;
- the runner: the approved identity, runtime, image and the runner that executed;
- the isolation the approved runner gave the verification, `process` or `container`;
- the result: outcome, exit code and source, and the stdout and stderr text, each with its own digest;
- the clock readings at reservation, approval, launch and settlement.

Haydn redacts secrets from stdout and stderr before it keeps them. GitHub, Slack and AWS access tokens, `Bearer` credentials, PEM private keys and high-entropy values assigned to keys named like a secret, token, password or API key become `[redacted:<kind>]`. The output's `redactions` list counts them by kind, and the digest covers the redacted text.

A delivery receipt adds:
- the delivery request id and the trees it delivered;
- the target and policy refs with the trees observed on them;
- the cited verifier attempts and independent evaluation;
- the time the delivery was recorded.

`digest` covers `format`, `schema_version` and `body` in canonical form.

## Verify

`receipt verify FILE [--repo PATH]`

It needs no store, and `--repo` defaults to the current directory. It prints `schema receipt-verify-output` and exits 0 whatever the verdict. Each reason names the check that set it.

| Verdict | Meaning |
| --- | --- |
| `valid` | Every digest matches, the repository has every cited tree, and the candidate is the HEAD tree or the staged index. |
| `stale_subject` | The receipt is intact and the trees exist, but the candidate is no longer the HEAD tree or the index. |
| `unverifiable` | The receipt cannot be checked here. The file may not be a receipt or may use another format version. The repository may not open or may lack a cited tree. A key may have been given for an unsigned receipt. |
| `tampered` | The body, an output or a cited attempt does not match its digest, a delivery cites an attempt with another candidate, or the signature fails. |

The output also reports `isolation`: the weakest isolation among the receipt's attempts. An attempt that records no isolation, as in receipts exported before it was recorded, adds a `valid` reason and leaves `isolation` absent. An attempt that claims `container` while its runner names no image is `tampered`.

When several checks fail, the worst verdict wins: `tampered` outranks `unverifiable`, which outranks `stale_subject`. Subject checks run only when the receipt is intact.

## Signing

Signing is optional. `--fake-signing-key KEY` on export adds a `signature` over the digest. The same flag on verify checks it. A signed receipt verified without a key stays `valid`, with a reason saying the signature was not checked.

The fake signer is a keyed digest: it tests the signing port, and anyone with the key can forge it. Real key signing is not built in.
