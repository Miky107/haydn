"""The user confirms in the chat; the agent runs every command (ADR 0083).

Text and messages never hand a command to the user. A static scan reads the
shipped text (the plugin, the README, the message literals and the `--help`
of the binary) for the ways that mistake was worded, and a run of the
commands that were once terminal-only (`setup runner`, `transfer`) checks
that each asks in the chat and that no refusal tells the user to run
anything.
"""

import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time
import unittest
import uuid

from conformance import BINARY, Fixture, opening, request

ROOT = Path(__file__).resolve().parent.parent

# The ways the mistake was worded: someone other than the agent runs a
# command, or the agent shows one and waits. "Terminal" is named only as a
# place the user is sent to; saying that a command has none is fine.
HANDED_OVER = re.compile("|".join(f"(?:{pattern})" for pattern in (
    r"\b(ask|have|let|wait for|until) the operator\b",
    r"\bthe operator (runs?|must|attests|confirms|releases|adopts|waives|approves|can|may|needs|alone)\b",
    r"\bonly the operator\b",
    r"\boperator'?s? (command|terminal)\b",
    r"\boperator[- ]only\b",
    r"\boperator commands?\b",
    r"\bshow (it|them|the exact command|the command)\b[^.]{0,30}\bwait\b",
    r"\bpresent the exact command\b",
    r"\bshow the user `?haydn\b",
    r"\b(at|in|from|on) (an? |any |the )?(local |user'?s )?(interactive )?terminal\b",
    r"\bopen a terminal\b",
    r"\bruns? (it|them|this|that) (themselves|by hand)\b",
    r"\bcan also run it\b",
    r"\b(ask|tell) the user to run\b",
    r"\bthe user (runs|types|should run|must run|can run)\b",
    # A confirmation always goes to the user in the chat: no text says the host cannot carry one.
    r"\bhost (here )?(cannot|can not|could not) carry\b",
    r"\bcannot (carry|be approved)\b[^.]{0,30}\b(approval|from here|it)\b",
    r"\b(approved|approve it) from here\b",
    r"\bno host here\b",
    r"\bwhere the host (reports|does not report|doesn'?t report) the user'?s? (answers|replies)\b",
    r"\b(after|at|with) (an? )?(interactive )?(local )?terminal confirmation\b",
    r"\b(an? |the )?interactive local terminal\b",
)), re.IGNORECASE)

LITERAL = re.compile(r'r#*"(?:.|\n)*?"#*|"(?:[^"\\]|\\.)*"')


def prose_files():
    for root in ("plugin", "README.md"):
        base = ROOT / root
        for path in [base] if base.is_file() else sorted(base.rglob("*")):
            if (path.is_file() and not path.is_symlink() and "node_modules" not in path.parts
                    and path.suffix in {".md", ".json", ".toml"}):
                yield path, path.read_text(encoding="utf-8")


def rust_messages():
    """The string literals of the shipped code and the `--help` docs of the CLI."""
    for path in sorted((ROOT / "crates").rglob("*.rs")):
        if path.name == "tests.rs" or "tests" in path.relative_to(ROOT).parts:
            continue
        text = path.read_text(encoding="utf-8").split("#[cfg(test)]")[0]
        text = re.sub(r"(?m)^\s*//(?!/).*$", "", text)
        for found in LITERAL.finditer(text):
            yield path, text[:found.start()].count("\n") + 1, re.sub(r"\\\n\s*", "", found.group(0))
        if path.name == "main.rs" and path.parent.parent.name == "haydn-cli":
            for number, line in enumerate(text.splitlines(), 1):
                if line.lstrip().startswith("///"):
                    yield path, number, line


