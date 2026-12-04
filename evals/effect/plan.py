"""The preregistration: written before any run, binding what a result means.

A plan holds the arms (with the hash of each plugin tree), the task set hash,
the analyzer hash (sha256 over the harness files in path order), the runner,
model and CLI version, the budget, the seed, the decision rules and the result
of every judge qualification the experiment relies on. Its id is a hash of that
content, so a plan cannot change under its id. `effect run` and `effect report`
refuse when what they see now differs from it.
"""
import json
from pathlib import Path

from . import arms as arm_module, home as store, task as task_format

SCHEMA = 1
DEFAULT_RULES = {"alpha": 0.05, "resamples": 10000, "min_pairs": 10, "ablation_margin": 0.05}
DECISION = {
    "unit": "the task; runs of one task are clustered, and a pair is the same task and repeat in two arms",
    "scored": "only runs with a complete trace (terminal result, no permission denial, every tool call answered) "
              "are scored; a run that hit its budget cap or timed out is recorded as incomplete",
    "primary": "fix rate by the hidden tests, difference of arm a minus arm b over pairs where both runs are scored",
    "benefit": "a higher fix rate is claimed only when the 95% interval of the difference lies wholly above 0",
    "harm": "a lower fix rate is claimed only when the 95% interval lies wholly below 0",
    "otherwise": "no difference detected; the minimum detectable difference from the discordant pairs is reported",
    "exposure": "a pair whose arm runs Haydn drops out of the claim when Haydn was not exercised in that run "
                "(no Haydn run started, no check ran, no Haydn skill loaded); it is reported as not exercised",
    "noise": "a difference no larger than the share of pairs on which an arm disagrees with its own noise run is "
             "reported as within the noise floor",
    "ablation": "a cut lands only when the difference (cut minus full) has a point estimate of at least 0 and an "
                "interval lower bound of at least minus the margin; if the minimum detectable difference exceeds "
                "the margin the experiment is inconclusive",
}


def contrasts(specs):
    """The comparisons an arm set supports: a minus b."""
    names = {spec["name"]: spec for spec in specs}
    pairs = []
    for spec in specs:
        if spec["kind"] == "full":
            pairs += [(spec["name"], other, "effect" if other == "none" else "control")
                      for other in ("none", "placebo", "one-line") if other in names]
        if spec["kind"] == "ablation" and "full" in names:
            pairs.append((spec["name"], "full", "ablation"))
        if spec["kind"] == "text":
            pairs.append((spec["name"], "none", "ablation"))
        if spec["kind"] == "noise":
            pairs.append((spec["of"], spec["name"], "noise"))
    return [{"a": a, "b": b, "role": role} for a, b, role in pairs]


def haydn_version(package):
    for relative in (".claude-plugin/plugin.json", "plugin.json"):
        path = Path(package) / relative
        if path.is_file():
            try:
                return json.loads(path.read_text(encoding="utf-8")).get("version")
            except ValueError:
                return None
    return None


def build(name, task_dir, tasks, validations, specs, runner, model, repeats, budget, seed, judges, package, rules=None):
    plan = {
        "schema": SCHEMA, "name": name,
        "arms": specs, "contrasts": contrasts(specs),
        "tasks": {"hash": task_format.task_set_hash(task_dir), "ids": [task.id for task in tasks]},
        "task_validation": {task.id: {"base_exit": validations[task.id].base_exit, "base": validations[task.id].head}
                            for task in tasks},
        "analyzer_hash": store.analyzer_hash(),
        "runner": {"name": runner.name, "version": runner.version()},
        "model": model, "haydn_version": haydn_version(package),
        "repeats": repeats, "budget": {"max_usd": budget.max_usd, "timeout_seconds": budget.timeout_seconds},
        "seed": seed, "rules": {**DEFAULT_RULES, **(rules or {})}, "decision": DECISION,
        "judges": judges,
    }
    plan["plan_id"] = store.sha256_text(store.canonical(plan))[:16]
    return plan


def path(root, plan_id):
    return Path(root) / "plans" / f"{plan_id}.json"


def save(root, plan):
    target = path(root, plan["plan_id"])
    if target.exists():
        raise FileExistsError(f"plan {plan['plan_id']} already exists: identical content, nothing to write")
    store.write_json(target, plan, [root])
    return target


def load(root, plan_id):
    file = path(root, plan_id)
    if not file.is_file():
        raise FileNotFoundError(f"no plan {plan_id} in {Path(root) / 'plans'}")
    plan = json.loads(file.read_text(encoding="utf-8"))
    body = {key: value for key, value in plan.items() if key != "plan_id"}
    if store.sha256_text(store.canonical(body))[:16] != plan["plan_id"]:
        raise ValueError(f"plan {plan_id} was edited after it was written")
    return plan


class PlanMismatch(RuntimeError):
    pass


def mismatches(plan, task_dir, package, runner):
    """What differs between the plan and the harness, tasks, runner and plugins now."""
    found = []
    if store.analyzer_hash() != plan["analyzer_hash"]:
        found.append("the analyzer (evals/effect) has changed since the plan was written")
    if task_format.task_set_hash(task_dir) != plan["tasks"]["hash"]:
        found.append("the task set has changed since the plan was written")
    if runner is not None and {"name": runner.name, "version": runner.version()} != plan["runner"]:
        found.append(f"the runner is {runner.name} {runner.version()}, the plan says "
                     f"{plan['runner']['name']} {plan['runner']['version']}")
    for spec in plan["arms"]:
        if arm_module.current_hash(spec, package) != spec["plugin_hash"]:
            found.append(f"the plugin behind arm {spec['name']} has changed since the plan was written")
        if spec.get("patches") and arm_module.patches_hash(spec["patches"]) != spec["patches_hash"]:
            found.append(f"the patches behind arm {spec['name']} have changed since the plan was written")
    return found
