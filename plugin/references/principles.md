# Principles

Each section is one engineering principle: apply the one that can change a decision. A repository rule wins. Wherever a section names a `haydn:` skill, that skill is the technique to load.

## state-assumptions

**When:** a request has readings that give different results: choose one, record it as an assumption, and go on.

When a request admits more than one reading, name the readings before you edit. When the choice is reversible, take the reading the code, tests and documents support best, record it with `haydn log --kind decision "CHOICE" --because "REASON" --instead "ALTERNATIVE"` (a Haydn command), and go on. Never ask the user about a reversible choice. Push back when a simpler way gives the same result.

Never block on the human while the next action is yours. Operator commands (waivers, `publish admit`, `revise-policy`) are yours to run and apply; the report names any weakening and why. Deploys, deletions and force-pushes follow the host's permissions.

**Why:** an unstated reading is the most expensive mistake, because all the work after it is built on it. A recorded assumption shows which reading you took, so the user can overturn it without the work having waited for them.

**How:** to what precision, which users, what on failure? If the repository answers, cite it. If not, choose, record the assumption with its reason and the alternative, and name it in the report.

## subtract-first

**When:** before adding a file, module, interface or dependency: show no existing owner can do it.

Before you add a file, module, interface or dependency, show that existing code cannot do the job. Remove dead code and duplicate routes the change would otherwise carry.

**Why:** every addition is code someone must read, test and keep consistent; a second route for one rule drifts from the first.

**How:** grep for the rule's names, error messages and data types; read the closest match, its callers and its tests before writing a new one. A structural search (an ast-grep or semgrep rule) finds code of the same shape when names differ. A match is a lead, not proof of shared ownership: requirements that only look alike stay separate.

## one-owner

**When:** a rule already lives somewhere: extend that owner, never add a second.

Find where the decision is already made and extend that owner. A new unit needs a responsibility of its own or a real consumer.

**Why:** two owners of one rule disagree sooner or later, and a fix lands in only one of them.

