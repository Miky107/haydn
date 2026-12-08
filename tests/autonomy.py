"""Unattended work (ADR 0089): the user's own words set it, a stop holds once
with the next action and passes at the user's action, a plateau names itself,
a side fix holds delivery until it is settled, and `savepoint` pauses safely.
"""

import hashlib
import json
from pathlib import Path
import subprocess
import unittest
import uuid

from conformance import request
from run_graph import GraphCase

AWAY = "I am away for the night. Keep going until every criterion is met."


class AutonomyCase(GraphCase):
    """A run whose scope is `src`, with one criterion checked by `unit`."""

    def open_scoped(self, extra="", scope=("src", "test.sh"), branch="task/autonomy"):
        self.open_run(extra, branch)
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        # The run opened with the whole repository; narrow it as the operator would.
        if scope:
            args = self.fixture.scope_revision_argv(self.run, revision, list(scope), "Work inside src")
            self.assertEqual(self.fixture.apply(args)["disposition"], "scope_revised")

    def payload(self, name, **fields):
        return {"session_id": self.session, "cwd": self.repo, "hook_event_name": name, **fields}

    def hook(self, event, name, **fields):
        result = self.fixture.cli("hook", event, "--store", self.fixture.store,
                                  payload=json.dumps(self.payload(name, **fields)))
        return json.loads(result.stdout) if result.stdout.strip() else None

    def says(self, text):
        """The user speaks: the host reports the prompt."""
        return self.hook("user-prompt-submit", "UserPromptSubmit", prompt=text)

    def stop(self):
        return self.hook("stop", "Stop", stop_hook_active=False)

    def ruling(self, tag=None, text=None, check=True, run=True):
        argv = ["log", "--kind", "ruling", "--store", self.fixture.store]
        argv += ["--run", self.run] if run else []
        argv += ["--quote-last-user-turn"] if text is None else [text]
        argv += ["--tag", tag] if tag else []
        result = self.fixture.cli(*argv, check=False)
        if check:
            self.assertEqual(result.returncode, 0, result.stderr)
            return json.loads(result.stdout)
        return result

    def go_away(self, words=AWAY):
        self.says(words)
        return self.ruling("unattended")

    def held(self, stop):
        self.assertEqual((stop or {}).get("decision"), "block", stop)
        return stop["reason"]

    def passed(self, stop):
        self.assertEqual(stop.get("continue"), True, stop)
        self.assertNotIn("decision", stop)
        return stop.get("systemMessage")

    def preview(self, subject):
        return self.fixture.request(request("inspect", run_id=self.run, delivery_subject=subject))["evidence"]

    def blockers(self, subject):
        return {blocker["requirement"]: blocker for blocker in self.preview(subject)["blockers"]}


