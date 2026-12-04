# The taste standard

Version 1. Haydn reads `taste.toml`; this page says how to use it. Taste is a standard a codebase adapts, not a score: a judge answers each question below about a change, deterministic signals back it where one exists, and the project's own decided pairs override a principle where they apply.

| Id | Principle | Source | Proxy | Judge question |
| --- | --- | --- | --- | --- |
| `special-cases` | Special cases become the normal case | [Torvalds, TED 2016](https://www.ted.com/talks/linus_torvalds_the_mind_behind_linux) | decision-count delta, scattered conditionals | Is there a formulation where this branch disappears? |
| `deep-modules` | Deep modules; no information leakage | [Ousterhout, A Philosophy of Software Design](https://web.stanford.edu/~ouster/cgi-bin/book.php) | cross-module coupling, co-change missed | Does one design decision live in more than one module? Is the interface simpler than the implementation? |
| `simple-design` | Passes tests, reveals intention, no duplication, fewest elements, in that order | [Beck, via Fowler](https://martinfowler.com/bliki/BeckDesignRules.html) | checks, clone reports, unit count | Does a name hide what happens? Is any element unneeded? |
| `not-complected` | Concerns are not braided together | [Hickey, Simple Made Easy](https://www.infoq.com/presentations/Simple-Made-Easy/) | change scatter, coupling | Which concerns must a reader hold at once here? |
| `fits-codebase` | Design first; no over-engineering; consistent with the codebase unless that worsens its health | [Google eng-practices](https://google.github.io/eng-practices/review/reviewer/looking-for.html) | a new abstraction with a single consumer | Is this more general than any present consumer needs? Does it follow how this codebase already does it? |
| `no-trash` | No tautologies, dead branches or redundant conditions | [Mutation testing](https://doi.org/10.1016/bs.adcom.2018.03.015) | surviving or equivalent mutants on changed lines, SARIF | Does any line have no observable effect? |
| `right-place` | The code lives with its owner | [Logical coupling](https://doi.org/10.1109/ICSM.1998.738508) | co-change missed | Would the next change to this rule find it here? |

## Precedence

A corpus entry (`haydn taste list`) overrides the standard inside its applicability: its globs and work kinds. Outside it the standard holds. `haydn taste show PRINCIPLE --path P` says which applies.

## Quality never blocks alone

A taste verdict is a finding. It blocks only when a gate backs it: a bar, the ratchet, a qualified lever. Correctness and security findings go through `interrogate`.
