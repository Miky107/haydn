"""Babysitting a pull request (ADR 0085): Haydn computes the frontier, the
agent clears it, and the user approves every reply.

The forge is the review file `HAYDN_TEST_PROVIDER_REVIEW` names; the tests
rewrite it between calls. Nothing here reaches a remote. Reproductions run
as a host process the operator approves, as `process_runner` does.
"""

import json
import os
from pathlib import Path
import pty
import select
import subprocess
import tempfile
import unittest
import uuid

from conformance import BINARY, Fixture, opening, request

TARGET = "refs/haydn-test/target"
NO_CONTAINERS = {**os.environ, "PATH": "/usr/bin:/bin"}
CHANGE = "owner/repo#12"
POLICY = (
    "schema_version = 1\n"
    '[delivery]\ntarget_ref = "{target}"\nrequired_verifiers = []\n'
    "independent_review = false\n{extra}"
    '[[verifications]]\nid = "repro"\nstage = "verify"\n'
    'argv = ["/bin/sh", "repro.sh"]\ncriterion = "CONTRIBUTING.md"\n'
)
APP = "".join(f"line {number}\n" for number in range(1, 11))
FIXED = APP.replace("line 3\n", "line 3 fixed\n")


class BabysitCase(unittest.TestCase):
    extra = ""

    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="haydn-babysit-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.review_file = self.folder / "review.json"
        self.env = {"HAYDN_TEST_PROVIDER_REVIEW": str(self.review_file)}
        git = self.fixture.git
        self.base_tree = self.fixture.tree({
            ".haydn.toml": POLICY.format(target=TARGET, extra=self.extra),
            "CONTRIBUTING.md": "Run the repro check.\n",
            "repro.sh": "grep -q 'line 3 fixed' src/app.txt\n",
            "src/app.txt": APP, "src/old.txt": "going away\n",
        })
        self.base = git("commit-tree", self.base_tree, "-m", "baseline")
        git("update-ref", TARGET, self.base)
        git("update-ref", "refs/heads/main", self.base)
        git("symbolic-ref", "HEAD", "refs/heads/topic")
        # A commit on the head's history that touches another path.
        self.other_tree = self.fixture.tree({"src/other.txt": "x\n"})
        self.other = git("commit-tree", self.other_tree, "-p", self.base, "-m", "other")
        # The pushed fix: touches the thread's path and deletes a file.
        git("rm", "-q", "--cached", "src/old.txt")
        self.head_tree = self.fixture.tree({"src/app.txt": FIXED})
        self.head = git("commit-tree", self.head_tree, "-p", self.other, "-m", "fix")
        git("update-ref", "refs/heads/topic", self.head)
        # A fix committed on the side and never pushed.
        self.side_tree = self.fixture.tree({"src/app.txt": FIXED + "extra\n"})
        self.unpushed = git("commit-tree", self.side_tree, "-p", self.base, "-m", "unpushed")
        git("update-ref", "refs/heads/unpushed", self.unpushed)
        opened = opening(self.base_tree)
        opened["input"]["scope"] = ["src"]
        self.run = self.fixture.request(opened)["run_id"]
        self.scope = ("--store", str(self.fixture.store), "--run", self.run)
        self.forge()

    # The fake forge.
    def forge(self, **fields):
        review = {
            "change": CHANGE, "head": self.head, "base": self.base, "head_ref": "topic",
            "base_ref": "main", "mergeable": "clean", "reviewers": [], "checks": [],
            "base_checks": [], "threads": [],
        }
        review.update(fields)
        self.review_file.write_text(json.dumps(review), encoding="utf-8")

    def thread(self, text="line 3 is wrong", path="src/app.txt", line=3, kind="human"):
        return {"path": path, "line": line, "author": "ana", "author_kind": kind, "opening": text}

    def check(self, name, state):
        return {"name": name, "producer": "ci", "state": state}

    def cli(self, *argv, check=True, env=None):
        return self.fixture.cli(*argv, check=check, env={**self.env, **(env or {})})

    def next(self, *extra):
        store = () if "--store" in extra else ("--store", str(self.fixture.store))
        result = self.cli("change", "next", *store, "--change", "12", *extra)
        return json.loads(result.stdout)

    def next_in_run(self):
        return self.next("--run", self.run)

    def blockers(self, report):
        return [item["blocker"] for item in report["blockers"]]

    def revision(self):
        return self.fixture.request(request("inspect", run_id=self.run))["revision"]

    def draft(self, text, thread, kind, evidence, check=True):
        path = self.folder / f"{uuid.uuid4()}.md"
        path.write_text(text, encoding="utf-8")
        result = self.cli(
            "external", "draft", *self.scope, "--revision", self.revision(),
            "--request-id", str(uuid.uuid4()), "--target", "pr_comment",
            "--target-ref", CHANGE, "--body-file", str(path), "--change", "12",
            "--thread", thread, "--reply", kind, "--evidence", evidence, check=check)
        return json.loads(result.stdout)

    def reproduce(self, subject):
        """Run the `repro` check on SUBJECT as a host process the operator approved."""
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.revision(),
            input={"kind": "reserve", "verifier": "repro", "subject": subject}))
        attempt = reserved["attempt_id"]
        self.fixture.confirm(
            ("approve", "--store", str(self.fixture.store), "--run", self.run,
             "--attempt", attempt, "--runtime", "process"),
            "approve", env=NO_CONTAINERS)
        launched = json.loads(self.fixture.cli(
            "coordinator", "--store", str(self.fixture.store), "--runtime", "process",
            payload=json.dumps(request("launch", run_id=self.run, attempt_id=attempt)),
            env=NO_CONTAINERS).stdout)
        self.assertEqual(launched["disposition"], "launch_claimed", launched)
        return attempt

    def claim(self, thread, attempt):
        return json.loads(self.cli(
            "change", "claim", *self.scope, "--change", "12", "--thread", thread,
            "--attempt", attempt).stdout)

    def delivery_blockers(self):
        evidence = self.fixture.request(request(
            "inspect", run_id=self.run, delivery_subject=self.head_tree))["evidence"]
        return {item["requirement"]: item["reason"] for item in evidence["blockers"]}

    def answer(self, arguments, reply):
        """Run a command at a terminal and type REPLY at its prompt."""
        master, slave = pty.openpty()
        try:
            with subprocess.Popen(
                [BINARY, *arguments], cwd=self.fixture.repo, stdin=slave, stderr=slave,
                stdout=subprocess.PIPE, text=True, env={**os.environ, **self.env},
            ) as process:
                try:
                    prompt = b""
                    while b"for none:" not in prompt:
                        if not select.select([master], [], [], 5)[0]:
                            raise RuntimeError(f"no prompt: {prompt!r}")
                        prompt += os.read(master, 8192)
                    os.write(master, f"{reply}\n".encode())
                    stdout, _ = process.communicate(timeout=10)
                    self.assertEqual(process.returncode, 0, stdout)
                    return json.loads(stdout), prompt.decode()
                finally:
                    if process.poll() is None:
                        process.kill()
        finally:
            os.close(slave)
            os.close(master)


