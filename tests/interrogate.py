"""Interrogation (ADR 0076): adversaries try to break a candidate from the
initial context alone, Haydn reruns each claimed break, a judge decides
whether a reproduced break breaks what the run promised, and each one that
does becomes a criterion that stays red until its repro passes.

Reruns go through the same runner `check` uses. These cases approve each
rerun once as a host process, as `process_runner.py` does, so they need no
container engine and none of them is skipped.
"""

import json
import os
import tempfile
import unittest
import uuid
from pathlib import Path

from conformance import Fixture, request, schema_errors

TARGET = "refs/haydn-test/target"
POLICY = (
    "schema_version = 1\n"
    f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = []\nindependent_review = false\n'
)
PROMISE = "The total printed by src/total.sh is the sum of every item in src/items.txt."
REQUEST = "Make the export script print the sum of every item. Nothing else changes."
TRAIL = "TRAIL-MARKER-7f3a"
BASE = {
    ".haydn.toml": POLICY,
    "CONTRIBUTING.md": "Keep exported totals exact.\n",
    "src/items.txt": "1\n2\n3\n4\n",
    "src/total.sh": "awk '{ s += $1 } END { print s }' src/items.txt\n",
}
# The candidate under attack: the sum stops one item short.
BUGGY = "awk 'NR < 4 { s += $1 } END { print s }' src/items.txt\n"
FIXED = BASE["src/total.sh"]
ADDS_THE_TEST = "".join((
    "diff --git a/tests/total.sh b/tests/total.sh\nnew file mode 100644\n",
    "--- /dev/null\n+++ b/tests/total.sh\n@@ -0,0 +1 @@\n",
    '+test "$(sh src/total.sh)" = 10\n',
))
ALLOWED_KEYS = {
    "schema_version", "kind", "interrogation_id", "brief", "work_kind", "request", "run_criteria",
    "baseline", "candidate", "policy_tree", "scope", "criteria", "changes", "sources",
    "reproduced", "return_schema",
}


def claim(title, command, *, patch=None, observed="it printed 6", required="it prints 10", fails_with=None):
    found = {"title": title, "command": command, "observed": observed, "required": required}
    if patch:
        found["patch"] = patch
    if fails_with:
        found["fails_with"] = fails_with
    return found


BREAK = claim("The total drops the last item", ["sh", "tests/total.sh"], patch=ADDS_THE_TEST)


