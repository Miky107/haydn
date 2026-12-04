"""`haydn recall` (ADR 0086): catching up on a project from the store and Git.

A scripted repository has several worktrees, each with a run in a different
state. Every thread's tag is computed from run state, publish records and Git;
no model opinion is involved, so the cases assert it exactly.
"""

import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time
import unittest
import uuid

from conformance import BINARY, Fixture, request, review_args, submit_review

TARGET = "refs/haydn-test/target"
NO_CONTAINERS = {**os.environ, "PATH": "/usr/bin:/bin"}
DAY_MS = 86_400_000

POLICY = (
    "schema_version = 1\n"
    f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = []\nindependent_review = false\n'
    "[delivery.external_approvals]\nmin_reviewers = 1\nmin_approvals = 1\n"
    '[[verifications]]\nid = "unit"\nstage = "verify"\n'
    'argv = ["/bin/sh", "test.sh"]\ncriterion = "CONTRIBUTING.md"\n'
)


def now_ms():
    return int(time.time() * 1000)


class Harness:
    """A scripted project: plumbing Git, so no hook or identity setting is involved."""

    def __init__(self, folder):
        self.folder = Path(folder)
        self.env = {"XDG_STATE_HOME": str(self.folder / "xdg-state")}
        self.fixture = Fixture(folder)
        self.main = self.fixture.repo.resolve()
        self.store = str(self.fixture.store)

    def git(self, cwd, *argv, env=None):
        return subprocess.check_output(
            ["/usr/bin/git", "-C", str(cwd), *argv], text=True,
            env={**os.environ, **(env or {})}).strip()

    def commit(self, cwd, write=None, remove=(), message="work"):
        """A commit on whatever branch `cwd` has checked out."""
        for name, content in (write or {}).items():
            path = Path(cwd) / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")
        for name in remove:
            (Path(cwd) / name).unlink()
        self.git(cwd, "add", "-A")
        commit = self.git(cwd, "commit-tree", self.git(cwd, "write-tree"), "-p", "HEAD", "-m", message)
        self.git(cwd, "update-ref", "HEAD", commit)
        return commit

    def init(self, fixture, readme):
        """A repository with a policy declaring `unit`, on `main`."""
        fixture.git("symbolic-ref", "HEAD", "refs/heads/main")
        fixture.tree({
            ".haydn.toml": POLICY, "CONTRIBUTING.md": "Run /bin/sh test.sh before delivery.\n",
            "test.sh": "true\n", "src/lib.rs": "fn a() {}\n", "README": readme,
        })
        base = fixture.git("commit-tree", fixture.git("write-tree"), "-m", f"base {readme}")
        fixture.git("update-ref", "HEAD", base)
        fixture.git("update-ref", TARGET, base)
        return base

    def worktree(self, name, repo=None):
        repo = repo or self.main
        path = self.folder / f"wt-{name}"
        self.git(repo, "worktree", "add", "-q", "-b", f"task/{name}", str(path), "main")
        return path.resolve()

    def advance(self, commit):
        """Fast-forward `main` and the delivery target, as a merge on the host would."""
        self.git(self.main, "update-ref", "refs/heads/main", commit)
        self.git(self.main, "update-ref", TARGET, commit)

    def revert_on_main(self, commit, message):
        """A commit on `main` that restores the tree the commit started from."""
        before = self.git(self.main, "rev-parse", f"{commit}~1^{{tree}}")
        undone = self.git(self.main, "commit-tree", before, "-p", commit, "-m", message)
        self.advance(undone)
        return undone

    def cli(self, *argv, cwd=None, env=None, check=True):
        return subprocess.run(
            [BINARY, *argv], cwd=cwd or self.main, text=True, capture_output=True,
            check=check, timeout=90, env={**os.environ, **self.env, **(env or {})})

    def json(self, *argv, cwd=None, env=None):
        return json.loads(self.cli(*argv, cwd=cwd, env=env).stdout)

    def start(self, cwd, env=None, store=None):
        return self.json("start", "--store", store or self.store, cwd=cwd, env=env)["run_id"]

    def recall(self, *argv, cwd=None):
        return self.json("recall", "--store", self.store, *argv, cwd=cwd)

    def publish(self, cwd, run, change, head):
        """A publish record for the run, as the provider's review reports it."""
        path = self.folder / f"{uuid.uuid4()}.json"
        path.write_text(json.dumps({
            "change": change, "head": head, "reviewers": ["ana"],
            "approvals": [{"reviewer": "ana", "commit": head}],
        }), encoding="utf-8")
        recorded = self.json(
            "external", "approvals", "--store", self.store, "--run", run,
            "--request-id", str(uuid.uuid4()), cwd=cwd,
            env={"HAYDN_TEST_PROVIDER_REVIEW": str(path)})
        self.assertion(recorded["disposition"] == "approvals_observed", recorded)

    def assertion(self, ok, detail):
        if not ok:
            raise AssertionError(detail)

    def working_tree(self, cwd):
        """The tree of the checkout as it is, uncommitted changes included."""
        index = str(self.folder / f"index-{uuid.uuid4().hex}")
        env = {"GIT_INDEX_FILE": index}
        self.git(cwd, "read-tree", "HEAD", env=env)
        self.git(cwd, "add", "-A", env=env)
        project = self.git(cwd, "write-tree", env=env)
        # A run's trees are snapshots: the project's tree with the home's files.
        return self.cli("home", "tree", "--ref", f"{project}::home=working", cwd=cwd).stdout.strip()

    def passing_check(self, run, subject):
        """A passing `unit` receipt on `subject`, from a host process."""
        fixture = self.fixture
        revision = fixture.request(request("inspect", run_id=run))["revision"]
        reserved = fixture.request(request(
            "submit", run_id=run, expected_revision=revision,
            input={"kind": "reserve", "verifier": "unit", "subject": subject}))
        attempt = reserved["attempt_id"]
        fixture.confirm(("approve", "--store", self.store, "--run", run, "--attempt", attempt),
                        "approve", env=NO_CONTAINERS)
        launched = json.loads(fixture.cli(
            "coordinator", "--store", self.store, "--runtime", "process",
            payload=json.dumps(request("launch", run_id=run, attempt_id=attempt)),
            env=NO_CONTAINERS).stdout)
        self.assertion(launched["disposition"] == "launch_claimed", launched)


