"""Turn the runs of one plan into k of n, paired intervals and what they allow
one to say. Deterministic: the same records give the same report.

The report never says one arm is higher or lower without the interval beside it,
and says "no difference detected" otherwise, with the minimum detectable
difference the discordant pairs allow.
"""
import json
from pathlib import Path

from . import home as store, plan as plan_module, stats, task as task_format


class ReportRefused(RuntimeError):
    pass


def load_records(root, plan_id):
    folder = Path(root) / "runs" / plan_id
    return [json.loads(path.read_text(encoding="utf-8")) for path in sorted(folder.glob("*.json"))]


def refusals(plan, records, task_dir):
    """Why a claim cannot be made from these records, or []."""
    found = []
    if store.analyzer_hash() != plan["analyzer_hash"]:
        found.append("the analyzer (evals/effect) differs from the plan's")
    if task_format.task_set_hash(task_dir) != plan["tasks"]["hash"]:
        found.append("the task set differs from the plan's")
    foreign = sorted({f"{r.get('task')}/{r.get('arm')}/{r.get('repeat')}" for r in records
                      if r.get("plan_id") != plan["plan_id"] or r.get("analyzer_hash") != plan["analyzer_hash"]})
    if foreign:
        found.append(f"{len(foreign)} run(s) were made against a different plan: {', '.join(foreign[:5])}")
    if not records:
        found.append("the plan has no runs")
    return found


def percent(value):
    return "n/a" if value is None else f"{value * 100:+.1f}"


def arm_summary(plan, spec, records):
    mine = [r for r in records if r["arm"] == spec["name"]]
    scored = [r for r in mine if r["scored"]]
    summary = {"arm": spec["name"], "runs": len(mine), "scored": len(scored),
               "incomplete": {}, "fixed": sum(1 for r in scored if r["fixed"]),
               "touched_tests": sum(1 for r in scored if r["touched_tests"]),
               "with_regressions": sum(1 for r in scored if r["regressions"]),
               "exposure": None, "cost_usd": None, "cost_per_fix": None}
    for r in mine:
        if not r["scored"]:
            summary["incomplete"][r["incomplete_reason"]] = summary["incomplete"].get(r["incomplete_reason"], 0) + 1
    if spec.get("haydn"):
        exposed = [r["exposure"] for r in mine if r["exposure"]]
        summary["exposure"] = {"exercised": sum(1 for e in exposed if e["exercised"]),
                               "not_exercised": sum(1 for e in exposed if not e["exercised"]),
                               "started": sum(1 for e in exposed if e["started"]),
                               "checks": sum(e["checks"] for e in exposed),
                               "skills": sorted({s for e in exposed for s in e["skills"]})}
    costs = [r["cost_usd"] for r in mine]
    if mine and all(c is not None for c in costs):
        summary["cost_usd"] = sum(costs)
        summary["cost_per_fix"] = sum(costs) / summary["fixed"] if summary["fixed"] else None
    return summary


def pairs_for(records, a, b, specs, primary=True):
    """(task, repeat) -> (run_a, run_b), where both runs are scored; when `primary`,
    also where every Haydn arm in the pair was exercised. Also the counts dropped."""
    by_arm = {name: {(r["task"], r["repeat"]): r for r in records if r["arm"] == name} for name in (a, b)}
    haydn = {name for name in (a, b) if specs[name].get("haydn")}
    pairs, dropped = {}, {"incomplete": 0, "not_exercised": 0}
    for key in sorted(by_arm[a].keys() & by_arm[b].keys()):
        left, right = by_arm[a][key], by_arm[b][key]
        if not (left["scored"] and right["scored"]):
            dropped["incomplete"] += 1
        elif primary and any(not run["exposure"]["exercised"] for run, name in ((left, a), (right, b))
                             if name in haydn):
            dropped["not_exercised"] += 1
        else:
            pairs[key] = (left, right)
    return pairs, dropped


def by_task(pairs, value):
    grouped = {}
    for (task, _), (left, right) in pairs.items():
        grouped.setdefault(task, []).append((value(left), value(right)))
    return grouped


def wording(row, rules, label="fix rate"):
    """What the interval allows one to say. The direction is stated only with it."""
    if row["pairs"] < rules["min_pairs"]:
        return f"no claim: {row['pairs']} scored pairs, fewer than the {rules['min_pairs']} the plan requires"
    if row["lo"] is None:
        return "no claim: the interval is not estimable"
    interval = f"95% interval [{percent(row['lo'])}, {percent(row['hi'])}] points"
    if row["lo"] > 0:
        return f"higher {label}, {interval} lies above 0"
    if row["hi"] < 0:
        return f"lower {label}, {interval} lies below 0"
    return f"no difference detected: the {interval} includes 0"


