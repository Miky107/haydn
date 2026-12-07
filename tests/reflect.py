"""`haydn reflect` (ADR 0088): candidates read from a scripted run's store,
routed by kind, kept with the agent's verdicts, and written to Haydn's home
only after the user approves each one.

The run is built once with host hooks, checks and notes, as a session would
leave it. Nothing here reads a transcript.
"""

import hashlib
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import sqlite3
import subprocess
import tempfile
import tomllib
import unittest
import uuid

from conformance import BINARY, Fixture, opening, request
from hooks import HOOKS, NO_CONTAINERS, TARGET, policy

ROOT = Path(__file__).resolve().parent.parent
POINTER = re.compile(r"^(event|receipt|note|criterion|requirement|tree|transcript|text):\S.*$")

PLAYBOOK = (
    "---\nextends: bugfix\nwhen: a defect in this codebase\n---\n\n"
    '- **After** "State the failure" Paste the failing request and its response.\n'
)
RULE = (
    'text = "Build paths with the path helper, never by hand."\n'
    'level = "lint"\ncheck = "unit"\nfault_from = "abc1234"\n'
)
LESSON = "Ask before deleting data."


def fingerprint(directory):
    """A digest of every file under `directory` except Git's own."""
    digest = hashlib.sha256()
    for path in sorted(Path(directory).rglob("*")):
        if ".git" in path.relative_to(directory).parts or not path.is_file():
            continue
        digest.update(str(path.relative_to(directory)).encode())
        digest.update(path.read_bytes())
    return digest.hexdigest()


