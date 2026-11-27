# The environment a verifier runs in

Haydn builds one Docker image from the candidate and runs the verifier inside it. It knows no language or package manager: you define the environment from what the repository already uses.

## Write it

1. Find how this repository is already built: a development container definition, a `Dockerfile`, the images and setup steps of its CI workflows, a Nix flake, its build files and README. Read each with `read-source`. Reuse the same base image, tool versions and commands.
2. Write `.haydn/Dockerfile`. It downloads every tool and dependency the check needs, because the run has **no network**.
3. Write `.haydn/environment.toml`:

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

4. Run the same `check` again: it takes the working copy with these files and retires the attempt that had no runner. Commit them with the change, and keep `.haydn/` inside the run's scope.

## How the run sees it

- The repository is mounted **read-only** at `/repo`, the working directory. Install dependencies outside `/repo`, where the tool finds them from there.
- A tool that writes beside its sources needs a copy: make the verifier's command copy `/repo` to `/work` and run there.
- The command runs as user 65534 with `HOME=/tmp`. Caches the build fills must be readable by that user and, if the tool writes to them, copied to `/work` first.
- The container cannot reach a container runtime, a database or any other service. A test that needs one cannot pass here: say which tests those are, and verify the rest with a command that excludes them. Never remove or weaken a test.

## Honesty

The environment must run the repository's real tools. Never stub a tool, skip a test or change a command so that a check passes. When the candidate adds or changes anything under `.haydn/`, the operator reviews it before delivery. Keep check scripts there so that this covers them. Once it is on the default branch, later work runs without asking.

If the build fails, read its output, fix the definition and try again. After three failures, report what is missing and leave the check pending.
