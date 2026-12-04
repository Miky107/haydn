#!/usr/bin/env python3
"""Does Haydn improve an agent's work? Measure it against controls.

    python3 evals/effect/cli.py validate --tasks DIR
    python3 evals/effect/cli.py qualify --name JUDGE --rubric FILE -- JUDGE_COMMAND...
    python3 evals/effect/cli.py ablate --skill NAME [--section HEADING] [--package DIR]
    python3 evals/effect/cli.py plan --name NAME --tasks DIR --arm ARM... --model MODEL --budget-usd N
    python3 evals/effect/cli.py run --plan ID --tasks DIR --max-total-usd N
    python3 evals/effect/cli.py report --plan ID --tasks DIR

Plans, runs, reports, judge records and built arms live in Haydn's home
(`$HAYDN_EFFECT_HOME`, else `$XDG_STATE_HOME/haydn/effect`). `run` is the only
command that spends money: it calls `claude -p` once per task, arm and repeat.
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import sys

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
    __package__ = "effect"

from . import arms as arm_module, experiment, home as store, judge as judge_module, plan as plan_module  # noqa: E402
from . import report as report_module, task as task_format, validate, worktree  # noqa: E402
from .runner import Budget, ClaudeRunner  # noqa: E402

REPO = Path(__file__).resolve().parent.parent.parent
PACKAGE = REPO / "dist/claude/haydn"


def parser():
    top = argparse.ArgumentParser(prog="effect", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    top.add_argument("--home", type=Path, help="override the effect home")
    sub = top.add_subparsers(dest="command", required=True)
    check = sub.add_parser("validate", help="validate the task files and run the no-op control on each")
    check.add_argument("--tasks", type=Path, required=True)
    qualify = sub.add_parser("qualify", help="qualify a judge on the seeded good/bad pairs")
    qualify.add_argument("--name", required=True)
    qualify.add_argument("--rubric", type=Path, required=True)
    qualify.add_argument("judge", nargs=argparse.REMAINDER, help="-- COMMAND ... (JSON on stdin, a|b|tie on stdout)")
    ablate = sub.add_parser("ablate", help="build an arm with a skill or section removed")
    ablate.add_argument("--skill", required=True)
    ablate.add_argument("--section")
    ablate.add_argument("--package", type=Path, default=PACKAGE)
    plan = sub.add_parser("plan", help="write the preregistration; run nothing")
    plan.add_argument("--name", required=True)
    plan.add_argument("--tasks", type=Path, required=True)
    plan.add_argument("--arm", action="append", required=True,
                      help="full, none, placebo, one-line, noise:ARM, ablation:ID or text:NAME=DIR (repeatable)")
    plan.add_argument("--model", required=True)
    plan.add_argument("--budget-usd", type=float, required=True, help="cap per run")
    plan.add_argument("--timeout-seconds", type=int, default=1800)
    plan.add_argument("--repeats", type=int, default=1)
    plan.add_argument("--seed", type=int)
    plan.add_argument("--judge", action="append", default=[], help="a qualified judge the experiment relies on")
    plan.add_argument("--ablation-margin", type=float, help="how far an ablation's rate may fall (default 0.05)")
    plan.add_argument("--min-pairs", type=int, help="scored pairs needed before an interval is claimed (default 10)")
    plan.add_argument("--package", type=Path, default=PACKAGE)
    run = sub.add_parser("run", help="run the plan (spends money with the claude runner)")
    run.add_argument("--plan", required=True)
    run.add_argument("--tasks", type=Path, required=True)
    run.add_argument("--max-total-usd", type=float, required=True,
                     help="refuse unless the plan's worst-case spend is at most this")
    run.add_argument("--only", action="append", help="only this task id (repeatable)")
    run.add_argument("--work-root", type=Path, help="where throwaway worktrees go (default: the system temp)")
    run.add_argument("--package", type=Path, default=PACKAGE)
    report = sub.add_parser("report", help="report the runs of a plan")
    report.add_argument("--plan", required=True)
    report.add_argument("--tasks", type=Path, required=True)
    report.add_argument("--json", action="store_true")
    return top


def main(argv=None, runner=None, out=print):
    """Returns the exit status: 0 done, 1 a task or judge failed its check, 2 refused."""
    args = parser().parse_args(argv)
    root = (args.home or store.home()).resolve()
    try:
        return COMMANDS[args.command](args, root, runner, out)
    except (task_format.TaskError, arm_module.ArmError, plan_module.PlanMismatch, report_module.ReportRefused,
            experiment.TaskRefused, FileNotFoundError, FileExistsError, ValueError, worktree.WorktreeError) as error:
        out(f"effect {args.command}: {error}")
        return 2


def validate_tasks(task_dir, out):
    tasks, work, failed = task_format.load_all(task_dir), worktree.work_root(), {}
    try:
        for task in tasks:
            result = validate.validate(task, work)
            out(f"{task.id}: " + ("ok" if result.ok else f"REFUSED: {result.reason}"))
            failed[task.id] = result
    finally:
        shutil.rmtree(work, ignore_errors=True)
    return tasks, failed


def command_validate(args, root, runner, out):
    _, results = validate_tasks(args.tasks, out)
    return 0 if all(r.ok for r in results.values()) else 1


def command_qualify(args, root, runner, out):
    command = args.judge[1:] if args.judge[:1] == ["--"] else args.judge
    if not command:
        raise ValueError("give the judge command after --")
    record = judge_module.qualify(judge_module.CommandJudge(command), args.rubric.read_text(encoding="utf-8"), args.name)
    judge_module.save(root, record)
    out(f"judge {args.name}: " + ("qualified" if record["qualified"] else "NOT qualified: " + "; ".join(record["reasons"]))
        + f" (agreement {record['agreement']:.2f} over {record['verdicts_count']} verdicts)")
    return 0 if record["qualified"] else 1


def command_ablate(args, root, runner, out):
    record = arm_module.build_ablation(args.package, root, args.skill, args.section)
    out(f"built ablation {record['id']}: removed {record['removed_chars']} characters; "
        f"use it as --arm ablation:{record['id']}")
    return 0


def command_plan(args, root, runner, out):
    runner = runner or ClaudeRunner()
    specs = arm_module.resolve(args.arm, args.package, root)
    tasks, results = validate_tasks(args.tasks, out)
    refused = {task_id: r.reason for task_id, r in results.items() if not r.ok}
    if refused:
        raise task_format.TaskError("refusing to plan, tasks that cannot detect a fix: " + json.dumps(refused))
    judges = [judge_module.load(root, name) for name in args.judge]
    seed = args.seed if args.seed is not None else int.from_bytes(os.urandom(4), "big")
    rules = {key: value for key, value in (("ablation_margin", args.ablation_margin), ("min_pairs", args.min_pairs))
             if value is not None}
    plan = plan_module.build(args.name, args.tasks, tasks, results, specs, runner, args.model, args.repeats,
                             Budget(args.budget_usd, args.timeout_seconds), seed, judges, args.package, rules)
    target = plan_module.save(root, plan)
    out(f"wrote plan {plan['plan_id']} to {target}; {len(tasks)} tasks, {len(specs)} arms, {args.repeats} repeats, "
        f"worst-case spend ${experiment.worst_case_usd(plan):.2f}")
    unqualified = [j["name"] for j in judges if not j["qualified"]]
    if unqualified:
        out(f"warning: judges not qualified, their verdicts are advisory: {', '.join(unqualified)}")
    return 0


def command_run(args, root, runner, out):
    plan = plan_module.load(root, args.plan)
    runner = runner or ClaudeRunner()
    worst = experiment.worst_case_usd(plan)
    if runner.name == "claude" and worst > args.max_total_usd:
        raise ValueError(f"the plan's worst-case spend ${worst:.2f} exceeds --max-total-usd ${args.max_total_usd:.2f}")
    written = experiment.run(plan, args.tasks, args.package, runner, root, args.work_root, set(args.only or []), out)
    out(f"wrote {len(written)} run records under {root / 'runs' / plan['plan_id']}")
    return 0


def command_report(args, root, runner, out):
    plan = plan_module.load(root, args.plan)
    records = report_module.load_records(root, plan["plan_id"])
    report = report_module.build(plan, records, args.tasks)
    text = report_module.render(report)
    store.write_json(root / "reports" / plan["plan_id"] / "report.json", report, [root])
    store.write_atomic(root / "reports" / plan["plan_id"] / "report.txt", text, [root])
    out(json.dumps(report, indent=2, sort_keys=True) if args.json else text.rstrip("\n"))
    return 0


COMMANDS = {"validate": command_validate, "qualify": command_qualify, "ablate": command_ablate,
            "plan": command_plan, "run": command_run, "report": command_report}

if __name__ == "__main__":
    sys.exit(main())