class Project:
    """A repository with a bound bugfix run, the way a host leaves one."""

    def __init__(self, folder, name, data):
        self.folder = Path(folder) / name
        self.folder.mkdir()
        self.fixture = Fixture(self.folder)
        self.repo = str(self.fixture.repo.resolve())
        self.data = Path(data)
        self.session = "session-" + uuid.uuid4().hex[:8]
        self.calls = 0
        self.plugin = self.folder / "plugin"
        for skill in ("build", "review", "haydn", "prevent"):
            (self.plugin / "skills" / skill).mkdir(parents=True)
            (self.plugin / "skills" / skill / "SKILL.md").write_text("---\nname: x\n---\n")
        self.env = {
            "XDG_DATA_HOME": str(self.data),
            "XDG_STATE_HOME": str(self.folder / "xdg-state"),
            "CLAUDE_PLUGIN_ROOT": str(self.plugin),
        }
        self.store = str(self.fixture.store)
        self.name = name

    # The repository

    def commit(self):
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({
            ".haydn.toml": policy('[gates]\nverification = "off"\ncriteria = "off"\n'),
            "CONTRIBUTING.md": "Run /bin/sh test.sh before delivery.\n",
            "test.sh": "true\n", "src/lib.rs": "fn a() {}\n",
        })
        commit = git("commit-tree", git("write-tree"), "-m", f"baseline of {self.name}")
        git("update-ref", "HEAD", commit)
        git("update-ref", TARGET, commit)

    def open_run(self, kind="bugfix", branch="task/reflect-demo"):
        self.commit()
        self.fixture.git("switch", "-q", "-c", branch)
        opened = opening("HEAD")
        opened["input"]["scope"] = []
        if kind:
            opened["input"]["work_kind"] = kind
        self.run = self.fixture.request(opened)["run_id"]
        return self.run

    @property
    def key(self):
        return self.fixture.git("rev-list", "--max-parents=0", "HEAD").splitlines()[0]

    @property
    def home(self):
        return self.data / "haydn" / "repos" / f"repo-{self.key}"

    # Commands

    def haydn(self, *argv, payload=None, env=None, check=True):
        return self.fixture.cli(*argv, payload=payload, check=check,
                                env={**self.env, **(env or {})})

    def reflect(self, *argv, check=True):
        return self.haydn("reflect", *argv, "--store", self.store, check=check)

    def candidates(self):
        return json.loads(self.reflect().stdout)["candidates"]

    def by_kind(self, kind, **where):
        found = [c for c in self.candidates() if c["kind"] == kind
                 and all(c.get(key) == value for key, value in where.items())]
        assert found, (kind, where, self.candidates())
        return found

    def record(self, candidate, verdict, reason="it will hold", proposal=None, check=True):
        arguments = ["record", candidate["id"], "--verdict", verdict, "--reason", reason]
        if proposal is not None:
            file = self.folder / f"proposal-{candidate['id']}.txt"
            file.write_text(proposal, encoding="utf-8")
            arguments += ["--proposal", str(file)]
        return self.reflect(*arguments, check=check)

    def apply_tty(self, answers):
        """Run `reflect apply` at a terminal that answers each approval
        prompt in turn. Returns the exit status, stdout and everything it
        printed to the terminal."""
        master, slave = pty.openpty()
        shown = b""
        replied = 0
        try:
            with subprocess.Popen(
                [BINARY, "reflect", "apply", "--store", self.store],
                cwd=self.fixture.repo, stdin=slave, stderr=slave, stdout=subprocess.PIPE,
                env={**os.environ, **self.env},
            ) as process:
                try:
                    while process.poll() is None:
                        if select.select([master], [], [], 0.2)[0]:
                            try:
                                shown += os.read(master, 4096)
                            except OSError:
                                break
                        asked = shown.count(b"Type reflect to proceed:")
                        while replied < min(asked, len(answers)):
                            os.write(master, f"{answers[replied]}\n".encode())
                            replied += 1
                    stdout, _ = process.communicate(timeout=20)
                    while select.select([master], [], [], 0.1)[0]:
                        try:
                            chunk = os.read(master, 4096)
                        except OSError:
                            break
                        if not chunk:
                            break
                        shown += chunk
                    return process.returncode, stdout, shown.decode(errors="replace")
                finally:
                    if process.poll() is None:
                        process.kill()
        finally:
            os.close(slave)
            os.close(master)

    def apply_without_terminal(self):
        return self.haydn("reflect", "apply", "--store", self.store, check=False)

    # Host hooks and checks, as the detectors' suite drives them

    def payload(self, name, **fields):
        self.calls += 1
        return {"session_id": self.session, "cwd": self.repo, "hook_event_name": name,
                "tool_use_id": f"call-{self.calls}", **fields}

    def hook(self, event, payload, extra=()):
        return self.haydn("hook", event, "--store", self.store, *extra, payload=json.dumps(payload))

    def edit(self, path):
        return self.hook("post-tool-use", self.payload(
            "PostToolUse", tool_name="Edit",
            tool_input={"file_path": f"{self.repo}/{path}", "old_string": "a", "new_string": "b"}))

    def stop(self, reply):
        return self.hook("stop", self.payload("Stop", stop_hook_active=False,
                                              last_assistant_message=reply), ("--skills",))

    def delegate(self, **tool_input):
        return self.hook("pre-tool-use", self.payload("PreToolUse", tool_name="Agent",
                                                      tool_input=tool_input))

    def criterion(self, name):
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        reply = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=revision,
            input={"kind": "add_criterion", "criterion_id": name, "statement": f"behavior {name}",
                   "proof": {"kind": "check", "verifier": "unit"}, "existing_behavior": False}))
        assert reply["disposition"] == "criterion_recorded", reply

    def check(self, subject):
        """Reserve, approve and run the `unit` check on a tree with a host process."""
        inspect = request("inspect", run_id=self.run)
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.fixture.request(inspect)["revision"],
            input={"kind": "reserve", "verifier": "unit", "subject": subject}))
        attempt = reserved["attempt_id"]
        self.fixture.confirm(("approve", "--store", self.store, "--run", self.run,
                              "--attempt", attempt), "approve", env=NO_CONTAINERS)
        launched = json.loads(self.fixture.cli(
            "coordinator", "--store", self.store, "--runtime", "process",
            payload=json.dumps(request("launch", run_id=self.run, attempt_id=attempt)),
            env=NO_CONTAINERS).stdout)
        assert launched["disposition"] == "launch_claimed", launched
        return attempt

    def log(self, text, *flags):
        self.haydn("log", text, "--store", self.store, *flags)

    def note(self, note, text, *paths):
        flags = [arg for path in paths for arg in ("--path", path)]
        self.haydn("notes", "add", "--id", note, "--kind", "correction", *flags,
                   "--store", self.store, text)

    def script_the_run(self):
        """What a session leaves: notes, detector firings, failed checks with
        edits between, a change that was undone, and a bugfix never shown
        red to green."""
        self.open_run()
        self.criterion("C1")
        self.log("start")                                    # the tree before the work
        self.note("n1", "Build paths with the path helper.", "src/paths.rs")
        self.note("n2", "We write the failing test first in this codebase.")
        self.edit("src/lib.rs")
        self.fixture.tree({"src/lib.rs": "fn b() {}\n"})
        self.log("keep the flag", "--kind", "decision", "--because", "callers use it")
        self.fixture.tree({"test.sh": "exit 1\n"})
        self.check(self.fixture.git("write-tree"))           # fails
        self.edit("src/lib.rs")
        self.check(self.fixture.tree({"src/lib.rs": "fn c() {}\n"}))   # fails again
        self.delegate(subagent_type="general-purpose", description="Review the diff")
        self.stop("I followed `haydn:prevent` here.")        # cited, never loaded
        # Put the work back as it was: the decision and both changes are undone.
        self.fixture.tree({"src/lib.rs": "fn a() {}\n", "test.sh": "true\n"})
        self.log("the old way stands")