class InterrogationCase(unittest.TestCase):
    KIND = None
    POLICY = POLICY

    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-interrogate-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.env = {
            **os.environ,
            "XDG_CONFIG_HOME": str(self.folder / "config"),
            "XDG_STATE_HOME": str(self.folder / "state-home"),
        }
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({**BASE, ".haydn.toml": self.POLICY})
        commit = git("commit-tree", git("write-tree"), "-m", "baseline")
        git("update-ref", "HEAD", commit)
        git("update-ref", TARGET, commit)
        git("switch", "-q", "-c", "task/interrogate")
        self.write("src/total.sh", BUGGY)
        kind = ["--kind", self.KIND] if self.KIND else []
        self.run_id = self.json("start", "--store", self.fixture.store, *kind)["run_id"]

    # -- plumbing --

    def cli(self, *argv, payload=None, check=True):
        done = self.fixture.cli(*argv, payload=payload, check=False, env=self.env)
        if check and done.returncode:
            self.fail(f"{argv[:3]} exited {done.returncode}: {done.stderr}\n{done.stdout[:2000]}")
        return done

    def json(self, *argv, payload=None):
        return json.loads(self.cli(*argv, payload=payload).stdout)

    def write(self, name, text):
        path = self.fixture.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def interrogate(self, action, *extra, payload=None, check=True):
        done = self.cli("interrogate", action, "--store", self.fixture.store, *extra,
                        payload=None if payload is None else json.dumps(payload), check=check)
        if not check:
            return done
        output = json.loads(done.stdout)
        schema = json.loads(self.fixture.cli("schema", f"interrogate-{action}-output").stdout)
        self.assertEqual(schema_errors(output, schema), [], action)
        return output

    def settle(self, action, *extra, payload=None):
        """Run a command that reruns breaks, approving each rerun as a host process."""
        for _ in range(12):
            output = self.interrogate(action, *extra, payload=payload)
            if not output.get("waiting"):
                return output
            attempts = self.fixture.request(request("inspect", run_id=self.run_id))["attempts"]
            self.fixture.approve(self.run_id, attempts[-1]["id"], ("--runtime", "process"))
            # The adversary's return is recorded once; the reruns that follow need none.
            action, payload = ("verify", None) if action == "verify" else ("reproduce", None)
        self.fail("a rerun never settled")

    def prepare(self, **options):
        argv = []
        for flag, value in options.items():
            argv += [f"--{flag.replace('_', '-')}", str(value)]
        return self.interrogate("prepare", *argv)

    def submit(self, interrogation, slot, findings):
        return self.settle("record", payload={
            "schema_version": 1, "interrogation_id": interrogation, "slot": slot, "findings": findings,
        })

    def judgment(self, interrogation, verdicts):
        return {"schema_version": 1, "interrogation_id": interrogation, "verdicts": verdicts}

    def states(self):
        status = self.json("status", "--store", self.fixture.store)
        return {item["id"]: item["state"] for item in status.get("criteria", [])}

    def blockers(self, subject):
        evidence = self.fixture.request(request("inspect", run_id=self.run_id, delivery_subject=subject))
        return {block["requirement"]: block["reason"] for block in evidence["evidence"]["blockers"]}

    def report(self):
        return self.cli("report", "--store", self.fixture.store).stdout

    def interrogate_and_judge(self, adversaries):
        """Two adversaries, each returning the findings given; then the judge's packet."""
        first = self.prepare()
        for slot, findings in enumerate(adversaries, start=1):
            self.submit(first["interrogation_id"], slot, findings)
        return first

    def delegate(self, agent, session="session-author"):
        """The host's hook reports that the session launched `agent`, as it does for a Task call."""
        self.calls = getattr(self, "calls", 0) + 1
        self.cli("hook", "pre-tool-use", "--store", self.fixture.store, payload=json.dumps({
            "session_id": session, "cwd": str(self.fixture.repo.resolve()),
            "hook_event_name": "PreToolUse", "tool_name": "Agent",
            "tool_use_id": f"call-{self.calls}",
            "tool_input": {"subagent_type": agent, "description": "an interrogation"},
        }))

    def finding_ids(self, interrogation):
        status = self.interrogate("status", "--interrogation", interrogation)
        return [found["finding_id"] for found in status["findings"]]