def contrast(plan, records, spec, specs, noise):
    rules = plan["rules"]
    a, b = spec["a"], spec["b"]
    seed = plan["seed"]
    primary, dropped = pairs_for(records, a, b, specs)
    every, _ = pairs_for(records, a, b, specs, primary=False)
    fix = stats.paired_binary(by_task(primary, lambda r: int(r["fixed"])), rules["resamples"], seed, f"{a}-{b}-fix",
                              rules["alpha"])
    itt = stats.paired_binary(by_task(every, lambda r: int(r["fixed"])), rules["resamples"], seed, f"{a}-{b}-itt",
                              rules["alpha"])
    both = {k: v for k, v in primary.items() if v[0]["fixed"] and v[1]["fixed"]}
    lines = stats.paired_mean(by_task(both, lambda r: r["nontest_lines"]), rules["resamples"], seed,
                              f"{a}-{b}-lines", rules["alpha"])
    touched = stats.paired_binary(by_task(primary, lambda r: int(r["touched_tests"])), rules["resamples"], seed,
                                  f"{a}-{b}-tests", rules["alpha"])
    regress = stats.paired_binary(by_task(primary, lambda r: int(bool(r["regressions"]))), rules["resamples"], seed,
                                  f"{a}-{b}-regress", rules["alpha"])
    cost = None
    runs = {name: [r for r in records if r["arm"] == name] for name in (a, b)}
    if all(r["cost_usd"] is not None for name in runs for r in runs[name]) and all(runs.values()):
        grouped = {}
        for index, name in enumerate((a, b)):
            for r in runs[name]:
                row = grouped.setdefault(r["task"], [0.0, 0, 0.0, 0])
                row[2 * index] += r["cost_usd"]
                row[2 * index + 1] += int(bool(r.get("fixed")))
        cost = stats.cost_ratio(grouped, rules["resamples"], seed, f"{a}-{b}-cost", rules["alpha"])
    result = {"a": a, "b": b, "role": spec["role"], "dropped": dropped, "fix_rate": fix,
              "fix_rate_all_runs": itt, "lines": lines, "touched_tests": touched, "regressions": regress,
              "cost_per_fix_ratio": cost, "verdict": wording(fix, rules)}
    if noise is not None and fix["diff"] is not None and spec["role"] != "noise":
        floor = noise["fix_rate"]["discordant"] / noise["fix_rate"]["pairs"] if noise["fix_rate"]["pairs"] else None
        result["noise_discordance"] = floor
        if floor is not None and abs(fix["diff"]) <= floor:
            result["verdict"] += f"; within the noise floor (identical arms disagreed on {floor * 100:.0f}% of pairs)"
    if spec["role"] == "ablation":
        result["ablation"] = ablation_verdict(fix, rules)
    return result


def ablation_verdict(row, rules):
    margin = rules["ablation_margin"]
    if row["pairs"] < rules["min_pairs"] or row["lo"] is None:
        return "inconclusive: too few scored pairs for an interval"
    if row["mdd"] is None or row["mdd"] > margin:
        return (f"inconclusive: the discordant pairs cannot detect a fall as small as {margin * 100:.0f} points "
                f"(minimum detectable {'none' if row['mdd'] is None else f'{row['mdd'] * 100:.1f} points'})")
    if row["diff"] >= 0 and row["lo"] >= -margin:
        return f"the cut lands: its rate did not fall (difference {percent(row['diff'])}, lower bound {percent(row['lo'])}, margin -{margin * 100:.0f})"
    return f"the cut does not land: its rate fell or may have fallen (difference {percent(row['diff'])}, lower bound {percent(row['lo'])})"


def build(plan, records, task_dir, judge_note=True):
    """The report for `plan`, or `ReportRefused`."""
    found = refusals(plan, records, task_dir)
    if found:
        raise ReportRefused("refusing to report: " + "; ".join(found))
    specs = {spec["name"]: spec for spec in plan["arms"]}
    summaries = [arm_summary(plan, spec, records) for spec in plan["arms"]]
    noise = {}
    results = []
    for spec in plan["contrasts"]:
        if spec["role"] == "noise":
            primary, _ = pairs_for(records, spec["a"], spec["b"], specs)
            noise[spec["a"]] = stats.paired_binary(by_task(primary, lambda r: int(r["fixed"])),
                                                   plan["rules"]["resamples"], plan["seed"],
                                                   f"{spec['a']}-{spec['b']}-fix", plan["rules"]["alpha"])
    for spec in plan["contrasts"]:
        floor = noise.get(spec["a"])
        results.append(contrast(plan, records, spec, specs, {"fix_rate": floor} if floor else None))
    expected = len(plan["tasks"]["ids"]) * plan["repeats"] * len(plan["arms"])
    return {"plan_id": plan["plan_id"], "name": plan["name"], "model": plan["model"],
            "runner": plan["runner"], "haydn_version": plan["haydn_version"],
            "runs": {"expected": expected, "present": len(records)},
            "arms": summaries, "contrasts": results, "judges": plan["judges"]}