class ShippedTextTests(unittest.TestCase):
    def test_no_text_hands_a_command_to_the_user_or_tells_the_agent_to_show_it_and_wait(self):
        found = []
        for path, text in prose_files():
            for number, line in enumerate(text.splitlines(), 1):
                if HANDED_OVER.search(line):
                    found.append(f"{path.relative_to(ROOT)}:{number}: {HANDED_OVER.search(line).group(0)}")
        for path, number, literal in rust_messages():
            if HANDED_OVER.search(literal):
                found.append(f"{path.relative_to(ROOT)}:{number}: {HANDED_OVER.search(literal).group(0)}")
        self.assertEqual(found, [], "shipped text sends the user to run a command, or the agent to wait")

    def test_the_scan_catches_what_it_was_written_for(self):
        for wording in (
            "An operator command: never run it or answer it. Show it once and wait.",
            "Present the exact command and wait for the operator.",
            "Show the exact command and wait for the operator to report the result.",
            "Fix what the error names, or ask the operator.",
            "The user can also run it themselves at an interactive terminal.",
            "the operator confirms the change at a local interactive terminal",
            "Only the operator refutes or defers a finding",
            "publishing this branch is not admitted; show the user `haydn publish admit` and wait",
            "this needs the user's confirmation and this host cannot carry it",
            "Tell the user that this action cannot be approved from here; retrying will not change it",
            "Where the host reports the user's answers, it refuses with an `ap-` request",
            "Where the host cannot carry the approval the refusal says so: tell the user and stop.",
            "Release a pinned review packet after terminal confirmation.",
            "Approve a draft's exact body at an interactive local terminal.",
        ):
            self.assertTrue(HANDED_OVER.search(wording), wording)
        for fine in (
            "The command has no interactive terminal.",
            "the user confirms it in the chat",
            "the operator's config",
            "Put exactly that to the user with the host's question tool",
            "this needs the user's confirmation and the command has no interactive terminal: ask the user in the chat",
            "brief unverified: host does not report delegated prompts",
        ):
            self.assertFalse(HANDED_OVER.search(fine), fine)


# The README is read by someone who never runs Haydn: it must not tell them to
# type a `haydn` command, use a terminal for it, or set up PATH or the wrapper.
README_INSTRUCTION = re.compile("|".join(f"(?:{pattern})" for pattern in (
    r"(?<![\w@./:-])haydn [a-z][a-z-]+",
    r"/haydn [a-z-]+",
    r"\bterminal\b",
    r"\bPATH\b",
    r"\bshell profile\b",
    r"\bHAYDN_(BIN|NO_LINK)\b",
    r"--(no-)?link\b",
    r"\bstore upgrade\b",
    r"\.local/bin",
    r"\b(run|type) (it|them|this) yourself\b",
)))

LINK = re.compile(r'\]\(([^)\s]+)[^)]*\)|\b(?:src|href)="([^"]+)"')


def prose_outside_fences(text):
    """The README's lines with fenced blocks removed; commands there are install lines."""
    kept, fenced = [], False
    for number, line in enumerate(text.splitlines(), 1):
        if line.lstrip().startswith("```"):
            fenced = not fenced
        elif not fenced:
            kept.append((number, line))
    return kept


def readme_instructions(text):
    return [f"{number}: {found.group(0)}" for number, line in prose_outside_fences(text)
            if (found := README_INSTRUCTION.search(line))]


def readme_slugs(text):
    """GitHub's anchors for the headings of a Markdown file."""
    slugs = set()
    for _, line in prose_outside_fences(text):
        heading = re.match(r"#{1,6}\s+(.*?)\s*$", line)
        if heading:
            slugs.add(re.sub(r"[^\w\- ]", "", heading.group(1).lower()).replace(" ", "-"))
    return slugs


def broken_links(text, tracked):
    """Relative links that do not name a tracked file, and anchors that name no heading."""
    broken, slugs = [], readme_slugs(text)
    for number, line in prose_outside_fences(text):
        for found in LINK.finditer(line):
            target = found.group(1) or found.group(2)
            if re.match(r"[a-z][a-z0-9+.-]*:", target):
                continue
            path, _, anchor = target.partition("#")
            path = path.rstrip("/")
            if path and path not in tracked and not any(t.startswith(path + "/") for t in tracked):
                broken.append(f"{number}: {target}")
            elif not path and anchor not in slugs:
                broken.append(f"{number}: {target}")
    return broken


