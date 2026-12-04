---
name: principle-research-first
description: Apply before acting or choosing a library or approach: the repository first, then primary sources; record each finding with its source.
user-invocable: false
---

# Research first

Before acting, and especially before changing code, find everything that can change the choice: pull requests, git history, comments, documents, the web. The repository's code, tests, history and decisions come first, then the primary source for external behavior. Use your own tools; Haydn wraps none of them.

**Why:** the repository often decided this already, and a blog post describes some other version under some other conditions.

**How:**
- Load `haydn:recall` for earlier runs and notes, then `haydn:research` for primary sources.
- Record each finding: `haydn log --kind finding "TEXT" --source SRC`. SRC is a pull request (`owner/repo#N`), a commit, a URL or `path:line`; a commit and a line must exist in the repository, and a finding without a source is refused.
- A bugfix, feature, refactor or perf run holds delivery until a finding with a source was recorded before its first edit. A oneliner is exempt. The first edit without one is reminded.
- `haydn report` lists what was researched, with sources, before what improved.
- Stop once the remaining unknowns would not change the choice.
