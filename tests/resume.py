"""Resuming per context (ADR 0079): a run belongs to the project, the
worktree and the branch it opened in. `haydn continue` resumes only that
run, reads where it stands from the store alone, lists the project's other
contexts in one line each, and keeps its binding across a renamed branch.
Hypotheses close on receipts, and a ruling is the user's own words.

The cases that need a receipt run a check in a container (HAYDN_TEST_RUNNER,
as for the other suites) and skip without one.
"""

from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import unittest

from conformance import BINARY, opening, schema_errors
from report_gates import FIXTURE_FILES, RUNNER, ReportCase, policy

PROBE = ("probe", "probe.sh", None)
FILES = {
    **FIXTURE_FILES,
    "probe.sh": "set -eu\ngrep -q good flag.txt\n",
    "flag.txt": "bad\n",
}


class ResumeCase(ReportCase):
    def setUp(self):
        super().setUp()
        self.base = self.commit(policy([PROBE]), files=FILES, branch="task/a")
        self.store = self.fixture.store
        self.second = self.folder / "second"

    def run_in(self, cwd, *argv, payload=None, check=True):
        done = subprocess.run(
            [BINARY, "--full", *argv], cwd=cwd, input=payload, text=True, capture_output=True,
            timeout=90, env=self.env)
        if check and done.returncode:
            self.fail(f"{argv[:3]} exited {done.returncode}: {done.stderr}\n{done.stdout[:2000]}")
        return done

    def json_in(self, cwd, *argv):
        return json.loads(self.run_in(cwd, *argv).stdout)

    def add_worktree(self, branch="task/b"):
        """A second worktree of the project on its own branch."""
        self.fixture.git("worktree", "add", "-q", "-b", branch, str(self.second), "main")
        return self.second

    def start(self, cwd=None):
        return self.json_in(cwd or self.fixture.repo, "start", "--store", self.store)["run_id"]

    def resume(self, cwd=None):
        """`continue` in a context, checked against its published schema."""
        output = self.json_in(cwd or self.fixture.repo, "continue", "--store", self.store)
        schema = json.loads(self.fixture.cli("schema", "continue-output").stdout)
        self.assertEqual(schema_errors(output, schema), [], output)
        return output

    def log(self, *argv, cwd=None, check=True):
        return self.run_in(cwd or self.fixture.repo, "log", "--store", self.store, *argv, check=check)

    def hook(self, event, payload, cwd=None):
        cwd = cwd or self.fixture.repo
        return self.run_in(
            cwd, "hook", event, "--store", self.store,
            payload=json.dumps({"cwd": str(cwd), "session_id": "s1", **payload}))

    def kinds(self, kind):
        with closing(sqlite3.connect(self.store)) as database:
            return database.execute(
                "SELECT run_id, detail FROM session_events WHERE kind=?", (kind,)).fetchall()