class FrontierTests(BabysitCase):
    def test_a_conflict_stops_with_the_branch_named_and_nothing_is_rebased(self):
        self.forge(
            mergeable="dirty", threads=[self.thread()],
            checks=[self.check("unit", "failed")], base_checks=[self.check("unit", "passed")])
        refs = self.fixture.git("for-each-ref", "--format=%(refname) %(objectname)")
        head = self.fixture.git("rev-parse", "HEAD")
        report = self.next_in_run()
        self.assertEqual(self.blockers(report), ["conflict", "threads", "checks"], report)
        action = report["next"]
        self.assertEqual(action["action"], "report_rebase", report)
        text = action["instruction"]
        self.assertIn("topic", text)
        self.assertIn("rebase onto main", text)
        self.assertIn("Do not rebase, retarget or force-push", text)
        # The change deletes src/old.txt: the base may have grown callers of it.
        self.assertEqual(report["blockers"][0]["drift_risk"], ["src/old.txt"], report)
        self.assertIn("src/old.txt", text)
        self.assertEqual(self.fixture.git("for-each-ref", "--format=%(refname) %(objectname)"), refs)
        self.assertEqual(self.fixture.git("rev-parse", "HEAD"), head)
        behind = self.forge(mergeable="behind") or self.next_in_run()
        self.assertEqual(behind["next"]["action"], "report_rebase", behind)

    def test_threads_come_before_checks_and_the_owner_comes_last(self):
        self.forge(
            threads=[self.thread()],
            checks=[self.check("unit", "failed")], base_checks=[self.check("unit", "passed")])
        report = self.next_in_run()
        self.assertEqual(self.blockers(report), ["threads", "checks"], report)
        self.assertEqual(report["next"]["action"], "address_thread", report)
        [item] = report["blockers"][0]["threads"]
        self.assertEqual((item["path"], item["line"], item["author_kind"]), ("src/app.txt", 3, "human"))
        self.assertTrue(item["thread"].startswith("t-"))
        self.assertNotIn("wrong", report["next"]["instruction"])
        self.forge()
        done = self.next_in_run()
        self.assertEqual(self.blockers(done), ["owner"], done)
        self.assertIn("Merging is the user's", done["next"]["instruction"])
        self.assertEqual(done["observed"], "recorded")
        self.assertEqual(self.next_in_run()["observed"], "unchanged")

    def test_nothing_is_recorded_without_a_run(self):
        # A store with no run in it: nothing to record the look in.
        report = self.next("--store", str(self.folder / "none" / "runs.sqlite3"))
        self.assertEqual(report["observed"], "not_recorded", report)
        self.assertEqual(self.blockers(report), ["owner"])

    def test_the_mode_filters_what_is_proposed(self):
        self.forge(
            threads=[self.thread()],
            checks=[self.check("unit", "failed")], base_checks=[self.check("unit", "passed")])
        self.cli("log", "--store", str(self.fixture.store), "--run", self.run, "--kind", "decision", "--because", "asked", "babysit mode: threads")
        report = self.next_in_run()
        self.assertEqual(self.blockers(report), ["threads"], report)
        self.assertEqual(report["mode"], "threads")
        self.cli("log", "--store", str(self.fixture.store), "--run", self.run, "--kind", "decision", "--because", "asked", "babysit mode: check")
        report = self.next_in_run()
        self.assertEqual(report["mode"], "check")
        self.assertEqual(self.blockers(report), ["threads", "checks"], report)
        self.assertEqual(report["next"]["action"], "report_to_user", report)
        self.assertIn("mode check", report["next"]["instruction"])
        refused = json.loads(self.cli(
            "change", "rerun", *self.scope, "--change", "12", "--check", "unit").stdout)
        self.assertFalse(refused["allowed"], refused)


