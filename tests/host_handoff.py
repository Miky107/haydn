"""Exercise the local macOS host adapters on one shared run.

The real host apps (Claude Code, OpenCode, OMP, Codex) and a packaged `dist/`
are needed, so the check skips this unless HAYDN_TEST_HOSTS=1. A host that is
not installed is skipped by name; Claude Code opens the run, so it is required.
"""

import base64
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
from queue import Empty, Queue
import re
import select
import shlex
import shutil
import subprocess
import tempfile
from threading import Thread
import time
import traceback
import unittest
from urllib.parse import urlencode
from urllib.request import Request, urlopen

import conformance
from conformance import Fixture, docker_argv, opening, request, review_endpoint
from dependencies import CLIENT_FILES, CLIENT_POLICY, GRAPH_POLICY, GRAPH_SCRIPT, graph, rule
from repository_metrics import METRIC_BASE, METRIC_CANDIDATE, METRIC_SCRIPT, metric_proposal


DIST = (Path(__file__).resolve().parent.parent / "dist").resolve()
CLAUDE = DIST / "claude/haydn"
conformance.BINARY = CLAUDE / "libexec/haydn"
# The plugin wrapper passes these to `discover`, and the coordinator template
# passes them to `open`; the direct core calls below pass the same list.
INSTRUCTION_FILES = ("AGENTS.md", "CLAUDE.md", "CLAUDE.local.md", "GEMINI.md")
# The container daemon's clock can trail this machine's by a second or more.
SKEW = timedelta(seconds=10)
INSTRUCTION_FLAGS = [flag for name in INSTRUCTION_FILES for flag in ("--instruction-file", name)]


@contextmanager
def child(argv, cwd, env=None):
    with subprocess.Popen(argv, cwd=cwd, env=env, text=True, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as process:
        try:
            yield process
        finally:
            if process.poll() is None:
                process.stdin.close()
                try:
                    process.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)


def json_lines(process):
    lines = Queue()

    def drain():
        for line in process.stdout:
            try:
                lines.put(json.loads(line))
            except ValueError:
                continue

    Thread(target=drain, daemon=True).start()
    return lines


def send(process, value):
    process.stdin.write(json.dumps(value) + "\n")
    process.stdin.flush()