def threads(report):
    """Every thread of a recall, by branch."""
    return {thread["branch"]: thread
            for group in report["contexts"] for thread in group["threads"]}


class Project(unittest.TestCase):
    """One project with a thread in each state, read many ways."""

    @classmethod
    def setUpClass(cls):
        # The process runner mounts snapshots from the home directory.
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-recall-")
        cls.addClassCleanup(folder.cleanup)
        cls.h = h = Harness(folder.name)
        h.init(h.fixture, "one")

        merged = h.worktree("merged")
        run = h.start(merged)
        head = h.commit(merged, {"merged.txt": "m\n"}, message="feat: merged")
        h.publish(merged, run, "owner/repo#11", head)
        h.advance(head)

        pr = h.worktree("pr")
        run = h.start(pr)
        head = h.commit(pr, {"pr.txt": "p\n"}, message="feat: pr")
        h.publish(pr, run, "owner/repo#12", head)

        flight = h.worktree("flight")
        h.start(flight)
        h.commit(flight, {"f.txt": "f\n"}, message="feat: flight")

        verified = h.worktree("verified")
        run = h.start(verified)
        (verified / "v.txt").write_text("v\n", encoding="utf-8")
        h.passing_check(run, h.working_tree(verified))

        reverted = h.worktree("reverted")
        run = h.start(reverted)
        head = h.commit(reverted, {"r.txt": "r\n"}, message="feat: reverted")
        h.publish(reverted, run, "owner/repo#14", head)
        h.advance(head)
        h.revert_on_main(head, f'Revert "feat: reverted"\n\nThis reverts commit {head}.')

        undone = h.worktree("undone")
        h.start(undone)
        head = h.commit(undone, {"u.txt": "u\n"}, message="feat: undone")
        h.advance(head)
        # Nothing names the commit; only the patch gives it away.
        h.revert_on_main(head, "drop u.txt")

        planned = h.worktree("planned")
        h.start(planned)
        h.cli("criterion", "add", "--store", h.store, "--id", "c1", "--check", "unit",
              "the export keeps its header", cwd=planned)

        orphan = h.worktree("orphan")
        h.commit(orphan, {"o.txt": "o\n"}, message="feat: orphan")

        old = h.worktree("old")
        h.start(old, env={"HAYDN_TEST_CLOCK": str(now_ms() - 30 * DAY_MS)})

        # Another project in the same store.
        (h.folder / "other-project").mkdir()
        other = Fixture(h.folder / "other-project")
        # One device, one Haydn home: the other project's home is beside this one's.
        other.data = h.fixture.data
        os.environ["XDG_DATA_HOME"] = str(other.data)
        os.environ["XDG_STATE_HOME"] = str(h.fixture.data.parent / "state-home")
        h.init(other, "two")
        cls.other_root = h.git(other.repo, "rev-list", "--max-parents=0", "HEAD")
        elsewhere = h.worktree("other", repo=other.repo)
        h.start(elsewhere)
        cls.main_report = h.recall()

    def test_each_thread_has_exactly_one_tag_computed_from_records_and_git(self):
        found = threads(self.main_report)
        labels = {branch: thread["label"] for branch, thread in found.items()}
        self.assertEqual(labels, {
            "task/merged": "[merged #11]",
            "task/pr": "[open PR #12]",
            "task/flight": "[in flight task/flight]",
            "task/verified": "[verified, uncommitted]",
            "task/reverted": "[reverted #14]",
            "task/undone": "[reverted]",
            "task/planned": "[planned, not started]",
            "task/orphan": "[in flight task/orphan]",
        })
        for thread in found.values():
            self.assertEqual(thread["label"].count("["), 1, thread)
            self.assertIn("last_activity", thread)
        self.assertIsNone(found["task/orphan"]["run"])
        self.assertIsNotNone(found["task/flight"]["run_state"])

    def test_the_scope_is_stated_and_another_project_is_left_out_by_default(self):
        scope = self.main_report["scope"]
        self.assertIn("this project", scope["statement"])
        self.assertIn("7d", scope["statement"])
        self.assertFalse(scope["other_project"])
        self.assertNotIn("task/other", threads(self.main_report))
        self.assertEqual(self.main_report["left_out"]["other_projects"], 1)

    def test_a_project_is_read_only_when_named(self):
        named = self.h.recall("--project", self.other_root)
        self.assertTrue(named["scope"]["other_project"])
        self.assertEqual(set(threads(named)), {"task/other"})
        # This project's own runs are the other project's "other projects".
        self.assertEqual(named["left_out"]["other_projects"], 8)

    def test_a_run_with_no_activity_in_the_window_is_counted_not_dropped_silently(self):
        self.assertNotIn("task/old", threads(self.main_report))
        self.assertEqual(self.main_report["left_out"]["outside_window"], 1)
        wide = self.h.recall("--since", "90d")
        self.assertIn("task/old", threads(wide))
        self.assertEqual(wide["left_out"]["outside_window"], 0)

    def test_a_branch_topic_keeps_its_thread_and_counts_what_it_left_out(self):
        report = self.h.recall("--topic", "flight")
        self.assertEqual(set(threads(report)), {"task/flight"})
        self.assertEqual(report["left_out"]["topic"]["threads"], 7)
        self.assertEqual(report["scope"]["topic"], "flight")
        self.assertIn("flight", report["scope"]["statement"])

    def test_a_word_that_matches_a_path_keeps_the_thread_that_touched_it(self):
        report = self.h.recall("--topic", "pr.txt")
        self.assertEqual(set(threads(report)), {"task/pr"})
        self.assertEqual(report["left_out"]["topic"]["threads"], 7)

    def test_a_topic_nothing_matches_says_so(self):
        report = self.h.recall("--topic", "zzz-no-such-word")
        self.assertEqual(threads(report), {})
        self.assertEqual(report["left_out"]["topic"]["threads"], 8)

    def test_searched_lists_every_source_with_a_count(self):
        searched = self.main_report["searched"]
        self.assertEqual(
            set(searched), {"runs", "journal_entries", "notes", "receipts", "publish_records", "git"})
        self.assertEqual(searched["receipts"], 1)
        self.assertEqual(searched["publish_records"], 3)
        self.assertGreaterEqual(searched["runs"], 8)
        self.assertEqual(searched["git"]["default_branch"], "main")
        self.assertGreaterEqual(searched["git"]["worktrees"], 9)
        self.assertGreaterEqual(searched["git"]["branches"], 8)

    def test_a_reverted_fix_is_a_problem_for_each_thread_a_commit_undid(self):
        problems = self.main_report["problems"]
        self.assertEqual([problem["kind"] for problem in problems], ["reverted_fix"] * 2)
        self.assertEqual(sorted(problem["text"] for problem in problems), [
            "a fix was reverted: [reverted #14] task/reverted",
            "a fix was reverted: [reverted] task/undone",
        ])

    def test_the_capsule_is_short_and_the_next_move_is_this_contexts_or_the_latest(self):
        report = self.main_report
        self.assertLessEqual(len(report["capsule"]), 5)
        self.assertLessEqual(len(report["problems"]), 5)
        # The main checkout has no run: the most recently active thread leads.
        self.assertFalse(report["next_move"]["thread"] is None)
        self.assertIn("recent", report["next_move"]["why"])
        planned = threads(self.main_report)["task/planned"]
        here = self.h.recall(cwd=self.h.folder / "wt-planned")
        self.assertEqual(here["next_move"]["thread"], planned["run"])
        self.assertEqual(here["next_move"]["why"], "the run of this context")
        self.assertTrue([group for group in here["contexts"] if group["here"]])

    def test_continue_gives_the_status_recall_gives(self):
        found = threads(self.main_report)
        for branch in ("task/flight", "task/pr", "task/reverted", "task/planned"):
            reported = self.h.json(
                "continue", "--store", self.h.store, "--run", found[branch]["run"],
                cwd=self.h.folder / f"wt-{branch.removeprefix('task/')}")
            self.assertEqual(reported["thread"]["tag"], found[branch]["tag"], branch)
            self.assertEqual(reported["thread"]["label"], found[branch]["label"], branch)

    def test_full_adds_each_threads_evidence(self):
        full = self.h.recall("--full")
        flight = threads(full)["task/flight"]
        self.assertTrue(any("beyond main" in fact for fact in flight["detail"]["facts"]), flight)
        merged = threads(full)["task/merged"]["detail"]["facts"]
        self.assertTrue(any("reachable from main" in fact for fact in merged), merged)
        self.assertTrue(any("publish record: owner/repo#11" in fact for fact in merged), merged)
        reverted = threads(full)["task/reverted"]["detail"]["facts"]
        self.assertTrue(any("reverts the change" in fact for fact in reverted), reverted)
        self.assertEqual(threads(full)["task/verified"]["detail"]["receipts"]["passing"], 1)
        self.assertNotIn("detail", threads(self.main_report)["task/flight"])
        criteria = threads(full)["task/planned"]["detail"]["criteria"]
        self.assertEqual([item["id"] for item in criteria], ["c1"])