class ClaimTests(BabysitCase):
    def test_a_reproduced_claim_becomes_a_red_criterion_and_is_never_disputed(self):
        self.forge(threads=[self.thread()])
        [item] = self.next_in_run()["blockers"][0]["threads"]
        key = item["thread"]
        attempt = self.reproduce(self.base_tree)
        claim = self.claim(key, attempt)
        self.assertTrue(claim["reproduced"], claim)
        self.assertEqual(claim["criterion"], f"claim-{key}", claim)
        self.assertNotIn("wrong", json.dumps(claim))
        # Delivery waits for the criterion on a tree where the reproduction fails.
        status = json.loads(self.cli("status", *self.scope).stdout)
        states = {entry["id"]: entry for entry in status.get("criteria", [])}
        self.assertIn(f"claim-{key}", states, status)
        blockers = self.delivery_blockers()
        self.assertIn(f"criterion:claim-{key}", blockers, blockers)
        # The thread now says so, and a dispute of a reproduced claim is refused.
        [shown] = self.next_in_run()["blockers"][0]["threads"]
        self.assertEqual(shown["claim"], "reproduced")
        refused = self.draft(
            "No: src/app.txt:3 is fine.", key, "disputed", "src/app.txt:3")
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("red criterion", refused["reason"])

    def test_a_claim_that_does_not_reproduce_is_answered_with_its_receipt(self):
        self.forge(threads=[self.thread()])
        [item] = self.next_in_run()["blockers"][0]["threads"]
        key = item["thread"]
        attempt = self.reproduce(self.head_tree)
        claim = self.claim(key, attempt)
        self.assertFalse(claim["reproduced"], claim)
        self.assertIsNone(claim.get("criterion"))
        self.assertIn(f"receipt:{attempt}", claim["next"])
        body = f"The check passes on the head: receipt:{attempt}."
        drafted = self.draft(body, key, "disputed", f"receipt:{attempt}")
        self.assertEqual(drafted["disposition"], "external_drafted", drafted)
        self.assertEqual(drafted["draft"]["reply"]["kind"], "disputed")
        # Another attempt than the one that ran this thread's reproduction is not its evidence.
        other = self.reproduce(self.head_tree)
        wrong = self.draft(f"See receipt:{other}.", key, "disputed", f"receipt:{other}")
        self.assertEqual(wrong["disposition"], "rejected", wrong)
        self.assertIn("not the reproduction", wrong["reason"])

    def test_an_unfinished_reproduction_is_neither_reproduced_nor_disproved(self):
        self.forge(threads=[self.thread()])
        [item] = self.next_in_run()["blockers"][0]["threads"]
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.revision(),
            input={"kind": "reserve", "verifier": "repro", "subject": self.base_tree}))
        claim = self.claim(item["thread"], reserved["attempt_id"])
        self.assertFalse(claim["reproduced"], claim)
        self.assertIn("not finished", claim["unjudged"])
        self.assertEqual(self.delivery_blockers().get("criterion:claim-" + item["thread"]), None)


