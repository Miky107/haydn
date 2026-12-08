---
name: impact
description: "Use before claiming nothing uses X, or before changing a signature, default, format or output. Record the consumer query; mind published interfaces."
---

# Who relies on this

"No consumers of X" is a query with zero results recorded on the candidate, plus the published-interface caveat. It is never a recollection or a skim. `scripts/haydn` is in this skill's directory.

1. **Name the observables** the change touches: the symbol and its signature, its output or file format, defaults, errors, command-line flags, configuration keys and emitted messages.
2. **Write the query** for each. grep for the name and its string forms (routes, configuration keys, serialized field names, reflection or dynamic dispatch) across the whole repository: tests, documentation, scripts and CI included. When names are not enough, use the host's find-references, or a structural rule (ast-grep, semgrep) that the repository has or that you add.
3. **Record it on the candidate**: run the query through `scripts/haydn check NAME --source FILE -- COMMAND`, or declare it as a verifier, so the claim names the tree and the command. A query that exits non-zero on a hit is a check that the last consumer is gone.
4. **Read each hit**: a real consumer, a test, documentation (an example that must stay true), or noise. Fix or list each one.
5. **Published interfaces**: a public API, package export, command-line interface, file or wire format, or anything another repository or customer may call has consumers you cannot query. Zero results there means "none in this repository", not "none". Keep its promise, or break it with a migration and a disclosed decision ([preserve-consumers](references/principles.md#preserve-consumers)).
6. **Size the care** by the consumers and contracts touched, not by line count: a one-line change to a default can need a compatibility check.

Report each observable with its query, the result count on which tree, the consumers found, and the published-interface caveat where it applies.