class PacketTests(InterrogationCase):
    def test_the_packet_carries_the_initial_context_and_never_the_trail(self):
        # What the implementer knows besides the request: decisions, traps and
        # corrections noted along the way, and the review someone else wrote.
        for kind in ("decision", "trap", "correction"):
            self.cli("notes", "add", "--id", f"n-{kind}", "--kind", kind, "--path", "src",
                     f"{TRAIL} the {kind} I took while implementing")
        self.cli("criterion", "add", "--store", self.fixture.store, "--id", "C1",
                 "--attest", "the requester", PROMISE)
        request_file = self.folder / "request.txt"
        request_file.write_text(REQUEST, encoding="utf-8")
        released = self.prepare(request=request_file)
        packet = released["packet"]

        self.assertEqual(packet["kind"], "adversary")
        self.assertEqual(packet["request"], REQUEST)
        self.assertEqual([c["statement"] for c in packet["run_criteria"]], [PROMISE])
        self.assertIn("Break this change. Prove each finding with a command that reproduces it",
                      packet["brief"])
        self.assertTrue(packet["brief"].endswith("No findings is a valid result."))
        self.assertTrue(any("BUGGY" not in s["text"] and "NR < 4" in s["text"]
                            for s in packet["sources"] if s["text"]), "the candidate's source")
        self.assertTrue(set(packet) <= ALLOWED_KEYS, set(packet) - ALLOWED_KEYS)
        self.assertNotIn(TRAIL, json.dumps(released), "a noted decision reached the adversary")
        self.assertEqual(packet.get("reproduced", []), [])

    def test_journal_entries_never_reach_a_packet(self):
        # The journal holds what the implementer chose, found and noted. Each
        # kind carries the marker in every field it takes.
        self.cli("log", f"{TRAIL} a note", "--kind", "note", "--store", self.fixture.store)
        self.cli("log", f"{TRAIL} a finding", "--kind", "finding",
                 "--source", "https://example.test/finding", "--store", self.fixture.store)
        self.cli("log", f"{TRAIL} a decision", "--kind", "decision", "--because", f"{TRAIL} why",
                 "--instead", f"{TRAIL} the other way", "--store", self.fixture.store)
        # A hypothesis, the decision that keeps it and a ruling quoted from the
        # user's last turn are journal entries too (ADR 0079).
        self.cli("log", f"{TRAIL} a hypothesis", "--kind", "hypothesis", "--store", self.fixture.store)
        self.cli("log", f"{TRAIL} a kept decision", "--kind", "decision", "--because", f"{TRAIL} receipts",
                 "--hypothesis", "H1", "--store", self.fixture.store)
        self.cli("hook", "user-prompt-submit", "--store", self.fixture.store, payload=json.dumps({
            "session_id": "session-user", "cwd": str(self.fixture.repo.resolve()),
            "hook_event_name": "UserPromptSubmit", "prompt": f"{TRAIL} the user's own ruling"}))
        self.cli("log", "--kind", "ruling", "--quote-last-user-turn", "--store", self.fixture.store)
        report = self.report()
        for entry in ("a hypothesis", "a kept decision", "the user's own ruling"):
            self.assertIn(entry, report, "the entries are on the record")
        released = self.prepare()
        self.assertNotIn(TRAIL, json.dumps(released), "a journal entry reached the adversary")
        # The judge's packet is built the same way, with the receipts added.
        first = released["interrogation_id"]
        self.submit(first, 1, [BREAK])
        done = self.submit(first, 2, [])
        self.assertEqual(done["stage"], "awaiting_verdicts", done)
        judge = self.interrogate("judge", "--interrogation", first)
        self.assertEqual(judge["packet"]["kind"], "judge")
        self.assertNotIn(TRAIL, json.dumps(judge), "a journal entry reached the judge")
        self.assertTrue(set(judge["packet"]) <= ALLOWED_KEYS, set(judge["packet"]) - ALLOWED_KEYS)

    def test_a_run_without_a_kind_names_none(self):
        self.assertNotIn("work_kind", self.prepare()["packet"])

    def test_the_packet_is_assembled_from_the_run_not_from_the_caller(self):
        released = self.prepare()
        packet = released["packet"]
        # Without a request file the run records no request, and none is invented.
        self.assertNotIn("request", packet)
        # A caller cannot add material: the command takes a request and nothing else.
        refused = self.cli("interrogate", "prepare", "--store", self.fixture.store,
                           "--notes", "x", check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertEqual(released["stage"], "awaiting_adversaries")
        self.assertEqual([slot["slot"] for slot in released["adversaries"]], [1, 2])

    def test_a_request_is_recovered_by_its_id(self):
        first = self.interrogate("prepare", "--request-id", "same-request")
        again = self.interrogate("prepare", "--request-id", "same-request")
        self.assertEqual(first["interrogation_id"], again["interrogation_id"])

    def test_one_to_four_adversaries(self):
        self.assertEqual(len(self.prepare(adversaries=4)["adversaries"]), 4)
        refused = self.cli("interrogate", "prepare", "--store", self.fixture.store,
                           "--adversaries", "5", check=False)
        self.assertNotEqual(refused.returncode, 0)


class WorkKindTests(InterrogationCase):
    KIND = "feature"

    def test_the_packet_names_the_kind_the_run_declared(self):
        released = self.prepare()
        self.assertEqual(released["packet"]["work_kind"], "feature")
        self.assertTrue(set(released["packet"]) <= ALLOWED_KEYS)
        first = released["interrogation_id"]
        self.submit(first, 1, [BREAK])
        self.submit(first, 2, [])
        self.assertEqual(self.interrogate("judge", "--interrogation", first)["packet"]["work_kind"],
                         "feature")


class ReproductionTests(InterrogationCase):
    def test_a_finding_that_does_not_reproduce_is_dropped_whatever_the_adversary_claims(self):
        first = self.prepare()
        lie = claim("The total is wrong", ["sh", "-c", "test \"$(sh src/total.sh)\" = 6"],
                    observed="exit 1: expected 10 but got 6", required="exit 0")
        self.submit(first["interrogation_id"], 1, [lie])
        done = self.submit(first["interrogation_id"], 2, [])
        (dropped,) = done["findings"]
        self.assertEqual(dropped["reproduction"]["state"], "not_reproduced")
        self.assertIn("did not reproduce", dropped["reproduction"]["reason"])
        self.assertEqual(done["stage"], "judged", "nothing reproduced, so nothing waits for a verdict")
        self.assertEqual(self.states(), {}, "a dropped finding makes no criterion")
        self.assertIn("did not reproduce", self.report())
        self.assertIn("The total is wrong", self.report())
        # The rerun is a probe: it never became the run's candidate.
        self.assertTrue(all(a["probe"] for a in self.fixture.request(
            request("inspect", run_id=self.run_id))["attempts"]))

    def test_the_declared_failing_output_shows_a_break_under_exit_zero(self):
        first = self.prepare()
        printing = claim("The script reports a short total",
                         ["sh", "-c", "echo \"total=$(sh src/total.sh)\"; true"],
                         fails_with="total=6")
        silent = claim("The script reports a long total",
                       ["sh", "-c", "echo \"total=$(sh src/total.sh)\"; true"],
                       fails_with="total=99")
        self.submit(first["interrogation_id"], 1, [printing, silent])
        done = self.submit(first["interrogation_id"], 2, [])
        states = [found["reproduction"]["state"] for found in done["findings"]]
        self.assertEqual(states, ["reproduced", "not_reproduced"])

    def test_a_repro_patch_that_does_not_apply_drops_the_finding_with_the_reason(self):
        first = self.prepare()
        wrong = ADDS_THE_TEST.replace("new file mode 100644\n--- /dev/null",
                                      "--- a/tests/missing.sh").replace("@@ -0,0 +1 @@", "@@ -1 +1 @@")
        self.submit(first["interrogation_id"], 1, [claim("Cannot apply", ["sh", "tests/total.sh"], patch=wrong)])
        done = self.submit(first["interrogation_id"], 2, [])
        (dropped,) = done["findings"]
        self.assertEqual(dropped["reproduction"]["state"], "not_reproduced")
        self.assertIn("patch", dropped["reproduction"]["reason"])

    def test_a_return_is_checked_before_anything_runs(self):
        first = self.prepare()
        deleting = ADDS_THE_TEST.replace("new file mode", "deleted file mode")
        for bad, message in (
            (claim("No command", []), "command"),
            (claim("Deletes", ["sh", "x"], patch=deleting), "delete"),
            (claim("", ["sh", "x"]), "title"),
        ):
            done = self.cli("interrogate", "record", "--store", self.fixture.store, check=False,
                            payload=json.dumps({"schema_version": 1, "slot": 1,
                                                "interrogation_id": first["interrogation_id"],
                                                "findings": [bad]}))
            self.assertNotEqual(done.returncode, 0)
            self.assertIn(message, done.stderr)
        self.submit(first["interrogation_id"], 1, [])
        again = self.cli("interrogate", "record", "--store", self.fixture.store, check=False,
                         payload=json.dumps({"schema_version": 1, "slot": 1, "findings": [],
                                             "interrogation_id": first["interrogation_id"]}))
        self.assertNotEqual(again.returncode, 0)
        self.assertIn("already recorded", again.stderr)


class JudgmentTests(InterrogationCase):
    def broken(self, adversaries=(None, None)):
        """An interrogation in which the given findings reproduced and wait for the judge."""
        first = self.prepare()
        for slot, findings in enumerate(adversaries, start=1):
            done = self.submit(first["interrogation_id"], slot, findings or [])
        self.assertEqual(done["stage"], "awaiting_verdicts", done)
        return first["interrogation_id"], first["subject"]

    def verdict(self, interrogation, verdicts, check=True):
        done = self.cli("interrogate", "verdict", "--store", self.fixture.store, check=check,
                        payload=json.dumps(self.judgment(interrogation, verdicts)))
        if not check:
            return done
        output = json.loads(done.stdout)
        schema = json.loads(self.fixture.cli("schema", "interrogate-verdict-output").stdout)
        self.assertEqual(schema_errors(output, schema), [], "verdict")
        return output

    def test_the_judge_reads_the_same_context_and_the_receipt_not_the_claim(self):
        self.cli("criterion", "add", "--store", self.fixture.store, "--id", "C1",
                 "--attest", "the requester", PROMISE)
        interrogation, _ = self.broken(([claim(**{"title": "x", "command": ["sh", "tests/total.sh"],
                                                  "patch": ADDS_THE_TEST,
                                                  "observed": "CLAIMED-OUTPUT-MARKER"})], []))
        released = self.interrogate("judge", "--interrogation", interrogation)
        packet = released["packet"]
        self.assertEqual(packet["kind"], "judge")
        self.assertTrue(set(packet) <= ALLOWED_KEYS, set(packet) - ALLOWED_KEYS)
        self.assertEqual([c["statement"] for c in packet["run_criteria"]], [PROMISE])
        (shown,) = packet["reproduced"]
        self.assertEqual(shown["receipt"]["exit_code"], 1)
        self.assertEqual(shown["receipt"]["outcome"], "command_failed")
        self.assertNotIn("CLAIMED-OUTPUT-MARKER", json.dumps(packet), "the adversary's own output")

    def test_a_break_that_breaks_the_intent_is_a_red_criterion_that_blocks_delivery(self):
        self.cli("criterion", "add", "--store", self.fixture.store, "--id", "C1",
                 "--attest", "the requester", PROMISE)
        interrogation, subject = self.broken(([BREAK], []))
        (finding,) = self.finding_ids(interrogation)
        # A promise that is not in the packet is not a promise.
        invented = self.verdict(interrogation, [{
            "finding": finding, "outcome": "breaks_intent", "rationale": "x",
            "promise": "Totals are always right"}], check=False)
        self.assertNotEqual(invented.returncode, 0)
        self.assertIn("word-for-word", invented.stderr)

        # Reproduced and undecided, it already holds delivery as a finding.
        self.assertEqual(self.blockers(subject).get(f"finding:{finding}"), "finding_undisposed")

        done = self.verdict(interrogation, [{
            "finding": finding, "outcome": "breaks_intent", "rationale": "the sum omits item 4",
            "promise": "the sum of every item in src/items.txt"}])
        (judged,) = done["findings"]
        criterion = judged["verdict"]["criterion"]
        self.assertTrue(criterion.startswith("repro-"))
        self.assertEqual(self.states()[criterion], "criterion_unverified")
        blockers = self.blockers(subject)
        self.assertEqual(blockers[f"criterion:{criterion}"], "criterion_unverified")
        self.assertNotIn(f"finding:{finding}", blockers, "the criterion holds it, not the finding")

        # The repro still fails on the unchanged candidate.
        again = self.settle("verify")
        self.assertEqual([r["observation"] for r in again["reruns"]], ["fails"])
        self.assertEqual(self.states()[criterion], "criterion_repro_failing")
        self.assertEqual(self.blockers(subject)[f"criterion:{criterion}"], "criterion_repro_failing")
        self.assertFalse(again["clearance"]["cleared"])

        # Fixed at its cause, with none of the adversary's files in the working copy.
        self.write("src/total.sh", FIXED)
        fixed = self.settle("verify")
        self.assertEqual([r["observation"] for r in fixed["reruns"]], ["passes"])
        self.assertTrue(fixed["clearance"]["cleared"], fixed["clearance"])
        self.assertFalse((self.fixture.repo / "tests/total.sh").exists(), "the checkout stays as it was")
        self.assertEqual(self.states()[criterion], "met")
        self.assertNotIn(f"criterion:{criterion}", self.blockers(fixed["clearance"]["tree"]))
        self.assertIn(f"breaks \"the sum of every item in src/items.txt\" (criterion {criterion})",
                      self.report())

    def test_the_operator_waives_a_break_with_dispose_finding(self):
        interrogation, subject = self.broken(([BREAK], []))
        (finding,) = self.finding_ids(interrogation)
        done = self.verdict(interrogation, [{
            "finding": finding, "outcome": "breaks_intent", "rationale": "the sum omits item 4",
            "promise": "Make the export script print the sum of every item."}], check=False)
        # No request was given, so that quote is not in the packet.
        self.assertNotEqual(done.returncode, 0)
        self.cli("criterion", "add", "--store", self.fixture.store, "--id", "C1", "--attest", "x", PROMISE)
        done = self.verdict(interrogation, [{
            "finding": finding, "outcome": "breaks_intent", "rationale": "the sum omits item 4",
            "promise": PROMISE}])
        criterion = done["findings"][0]["verdict"]["criterion"]
        self.assertIn(f"criterion:{criterion}", self.blockers(subject))
        revision = self.json("status", "--store", self.fixture.store)["revision"]
        # The agent cannot waive it: `dispose-finding` takes the operator's terminal.
        agent = self.cli("dispose-finding", "--store", self.fixture.store, "--run", self.run_id,
                         "--finding", finding, "--criterion", ".haydn.toml", "--revision", revision,
                         "--request-id", str(uuid.uuid4()), "defer", "--reason", "later",
                         "--scope", "export", "--revisit", "next sprint", check=False)
        self.assertNotEqual(agent.returncode, 0)
        waived = self.fixture.confirm((
            "dispose-finding", "--store", self.fixture.store, "--run", self.run_id,
            "--finding", finding, "--criterion", ".haydn.toml", "--revision", revision,
            "--request-id", str(uuid.uuid4()), "defer", "--reason", "accepted for the demo",
            "--scope", "total.sh", "--revisit", "next sprint"), "defer", env=self.env)
        self.assertEqual(waived["disposition"], "finding_disposed", waived)
        self.assertNotIn(f"criterion:{criterion}", self.blockers(subject))
        # A proven break is corrected by its criterion, not by a disposition.
        corrected = self.fixture.request(request(
            "submit", run_id=self.run_id,
            expected_revision=self.json("status", "--store", self.fixture.store)["revision"],
            input={"kind": "dispose_finding", "finding_id": finding, "criterion": ".haydn.toml",
                   "disposition": {"kind": "corrected", "subject": subject,
                                   "verified_by": {"kind": "attempt", "attempt_id": "x"}}}))
        self.assertEqual(corrected["disposition"], "rejected", corrected)

    def test_a_real_failure_that_breaks_no_promise_is_a_note_and_not_a_blocker(self):
        self.cli("criterion", "add", "--store", self.fixture.store, "--id", "C1",
                 "--attest", "the requester", PROMISE)
        interrogation, subject = self.broken(([BREAK], []))
        (finding,) = self.finding_ids(interrogation)
        done = self.verdict(interrogation, [{
            "finding": finding, "outcome": "note",
            "rationale": "the script is not promised to handle a missing items file"}])
        self.assertEqual(done["findings"][0]["verdict"]["outcome"], "note")
        self.assertEqual(done["stage"], "judged")
        self.assertEqual(set(self.states()), {"C1"}, "a note makes no criterion")
        blockers = self.blockers(subject)
        self.assertFalse([name for name in blockers if "repro" in name or finding in name], blockers)
        report = self.report()
        self.assertIn("a note, no promise broken", report)
        self.assertIn("missing items file", report)

    def test_findings_that_share_a_root_cause_merge_into_one(self):
        self.cli("criterion", "add", "--store", self.fixture.store, "--id", "C1",
                 "--attest", "the requester", PROMISE)
        other = claim("Item four is ignored", ["sh", "-c", "test \"$(sh src/total.sh)\" -ge 10"])
        interrogation, subject = self.broken(([BREAK], [other]))
        first, second = self.finding_ids(interrogation)
        # Every reproduced finding is decided, once; a duplicate names a carrier.
        for verdicts in (
            [{"finding": first, "outcome": "note", "rationale": "x"}],
            [{"finding": first, "outcome": "duplicate", "of": second, "rationale": "x"},
             {"finding": second, "outcome": "duplicate", "of": first, "rationale": "x"}],
            [{"finding": first, "outcome": "duplicate", "of": first, "rationale": "x"},
             {"finding": second, "outcome": "note", "rationale": "x"}],
        ):
            self.assertNotEqual(self.verdict(interrogation, verdicts, check=False).returncode, 0)
        done = self.verdict(interrogation, [
            {"finding": first, "outcome": "breaks_intent", "rationale": "the sum omits item 4",
             "promise": PROMISE},
            {"finding": second, "outcome": "duplicate", "of": first, "rationale": "the same omission"},
        ])
        verdicts = [found["verdict"]["outcome"] for found in done["findings"]]
        self.assertEqual(verdicts, ["breaks_intent", "duplicate"])
        self.assertEqual([name for name in self.states() if name.startswith("repro-")],
                         [done["findings"][0]["verdict"]["criterion"]])
        self.assertIn("merged into \"The total drops the last item\"", self.report())
        listed = self.json("findings", "--store", self.fixture.store, "--run", self.run_id)
        self.assertEqual([f["finding_id"] for f in listed["findings"]], [first],
                         "a merged finding is not a second finding")
        self.assertEqual(len(listed["interrogations"][0]["findings"]), 2)
        schema = json.loads(self.fixture.cli("schema", "findings-output").stdout)
        self.assertEqual(schema_errors(listed, schema), [])


class AttestationTests(InterrogationCase):
    def test_the_operator_attests_a_return_at_the_terminal_and_the_agent_cannot(self):
        first = self.prepare()
        returned = self.folder / "return.json"
        returned.write_text(json.dumps({
            "schema_version": 1, "interrogation_id": first["interrogation_id"], "slot": 1,
            "findings": []}), encoding="utf-8")
        argv = ("interrogate", "record", "--store", self.fixture.store, "--file", returned,
                "--reviewer-session", "adversary-1", "--reviewer-evidence", "transcript.jsonl")
        agent = self.cli(*argv, check=False)
        self.assertNotEqual(agent.returncode, 0, "an attestation needs the operator's terminal")
        done = self.fixture.confirm(argv, "attest", env=self.env)
        self.assertEqual(done["adversaries"][0]["independence"]["status"], "operator_attested")
        self.assertEqual(done["adversaries"][1], {"slot": 2, "submitted": False})

    def test_an_unattested_return_is_recorded_as_unverified(self):
        first = self.prepare()
        returned = self.folder / "return.json"
        returned.write_text(json.dumps({
            "schema_version": 1, "interrogation_id": first["interrogation_id"], "slot": 2,
            "findings": []}), encoding="utf-8")
        done = self.interrogate("record", "--file", returned)
        self.assertEqual(done["adversaries"][1]["independence"], {"status": "unverified"})


class DelegationTests(InterrogationCase):
    """Who answered, from the delegations the session's hooks recorded (ADR 0076)."""

    def record(self, interrogation, slot):
        return self.submit(interrogation, slot, [])["adversaries"][slot - 1]["independence"]

    def test_a_return_is_attributed_to_the_adversary_the_session_launched_for_it(self):
        first = self.prepare()["interrogation_id"]
        self.delegate("haydn:haydn-adversary")
        self.delegate("haydn:haydn-adversary", session="session-author")
        one = self.record(first, 1)
        self.assertEqual((one["status"], one["agent"], one["session"]),
                         ("delegated", "haydn:haydn-adversary", "session-author"))
        two = self.record(first, 2)
        self.assertEqual(two["status"], "delegated")
        self.assertNotEqual(one["event"], two["event"], "one launch answers once")

    def test_without_a_delegation_the_return_stays_unverified_and_the_attestation_still_works(self):
        first = self.prepare()["interrogation_id"]
        # A launch of another kind of agent is not an adversary.
        self.delegate("haydn:haydn-implementer")
        self.delegate("Explore")
        self.assertEqual(self.record(first, 1), {"status": "unverified"})
        returned = self.folder / "return.json"
        returned.write_text(json.dumps({"schema_version": 1, "interrogation_id": first, "slot": 2,
                                        "findings": []}), encoding="utf-8")
        argv = ("interrogate", "record", "--store", self.fixture.store, "--file", returned,
                "--reviewer-session", "adversary-2", "--reviewer-evidence", "transcript.jsonl")
        done = self.fixture.confirm(argv, "attest", env=self.env)
        self.assertEqual(done["adversaries"][1]["independence"]["status"], "operator_attested")

    def test_a_launch_before_the_packet_existed_saw_nothing_of_it(self):
        self.delegate("haydn:haydn-adversary")
        first = self.prepare()["interrogation_id"]
        self.assertEqual(self.record(first, 1), {"status": "unverified"})

    def test_a_launch_answers_one_return_across_interrogations(self):
        first = self.prepare(adversaries=1)["interrogation_id"]
        self.delegate("haydn-adversary")
        self.assertEqual(self.record(first, 1)["status"], "delegated")
        second = self.prepare(adversaries=1)["interrogation_id"]
        self.assertEqual(self.record(second, 1), {"status": "unverified"})

    def test_the_judge_is_the_reviewer_launched_after_the_returns(self):
        first = self.prepare()["interrogation_id"]
        # A reviewer launched while the adversaries still worked never saw the judge's packet.
        self.delegate("haydn:haydn-reviewer")
        self.delegate("haydn:haydn-adversary")
        self.delegate("haydn:haydn-adversary")
        self.submit(first, 1, [BREAK])
        self.submit(first, 2, [])
        (finding,) = self.finding_ids(first)
        verdict = {"finding": finding, "outcome": "note", "rationale": "x"}
        early = self.cli("interrogate", "verdict", "--store", self.fixture.store,
                         payload=json.dumps(self.judgment(first, [verdict])))
        self.assertEqual(json.loads(early.stdout)["judge"], {"status": "unverified"})

    def test_a_reviewer_launched_for_the_judge_is_recorded_as_the_judge(self):
        first = self.prepare()["interrogation_id"]
        self.submit(first, 1, [BREAK])
        self.submit(first, 2, [])
        self.delegate("haydn:haydn-reviewer", session="session-judge-parent")
        (finding,) = self.finding_ids(first)
        done = self.cli("interrogate", "verdict", "--store", self.fixture.store,
                        payload=json.dumps(self.judgment(first, [
                            {"finding": finding, "outcome": "note", "rationale": "x"}])))
        judge = json.loads(done.stdout)["judge"]
        self.assertEqual((judge["status"], judge["agent"], judge["session"]),
                         ("delegated", "haydn:haydn-reviewer", "session-judge-parent"))


class IndependentReviewTests(InterrogationCase):
    """A delivery policy that requires independent review accepts a recorded delegation."""
    POLICY = POLICY.replace("independent_review = false", "independent_review = true")

    def test_unverified_returns_do_not_clear_and_delegated_ones_do(self):
        released = self.prepare()
        tree, first = released["subject"], released["interrogation_id"]
        self.submit(first, 1, [])
        self.submit(first, 2, [])
        refused = self.interrogate("status", "--subject", tree)
        self.assertEqual(refused["clearance"]["reason"], "interrogation_independence_unverified")
        second = self.prepare()["interrogation_id"]
        self.delegate("haydn:haydn-adversary")
        self.delegate("haydn:haydn-adversary")
        self.submit(second, 1, [])
        self.submit(second, 2, [])
        # The first interrogation is still unverified, and the run holds both.
        again = self.interrogate("status", "--subject", tree)
        self.assertEqual(again["clearance"]["reason"], "interrogation_independence_unverified")

    def test_a_run_whose_every_return_was_delegated_is_cleared(self):
        released = self.prepare()
        tree, first = released["subject"], released["interrogation_id"]
        self.delegate("haydn:haydn-adversary")
        self.delegate("haydn:haydn-adversary")
        self.submit(first, 1, [])
        self.submit(first, 2, [])
        self.assertEqual(self.interrogate("status", "--subject", tree)["clearance"],
                         {"tree": tree, "cleared": True})


class ClearanceTests(InterrogationCase):
    def test_a_tree_is_cleared_only_when_it_was_interrogated_and_each_break_is_met(self):
        """The call the arena makes before it integrates a base."""
        released = self.prepare()
        tree = released["subject"]
        first = released["interrogation_id"]
        self.submit(first, 1, [])
        waiting = self.interrogate("status", "--subject", tree)
        self.assertEqual(waiting["clearance"], {"tree": tree, "cleared": False,
                                                "reason": "interrogation_incomplete"})
        self.submit(first, 2, [])
        clear = self.interrogate("status", "--subject", tree)
        self.assertEqual(clear["clearance"], {"tree": tree, "cleared": True})
        self.assertEqual(clear["stage"], "judged")

    def test_an_interrogation_of_one_tree_does_not_clear_another(self):
        released = self.prepare()
        for slot in (1, 2):
            self.submit(released["interrogation_id"], slot, [])
        other = self.fixture.tree({"src/other.txt": "unrelated\n"})
        self.assertNotEqual(other, released["subject"])
        self.assertEqual(self.interrogate("status", "--subject", other)["clearance"],
                         {"tree": other, "cleared": False, "reason": "interrogation_missing"})


if __name__ == "__main__":
    unittest.main()
