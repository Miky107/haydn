---
name: principle-preserve-consumers
description: "Apply when changing a published interface, file format or behavior that people outside the repository rely on."
user-invocable: false
---

# Preserve what consumers rely on

Keep what consumers rely on, including consumers outside the repository. No local caller does not mean no consumer.

**Why:** a published interface, a file format, a CLI flag or a message schema has users you cannot grep.

**How:** load `haydn:impact`: list the observables, run the consumer query and record it, and treat a published interface as used whatever the query says. Breaking one needs the user's approval and a migration.
