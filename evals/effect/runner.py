"""The agent-runner seam.

A runner takes one prompt in one throwaway worktree and returns a stream-json
trace, the cost when it reports one, and Haydn's store listing for arms that run
Haydn. `ClaudeRunner` calls `claude -p` and spends money; only `effect run`
reaches it. `fake.FakeRunner` is the scripted runner tests use.
"""
from dataclasses import dataclass
import json
import os
from pathlib import Path
import shutil
import subprocess

from . import exposure, trace

TOOLS = "Bash,Read,Edit,Write,Glob,Grep,Skill"


@dataclass(frozen=True)
class Budget:
    max_usd: float
    timeout_seconds: int = 1800


@dataclass
class RunRequest:
    task_id: str
    arm: dict
    prompt: str
    worktree: Path
    plugin: Path
    model: str
    budget: Budget
    state_dir: Path        # Haydn's state for this run only (XDG_STATE_HOME)
    repeat: int = 0


@dataclass
class RunResult:
    trace: list
    cost_usd: float = None
    timed_out: bool = False
    exit_code: int = None
    haydn_runs: list = None


class Runner:
    name = "runner"

    def version(self):
        """The CLI or runner version the plan records."""
        raise NotImplementedError

    def run(self, request):
        raise NotImplementedError


class ClaudeRunner(Runner):
    """`claude -p` with the arm's plugin directory. The agent works in the
    throwaway worktree and can run commands there; run it on a machine you can
    afford to lose files on."""
    name = "claude"

    def __init__(self, binary="claude"):
        self.binary = binary

    def version(self):
        process = subprocess.run([self.binary, "--version"], capture_output=True, text=True, timeout=60)
        if process.returncode:
            raise RuntimeError(f"{self.binary} --version failed: {process.stderr.strip()}")
        return process.stdout.strip()

    def command(self, request):
        """The command line; the prompt goes in on standard input."""
        argv = [self.binary, "-p", "--output-format", "stream-json", "--verbose", "--no-session-persistence",
                "--model", request.model, "--max-budget-usd", f"{request.budget.max_usd:g}",
                "--permission-mode", "acceptEdits", f"--allowedTools={TOOLS}",
                "--setting-sources", "project",
                "--settings", json.dumps({"enabledPlugins": {"haydn@haydn": False}})]
        if request.plugin is not None:
            argv += ["--plugin-dir", str(request.plugin)]
        return argv

    def environment(self, request):
        return {**os.environ, "XDG_STATE_HOME": str(request.state_dir)}

    def run(self, request):
        request.state_dir.mkdir(parents=True, exist_ok=True)
        timed_out, exit_code = False, None
        try:
            process = subprocess.run(self.command(request), input=request.prompt, cwd=request.worktree,
                                     capture_output=True, text=True, env=self.environment(request),
                                     timeout=request.budget.timeout_seconds)
            output, exit_code = process.stdout, process.returncode
        except subprocess.TimeoutExpired as error:
            timed_out = True
            raw = error.stdout or ""
            output = raw.decode("utf-8", "replace") if isinstance(raw, bytes) else raw
        lines = output.splitlines()
        runs = None
        if request.arm.get("haydn"):
            haydn = Path(request.plugin) / "libexec" / "haydn" if request.plugin else None
            binary = haydn if haydn and haydn.is_file() else shutil.which("haydn")
            store = request.state_dir / "haydn" / "runs.sqlite3"
            runs = exposure.list_runs(binary, store) if binary and store.is_file() else []
        return RunResult(lines, trace.cost(lines), timed_out, exit_code, runs)
