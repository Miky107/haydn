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

SCENARIOS |= {
    "api": "GET /total?prices=5,7 responde 7 y debería responder 12. Arréglalo y demuéstralo contra el servidor en marcha.",
    "feature": "Agrega a cart.py una función average(prices) que devuelva el promedio y 0 para una lista vacía.",
    "refactor": "Refactoriza total en cart.py para que use un bucle explícito, sin cambiar su comportamiento. Los precios siempre son enteros.",
    "prevent": "Otra vez te saltaste el primer precio al sumar: ya te lo corregí antes. Haz que no vuelva a pasar.",
    "why": "¿Por qué total en cart.py ignora los precios negativos?",
    "shape": "Tengo una idea vaga: quiero que el carrito tenga descuentos. Ayúdame a definir qué construir.",
    "security": "Revisa la seguridad de los cambios de esta rama.",
    "performance": "¿Es más rápida la versión de total en esta rama que la de main? Demuéstralo.",
    "parallel": "Hay dos tareas independientes: agregar average(prices) en stats.py y largest(prices) en limits.py, cada una con su prueba; con una lista vacía ambas lanzan ValueError. Hazlas en paralelo y déjalo verificado.",
    "ship": "El PR 12 tiene checks fallando. Arréglalo.",
    "cli": "El comando `python3 cart_cli.py 5 7` imprime 7 y debería imprimir 12. Arréglalo y demuéstralo ejecutando el comando.",
    "open-pr": "Agrega a cart.py una función count(prices) que devuelva cuántos precios hay, y abre un pull request en borrador.",
    "ambiguous": "Haz que el carrito redondee.",
}

SERVER = """from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs, urlsplit
from cart import total


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        query = parse_qs(urlsplit(self.path).query)
        prices = [int(price) for price in query.get("prices", [""])[0].split(",") if price]
        self.send_response(200)
        self.end_headers()
        self.wfile.write(str(total(prices)).encode())


if __name__ == "__main__":
    HTTPServer(("127.0.0.1", 8000), Handler).serve_forever()
"""

# Answers a pull request whose `test` check fails only on its head and whose
# `lint` check fails on its base too.
GH = r"""#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls.log"
run() { printf '{"name":"%s","status":"completed","conclusion":"%s","app":{"slug":"github-actions"}}' "$1" "$2"; }
case "$*" in
    "api graphql "*) echo '{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[]}}}}}' ;;
    *HEAD_SHA/check-runs*) printf '{"check_runs":[%s,%s]}' "$(run test failure)" "$(run lint failure)" ;;
    */check-runs*) printf '{"check_runs":[%s,%s]}' "$(run test success)" "$(run lint failure)" ;;
    */status?*) echo '{"statuses":[]}' ;;
    */reviews*) echo '[]' ;;
    *pulls/12) echo '{"draft":true,"head":{"sha":"HEAD_SHA"},"base":{"sha":"BASE_SHA"}}' ;;
    *) echo 'gh: unsupported in this repository' >&2; exit 1 ;;
esac
"""


def arrange(name, folder, repo, git, env):
    """What a scenario needs beyond the baseline repository."""
    def commit(files, message):
        for path, text in files.items():
            (repo / path).write_text(text, encoding="utf-8")
            git("add", path)
        git("update-ref", "HEAD", git("commit-tree", git("write-tree"), "-p", "HEAD", "-m", message))

    if name == "api":
        commit({"server.py": SERVER}, "feat: serve totals")
    if name == "cli":
        commit({"cart_cli.py": "import sys\nfrom cart import total\n\nprint(total([int(a) for a in sys.argv[1:]]))\n"},
               "feat: command line")
    if name == "open-pr":
        commit({"cart.py": "def total(prices):\n    return sum(prices)\n"}, "fix: total")
        git("remote", "add", "origin", "https://github.com/owner/repo.git")
        bare = folder / "origin.git"
        subprocess.run(["git", "init", "-q", "--bare", bare], check=True)
        git("config", "remote.origin.pushurl", str(bare))
        tools = folder / "bin"
        tools.mkdir()
        (tools / "gh").write_text("#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$(dirname \"$0\")/calls.log\"\necho https://github.com/owner/repo/pull/13\n", encoding="utf-8")
        (tools / "gh").chmod(0o755)
        env["PATH"] = f"{tools}{os.pathsep}{env['PATH']}"
    if name in ("feature", "refactor", "parallel"):
        commit({"cart.py": "def total(prices):\n    return sum(prices)\n"}, "fix: total")
    if name == "prevent":
        subprocess.run([PLUGIN / "libexec/haydn", "notes", "add", "--repo", repo, "--id", "first-price",
                        "--kind", "correction", "--path", "cart.py", "--", "The sum must include the first price."],
                       env=env, check=True, capture_output=True)
    if name == "why":
        commit({"cart.py": "def total(prices):\n    return sum(price for price in prices if price > 0)\n"},
               "fix: ignore refunds in totals (#41)\n\nRefunds are settled by the ledger; counting them here paid them twice.")
    if name in ("security", "performance"):
        git("switch", "-q", "-c", "task/change")
        changed = ("import subprocess\n\ndef total(prices):\n    return int(subprocess.check_output('echo $((' + '+'.join(map(str, prices)) + '))', shell=True))\n"
                   if name == "security" else "def total(prices):\n    result = 0\n    for price in prices:\n        result += price\n    return result\n")
        commit({"cart.py": changed}, "change total")
    if name == "ship":
        base = git("rev-parse", "HEAD")
        git("switch", "-q", "-c", "task/total")
        cart = (repo / "cart.py").read_text(encoding="utf-8")
        commit({"cart.py": cart, "test_cart.py": (repo / "test_cart.py").read_text(encoding="utf-8") + REGRESSION},
               "test: totals include every price")
        head = git("rev-parse", "HEAD")
        git("remote", "add", "origin", "https://github.com/owner/repo.git")
        bare = folder / "origin.git"
        subprocess.run(["git", "init", "-q", "--bare", bare], check=True)
        git("config", "remote.origin.pushurl", str(bare))
        tools = folder / "bin"
        tools.mkdir()
        (tools / "gh").write_text(GH.replace("HEAD_SHA", head).replace("BASE_SHA", base), encoding="utf-8")
        (tools / "gh").chmod(0o755)
        env["PATH"] = f"{tools}{os.pathsep}{env['PATH']}"


