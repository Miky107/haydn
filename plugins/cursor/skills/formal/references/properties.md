# Declared properties, counterexamples and the chart

A formal lever names the rules it checks, prints a report Haydn reads, and prints what the reader needs to see. Haydn knows the report formats, not the tool or the language behind them.

## Declare

```toml
[[verifications]]
id = "retry"
stage = "verify"
argv = ["/bin/sh", ".haydn/levers/retry/check.sh"]
criterion = "CONTRIBUTING.md"
report = { format = "junit" }                      # or "sarif", or "metrics"
lever = { kind = "formal", covers = ["src/retry/**"], properties = ["no-lost-update", "retry-terminates"], chart = "states.mmd" }
```

A property name is letters, digits, `.`, `-` and `_`. Its one-line statement, in the reader's words, is the text of the criterion that holds delivery on it.

## One status per property

| Format | held | broken | unchecked |
| --- | --- | --- | --- |
| JUnit | a `testcase` named for it passed | it failed or errored | skipped, or no testcase names it |
| SARIF | its rule is listed in `tool.driver.rules` and has no result | a result carries its `ruleId` | a result of kind `open`, `review` or `notApplicable`, an unfinished run, a disabled rule, or no rule |
| metrics | a unit whose last `symbol` is the name scores 0 | it scores 1 | any other score, or no unit |

The report is stdout. A property the report leaves out is unchecked, never held, so a lever that stops checking something cannot look green. A bounded run that stopped early prints the properties it did not finish as skipped (JUnit), `open` (SARIF) or 2 (metrics): "rules not checked" in the report.

## Counterexample and chart

Write both to files in the model's own tool, then print them on stderr, base64, between markers; stdout stays a report:

```text
HAYDN-EVIDENCE-BEGIN retry-terminates.counterexample
<base64 of the path of states, in whatever text the tool prints>
HAYDN-EVIDENCE-END
HAYDN-EVIDENCE-BEGIN states.mmd
<base64 of the chart>
HAYDN-EVIDENCE-END
```

Haydn does not parse either. `PROPERTY.counterexample` is the name it looks for; the chart has the name `chart` declares. Mermaid, plain text or an image all work. `haydn evidence --attempt ATTEMPT --to DIR` writes them out.

## What the reader gets

You write the labels and the drawing; the tool computes the states, the edges and the violations. Draw the states in the reader's words, mark each state that breaks a rule, and give the shortest path to each violation. A rule is an invariant the reader agreed to: if the tool says it fails, the chart shows where, and the rule is not weakened to make it hold.

## A counterexample is a code test

When a property is broken, `haydn check` adds a criterion `the code reproduces counterexample DIGEST of NAME`. It stays red until a verifier that runs the real code, not the model, fails on the baseline and passes on the fix:

```sh
scripts/haydn criterion bind --id cex-retry-retry-terminates-0123456789ab --check retry-code-test
```

If the property turns green and only the lever's own files changed, the criterion reads `counterexample_model_only` until a logged decision names the property and says why the model was wrong.
