# Portable receipts

A portable receipt is one JSON document that records what a run verified or delivered. Anyone with a clone of the repository can check it without the run store.

## Export

`receipt export --run RUN_UUID [--attempt ATTEMPT | --delivery] [--signing-key KEY | --unsigned] [--store PATH]`

- With no selector, it writes the latest settled attempt.
- `--attempt` takes an attempt UUID or its 1-based position in the run. An attempt that has not settled has no receipt, so the command refuses it.
- `--delivery` writes the run's latest recorded delivery with every attempt it cites.
- `--signing-key` and `--unsigned` choose whether and how to sign; see [Signing](#signing).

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

`digest` covers `format`, `schema_version` and `body` in canonical form. The `signature`, when there is one, sits beside them and is not part of the digest: it signs the digest.

## Verify

`receipt verify FILE [--repo PATH] [--allowed-signers FILE]`

It needs no store, and `--repo` defaults to the current directory. It prints `schema receipt-verify-output` and exits 0 whatever the verdict. Each reason names the check that set it.

| Verdict | Meaning |
| --- | --- |
| `valid` | Every digest matches, the repository has every cited tree, the candidate is the HEAD tree or the staged index, and any signature that was checked is trusted. |
| `stale_subject` | The receipt is intact and the trees exist, but the candidate is no longer the HEAD tree or the index. |
| `unverifiable` | The receipt cannot be checked here. The file may not be a receipt or may use another format version. The repository may not open or may lack a cited tree. A trusted signature may have been required of an unsigned receipt. The allowed-signers file may be unreadable, or `ssh-keygen` may not run. |
| `untrusted_signer` | The signature is genuine, but no key in the allowed signers made it. |
| `invalid_signature` | The signature does not verify over the receipt's digest, or it was not made by the key it names. |
| `tampered` | The body, an output or a cited attempt does not match its digest, or a delivery cites an attempt with another candidate. |

The output also reports `signature`, the status of the signature check, and `principal`, the allowed-signers name that matched (null unless `signature` is `trusted`).

| `signature` | Meaning |
| --- | --- |
| `unsigned` | The receipt has no signature. It still verifies, unless a trusted signature was required. |
| `unchecked` | The receipt is signed, but no trusted signers were given, so the signature was not checked. The verdict can be `valid`; the reasons say the signature was not checked. |
| `trusted` | A key in the allowed signers made the signature. `principal` names it. |
| `untrusted` | The signature is genuine, but its key is not allowed. |
| `invalid` | The signature fails. |

The output also reports `isolation`: the weakest isolation among the receipt's attempts. An attempt that records no isolation, as in receipts exported before it was recorded, adds a `valid` reason and leaves `isolation` absent. An attempt that claims `container` while its runner names no image is `tampered`.

When several checks fail, the worst verdict wins. From worst to least bad: `tampered`, `invalid_signature`, `untrusted_signer`, `unverifiable`, `stale_subject`. Subject checks run only when the receipt is intact.

Trust comes from the operator, never from the receipt or the repository:
- `--allowed-signers FILE` trusts the keys in that file and refuses an unsigned receipt (`unverifiable`).
- Without the flag, the `allowed_signers` of the user config is used. An unsigned receipt then still verifies, with `signature` `unsigned`, because the operator did not require a signature.
- With neither, a signed receipt is `valid` with `signature` `unchecked`. Do not read that as trusted.

## Signing

Signing is optional. A signed receipt carries a `signature` with a `signer` label, `ssh:SHA256:<fingerprint>`, and a `value`, an SSH signature (`-----BEGIN SSH SIGNATURE-----`) over the digest string in the `haydn.receipt` namespace. Haydn signs and checks by running `ssh-keygen -Y`, so OpenSSH 8.1 or later must be on the `PATH` of whoever signs or verifies. Haydn needs no other dependency.

Export signs, in order of precedence:
1. `--signing-key KEY` signs with that key.
2. Otherwise the `signing_key` of the user config signs.
3. Otherwise the receipt is unsigned.

`--unsigned` skips the config key and writes an unsigned receipt. It cannot be combined with `--signing-key`.

`KEY` is an OpenSSH private key file. A passphrase-protected key has to be loaded in `ssh-agent`, and `KEY` is then its `.pub` file. Haydn never prompts, so a protected key that the agent does not hold fails the export with the `ssh-keygen` error. Haydn reads the key only to pass its path to `ssh-keygen`: no private key is written to the run store or a receipt, and the receipt holds the signature and the key's fingerprint only. Keep the key out of the repository.

The user config is `$XDG_CONFIG_HOME/haydn/config.toml`, or `~/.config/haydn/config.toml` when `XDG_CONFIG_HOME` is unset. A missing file is an empty config. It lives outside every repository on purpose: a repository cannot name a signing key or declare who is trusted.

```toml
[receipts]
signing_key = "~/.ssh/haydn-receipts"
allowed_signers = "~/.config/haydn/allowed-signers"
```

Paths must be absolute or start with `~/`; a relative path is refused. An unknown key is an error rather than silently ignored.

The allowed-signers file is the OpenSSH format, one key per line: `PRINCIPAL ssh-ed25519 AAAA...`, the same text as the `.pub` file with a principal in front. Add `namespaces="haydn.receipt"` as an option to restrict the key to receipts. `principal` in the verify output is the name on the matching line.

Anyone with the receipt and the public key can check the signature without Haydn. Save the signature `value` to `receipt.sig` and feed the receipt's `digest` string, `sha256:...` with no trailing newline, to `ssh-keygen`:

```sh
printf %s "$DIGEST" | ssh-keygen -Y verify -f allowed-signers -I PRINCIPAL -n haydn.receipt -s receipt.sig
```

This checks only the signature over the digest. `receipt verify` also recomputes the digest from the body and checks the repository.

`--fake-signing-key KEY` on export and verify uses a keyed digest instead. It exists to test the signing port, and anyone with the key can forge it. Never use it for a real receipt.
