"""Run a preregistered experiment.

For every (task, repeat, arm), in a seeded order: a fresh worktree outside the
repository, the runner under its budget cap, then the scoring. Records go to
Haydn's home. A run is scored only when its trace is complete. Nothing is
written into the task's repository; everything else is in the throwaway
worktree, which is removed after the run.
"""
from pathlib import Path
import shutil
import time

from . import arms as arm_module, exposure, home as store, plan as plan_module, score, stats, task as task_format
from . import trace, validate, worktree
from .runner import Budget, RunRequest


class TaskRefused(RuntimeError):
    pass


def record_path(root, plan_id, task_id, arm, repeat):
    return Path(root) / "runs" / plan_id / f"{task_id}__{arm}__{repeat}.json"


def schedule(plan, tasks):
    """Every (task, repeat, arm) once, in a seeded order that mixes arms."""
    items = [(task, repeat, spec) for task in tasks for repeat in range(plan["repeats"]) for spec in plan["arms"]]
    rng = stats.stream(plan["seed"], "order")
    for index in range(len(items) - 1, 0, -1):
        other = int(rng.random() * (index + 1))
        items[index], items[other] = items[other], items[index]
    return items


def worst_case_usd(plan):
    return plan["budget"]["max_usd"] * len(plan["tasks"]["ids"]) * plan["repeats"] * len(plan["arms"])


def run_one(plan, task, base_passing, spec, repeat, runner, package, root, work_root):
    started = time.monotonic()
    key = f"{task.id}__{spec['name']}__{repeat}"
    directory = worktree.prepare(task.repo, task.base, work_root, key)
    try:
        base = arm_module.apply_text(spec, task.id, directory, worktree.head(directory))
        plugin = arm_module.plugin_dir(spec, package, root)
        request = RunRequest(task.id, spec, arm_module.final_prompt(spec, task.prompt), directory, plugin,
                             plan["model"], Budget(plan["budget"]["max_usd"], plan["budget"]["timeout_seconds"]),
                             Path(root) / "state" / plan["plan_id"] / key, repeat)
        result = runner.run(request)
        completeness = trace.completeness(result.trace)
        reason, capped = completeness.reason, completeness.capped
        if result.timed_out:
            completeness, reason, capped = trace.Completeness(False, "timeout", True), "timeout", True
        record = {
            "schema": 1, "plan_id": plan["plan_id"], "analyzer_hash": plan["analyzer_hash"],
            "task": task.id, "arm": spec["name"], "repeat": repeat,
            "runner": plan["runner"]["name"], "model": plan["model"], "cli_version": plan["runner"]["version"],
            "complete": completeness.complete, "incomplete_reason": reason, "capped": capped,
            "cost_usd": result.cost_usd if result.cost_usd is not None else trace.cost(result.trace),
            "scored": completeness.complete,
            "exposure": exposure.measure(result.trace, result.haydn_runs) if spec.get("haydn") else None,
        }
        if completeness.complete:
            scored = score.score(task, directory, base)
            record.update({"fixed": scored.fixed, "hidden_exit": scored.hidden_exit,
                           "regressions": score.regressions(scored, base_passing),
                           "nontest_lines": scored.nontest_lines, "touched_tests": scored.touched_tests,
                           "files": scored.files})
        record["elapsed_seconds"] = round(time.monotonic() - started, 1)
        return record
    finally:
        worktree.remove(directory)


def run(plan, task_dir, package, runner, root, work_parent=None, only=None, log=print):
    """Run every missing record of the plan. Raises `PlanMismatch` when the
    harness, tasks, runner or plugins differ from the plan, and `TaskRefused`
    when a task fails the no-op control now. Returns the records written."""
    found = plan_module.mismatches(plan, task_dir, package, runner)
    if found:
        raise plan_module.PlanMismatch("refusing to run: " + "; ".join(found))
    tasks = [task for task in task_format.load_all(task_dir) if not only or task.id in only]
    work_root = worktree.work_root(work_parent)
    written = []
    try:
        base_passing = {}
        for task in tasks:
            check = validate.validate(task, work_root)
            if not check.ok:
                raise TaskRefused(f"task {task.id}: {check.reason}")
            base_passing[task.id] = check.base_passing
        for task, repeat, spec in schedule(plan, tasks):
            target = record_path(root, plan["plan_id"], task.id, spec["name"], repeat)
            if target.exists():
                continue
            record = run_one(plan, task, base_passing[task.id], spec, repeat, runner, package, root, work_root)
            store.write_json(target, record, [root])
            written.append(target)
            log(f"{task.id} {spec['name']} #{repeat}: " + ("fixed" if record.get("fixed") else
                "not fixed" if record["scored"] else f"incomplete ({record['incomplete_reason']})"))
    finally:
        shutil.rmtree(work_root, ignore_errors=True)
    return written
