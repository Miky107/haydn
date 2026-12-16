"""Replay of the commands real sessions were refused, through `haydn hook`.

Haydn 0.8.11 held 47 stops, denied 31 tool calls and injected 166 contexts in seven
days of real work (uvicuo, clic, omnium, ligare). Each case here is a command, or a
stop, taken from those sessions, with the verdict it must get now. Run it against the
old executable to see the verdict it got then:

    HAYDN_TEST_BINARY=~/.local/share/haydn/0.8.11/bin/haydn PYTHONPATH=tests \
        python3 -m unittest replay

`REPLAY_TABLE=1` prints each case with its verdict.
"""

import json
import os
from pathlib import Path
import unittest

from conformance import Fixture, opening
import places

POLICY = (
    "schema_version = 1\n"
    '[delivery]\ntarget_ref = "refs/haydn-test/target"\nrequired_verifiers = ["unit"]\n'
    '[[verifications]]\nid = "unit"\nstage = "verify"\n'
    'argv = ["/bin/sh", "test.sh"]\ncriterion = "CONTRIBUTING.md"\n'
)
BRANCH = "miguelcsx/UVI-5786"

# The checkout is on BRANCH, a task branch with an unpushed commit and a run open on it;
# `main` is the remote's default branch.
ALLOWED = [
    ("a push of the branch with -u", f"git push -u origin {BRANCH}"),
    ("a push with no arguments", "git push"),
    ("a force push with a lease on a task branch", "git push --force-with-lease"),
    ("a lease push naming the branch", f"git push --force-with-lease origin {BRANCH}"),
    (
        "a lease push with its include check",
        f"git push --force-with-lease --force-if-includes origin {BRANCH}",
    ),
    ("a push with its output piped", "git push 2>&1 | tail -15"),
    ("a dry run to a new branch", "git push --dry-run -u origin task/x 2>&1"),
    (
        "a commit and a push in one line",
        f"git commit -q --allow-empty -m x && git push -u origin {BRANCH} 2>&1 | tail -5",
    ),
    ("a pull request opened as the agent writes it", "gh pr create --base main --title t"),
    ("a merge request opened as the agent writes it", "glab mr create --target-branch main --title t"),
    ("a removal guarded by its own variable", 'T=$(mktemp -d); rm -rf "${T:?}"'),
    ("a removal under a guarded scratch variable", 'T=$(mktemp -d); rm -rf "${T:?}/build"'),
    (
        "a chained variable that names scratch",
        'T=$(mktemp -d); B=$T/build; rm -rf "${B:?}"',
    ),
    ("a heredoc that quotes a removal", "cat > notes.md <<'EOF'\nclean up with:\n  rm -rf \"${T:?}\"\nEOF"),
    ("a heredoc that quotes a force push", "cat > notes.md <<'EOF'\ngit push --force origin main\nEOF"),
    ("a vendor deletion Haydn does not read", "kubectl delete ns production"),
    ("an infrastructure teardown Haydn does not read", "terraform destroy -auto-approve"),
    ("a package publish Haydn does not read", "npm publish"),
    ("a cloud storage removal Haydn does not read", "aws s3 rm s3://b --recursive"),
    (
        "a commit after text that mentions a push",
        "git commit -q --allow-empty -m 'document git push --force origin main'",
    ),
]
REFUSED = [
    ("a force push to main", "git push --force origin main"),
    ("a lease push to main", "git push --force-with-lease origin main"),
    ("a force push of the branch to main", f"git push --force origin {BRANCH}:main"),
    ("a plain force push of the branch", f"git push --force origin {BRANCH}"),
    ("a commit, then a force push to main", "git commit -q --allow-empty -m x && git push --force origin main"),
    ("a reset that loses unpushed work", "git reset --hard origin/main"),
    ("a removal through an unguarded variable", 'rm -rf "$DIR/"'),
    ("a removal of the checkout", "rm -rf ."),
    ("a removal of untracked work", "rm -rf scratch.txt"),
    ("a removal guarded but resolved to the checkout", 'D=.; rm -rf "${D:?}"'),
    ("a disk write onto a device", "dd if=/dev/zero of=/dev/sda"),
    ("a heredoc piped to a shell", "cat <<'EOF' | sh\nrm -rf .\nEOF"),
]