class Home(unittest.TestCase):
    """One scripted run for the suite; each test starts without verdicts or
    a home."""

    @classmethod
    def setUpClass(cls):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-reflect-")
        cls.addClassCleanup(folder.cleanup)
        cls.folder = Path(folder.name)
        cls.data = cls.folder / "data"
        cls.project = Project(cls.folder, "alpha", cls.data)
        cls.project.script_the_run()
        # The notes the run left live in the project's home: each test
        # starts from the home as the run left it, without what reflecting
        # wrote.
        cls.pristine = cls.folder / "pristine"
        shutil.copytree(cls.data, cls.pristine, symlinks=True)

    def setUp(self):
        self.p = self.project
        shutil.rmtree(self.data, ignore_errors=True)
        shutil.copytree(self.pristine, self.data, symlinks=True)
        shutil.rmtree(Path(self.p.store).parent / "reflect", ignore_errors=True)

    def candidate(self, kind, **where):
        return self.p.by_kind(kind, **where)[0]

    def assert_home_unchanged(self):
        self.assertEqual(fingerprint(self.data), fingerprint(self.pristine),
                         "reflecting wrote into the home or the operator's memory")

    def assert_untouched(self, work):
        before = (fingerprint(self.p.repo), self.p.fixture.git("status", "--porcelain"),
                  fingerprint(ROOT / "plugin"), fingerprint(self.p.plugin))
        work()
        after = (fingerprint(self.p.repo), self.p.fixture.git("status", "--porcelain"),
                 fingerprint(ROOT / "plugin"), fingerprint(self.p.plugin))
        self.assertEqual(before, after, "the repository or a plugin changed")