class ReadmeTests(unittest.TestCase):
    def setUp(self):
        self.text = (ROOT / "README.md").read_text(encoding="utf-8")

    def test_the_readme_never_tells_the_user_to_run_haydn_or_use_a_terminal_for_it(self):
        self.assertEqual(readme_instructions(self.text), [])

    def test_the_readme_scan_catches_what_it_was_written_for(self):
        for wording in (
            "Run `haydn store upgrade` after installing.",
            "If ~/.local/bin is not on your PATH, add it.",
            "Approvals run in your terminal.",
            "Set HAYDN_BIN to use another executable.",
            "Then type haydn status to see the run.",
        ):
            self.assertTrue(readme_instructions(wording), wording)
        for fine in (
            "Install it with `claude plugin install haydn@haydn`.",
            "The `haydn` binary is built by haydn-cli; see crates/haydn-core.",
            "Haydn asks you in the chat.",
        ):
            self.assertEqual(readme_instructions(fine), [], fine)

    def test_every_relative_link_in_the_readme_names_a_tracked_file(self):
        listing = subprocess.run(["git", "ls-files"], cwd=ROOT, check=True, text=True, capture_output=True)
        self.assertEqual(broken_links(self.text, set(listing.stdout.splitlines())), [])

    def test_the_link_scan_catches_what_it_was_written_for(self):
        tracked = {"plugin/README.md", "assets/haydn.svg"}
        text = "# Install\n[a](docs/x.md) [b](plugin/README.md#top) [c](#install) [d](#gone) [e](https://x.invalid)\n"
        self.assertEqual(broken_links(text, tracked), ["2: docs/x.md", "2: #gone"])