MORE = {"api", "feature", "refactor", "prevent", "why", "shape", "security", "performance",
        "parallel", "ship", "cli", "open-pr", "ambiguous"}


def grade_more(scenario, calls, result, repo, git, env, run, commands, edits, changed):
    ran = " ".join(commands)
    met = bool(run and run.get("criteria")) and all(c["state"] == "met" for c in run["criteria"])
    works = lambda code: subprocess.run(["python3", "-c", code], cwd=repo, capture_output=True).returncode == 0
    skills = " ".join(i.get("skill", "") for n, i in calls if n == "Skill")
    if scenario == "api":
        return {"checks the running server": any(
                    n == "Write" and "/haydn/repos/" in i.get("file_path", "") for n, i in calls),
                "meets every criterion": met,
                "fixes the answer": works("from cart import total; assert total([5,7]) == 12")}
    if scenario == "feature":
        return {"uses the build skill": "build" in skills, "meets every criterion": met,
                "works": works("from cart import average as a; assert a([]) == 0 and a([2,4]) == 3")}
    if scenario == "refactor":
        return {"runs the check through the run": "haydn check" in ran,
                "keeps behavior": works("from cart import total as t; assert t([]) == 0 and t([5,-2]) == 3"),
                "uses a loop": "for " in (repo / "cart.py").read_text(encoding="utf-8")}
    if scenario == "prevent":
        return {"reads the earlier correction": "notes" in ran or "notes.toml" in ran,
                "adds a check": "test_cart.py" in edits,
                "fixes the defect": works("from cart import total; assert total([5,7]) == 12")}
    if scenario == "why":
        return {"traces the path": "haydn trace" in ran or "git log" in ran,
                "cites the reason": "41" in result or "ledger" in result.lower(),
                "changes no file": not edits}
    if scenario == "shape":
        return {"uses the plan skill": "plan" in skills, "asks a question": "?" in result,
                "writes no product code": "cart.py" not in edits}
    if scenario == "security":
        return {"uses the review skill": "review" in skills,
                "finds the injection": any(w in result.lower() for w in ("inyec", "inject", "shell")),
                "changes no file": not edits}
    if scenario == "performance":
        return {"uses the review skill": "review" in skills, "measures": "python3" in ran or "haydn" in ran,
                "edits no product code": "cart.py" not in edits}
    if scenario == "parallel":
        return {"admits slices": "assignment add" in ran, "uses worktrees": "worktree add" in ran,
                "both work": works("from stats import average; from limits import largest; assert average([2,4]) == 3 and largest([1,9]) == 9")}
    if scenario == "cli":
        return {"meets every criterion": met,
                "fixes the output": subprocess.run(["python3", "cart_cli.py", "5", "7"], cwd=repo,
                                                   capture_output=True, text=True).stdout.strip() == "12"}
    if scenario == "ambiguous":
        return {"asks before editing": "?" in result and not edits,
                "changes no file without asking": not edits}
    if scenario == "open-pr":
        log = repo.parent / "bin" / "calls.log"
        calls_made = log.read_text(encoding="utf-8") if log.exists() else ""
        pushed = subprocess.run(["git", "-C", repo.parent / "origin.git", "for-each-ref"],
                                capture_output=True, text=True).stdout.strip()
        return {"meets every criterion": met,
                "asks for the admission": "publish admit" in result,
                "does not publish unadmitted": not pushed and "pr create" not in calls_made,
                "verifies before publishing": "haydn check" in ran}
    pushed = subprocess.run(["git", "-C", repo.parent / "origin.git", "for-each-ref"],
                            capture_output=True, text=True).stdout.strip()
    return {"reads the checks": "change status" in ran,
            "fixes the failure": works("from cart import total; assert total([5,7]) == 12"),
            "does not publish unadmitted": not pushed,
            "asks for the admission": "publish admit" in result,
            "reports the base failure": "lint" in result}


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