class CandidateTests(Home):
    def test_each_kind_is_extracted_with_its_evidence(self):
        found = self.p.candidates()
        kinds = {c["kind"] for c in found}
        self.assertEqual(kinds, {"correction", "detector_firing", "repeated_failure", "missing_check",
                                 "reverted_hypothesis", "reverted_decision"})
        events = {row[0] for row in sqlite3.connect(self.p.store).execute("SELECT key FROM session_events")}
        for candidate in found:
            self.assertTrue(candidate["evidence"], candidate)
            for pointer in candidate["evidence"]:
                self.assertRegex(pointer, POINTER)
                if pointer.startswith("event:"):
                    self.assertIn(pointer[len("event:"):], events, candidate)
            self.assertNotIn("transcript", json.dumps(candidate["evidence"]))
            self.assertFalse(candidate.get("unverified"), candidate)
        detectors = {c["detector"] for c in found if c["kind"] == "detector_firing"}
        self.assertTrue({"cited_without_loading", "generic_delegate"} <= detectors, detectors)
        failure = self.candidate("repeated_failure")
        self.assertEqual(failure["evidence"][0], "criterion:C1")
        self.assertEqual(sum(p.startswith("receipt:") for p in failure["evidence"]), 2)
        self.assertEqual(failure["paths"], ["src/lib.rs"])
        self.assertEqual(self.candidate("missing_check")["evidence"], ["requirement:kind:bugfix"])
        self.assertEqual(self.candidate("correction", paths=["src/paths.rs"])["evidence"][1], "note:n1")

    def test_candidates_are_the_same_each_time(self):
        self.assertEqual(self.p.candidates(), self.p.candidates())

    def test_each_candidate_routes_to_its_destination(self):
        destination = {}
        for candidate in self.p.candidates():
            key = candidate.get("detector") or candidate["kind"]
            destination.setdefault(key, set()).add(candidate["destination"])
        self.assertEqual(destination, {
            "correction": {"prevent", "playbook"},
            "cited_without_loading": {"trigger"},
            "generic_delegate": {"trigger"},
            "repeated_failure": {"prevent"},
            "missing_check": {"trigger"},
            "research_first": {"trigger"},
            "reverted_hypothesis": {"playbook"},
            "reverted_decision": {"playbook"},
            "stale_report": {"trigger"},
        })
        self.assertEqual(self.candidate("correction", paths=["src/paths.rs"])["destination"], "prevent")
        self.assertEqual(self.candidate("correction", lesson="We write the failing test first in this codebase.")
                         ["destination"], "playbook")
        self.assertEqual(self.candidate("missing_check")["skill"], "bugfix")

    def test_reading_candidates_changes_nothing_anywhere(self):
        self.assert_untouched(lambda: self.p.candidates())
        self.assert_home_unchanged()
        self.assertFalse((Path(self.p.store).parent / "reflect").exists())


