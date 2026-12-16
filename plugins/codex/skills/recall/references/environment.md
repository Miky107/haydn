# The environment a verifier runs in

A check runs as a host process unless the root policy sets `[verification] isolation = "container"` or the caller passes `--runtime container`; only then does it need an environment, and never write one otherwise. Haydn then builds one container image from the candidate and runs the verifier inside it, with whichever container client the machine has (docker or podman). It knows no language, package manager or container product: you define the environment from what the repository already uses.

The environment lives in the project's Haydn home, never in its repository. `scripts/haydn home` prints that directory; the files below are written there. The run sees them as `.haydn/...` in its snapshot. A Containerfile a repository still carries moves into the home by itself; its policy files move with `home import`. When the home's environment changes mid-run, Haydn measures the run's base again in it, so a comparison never mixes environments.

## Write it

1. Read the images, services and tool versions the repository already declares: its CI workflows, development container, compose files and version files (`.tool-versions`, toolchain files). Reuse the same base image, versions and commands, and cite each file and line you took them from. Look further (a Nix flake, build files, the README) only for what they leave out.
2. Write `Containerfile` in the home (a `Dockerfile` also works). It downloads every tool and dependency the check needs, because the run has **no network**.
3. Write `environment.toml` in the home:

```toml
# Files or directories the build may read; it sees nothing else.
files = ["BUILD_FILE", "LOCKFILE"]

[resources]
timeout_seconds = 900   # default 60, at most 3600
memory_mib = 2048       # default 256, at most 8192
processes = 512         # default 64, at most 4096
tmp_mib = 512           # default 64, at most 4096
work_mib = 4096         # a writable, executable /work; none by default
```

4. Run the same `check` again: it takes the home's files as they are, as a proposal, and retires the attempt that had no runner. Nothing goes into the repository. The files bind other runs only after `revise-policy --adopt-home` adopts them.

## How the run sees it

- The repository is mounted **read-only** at `/repo`, the working directory. Install dependencies outside `/repo`, where the tool finds them from there.
- A tool that writes beside its sources needs a copy: make the verifier's command copy `/repo` to `/work` and run there.
- The command runs as user 65534 with `HOME=/tmp`. Caches the build fills must be readable by that user and, if the tool writes to them, copied to `/work` first.
- The container has no network and cannot reach a container runtime or any host outside it. A service the tests need runs **inside** it, as below.

## Services the tests need

A database, broker or other server runs in the same container as the checks. Nothing outside the repository has to know about it.

1. Install the server in the image: start from its official image, or install it with the base image's package manager, at the version the repository's compose or CI files declare for it.
2. Write a script in the home (it appears as `.haydn/NAME` in the run) that creates the data under `/tmp`, starts the server in the background, waits until it answers, loads what the tests need, and then runs the repository's test command. Its exit status must be the tests' exit status.
3. Make that script the check: `check NAME --source FILE -- sh .haydn/SCRIPT`, with `SCRIPT` written in the home, where `FILE` documents the command the script runs.
4. Declare the limits the server needs; the defaults are too small for most.

Servers need these adjustments here: connect over a Unix socket in `/tmp` or over `127.0.0.1`; create any account the TCP connection uses, because a default administrator is often limited to the socket; keep sockets, process files and logs under `/tmp`; run as the unprivileged user, so skip start scripts that switch users. When a script fails, print the server's log.

A volume the image declares is mounted empty and read-only, so point the server's data directory under `/tmp`.

A service that needs privileges, a container runtime or a hosted system cannot run here: say which tests those are, verify the rest with a command that excludes them, and leave them pending. Never remove, skip or stub a test.

## Honesty

The environment must run the repository's real tools. Never stub a tool, skip a test or change a command so that a check passes. When the home's files differ from the adopted ones, delivery names the difference. Keep check scripts in the home so that this covers them. Once it is on the default branch, later work runs on it.

If the build fails, read its output, fix the definition and try again. After three failures, report what is missing and leave the check pending.
