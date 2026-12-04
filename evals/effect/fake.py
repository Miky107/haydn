"""A scripted runner: applies a given patch or does nothing. No model, no cost."""
from dataclasses import dataclass, field
import subprocess

from . import trace
from .runner import RunResult, Runner

SHAPES = ("complete", "no_result", "denied", "dangling", "capped")


@dataclass
class Behavior:
    patch: str = None            # a unified diff to apply, or None for a no-op
    shape: str = "complete"      # the trace the session leaves
    cost: float = None
    skills: tuple = ()           # Haydn skills it "loaded"
    haydn_runs: list = field(default_factory=list)   # what Haydn's store would list


class FakeRunner(Runner):
    name = "fake"

    def __init__(self, behaviors=None, default=None, version="fake-1"):
        """`behaviors` maps (task, arm, repeat), (task, arm) or (None, arm) to a
        `Behavior`, most specific first."""
        self.behaviors = behaviors or {}
        self.default = default or Behavior()
        self._version = version
        self.calls = []

    def version(self):
        return self._version

    def behavior(self, request):
        for key in ((request.task_id, request.arm["name"], request.repeat), (request.task_id, request.arm["name"]),
                    (None, request.arm["name"])):
            if key in self.behaviors:
                return self.behaviors[key]
        return self.default

    def run(self, request):
        self.calls.append((request.task_id, request.arm["name"], request.repeat))
        behavior = self.behavior(request)
        if behavior.patch:
            subprocess.run(["git", "-C", str(request.worktree), "apply", "-"], input=behavior.patch, text=True,
                           check=True, capture_output=True)
        lines = {
            "complete": lambda: trace.stream(tools=2, cost_usd=behavior.cost, skill_names=behavior.skills),
            "no_result": lambda: trace.stream(result=None),
            "denied": lambda: trace.stream(denials=[{"tool_name": "Bash"}], cost_usd=behavior.cost),
            "dangling": lambda: trace.stream(tools=2, dangling=True),
            "capped": lambda: trace.stream(result="error_max_budget_usd", cost_usd=behavior.cost),
        }[behavior.shape]()
        return RunResult(lines, trace.cost(lines), False, 0,
                         list(behavior.haydn_runs) if request.arm.get("haydn") else None)