class ReplyTests(BabysitCase):
    def key(self, text="line 3 is wrong"):
        self.forge(threads=[self.thread(text)])
        [item] = self.next_in_run()["blockers"][0]["threads"]
        return item["thread"]

    def test_a_fixed_reply_without_a_pushed_commit_touching_the_path_is_refused(self):
        key = self.key()
        unpushed = self.draft(f"Fixed in {self.unpushed[:10]}.", key, "fixed", self.unpushed[:10])
        self.assertEqual(unpushed["disposition"], "rejected", unpushed)
        self.assertIn("push it first", unpushed["reason"])
        elsewhere = self.draft(f"Fixed in {self.other[:10]}.", key, "fixed", self.other[:10])
        self.assertEqual(elsewhere["disposition"], "rejected", elsewhere)
        self.assertIn("push it first, or cite the commit that changed the path", elsewhere["reason"])
        unknown = self.draft("Fixed in 0123abc.", key, "fixed", "0123abc")
        self.assertIn("no such commit", unknown["reason"])
        silent = self.draft("Fixed.", key, "fixed", self.head[:10])
        self.assertIn("does not cite the evidence", silent["reason"])
        self.assertEqual(self.pending(), [])
        accepted = self.draft(f"Fixed in {self.head[:10]}.", key, "fixed", self.head[:10])
        self.assertEqual(accepted["disposition"], "external_drafted", accepted)
        self.assertEqual(accepted["draft"]["reply"]["evidence"], self.head[:10])
        self.assertEqual(len(self.pending()), 1)

    def test_a_disputed_reply_without_evidence_is_refused(self):
        key = self.key()
        for evidence, why in (
            ("it works on my machine", "neither"),
            ("src/app.txt:99", "10 lines"),
            ("src/nope.txt:1", "does not exist"),
            ("receipt:unknown", "no finished attempt"),
        ):
            refused = self.draft(f"Not a bug: {evidence}.", key, "disputed", evidence)
            self.assertEqual(refused["disposition"], "rejected", refused)
            self.assertIn(why, refused["reason"])
        self.assertEqual(self.pending(), [])
        ok = self.draft("Not a bug: src/app.txt:3 holds the value.", key, "disputed", "src/app.txt:3")
        self.assertEqual(ok["disposition"], "external_drafted", ok)

    def test_a_reply_names_an_open_thread_and_cites_something(self):
        self.key()
        missing = self.draft("Fixed in x.", "t-00000000", "fixed", "abcdef0")
        self.assertIn("no open thread", missing["reason"])

    def test_a_security_thread_is_escalated_and_never_disputed_by_the_agent(self):
        key = self.key("This lets anyone run a SQL injection through the name field.")
        report = self.next_in_run()
        self.assertEqual(report["next"]["action"], "escalate", report)
        self.assertEqual(report["next"]["topic"], "security")
        [item] = report["blockers"][0]["threads"]
        self.assertEqual(item["escalate"], "security")
        # What the commenter wrote is shown as data, never inside an instruction.
        self.assertNotIn("injection", json.dumps(report["next"]))
        disputed = self.draft("Not a bug: src/app.txt:3.", key, "disputed", "src/app.txt:3")
        self.assertEqual(disputed["disposition"], "rejected", disputed)
        self.assertIn("ask the user", disputed["reason"])
        for text, topic in (("this charges the customer twice", "billing"),
                            ("the token is never checked", "auth"),
                            ("this can corrupt stored rows", "data")):
            self.forge(threads=[self.thread(text)])
            self.assertEqual(self.next_in_run()["next"]["topic"], topic)

    def pending(self):
        status = json.loads(self.cli("status", *self.scope).stdout)
        return status.get("pending_external_writes", [])

    def test_nothing_is_posted_without_the_users_approval(self):
        key = self.key()
        first = self.draft(f"Fixed in {self.head[:10]}.", key, "fixed", self.head[:10])["draft"]
        second = self.draft("Not a bug: src/app.txt:3.", key, "disputed", "src/app.txt:3")["draft"]
        record = lambda draft, body: json.loads(self.cli(
            "external", "record-published", *self.scope, "--draft", draft["draft_id"],
            "--request-id", str(uuid.uuid4()), "--body-file", self.body(body),
            "--url", "https://example.test/owner/repo/pull/12#comment-1").stdout)
        early = record(first, "Fixed in x.")
        self.assertEqual(early["disposition"], "rejected", early)
        self.assertIn("has not approved", early["reason"])
        # No terminal, no approval: a pipe cannot approve the group.
        piped = subprocess.run(
            [BINARY, "external", "approve-group", *self.scope], cwd=self.fixture.repo,
            input="approve\n", text=True, capture_output=True, env={**os.environ, **self.env})
        self.assertNotEqual(piped.returncode, 0)
        self.assertEqual([item["state"] for item in self.pending()], ["drafted", "drafted"])
        # One confirmation lists each reply in full; the user approves one of two.
        result, prompt = self.answer(["external", "approve-group", *self.scope], "approve 1")
        self.assertIn(f"Fixed in {self.head[:10]}.", prompt)
        self.assertIn("Not a bug: src/app.txt:3.", prompt)
        self.assertIn("[1]", prompt)
        self.assertIn("[2]", prompt)
        self.assertEqual(result["approved"], [first["draft_id"]], result)
        self.assertEqual(result["left_pending"], [second["draft_id"]], result)
        self.assertEqual(sorted(item["state"] for item in self.pending()), ["approved", "drafted"])
        still = record(second, "Not a bug: src/app.txt:3.\n")
        self.assertEqual(still["disposition"], "rejected", still)
        # Declining everything approves nothing.
        result, _ = self.answer(["external", "approve-group", *self.scope], "no")
        self.assertEqual((result["approved"], result["left_pending"]), ([], [second["draft_id"]]))

    def body(self, text):
        path = self.folder / f"{uuid.uuid4()}.md"
        path.write_text(text, encoding="utf-8")
        return str(path)