class Chat(unittest.TestCase):
    """A host that reports the user's answers, and a store of its own."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-chat-")
        self.addCleanup(folder.cleanup)
        self.directory = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.config = self.directory / "config"
        self.env = {"XDG_CONFIG_HOME": str(self.config)}
        self.calls = 0

    def haydn(self, *argv, **extra):
        return subprocess.run(
            [BINARY, *argv], cwd=self.fixture.repo, text=True, capture_output=True, timeout=90,
            env={**os.environ, **self.env}, **extra)

    def host(self, store=None):
        """The session start of a host."""
        self.calls += 1
        payload = {"session_id": "chat-session", "cwd": str(self.fixture.repo),
                   "hook_event_name": "SessionStart", "source": "startup",
                   "tool_use_id": f"call-{self.calls}"}
        argv = ["hook", "session-start", *(["--store", str(store)] if store else [])]
        self.haydn(*argv, input=json.dumps(payload))

    def user_answers(self, asked, answer, store=None):
        request_id, summary = asked
        question = f"{request_id}: may I do this? {summary}"
        self.calls += 1
        payload = {"session_id": "chat-session", "cwd": str(self.fixture.repo),
                   "hook_event_name": "PostToolUse", "tool_use_id": f"call-{self.calls}",
                   "tool_name": "AskUserQuestion", "tool_input": {"questions": [{"question": question}]},
                   "tool_response": {"answers": {question: f"{answer} {request_id}"}}}
        self.haydn("hook", "post-tool-use", *(["--store", str(store)] if store else []),
                   input=json.dumps(payload))

    def asked(self, result):
        """The request a refused command printed: its id and the summary it quotes."""
        self.assertNotEqual(result.returncode, 0, result.stdout)
        found = re.search(r"Request (ap-[0-9a-f]{8})", result.stderr)
        self.assertTrue(found, result.stderr)
        self.assertIsNone(HANDED_OVER.search(result.stderr), result.stderr)
        return found.group(1), re.search(r"What it authorizes: (.*)", result.stderr).group(1)

    def approve(self, run_command, store=None):
        asked = self.asked(run_command())
        self.user_answers(asked, "Approve", store)
        done = run_command()
        self.assertEqual(done.returncode, 0, done.stderr)
        return asked[1], done


class SetupRunnerTests(Chat):
    def runner(self):
        return self.haydn("setup", "runner", "--tool", "sh")

    def test_a_runner_is_saved_after_the_user_approves_in_the_chat(self):
        self.host()
        summary, done = self.approve(self.runner)
        self.assertIn("outlast this run", summary)
        self.assertIn("runner", (self.config / "haydn" / "config.toml").read_text())

    def test_a_command_asks_in_the_chat_when_no_host_has_started_a_session(self):
        asked = self.asked(self.runner())
        self.assertIn("outlast this run", asked[1])
        # No answer was reported, so nothing is saved and the request stays pending.
        self.assertFalse((self.config / "haydn" / "config.toml").exists())
        self.assertEqual(self.asked(self.runner())[0], asked[0])


class ReviewApprovalTests(Chat):
    def test_review_approval_explains_the_effect_without_dumping_the_packet(self):
        base = self.fixture.tree({"src/lib.rs": "fn baseline() {}\n"})
        run = self.fixture.request(opening(base))["run_id"]
        tree = self.fixture.tree({"src/lib.rs": "fn checked() {}\n"})
        self.host(self.fixture.store)
        prepare = lambda: self.haydn(
            "evaluate", "prepare", "--store", str(self.fixture.store), "--run", run,
            "--subject", tree, "--request-id", "review-approval")
        asked = self.asked(prepare())
        self.assertIn("independent code review", asked[1])
        self.assertIn("round 1", asked[1])
        self.assertIn("Approving shares the scoped changes", asked[1])
        self.assertNotIn("Packet:", asked[1])
        self.assertNotIn('"policy_tree"', asked[1])
        self.assertLess(len(asked[1]), 350)
        self.user_answers(asked, "Approve", self.fixture.store)
        reply = prepare()
        self.assertEqual(reply.returncode, 0, reply.stderr)
        self.assertIn("packet", json.loads(reply.stdout)["assignment"])


class NotesTests(Chat):
    """`notes add --over-budget` asks only in that form, and was once missing from the list."""

    def test_a_note_over_the_budget_is_added_after_the_user_approves_in_the_chat(self):
        repo = self.fixture.repo
        (repo / "src").mkdir()
        (repo / "src" / "a.py").write_text("a = 1\n")
        identity = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid",
                    "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid"}
        self.fixture.git("add", "--", "src/a.py")
        commit = subprocess.run(
            ["/usr/bin/git", "-C", repo, "commit-tree", self.fixture.git("write-tree"), "-m", "base"],
            check=True, capture_output=True, text=True, env={**os.environ, **identity}).stdout.strip()
        self.fixture.git("update-ref", "HEAD", commit)
        add = lambda text, *flags: self.haydn(
            "notes", "add", "--kind", "trap", *flags, "--locus", "src/a.py", text)
        self.host()
        self.assertEqual(add("x" * 15_990).returncode, 0)
        refused = add("y" * 20)
        self.assertIn("16010 of 16000", refused.stderr)
        summary, done = self.approve(lambda: add("y" * 20, "--over-budget"))
        self.assertIn("notes budget", summary)


class TransferTests(Chat):
    def test_a_run_is_handed_over_after_the_user_approves_in_the_chat(self):
        tree = self.fixture.tree({
            ".haydn.toml": (
                "schema_version = 1\n"
                '[delivery]\ntarget_ref = "refs/haydn-test/target"\nrequired_verifiers = []\n'
                "independent_review = false\n"),
        })
        self.fixture.git("update-ref", "refs/haydn-test/target", tree)
        run = self.fixture.request(opening(tree))["run_id"]
        self.host(self.fixture.store)
        other = self.directory / "other" / "runs.sqlite3"
        identity = json.loads(self.haydn("transfer", "identity", "--store", str(other)).stdout)["store_id"]
        bundle = self.directory / "run.bundle"
        export = lambda: self.haydn(
            "transfer", "export", "--store", str(self.fixture.store), "--run", run,
            "--to-store", identity, "--to", str(bundle))
        summary, _ = self.approve(export, self.fixture.store)
        self.assertIn("outlasts this run", summary)
        self.host(other)
        summary, _ = self.approve(
            lambda: self.haydn("transfer", "import", "--store", str(other), "--from", str(bundle)), other)
        self.assertIn("outlasts this run", summary)


class HostProcessTests(Chat):
    """A host process is approved in the chat, and so is the runner setting that finds its tools.

    The verifier calls a program outside the scrubbed `PATH` a host process gets. Its first attempt
    exits 127; the agent saves the program's directory with `setup runner --tool`, which the user
    approves in the chat, and the next attempt, approved in the chat too, finds it.
    """

    def setUp(self):
        super().setUp()
        tools = self.directory / "tools"
        tools.mkdir()
        tool = tools / "repo-tool"
        tool.write_text("#!/bin/sh\necho from-the-tool\n")
        tool.chmod(0o755)
        self.env = {**self.env, "PATH": f"{tools}:/usr/bin:/bin"}
        self.tree = self.fixture.tree({
            ".haydn.toml": (
                "schema_version = 1\n"
                '[[verifications]]\nid = "unit"\nstage = "verify"\n'
                'argv = ["/bin/sh", "-c", "repo-tool"]\ncriterion = "CONTRIBUTING.md"\n'),
            "CONTRIBUTING.md": "Verify with repo-tool.\n",
        })
        self.run_id = self.fixture.request(opening(self.tree))["run_id"]
        self.host(self.fixture.store)

    def attempt(self):
        revision = self.fixture.request(request("inspect", run_id=self.run_id))["revision"]
        reserved = self.fixture.request(request(
            "submit", run_id=self.run_id, expected_revision=revision,
            input={"kind": "reserve", "verifier": "unit", "subject": self.tree}))
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        return reserved["attempt_id"]

    def approve_process(self, attempt):
        store = self.fixture.store
        return self.approve(lambda: self.haydn(
            "approve", "--store", str(store), "--run", self.run_id, "--attempt", attempt,
            "--runtime", "process"), store)

    def finished(self, attempt):
        for _ in range(20):
            self.haydn("continue", "--store", str(self.fixture.store), "--run", self.run_id,
                       "--request-id", str(uuid.uuid4()), "--max-transitions", "5")
            found = next(a for a in self.fixture.request(
                request("inspect", run_id=self.run_id))["attempts"] if a["id"] == attempt)
            if found["disposition"] == "finished":
                return found["receipt"]
            time.sleep(0.5)
        self.fail("the attempt never finished")

    def test_a_host_process_and_the_setting_that_finds_its_tool_are_approved_in_the_chat(self):
        first = self.attempt()
        summary, _ = self.approve_process(first)
        self.assertIn("host process", summary)
        receipt = self.finished(first)
        self.assertEqual(receipt["exit_code"], 127, receipt)
        # The agent remembers where the tool is; the user approves it in the chat.
        summary, _ = self.approve(lambda: self.haydn(
            "setup", "runner", "--store", str(self.fixture.store), "--tool", "repo-tool"), self.fixture.store)
        self.assertIn("outlast this run", summary)
        second = self.attempt()
        self.approve_process(second)
        receipt = self.finished(second)
        self.assertEqual(receipt["outcome"], "command_succeeded", receipt)
        self.assertIn("from-the-tool", json.dumps(receipt))


if __name__ == "__main__":
    unittest.main()