**How:** search for where the value is computed or checked (grep, the host's go-to-definition and find-references), not where it is used. Name the owner in your design. If you still add a unit, say what it hides and which dependency it adds.

## name-the-data

**When:** designing a function or type: state the data and invalid states before control flow.

State the types and the invalid states before you write the control flow. Make the wrong call fail at the boundary that claims to prevent it.

**Why:** control flow written before the data is fixed handles states that should not exist and misses ones that do.

**How:** name one wrong call that matters. Check whether existing types or validation already stop it. Compare the smallest representation that does, and add a test that the wrong call is refused (`haydn:red-green`).

## values-then-effects

**When:** logic mixes decisions with reads and writes: decide with values, act at the edge.

Prefer a decision that is repeatable from explicit inputs, with its effects applied by their current owner.

**Why:** a decision tangled with I/O can only be tested by staging the world, and moving it silently changes when reads and writes happen.

**How:** when you move a read or write, check that reads still happen when they must, that the order of effects is kept, and what happens after a failure halfway. Test the decision directly with values; test the edge with the real effect.

## pattern-needs-scenario

**When:** before an abstraction, interface or pattern: name the variation it must support.

Name the variation the abstraction must support, and compare it with the direct solution on the same cases.

**Why:** an abstraction without a real second case costs indirection now for a change that may never come, and usually guesses its shape wrong.

**How:** write the two or three concrete cases. If only one exists, write the direct code. If several exist, show both versions handling them and keep the one a reader follows faster.

## readable-call-site

**When:** extracting or naming a function: judge it from its caller.

Judge an extraction from its caller: does the name say what happens, and can a likely change be made in one place?

**Why:** code is read far more often from its callers than from its own body; an extraction that hides an effect or splits one change across files makes it harder to read.

**How:** read the call site aloud with only the name. If you must open the function to know whether it writes, retries or throws, rename or restructure it. Name the change you expect and count the places it would touch.

## smallest-change

**When:** while editing: every changed line traces to a criterion; revert the rest.

Every group of changed lines traces to a requirement. An unexplained one is reverted or approved.

**Why:** unrelated edits hide the change under review, break things nobody asked to touch and make a failure harder to attribute.

**How:** read `git diff` before each commit and name the criterion behind each hunk. Keep formatting, renames and drive-by fixes out, or put them in their own commit with their own reason.

## preserve-consumers

**When:** changing a published interface, file format or behavior that people outside the repository rely on.

Keep what consumers rely on, including consumers outside the repository. No local caller does not mean no consumer.

**Why:** a published interface, a file format, a CLI flag or a message schema has users you cannot grep.

**How:** load `haydn:impact`: list the observables, run the consumer query and record it, and treat a published interface as used whatever the query says. Keep its promise; a break needs a migration and a recorded decision, with its reason, that the report discloses.

## migrate-then-delete

**When:** replacing a route you own: move every caller, then delete the old one.

When you own both the old and the new route, move every caller and delete the old route in the same change.

**Why:** an old route left "for now" becomes a second owner of the rule ([one-owner](#one-owner)) and keeps attracting new callers.

**How:** find the callers (`haydn:impact`), migrate them, then run the same consumer query and record zero results with `check` before deleting. For a published route, deprecate and migrate instead, and disclose the decision in the report.

## real-artifact

**When:** before saying it works: observe the real artifact, not that it compiles, a mock or your report.

"It compiles", a mock, or your own report is not the observation a criterion asks for.

**Why:** most "done" claims that turn out wrong were true of something nearby: the unit, the mock, the old build.

**How:** run the check that observes what the criterion says, on the candidate, recorded with `check VERIFIER` (`haydn:red-green`). A criterion about an endpoint, command or screen needs an application check (`haydn:environment`), not a unit test.

## test-can-fail

**When:** adding or trusting a test: see it fail for the right reason first.

See a test fail for the expected reason on the baseline, or against a deliberate fault, before you trust it. Never derive the expected value with the code under test.

**Why:** a test that cannot fail reports success whatever the code does.

**How:** follow `haydn:red-green`: the same `check` fails before the change and passes after it. For changed logic, `mutants VERIFIER` breaks each added line; a surviving mutant names logic no case covers.

## never-weaken-checks

**When:** a test, assertion, snapshot, timeout or suppression is loosened to pass.

A deleted or skipped test, a rewritten expectation, a raised timeout or a new suppression is a change to explain, tied to a requirement. It is a last resort: Haydn applies it, discloses it in status, delivery and the report, and the run is no longer plain "verified".

**Why:** weakening the check is the cheapest way to make red turn green, and it removes the evidence the criterion depends on.

**How:** read `git diff BASE -- PATH` for test files, snapshots, expected outputs, fixtures, CI configuration and lint settings. Look for skip markers, loosened assertions, new suppressions and raised limits. Each needs a reason tied to a requirement; for what must stay, check against the old expectation. One that remains goes in the report with its reason.

## explain-the-number

**When:** before quoting a measurement: what limits it, and did it measure the intended work.

Before quoting a number, say what limits it and show that it measured the work you think it did.

**Why:** a fast result that skipped the work, failed early or hit a cache is not a speed-up.

**How:** load `haydn:measure`. Quote numbers only from a recorded `check` or `performance report`, with the conditions, the failures counted, and the claim no stronger than the report allows.

## unknown-is-a-result

**When:** reporting: name what is unverified and the check that would settle it.

Say what is unverified and which check would settle it.

**Why:** a gap reported as a gap can be closed; a gap filled with a plausible answer is found later, by someone else, at a higher cost.

**How:** in the report, list each criterion without a receipt as pending, each claim from reading as inference, and each coverage gap a command reported. Name the observation that would settle each.

## research-first

**When:** before acting or choosing a library or approach: the repository first, then primary sources; record each source.

Before acting, and especially before changing code, find everything that can change the choice: pull requests, git history, comments, documents, the web. The repository's code, tests, history and decisions come first, then the primary source for external behavior. Use your own tools; Haydn wraps none of them.

**Why:** the repository often decided this already, and a blog post describes some other version under some other conditions.

**How:**
- Load `haydn:recall` for earlier runs and notes, then `haydn:research` for primary sources.
- Record each finding: `haydn log --kind finding "TEXT" --source SRC`. SRC is a pull request (`owner/repo#N`), a commit, a URL or `path:line`; a commit and a line must exist in the repository, and a finding without a source is refused.
- A bugfix, feature, refactor or perf run holds delivery until a finding with a source was recorded before its first edit. A oneliner is exempt. The first edit without one is reminded.
- `haydn report` lists what was researched, with sources, before what improved.
- Stop once the remaining unknowns would not change the choice.

## new-fact-per-attempt

**When:** after two failed fixes on one premise: stop and observe the premise.

If two fixes that share one assumption failed, the next action observes that assumption. It is not a third fix.

**Why:** a third attempt on the same premise usually fails for the same reason, and each failure makes the premise feel more certain.

**How:** write down what both attempts assumed. Observe it: a debugger in batch mode, a logpoint, or a test that prints the value, recorded with `check`. For an intermittent case, `attribute` compares candidate and baseline under matched conditions. Only a new fact justifies the next fix.

## fix-at-the-boundary

**When:** a mistake recurs: a type, lint rule or check before a reminder.

Prevent a recurring mistake with a type, a check or a verifier before you add a reminder.

**Why:** a reminder relies on someone reading it at the right moment; a check fails at that moment on its own.

**How:** load `haydn:prevent`. In order: remove the wrong path, make it a type or lint error that names the right route, add a behavior test, and write guidance only for judgment calls.