class FlakeAndRoundTests(BabysitCase):
    def failing(self, head=None, extra=()):
        self.forge(
            head=head or self.head,
            checks=[self.check("unit", "failed"), *extra], base_checks=[self.check("unit", "passed")])

    def rerun(self):
        return json.loads(self.cli(
            "change", "rerun", *self.scope, "--change", "12", "--check", "unit").stdout)

    def test_one_flake_rerun_per_check_per_head(self):
        self.failing()
        report = self.next_in_run()
        self.assertEqual(report["next"]["action"], "rerun_once", report)
        first = self.rerun()
        self.assertTrue(first["allowed"], first)
        second = self.rerun()
        self.assertFalse(second["allowed"], second)
        self.assertIn("already had its one rerun", second["reason"])
        again = self.next_in_run()
        self.assertEqual(again["next"]["action"], "fix_check", again)
        # A new head gets its own allowance.
        self.failing(head=self.other)
        self.assertTrue(self.rerun()["allowed"])
        # The agent cannot write a rerun record itself.
        forged = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=None,
            input={"kind": "record_babysit", "record": {
                "kind": "rerun", "change": CHANGE, "head": self.base, "check": "x", "producer": "ci"}}))
        self.assertEqual(forged["disposition"], "rejected", forged)

    def test_a_check_that_differs_between_runs_of_one_head_is_unstable(self):
        self.failing()
        self.assertTrue(self.rerun()["allowed"])
        # After the rerun the same head also has a passing result.
        self.forge(
            checks=[self.check("unit", "failed"), self.check("unit", "passed")],
            base_checks=[self.check("unit", "passed")])
        report = self.next_in_run()
        [checks] = [item for item in report["blockers"] if item["blocker"] == "checks"]
        self.assertEqual(checks["checks"][0]["flake"]["state"], "unstable", report)
        self.assertEqual(checks["checks"][0]["flake"]["results"], ["failed", "passed"])
        self.assertEqual(report["next"]["action"], "report_to_user", report)
        self.assertIn("rerun no more", report["next"]["instruction"])
        refused = self.rerun()
        self.assertFalse(refused["allowed"], refused)
        self.assertIn("unstable", refused["reason"])

    def test_the_third_failing_round_stops_and_delivery_and_report_say_so(self):
        heads = [self.head]
        git = self.fixture.git
        for number in range(3):
            tree = self.fixture.tree({"src/app.txt": FIXED + f"round {number}\n"})
            heads.append(git("commit-tree", tree, "-p", heads[-1], "-m", f"round {number}"))
        for index, head in enumerate(heads):
            self.failing(head=head)
            report = self.next_in_run()
            self.assertEqual(report["rounds"], index, report)
            if index < 3:
                self.assertNotEqual(report["next"]["action"], "stop_and_report", report)
        self.assertEqual(report["next"]["action"], "stop_and_report", report)
        self.assertEqual(report["next"]["failing"], ["unit"])
        self.assertEqual(report["max_rounds"], 3)
        evidence = self.fixture.request(request(
            "inspect", run_id=self.run, delivery_subject=self.fixture.git("rev-parse", heads[-1] + "^{tree}")))
        reasons = {item["requirement"]: item["reason"] for item in evidence["evidence"]["blockers"]}
        self.assertEqual(reasons.get("babysit"), "babysit_round_cap", reasons)
        # A green head clears the stop.
        self.forge(head=heads[-1], checks=[self.check("unit", "passed")])
        self.assertNotEqual(self.next_in_run()["next"]["action"], "stop_and_report")


class RoundPolicyTests(BabysitCase):
    extra = "babysit_rounds = 1\n"

    def test_the_cap_is_a_policy_value(self):
        git = self.fixture.git
        second = git("commit-tree", self.fixture.tree({"src/app.txt": FIXED + "again\n"}),
                     "-p", self.head, "-m", "again")
        for head in (self.head, second):
            self.forge(head=head, checks=[self.check("unit", "failed")],
                       base_checks=[self.check("unit", "passed")])
            report = self.next_in_run()
        self.assertEqual(report["max_rounds"], 1, report)
        self.assertEqual(report["next"]["action"], "stop_and_report", report)


if __name__ == "__main__":
    unittest.main()