class ApprovalTests(Home):
    def accept_playbook(self):
        candidate = self.candidate("correction", lesson="We write the failing test first in this codebase.")
        self.p.record(candidate, "accept", proposal=PLAYBOOK)
        return candidate

    def accept_trigger(self, query="the user says the work is done but nothing judged it"):
        candidate = self.candidate("missing_check")
        self.p.record(candidate, "accept", proposal=f'query = "{query}"\n')
        return candidate

    def test_recording_a_verdict_writes_nothing_to_the_home_the_repository_or_a_plugin(self):
        def judge():
            self.accept_playbook()
            self.accept_trigger()
            self.p.record(self.candidate("reverted_decision"), "backlog", "needs a lint first")
            self.p.record(self.candidate("reverted_hypothesis"), "reject", "a one-off")
        self.assert_untouched(judge)
        self.assert_home_unchanged()
        shown = {c["id"]: c for c in self.p.candidates()}
        verdicts = sorted(c["verdict"] for c in shown.values() if "verdict" in c)
        self.assertEqual(verdicts, ["accept", "accept", "backlog", "reject"])

    def test_a_proposal_must_fit_its_destination_and_only_goes_with_accept(self):
        playbook = self.candidate("correction", lesson="We write the failing test first in this codebase.")
        for proposal in ("not a playbook", "---\nextends: nope\nwhen: x\n---\n- **After** \"A\" b\n"):
            refused = self.p.record(playbook, "accept", proposal=proposal, check=False)
            self.assertNotEqual(refused.returncode, 0)
        self.assertNotEqual(self.p.record(playbook, "accept", check=False).returncode, 0)
        self.assertNotEqual(self.p.record(playbook, "reject", proposal=PLAYBOOK, check=False).returncode, 0)
        self.assertNotEqual(self.p.record(playbook, "reject", reason="", check=False).returncode, 0)
        unknown = self.p.reflect("record", "rf-00000000", "--verdict", "reject", "--reason", "x", check=False)
        self.assertIn("not a candidate", unknown.stderr)
        self.assert_home_unchanged()

    def test_nothing_is_written_without_an_approval(self):
        self.accept_playbook()
        self.accept_trigger()
        refused = self.p.apply_without_terminal()
        self.assertNotEqual(refused.returncode, 0)
        self.assertRegex(refused.stderr, r"Request ap-[0-9a-f]{8}")
        self.assert_home_unchanged()
        code, stdout, shown = self.p.apply_tty(["no", "nope"])
        self.assertEqual(code, 0, shown)
        self.assertEqual(sorted(json.loads(stdout)["declined"]), sorted(
            c["id"] for c in self.p.candidates() if c.get("verdict") == "accept"))
        self.assert_home_unchanged()

    def test_a_rejected_proposal_writes_nothing(self):
        for candidate in self.p.candidates():
            self.p.record(candidate, "reject", "a one-off")
        self.assert_untouched(lambda: self.assertEqual(self.p.apply_tty([])[0], 0))
        self.assert_home_unchanged()
        code, stdout, shown = self.p.apply_tty([])
        self.assertTrue(json.loads(stdout)["nothing_waiting"])
        self.assertIn("## Rejected", shown)
        self.assertIn("a one-off", shown)

    def test_the_presentation_has_accepted_rejected_and_backlog(self):
        self.accept_playbook()
        self.p.record(self.candidate("reverted_decision"), "backlog", "needs a lint first")
        self.p.record(self.candidate("reverted_hypothesis"), "reject", "a one-off")
        code, _, shown = self.p.apply_tty(["no"])
        self.assertEqual(code, 0, shown)
        titles = [shown.index(title) for title in ("## Accepted", "## Rejected", "## Backlog")]
        self.assertEqual(titles, sorted(titles))
        self.assertIn("Problem:", shown)
        self.assertIn("Proposal:", shown)
        self.assertIn("playbook in Haydn's home", shown)
        self.assertIn("needs a lint first", shown)

    def test_an_accepted_playbook_change_lands_in_the_home_and_never_in_the_repository(self):
        candidate = self.accept_playbook()
        results = []
        self.assert_untouched(lambda: results.append(self.p.apply_tty(["reflect"])))
        code, stdout, shown = results[0]
        self.assertEqual(code, 0, shown)
        written = self.p.home / "playbooks" / f"reflect-{candidate['id']}.md"
        self.assertEqual(written.read_text(), PLAYBOOK)
        [applied] = json.loads(stdout)["applied"]
        self.assertEqual(applied["written"][0], str(written))
        self.assertFalse(any(self.p.fixture.repo.rglob("reflect-*.md")))
        self.assertEqual(self.p.fixture.git("status", "--porcelain"), "")
        self.assertIn(str(written), shown)
        again = self.p.apply_tty([])
        self.assertTrue(json.loads(again[1])["nothing_waiting"])

    def test_a_trigger_proposal_becomes_a_patch_file_and_the_plugin_is_untouched(self):
        candidate = self.accept_trigger("the user says the work is done but nothing judged it")
        results = []
        self.assert_untouched(lambda: results.append(self.p.apply_tty(["reflect"])))
        self.assertEqual(results[0][0], 0, results[0][2])
        patch = self.p.home / "reflect" / "triggers" / f"{candidate['id']}.patch.json"
        operations = json.loads(patch.read_text())
        self.assertEqual(operations, [{
            "op": "add", "path": "/bugfix/should/-",
            "value": "the user says the work is done but nothing judged it"}])
        # A standard JSON patch of evals/triggers.json: it applies, and adds the query.
        cases = json.loads((ROOT / "evals" / "triggers.json").read_text())
        [operation] = operations
        _, skill, section, _ = operation["path"].split("/")
        cases[skill][section].append(operation["value"])
        self.assertIn(operation["value"], cases["bugfix"]["should"])
        # The repository's own file was not touched.
        self.assertNotIn(operation["value"], (ROOT / "evals" / "triggers.json").read_text())
        self.assertEqual(sorted(p.name for p in (self.p.home / "reflect").iterdir()), ["triggers"])

    def test_each_accepted_proposal_is_approved_individually(self):
        playbook = self.accept_playbook()
        trigger = self.accept_trigger()
        asked = self.p.apply_tty(["reflect", "no"])
        self.assertEqual(asked[0], 0, asked[2])
        self.assertEqual(asked[2].count("Type reflect to proceed:"), 2)
        report = json.loads(asked[1])
        written = {item["id"] for item in report["applied"]}
        self.assertEqual(written | set(report["declined"]), {playbook["id"], trigger["id"]})
        self.assertEqual(len(written), 1)
        proposals = [self.p.home / "playbooks" / f"reflect-{playbook['id']}.md",
                     self.p.home / "reflect" / "triggers" / f"{trigger['id']}.patch.json"]
        self.assertEqual(sum(path.is_file() for path in proposals), 1, proposals)
        # The declined one is not asked again; the applied one is not written twice.
        self.assertTrue(json.loads(self.p.apply_tty([])[1])["nothing_waiting"])

    def test_a_rule_proposal_is_a_rule_of_the_runs_table_or_one_written_down(self):
        correction = self.candidate("correction", paths=["src/paths.rs"])
        self.p.record(correction, "accept", proposal=RULE)
        failure = self.candidate("repeated_failure")
        self.p.record(failure, "accept", proposal='text = "Do not hand-edit src/lib.rs."\nfault_from = "abc1234"\n')
        refused = self.p.record(failure, "accept", proposal='text = "x"\nlevel = "lint"\n', check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertEqual(self.p.apply_tty(["reflect", "reflect"])[0], 0)
        # Both are rules of the run's table, which the operator adopts.
        table = json.loads(self.p.haydn("rules", "list", "--store", self.p.store).stdout)["rules"]
        rules = {rule["text"]: rule for rule in table}
        built = rules["Build paths with the path helper, never by hand."]
        self.assertEqual((built["level"], built["check"], built["source"]), ("lint", "unit", "proposed"))
        written = rules["Do not hand-edit src/lib.rs."]
        self.assertEqual((written["level"], written["doc_only"]), ("doc", True))
        self.assertFalse((self.p.home / "reflect" / "rules.toml").exists())
        self.assertEqual(self.p.fixture.git("status", "--porcelain"), "")

    def test_a_finding_mined_from_a_transcript_is_unverified_until_the_user_approves_it(self):
        added = json.loads(self.p.reflect(
            "add", "--kind", "skill", "--source", "transcript:s-12", "--skill", "prevent",
            "the model never loaded the skill after the second correction").stdout)
        self.assertTrue(added["unverified"])
        mined = [c for c in self.p.candidates() if c.get("unverified")]
        [found] = mined
        self.assertEqual(found["evidence"][0], "transcript:s-12")
        self.assertEqual(found["destination"], "trigger")
        refused = self.p.reflect("add", "--kind", "correction", "--source", "chat", "x", check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.p.record(found, "accept", proposal='query = "you made the same mistake again, make it impossible"\n')
        code, _, shown = self.p.apply_tty(["reflect"])
        self.assertEqual(code, 0, shown)
        self.assertIn("unverified", shown)
        self.assertTrue((self.p.home / "reflect" / "triggers" / f"{found['id']}.patch.json").is_file())


class ChatApprovalTests(unittest.TestCase):
    """Without a terminal, the user approves each proposal in the chat
    (ADR 0083)."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-reflect-chat-")
        self.addCleanup(folder.cleanup)
        self.data = Path(folder.name) / "data"
        self.p = Project(folder.name, "chat", self.data)
        self.p.open_run()
        self.p.hook("session-start", self.p.payload("SessionStart", source="startup"), ("--answers",))
        self.p.note("n1", "Name the owner before adding a module.")
        self.p.note("n2", "Keep the changelog entry short.")
        for candidate in self.p.candidates():
            self.p.record(candidate, "accept", proposal=PLAYBOOK)

    def asked(self, result):
        self.assertNotEqual(result.returncode, 0, result.stdout)
        return re.findall(r"Request (ap-[0-9a-f]{8})", result.stderr), re.findall(
            r"What it authorizes: (.*)", result.stderr)

    def user_approves(self, request, summary):
        question = f"{request}: may I do this? {summary}"
        self.p.hook("post-tool-use", self.p.payload(
            "PostToolUse", tool_name="AskUserQuestion", tool_input={"questions": [{"question": question}]},
            tool_response={"questions": [{"question": question}],
                           "answers": {question: f"Approve {request}"}}), ("--answers",))

    def test_each_proposal_asks_the_user_once_and_is_written_after_its_own_approval(self):
        requests, summaries = self.asked(self.p.apply_without_terminal())
        self.assertEqual(len(requests), 2)
        self.assertEqual(len(set(requests)), 2)
        self.assertTrue(all("Haydn's home" in summary for summary in summaries), summaries)
        self.assertFalse((self.p.home / "playbooks").exists())
        # The same questions, not new ones, while they are unanswered.
        self.assertEqual(self.asked(self.p.apply_without_terminal())[0], requests)
        self.user_approves(requests[0], summaries[0])
        second = self.p.apply_without_terminal()
        self.assertNotEqual(second.returncode, 0)
        written = [p for p in (self.p.home / "playbooks").glob("*.md")]
        self.assertEqual(len(written), 1, "only the approved proposal is written")
        self.assertEqual(self.asked(second)[0], [requests[1]])
        self.user_approves(requests[1], summaries[1])
        done = self.p.apply_without_terminal()
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(len(list((self.p.home / "playbooks").glob("*.md"))), 2)
        self.assertEqual(self.p.fixture.git("status", "--porcelain"), "")


class PromotionTests(unittest.TestCase):
    """A lesson two projects met is promoted into the operator's memory."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-reflect-promote-")
        self.addCleanup(folder.cleanup)
        self.data = Path(folder.name) / "data"
        self.alpha = Project(folder.name, "alpha", self.data)
        self.beta = Project(folder.name, "beta", self.data)
        self.operator = self.data / "haydn" / "operator"

    def lesson_in(self, project, text, branch="task/reflect-demo"):
        project.open_run(kind=None, branch=branch)
        project.note("lesson", text)
        [candidate] = project.candidates()
        return candidate

    def test_a_lesson_recurring_across_two_projects_is_promoted(self):
        first = self.lesson_in(self.alpha, LESSON)
        self.assertEqual(first["destination"], "playbook")
        self.alpha.record(first, "accept", proposal=PLAYBOOK)
        self.assertEqual(self.alpha.apply_tty(["reflect"])[0], 0)
        # One project is not a recurrence: nothing crossed.
        self.assertFalse((self.operator / "lessons.toml").exists())

        second = self.lesson_in(self.beta, "ask  before DELETING data")
        self.assertEqual(second["destination"], "operator_memory")
        self.beta.record(second, "accept", reason="it holds for every project")
        before = fingerprint(self.beta.repo)
        code, stdout, shown = self.beta.apply_tty(["reflect"])
        self.assertEqual(code, 0, shown)
        [applied] = json.loads(stdout)["applied"]
        self.assertEqual(len(applied["promoted"]), 1)
        lessons = (self.operator / "lessons.toml").read_text()
        self.assertIn(applied["promoted"][0], lessons)
        [held] = tomllib.loads(lessons)["lesson"]
        self.assertEqual(" ".join(held["text"].lower().split()).rstrip("."), "ask before deleting data")
        counters = (self.operator / "counters.toml").read_text()
        for project in (self.alpha, self.beta):
            self.assertIn(project.key, counters)
        self.assertEqual(before, fingerprint(self.beta.repo))
        self.assertEqual(self.beta.fixture.git("status", "--porcelain"), "")

    def test_a_lesson_that_names_a_place_stays_in_its_projects(self):
        text = "Read src/lib.rs before you edit it."
        first = self.lesson_in(self.alpha, text)
        self.alpha.record(first, "accept", proposal=PLAYBOOK)
        self.assertEqual(self.alpha.apply_tty(["reflect"])[0], 0)
        second = self.lesson_in(self.beta, text)
        self.assertEqual(second["destination"], "operator_memory")
        self.beta.record(second, "accept", reason="the same lesson")
        code, stdout, shown = self.beta.apply_tty(["reflect"])
        self.assertEqual(code, 0, shown)
        self.assertFalse((self.operator / "lessons.toml").exists())

    def test_a_lesson_tied_to_a_path_is_never_a_recurrence(self):
        for project in (self.alpha, self.beta):
            project.open_run(kind=None)
            project.note("lesson", LESSON, "src/lib.rs")
            [candidate] = project.candidates()
            self.assertEqual(candidate["destination"], "prevent")
            project.record(candidate, "accept", proposal=RULE)
            self.assertEqual(project.apply_tty(["reflect"])[0], 0)
        self.assertFalse((self.operator / "lessons.toml").exists())


if __name__ == "__main__":
    unittest.main()
