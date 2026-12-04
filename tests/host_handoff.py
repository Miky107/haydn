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
    discover = [str(wrapper), "discover", "--repo", str(fixture.repo), "--policy-ref", baseline,
                "--intent", "complexity"]
    yield discover + (INSTRUCTION_FLAGS if Path(wrapper) == conformance.BINARY else [])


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
            result = rpc("command/exec", {"command": argv,
                         "cwd": str(fixture.repo), "sandboxPolicy": {"type": "readOnly"}, "timeoutMs": 15000}, number)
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
            ),
            "src/populated.csv": "total,id\n7,1\n",
            "src/empty.csv": "id,total\n",
            "src/empty-order": "total,id\n",
            ".github/workflows/checks.yml": (
                "jobs:\n  verify:\n    steps:\n      - name: Check complexity\n        run: /bin/sh score.sh\n"
            ),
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

        verify(baseline)
        assert inspect()["attempts"][-1]["receipt"]["case_report"]["cases"][0]["disposition"] == "failed"
        started = datetime.now(timezone.utc)
        attempt = verify(candidate)
        armed = fixture.request(request("submit", run_id=run, expected_revision=inspect()["revision"],
                                input={"kind": "arm_checkpoint", "verifier": "export"}))
        assert armed["disposition"] == "armed"
        before = fixture.request(request("inspect", run_id=run))
        subjects = [candidate, changed]
        commands = list(inspection_argv(fixture, conformance.BINARY, run, subjects, baseline))
        direct = [json.loads(fixture.cli(*argv[1:]).stdout) for argv in commands]
        command, = direct[2]["command_discovery"]["candidates"]
        assert (command["path"], command["line"], command["command"]) == (
            ".github/workflows/checks.yml", 5, "/bin/sh score.sh",
        )
        assert claude_review_read(fixture, scratch, commands[2], f"Discover complexity commands in {baseline}.") == direct[2]
        assert fixture.request(request("inspect", run_id=run)) == before
        print("Claude Code: native review skill returned the exact command discovery", flush=True)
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
            run, before["revision"], ["src", "docs"], "Cover the documented export",
        ), "revise")
        assert revised["disposition"] == "scope_revised", revised
        current = fixture.request(request("inspect", run_id=run))
        assert current["attempts"] == before["attempts"]
        assert current["checkpoints"] == before["checkpoints"]
        before = current
        direct = [json.loads(fixture.cli(*argv[1:]).stdout) for argv in commands]
        assert direct[0]["scope_revision"] == revised["scope_revision"]
        assert direct[0]["verification"]["checks"][0]["attempt_id"] == attempt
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
                print(f"{name}: exact handoff, changed-fixture control and discovery passed", flush=True)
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
