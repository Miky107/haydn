"""State reconciled with git (ADR 0103): `doctor` names Haydn state whose branch or
worktree is gone, `runs prune` cancels idle runs when it runs, and a
session start mentions stale runs once.

The clock is pinned per invocation with HAYDN_TEST_CLOCK, so idleness is exact.
"""

import json
import os
from pathlib import Path
import shutil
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
        config.write_text("", encoding="utf-8")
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

    def test_prune_cancels_only_idle_runs_when_it_runs_and_keeps_them_readable(self):
        idle, lost, fresh, working, later = self.stale_runs()
        report = self.fixture.apply(("runs", "prune", "--store", self.fixture.store), env=self.at(later))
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

    def brief(self, at, session, cwd=None, source="startup"):
        output = self.fixture.cli(
            "hook", "session-start", "--store", self.fixture.store, env=self.at(at),
            payload=json.dumps({"session_id": session, "cwd": str(cwd or self.fixture.repo), "source": source}),
        ).stdout
        return json.loads(output)["hookSpecificOutput"]["additionalContext"] if output.strip() else ""

    def test_a_session_start_closes_the_runs_that_idled_a_week_and_says_so_once(self):
        idle, lost, fresh, working, later = self.stale_runs()
        # Everything the session can name is closed by Haydn at the first start and said once:
        # the run whose branch is gone, and the runs idle for 20 days in any state.
        first = self.brief(later, "s1")
        closed = "\n".join(line for line in first.splitlines() if line.startswith("Haydn cancelled"))
        self.assertIn("Haydn cancelled 1 run whose branch no longer exists", closed)
        self.assertIn("that sat idle for 7 days or more", closed)
        for run in (idle, lost, working):
            self.assertIn(run[:8], closed)
        self.assertNotIn(fresh[:8], closed)
        self.assertNotIn("stale run", first)
        self.assertEqual({run for run, status in self.runs().items() if status == "cancelled"},
                         {idle, lost, working})
        self.assertNotIn("Haydn cancelled", self.brief(later, "s1", source="resume"))
        self.assertNotIn("Haydn cancelled", self.brief(later, "s2", source="compact"))
        self.assertNotIn("Haydn cancelled", self.brief(later, "s3"))
        # A repository whose runs are all recent has nothing to say.
        self.assertNotIn("Haydn cancelled", self.brief(self.now, "s4"))


    def git(self, repo, *argv):
        identity = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid",
                    "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid"}
        return subprocess.check_output(
            ["/usr/bin/git", "-C", repo, *argv], text=True, env={**os.environ, **identity}).strip()

    def repository(self, name):
        """Another repository, with Haydn's home and the run store shared with the first."""
        (self.folder / name).mkdir()
        other = Fixture(str(self.folder / name))
        # A fixture points the process at a home of its own; both repositories share the first.
        os.environ["XDG_DATA_HOME"] = str(self.fixture.data)
        os.environ["XDG_STATE_HOME"] = str(self.folder / "state-home")
        other.data, other.store = self.fixture.data, self.fixture.store
        other.git("symbolic-ref", "HEAD", "refs/heads/main")
        other.tree({".haydn.toml": POLICY, "CONTRIBUTING.md": "Run the unit check.\n", "test.sh": "true\n"})
        commit = other.git("commit-tree", other.git("write-tree"), "-m", "baseline")
        other.git("update-ref", "HEAD", commit)
        other.git("update-ref", TARGET, commit)
        return other

    def run_on(self, other, branch):
        other.git("switch", "-q", "-c", branch)
        done = subprocess.run(
            [BINARY, "start", "--store", other.store], cwd=other.repo, capture_output=True, text=True,
            check=True, env=self.at(self.now))
        return json.loads(done.stdout)["run_id"]

    def commit_file(self, other, name, text):
        (other.repo / name).write_text(text, encoding="utf-8")
        self.git(other.repo, "add", "--", name)
        self.commit_index(other, name)

    def commit_index(self, other, message):
        """Commit the index on the checked-out branch, as the fixtures do."""
        tree = self.git(other.repo, "write-tree")
        commit = self.git(other.repo, "commit-tree", tree, "-p", "HEAD", "-m", message)
        self.git(other.repo, "update-ref", "HEAD", commit)

    def listed(self):
        return {run["run_id"]: run for run in json.loads(self.fixture.cli(
            "runs", "list", "--store", self.fixture.store, env=self.env).stdout)["runs"]}

    def test_a_session_in_one_repository_closes_a_squash_merged_run_and_an_abandoned_one_elsewhere(self):
        merged = self.repository("merged")
        squashed = self.run_on(merged, "task/squashed")
        self.commit_file(merged, "one.txt", "1\n")
        self.commit_file(merged, "two.txt", "2\n")
        merged.git("switch", "-q", "main")
        self.git(merged.repo, "merge", "--squash", "task/squashed")
        self.commit_index(merged, "squash task/squashed")
        # Its commits are not on main, but its changes are; the branch is still there.
        self.assertNotEqual(self.git(merged.repo, "merge-base", "task/squashed", "main"),
                            self.git(merged.repo, "rev-parse", "task/squashed"))
        unmerged = self.run_on(merged, "task/unmerged")
        self.commit_file(merged, "three.txt", "3\n")
        merged.git("switch", "-q", "main")

        vanished = self.repository("vanished")
        abandoned = self.run_on(vanished, "task/gone")
        shutil.rmtree(vanished.repo)

        later = self.now + 2 * DAY_MS
        first = self.brief(later, "s1")
        self.assertIn(f"{squashed[:8]} (repo, task/squashed)", first)
        self.assertIn("whose changes are already on main", first)
        self.assertIn(f"{abandoned[:8]} (repo, task/gone)", first)
        self.assertIn("whose repository no longer exists", first)
        self.assertNotIn(unmerged[:8], first)
        statuses = self.runs()
        self.assertEqual((statuses[squashed], statuses[abandoned]), ("cancelled", "cancelled"))
        self.assertNotEqual(statuses[unmerged], "cancelled", "unmerged work stays open")
        # Said once; closed runs stay readable with their reason.
        self.assertNotIn(squashed[:8], self.brief(later, "s2"))
        self.assertNotIn(abandoned[:8], self.brief(later + 2 * 60 * 60 * 1000, "s3"))
        runs = self.listed()
        self.assertIn("already on main", runs[squashed]["closed"])
        self.assertIn("repository no longer exists", runs[abandoned]["closed"])
        self.assertNotIn("closed", runs[unmerged])
        found = json.loads(self.fixture.cli(
            "runs", "search", "--store", self.fixture.store, "--all-repos", "squashed", env=self.env).stdout)
        self.assertIn(squashed, [run["run_id"] for run in found["runs"]])

    def test_a_run_idle_a_week_is_closed_from_another_repository_and_a_fresh_one_is_not(self):
        other = self.repository("other")
        idle = self.run_on(other, "task/idle")
        other.git("switch", "-q", "main")
        self.assertNotIn("Haydn cancelled", self.brief(self.now + 6 * DAY_MS, "s1"))
        self.assertEqual(self.runs()[idle], "select_verifier")
        said = self.brief(self.now + 7 * DAY_MS + 2 * 60 * 60 * 1000, "s2")
        self.assertIn(f"{idle[:8]} (repo, task/idle)", said)
        self.assertEqual(self.runs()[idle], "cancelled")
        self.assertIn("idle 7 days", self.listed()[idle]["closed"])


if __name__ == "__main__":
    unittest.main()
