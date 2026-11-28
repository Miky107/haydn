# Playbook: answer how or why

Done when the answer cites the tree it examined and marks what is inference.

1. **Pin** every repository the question touches with `review`; report any you cannot pin. Read its [notes](notes.md) about the area.
2. **Trace the real path** from the entry point through conditions to effects, reading with `read-source`. Follow configuration that selects behavior.
3. **For why**, start with `scripts/haydn trace --repo . --path PATH` (add `--lines FIRST,LAST`): the commits that changed it with the change requests they name, notes and citing documents. Read those commits, decisions and discussions (`change status --change N` for a pull request's threads). Quote what authors wrote; mark your reading of it as inference.
4. **Settle disputes with a run** when static reading leaves two explanations and a check is authorized; otherwise name the check.
5. **Answer first**, then the path with file and line, then gaps. Change nothing.

## Start with these commands

Run them before you read source files or delegate. Without them nothing ties your answer to a version of the code.

For **each** repository the question touches, from its directory:

1. `scripts/haydn review --repo . --base HEAD --candidate HEAD` returns its tree ID.
2. `scripts/haydn discover --repo . --policy-ref TREE_ID` returns its rules and verifiers.

When you delegate, give each helper the repository path, the tree ID, and `read-source` and `structural` as the commands to use. If a command refuses (no commit yet, not a Git repository), report the refusal, continue by reading files, and mark those findings as unpinned.

## Fact commands

| Question | Command |
| --- | --- |
| What changed between a good and a bad tree? | `review` (files) and `structural` (functions and calls) |
| Did complexity move where the failure is? | `complexity --base TREE --candidate TREE` |
| Which dependency rules or consumers are affected? | `dependencies --base TREE --candidate TREE --run RUN_UUID` |
| Did a locked package version or source change? | `packages --base TREE --candidate TREE` |
| Which command does the repository use to test this? | `discover --policy-ref TREE --scope PATH --intent test` |
| What does the file say on that tree? | `read-source --tree TREE --path PATH` |

All commands take `--repo .`. See [the command reference](cli.md) for flags.

`structural` covers Go, Java, JavaScript, Python, Rust, and TypeScript. For other languages it reports a coverage gap; read the source instead and say that the structural fact is missing.