class ContextTests(ResumeCase):
    """Separate contexts, separate runs."""

    def test_two_worktrees_with_separate_runs_resume_separately(self):
        wt = self.add_worktree()
        first, second = self.start(), self.start(wt)
        here = self.resume()["resume"]
        there = self.resume(wt)["resume"]
        self.assertEqual((here["run_id"], there["run_id"]), (first, second))
        self.assertEqual(Path(here["context"]["worktree"]).resolve(), self.fixture.repo.resolve())
        self.assertEqual(Path(there["context"]["worktree"]).resolve(), wt.resolve())
        self.assertEqual((here["context"]["branch"], there["context"]["branch"]), ("task/a", "task/b"))
        self.assertEqual(here["bound_by"], "opened")

    def test_another_context_is_one_line_and_is_not_mixed_in(self):
        wt = self.add_worktree()
        first, second = self.start(), self.start(wt)
        self.log("--kind", "decision", "use a queue", "--because", "ordering", "--run", second, cwd=wt)
        self.log("--kind", "hypothesis", "a queue improves latency", cwd=wt)
        self.log("--kind", "decision", "keep it flat", "--because", "simple")
        here = self.resume()["resume"]
        self.assertEqual([line["run_id"] for line in here["other_contexts"]], [second])
        (line,) = here["other_contexts"]
        self.assertEqual(line["branch"], "task/b")
        self.assertEqual(Path(line["worktree"]).resolve(), wt.resolve())
        self.assertIn(second, line["line"])
        self.assertIn("task/b", line["line"])
        self.assertNotIn("\n", line["line"])
        # Nothing of the other run is mixed into this one.
        self.assertEqual([item["text"] for item in here["decisions"]], ["keep it flat"])
        self.assertEqual(here["hypotheses"], [])
        there = self.resume(wt)["resume"]
        self.assertEqual([item["text"] for item in there["decisions"]], ["use a queue"])
        self.assertEqual([item["id"] for item in there["hypotheses"]], ["H1"])
        self.assertEqual([line["run_id"] for line in there["other_contexts"]], [first])

    def test_a_context_without_a_run_does_not_take_another_one(self):
        wt = self.add_worktree()
        first = self.start()
        done = self.run_in(wt, "continue", "--store", self.store, check=False)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("no run is open for this checkout and branch", done.stderr)
        self.assertIn(first, done.stderr)
        self.assertIn("left alone", done.stderr)
        self.assertEqual(done.stdout, "")

    def test_an_ambiguous_binding_is_not_picked(self):
        # `start` refuses a second run for a context; a second one opened at
        # the coordinator's own entry, as an older release could, leaves two.
        first = self.start()
        second = self.fixture.request(opening(self.base))["run_id"]
        self.assertNotEqual(first, second)
        before = self.json_in(self.fixture.repo, "status", "--store", self.store, "--run", first)
        done = self.run_in(self.fixture.repo, "continue", "--store", self.store, check=False)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("several runs are bound to this branch", done.stderr)
        self.assertIn(first, done.stderr)
        self.assertIn(second, done.stderr)
        self.assertEqual(done.stdout, "")
        # Nothing moved: both runs are as they were.
        after = self.json_in(self.fixture.repo, "status", "--store", self.store, "--run", first)
        self.assertEqual(before["revision"], after["revision"])
        # Naming one resumes it, and lists the other as a context.
        named = json.loads(self.run_in(
            self.fixture.repo, "continue", "--store", self.store, "--run", second).stdout)
        self.assertEqual(named["resume"]["run_id"], second)

    def test_a_renamed_branch_with_ancestry_keeps_its_binding(self):
        run = self.start()
        self.fixture.git("branch", "-m", "task/a", "task/renamed")
        # The renamed branch moved on from the commit the run opened on.
        (self.fixture.repo / "notes.txt").write_text("more\n")
        self.fixture.git("add", "notes.txt")
        self.fixture.git("commit", "-q", "-m", "more")
        resumed = self.resume()["resume"]
        self.assertEqual(resumed["run_id"], run)
        self.assertEqual(resumed["bound_by"], "renamed_branch")
        self.assertEqual(resumed["renamed_from"], "task/a")
        self.assertEqual(resumed["context"]["branch"], "task/renamed")

    def test_a_branch_that_does_not_continue_the_run_is_reported_not_bound(self):
        run = self.start()
        # Another history under the same branch name's place: not a descendant.
        self.fixture.git("checkout", "-q", "--orphan", "task/other")
        self.fixture.git("commit", "-q", "-m", "unrelated", "--allow-empty")
        before = self.json_in(self.fixture.repo, "status", "--store", self.store, "--run", run)
        done = self.run_in(self.fixture.repo, "continue", "--store", self.store, check=False)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("no run is open for this checkout and branch", done.stderr)
        self.assertIn(f"run {run}", done.stderr)
        self.assertIn("not shown to be its rename", done.stderr)
        after = self.json_in(self.fixture.repo, "status", "--store", self.store, "--run", run)
        self.assertEqual(before["revision"], after["revision"])

    def test_a_new_branch_from_the_same_commit_is_not_a_rename(self):
        run = self.start()
        # The old name still exists, so this is another branch, and it is its own context.
        self.fixture.git("switch", "-q", "-c", "task/next")
        done = self.run_in(self.fixture.repo, "continue", "--store", self.store, check=False)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("not shown to be its rename", done.stderr)
        other = self.start()
        self.assertNotEqual(other, run)
        self.assertEqual(self.resume()["resume"]["run_id"], other)

    def test_a_renamed_branch_keeps_its_run_so_start_opens_no_second_one(self):
        run = self.start()
        self.fixture.git("branch", "-m", "task/a", "task/renamed")
        refused = self.json_in(self.fixture.repo, "start", "--store", self.store)
        self.assertEqual(refused["disposition"], "conflict", refused)
        self.assertIn(run, refused["reason"])

    def test_the_resume_point_is_read_from_the_store_alone(self):
        self.start()
        self.log("--kind", "decision", "keep the flag", "--because", "callers use it")
        resumed = self.resume()
        point = resumed["resume"]
        self.assertEqual(point["graph"], [])
        self.assertEqual([item["because"] for item in point["decisions"]], ["callers use it"])
        self.assertIn("next_action", resumed)
        self.assertEqual(point["current_receipts"], [])


