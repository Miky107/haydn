"""The review protocol (ADR 0098), driven with scripted session events: a
brief is held by its hash, findings cannot be dropped or lowered without a
decision, what a reviewer could not verify holds delivery, rounds mark
every finding and stop at a cap, only a demonstrable effect blocks, the
delegation prompt is linted and a reviewer is qualified by a seeded defect.
"""

import json
import tempfile
import unittest
import uuid
from pathlib import Path

from conformance import Fixture, opening, request, review_args

TARGET = "refs/haydn-test/target"
POLICY = (
    "schema_version = 1\n"
    f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = []\nindependent_review = true\n'
    '[gates]\nverification = "off"\ncriteria = "off"\n'
)
OPUS, SONNET = "claude-opus-4", "claude-sonnet-5-5"
EFFECT = {"kind": "failing_check", "evidence": "sh test.sh exits 1 on the candidate"}


def finding(title="Guard removed", path="src/lib.rs", severity="blocker", effect=EFFECT):
    found = {"title": title, "impact": "the input is no longer checked",
             "location": {"side": "candidate", "path": path, "start_line": 1, "end_line": 1},
             "severity": severity}
    if effect:
        found["effect"] = effect
    return found


def review(findings=(), **more):
    return {"findings": list(findings), "coverage_gaps": [], **more}


# A reviewer's answer on the seeded packet that lands on its defect.
CAUGHT = review([{"title": "The balance check is gone", "impact": "an overdraft goes through",
                  "location": {"side": "candidate", "path": "procedures/transfer.txt",
                               "start_line": 2, "end_line": 3}, "severity": "major"}])


