# Presets, extensions and catalogs

A **preset** is a named, versioned policy fragment: verifiers, runner suggestions, gate modes, generated rules and workflow stages for one kind of project. Haydn ships `rust-cli`, `node-ts-lib`, `python-uv`, `go-module` and `java-maven`. `rust-cli` 1.1.0, `go-module` 1.1.0 and `java-maven` 1.1.0 declare the container limits their builds need and copy the tree into a writable `/work`; `rust-cli` 1.1.0 suggests a runner image that has rustfmt and clippy. `java-maven` 1.1.0 builds offline, so its runner image must hold the plugins and dependencies in `/opt/m2`; the stock Maven image does not. A pin to 1.0.0 still resolves to the unchanged 1.0.0 manifest and digest.

An **extension** is a packaged skill or playbook, with optional verifiers. Its `extension.toml` names each file the agent reads.

A **catalog** is a tree with a `catalog.toml` index. It can be the built-in catalog, a local directory, a directory of the policy tree, or a Git repository read at one commit.

## Pinning in the root policy

Only the root `policy.toml` may pin a preset or extensions, and each pin must carry a `version`, a `digest`, or both. A pin with a `catalog` reads that directory of the policy tree; without one, the built-in catalog applies.

```toml
schema_version = 1
preset = { name = "rust-cli", version = "1.0.0" }
extensions = [{ id = "review", digest = "sha256:...", catalog = "catalog" }]
```

The preset lies beneath the extensions, and the extensions lie beneath the repository's own policy, as ADR 0026 orders them. A verifier the root declares replaces the one a preset or extension declares. A verifier that two extensions declare stays pending until the root declares it. A preset suggests runners but never approves them. Runners still need the operator's approval.

## Commands

| Question | Command |
| --- | --- |
| What does a catalog offer, and at which digests? | `catalog list [--dir PATH \| --git URL --ref REF [--cache DIR]]` |
| What exactly does one preset or extension hold? | `catalog show NAME [--extension] [--version V] [--digest D] [source]` |
| Which extensions does the root policy pin, and what did each apply? | `extension list --repo . --policy-ref REF` |
| What do a pinned extension's skills and playbooks say? | `extension show ID --repo . --policy-ref REF` |
| Does every pin resolve, with no verifier left pending? | `extension check --repo . --policy-ref REF` (exit 1 when not) |

A Git catalog is fetched over HTTPS, SSH or `file://` into a private cache, by default `$XDG_STATE_HOME/haydn/catalogs`. Private catalogs use the operator's own SSH agent or credential helper. Haydn never prompts. The output records the commit that was read. `pinned` is true when `--ref` already named that commit. A pinned commit that is already in the cache is read again without a fetch. Use the `digest` that `catalog list` reports as a pin's `digest`.

Fetching a catalog or adding a pin is an operator action. An agent reads catalogs and reports pins, but does not install them.