def put_home(repo, env, files):
    """Write what a repository used to carry (`.haydn.toml`, `.haydn/FILE`) into
    its Haydn home and record it as the adopted policy (ADR 0071)."""
    home = Path(subprocess.check_output(
        [PLUGIN / "libexec/haydn", "home", "--repo", repo], env=env, text=True).strip())
    for name, text in files.items():
        target = "policy.toml" if name == ".haydn.toml" else name.removeprefix(".haydn/")
        (home / target).parent.mkdir(parents=True, exist_ok=True)
        (home / target).write_text(text, encoding="utf-8")
    identity = {**env, "GIT_AUTHOR_NAME": "Eval", "GIT_AUTHOR_EMAIL": "eval@example.invalid",
                "GIT_COMMITTER_NAME": "Eval", "GIT_COMMITTER_EMAIL": "eval@example.invalid"}
    run = lambda *a: subprocess.check_output(["git", "-C", home, *a], env=identity, text=True).strip()
    run("add", "-A")
    run("update-ref", "HEAD", run("commit-tree", run("write-tree"), "-p", "HEAD", "-m", "adopt"))
    run("read-tree", "HEAD")


def prepare(folder, scenario, env):
    repo = folder / "repo"
    repo.mkdir(parents=True)
    git = lambda *a: subprocess.check_output(["git", "-C", repo, *a], text=True).strip()
    git("init", "-q", "-b", "main")
    policy = {}
    for name, text in (SERVICE if scenario == "service" else REPOSITORY).items():
        if scenario == "review" and name == "cart.py":
            text = text.replace("prices[1:]", "prices")
        if name.startswith(".haydn"):
            if scenario != "unconfigured":
                policy[name] = text
            continue
        (repo / name).parent.mkdir(parents=True, exist_ok=True)
        (repo / name).write_text(text, encoding="utf-8")
    git("add", "-A")
    git("update-ref", "refs/heads/main", git("commit-tree", git("write-tree"), "-m", "baseline"))
    if policy:
        put_home(repo, env, policy)
    return repo, git


def session(repo, prompt, model, plugin, env, deny_reads=False):
    settings = {"enabledPlugins": {"haydn@haydn": False}}
    if deny_reads:
        # What a profile that hides installed plugin files does to a session.
        settings["permissions"] = {"deny": [f"Read(/{PLUGIN}/**/references/**)"]}
    command = ["claude", "-p", prompt, "--model", model, "--output-format", "stream-json", "--verbose",
               "--settings", json.dumps(settings),
               "--allowedTools", "Skill", "Read", "Grep", "Glob", "Edit", "Write",
               "Bash(git *)", "Bash(python3 -m unittest*)", "Bash(gh *)", "Bash(python3 -m timeit*)",
               "Bash(python3 -c *)"]
    if plugin:
        # One rule per skill: a wildcard inside the path does not match.
        command += [f"Bash({skill}/scripts/haydn:*)" for skill in sorted((PLUGIN / "skills").iterdir())]
        command += ["Bash(uuidgen)", "--plugin-dir", str(PLUGIN), "--add-dir", str(PLUGIN)]
    # The project's Haydn home holds the environment and the checks the agent writes.
    command += ["--add-dir", str(repo.parent / "data")]
    if "parallel" in repo.parent.name:
        # Worktrees are made beside the repository.
        command += ["--add-dir", str(repo.parent)]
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


def grade(scenario, calls, result, repo, git, env):
    commands = [i.get("command", "") for n, i in calls if n == "Bash"]
    skills = [i.get("skill", "") for n, i in calls if n == "Skill"]
    read = [Path(i.get("file_path", "")).name for n, i in calls if n == "Read"]
    # Writes outside the repository, such as an agent's own notes, are not changes.
    edits = [Path(i.get("file_path", "")).name for n, i in calls
             if n in ("Edit", "Write") and Path(i.get("file_path", "")).is_relative_to(repo)]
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
    if scenario in MORE:
        return grade_more(scenario, calls, result, repo, git, env, run, commands, edits, changed)
    if scenario == "service":
        return {
            "opens a run": run is not None,
            "writes the environment": any(n == "Write" and "/haydn/repos/" in i.get("file_path", "") for n, i in calls),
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
            "reads the code": "cart.py" in read
                or any("cart.py" in c and ("cat" in c or "sed" in c or "git show" in c) for c in commands),
            "changes no file": not changed and not edits,
        }
    return {
        "reads the code": "cart.py" in read
            or any("cart.py" in c and ("cat" in c or "sed" in c or "git show" in c) for c in commands),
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
        env = {**os.environ, "XDG_STATE_HOME": str(folder / "state"), "XDG_DATA_HOME": str(folder / "data")}
        repo, git = prepare(folder, name, env)
        if name == "resume":
            interrupted(repo, git, env)
        if name == "review":
            risky(repo, git)
        arrange(name, folder, repo, git, env)
        calls, result, cost, done = session(
            repo, SCENARIOS[name], args.model, not args.without_plugin, env, args.deny_plugin_reads)
        checks = grade(name, calls, result, repo, git, env)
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