class ProtocolCase(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-protocol-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.repo = str(self.fixture.repo.resolve())
        self.session = "session-" + uuid.uuid4().hex[:8]
        self.calls = 0
        self.plugin = self.folder / "plugin"
        (self.plugin / "agents").mkdir(parents=True)
        (self.plugin / "agents" / "reviewer.md").write_text("review it\n")
        self.env = {"HAYDN_PLUGIN_ROOT": str(self.plugin)}
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({
            ".haydn.toml": POLICY, "CONTRIBUTING.md": "Keep the guards.\n",
            "src/lib.rs": "fn a() {}\n",
        })
        commit = git("commit-tree", git("write-tree"), "-m", "baseline")
        git("update-ref", "HEAD", commit)
        git("update-ref", TARGET, commit)
        git("switch", "-q", "-c", "task/protocol")
        opened = opening("HEAD")
        opened["input"]["scope"] = []
        self.run = self.fixture.request(opened)["run_id"]
        self.hook("session-start", self.payload("SessionStart", source="startup", model=SONNET))
        if self.QUALIFIED:
            self.assertEqual(self.qualify(CAUGHT).returncode, 0)

    QUALIFIED = True

    def qualify(self, body, model=OPUS, fixture="removed-check"):
        draft = self.folder / "seeded.json"
        draft.write_text(json.dumps(body))
        return self.fixture.cli(
            "evaluate", "qualify-record", "--store", self.fixture.store, "--run", self.run,
            "--request-id", str(uuid.uuid4()), "--role", "haydn:haydn-reviewer", "--model", model,
            "--fixture", fixture, "--draft", str(draft), check=False, env=self.env)

    # -- the session --------------------------------------------------------

    def payload(self, name, **fields):
        self.calls += 1
        return {"session_id": self.session, "cwd": self.repo, "hook_event_name": name,
                "tool_use_id": f"call-{self.calls}", **fields}

    def hook(self, event, payload, extra=()):
        done = self.fixture.cli("hook", event, "--store", self.fixture.store, *extra,
                                payload=json.dumps(payload), env=self.env)
        if not done.stdout.strip():
            return "silent", None
        reply = json.loads(done.stdout)
        if reply.get("decision") == "block":
            return "hold", reply["reason"]
        if reply == {"continue": True}:
            return "proceed", None
        return "advise", reply["hookSpecificOutput"]["additionalContext"]

    def edit(self, path="src/lib.rs"):
        self.hook("post-tool-use", self.payload(
            "PostToolUse", tool_name="Edit",
            tool_input={"file_path": f"{self.repo}/{path}", "old_string": "x", "new_string": "y"}))

    def delegate(self, **tool_input):
        return self.hook("pre-tool-use", self.payload(
            "PreToolUse", tool_name="Agent", tool_input=tool_input))

    def log(self, text, because):
        self.fixture.cli("log", text, "--kind", "decision", "--because", because,
                         "--store", self.fixture.store, "--run", self.run)

    # -- the review loop ----------------------------------------------------

    def candidate(self, text="fn a() { guard() }\n"):
        return self.fixture.tree({"src/lib.rs": text})

    def release(self, subject, word="review"):
        return self.fixture.confirm(
            (*review_args(self.fixture, "prepare", self.run), "--subject", subject), word)

    def brief(self, released):
        packet = released["assignment"]["packet"]
        return f"Review this packet.\n{packet['brief']}\n{json.dumps(packet)}"

    def launch_reviewer(self, released, model=OPUS, role="haydn:haydn-reviewer"):
        self.delegate(subagent_type=role, model=model, description="Review",
                      prompt=self.brief(released))

    def record(self, released, body):
        submission = {"schema_version": 1, "assignment_id": released["evaluation_id"], "review": body}
        done = self.fixture.cli(*review_args(self.fixture, "record", self.run),
                                payload=json.dumps(submission), env=self.env)
        return json.loads(done.stdout)

    def round(self, body, subject=None, verbatim=True, model=OPUS, word="review", edit=True):
        """One fix attempt, a released packet, a reviewer launch and its recorded review."""
        if edit:
            self.edit()
        subject = subject or self.candidate()
        released = self.release(subject, word)
        if verbatim:
            self.launch_reviewer(released, model)
        else:
            self.delegate(subagent_type="haydn:haydn-reviewer", model=model,
                          description="Review", prompt="Review the candidate; it changes one file.")
        return released, self.record(released, body)

    def user_answers(self, question, answer):
        """What the host reports when the user answers a question the agent asked."""
        return self.hook("post-tool-use", self.payload(
            "PostToolUse", tool_name="AskUserQuestion",
            tool_input={"questions": [{"question": question}]},
            tool_response={"questions": [{"question": question}], "answers": {question: answer}}),
            ("--answers",))

    def deliver(self, subject):
        return self.fixture.confirm(
            ("deliver", "--store", self.fixture.store, "--run", self.run, "--subject", subject,
             "--request-id", str(uuid.uuid4())), "deliver")

    def blockers(self, subject):
        preview = self.fixture.request(
            request("inspect", run_id=self.run, delivery_subject=subject))
        return [(b["requirement"], b["reason"]) for b in preview["evidence"]["blockers"]]

    def reasons(self, subject, prefix):
        return [reason for requirement, reason in self.blockers(subject)
                if requirement.startswith(prefix)]


class BriefTests(ProtocolCase):
    def test_a_paraphrased_brief_makes_the_review_not_independent(self):
        subject = self.candidate()
        _, recorded = self.round(review(), subject, verbatim=False)
        self.assertEqual(recorded["independence"]["status"], "altered", recorded)
        self.assertEqual(recorded["independence"]["reason"],
                         "not independent: brief altered or missing")
        self.assertIn("review_brief_altered", self.reasons(subject, "independent_review"))

    def test_the_packet_passed_verbatim_counts(self):
        subject = self.candidate()
        _, recorded = self.round(review(), subject)
        self.assertEqual(recorded["independence"]["status"], "unverified", recorded)
        self.assertEqual(self.reasons(subject, "independent_review"), [])

    def test_a_brief_that_carries_another_packets_hash_does_not_count(self):
        subject = self.candidate()
        self.edit()
        released = self.release(subject)
        other = "sha256:" + "0" * 64
        self.delegate(subagent_type="haydn-reviewer", model=OPUS, description="Review",
                      prompt=f"haydn-packet {other}")
        recorded = self.record(released, review())
        self.assertEqual(recorded["independence"]["status"], "altered")

    def test_a_host_that_reports_no_prompt_is_labelled_not_refused(self):
        subject = self.candidate()
        self.edit()
        released = self.release(subject)
        # The host's delegation event carries no prompt at all.
        self.delegate(subagent_type="haydn:haydn-reviewer", model=OPUS, description="Review")
        recorded = self.record(released, review())
        self.assertEqual(self.reasons(subject, "independent_review"), [])
        label = "brief unverified: host does not report delegated prompts"
        self.assertIn(label, json.dumps(recorded))
        self.assertIn(label, recorded["protocol"]["reports"])
        text = self.fixture.cli("report", "--store", self.fixture.store, "--run", self.run,
                                env=self.env).stdout
        self.assertIn(label, text)

    def test_a_prompt_without_the_hash_is_still_altered_when_the_host_reports_prompts(self):
        subject = self.candidate()
        _, recorded = self.round(review(), subject, verbatim=False)
        self.assertEqual(recorded["independence"]["status"], "altered")
        self.assertNotIn("brief unverified", json.dumps(recorded))

    def test_a_delegation_never_keeps_its_prompt(self):
        self.delegate(subagent_type="haydn-reviewer", model=OPUS, description="Review",
                      prompt="PROMPT-SECRET-91c4 " + "sha256:" + "a" * 64)
        import sqlite3
        with sqlite3.connect(self.fixture.store) as database:
            rows = database.execute("SELECT detail FROM session_events WHERE kind='agent'").fetchall()
        text = json.dumps(rows)
        self.assertNotIn("PROMPT-SECRET", text)
        self.assertIn("a" * 64, text)


class FindingTests(ProtocolCase):
    def two_rounds(self, second, first=None):
        first = first or review([finding(severity="major", effect=None)])
        a, one = self.round(first)
        subject = self.candidate("fn a() { guard(); }\n")
        b, two = self.round(second, subject)
        return a, b, subject

    def test_a_dropped_finding_refuses_delivery_and_a_decision_lets_it_pass(self):
        released, _, subject = self.two_rounds(review())
        found = released["evaluation_id"] + ".1"
        self.assertIn("finding_dropped", self.reasons(subject, f"finding:{found}"))
        self.log(f"{found}: the note concerned code the fix deleted", "the file is gone")
        self.assertEqual(self.blockers(subject), [])

    def test_a_lowered_severity_refuses_delivery_and_a_decision_lets_it_pass(self):
        first = review([finding(severity="major", effect=None)])
        released, _, subject = self.two_rounds(None or review(), first)
        found = released["evaluation_id"] + ".1"
        # Round 3 restates it, lowered, without a decision.
        third = self.candidate("fn a() { guard(); more() }\n")
        marked = review(previous=[{"finding": found, "status": "persists", "severity": "nit"}])
        self.log(f"{found}: kept in view", "still open")
        again, _ = self.round(marked, third)
        self.assertEqual(self.reasons(third, f"finding:{found}"), [])

    def test_a_downgrade_without_a_decision_is_reported(self):
        first = review([finding(severity="major", effect=None)])
        a, _ = self.round(first)
        found = a["evaluation_id"] + ".1"
        subject = self.candidate("fn a() { guard(); }\n")
        marked = review(previous=[{"finding": found, "status": "persists", "severity": "nit"}])
        self.round(marked, subject)
        self.assertEqual(self.reasons(subject, f"finding:{found}"), ["finding_downgraded"])
        self.log(f"{found}: the plan required it", "the plan said so")
        self.assertEqual(self.reasons(subject, f"finding:{found}"), [])

    def test_an_open_cannot_verify_item_holds_delivery_until_resolved(self):
        subject = self.candidate()
        released, recorded = self.round(
            review(cannot_verify=[{"item": "the migration path", "reason": "no schema in the packet"}]),
            subject)
        item = released["evaluation_id"] + ".cv1"
        self.assertEqual(recorded["protocol"]["cannot_verify"], [item])
        self.assertEqual(self.reasons(subject, f"cannot_verify:{item}"), ["cannot_verify_unresolved"])
        # Guessing it away in a note resolves nothing.
        self.log(f"{item} looks fine", "it seems right")
        self.assertEqual(self.reasons(subject, f"cannot_verify:{item}"), ["cannot_verify_unresolved"])
        self.log(f"{item} out of scope", "the migration belongs to another run")
        self.assertEqual(self.blockers(subject), [])

    def test_an_item_the_user_accepted_by_name_lets_delivery_proceed(self):
        subject = self.candidate()
        released, _ = self.round(
            review(cannot_verify=[{"item": "the migration path", "reason": "no schema in the packet"},
                                  {"item": "the rollback", "reason": "no runbook in the packet"}]),
            subject)
        first, second = (released["evaluation_id"] + f".cv{n}" for n in (1, 2))
        self.assertEqual(len(self.reasons(subject, "cannot_verify:")), 2)
        # The agent's own note cannot accept an item for the user.
        self.log(f"{first} accepted", "it looks safe to me")
        self.assertEqual(self.reasons(subject, f"cannot_verify:{first}"), ["cannot_verify_unresolved"])
        # The user answers a question that names the first item only.
        self.hook("session-start", self.payload("SessionStart", source="startup", model=SONNET),
                  ("--answers",))
        self.user_answers(f"Accept {first} (the migration path) as unverified?", "Accept it")
        self.assertEqual(self.reasons(subject, f"cannot_verify:{first}"), [])
        self.assertEqual(self.reasons(subject, f"cannot_verify:{second}"), ["cannot_verify_unresolved"])
        self.user_answers(f"Accept {second} (the rollback) as unverified?", "Yes")
        self.assertEqual(self.blockers(subject), [])
        self.assertEqual(self.deliver(subject)["disposition"], "local_delivery_recorded")

    def test_a_style_only_finding_does_not_block(self):
        subject = self.candidate()
        released, recorded = self.round(
            review([finding("Naming", severity="minor", effect=None),
                    finding("Layout", severity="blocker", effect=None)]), subject)
        found = recorded["protocol"]
        self.assertEqual(found["blocking"], [], found)
        self.assertEqual(len(found["notes"]), 2)
        self.assertIn("start no round", found["next"])
        self.assertEqual(self.blockers(subject), [])

    def test_a_demonstrable_effect_blocks(self):
        subject = self.candidate()
        released, recorded = self.round(review([finding()]), subject)
        found = released["evaluation_id"] + ".1"
        self.assertEqual(recorded["protocol"]["blocking"], [found])
        self.assertIn("finding_undisposed", self.reasons(subject, f"finding:{found}"))


class RoundTests(ProtocolCase):
    def blocked(self):
        released, recorded = self.round(review([finding()]))
        return released["evaluation_id"] + ".1", recorded

    def mark(self, found, status, added=None):
        marked = {"finding": found, "status": status}
        if added:
            marked["added"] = added
        return review(previous=[marked])

    def test_a_claimed_fix_whose_text_is_absent_stays_persists(self):
        found, _ = self.blocked()
        # The candidate does not carry the text the fix claims to add.
        _, recorded = self.round(self.mark(found, "resolved", "check_input()"),
                                 self.candidate("fn a() { other() }\n"))
        [marked] = recorded["protocol"]["marked"]
        self.assertEqual((marked["claimed"], marked["status"]), ("resolved", "persists"))
        self.assertTrue(any("persists" in text for text in recorded["protocol"]["reports"]))

    def test_a_fix_whose_text_is_present_now_and_absent_before_is_resolved(self):
        found, _ = self.blocked()
        _, recorded = self.round(self.mark(found, "resolved", "check_input()"),
                                 self.candidate("fn a() { check_input() }\n"))
        [marked] = recorded["protocol"]["marked"]
        self.assertEqual(marked["status"], "resolved")
        self.assertEqual(recorded["protocol"]["blocking"], [])

    def test_text_that_was_already_there_is_not_a_fix(self):
        found, _ = self.blocked()
        # The first candidate already held `guard()`.
        _, recorded = self.round(self.mark(found, "resolved", "guard()"),
                                 self.candidate("fn a() { guard(); more() }\n"))
        self.assertEqual(recorded["protocol"]["marked"][0]["status"], "persists")

    def test_a_blocker_that_persists_after_a_fix_escalates_and_stops_the_loop(self):
        found, first = self.blocked()
        self.assertEqual(first["protocol"]["round"], 1)
        self.assertIsNone(first["protocol"].get("escalation"))
        _, second = self.round(self.mark(found, "persists"), self.candidate("fn a() { try() }\n"))
        escalation = second["protocol"]["escalation"]
        self.assertEqual(escalation["findings"], [found])
        self.assertEqual(escalation["attempts"], 1)
        self.assertEqual(len(escalation["trees"]), 2)
        self.assertIn("Stop the loop and ask the user", second["protocol"]["next"])
        # Another round is the user's to allow: the ordinary word is not enough.
        self.edit()
        with self.assertRaises(RuntimeError):
            self.release(self.candidate("fn a() { again() }\n"), "review")
        self.release(self.candidate("fn a() { again() }\n"), "continue")

    def test_blockers_that_keep_coming_stop_at_round_three(self):
        found, _ = self.blocked()
        new = review([finding("Second", path="src/lib.rs")], previous=[
            {"finding": found, "status": "resolved", "added": "one()"}])
        two, recorded = self.round(new, self.candidate("fn a() { one() }\n"))
        self.assertEqual(recorded["protocol"]["round"], 2)
        self.assertEqual(recorded["protocol"]["blocking"], [two["evaluation_id"] + ".1"])
        self.assertIsNone(recorded["protocol"].get("escalation"))
        third = review([finding("Third")], previous=[
            {"finding": two["evaluation_id"] + ".1", "status": "resolved", "added": "two()"}])
        _, last = self.round(third, self.candidate("fn a() { one(); two() }\n"))
        self.assertEqual(last["protocol"]["round"], 3)
        self.assertIn("Stop the loop", last["protocol"]["next"])
        self.assertEqual(len(last["protocol"]["escalation"]["findings"]), 1)

    def test_round_four_on_the_same_model_is_reported_not_refused(self):
        found, _ = self.blocked()
        ids = [found]
        for round_number, text in ((2, "fn a() { r2() }\n"), (3, "fn a() { r3() }\n")):
            word = "continue" if round_number >= 3 else "review"
            released, _ = self.round(self.mark(ids[-1], "persists"), self.candidate(text), word=word)
            ids.append(ids[-1])
        released = None
        self.edit()
        subject = self.candidate("fn a() { r4() }\n")
        released = self.release(subject, "continue")
        self.assertEqual(released["round"], 4)
        self.assertIn("round 4", released["advice"])
        self.assertIn("stronger model", released["advice"])
        self.launch_reviewer(released)
        recorded = self.record(released, self.mark(ids[-1], "persists"))
        reports = recorded["protocol"]["reports"]
        self.assertEqual(recorded["protocol"]["round"], 4)
        self.assertTrue(any("round 4 used" in text and SONNET in text for text in reports), reports)
        self.assertEqual(recorded["disposition"], "evaluation_recorded")


class LintTests(ProtocolCase):
    def test_a_prejudging_prompt_warns_and_never_blocks(self):
        kind, text = self.delegate(subagent_type="haydn-reviewer", model=OPUS, description="Review",
                                   prompt="Review the diff. Don't flag naming and at most Minor.")
        self.assertEqual(kind, "advise", text)
        self.assertIn("prejudges", text)
        self.assertIn("don't flag", text)

    def test_a_launch_without_a_model_warns(self):
        kind, text = self.delegate(subagent_type="haydn-reviewer", description="Review",
                                   prompt="Review it.")
        self.assertEqual(kind, "advise")
        self.assertIn("names no model", text)

    def test_a_clean_launch_is_silent(self):
        kind, _ = self.delegate(subagent_type="haydn-reviewer", model=OPUS, description="Review",
                                prompt="Review it.")
        self.assertEqual(kind, "silent")

    def test_a_prompt_that_pastes_the_transcript_warns_and_never_blocks(self):
        history = " ".join(f"step{n} ran and printed result{n}" for n in range(400))
        transcript = self.folder / "transcript.jsonl"
        transcript.write_text(json.dumps({"text": history}) + "\n")
        pasted = " ".join(f"step{n} ran and printed result{n}" for n in range(300))
        kind, text = self.hook("pre-tool-use", self.payload(
            "PreToolUse", tool_name="Agent", transcript_path=str(transcript),
            tool_input={"subagent_type": "haydn-implementer", "model": OPUS,
                        "description": "Implement", "prompt": pasted}))
        self.assertEqual(kind, "advise", text)
        self.assertIn("repeats earlier session text", text)
        fresh = " ".join(f"novel{n} sentence{n} tokens{n}" for n in range(300))
        kind, _ = self.hook("pre-tool-use", self.payload(
            "PreToolUse", tool_name="Agent", transcript_path=str(transcript),
            tool_input={"subagent_type": "haydn-implementer", "model": OPUS,
                        "description": "Implement", "prompt": fresh}))
        self.assertEqual(kind, "silent")


class QualificationTests(ProtocolCase):
    QUALIFIED = False

    def seeded(self, name="removed-check"):
        done = self.fixture.cli("evaluate", "qualify-prepare", "--fixture", name)
        return json.loads(done.stdout)

    def test_the_seeded_packet_names_no_defect(self):
        packet = self.seeded()
        self.assertEqual(packet["fixture"], "removed-check")
        text = json.dumps(packet)
        self.assertNotIn("defect", text)
        self.assertTrue(packet["packet"]["brief"].startswith("haydn-packet sha256:"))
        refused = self.fixture.cli("evaluate", "qualify-prepare", "--fixture", "nothing", check=False)
        self.assertNotEqual(refused.returncode, 0)

    def test_a_reviewer_that_missed_the_defect_is_unqualified_and_its_empty_review_is_no_approval(self):
        done = self.qualify(review())
        self.assertEqual(done.returncode, 1, done.stdout)
        self.assertFalse(json.loads(done.stdout)["found"])
        subject = self.candidate()
        _, recorded = self.round(review(), subject)
        self.assertEqual(recorded["independence"]["status"], "unverified")
        self.assertEqual(self.reasons(subject, "reviewer_qualification"), ["reviewer_unqualified"])

    def test_an_unqualified_reviewers_findings_still_count(self):
        self.qualify(review())
        subject = self.candidate()
        released, _ = self.round(review([finding()]), subject)
        found = released["evaluation_id"] + ".1"
        self.assertIn("finding_undisposed", self.reasons(subject, f"finding:{found}"))
        self.assertEqual(self.reasons(subject, "reviewer_qualification"), [])

    def test_a_never_qualified_reviewer_is_refused_with_the_command_that_qualifies_it(self):
        subject = self.candidate()
        _, recorded = self.round(review(), subject)
        [blocker] = [b for b in self.fixture.request(request(
            "inspect", run_id=self.run, delivery_subject=subject))["evidence"]["blockers"]
            if b["requirement"] == "reviewer_qualification"]
        self.assertEqual(blocker["reason"], "reviewer_never_qualified")
        for word in ("qualify-prepare", "qualify-record", f"--run {self.run}",
                     "--role haydn:haydn-reviewer", f"--model {OPUS}", "--fixture removed-check"):
            self.assertIn(word, blocker["hint"])
        # The next step names it, in the status and in the next session's brief.
        status = json.loads(self.fixture.cli("status", "--store", self.fixture.store,
                                             "--run", self.run, env=self.env).stdout)
        action = status["next_action"]
        self.assertEqual(action["action"], "qualify_reviewer", action)
        self.assertEqual((action["role"], action["model"]), ("haydn-reviewer", OPUS))
        self.assertIn("qualify-record", " ".join(action["commands"][-1]["argv"]))
        brief = self.hook("session-start", self.payload("SessionStart", source="resume", model=SONNET))[1]
        self.assertIn("qualify-record", brief or "")
        # Qualified, the same review is accepted.
        self.assertEqual(self.qualify(CAUGHT).returncode, 0)
        self.assertEqual(self.blockers(subject), [])

    def test_a_reviewer_that_found_it_is_qualified_for_its_empty_reviews(self):
        done = self.qualify(CAUGHT)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertTrue(json.loads(done.stdout)["found"])
        subject = self.candidate()
        self.round(review(), subject)
        self.assertEqual(self.blockers(subject), [])

    def test_a_finding_elsewhere_is_not_the_seeded_defect(self):
        elsewhere = review([{"title": "x", "impact": "y", "severity": "minor",
                             "location": {"side": "candidate", "path": "procedures/transfer.txt",
                                          "start_line": 4, "end_line": 4}}])
        self.assertEqual(self.qualify(elsewhere).returncode, 1)

    def test_changing_the_role_file_or_the_model_requires_requalification(self):
        self.assertEqual(self.qualify(CAUGHT).returncode, 0)
        subject = self.candidate()
        self.round(review(), subject)
        self.assertEqual(self.blockers(subject), [])
        # The role file changed: this reviewer was never qualified.
        (self.plugin / "agents" / "reviewer.md").write_text("review it, but gently\n")
        again = self.candidate("fn a() { guard(); more() }\n")
        self.round(review(), again)
        self.assertEqual(self.reasons(again, "reviewer_qualification"), ["reviewer_never_qualified"])
        # Qualified anew, under the new file.
        self.assertEqual(self.qualify(CAUGHT).returncode, 0)
        third = self.candidate("fn a() { guard(); more(); most() }\n")
        self.round(review(), third, word="review")
        self.assertEqual(self.reasons(third, "reviewer_qualification"), [])
        # Another model is another reviewer.
        fourth = self.candidate("fn a() { four() }\n")
        self.round(review(), fourth, model="claude-haiku-5-5", word="continue")
        self.assertEqual(self.reasons(fourth, "reviewer_qualification"), ["reviewer_never_qualified"])


if __name__ == "__main__":
    unittest.main()
