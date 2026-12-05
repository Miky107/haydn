from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import pty
import select
import signal
import socket
import sqlite3
import subprocess
import tempfile
import time
import unittest
import uuid
from threading import Thread


BINARY = Path(os.environ.get("HAYDN_TEST_BINARY", "target/debug/haydn")).resolve()


JSON_TYPES = {
    "object": dict, "array": list, "string": str, "boolean": bool, "null": type(None),
    "integer": int, "number": (int, float),
}


def schema_errors(value, schema, root=None, at="$"):
    """Check VALUE against the subset of JSON Schema that schemars emits."""
    root = root or schema
    if schema is True:
        return []
    if schema.get("$ref") == "#":
        schema = root
    elif "$ref" in schema:
        schema = root["$defs"][schema["$ref"].rsplit("/", 1)[1]]
    errors = []
    kinds = schema.get("type")
    if kinds is not None:
        kinds = [kinds] if isinstance(kinds, str) else kinds
        if not any(isinstance(value, JSON_TYPES[kind]) and not (
            kind in ("integer", "number") and isinstance(value, bool)
        ) for kind in kinds):
            return [f"{at}: {value!r} is not {kinds}"]
    if "const" in schema and value != schema["const"]:
        errors.append(f"{at}: {value!r} is not {schema['const']!r}")
    if "enum" in schema and value not in schema["enum"]:
        errors.append(f"{at}: {value!r} is not one of {schema['enum']}")
    for key in ("anyOf", "oneOf"):
        if key in schema and all(schema_errors(value, option, root, at) for option in schema[key]):
            errors.append(f"{at}: matches no {key} branch")
    for part in schema.get("allOf", []):
        errors += schema_errors(value, part, root, at)
    if isinstance(value, dict):
        properties = schema.get("properties", {})
        errors += [f"{at}: missing {name}" for name in schema.get("required", []) if name not in value]
        for name, item in value.items():
            if name in properties:
                errors += schema_errors(item, properties[name], root, f"{at}.{name}")
            elif schema.get("additionalProperties") is False:
                errors.append(f"{at}: unexpected {name}")
    if isinstance(value, list) and isinstance(schema.get("items"), dict):
        for index, item in enumerate(value):
            errors += schema_errors(item, schema["items"], root, f"{at}[{index}]")
    return errors


# The suites exercise the operator's confirmations, so their shared config keeps
# every decision manual; tests of automatic decisions set their own.
_CONFIG = tempfile.TemporaryDirectory(prefix="haydn-test-config-")
(Path(_CONFIG.name) / "haydn").mkdir()
(Path(_CONFIG.name) / "haydn" / "config.toml").write_text(
    '[automation]\napproval = "manual"\ndelivery = "manual"\n', encoding="utf-8")
os.environ["XDG_CONFIG_HOME"] = _CONFIG.name


def home_path(name):
    """Where a file the repository used to carry lives in Haydn's home, or None.

    The suites still name policy files as the snapshot places them (`.haydn.toml`,
    `DIR/.haydn.toml`, `.haydn/FILE`); a snapshot is where the policy reader finds
    them, and the home is where they are written.
    """
    if name == ".haydn.toml":
        return "policy.toml"
    if name.endswith("/.haydn.toml"):
        return f"scopes/{name[:-len('/.haydn.toml')]}/policy.toml"
    if name.startswith(".haydn/"):
        return name[len(".haydn/"):]
    return None


class Fixture:
    def __init__(self, directory):
        self.repo = Path(directory) / "repo"
        self.repo.mkdir()
        self.store = Path(directory) / "state" / "runs.sqlite3"
        # Each fixture has a Haydn home of its own; the suites run one fixture at a time.
        self.data = Path(directory) / "data"
        os.environ["XDG_DATA_HOME"] = str(self.data)
        # A command that names no store records into the default one; keep it in the sandbox.
        os.environ["XDG_STATE_HOME"] = str(Path(directory) / "state-home")
        self.git("init", "-q")

    def git(self, *argv):
        return subprocess.check_output(["/usr/bin/git", "-C", self.repo, *argv], text=True).strip()

    def home(self):
        """The project's home directory, created."""
        return Path(self.cli("home").stdout.strip())

    def write_home(self, name, content):
        path = self.home() / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")

    def adopt_home(self):
        """Record the home's files as its next commit, as an operator's adoption does."""
        home = self.home()
        env = {**os.environ, "GIT_AUTHOR_NAME": "Fixture", "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
               "GIT_COMMITTER_NAME": "Fixture", "GIT_COMMITTER_EMAIL": "fixture@example.invalid"}

        def git(*argv):
            return subprocess.check_output(["/usr/bin/git", "-C", home, *argv], text=True, env=env).strip()

        git("add", "-A")
        tree = git("write-tree")
        if tree != git("rev-parse", "HEAD^{tree}"):
            git("update-ref", "HEAD", git("commit-tree", tree, "-p", "HEAD", "-m", "adopt"))
            git("read-tree", "HEAD")

    def pinned(self, project_tree):
        """The snapshot a project tree pins: the home's last commit goes with it."""
        return self.cli("home", "tree", "--ref", project_tree).stdout.strip()

    def tree(self, files, adopt=True):
        """The snapshot of the project's index and the home's files as they are now.

        Files the repository used to carry go to the home, adopted unless `adopt`
        is false, which leaves them a proposal; the rest are staged.
        """
        for name, content in files.items():
            target = home_path(name)
            if target is not None:
                self.write_home(target, content)
                continue
            path = self.repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")
            self.git("add", "--", name)
        if adopt:
            self.adopt_home()
        project = self.git("write-tree")
        return self.cli("home", "tree", "--ref", f"{project}::home=working").stdout.strip()

    def cli(self, *argv, payload=None, check=True, env=None, full=True):
        # The suites read whole documents; the concise default is tested by
        # concise_output.py, which passes full=False.
        return subprocess.run(
            [BINARY, *(["--full"] if full else []), *argv], cwd=self.repo, input=payload, text=True,
            capture_output=True, check=check, timeout=90,
            env=None if env is None else {**os.environ, **env},
        )

    def request(self, request, runner=()):
        result = self.cli("coordinator", "--store", self.store, *runner, payload=json.dumps(request))
        return json.loads(result.stdout)

    @contextmanager
    def launch_client(self, launch, runner):
        with subprocess.Popen(
            [BINARY, "coordinator", "--store", self.store, *runner],
            cwd=self.repo, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            start_new_session=True, text=True,
        ) as client:
            try:
                client.stdin.write(json.dumps(launch))
                client.stdin.close()
                yield client
            finally:
                if client.poll() is None:
                    os.killpg(client.pid, signal.SIGKILL)

    def running_container(self, run, docker):
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            status = self.request(request("inspect", run_id=run))
            execution = status["attempts"][-1].get("execution")
            if execution and execution.get("supervisor_pid"):
                container = execution["execution_id"]
                observed = subprocess.check_output(
                    [*docker, "container", "inspect", "--format", "{{.State.Status}}", container],
                    text=True, timeout=5,
                ).strip()
                if observed == "running":
                    return status, container, execution["supervisor_pid"]
            time.sleep(0.02)
        raise AssertionError("The test did not observe a supervised running container")

    def approve(self, run, attempt, runner):
        return self.confirm(
            ("approve", "--store", self.store, "--run", run, "--attempt", attempt, *runner),
            "approve",
        )

    def scope_revision_argv(self, run, revision, scope, reason, request_id=None):
        paths = [arg for path in scope for arg in ("--scope", path)] if scope else ["--all"]
        return ("revise-scope", "--store", self.store, "--run", run, "--revision", revision,
                "--request-id", request_id or str(uuid.uuid4()), "--reason", reason, *paths)

    def confirm(self, arguments, word, env=None, before_confirm=None):
        master, slave = pty.openpty()
        try:
            with subprocess.Popen(
                [BINARY, "--full", *arguments],
                cwd=self.repo, stdin=slave, stderr=slave, stdout=subprocess.PIPE, text=True,
                env=env,
            ) as process:
                try:
                    prompt = b""
                    while f"Type {word} to proceed:".encode() not in prompt:
                        if not select.select([master], [], [], 5)[0]:
                            raise RuntimeError(f"confirmation prompt unavailable: {prompt!r}")
                        prompt += os.read(master, 4096)
                    if before_confirm:
                        before_confirm()
                    os.write(master, f"{word}\n".encode())
                    stdout, _ = process.communicate(timeout=10)
                    if process.returncode:
                        raise RuntimeError(f"confirmation failed: {stdout}")
                    return json.loads(stdout)
                finally:
                    if process.poll() is None:
                        process.kill()
        finally:
            os.close(slave)
            os.close(master)


