---
name: environment
description: "Use when check reports no_runner because the policy or caller requires a container, or a criterion is about a running app. Write the verifier's container environment, or a check that drives the app."
---

# The environment a check runs in

A check runs as a host process by default, with your toolchain, network and container socket, and needs no environment. Only when the root policy sets `[verification] isolation = "container"` or the caller passes `--runtime container`, Haydn builds one container image from the candidate and runs the verifier inside it, with no network. Never write a Containerfile otherwise. It knows no language or package manager: you define the environment from what the repository already uses. A missing environment is yours to write; a missing container engine is the user's. `scripts/haydn` is in this skill's directory.

## Write it

1. Read what the repository already declares: CI workflows, the development container, compose files, version files (`.tool-versions`, toolchain files). Reuse the same base image, versions and commands.
2. Run `scripts/haydn home`: it prints the project's Haydn home, outside the repository. Write `Containerfile` there; it downloads every tool and dependency the check needs at build time.
3. Write `environment.toml` in the home with the `files` the build may read and the `[resources]` the check needs.
4. Run the same `check` again. The home's files are a proposal for this run; nothing goes into the repository, and `revise-policy` adopts them for other runs.

The repository is mounted read-only at `/repo`; the command runs as user 65534 with `HOME=/tmp`. A service the tests need (a database, a broker) runs inside the same container from a script written in the home (the run sees it as `.haydn/SCRIPT`). [The environment guide](references/environment.md) has the format, the limits, services and what to do when the build fails.

## Check the running application

When a criterion is about a request, a command's output or a screen, a unit test is not that observation. Name the route or view, the starting state, the input and the observable result, plus one neighboring case that must stay. Write a script in the home (the run sees it as `.haydn/SCRIPT`) that starts the application inside the container, drives it as a user would, and exits non-zero on the first wrong result. Prove it fails before your change, then `scripts/haydn check NAME --source FILE -- sh .haydn/SCRIPT`. A screenshot is printed between evidence markers and written out with `scripts/haydn evidence --to NEW_DIR`. A deployed application is checked with `--network`; run `approve` for it and name the deployment in the report. [Application checks](references/app-checks.md) give the details. A driver that covers several features and keeps its evidence for a reviewer is a lever: `haydn:drive`.

Never stub a tool, skip a test or change a command so that a check passes.
