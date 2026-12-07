---
name: lever
description: "Use when you would repeat a check by hand or no tool verifies a behavior. Build an instrument, register it as a verifier, qualify it with a seeded fault."
---

# Build the lever

A lever is an instrument you build instead of working by hand: a check script, an app driver (`haydn:drive`), a formal model (`haydn:formal`). A codemod or generator that makes the change itself is product code: commit it like any code. It is not a lever. `scripts/haydn` is in this skill's directory.

1. **Say what it must catch**, as one behavior. If a tool the repository declares already measures it, use that (`haydn:measure`).
2. **Write it under `levers/ID/` in the project's home** (`scripts/haydn home` prints it; the run sees the files as `.haydn/levers/ID/`), never in the repository. Everything there counts as covered. When its output is a measurement, print a report in a supported format (metrics, SARIF or JUnit).
3. **Register it** as a `[[verifications]]` entry of the home's `policy.toml` with `lever = { kind = "check", covers = ["src/**"] }`. `kind` is `check`, `driver` or `formal`; `covers` lists the repository paths whose behavior it verifies. Adopt the policy change with `revise-policy`.
4. **Run it**: `scripts/haydn check ID`. The `lever` section names what it covers and whether its qualification holds for those bytes.
5. **Qualify it**: write a patch that breaks one thing the lever verifies, then `scripts/haydn check ID --fault PATCH`. It must fail, or regress its report; "the instrument did not detect the seeded fault" qualifies nothing. A patch is applied to a copy, never to your tree. One patch per property.
6. **Hold delivery on it**: `scripts/haydn criterion add --id ID --check LEVER "behavior"`.
7. **Keep it fresh.** When a candidate changes a covered path or the lever's own files, the criterion reads `lever_stale`: run the same `--fault` command again. There is no sync pass. `lever_unqualified` means it was never qualified in this form.

A lever you did not qualify is a claim, not an instrument ([test-can-fail](references/principles.md#test-can-fail)). Report the receipts, and say which behaviors no lever covers.