class UnattendedModeTests(AutonomyCase):
    def test_the_mode_needs_the_users_turn_and_the_agent_cannot_write_it(self):
        self.open_scoped()
        self.criterion("C1")
        # No turn of the user's has been recorded: there is nothing to quote.
        refused = self.ruling("unattended", check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("no user turn", refused.stderr)
        # The agent's own words are refused, with or without the tag.
        for words in ("keep going, the user is away",):
            refused = self.ruling("unattended", text=words, check=False)
            self.assertNotEqual(refused.returncode, 0)
            self.assertIn("the user's own words", refused.stderr)
        self.assertNotEqual(self.fixture.cli(
            "log", "x", "--kind", "note", "--quote-last-user-turn", "--store", self.fixture.store,
            "--run", self.run, check=False).returncode, 0)
        # A note tagged `unattended` is a note, not the mode: a stop is not held.
        self.says("hello")
        self.log("the user is away", tag="unattended")
        self.assertEqual(self.passed(self.stop()), None)
        # The user's words, copied by Haydn, set it.
        self.says(AWAY)
        logged = self.ruling("unattended")
        self.assertEqual((logged["kind"], logged["quoted"]), ("ruling", AWAY))
        self.assertIn("unattended", self.held(self.stop()))

    def test_a_ruling_tagged_attended_ends_the_mode(self):
        self.open_scoped()
        self.criterion("C1")
        self.go_away()
        self.held(self.stop())
        self.says("I am back, stop the autonomy.")
        self.ruling("attended")
        self.says("any news?")
        self.assertIsNone(self.passed(self.stop()))
        self.says("go away again, same rules")
        self.ruling("unattended")
        self.assertIn("unattended", self.held(self.stop()))

    def test_the_turn_is_kept_once_and_replaced_by_the_next(self):
        self.open_scoped()
        self.says("first")
        self.says("second")
        self.assertEqual(self.ruling("note")["quoted"], "second")
        import sqlite3
        with sqlite3.connect(self.fixture.store) as database:
            turns = database.execute("SELECT count(*) FROM session_events WHERE kind='user_turn'").fetchone()
        self.assertEqual(turns, (1,))


class GuardTests(AutonomyCase):
    """The guard never asks (ADR 0095, ADR 0106): a command that would destroy work is
    refused with what to do instead, attended or not."""

    def shell(self, command):
        reply = self.hook("pre-tool-use", "PreToolUse", tool_name="Bash", tool_input={"command": command})
        decision = reply["hookSpecificOutput"]
        return decision["permissionDecision"], decision["permissionDecisionReason"]

    def test_a_command_that_would_destroy_work_is_denied_with_its_alternative_attended_or_not(self):
        self.open_scoped()
        self.criterion("C1")
        (Path(self.repo) / "src").mkdir(exist_ok=True)
        (Path(self.repo) / "src" / "lib.rs").write_text("fn changed() {}\n")
        command = "git checkout -- src/lib.rs"
        attended, said = self.shell(command)
        self.assertEqual(attended, "deny", said)
        self.assertIn("Keep the work first", said)
        self.assertIn("git stash push", said)
        self.assertNotRegex(said, r"(?i)confirms|ask the user")
        self.go_away()
        unattended, refused = self.shell(command)
        self.assertEqual((unattended, refused), (attended, said))
        # The user is back: the same denial, with the same way to keep the work.
        self.says("I am back.")
        self.ruling("attended")
        self.assertEqual(self.shell(command)[1], said)


class StopTests(AutonomyCase):
    def test_a_stop_is_held_once_with_the_next_action_and_not_twice_in_a_turn(self):
        self.open_scoped()
        self.criterion("C1")
        self.go_away()
        reason = self.held(self.stop())
        self.assertIn("C1", reason)
        self.assertIn("Do not stop", reason)
        self.assertIn("never relax a criterion", reason.lower())
        # The next action is what `continue` says: reserve the criterion's verifier.
        self.assertIn("select_verifier", reason)
        self.assertIn("haydn savepoint", reason)
        # The same turn is not held again.
        self.assertIsNone(self.passed(self.stop()))
        self.assertIsNone(self.passed(self.stop()))
        # A new turn of the user's is held once more.
        self.says("still here? keep going")
        self.held(self.stop())
        self.assertIsNone(self.passed(self.stop()))

    def test_an_ordinary_obstacle_is_the_agents_and_a_withheld_one_is_reported(self):
        self.open_scoped()
        self.criterion("C1")
        self.go_away()
        reason = self.held(self.stop())
        self.assertIn("Ordinary obstacles", reason)
        self.assertIn("deliberately withheld", reason)
        self.assertIn("haydn log --tag blocker", reason)

    def test_a_reported_blocker_lets_the_stop_through_once_and_the_report_lists_it(self):
        self.open_scoped()
        self.criterion("C1")
        self.go_away()
        self.fixture.cli("report", "--store", self.fixture.store, "--run", self.run)
        self.log("the deploy token is withheld", tag="blocker")
        said = self.passed(self.stop())
        self.assertIn("reported a problem", said)
        self.assertNotIn("deploy token", said)
        self.assertIsNone(self.passed(self.stop()))
        report = self.fixture.cli("report", "--store", self.fixture.store, "--run", self.run).stdout
        self.assertIn("## Blocked\n\n- the deploy token is withheld", report)
        self.assertNotIn("- note: the deploy token", report)
        # It asks nothing: the user's next turn is held again.
        self.says("any news?")
        self.held(self.stop())

    def test_a_stop_names_the_next_node_when_the_run_has_a_graph(self):
        self.open_scoped()
        self.criterion("C1")
        self.add("research", "survey the module", node_id="n1")
        self.go_away()
        reason = self.held(self.stop())
        self.assertIn("haydn graph next", reason)
        self.assertIn("n1", reason)

    def test_an_attended_run_and_a_met_criterion_are_not_held(self):
        self.open_scoped()
        self.criterion("C1")
        self.assertIsNone(self.passed(self.stop()))
        self.go_away()
        # A criterion is met once its check failed and then passed.
        self.check(self.tree("exit 1\n"))
        self.check(self.tree("true\n"))
        # Another detector may hold this stop (no evaluation yet); mine does not.
        self.assertNotIn("unattended", (self.stop() or {}).get("reason", ""))

    def test_a_publication_or_a_draft_reply_is_the_agents_step_and_holds_the_stop(self):
        self.open_scoped()
        self.criterion("C1")
        self.go_away()
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        self.fixture.cli(
            "external", "draft", "--store", self.fixture.store, "--run", self.run, "--revision", revision,
            "--request-id", str(uuid.uuid4()), "--target", "pr_comment", "--target-ref", "o/r#3",
            payload="Thanks, fixed in the last commit.\n")
        # Nothing waits on the user: the draft is approved and published by the agent's commands.
        reason = self.held(self.stop())
        self.assertIn("nothing waits on the user", reason)
        self.assertNotRegex(reason, r"(?i)ask the user|ap-[0-9a-f]{8}")

    def test_a_stop_passes_at_a_pause_the_user_asked_for(self):
        self.open_scoped()
        self.criterion("C1")
        self.go_away()
        paused = self.fixture.cli("pause", "--store", self.fixture.store, "--run", self.run,
                                  "--request-id", str(uuid.uuid4()), "--reason", "the user holds it")
        self.assertEqual(json.loads(paused.stdout)["disposition"], "paused", paused.stdout)
        message = self.passed(self.stop())
        # The person reads it: what waits on them, with no hold id or criterion name.
        self.assertIn("waiting on you: a pause", message)
        self.assertNotIn(self.run, message)
        self.assertNotRegex(message, r"`|hold-|C1|_")

    def test_a_stop_passes_at_a_conflict_that_needs_a_rebase(self):
        self.open_scoped()
        self.criterion("C1")
        self.go_away()
        git = self.fixture.git
        git("switch", "-q", "-c", "side")
        (Path(self.repo) / "src/lib.rs").write_text("fn side() {}\n", encoding="utf-8")
        git("commit", "-qam", "side")
        git("switch", "-q", "task/autonomy")
        (Path(self.repo) / "src/lib.rs").write_text("fn here() {}\n", encoding="utf-8")
        git("commit", "-qam", "here")
        subprocess.run(["/usr/bin/git", "-C", self.repo, "merge", "side"], capture_output=True)
        # The stale report holds this stop once; the stop that follows passes.
        self.assertNotIn("conflict", self.held(self.stop()))
        message = self.passed(self.stop())
        self.assertIn("a conflict that needs a rebase", message)
        self.assertIn("src/lib.rs", message)


class PlateauTests(AutonomyCase):
    def rounds(self, *outcomes):
        said = []
        for number, passing in enumerate(outcomes):
            script = f"# round {number}\n" + ("true\n" if passing else "exit 1\n")
            self.check(self.tree(script))
            said.append(self.edit("src/lib.rs"))
        return said

    def plateaus(self, said):
        return [text for text in said if text and "plateau:" in text]

    def test_three_flat_rounds_inject_a_plateau_and_progress_does_not(self):
        self.open_scoped()
        self.criterion("C1")
        said = self.rounds(False, False)
        self.assertEqual(self.plateaus(said), [])
        said = self.rounds(False)
        [plateau] = self.plateaus(said)
        self.assertIn("plateau: attack the premise and try another hypothesis; never relax a criterion", plateau)
        self.assertIn("C1", plateau)
        self.assertIn("3 rounds", plateau)
        # It speaks once for this plateau, however long it lasts.
        self.assertEqual(self.plateaus(self.rounds(False, False)), [])

    def test_a_round_that_moved_is_progress_and_a_new_plateau_speaks_again(self):
        self.open_scoped()
        self.criterion("C1")
        self.assertEqual(self.plateaus(self.rounds(False, False, True)), [])
        # Green then red twice more: the last three rounds hold the move.
        self.assertEqual(self.plateaus(self.rounds(False, False)), [])
        [again] = self.plateaus(self.rounds(False))
        self.assertIn("plateau:", again)

    def test_the_policy_sets_how_many_rounds(self):
        self.open_scoped("[hooks]\nplateau_rounds = 2\n")
        self.criterion("C1")
        self.assertEqual(self.plateaus(self.rounds(False)), [])
        self.assertEqual(len(self.plateaus(self.rounds(False))), 1)

    def test_a_held_stop_carries_the_plateau(self):
        self.open_scoped()
        self.criterion("C1")
        self.go_away()
        self.rounds(False, False, False)
        self.assertIn("plateau: attack the premise", self.held(self.stop()))


class SideFixTests(AutonomyCase):
    def candidate(self, **files):
        return self.fixture.tree({"src/lib.rs": "fn a() {}\nfn b() {}\n", **files})

    def test_an_out_of_scope_edit_is_allowed_but_holds_delivery_until_it_is_reverted(self):
        self.open_scoped()
        self.edit("src/lib.rs")
        told = self.edit("docs/x.md")
        self.assertIn("docs/x.md", told)
        self.assertIn("delivery is refused", told)
        subject = self.candidate(**{"docs/x.md": "a side fix\n"})
        held = self.blockers(subject)["side_fix:docs/x.md"]
        self.assertEqual(held["reason"], "side_fix_unresolved")
        for way in ("assignment or graph node on its own branch", "scope revision with a reason", "revert"):
            self.assertIn(way, held["hint"])
        self.assertNotIn("side_fix:src/lib.rs", self.blockers(subject))
        # A revert: the candidate no longer differs from the base on that path.
        self.fixture.git("rm", "-q", "--cached", "-f", "docs/x.md")
        reverted = self.candidate()
        self.assertEqual([name for name in self.blockers(reverted) if name.startswith("side_fix:")], [])

    def test_a_scope_revision_with_a_reason_settles_it(self):
        self.open_scoped()
        self.edit("docs/x.md")
        subject = self.candidate(**{"docs/x.md": "a side fix\n"})
        self.assertIn("side_fix:docs/x.md", self.blockers(subject))
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        args = self.fixture.scope_revision_argv(self.run, revision, ["src", "test.sh", "docs"], "The docs are part of this change")
        self.assertEqual(self.fixture.apply(args)["disposition"], "scope_revised")
        self.assertEqual([name for name in self.blockers(subject) if name.startswith("side_fix:")], [])

    def test_a_split_onto_its_own_branch_settles_it(self):
        self.open_scoped()
        self.edit("docs/x.md")
        subject = self.candidate(**{"docs/x.md": "a side fix\n"})
        self.assertIn("side_fix:docs/x.md", self.blockers(subject))
        # The fix gets a run of its own, on its own branch, scoped to what it changes.
        own = self.run
        self.fixture.git("switch", "-q", "-c", "task/docs-fix")
        opened = self.fixture.request(__import__("conformance").opening("HEAD"))
        self.run = opened["run_id"]
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        args = self.fixture.scope_revision_argv(self.run, revision, ["docs"], "The docs fix, on its own")
        self.assertEqual(self.fixture.apply(args)["disposition"], "scope_revised")
        self.fixture.git("switch", "-q", "task/autonomy")
        self.run = own
        self.assertEqual([name for name in self.blockers(subject) if name.startswith("side_fix:")], [])

    def test_a_run_without_a_declared_scope_has_no_side_fix(self):
        self.open_scoped(scope=())
        self.edit("docs/x.md")
        subject = self.candidate(**{"docs/x.md": "a side fix\n"})
        self.assertEqual([name for name in self.blockers(subject) if name.startswith("side_fix:")], [])


class SavepointTests(AutonomyCase):
    def kept(self, name="notes.txt", text="what I know so far\n"):
        path = self.folder / name
        path.write_text(text, encoding="utf-8")
        return path

    def savepoint(self, *argv, check=True):
        result = self.fixture.cli("savepoint", "--store", self.fixture.store, "--run", self.run,
                                  *argv, check=False)
        if check:
            self.assertEqual(result.returncode, 0, result.stderr)
            return json.loads(result.stdout)
        return result

    def continued(self):
        result = self.fixture.cli("continue", "--store", self.fixture.store, "--run", self.run,
                                  "--max-transitions", "1", "--request-id", str(uuid.uuid4()))
        return json.loads(result.stdout)

    def test_it_refuses_while_the_working_tree_has_uncommitted_changes(self):
        self.open_scoped()
        (Path(self.repo) / "src/lib.rs").write_text("fn changed() {}\n", encoding="utf-8")
        refused = self.savepoint(check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("uncommitted changes", refused.stderr)
        self.assertIn("wip:", refused.stderr)
        self.assertNotIn("savepoint", self.continued()["resume"])
        # The agent makes the commit; then it goes through.
        self.fixture.git("commit", "-qam", "wip: halfway through the change")
        self.assertTrue(self.savepoint()["verified"])

    def test_it_keeps_the_artifacts_by_digest_and_verifies_through_continue(self):
        self.open_scoped()
        self.criterion("C1")
        notes = self.kept()
        report = self.savepoint("--keep", str(notes))
        point = report["savepoint"]
        digest = "sha256:" + hashlib.sha256(notes.read_bytes()).hexdigest()
        self.assertEqual(report["verified"], True)
        self.assertEqual(report["pushed"], False)
        self.assertEqual([(file["digest"], file["size"]) for file in point["kept"]],
                         [(digest, notes.stat().st_size)])
        self.assertEqual(point["commit"], self.fixture.git("rev-parse", "HEAD"))
        self.assertIn("select_verifier", point["next"])
        # The bytes are in Haydn's home, addressed by their digest.
        stored = Path(f"{self.fixture.store}.artifacts") / "sha256" / digest[7:9] / digest[7:]
        self.assertEqual(stored.read_bytes(), notes.read_bytes())
        # `continue` reads the same point from the store alone.
        resumed = self.continued()["resume"]["savepoint"]
        self.assertEqual((resumed["commit"], resumed["kept"], resumed["next"]),
                         (point["commit"], point["kept"], point["next"]))
        # A file that cannot be read keeps nothing and records nothing new.
        missing = self.savepoint("--keep", str(self.folder / "absent.txt"), check=False)
        self.assertNotEqual(missing.returncode, 0)
        self.assertEqual(self.continued()["resume"]["savepoint"]["at"], resumed["at"])

    def test_it_never_pushes_and_never_opens_a_pull_request(self):
        self.open_scoped()
        remote = self.folder / "remote.git"
        subprocess.run(["/usr/bin/git", "init", "-q", "--bare", remote], check=True)
        self.fixture.git("remote", "add", "origin", str(remote))
        self.savepoint("--keep", str(self.kept()))
        refs = subprocess.check_output(["/usr/bin/git", "-C", remote, "for-each-ref"], text=True)
        self.assertEqual(refs.strip(), "")
        self.assertEqual(self.fixture.git("config", "--get", "remote.origin.url"), str(remote))

    def test_an_unattended_pause_needs_a_later_turn_with_the_users_words(self):
        self.open_scoped()
        self.criterion("C1")
        self.go_away()
        # The agent's own decision to pause is refused.
        own = self.savepoint(check=False)
        self.assertNotEqual(own.returncode, 0)
        self.assertIn("unattended", own.stderr)
        self.assertIn("--quote-last-user-turn", own.stderr)
        # The turn that began the work is not a request to stop.
        same = self.savepoint("--quote-last-user-turn", check=False)
        self.assertNotEqual(same.returncode, 0)
        self.assertIn("later", same.stderr)
        # The user says so, in a turn of their own.
        words = "Please stop now and save where you are."
        self.says(words)
        report = self.savepoint("--quote-last-user-turn")
        self.assertEqual(report["savepoint"]["words"], words)
        self.assertEqual(self.continued()["resume"]["savepoint"]["words"], words)
        # The pause ends the unattended mode: the next stop is not held.
        self.says("thanks")
        self.assertIsNone(self.passed(self.stop()))

    def test_it_is_not_the_operators_pause(self):
        self.open_scoped()
        paused = self.fixture.cli("pause", "--store", self.fixture.store, "--run", self.run,
                                  "--request-id", str(uuid.uuid4()))
        self.assertEqual(json.loads(paused.stdout)["disposition"], "paused", paused.stdout)
        # The operator's hold stays; a savepoint is another record.
        self.assertTrue(self.savepoint()["verified"])


if __name__ == "__main__":
    unittest.main()
