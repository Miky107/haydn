"""State reconciled with git (ADR 0103): `doctor` names Haydn state whose branch or
worktree is gone, `runs prune` cancels idle runs after the operator confirms, and a
session start mentions stale runs once.

The clock is pinned per invocation with HAYDN_TEST_CLOCK, so idleness is exact.
"""

import json
import os
from pathlib import Path
import pty
import select
import sqlite3
import subprocess
import tempfile
import time
import unittest
import uuid

from conformance import BINARY, Fixture, schema_errors

TARGET = "refs/haydn-test/target"
DAY_MS = 24 * 60 * 60 * 1000
POLICY = (
    "schema_version = 1\n"
    f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = ["unit"]\nindependent_review = false\n'
    '[[verifications]]\nid = "unit"\nstage = "verify"\n'
    'argv = ["/bin/sh", "test.sh"]\ncriterion = "CONTRIBUTING.md"\n'
)


class StateHygieneTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-hygiene-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.env = {**os.environ, "XDG_CONFIG_HOME": str(self.folder / "config")}
        config = self.folder / "config" / "haydn" / "config.toml"
        config.parent.mkdir(parents=True)
        config.write_text('[automation]\napproval = "manual"\ndelivery = "manual"\n', encoding="utf-8")
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({".haydn.toml": POLICY, "CONTRIBUTING.md": "Run the unit check.\n", "test.sh": "true\n"})
        commit = git("commit-tree", git("write-tree"), "-m", "baseline")
        git("update-ref", "HEAD", commit)
        git("update-ref", TARGET, commit)
        self.now = int(time.time() * 1000)

    def at(self, ms):
        return {**self.env, "HAYDN_TEST_CLOCK": str(ms)}

    def start(self, branch, cwd=None, at=None):
        """A run bound to the checkout in `cwd` on `branch`, opened at `at`."""
        if cwd is None:
            self.fixture.git("switch", "-q", "-c", branch)
        done = subprocess.run(
            [BINARY, "start", "--store", self.fixture.store], cwd=cwd or self.fixture.repo,
            capture_output=True, text=True, check=True, env=self.at(at or self.now),
        )
        return json.loads(done.stdout)["run_id"]

    def worktree(self, name, branch):
        path = self.folder / name
        self.fixture.git("worktree", "add", "-q", "-b", branch, str(path))
        return path

    def doctor(self):
        schema = json.loads(self.fixture.cli("schema", "doctor-output").stdout)
        report = json.loads(self.fixture.cli(
            "doctor", "--store", self.fixture.store, env={"HAYDN_TEST_PROBES": "git=git version 2.45.0"},
        ).stdout)
        self.assertEqual(schema_errors(report, schema), [], report)
        return [item for item in report["items"] if item["check"] == "state"]

    def runs(self, *argv):
        return {run["run_id"]: run["status"] for run in json.loads(self.fixture.cli(
            "runs", "list", "--store", self.fixture.store, *argv, env=self.env).stdout)["runs"]}

    def events(self):
        with sqlite3.connect(self.fixture.store) as database:
            return database.execute("SELECT count(*) FROM events").fetchone()[0]

    def prune(self, at, *argv):
        return json.loads(self.fixture.cli(
            "runs", "prune", "--store", self.fixture.store, *argv, env=self.at(at)).stdout)

    def refuse(self, at):
        """`runs prune` with the operator at the terminal typing no."""
        master, slave = pty.openpty()
        try:
            with subprocess.Popen(
                [BINARY, "runs", "prune", "--store", self.fixture.store], cwd=self.fixture.repo,
                stdin=slave, stderr=slave, stdout=subprocess.PIPE, text=True, env=self.at(at),
            ) as process:
                prompt = b""
                while b"Type prune to proceed:" not in prompt:
                    self.assertTrue(select.select([master], [], [], 5)[0], prompt)
                    prompt += os.read(master, 4096)
                os.write(master, b"no\n")
                stdout, _ = process.communicate(timeout=10)
                self.assertEqual(process.returncode, 0, stdout)
                return json.loads(stdout)
        finally:
            os.close(slave)
            os.close(master)

    def test_doctor_reports_a_deleted_branch_and_a_removed_worktree(self):
        branch_run = self.start("task/a")
        wt = self.worktree("wt", "task/b")
        worktree_run = self.start("task/b", cwd=wt)
        self.fixture.git("switch", "-q", "main")
        self.assertEqual(self.doctor(), [])

        self.fixture.git("branch", "-q", "-D", "task/a")
        found = {item["name"]: item for item in self.doctor()}
        self.assertEqual(set(found), {"run-branch"})
        self.assertIn(branch_run, found["run-branch"]["detail"])
        self.assertIn("task/a", found["run-branch"]["detail"])
        # Haydn cancels such a run by itself at the next session start or `status`.
        self.assertIn("cancels the run by itself", found["run-branch"]["fix"])
        self.assertNotIn("runs prune", found["run-branch"]["fix"])

        # A remote-tracking ref of the same name keeps the branch.
        self.fixture.git("update-ref", "refs/remotes/origin/task/a", "main")
        self.assertEqual(self.doctor(), [])
        self.fixture.git("update-ref", "-d", "refs/remotes/origin/task/a")

        self.fixture.git("worktree", "remove", "--force", str(wt))
        found = {item["name"]: item for item in self.doctor()}
        self.assertEqual(set(found), {"run-branch", "run-worktree"})
        self.assertIn(worktree_run, found["run-worktree"]["detail"])
        self.assertIn(str(wt), found["run-worktree"]["detail"])
        self.assertTrue(all(item["state"] == "warning" for item in found.values()))

    def graph(self, run, *argv):
        done = self.fixture.cli("graph", *argv[:1], "--store", self.fixture.store, "--run", run,
                                *argv[1:], env=self.env)
        return json.loads(done.stdout)

    def test_a_fired_node_whose_worktree_is_gone_is_reported_from_its_lease(self):
        wt = self.worktree("node-wt", "task/node")
        run = self.start("task/n")
        self.fixture.git("switch", "-q", "main")
        self.graph(run, "add", "--kind", "research", "--estimate", "1", "--id", "n1", "look")
        self.graph(run, "fire", "n1", "--agent", "a1", "--worktree", str(wt))
        self.assertEqual(self.doctor(), [])
        self.fixture.git("worktree", "remove", "--force", str(wt))
        found = {item["name"]: item for item in self.doctor()}
        self.assertEqual(set(found), {"node-worktree"}, found)
        self.assertIn("n1", found["node-worktree"]["detail"])
        self.assertIn(str(wt), found["node-worktree"]["detail"])

    def test_a_bundle_held_by_no_node_or_arena_entry_is_reported(self):
        run = self.start("task/b")
        self.fixture.git("switch", "-q", "main")
        self.graph(run, "add", "--kind", "research", "--estimate", "1", "--id", "n1", "look")
        self.graph(run, "retire", "n1", "wrong premise")
        self.assertEqual(self.doctor(), [])
        # A bundle whose node the run does not have, as one kept before its entry went.
        with sqlite3.connect(self.fixture.store) as database:
            state = json.loads(database.execute("SELECT state FROM runs WHERE id=?", (run,)).fetchone()[0])
            state["bundles"] = [{
                "subject": "node:ghost", "digest": "d", "size": 1, "base": "b", "head": "h",
                "reason": "r", "created_ms": 1}]
            database.execute("UPDATE runs SET state=? WHERE id=?", (json.dumps(state), run))
        found = {item["name"]: item for item in self.doctor()}
        self.assertEqual(set(found), {"bundle"}, found)
        self.assertIn("node:ghost", found["bundle"]["detail"])

    def stale_runs(self):
        """Two runs that qualify at NOW + 20 days and two that do not."""
        idle = self.start("task/idle")
        lost = self.start("task/lost")
        fresh = self.start("task/fresh", at=self.now + 19 * DAY_MS)
        working = self.start("task/working")
        self.fixture.cli("pause", "--store", self.fixture.store, "--run", working,
                         "--request-id", str(uuid.uuid4()), env=self.at(self.now))
        self.fixture.cli("pause", "--store", self.fixture.store, "--run", lost,
                         "--request-id", str(uuid.uuid4()), env=self.at(self.now))
        self.fixture.git("switch", "-q", "main")
        self.fixture.git("branch", "-q", "-D", "task/lost")
        return idle, lost, fresh, working, self.now + 20 * DAY_MS

    def test_a_dry_run_changes_nothing(self):
        idle, lost, fresh, working, later = self.stale_runs()
        before = (self.runs(), self.events())
        report = self.prune(later, "--dry-run")
        self.assertEqual({item["run_id"]: item["cause"] for item in report["selected"]},
                         {idle: "early", lost: "branch_lost"})
        self.assertEqual((report["dry_run"], report["confirmed"], report["cancelled"]), (True, False, []))
        self.assertEqual((self.runs(), self.events()), before)
        # Nothing qualifies before the runs have been idle long enough.
        self.assertEqual(self.prune(self.now + 5 * DAY_MS, "--dry-run")["selected"], [])

    def test_prune_cancels_only_idle_runs_after_confirmation_and_keeps_them_readable(self):
        idle, lost, fresh, working, later = self.stale_runs()
        report = self.fixture.confirm(("runs", "prune", "--store", self.fixture.store), "prune", env=self.at(later))
        self.assertTrue(report["confirmed"])
        self.assertEqual(set(report["cancelled"]), {idle, lost})
        statuses = self.runs()
        self.assertEqual({run for run, status in statuses.items() if status == "cancelled"}, {idle, lost})
        self.assertNotEqual(statuses[fresh], "cancelled")
        self.assertNotEqual(statuses[working], "cancelled")
        # A cancelled run stays readable and takes no more work.
        status = self.fixture.cli("status", "--store", self.fixture.store, "--run", idle, env=self.env)
        self.assertEqual(json.loads(status.stdout)["run_id"], idle)
        self.assertTrue(self.fixture.cli("history", "--store", self.fixture.store, "--run", idle, env=self.env).stdout)
        again = self.fixture.cli("pause", "--store", self.fixture.store, "--run", idle,
                                 "--request-id", str(uuid.uuid4()), check=False, env=self.env)
        self.assertNotEqual(again.returncode, 0)
        self.assertIn("cancelled", again.stderr)
        # Nothing is left to prune.
        self.assertEqual(self.prune(later, "--dry-run")["selected"], [])

    def test_a_refused_confirmation_cancels_nothing(self):
        idle, lost, fresh, working, later = self.stale_runs()
        before = (self.runs(), self.events())
        report = self.refuse(later)
        self.assertEqual((report["confirmed"], report["cancelled"]), (False, []))
        self.assertEqual({item["run_id"] for item in report["selected"]}, {idle, lost})
        self.assertEqual((self.runs(), self.events()), before)

    def test_a_session_hears_about_stale_runs_once(self):
        self.stale_runs()
        later = self.now + 20 * DAY_MS

        def brief(session, source="startup"):
            output = self.fixture.cli(
                "hook", "session-start", "--store", self.fixture.store, env=self.at(later),
                payload=json.dumps({"session_id": session, "cwd": str(self.fixture.repo), "source": source}),
            ).stdout
            return json.loads(output)["hookSpecificOutput"]["additionalContext"] if output.strip() else ""

        # The run whose branch is gone is cancelled by Haydn at the first start and said once;
        # the idle one is the stale run the agent is told how to list.
        line = "1 stale run: `haydn runs prune --dry-run"
        first = brief("s1")
        self.assertIn(line, first)
        self.assertIn("Haydn cancelled 1 run whose branch no longer exists", first)
        self.assertNotIn("stale run", brief("s1", "resume"))
        self.assertNotIn("stale run", brief("s2", "compact"))
        third = brief("s3")
        self.assertIn(line, third)
        self.assertNotIn("cancelled 1 run", third)
        # A repository whose runs are all recent has nothing to say.
        self.assertNotIn("stale run", self.fixture.cli(
            "hook", "session-start", "--store", self.fixture.store, env=self.at(self.now),
            payload=json.dumps({"session_id": "s4", "cwd": str(self.fixture.repo), "source": "startup"}),
        ).stdout)


if __name__ == "__main__":
    unittest.main()