class Records(unittest.TestCase):
    """What people said and what agents brought back."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-recall-")
        self.addCleanup(folder.cleanup)
        self.h = Harness(folder.name)
        self.h.init(self.h.fixture, "one")
        self.wt = self.h.worktree("work")
        self.run = self.h.start(self.wt)

    def insert(self, kind, detail, key):
        with sqlite3.connect(self.h.store) as database:
            database.execute(
                "INSERT INTO session_events(session, key, run_id, repo, kind, detail, tree, recorded_ms)"
                " VALUES ('', ?, ?, ?, ?, ?, NULL, ?)",
                (key, self.run, str(self.h.main), kind, json.dumps(detail), now_ms()))

    def log(self, text, source="acme/tool#7", kind="finding"):
        extra = ["--source", source] if source and kind == "finding" else []
        return self.h.json("log", text, "--kind", kind, *extra, "--store", self.h.store, cwd=self.wt)

    def test_a_ruling_is_quoted_as_the_user_said_it_with_its_time_and_run(self):
        said = 'Ship it — but "never" touch src/lib.rs;  ¿vale?'
        self.insert("ruling", {"kind": "ruling", "text": said, "source": "approval", "asked": None}, "r1")
        [ruling] = self.h.recall(cwd=self.wt)["rulings"]
        self.assertEqual(ruling["text"], said)
        self.assertEqual(ruling["run"], self.run)
        self.assertRegex(ruling["at"], r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
        self.assertEqual(ruling["source"], "approval")

    def test_a_transcript_finding_is_an_agent_summary_until_a_record_confirms_it(self):
        added = self.log("The cache was dropped in the old migration.", "transcript:sess-1")
        self.assertEqual(added["kind"], "finding")
        [summary] = self.h.recall(cwd=self.wt)["agent_summaries"]
        self.assertEqual(summary["source"], "transcript:sess-1")
        self.assertEqual(summary["text"], "The cache was dropped in the old migration.")
        self.assertEqual(summary["status"], "agent summary, unverified")
        self.assertIn("agent summary, unverified",
                      self.h.cli("report", "--store", self.h.store, cwd=self.wt).stdout)

        # A store record that says the same confirms it, however it is spelled.
        self.log("the cache was dropped in the old migration")
        [confirmed] = self.h.recall(cwd=self.wt)["agent_summaries"]
        self.assertNotEqual(confirmed["status"], "agent summary, unverified")
        self.assertIn("confirmed", confirmed["status"])

    def test_a_summary_that_cites_a_real_commit_is_confirmed_and_a_made_up_one_is_not(self):
        commit = self.h.commit(self.wt, {"fix.txt": "x\n"}, message="fix: the cache")
        self.log(f"The fix landed in {commit[:10]}.", "transcript:sess-2")
        self.log("The fix landed in deadbeef00.", "transcript:sess-3")
        by_source = {item["source"]: item["status"]
                     for item in self.h.recall(cwd=self.wt)["agent_summaries"]}
        self.assertIn("confirmed", by_source["transcript:sess-2"])
        self.assertEqual(by_source["transcript:sess-3"], "agent summary, unverified")

    def test_any_source_is_stored_as_given_and_only_a_transcript_is_an_agent_summary(self):
        self.log("Issue 14 says the cache is gone.", "https://example.invalid/issues/14")
        report = self.h.recall(cwd=self.wt)
        self.assertEqual(report["agent_summaries"], [])
        self.assertEqual(report["searched"]["journal_entries"], 1)
        with sqlite3.connect(self.h.store) as database:
            [(detail,)] = database.execute(
                "SELECT detail FROM session_events WHERE kind='journal'").fetchall()
        self.assertEqual(json.loads(detail)["source"], "https://example.invalid/issues/14")

    def test_a_malformed_transcript_source_and_a_source_on_another_kind_are_refused(self):
        for source in ("transcript:", "transcript:two words"):
            refused = self.h.cli("log", "x", "--kind", "finding", "--source", source,
                                 "--store", self.h.store, cwd=self.wt, check=False)
            self.assertNotEqual(refused.returncode, 0, source)
            self.assertIn("transcript:SESSION_ID", refused.stderr)
        for kind, extra in (("note", []), ("decision", ["--because", "y"])):
            refused = self.h.cli("log", "x", "--kind", kind, *extra, "--source",
                                 "transcript:sess-1", "--store", self.h.store, cwd=self.wt, check=False)
            self.assertNotEqual(refused.returncode, 0, kind)
            self.assertIn("--kind finding", refused.stderr)

    def test_a_correction_the_user_gave_twice_is_the_top_problem(self):
        self.h.cli("notes", "add", "--id", "c1", "--kind", "correction",
                   "Use the project logger never print.", cwd=self.wt)
        self.h.cli("notes", "add", "--id", "c2", "--kind", "correction",
                   "use the project LOGGER never print", cwd=self.wt)
        problems = self.h.recall(cwd=self.wt)["problems"]
        [problem] = problems
        self.assertEqual((problem["kind"], problem["count"]), ("repeated_correction", 2), problem)
        self.assertIn("logger", problem["text"])

    def test_a_hypothesis_nothing_has_settled_is_a_problem_until_a_decision_keeps_it(self):
        self.h.cli("log", "--kind", "hypothesis", "fewer retries on the error path",
                   "--store", self.h.store, cwd=self.wt)
        [problem] = self.h.recall(cwd=self.wt)["problems"]
        self.assertEqual(problem["kind"], "unresolved_hypothesis", problem)
        self.assertIn("H1", problem["text"])
        self.assertIn("fewer retries on the error path", problem["text"])
        self.assertEqual(problem["runs"], [self.run])
        # The state is the one `continue` reports: a decision that keeps it settles it.
        [held] = self.h.json("continue", "--store", self.h.store, cwd=self.wt)["resume"]["hypotheses"]
        self.assertEqual((held["id"], held["state"]), ("H1", "open"))
        self.h.cli("log", "--kind", "decision", "keep the retries", "--because", "the bound is enough",
                   "--hypothesis", "H1", "--store", self.h.store, cwd=self.wt)
        self.assertEqual(self.h.recall(cwd=self.wt)["problems"], [])

    def test_a_review_finding_nobody_disposed_of_is_an_open_finding_problem(self):
        (self.wt / "src" / "lib.rs").write_text("fn a() { 1 }\n", encoding="utf-8")
        subject = self.h.working_tree(self.wt)
        fixture = self.h.fixture
        released = fixture.confirm(
            (*review_args(fixture, "prepare", self.run), "--subject", subject), "review")
        self.assertEqual(released["disposition"], "evaluation_claimed", released)
        finding = {
            "title": "The function now returns a value",
            "impact": "Callers that ignore the result keep working, the others change.",
            "location": {"side": "candidate", "path": "src/lib.rs", "start_line": 1, "end_line": 1},
        }
        recorded = submit_review(fixture, self.run, released["evaluation_id"],
                                 {"findings": [finding], "coverage_gaps": []}, attested=False)
        self.assertEqual(recorded["disposition"], "evaluation_recorded", recorded)
        [problem] = self.h.recall(cwd=self.wt)["problems"]
        self.assertEqual(problem["kind"], "open_finding", problem)
        self.assertIn("The function now returns a value", problem["text"])
        self.assertIn("src/lib.rs", problem["text"])
        self.assertEqual(problem["runs"], [self.run])

    def test_nothing_recorded_is_a_scoped_claim_with_counts(self):
        report = self.h.recall(cwd=self.wt)
        self.assertEqual(report["problems"], [])
        self.assertEqual(report["rulings"], [])
        self.assertEqual(report["agent_summaries"], [])
        self.assertEqual(report["searched"]["journal_entries"], 0)
        self.assertEqual(report["searched"]["publish_records"], 0)
        self.assertIn("this project", report["scope"]["statement"])


HOOK_SKILLS = ("build", "review", "haydn")


class NoRecordDetector(unittest.TestCase):
    """A reply that says there is no record, in a session that never recalled."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-recall-")
        self.addCleanup(folder.cleanup)
        self.h = Harness(folder.name)
        self.h.init(self.h.fixture, "one")
        self.repo = str(self.h.main)
        plugin = Path(folder.name) / "plugin"
        for skill in HOOK_SKILLS:
            (plugin / "skills" / skill).mkdir(parents=True)
            (plugin / "skills" / skill / "SKILL.md").write_text("---\nname: x\n---\n")
        self.env = {"CLAUDE_PLUGIN_ROOT": str(plugin)}
        self.calls = 0

    def hook(self, session, event, payload, extra=()):
        self.calls += 1
        result = subprocess.run(
            [BINARY, "hook", event, "--store", self.h.store, *extra], cwd=self.h.main, text=True,
            input=json.dumps({"session_id": session, "cwd": self.repo, "tool_use_id": f"call-{self.calls}",
                              **payload}),
            capture_output=True, check=True, timeout=90, env={**os.environ, **self.h.env, **self.env})
        if not result.stdout.strip():
            return "silent", None
        reply = json.loads(result.stdout)
        if reply.get("decision") == "block":
            return "hold", reply["reason"]
        if reply == {"continue": True}:
            return "proceed", None
        return "advise", reply["hookSpecificOutput"]["additionalContext"]

    def edit(self, session):
        return self.hook(session, "post-tool-use", {
            "hook_event_name": "PostToolUse", "tool_name": "Edit",
            "tool_input": {"file_path": f"{self.repo}/src/lib.rs", "old_string": "a", "new_string": "b"}})

    def stop(self, session, reply):
        return self.hook(session, "stop", {
            "hook_event_name": "Stop", "stop_hook_active": False, "last_assistant_message": reply},
            ("--skills",))

    def test_a_claim_of_no_record_without_a_recall_injects_once(self):
        session = "session-" + uuid.uuid4().hex[:8]
        self.edit(session)
        self.assertEqual(self.stop(session, "There is no record of why that was changed.")[0], "proceed")
        decision, text = self.edit(session)
        self.assertEqual(decision, "advise")
        self.assertIn("haydn recall", text)
        self.assertIn("sweep the shared record", text)
        self.assertEqual(self.edit(session)[0], "silent")
        # It speaks once per session.
        self.assertEqual(self.stop(session, "Still, nothing was ever recorded about it.")[0], "proceed")
        self.assertEqual(self.edit(session)[0], "silent")

    def test_a_recall_in_the_session_keeps_it_silent(self):
        session = "session-" + uuid.uuid4().hex[:8]
        self.edit(session)
        self.h.recall()
        self.assertEqual(self.stop(session, "There is no record of why that was changed.")[0], "proceed")
        self.assertEqual(self.edit(session)[0], "silent")

    def test_a_reply_that_claims_nothing_of_the_kind_is_left_alone(self):
        session = "session-" + uuid.uuid4().hex[:8]
        self.edit(session)
        self.assertEqual(self.stop(session, "The change is done and the tests pass.")[0], "proceed")
        self.assertEqual(self.edit(session)[0], "silent")


if __name__ == "__main__":
    unittest.main()