def request(operation, **values):
    if operation != "inspect":
        values.setdefault("request_id", str(uuid.uuid4()))
    return {"schema_version": 1, "operation": operation, **values}


def opening(tree):
    return request("submit", input={
        "kind": "open", "repository": ".", "baseline": tree,
        "policy_ref": tree, "scope": ["src"],
    })


def docker_argv(runner):
    return [runner[runner.index("--container-client") + 1], "--host",
            f'unix://{runner[runner.index("--container-socket") + 1]}']


@contextmanager
def review_endpoint(draft, observe=None, reply_after_tool=None):
    class Provider(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            if not self.path.startswith("/v1/messages"):
                self.send_error(404)
                return
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            if observe:
                observe(payload)
            name = next((tool["name"] for tool in payload.get("tools", [])), "")
            text_reply = reply_after_tool is not None and (draft is None or any(
                isinstance(block, dict) and block.get("type") == "tool_result"
                for message in payload["messages"] for block in message.get("content", [])
            ))
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()

            def event(kind, **fields):
                self.wfile.write(f'event: {kind}\ndata: {json.dumps({"type": kind, **fields})}\n\n'.encode())

            event("message_start", message={
                "id": "msg_test_review", "type": "message", "role": "assistant",
                "model": "claude-haiku-4-5", "content": [], "stop_reason": None,
                "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 0},
            })
            if text_reply:
                event("content_block_start", index=0, content_block={"type": "text", "text": ""})
                event("content_block_delta", index=0, delta={"type": "text_delta", "text": reply_after_tool})
            else:
                event("content_block_start", index=0, content_block={
                    "type": "tool_use", "id": "toolu_test_review", "name": name, "input": {},
                })
                event("content_block_delta", index=0, delta={
                    "type": "input_json_delta", "partial_json": json.dumps(draft),
                })
            event("content_block_stop", index=0)
            event("message_delta", delta={"stop_reason": "end_turn" if text_reply else "tool_use", "stop_sequence": None},
                  usage={"output_tokens": 1})
            event("message_stop")

    with ThreadingHTTPServer(("127.0.0.1", 0), Provider) as provider:
        Thread(target=provider.serve_forever, daemon=True).start()
        try:
            yield f"http://127.0.0.1:{provider.server_port}"
        finally:
            provider.shutdown()


def review_args(fixture, action, run):
    return ("evaluate", action, "--store", fixture.store, "--run", run, "--request-id", str(uuid.uuid4()))


def submit_review(fixture, run, assignment, review, *, attested):
    args = review_args(fixture, "record", run)
    submission = {"schema_version": 1, "assignment_id": assignment, "review": review}
    if not attested:
        return json.loads(fixture.cli(*args, payload=json.dumps(submission)).stdout)
    draft = fixture.store.parent / "review-return.json"
    draft.write_text(json.dumps(submission), encoding="utf-8")
    return fixture.confirm((*args, "--draft", draft, "--reviewer-session", "fixture-session",
                            "--reviewer-evidence", "controlled reviewer session record"), "attest")


class Conformance(unittest.TestCase):
    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_local_delivery_binds_required_evidence_and_rechecks_target(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        draft = {"findings": [], "coverage_gaps": []}
        target_ref = "refs/haydn-test/target"
        policy_ref = "refs/haydn-test/policy"
        with tempfile.TemporaryDirectory(dir=Path.home()) as directory:
            fixture = Fixture(directory)
            baseline = fixture.tree({
                "CONTRIBUTING.md": "Run the named export verifier and an independent review before delivering.\n",
                "clients/CONTRIBUTING.md": "Review the downstream CSV reader's compatibility.\n",
                ".haydn.toml": (
                    'schema_version = 1\n'
                    f'[delivery]\ntarget_ref = "{target_ref}"\npolicy_ref = "{policy_ref}"\n'
                    'required_verifiers = ["export"]\nindependent_review = true\n'
                    '[[verifications]]\nid = "smoke"\nstage = "verify"\n'
                    'argv = ["/bin/sh", "-c", "test -f src/export.csv"]\ncriterion = "CONTRIBUTING.md"\n'
                    '[[verifications]]\nid = "totals"\nstage = "verify"\n'
                    'argv = ["/bin/sh", "-c", "test \\"$(tail -n 1 src/export.csv)\\" = 1,3"]\n'
                    'criterion = "CONTRIBUTING.md"\n'
                    '[[verifications]]\nid = "export"\nstage = "verify"\n'
                    'argv = ["/bin/sh", "verify.sh"]\ncriterion = "CONTRIBUTING.md"\n'
                    '[verifications.case_report]\nformat = "tap13"\n'
                    'required_cases = ["populated header", "empty header"]\n'
                    'verifier_inputs = ["verify.sh"]\n'
                ),
                "verify.sh": (
                    "printf 'TAP version 13\\n1..2\\n'\n"
                    'failed=0\n'
                    'if test "$(head -n 1 src/export.csv)" = id,total; then\n'
                    "  printf 'ok 1 - populated header\\n'\n"
                    "else\n  printf 'not ok 1 - populated header\\n'\n  failed=1\nfi\n"
                    'if test "$(cat src/empty.csv)" = id,total; then\n'
                    "  printf 'ok 2 - empty header\\n'\n"
                    "else\n  printf 'not ok 2 - empty header\\n'\n  failed=1\nfi\n"
                    'exit "$failed"\n'
                ),
                "src/export.csv": "total,id\n3,1\n",
                "src/empty.csv": "id,total\n",
            })
            with_finding = fixture.tree({"src/export.csv": "id,total\n1,7\n"})
            candidate = fixture.tree({"src/export.csv": "id,total\n1,3\n"})
            changed_policy = fixture.tree({"CONTRIBUTING.md": "Proposed policy change.\n"})
            fixture.git("update-ref", target_ref, baseline)
            fixture.git("update-ref", policy_ref, baseline)
            opened = opening(target_ref)
            opened["input"]["policy_ref"] = policy_ref
            run = fixture.request(opened)["run_id"]

            def inspect():
                return fixture.request(request("inspect", run_id=run))

            def preview(subject=candidate):
                return fixture.request(request("inspect", run_id=run, delivery_subject=subject))

            def reasons(subject=candidate):
                return {block["requirement"]: block["reason"] for block in preview(subject)["evidence"]["blockers"]}

            def run_verifier(verifier, subject):
                reserve = fixture.request(request(
                    "submit", run_id=run, expected_revision=inspect()["revision"],
                    input={"kind": "reserve", "subject": subject, "verifier": verifier},
                ))
                attempt = reserve["attempt_id"]
                self.assertEqual(fixture.approve(run, attempt, runner)["disposition"], "approved")
                result = fixture.request(request("launch", run_id=run, attempt_id=attempt), runner)
                self.assertEqual(result["disposition"], "launch_claimed")
                return attempt

            rounds = []

            def evaluate(subject, attested=True):
                # Past three rounds with a blocker standing, the loop asks to
                # be continued on purpose (ADR 0098).
                rounds.append(subject)
                released = fixture.confirm(
                    (*review_args(fixture, "prepare", run), "--subject", subject),
                    "continue" if len(rounds) > 3 else "review")
                self.assertEqual(released["disposition"], "evaluation_claimed")
                recorded = submit_review(fixture, run, released["evaluation_id"], draft, attested=attested)
                self.assertEqual(recorded["disposition"], "evaluation_recorded")
                return recorded["evaluation_id"]

            def deliver_args():
                return ("deliver", "--store", fixture.store, "--run", run, "--subject", candidate,
                        "--request-id", str(uuid.uuid4()))

            self.assertEqual(reasons(), {"export": "receipt_missing", "independent_review": "review_missing"})
            run_verifier("smoke", candidate)
            self.assertEqual(reasons()["export"], "receipt_missing")
            run_verifier("export", baseline)
            self.assertEqual(reasons(baseline)["export"], "command_unsuccessful")
            run_verifier("export", with_finding)
            draft["findings"] = [{
                "title": "The export total changes",
                "impact": "The original total of 3 is replaced by 7.",
                "location": {"side": "candidate", "path": "src/export.csv", "start_line": 2, "end_line": 2},
            }]
            finding = evaluate(with_finding) + ".1"
            open_finding = {f"finding:{finding}": "finding_undisposed"}
            self.assertEqual(reasons(with_finding), open_finding)
            draft["findings"] = []
            evaluate(with_finding)
            # A later round that leaves the finding out, with no decision on it,
            # has dropped it: still open, and named so (ADR 0098).
            open_finding = {f"finding:{finding}": "finding_dropped"}
            self.assertEqual(reasons(with_finding), open_finding)
            attempt = run_verifier("export", candidate)
            self.assertEqual(reasons(), {**open_finding, "independent_review": "review_missing"})

            def correct(attempt):
                return fixture.request(request(
                    "submit", run_id=run, expected_revision=inspect()["revision"],
                    input={"kind": "dispose_finding", "finding_id": finding, "criterion": "CONTRIBUTING.md",
                           "disposition": {"kind": "corrected", "subject": candidate,
                                           "verified_by": {"kind": "attempt", "attempt_id": attempt}}},
                ))

            # export also passed on the reviewed tree, so it cannot show the correction.
            self.assertEqual(correct(attempt)["disposition"], "rejected")
            run_verifier("totals", with_finding)
            corrected = correct(run_verifier("totals", candidate))
            self.assertEqual(corrected["disposition"], "finding_disposed", corrected)
            self.assertEqual(reasons(), {"independent_review": "review_missing"})
            draft["coverage_gaps"] = ["Review of an affected caller is still pending."]
            evaluate(candidate)
            self.assertEqual(reasons(), {"independent_review": "review_coverage_pending"})
            draft["coverage_gaps"] = []
            evaluate(candidate, attested=False)
            self.assertEqual(reasons(), {"independent_review": "review_independence_unverified"})
            evaluation = evaluate(candidate)
            self.assertEqual(preview()["disposition"], "delivery_ready")
            self.assertEqual(preview(changed_policy)["evidence"]["blockers"][0]["reason"],
                             "candidate_outside_run_scope")

            def revise(paths):
                return fixture.confirm(fixture.scope_revision_argv(
                    run, inspect()["revision"], paths, "Exercise the affected review criteria",
                ), "revise")

            self.assertEqual(revise(["src", "analyses"])["disposition"], "scope_revised")
            self.assertEqual(preview()["evidence"]["independent_evaluation_id"], evaluation)
            self.assertEqual(revise(["src", "clients"])["disposition"], "scope_revised")
            self.assertEqual(reasons(), {"independent_review": "review_criteria_changed"})
            self.assertEqual(revise(["src"])["disposition"], "scope_revised")
            self.assertEqual(preview()["evidence"]["independent_evaluation_id"], evaluation)

            challenged = deliver_args()
            refusal = fixture.confirm(challenged, "deliver", before_confirm=lambda: (
                fixture.git("update-ref", target_ref, candidate)
            ))
            self.assertEqual(refusal["disposition"], "delivery_pending")
            self.assertEqual([(b["requirement"], b["reason"]) for b in refusal["evidence"]["blockers"]],
                             [("target", "target_changed")])
            self.assertIn("target ref", refusal["evidence"]["blockers"][0]["hint"])
            self.assertEqual(inspect()["deliveries"], [])
            fixture.git("update-ref", target_ref, baseline)
            self.assertEqual(json.loads(fixture.cli(*challenged).stdout), refusal)
            fixture.git("update-ref", policy_ref, changed_policy)
            self.assertEqual(reasons(), {"policy": "policy_changed"})
            fixture.git("update-ref", policy_ref, baseline)
            refs = fixture.git("show-ref")
            index = (fixture.repo / ".git/index").read_bytes()
            args = deliver_args()
            delivered = fixture.confirm(args, "deliver")
            self.assertEqual(delivered["disposition"], "local_delivery_recorded")
            self.assertEqual(delivered["evidence"]["subject"], candidate)
            self.assertEqual(delivered["evidence"]["verifier_attempts"], [["export", attempt]])
            self.assertEqual(delivered["evidence"]["independent_evaluation_id"], evaluation)
            self.assertEqual(delivered["evidence"]["observed_policy_tree"], baseline)
            self.assertEqual(delivered["evidence"]["observed_target_tree"], baseline)
            self.assertEqual(json.loads(fixture.cli(*args).stdout), delivered)
            self.assertEqual(len(inspect()["deliveries"]), 1)
            self.assertEqual(fixture.git("show-ref"), refs)
            self.assertEqual((fixture.repo / ".git/index").read_bytes(), index)

    def test_released_review_packet_is_pinned_and_ordinary_return_is_admitted_once(self):
        with tempfile.TemporaryDirectory() as directory:
            fixture = Fixture(directory)
            baseline = fixture.tree({
                "CONTRIBUTING.md": "The approved interface is stable. APPROVED_CRITERIA_SAMPLE\n",
                "src/interface.txt": "before\n",
                "src/unchanged.md": "UNRELATED_TRACKED_SAMPLE\n",
            })
            subject = fixture.tree({"src/interface.txt": "after\n"})
            (fixture.repo / "implementer-report.md").write_text("WITHHELD_IMPLEMENTER_SAMPLE\n")
            run = fixture.request(opening(baseline))["run_id"]
            attempted = fixture.request(request("prepare_review", run_id=run, subject=subject))
            self.assertEqual(attempted["disposition"], "rejected")
            args = (*review_args(fixture, "prepare", run), "--subject", subject)
            self.assertNotEqual(fixture.cli(*args, check=False).returncode, 0)
            ref = "refs/haydn-test/candidate"
            fixture.git("update-ref", ref, subject)
            released = fixture.confirm((*args[:-1], ref), "review",
                                       before_confirm=lambda: fixture.git("update-ref", ref, baseline))
            assignment = released["assignment"]
            identity = assignment["assignment_id"]
            self.assertEqual(identity, released["evaluation_id"])
            self.assertEqual(assignment["packet"]["candidate"], subject)
            self.assertEqual(assignment["packet"]["baseline"], baseline)
            self.assertIn("APPROVED_CRITERIA_SAMPLE", json.dumps(assignment["packet"]))
            self.assertNotIn("UNRELATED_TRACKED_SAMPLE", json.dumps(assignment["packet"]))
            self.assertNotIn("WITHHELD_IMPLEMENTER_SAMPLE", json.dumps(assignment["packet"]))
            self.assertIn("findings", assignment["review_schema"]["properties"])
            self.assertNotIn("assignment", json.loads(fixture.cli(*args[:-1], ref).stdout))

            valid = {"schema_version": 1, "assignment_id": identity,
                     "review": {"findings": [], "coverage_gaps": []}}
            record = review_args(fixture, "record", run)
            draft_path = fixture.store.parent / "draft.json"
            draft_path.write_text(json.dumps(valid))
            unconfirmed = fixture.cli(*record, "--draft", draft_path, "--reviewer-session", "session",
                                       "--reviewer-evidence", "unconfirmed claim", check=False)
            self.assertNotEqual(unconfirmed.returncode, 0)
            invalid = json.loads(json.dumps(valid))
            invalid["review"]["findings"] = [{"title": "Unsupported claim", "impact": "Out of packet",
                "location": {"side": "candidate", "path": "src/unchanged.md", "start_line": 1, "end_line": 1}}]
            rejected = fixture.cli(*record, payload=json.dumps(invalid), check=False)
            self.assertIn("source was not included in the review packet", rejected.stderr)
            duplicate = json.dumps(valid).replace('"findings": []', '"findings": [], "findings": []')
            self.assertIn("duplicate member name", fixture.cli(*record, payload=duplicate, check=False).stderr)

            def admit():
                return json.loads(fixture.cli(*record, payload=json.dumps(valid)).stdout)

            observed = admit()
            self.assertEqual(observed["disposition"], "evaluation_recorded")
            self.assertEqual(observed["independence"]["status"], "unverified")
            self.assertEqual(admit(), observed)
            state = fixture.request(request("inspect", run_id=run))
            self.assertEqual(len(state["evaluations"]), 1)
            self.assertEqual(state["evaluations"][0]["state"], "observed")
            lookup = fixture.request(request("inspect", run_id=run, request_id=record[-1]))
            self.assertEqual(lookup["decision"], observed)

            prepare = (*review_args(fixture, "prepare", run), "--subject", subject)
            later = fixture.confirm(prepare, "review")
            revision = fixture.request(request("inspect", run_id=run))["revision"]
            revised = fixture.confirm(fixture.scope_revision_argv(
                run, revision, ["src/interface.txt"], "Narrow review scope",
            ), "revise")
            self.assertEqual(revised["disposition"], "scope_revised")
            stale = submit_review(fixture, run, later["evaluation_id"], valid["review"], attested=False)
            self.assertEqual(stale["disposition"], "stale")


    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_verification_distinguishes_case_coverage_from_command_success(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        with tempfile.TemporaryDirectory(dir=Path.home()) as directory:
            fixture = Fixture(directory)
            verifier = """set -eu
mode="$(cat src/report-mode)"
printf 'TAP version 13\\n'
if test "$mode" = none; then
    printf '1..0 # SKIP no cases selected\\n'
    exit 0
fi
if test "$mode" = conflict; then
    printf '1..3\\n'
else
    printf '1..2\\n'
fi
failed=0
if test "$(head -n 1 src/populated.csv)" = 'id,total'; then
    printf 'ok 1 - populated header\\n'
else
    printf 'not ok 1 - populated header\\n'
    failed=1
fi
if test "$mode" = skip; then
    printf 'ok 2 - empty header # SKIP fixture unavailable\\n'
elif test "$(cat src/empty.csv)" = 'id,total'; then
    printf 'ok 2 - empty header\\n'
else
    printf 'not ok 2 - empty header\\n'
    failed=1
fi
if test "$mode" = conflict; then
    printf 'not ok 3 - additional check\\n'
fi
exit "$failed"
"""
            baseline = fixture.tree({
                ".haydn.toml": (
                    'schema_version = 1\n[[verifications]]\nid = "export"\nstage = "verify"\n'
                    'argv = ["/bin/sh", "verify.sh"]\ncriterion = "CONTRIBUTING.md"\n'
                    '[verifications.case_report]\nformat = "tap13"\n'
                    'required_cases = ["populated header", "empty header"]\n'
                    'verifier_inputs = ["verify.sh"]\n'
                ),
                "CONTRIBUTING.md": "Verify the column order for both export modes with verify.sh.\n",
                "verify.sh": verifier,
                "src/populated.csv": "total,id\n3,1\n",
                "src/empty.csv": "id,total\n",
                "src/report-mode": "normal\n",
            })
            candidate = fixture.tree({"src/populated.csv": "id,total\n1,3\n"})
            changed_verifier = fixture.tree({"verify.sh": verifier + "# Proposed verifier edit\n"})
            skipped = fixture.tree({"verify.sh": verifier, "src/report-mode": "skip\n"})
            conflicting = fixture.tree({"src/report-mode": "conflict\n"})
            none_selected = fixture.tree({"src/report-mode": "none\n"})
            setup = opening(baseline)
            setup["input"]["scope"] = []
            run = fixture.request(setup)["run_id"]

            def verification(tree):
                result = fixture.request(request("inspect", run_id=run, verification_subject=tree))
                self.assertEqual(result["subject"], tree)
                return result

            self.assertEqual(verification(candidate)["checks"][0]["disposition"], "receipt_missing")
            for tree, process_outcome, states, eligibility in (
                (baseline, "command_failed", ["failed", "passed"], "command_unsuccessful"),
                (skipped, "command_succeeded", ["passed", "skipped"], "case_evidence_pending"),
                (none_selected, "command_succeeded", ["missing", "missing"], "case_evidence_pending"),
                (changed_verifier, "command_succeeded", ["passed", "passed"], "verifier_inputs_changed"),
                (conflicting, "command_succeeded", ["passed", "passed"], "suite_report_conflicts_with_exit"),
                (candidate, "command_succeeded", ["passed", "passed"], "configured_cases_reported_pass"),
            ):
                with self.subTest(eligibility=eligibility):
                    prior = verification(tree)
                    reserved = fixture.request(request(
                        "submit", run_id=run, expected_revision=prior["revision"],
                        input={"kind": "reserve", "verifier": "export", "subject": tree},
                    ))
                    attempt = reserved["attempt_id"]
                    self.assertEqual(fixture.approve(run, attempt, runner)["disposition"], "approved")
                    launched = fixture.request(request("launch", run_id=run, attempt_id=attempt), runner)
                    self.assertEqual(launched["disposition"], "launch_claimed")
                    result = verification(tree)
                    self.assertEqual(verification(tree), result)
                    self.assertEqual(len(result["checks"]), 1)
                    check = result["checks"][0]
                    self.assertEqual(check["disposition"], eligibility)
                    self.assertEqual(check["attempt_id"], attempt)
                    self.assertEqual(check["receipt"]["outcome"], process_outcome)
                    self.assertEqual(
                        [case["disposition"] for case in check["receipt"]["case_report"]["cases"]], states,
                    )
                    if eligibility == "verifier_inputs_changed":
                        self.assertEqual(check["affected_verifier_inputs"], ["verify.sh"])

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_reconcile_recovers_the_same_container_after_cli_interruption(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        started = datetime.now(timezone.utc)
        docker = docker_argv(runner)
        with tempfile.TemporaryDirectory(dir=Path.home()) as directory:
            fixture = Fixture(directory)
            baseline = fixture.tree({
                "CONTRIBUTING.md": "CSV verification uses /bin/sh verify.sh.\n",
                "verify.sh": "printf 'first\\n'\nsleep 3\nprintf 'last\\n'\nprintf 'case failure\\n' >&2\nexit 9\n",
            })
            opened = fixture.request(opening(baseline))
            run = opened["run_id"]

            def inspect():
                return fixture.request(request("inspect", run_id=run))

            def reserve(options):
                reserved = fixture.request(request(
                    "submit", run_id=run, expected_revision=inspect()["revision"],
                    input={"kind": "propose", "source": "CONTRIBUTING.md", "subject": baseline,
                           "binding": {"id": "check", "stage": "verify", "argv": ["/bin/sh", "verify.sh"],
                                       "criterion": "CONTRIBUTING.md"}},
                ))
                attempt = reserved["attempt_id"]
                self.assertEqual(fixture.approve(run, attempt, options)["disposition"], "approved")
                return attempt

            missing_runner = runner.copy()
            missing_runner[runner.index("--runner-image") + 1] = "sha256:" + "0" * 64
            missing_attempt = reserve(missing_runner)
            fixture.request(request("launch", run_id=run, attempt_id=missing_attempt), missing_runner)
            preflight = inspect()["attempts"][-1]
            self.assertEqual(preflight["receipt"]["outcome"], "launch_unavailable")
            self.assertIsNone(preflight.get("execution"))

            attempt = reserve(runner)
            launch = request("launch", run_id=run, attempt_id=attempt)
            container = None
            try:
                with fixture.launch_client(launch, runner) as client:
                    status, container, supervisor = fixture.running_container(run, docker)
                    running_revision = status["revision"]
                    self.assertNotEqual(client.pid, supervisor)
                    os.killpg(client.pid, signal.SIGKILL)
                    self.assertLess(client.wait(timeout=10), 0)
                    self.assertEqual(client.stdout.read(), "")
                    self.assertEqual(os.getpgid(supervisor), supervisor)
                    os.kill(supervisor, signal.SIGKILL)

                replayed = fixture.request(launch, runner)
                self.assertEqual(replayed["disposition"], "launch_claimed")
                self.assertEqual(fixture.request(request("reconcile", run_id=run, attempt_id=attempt))
                                 ["disposition"], "pending")
                self.assertEqual(fixture.request(request("reconcile", run_id=run, attempt_id=attempt), runner)
                                 ["disposition"], "pending")
                code = subprocess.check_output([*docker, "container", "wait", container], text=True, timeout=10)
                self.assertEqual(code.strip(), "9")

                reconcile = request("reconcile", run_id=run, attempt_id=attempt)
                with ThreadPoolExecutor(max_workers=2) as pool:
                    results = list(pool.map(lambda _: fixture.request(reconcile, runner), range(2)))
                observed = results[0]
                self.assertEqual(observed, results[1])
                self.assertEqual(observed["disposition"], "observed")
                receipt = observed["receipt"]
                self.assertEqual(receipt["provider_execution_id"], container)
                self.assertEqual(receipt["exit_code"], 9)
                self.assertEqual(receipt["stdout"]["text"], "first\nlast\n")
                self.assertEqual(receipt["stderr"]["text"], "case failure\n")
                self.assertEqual(fixture.request(reconcile, runner), observed)
                status = inspect()
                self.assertEqual(status["attempts"][-1]["receipt"], receipt)
                self.assertEqual(status["revision"], observed["observed_revision"])
                self.assertEqual(int(status["revision"]), int(running_revision) + 1)
                self.assertNotEqual(subprocess.run(
                    [*docker, "container", "inspect", container], capture_output=True, timeout=5,
                ).returncode, 0)
                # The engine runs on its own clock, which can drift from this
                # one; the attempt label alone selects the events.
                for _ in range(10):
                    events = subprocess.check_output([
                        *docker, "events", "--since", (started - timedelta(minutes=5)).isoformat(),
                        "--until", subprocess.check_output(
                            [*docker, "info", "--format", "{{.SystemTime}}"], text=True, timeout=10).strip(),
                        "--filter", f"label=org.haydn.attempt={attempt}",
                        "--filter", "event=start", "--format", "{{.Actor.ID}}",
                    ], text=True, timeout=10)
                    if events.strip():
                        break
                    time.sleep(0.5)
                self.assertEqual(events.splitlines(), [container])
            finally:
                if container:
                    subprocess.run([*docker, "container", "rm", "--force", container],
                                   capture_output=True, timeout=5)

    @unittest.skipUnless(
        os.environ.get("HAYDN_TEST_RUNNER") and os.environ.get("HAYDN_TEST_DEADLINE"),
        "requires the local Docker runner and a real 60-second deadline trial",
    )
    def test_deadline_survives_launch_client_process_group_exit(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        docker = docker_argv(runner)
        with tempfile.TemporaryDirectory(dir=Path.home()) as directory:
            fixture = Fixture(directory)
            tree = fixture.tree({
                "CONTRIBUTING.md": "Run /bin/sh verify.sh.\n",
                "verify.sh": "printf 'entered\\n'\nsleep 85\n",
            })
            opened = fixture.request(opening(tree))
            run = opened["run_id"]
            attempt = fixture.request(request(
                "submit", run_id=run, expected_revision=opened["decided_revision"],
                input={"kind": "propose", "source": "CONTRIBUTING.md", "subject": tree,
                       "binding": {"id": "deadline-check", "stage": "verify", "argv": ["/bin/sh", "verify.sh"],
                                   "criterion": "CONTRIBUTING.md"}},
            ))["attempt_id"]
            self.assertEqual(fixture.approve(run, attempt, runner)["disposition"], "approved")
            rejected = fixture.cli("supervise", "--store", fixture.store, "--run", run,
                                   "--attempt", attempt, *runner, payload=str(uuid.uuid4()), check=False)
            self.assertNotEqual(rejected.returncode, 0)
            launch = request("launch", run_id=run, attempt_id=attempt)
            container = None
            try:
                with fixture.launch_client(launch, runner) as client:
                    _, container, supervisor = fixture.running_container(run, docker)
                    self.assertNotEqual(supervisor, client.pid)
                    os.killpg(client.pid, signal.SIGKILL)
                    self.assertLess(client.wait(timeout=10), 0)
                    self.assertEqual(os.getpgid(supervisor), supervisor)
                self.assertEqual(fixture.request(launch, runner)["disposition"], "launch_claimed")
                exit_code = subprocess.check_output(
                    [*docker, "container", "wait", container], text=True, timeout=75,
                ).strip()
                self.assertEqual(exit_code, "137")
                deadline = time.monotonic() + 6
                while time.monotonic() < deadline:
                    status = fixture.request(request("inspect", run_id=run))["attempts"][-1]
                    if status["disposition"] == "finished":
                        receipt = status["receipt"]
                        self.assertEqual(receipt["provider_execution_id"], container)
                        self.assertEqual(receipt["outcome"], "deadline_exceeded")
                        self.assertEqual(receipt["stdout"]["text"], "entered\n")
                        break
                    time.sleep(0.05)
                else:
                    self.fail("Supervisor did not commit the deadline receipt")
            finally:
                if container:
                    subprocess.run([*docker, "container", "rm", "--force", container],
                                   capture_output=True, timeout=5)

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_checkpoints_hold_and_step_across_concurrent_cli_processes(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        started = datetime.now(timezone.utc)
        with tempfile.TemporaryDirectory(dir=Path.home()) as directory:
            fixture = Fixture(directory)
            baseline = fixture.tree({
                "CONTRIBUTING.md": "Run /bin/sh verify.sh before delivery.\n",
                "verify.sh": "sleep 2\nprintf 'covered\\n'\n",
            })
            run = fixture.request(opening(baseline))["run_id"]

            def inspect():
                return fixture.request(request("inspect", run_id=run))

            def submit(kind, **inputs):
                return fixture.request(request(
                    "submit", run_id=run, expected_revision=inspect()["revision"],
                    input={"kind": kind, **inputs},
                ))

            def control(hold, action, *args, request_id=None):
                return fixture.confirm((
                    "checkpoint", "--store", fixture.store, "--run", run,
                    "--hold", hold, "--revision", inspect()["revision"],
                    "--request-id", request_id or str(uuid.uuid4()), action, *args,
                ), "confirm")

            def reserve():
                selection = submit(
                    "propose", source="CONTRIBUTING.md", subject=baseline,
                    binding={"id": "check", "stage": "verify", "argv": ["/bin/sh", "verify.sh"],
                             "criterion": "CONTRIBUTING.md"},
                )
                attempt = selection["attempt_id"]
                self.assertEqual(fixture.approve(run, attempt, runner)["disposition"], "approved")
                return attempt

            withdrawn = submit("arm_checkpoint", verifier="check")["checkpoint_id"]
            self.assertEqual(control(withdrawn, "withdraw")["disposition"], "withdrawn")
            unrelated = submit("arm_checkpoint", verifier="another")["checkpoint_id"]
            reason = "Confirm the verifier's approved CSV criteria before running it."
            first = submit("arm_checkpoint", verifier="check", reason=reason)["checkpoint_id"]
            attempt = reserve()
            second = submit("arm_checkpoint")["checkpoint_id"]
            held_request = request("launch", run_id=run, attempt_id=attempt)
            held = fixture.request(held_request, runner)
            self.assertEqual(held["disposition"], "checkpoint_held")
            self.assertEqual(held["checkpoint_ids"], [first, second])
            self.assertEqual(inspect()["next"], "checkpoint_held")
            self.assertEqual(submit(
                "control_checkpoint", hold_id=first, control={"action": "step", "attempt_id": attempt},
            )["disposition"], "rejected")
            step_id = str(uuid.uuid4())
            step = control(first, "step", "--attempt", attempt, request_id=step_id)
            self.assertEqual(step["disposition"], "step_allowed")
            self.assertEqual(control(first, "step", "--attempt", attempt)["disposition"], "step_exists")
            self.assertEqual(
                fixture.request(request("launch", run_id=run, attempt_id=attempt), runner)["checkpoint_ids"],
                [second],
            )
            self.assertEqual(control(second, "continue")["disposition"], "continued")
            self.assertEqual(fixture.request(held_request, runner), held)
            with ThreadPoolExecutor(max_workers=2) as pool:
                pending = [
                    pool.submit(fixture.request, request("launch", run_id=run, attempt_id=attempt), runner)
                    for _ in range(2)
                ]
                for _ in range(50):
                    if inspect()["attempts"][-1]["disposition"] == "running":
                        break
                    time.sleep(0.01)
                else:
                    self.fail("A coordinator did not claim launch")
                # The launching process records its execution after the claim,
                # once the tree is in the container, so a revision read a moment
                # ago may be stale; each retry reads the current one.
                def fresh(write):
                    for _ in range(100):
                        written = write()
                        if written["disposition"] != "stale":
                            return written
                        time.sleep(0.05)
                    return written

                late = fresh(lambda: submit("arm_checkpoint", verifier="check"))
                self.assertEqual(late["claimed_attempt_ids"], [attempt])
                self.assertEqual(
                    fresh(lambda: control(late["checkpoint_id"], "withdraw"))["disposition"], "withdrawn")
                self.assertEqual(control(first, "continue")["disposition"], "pending")
                self.assertEqual(
                    {task.result()["disposition"] for task in pending},
                    {"launch_claimed", "attempt_already_disposed"},
                )
            status = inspect()
            checkpoints = {item["id"]: item for item in status["checkpoints"]}
            self.assertEqual(checkpoints[first]["state"], "held")
            self.assertEqual(checkpoints[first]["reason"], reason)
            self.assertEqual(checkpoints[first]["step"], {"attempt_id": attempt, "consumed": True})
            recovered = fixture.request(request("inspect", run_id=run, request_id=step_id))
            self.assertEqual(recovered["decision"], step)
            other_run = fixture.request(opening(baseline))["run_id"]
            self.assertEqual(fixture.request(
                request("inspect", run_id=other_run, request_id=step_id),
            )["disposition"], "pending")
            self.assertEqual(checkpoints[second]["state"], "released")
            self.assertEqual(checkpoints[unrelated]["state"], "armed")
            self.assertEqual(status["attempts"][-1]["receipt"]["stdout"]["text"], "covered\n")
            docker = docker_argv(runner)
            events = subprocess.check_output([
                *docker, "events", "--since", started.isoformat(),
                "--until", datetime.now(timezone.utc).isoformat(),
                "--filter", f"label=org.haydn.attempt={attempt}",
                "--filter", "event=start", "--format", "{{.Action}}",
            ], text=True, timeout=10)
            self.assertEqual(events.splitlines(), ["start"])
            next_attempt = reserve()
            again = fixture.request(request("launch", run_id=run, attempt_id=next_attempt), runner)
            self.assertEqual(again["checkpoint_ids"], [first])
            self.assertEqual(control(first, "step", "--attempt", next_attempt)["disposition"], "step_allowed")
            self.assertEqual(control(first, "continue")["disposition"], "continued")
            self.assertEqual(inspect()["next"], "select_verifier")
            retired = fixture.request(request("launch", run_id=run, attempt_id=next_attempt), runner)
            self.assertEqual(retired["state"], "retired")
            next_attempt = reserve()
            launched = fixture.request(request("launch", run_id=run, attempt_id=next_attempt), runner)
            self.assertEqual(launched["disposition"], "launch_claimed")

    def test_review_output_schema_and_source_validation(self):
        with tempfile.TemporaryDirectory() as directory:
            fixture = Fixture(directory)
            baseline = fixture.tree({"src/export": "id,total\n"})
            candidate = fixture.tree({"src/export": "total,id\n"})
            schema = json.loads(fixture.cli("review-schema").stdout)
            self.assertEqual(set(schema["required"]), {"findings", "coverage_gaps"})
            self.assertFalse(schema["additionalProperties"])
            args = ("validate-review", "--base", baseline, "--candidate", candidate)
            location = {"side": "candidate", "path": "src/export", "start_line": 1, "end_line": 1}
            draft = {
                "findings": [{
                    "title": "Header order changes",
                    "impact": "Consumers reading the first field as ID receive the total.",
                    "location": location,
                }],
                "coverage_gaps": ["The empty-export test has not run."],
            }
            result = fixture.cli(*args, payload="```json\n" + json.dumps(draft) + "\n```")
            validated = json.loads(result.stdout)
            self.assertEqual(validated["candidate"], candidate)
            self.assertEqual(validated["review"], draft)
            for change, expected in (
                ({"end_line": 2}, "findings[0].location"),
                ({"path": "src/missing"}, "findings[0].location.path"),
                ({"side": "unknown"}, "findings[0].location.side"),
            ):
                original = location.copy()
                location.update(change)
                rejected = fixture.cli(*args, payload=json.dumps(draft), check=False)
                self.assertNotEqual(rejected.returncode, 0)
                self.assertIn(expected, rejected.stderr)
                location.update(original)

    def test_version_reports_the_contract_and_its_input_schemas(self):
        with tempfile.TemporaryDirectory() as directory:
            fixture = Fixture(directory)
            report = json.loads(fixture.cli("version", "--json").stdout)
            self.assertEqual(report["name"], "haydn")
            self.assertIsInstance(report["contract_version"], int)
            for command in ("discover", "coordinator", "evaluate prepare", "schema"):
                self.assertIn(command, report["commands"])
            self.assertNotIn("supervise", report["commands"])
            names = [entry["name"] for entry in report["schemas"]]
            self.assertEqual(names, ["review", "coordinator-request", "policy", "receipt"])
            for name in names:
                schema = json.loads(fixture.cli("schema", name).stdout)
                self.assertIn("$schema", schema)
            self.assertEqual(
                json.loads(fixture.cli("schema", "review").stdout),
                json.loads(fixture.cli("review-schema").stdout),
            )
            unknown = fixture.cli("schema", "nope", check=False)
            self.assertNotEqual(unknown.returncode, 0)
            self.assertIn("unknown schema", unknown.stderr)

    def test_command_outputs_match_their_published_schemas(self):
        with tempfile.TemporaryDirectory() as directory:
            fixture = Fixture(directory)
            baseline = fixture.tree({
                "CONTRIBUTING.md": "Verify with /bin/sh test.sh.\n", "src/export": "id,total\n",
                "src/lib.rs": "fn a() { b(); }\n",
            })
            candidate = fixture.tree({
                "src/export": "total,id\n", "src/lib.rs": "fn a(x: bool) { if x { b(); } }\n",
            })
            location = {"side": "candidate", "path": "src/export", "start_line": 1, "end_line": 1}
            draft = {
                "findings": [{"title": "Order", "impact": "Columns swap.", "location": location}],
                "coverage_gaps": [],
            }
            trees = ("--base", baseline, "--candidate", candidate)

            def report(*argv, payload=None):
                return json.loads(fixture.cli(*argv, payload=payload).stdout)

            outputs = {
                "version": report("version", "--json"),
                "discover": report(
                    "discover", "--repo", ".", "--policy-ref", baseline,
                    "--instruction-file", "CONTRIBUTING.md",
                ),
                "validate-review": report(
                    "validate-review", "--repo", ".", *trees, payload=json.dumps(draft),
                ),
                "text check": json.loads(fixture.cli(
                    "text", "check", "-", "--policy-ref", baseline, payload="Fixes the export.\n",
                ).stdout),
                "doctor": json.loads(fixture.cli(
                    "doctor", "--store", fixture.store, env={"HAYDN_TEST_PROBES": "git=2.45"},
                ).stdout),
            }
            outputs["coordinator"] = fixture.request(opening(baseline))
            run = outputs["coordinator"]["run_id"]

            def revision():
                return fixture.request(request("inspect", run_id=run))["revision"]

            def submit(kind, **inputs):
                return fixture.request(request(
                    "submit", run_id=run, expected_revision=revision(), input={"kind": kind, **inputs},
                ))

            attempt = submit(
                "propose", source="CONTRIBUTING.md", subject=candidate,
                binding={"id": "export", "stage": "verify", "argv": ["/bin/sh", "test.sh"],
                         "criterion": "CONTRIBUTING.md"},
            )["attempt_id"]
            with socket.socket(socket.AF_UNIX) as runner_socket:
                runner_socket.bind(str(Path(directory) / "runner.sock"))
                runner = ("--container-client", "/bin/sh", "--container-socket", str(Path(directory) / "runner.sock"),
                          "--runner-image", "sha256:" + "0" * 64)
                outputs["approve"] = fixture.approve(run, attempt, runner)
            hold = submit("arm_checkpoint", verifier="export")["checkpoint_id"]

            def control(action, *args):
                return fixture.confirm((
                    "checkpoint", "--store", fixture.store, "--run", run, "--hold", hold,
                    "--revision", revision(), "--request-id", str(uuid.uuid4()), action, *args,
                ), "confirm")

            outputs["checkpoint continue"] = control("continue")
            outputs["checkpoint step"] = control("step", "--attempt", attempt)
            outputs["checkpoint withdraw"] = control("withdraw")
            outputs["revise-scope"] = fixture.confirm(fixture.scope_revision_argv(
                run, revision(), ["src", "docs"], "Cover the documented export",
            ), "revise")
            submit("reserve", verifier="export", subject=candidate)
            outputs["revise-task"] = fixture.confirm((
                "revise-task", "--store", fixture.store, "--run", run, "--revision", revision(),
                "--request-id", str(uuid.uuid4()), "--outcome", "Export totals first",
                "--criterion", "Totals lead the export", "--reason", "The request changed",
            ), "revise")
            decision = outputs["revise-task"]["decision"]
            outputs["decide"] = fixture.confirm((
                "decide", "--store", fixture.store, "--run", run, "--decision", decision["id"],
                "--digest", decision["digest"], "--option", "1", "--request-id", str(uuid.uuid4()),
            ), "decide")
            outputs["revise-policy"] = fixture.confirm((
                "revise-policy", "--store", fixture.store, "--run", run, "--revision", revision(),
                "--request-id", str(uuid.uuid4()), "--reason", "Adopt a policy file",
                "--policy-ref", fixture.tree({".haydn.toml": "schema_version = 1\n"}),
            ), "revise")
            outputs["evaluate prepare"] = fixture.confirm(
                (*review_args(fixture, "prepare", run), "--subject", candidate), "review",
            )
            outputs["evaluate record"] = submit_review(
                fixture, run, outputs["evaluate prepare"]["evaluation_id"], draft, attested=False,
            )
            outputs["findings"] = report("findings", "--store", fixture.store, "--run", run)
            finding = outputs["findings"]["findings"][0]["finding_id"]

            def dispose(*action):
                return ("dispose-finding", "--store", fixture.store, "--run", run, "--finding", finding,
                        "--criterion", "CONTRIBUTING.md", "--revision", revision(),
                        "--request-id", str(uuid.uuid4()), *action)

            outputs["dispose-finding defer"] = fixture.confirm(dispose(
                "defer", "--reason", "Tracked separately", "--scope", "export", "--revisit", "next release",
            ), "defer")
            clean = fixture.confirm((*review_args(fixture, "prepare", run), "--subject", candidate), "review")
            submit_review(fixture, run, clean["evaluation_id"], {"findings": [], "coverage_gaps": []},
                          attested=False)
            outputs["dispose-finding refute"] = fixture.confirm(dispose(
                "refute", "--reason", "A clean review", "--evaluation", clean["evaluation_id"],
            ), "refute")
            body = Path(directory) / "comment.md"
            body.write_text("Totals now lead the export.\n", encoding="utf-8")
            external = ("--store", fixture.store, "--run", run)

            def drafted():
                return report(
                    "external", "draft", *external, "--revision", revision(),
                    "--request-id", str(uuid.uuid4()), "--target", "pr_comment",
                    "--target-ref", "owner/repo#12", "--body-file", body,
                )

            outputs["external draft"] = drafted()
            written = outputs["external draft"]["draft"]
            outputs["external approve"] = fixture.confirm((
                "external", "approve", *external, "--draft", written["draft_id"],
                "--digest", written["body_digest"], "--request-id", str(uuid.uuid4()),
            ), "approve")
            outputs["external record-published"] = report(
                "external", "record-published", *external, "--draft", written["draft_id"],
                "--request-id", str(uuid.uuid4()), "--body-file", body,
                "--url", "https://example.test/owner/repo/pull/12#comment-1",
            )
            drafted()
            outputs["deliver"] = report(
                "deliver", "--store", fixture.store, "--run", run, "--subject", candidate,
                "--request-id", str(uuid.uuid4()),
            )
            outputs["handoff"] = report(
                "handoff", "--store", fixture.store, "--run", run, "--subject", candidate,
            )
            outputs["budget"] = report("budget", "--store", fixture.store, "--run", run)
            outputs["store status"] = report("store", "status", "--store", fixture.store)
            outputs["store upgrade"] = report("store", "upgrade", "--store", fixture.store)
            outputs["store backup"] = report(
                "store", "backup", "--store", fixture.store,
                "--to", fixture.store.parent / "backup.sqlite3",
            )
            shown = opening(baseline)
            moved = fixture.request(shown)["run_id"]
            outputs["runs list"] = report("runs", "list", "--store", fixture.store)
            outputs["request show"] = report(
                "request", "show", "--store", fixture.store, "--request-id", shown["request_id"],
            )
            outputs["history"] = report("history", "--store", fixture.store, "--run", run)
            outputs["status"] = report("status", "--store", fixture.store, "--run", run)
            outputs["preview"] = report(
                "preview", "--store", fixture.store, "--run", run, "--subject", candidate,
                "--request-id", str(uuid.uuid4()),
            )
            outputs["continue"] = report(
                "continue", "--store", fixture.store, "--run", run, "--request-id", "c", "--max-transitions", "1",
            )
            outputs["hook"] = report(
                "hook", "stop", "--store", fixture.store, payload=json.dumps({"cwd": str(fixture.repo)}),
            )
            outputs["egress list"] = report("egress", "list", "--store", fixture.store)
            outputs["egress verify"] = report("egress", "verify", "--store", fixture.store)
            def commit(tree, *parents):
                header = "".join(f"parent {parent}\n" for parent in parents)
                person = "Fixture <fixture@example.invalid> 0 +0000"
                body = f"tree {tree}\n{header}author {person}\ncommitter {person}\n\nfixture\n"
                return subprocess.check_output(
                    ["/usr/bin/git", "-C", fixture.repo, "hash-object", "-t", "commit", "-w", "--stdin"],
                    input=body, text=True,
                ).strip()

            base = commit(baseline)
            fixture.git("update-ref", "refs/heads/integration", base)
            assignment = submit(
                "assign", target_ref="refs/heads/integration", writes=["src"], resources=[],
                prerequisites=[],
            )["assignment_id"]
            outputs["integrate"] = report(
                "integrate", "--store", fixture.store, "--run", run, "--assignment", assignment,
                "--commit", commit(candidate, base), "--request-id", str(uuid.uuid4()),
            )
            self.assertEqual(outputs["integrate"]["disposition"], "integrated")
            other = Path(directory) / "other" / "runs.sqlite3"
            outputs["transfer identity"] = report("transfer", "identity", "--store", other)
            bundle = Path(directory) / "run.bundle"
            outputs["transfer export"] = fixture.confirm((
                "transfer", "export", "--store", fixture.store, "--run", moved,
                "--to-store", outputs["transfer identity"]["store_id"], "--to", bundle,
            ), "transfer")
            outputs["transfer import"] = fixture.confirm(
                ("transfer", "import", "--store", other, "--from", bundle), "transfer",
            )
            published = json.loads(fixture.cli("version", "--json").stdout)["outputs"]
            self.assertLessEqual(set(outputs), {entry["command"] for entry in published})
            for entry in (entry for entry in published if entry["command"] in outputs):
                schema = json.loads(fixture.cli("schema", entry["name"]).stdout)
                output = outputs[entry["command"]]
                self.assertEqual(schema_errors(output, schema), [], entry["name"])
                self.assertNotEqual(schema_errors({}, schema), [], entry["name"])

    def test_request_input_is_strict_json(self):
        with tempfile.TemporaryDirectory() as directory:
            fixture = Fixture(directory)
            tree = fixture.tree({"src/export": "id,total\n"})
            valid = json.dumps(opening(tree))
            cases = {
                "duplicate member name": valid.replace('"operation"', '"operation": "inspect", "operation"', 1),
                "unknown field": valid[:-1] + ', "extra": 1}',
                "trailing data": valid + " {}",
                "unpaired surrogate": valid.replace('"src"', '"\\ud800"', 1),
                "exceeds 9007199254740991": valid.replace('"schema_version": 1', '"schema_version": 9007199254740992', 1),
                "nonnegative integers": valid.replace('"schema_version": 1', '"schema_version": 1.0', 1),
            }
            for reason, payload in cases.items():
                result = fixture.cli("coordinator", "--store", fixture.store, payload=payload, check=False)
                self.assertNotEqual(result.returncode, 0, reason)
                self.assertIn(reason, result.stderr, reason)
            result = subprocess.run(
                [BINARY, "coordinator", "--store", fixture.store], cwd=fixture.repo,
                input=valid.encode().replace(b'"src"', b'"\xff"'), capture_output=True, timeout=90,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"UTF-8", result.stderr)
            self.assertEqual(json.loads(fixture.cli("runs", "list", "--store", fixture.store).stdout)["runs"], [])

    def test_a_run_moves_to_another_store_once(self):
        with tempfile.TemporaryDirectory() as directory:
            fixture = Fixture(directory)
            baseline = fixture.tree({"src/export": "id,total\n"})
            opened_request = opening(baseline)
            run = fixture.request(opened_request)["run_id"]
            fixture.request(opening(baseline))
            other = Path(directory) / "other" / "runs.sqlite3"

            def report(*argv):
                return json.loads(fixture.cli(*argv).stdout)

            listed = report("runs", "list", "--store", fixture.store, "--status", "select_verifier")
            self.assertEqual(len(listed["runs"]), 2)
            self.assertEqual(listed["runs"][0]["repository"], str(fixture.repo.resolve()))
            self.assertEqual(listed["runs"][0]["last_activity"]["revision"], "1")
            self.assertEqual(report("runs", "list", "--store", fixture.store, "--subject", "none")["runs"], [])
            shown = report("request", "show", "--store", fixture.store,
                           "--request-id", opened_request["request_id"])
            self.assertEqual(shown["run_id"], run)
            self.assertEqual(shown["request"]["input"], opened_request["input"])
            self.assertEqual(shown["decision"]["run_id"], run)

            destination = report("transfer", "identity", "--store", other)["store_id"]
            source = report("transfer", "identity", "--store", fixture.store)["store_id"]
            self.assertNotEqual(source, destination)
            bundle = Path(directory) / "run.bundle"
            exported = fixture.confirm((
                "transfer", "export", "--store", fixture.store, "--run", run,
                "--to-store", destination, "--to", bundle,
            ), "transfer")
            self.assertTrue(exported["recorded"])
            self.assertEqual(bundle.stat().st_mode & 0o777, 0o600)
            transferred = report("runs", "list", "--store", fixture.store, "--status", "transferred")
            self.assertEqual([item["run_id"] for item in transferred["runs"]], [run])
            refused = fixture.cli("coordinator", "--store", fixture.store, check=False, payload=json.dumps(
                request("submit", run_id=run, expected_revision="1",
                        input={"kind": "reserve", "subject": baseline, "verifier": "missing"})))
            self.assertNotEqual(refused.returncode, 0)
            self.assertIn("transferred", refused.stderr)

            imported = fixture.confirm(
                ("transfer", "import", "--store", other, "--from", bundle), "transfer",
            )
            self.assertEqual((imported["run_id"], imported["source_store"]), (run, source))
            inspect = request("inspect", run_id=run)
            before = fixture.cli("coordinator", "--store", fixture.store, payload=json.dumps(inspect))
            after = fixture.cli("coordinator", "--store", other, payload=json.dumps(inspect))
            self.assertEqual(json.loads(before.stdout)["revision"], json.loads(after.stdout)["revision"])
            history = report("history", "--store", other, "--run", run)
            self.assertTrue(history["consistent"])
            self.assertEqual(history["ownership"], {"owner": "local"})
            self.assertEqual([item["direction"] for item in history["transfers"]], ["in"])
            with self.assertRaisesRegex(RuntimeError, "confirmation failed"):
                fixture.confirm(("transfer", "import", "--store", other, "--from", bundle), "transfer")
            shown = report("request", "show", "--store", other, "--request-id", opened_request["request_id"])
            self.assertEqual(shown["run_id"], run)

    def test_a_format_1_store_is_upgraded_and_backed_up_for_inspection(self):
        run = "9746617b-e80f-4c14-9cc5-5f646985707e"
        with tempfile.TemporaryDirectory() as directory:
            fixture = Fixture(directory)
            fixture.store.parent.mkdir(mode=0o700)
            fixture.store.touch(mode=0o600)
            dump = (Path(__file__).parent / "fixtures" / "store-format-1.sql").read_text()
            with sqlite3.connect(fixture.store) as connection:
                connection.executescript(dump)
            connection.close()

            def store(action, *argv, check=True):
                return fixture.cli("store", action, "--store", fixture.store, *argv, check=check)

            def inspect(path):
                result = fixture.cli("coordinator", "--store", path,
                                     payload=json.dumps(request("inspect", run_id=run)))
                return json.loads(result.stdout)

            tree = fixture.tree({"src/export": "id,total\n"})

            def submit(path):
                return fixture.cli("coordinator", "--store", path, check=False,
                                   payload=json.dumps(opening(tree)))

            status = json.loads(store("status").stdout)
            self.assertEqual((status["compatibility"], status["format"]), ("upgrade_available", 1))
            before = inspect(fixture.store)
            self.assertEqual(before["revision"], "5")
            refused = submit(fixture.store)
            self.assertNotEqual(refused.returncode, 0)
            self.assertIn("store upgrade", refused.stderr)

            upgraded = json.loads(store("upgrade").stdout)
            self.assertEqual((upgraded["from_format"], upgraded["to_format"]), (1, 20))
            self.assertEqual(upgraded["records"], {"runs": 2, "requests": 6, "events": 6})
            self.assertEqual(inspect(fixture.store), before)
            status = json.loads(store("status").stdout)
            self.assertEqual(status["compatibility"], "current")
            self.assertEqual(status["journal_mode"], "wal")
            self.assertEqual(status["store_id"], upgraded["store_id"])

            copy = Path(directory) / "backups" / "runs.sqlite3"
            backup = json.loads(store("backup", "--to", copy).stdout)
            self.assertEqual(backup["snapshot"]["source_store"], upgraded["store_id"])
            self.assertEqual(backup["snapshot"]["position"], upgraded["records"])
            self.assertNotEqual(store("backup", "--to", copy, check=False).returncode, 0)
            self.assertEqual(inspect(copy), before)
            refused = submit(copy)
            self.assertNotEqual(refused.returncode, 0)
            self.assertIn("inspection-only", refused.stderr)
            restored = json.loads(fixture.cli("store", "status", "--store", copy).stdout)
            self.assertEqual(restored["compatibility"], "snapshot")
            self.assertEqual(restored["snapshot"], backup["snapshot"])
            self.assertNotEqual(fixture.cli("store", "upgrade", "--store", copy, check=False).returncode, 0)

            with sqlite3.connect(fixture.store) as connection:
                connection.execute("PRAGMA user_version=99")
            connection.close()
            newer = fixture.store.read_bytes()
            self.assertEqual(json.loads(store("status").stdout)["compatibility"], "newer")
            self.assertIn("newer", store("upgrade", check=False).stderr)
            self.assertIn("newer", submit(fixture.store).stderr)
            self.assertEqual(fixture.store.read_bytes(), newer)

    def test_policy_proposal_scope_and_request_replay(self):
        with tempfile.TemporaryDirectory() as directory:
            fixture = Fixture(directory)
            baseline = fixture.tree({"CONTRIBUTING.md": "Verify with /bin/sh test.sh.\n", "src/export": "id,total\n"})
            candidate = fixture.tree({"src/export": "total,id\n"})
            outside = fixture.tree({"CONTRIBUTING.md": "Candidate policy.\n"})
            open_request = opening(baseline)
            opened = fixture.request(open_request)
            run = opened["run_id"]
            self.assertEqual(opened, fixture.request(open_request))
            changed_request = {**open_request, "input": {**open_request["input"], "scope": []}}
            self.assertEqual(fixture.request(changed_request)["disposition"], "conflict")
            self.assertEqual(fixture.request(request("inspect", run_id=run))["verifications"], [])
            selection = {
                "kind": "propose", "source": "CONTRIBUTING.md", "subject": candidate,
                "binding": {"id": "export", "stage": "verify",
                            "argv": ["/bin/sh", "test.sh"], "criterion": "CONTRIBUTING.md"},
            }
            def submit(selection, revision="1"):
                return fixture.request(request("submit", run_id=run, expected_revision=revision, input=selection))

            self.assertEqual(submit(selection, "0")["disposition"], "stale")
            self.assertEqual(submit({"kind": "reserve", "subject": candidate, "verifier": "missing"})["disposition"], "pending")
            self.assertEqual(submit({**selection, "source": "missing"})["disposition"], "rejected")
            self.assertEqual(submit({**selection, "subject": outside})["paths"], ["CONTRIBUTING.md"])
            reserved = submit(selection)
            self.assertEqual(reserved["disposition"], "reserved")
            denied = fixture.request(request("launch", run_id=run, attempt_id=reserved["attempt_id"]))
            self.assertEqual(denied["disposition"], "pending")
            status = fixture.request(request("inspect", run_id=run))
            self.assertEqual(status["attempts"][0]["disposition"], "reserved")
            self.assertIsNone(status["attempts"][0]["receipt"])

    @unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
    def test_approved_verifiers_execute_in_two_repository_layouts(self):
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        for args, header, other in (
            (("CONTRIBUTING.md", "verify.sh", True), "id,total", "total,id"),
            (("src/CONTRIBUTING.md", "checks/export.sh", False), "total,id", "id,total"),
        ):
            rule, script, declared = args
            with self.subTest(script=script), tempfile.TemporaryDirectory(dir=Path.home()) as directory:
                fixture = Fixture(directory)
                files = {
                    rule: f"Run /bin/sh {script} to check the expected CSV header {header}.\n",
                    script: (
                        'set -eu\n'
                        'header="$(cat src/export)"\n'
                        'printf "%s\\n" "$header"\n'
                        'if touch /repo/side-effect 2>/dev/null; then exit 44; fi\n'
                        'test -z "$(ip route)"\n'
                        'touch /tmp/allowed\n'
                        f'test "$header" = "{header}"\n'
                    ),
                    "src/export": other + "\n",
                }
                if declared:
                    files[".haydn.toml"] = (
                        'schema_version = 1\n[[verifications]]\nid = "export"\nstage = "verify"\n'
                        f'argv = ["/bin/sh", "{script}"]\ncriterion = "{rule}"\n'
                    )
                baseline = fixture.tree(files)
                candidate = fixture.tree({"src/export": header + "\n"})
                (fixture.repo / "src/export").write_text("untracked-worktree-content\n")
                run = fixture.request(opening(baseline))["run_id"]
                for tree, expected in ((baseline, other), (candidate, header)):
                    revision = fixture.request(request("inspect", run_id=run))["revision"]
                    selection = {"kind": "reserve", "verifier": "export", "subject": tree}
                    if not declared:
                        selection = {
                            "kind": "propose", "source": rule, "subject": tree,
                            "binding": {"id": "export", "stage": "verify",
                                        "argv": ["/bin/sh", script], "criterion": rule},
                        }
                    reserved = fixture.request(request(
                        "submit", run_id=run, expected_revision=revision, input=selection,
                    ))
                    self.assertEqual(reserved["disposition"], "reserved", reserved)
                    attempt = reserved["attempt_id"]
                    launch = request("launch", run_id=run, attempt_id=attempt)
                    self.assertEqual(fixture.request(launch, runner)["disposition"], "pending")
                    self.assertEqual(fixture.approve(run, attempt, runner)["disposition"], "approved")
                    launch = request("launch", run_id=run, attempt_id=attempt)
                    claimed = fixture.request(launch, runner)
                    self.assertEqual(claimed["disposition"], "launch_claimed")
                    self.assertEqual(fixture.request(launch, runner), claimed)
                    self.assertEqual(
                        fixture.request(request("launch", run_id=run, attempt_id=attempt), runner)["disposition"],
                        "attempt_already_disposed",
                    )
                    observed = fixture.request(request("inspect", run_id=run))["attempts"][-1]["receipt"]
                    self.assertEqual(observed["subject"], tree)
                    self.assertEqual(observed["stdout"]["text"], expected + "\n", observed)
                    self.assertEqual(observed["exit_code"], int(expected != header), observed)
                    self.assertFalse((fixture.repo / "side-effect").exists())


if __name__ == "__main__":
    unittest.main()
