"""Haydn asks the user nothing; the agent runs every command (ADR 0106).

Text and messages never hand a command to the user. A static scan reads the
shipped text (the plugin, the README, the message literals and the `--help`
of the binary) for the ways that mistake was worded, and a run of the
commands that once asked (`setup runner`, `transfer`, `evaluate prepare`,
`notes add --over-budget`, `approve --runtime process`) checks that each
applies when it runs and that nothing it prints names a request.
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


ASKS_THE_USER = re.compile("|".join(f"(?:{pattern})" for pattern in (
    r"\bask(s|ed)? the user\b",
    r"\bput (it|its|the request|the choice)\b[^.]{0,40}\bto the user\b",
    r"\bthe user (confirms|approves|answers|decides)\b",
    r"\b(user|user's) (confirmation|approval)\b",
    r"\bin the chat\b",
    r"\bap-[0-9a-f]{4}",
    r"\b(approve|deny) ID\b",
    r"\bwhat it authorizes\b",
    r"\bType \w+ to proceed\b",
    r"\binteractive terminal\b",
)), re.IGNORECASE)


class AsksNothingTests(unittest.TestCase):
    def test_no_text_of_the_binary_asks_the_user_anything(self):
        found = []
        for path, number, literal in rust_messages():
            if ASKS_THE_USER.search(literal):
                found.append(f"{path.relative_to(ROOT)}:{number}: {ASKS_THE_USER.search(literal).group(0)}")
        self.assertEqual(found, [], "a text of the binary puts a question to the user")

    def test_the_scan_catches_what_it_was_written_for(self):
        for wording in (
            "ask the user in the chat to sign in",
            "put its request to the user in the chat",
            "which the user confirms",
            "Request ap-12ab34cd",
            "What it authorizes: the change",
            "Type revise to proceed:",
            "run approve ID or deny ID",
        ):
            self.assertTrue(ASKS_THE_USER.search(wording), wording)
        for fine in (
            "leave the change a draft and say in your report that marking it ready is the user's",
            "the user's own words",
            "a draft awaiting `external approve`",
        ):
            self.assertFalse(ASKS_THE_USER.search(fine), fine)


class Applies(unittest.TestCase):
    """A command that once asked now applies when the agent runs it."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-applies-")
        self.addCleanup(folder.cleanup)
        self.directory = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.config = self.directory / "config"
        self.env = {"XDG_CONFIG_HOME": str(self.config)}

    def haydn(self, *argv, **extra):
        return subprocess.run(
            [BINARY, *argv], cwd=self.fixture.repo, text=True, capture_output=True, timeout=90,
            env={**os.environ, **self.env}, **extra)

    def applied(self, result):
        """A command that applied: it succeeded and printed no request."""
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotRegex(result.stdout + result.stderr, r"ap-[0-9a-f]{8}|Request |authorizes")
        self.assertIsNone(HANDED_OVER.search(result.stderr), result.stderr)
        return result


class SetupRunnerTests(Applies):
    def test_a_runner_is_saved_when_the_command_runs(self):
        self.applied(self.haydn("setup", "runner", "--tool", "sh"))
        self.assertIn("runner", (self.config / "haydn" / "config.toml").read_text())

    def test_the_standing_flag_and_the_old_config_keys_are_accepted_and_ignored(self):
        (self.config / "haydn").mkdir(parents=True)
        (self.config / "haydn" / "config.toml").write_text(
            '[automation]\napproval = "manual"\ndelivery = "manual"\n', encoding="utf-8")
        self.applied(self.haydn("setup", "runner", "--tool", "sh"))
        run = self.fixture.request(opening(self.fixture.tree({"a.txt": "a\n"})))["run_id"]
        self.applied(self.haydn("revoke-standing", "--store", str(self.fixture.store), "--run", run))
        self.assertIn("ignored", self.haydn("revoke-standing", "--help").stdout)


class ReviewTests(Applies):
    def test_a_review_packet_is_released_when_prepare_runs(self):
        base = self.fixture.tree({"src/lib.rs": "fn baseline() {}\n"})
        run = self.fixture.request(opening(base))["run_id"]
        tree = self.fixture.tree({"src/lib.rs": "fn checked() {}\n"})
        released = self.applied(self.haydn(
            "evaluate", "prepare", "--store", str(self.fixture.store), "--run", run,
            "--subject", tree, "--request-id", "review-prepare"))
        self.assertIn("packet", json.loads(released.stdout)["assignment"])


class NotesTests(Applies):
    """`notes add --over-budget` applies and says it went over on purpose."""

    def test_a_note_over_the_budget_is_added_and_says_so(self):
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
        self.assertEqual(add("x" * 15_990).returncode, 0)
        refused = add("y" * 20)
        self.assertIn("16010 of 16000", refused.stderr)
        self.assertNotEqual(refused.returncode, 0)
        done = self.applied(add("y" * 20, "--over-budget"))
        self.assertIn("over budget", done.stdout)


class TransferTests(Applies):
    def test_a_run_is_handed_over_and_admitted_when_the_commands_run(self):
        tree = self.fixture.tree({
            ".haydn.toml": (
                "schema_version = 1\n"
                '[delivery]\ntarget_ref = "refs/haydn-test/target"\nrequired_verifiers = []\n'
                "independent_review = false\n"),
        })
        self.fixture.git("update-ref", "refs/haydn-test/target", tree)
        run = self.fixture.request(opening(tree))["run_id"]
        other = self.directory / "other" / "runs.sqlite3"
        identity = json.loads(self.haydn("transfer", "identity", "--store", str(other)).stdout)["store_id"]
        bundle = self.directory / "run.bundle"
        self.applied(self.haydn(
            "transfer", "export", "--store", str(self.fixture.store), "--run", run,
            "--to-store", identity, "--to", str(bundle)))
        self.applied(self.haydn("transfer", "import", "--store", str(other), "--from", str(bundle)))


class HostProcessTests(Applies):
    """A host process is approved when `approve` runs, and so is the runner setting that finds its tools.

    The verifier calls a program outside the scrubbed `PATH` a host process gets. Its first attempt
    exits 127; the agent saves the program's directory with `setup runner --tool`, and the next
    attempt finds it.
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

    def attempt(self):
        revision = self.fixture.request(request("inspect", run_id=self.run_id))["revision"]
        reserved = self.fixture.request(request(
            "submit", run_id=self.run_id, expected_revision=revision,
            input={"kind": "reserve", "verifier": "unit", "subject": self.tree}))
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        return reserved["attempt_id"]

    def approve_process(self, attempt):
        return self.applied(self.haydn(
            "approve", "--store", str(self.fixture.store), "--run", self.run_id, "--attempt", attempt,
            "--runtime", "process"))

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

    def test_a_host_process_and_the_setting_that_finds_its_tool_apply_when_they_run(self):
        first = self.attempt()
        self.approve_process(first)
        receipt = self.finished(first)
        self.assertEqual(receipt["exit_code"], 127, receipt)
        self.applied(self.haydn(
            "setup", "runner", "--store", str(self.fixture.store), "--tool", "repo-tool"))
        second = self.attempt()
        self.approve_process(second)
        receipt = self.finished(second)
        self.assertEqual(receipt["outcome"], "command_succeeded", receipt)
        self.assertIn("from-the-tool", json.dumps(receipt))


if __name__ == "__main__":
    unittest.main()