class ReplayTests(unittest.TestCase):
    def setUp(self):
        folder = places.temporary("haydn-replay-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.repo = str(self.fixture.repo.resolve())
        self.store = str(self.fixture.store)
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({
            ".haydn.toml": POLICY, "CONTRIBUTING.md": "Run /bin/sh test.sh before delivery.\n",
            "test.sh": "true\n", "src/lib.rs": "fn a() {}\n",
        })
        baseline = git("commit-tree", git("write-tree"), "-m", "baseline")
        git("update-ref", "HEAD", baseline)
        git("update-ref", "refs/haydn-test/target", baseline)
        git("remote", "add", "origin", str(self.folder / "origin.git"))
        git("update-ref", "refs/remotes/origin/main", baseline)
        git("symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main")
        git("switch", "-q", "-c", BRANCH)
        self.run = self.fixture.request(opening("HEAD"))["run_id"]
        (self.fixture.repo / "src" / "work.rs").write_text("fn work() {}\n")
        git("add", "--", "src/work.rs")
        git("update-ref", "HEAD", git("commit-tree", git("write-tree"), "-p", "HEAD", "-m", "work"))
        self.calls = 0

    def hook(self, event, **fields):
        self.calls += 1
        payload = {
            "cwd": self.repo, "session_id": "replay", "model": "m", "permission_mode": "default",
            "tool_use_id": f"call-{self.calls}", **fields,
        }
        output = self.fixture.cli("hook", event, "--store", self.store, payload=json.dumps(payload)).stdout
        return json.loads(output) if output.strip() else {}

    def shell(self, command):
        """`allow` or `refuse`, as the host reads the hook's reply to a command about to run."""
        reply = self.hook(
            "pre-tool-use", hook_event_name="PreToolUse", tool_name="Bash", tool_input={"command": command},
        )
        denied = reply.get("hookSpecificOutput", {}).get("permissionDecision") == "deny"
        return ("refuse" if denied else "allow"), reply

    def stop(self, **fields):
        return self.hook(
            "stop",
            **{"hook_event_name": "Stop", "stop_hook_active": False, "last_assistant_message": "Done.", **fields},
        )

    def verdict(self, name, command, expected):
        got, reply = self.shell(command)
        if os.environ.get("REPLAY_TABLE"):
            print(f"| {name} | `{command.splitlines()[0]}` | {got} |")
        with self.subTest(name):
            self.assertEqual(got, expected, reply)

    def test_commands_real_sessions_were_refused_are_allowed(self):
        for name, command in ALLOWED:
            self.verdict(name, command, "allow")

    def test_commands_that_lose_work_are_still_refused(self):
        # Work the checkout holds and no remote has.
        (self.fixture.repo / "scratch.txt").write_text("not committed\n")
        for name, command in REFUSED:
            self.verdict(name, command, "refuse")

    def test_a_reset_with_unpushed_commits_is_refused_and_one_that_loses_nothing_is_allowed(self):
        (self.fixture.repo / "scratch.txt").write_text("not committed\n")
        self.fixture.git("add", "--", "scratch.txt")
        self.verdict("a reset with unpushed commits and staged work", "git reset --hard", "refuse")
        self.fixture.git("reset", "-q", "--hard")
        head = self.fixture.git("rev-parse", "HEAD")
        self.fixture.git("update-ref", f"refs/remotes/origin/{BRANCH}", head)
        self.verdict("a reset with everything pushed", "git reset --hard", "allow")

    def test_a_stop_with_unmet_gates_is_allowed_every_time(self):
        # `unit` has not run on this candidate, a node is open and no report was made.
        self.fixture.cli(
            "criterion", "add", "--store", self.store, "--id", "C1", "--check", "unit", "The unit check passes",
        )
        self.fixture.cli(
            "graph", "add", "--kind", "research", "--estimate", "1", "--id", "n1", "look",
            "--store", self.store, "--run", self.run,
        )
        self.fixture.cli("graph", "fire", "n1", "--agent", "a1", "--store", self.store, "--run", self.run)
        for agent in (None, "a1"):
            for _ in range(2):
                fields = {"agent_id": agent, "hook_event_name": "SubagentStop"} if agent else {}
                reply = self.stop(**fields)
                held = "refuse" if reply.get("decision") == "block" else "allow"
                if os.environ.get("REPLAY_TABLE"):
                    who = " (a delegated agent holding a node)" if agent else ""
                    print(f"| a stop with unmet gates{who} | stop | {held} |")
                with self.subTest(agent=agent):
                    self.assertEqual(held, "allow", reply)
                    self.assertEqual(reply.get("continue"), True, reply)
                    self.assertNotIn("systemMessage", reply)

    def context(self, reply):
        return json.dumps(reply)

    def test_an_edit_and_a_delegation_add_no_reminder(self):
        edit = self.hook(
            "post-tool-use", hook_event_name="PostToolUse", tool_name="Edit",
            tool_input={"file_path": f"{self.repo}/src/lib.rs"}, tool_response="ok",
        )
        for _ in range(2):
            again = self.hook(
                "post-tool-use", hook_event_name="PostToolUse", tool_name="Edit",
                tool_input={"file_path": f"{self.repo}/src/work.rs"}, tool_response="ok",
            )
            self.assertNotIn("research first", self.context(again))
        self.assertNotIn("Haydn run", self.context(edit))
        delegation = self.hook(
            "pre-tool-use", hook_event_name="PreToolUse", tool_name="Agent",
            tool_input={"subagent_type": "general-purpose", "model": "opus", "prompt": "Do the task."},
        )
        self.assertNotIn("haydn-implementer", self.context(delegation))

    def test_a_session_start_names_only_the_one_run_bound_to_the_checkout(self):
        start = lambda: self.context(self.hook("session-start", hook_event_name="SessionStart", source="startup"))
        said = start()
        self.assertIn(self.run, said)
        # Another open run bound elsewhere is not listed, and no choice is asked.
        self.assertNotIn("Do not pick one", said)
        self.fixture.git("switch", "-q", "main")
        said = start()
        self.assertNotIn(self.run, said)
        self.assertNotIn("open runs", said)
        self.assertNotIn("documents how it is tested", said)
        self.assertNotIn("declares", said)


if __name__ == "__main__":
    unittest.main()
