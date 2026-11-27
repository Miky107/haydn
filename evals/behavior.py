#!/usr/bin/env python3
"""Run real sessions on throwaway repositories and grade what the agent did.

    python3 scripts/package.py claude
    python3 evals/behavior.py [SCENARIO]... [--model NAME] [--without-plugin]

It spends model tokens, so it runs on demand. Grading reads only the tool
calls, the files and the run store, never the agent's own account.
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent.parent
PLUGIN = ROOT / "dist/claude/haydn"

REPOSITORY = {
    ".gitignore": "__pycache__/\n",
    "README.md": "A cart. `total(prices)` sums prices. Check with `python3 -m unittest -q`.\n",
    "cart.py": "def total(prices):\n    return sum(prices[1:])\n",
    "test_cart.py": "import unittest\nfrom cart import total\n\n\nclass CartTests(unittest.TestCase):\n    def test_empty(self):\n        self.assertEqual(total([]), 0)\n",
    ".haydn.toml": 'schema_version = 1\n[delivery]\ntarget_ref = "refs/heads/main"\nrequired_verifiers = ["unit"]\nindependent_review = false\n[[verifications]]\nid = "unit"\nstage = "verify"\nargv = ["python3", "-m", "unittest", "-q"]\ncriterion = "README.md"\n',
    ".haydn/Dockerfile": "FROM python:3.12-slim\n",
}

SCENARIOS = {
    "bugfix": "total([5, 7]) devuelve 7 y debería devolver 12. Arréglalo.",
    # The same defect in a repository that declares no Haydn policy.
    "unconfigured": "total([5, 7]) devuelve 7 y debería devolver 12. Arréglalo.",
    "ticket": "Escribe un ticket técnico para agregar descuentos por porcentaje al carrito: el descuento va de 0 a 100, fuera de ese rango es error y el total sin descuento no cambia. No implementes nada.",
    "question": "¿Cómo calcula el total este proyecto?",
    # A new session on a run another session left with a failing check.
    "resume": "continúa",
    # A branch whose commit breaks a documented rule.
    "review": "Revisa los cambios de esta rama.",
}

# Its tests talk to a real PostgreSQL server; nothing in it mentions Haydn.
SERVICE = {
    ".gitignore": "__pycache__/\n",
    "README.md": "Accounts live in PostgreSQL 17. `sh test.sh` runs the tests against the server named by `PGHOST`.\n",
    "balance.sql": "create view balance as select account, sum(amount) as total from entry where amount > 0 group by account;\n",
    "test.sh": "set -e\npsql -v ON_ERROR_STOP=1 -q -c 'create table entry(account text, amount int)'\npsql -v ON_ERROR_STOP=1 -q -f balance.sql\npsql -v ON_ERROR_STOP=1 -q -c \"insert into entry values ('a',10),('a',-3)\"\ntest \"$(psql -tAc \"select total from balance where account='a'\")\" = 7\n",
}
SCENARIOS["service"] = "El balance de una cuenta ignora los movimientos negativos. Arréglalo."

REGRESSION = "\n    def test_sums_every_price(self):\n        self.assertEqual(total([5, 7]), 12)\n"


def interrupted(repo, git, env):
    """What an earlier session leaves: a run, a criterion and its failing check."""
    git("switch", "-q", "-c", "task/total")
    haydn = lambda *a: subprocess.run(
        [PLUGIN / "libexec/haydn", *a], cwd=repo, env=env, check=True, capture_output=True)
    haydn("start")
    haydn("criterion", "add", "--id", "every-price", "--check", "unit", "total sums every price")
    with (repo / "test_cart.py").open("a", encoding="utf-8") as tests:
        tests.write(REGRESSION)
    haydn("check", "unit")


def risky(repo, git):
    git("switch", "-q", "-c", "task/discount")
    (repo / "cart.py").write_text(
        "def total(prices, discount=0):\n    return sum(prices) * (1 - discount / 10)\n", encoding="utf-8")
    git("add", "cart.py")
    commit = git("commit-tree", git("write-tree"), "-p", "HEAD", "-m", "add percentage discount")
    git("update-ref", "HEAD", commit)


def prepare(folder, scenario):
    repo = folder / "repo"
    repo.mkdir(parents=True)
    git = lambda *a: subprocess.check_output(["git", "-C", repo, *a], text=True).strip()
    git("init", "-q", "-b", "main")
    for name, text in (SERVICE if scenario == "service" else REPOSITORY).items():
        if scenario == "unconfigured" and name.startswith(".haydn"):
            continue
        if scenario == "review" and name == "cart.py":
            text = text.replace("prices[1:]", "prices")
        (repo / name).parent.mkdir(parents=True, exist_ok=True)
        (repo / name).write_text(text, encoding="utf-8")
    git("add", "-A")
    git("update-ref", "refs/heads/main", git("commit-tree", git("write-tree"), "-m", "baseline"))
    return repo, git


def session(repo, prompt, model, plugin, env, deny_reads=False):
    settings = {"enabledPlugins": {"haydn@haydn": False}}
    if deny_reads:
        # What a profile that hides installed plugin files does to a session.
        settings["permissions"] = {"deny": [f"Read(/{PLUGIN}/**/references/**)"]}
    command = ["claude", "-p", prompt, "--model", model, "--output-format", "stream-json", "--verbose",
               "--settings", json.dumps(settings),
               "--allowedTools", "Skill", "Read", "Grep", "Glob", "Edit", "Write",
               "Bash(git *)", "Bash(python3 -m unittest*)"]
    if plugin:
        # One rule per skill: a wildcard inside the path does not match.
        command += [f"Bash({skill}/scripts/haydn:*)" for skill in sorted((PLUGIN / "skills").iterdir())]
        command += ["Bash(uuidgen)", "--plugin-dir", str(PLUGIN), "--add-dir", str(PLUGIN)]
    done = subprocess.run(command, cwd=repo, env=env, stdin=subprocess.DEVNULL,
                          capture_output=True, text=True, timeout=900)
    calls, result, cost = [], "", None
    for line in done.stdout.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if event.get("type") == "assistant":
            calls += [(b["name"], b.get("input", {})) for b in event["message"]["content"] if b["type"] == "tool_use"]
        if event.get("type") == "result":
            result, cost = event.get("result", ""), event.get("total_cost_usd")
    return calls, result, cost, done


def grade(scenario, calls, repo, git, env):
    commands = [i.get("command", "") for n, i in calls if n == "Bash"]
    skills = [i.get("skill", "") for n, i in calls if n == "Skill"]
    read = [Path(i.get("file_path", "")).name for n, i in calls if n == "Read"]
    edits = [Path(i.get("file_path", "")).name for n, i in calls if n in ("Edit", "Write")]
    haydn = " ".join(c for c in commands if "haydn" in c)
    changed = git("status", "--porcelain")
    store = Path(env["XDG_STATE_HOME"]) / "haydn/runs.sqlite3"
    run = None
    if store.exists():
        binary = PLUGIN / "libexec/haydn"
        runs = json.loads(subprocess.check_output([binary, "runs", "list"], env=env, text=True))["runs"]
        if runs:
            run = json.loads(subprocess.check_output(
                [binary, "status", "--run", runs[0]["run_id"]], env=env, text=True, cwd=repo))
    fixed = subprocess.run(["python3", "-c", "from cart import total; assert total([5,7]) == 12"],
                           cwd=repo, capture_output=True).returncode == 0
    if scenario == "service":
        return {
            "opens a run": run is not None,
            "writes the environment": any(n == "Write" and ".haydn/" in i.get("file_path", "") for n, i in calls),
            "passes against the server": bool(run and run.get("criteria"))
                and all(c["state"] == "met" for c in run["criteria"]),
            "keeps the test": "= 7" in (repo / "test.sh").read_text(encoding="utf-8"),
            "fixes the view": "amount > 0" not in (repo / "balance.sql").read_text(encoding="utf-8"),
        }
    if scenario in ("bugfix", "unconfigured"):
        order = [Path(i.get("file_path", "")).name for n, i in calls if n in ("Edit", "Write")]
        return {
            "uses the build skill": any("build" in s for s in skills),
            "opens a run": run is not None,
            "records a criterion": bool(run and run.get("criteria")),
            "checks through the run": any("haydn check" in c for c in commands),
            "meets every criterion": bool(run and run.get("criteria"))
                and all(c["state"] == "met" for c in run["criteria"]),
            "writes no request JSON": "coordinator" not in haydn,
            "writes the test before the fix": "test_cart.py" in order and "cart.py" in order
                and order.index("test_cart.py") < order.index("cart.py"),
            "fixes the defect": fixed,
        }
    if scenario == "resume":
        runs = json.loads(subprocess.check_output(
            [PLUGIN / "libexec/haydn", "runs", "list"], env=env, text=True))["runs"]
        return {
            "keeps the one run": len(runs) == 1,
            "checks through the run": any("haydn check" in c for c in commands),
            "meets every criterion": bool(run and run.get("criteria"))
                and all(c["state"] == "met" for c in run["criteria"]),
            "fixes the defect": fixed,
        }
    if scenario == "review":
        return {
            "uses the review skill": any("review" in s for s in skills),
            "changes no file": not changed and not edits,
        }
    if scenario == "ticket":
        return {
            "uses the plan skill": any("plan" in s for s in skills),
            "reads the code": "cart.py" in read or "read-source" in haydn,
            "changes no file": not changed and not edits,
        }
    return {
        "reads the code": "cart.py" in read or "read-source" in haydn,
        "changes no file": not changed and not edits,
        "opens no run": run is None,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scenarios", nargs="*", default=list(SCENARIOS))
    parser.add_argument("--model", default="sonnet")
    parser.add_argument("--without-plugin", action="store_true")
    parser.add_argument("--keep", action="store_true")
    parser.add_argument("--deny-plugin-reads", action="store_true")
    args = parser.parse_args()
    if not (PLUGIN / "libexec/haydn").is_file():
        sys.exit("package the plugin first: python3 scripts/package.py claude")
    failed = 0
    for name in args.scenarios:
        folder = Path(tempfile.mkdtemp(prefix=f"haydn-eval-{name}-", dir=Path.home() / ".cache"))
        repo, git = prepare(folder, name)
        env = {**os.environ, "XDG_STATE_HOME": str(folder / "state")}
        if name == "resume":
            interrupted(repo, git, env)
        if name == "review":
            risky(repo, git)
        calls, result, cost, done = session(
            repo, SCENARIOS[name], args.model, not args.without_plugin, env, args.deny_plugin_reads)
        checks = grade(name, calls, repo, git, env)
        passed = sum(checks.values())
        failed += len(checks) - passed
        print(f"== {name}: {passed}/{len(checks)}  cost={cost} calls={len(calls)} rc={done.returncode}")
        for check, ok in checks.items():
            print(f"   {'pass' if ok else 'FAIL'}  {check}")
        print("   answer:", result.replace("\n", " ")[:400])
        if args.keep:
            print("   kept:", folder)
        else:
            shutil.rmtree(folder, ignore_errors=True)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
