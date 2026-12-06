---
name: drive
description: "Use when a criterion needs the running app driven feature by feature. Build a driver that launches it, drives each feature and captures evidence to judge."
---

# Drive the application

A driver is a lever (`haydn:lever`, `kind = "driver"`) that runs the app as a user would. Its exit status is a receipt, not the verdict: an independent reviewer judges the evidence it captures. Container details: [application checks](references/app-checks.md).

## The five parts

Write them under `levers/ID/` in the project's home (`scripts/haydn home`; the run sees them as `.haydn/levers/ID/`):

- **launch**: reaches a usable state from empty data, and says how readiness is detected (a request that answers, a line printed), never a sleep.
- **doctor**: read-only. Says whether this instance is worth driving (right data, reachable, not already broken) before anything is driven.
- **drive**: one entry per feature, each a check of its own, so receipts exist per feature.
- **evidence**: screenshots, transcripts and response bodies printed between `HAYDN-EVIDENCE-BEGIN NAME` and `HAYDN-EVIDENCE-END` as base64; keep them small and show what a user sees.
- **cleanup**: kills only what launch started, and keeps the evidence.

## The feature map

Declare each feature as its own verifier:

```toml
lever = { kind = "driver", covers = ["src/**"], feature = { reach = "open /settings", drive = "toggle dark mode", expect = "the page is dark and the toggle reads On" } }
```

`reach` is how a user gets there, `drive` how the driver operates it, `expect` the observable end state that proves it works.

## Verify it

1. `scripts/haydn check ID`. Then qualify it: `check ID --fault PATCH`, a patch that breaks that one feature; the driver must detect it.
2. Release the packet (`haydn:evaluate`). It carries each feature's `expect`, the receipt and the evidence. A reviewer independent of you returns a `verdicts` entry per feature: `matches`, `does_not_match` or `cannot_tell`.
3. The criterion is met only when the receipt passes and the verdict says `matches`. Exit 0 over an error screen is unmet, and `haydn report` shows both.

Never claim to have seen a screen the evidence does not hold. When a verdict is `cannot_tell`, capture what would settle it and drive again.