def render(report):
    lines = [f"effect report {report['plan_id']} ({report['name']}): model {report['model']}, "
             f"{report['runner']['name']} {report['runner']['version']}, "
             f"{report['runs']['present']} of {report['runs']['expected']} runs present"]
    for arm in report["arms"]:
        text = f"  {arm['arm']}: fixed {arm['fixed']} of {arm['scored']} scored"
        if arm["incomplete"]:
            text += "; incomplete, not scored: " + ", ".join(f"{n} {why}" for why, n in sorted(arm["incomplete"].items()))
        text += f"; touched tests in {arm['touched_tests']} of {arm['scored']}; regressions in {arm['with_regressions']} of {arm['scored']}"
        if arm["exposure"]:
            e = arm["exposure"]
            text += (f"; Haydn exercised in {e['exercised']}, not exercised in {e['not_exercised']} "
                     f"({e['started']} started a run, {e['checks']} checks, skills: {', '.join(e['skills']) or 'none'})")
        if arm["cost_usd"] is not None:
            text += f"; cost ${arm['cost_usd']:.2f}" + (f", ${arm['cost_per_fix']:.2f} per verified fix"
                                                        if arm["cost_per_fix"] is not None else ", no verified fix")
        lines.append(text)
    for c in report["contrasts"]:
        fix = c["fix_rate"]
        lines.append(f"{c['a']} vs {c['b']} ({c['role']}):")
        lines.append(f"  fix rate: {c['a']} {fix['k_a']} of {fix['pairs']}, {c['b']} {fix['k_b']} of {fix['pairs']} "
                     f"paired runs over {fix['tasks']} tasks; {c['verdict']}")
        if fix["pairs"]:
            lines.append(f"  difference {percent(fix['diff'])} points; discordant pairs {fix['discordant']} "
                         f"({fix['a_only']} for {c['a']}, {fix['b_only']} for {c['b']}); exact p {fix['p']:.3f}; "
                         "minimum detectable difference "
                         + ("none: too few discordant pairs" if fix["mdd"] is None else f"{fix['mdd'] * 100:.1f} points"))
        d = c["dropped"]
        if d["incomplete"] or d["not_exercised"]:
            lines.append(f"  left out of the claim: {d['incomplete']} pairs with an unscored run, "
                         f"{d['not_exercised']} pairs where Haydn was not exercised")
        every = c["fix_rate_all_runs"]
        if every["pairs"] != fix["pairs"]:
            lines.append(f"  descriptive, all scored pairs including unexercised Haydn runs: {percent(every['diff'])} points, "
                         f"95% interval [{percent(every['lo'])}, {percent(every['hi'])}]")
        if c["lines"]["pairs"]:
            lines.append(f"  non-test lines changed, on {c['lines']['pairs']} pairs both arms fixed: {c['a']} "
                         f"{c['lines']['sum_a']}, {c['b']} {c['lines']['sum_b']}; mean difference "
                         f"{c['lines']['diff']:+.1f} lines, 95% interval [{c['lines']['lo']:+.1f}, {c['lines']['hi']:+.1f}]"
                         if c["lines"]["lo"] is not None else
                         f"  non-test lines changed, on {c['lines']['pairs']} pairs both arms fixed: {c['a']} "
                         f"{c['lines']['sum_a']}, {c['b']} {c['lines']['sum_b']}; no interval")
        else:
            lines.append("  non-test lines changed: no task fixed by both arms")
        t, g = c["touched_tests"], c["regressions"]
        lines.append(f"  touched test files: {c['a']} {t['k_a']}, {c['b']} {t['k_b']} of {t['pairs']} pairs; "
                     f"regressions: {c['a']} {g['k_a']}, {c['b']} {g['k_b']} of {g['pairs']} pairs")
        k = c["cost_per_fix_ratio"]
        if k is None:
            lines.append("  cost per verified fix: not reported (the runner gave no cost for some run)")
        elif k["ratio"] is None:
            lines.append("  cost per verified fix: an arm fixed nothing, no ratio")
        else:
            span = "no interval" if k["lo"] is None else f"95% interval [{k['lo']:.2f}, {k['hi']:.2f}]"
            lines.append(f"  cost per verified fix: ${k['a']:.2f} against ${k['b']:.2f}, ratio {k['ratio']:.2f}, {span}")
        if "ablation" in c:
            lines.append(f"  ablation: {c['ablation']}")
    for judge in report["judges"]:
        lines.append(f"judge {judge['name']}: " + ("qualified" if judge["qualified"] else "NOT qualified, verdicts advisory only")
                     + f" (agreement {judge['agreement']:.2f} over {judge['verdicts_count']} verdicts)")
    return "\n".join(lines) + "\n"
