"""Worktree binding: a run keeps the checkout and branch it opened in.

`status` and delivery report a branch switch, another checkout and the
default branch; a run opened on the default branch may move to a branch of
its own; at `[gates] worktree = "error"` delivery holds and the
pre-tool-use hook denies edits and commits made elsewhere.
"""

import json
from pathlib import Path
import subprocess
import tempfile
import unittest

from conformance import Fixture, opening, request, schema_errors
import places

TARGET = "refs/haydn-test/target"


def policy(extra=""):
    return (
        "schema_version = 1\n"
        f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = []\nindependent_review = false\n'
        + extra
    )


class WorktreeTests(unittest.TestCase):
    def setUp(self):
        folder = places.temporary("haydn-worktree-")
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.other = Path(folder.name) / "other"
        self.hook_schema = json.loads(self.fixture.cli("schema", "hook-output").stdout)

    def open(self, toml, branch="topic"):
        tree = self.fixture.tree({".haydn.toml": toml, "src/lib.rs": "fn a() {}\n"})
        person = "Fixture <fixture@example.invalid> 0 +0000"
        commit = subprocess.run(
            ["/usr/bin/git", "-C", self.fixture.repo, "hash-object", "-t", "commit", "-w", "--stdin"],
            input=f"tree {tree}\nauthor {person}\ncommitter {person}\n\nfixture\n",
            text=True, capture_output=True, check=True,
        ).stdout.strip()
        for name in ("main", "topic", "task/fix"):
            self.fixture.git("update-ref", f"refs/heads/{name}", commit)
        self.fixture.git("update-ref", TARGET, tree)
        self.switch(branch)
        self.tree = tree
        self.head = commit
        self.run = self.fixture.request(opening(tree))["run_id"]

    def switch(self, branch):
        self.fixture.git("symbolic-ref", "HEAD", f"refs/heads/{branch}")

    def status(self):
        return json.loads(self.fixture.cli(
            "status", "--store", self.fixture.store, "--run", self.run).stdout)

    def preview(self):
        return self.fixture.request(request("inspect", run_id=self.run, delivery_subject=self.tree))

    def hook(self, cwd, tool, tool_input):
        output = self.fixture.cli("hook", "pre-tool-use", "--store", self.fixture.store, payload=json.dumps({
            "session_id": "s1", "cwd": str(cwd), "hook_event_name": "PreToolUse",
            "tool_name": tool, "tool_use_id": "t1", "tool_input": tool_input,
        })).stdout
        if not output.strip():
            return "silent", None
        reply = json.loads(output)
        self.assertEqual(schema_errors(reply, self.hook_schema), [], reply)
        return "deny", reply["hookSpecificOutput"]["permissionDecisionReason"]

    def edit(self, checkout):
        return self.hook(checkout, "Write", {"file_path": str(checkout / "src" / "lib.rs"), "content": "x"})

    def commit(self, checkout):
        return self.hook(checkout, "Bash", {"command": "git commit -am wip"})

    def test_a_branch_switch_is_reported_and_held_only_at_error(self):
        self.open(policy())
        self.assertNotIn("worktree", self.status())
        self.assertEqual(self.preview()["disposition"], "delivery_ready")
        self.switch("main")
        status = self.status()
        self.assertEqual([issue["reason"] for issue in status["worktree"]],
                         ["branch_changed", "default_branch"])
        self.assertIn("now on main", status["worktree"][0]["detail"])
        self.assertEqual({(w["gate"], w["reason"]) for w in status["gate_warnings"]},
                         {("worktree", "branch_changed"), ("worktree", "default_branch")})
        preview = self.preview()
        self.assertEqual(preview["disposition"], "delivery_ready", preview)
        self.assertEqual({w["reason"] for w in preview["evidence"]["warnings"]},
                         {"branch_changed", "default_branch"})
        self.assertEqual(self.edit(self.fixture.repo)[0], "silent")
        self.switch("topic")
        self.assertNotIn("worktree", self.status())

    def test_a_run_opened_on_the_default_branch_may_move_to_its_own(self):
        self.open(policy(), branch="main")
        self.assertEqual([issue["reason"] for issue in self.status()["worktree"]],
                         ["default_branch"])
        self.switch("task/fix")
        self.assertNotIn("worktree", self.status())
        self.assertNotIn("warnings", self.preview()["evidence"])
        self.switch("main")
        self.assertEqual([issue["reason"] for issue in self.status()["worktree"]],
                         ["default_branch"])

    def test_an_error_gate_on_the_default_branch_asks_for_a_branch_of_its_own(self):
        self.open(policy('[gates]\nworktree = "error"\n'), branch="main")
        decision, reason = self.edit(self.fixture.repo)
        self.assertEqual(decision, "deny")
        self.assertIn("default branch", reason)
        self.assertIn("branch of its own", reason)
        self.assertNotIn("Work there", reason)
        self.assertEqual(self.preview()["disposition"], "delivery_pending")
        self.switch("task/fix")
        self.assertEqual(self.edit(self.fixture.repo)[0], "silent")
        self.assertEqual(self.commit(self.fixture.repo)[0], "silent")
        self.assertEqual(self.preview()["disposition"], "delivery_ready")
        self.assertNotIn("worktree", self.status())
        self.fixture.git("update-ref", "--no-deref", "HEAD", self.head)
        decision, reason = self.edit(self.fixture.repo)
        self.assertEqual(decision, "deny")
        self.assertIn("detached head", reason)

    def test_an_error_gate_holds_delivery_and_denies_work_elsewhere(self):
        self.open(policy('[gates]\nworktree = "error"\n'))
        self.fixture.git("worktree", "add", "-q", "-b", "side", str(self.other), "topic")
        self.other = self.other.resolve()
        self.assertEqual(self.edit(self.fixture.repo)[0], "silent")
        self.assertEqual(self.commit(self.fixture.repo)[0], "silent")
        decision, reason = self.edit(self.other)
        self.assertEqual(decision, "deny")
        self.assertIn(self.run, reason)
        self.assertIn(f"bound to {self.fixture.repo.resolve()} on topic", reason)
        self.assertEqual(self.commit(self.other)[0], "deny")
        self.assertEqual(self.hook(self.other, "Bash", {"command": "git status"})[0], "silent")
        with tempfile.TemporaryDirectory() as outside:
            self.assertEqual(self.hook(Path(outside), "Write", {
                "file_path": str(Path(outside) / "elsewhere.txt"), "content": "x"})[0], "silent")
        self.switch("main")
        decision, reason = self.edit(self.fixture.repo)
        self.assertEqual(decision, "deny")
        self.assertIn("default branch", reason)
        preview = self.preview()
        self.assertEqual(preview["disposition"], "delivery_pending", preview)
        self.assertIn({"requirement": "worktree", "reason": "default_branch"},
                      [{k: b[k] for k in ("requirement", "reason")} for b in preview["evidence"]["blockers"]])
        self.assertNotIn("gate_warnings", self.status())

    def test_an_off_gate_reports_nothing(self):
        self.open(policy('[gates]\nworktree = "off"\n'))
        self.switch("main")
        self.assertNotIn("worktree", self.status())
        preview = self.preview()
        self.assertEqual(preview["disposition"], "delivery_ready", preview)
        self.assertNotIn("warnings", preview["evidence"])


if __name__ == "__main__":
    unittest.main()