def claude_shell(fixture, scratch, prompt, command, reply):
    responses = []
    with review_endpoint({"command": command, "description": "Run the selected Haydn command"},
                         responses.append, reply) as endpoint:
        env = {key: os.environ[key] for key in ("HOME", "PATH", "TMPDIR") if key in os.environ}
        env.update(ANTHROPIC_API_KEY="synthetic-loopback-key", ANTHROPIC_BASE_URL=endpoint,
                   CLAUDE_CONFIG_DIR=str(scratch/"claude"),
                   CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", DISABLE_TELEMETRY="1")
        proc = subprocess.run([
            "claude", "--bare", "--strict-mcp-config", "--setting-sources", "",
            "--plugin-dir", str(CLAUDE), "--model", "claude-haiku-4-5", "--tools", "Bash",
            "--allowedTools", "Bash", "--no-session-persistence", "--output-format", "json",
            "-p", prompt,
        ], cwd=fixture.repo, env=env, capture_output=True, text=True, timeout=20, check=True)
    assert json.loads(proc.stdout)["result"] == reply, proc.stdout
    return responses


def from_claude(fixture, payload, scratch):
    command = "printf '%s\\n' " + shlex.quote(json.dumps(payload)) + " | " + shlex.join([
        str(conformance.BINARY), "coordinator", "--store", str(fixture.store),
    ])
    responses = claude_shell(fixture, scratch, "/haydn:verify Open the requested verification run.",
                             command, "HAYDN_RUN_OPENED")
    assert "Verify a Git tree" in json.dumps(responses[0]["messages"])
    for response in responses:
        for message in response["messages"]:
            for part in message.get("content", []):
                if isinstance(part, dict) and part.get("type") == "tool_result":
                    match = re.search(r'"run_id":"([0-9a-f-]+)"', json.dumps(part["content"]).replace('\\\"', '"'))
                    if match:
                        return match.group(1)
    raise AssertionError("Claude Code did not report the opened run")


def claude_review_read(fixture, scratch, argv, prompt):
    responses = claude_shell(
        fixture, scratch, f"/haydn:review {prompt}", shlex.join(argv), "HAYDN_REVIEW_READ",
    )
    assert "Review a candidate" in json.dumps(responses[0]["messages"])
    for response in responses:
        for message in response["messages"]:
            for part in message.get("content", []):
                if isinstance(part, dict) and part.get("type") == "tool_result":
                    content = part["content"]
                    if isinstance(content, str):
                        return json.loads(content)
                    for block in content:
                        if block.get("type") == "text":
                            return json.loads(block["text"])
    raise AssertionError("Claude Code did not report the review command result")


def handoff_argv(fixture, wrapper, run, subject):
    return [str(wrapper), "handoff", "--repo", str(fixture.repo), "--run", run,
            "--subject", subject, "--store", str(fixture.store)]


def inspection_argv(fixture, wrapper, run, subjects, baseline):
    for subject in subjects:
        yield handoff_argv(fixture, wrapper, run, subject)
    for operation in ("structural", "complexity"):
        arguments = [str(wrapper), operation, "--repo", str(fixture.repo),
                     "--base", baseline, "--candidate", subjects[0]]
        if operation == "complexity":
            arguments.extend(["--run", run, "--store", str(fixture.store)])
        yield arguments
    discover = [str(wrapper), "discover", "--repo", str(fixture.repo), "--policy-ref", baseline,
                "--intent", "complexity"]
    yield discover + (INSTRUCTION_FLAGS if Path(wrapper) == conformance.BINARY else [])
    yield [str(wrapper), "dependencies", "--repo", str(fixture.repo), "--base", baseline,
           "--candidate", subjects[0], "--run", run, "--store", str(fixture.store)]


def codex_inspections(fixture, run, subjects, baseline):
    shutil.copytree(DIST/"codex/.agents", fixture.repo/".agents")
    shutil.copytree(DIST/"codex/plugins", fixture.repo/"plugins")
    with child(["codex", "app-server", "--listen", "stdio://", "-c", "analytics.enabled=false"], fixture.repo) as server:
        lines = json_lines(server)

        def rpc(method, params, ident=None):
            payload = {"jsonrpc": "2.0", "method": method, "params": params}
            if ident is not None:
                payload["id"] = ident
            send(server, payload)
            if ident is not None:
                deadline = time.monotonic() + max(12, params.get("timeoutMs", 0) / 1000 + 7)
                while True:
                    try:
                        response = lines.get(timeout=max(0, deadline - time.monotonic()))
                    except Empty as error:
                        raise AssertionError(f"Codex did not answer {method} request {ident}") from error
                    if response.get("id") == ident:
                        assert "result" in response, response
                        return response["result"]

        rpc("initialize", {"clientInfo": {"name": "haydn-test", "version": "0.1.0"}}, 1)
        rpc("initialized", {})
        catalog = rpc("plugin/list", {"cwds": [str(fixture.repo)], "marketplaceKinds": ["local"]}, 2)
        marketplace = next(item for item in catalog["marketplaces"] if item["name"] == "haydn-local")
        detail = rpc("plugin/read", {"marketplacePath": marketplace["path"], "pluginName": "haydn"}, 3)["plugin"]
        skill = next(item for item in detail["skills"] if item["name"] == "haydn:haydn")
        wrapper = Path(skill["path"]).parent / "scripts/haydn"
        reports = []
        for number, argv in enumerate(inspection_argv(fixture, wrapper, run, subjects, baseline), 4):
            timeout_ms = 45000 if argv[1] in ("complexity", "dependencies") else 15000
            result = rpc("command/exec", {"command": argv,
                         "cwd": str(fixture.repo), "sandboxPolicy": {"type": "readOnly"}, "timeoutMs": timeout_ms}, number)
            assert result["exitCode"] == 0, (argv[1], result)
            reports.append(json.loads(result["stdout"]))
        return reports


def opencode_inspections(fixture, run, subjects, baseline, scratch):
    shutil.copytree(DIST/"opencode/.opencode", fixture.repo/".opencode")
    env = {**os.environ, **{f"XDG_{kind}_HOME": str(scratch/f"opencode-{kind.lower()}")
                           for kind in ("CONFIG", "DATA", "STATE", "CACHE")},
           "OPENCODE_PASSWORD": "synthetic-loopback"}
    authorization = "Basic " + base64.b64encode(b"opencode:synthetic-loopback").decode()
    with child(["opencode", "serve", "--hostname", "127.0.0.1", "--port", "0"], fixture.repo, env) as server:
        if not select.select([server.stdout], [], [], 10)[0]:
            raise AssertionError("OpenCode did not start")
        output = server.stdout.readline()
        url = re.search(r"http://127\.0\.0\.1:\d+", output).group()
        location = urlencode({"location[directory]": str(fixture.repo)})

        def api(path, body=None):
            req = Request(f"{url}{path}?{location}", data=None if body is None else json.dumps(body).encode(),
                          headers={"Authorization": authorization, "Content-Type": "application/json"})
            with urlopen(req, timeout=10) as response:
                reply = response.read()
            return json.loads(reply) if reply else None

        skill = None
        for _ in range(30):
            skills = api("/api/skill")["data"]
            skill = next((item for item in skills if item.get("name") == "haydn" or item.get("id") == "haydn"), None)
            if skill:
                break
            time.sleep(0.1)
        assert skill is not None, "OpenCode did not register the Haydn skill"
        wrapper = fixture.repo/".opencode/skills/haydn/scripts/haydn"
        session = api("/api/session", {"title": "Disposable Haydn handoff"})["data"]["id"]
        reports = []
        for index, argv in enumerate(inspection_argv(fixture, wrapper, run, subjects, baseline)):
            capture = scratch/f"opencode-result-{index}.json"
            command = shlex.join(argv) + " > " + shlex.quote(str(capture))
            api(f"/api/session/{session}/shell", {"command": command})
            reports.append(json.loads(capture.read_text()))
        return reports


def reachable(report):
    # Whether a container runtime answers depends on what the host app's
    # sandbox lets the CLI reach, so it is not part of the comparison.
    return {key: value for key, value in report.items() if key != "verification_runtime"}


def omp_inspections(fixture, run, subjects, baseline, scratch):
    env = {**os.environ, "PI_CODING_AGENT_DIR": str(scratch/"omp-agent"),
           "HAYDN_RUN_STORE": str(fixture.store), "OPENAI_API_KEY": "synthetic-local-test"}
    argv = ["/usr/bin/sandbox-exec", "-p", "(version 1)(allow default)(deny network*)",
            "omp", "--offline", "--no-session", "--no-extensions", "--no-skills",
            "--extension", str(DIST/"omp/haydn/index.ts"), "--mode", "rpc", "--model", "openai/gpt-5.2"]
    with child(argv, fixture.repo, env) as server:
        lines = json_lines(server)
        reports = []
        # The extension passes the arguments to the wrapper unchanged and names
        # each message after the command it ran.
        wrapper = DIST/"omp/haydn/skills/haydn/scripts/haydn"
        prompts = [("/haydn " + shlex.join(argv[1:]), f"haydn-{argv[1]}")
                   for argv in inspection_argv(fixture, wrapper, run, subjects, baseline)]
        for index, (prompt, custom_type) in enumerate(prompts):
            ident = str(index)
            send(server, {"id": ident, "type": "prompt", "message": prompt})
            while True:
                event = lines.get(timeout=12)
                if event.get("type") == "message_end" and event["message"].get("customType") == custom_type:
                    reports.append(json.loads(event["message"]["content"]))
                if event.get("type") == "prompt_result" and event.get("id") == ident:
                    assert event["agentInvoked"] is False and event["status"] == "completed", event
                    break
        return reports


def main():
    runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
    with tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-hosts-") as folder:
        scratch = Path(folder)
        fixture = Fixture(folder)
        target = "refs/haydn-test/target"
        baseline = fixture.tree({
            "AGENTS.md": "Run the named export check on both fixtures before delivery.\n",
            "CONTRIBUTING.md": (
                "# Complexity\nUse the local workflow meter used by CI.\n"
                "\n# Architecture\nThe production domain must avoid the database.\n"
            ),
            ".haydn.toml": (
                f'schema_version = 1\n[delivery]\ntarget_ref = "{target}"\n'
                'required_verifiers = ["export"]\nindependent_review = true\n'
                '[[verifications]]\nid = "export"\nstage = "verify"\n'
                'argv = ["/bin/sh", "verify.sh"]\ncriterion = "AGENTS.md"\n'
                '[verifications.case_report]\nformat = "tap13"\n'
                'required_cases = ["populated", "empty"]\nverifier_inputs = ["verify.sh"]\n'
                '[verifications.case_report.case_inputs]\n'
                'populated = ["src/populated.csv"]\nempty = ["src/empty.csv", "src/empty-order"]\n'
                '[verifications.case_report.case_configurations]\nempty = ["production"]\n'
                + GRAPH_POLICY + CLIENT_POLICY + rule("production-reach", "production")
            ),
            "src/populated.csv": "total,id\n7,1\n",
            "src/empty.csv": "id,total\n",
            "src/empty-order": "total,id\n",
            "src/export.ts": "function exportRows(ready: boolean) { if (ready) { flush(); } }\n",
            "src/export.go": "package exports\nfunc exportRows(ready bool) { if ready { flush() } }\n",
            "src/Exporter.java": "class Exporter { void run(boolean ready) { if (ready) flush(); } }\n",
            "src/score.workflow": METRIC_BASE,
            ".github/workflows/checks.yml": (
                "jobs:\n  verify:\n    steps:\n      - name: Check complexity\n        run: /bin/sh score.sh\n"
            ),
            "score.sh": METRIC_SCRIPT,
            "score.conf": "repository-default\n",
            "graph.sh": GRAPH_SCRIPT,
            "src/graph.txt": graph("production", [
                ("domain", "bridge"), ("empty-export", "domain"), ("client-export", "domain"),
            ], extra_vertices=(("empty-export", "src/empty.csv"), ("client-export", "clients/load.sh"))),
            **{f"src/{name}.cfg": f"{name}\n"
               for name in ("domain", "bridge", "alternate", "db", "consumer", "orderer")},
            **CLIENT_FILES,
            "verify.sh": (
                "set -eu\nprintf 'TAP version 13\\n1..2\\n'\nfailed=0\n"
                "if test \"$(head -n 1 src/populated.csv)\" = id,total; then printf 'ok 1 - populated\\n'; "
                "else printf 'not ok 1 - populated\\n'; failed=1; fi\n"
                "case \"$(cat src/empty-order)\" in id,total|total,id) ;; *) exit 2 ;; esac\n"
                "test \"$(cat src/empty.csv)\" = id,total\nprintf 'ok 2 - empty\\n'\n"
                'exit "$failed"\n'
            ),
        })
        fixture.git("update-ref", target, baseline)
        candidate = fixture.tree({
            "src/populated.csv": "id,total\n1,7\n",
            "src/export.ts": "function exportRows(ready: boolean) { flush(); }\n",
            "src/export.go": "package exports\nfunc exportRows(ready bool) { flush() }\n",
            "src/Exporter.java": "class Exporter { void run(boolean ready) { flush(); } }\n",
            "src/score.workflow": METRIC_CANDIDATE,
            "src/graph.txt": graph("production", [("domain", "bridge"), ("bridge", "db")],
                                   extra_vertices=(("empty-export", "src/empty.csv"),
                                                   ("client-export", "clients/load.sh"))),
        })
        changed = fixture.tree({"src/empty-order": "id,total\n"})
        opened = opening(baseline)
        opened["input"]["instruction_files"] = list(INSTRUCTION_FILES)
        run = from_claude(fixture, opened, scratch)

        def inspect():
            return fixture.request(request("inspect", run_id=run))

        def verify(subject, selection=None):
            selection = selection or {"kind": "reserve", "verifier": "export"}
            reserved = fixture.request(request("submit", run_id=run, expected_revision=inspect()["revision"],
                                      input={**selection, "subject": subject}))
            attempt = reserved["attempt_id"]
            assert fixture.approve(run, attempt, runner)["disposition"] == "approved"
            reply = fixture.request(request("launch", run_id=run, attempt_id=attempt), runner)
            assert reply["disposition"] == "launch_claimed"
            return attempt

        baseline_export = verify(baseline)
        assert inspect()["attempts"][-1]["receipt"]["case_report"]["cases"][0]["disposition"] == "failed"
        discovery = json.loads(fixture.cli("discover", "--policy-ref", baseline, "--intent", "complexity", *INSTRUCTION_FLAGS).stdout)
        source, = discovery["command_discovery"]["candidates"]
        proposal = metric_proposal(source)
        baseline_score = verify(baseline, proposal)
        candidate_score = verify(candidate, proposal)
        graph_binding = {"kind": "reserve", "verifier": "graph"}
        baseline_graph = verify(baseline, graph_binding)
        candidate_graph = verify(candidate, graph_binding)
        started = datetime.now(timezone.utc)
        attempt = verify(candidate)
        armed = fixture.request(request("submit", run_id=run, expected_revision=inspect()["revision"],
                                input={"kind": "arm_checkpoint", "verifier": "export"}))
        assert armed["disposition"] == "armed"
        before = fixture.request(request("inspect", run_id=run))
        subjects = [candidate, changed]
        commands = list(inspection_argv(fixture, conformance.BINARY, run, subjects, baseline))
        direct = [json.loads(fixture.cli(*argv[1:]).stdout) for argv in commands]
        syntax = direct[2]["structural"]
        assert syntax["baseline"] == baseline and syntax["candidate"] == candidate
        reports = {item["path"]: item for item in syntax["files"]}
        assert reports["src/populated.csv"]["before"] == "grammar_unavailable"
        export = reports["src/export.ts"]
        assert export["dialect"] == "typescript"
        moved = next(fact for fact in export["facts"] if fact["kind"] == "call_context_changed")
        assert moved["before"]["context"][0]["kind"] == "if_statement" and moved["after"]["context"] == []
        java = reports["src/Exporter.java"]
        assert java["dialect"] == "java" and java["after"] == "parsed"
        assert {fact["kind"] for fact in java["facts"]} == {"call_context_changed", "function_syntax_changed"}
        complexity = direct[3]["complexity"]
        assert complexity["method"] is None
        metrics = {item["path"]: item for item in complexity["files"]}
        assert metrics["src/populated.csv"]["status"] == "unsupported_dialect"
        assert metrics["src/Exporter.java"]["metric_provider"]["method"] == "tree-sitter-function-local-v1"
        java_unit, = metrics["src/Exporter.java"]["units"]
        assert java_unit["delta"] == {"cyclomatic": -1, "cognitive": -1}
        unit, = metrics["src/export.ts"]["units"]
        assert unit["symbol"] == ["exportRows"] and unit["delta"] == {"cyclomatic": -1, "cognitive": -1}
        assert metrics["src/export.ts"]["metric_provider"]["method"] == "rca-function-local-v1"
        assert metrics["src/export.go"]["metric_provider"]["method"] == "go-function-recursion-in-file-v1"
        go, = metrics["src/export.go"]["units"]
        assert go["symbol"] == ["exportRows"] and go["delta"] == {"cyclomatic": -1, "cognitive": -1}
        assert go["before"]["contributions"][0]["construct"] == "if"
        score = metrics["src/score.workflow"]
        assert score["metric_provider"]["method"] == "workflow-branches-v1"
        assert (score["source"], score["proposal_source"]) == ("proposal_receipts", ".github/workflows/checks.yml")
        assert (score["before_attempt_id"], score["after_attempt_id"]) == (baseline_score, candidate_score)
        assert score["units"][0]["delta"] == {"cyclomatic": -1, "cognitive": -1}
        assert claude_review_read(fixture, scratch, commands[3], f"Compare complexity for {baseline} and {candidate}.") == direct[3]
        command, = direct[4]["command_discovery"]["candidates"]
        assert (command["path"], command["line"], command["command"]) == (
            ".github/workflows/checks.yml", 5, "/bin/sh score.sh",
        )
        assert claude_review_read(fixture, scratch, commands[4], f"Discover complexity commands in {baseline}.") == direct[4]
        dependency, = direct[5]["reports"]
        finding, = dependency["comparison"]["rules"]
        assert (dependency["before_attempt_id"], dependency["after_attempt_id"]) == (baseline_graph, candidate_graph)
        assert finding["disposition"] == "introduced"
        assert [edge["to"] for edge in finding["after"]["path"]] == ["bridge", "db"]
        configured, = dependency["comparison"]["graphs"]
        removed = next(item for item in configured["impact"]["consumers"] if item["vertex"] == "empty-export")
        assert removed["after"] is None and removed["before"]["via"]["to"] == "domain"
        check, = removed["case_selection"]["candidates"]
        assert (check["profile_match"], check["case"]) == ("declared_match", "empty")
        assert check["matched_sources"] == {"before": ["src/empty.csv"], "after": []}
        assert check["execution"] == {
            "before": {"attempt_id": baseline_export, "status": "passed"},
            "after": {"attempt_id": attempt, "status": "passed"},
        }
        external = next(item for item in configured["impact"]["consumers"] if item["vertex"] == "client-export")
        scoped_check, = external["case_selection"]["candidates"]
        assert scoped_check["criterion"] == "clients/CONTRIBUTING.md#format"
        assert scoped_check["run_binding"] == "outside_scope"
        assert scoped_check["execution"]["after"] == {"attempt_id": None, "status": "scope_review_required"}
        assert claude_review_read(fixture, scratch, commands[5], "Review production dependency changes.") == direct[5]
        assert fixture.request(request("inspect", run_id=run)) == before
        print("Claude Code: native review skill returned the exact comparisons and command discovery", flush=True)
        assert direct[0]["verification"]["checks"][0]["attempt_id"] == attempt
        assert direct[0]["verification"]["checks"][0]["disposition"] == "configured_cases_reported_pass"
        assert direct[1]["verification"]["checks"][0]["disposition"] == "receipt_missing"
        roles = {item["case"]: item for item in direct[1]["verification"]["checks"][0]["case_handoff"]}
        assert roles["populated"]["attempt_id"] == attempt and roles["populated"]["disposition"] == "reused"
        assert roles["empty"]["disposition"] == "current_receipt_required"
        assert direct[1]["delivery"]["disposition"] == "delivery_pending"
        assert direct[1]["checkpoints"][0]["id"] == armed["checkpoint_id"]
        unrelated_repo = scratch / "unrelated"
        unrelated_repo.mkdir()
        subprocess.run(["/usr/bin/git", "init", "-q", unrelated_repo], check=True)
        wrong = fixture.cli("handoff", "--store", fixture.store, "--run", run,
                            "--repo", unrelated_repo, "--subject", candidate)
        assert json.loads(wrong.stdout)["disposition"] == "conflict"
        revised = fixture.confirm(fixture.scope_revision_argv(
            run, before["revision"], ["src", "clients"], "Include the affected CSV consumer",
        ), "revise")
        assert revised["disposition"] == "scope_revised", revised
        current = fixture.request(request("inspect", run_id=run))
        assert current["attempts"] == before["attempts"]
        assert current["checkpoints"] == before["checkpoints"]
        before = current
        direct = [json.loads(fixture.cli(*argv[1:]).stdout) for argv in commands]
        assert direct[0]["scope_revision"] == revised["scope_revision"]
        assert direct[0]["verification"]["checks"][0]["attempt_id"] == attempt
        graph_after, = direct[5]["reports"][0]["comparison"]["graphs"]
        external = next(item for item in graph_after["impact"]["consumers"] if item["vertex"] == "client-export")
        scoped_check, = external["case_selection"]["candidates"]
        assert scoped_check["run_binding"] == "bound"
        assert scoped_check["execution"]["after"] == {"attempt_id": None, "status": "current_receipt_required"}
        assert claude_review_read(fixture, scratch, commands[5], "Review dependencies after the scope revision.") == direct[5]
        failures = []
        for name, programs, adapter in (
            ("OpenCode", ("opencode",), lambda: opencode_inspections(fixture, run, subjects, baseline, scratch)),
            ("OMP", ("omp", "/usr/bin/sandbox-exec"), lambda: omp_inspections(fixture, run, subjects, baseline, scratch)),
            ("Codex", ("codex",), lambda: codex_inspections(fixture, run, subjects, baseline)),
        ):
            missing = [program for program in programs if shutil.which(program) is None]
            if missing:
                print(f"{name}: skipped, {', '.join(missing)} not found", flush=True)
                continue
            try:
                observed = adapter()
                assert [reachable(report) for report in observed] == [reachable(report) for report in direct], name
                assert fixture.request(request("inspect", run_id=run)) == before
                print(f"{name}: exact handoff, changed-fixture control, syntax, complexity, discovery and dependencies passed", flush=True)
            except Exception:
                failures.append(name)
                print(f"{name}: host verification failed", flush=True)
                traceback.print_exc()
        events = subprocess.check_output([
            *docker_argv(runner), "events", "--since", (started - SKEW).isoformat(), "--until", datetime.now(timezone.utc).isoformat(),
            "--filter", f"label=org.haydn.attempt={attempt}", "--filter", "event=start", "--format", "{{.Actor.ID}}",
        ], text=True, timeout=10)
        started_container = before["attempts"][-1]["receipt"]["provider_execution_id"]
        assert events.splitlines() == [started_container], (events, started_container, attempt)
        assert not failures, failures


class HostHandoffTests(unittest.TestCase):
    @unittest.skipUnless(
        os.environ.get("HAYDN_TEST_HOSTS") == "1",
        "needs the real host apps: set HAYDN_TEST_HOSTS=1 with claude, opencode, omp and codex "
        "installed and dist/ built by scripts/package.py",
    )
    def test_each_installed_host_returns_the_direct_reports(self):
        if "HAYDN_TEST_RUNNER" not in os.environ:
            self.skipTest("HAYDN_TEST_RUNNER names no container runner")
        if shutil.which("claude") is None or not conformance.BINARY.exists():
            self.skipTest("claude is not installed or dist/claude is not built")
        main()


if __name__ == "__main__":
    unittest.main()