class HypothesisTests(ResumeCase):
    """A hypothesis closes on receipts, and delivery waits for it."""

    def blockers(self, subject=None):
        subject = subject or self.fixture.git("rev-parse", "HEAD^{tree}")
        handoff = self.json_in(
            self.fixture.repo, "handoff", "--store", self.store, "--repo", str(self.fixture.repo),
            "--run", self.run_id, "--subject", subject)
        return {
            item["requirement"]: item for item in handoff["delivery"]["evidence"]["blockers"]
            if item["requirement"].startswith("hypothesis:")
        }

    def setUp(self):
        super().setUp()
        self.run_id = self.start()

    def test_a_hypothesis_without_receipts_blocks_delivery_and_the_refusal_names_it(self):
        logged = json.loads(self.log("--kind", "hypothesis", "the probe improves").stdout)
        self.assertEqual(logged["id"], "H1")
        held = self.blockers()
        self.assertEqual(list(held), ["hypothesis:H1"])
        self.assertEqual(held["hypothesis:H1"]["reason"], "hypothesis_unresolved")
        self.assertIn("H1", held["hypothesis:H1"]["hint"])
        self.assertIn("the probe improves", held["hypothesis:H1"]["hint"])

    def test_a_decision_that_names_it_resolves_it(self):
        self.log("--kind", "hypothesis", "the probe improves")
        self.assertEqual(list(self.blockers()), ["hypothesis:H1"])
        refused = self.log("--kind", "decision", "keep it", "--because", "r", "--hypothesis", "H9",
                           check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("no hypothesis H9", refused.stderr)
        self.log("--kind", "decision", "keep it", "--because", "the cost is paid later",
                 "--hypothesis", "H1")
        self.assertEqual(self.blockers(), {})
        views = self.resume()["resume"]["hypotheses"]
        self.assertEqual([(view["id"], view["state"]) for view in views], [("H1", "decided")])
        self.assertIn("the cost is paid later", views[0]["detail"])

    def test_a_hypothesis_names_an_existing_criterion_only(self):
        refused = self.log("--kind", "hypothesis", "x", "--criterion", "NOPE", check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("NOPE", refused.stderr)

    def test_an_entry_kind_keeps_to_its_own_options(self):
        for argv in (("--kind", "note", "t", "--criterion", "C"),
                     ("--kind", "note", "t", "--hypothesis", "H1"),
                     ("--kind", "note", "t", "--quote-last-user-turn"),
                     ("--kind", "note")):
            self.assertNotEqual(self.log(*argv, check=False).returncode, 0, argv)

    @unittest.skipUnless(RUNNER, "requires a local Docker runner")
    def test_receipts_keep_a_hypothesis_or_make_it_resolve_and_a_revert_resolves_it(self):
        self.criterion("C", "probe", None)
        self.log("--kind", "hypothesis", "good flag makes the probe pass", "--criterion", "C")
        # No progress: the probe fails as it did before.
        self.write("flag.txt", "still bad\n")
        failed = self.check("probe")
        self.assertNotEqual(failed["attempt"]["outcome"], "command_succeeded")
        held = self.blockers(failed["attempt"]["subject"])
        self.assertEqual(list(held), ["hypothesis:H1"])
        self.assertIn("no check it concerns moved toward green", held["hypothesis:H1"]["hint"])
        # A revert: the candidate no longer holds the changed path as it was left.
        self.write("flag.txt", "bad\n")
        reverted = self.check("probe")
        self.assertEqual(self.blockers(reverted["attempt"]["subject"]), {})
        states = [view["state"] for view in self.resume()["resume"]["hypotheses"]]
        self.assertEqual(states, ["reverted"])
        # The same work, kept: a second hypothesis whose receipts moved toward green.
        self.log("--kind", "hypothesis", "good flag passes", "--criterion", "C")
        self.write("flag.txt", "good\n")
        green = self.check("probe")
        self.assertEqual(green["attempt"]["outcome"], "command_succeeded")
        self.assertEqual(self.blockers(green["attempt"]["subject"]), {})
        states = [view["state"] for view in self.resume()["resume"]["hypotheses"]]
        self.assertEqual(states, ["reverted", "kept"])
        # The current receipt is shown, so it need not be repeated.
        current = self.resume()["resume"]["current_receipts"]
        self.assertEqual([item["verifier"] for item in current], ["probe"])

    @unittest.skipUnless(RUNNER, "requires a local Docker runner")
    def test_a_regression_must_resolve_and_a_decision_that_keeps_it_does(self):
        self.criterion("C", "probe", None)
        self.write("flag.txt", "good\n")
        self.assertEqual(self.check("probe")["attempt"]["outcome"], "command_succeeded")
        self.log("--kind", "hypothesis", "a plain flag is simpler", "--criterion", "C")
        self.write("flag.txt", "plain\n")
        worse = self.check("probe")
        held = self.blockers(worse["attempt"]["subject"])
        self.assertIn("a check it concerns regressed", held["hypothesis:H1"]["hint"])
        views = self.resume()["resume"]["hypotheses"]
        self.assertEqual([view["state"] for view in views], ["must_resolve"])
        self.log("--kind", "decision", "keep the plain flag", "--because", "the probe is replaced next",
                 "--hypothesis", "H1")
        self.assertEqual(self.blockers(worse["attempt"]["subject"]), {})

    def write(self, path, text):
        (self.fixture.repo / path).write_text(text, encoding="utf-8")


class RulingTests(ResumeCase):
    """A ruling is the user's own words, copied by a hook."""

    SAID = "No — keep the old format, \"quoted\" as is.\nSecond line, ñ ✓"

    def setUp(self):
        super().setUp()
        self.run_id = self.start()

    def test_a_marked_ruling_quotes_the_users_last_turn_verbatim(self):
        self.hook("user-prompt-submit", {"prompt": "an earlier turn"})
        self.hook("user-prompt-submit", {"prompt": self.SAID})
        logged = json.loads(self.log("--kind", "ruling", "--quote-last-user-turn").stdout)
        self.assertEqual(logged["quoted"], self.SAID)
        # Only the latest turn is held, never the conversation.
        turns = self.kinds("user_turn")
        self.assertEqual(len(turns), 1)
        self.assertEqual(json.loads(turns[0][1])["text"], self.SAID)
        report = self.run_in(self.fixture.repo, "report", "--store", self.store).stdout
        for line in self.SAID.splitlines():
            self.assertIn(f"> {line}", report)
        self.assertNotIn("an earlier turn", report)
        rulings = self.resume()["resume"]["rulings"]
        self.assertEqual([ruling["text"] for ruling in rulings], [self.SAID])
        self.assertEqual(rulings[0]["source"], "marked")
        self.assertRegex(rulings[0]["at"], r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")

    def test_the_agent_cannot_supply_the_text(self):
        self.hook("user-prompt-submit", {"prompt": self.SAID})
        for argv in (("--kind", "ruling", "the user agreed", "--quote-last-user-turn"),
                     ("--kind", "ruling", "the user agreed"),
                     ("--kind", "ruling")):
            refused = self.log(*argv, check=False)
            self.assertNotEqual(refused.returncode, 0, argv)
            self.assertIn("the user's own words", refused.stderr)
        self.assertEqual(self.kinds("ruling"), [])
        report = self.run_in(self.fixture.repo, "report", "--store", self.store).stdout
        self.assertNotIn("the user agreed", report)

    def test_a_ruling_needs_a_recorded_turn(self):
        refused = self.log("--kind", "ruling", "--quote-last-user-turn", check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("no user turn is recorded", refused.stderr)

    def test_the_same_turn_is_quoted_once(self):
        self.hook("user-prompt-submit", {"prompt": self.SAID})
        self.log("--kind", "ruling", "--quote-last-user-turn")
        self.log("--kind", "ruling", "--quote-last-user-turn")
        self.assertEqual(len(self.kinds("ruling")), 1)

    def test_a_turn_is_kept_only_where_a_run_is_bound(self):
        wt = self.add_worktree()
        self.hook("user-prompt-submit", {"prompt": "no run here"}, cwd=wt)
        self.assertEqual(self.kinds("user_turn"), [])

    def test_a_turn_that_answers_a_request_of_haydn_is_kept_as_a_ruling(self):
        # An attempt waits for the operator's approval.
        self.config.write_text('[automation]\napproval = "manual"\ndelivery = "manual"\n')
        self.cli("check", "--store", self.store, "probe", check=False)
        status = self.json_in(self.fixture.repo, "status", "--store", self.store)
        self.assertEqual(status["next_action"]["action"], "await_approval")
        self.hook("user-prompt-submit", {"prompt": "Yes, approve it once."})
        self.hook("post-tool-use", {
            "tool_name": "AskUserQuestion", "tool_input": {"questions": []},
            "tool_response": {"answers": {"Run the probe?": "Yes, in a container"}}})
        texts = [ruling["text"] for ruling in self.resume()["resume"]["rulings"]]
        self.assertEqual(texts, ["Yes, approve it once.", "Yes, in a container"])
        asked = [ruling.get("asked") for ruling in self.resume()["resume"]["rulings"]]
        self.assertEqual(asked, [None, "Run the probe?"])
        self.assertEqual([ruling["source"] for ruling in self.resume()["resume"]["rulings"]],
                         ["approval", "approval"])

    def test_a_turn_that_answers_nothing_is_not_a_ruling(self):
        # The next action is the agent's: nothing is waiting on the user.
        self.hook("user-prompt-submit", {"prompt": "please add a test"})
        self.assertEqual(self.resume()["resume"]["rulings"], [])


if __name__ == "__main__":
    unittest.main()
