---
name: taste
description: Use when a change's design quality is in question: read the design signals, apply the taste standard, file each decided pair in the corpus.
---

# Taste

Taste is a standard, signals and a calibrated judge. Quality findings never block on their own; a gate backs them or they are advice. Correctness and security findings go through `haydn:interrogate`. `scripts/haydn` is in this skill's directory.

## Signals first

`scripts/haydn quality signals` reads Git history and the run's metric receipts, and reports:

- a file that usually changes with another, the other untouched (**co-change missed**);
- a pair of modules history never coupled, now changed together;
- how many files and modules a criterion touched, beside the median for that work kind;
- a file crossing 1000 lines, or growing 10% while over it;
- a decision count raised in three or more units (**scattered conditionals**).

`scripts/haydn quality coupling PATH` lists what moves with one file. Thresholds live in the `[design]` policy table.

A size crossing holds delivery until `scripts/haydn log --kind decision "PATH stays whole" --because "..."` names the path. The rest are findings, not verdicts.

CRAP is judgment only: a flat dispatch is not the complexity it penalizes, and an extracted function owns its inputs.

## The standard

`scripts/haydn taste show PRINCIPLE --path P --kind K` prints a principle as it holds for those paths: special-cases, deep-modules, simple-design, not-complected, fits-codebase, no-trash, right-place. A project entry overrides the standard inside its applicability and nowhere else. Read it before you write.

## The corpus

Each decided pair is evidence of this codebase's taste. Judo outcomes file themselves; file the rest:

```
scripts/haydn taste record --principle ID --before COMMIT:PATH:LINE --after COMMIT:PATH:LINE \
  --verdict accepted|rejected --reason "..." --source ruling --words AT --applies "src/**"
```

`--source` is `ruling`, `operator-correction` or `judo-outcome`. For the first two, `--words` is the instant of the user's ruling in the run, as `continue` shows it; the run keeps the words verbatim.

## Calibrate the judge

A judge is trusted only after it agrees with this project's recorded verdicts: `scripts/haydn taste calibrate --judge MODEL` prints the pairs in both orders, you give them to the judge, and `--verdicts -` scores what it returns. Below 0.8 agreement or six entries, its verdicts are advisory and cannot adopt an arm alone. Haydn never runs the model.

## Architecture rules

A rule such as "the domain imports no adapter" is a lever, not a judgment: write the check (`haydn:lever`) and register it with `lever = { kind = "check", covers = ["domain/**"], level = "architecture" }`. It blocks only through a criterion that names it.

`scripts/haydn taste promote` lifts shapes two projects decided the same way into the operator's memory, paths and identifiers stripped.

To compete a simpler formulation: `haydn:judo`.
